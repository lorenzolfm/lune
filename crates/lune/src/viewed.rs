use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{BuildHasher as _, Hasher as _};
use std::num::{NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::viewer::CommentBuffer;
use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{
    Arranged, Dir, Grouped, LAYOUT_VIEWS_MAX, Opens, ProjectId, Size, ViewId, WORKTREES_MAX,
    WorktreeId,
};
use lune_protocol::ReadRowsCount;
use lune_protocol::copy::{CatalogEntry, PaneState, ServiceState, format as copy_format};
use lune_protocol::diff::RelativePath;
use luned::files::ReadFileContent;
use luned::folder;
use luned::keys::SingleKeyShortcuts;
use luned::log;
use luned::mux::own::api::{self, typed};
use luned::mux::own::frames::{Copied, Cursor, CursorShape, Frame};
use luned::mux::own::server::RowsReader;
use luned::mux::own::viewer::{self, Greeting, Reach, Seen, Viewer};
use luned::{
    AskNumber, Beside, Direction, Echoed, FocusAsked, Found, Growth, Heard, Laid, LayoutAsked,
    Order, Rect as Placed, Show, Shows, Sides, SizeOwnership, Step, Towards, View, Where,
};
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::watch;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::actions::Action;
use crate::attached::{
    Applied, Clean, Pointer, Screen, ScreenHighlight, Selection, Spot, TAB_BAR_ROWS, TAB_PAD,
    TabSpan, below_bar, border_cropped, draw_screen_cropped, draw_tab_spans, key_said, link,
    mouse_said, on_views, printable, screen_rect, selects, span_under, spot_in, tab_columns,
    tab_columns_max, tab_spans_capped, text, within,
};
use crate::cadence::Cadence;
use crate::copied::Excerpt;
use crate::dashboard::{self, AutomationTarget, Board, DashboardAction, DashboardPane, NeedTarget};
use crate::file_view::{self, FileAction, FileCommand, FilePane};
use crate::flow_board::{self, BoardAction, BoardPane, BoardTab};
use crate::fuzzy::SingleLine;
use crate::host::{Event, Events, RuntimeFolder, ToLoop, no_service};
use crate::icons;
use crate::machines::Machine;
use crate::menu::{self, ActivePane, PaneKey};
use crate::moonlight;
use crate::review::{
    self, KittyCanvas, KittyTarget, LoadedDiff, ReviewAction, ReviewCommand, ReviewDiffCommand,
    ReviewPane, RibbonOverlay,
};
use crate::review_findings::{
    self, FindingsAction, FindingsPane, FindingsSyncTarget, FindingsUnavailableReason, LoadOutcome,
    ReviewMutation, ReviewMutationOrigin, ReviewSource,
};
use crate::sidebar::{SpinnerFrame, colour_of};
use crate::statusbar::ForeignSize;
use crate::sweep;
use crate::visual::{
    self, BorderBounds, BorderStatus, CACHED_PAGES_MAX, FlashOutcome, Motion, MoveOutcome,
    PageFetch, PagedRows, RowError, RowSource, SEARCH_QUERY_BYTES_MAX, ScreenPos, ScreenRows,
    ScreenSnapshot, SearchQuery, SelectionKind, TEXT_FLASH_KEY, TextFlash, Viewport, VisualCursor,
};

const AGAIN: Duration = Duration::from_secs(1);

const VIEW_DOT: &str = "●";

const HERE: &str = "lune runs here";

const UNTITLED: &str = "terminal";

const WELCOME_TAB: &str = "welcome";

const WELCOME: [&str; 3] = ["Welcome", "", "This view runs no terminal."];

fn welcome_keys(shortcuts: SingleKeyShortcuts) -> String {
    let close = menu::close_chord_label(shortcuts).map_or_else(
        || "Close it from the sidebar".to_owned(),
        |chord| format!("{chord}  close it"),
    );
    format!("{close}   Ctrl hjkl  another view")
}

const PHONE_TITLE: &str = "Phone";

const PHONE_IN_CONTROL: &str = "Your phone is in control";

const PHONE_TAKE_BACK: &str = "[ Take back ]";

const PHONE_TAKE_BACK_HINT: &str = "Enter";

const PHONE_CARD_WIDTH_MIN: u16 = 30;

const PHONE_CARD_WIDTH: u16 = 34;

const PHONE_CARD_HEIGHT: u16 = 7;

const PHONE_CARD_BUTTON_ROW: u16 = 5;

const PHONE_ACTION_GAP: usize = 2;

const PHONE_TITLE_CHROME: usize = 3;

const _: () = assert!(PHONE_CARD_WIDTH_MIN >= 2);
const _: () = assert!(PHONE_CARD_WIDTH_MIN <= PHONE_CARD_WIDTH);
const _: () = assert!(PHONE_CARD_HEIGHT >= PHONE_CARD_BUTTON_ROW + 2);
const _: () = assert!(
    (PHONE_CARD_WIDTH_MIN as usize) - 2
        >= PHONE_TAKE_BACK.len() + PHONE_ACTION_GAP + PHONE_TAKE_BACK_HINT.len()
);
const _: () = assert!((PHONE_CARD_WIDTH_MIN as usize) - 2 >= PHONE_IN_CONTROL.len());

const CLOSE: char = 'd';

const ZOOM_BADGE: &str = " ZOOM ";

const ZOOM_BADGE_COLUMNS: u16 = 6;

const ZOOM_BADGE_HINT: &str = " ZOOM (Ctrl+w z) ";

const ZOOM_BADGE_HINT_COLUMNS: u16 = 17;

const OTHER_SIZE_BAR_CLICK_HINT: &str = " other size · click or Ctrl+w = ";

const OTHER_SIZE_BAR_TYPING_HINT: &str = " other size · click or type to take ";

const OTHER_SIZE_BAR_SHORT: &str = " other size ";

const WORKTREE_TAB_MIN: u16 = 14;

const _: () = assert!(ZOOM_BADGE.len() == ZOOM_BADGE_COLUMNS as usize);
const _: () = assert!(ZOOM_BADGE_HINT.len() == ZOOM_BADGE_HINT_COLUMNS as usize);
const _: () = assert!(ZOOM_BADGE_COLUMNS < ZOOM_BADGE_HINT_COLUMNS);
const _: () = assert!(OTHER_SIZE_BAR_SHORT.len() < OTHER_SIZE_BAR_CLICK_HINT.len());
const _: () = assert!(OTHER_SIZE_BAR_SHORT.len() < OTHER_SIZE_BAR_TYPING_HINT.len());
const _: () = assert!(WORKTREE_TAB_MIN > 2 * TAB_PAD);

const UNSENT_MAX: usize = 256;

const UNSENT_FOR: Duration = Duration::from_secs(10);

const UNACKED_EVENTS_MAX: usize = viewer::SAID_MAX;

const UNACKED_PASTE_BYTES_MAX: usize = 2 * 1024 * 1024;

const UNACKED_STALL_AFTER: Duration = Duration::from_secs(2);

const PENDING_NOTICES_MAX: usize = 8;

const _: () = assert!(UNSENT_MAX <= viewer::SAID_MAX / 4);
const _: () = assert!(UNACKED_EVENTS_MAX > 0);
const _: () = assert!(UNACKED_PASTE_BYTES_MAX > 0);
const _: () = assert!(!UNACKED_STALL_AFTER.is_zero());
const _: () = assert!(PENDING_NOTICES_MAX > 0);

static NEXT_CLIENT_SESSION: AtomicU64 = AtomicU64::new(1);

fn new_client_session_id() -> String {
    let id = NEXT_CLIENT_SESSION.fetch_add(1, Ordering::Relaxed);
    let hi = RandomState::new().build_hasher().finish();
    let lo = RandomState::new().build_hasher().finish();
    let session = format!("tui-{hi:016x}{lo:016x}-{id:x}");
    assert_ne!(session, "");
    assert!(session.len() <= lune_protocol::CLIENT_SESSION_ID_BYTES_MAX);
    assert!(!session.chars().any(char::is_control));
    session
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AckSupport {
    Unknown,
    Supported,
    Unsupported,
}

struct SequencedInput {
    seq: NonZeroU64,
    event: typed::Event,
    sent_at: Instant,
}

#[derive(Default)]
struct UnackedInputs {
    next_seq: u64,
    by_terminal: BTreeMap<TerminalKey, VecDeque<SequencedInput>>,
    total_events: usize,
    total_paste_bytes: usize,
    stall_notified: bool,
}

impl UnackedInputs {
    fn is_replayable(event: &typed::Event) -> bool {
        matches!(event, typed::Event::Key(_) | typed::Event::Paste(_))
    }

    fn paste_bytes(event: &typed::Event) -> usize {
        match event {
            typed::Event::Paste(paste) => paste.text.len(),
            _ => 0,
        }
    }

    fn push(
        &mut self,
        terminal: TerminalKey,
        event: typed::Event,
        now: Instant,
    ) -> Result<NonZeroU64, String> {
        assert!(
            Self::is_replayable(&event),
            "only key and paste events enter the replay buffer"
        );
        if self.total_events >= UNACKED_EVENTS_MAX {
            return Err(format!(
                "Input buffer full ({UNACKED_EVENTS_MAX} unacknowledged events waiting); wait for reconnect"
            ));
        }
        let bytes = Self::paste_bytes(&event);
        if self.total_paste_bytes.saturating_add(bytes) > UNACKED_PASTE_BYTES_MAX {
            return Err(
                "Input paste buffer full while waiting for acknowledgment; wait for reconnect"
                    .to_owned(),
            );
        }
        let next = self
            .next_seq
            .checked_add(1)
            .expect("sequence number fits in u64");
        let seq = NonZeroU64::new(next).expect("sequence number is non-zero");
        self.next_seq = next;
        self.by_terminal
            .entry(terminal)
            .or_default()
            .push_back(SequencedInput {
                seq,
                event,
                sent_at: now,
            });
        self.total_events += 1;
        self.total_paste_bytes = self.total_paste_bytes.saturating_add(bytes);
        assert!(self.total_events <= UNACKED_EVENTS_MAX);
        assert!(self.total_paste_bytes <= UNACKED_PASTE_BYTES_MAX);
        Ok(seq)
    }

    fn ack(&mut self, terminal: TerminalKey, ack_seq: u64) -> usize {
        let Some(pending) = self.by_terminal.get_mut(&terminal) else {
            return 0;
        };
        let mut removed = 0;
        while pending
            .front()
            .is_some_and(|front| front.seq.get() <= ack_seq)
        {
            let dropped = pending.pop_front().expect("front exists");
            self.total_events = self.total_events.saturating_sub(1);
            self.total_paste_bytes = self
                .total_paste_bytes
                .saturating_sub(Self::paste_bytes(&dropped.event));
            removed += 1;
        }
        if pending.is_empty() {
            self.by_terminal.remove(&terminal);
        }
        if self.total_events == 0 {
            self.stall_notified = false;
        }
        assert!(self.total_events <= UNACKED_EVENTS_MAX);
        assert!(self.total_paste_bytes <= UNACKED_PASTE_BYTES_MAX);
        removed
    }

    fn clear_all(&mut self) -> usize {
        let dropped = self.total_events;
        self.by_terminal.clear();
        self.total_events = 0;
        self.total_paste_bytes = 0;
        self.stall_notified = false;
        dropped
    }

    fn retain_terminals(&mut self, wanted: &BTreeSet<TerminalKey>) -> usize {
        let mut dropped = 0;
        let mut remaining_events = 0;
        let mut remaining_bytes = 0;
        self.by_terminal.retain(|key, pending| {
            if wanted.contains(key) {
                remaining_events += pending.len();
                remaining_bytes += pending
                    .iter()
                    .map(|item| Self::paste_bytes(&item.event))
                    .sum::<usize>();
                true
            } else {
                dropped += pending.len();
                false
            }
        });
        self.total_events = remaining_events;
        self.total_paste_bytes = remaining_bytes;
        if self.total_events == 0 {
            self.stall_notified = false;
        }
        assert!(self.total_events <= UNACKED_EVENTS_MAX);
        assert!(self.total_paste_bytes <= UNACKED_PASTE_BYTES_MAX);
        dropped
    }

    fn replay_for(
        &self,
        wanted: &BTreeSet<TerminalKey>,
    ) -> Vec<(TerminalKey, NonZeroU64, typed::Event)> {
        let mut out = Vec::with_capacity(self.total_events);
        for (&terminal, pending) in &self.by_terminal {
            if !wanted.contains(&terminal) {
                continue;
            }
            for item in pending {
                out.push((terminal, item.seq, item.event.clone()));
            }
        }
        assert!(out.len() <= self.total_events);
        out
    }

    fn take_stall_notice(&mut self, now: Instant) -> Option<String> {
        if self.total_events == 0 || self.stall_notified {
            return None;
        }
        let stalled = self.by_terminal.values().any(|pending| {
            pending.front().is_some_and(|item| {
                now.saturating_duration_since(item.sent_at) >= UNACKED_STALL_AFTER
            })
        });
        if !stalled {
            return None;
        }
        self.stall_notified = true;
        let count = self.total_events;
        let word = if count == 1 { "input" } else { "inputs" };
        Some(format!(
            "{count} {word} waiting for terminal acknowledgment"
        ))
    }

    #[cfg(test)]
    fn take_pending_keys(&mut self) -> Vec<api::Key> {
        let mut keys = Vec::new();
        let pending = std::mem::take(&mut self.by_terminal);
        for items in pending.into_values() {
            for item in items {
                if let typed::Event::Key(key) = item.event {
                    keys.push(key);
                }
            }
        }
        self.total_events = 0;
        self.total_paste_bytes = 0;
        self.stall_notified = false;
        keys
    }

    #[cfg(test)]
    fn total_events(&self) -> usize {
        self.total_events
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placing {
    Split,
    SplitTowards(Towards),
    Tab,
}

#[must_use]
pub fn layout_size(columns: NonZeroU16, rows: NonZeroU16) -> Size {
    let rows = NonZeroU16::new(rows.get().saturating_sub(TAB_BAR_ROWS).max(1))
        .expect("a layout has at least 1 row");
    Size::within(columns, rows)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusedView {
    Terminal {
        id: ViewId,
        key: Option<TerminalKey>,
    },
    Sleeping {
        id: ViewId,
        harness: Harness,
    },
    Welcome,
    Review {
        title: String,
    },
    Findings {
        title: String,
    },
    Dashboard,
    File {
        title: String,
    },
    Board,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub worktree: WorktreeId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeTabs {
    pub active_agent: Option<(ViewId, Harness)>,
    pub project: ProjectId,
    pub tabs: Vec<Tab>,
}

#[derive(Debug, PartialEq, Eq)]
enum Moused {
    Nothing,
    Go(WorktreeId),
    Focus(ViewId),
    Unzoom,
    TakeSize,
    TakeBack(ViewId),
    Sent(TerminalKey, api::Mouse),
    Board(ViewId, Position),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Clicked {
    Nothing,
    Go(WorktreeId),
    Board(BoardAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Across {
    Before,
    After,
}

pub enum Heeded {
    Quiet,
    Changed,
    Followed,
    Edged(Across),
    Sent(WorktreeId),
    CloseSleeping(ViewId),
    Note(String),
    Copy(Excerpt),
    Emptied,
    Forgotten(String),
    Lost(String),
}

const PENDING_SCROLL_FRAMES_MAX: u8 = 8;
const VISUAL_READ_PAGES_PER_KEY_MAX: u32 = 64;

#[cfg(not(test))]
const ROWS_ANSWER: Duration = luned::mux::own::server::ANSWER;

#[cfg(test)]
const ROWS_ANSWER: Duration = lune_waits::PATIENCE;

const _: () = assert!(PENDING_SCROLL_FRAMES_MAX > 0);
const _: () = assert!(VISUAL_READ_PAGES_PER_KEY_MAX > 0);
const _: () = assert!(VISUAL_READ_PAGES_PER_KEY_MAX as usize <= CACHED_PAGES_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualExit {
    KeepScroll,
    SnapToBottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualSync {
    Active,
    ActiveUnderOverlay,
    Inactive(VisualExit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbackCommand {
    Search,
    NextMatch,
    PrevMatch,
    SelectChar,
    SelectLine,
    Yank,
    Top,
    Bottom,
    NextWord,
    PrevWord,
    TextFlash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollbackContext {
    pub selecting: bool,
    pub has_search: bool,
}

impl ScrollbackContext {
    #[must_use]
    pub const fn fits(self, command: ScrollbackCommand) -> bool {
        match command {
            ScrollbackCommand::Search
            | ScrollbackCommand::SelectChar
            | ScrollbackCommand::SelectLine
            | ScrollbackCommand::Top
            | ScrollbackCommand::Bottom
            | ScrollbackCommand::NextWord
            | ScrollbackCommand::PrevWord
            | ScrollbackCommand::TextFlash => true,
            ScrollbackCommand::NextMatch | ScrollbackCommand::PrevMatch => self.has_search,
            ScrollbackCommand::Yank => self.selecting,
        }
    }
}

pub enum VisualKeyed {
    Ignored,
    Changed,
    Copied(Excerpt),
    NothingToCopy,
    Note(String),
    Tab(Order),
}

pub struct VisualReadDone {
    request_id: u64,
    result: VisualReadResult,
}

enum VisualReadResult {
    Found {
        cursor: VisualCursor,
        found: ReadFound,
    },
    Failed(String),
}

enum ReadFound {
    Move(Option<MoveOutcome>),
    Yank(Option<String>),
}

enum VisualReadOp {
    Motion(Motion),
    SearchForward(SearchQuery),
    SearchStep { forward: bool },
    Yank,
}

impl VisualReadOp {
    fn read(
        &self,
        cursor: &mut VisualCursor,
        source: &dyn RowSource,
    ) -> Result<ReadFound, RowError> {
        match self {
            Self::Motion(motion) => cursor
                .motion(*motion, source)
                .map(|moved| ReadFound::Move(Some(moved))),
            Self::SearchForward(query) => cursor.search_forward(query, source).map(ReadFound::Move),
            Self::SearchStep { forward: true } => cursor.search_next(source).map(ReadFound::Move),
            Self::SearchStep { forward: false } => cursor.search_prev(source).map(ReadFound::Move),
            Self::Yank => cursor.selected_text(source).map(ReadFound::Yank),
        }
    }
}

struct VisualReadRequest {
    id: u64,
    socket: PathBuf,
    cursor: VisualCursor,
    screen: ScreenSnapshot,
    stale: StaleRead,
    cache_generation: u64,
    op: VisualReadOp,
}

static NEXT_VISUAL_READ_ID: AtomicU64 = AtomicU64::new(1);

fn next_visual_read_id() -> u64 {
    let id = NEXT_VISUAL_READ_ID.fetch_add(1, Ordering::Relaxed);
    assert!(id > 0, "visual read request ids are positive and monotonic");
    id
}

struct VisualReadWorker {
    latest: Arc<Mutex<Option<VisualReadRequest>>>,
    signal: watch::Sender<u64>,
}

impl VisualReadWorker {
    fn spawn(number: u64, terminal: TerminalKey, events: ToLoop) -> Self {
        let latest: Arc<Mutex<Option<VisualReadRequest>>> = Arc::new(Mutex::new(None));
        let (signal, signal_rx) = watch::channel(0u64);
        let latest_for_worker = Arc::clone(&latest);
        let _task = luned::tasks::shared().spawn_blocking(move || {
            run_visual_worker(number, terminal, &events, &latest_for_worker, signal_rx);
        });
        Self { latest, signal }
    }

    fn submit(&self, request: VisualReadRequest) {
        let id = request.id;
        self.replace(Some(request), id);
    }

    fn cancel(&self, generation: u64) {
        self.replace(None, generation);
    }

    fn replace(&self, request: Option<VisualReadRequest>, generation: u64) {
        let mut slot = self.latest.lock().expect(VISUAL_READ_SLOT);
        *slot = request;
        let _ = self.signal.send(generation);
    }
}

const VISUAL_READ_SLOT: &str = "no thread panics while it holds the visual read slot";

type MuxFetch = Box<dyn Fn(u32, ReadRowsCount, Option<u64>) -> Result<PageFetch, String>>;

type MuxPages = PagedRows<MuxFetch>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingFrames(NonZeroU8);

impl PendingFrames {
    const MAX: Self = Self(
        NonZeroU8::new(PENDING_SCROLL_FRAMES_MAX).expect("PENDING_SCROLL_FRAMES_MAX is positive"),
    );

    const fn decrement(self) -> Option<Self> {
        match NonZeroU8::new(self.0.get() - 1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingScroll {
    target_back: u32,
    frames_remaining: PendingFrames,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverlayBounds {
    screen: Rect,
    views: Rect,
    border_outer: Option<Rect>,
    skip_columns: u16,
    skip_rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewportCrop {
    views: Rect,
    offset_x: u16,
    offset_y: u16,
}

impl ViewportCrop {
    fn point(self, lx: u16, ly: u16) -> Option<Position> {
        let dx = lx.checked_sub(self.offset_x)?;
        let dy = ly.checked_sub(self.offset_y)?;
        (dx < self.views.width && dy < self.views.height)
            .then(|| Position::new(self.views.x + dx, self.views.y + dy))
    }

    fn clip_rect(self, layout_rect: Rect) -> Option<(Rect, u16, u16)> {
        if layout_rect.is_empty() || self.views.is_empty() {
            return None;
        }
        let vis_left = self.offset_x;
        let vis_top = self.offset_y;
        let vis_right = self.offset_x.saturating_add(self.views.width);
        let vis_bottom = self.offset_y.saturating_add(self.views.height);
        let left = layout_rect.left().max(vis_left);
        let top = layout_rect.top().max(vis_top);
        let right = layout_rect.right().min(vis_right);
        let bottom = layout_rect.bottom().min(vis_bottom);
        if left >= right || top >= bottom {
            return None;
        }
        let skip_cols = left - layout_rect.left();
        let skip_rows = top - layout_rect.top();
        assert!(skip_cols < layout_rect.width);
        assert!(skip_rows < layout_rect.height);
        let rect = Rect::new(
            self.views.x + (left - vis_left),
            self.views.y + (top - vis_top),
            right - left,
            bottom - top,
        );
        assert_eq!(self.views.intersection(rect), rect);
        Some((rect, skip_cols, skip_rows))
    }

    fn to_layout(self, spot: Position) -> Position {
        Position::new(
            spot.x.saturating_add(self.offset_x),
            spot.y.saturating_add(self.offset_y),
        )
    }

    fn bottom_border_outer(self, outer_layout: Rect) -> Option<Rect> {
        let (shown, _, _) = self.clip_rect(outer_layout)?;
        let bottom = outer_layout.bottom().checked_sub(1)?;
        let vis_bottom = self.offset_y.saturating_add(self.views.height);
        if bottom < self.offset_y || bottom >= vis_bottom {
            return None;
        }
        let left_visible = outer_layout.left() >= self.offset_x;
        let right_visible = outer_layout.right() <= self.offset_x.saturating_add(self.views.width);
        let x = if left_visible {
            shown.x
        } else {
            shown.x.saturating_sub(1)
        };
        let right = if right_visible {
            shown.right()
        } else {
            shown.right().saturating_add(1)
        };
        Some(Rect::new(x, shown.y, right.saturating_sub(x), shown.height))
    }
}

fn axis_offset(layout: u16, viewport: u16, view_start: u16, cursor: Option<u16>) -> u16 {
    if viewport == 0 || layout <= viewport {
        return 0;
    }
    let max_offset = layout - viewport;
    let mut offset = view_start.min(max_offset);
    if let Some(at) = cursor {
        if at < offset {
            offset = at;
        } else if at >= offset.saturating_add(viewport) {
            offset = at.saturating_sub(viewport - 1);
        }
    }
    let offset = offset.min(max_offset);
    assert!(offset <= max_offset);
    if let Some(at) = cursor
        && at < layout
    {
        assert!(at >= offset);
        assert!(at < offset.saturating_add(viewport));
    }
    offset
}

fn clamped_in(seen: Rect, spot: Position) -> Position {
    assert!(!seen.is_empty(), "a spot is clamped into a drawn area");
    let column = spot.x.clamp(seen.left(), seen.right() - 1);
    let row = spot.y.clamp(seen.top(), seen.bottom() - 1);
    Position::new(column - seen.x, row - seen.y)
}

fn placed_rect(rect: Placed) -> Rect {
    Rect::new(rect.column, rect.row, rect.columns, rect.rows)
}

fn takes_size_event(event: &typed::Event) -> bool {
    match event {
        typed::Event::Paste(_) => true,
        typed::Event::Key(key) => {
            matches!(
                api::Press::try_from(key.press),
                Ok(api::Press::Down | api::Press::Repeat)
            ) && !is_modifier_only_key(key)
        }
        typed::Event::Focus(_) | typed::Event::Mouse(_) | typed::Event::Scroll(_) => false,
    }
}

fn is_modifier_only_key(key: &api::Key) -> bool {
    use api::Named;
    let Some(api::key::Key::Named(named)) = key.key else {
        return false;
    };
    matches!(
        Named::try_from(named),
        Ok(Named::ShiftLeft
            | Named::ShiftRight
            | Named::CtrlLeft
            | Named::CtrlRight
            | Named::AltLeft
            | Named::AltRight
            | Named::SuperLeft
            | Named::SuperRight)
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VisualExitOutcome {
    cleared: bool,
    scroll_to_bottom: Option<TerminalKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadPlan<'a> {
    ScreenOnly,
    Paged { socket: &'a Path, stale: StaleRead },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaleRead {
    Refuse,
    ReadScreen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GoPrefix {
    #[default]
    Idle,
    Pending,
}

enum VisualInput {
    Idle,
    Searching(SingleLine<SEARCH_QUERY_BYTES_MAX>),
    Flashing(TextFlash),
}

struct VisualSession {
    terminal: TerminalKey,
    cursor: VisualCursor,
    pending_scroll: Option<PendingScroll>,
    input: VisualInput,
    cache_generation: u64,
    pending_read: Option<u64>,
    worker: Option<VisualReadWorker>,
}

impl VisualSession {
    fn open(terminal: TerminalKey, screen: &Screen) -> Self {
        let viewport = Viewport::of_screen(screen);
        let at = screen
            .cursor()
            .map(|cursor| ScreenPos::new(cursor.row, cursor.column));
        let session = Self {
            terminal,
            cursor: VisualCursor::enter(viewport, at),
            pending_scroll: None,
            input: VisualInput::Idle,
            cache_generation: 0,
            pending_read: None,
            worker: None,
        };
        assert!(!session.is_selecting());
        assert!(!session.is_typing());
        assert_eq!(session.cursor.viewport(), viewport);
        session
    }

    fn is_selecting(&self) -> bool {
        self.cursor.selection().is_some()
    }

    fn is_typing(&self) -> bool {
        matches!(
            self.input,
            VisualInput::Searching(_) | VisualInput::Flashing(_)
        )
    }

    fn invalidate_pages(&mut self) {
        self.cache_generation = self.cache_generation.wrapping_add(1);
    }

    fn cancel_pending_read(&mut self) -> bool {
        let had = self.pending_read.take().is_some();
        if had && let Some(worker) = &self.worker {
            worker.cancel(next_visual_read_id());
        }
        had
    }

    fn dispatch_read(
        &mut self,
        number: u64,
        events: &Events,
        socket: &Path,
        screen: &Screen,
        stale: StaleRead,
        op: VisualReadOp,
    ) {
        let request_id = next_visual_read_id();
        self.pending_read = Some(request_id);
        let worker = self.worker.get_or_insert_with(|| {
            VisualReadWorker::spawn(number, self.terminal, events.to_loop())
        });
        worker.submit(VisualReadRequest {
            id: request_id,
            socket: socket.to_path_buf(),
            cursor: self.cursor.clone(),
            screen: ScreenSnapshot::from_screen(screen),
            stale,
            cache_generation: self.cache_generation,
            op,
        });
    }

    fn commit(
        &mut self,
        found: Result<ReadFound, String>,
    ) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        match found {
            Ok(ReadFound::Move(moved)) => {
                let scroll = moved
                    .and_then(|moved| self.note_scroll(moved))
                    .map(|scroll| (self.terminal, scroll));
                (VisualKeyed::Changed, scroll)
            }
            Ok(ReadFound::Yank(Some(text))) => {
                self.cursor.clear_selection();
                assert!(!self.is_selecting());
                let keyed = match Excerpt::of(text) {
                    Some(excerpt) => VisualKeyed::Copied(excerpt),
                    None => VisualKeyed::NothingToCopy,
                };
                (keyed, None)
            }
            Ok(ReadFound::Yank(None)) => (VisualKeyed::Ignored, None),
            Err(why) => (VisualKeyed::Note(why), None),
        }
    }

    fn cancel_input(&mut self) -> bool {
        let cancelled_read = self.cancel_pending_read();
        if matches!(self.input, VisualInput::Idle) {
            return cancelled_read;
        }
        self.input = VisualInput::Idle;
        assert!(!self.is_typing());
        true
    }

    fn on_frame(&mut self, screen: &Screen, applied: Applied, previous_back: Option<u32>) {
        let screen_viewport = Viewport::of_screen(screen);
        if applied == Applied::Resized || screen_viewport.size() != self.cursor.viewport().size() {
            self.pending_scroll = None;
            self.invalidate_pages();
            let _ = self.cancel_pending_read();
            if matches!(self.input, VisualInput::Flashing(_)) {
                self.input = VisualInput::Idle;
            }
            self.cursor.sync_viewport(screen_viewport);
            assert_eq!(self.cursor.viewport(), screen_viewport);
            assert!(self.pending_scroll.is_none());
            return;
        }
        let cursor_viewport = self.cursor.viewport();
        let content_mutated_in_place =
            applied == Applied::Kept && previous_back == Some(screen_viewport.scrolled_back());
        let shows_live_rows = screen_viewport.viewport_bottom() >= screen_viewport.scrollback();
        if screen_viewport.scrollback() != cursor_viewport.scrollback()
            || content_mutated_in_place
            || shows_live_rows
        {
            self.invalidate_pages();
        }
        if screen_viewport.scrollback() < cursor_viewport.scrollback() {
            self.pending_scroll = None;
            self.cursor.sync_viewport(screen_viewport);
        } else if let Some(pending) = self.pending_scroll {
            let arrived_back = screen_viewport.scrolled_back();
            let landed = if pending.target_back == 0 {
                arrived_back == 0
            } else {
                let scrollback_growth = screen_viewport
                    .scrollback()
                    .saturating_sub(cursor_viewport.scrollback());
                let expected_back = pending
                    .target_back
                    .saturating_add(scrollback_growth)
                    .min(screen_viewport.scrollback());
                arrived_back == pending.target_back || arrived_back == expected_back
            };
            if landed {
                self.pending_scroll = None;
                self.cursor.sync_viewport(screen_viewport);
            } else if let Some(next_remaining) = pending.frames_remaining.decrement() {
                self.pending_scroll = Some(PendingScroll {
                    target_back: pending.target_back,
                    frames_remaining: next_remaining,
                });
            } else {
                self.pending_scroll = None;
                self.cursor.sync_viewport(screen_viewport);
            }
        } else {
            self.cursor.sync_viewport(screen_viewport);
        }
        if let VisualInput::Flashing(flash) = &self.input
            && !flash.matches_screen(screen)
        {
            self.input = VisualInput::Idle;
        }
        if self.pending_scroll.is_none() {
            assert_eq!(self.cursor.viewport(), screen_viewport);
        }
    }

    fn note_scroll(&mut self, outcome: MoveOutcome) -> Option<api::Scroll> {
        let scroll = outcome.scroll()?;
        assert_eq!(
            scroll.scrolled_back(),
            self.cursor.viewport().scrolled_back()
        );
        assert!(scroll.scrolled_back() <= self.cursor.viewport().scrollback());
        self.pending_scroll = Some(PendingScroll {
            target_back: scroll.scrolled_back(),
            frames_remaining: PendingFrames::MAX,
        });
        Some(scroll.event())
    }

    fn visual_selection(&self) -> Option<visual::Selection> {
        self.cursor.selection()
    }

    fn typed_column(&self) -> Option<u16> {
        let column = match &self.input {
            VisualInput::Idle => return None,
            VisualInput::Searching(query) => " /".width() + query.as_str().width(),
            VisualInput::Flashing(flash) => " S:".width() + flash.typed().width(),
        };
        Some(u16::try_from(column).unwrap_or(u16::MAX))
    }

    fn draw_overlay(
        &self,
        buffer: &mut Buffer,
        bounds: OverlayBounds,
        pending_go: bool,
    ) -> Option<crate::cursor::CursorPlacement> {
        assert_eq!(
            buffer.area.intersection(bounds.screen),
            bounds.screen,
            "visual overlay screen area lies inside the buffer"
        );
        assert_eq!(
            buffer.area.intersection(bounds.views),
            bounds.views,
            "visual overlay views area lies inside the buffer"
        );
        assert!(
            !(pending_go && self.is_typing()),
            "pending g cannot coexist with visual search or flash"
        );
        let cursor_cell = visual::draw_cursor_cell_cropped(
            buffer,
            bounds.screen,
            self.cursor.screen_pos(),
            bounds.skip_columns,
            bounds.skip_rows,
            self.is_selecting(),
        );
        if let VisualInput::Flashing(flash) = &self.input {
            visual::draw_text_flash_cropped(
                buffer,
                bounds.screen,
                flash,
                bounds.skip_columns,
                bounds.skip_rows,
            );
        }
        let prompt: Option<Cow<'static, str>> = match &self.input {
            VisualInput::Idle => pending_go.then_some(Cow::Borrowed(" g… ")),
            VisualInput::Searching(query) => Some(Cow::Owned(format!(" /{} ", query.as_str()))),
            VisualInput::Flashing(flash) => {
                let typed = flash.typed();
                if typed.is_empty() {
                    Some(Cow::Borrowed(" S: type 1-2 chars "))
                } else if let Some(lead) = flash.lead() {
                    Some(Cow::Owned(format!(" S:{typed} [{lead}] ")))
                } else if !flash.has_matches() {
                    Some(Cow::Owned(format!(" S:{typed} (no match) ")))
                } else {
                    Some(Cow::Owned(format!(" S:{typed} ")))
                }
            }
        };
        let viewport = self.cursor.viewport();
        let scroll = (viewport.scrolled_back() > 0)
            .then(|| format!(" [{}/{}] ", viewport.scrolled_back(), viewport.scrollback()));
        let mut prompt_area = None;
        if (prompt.is_some() || scroll.is_some())
            && let Some(outer) = bounds.border_outer
        {
            prompt_area = visual::draw_border_status(
                buffer,
                BorderBounds {
                    views: bounds.views,
                    outer,
                },
                BorderStatus {
                    left_prompt: prompt.as_deref(),
                    right_scroll: scroll.as_deref(),
                },
            );
        }
        let typing = self.typed_column().zip(prompt_area);
        typing
            .and_then(|(column, prompt_area)| {
                crate::cursor::CursorPlacement::text_input_at(prompt_area, 0, column)
            })
            .or_else(|| crate::cursor::CursorPlacement::navigation_row(cursor_cell?, bounds.screen))
    }
}

struct Layout {
    worktree: WorktreeId,
    runs_in: Option<TerminalKey>,
    laid: Option<Laid>,
    awaiting: Option<WaitingFor>,
    viewport: Option<(u16, u16)>,
    take_size_asked: bool,
    screens: BTreeMap<TerminalKey, Screen>,
    reviews: BTreeMap<ViewId, ReviewPane>,
    findings: BTreeMap<ViewId, FindingsPane>,
    dashboards: BTreeMap<ViewId, DashboardPane>,
    files: BTreeMap<ViewId, FilePane>,
    boards: BTreeMap<ViewId, BoardPane>,
    pointer: Pointer,
    visual: Option<VisualSession>,
    go_prefix: GoPrefix,
    worktree_tabs: Option<WorktreeTabs>,
    titles: BTreeMap<ViewId, String>,
    closing: Closing,
    unsent: Unsent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusedKind {
    Terminal(ViewId),
    AwaitingTerminal,
    AwaitingNonTerminal,
    Welcome,
    Review { searching: bool },
    Findings { capturing: bool },
    Dashboard,
    File { capturing: bool },
    Board,
    Sleeping,
    Unlaid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitingFor {
    Focus(AskNumber),
    NonTerminal(AskNumber),
    Step { ask: AskNumber, step: NonZeroU64 },
}

impl WaitingFor {
    fn ask(self) -> AskNumber {
        match self {
            WaitingFor::Focus(ask)
            | WaitingFor::NonTerminal(ask)
            | WaitingFor::Step { ask, .. } => ask,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeHeard {
    Ignored,
    Stayed,
    Crosses(Across),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaidOut {
    Ignored,
    Shown,
    Emptied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AimFocus {
    Awaiting(AskNumber),
    Unlaid,
    View(ViewId),
    Terminal(ViewId, TerminalKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Aim {
    worktree: WorktreeId,
    focus: AimFocus,
}

impl Aim {
    fn reaches(self, now: Aim) -> bool {
        if self.worktree != now.worktree {
            return false;
        }
        match (self.focus, now.focus) {
            (AimFocus::Awaiting(asked), AimFocus::Awaiting(current)) => asked == current,
            (AimFocus::Unlaid, AimFocus::Awaiting(_))
            | (
                AimFocus::Awaiting(_) | AimFocus::Unlaid,
                AimFocus::Unlaid | AimFocus::View(_) | AimFocus::Terminal(..),
            ) => true,
            (AimFocus::View(before), AimFocus::View(now) | AimFocus::Terminal(now, _)) => {
                before == now
            }
            (AimFocus::Terminal(before, had), AimFocus::Terminal(now, has)) => {
                before == now && had == has
            }
            (
                AimFocus::View(_) | AimFocus::Terminal(..),
                AimFocus::Awaiting(_) | AimFocus::Unlaid,
            )
            | (AimFocus::Terminal(..), AimFocus::View(_)) => false,
        }
    }
}

struct Unsent {
    aim: Aim,
    held: Held,
}

enum Held {
    Nothing,
    Kept(Kept),
    Dropping,
}

struct Kept {
    since: Instant,
    events: VecDeque<typed::Event>,
    dropped: bool,
}

impl Unsent {
    fn new(aim: Aim) -> Unsent {
        Unsent {
            aim,
            held: Held::Nothing,
        }
    }

    fn aim_at(&mut self, aim: Aim, now: Instant) {
        let moved = !self.aim.reaches(aim);
        self.aim = aim;
        if moved {
            if let Held::Kept(kept) = std::mem::replace(&mut self.held, Held::Nothing) {
                let count = kept.events.len();
                let dropped = format!("lune drops {count} events kept for a terminal yet to come");
                log::say(&format!(
                    "{dropped}: typed for a terminal no longer focused"
                ));
            }
            return;
        }
        let Held::Kept(kept) = &self.held else {
            return;
        };
        if now.saturating_duration_since(kept.since) <= UNSENT_FOR {
            return;
        }
        let count = kept.events.len();
        self.held = Held::Dropping;
        let dropped = format!("lune drops {count} events kept for a terminal yet to come");
        let after = "and what is typed after them till a terminal takes it";
        log::say(&format!(
            "{dropped}: typed over {UNSENT_FOR:?} ago, {after}"
        ));
    }

    fn keep(&mut self, aim: Aim, event: typed::Event, now: Instant) {
        self.aim_at(aim, now);
        let kept = match &mut self.held {
            Held::Nothing => {
                let events = VecDeque::from([event]);
                self.held = Held::Kept(Kept {
                    since: now,
                    events,
                    dropped: false,
                });
                return;
            }
            Held::Kept(kept) => kept,
            Held::Dropping => return,
        };
        if kept.events.len() < UNSENT_MAX {
            kept.events.push_back(event);
            assert!(kept.events.len() <= UNSENT_MAX);
            return;
        }
        if !kept.dropped {
            let most = format!("lune keeps at most {UNSENT_MAX} events for a terminal yet to come");
            log::say(&format!("{most}: later input dropped"));
        }
        kept.dropped = true;
    }

    fn drop_kept(&mut self, aim: Aim, why: &str, now: Instant) {
        if let Held::Kept(kept) = std::mem::replace(&mut self.held, Held::Nothing) {
            let count = kept.events.len();
            let dropped = format!("lune drops {count} events kept for a terminal yet to come");
            log::say(&format!("{dropped}: {why}"));
        }
        self.aim_at(aim, now);
        assert_eq!(self.aim, aim, "dropped wait aims at the current layout");
        assert!(
            matches!(self.held, Held::Nothing),
            "dropped wait keeps no events"
        );
    }

    fn clear(&mut self) {
        self.held = Held::Nothing;
    }

    fn take(&mut self) -> VecDeque<typed::Event> {
        match std::mem::replace(&mut self.held, Held::Nothing) {
            Held::Kept(kept) => kept.events,
            Held::Nothing | Held::Dropping => VecDeque::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Typing {
    Into(TerminalKey),
    Later,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeStanding {
    Owned,
    Foreign(ForeignSize),
    Untold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closing {
    Unarmed,
    Armed { view: ViewId, input: u64 },
    Closed,
}

fn awaited_reached(awaiting: Option<WaitingFor>, heard: Echoed) -> bool {
    match (awaiting, heard) {
        (None, _) => false,
        (Some(_), Echoed::Unnumbered) => true,
        (Some(waiting), Echoed::Through(heard)) => heard >= waiting.ask(),
    }
}

impl Layout {
    fn new(worktree: WorktreeId, runs_in: Option<TerminalKey>) -> Layout {
        Layout {
            worktree,
            runs_in,
            laid: None,
            awaiting: None,
            viewport: None,
            take_size_asked: false,
            screens: BTreeMap::new(),
            reviews: BTreeMap::new(),
            findings: BTreeMap::new(),
            dashboards: BTreeMap::new(),
            files: BTreeMap::new(),
            boards: BTreeMap::new(),
            pointer: Pointer::Free,
            visual: None,
            go_prefix: GoPrefix::Idle,
            worktree_tabs: None,
            titles: BTreeMap::new(),
            closing: Closing::Unarmed,
            unsent: Unsent::new(Aim {
                worktree,
                focus: AimFocus::Unlaid,
            }),
        }
    }

    fn laid(&self) -> Option<&Laid> {
        self.laid.as_ref()
    }

    fn runs_in_layout(&self) -> bool {
        self.runs_in
            .is_some_and(|key| self.laid().is_some_and(|laid| laid.keys().contains(&key)))
    }

    fn size_standing(&self) -> SizeStanding {
        match self.laid().map(Laid::size_ownership) {
            Some(SizeOwnership::Owned) => SizeStanding::Owned,
            Some(SizeOwnership::Other) => SizeStanding::Foreign(if self.runs_in_layout() {
                ForeignSize::InTerminal
            } else {
                ForeignSize::CanTake {
                    can_type: matches!(self.laid_typing(), Typing::Into(_)),
                }
            }),
            Some(SizeOwnership::Unknown) | None => SizeStanding::Untold,
        }
    }

    fn foreign_size(&self) -> Option<ForeignSize> {
        match self.size_standing() {
            SizeStanding::Foreign(foreign) => Some(foreign),
            SizeStanding::Owned | SizeStanding::Untold => None,
        }
    }

    fn needs_take_size(&self) -> bool {
        self.foreign_size().is_some_and(ForeignSize::can_take) && !self.take_size_asked
    }

    fn crop(&self, views: Rect) -> ViewportCrop {
        let Some(laid) = self.laid() else {
            return ViewportCrop {
                views,
                offset_x: 0,
                offset_y: 0,
            };
        };
        let (layout_cols, layout_rows) = laid.size().get();
        let (view_start_x, view_start_y, cursor_x, cursor_y) = match laid.focused_at() {
            Some((view, placed)) => {
                let cursor = match &view.found {
                    Found::Key { key, .. } if Some(*key) != self.runs_in => {
                        let screen_pos = self
                            .active_visual()
                            .filter(|visual| visual.terminal == *key)
                            .map(|visual| {
                                let at = visual.cursor.screen_pos();
                                (at.column, at.row)
                            })
                            .or_else(|| {
                                self.screens
                                    .get(key)
                                    .and_then(Screen::cursor)
                                    .map(|cursor| (cursor.column, cursor.row))
                            });
                        screen_pos.map(|(col, row)| {
                            let inner = screen_rect(placed_rect(placed));
                            (
                                inner.x + col.min(inner.width.saturating_sub(1)),
                                inner.y + row.min(inner.height.saturating_sub(1)),
                            )
                        })
                    }
                    _ => None,
                };
                (
                    placed.column,
                    placed.row,
                    cursor.map(|(x, _)| x),
                    cursor.map(|(_, y)| y),
                )
            }
            None => (0, 0, None, None),
        };
        ViewportCrop {
            views,
            offset_x: axis_offset(layout_cols, views.width, view_start_x, cursor_x),
            offset_y: axis_offset(layout_rows, views.height, view_start_y, cursor_y),
        }
    }

    fn viewport_crop(&self, fallback_width: Option<u16>) -> ViewportCrop {
        if let Some((width, height)) = self.viewport {
            self.crop(Rect::new(0, 0, width, height))
        } else {
            let views = self.laid().map_or(Rect::default(), |laid| {
                let (cols, rows) = laid.size().get();
                Rect::new(0, 0, fallback_width.unwrap_or(cols), rows)
            });
            ViewportCrop {
                views,
                offset_x: 0,
                offset_y: 0,
            }
        }
    }

    fn focused(&self) -> Option<ViewId> {
        self.laid()?.focused().map(|view| view.id)
    }

    fn arranged(&self) -> Option<(Grouped, Option<luned::api::Version>)> {
        let laid = self.laid()?;
        laid.shows()?;
        let grouped = Grouped::of_tabs(laid.tabs().iter().map(|tab| tab.views.len()))?;
        Some((grouped, laid.version()))
    }

    fn welcomes(&self) -> bool {
        self.awaiting.is_none()
            && self
                .laid()
                .and_then(Laid::focused)
                .is_some_and(|view| view.found == Found::Welcome)
    }

    fn reviews(&self) -> bool {
        self.awaiting.is_none()
            && self
                .laid()
                .and_then(Laid::focused)
                .is_some_and(|view| view.found == Found::Review)
    }

    fn showing_findings(&self) -> bool {
        self.awaiting.is_none()
            && self
                .laid()
                .and_then(Laid::focused)
                .is_some_and(|view| view.found == Found::Findings)
    }

    fn showing_dashboard(&self) -> bool {
        self.awaiting.is_none()
            && self
                .laid()
                .and_then(Laid::focused)
                .is_some_and(|view| view.found == Found::Dashboard)
    }

    fn showing_file(&self) -> bool {
        self.awaiting.is_none()
            && self
                .laid()
                .and_then(Laid::focused)
                .is_some_and(|view| matches!(view.found, Found::File(_)))
    }

    fn showing_board(&self) -> bool {
        self.awaiting.is_none()
            && self
                .laid()
                .and_then(Laid::focused)
                .is_some_and(|view| view.found == Found::Board)
    }

    fn has_review(&self) -> bool {
        !self.reviews.is_empty()
    }

    fn has_findings(&self) -> bool {
        !self.findings.is_empty()
    }

    fn review_needs_load(&self) -> bool {
        self.reviews.values().any(ReviewPane::is_loading)
    }

    fn review_searching(&self) -> bool {
        matches!(
            self.focused_kind(),
            FocusedKind::Review { searching: true }
                | FocusedKind::Findings { capturing: true }
                | FocusedKind::File { capturing: true }
        )
    }

    fn focused_kind(&self) -> FocusedKind {
        match self.awaiting {
            Some(WaitingFor::NonTerminal(_)) => return FocusedKind::AwaitingNonTerminal,
            Some(WaitingFor::Focus(_) | WaitingFor::Step { .. }) => {
                return FocusedKind::AwaitingTerminal;
            }
            None => {}
        }
        let Some(view) = self.laid().and_then(Laid::focused) else {
            return FocusedKind::Unlaid;
        };
        match &view.found {
            Found::Key { .. } | Found::Lost | Found::Looking => FocusedKind::Terminal(view.id),
            Found::Sleeping { .. } => FocusedKind::Sleeping,
            Found::Welcome => FocusedKind::Welcome,
            Found::Review => FocusedKind::Review {
                searching: self
                    .reviews
                    .get(&view.id)
                    .is_some_and(ReviewPane::is_capturing_keys),
            },
            Found::Findings => FocusedKind::Findings {
                capturing: self
                    .findings
                    .get(&view.id)
                    .is_some_and(FindingsPane::is_capturing_keys),
            },
            Found::Dashboard => FocusedKind::Dashboard,
            Found::File(_) => FocusedKind::File {
                capturing: self
                    .files
                    .get(&view.id)
                    .is_some_and(FilePane::is_capturing_keys),
            },
            Found::Board => FocusedKind::Board,
        }
    }

    fn closes(
        &mut self,
        key: &KeyEvent,
        input: u64,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<ViewId> {
        assert!(
            matches!(
                self.focused_kind(),
                FocusedKind::Welcome
                    | FocusedKind::Review { .. }
                    | FocusedKind::Findings { .. }
                    | FocusedKind::Dashboard
                    | FocusedKind::File { .. }
                    | FocusedKind::Board
                    | FocusedKind::Sleeping
            ),
            "only a focused view without a running terminal handles d d"
        );
        let focused = self.focused().expect("the view handling d d is focused");
        let closing = std::mem::replace(&mut self.closing, Closing::Unarmed);
        if key.kind != KeyEventKind::Press {
            return None;
        }
        let leads = PaneKey::of(key, shortcuts) == PaneKey::Shortcut(CLOSE);
        let follows = leads || (key.modifiers.is_empty() && key.code == KeyCode::Char(CLOSE));
        let next = |armed: u64| armed.checked_add(1) == Some(input);
        let twice =
            matches!(closing, Closing::Armed { view, input } if view == focused && next(input));
        if twice && follows {
            self.closing = Closing::Closed;
            return Some(focused);
        }
        if leads {
            self.closing = Closing::Armed {
                view: focused,
                input,
            };
        }
        None
    }

    fn disarm_close(&mut self) {
        if matches!(self.closing, Closing::Armed { .. }) {
            self.closing = Closing::Unarmed;
        }
    }

    fn held_after_close(&mut self, key: &KeyEvent) -> bool {
        if self.closing != Closing::Closed {
            return false;
        }
        let held = key.kind == KeyEventKind::Repeat && key.code == KeyCode::Char(CLOSE);
        if !held {
            self.closing = Closing::Unarmed;
        }
        held
    }

    fn focused_key(&self) -> Option<TerminalKey> {
        match self.typing() {
            Typing::Into(key) => Some(key),
            Typing::Later | Typing::Never => None,
        }
    }

    fn laid_focused_terminal(&self) -> Option<TerminalKey> {
        let key = self.laid()?.focused()?.key()?;
        (Some(key) != self.runs_in).then_some(key)
    }

    fn phone_held_size(&self, view: &View) -> Option<Size> {
        match view.found {
            Found::Key { key, phone_size } if Some(key) != self.runs_in => phone_size,
            Found::Key { .. }
            | Found::Lost
            | Found::Looking
            | Found::Sleeping { .. }
            | Found::Welcome
            | Found::Review
            | Found::Findings
            | Found::Dashboard
            | Found::File(_)
            | Found::Board => None,
        }
    }

    fn phone_controlled(&self) -> Option<ViewId> {
        if self.awaiting.is_some() {
            return None;
        }
        let focused = self.laid().and_then(Laid::focused)?;
        self.phone_held_size(focused).map(|_| focused.id)
    }

    fn typing(&self) -> Typing {
        if self.awaiting.is_some() {
            return Typing::Later;
        }
        self.laid_typing()
    }

    fn laid_typing(&self) -> Typing {
        let Some(focused) = self.laid().and_then(Laid::focused) else {
            return Typing::Later;
        };
        match &focused.found {
            Found::Key {
                key,
                phone_size: None,
            } if Some(*key) != self.runs_in => Typing::Into(*key),
            Found::Looking => Typing::Later,
            Found::Key { .. }
            | Found::Lost
            | Found::Sleeping { .. }
            | Found::Welcome
            | Found::Review
            | Found::Findings
            | Found::Dashboard
            | Found::File(_)
            | Found::Board => Typing::Never,
        }
    }

    fn aim(&self) -> Aim {
        let focus = match self.awaiting {
            Some(waiting) => AimFocus::Awaiting(waiting.ask()),
            None => match self.laid().and_then(Laid::focused) {
                None => AimFocus::Unlaid,
                Some(view) => match view.key() {
                    Some(key) => AimFocus::Terminal(view.id, key),
                    None => AimFocus::View(view.id),
                },
            },
        };
        Aim {
            worktree: self.worktree,
            focus,
        }
    }

    fn await_focus(&mut self, waiting: WaitingFor, now: Instant) {
        let asked = waiting.ask();
        assert!(
            asked > AskNumber::HELLO,
            "awaited focus asks come after hello"
        );
        if let Some(before) = self.awaiting {
            assert!(
                asked > before.ask(),
                "awaited focus asks climb strictly on one stream"
            );
        }
        self.awaiting = Some(waiting);
        self.visual = None;
        self.go_prefix = GoPrefix::Idle;
        let aim = self.aim();
        self.unsent.aim_at(aim, now);
        assert_eq!(
            self.unsent.aim, aim,
            "unsent input aims at the awaited focus"
        );
    }

    fn heard_laid(&mut self, heard: Echoed, now: Instant) {
        if awaited_reached(self.awaiting, heard) {
            self.awaiting = None;
            let _ = self.sync_go_prefix();
            let aim = self.aim();
            self.unsent.aim_at(aim, now);
            assert!(self.awaiting.is_none(), "reached layout clears focus wait");
            assert_eq!(self.unsent.aim, aim, "reached layout syncs unsent aim");
        }
    }

    fn heard_refused(&mut self, heard: Echoed, now: Instant) {
        if awaited_reached(self.awaiting, heard) {
            self.awaiting = None;
            let _ = self.sync_go_prefix();
            let why = copy_format(CatalogEntry::Service(ServiceState::FocusRefused)).render();
            self.drop_awaiting(&why, now);
        }
    }

    fn heard_edged(
        &mut self,
        worktree: WorktreeId,
        direction: Direction,
        step: NonZeroU64,
        heard: Echoed,
        now: Instant,
    ) -> EdgeHeard {
        if worktree != self.worktree {
            return EdgeHeard::Ignored;
        }
        let Some(waiting @ WaitingFor::Step { step: awaited, .. }) = self.awaiting else {
            return EdgeHeard::Ignored;
        };
        if step != awaited || !awaited_reached(Some(waiting), heard) {
            return EdgeHeard::Ignored;
        }
        if let Some(across) = self.edged(worktree, direction) {
            return EdgeHeard::Crosses(across);
        }
        self.stayed_at_edge(now);
        EdgeHeard::Stayed
    }

    fn stayed_at_edge(&mut self, now: Instant) {
        if matches!(self.awaiting, Some(WaitingFor::Step { .. })) {
            self.awaiting = None;
            let _ = self.sync_go_prefix();
            let aim = self.aim();
            self.unsent.aim_at(aim, now);
            assert_eq!(self.unsent.aim, aim, "staying edge syncs unsent aim");
        }
    }

    fn crossed_edge(&mut self, now: Instant) {
        if matches!(self.awaiting, Some(WaitingFor::Step { .. })) {
            self.awaiting = None;
            self.go_prefix = GoPrefix::Idle;
            self.drop_awaiting("the focus step crossed out of the layout", now);
        }
    }

    fn forget_step(&mut self, now: Instant) {
        if matches!(self.awaiting, Some(WaitingFor::Step { .. })) {
            self.awaiting = None;
            self.go_prefix = GoPrefix::Idle;
            self.drop_awaiting("focus left the terminal before the step answered", now);
        }
    }

    fn stream_lost(&mut self, now: Instant) {
        self.go_prefix = GoPrefix::Idle;
        self.take_size_asked = false;
        if self.awaiting.take().is_some() {
            let why = copy_format(CatalogEntry::Service(ServiceState::ConnectionLost)).render();
            self.drop_awaiting(&why, now);
        }
    }

    fn drop_awaiting(&mut self, why: &str, now: Instant) {
        assert!(
            self.awaiting.is_none(),
            "only a finished wait drops kept events"
        );
        let aim = self.aim();
        self.unsent.drop_kept(aim, why, now);
    }

    fn keep_unsent(&mut self, event: typed::Event, now: Instant) {
        let aim = self.aim();
        self.unsent.keep(aim, event, now);
    }

    fn take_unsent<V>(
        &mut self,
        viewer: Option<V>,
        now: Instant,
    ) -> Option<(V, TerminalKey, VecDeque<typed::Event>)> {
        let aim = self.aim();
        self.unsent.aim_at(aim, now);
        let key = match self.typing() {
            Typing::Into(key) => key,
            Typing::Later => return None,
            Typing::Never => {
                self.unsent.clear();
                return None;
            }
        };
        assert_ne!(
            Some(key),
            self.runs_in,
            "lune types nothing into its own terminal"
        );
        let viewer = viewer?;
        Some((viewer, key, self.unsent.take()))
    }

    fn go(&mut self, worktree: WorktreeId, now: Instant) {
        self.worktree = worktree;
        self.laid = None;
        self.awaiting = None;
        self.take_size_asked = false;
        self.screens.clear();
        self.reviews.clear();
        self.pointer = Pointer::Free;
        self.visual = None;
        self.go_prefix = GoPrefix::Idle;
        self.unsent
            .drop_kept(self.aim(), "lune left the worktree it typed into", now);
    }

    fn left(&mut self, worktree: WorktreeId, now: Instant) -> bool {
        if worktree != self.worktree {
            return false;
        }
        self.go(worktree, now);
        assert!(
            self.wanted().is_empty(),
            "a worktree gone shows no terminal"
        );
        true
    }

    fn followed(&mut self, laid: &Laid, now: Instant) -> bool {
        let arrived = self.laid.is_some();
        let follows = arrived && laid.worktree() != self.worktree;
        if follows {
            self.worktree = laid.worktree();
            self.laid = None;
            self.take_size_asked = false;
            self.reviews.clear();
            self.pointer = Pointer::Free;
            self.visual = None;
            self.go_prefix = GoPrefix::Idle;
            self.unsent.drop_kept(
                self.aim(),
                "lune followed a terminal to another worktree",
                now,
            );
        }
        follows
    }

    fn laid_out(&mut self, laid: Laid) -> LaidOut {
        if laid.worktree() != self.worktree {
            return LaidOut::Ignored;
        }
        self.take_size_asked = false;
        let focused_changed = self.focused() != laid.focused().map(|view| view.id);
        if focused_changed
            || laid
                .focused()
                .is_some_and(|view| self.phone_held_size(view).is_some())
        {
            self.pointer = Pointer::Free;
            self.visual = None;
            self.disarm_close();
        }
        let empty = laid.is_empty();
        let review_ids: BTreeSet<ViewId> = laid
            .views()
            .filter(|view| view.found == Found::Review)
            .map(|view| view.id)
            .collect();
        self.reviews.retain(|id, _| review_ids.contains(id));
        for id in review_ids {
            self.reviews.entry(id).or_insert_with(ReviewPane::loading);
        }
        let findings_ids: BTreeSet<ViewId> = laid
            .views()
            .filter(|view| view.found == Found::Findings)
            .map(|view| view.id)
            .collect();
        self.findings.retain(|id, _| findings_ids.contains(id));
        for id in findings_ids {
            self.findings.entry(id).or_insert_with(FindingsPane::empty);
        }
        let dashboard_ids: BTreeSet<ViewId> = laid
            .views()
            .filter(|view| view.found == Found::Dashboard)
            .map(|view| view.id)
            .collect();
        self.dashboards.retain(|id, _| dashboard_ids.contains(id));
        for id in dashboard_ids {
            self.dashboards.entry(id).or_default();
        }
        let file_paths: BTreeMap<ViewId, RelativePath> = laid
            .views()
            .filter_map(|view| match &view.found {
                Found::File(path) => Some((view.id, path.clone())),
                _ => None,
            })
            .collect();
        self.files.retain(|id, _| file_paths.contains_key(id));
        for (id, path) in file_paths {
            self.files.entry(id).or_insert_with(|| FilePane::new(path));
        }
        let board_ids: BTreeSet<ViewId> = laid
            .views()
            .filter(|view| view.found == Found::Board)
            .map(|view| view.id)
            .collect();
        self.boards.retain(|id, _| board_ids.contains(id));
        for id in board_ids {
            self.boards.entry(id).or_default();
        }
        self.laid = Some(laid);
        let wanted = self.wanted();
        self.screens.retain(|key, _| wanted.contains(key));
        if self.visual.as_ref().is_some_and(|visual| {
            self.focused_key() != Some(visual.terminal)
                || !self.screens.contains_key(&visual.terminal)
        }) {
            self.visual = None;
        }
        let focused_terminal = self
            .laid
            .as_ref()
            .and_then(Laid::focused)
            .is_some_and(|view| {
                matches!(view.found, Found::Key { .. } | Found::Lost | Found::Looking)
            });
        if focused_terminal {
            self.disarm_close();
        }
        if !focused_terminal || (focused_changed && self.awaiting.is_none()) {
            self.go_prefix = GoPrefix::Idle;
        }
        if empty {
            LaidOut::Emptied
        } else {
            LaidOut::Shown
        }
    }

    fn wanted(&self) -> BTreeSet<TerminalKey> {
        let mut keys = self.laid().map_or_default(Laid::drawn_keys);
        if let Some(runs_in) = self.runs_in {
            keys.remove(&runs_in);
        }
        keys
    }

    fn framed(&mut self, frame: Frame) -> Result<bool, String> {
        let key = frame.terminal();
        if !self.wanted().contains(&key) {
            return Ok(false);
        }
        let previous_back = self
            .screens
            .get(&key)
            .map(|screen| screen.scrollback_state().back());
        let applied = Screen::apply(&mut self.screens, frame)?;
        if applied == Applied::Resized && self.focused_key() == Some(key) {
            self.pointer = self.pointer.unselected();
        }
        if let Some(visual) = &mut self.visual
            && visual.terminal == key
            && let Some(screen) = self.screens.get(&key)
        {
            visual.on_frame(screen, applied, previous_back);
        }
        Ok(applied.changed())
    }

    fn active_visual(&self) -> Option<&VisualSession> {
        let visual = self.visual.as_ref()?;
        (self.focused_key() == Some(visual.terminal)).then_some(visual)
    }

    fn ensure_active_visual(&mut self) -> Option<(&mut VisualSession, &Screen)> {
        let key = self.focused_key()?;
        let screen = self.screens.get(&key)?;
        if self
            .visual
            .as_ref()
            .is_some_and(|visual| visual.terminal != key)
        {
            self.visual = None;
        }
        let visual = self.visual.get_or_insert_with(|| {
            self.pointer = self.pointer.unselected();
            VisualSession::open(key, screen)
        });
        assert_eq!(visual.terminal, key);
        Some((visual, screen))
    }

    fn accepts_go_prefix(&self) -> bool {
        matches!(
            self.focused_kind(),
            FocusedKind::Terminal(_) | FocusedKind::AwaitingTerminal
        )
    }

    fn clear_go_prefix(&mut self) -> bool {
        let had = self.go_prefix == GoPrefix::Pending;
        self.go_prefix = GoPrefix::Idle;
        had
    }

    fn sync_go_prefix(&mut self) -> bool {
        if self.accepts_go_prefix() {
            false
        } else {
            self.clear_go_prefix()
        }
    }

    fn set_visual_active(&mut self, active: bool) -> bool {
        if !active {
            let cleared_visual = self.visual.take().is_some();
            let cleared_go = self.clear_go_prefix();
            assert!(self.visual.is_none());
            assert!(!self.visual_pending_go());
            return cleared_visual || cleared_go;
        }
        let had = self.visual.as_ref().map(|visual| visual.terminal);
        if self.ensure_active_visual().is_none() {
            self.visual = None;
        }
        let cleared_go = self.sync_go_prefix();
        (self.visual.as_ref().map(|visual| visual.terminal) != had) || cleared_go
    }

    fn cancel_visual_input(&mut self) -> bool {
        let cleared_go = self.clear_go_prefix();
        let cleared_visual = self
            .visual
            .as_mut()
            .is_some_and(VisualSession::cancel_input);
        assert!(!self.visual_typing());
        assert!(!self.visual_pending_go());
        cleared_go || cleared_visual
    }

    fn exit_visual_to_bottom(&mut self, exit: VisualExit) -> VisualExitOutcome {
        let previous = self.visual.take();
        let cleared_go = self.clear_go_prefix();
        assert!(self.visual.is_none());
        assert!(!self.visual_pending_go());
        let cleared = previous.is_some() || cleared_go;
        if exit == VisualExit::KeepScroll {
            return VisualExitOutcome {
                cleared,
                scroll_to_bottom: None,
            };
        }
        let target_key = self.focused_key().or_else(|| {
            previous
                .as_ref()
                .map(|visual| visual.terminal)
                .filter(|key| self.screens.contains_key(key))
        });
        let scroll_to_bottom = target_key.and_then(|key| {
            let screen_back = self
                .screens
                .get(&key)
                .map_or(0, |screen| screen.scrollback_state().back());
            let cursor_back = previous
                .filter(|visual| visual.terminal == key)
                .map_or(0, |visual| visual.cursor.viewport().scrolled_back());
            (screen_back > 0 || cursor_back > 0).then_some(key)
        });
        VisualExitOutcome {
            cleared,
            scroll_to_bottom,
        }
    }

    fn sync_visual(&mut self, sync: VisualSync) -> VisualExitOutcome {
        match sync {
            VisualSync::Active => VisualExitOutcome {
                cleared: self.set_visual_active(true),
                scroll_to_bottom: None,
            },
            VisualSync::ActiveUnderOverlay => {
                let mut changed = self.set_visual_active(true);
                changed |= self.cancel_visual_input();
                VisualExitOutcome {
                    cleared: changed,
                    scroll_to_bottom: None,
                }
            }
            VisualSync::Inactive(exit) => self.exit_visual_to_bottom(exit),
        }
    }

    fn visual_selecting(&self) -> bool {
        self.active_visual()
            .is_some_and(VisualSession::is_selecting)
    }

    fn visual_typing(&self) -> bool {
        self.active_visual().is_some_and(VisualSession::is_typing)
    }

    fn visual_pending_go(&self) -> bool {
        self.go_prefix == GoPrefix::Pending
    }

    fn drawn(&self) -> Vec<(&View, Placed)> {
        self.laid().map_or_default(Laid::drawn)
    }

    fn drawn_tiles(&self, area: Rect) -> (Rect, DrawnTiles) {
        if area.is_empty() {
            return (Rect::default(), DrawnTiles::empty());
        }
        let bar_height = area.height.min(TAB_BAR_ROWS);
        assert!(bar_height <= area.height);
        let views = Rect {
            y: area.y + bar_height,
            height: area.height - bar_height,
            ..area
        };
        assert_eq!(views.bottom(), area.bottom());
        let Some(laid) = self.laid() else {
            return (views, DrawnTiles::empty());
        };
        let crop = self.crop(views);
        let focused = self.focused();
        let tiles: Vec<DrawnTile> = match laid.shows() {
            Some(Shows::Tiled) => laid
                .in_tab()
                .filter_map(|view| {
                    let (outer, _, _) = crop.clip_rect(placed_rect(view.rect))?;
                    Some(DrawnTile {
                        view: view.id,
                        title: self.view_title(view),
                        outer,
                        focused: Some(view.id) == focused,
                    })
                })
                .collect(),
            Some(Shows::Full) => laid
                .focused_at()
                .and_then(|(view, placed)| {
                    let (outer, _, _) = crop.clip_rect(placed_rect(placed))?;
                    Some(DrawnTile {
                        view: view.id,
                        title: self.view_title(view),
                        outer,
                        focused: true,
                    })
                })
                .into_iter()
                .collect(),
            None => Vec::new(),
        };
        (views, DrawnTiles::new(tiles))
    }

    fn focused_screen(&self) -> Option<(Rect, TerminalKey, &Screen)> {
        let (_, placed) = self.laid()?.focused_at()?;
        let inner = screen_rect(placed_rect(placed));
        if inner.is_empty() {
            return None;
        }
        let key = self.focused_key()?;
        Some((inner, key, self.screens.get(&key)?))
    }

    fn edged(&self, worktree: WorktreeId, direction: Direction) -> Option<Across> {
        if worktree != self.worktree {
            return None;
        }
        match direction {
            Direction::Left => Some(Across::Before),
            Direction::Right => Some(Across::After),
            Direction::Up | Direction::Down => None,
        }
    }

    fn worktree_tab_bar(&self, width: u16) -> WorktreeTabBar {
        if width == 0 {
            return WorktreeTabBar::default();
        }
        let Some(project) = &self.worktree_tabs else {
            return WorktreeTabBar::default();
        };
        let tabs = &project.tabs;
        let Some(active) = tabs.iter().position(|tab| tab.worktree == self.worktree) else {
            return WorktreeTabBar::default();
        };
        let badge_reserve =
            u16::try_from(OTHER_SIZE_BAR_SHORT.width()).expect("short badge fits in u16") + 1;
        let available =
            if self.foreign_size().is_some() && width >= badge_reserve + WORKTREE_TAB_MIN {
                width - badge_reserve
            } else {
                width
            };
        let window = worktree_window(tabs, active, available);
        let hidden = tabs.len() - window.len();
        let with_cue = available.saturating_sub(worktree_cue_reserve(hidden));
        let name_fits = match with_cue.saturating_sub(2 * TAB_PAD) {
            0 => false,
            1 => {
                printable(&tabs[active].name)
                    .graphemes(true)
                    .map(CellWidth::cell_width)
                    .find(|&width| width > 0)
                    == Some(1)
            }
            _ => true,
        };
        let (budget, cue) = if hidden > 0 && name_fits {
            (with_cue, Some(format!("+{hidden}")))
        } else {
            (available, None)
        };
        let shown: Vec<_> = tabs[window]
            .iter()
            .map(|tab| (tab.worktree, tab.name.as_str()))
            .collect();
        let cap = tab_columns_max(&shown, budget);
        let spans = tab_spans_capped(shown, budget, cap);
        assert_eq!(spans.len() + hidden, tabs.len());
        assert!(spans.iter().any(|span| span.id == self.worktree));
        let bar = WorktreeTabBar { spans, cue };
        assert!(bar.occupied() <= available);
        bar
    }

    fn bar_holder(&self) -> Option<(&View, Placed)> {
        let laid = self.laid().filter(|laid| laid.tabs().len() > 1)?;
        match laid.shows()? {
            Shows::Full => laid.focused_at(),
            Shows::Tiled => laid
                .in_tab()
                .find(|view| view.rect.row == 0 && view.rect.column == 0)
                .map(|view| (view, view.rect)),
        }
    }

    fn zoomed(&self) -> bool {
        self.laid()
            .is_some_and(|laid| laid.shows() == Some(Shows::Full))
    }

    fn has_neighbor(&self, direction: Direction) -> bool {
        let Some(laid) = self.laid() else {
            return false;
        };
        let Some(focused) = laid.focused() else {
            return false;
        };
        let rect = focused.rect;
        let (columns, rows) = laid.size().get();
        let right = rect
            .column
            .checked_add(rect.columns)
            .expect("focused pane right edge fits in u16");
        let bottom = rect
            .row
            .checked_add(rect.rows)
            .expect("focused pane bottom edge fits in u16");
        assert!(right <= columns, "focused pane stays within layout columns");
        assert!(bottom <= rows, "focused pane stays within layout rows");
        match direction {
            Direction::Left => rect.column > 0,
            Direction::Right => right < columns,
            Direction::Up => rect.row > 0,
            Direction::Down => bottom < rows,
        }
    }

    fn stretched_side(&self, along: Towards) -> Option<Direction> {
        let laid = self.laid()?;
        let rect = laid.focused()?.rect;
        let (columns, rows) = laid.size().get();
        Some(match along {
            Towards::Right if rect.column + rect.columns < columns => Direction::Right,
            Towards::Right => Direction::Left,
            Towards::Down if rect.row + rect.rows < rows => Direction::Down,
            Towards::Down => Direction::Up,
        })
    }

    fn view_tabs(&self, view: ViewId, outer: Rect) -> Vec<TabSpan<ViewId>> {
        let Some((holder, _)) = self.bar_holder() else {
            return Vec::new();
        };
        if holder.id != view {
            return Vec::new();
        }
        let Some(laid) = self.laid() else {
            return Vec::new();
        };
        let mut width = outer.width.saturating_sub(2);
        if self.zoomed()
            && let Some((_, columns)) = zoom_badge_text(outer)
        {
            width -= columns + 1;
        }
        if width == 0 {
            return Vec::new();
        }
        let focused = laid.focused().expect("a layout of tabs focuses a view").id;
        let current = laid.tab().expect("a layout of tabs shows one of them");
        let named: Vec<(ViewId, String)> = laid
            .tabs()
            .iter()
            .enumerate()
            .map(|(at, tab)| {
                let id = if at == current { focused } else { tab.focus };
                let title = laid
                    .view(id)
                    .map_or_else(String::new, |it| self.view_title(it));
                let named = match tab.views.len() {
                    1 => title,
                    panes => format!("{title} ({panes})"),
                };
                (id, named)
            })
            .collect();
        let named_refs: Vec<(ViewId, &str)> = named
            .iter()
            .map(|(id, name)| (*id, name.as_str()))
            .collect();
        let from_each = (0..named_refs.len()).map(|hidden| {
            let shown = &named_refs[hidden..];
            tab_spans_capped(shown.iter().copied(), width, tab_columns_max(shown, width))
        });
        let mut drawn = from_each;
        let drawn = drawn.find(|spans| spans.iter().any(|span| span.id == focused));
        drawn.expect("the focused tab is drawn on a border of a column or more")
    }

    fn view_title(&self, view: &View) -> String {
        match &view.found {
            Found::Welcome => WELCOME_TAB.to_owned(),
            Found::Dashboard => dashboard::TAB.to_owned(),
            Found::Board => flow_board::TAB.to_owned(),
            Found::Review => self
                .titles
                .get(&view.id)
                .filter(|it| !it.is_empty())
                .cloned()
                .unwrap_or_else(|| {
                    self.reviews
                        .get(&view.id)
                        .map_or_else(|| review::TAB.to_owned(), ReviewPane::tab_label)
                }),
            Found::Findings => self
                .titles
                .get(&view.id)
                .filter(|it| !it.is_empty())
                .cloned()
                .unwrap_or_else(|| {
                    self.findings
                        .get(&view.id)
                        .map_or_else(|| review_findings::TAB.to_owned(), FindingsPane::tab_label)
                }),
            Found::File(path) => self
                .titles
                .get(&view.id)
                .filter(|it| !it.is_empty())
                .cloned()
                .unwrap_or_else(|| file_view::tab_label(path).to_owned()),
            Found::Key { .. } | Found::Lost | Found::Looking => self
                .titles
                .get(&view.id)
                .map(String::as_str)
                .filter(|it| !it.is_empty())
                .unwrap_or(UNTITLED)
                .to_owned(),
            Found::Sleeping { harness } => self
                .titles
                .get(&view.id)
                .map(String::as_str)
                .filter(|it| !it.is_empty())
                .unwrap_or(harness.program())
                .to_owned(),
        }
    }

    fn tab_under(&self, layout_at: Position) -> Option<ViewId> {
        let (holder, placed) = self.bar_holder()?;
        let outer = placed_rect(placed);
        if layout_at.y == outer.y {
            let column = layout_at.x.checked_sub(outer.x)?.checked_sub(1)?;
            span_under(&self.view_tabs(holder.id, outer), column)
        } else {
            None
        }
    }

    fn moused(&mut self, mouse: MouseEvent, at: Spot, width: u16) -> Moused {
        let down = matches!(mouse.kind, MouseEventKind::Down(_));
        if self.pointer == Pointer::Sending {
            if !down {
                return self.sent(mouse, below_bar(at));
            }
            self.pointer = Pointer::Free;
        }
        if !down && let Some((view, seen)) = self.board_dragging(width) {
            let spot = on_views(at).unwrap_or(Position::new(at.column, 0));
            return Moused::Board(view, clamped_in(seen, spot));
        }
        let Some(spot) = on_views(at) else {
            if !down {
                return Moused::Nothing;
            }
            let worktree_bar = self.worktree_tab_bar(width);
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(foreign) = self.foreign_size()
                && foreign.can_take()
                && let Some((column, badge_width, _)) =
                    foreign_size_bar_badge(width, worktree_bar.occupied(), foreign)
                && at.column >= column
                && at.column < column.saturating_add(badge_width)
            {
                return Moused::TakeSize;
            }
            return match span_under(&worktree_bar.spans, at.column) {
                Some(tab) if tab != self.worktree => Moused::Go(tab),
                Some(_) | None => Moused::Nothing,
            };
        };
        let crop = self.viewport_crop(Some(width));
        let layout_spot = crop.to_layout(spot);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.zoomed()
            && let Some((_, placed)) = self.laid().and_then(Laid::focused_at)
        {
            let outer_layout = placed_rect(placed);
            if zoom_badge_cropped(crop, outer_layout).is_some_and(|(badge, _)| badge.contains(spot))
            {
                return Moused::Unzoom;
            }
        }
        let under = self.tab_under(layout_spot).or_else(|| {
            let drawn = self.drawn().into_iter();
            let mut under = drawn.filter(|(_, placed)| placed_rect(*placed).contains(layout_spot));
            under.next().map(|(view, _)| view.id)
        });
        if down
            && let Some(under) = under
            && Some(under) != self.focused()
        {
            return Moused::Focus(under);
        }
        if let Some((view, placed)) = self.laid().and_then(Laid::focused_at)
            && self.phone_held_size(view).is_some()
        {
            let inner_layout = screen_rect(placed_rect(placed));
            if let Some((seen, _, _)) = crop.clip_rect(inner_layout)
                && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && phone_take_back_area(seen).is_some_and(|button| button.contains(spot))
            {
                return Moused::TakeBack(view.id);
            }
            return Moused::Nothing;
        }
        if self.showing_board() {
            return match self.focused_seen(width) {
                Some((view, seen)) if seen.contains(spot) => {
                    Moused::Board(view, clamped_in(seen, spot))
                }
                Some(_) | None => Moused::Nothing,
            };
        }
        if let Some((view, placed)) = self.laid().and_then(Laid::focused_at)
            && matches!(
                view.found,
                Found::Review | Found::Dashboard | Found::File(_)
            )
        {
            let inner_layout = screen_rect(placed_rect(placed));
            if let Some((seen, _, _)) = crop.clip_rect(inner_layout)
                && seen.contains(spot)
            {
                let local = Position::new(spot.x - seen.x, spot.y - seen.y);
                let id = view.id;
                match view.found {
                    Found::Review => {
                        if let Some(pane) = self.reviews.get_mut(&id) {
                            pane.mouse(mouse, local);
                        }
                    }
                    Found::Dashboard => {
                        if let Some(pane) = self.dashboards.get_mut(&id) {
                            pane.mouse(mouse, local);
                        }
                    }
                    Found::File(_) => {
                        if let Some(pane) = self.files.get_mut(&id) {
                            pane.mouse(mouse, local);
                        }
                    }
                    _ => {}
                }
            }
            return Moused::Nothing;
        }
        self.sent(mouse, spot)
    }

    fn focused_seen(&self, width: u16) -> Option<(ViewId, Rect)> {
        let (view, placed) = self.laid().and_then(Laid::focused_at)?;
        let inner_layout = screen_rect(placed_rect(placed));
        let (seen, _, _) = self.viewport_crop(Some(width)).clip_rect(inner_layout)?;
        (!seen.is_empty()).then_some((view.id, seen))
    }

    fn board_dragging(&self, width: u16) -> Option<(ViewId, Rect)> {
        let (view, seen) = self.focused_seen(width)?;
        let dragging = self.boards.get(&view).is_some_and(BoardPane::is_dragging);
        dragging.then_some((view, seen))
    }

    fn sent(&mut self, mouse: MouseEvent, at: Position) -> Moused {
        let sending = self.pointer == Pointer::Sending;
        let crop = self.viewport_crop(None);
        let Some((inner_layout, key, _)) = self.focused_screen() else {
            if sending {
                self.pointer = Pointer::Free;
            }
            return Moused::Nothing;
        };
        let inside = crop
            .clip_rect(inner_layout)
            .is_some_and(|(seen, _, _)| seen.contains(at));
        let sends = match mouse.kind {
            MouseEventKind::Down(_) => {
                self.pointer = if inside {
                    Pointer::Sending
                } else {
                    Pointer::Free
                };
                inside
            }
            MouseEventKind::Drag(_) => sending,
            MouseEventKind::Up(_) => {
                if sending {
                    self.pointer = Pointer::Free;
                }
                sending
            }
            MouseEventKind::Moved
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => inside,
        };
        let layout_at = crop.to_layout(at);
        let said = sends
            .then(|| mouse_said(mouse, spot_in(inner_layout, layout_at)))
            .flatten();
        said.map_or(Moused::Nothing, |said| Moused::Sent(key, said))
    }

    fn selects(&self, mouse: MouseEvent, at: Spot) -> bool {
        let crop = self.viewport_crop(None);
        let Some((inner_layout, _, screen)) = self.focused_screen() else {
            return false;
        };
        let inside = on_views(at).is_some_and(|spot| {
            crop.clip_rect(inner_layout)
                .is_some_and(|(seen, _, _)| seen.contains(spot))
        });
        inside && selects(screen.tracks_mouse(), mouse)
    }

    fn select_from(&mut self, at: Spot) {
        self.pointer = Pointer::Free;
        let crop = self.viewport_crop(None);
        let (Some((inner_layout, _, screen)), Some(spot)) = (self.focused_screen(), on_views(at))
        else {
            return;
        };
        let at = spot_in(inner_layout, crop.to_layout(spot));
        let held = within(at, screen.size());
        self.pointer = if held == at {
            Pointer::Pressed(at)
        } else {
            Pointer::Selecting(Selection {
                from: held,
                to: held,
            })
        };
    }

    fn select_to(&mut self, at: Spot) {
        let crop = self.viewport_crop(None);
        let Some((inner_layout, _, screen)) = self.focused_screen() else {
            return;
        };
        let at = within(
            spot_in(inner_layout, crop.to_layout(below_bar(at))),
            screen.size(),
        );
        self.pointer = match self.pointer {
            Pointer::Pressed(from) if from != at => Pointer::Selecting(Selection { from, to: at }),
            Pointer::Selecting(selection) => Pointer::Selecting(Selection {
                to: at,
                ..selection
            }),
            Pointer::Free | Pointer::Sending | Pointer::Pressed(_) | Pointer::Shown(_) => {
                return;
            }
        };
    }

    fn selected(&mut self) -> Option<Excerpt> {
        let screen = self.focused_screen().map(|(_, _, screen)| screen);
        let chosen = match self.pointer {
            Pointer::Pressed(at) => screen.and_then(|screen| link(screen, at)),
            Pointer::Selecting(selection) if selection.from != selection.to => {
                screen.and_then(|screen| Some((selection, Excerpt::of(text(screen, selection))?)))
            }
            Pointer::Selecting(_) => None,
            Pointer::Free | Pointer::Sending | Pointer::Shown(_) => return None,
        };
        self.pointer = chosen
            .as_ref()
            .map_or(Pointer::Free, |(lit, _)| Pointer::Shown(*lit));
        chosen.map(|(_, text)| text)
    }

    fn pointed(&self, at: Spot) -> Option<Selection> {
        let crop = self.viewport_crop(None);
        let (inner_layout, _, screen) = self.focused_screen()?;
        let spot = on_views(at).filter(|spot| {
            crop.clip_rect(inner_layout)
                .is_some_and(|(seen, _, _)| seen.contains(*spot))
        })?;
        if screen.tracks_mouse() {
            return None;
        }
        let at = spot_in(inner_layout, crop.to_layout(spot));
        if within(at, screen.size()) != at {
            return None;
        }
        link(screen, at).map(|(span, _)| span)
    }

    #[cfg(test)]
    fn draw(
        &mut self,
        clean: Clean<'_>,
        hover: Option<Spot>,
        canvas: Option<KittyCanvas>,
    ) -> (Option<crate::cursor::CursorPlacement>, Vec<RibbonOverlay>) {
        self.draw_with_shortcuts(clean, hover, canvas, SingleKeyShortcuts::Enabled)
    }

    fn draw_with_shortcuts(
        &mut self,
        clean: Clean<'_>,
        hover: Option<Spot>,
        canvas: Option<KittyCanvas>,
        shortcuts: SingleKeyShortcuts,
    ) -> (Option<crate::cursor::CursorPlacement>, Vec<RibbonOverlay>) {
        let (buffer, area) = clean.into_buffer();
        if area.is_empty() {
            return (None, Vec::new());
        }
        let bar = Rect {
            height: area.height.min(TAB_BAR_ROWS),
            ..area
        };
        let views = Rect {
            y: area.y + bar.height,
            height: area.height - bar.height,
            ..area
        };
        self.viewport = Some((views.width, views.height));
        let worktree_bar = self.worktree_tab_bar(bar.width);
        let worktree_tabs = self.worktree_tabs.as_ref();
        let colour = worktree_tabs.map_or(moonlight::GREEN, |it| colour_of(it.project));
        draw_tab_spans(buffer, bar, &worktree_bar.spans, self.worktree, colour);
        if let Some((column, label)) = worktree_bar.overflow_cue() {
            buffer.set_string(
                bar.x + column,
                bar.y,
                label,
                Style::new().fg(moonlight::MUTE),
            );
        }
        if let Some(foreign) = self.foreign_size() {
            draw_foreign_size_bar(buffer, bar, worktree_bar.occupied(), foreign);
        }
        let crop = self.crop(views);
        let active_agent = worktree_tabs.and_then(|tabs| tabs.active_agent);
        let agent_tab = active_agent.and_then(|(view, harness)| {
            let tab = self
                .laid()?
                .tabs()
                .iter()
                .find(|tab| tab.views.contains(&view))?;
            let focused = self.focused()?;
            let id = if tab.views.contains(&focused) {
                focused
            } else {
                tab.focus
            };
            Some((id, harness))
        });
        let focused = self.focused();
        let zoomed = self.zoomed();
        let selection = self.pointer.selection();
        let pointed = hover.and_then(|at| self.pointed(at));
        let drawn_views: Vec<(ViewId, Found, Placed)> = self
            .drawn()
            .into_iter()
            .map(|(view, placed)| (view.id, view.found.clone(), placed))
            .collect();
        assert!(
            drawn_views.len() <= LAYOUT_VIEWS_MAX,
            "a layout draws at most {LAYOUT_VIEWS_MAX} views"
        );
        let mut cursor = None;
        let mut overlays = Vec::new();
        let mut review_slot = 0u32;
        for (view_id, view_found, placed) in drawn_views {
            let mine = Some(view_id) == focused;
            let outer_layout = placed_rect(placed);
            let edge = if mine {
                moonlight::MUTE
            } else {
                moonlight::RULE
            };
            let named = if mine {
                Style::new()
                    .fg(moonlight::TEXT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(moonlight::MUTE)
            };
            let tabs = self.view_tabs(view_id, outer_layout);
            let titled = match &view_found {
                Found::Dashboard => dashboard::TAB.to_owned(),
                Found::Board => flow_board::TAB.to_owned(),
                Found::Review => self
                    .titles
                    .get(&view_id)
                    .filter(|t| !t.is_empty())
                    .cloned()
                    .unwrap_or_else(|| {
                        self.reviews
                            .get(&view_id)
                            .map_or_else(|| review::TAB.to_owned(), ReviewPane::tab_label)
                    }),
                Found::Findings => self
                    .titles
                    .get(&view_id)
                    .filter(|t| !t.is_empty())
                    .cloned()
                    .unwrap_or_else(|| {
                        self.findings.get(&view_id).map_or_else(
                            || review_findings::TAB.to_owned(),
                            FindingsPane::tab_label,
                        )
                    }),
                Found::File(path) => self
                    .titles
                    .get(&view_id)
                    .filter(|t| !t.is_empty())
                    .cloned()
                    .unwrap_or_else(|| file_view::tab_label(path).to_owned()),
                _ => self.titles.get(&view_id).cloned().unwrap_or_default(),
            };
            let title = if tabs.is_empty() { titled.as_str() } else { "" };
            border_cropped(
                buffer,
                views,
                outer_layout,
                (crop.offset_x, crop.offset_y),
                title,
                Style::new().fg(edge),
                named,
            );
            if tabs.is_empty()
                && let Some((active, harness)) = active_agent
                && active == view_id
                && outer_layout.width > 2
                && let Some(start) = crop.point(outer_layout.x + 1, outer_layout.y)
            {
                buffer[start]
                    .set_symbol(icons::harness(harness))
                    .set_fg(moonlight::TEXT);
            }
            draw_view_tabs(
                buffer,
                crop,
                outer_layout,
                &tabs,
                agent_tab,
                focused.unwrap_or(view_id),
                colour,
            );
            if zoomed && mine {
                draw_zoom_badge(buffer, crop, outer_layout);
            }
            let Some((seen, skip_columns, skip_rows)) = crop.clip_rect(screen_rect(outer_layout))
            else {
                continue;
            };
            let border_outer = crop.bottom_border_outer(outer_layout);
            let said = match &view_found {
                Found::Key { key, .. } if Some(*key) == self.runs_in => Cow::Borrowed(HERE),
                Found::Key { key, phone_size } => {
                    let mut overlay_drawn = false;
                    if let Some(screen) = self.screens.get(key) {
                        let mine_live = mine && phone_size.is_none();
                        let visual = mine_live
                            .then(|| {
                                self.active_visual()
                                    .filter(|visual| visual.terminal == *key)
                            })
                            .flatten();
                        let highlight = if let Some(visual) = visual {
                            visual
                                .visual_selection()
                                .map_or(ScreenHighlight::None, ScreenHighlight::Visual)
                        } else if mine_live {
                            ScreenHighlight::Pointer { selection, pointed }
                        } else {
                            ScreenHighlight::None
                        };
                        let drawn = draw_screen_cropped(
                            buffer,
                            seen,
                            screen,
                            skip_columns,
                            skip_rows,
                            highlight,
                        );
                        if mine_live {
                            cursor = drawn.and_then(|pos| {
                                crate::cursor::CursorPlacement::terminal(pos, seen)
                            });
                        }
                        if let Some(visual) = visual {
                            cursor = visual.draw_overlay(
                                buffer,
                                OverlayBounds {
                                    screen: seen,
                                    views,
                                    border_outer,
                                    skip_columns,
                                    skip_rows,
                                },
                                self.go_prefix == GoPrefix::Pending,
                            );
                            overlay_drawn = true;
                        }
                    }
                    if let Some(phone_size) = *phone_size {
                        draw_phone_overlay(buffer, seen, phone_size, mine);
                    }
                    if mine
                        && self.go_prefix == GoPrefix::Pending
                        && !overlay_drawn
                        && let Some(outer) = border_outer
                    {
                        draw_pending_go_border(buffer, views, outer);
                    }
                    continue;
                }
                Found::Lost => {
                    Cow::Owned(copy_format(CatalogEntry::Pane(PaneState::SessionEnded)).render())
                }
                Found::Looking => Cow::Owned(
                    copy_format(CatalogEntry::Pane(PaneState::Reconnecting))
                        .summary()
                        .to_owned(),
                ),
                Found::Sleeping { harness } => {
                    let close = menu::close_chord_label(shortcuts)
                        .unwrap_or_else(|| menu::space_keys(Action::CloseTerminal));
                    let message = format!(
                        "sleeping ({}) — Enter to wake · {close} to close",
                        harness.program()
                    );
                    let style = Style::new().fg(moonlight::MUTE);
                    buffer.set_stringn(seen.x, seen.y, &message, usize::from(seen.width), style);
                    if mine {
                        cursor = crate::cursor::navigation_on_row(buffer, seen, seen.y);
                    }
                    continue;
                }
                Found::Welcome => {
                    let style = Style::new().fg(if mine { colour } else { moonlight::MUTE });
                    let keys = welcome_keys(shortcuts);
                    let lines = WELCOME.into_iter().chain([keys.as_str()]);
                    for (line, y) in lines.zip(seen.top()..seen.bottom()) {
                        buffer.set_stringn(seen.x, y, line, usize::from(seen.width), style);
                    }
                    if mine {
                        cursor = crate::cursor::navigation_on_row(buffer, seen, seen.y);
                    }
                    continue;
                }
                Found::Review => {
                    let kitty = canvas.map(|canvas| {
                        let image_id = review::KITTY_BASE_ID
                            .checked_add(review_slot)
                            .unwrap_or(NonZeroU32::MAX);
                        review_slot = review_slot.saturating_add(1);
                        KittyTarget { canvas, image_id }
                    });
                    if let Some(pane) = self.reviews.get_mut(&view_id) {
                        let (overlay, review_cursor) =
                            pane.draw_with_shortcuts(buffer, seen, mine, kitty, shortcuts);
                        if let Some(overlay) = overlay {
                            overlays.push(overlay);
                        }
                        if mine {
                            cursor = review_cursor;
                        }
                    }
                    continue;
                }
                Found::Findings => {
                    if let Some(pane) = self.findings.get_mut(&view_id) {
                        let findings_cursor = pane.draw(buffer, seen, shortcuts);
                        if mine {
                            cursor = findings_cursor;
                        }
                    }
                    continue;
                }
                Found::Dashboard => {
                    if let Some(pane) = self.dashboards.get_mut(&view_id) {
                        let dash_cursor = pane.draw(buffer, seen, mine, shortcuts);
                        if mine {
                            cursor = dash_cursor;
                        }
                    }
                    continue;
                }
                Found::File(_) => {
                    if let Some(pane) = self.files.get_mut(&view_id) {
                        let file_cursor = pane.draw(buffer, seen, mine, shortcuts);
                        if mine {
                            cursor = file_cursor;
                        }
                    }
                    continue;
                }
                Found::Board => {
                    if let Some(pane) = self.boards.get_mut(&view_id) {
                        let board_cursor = pane.draw(buffer, seen, mine, shortcuts);
                        if mine {
                            cursor = board_cursor;
                        }
                    }
                    continue;
                }
            };
            let style = Style::new().fg(moonlight::MUTE);
            buffer.set_stringn(seen.x, seen.y, &said, usize::from(seen.width), style);
            if mine {
                cursor = crate::cursor::navigation_on_row(buffer, seen, seen.y);
            }
            if mine
                && self.go_prefix == GoPrefix::Pending
                && let Some(outer) = border_outer
            {
                draw_pending_go_border(buffer, views, outer);
            }
        }
        if let Some(at) = cursor {
            assert!(
                views.contains(at.position),
                "a drawn cursor lies inside the layout's views"
            );
        }
        (cursor, overlays)
    }

    fn cursor_style(&self) -> CursorStyle {
        let screen = self.focused_screen().map(|(_, _, screen)| screen);
        screen
            .and_then(Screen::cursor)
            .map_or(CursorStyle::User, CursorStyle::of)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnTile {
    pub view: ViewId,
    pub title: String,
    pub outer: Rect,
    pub focused: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrawnTiles(Vec<DrawnTile>);

impl DrawnTiles {
    #[must_use]
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    fn new(tiles: Vec<DrawnTile>) -> Self {
        assert!(
            tiles.len() <= LAYOUT_VIEWS_MAX,
            "drawn tiles stay within layout view bound"
        );
        Self(tiles)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, DrawnTile> {
        self.0.iter()
    }
}

impl IntoIterator for DrawnTiles {
    type Item = DrawnTile;
    type IntoIter = std::vec::IntoIter<DrawnTile>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    User,
    Shaped { shape: Shape, blinking: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Block,
    Bar,
    Underline,
}

impl CursorStyle {
    fn of(cursor: Cursor) -> CursorStyle {
        let shaped = |shape| CursorStyle::Shaped {
            shape,
            blinking: cursor.blinking,
        };
        match cursor.shape {
            CursorShape::BlockHollow => CursorStyle::User,
            CursorShape::Block => shaped(Shape::Block),
            CursorShape::Bar => shaped(Shape::Bar),
            CursorShape::Underline => shaped(Shape::Underline),
        }
    }
}

fn draw_pending_go_border(buffer: &mut Buffer, views: Rect, outer: Rect) {
    visual::draw_border_status(
        buffer,
        BorderBounds { views, outer },
        BorderStatus {
            left_prompt: Some(" g… "),
            right_scroll: None,
        },
    );
}

fn worktree_window(tabs: &[Tab], active: usize, available: u16) -> std::ops::Range<usize> {
    assert!(active < tabs.len());
    assert!(tabs.len() <= WORKTREES_MAX);
    let minimum = |tab: &Tab| u32::from(tab_columns(&printable(&tab.name)).min(WORKTREE_TAB_MIN));
    let mut window = active..active + 1;
    let mut required = minimum(&tabs[active]);
    for count in 2..=tabs.len() {
        let hidden = tabs.len() - count;
        let start = active.saturating_sub(count / 2).min(hidden);
        let added = if start < window.start {
            start
        } else {
            window.end
        };
        required += 1 + minimum(&tabs[added]);
        if required + u32::from(worktree_cue_reserve(hidden)) > u32::from(available) {
            break;
        }
        window = start..start + count;
    }
    assert!(window.contains(&active));
    window
}

fn worktree_cue_reserve(hidden: usize) -> u16 {
    let Some(power) = hidden.checked_ilog10() else {
        return 0;
    };
    let digits = u16::try_from(power + 1).expect("the decimal digit count fits in u16");
    digits + 2
}

#[derive(Default)]
struct WorktreeTabBar {
    spans: Vec<TabSpan<WorktreeId>>,
    cue: Option<String>,
}

impl WorktreeTabBar {
    fn spans_end(&self) -> u16 {
        self.spans
            .last()
            .map_or(0, |span| span.column + span.columns)
    }

    fn overflow_cue(&self) -> Option<(u16, &str)> {
        self.cue
            .as_deref()
            .map(|label| (self.spans_end() + 1, label))
    }

    fn occupied(&self) -> u16 {
        match self.overflow_cue() {
            Some((column, label)) => {
                column + u16::try_from(label.len()).expect("overflow cue width fits in u16")
            }
            None => self.spans_end(),
        }
    }
}

fn foreign_size_bar_badge(
    width: u16,
    occupied: u16,
    foreign: ForeignSize,
) -> Option<(u16, u16, &'static str)> {
    let free = width.saturating_sub(occupied);
    let room = usize::from(if occupied > 0 {
        free.saturating_sub(1)
    } else {
        free
    });
    let label = match foreign {
        ForeignSize::CanTake { can_type: true } if room >= OTHER_SIZE_BAR_TYPING_HINT.width() => {
            OTHER_SIZE_BAR_TYPING_HINT
        }
        ForeignSize::CanTake { can_type: false } if room >= OTHER_SIZE_BAR_CLICK_HINT.width() => {
            OTHER_SIZE_BAR_CLICK_HINT
        }
        ForeignSize::CanTake { .. } | ForeignSize::InTerminal
            if room >= OTHER_SIZE_BAR_SHORT.width() =>
        {
            OTHER_SIZE_BAR_SHORT
        }
        ForeignSize::CanTake { .. } | ForeignSize::InTerminal => return None,
    };
    let badge_width = u16::try_from(label.width()).expect("bar badge width fits in u16");
    let column = width - badge_width;
    assert!(column >= occupied, "size badge never covers worktree tabs");
    Some((column, badge_width, label))
}

fn draw_foreign_size_bar(buffer: &mut Buffer, bar: Rect, occupied: u16, foreign: ForeignSize) {
    if bar.is_empty() {
        return;
    }
    assert_eq!(
        buffer.area.intersection(bar),
        bar,
        "foreign size bar paints inside the buffer"
    );
    let Some((column, _, label)) = foreign_size_bar_badge(bar.width, occupied, foreign) else {
        return;
    };
    let style = Style::new()
        .fg(moonlight::INK)
        .bg(moonlight::CYAN)
        .add_modifier(Modifier::BOLD);
    buffer.set_string(bar.x + column, bar.y, label, style);
}

fn zoom_badge_text(outer: Rect) -> Option<(&'static str, u16)> {
    let inner = outer.width.saturating_sub(2);
    if inner > ZOOM_BADGE_HINT_COLUMNS + 1 {
        Some((ZOOM_BADGE_HINT, ZOOM_BADGE_HINT_COLUMNS))
    } else if inner > ZOOM_BADGE_COLUMNS + 1 {
        Some((ZOOM_BADGE, ZOOM_BADGE_COLUMNS))
    } else {
        None
    }
}

fn zoom_badge_cropped(crop: ViewportCrop, outer_layout: Rect) -> Option<(Rect, &'static str)> {
    let (shown, _, skip_rows) = crop.clip_rect(outer_layout)?;
    if skip_rows > 0 {
        return None;
    }
    let (text, columns) = zoom_badge_text(shown)?;
    let right_visible = outer_layout.right() <= crop.offset_x.saturating_add(crop.views.width);
    let end = if right_visible {
        shown.right() - 1
    } else {
        shown.right()
    };
    let start = end.checked_sub(columns)?;
    if start <= shown.x {
        return None;
    }
    let badge = Rect::new(start, shown.y, columns, 1);
    assert!(
        badge.right() <= crop.views.right(),
        "a zoom badge stays within the visible viewport"
    );
    Some((badge, text))
}

fn draw_zoom_badge(buffer: &mut Buffer, crop: ViewportCrop, outer_layout: Rect) {
    assert!(
        buffer.area.union(crop.views) == buffer.area,
        "a zoom badge is drawn inside the buffer"
    );
    let Some((badge, text)) = zoom_badge_cropped(crop, outer_layout) else {
        return;
    };
    let style = Style::new()
        .fg(moonlight::INK)
        .bg(moonlight::YELLOW)
        .add_modifier(Modifier::BOLD);
    buffer.set_string(badge.x, badge.y, text, style);
}

fn slice_line_left(line: &Line<'_>, skip: usize, room: usize) -> Line<'static> {
    let mut col = 0usize;
    let mut drawn = 0usize;
    let mut out = Vec::new();
    for span in &line.spans {
        let style = line.style.patch(span.style);
        let mut piece = String::new();
        for grapheme in span.content.graphemes(true) {
            let width = usize::from(grapheme.cell_width());
            let next = col + width;
            if next <= skip {
                col = next;
                continue;
            }
            if col < skip {
                if drawn < room {
                    piece.push(' ');
                    drawn += 1;
                }
            } else {
                if drawn + width > room {
                    break;
                }
                piece.push_str(grapheme);
                drawn += width;
            }
            col = next;
        }
        if !piece.is_empty() {
            out.push(Span::styled(piece, style));
        }
        if drawn >= room {
            break;
        }
    }
    Line::from(out)
}

fn draw_view_tabs(
    buffer: &mut Buffer,
    crop: ViewportCrop,
    outer_layout: Rect,
    tabs: &[TabSpan<ViewId>],
    agent_tab: Option<(ViewId, Harness)>,
    focused: ViewId,
    colour: Color,
) {
    let Some(dy) = outer_layout.y.checked_sub(crop.offset_y) else {
        return;
    };
    if dy >= crop.views.height {
        return;
    }
    let y = crop.views.y + dy;
    let vis_right = crop.offset_x.saturating_add(crop.views.width);
    let start = outer_layout
        .x
        .checked_add(1)
        .expect("a view's border is a terminal column");
    for span in tabs {
        let lx = start.saturating_add(span.column);
        let lx_end = lx.saturating_add(span.columns).min(vis_right);
        let visible_start = lx.max(crop.offset_x);
        if visible_start >= lx_end {
            continue;
        }
        let (name, columns) = (span.name(), usize::from(span.columns));
        let rest =
            |lead: &str| " ".repeat(columns.saturating_sub(lead.width() + sweep::cells(name)));
        let said = if span.id == focused {
            let edge = " ".repeat(usize::from(TAB_PAD - 1));
            let lead = format!("{edge}{VIEW_DOT} ");
            let named = Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD);
            Line::from(vec![
                Span::raw(edge),
                Span::styled(VIEW_DOT, Style::new().fg(colour)),
                Span::raw(" "),
                Span::styled(name, named),
                Span::raw(rest(&lead)),
            ])
        } else {
            let pad = " ".repeat(usize::from(TAB_PAD));
            Line::styled(
                format!("{pad}{name}{}", rest(&pad)),
                Style::new().fg(moonlight::MUTE),
            )
        };
        if columns >= 2 * usize::from(TAB_PAD) {
            assert_eq!(
                said.spans
                    .iter()
                    .map(|span| sweep::cells(&span.content))
                    .sum::<usize>(),
                columns,
                "a tab paints the columns it was given"
            );
        }
        let x = crop.views.x + (visible_start - crop.offset_x);
        let width = lx_end - visible_start;
        if lx >= crop.offset_x {
            buffer.set_line(x, y, &said, width);
            if let Some((id, harness)) = agent_tab
                && id == span.id
            {
                buffer[(x, y)]
                    .set_symbol(icons::harness(harness))
                    .set_fg(moonlight::TEXT);
            }
        } else {
            let clipped =
                slice_line_left(&said, usize::from(crop.offset_x - lx), usize::from(width));
            buffer.set_line(x, y, &clipped, width);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhoneOverlayLayout {
    Card {
        card: Rect,
        inner_width: usize,
        action_pad: u16,
        button: Rect,
    },
    Compact {
        button: Rect,
    },
}

impl PhoneOverlayLayout {
    fn of(seen: Rect) -> Option<PhoneOverlayLayout> {
        if seen.is_empty() {
            return None;
        }
        let button_width = u16::try_from(PHONE_TAKE_BACK.width()).expect("button fits in u16");
        let layout = if let Some(card) = phone_overlay_card(seen) {
            let inner_u16 = card.width - 2;
            let inner_width = usize::from(inner_u16);
            let action_width =
                PHONE_TAKE_BACK.width() + PHONE_ACTION_GAP + PHONE_TAKE_BACK_HINT.width();
            let action_pad = inner_width.saturating_sub(action_width) / 2;
            let action_pad = u16::try_from(action_pad).expect("padding fits in u16");
            let button = Rect::new(
                card.x + 1 + action_pad,
                card.y + PHONE_CARD_BUTTON_ROW,
                button_width.min(inner_u16),
                1,
            );
            assert!(button.right() < card.right(), "button stays inside card");
            assert!(
                button.y < card.bottom() - 1,
                "button stays above card border"
            );
            PhoneOverlayLayout::Card {
                card,
                inner_width,
                action_pad,
                button,
            }
        } else {
            let row = if seen.height >= 2 { seen.y + 1 } else { seen.y };
            let button = Rect::new(seen.x, row, seen.width.min(button_width), 1);
            PhoneOverlayLayout::Compact { button }
        };
        let button = layout.button();
        assert!(
            button.x >= seen.x && button.right() <= seen.right(),
            "take-back button stays horizontally within seen"
        );
        assert!(
            button.y >= seen.y && button.bottom() <= seen.bottom(),
            "take-back button stays vertically within seen"
        );
        Some(layout)
    }

    fn button(self) -> Rect {
        match self {
            PhoneOverlayLayout::Card { button, .. } | PhoneOverlayLayout::Compact { button } => {
                button
            }
        }
    }
}

fn phone_overlay_card(seen: Rect) -> Option<Rect> {
    if seen.width < PHONE_CARD_WIDTH_MIN || seen.height < PHONE_CARD_HEIGHT {
        return None;
    }
    let width = seen.width.min(PHONE_CARD_WIDTH);
    let height = PHONE_CARD_HEIGHT;
    let x = seen.x + (seen.width - width) / 2;
    let y = seen.y + (seen.height - height) / 2;
    let card = Rect::new(x, y, width, height);
    assert!(card.x >= seen.x && card.right() <= seen.right());
    assert!(card.y >= seen.y && card.bottom() <= seen.bottom());
    Some(card)
}

fn phone_take_back_area(seen: Rect) -> Option<Rect> {
    PhoneOverlayLayout::of(seen).map(PhoneOverlayLayout::button)
}

fn centred_line(text: &str, width: usize, style: Style) -> Line<'static> {
    let pad = width.saturating_sub(text.width()) / 2;
    Line::from(vec![
        Span::raw(" ".repeat(pad)),
        Span::styled(text.to_owned(), style),
    ])
}

fn draw_phone_overlay(buffer: &mut Buffer, seen: Rect, phone_size: Size, mine: bool) {
    let layout = PhoneOverlayLayout::of(seen).expect("drawn phone overlay rect is non-empty");
    let (columns, rows) = phone_size.get();
    let sized = format!("Sized to {columns}×{rows}");
    let button_style = if mine {
        Style::new()
            .fg(moonlight::INK)
            .bg(moonlight::ACCENT)
            .add_modifier(Modifier::BOLD)
    } else {
        let background = match layout {
            PhoneOverlayLayout::Card { .. } => moonlight::SURFACE,
            PhoneOverlayLayout::Compact { .. } => moonlight::LIFTED,
        };
        moonlight::on(moonlight::TEXT, background)
    };
    let title = if mine {
        moonlight::ACCENT
    } else {
        moonlight::MUTE
    };
    let title_style = Style::new().fg(title).add_modifier(Modifier::BOLD);
    let heading_style = Style::new()
        .fg(moonlight::TEXT)
        .add_modifier(Modifier::BOLD);
    let mute_style = Style::new().fg(moonlight::MUTE);
    if let PhoneOverlayLayout::Card {
        card,
        inner_width,
        action_pad,
        ..
    } = layout
    {
        for y in seen.top()..seen.bottom() {
            for x in seen.left()..seen.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    moonlight::mute_cell(cell);
                }
            }
        }
        let dim = Style::new().fg(menu::BOX_EDGE);
        let stretch = inner_width.saturating_sub(PHONE_TITLE.width() + PHONE_TITLE_CHROME);
        let rule = Line::from(vec![
            Span::styled("─ ", dim),
            Span::styled(
                PHONE_TITLE,
                title_style.patch(moonlight::on(title, moonlight::LIFTED)),
            ),
            Span::raw(" "),
            Span::styled("─".repeat(stretch), dim),
        ]);
        let action = Line::from(vec![
            Span::raw(" ".repeat(usize::from(action_pad))),
            Span::styled(PHONE_TAKE_BACK, button_style),
            Span::raw(" ".repeat(PHONE_ACTION_GAP)),
            Span::styled(PHONE_TAKE_BACK_HINT, mute_style),
        ]);
        let body = [
            Line::default(),
            centred_line(PHONE_IN_CONTROL, inner_width, heading_style),
            centred_line(&sized, inner_width, mute_style),
            Line::default(),
            action,
        ];
        menu::boxed(buffer, card, &rule, &body);
        return;
    }
    let plain = Style::reset().fg(moonlight::TEXT);
    for y in seen.top()..seen.bottom() {
        buffer.set_string(seen.x, y, " ".repeat(usize::from(seen.width)), plain);
    }
    if seen.height == 1 {
        buffer.set_stringn(
            seen.x,
            seen.y,
            PHONE_TAKE_BACK,
            usize::from(seen.width),
            button_style,
        );
        return;
    }
    buffer.set_stringn(
        seen.x,
        seen.y,
        PHONE_IN_CONTROL,
        usize::from(seen.width),
        title_style,
    );
    buffer.set_stringn(
        seen.x,
        seen.y + 1,
        PHONE_TAKE_BACK,
        usize::from(seen.width),
        button_style,
    );
    if seen.height >= 3 {
        let compact = format!("{columns}×{rows}  {PHONE_TAKE_BACK_HINT}");
        buffer.set_stringn(
            seen.x,
            seen.y + 2,
            compact,
            usize::from(seen.width),
            mute_style,
        );
    }
}

struct Watcher {
    number: u64,
    viewer: Viewer,
    showing: BTreeSet<TerminalKey>,
    mux_socket: Option<PathBuf>,
    ack_support: AckSupport,
    focus_told: Option<TerminalKey>,
}

fn where_on(machine: &Machine, runs_in_here: Option<TerminalKey>) -> Where {
    match machine {
        Machine::Local => Where::Here {
            runs_in: runs_in_here,
        },
        Machine::Remote(destination) => Where::On(destination.clone()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorktreeOpen {
    Requested,
    Ready,
}

enum ShowStream {
    Disconnected,
    Connecting(Show),
    Live(Show),
}

impl ShowStream {
    fn is_disconnected(&self) -> bool {
        matches!(self, ShowStream::Disconnected)
    }

    fn is_live(&self) -> bool {
        matches!(self, ShowStream::Live(_))
    }

    fn mark_live(&mut self) {
        let current = std::mem::replace(self, ShowStream::Disconnected);
        *self = match current {
            ShowStream::Disconnected => ShowStream::Disconnected,
            ShowStream::Connecting(show) | ShowStream::Live(show) => ShowStream::Live(show),
        };
    }

    fn active(&self) -> Option<&Show> {
        match self {
            ShowStream::Disconnected => None,
            ShowStream::Connecting(show) | ShowStream::Live(show) => Some(show),
        }
    }

    fn active_mut(&mut self) -> Option<&mut Show> {
        match self {
            ShowStream::Disconnected => None,
            ShowStream::Connecting(show) | ShowStream::Live(show) => Some(show),
        }
    }
}

pub struct Viewed {
    number: u64,
    folder: Option<RuntimeFolder>,
    machine: Machine,
    show: ShowStream,
    shown_at: Instant,
    laid_in: Option<WorktreeId>,
    size: Size,
    greeting: Greeting,
    runs_in_here: Option<TerminalKey>,
    layout: Layout,
    focused: bool,
    watcher: Option<Watcher>,
    watchers: u64,
    watched_at: Option<Instant>,
    unwatched_why: Option<String>,
    opened: BTreeMap<WorktreeId, WorktreeOpen>,
    steps: u64,
    events: Events,
    client_session_id: String,
    unacked: UnackedInputs,
    pending_notices: VecDeque<String>,
}

impl Viewed {
    pub fn start(
        number: u64,
        folder: Option<RuntimeFolder>,
        machine: Machine,
        worktree: WorktreeId,
        size: Size,
        greeting: Greeting,
        runs_in_here: Option<TerminalKey>,
        events: &Events,
    ) -> (Viewed, Result<(), String>) {
        let runs_in = where_on(&machine, runs_in_here).runs_in();
        let mut layout = Layout::new(worktree, runs_in);
        layout.viewport = Some(size.get());
        let mut viewed = Viewed {
            number,
            folder,
            machine,
            show: ShowStream::Disconnected,
            shown_at: Instant::now(),
            laid_in: None,
            size,
            greeting,
            runs_in_here,
            layout,
            focused: false,
            watcher: None,
            watchers: 0,
            unwatched_why: None,
            watched_at: None,
            opened: BTreeMap::new(),
            steps: 0,
            events: events.clone(),
            client_session_id: new_client_session_id(),
            unacked: UnackedInputs::default(),
            pending_notices: VecDeque::new(),
        };
        let shown = viewed.shown();
        (viewed, shown)
    }

    fn at(&self) -> Where {
        where_on(&self.machine, self.runs_in_here)
    }

    fn shown(&mut self) -> Result<(), String> {
        self.shown_at = Instant::now();
        let Some(folder) = self.folder.as_ref() else {
            return self.lost(no_service());
        };
        let opened = match folder::open(folder.as_path()) {
            Ok(Some(opened)) => opened,
            Ok(None) => return self.lost(no_service()),
            Err(refusal) => return self.lost(refusal.to_string()),
        };
        let (number, events) = (self.number, self.events.to_loop());
        let told = move |heard| drop(events.send(Event::Shown(number, heard)));
        let worktree = self.layout.worktree;
        let again = self.laid_in == Some(worktree);
        let show = luned::show(opened, self.at(), worktree, self.size, again, told);
        self.show = ShowStream::Connecting(show);
        Ok(())
    }

    #[must_use]
    pub fn number(&self) -> u64 {
        self.number
    }

    #[must_use]
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    #[must_use]
    pub fn worktree(&self) -> WorktreeId {
        self.layout.worktree
    }

    #[must_use]
    pub fn focused(&self) -> Option<ViewId> {
        self.layout.focused()
    }

    #[must_use]
    pub fn live(&self) -> bool {
        self.show.is_live()
    }

    #[must_use]
    pub fn arranged(&self) -> Option<(Grouped, Option<luned::api::Version>)> {
        self.show
            .is_live()
            .then(|| self.layout.arranged())
            .flatten()
    }

    pub fn welcomes(&self) -> bool {
        self.layout.welcomes()
    }

    pub fn reviews(&self) -> bool {
        self.layout.reviews()
    }

    pub fn showing_findings(&self) -> bool {
        self.layout.showing_findings()
    }

    pub fn showing_dashboard(&self) -> bool {
        self.layout.showing_dashboard()
    }

    pub fn showing_file(&self) -> bool {
        self.layout.showing_file()
    }

    pub fn showing_board(&self) -> bool {
        self.layout.showing_board()
    }

    pub fn has_review(&self) -> bool {
        self.layout.has_review()
    }

    pub fn has_findings(&self) -> bool {
        self.layout.has_findings()
    }

    #[must_use]
    pub fn review_findings_view_ids(&self) -> (Vec<ViewId>, Vec<ViewId>) {
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        assert!(self.layout.findings.len() <= LAYOUT_VIEWS_MAX);
        (
            self.layout.reviews.keys().copied().collect(),
            self.layout.findings.keys().copied().collect(),
        )
    }

    pub fn review_needs_load(&self) -> bool {
        self.layout.review_needs_load()
    }

    pub fn review_searching(&self) -> bool {
        self.layout.review_searching()
    }

    #[must_use]
    pub fn review_head_oid(&self) -> Option<&lune_domain::flows::GitOid> {
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        self.layout.reviews.values().find_map(ReviewPane::head_oid)
    }

    #[must_use]
    pub fn review_needs_findings_sync(
        &self,
        source: &ReviewSource,
        expected_head: &lune_domain::flows::GitOid,
        force: bool,
    ) -> bool {
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        self.layout
            .reviews
            .values()
            .any(|pane| pane.needs_findings_sync(source, expected_head, force))
    }

    #[must_use]
    pub fn apply_review_findings_sync(
        &mut self,
        source: &ReviewSource,
        expected_head: &lune_domain::flows::GitOid,
        outcome: &LoadOutcome,
        force: bool,
    ) -> bool {
        if let ReviewSource::Local(dir) = source {
            assert!(
                dir.is_absolute(),
                "review findings dir must be absolute: {}",
                dir.display()
            );
        }
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        let mut dirty = false;
        for pane in self.layout.reviews.values_mut() {
            dirty |= pane.apply_findings_sync(
                source.clone(),
                expected_head.clone(),
                outcome.clone(),
                force,
            );
        }
        dirty
    }

    #[must_use]
    pub fn set_review_findings_unavailable(&mut self, reason: &FindingsUnavailableReason) -> bool {
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        let mut dirty = false;
        for pane in self.layout.reviews.values_mut() {
            dirty |= pane.set_findings_unavailable(reason.clone());
        }
        dirty
    }

    #[must_use]
    pub fn set_review_findings_loading_if_unloaded(&mut self) -> bool {
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        let mut dirty = false;
        for pane in self.layout.reviews.values_mut() {
            dirty |= pane.set_findings_loading_if_unloaded();
        }
        dirty
    }

    #[must_use]
    pub fn set_findings_unavailable(&mut self, reason: &FindingsUnavailableReason) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.set_unavailable(reason.clone());
        }
        dirty
    }

    #[must_use]
    pub fn set_findings_loading_if_unloaded(&mut self) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.set_loading_if_unloaded();
        }
        dirty
    }

    #[must_use]
    pub fn set_findings_loading_for_pin(&mut self) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.set_loading_for_pin();
        }
        dirty
    }

    #[must_use]
    pub fn update_findings_worktree_head(
        &mut self,
        worktree_head: Option<&lune_domain::flows::GitOid>,
    ) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.update_worktree_head(worktree_head.cloned());
        }
        dirty
    }

    #[must_use]
    pub fn findings_pinned_refresh_source(
        &self,
        force: bool,
    ) -> Option<(
        lune_protocol::github::GitHubPullPage,
        ReviewSource,
        lune_domain::flows::GitOid,
    )> {
        self.layout
            .findings
            .values()
            .find_map(|pane| pane.pinned_refresh_source(force))
    }

    #[must_use]
    pub fn is_drafting_in_findings(&self) -> bool {
        self.layout
            .findings
            .values()
            .any(FindingsPane::is_capturing_keys)
    }

    #[must_use]
    pub fn all_findings_pinned(&self) -> bool {
        !self.layout.findings.is_empty()
            && self.layout.findings.values().all(FindingsPane::is_pinned)
    }

    #[must_use]
    pub fn findings_needs_sync(
        &self,
        pr: &lune_protocol::github::GitHubPullPage,
        exact_source: Option<&ReviewSource>,
        diff_head: Option<&lune_domain::flows::GitOid>,
        force: bool,
    ) -> bool {
        self.layout
            .findings
            .values()
            .any(|pane| pane.needs_sync(pr, exact_source, diff_head, force))
    }

    #[must_use]
    pub fn apply_findings_sync(
        &mut self,
        target: &FindingsSyncTarget,
        outcome: Option<&LoadOutcome>,
        force: bool,
    ) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.apply_sync(target.clone(), outcome.cloned(), force);
        }
        dirty
    }

    #[must_use]
    pub fn apply_pinned_findings(
        &mut self,
        pr: &lune_protocol::github::GitHubPullPage,
        worktree_head: Option<&lune_domain::flows::GitOid>,
        outcome: &LoadOutcome,
    ) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.apply_pinned(pr.clone(), worktree_head.cloned(), outcome.clone());
        }
        dirty
    }

    #[must_use]
    pub fn apply_pinned_findings_unavailable(
        &mut self,
        reason: &FindingsUnavailableReason,
    ) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.apply_pinned_unavailable(reason.clone());
        }
        dirty
    }

    #[must_use]
    pub fn apply_pinned_findings_refresh(
        &mut self,
        source: &ReviewSource,
        head_sha: &lune_domain::flows::GitOid,
        worktree_head: Option<&lune_domain::flows::GitOid>,
        outcome: &LoadOutcome,
    ) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.apply_pinned_refresh(
                source,
                head_sha,
                worktree_head.cloned(),
                outcome.clone(),
            );
        }
        dirty
    }

    #[must_use]
    pub fn apply_review_mutation_result(
        &mut self,
        mutation: &ReviewMutation,
        outcome: &Result<luned::flows::review_store::UpdateOutcome, String>,
    ) -> (bool, Option<String>) {
        let mut dirty = false;
        let mut notice = None;
        let updated_report = match outcome {
            Ok(luned::flows::review_store::UpdateOutcome::Saved { report, pr_summary }) => {
                Some((report.clone(), pr_summary.clone()))
            }
            Ok(luned::flows::review_store::UpdateOutcome::Conflict {
                latest_report,
                latest_summary,
            }) => Some((latest_report.clone(), latest_summary.clone())),
            Err(_) => None,
        };
        match mutation.origin {
            ReviewMutationOrigin::FindingsPane => {
                let mut applied_primary = false;
                for pane in self.layout.findings.values_mut() {
                    if !applied_primary {
                        let (pane_dirty, pane_notice) =
                            pane.apply_mutation_result(mutation, outcome.clone());
                        if pane_dirty || pane_notice.is_some() {
                            dirty |= pane_dirty;
                            notice = pane_notice;
                            applied_primary = true;
                            continue;
                        }
                    }
                    if let Some((report, summary)) = &updated_report {
                        dirty |=
                            pane.apply_external_update(&mutation.source, report, summary.as_ref());
                    }
                }
                if let Some((report, summary)) = &updated_report {
                    for pane in self.layout.reviews.values_mut() {
                        dirty |=
                            pane.apply_external_update(&mutation.source, report, summary.as_ref());
                    }
                }
            }
            ReviewMutationOrigin::ReviewPane => {
                let mut applied_primary = false;
                for pane in self.layout.reviews.values_mut() {
                    if !applied_primary {
                        let (pane_dirty, pane_notice) =
                            pane.apply_mutation_result(mutation, outcome.clone());
                        if pane_dirty || pane_notice.is_some() {
                            dirty |= pane_dirty;
                            notice = pane_notice;
                            applied_primary = true;
                            continue;
                        }
                    }
                    if let Some((report, summary)) = &updated_report {
                        dirty |=
                            pane.apply_external_update(&mutation.source, report, summary.as_ref());
                    }
                }
                if let Some((report, summary)) = &updated_report {
                    for pane in self.layout.findings.values_mut() {
                        dirty |=
                            pane.apply_external_update(&mutation.source, report, summary.as_ref());
                    }
                }
            }
        }
        (dirty, notice)
    }

    #[must_use]
    pub fn select_finding_in_findings(&mut self, id: &lune_domain::reviews::FindingId) -> bool {
        let mut dirty = false;
        for pane in self.layout.findings.values_mut() {
            dirty |= pane.select_finding(id);
        }
        dirty
    }

    #[must_use]
    pub fn jump_review_to_finding(&mut self, id: &lune_domain::reviews::FindingId) -> bool {
        let mut dirty = false;
        for pane in self.layout.reviews.values_mut() {
            dirty |= pane.jump_to_finding_id(id);
        }
        dirty
    }

    #[must_use]
    pub fn review_comments(&self) -> Option<&CommentBuffer> {
        self.layout
            .focused()
            .and_then(|view| self.layout.reviews.get(&view))
            .map(ReviewPane::local_comments)
    }

    pub fn set_review_comments(&mut self, comments: &CommentBuffer) {
        assert!(self.layout.reviews.len() <= LAYOUT_VIEWS_MAX);
        for pane in self.layout.reviews.values_mut() {
            pane.set_local_comments(comments.clone());
        }
    }

    #[must_use]
    pub fn active_pane(&self) -> ActivePane {
        let Some(view) = self.layout.focused() else {
            return ActivePane::Plain;
        };
        if self.layout.awaiting.is_some() {
            return ActivePane::Plain;
        }
        if let Some(pane) = self.layout.reviews.get(&view) {
            return if pane.is_capturing_keys() {
                ActivePane::Plain
            } else {
                ActivePane::Review {
                    findings: pane.findings_context(),
                    diff: pane.diff_context(),
                }
            };
        }
        if let Some(pane) = self.layout.findings.get(&view) {
            return ActivePane::Findings(pane.findings_context());
        }
        if let Some(pane) = self.layout.files.get(&view) {
            return if pane.is_capturing_keys() {
                ActivePane::Plain
            } else {
                ActivePane::File(pane.pane_context())
            };
        }
        if self.dashboard_need().is_some() {
            return ActivePane::DashboardNeed;
        }
        if self.dashboard_automation().is_some() {
            return ActivePane::DashboardAutomation;
        }
        self.scrollback_context()
            .map_or(ActivePane::Plain, ActivePane::Scrollback)
    }

    #[must_use]
    pub fn dashboard_need(&self) -> Option<&NeedTarget> {
        let view = self.layout.focused()?;
        self.layout.dashboards.get(&view)?.chosen_need()
    }

    #[must_use]
    pub fn dashboard_automation(&self) -> Option<&AutomationTarget> {
        let view = self.layout.focused()?;
        self.layout.dashboards.get(&view)?.chosen_automation()
    }

    #[must_use]
    pub fn file_command(&mut self, command: FileCommand) -> FileAction {
        let Some(view) = self.layout.focused() else {
            return FileAction::None;
        };
        self.layout
            .files
            .get_mut(&view)
            .map_or(FileAction::None, |pane| pane.run_command(command))
    }

    fn scrollback_context(&self) -> Option<ScrollbackContext> {
        let key = self.layout.focused_key()?;
        if !self.layout.screens.contains_key(&key) || self.layout.visual_typing() {
            return None;
        }
        let (selecting, has_search) = match self.layout.active_visual() {
            Some(session) => (
                session.is_selecting(),
                session.cursor.search_query().is_some(),
            ),
            None => (false, false),
        };
        Some(ScrollbackContext {
            selecting,
            has_search,
        })
    }

    #[must_use]
    pub fn scrollback_command(&mut self, command: ScrollbackCommand) -> VisualKeyed {
        self.layout.go_prefix = GoPrefix::Idle;
        let mux_socket = self
            .watcher
            .as_ref()
            .and_then(|watcher| watcher.mux_socket.as_deref());
        let Some((session, screen)) = self.layout.ensure_active_visual() else {
            return VisualKeyed::Ignored;
        };
        let mut active = ActiveVisual {
            number: self.number,
            events: &self.events,
            session,
            screen,
            mux_socket,
        };
        let (keyed, scroll) = active.run_command(command);
        if let Some((terminal, scroll)) = scroll {
            self.type_in(terminal, typed::Event::Scroll(scroll));
        }
        keyed
    }

    #[must_use]
    pub fn review_command(
        &mut self,
        command: ReviewCommand,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        let Some(view) = self.layout.focused() else {
            return ReviewAction::None;
        };
        if let Some(pane) = self.layout.findings.get_mut(&view) {
            return match pane.run_command(command, shortcuts) {
                FindingsAction::None | FindingsAction::Redraw => ReviewAction::None,
                FindingsAction::Reload => ReviewAction::Reload,
                FindingsAction::Mutate(mutation) => ReviewAction::MutateFindings(mutation),
                FindingsAction::Notice(message) => ReviewAction::Notice(message),
                FindingsAction::JumpToDiff {
                    finding_id,
                    pr,
                    head_sha,
                } => ReviewAction::JumpToDiff {
                    finding_id,
                    pr,
                    head_sha,
                },
                FindingsAction::StartFix {
                    pr,
                    reviewed_head,
                    finding_ids,
                } => ReviewAction::StartFix {
                    pr: Some(pr),
                    reviewed_head,
                    finding_ids,
                },
                FindingsAction::PostComments { pr } => ReviewAction::PostComments { pr: Some(pr) },
                FindingsAction::AckPull { pr } => ReviewAction::AckPull { pr: Some(pr) },
                FindingsAction::FileFollowUp {
                    pr,
                    source,
                    head_sha,
                    finding,
                } => ReviewAction::FileFollowUp {
                    pr: Some(pr),
                    source,
                    head_sha,
                    finding,
                },
            };
        }
        self.layout
            .reviews
            .get_mut(&view)
            .map_or(ReviewAction::None, |pane| {
                pane.run_command(command, shortcuts)
            })
    }

    #[must_use]
    pub fn review_diff_command(
        &mut self,
        command: ReviewDiffCommand,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        self.layout
            .focused()
            .and_then(|view| self.layout.reviews.get_mut(&view))
            .map_or(ReviewAction::None, |pane| {
                pane.run_diff_command(command, has_capacity, shortcuts)
            })
    }

    #[must_use]
    pub fn focused_sleeping(&self) -> Option<ViewId> {
        let view = self.layout.laid()?.focused()?;
        matches!(view.found, Found::Sleeping { .. }).then_some(view.id)
    }

    #[must_use]
    pub fn focused_kind(&self) -> FocusedKind {
        self.layout.focused_kind()
    }

    #[must_use]
    pub fn focused_view(&self) -> Option<FocusedView> {
        let view = self.layout.laid()?.focused()?;
        Some(match &view.found {
            Found::Key { key, .. } => FocusedView::Terminal {
                id: view.id,
                key: Some(*key),
            },
            Found::Lost | Found::Looking => FocusedView::Terminal {
                id: view.id,
                key: None,
            },
            Found::Sleeping { harness } => FocusedView::Sleeping {
                id: view.id,
                harness: *harness,
            },
            Found::Welcome => FocusedView::Welcome,
            Found::Review => FocusedView::Review {
                title: self.layout.view_title(view),
            },
            Found::Findings => FocusedView::Findings {
                title: self.layout.findings.get(&view.id).map_or_else(
                    || review_findings::TAB.to_owned(),
                    FindingsPane::status_title,
                ),
            },
            Found::Dashboard => FocusedView::Dashboard,
            Found::File(path) => FocusedView::File {
                title: path.to_string(),
            },
            Found::Board => FocusedView::Board,
        })
    }

    fn lose_stream(&mut self, now: Instant) {
        self.show = ShowStream::Disconnected;
        self.layout.stream_lost(now);
    }

    pub fn heard(&mut self, event: Heard) -> Heeded {
        match event {
            Heard::Laid { laid, heard } => {
                let now = Instant::now();
                self.laid_in = Some(laid.worktree());
                let followed = self.layout.followed(&laid, now);
                if followed {
                    self.opened
                        .insert(self.layout.worktree, WorktreeOpen::Ready);
                }
                let was_live = self.show.is_live();
                let laid_changed = laid.worktree() == self.layout.worktree
                    && self.layout.laid.as_ref() != Some(&laid);
                let mut emptied = false;
                match self.layout.laid_out(laid) {
                    LaidOut::Ignored => {}
                    LaidOut::Shown => {
                        self.show.mark_live();
                        if self.opened.get(&self.layout.worktree) == Some(&WorktreeOpen::Requested)
                        {
                            self.opened
                                .insert(self.layout.worktree, WorktreeOpen::Ready);
                        }
                        self.layout.heard_laid(heard, now);
                    }
                    LaidOut::Emptied => {
                        self.show.mark_live();
                        self.layout.heard_laid(heard, now);
                        match self.opened.get(&self.layout.worktree) {
                            None => {
                                self.opened
                                    .insert(self.layout.worktree, WorktreeOpen::Ready);
                                self.ask_focus(FocusAsked::Open {
                                    beside: Beside::Alone,
                                    opens: Opens::Shell,
                                });
                            }
                            Some(WorktreeOpen::Requested) => {}
                            Some(WorktreeOpen::Ready) => emptied = true,
                        }
                    }
                }
                self.watch();
                if let Some(notice) = self.send_unsent() {
                    self.record_notice(notice);
                }
                let became_live = !was_live && self.show.is_live();
                match (emptied, followed, laid_changed || became_live) {
                    (true, ..) => Heeded::Emptied,
                    (false, true, _) => Heeded::Followed,
                    (false, false, true) => Heeded::Changed,
                    (false, false, false) => Heeded::Quiet,
                }
            }
            Heard::Edged {
                worktree,
                direction,
                step,
                heard,
            } => {
                match self
                    .layout
                    .heard_edged(worktree, direction, step, heard, Instant::now())
                {
                    EdgeHeard::Crosses(across) => Heeded::Edged(across),
                    EdgeHeard::Stayed => {
                        if let Some(notice) = self.send_unsent() {
                            self.record_notice(notice);
                        }
                        Heeded::Quiet
                    }
                    EdgeHeard::Ignored => Heeded::Quiet,
                }
            }
            Heard::Sent(worktree) => Heeded::Sent(worktree),
            Heard::Left(worktree) => {
                self.opened.remove(&worktree);
                if !self.layout.left(worktree, Instant::now()) {
                    return Heeded::Quiet;
                }
                self.watch();
                Heeded::Emptied
            }
            Heard::Refused { why, heard } => {
                self.layout.heard_refused(heard, Instant::now());
                log::say(&format!("luned refused layout request: {why}"));
                Heeded::Note(format!(
                    "{} ({why})",
                    copy_format(CatalogEntry::Service(ServiceState::RequestRefused)).summary()
                ))
            }
            Heard::Forgotten(why) => {
                self.lose_stream(Instant::now());
                Heeded::Forgotten(why)
            }
            Heard::Lost(why) => {
                self.lose_stream(Instant::now());
                Heeded::Lost(why)
            }
        }
    }

    fn lost(&mut self, why: String) -> Result<(), String> {
        self.lose_stream(Instant::now());
        Err(why)
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        self.pending_notices.drain(..).collect()
    }

    fn record_notice(&mut self, notice: String) {
        if self.pending_notices.len() >= PENDING_NOTICES_MAX {
            self.pending_notices.pop_front();
        }
        self.pending_notices.push_back(notice);
        assert!(self.pending_notices.len() <= PENDING_NOTICES_MAX);
    }

    fn note_dropped_unacked(&mut self, dropped: usize, why: &str) {
        if dropped == 0 {
            return;
        }
        let word = if dropped == 1 { "input" } else { "inputs" };
        let notice = format!("Dropped {dropped} unacknowledged {word}: {why}");
        log::say(&notice);
        self.record_notice(notice);
    }

    fn watch(&mut self) {
        self.watch_wanted();
        self.tell_focus();
    }

    fn tell_focus(&mut self) {
        let focused = match self.layout.laid_typing() {
            Typing::Into(key) if self.focused => Some(key),
            Typing::Into(_) | Typing::Later | Typing::Never => None,
        };
        let Some(watcher) = &mut self.watcher else {
            return;
        };
        if watcher.focus_told == focused {
            return;
        }
        let tell = |key, focused| {
            let event = typed::Event::Focus(api::Focus { focused });
            watcher.viewer.typed(key, event);
        };
        if let Some(left) = watcher.focus_told
            && watcher.showing.contains(&left)
        {
            tell(left, false);
        }
        if let Some(key) = focused {
            assert!(
                watcher.showing.contains(&key),
                "a watcher shows the focused terminal"
            );
            tell(key, true);
        }
        watcher.focus_told = focused;
    }

    fn watch_wanted(&mut self) {
        let wanted = self.layout.wanted();
        let dropped = self.unacked.retain_terminals(&wanted);
        self.note_dropped_unacked(dropped, "terminal closed or no longer shown");
        match &mut self.watcher {
            Some(watcher) if watcher.showing == wanted => {}
            Some(watcher) => {
                watcher.viewer.show(wanted.clone());
                watcher.showing = wanted;
            }
            None if wanted.is_empty() => {}
            None if self.watched_at.is_some_and(|at| at.elapsed() < AGAIN) => {}
            None => {
                self.watched_at = Some(Instant::now());
                let reach = match self.reach() {
                    Ok(reach) => reach,
                    Err(why) => {
                        if self.unwatched_why.as_ref() != Some(&why) {
                            log::say(&format!("view {} watches nothing yet: {why}", self.number));
                            self.unwatched_why = Some(why);
                        }
                        return;
                    }
                };
                self.unwatched_why = None;
                self.watchers += 1;
                let (number, watcher, events) = (self.number, self.watchers, self.events.to_loop());
                let greeting = self.greeting;
                let told = move |seen| {
                    drop(events.send(Event::Seen {
                        number,
                        watcher,
                        seen,
                    }));
                };
                let mux_socket = match &reach {
                    Reach::Mux { socket, .. } => Some(socket.clone()),
                    Reach::On { .. } => None,
                };
                let viewer = viewer::start_with_session(
                    reach,
                    greeting,
                    Some(self.client_session_id.clone()),
                    told,
                );
                viewer.show(wanted.clone());
                for (terminal, seq, event) in self.unacked.replay_for(&wanted) {
                    viewer.typed_sequenced(terminal, event, seq);
                }
                self.watcher = Some(Watcher {
                    number: watcher,
                    viewer,
                    showing: wanted,
                    mux_socket,
                    ack_support: AckSupport::Unknown,
                    focus_told: None,
                });
            }
        }
    }

    fn reach(&self) -> Result<Reach, String> {
        let Some(folder) = self.folder.as_ref() else {
            return Err(no_service());
        };
        let destination = match self.at() {
            Where::Here { runs_in } => {
                let socket = luned::mux::own::server::socket();
                let socket = socket.map_err(|failure| failure.to_string())?;
                return Ok(Reach::Mux { socket, runs_in });
            }
            Where::On(destination) => destination,
        };
        match folder::open(folder.as_path()) {
            Ok(Some(luned)) => Ok(Reach::On { luned, destination }),
            Ok(None) => Err(no_service()),
            Err(refusal) => Err(refusal.to_string()),
        }
    }

    pub fn seen(&mut self, watcher: u64, seen: Seen) -> Heeded {
        let Some(watching) = self.watcher.as_mut().filter(|it| it.number == watcher) else {
            return Heeded::Quiet;
        };
        let framed = match seen {
            Seen::Frame(framed) => {
                if watching.ack_support == AckSupport::Unknown {
                    watching.ack_support = AckSupport::Unsupported;
                    self.unacked.clear_all();
                }
                framed
            }
            Seen::Copied(held) => return held.take(|copied| self.seen_copied(watcher, copied)),
            Seen::InputAck { terminal, ack_seq } => {
                watching.ack_support = AckSupport::Supported;
                if watching.showing.contains(&terminal) {
                    self.unacked.ack(terminal, ack_seq);
                }
                return Heeded::Quiet;
            }
            Seen::Refused(why) => {
                log::say(&format!("lune-mux refused viewer request: {why}"));
                return Heeded::Note(
                    copy_format(CatalogEntry::Pane(PaneState::ActionRefused)).render(),
                );
            }
            Seen::Lost(why) => {
                self.unwatch();
                log::say(&format!("viewer connection lost: {why}"));
                return Heeded::Note(
                    copy_format(CatalogEntry::Pane(PaneState::Reconnecting)).render(),
                );
            }
        };
        if !self
            .watcher
            .as_ref()
            .is_some_and(|it| it.showing.contains(&framed.frame().terminal()))
        {
            return Heeded::Quiet;
        }
        framed.take(|frame| match self.layout.framed(frame) {
            Ok(true) => Heeded::Changed,
            Ok(false) => Heeded::Quiet,
            Err(why) => {
                self.unwatch();
                log::say(&format!("lune-mux sent invalid frame update: {why}"));
                Heeded::Note(copy_format(CatalogEntry::Pane(PaneState::UnexpectedOutput)).render())
            }
        })
    }

    fn seen_copied(&self, watcher: u64, copied: Copied) -> Heeded {
        let Some(watching) = self.watcher.as_ref().filter(|it| it.number == watcher) else {
            return Heeded::Quiet;
        };
        let (terminal, text) = copied.into_parts();
        if !watching.showing.contains(&terminal) {
            return Heeded::Quiet;
        }
        if self.layout.laid_focused_terminal() != Some(terminal) {
            return Heeded::Quiet;
        }
        assert_ne!(
            Some(terminal),
            self.layout.runs_in,
            "lune never echoes a copy from its own host terminal"
        );
        Heeded::Copy(Excerpt::from(text))
    }

    fn unwatch(&mut self) {
        self.watcher = None;
        self.layout.screens.clear();
        self.layout.visual = None;
    }

    pub fn ticked(&mut self) -> Result<(), String> {
        let shown = if self.show.is_disconnected() && self.shown_at.elapsed() >= AGAIN {
            self.shown()
        } else {
            Ok(())
        };
        if self.watcher.is_none() {
            self.watch();
            if let Some(notice) = self.send_unsent() {
                self.record_notice(notice);
            }
        }
        if let Some(notice) = self.unacked.take_stall_notice(Instant::now()) {
            self.record_notice(notice);
        }
        shown
    }

    fn ask(&mut self, asked: LayoutAsked) {
        if let Some(show) = self.show.active() {
            show.ask(asked);
        }
    }

    fn ask_focus(&mut self, asked: FocusAsked) {
        enum WaitKind {
            Focus,
            NonTerminal,
            Step(NonZeroU64),
        }
        let wait_kind = match &asked {
            FocusAsked::Step { step, .. } => WaitKind::Step(*step),
            FocusAsked::Welcome
            | FocusAsked::Review
            | FocusAsked::Findings
            | FocusAsked::Dashboard
            | FocusAsked::File(_)
            | FocusAsked::Board => WaitKind::NonTerminal,
            FocusAsked::Go(_)
            | FocusAsked::Tab(_)
            | FocusAsked::Open { .. }
            | FocusAsked::OpenIn { .. }
            | FocusAsked::Close(_)
            | FocusAsked::Focus(_) => WaitKind::Focus,
        };
        if let Some(show) = self.show.active_mut() {
            let ask = show.ask_focus(asked);
            let waiting = match wait_kind {
                WaitKind::Focus => WaitingFor::Focus(ask),
                WaitKind::NonTerminal => WaitingFor::NonTerminal(ask),
                WaitKind::Step(step) => WaitingFor::Step { ask, step },
            };
            self.layout.await_focus(waiting, Instant::now());
        }
    }

    pub fn focus_view(&mut self, view: ViewId) {
        self.ask_focus(FocusAsked::Focus(view));
    }

    pub fn take_back(&mut self, view: ViewId) {
        self.ask(LayoutAsked::TakeBack(view));
    }

    pub fn grow(&mut self, growth: Growth) {
        self.ask(LayoutAsked::Resize {
            sides: Sides::Every,
            growth,
        });
    }

    #[must_use]
    pub fn resize_pane(&mut self, side: Direction, growth: Growth) -> Option<&'static str> {
        match self.pane_layout() {
            menu::PaneLayout::Zoomed => return Some("unzoom first to resize panes"),
            menu::PaneLayout::Single => return Some("no other pane to resize"),
            menu::PaneLayout::Split => {}
        }
        if !self.layout.has_neighbor(side) {
            return Some(match side {
                Direction::Left => "no pane to the left to resize",
                Direction::Right => "no pane to the right to resize",
                Direction::Up => "no pane above to resize",
                Direction::Down => "no pane below to resize",
            });
        }
        self.ask(LayoutAsked::Resize {
            sides: Sides::One(side),
            growth,
        });
        None
    }

    #[must_use]
    pub fn stretch_pane(&mut self, along: Towards, growth: Growth) -> Option<&'static str> {
        match self.pane_layout() {
            menu::PaneLayout::Zoomed => return Some("unzoom first to resize panes"),
            menu::PaneLayout::Single => return Some("no other pane to resize"),
            menu::PaneLayout::Split => {}
        }
        let side = self
            .layout
            .stretched_side(along)
            .expect("a split tab focuses a pane");
        if !self.layout.has_neighbor(side) {
            let opposite = match along {
                Towards::Right => Direction::Right,
                Towards::Down => Direction::Down,
            };
            assert!(
                !self.layout.has_neighbor(opposite),
                "stretched_side prefers the far side when a neighbor exists there"
            );
            return Some(match along {
                Towards::Right => "no pane to the left or right to resize",
                Towards::Down => "no pane above or below to resize",
            });
        }
        self.ask(LayoutAsked::Resize {
            sides: Sides::One(side),
            growth,
        });
        None
    }

    #[must_use]
    pub fn swap_pane(&mut self, direction: Direction) -> Option<&'static str> {
        match self.pane_layout() {
            menu::PaneLayout::Zoomed => return Some("unzoom first to swap panes"),
            menu::PaneLayout::Single => return Some("no other pane to swap"),
            menu::PaneLayout::Split => {}
        }
        if !self.layout.has_neighbor(direction) {
            return Some(match direction {
                Direction::Left => "no pane to the left to swap",
                Direction::Right => "no pane to the right to swap",
                Direction::Up => "no pane above to swap",
                Direction::Down => "no pane below to swap",
            });
        }
        self.ask(LayoutAsked::Move(Step::Direction(direction)));
        None
    }

    #[must_use]
    pub fn zoomed(&self) -> bool {
        self.layout.zoomed()
    }

    #[must_use]
    pub fn foreign_size(&self) -> Option<ForeignSize> {
        self.layout.foreign_size()
    }

    fn ask_take_size(&mut self) {
        if self.layout.needs_take_size()
            && let Some(show) = self.show.active()
        {
            self.layout.take_size_asked = true;
            show.ask(LayoutAsked::TakeSize);
        }
    }

    #[must_use]
    pub fn take_size(&mut self) -> Option<&'static str> {
        match self.layout.size_standing() {
            SizeStanding::Foreign(ForeignSize::CanTake { .. }) => {
                self.ask_take_size();
                None
            }
            SizeStanding::Foreign(ForeignSize::InTerminal) => {
                Some("cannot take size inside its own terminal")
            }
            SizeStanding::Owned => Some("this window already owns the layout size"),
            SizeStanding::Untold => Some("luned has not said who owns the layout size"),
        }
    }

    #[must_use]
    pub fn can_zoom(&self) -> bool {
        self.layout
            .laid()
            .is_some_and(|laid| laid.in_tab().nth(1).is_some())
    }

    #[must_use]
    pub fn pane_layout(&self) -> menu::PaneLayout {
        let zoomed = self.zoomed();
        let can_zoom = self.can_zoom();
        if zoomed {
            assert!(can_zoom, "a zoomed tab holds more than one pane");
            menu::PaneLayout::Zoomed
        } else if can_zoom {
            menu::PaneLayout::Split
        } else {
            menu::PaneLayout::Single
        }
    }

    #[must_use]
    pub fn zoom_pane(&mut self) -> Option<&'static str> {
        match self.pane_layout() {
            menu::PaneLayout::Single => Some("cannot zoom a single pane"),
            menu::PaneLayout::Split | menu::PaneLayout::Zoomed => {
                self.ask(LayoutAsked::Fullscreen);
                None
            }
        }
    }

    pub fn step(&mut self, direction: Direction) {
        self.steps = self.steps.checked_add(1).expect("steps fit in u64");
        let step = NonZeroU64::new(self.steps).expect("steps count up from 1");
        self.ask_focus(FocusAsked::Step { direction, step });
    }

    pub fn forget_step(&mut self) {
        self.layout.forget_step(Instant::now());
    }

    pub fn stayed_at_edge(&mut self) {
        self.layout.stayed_at_edge(Instant::now());
        if let Some(notice) = self.send_unsent() {
            self.record_notice(notice);
        }
    }

    pub fn crossed_edge(&mut self) {
        self.layout.crossed_edge(Instant::now());
    }

    pub fn go(&mut self, on: &Machine, worktree: WorktreeId) -> Result<(), String> {
        if *on != self.machine {
            let (number, folder, on) = (self.number + 1, self.folder.clone(), on.clone());
            let (size, greeting, here) = (self.size, self.greeting, self.runs_in_here);
            let (events, focused) = (self.events.clone(), self.focused);
            let shown;
            (*self, shown) =
                Viewed::start(number, folder, on, worktree, size, greeting, here, &events);
            self.focus(focused);
            return shown;
        }
        if worktree == self.layout.worktree {
            return Ok(());
        }
        self.opened.remove(&worktree);
        self.layout.go(worktree, Instant::now());
        self.ask_focus(FocusAsked::Go(worktree));
        self.watch();
        Ok(())
    }

    fn mark_opening(&mut self) {
        let state = if self.layout.laid().is_some_and(|laid| !laid.is_empty()) {
            WorktreeOpen::Ready
        } else {
            WorktreeOpen::Requested
        };
        self.opened.entry(self.layout.worktree).or_insert(state);
    }

    pub fn welcome(&mut self) {
        self.mark_opening();
        self.ask_focus(FocusAsked::Welcome);
    }

    pub fn review(&mut self) {
        self.mark_opening();
        self.ask_focus(FocusAsked::Review);
    }

    pub fn open_or_focus_review(&mut self) {
        let existing = self
            .layout
            .laid()
            .and_then(|laid| laid.views().find(|view| view.found == Found::Review))
            .map(|view| view.id);
        if let Some(view) = existing {
            self.focus_view(view);
        } else {
            self.review();
        }
    }

    pub fn findings(&mut self) {
        self.mark_opening();
        self.ask_focus(FocusAsked::Findings);
    }

    pub fn dashboard(&mut self) {
        self.mark_opening();
        self.ask_focus(FocusAsked::Dashboard);
    }

    pub fn open_file(&mut self, path: RelativePath) {
        for pane in self.layout.files.values_mut() {
            if *pane.path() == path {
                pane.mark_unread();
            }
        }
        self.mark_opening();
        self.ask_focus(FocusAsked::File(path));
    }

    #[must_use]
    pub fn start_file_reads(&mut self) -> Vec<RelativePath> {
        let drawn: Vec<ViewId> = self
            .layout
            .drawn()
            .into_iter()
            .map(|(view, _)| view.id)
            .collect();
        drawn
            .into_iter()
            .filter_map(|id| self.layout.files.get_mut(&id)?.start_read())
            .collect()
    }

    pub fn file_loaded(
        &mut self,
        worktree: WorktreeId,
        path: &RelativePath,
        read: &Result<ReadFileContent, String>,
    ) -> bool {
        if self.layout.worktree != worktree {
            return false;
        }
        let mut changed = false;
        for pane in self.layout.files.values_mut() {
            if pane.path() == path {
                pane.loaded(read.clone());
                changed = true;
            }
        }
        changed
    }

    #[must_use]
    pub fn has_dashboard(&self) -> bool {
        !self.layout.dashboards.is_empty()
    }

    pub fn board(&mut self) {
        self.mark_opening();
        self.ask_focus(FocusAsked::Board);
    }

    #[must_use]
    pub fn has_board(&self) -> bool {
        !self.layout.boards.is_empty()
    }

    pub fn show_flow_board(
        &mut self,
        board: &Arc<flow_board::Board>,
        tab: Option<BoardTab>,
        spinner: SpinnerFrame,
    ) {
        for pane in self.layout.boards.values_mut() {
            pane.show(Arc::clone(board), spinner);
            if let Some(tab) = tab {
                pane.turn_to(tab);
            }
        }
    }

    #[must_use]
    pub fn selected_card(&self) -> Option<&flow_board::Card> {
        if !self.layout.showing_board() {
            return None;
        }
        let focused = self.layout.focused()?;
        self.layout.boards.get(&focused)?.selected()
    }

    #[must_use]
    pub fn board_cadence(&self) -> Cadence {
        let mut cadence = Cadence::default();
        for (view, _) in self.layout.drawn() {
            if let Some(pane) = self.layout.boards.get(&view.id) {
                cadence.merge(pane.cadence());
            }
        }
        cadence
    }

    #[must_use]
    pub fn drags_card(&self) -> bool {
        self.layout.boards.values().any(BoardPane::is_dragging)
    }

    pub fn show_board(&mut self, board: &Arc<Board>) {
        for pane in self.layout.dashboards.values_mut() {
            pane.show(Arc::clone(board));
        }
    }

    #[must_use]
    pub fn automation_detail_loaded(
        &mut self,
        target: &dashboard::AutomationTarget,
        result: &Result<dashboard::AutomationDetail, String>,
    ) -> bool {
        let mut changed = false;
        for pane in self.layout.dashboards.values_mut() {
            changed |= pane.automation_detail_loaded(target, result);
        }
        changed
    }

    #[must_use]
    pub fn diff_loaded(
        &mut self,
        worktree: WorktreeId,
        loaded: &Result<Arc<LoadedDiff>, String>,
        revision: NonZeroU64,
    ) -> bool {
        if self.layout.worktree != worktree {
            return false;
        }
        let mut changed = false;
        for pane in self.layout.reviews.values_mut() {
            changed |= pane.loaded(loaded.clone(), revision);
        }
        changed
    }

    pub fn arrange(&mut self, arranged: Arranged) {
        self.ask(LayoutAsked::Arrange(arranged));
    }

    pub fn open(&mut self, opens: Opens, placing: Placing) {
        self.mark_opening();
        let beside = match placing {
            Placing::Split => Beside::Focused,
            Placing::SplitTowards(towards) => Beside::Towards(towards),
            Placing::Tab => Beside::Tab,
        };
        self.ask_focus(FocusAsked::Open { beside, opens });
    }

    pub fn open_in(&mut self, folder: Dir, opens: Opens) {
        self.mark_opening();
        self.ask_focus(FocusAsked::OpenIn { folder, opens });
    }

    pub fn step_tab(&mut self, order: Order) {
        self.ask_focus(FocusAsked::Tab(order));
    }

    #[must_use]
    pub fn tabs(
        &mut self,
        worktree_tabs: Option<WorktreeTabs>,
        titles: Option<&BTreeMap<ViewId, String>>,
    ) -> bool {
        let tabs_changed = self.layout.worktree_tabs != worktree_tabs;
        if tabs_changed {
            self.layout.worktree_tabs = worktree_tabs;
        }
        let titles_changed = match titles {
            Some(titles) => {
                if self.layout.titles == *titles {
                    false
                } else {
                    self.layout.titles.clone_from(titles);
                    true
                }
            }
            None => {
                if self.layout.titles.is_empty() {
                    false
                } else {
                    self.layout.titles.clear();
                    true
                }
            }
        };
        tabs_changed || titles_changed
    }

    pub fn resize(&mut self, columns: NonZeroU16, rows: NonZeroU16) {
        let size = layout_size(columns, rows);
        if size == self.size {
            return;
        }
        self.size = size;
        self.layout.viewport = Some(size.get());
        self.ask(LayoutAsked::Size(size));
    }

    fn type_in(&self, key: TerminalKey, event: typed::Event) {
        if let Some(watcher) = &self.watcher
            && watcher.showing.contains(&key)
        {
            watcher.viewer.typed(key, event);
        }
    }

    #[must_use]
    fn flush_unsent_to_unacked(&mut self, now: Instant) -> Option<String> {
        let ((), key, events) = self.layout.take_unsent(Some(()), now)?;
        if events.iter().any(takes_size_event) {
            self.ask_take_size();
        }
        let mut rejected = None;
        for prior in events {
            if !UnackedInputs::is_replayable(&prior) {
                continue;
            }
            if let Err(notice) = self.unacked.push(key, prior, now) {
                log::say(&notice);
                if rejected.is_none() {
                    rejected = Some(notice);
                }
            }
        }
        rejected
    }

    #[must_use]
    fn type_focused(&mut self, event: typed::Event) -> Option<String> {
        let now = Instant::now();
        if self.watcher.is_none()
            && UnackedInputs::is_replayable(&event)
            && let Typing::Into(key) = self.layout.typing()
        {
            if takes_size_event(&event) {
                self.ask_take_size();
            }
            let mut rejected = self.flush_unsent_to_unacked(now);
            if let Err(notice) = self.unacked.push(key, event, now) {
                log::say(&notice);
                if rejected.is_none() {
                    rejected = Some(notice);
                }
            }
            return rejected;
        }
        self.layout.keep_unsent(event, now);
        self.send_unsent()
    }

    #[must_use]
    fn send_unsent(&mut self) -> Option<String> {
        let now = Instant::now();
        let ((), key, events) = self
            .layout
            .take_unsent(self.watcher.is_some().then_some(()), now)?;
        let takes_size = events.iter().any(takes_size_event);
        if takes_size {
            self.ask_take_size();
        }
        let ack_support = self
            .watcher
            .as_ref()
            .expect("watcher present when take_unsent succeeded")
            .ack_support;
        let mut rejected = None;
        for event in events {
            let watcher = self
                .watcher
                .as_ref()
                .expect("watcher present when take_unsent succeeded");
            assert!(
                watcher.showing.contains(&key),
                "a watcher shows each terminal laid out"
            );
            if UnackedInputs::is_replayable(&event) && ack_support != AckSupport::Unsupported {
                match self.unacked.push(key, event.clone(), now) {
                    Ok(seq) => watcher.viewer.typed_sequenced(key, event, seq),
                    Err(notice) => {
                        log::say(&notice);
                        if rejected.is_none() {
                            rejected = Some(notice);
                        }
                    }
                }
            } else {
                watcher.viewer.typed(key, event);
            }
        }
        rejected
    }

    #[must_use]
    pub fn key(
        &mut self,
        key: &KeyEvent,
        input: u64,
        has_comment_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> (Heeded, ReviewAction) {
        let unselected = self.unselect();
        let plain = if unselected {
            Heeded::Changed
        } else {
            Heeded::Quiet
        };
        if self.layout.held_after_close(key) {
            return (plain, ReviewAction::None);
        }
        if let Some(view) = self.layout.phone_controlled() {
            let pressed = key.kind == KeyEventKind::Press && key.modifiers.is_empty();
            if pressed && key.code == KeyCode::Enter {
                self.take_back(view);
                return (Heeded::Changed, ReviewAction::None);
            }
            return (plain, ReviewAction::None);
        }
        if self.layout.focused_kind() == FocusedKind::Sleeping {
            let heeded = self
                .layout
                .closes(key, input, shortcuts)
                .map_or(plain, Heeded::CloseSleeping);
            return (heeded, ReviewAction::None);
        }
        if self.layout.welcomes() {
            if let Some(view) = self.layout.closes(key, input, shortcuts) {
                self.ask_focus(FocusAsked::Close(view));
            }
            return (plain, ReviewAction::None);
        }
        if self.layout.showing_dashboard() {
            let capturing = self
                .layout
                .focused()
                .and_then(|view| self.layout.dashboards.get(&view))
                .is_some_and(DashboardPane::is_capturing_keys);
            if capturing {
                self.layout.disarm_close();
            } else if let Some(view) = self.layout.closes(key, input, shortcuts) {
                self.ask_focus(FocusAsked::Close(view));
                return (plain, ReviewAction::None);
            }
            let action = self
                .layout
                .focused()
                .and_then(|view| self.layout.dashboards.get_mut(&view))
                .map_or(DashboardAction::None, |pane| pane.key(key, shortcuts));
            return match action {
                DashboardAction::None => (plain, ReviewAction::None),
                DashboardAction::Redraw => (Heeded::Changed, ReviewAction::None),
                DashboardAction::Jump(jump) => (Heeded::Changed, ReviewAction::Jump(jump)),
                DashboardAction::ResolveNeed(target) => {
                    (Heeded::Changed, ReviewAction::ResolveNeed(target))
                }
                DashboardAction::ToggleAutomationPause(target) => {
                    (Heeded::Changed, ReviewAction::ToggleAutomationPause(target))
                }
                DashboardAction::RunAutomationNow(target) => {
                    (Heeded::Changed, ReviewAction::RunAutomationNow(target))
                }
                DashboardAction::InspectAutomation(target) => {
                    (Heeded::Changed, ReviewAction::InspectAutomation(target))
                }
            };
        }
        if self.layout.showing_file() {
            let Some(view) = self.layout.focused() else {
                return (plain, ReviewAction::None);
            };
            let capturing = self
                .layout
                .files
                .get(&view)
                .is_some_and(FilePane::is_capturing_keys);
            if capturing {
                self.layout.disarm_close();
            } else if let Some(closed) = self.layout.closes(key, input, shortcuts) {
                self.ask_focus(FocusAsked::Close(closed));
                return (plain, ReviewAction::None);
            }
            let action = self
                .layout
                .files
                .get_mut(&view)
                .map_or(FileAction::None, |pane| pane.key(key, shortcuts));
            return match action {
                FileAction::None => (plain, ReviewAction::None),
                FileAction::Redraw => (Heeded::Changed, ReviewAction::None),
                FileAction::Edit { path, line } => {
                    (Heeded::Changed, ReviewAction::EditFile { path, line })
                }
            };
        }
        if self.layout.showing_board() {
            let capturing = self
                .layout
                .focused()
                .and_then(|view| self.layout.boards.get(&view))
                .is_some_and(BoardPane::is_capturing_keys);
            if capturing {
                self.layout.disarm_close();
            } else if let Some(view) = self.layout.closes(key, input, shortcuts) {
                self.ask_focus(FocusAsked::Close(view));
                return (plain, ReviewAction::None);
            }
            let action = self
                .layout
                .focused()
                .and_then(|view| self.layout.boards.get_mut(&view))
                .map_or(BoardAction::None, |pane| pane.key(key, shortcuts));
            return match action {
                BoardAction::None => (plain, ReviewAction::None),
                BoardAction::Redraw => (Heeded::Changed, ReviewAction::None),
                action => (Heeded::Changed, ReviewAction::Board(action)),
            };
        }
        if self.layout.showing_findings() {
            let Some(view) = self.layout.focused() else {
                return (plain, ReviewAction::None);
            };
            let capturing = self
                .layout
                .findings
                .get(&view)
                .is_some_and(FindingsPane::is_capturing_keys);
            if capturing {
                self.layout.disarm_close();
            } else if let Some(closed) = self.layout.closes(key, input, shortcuts) {
                self.ask_focus(FocusAsked::Close(closed));
                return (plain, ReviewAction::None);
            }
            let findings_action = self
                .layout
                .findings
                .get_mut(&view)
                .map_or(FindingsAction::None, |pane| pane.key(key, shortcuts));
            let (heeded, action) = match findings_action {
                FindingsAction::None => (plain, ReviewAction::None),
                FindingsAction::Redraw => (Heeded::Changed, ReviewAction::None),
                FindingsAction::Reload => (Heeded::Changed, ReviewAction::Reload),
                FindingsAction::Mutate(mutation) => {
                    (Heeded::Changed, ReviewAction::MutateFindings(mutation))
                }
                FindingsAction::Notice(msg) => (Heeded::Changed, ReviewAction::Notice(msg)),
                FindingsAction::JumpToDiff {
                    finding_id,
                    pr,
                    head_sha,
                } => (
                    Heeded::Changed,
                    ReviewAction::JumpToDiff {
                        finding_id,
                        pr,
                        head_sha,
                    },
                ),
                FindingsAction::StartFix {
                    pr,
                    reviewed_head,
                    finding_ids,
                } => (
                    Heeded::Changed,
                    ReviewAction::StartFix {
                        pr: Some(pr),
                        reviewed_head,
                        finding_ids,
                    },
                ),
                FindingsAction::PostComments { pr } => {
                    (Heeded::Changed, ReviewAction::PostComments { pr: Some(pr) })
                }
                FindingsAction::AckPull { pr } => {
                    (Heeded::Changed, ReviewAction::AckPull { pr: Some(pr) })
                }
                FindingsAction::FileFollowUp {
                    pr,
                    source,
                    head_sha,
                    finding,
                } => (
                    Heeded::Changed,
                    ReviewAction::FileFollowUp {
                        pr: Some(pr),
                        source,
                        head_sha,
                        finding,
                    },
                ),
            };
            return (heeded, action);
        }
        if self.layout.reviews() {
            let Some(view) = self.layout.focused() else {
                return (plain, ReviewAction::None);
            };
            let searching = self
                .layout
                .reviews
                .get(&view)
                .is_some_and(ReviewPane::is_capturing_keys);
            if searching {
                self.layout.disarm_close();
            } else if let Some(closed) = self.layout.closes(key, input, shortcuts) {
                self.ask_focus(FocusAsked::Close(closed));
                return (plain, ReviewAction::None);
            }
            let action = self
                .layout
                .reviews
                .get_mut(&view)
                .map_or(ReviewAction::None, |pane| {
                    pane.key_with_capacity(key, has_comment_capacity, shortcuts)
                });
            let heeded = if key.kind != KeyEventKind::Release || unselected {
                Heeded::Changed
            } else {
                Heeded::Quiet
            };
            return (heeded, action);
        }
        if let Some(key) = key_said(key)
            && let Some(notice) = self.type_focused(typed::Event::Key(key))
        {
            return (Heeded::Note(notice), ReviewAction::None);
        }
        (plain, ReviewAction::None)
    }

    #[must_use]
    pub fn paste(&mut self, text: &str) -> bool {
        let unselected = self.unselect();
        if self.layout.phone_controlled().is_some() {
            return unselected;
        }
        if self.layout.showing_findings() {
            let pasted = self
                .layout
                .focused()
                .and_then(|view| self.layout.findings.get_mut(&view))
                .is_some_and(|pane| pane.paste(text));
            return pasted | unselected;
        }
        if self.layout.reviews() {
            let pasted = self
                .layout
                .focused()
                .and_then(|view| self.layout.reviews.get_mut(&view))
                .is_some_and(|pane| pane.paste(text));
            return pasted | unselected;
        }
        if self.layout.showing_file() {
            let pasted = self
                .layout
                .focused()
                .and_then(|view| self.layout.files.get_mut(&view))
                .is_some_and(|pane| pane.paste(text));
            return pasted | unselected;
        }
        if let Some(notice) = self.type_focused(typed::Event::Paste(api::Paste {
            text: text.to_owned(),
        })) {
            self.record_notice(notice);
            return true;
        }
        unselected
    }

    pub fn focus(&mut self, focused: bool) {
        self.focused = focused;
        self.tell_focus();
    }

    #[cfg(test)]
    pub(crate) fn apply_test_frame(&mut self, frame: Frame) -> Result<bool, String> {
        self.layout.framed(frame)
    }

    #[cfg(test)]
    pub(crate) fn set_test_mux_socket(&mut self, socket: PathBuf) -> u64 {
        self.watchers += 1;
        let (number, watcher, events) = (self.number, self.watchers, self.events.to_loop());
        let showing = self.layout.wanted();
        let told = move |seen| {
            drop(events.send(Event::Seen {
                number,
                watcher,
                seen,
            }));
        };
        let viewer = viewer::start(
            Reach::Mux {
                socket: socket.clone(),
                runs_in: None,
            },
            self.greeting,
            told,
        );
        viewer.show(showing.clone());
        self.watcher = Some(Watcher {
            number: watcher,
            viewer,
            showing,
            mux_socket: Some(socket),
            ack_support: AckSupport::Unknown,
            focus_told: None,
        });
        watcher
    }

    #[cfg(test)]
    pub(crate) fn visual_cursor_pos(&self) -> Option<crate::visual::Pos> {
        self.layout
            .active_visual()
            .map(|visual| visual.cursor.pos())
    }

    #[cfg(test)]
    pub(crate) fn has_pending_visual_read(&self) -> bool {
        self.layout
            .active_visual()
            .is_some_and(|visual| visual.pending_read.is_some())
    }

    #[cfg(test)]
    pub(crate) fn take_unsent_keys(&mut self) -> Vec<api::Key> {
        let mut keys = self.unacked.take_pending_keys();
        if let Some(((), _, events)) = self.layout.take_unsent(Some(()), Instant::now()) {
            for event in events {
                if let typed::Event::Key(key) = event {
                    keys.push(key);
                }
            }
        }
        keys
    }

    pub fn mouse(&mut self, mouse: MouseEvent, at: Spot, width: u16, now: Instant) -> Clicked {
        match self.layout.moused(mouse, at, width) {
            Moused::Nothing => Clicked::Nothing,
            Moused::Go(worktree) => Clicked::Go(worktree),
            Moused::Board(view, local) => {
                let pane = self.layout.boards.get_mut(&view);
                Clicked::Board(pane.map_or(BoardAction::None, |it| it.mouse(mouse, local, now)))
            }
            Moused::Focus(terminal) => {
                self.focus_view(terminal);
                Clicked::Nothing
            }
            Moused::Unzoom => {
                let refused = self.zoom_pane();
                assert!(
                    refused.is_none(),
                    "clicking the zoom badge always unzooms a zoomed pane"
                );
                Clicked::Nothing
            }
            Moused::TakeSize => {
                self.ask_take_size();
                Clicked::Nothing
            }
            Moused::TakeBack(view) => {
                self.take_back(view);
                Clicked::Nothing
            }
            Moused::Sent(key, said) => {
                self.type_in(key, typed::Event::Mouse(said));
                Clicked::Nothing
            }
        }
    }

    #[must_use]
    pub fn selects(&self, mouse: MouseEvent, at: Spot) -> bool {
        self.layout.selects(mouse, at)
    }

    pub fn select_from(&mut self, at: Spot) {
        self.layout.select_from(at);
    }

    pub fn select_to(&mut self, at: Spot) {
        self.layout.select_to(at);
    }

    pub fn selected(&mut self) -> Option<Excerpt> {
        self.layout.selected()
    }

    #[must_use]
    pub fn unselect(&mut self) -> bool {
        let before = self.layout.pointer;
        self.layout.pointer = before.unselected();
        self.layout.pointer != before
    }

    #[must_use]
    pub fn let_go(&mut self) -> bool {
        let before = self.layout.pointer;
        self.layout.pointer = before.let_go();
        matches!(before, Pointer::Pressed(_) | Pointer::Selecting(_))
    }

    #[must_use]
    pub(crate) fn pointed(&self, at: Spot) -> Option<Selection> {
        self.layout.pointed(at)
    }

    #[must_use]
    pub fn draw(
        &mut self,
        clean: Clean<'_>,
        hover: Option<Spot>,
        canvas: Option<KittyCanvas>,
        shortcuts: SingleKeyShortcuts,
    ) -> (Option<crate::cursor::CursorPlacement>, Vec<RibbonOverlay>) {
        self.layout
            .draw_with_shortcuts(clean, hover, canvas, shortcuts)
    }

    #[must_use]
    pub fn drawn_tiles(&self, area: Rect) -> (Rect, DrawnTiles) {
        self.layout.drawn_tiles(area)
    }

    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.layout.cursor_style()
    }

    pub fn sync_visual(&mut self, sync: VisualSync) -> bool {
        let outcome = self.layout.sync_visual(sync);
        if let Some(key) = outcome.scroll_to_bottom {
            self.type_in(key, typed::Event::Scroll(api::Scroll { back: -i32::MAX }));
        }
        outcome.cleared
    }

    pub fn cancel_visual_input(&mut self) -> bool {
        self.layout.cancel_visual_input()
    }

    #[must_use]
    pub fn visual_selecting(&self) -> bool {
        self.layout.visual_selecting()
    }

    #[must_use]
    pub fn visual_typing(&self) -> bool {
        self.layout.visual_typing()
    }

    #[must_use]
    pub fn visual_pending_go(&self) -> bool {
        self.layout.visual_pending_go()
    }

    #[must_use]
    pub fn visual_paste(&mut self, text: &str) -> bool {
        let focused = self.layout.focused_key();
        let Some(visual) = self
            .layout
            .visual
            .as_mut()
            .filter(|visual| focused == Some(visual.terminal))
        else {
            return false;
        };
        if let VisualInput::Searching(query) = &mut visual.input {
            return query.push_str(text);
        }
        false
    }

    #[must_use]
    pub fn visual_key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> VisualKeyed {
        if key.kind == KeyEventKind::Release {
            return VisualKeyed::Ignored;
        }
        let mux_socket = self
            .watcher
            .as_ref()
            .and_then(|watcher| watcher.mux_socket.as_deref());
        if self.layout.go_prefix == GoPrefix::Pending {
            assert!(
                !self.layout.visual_typing(),
                "pending g cannot coexist with visual search or flash"
            );
            if matches!(key.code, KeyCode::Modifier(_)) {
                return VisualKeyed::Ignored;
            }
            if key.kind == KeyEventKind::Repeat {
                return VisualKeyed::Changed;
            }
            self.layout.go_prefix = GoPrefix::Idle;
            let bare = key.modifiers.is_empty();
            let bare_or_shift = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
            return match key.code {
                KeyCode::Char('t') if bare => VisualKeyed::Tab(Order::Next),
                KeyCode::Char('T') if bare_or_shift => VisualKeyed::Tab(Order::Previous),
                KeyCode::Char('g') if bare => match self.scrollback_command(ScrollbackCommand::Top)
                {
                    VisualKeyed::Ignored => VisualKeyed::Changed,
                    keyed => keyed,
                },
                _ => VisualKeyed::Changed,
            };
        }
        let pressed = key.kind == KeyEventKind::Press;
        let go_pressed = pressed && PaneKey::of(key, shortcuts) == PaneKey::Shortcut('g');
        let Some((session, screen)) = self.layout.ensure_active_visual() else {
            if go_pressed && self.layout.accepts_go_prefix() {
                self.layout.go_prefix = GoPrefix::Pending;
                return VisualKeyed::Changed;
            }
            return VisualKeyed::Ignored;
        };
        if !session.is_typing() && go_pressed {
            let _ = session.cancel_pending_read();
            assert!(
                self.layout.accepts_go_prefix(),
                "an active visual session belongs to a terminal view"
            );
            self.layout.go_prefix = GoPrefix::Pending;
            return VisualKeyed::Changed;
        }
        let mut active = ActiveVisual {
            number: self.number,
            events: &self.events,
            session,
            screen,
            mux_socket,
        };
        let (keyed, scroll) = active.key(key, shortcuts);
        if let Some((terminal, scroll)) = scroll {
            self.type_in(terminal, typed::Event::Scroll(scroll));
        }
        keyed
    }

    #[must_use]
    pub fn visual_read_done(&mut self, done: VisualReadDone) -> VisualKeyed {
        let focused = self.layout.focused_key();
        let Some(session) = self.layout.visual.as_mut() else {
            return VisualKeyed::Ignored;
        };
        if session.pending_read != Some(done.request_id) {
            return VisualKeyed::Ignored;
        }
        session.pending_read = None;
        if focused != Some(session.terminal) {
            return VisualKeyed::Ignored;
        }
        let found = match done.result {
            VisualReadResult::Found {
                cursor,
                found: ReadFound::Move(moved),
            } => session
                .cursor
                .land(cursor, moved)
                .map(ReadFound::Move)
                .map_err(|error| visual_read_failure(&error)),
            VisualReadResult::Found {
                found: ReadFound::Yank(text),
                ..
            } => Ok(ReadFound::Yank(text)),
            VisualReadResult::Failed(why) => Err(why),
        };
        let (keyed, scroll) = session.commit(found);
        if let Some((terminal, scroll)) = scroll {
            self.type_in(terminal, typed::Event::Scroll(scroll));
        }
        keyed
    }
}

const SCROLLBACK_CHANGED: &str = "scrollback changed while reading; try again";

struct ActiveVisual<'a> {
    number: u64,
    events: &'a Events,
    session: &'a mut VisualSession,
    screen: &'a Screen,
    mux_socket: Option<&'a Path>,
}

impl<'a> ActiveVisual<'a> {
    fn key(
        &mut self,
        key: &KeyEvent,
        shortcuts: SingleKeyShortcuts,
    ) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        match &mut self.session.input {
            VisualInput::Flashing(flash) => match flash.key(key) {
                FlashOutcome::Stay => (VisualKeyed::Changed, None),
                FlashOutcome::Cancel => {
                    self.session.input = VisualInput::Idle;
                    (VisualKeyed::Changed, None)
                }
                FlashOutcome::Jump(at) => {
                    let _ = self.session.cancel_pending_read();
                    let outcome = self.session.cursor.jump_to_screen(at);
                    assert_eq!(
                        outcome.scroll_event(),
                        None,
                        "screen text flash jump stays within the current viewport"
                    );
                    self.session.input = VisualInput::Idle;
                    (VisualKeyed::Changed, None)
                }
            },
            VisualInput::Searching(query) => {
                let ctrl_c =
                    key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL;
                if key.code == KeyCode::Esc || ctrl_c {
                    self.session.input = VisualInput::Idle;
                    return (VisualKeyed::Changed, None);
                }
                if key.code == KeyCode::Enter {
                    if key.kind != KeyEventKind::Press {
                        return (VisualKeyed::Changed, None);
                    }
                    let submitted = std::mem::take(query);
                    self.session.input = VisualInput::Idle;
                    let Some(search_query) = SearchQuery::from_single_line(submitted) else {
                        return (VisualKeyed::Changed, None);
                    };
                    return self.search_forward(&search_query);
                }
                if key.code == KeyCode::Backspace {
                    if !query.pop() {
                        self.session.input = VisualInput::Idle;
                    }
                    return (VisualKeyed::Changed, None);
                }
                if let KeyCode::Char(character) = key.code
                    && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
                {
                    let _ = query.push(character);
                }
                (VisualKeyed::Changed, None)
            }
            VisualInput::Idle => self.idle_key(key, shortcuts),
        }
    }

    fn run_command(
        &mut self,
        command: ScrollbackCommand,
    ) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        match command {
            ScrollbackCommand::Search => {
                let _ = self.session.cancel_pending_read();
                self.session.input = VisualInput::Searching(SingleLine::new());
                (VisualKeyed::Changed, None)
            }
            ScrollbackCommand::NextMatch => self.search_step(true),
            ScrollbackCommand::PrevMatch => self.search_step(false),
            ScrollbackCommand::SelectChar => {
                let _ = self.session.cancel_pending_read();
                self.session.cursor.toggle_selection(SelectionKind::Char);
                (VisualKeyed::Changed, None)
            }
            ScrollbackCommand::SelectLine => {
                let _ = self.session.cancel_pending_read();
                self.session.cursor.toggle_selection(SelectionKind::Line);
                (VisualKeyed::Changed, None)
            }
            ScrollbackCommand::Yank => self.yank(),
            ScrollbackCommand::Top => self.motion(Motion::Top),
            ScrollbackCommand::Bottom => self.motion(Motion::Bottom),
            ScrollbackCommand::NextWord => self.motion(Motion::WordNext),
            ScrollbackCommand::PrevWord => self.motion(Motion::WordPrev),
            ScrollbackCommand::TextFlash => {
                let _ = self.session.cancel_pending_read();
                let flash = TextFlash::from_screen(self.screen, self.session.cursor.screen_pos());
                self.session.input = VisualInput::Flashing(flash);
                (VisualKeyed::Changed, None)
            }
        }
    }

    fn idle_key(
        &mut self,
        key: &KeyEvent,
        shortcuts: SingleKeyShortcuts,
    ) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        assert_ne!(key.kind, KeyEventKind::Release);
        let pressed = key.kind == KeyEventKind::Press;
        match PaneKey::of(key, shortcuts) {
            PaneKey::Bare(KeyCode::Left) | PaneKey::Shortcut('h') => self.motion(Motion::Left),
            PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => self.motion(Motion::Down),
            PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => self.motion(Motion::Up),
            PaneKey::Bare(KeyCode::Right) | PaneKey::Shortcut('l') => self.motion(Motion::Right),
            PaneKey::Shortcut('w') => self.run_command(ScrollbackCommand::NextWord),
            PaneKey::Shortcut('b') => self.run_command(ScrollbackCommand::PrevWord),
            PaneKey::Ctrl('u') => self.motion(Motion::HalfPageUp),
            PaneKey::Ctrl('d') => self.motion(Motion::HalfPageDown),
            PaneKey::Shortcut('G') if pressed => self.run_command(ScrollbackCommand::Bottom),
            PaneKey::Shortcut('n') => self.run_command(ScrollbackCommand::NextMatch),
            PaneKey::Shortcut('N') => self.run_command(ScrollbackCommand::PrevMatch),
            PaneKey::Shortcut('/') if pressed => self.run_command(ScrollbackCommand::Search),
            PaneKey::Shortcut('v') if pressed => self.run_command(ScrollbackCommand::SelectChar),
            PaneKey::Shortcut('V') if pressed => self.run_command(ScrollbackCommand::SelectLine),
            PaneKey::Shortcut('y') if pressed => self.run_command(ScrollbackCommand::Yank),
            PaneKey::Shortcut(TEXT_FLASH_KEY) if pressed => {
                self.run_command(ScrollbackCommand::TextFlash)
            }
            PaneKey::Bare(KeyCode::Esc) if pressed => {
                let cancelled_read = self.session.cancel_pending_read();
                if self.session.is_selecting() {
                    self.session.cursor.clear_selection();
                    assert!(!self.session.is_selecting());
                    return (VisualKeyed::Changed, None);
                }
                if cancelled_read {
                    return (VisualKeyed::Changed, None);
                }
                (VisualKeyed::Ignored, None)
            }
            _ => (VisualKeyed::Ignored, None),
        }
    }

    fn motion(&mut self, motion: Motion) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        let screen_viewport = Viewport::of_screen(self.screen);
        let cursor_viewport = self.session.cursor.viewport();
        let pos = self.session.cursor.pos();
        let prefer_screen = cursor_viewport.scrollback() == 0
            || match motion {
                Motion::Top | Motion::Bottom => true,
                Motion::Left | Motion::Right => screen_has_row(screen_viewport, pos.row),
                Motion::Up => screen_has_row(screen_viewport, pos.row.saturating_sub(1)),
                Motion::Down => screen_has_row(
                    screen_viewport,
                    pos.row.saturating_add(1).min(cursor_viewport.last_row()),
                ),
                Motion::WordNext | Motion::WordPrev | Motion::HalfPageUp | Motion::HalfPageDown => {
                    false
                }
            };
        let plan = if prefer_screen {
            ReadPlan::ScreenOnly
        } else if let Some(socket) = self.mux_socket {
            ReadPlan::Paged {
                socket,
                stale: StaleRead::ReadScreen,
            }
        } else {
            ReadPlan::ScreenOnly
        };
        self.read(plan, VisualReadOp::Motion(motion))
    }

    fn search_forward(
        &mut self,
        query: &SearchQuery,
    ) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        let plan = self.scrollback_read_plan();
        self.read(plan, VisualReadOp::SearchForward(query.clone()))
    }

    fn search_step(&mut self, forward: bool) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        if self.session.cursor.search_query().is_none() {
            return (VisualKeyed::Ignored, None);
        }
        let plan = self.scrollback_read_plan();
        self.read(plan, VisualReadOp::SearchStep { forward })
    }

    fn yank(&mut self) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        let Some(selection) = self.session.cursor.selection() else {
            return (VisualKeyed::Ignored, None);
        };
        let screen_viewport = Viewport::of_screen(self.screen);
        let range = selection.row_range();
        let on_screen = *range.start() >= screen_viewport.viewport_top()
            && *range.end() <= screen_viewport.viewport_bottom();
        let plan = if on_screen {
            ReadPlan::ScreenOnly
        } else if let Some(socket) = self.mux_socket {
            ReadPlan::Paged {
                socket,
                stale: StaleRead::Refuse,
            }
        } else {
            let _ = self.session.cancel_pending_read();
            return (
                VisualKeyed::Note(
                    "off-screen scrollback copy is only available on local terminals".to_owned(),
                ),
                None,
            );
        };
        self.read(plan, VisualReadOp::Yank)
    }

    fn read(
        &mut self,
        plan: ReadPlan<'a>,
        op: VisualReadOp,
    ) -> (VisualKeyed, Option<(TerminalKey, api::Scroll)>) {
        match plan {
            ReadPlan::ScreenOnly => {
                let _ = self.session.cancel_pending_read();
                let rows = ScreenRows::new(self.screen);
                let found = op
                    .read(&mut self.session.cursor, &rows)
                    .map_err(|error| error.to_string());
                self.session.commit(found)
            }
            ReadPlan::Paged { socket, stale } => {
                self.session.dispatch_read(
                    self.number,
                    self.events,
                    socket,
                    self.screen,
                    stale,
                    op,
                );
                (VisualKeyed::Changed, None)
            }
        }
    }

    fn scrollback_read_plan(&self) -> ReadPlan<'a> {
        if self.session.cursor.viewport().scrollback() == 0 {
            ReadPlan::ScreenOnly
        } else if let Some(socket) = self.mux_socket {
            ReadPlan::Paged {
                socket,
                stale: StaleRead::Refuse,
            }
        } else {
            ReadPlan::ScreenOnly
        }
    }
}

fn screen_has_row(viewport: Viewport, row: u32) -> bool {
    row >= viewport.viewport_top() && row <= viewport.viewport_bottom()
}

struct WorkerPages {
    cache_generation: u64,
    pages: MuxPages,
}

struct VisualWorkerState {
    terminal: TerminalKey,
    socket: Option<PathBuf>,
    reader: Rc<RefCell<Option<RowsReader>>>,
    pages: Option<WorkerPages>,
    active_id: Rc<Cell<u64>>,
    cancelled: Rc<Cell<bool>>,
    signal_rx: Rc<RefCell<watch::Receiver<u64>>>,
}

impl VisualWorkerState {
    fn new(terminal: TerminalKey, signal_rx: watch::Receiver<u64>) -> Self {
        Self {
            terminal,
            socket: None,
            reader: Rc::new(RefCell::new(None)),
            pages: None,
            active_id: Rc::new(Cell::new(0)),
            cancelled: Rc::new(Cell::new(false)),
            signal_rx: Rc::new(RefCell::new(signal_rx)),
        }
    }

    fn is_cancelled(&self, expected_id: u64) -> bool {
        self.cancelled.get() || *self.signal_rx.borrow().borrow() != expected_id
    }

    fn execute(&mut self, request: VisualReadRequest) -> Option<VisualReadDone> {
        let request_id = request.id;
        self.active_id.set(request_id);
        self.cancelled.set(false);
        if *self.signal_rx.borrow_mut().borrow_and_update() != request_id {
            return None;
        }
        if self.socket.as_deref() != Some(request.socket.as_path()) {
            *self.reader.borrow_mut() = None;
            self.pages = None;
            self.socket = Some(request.socket.clone());
        }
        let initial_viewport = request.cursor.viewport();
        let terminal = self.terminal;
        let socket_path = request.socket;
        let cache_generation = request.cache_generation;
        let reader = Rc::clone(&self.reader);
        let active_id = Rc::clone(&self.active_id);
        let cancelled = Rc::clone(&self.cancelled);
        let signal_rx = Rc::clone(&self.signal_rx);
        let mut pages_slot = self
            .pages
            .take()
            .filter(|held| held.cache_generation == cache_generation)
            .map(|held| held.pages);
        let mut cursor = request.cursor;
        let make_pages = move || {
            let fetch_socket = socket_path.clone();
            let fetch: MuxFetch = Box::new(move |from, count, expected_epoch| {
                let expected_id = active_id.get();
                let mut rx = signal_rx.borrow_mut();
                if *rx.borrow_and_update() != expected_id {
                    cancelled.set(true);
                    return Err(String::new());
                }
                let handle = luned::tasks::shared();
                let mut reader_slot = reader.borrow_mut();
                handle.block_on(async {
                    if reader_slot.is_none() {
                        let connected = tokio::select! {
                            biased;
                            _ = rx.changed() => {
                                cancelled.set(true);
                                return Err(String::new());
                            }
                            connected = RowsReader::connect_at(&fetch_socket, ROWS_ANSWER) => connected,
                        };
                        match connected {
                            Ok(fresh) => {
                                *reader_slot = Some(fresh);
                            }
                            Err(failure) => return Err(failure.to_string()),
                        }
                    }
                    let connected = reader_slot.as_ref().expect("rows reader connected");
                    let outcome = tokio::select! {
                        biased;
                        _ = rx.changed() => {
                            cancelled.set(true);
                            return Err(String::new());
                        }
                        outcome = connected.read_rows_async(terminal, from, count, expected_epoch) => {
                            outcome
                        }
                    };
                    match outcome {
                        Ok(outcome) => Ok(PageFetch::from_rows_outcome(outcome)),
                        Err(failure) => {
                            *reader_slot = None;
                            Err(failure.to_string())
                        }
                    }
                })
            });
            PagedRows::new(initial_viewport, ReadRowsCount::MAX, fetch)
        };

        let result = run_paged_read(
            &mut pages_slot,
            make_pages,
            &mut cursor,
            &request.screen,
            request.stale,
            || self.is_cancelled(request_id),
            |cursor, source| request.op.read(cursor, source),
        );

        self.pages = pages_slot.map(|pages| WorkerPages {
            cache_generation,
            pages,
        });

        let result = result?;
        if self.is_cancelled(request_id) {
            return None;
        }
        let result = match result {
            Ok(found) => VisualReadResult::Found { cursor, found },
            Err(why) => VisualReadResult::Failed(why),
        };
        Some(VisualReadDone { request_id, result })
    }
}

fn run_visual_worker(
    number: u64,
    terminal: TerminalKey,
    events: &ToLoop,
    latest: &Mutex<Option<VisualReadRequest>>,
    signal_rx: watch::Receiver<u64>,
) {
    let handle = luned::tasks::shared();
    let mut state = VisualWorkerState::new(terminal, signal_rx);
    loop {
        let next = latest.lock().expect(VISUAL_READ_SLOT).take();
        let Some(request) = next else {
            let mut rx = state.signal_rx.borrow_mut();
            if handle.block_on(rx.changed()).is_err() {
                break;
            }
            continue;
        };
        if let Some(done) = state.execute(request) {
            events.deliver(Event::VisualRead { number, read: done });
        }
    }
}

fn visual_read_failure(error: &RowError) -> String {
    match error {
        RowError::StaleSnapshot => SCROLLBACK_CHANGED.to_owned(),
        RowError::BudgetExceeded | RowError::Read(_) => {
            format!("could not read scrollback: {error}")
        }
    }
}

fn run_paged_read<T>(
    pages_slot: &mut Option<MuxPages>,
    make_pages: impl FnOnce() -> MuxPages,
    cursor: &mut VisualCursor,
    screen: &ScreenSnapshot,
    stale: StaleRead,
    is_cancelled: impl Fn() -> bool,
    mut operation: impl FnMut(&mut VisualCursor, &dyn RowSource) -> Result<T, RowError>,
) -> Option<Result<T, String>> {
    let initial_viewport = cursor.viewport();
    let reuse = pages_slot.as_ref().is_some_and(|cached| {
        cached.viewport().size() == initial_viewport.size()
            && cached.viewport().scrollback() == initial_viewport.scrollback()
            && cached.matches_snapshot(screen)
    });
    if !reuse {
        *pages_slot = None;
    }
    let (outcome, should_drop_pages) = {
        let pages = pages_slot.get_or_insert_with(make_pages);
        assert_eq!(pages.viewport().size(), initial_viewport.size());
        assert_eq!(pages.viewport().scrollback(), initial_viewport.scrollback());
        let had_epoch_before = pages.epoch().is_some();
        let budgeted = pages.with_budget(VISUAL_READ_PAGES_PER_KEY_MAX);
        let first = operation(cursor, &budgeted);
        if is_cancelled() {
            return None;
        }
        let remaining_budget = budgeted.remaining();
        match first {
            Ok(value) => (Ok(value), false),
            Err(RowError::StaleSnapshot) => {
                pages.clear_cache();
                let fetched_multiple =
                    remaining_budget < VISUAL_READ_PAGES_PER_KEY_MAX.saturating_sub(1);
                if had_epoch_before || fetched_multiple {
                    let retry_budgeted = pages.with_budget(remaining_budget);
                    let second = operation(cursor, &retry_budgeted);
                    if is_cancelled() {
                        return None;
                    }
                    match second {
                        Ok(value) => (Ok(value), false),
                        Err(error) => (Err(error), true),
                    }
                } else {
                    (Err(RowError::StaleSnapshot), true)
                }
            }
            Err(error) => (Err(error), false),
        }
    };
    if should_drop_pages {
        *pages_slot = None;
    }
    let result = match outcome {
        Ok(value) => Ok(value),
        Err(RowError::StaleSnapshot) if stale == StaleRead::ReadScreen => {
            operation(cursor, screen).map_err(|error| error.to_string())
        }
        Err(error) => Err(visual_read_failure(&error)),
    };
    Some(result)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::num::{NonZeroU16, NonZeroU32};

    use crossterm::event::{KeyModifiers, MouseButton};
    use luned::api::{show_request, show_response};
    use luned::mux::own::OwnMade;
    use luned::mux::own::frames::{self, Cursor, Ending, Glyph, Grapheme, Line, Rows, Shows, Side};
    use ratatui::style::Modifier;

    use super::*;
    use crate::attached::At;

    fn side(count: u16) -> Side {
        Side::new(count).unwrap()
    }

    fn narrow(it: &str) -> Glyph {
        let shows = Shows::Narrow(Grapheme::new(it.to_owned()).unwrap());
        Glyph {
            shows,
            style: frames::Style::PLAIN,
        }
    }

    fn lines(rows: &[&str]) -> Vec<Line> {
        let line = |row: &str| {
            let glyphs: Vec<Glyph> = row.chars().map(|it| narrow(&it.to_string())).collect();
            Line::new(
                glyphs,
                Ending::Here,
                side(u16::try_from(row.len()).unwrap()),
            )
            .unwrap()
        };
        rows.iter().map(|row| line(row)).collect()
    }

    fn key(id: u32) -> TerminalKey {
        TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made: OwnMade::from_nanos(0),
        }
    }

    fn whole(id: u32, rows: &[&str], cursor: Option<Cursor>) -> Frame {
        let lines = lines(rows);
        let columns = side(u16::try_from(rows[0].len()).unwrap());
        let size = frames::Size {
            columns,
            rows: side(u16::try_from(lines.len()).unwrap()),
        };
        Frame::new(key(id), size, Rows::Whole(lines), cursor, false).unwrap()
    }

    fn worktree(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn terminal(id: u64) -> ViewId {
        ViewId::of(id).unwrap()
    }

    fn view(terminal: u64, rect: (u32, u32, u32, u32), found: Option<u32>) -> show_response::View {
        use show_response::view::Found as Said;
        let (column, row, columns, rows) = rect;
        let found = match found {
            Some(id) => Said::Key(api_key(id)),
            None => Said::Lost(()),
        };
        show_response::View {
            id: terminal,
            rect: Some(show_response::Rect {
                column,
                row,
                columns,
                rows,
            }),
            found: Some(found),
            phone_size: None,
        }
    }

    fn api_key(id: u32) -> luned::api::TerminalKey {
        luned::api::TerminalKey::from(key(id))
    }

    fn tab_each(views: &[u64]) -> Vec<luned::api::LaidTab> {
        views
            .iter()
            .map(|&view| luned::api::LaidTab {
                views: vec![view],
                focus: view,
                full: false,
            })
            .collect()
    }

    fn laid(views: Vec<show_response::View>, focused: u64, full: bool) -> Laid {
        use show_response::laid::Shown as Said;
        Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 20,
                rows: 4,
            }),
            views,
            shown: Some(if full {
                Said::Full(focused)
            } else {
                Said::Tiled(focused)
            }),
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        })
        .unwrap()
    }

    fn halves() -> Vec<show_response::View> {
        vec![
            view(11, (0, 0, 10, 4), Some(1)),
            view(12, (10, 0, 10, 4), Some(2)),
        ]
    }

    fn split_layout() -> Layout {
        let mut layout = Layout::new(worktree(1), None);
        let tabs = vec![
            Tab {
                worktree: worktree(1),
                name: "one".to_owned(),
            },
            Tab {
                worktree: worktree(2),
                name: "two".to_owned(),
            },
        ];
        let project = ProjectId::of(2).unwrap();
        assert_eq!(colour_of(project), moonlight::MAUVE);
        layout.worktree_tabs = Some(WorktreeTabs {
            project,
            tabs,
            active_agent: None,
        });
        layout.titles = [
            (terminal(11), "p1".to_owned()),
            (terminal(12), "p2".to_owned()),
        ]
        .into();
        assert_eq!(layout.laid_out(laid(halves(), 11, false)), LaidOut::Shown);
        let cursor = Cursor {
            row: 1,
            column: 2,
            shape: frames::CursorShape::Block,
            blinking: false,
        };
        layout
            .framed(whole(1, &["abcdefgh", "ijklmnop"], Some(cursor)))
            .unwrap();
        layout
            .framed(whole(2, &["qrstuvwx", "yz012345"], None))
            .unwrap();
        layout
    }

    fn mouse(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn spot(row: u16, column: u16) -> Spot {
        Spot { row, column }
    }

    fn row(buffer: &Buffer, y: u16, from: u16, to: u16) -> String {
        (from..to).map(|x| buffer[(x, y)].symbol()).collect()
    }

    #[test]
    fn a_hollow_block_leaves_the_cursor_to_the_user_and_other_shapes_keep_their_blink() {
        let cursor = |shape, blinking| Cursor {
            row: 0,
            column: 0,
            shape,
            blinking,
        };
        assert_eq!(
            CursorStyle::of(cursor(CursorShape::BlockHollow, true)),
            CursorStyle::User
        );
        assert_eq!(
            CursorStyle::of(cursor(CursorShape::Bar, true)),
            CursorStyle::Shaped {
                shape: Shape::Bar,
                blinking: true
            }
        );
    }

    #[test]
    fn each_terminal_draws_in_its_frame_under_the_worktrees_and_a_larger_area_keeps_a_margin() {
        let mut layout = split_layout();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 24, 6));
        let (cursor, _) = layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(2, 0, 22, 6)),
            None,
            None,
        );
        assert_eq!(row(&buffer, 0, 2, 17), "\u{e0b6} one \u{e0b4}   two  ");
        assert_eq!(
            (buffer[(3, 0)].fg, buffer[(3, 0)].bg),
            (moonlight::INK, moonlight::MAUVE)
        );
        assert_eq!(
            (buffer[(2, 0)].fg, buffer[(2, 0)].bg),
            (moonlight::MAUVE, Color::Reset)
        );
        assert_eq!(
            (buffer[(12, 0)].fg, buffer[(12, 0)].bg),
            (moonlight::MUTE, Color::Reset)
        );
        assert_eq!(row(&buffer, 1, 2, 22), "╭ p1 ────╮╭ p2 ────╮");
        assert_eq!(row(&buffer, 2, 2, 12), "│abcdefgh│");
        assert_eq!(row(&buffer, 3, 12, 22), "│yz012345│");
        assert_eq!(row(&buffer, 4, 2, 22), "╰────────╯╰────────╯");
        assert_eq!(
            (buffer[(2, 1)].fg, buffer[(12, 1)].fg),
            (moonlight::MUTE, moonlight::RULE)
        );
        moonlight::assert_buffer_contrast(&buffer, "split views");
        assert_eq!(row(&buffer, 5, 2, 24), " ".repeat(22));
        assert_eq!(cursor.map(|c| c.position), Some(Position::new(5, 3)));
        let mut small = Buffer::empty(Rect::new(0, 0, 14, 3));
        assert_eq!(
            layout
                .draw(
                    Clean::of_empty(&mut small, Rect::new(0, 0, 14, 3)),
                    None,
                    None
                )
                .0
                .map(|c| c.position),
            Some(Position::new(3, 2))
        );
        assert_eq!(row(&small, 1, 0, 14), "│abcdefgh││qrs");
        assert_eq!(row(&small, 2, 0, 14), "│ijklmnop││yz0");
    }

    #[test]
    fn a_view_of_the_worktree_left_is_not_drawn_in_the_one_gone_to() {
        let mut layout = split_layout();
        layout.go(worktree(2), Instant::now());
        let drawn = layout.drawn().is_empty() && layout.wanted().is_empty();
        assert!(drawn && layout.screens.is_empty());
        assert_eq!(layout.laid_out(laid(halves(), 11, false)), LaidOut::Ignored);
        assert!(layout.drawn().is_empty() && layout.focused().is_none());
    }

    #[test]
    fn an_edge_is_heeded_only_from_the_worktree_the_view_is_on() {
        let mut layout = split_layout();
        assert_eq!(
            layout.edged(worktree(1), Direction::Right),
            Some(Across::After)
        );
        layout.go(worktree(2), Instant::now());
        assert_eq!(
            layout.edged(worktree(1), Direction::Right),
            None,
            "an edge of the one left"
        );
        assert_eq!(
            layout.edged(worktree(2), Direction::Left),
            Some(Across::Before)
        );
    }

    #[test]
    fn a_full_terminal_fills_the_view_and_a_lost_one_or_the_one_lune_runs_in_says_so() {
        let mut layout = split_layout();
        layout.laid_out(laid(halves(), 12, true));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            None,
            None,
        );
        assert_eq!(row(&buffer, 1, 0, 20), "╭ p2 ──────── ZOOM ╮");
        assert_eq!(row(&buffer, 2, 0, 10), "│qrstuvwx ");
        let mut here = Layout::new(worktree(1), Some(key(2)));
        let lost = vec![
            view(11, (0, 0, 10, 4), None),
            view(12, (10, 0, 10, 4), Some(2)),
        ];
        here.laid_out(laid(lost, 11, false));
        assert_eq!(
            here.wanted(),
            BTreeSet::new(),
            "lune never shows the terminal it runs in"
        );
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        here.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            None,
            None,
        );
        assert_eq!(row(&buffer, 2, 1, 9), "Terminal");
        assert_eq!(row(&buffer, 2, 11, 19), "lune run");
        here.go_prefix = GoPrefix::Pending;
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        here.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            None,
            None,
        );
        let shows = (0..5).any(|line| row(&buffer, line, 0, 10).contains("g…"));
        assert!(shows, "a lost view says that a g waits for its next key");
    }

    #[test]
    fn tabs_draw_the_focused_view_whole_with_each_view_named_on_its_border() {
        use show_response::laid::Shown as Said;
        let mut layout = split_layout();
        let tab = |id, key| view(id, (0, 0, 20, 4), key);
        let tabs = |focused| {
            Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 20,
                    rows: 4,
                }),
                views: vec![tab(11, Some(1)), tab(12, Some(2)), tab(13, None)],
                shown: Some(Said::Tiled(focused)),
                version: None,
                owns_size: None,
                tabs: tab_each(&[11, 12, 13]),
            })
            .unwrap()
        };
        layout.laid_out(tabs(12));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            None,
            None,
        );
        assert_eq!(row(&buffer, 1, 0, 20), "╭  p  ─ ● p ─  t  ─╮");
        assert_eq!(row(&buffer, 2, 0, 10), "│qrstuvwx ");
        assert_eq!(
            (buffer[(8, 1)].symbol(), buffer[(8, 1)].fg),
            (VIEW_DOT, moonlight::MAUVE)
        );
        assert_eq!(buffer[(10, 1)].fg, moonlight::TEXT);
        assert!(buffer[(10, 1)].modifier.contains(Modifier::BOLD));
        assert_eq!(
            buffer[(3, 1)].fg,
            moonlight::MUTE,
            "a tab not focused is dim"
        );
        let agent = Harness::Pi;
        let original = row(&buffer, 1, 0, 20);
        for (id, column) in [(11, 1), (12, 7)] {
            buffer.reset();
            layout.worktree_tabs.as_mut().unwrap().active_agent = Some((terminal(id), agent));
            layout.draw(
                Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
                None,
                None,
            );
            assert_eq!(buffer[(column, 1)].symbol(), icons::harness(agent));
            assert_eq!(
                row(&buffer, 1, 0, 20).replace(icons::harness(agent), " "),
                original
            );
        }
        let down = mouse(MouseEventKind::Down(MouseButton::Left));
        assert_eq!(
            layout.moused(down, spot(1, 2), 20),
            Moused::Focus(terminal(11))
        );
        assert_eq!(
            layout.moused(down, spot(1, 14), 20),
            Moused::Focus(terminal(13))
        );
        let on_the_focused = layout.moused(down, spot(1, 7), 20);
        assert_eq!(on_the_focused, Moused::Nothing, "the focused tab is there");
        assert!(!matches!(
            layout.moused(down, spot(2, 3), 20),
            Moused::Focus(_)
        ));
    }

    #[test]
    fn a_wheel_over_a_focused_dashboard_reaches_it_and_one_on_its_border_does_not() {
        use show_response::laid::Shown as Said;
        let mut layout = Layout::new(worktree(1), None);
        let _ = layout.laid_out(
            Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 30,
                    rows: 9,
                }),
                views: vec![show_response::View {
                    id: 11,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 30,
                        rows: 9,
                    }),
                    found: Some(show_response::view::Found::Dashboard(())),
                    phone_size: None,
                }],
                shown: Some(Said::Tiled(11)),
                version: None,
                owns_size: None,
                tabs: Vec::new(),
            })
            .unwrap(),
        );
        let id = ViewId::of(11).unwrap();
        let empty = dashboard::Work {
            machines: Vec::new(),
            github_budget: None,
        };
        let board = Board::new(
            empty,
            &crate::hardware::Poll::default(),
            std::time::SystemTime::UNIX_EPOCH,
        );
        layout
            .dashboards
            .get_mut(&id)
            .unwrap()
            .show(Arc::new(board));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 10));
        let _ = layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 30, 10)),
            None,
            None,
        );
        let unscrolled = layout.dashboards[&id].clone();
        let wheel = mouse(MouseEventKind::ScrollDown);

        for border in [spot(1, 4), spot(5, 0), spot(5, 29), spot(9, 4)] {
            assert_eq!(layout.moused(wheel, border, 30), Moused::Nothing);
            assert_eq!(
                layout.dashboards[&id], unscrolled,
                "a wheel on the border at {border:?} is not the dashboard's"
            );
        }
        assert_eq!(layout.moused(wheel, spot(5, 4), 30), Moused::Nothing);
        assert_ne!(
            layout.dashboards[&id], unscrolled,
            "a wheel inside the focused dashboard scrolls it"
        );
    }

    #[test]
    fn a_tab_of_two_panes_draws_them_alone_and_its_bar_entry_counts_them() {
        use show_response::laid::Shown as Said;
        let mut layout = split_layout();
        layout.titles.insert(terminal(13), "p3".to_owned());
        let laid = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 60,
                rows: 4,
            }),
            views: vec![
                view(11, (0, 0, 30, 4), Some(1)),
                view(12, (30, 0, 30, 4), Some(2)),
                view(13, (0, 0, 60, 4), None),
            ],
            shown: Some(Said::Tiled(12)),
            version: None,
            owns_size: None,
            tabs: vec![
                luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 12,
                    full: false,
                },
                luned::api::LaidTab {
                    views: vec![13],
                    focus: 13,
                    full: false,
                },
            ],
        })
        .unwrap();
        layout.laid_out(laid);
        let drawn: Vec<ViewId> = layout
            .drawn()
            .into_iter()
            .map(|(view, _)| view.id)
            .collect();
        assert_eq!(
            drawn,
            [terminal(12), terminal(11)],
            "the tab shown draws its panes and no other tab's view"
        );
        let outer = Rect::new(0, 0, 30, 4);
        let spans = layout.view_tabs(terminal(11), outer);
        let named: Vec<(ViewId, &str)> = spans.iter().map(|span| (span.id, span.name())).collect();
        assert_eq!(
            named,
            [(terminal(12), "p2 (2)"), (terminal(13), "p3")],
            "the top-left pane holds one entry per tab, with a count of panes past one"
        );
        assert!(
            layout.view_tabs(terminal(12), outer).is_empty(),
            "only the top-left pane holds the bar"
        );
        let mut buffer = Buffer::empty(Rect::new(0, 0, 60, 5));
        layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 60, 5)),
            None,
            None,
        );
        let border = row(&buffer, 1, 0, 30);
        assert!(border.contains("p2 (2)"), "{border:?}");
        assert!(border.contains("p3"), "{border:?}");
        let other = &spans[1];
        let down = mouse(MouseEventKind::Down(MouseButton::Left));
        assert_eq!(
            layout.moused(down, spot(1, 1 + other.column), 60),
            Moused::Focus(terminal(13)),
            "a click on another tab's entry goes to that tab"
        );
    }

    #[test]
    fn tabs_share_the_border_and_the_focused_one_is_always_drawn() {
        use show_response::laid::Shown as Said;
        let mut layout = split_layout();
        let long = |title: &str| title.to_owned();
        layout.titles = [
            (terminal(11), long("a very long title")),
            (terminal(12), long("another long one")),
        ]
        .into();
        let tab = |id, key| view(id, (0, 0, 20, 4), key);
        let tabs = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 20,
                rows: 4,
            }),
            views: vec![tab(11, Some(1)), tab(12, Some(2)), tab(13, None)],
            shown: Some(Said::Tiled(13)),
            version: None,
            owns_size: None,
            tabs: tab_each(&[11, 12, 13]),
        });
        layout.laid_out(tabs.unwrap());
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            None,
            None,
        );
        assert_eq!(row(&buffer, 1, 0, 20), "╭  a  ─  a  ─ ● t ─╮");
        let drawn = |columns| {
            let spans = layout.view_tabs(terminal(13), Rect::new(0, 0, columns, 4));
            spans
                .iter()
                .map(|span| (span.id, span.column, span.columns))
                .collect::<Vec<_>>()
        };
        let (one, two, three) = (terminal(11), terminal(12), terminal(13));
        assert_eq!(
            drawn(7),
            [(one, 0, 1), (two, 2, 1), (three, 4, 1)],
            "a column each"
        );
        assert_eq!(
            drawn(6),
            [(two, 0, 1), (three, 2, 1)],
            "the tabs before it go first"
        );
        assert_eq!(drawn(3), [(three, 0, 1)], "the focused tab alone");
        assert!(drawn(2).is_empty(), "a border with no room draws no tab");
    }

    #[test]
    fn a_press_focuses_the_terminal_under_it_or_goes_to_its_worktree_or_reaches_the_program() {
        let mut layout = split_layout();
        let down = mouse(MouseEventKind::Down(MouseButton::Left));
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left));
        let up = mouse(MouseEventKind::Up(MouseButton::Left));
        let at = |moused: Moused| match moused {
            Moused::Sent(key, said) => Some((key.id.get(), said.row, said.column)),
            Moused::Nothing
            | Moused::Go(_)
            | Moused::Focus(_)
            | Moused::Unzoom
            | Moused::TakeSize
            | Moused::TakeBack(_)
            | Moused::Board(..) => None,
        };
        assert_eq!(
            layout.moused(down, spot(2, 14), 22),
            Moused::Focus(terminal(12))
        );
        assert_eq!(layout.moused(down, spot(0, 9), 22), Moused::Go(worktree(2)));
        assert_eq!(layout.moused(down, spot(0, 1), 22), Moused::Nothing);
        assert_eq!(layout.moused(down, spot(1, 0), 22), Moused::Nothing);
        assert_eq!(at(layout.moused(down, spot(2, 3), 22)), Some((1, 0, 2)));
        assert_eq!(at(layout.moused(drag, spot(0, 15), 22)), Some((1, 0, 7)));
        assert_eq!(at(layout.moused(up, spot(4, 15), 22)), Some((1, 1, 7)));
        assert_eq!(layout.moused(up, spot(2, 3), 22), Moused::Nothing);
    }

    #[test]
    fn a_drag_selects_in_the_focused_terminal_and_a_new_size_lets_it_go() {
        let mut layout = split_layout();
        let press = mouse(MouseEventKind::Down(MouseButton::Left));
        assert!(layout.selects(press, spot(2, 1)));
        assert!(!layout.selects(press, spot(2, 11)));
        layout.select_from(spot(2, 1));
        layout.select_to(spot(3, 30));
        assert_eq!(layout.selected().as_deref(), Some("abcdefgh\nijklmnop"));
        assert!(matches!(layout.pointer, Pointer::Shown(_)));
        layout.framed(whole(2, &["ab"], None)).unwrap();
        assert!(matches!(layout.pointer, Pointer::Shown(_)));
        layout.framed(whole(1, &["ab"], None)).unwrap();
        assert_eq!(layout.pointer, Pointer::Free);
    }

    #[test]
    fn a_click_on_a_link_copies_it_and_the_pointer_over_one_underlines_it() {
        let mut layout = split_layout();
        layout
            .framed(whole(1, &["a/b.rs x", "ijklmnop"], None))
            .unwrap();
        layout.select_from(spot(2, 3));
        assert_eq!(layout.selected().as_deref(), Some("a/b.rs"));
        let lit = Selection {
            from: At { row: 0, column: 0 },
            to: At { row: 0, column: 5 },
        };
        assert_eq!(layout.pointer, Pointer::Shown(lit));
        layout.select_from(spot(2, 3));
        layout.select_to(spot(2, 3));
        assert_eq!(
            layout.selected().as_deref(),
            Some("a/b.rs"),
            "a press that stays is a click"
        );
        layout.select_from(spot(2, 3));
        layout.select_to(spot(2, 6));
        layout.select_to(spot(2, 3));
        assert_eq!(
            layout.selected(),
            None,
            "a drag that comes back is no click"
        );
        assert_eq!(layout.pointer, Pointer::Free);
        layout.select_from(spot(2, 8));
        assert_eq!(layout.selected(), None, "a click on a word copies nothing");
        assert_eq!(layout.pointer, Pointer::Free);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            Some(spot(2, 2)),
            None,
        );
        let underlined = |x| buffer[(x, 2)].modifier.contains(Modifier::UNDERLINED);
        let line: String = (1..9)
            .map(|x| if underlined(x) { '_' } else { ' ' })
            .collect();
        assert_eq!(line, "______  ");
        assert_eq!(
            layout.pointed(spot(2, 13)),
            None,
            "only in the focused terminal"
        );
        let size = frames::Size {
            columns: side(8),
            rows: side(2),
        };
        let rows = Rows::Whole(lines(&["a/b.rs x", "ijklmnop"]));
        layout
            .framed(Frame::new(key(1), size, rows, None, true).unwrap())
            .unwrap();
        let taken = "where the program takes the mouse, none shows";
        assert_eq!(layout.pointed(spot(2, 2)), None, "{taken}");
        layout.framed(whole(1, &["x a/b.rs"], None)).unwrap();
        let past = "past a screen shorter than its view, none shows";
        assert_eq!(layout.pointed(spot(3, 8)), None, "{past}");
        layout.select_from(spot(3, 8));
        assert_eq!(layout.selected(), None, "nor does a click there copy");
        assert_eq!(layout.pointer, Pointer::Free);
        layout.select_from(spot(3, 8));
        layout.select_to(spot(2, 3));
        assert_eq!(
            layout.selected().as_deref(),
            Some("a/b.rs"),
            "a drag from there still selects"
        );
    }

    #[test]
    fn changed_rows_follow_only_a_frame_of_their_size_and_a_terminal_laid_out_no_more_drops() {
        let mut layout = split_layout();
        let changed = Rows::Changed(vec![(0, lines(&["c"]).remove(0))]);
        let size = frames::Size {
            columns: side(1),
            rows: side(1),
        };
        let frame = Frame::new(key(1), size, changed, None, false).unwrap();
        let why = layout.framed(frame).unwrap_err();
        assert_eq!(why, "a frame of 1x1 changes the rows of 8x2");
        layout.laid_out(laid(vec![view(12, (0, 0, 20, 4), Some(2))], 12, false));
        assert_eq!(layout.screens.keys().copied().collect::<Vec<_>>(), [key(2)]);
        layout.framed(whole(1, &["no"], None)).unwrap();
        let lacked = "a terminal its layout lacks gets no screen";
        assert!(!layout.screens.contains_key(&key(1)), "{lacked}");
        layout.go(worktree(2), Instant::now());
        assert_eq!(
            layout.focused(),
            None,
            "a layout of another worktree lays out nothing here"
        );
    }

    #[test]
    fn a_frame_moves_its_glyphs_into_the_screen_without_cloning_and_replaces_only_changed_rows() {
        let ptr_of = |shows: &Shows| match shows {
            Shows::Narrow(grapheme) | Shows::Wide(grapheme) => grapheme.as_str().as_ptr(),
            Shows::Blank => panic!("expected a grapheme"),
        };
        let heap_line = |lead: &str, rest: &str| {
            let mut glyphs = Vec::with_capacity(1 + rest.len());
            glyphs.push(narrow(lead));
            glyphs.extend(rest.chars().map(|it| narrow(&it.to_string())));
            let columns = side(u16::try_from(glyphs.len()).unwrap());
            Line::new(glyphs, Ending::Here, columns).unwrap()
        };
        let row0_lead = format!("a{}", "\u{0301}".repeat(12));
        let row1_lead = format!("i{}", "\u{0301}".repeat(12));
        let updated_lead = format!("Q{}", "\u{0301}".repeat(12));
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(layout.laid_out(laid(halves(), 11, false)), LaidOut::Shown);
        let size = frames::Size {
            columns: side(8),
            rows: side(2),
        };
        let first = Frame::new(
            key(1),
            size,
            Rows::Whole(vec![
                heap_line(&row0_lead, "bcdefgh"),
                heap_line(&row1_lead, "jklmnop"),
            ]),
            None,
            false,
        )
        .unwrap();
        let Rows::Whole(initial) = first.rows() else {
            unreachable!()
        };
        let row0_ptr = ptr_of(&initial[0].glyphs()[0].shows);
        let row1_ptr = ptr_of(&initial[1].glyphs()[0].shows);
        layout.framed(first).unwrap();
        let screen = &layout.screens[&key(1)];
        let row0_glyphs_ptr = screen.lines()[0].glyphs().as_ptr();
        assert_eq!(ptr_of(&screen.lines()[0].glyphs()[0].shows), row0_ptr);
        assert_eq!(ptr_of(&screen.lines()[1].glyphs()[0].shows), row1_ptr);

        let updated = heap_line(&updated_lead, "RSTUVWX");
        let updated_ptr = ptr_of(&updated.glyphs()[0].shows);
        let cursor = Some(Cursor {
            row: 1,
            column: 3,
            shape: frames::CursorShape::Bar,
            blinking: true,
        });
        let changed = Frame::new(
            key(1),
            size,
            Rows::Changed(vec![(1, updated)]),
            cursor,
            true,
        );
        layout.framed(changed.unwrap()).unwrap();
        let screen = &layout.screens[&key(1)];
        assert_eq!(
            screen.lines()[0].glyphs().as_ptr(),
            row0_glyphs_ptr,
            "row 0 buffer stayed in place"
        );
        assert_eq!(
            ptr_of(&screen.lines()[0].glyphs()[0].shows),
            row0_ptr,
            "row 0 stayed in place"
        );
        assert_eq!(
            ptr_of(&screen.lines()[1].glyphs()[0].shows),
            updated_ptr,
            "row 1 moved in"
        );
        assert_eq!(screen.cursor(), cursor);
        assert!(screen.tracks_mouse());
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
        let (cursor_at, _) = layout.draw(
            Clean::of_empty(&mut buffer, Rect::new(0, 0, 20, 5)),
            None,
            None,
        );
        assert_eq!(row(&buffer, 2, 1, 9), format!("{row0_lead}bcdefgh"));
        assert_eq!(row(&buffer, 3, 1, 9), format!("{updated_lead}RSTUVWX"));
        assert_eq!(cursor_at.map(|c| c.position), Some(Position::new(4, 3)));
    }

    #[test]
    fn drawing_a_layout_leaves_untouched_cells_in_its_area_alone() {
        let mut layout = split_layout();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 24, 6));
        for spot in [(2, 5), (22, 2), (19, 0)] {
            buffer[spot].set_symbol("x");
        }
        let _ = layout.draw(
            Clean::unchecked(&mut buffer, Rect::new(2, 0, 22, 6)),
            None,
            None,
        );
        for spot in [(2, 5), (22, 2), (19, 0)] {
            assert_eq!(
                buffer[spot].symbol(),
                "x",
                "layout draw does not reset untouched cells"
            );
        }
        assert_eq!(row(&buffer, 2, 2, 12), "│abcdefgh│");
    }

    fn laid_in(id: u64, views: Vec<show_response::View>) -> Heard {
        use show_response::laid::Shown as Said;
        let shown = views.first().map(|view| Said::Tiled(view.id));
        let size = Some(show_request::Size {
            columns: 20,
            rows: 4,
        });
        let said = show_response::Laid {
            worktree: id,
            size,
            views,
            shown,
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        };
        Heard::Laid {
            laid: Laid::heard(said).unwrap(),
            heard: Echoed::Through(AskNumber::HELLO),
        }
    }

    #[test]
    fn d_twice_in_a_row_closes_the_welcome_view_and_anything_between_starts_over() {
        use show_response::view::Found as Said;
        let welcome = |at: (u32, u32, u32, u32)| {
            let mut it = view(12, at, None);
            it.found = Some(Said::Welcome(()));
            it
        };
        let views = || vec![view(11, (0, 0, 10, 4), Some(1)), welcome((10, 0, 10, 4))];
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(layout.laid_out(laid(views(), 12, false)), LaidOut::Shown);
        let typed = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let d = typed(KeyCode::Char(CLOSE));
        let welcome = Some(ViewId::of(12).unwrap());
        assert_eq!(layout.closes(&d, 1, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&d, 2, SingleKeyShortcuts::Enabled),
            welcome,
            "d d closes it, by its id"
        );
        assert_eq!(layout.closes(&d, 3, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&typed(KeyCode::Char('x')), 4, SingleKeyShortcuts::Enabled),
            None
        );
        assert_eq!(
            layout.closes(&d, 5, SingleKeyShortcuts::Enabled),
            None,
            "another key between the two starts over"
        );
        let ctrl_d = KeyEvent::new(KeyCode::Char(CLOSE), KeyModifiers::CONTROL);
        assert_eq!(layout.closes(&ctrl_d, 6, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&d, 7, SingleKeyShortcuts::Enabled),
            None,
            "Ctrl d is no d"
        );
        assert_eq!(layout.laid_out(laid(views(), 11, false)), LaidOut::Shown);
        assert_eq!(layout.laid_out(laid(views(), 12, false)), LaidOut::Shown);
        assert_eq!(
            layout.closes(&d, 8, SingleKeyShortcuts::Enabled),
            None,
            "a focus gone elsewhere and back starts over"
        );
        assert_eq!(layout.closes(&d, 9, SingleKeyShortcuts::Enabled), welcome);
        assert_eq!(layout.closes(&d, 10, SingleKeyShortcuts::Enabled), None);
        let elsewhere = "an input lune takes itself between the two starts over";
        assert_eq!(
            layout.closes(&d, 12, SingleKeyShortcuts::Enabled),
            None,
            "{elsewhere}"
        );
        assert_eq!(layout.closes(&d, 13, SingleKeyShortcuts::Enabled), welcome);
    }

    #[test]
    fn the_close_chord_follows_the_single_key_shortcuts_mode() {
        use show_response::view::Found as Said;
        let mut said = view(12, (0, 0, 20, 4), None);
        said.found = Some(Said::Welcome(()));
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(layout.laid_out(laid(vec![said], 12, false)), LaidOut::Shown);
        let welcome = Some(ViewId::of(12).unwrap());
        let bare = KeyEvent::new(KeyCode::Char(CLOSE), KeyModifiers::NONE);
        let alt = KeyEvent::new(KeyCode::Char(CLOSE), KeyModifiers::ALT);

        let disabled = SingleKeyShortcuts::Disabled;
        for (input, key) in (1..).zip([bare, bare, alt, alt, bare]) {
            assert_eq!(layout.closes(&key, input, disabled), None, "{key:?}");
        }
        let in_alt = SingleKeyShortcuts::Alt;
        assert_eq!(layout.closes(&bare, 6, in_alt), None);
        assert_eq!(layout.closes(&bare, 7, in_alt), None, "bare d never leads");
        assert_eq!(layout.closes(&alt, 8, in_alt), None);
        assert_eq!(layout.closes(&bare, 9, in_alt), welcome, "Alt d then d");
        assert_eq!(layout.closes(&alt, 10, in_alt), None);
        assert_eq!(layout.closes(&alt, 11, in_alt), welcome, "Alt d Alt d");

        for (mode, expected) in [
            (SingleKeyShortcuts::Enabled, "d d  close it"),
            (SingleKeyShortcuts::Alt, "Alt d d  close it"),
            (SingleKeyShortcuts::Disabled, "Close it from the sidebar"),
        ] {
            assert_eq!(
                welcome_keys(mode),
                format!("{expected}   Ctrl hjkl  another view")
            );
        }
    }

    #[test]
    fn a_held_d_closes_no_welcome_view_and_after_d_d_reaches_no_view() {
        use show_response::view::Found as Said;
        let mut welcome = view(12, (10, 0, 10, 4), None);
        welcome.found = Some(Said::Welcome(()));
        let views = || vec![view(11, (0, 0, 10, 4), Some(1)), welcome];
        let mut layout = Layout::new(worktree(1), None);
        layout.laid_out(laid(views(), 12, false));
        let kind = |kind| KeyEvent::new_with_kind(KeyCode::Char(CLOSE), KeyModifiers::NONE, kind);
        let (d, held) = (kind(KeyEventKind::Press), kind(KeyEventKind::Repeat));
        assert_eq!(layout.closes(&d, 1, SingleKeyShortcuts::Enabled), None);
        for input in 2..6 {
            assert!(!layout.held_after_close(&held));
            assert_eq!(
                layout.closes(&held, input, SingleKeyShortcuts::Enabled),
                None,
                "a held d is no d d"
            );
        }
        assert_eq!(layout.closes(&d, 6, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&d, 7, SingleKeyShortcuts::Enabled),
            Some(ViewId::of(12).unwrap())
        );
        assert_eq!(
            layout.laid_out(laid(vec![view(11, (0, 0, 20, 4), Some(1))], 11, false)),
            LaidOut::Shown,
        );
        assert!(
            layout.held_after_close(&held),
            "the d held after the close is dropped"
        );
        assert!(layout.held_after_close(&held));
        assert!(
            !layout.held_after_close(&d),
            "a d pressed again reaches the terminal"
        );
        assert!(!layout.held_after_close(&held));
    }

    #[test]
    fn a_worktree_emptied_is_left_and_one_gone_back_to_opens_again() {
        let unserved = tempfile::tempdir().unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(20).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let folder = unserved.path().to_owned();
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(folder),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        assert!(shown.is_err(), "no luned serves this folder");
        let one = || vec![view(11, (0, 0, 20, 4), Some(1))];
        assert!(
            matches!(viewed.heard(laid_in(1, Vec::new())), Heeded::Changed),
            "first, it opens"
        );
        assert!(matches!(viewed.heard(laid_in(1, one())), Heeded::Changed));
        let emptied = viewed.heard(laid_in(1, Vec::new()));
        assert!(
            matches!(emptied, Heeded::Emptied),
            "its last terminal closed, lune leaves it"
        );
        viewed.go(&Machine::Local, worktree(2)).unwrap();
        let two = vec![view(21, (0, 0, 20, 4), Some(2))];
        assert!(matches!(viewed.heard(laid_in(2, two)), Heeded::Changed));
        viewed.go(&Machine::Local, worktree(1)).unwrap();
        let back = viewed.heard(laid_in(1, Vec::new()));
        assert!(
            matches!(back, Heeded::Changed),
            "gone back to, it opens as it did first"
        );
        assert!(matches!(viewed.heard(laid_in(1, one())), Heeded::Changed));
        let again = viewed.heard(laid_in(1, Vec::new()));
        assert!(
            matches!(again, Heeded::Emptied),
            "emptied again, lune leaves it again"
        );
    }

    fn pasted(text: &str) -> typed::Event {
        typed::Event::Paste(api::Paste {
            text: text.to_owned(),
        })
    }

    fn found(terminal: u64, said: show_response::view::Found) -> show_response::View {
        let mut it = view(terminal, (0, 0, 20, 4), None);
        it.found = Some(said);
        it
    }

    fn laid_on(id: u64, focused: show_response::View) -> Laid {
        let Heard::Laid { laid, .. } = laid_in(id, vec![focused]) else {
            unreachable!()
        };
        laid
    }

    fn sent(layout: &mut Layout, now: Instant) -> Option<(TerminalKey, VecDeque<typed::Event>)> {
        layout
            .take_unsent(Some(()), now)
            .map(|((), key, events)| (key, events))
    }

    #[test]
    fn events_typed_before_a_terminal_wait_for_it_and_go_in_order_once_it_is_shown() {
        use show_response::view::Found as Said;
        let now = Instant::now();
        let mut layout = Layout::new(worktree(1), None);
        layout.keep_unsent(pasted("a"), now);
        layout.keep_unsent(pasted("b"), now);
        assert_eq!(sent(&mut layout, now), None, "no layout yet");
        assert_eq!(
            layout.laid_out(laid_on(1, found(11, Said::Looking(())))),
            LaidOut::Shown
        );
        assert_eq!(
            sent(&mut layout, now),
            None,
            "its terminal is yet to be found"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        assert_eq!(layout.take_unsent(None::<()>, now), None, "no viewer yet");
        let sent_now = sent(&mut layout, now);
        assert_eq!(
            sent_now,
            Some((key(1), VecDeque::from([pasted("a"), pasted("b")])))
        );
        assert_eq!(sent(&mut layout, now), Some((key(1), VecDeque::new())));
    }

    #[test]
    fn events_kept_are_dropped_for_a_terminal_lost_welcoming_or_lune_s_own() {
        use show_response::view::Found as Said;
        let now = Instant::now();
        let terminal = || view(11, (0, 0, 20, 4), Some(1));
        let nowhere = [found(11, Said::Lost(())), found(11, Said::Welcome(()))];
        for focused in nowhere {
            let mut layout = Layout::new(worktree(1), None);
            layout.keep_unsent(pasted("a"), now);
            assert_eq!(layout.laid_out(laid_on(1, focused)), LaidOut::Shown);
            assert_eq!(sent(&mut layout, now), None);
            assert_eq!(layout.laid_out(laid_on(1, terminal())), LaidOut::Shown);
            assert_eq!(sent(&mut layout, now), Some((key(1), VecDeque::new())));
        }
        let mut layout = Layout::new(worktree(1), Some(key(1)));
        layout.keep_unsent(pasted("a"), now);
        assert_eq!(layout.laid_out(laid_on(1, terminal())), LaidOut::Shown);
        assert_eq!(sent(&mut layout, now), None, "lune types not into itself");
        assert!(matches!(layout.unsent.held, Held::Nothing));
    }

    #[test]
    fn events_kept_for_a_terminal_never_reach_the_one_put_in_its_view_in_its_place() {
        let now = Instant::now();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.keep_unsent(pasted("a"), now);
        assert_eq!(
            layout.take_unsent(None::<()>, now),
            None,
            "its viewer is lost"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::new())),
            "remade"
        );
    }

    #[test]
    fn events_kept_for_one_worktree_never_reach_another_gone_to_or_followed() {
        use show_response::view::Found as Said;
        let now = Instant::now();
        let mut layout = Layout::new(worktree(1), None);
        layout.keep_unsent(pasted("a"), now);
        layout.go(worktree(2), now);
        assert_eq!(
            layout.laid_out(laid_on(2, view(21, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::new())),
            "gone to"
        );
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, found(11, Said::Looking(())))),
            LaidOut::Shown
        );
        layout.keep_unsent(pasted("a"), now);
        let followed = laid_on(2, view(21, (0, 0, 20, 4), Some(2)));
        assert!(layout.followed(&followed, now));
        assert_eq!(layout.laid_out(followed), LaidOut::Shown);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::new())),
            "followed"
        );
    }

    #[test]
    fn events_kept_for_one_view_never_reach_another_focused_in_its_place() {
        use show_response::view::Found as Said;
        let now = Instant::now();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, found(11, Said::Looking(())))),
            LaidOut::Shown
        );
        layout.keep_unsent(pasted("a"), now);
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        assert_eq!(sent(&mut layout, now), Some((key(2), VecDeque::new())));
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.keep_unsent(pasted("a"), now);
        assert_eq!(layout.take_unsent(None::<()>, now), None, "no viewer yet");
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        layout.keep_unsent(pasted("b"), now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::from([pasted("b")])))
        );
    }

    #[test]
    fn events_kept_longer_than_the_most_time_are_dropped_with_those_after_them() {
        let now = Instant::now();
        let later = now + UNSENT_FOR;
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.keep_unsent(pasted("a"), now);
        assert_eq!(
            sent(&mut layout, later),
            Some((key(1), VecDeque::from([pasted("a")])))
        );
        let too_late = later + Duration::from_millis(1);
        layout.keep_unsent(pasted("a"), now);
        layout.keep_unsent(pasted("b"), later);
        assert_eq!(sent(&mut layout, too_late), Some((key(1), VecDeque::new())));
        layout.keep_unsent(pasted("a"), now);
        layout.keep_unsent(pasted("b"), too_late);
        layout.keep_unsent(pasted("c"), too_late);
        assert_eq!(
            sent(&mut layout, too_late),
            Some((key(1), VecDeque::new())),
            "no tail"
        );
        layout.keep_unsent(pasted("d"), too_late);
        let taken = Some((key(1), VecDeque::from([pasted("d")])));
        assert_eq!(
            sent(&mut layout, too_late),
            taken,
            "a terminal took input, so on it goes"
        );
    }

    #[test]
    fn events_past_the_most_kept_are_dropped_and_those_kept_stay_in_order() {
        let now = Instant::now();
        let aim = Aim {
            worktree: worktree(1),
            focus: AimFocus::Unlaid,
        };
        let mut unsent = Unsent::new(aim);
        for index in 0..=UNSENT_MAX {
            unsent.keep(aim, pasted(&index.to_string()), now);
        }
        assert!(matches!(&unsent.held, Held::Kept(kept) if kept.dropped));
        let kept: Vec<typed::Event> = unsent.take().into();
        let first = (0..UNSENT_MAX).map(|index| pasted(&index.to_string()));
        assert_eq!(kept, first.collect::<Vec<typed::Event>>());
        assert!(
            matches!(unsent.held, Held::Nothing),
            "a batch sent starts the count over"
        );
    }

    #[test]
    fn a_review_view_renders_loads_diff_and_handles_split_ribbons_and_keys() {
        use show_response::view::Found as Said;
        let mut layout = Layout::new(worktree(1), None);
        let mut review_view = view(12, (0, 0, 112, 14), None);
        review_view.found = Some(Said::Review(()));
        let laid = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 112,
                rows: 14,
            }),
            views: vec![review_view],
            shown: Some(show_response::laid::Shown::Tiled(12)),
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        })
        .unwrap();
        assert_eq!(layout.laid_out(laid), LaidOut::Shown);
        assert!(layout.reviews());
        assert!(layout.has_review());
        assert!(layout.review_needs_load());

        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn demo() {
-    old();
+    new();
 }
";
        let response = Arc::new(
            LoadedDiff::of_wire(luned::api::ReadDiffResponse {
                base: "main".to_owned(),
                head: "feat".to_owned(),
                head_oid: None,
                patch: patch.as_bytes().to_vec(),
                truncated: false,
                untracked: Vec::new(),
            })
            .unwrap(),
        );
        for pane in layout.reviews.values_mut() {
            assert!(pane.loaded(Ok(Arc::clone(&response)), NonZeroU64::MIN));
        }
        assert!(!layout.review_needs_load());

        let area = Rect::new(0, 0, 112, 15);
        let mut buf = Buffer::empty(area);
        let (_, overlays_unicode) = layout.draw(Clean::of_empty(&mut buf, area), None, None);
        assert!(overlays_unicode.is_empty());

        let mut buf_kitty = Buffer::empty(area);
        let (_, overlays_kitty) = layout.draw(
            Clean::of_empty(&mut buf_kitty, area),
            None,
            Some(KittyCanvas {
                cell_px: (NonZeroU16::new(8).unwrap(), NonZeroU16::new(16).unwrap()),
                palette: moonlight::ribbon_palette(
                    lune_protocol::moonlight::ColorScheme::Dark,
                    lune_protocol::moonlight::Contrast::Standard,
                ),
            }),
        );
        assert_eq!(overlays_kitty.len(), 1);
        assert_eq!(overlays_kitty[0].image_id, review::KITTY_BASE_ID);

        let pane = layout.reviews.get_mut(&terminal(12)).unwrap();
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        let action = pane.key(&KeyEvent::from(KeyCode::Char('e')));
        assert!(matches!(action, ReviewAction::Explain(ref ex) if ex.path() == "src/lib.rs"));

        let kind = |kind| KeyEvent::new_with_kind(KeyCode::Char(CLOSE), KeyModifiers::NONE, kind);
        let (d, held) = (kind(KeyEventKind::Press), kind(KeyEventKind::Repeat));
        assert_eq!(layout.closes(&d, 1, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&held, 2, SingleKeyShortcuts::Enabled),
            None,
            "holding d does not close a review pane"
        );
        assert_eq!(layout.closes(&d, 3, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&d, 4, SingleKeyShortcuts::Enabled),
            Some(terminal(12)),
            "d d closes the review pane"
        );
        assert!(
            layout.held_after_close(&held),
            "trailing repeat d is swallowed after close"
        );
    }

    #[test]
    fn framed_reports_whether_the_screen_changed() {
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        assert_eq!(layout.framed(whole(1, &["ab"], None)), Ok(true));
        assert_eq!(layout.framed(whole(1, &["ab"], None)), Ok(false));
        let size = frames::Size {
            columns: side(2),
            rows: side(1),
        };
        let same_row = Frame::new(
            key(1),
            size,
            Rows::Changed(vec![(0, lines(&["ab"]).pop().unwrap())]),
            None,
            false,
        )
        .unwrap();
        assert_eq!(layout.framed(same_row), Ok(false));
        let different_row = Frame::new(
            key(1),
            size,
            Rows::Changed(vec![(0, lines(&["cd"]).pop().unwrap())]),
            None,
            false,
        )
        .unwrap();
        assert_eq!(layout.framed(different_row), Ok(true));
        let cursor = Some(Cursor {
            row: 0,
            column: 1,
            shape: frames::CursorShape::Bar,
            blinking: false,
        });
        let moved_cursor =
            Frame::new(key(1), size, Rows::Changed(Vec::new()), cursor, false).unwrap();
        assert_eq!(layout.framed(moved_cursor), Ok(true));
        let same_cursor =
            Frame::new(key(1), size, Rows::Changed(Vec::new()), cursor, false).unwrap();
        assert_eq!(layout.framed(same_cursor), Ok(false));
    }

    #[test]
    fn events_typed_while_awaiting_a_focus_change_wait_past_stale_layouts_and_reach_the_new_view() {
        use show_response::view::Found as Said;
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.await_focus(WaitingFor::Focus(at(2)), now);
        layout.keep_unsent(pasted("a"), now);
        layout.keep_unsent(pasted("b"), now);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "held while awaiting the new view"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Through(at(1)), now);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "an earlier layout leaves them held"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, found(12, Said::Looking(())))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Through(at(2)), now);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "still waits for the new terminal's key"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Through(at(2)), now);
        let expected = Some((key(2), VecDeque::from([pasted("a"), pasted("b")])));
        assert_eq!(
            sent(&mut layout, now),
            expected,
            "flushes in order into the new view"
        );
    }

    #[test]
    fn events_typed_while_awaiting_a_refused_or_superseded_focus_change_are_dropped() {
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.await_focus(WaitingFor::Focus(at(2)), now);
        layout.keep_unsent(pasted("for-new"), now);
        layout.heard_refused(Echoed::Through(at(1)), now);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "an earlier refusal leaves the wait standing"
        );
        layout.heard_refused(Echoed::Through(at(2)), now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(1), VecDeque::new())),
            "not leaked to old"
        );
        layout.keep_unsent(pasted("after"), now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(1), VecDeque::from([pasted("after")])))
        );

        layout.await_focus(WaitingFor::Focus(at(3)), now);
        layout.keep_unsent(pasted("first"), now);
        layout.await_focus(WaitingFor::Focus(at(4)), now);
        layout.keep_unsent(pasted("second"), now);
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Through(at(3)), now);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "superseded reply leaves newer wait standing"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, view(13, (0, 0, 20, 4), Some(3)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Through(at(4)), now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(3), VecDeque::from([pasted("second")])))
        );

        layout.await_focus(WaitingFor::Focus(at(5)), now);
        layout.keep_unsent(pasted("lost-stream"), now);
        layout.stream_lost(now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(3), VecDeque::new())),
            "dropped on stream loss"
        );
    }

    #[test]
    fn an_older_daemon_with_no_heard_number_unblocks_an_awaited_focus_change() {
        let now = Instant::now();
        let at = AskNumber::of(2).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.await_focus(WaitingFor::Focus(at), now);
        layout.keep_unsent(pasted("a"), now);
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Unnumbered, now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::from([pasted("a")])))
        );
    }

    #[test]
    fn a_welcome_view_is_not_closed_while_focus_is_moving_away() {
        use show_response::view::Found as Said;
        let now = Instant::now();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, found(11, Said::Welcome(())))),
            LaidOut::Shown
        );
        assert!(layout.welcomes());
        layout.await_focus(WaitingFor::Focus(AskNumber::of(2).unwrap()), now);
        assert!(
            !layout.welcomes(),
            "keys typed after leaving welcome wait for the next view"
        );
        layout.heard_refused(Echoed::Through(AskNumber::of(2).unwrap()), now);
        assert!(layout.welcomes());
    }

    #[test]
    fn a_crossing_edge_drops_kept_events_while_a_staying_edge_flushes_them() {
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let step = |n| NonZeroU64::new(n).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );

        layout.await_focus(
            WaitingFor::Step {
                ask: at(2),
                step: step(1),
            },
            now,
        );
        layout.keep_unsent(pasted("crossing"), now);
        let earlier = layout.heard_edged(
            worktree(1),
            Direction::Left,
            step(1),
            Echoed::Through(at(1)),
            now,
        );
        assert_eq!(
            earlier,
            EdgeHeard::Ignored,
            "an earlier heard leaves the wait standing"
        );
        assert_eq!(sent(&mut layout, now), None);
        let crosses = layout.heard_edged(
            worktree(1),
            Direction::Left,
            step(1),
            Echoed::Through(at(2)),
            now,
        );
        assert_eq!(crosses, EdgeHeard::Crosses(Across::Before));
        layout.crossed_edge(now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(1), VecDeque::new())),
            "dropped on cross"
        );

        layout.await_focus(
            WaitingFor::Step {
                ask: at(3),
                step: step(2),
            },
            now,
        );
        layout.keep_unsent(pasted("staying-right"), now);
        let right = layout.heard_edged(
            worktree(1),
            Direction::Right,
            step(2),
            Echoed::Through(at(3)),
            now,
        );
        assert_eq!(right, EdgeHeard::Crosses(Across::After));
        layout.stayed_at_edge(now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(1), VecDeque::from([pasted("staying-right")]))),
            "flushed when a right edge has no worktree tab after it",
        );

        layout.await_focus(
            WaitingFor::Step {
                ask: at(4),
                step: step(3),
            },
            now,
        );
        layout.keep_unsent(pasted("staying-up"), now);
        let up = layout.heard_edged(
            worktree(1),
            Direction::Up,
            step(3),
            Echoed::Through(at(4)),
            now,
        );
        assert_eq!(up, EdgeHeard::Stayed);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(1), VecDeque::from([pasted("staying-up")]))),
            "flushed when vertical focus stayed on the view",
        );
    }

    #[test]
    fn forgetting_a_pending_step_drops_kept_events_and_ignores_its_edge() {
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let step = NonZeroU64::new(1).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );

        layout.await_focus(WaitingFor::Step { ask: at(2), step }, now);
        layout.keep_unsent(pasted("abandoned"), now);
        layout.forget_step(now);
        let edged = layout.heard_edged(
            worktree(1),
            Direction::Left,
            step,
            Echoed::Through(at(2)),
            now,
        );
        assert_eq!(edged, EdgeHeard::Ignored);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(1), VecDeque::new())),
            "abandoned step input never flushes into the old terminal",
        );
    }

    #[test]
    fn an_older_daemon_edge_for_a_superseded_step_never_unblocks_a_newer_focus_wait() {
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let step = NonZeroU64::new(1).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );

        layout.await_focus(WaitingFor::Step { ask: at(2), step }, now);
        layout.await_focus(WaitingFor::Focus(at(3)), now);
        layout.keep_unsent(pasted("for-new"), now);
        let stale = layout.heard_edged(worktree(1), Direction::Left, step, Echoed::Unnumbered, now);
        assert_eq!(stale, EdgeHeard::Ignored);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "stale unnumbered edge never leaks into old tab"
        );
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Unnumbered, now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::from([pasted("for-new")])))
        );
    }

    #[test]
    fn following_a_rehomed_terminal_drops_old_events_and_keeps_unreached_wait() {
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let step = NonZeroU64::new(1).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.await_focus(WaitingFor::Focus(at(2)), now);
        layout.keep_unsent(pasted("before-rehome"), now);
        let rehomed = laid_on(2, view(11, (0, 0, 20, 4), Some(1)));
        assert!(layout.followed(&rehomed, now));
        assert_eq!(layout.laid_out(rehomed), LaidOut::Shown);
        layout.heard_laid(Echoed::Through(at(1)), now);
        assert_eq!(
            layout.awaiting,
            Some(WaitingFor::Focus(at(2))),
            "unreached ask stays awaited"
        );
        layout.keep_unsent(pasted("after-rehome"), now);
        assert_eq!(
            sent(&mut layout, now),
            None,
            "does not leak into rehomed terminal before ask"
        );
        assert_eq!(
            layout.laid_out(laid_on(2, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        layout.heard_laid(Echoed::Through(at(2)), now);
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::from([pasted("after-rehome")]))),
            "drops old worktree input and flushes post-rehome input into the awaited view",
        );

        layout.await_focus(WaitingFor::Step { ask: at(3), step }, now);
        layout.keep_unsent(pasted("before-step-rehome"), now);
        let rehomed = laid_on(3, view(12, (0, 0, 20, 4), Some(2)));
        assert!(layout.followed(&rehomed, now));
        assert_eq!(layout.laid_out(rehomed), LaidOut::Shown);
        layout.heard_laid(Echoed::Through(at(2)), now);
        let edged = layout.heard_edged(
            worktree(3),
            Direction::Left,
            step,
            Echoed::Through(at(3)),
            now,
        );
        assert_eq!(
            edged,
            EdgeHeard::Crosses(Across::Before),
            "pending step still resolves"
        );
        layout.crossed_edge(now);
        assert_eq!(sent(&mut layout, now), Some((key(2), VecDeque::new())));

        layout.await_focus(WaitingFor::Focus(at(4)), now);
        layout.keep_unsent(pasted("before-reached-rehome"), now);
        let rehomed = laid_on(4, view(12, (0, 0, 20, 4), Some(2)));
        assert!(layout.followed(&rehomed, now));
        assert_eq!(layout.laid_out(rehomed), LaidOut::Shown);
        layout.heard_laid(Echoed::Through(at(4)), now);
        assert!(
            layout.awaiting.is_none(),
            "reached rehome layout clears focus wait"
        );
        assert_eq!(sent(&mut layout, now), Some((key(2), VecDeque::new())));
    }

    #[test]
    fn events_typed_before_an_empty_worktree_opens_its_first_shell_reach_that_shell() {
        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(20).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();
        viewed.watched_at = Some(Instant::now());
        let at = |n| Echoed::Through(AskNumber::of(n).unwrap());
        let empty = |id, heard| {
            let size = Some(show_request::Size {
                columns: 20,
                rows: 4,
            });
            let said = show_response::Laid {
                worktree: id,
                size,
                views: Vec::new(),
                shown: None,
                version: None,
                owns_size: None,
                tabs: Vec::new(),
            };
            Heard::Laid {
                laid: Laid::heard(said).unwrap(),
                heard,
            }
        };
        let shown = |id, v, k, heard| {
            use show_response::laid::Shown as Said;
            let size = Some(show_request::Size {
                columns: 20,
                rows: 4,
            });
            let views = vec![view(v, (0, 0, 20, 4), Some(k))];
            let said = show_response::Laid {
                worktree: id,
                size,
                views,
                shown: Some(Said::Tiled(v)),
                version: None,
                owns_size: None,
                tabs: Vec::new(),
            };
            Heard::Laid {
                laid: Laid::heard(said).unwrap(),
                heard,
            }
        };

        assert!(!viewed.paste("start-a"));
        assert!(matches!(viewed.heard(empty(1, at(1))), Heeded::Changed));
        assert!(!viewed.paste("start-b"));
        assert!(matches!(
            viewed.heard(shown(1, 11, 1, at(2))),
            Heeded::Changed
        ));
        assert_eq!(
            sent(&mut viewed.layout, Instant::now()),
            Some((
                key(1),
                VecDeque::from([pasted("start-a"), pasted("start-b")])
            )),
            "startup typeahead survives auto-opening Beside::Alone",
        );

        viewed.go(&Machine::Local, worktree(2)).unwrap();
        assert!(!viewed.paste("go-a"));
        assert!(matches!(viewed.heard(empty(2, at(3))), Heeded::Changed));
        assert!(!viewed.paste("go-b"));
        assert!(matches!(
            viewed.heard(shown(2, 21, 2, at(4))),
            Heeded::Changed
        ));
        assert_eq!(
            sent(&mut viewed.layout, Instant::now()),
            Some((key(2), VecDeque::from([pasted("go-a"), pasted("go-b")]))),
            "go typeahead survives auto-opening Beside::Alone",
        );
    }

    #[test]
    fn reconnecting_show_hides_stale_arrangement_until_fresh_laid_arrives() {
        use show_response::laid::Shown as Said;
        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(20).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();
        viewed.watched_at = Some(Instant::now());
        assert!(!viewed.live(), "connecting show is not live yet");
        assert_eq!(viewed.arranged(), None);

        let one = vec![view(11, (0, 0, 20, 4), Some(1))];
        assert!(matches!(
            viewed.heard(laid_in(1, one.clone())),
            Heeded::Changed
        ));
        assert!(viewed.live());
        assert_eq!(viewed.arranged(), Some((Grouped::Lone, None)));

        assert!(matches!(
            viewed.heard(Heard::Lost("gone".to_owned())),
            Heeded::Lost(_)
        ));
        assert!(!viewed.live());
        assert_eq!(viewed.arranged(), None);
        assert_eq!(viewed.focused(), Some(terminal(11)));

        viewed.shown().unwrap();
        assert!(
            !viewed.live(),
            "reconnecting show stays not live until fresh Laid"
        );
        assert_eq!(
            viewed.arranged(),
            None,
            "stale pre-disconnect arrangement stays hidden"
        );
        assert_eq!(viewed.focused(), Some(terminal(11)));

        let tabs = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 20,
                rows: 4,
            }),
            views: vec![
                view(11, (0, 0, 20, 4), Some(1)),
                view(12, (0, 0, 20, 4), Some(2)),
            ],
            shown: Some(Said::Tiled(11)),
            version: None,
            owns_size: None,
            tabs: tab_each(&[11, 12]),
        };
        let fresh = Heard::Laid {
            laid: Laid::heard(tabs).unwrap(),
            heard: Echoed::Through(AskNumber::HELLO),
        };
        assert!(matches!(viewed.heard(fresh), Heeded::Changed));
        assert!(viewed.live());
        assert_eq!(viewed.arranged(), Some((Grouped::Tabs, None)));
    }

    #[test]
    fn leaving_a_worktree_drops_events_kept_for_an_awaited_focus_change() {
        let now = Instant::now();
        let at = |n| AskNumber::of(n).unwrap();
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        layout.await_focus(WaitingFor::Focus(at(2)), now);
        layout.keep_unsent(pasted("before-left"), now);
        assert!(layout.left(worktree(1), now));
        assert_eq!(
            layout.laid_out(laid_on(1, view(12, (0, 0, 20, 4), Some(2)))),
            LaidOut::Shown
        );
        assert_eq!(
            sent(&mut layout, now),
            Some((key(2), VecDeque::new())),
            "events kept before the worktree left never leak into a later layout",
        );
    }

    #[test]
    fn opening_a_view_after_stepping_cancels_the_pending_step_edge_and_disconnect_hides_arrangement()
     {
        let unserved = tempfile::tempdir().unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(20).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let folder = unserved.path().to_owned();
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(folder),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        assert!(shown.is_err(), "no luned serves this folder");
        let one = vec![view(11, (0, 0, 20, 4), Some(1))];
        assert!(matches!(viewed.heard(laid_in(1, one)), Heeded::Changed));
        assert_eq!(
            viewed.arranged(),
            None,
            "disconnected show claims no live arrangement"
        );
        assert_eq!(viewed.focused(), Some(terminal(11)));
        let now = Instant::now();
        let step = NonZeroU64::new(1).unwrap();
        viewed.layout.await_focus(
            WaitingFor::Step {
                ask: AskNumber::of(2).unwrap(),
                step,
            },
            now,
        );
        viewed
            .layout
            .await_focus(WaitingFor::Focus(AskNumber::of(3).unwrap()), now);
        let edged = Heard::Edged {
            worktree: worktree(1),
            direction: Direction::Left,
            step,
            heard: Echoed::Through(AskNumber::of(2).unwrap()),
        };
        assert!(
            matches!(viewed.heard(edged), Heeded::Quiet),
            "a newer focus ask cancels an earlier step's edge",
        );
        assert!(matches!(
            viewed.heard(Heard::Lost("gone".to_owned())),
            Heeded::Lost(_)
        ));
        assert!(
            viewed.layout.awaiting.is_none(),
            "losing the stream clears any pending wait"
        );
    }

    #[test]
    fn let_go_cancels_active_pointer_captures_while_keeping_shown_selection() {
        let dir = tempfile::tempdir().unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(20).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(dir.path().to_owned()),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        assert!(shown.is_err(), "no luned serves this folder");
        let one = vec![view(11, (0, 0, 20, 4), Some(1))];
        assert!(matches!(viewed.heard(laid_in(1, one)), Heeded::Changed));
        assert!(
            viewed
                .layout
                .framed(whole(1, &["abcdefgh", "ijklmnop"], None))
                .unwrap()
        );

        viewed.select_from(spot(2, 1));
        assert!(viewed.let_go(), "let_go reports clearing an active press");
        assert_eq!(viewed.layout.pointer, Pointer::Free);

        viewed.select_from(spot(2, 1));
        viewed.select_to(spot(2, 5));
        assert!(matches!(viewed.layout.pointer, Pointer::Selecting(_)));
        assert!(
            viewed.let_go(),
            "let_go reports clearing an active selection drag"
        );
        assert_eq!(viewed.layout.pointer, Pointer::Free);

        viewed.layout.pointer = Pointer::Sending;
        assert!(
            !viewed.let_go(),
            "clearing Sending does not report a visible selection change"
        );
        assert_eq!(viewed.layout.pointer, Pointer::Free);

        viewed.select_from(spot(2, 1));
        viewed.select_to(spot(2, 5));
        assert_eq!(viewed.selected().as_deref(), Some("abcde"));
        let shown = viewed.layout.pointer;
        assert!(matches!(shown, Pointer::Shown(_)));
        assert!(
            !viewed.let_go(),
            "let_go keeps a completed selection highlight"
        );
        assert_eq!(viewed.layout.pointer, shown);
    }

    #[test]
    fn pane_copy_goes_through_only_for_the_active_watcher_and_focused_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(20).unwrap(), NonZeroU16::new(4).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, _) = Viewed::start(
            1,
            RuntimeFolder::new(dir.path().to_owned()),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        let two = vec![
            view(11, (0, 0, 10, 4), Some(1)),
            view(12, (10, 0, 10, 4), Some(2)),
        ];
        assert!(matches!(viewed.heard(laid_in(1, two)), Heeded::Changed));
        let watcher = viewed
            .watcher
            .as_ref()
            .expect("a watcher watches the views")
            .number;
        let copy = |id, text: &str| {
            let text = lune_protocol::clipboard::ClipboardText::new(text.to_owned()).unwrap();
            Copied::new(key(id), text)
        };
        assert!(matches!(
            viewed.seen_copied(watcher, copy(1, "focused copy")),
            Heeded::Copy(ref excerpt) if &**excerpt == "focused copy"
        ));
        assert!(matches!(
            viewed.seen_copied(watcher, copy(2, "unfocused copy")),
            Heeded::Quiet
        ));
        assert!(matches!(
            viewed.seen_copied(watcher + 1, copy(1, "stale watcher")),
            Heeded::Quiet
        ));
    }

    #[test]
    fn unfocused_phone_card_keeps_its_title_readable_and_button_distinct() {
        let area = Rect::new(0, 0, 60, 12);
        let mut buffer = Buffer::empty(area);
        buffer[(0, 0)].set_symbol("w").set_style(
            Style::new()
                .fg(moonlight::foreign(0x10, 0x10, 0x10))
                .bg(moonlight::foreign(0xff, 0xff, 0xff))
                .add_modifier(Modifier::DIM),
        );
        buffer[(1, 0)].set_symbol("d").set_style(
            Style::new()
                .fg(moonlight::foreign(0xf0, 0xf0, 0xf0))
                .bg(moonlight::foreign(0x20, 0x20, 0x20))
                .add_modifier(Modifier::REVERSED),
        );
        buffer[(2, 0)].set_symbol("m").set_style(
            Style::new()
                .fg(moonlight::foreign(0xff, 0xff, 0xff))
                .bg(moonlight::foreign(0x80, 0x80, 0x80)),
        );
        buffer[(3, 0)].set_symbol("i").set_style(
            Style::new()
                .fg(Color::Indexed(0))
                .bg(Color::Indexed(15))
                .add_modifier(Modifier::DIM),
        );
        draw_phone_overlay(&mut buffer, area, Size::of(30, 15).unwrap(), false);
        let button = phone_take_back_area(area).unwrap();
        moonlight::assert_buffer_contrast(&buffer, "unfocused phone card");
        assert_ne!(
            buffer[(button.x, button.y)].bg,
            buffer[(button.x - 1, button.y)].bg
        );
        for mine in [false, true] {
            let mut buffer = Buffer::empty(area);
            draw_phone_overlay(&mut buffer, area, Size::of(30, 15).unwrap(), mine);
            moonlight::Look::Colourless.recolour(&mut buffer);
            let button_cell = &buffer[(button.x, button.y)];
            assert_eq!(button_cell.modifier.contains(Modifier::REVERSED), mine);
        }
    }

    #[test]
    fn phone_controlled_view_draws_overlay_pauses_typing_and_takes_back_on_click_or_enter() {
        let mut phone_view = view(11, (0, 0, 40, 12), Some(1));
        phone_view.phone_size = Some(show_request::Size {
            columns: 42,
            rows: 20,
        });
        let sibling = view(12, (40, 0, 40, 12), Some(2));
        let mut layout = Layout::new(worktree(1), None);
        let laid_two = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 80,
                rows: 12,
            }),
            views: vec![phone_view, sibling],
            shown: Some(show_response::laid::Shown::Tiled(11)),
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        })
        .unwrap();
        assert_eq!(layout.laid_out(laid_two), LaidOut::Shown);
        assert!(
            layout
                .framed(whole(
                    1,
                    &["hello world"],
                    Some(Cursor {
                        row: 0,
                        column: 1,
                        shape: CursorShape::Block,
                        blinking: false,
                    }),
                ))
                .unwrap()
        );
        assert_eq!(layout.phone_controlled(), Some(terminal(11)));
        assert_eq!(layout.typing(), Typing::Never);
        assert!(layout.focused_key().is_none());

        let area = Rect::new(0, 0, 80, 13);
        let mut buffer = Buffer::empty(area);
        let (cursor, _) = layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        assert_eq!(
            cursor, None,
            "a phone-controlled view hides the desktop cursor"
        );
        let lines_drawn: Vec<String> = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let text = lines_drawn.join("\n");
        assert!(text.contains(PHONE_IN_CONTROL), "{text}");
        assert!(text.contains("Sized to 42×20"), "{text}");
        assert!(text.contains(PHONE_TAKE_BACK), "{text}");

        let inner = screen_rect(Rect::new(0, 0, 40, 12));
        let button = phone_take_back_area(inner).unwrap();
        let mut click_at = |x: u16, y: u16| {
            layout.moused(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: x,
                    row: y + TAB_BAR_ROWS,
                    modifiers: KeyModifiers::empty(),
                },
                Spot {
                    column: x,
                    row: y + TAB_BAR_ROWS,
                },
                80,
            )
        };
        assert_eq!(
            click_at(inner.x, inner.y),
            Moused::Nothing,
            "clicking outside the take-back button does not send mouse events to the terminal"
        );
        assert_eq!(
            click_at(button.x, button.y),
            Moused::TakeBack(terminal(11)),
            "clicking the take-back button takes control back"
        );
        assert_eq!(
            click_at(45, 2),
            Moused::Focus(terminal(12)),
            "clicking a sibling pane focuses it"
        );

        let compact = Rect::new(0, 0, 18, 4);
        let mut compact_buffer = Buffer::empty(compact);
        draw_phone_overlay(
            &mut compact_buffer,
            compact,
            Size::of(30, 15).unwrap(),
            true,
        );
        let compact_text: String = (0..compact.height)
            .map(|y| {
                (0..compact.width)
                    .map(|x| compact_buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(compact_text.contains(PHONE_TAKE_BACK), "{compact_text}");
        assert!(phone_take_back_area(compact).is_some());

        let one_row = Rect::new(0, 0, 40, 1);
        let one_row_button = phone_take_back_area(one_row).unwrap();
        assert_eq!(
            one_row_button,
            Rect::new(0, 0, u16::try_from(PHONE_TAKE_BACK.width()).unwrap(), 1),
            "a single-row compact pane sizes the take-back hit area to the button width"
        );

        let mut hosted = Layout::new(worktree(1), Some(key(1)));
        let mut hosted_view = view(11, (0, 0, 40, 12), Some(1));
        hosted_view.phone_size = Some(show_request::Size {
            columns: 42,
            rows: 20,
        });
        let laid_hosted = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 40,
                rows: 12,
            }),
            views: vec![hosted_view],
            shown: Some(show_response::laid::Shown::Tiled(11)),
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        })
        .unwrap();
        assert_eq!(hosted.laid_out(laid_hosted), LaidOut::Shown);
        assert!(
            hosted.phone_controlled().is_none(),
            "lune's own host terminal is not phone-controlled"
        );
        assert_eq!(
            hosted.moused(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: button.x,
                    row: button.y + TAB_BAR_ROWS,
                    modifiers: KeyModifiers::empty(),
                },
                Spot {
                    column: button.x,
                    row: button.y + TAB_BAR_ROWS,
                },
                40,
            ),
            Moused::Nothing,
            "clicking on lune's own host terminal does not hit an undrawn take-back button"
        );
    }

    #[test]
    fn waking_disarms_a_pending_close_even_if_the_same_view_sleeps_again() {
        use show_response::view::Found as Said;
        let mut layout = Layout::new(worktree(1), None);
        let sleeping = || {
            let mut pane = view(11, (0, 0, 20, 4), None);
            pane.found = Some(Said::Sleeping(show_response::view::Sleeping {
                harness: luned::api::Harness::ClaudeCode.into(),
            }));
            laid(vec![pane], 11, false)
        };
        let d = KeyEvent::new(KeyCode::Char(CLOSE), KeyModifiers::NONE);
        assert_eq!(layout.laid_out(sleeping()), LaidOut::Shown);
        assert_eq!(layout.closes(&d, 1, SingleKeyShortcuts::Enabled), None);
        let live = laid(vec![view(11, (0, 0, 20, 4), Some(1))], 11, false);
        assert_eq!(layout.laid_out(live), LaidOut::Shown);
        assert_eq!(layout.laid_out(sleeping()), LaidOut::Shown);
        assert_eq!(layout.closes(&d, 2, SingleKeyShortcuts::Enabled), None);
        assert_eq!(
            layout.closes(&d, 3, SingleKeyShortcuts::Enabled),
            Some(terminal(11))
        );
    }

    #[test]
    fn sleeping_view_renders_placeholder_and_reports_focused_sleeping() {
        use show_response::view::Found as Said;
        let mut layout = Layout::new(worktree(1), None);
        let mut sleeping_view = view(11, (0, 0, 50, 5), None);
        sleeping_view.found = Some(Said::Sleeping(show_response::view::Sleeping {
            harness: luned::api::Harness::ClaudeCode.into(),
        }));
        let laid = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 50,
                rows: 5,
            }),
            views: vec![sleeping_view],
            shown: Some(show_response::laid::Shown::Tiled(11)),
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        })
        .unwrap();
        assert_eq!(layout.laid_out(laid), LaidOut::Shown);
        assert_eq!(layout.focused(), Some(terminal(11)));
        assert_eq!(layout.focused_key(), None);
        let area = Rect::new(0, 0, 50, 5);
        let mut buf = Buffer::empty(area);
        let _ = layout.draw(Clean::of_empty(&mut buf, area), None, None);
        let rendered: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("sleeping (claude) — Enter to wake · d d to close"),
            "rendered:\n{rendered}"
        );
    }

    #[test]
    fn wanted_only_watches_drawn_terminals_in_tabs_and_fullscreen() {
        use show_response::laid::Shown as Said;
        let mut layout = Layout::new(worktree(1), None);
        let tabs = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 20,
                rows: 4,
            }),
            views: vec![
                view(11, (0, 0, 20, 4), Some(1)),
                view(12, (0, 0, 20, 4), Some(2)),
            ],
            shown: Some(Said::Tiled(12)),
            version: None,
            owns_size: None,
            tabs: tab_each(&[11, 12]),
        })
        .unwrap();
        assert_eq!(layout.laid_out(tabs), LaidOut::Shown);
        assert_eq!(
            layout.wanted(),
            BTreeSet::from([key(2)]),
            "hidden background tabs must not be watched in lune-mux"
        );

        let full = laid(halves(), 11, true);
        assert_eq!(layout.laid_out(full), LaidOut::Shown);
        assert_eq!(
            layout.wanted(),
            BTreeSet::from([key(1)]),
            "panes hidden behind a fullscreen view must not be watched in lune-mux"
        );

        let tiled = laid(halves(), 11, false);
        assert_eq!(layout.laid_out(tiled), LaidOut::Shown);
        assert_eq!(
            layout.wanted(),
            BTreeSet::from([key(1), key(2)]),
            "all visible panes in a tiled layout remain watched"
        );
    }

    #[test]
    fn hardware_cursor_follows_the_visual_cursor_and_its_search_prompt() {
        use crate::cursor::CursorRole;

        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        let rows = ["alpha beta", "gamma beta", "delta beta"];
        assert_eq!(layout.framed(whole(1, &rows, None)), Ok(true));
        assert!(layout.set_visual_active(true));
        let up = layout
            .visual
            .as_mut()
            .expect("visual session opened")
            .cursor
            .motion(Motion::Up, &ScreenRows::new(&layout.screens[&key(1)]));
        assert!(up.is_ok());

        let area = Rect::new(0, 0, 20, 6);
        let mut buffer = Buffer::empty(area);
        let (placed, _) = layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        let placed = placed.expect("the visual cursor is on screen");
        assert_eq!(placed.role, CursorRole::NavigationRow);
        assert_eq!(buffer[placed.position].bg, moonlight::ACCENT);

        let mut query = SingleLine::new();
        assert!(query.push_str("be"));
        layout.visual.as_mut().unwrap().input = VisualInput::Searching(query);
        let mut buffer = Buffer::empty(area);
        let (placed, _) = layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        let placed = placed.expect("the search prompt has a caret");
        assert_eq!(placed.role, CursorRole::TextInput);
        let Position { x, y } = placed.position;
        assert_eq!(row(&buffer, y, x - 3, x + 1), "/be ");
    }

    #[test]
    fn visual_session_preserves_pending_scroll_across_stale_frames_and_cancels_stale_flash() {
        use luned::mux::own::frames::Scrollback;

        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        let initial_rows = ["alpha beta", "gamma beta", "delta beta"];
        let frame_at = |rows: &[&str], scrollback: Scrollback| {
            whole(1, rows, None).with_scrollback(scrollback)
        };
        assert_eq!(
            layout.framed(frame_at(&initial_rows, Scrollback::new(10, 0).unwrap())),
            Ok(true)
        );
        assert!(layout.set_visual_active(true));

        let session = layout.visual.as_mut().expect("visual session opened");
        let outcome = session
            .cursor
            .motion(
                Motion::HalfPageUp,
                &ScreenRows::new(&layout.screens[&key(1)]),
            )
            .unwrap();
        let scroll = session.note_scroll(outcome).expect("half-page up scrolls");
        assert!(scroll.back > 0);
        let target_back = outcome.scrolled_back();
        assert_eq!(
            session.pending_scroll,
            Some(PendingScroll {
                target_back,
                frames_remaining: PendingFrames::MAX,
            })
        );

        assert_eq!(
            layout.framed(frame_at(
                &["alpha beta", "gamma beta", "delta ----"],
                Scrollback::new(10, 0).unwrap()
            )),
            Ok(true)
        );
        let session = layout.visual.as_ref().expect("visual session kept");
        assert_eq!(
            session.cursor.viewport().scrolled_back(),
            target_back,
            "stale pre-scroll frame does not pull visual cursor back to 0"
        );

        assert_eq!(
            layout.framed(frame_at(
                &["older 0001", "older 0002", "older 0003"],
                Scrollback::new(10, target_back).unwrap()
            )),
            Ok(true)
        );
        let session = layout.visual.as_ref().expect("visual session synced");
        assert_eq!(session.pending_scroll, None);
        assert_eq!(session.cursor.viewport().scrolled_back(), target_back);

        let screen = &layout.screens[&key(1)];
        let flash = TextFlash::from_screen(screen, session.cursor.screen_pos());
        layout.visual.as_mut().unwrap().input = VisualInput::Flashing(flash);
        assert!(layout.visual_typing());

        assert_eq!(
            layout.framed(frame_at(
                &["older 0001", "older 0002", "older 0003"],
                Scrollback::new(12, target_back + 2).unwrap()
            )),
            Ok(true)
        );
        assert!(
            layout.visual_typing(),
            "pinned scrolled-back output with identical visible rows keeps TextFlash open"
        );

        assert_eq!(
            layout.framed(frame_at(
                &["changed 01", "older 0002", "older 0003"],
                Scrollback::new(12, target_back + 2).unwrap()
            )),
            Ok(true)
        );
        assert!(
            !layout.visual_typing(),
            "changed visible rows cancel stale TextFlash labels"
        );

        assert_eq!(
            layout.exit_visual_to_bottom(VisualExit::KeepScroll),
            VisualExitOutcome {
                cleared: true,
                scroll_to_bottom: None,
            },
            "exiting without snap clears visual without requesting scroll-to-bottom"
        );
        assert!(layout.visual.is_none());
        assert_eq!(
            layout.exit_visual_to_bottom(VisualExit::SnapToBottom),
            VisualExitOutcome {
                cleared: false,
                scroll_to_bottom: Some(key(1)),
            },
            "snapping to bottom still detects a scrolled-back screen after visual closed"
        );
    }

    #[test]
    fn visual_session_lands_on_bottom_scroll_race_and_expires_unmatched_pending_scroll() {
        use luned::mux::own::frames::Scrollback;

        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        let frame_at = |rows: &[&str], scrollback: Scrollback| {
            whole(1, rows, None).with_scrollback(scrollback)
        };
        assert_eq!(
            layout.framed(frame_at(
                &["line 001", "line 002", "line 003"],
                Scrollback::new(10, 0).unwrap()
            )),
            Ok(true)
        );
        assert!(layout.set_visual_active(true));

        let session = layout.visual.as_mut().expect("visual session opened");
        let outcome = session
            .cursor
            .motion(
                Motion::HalfPageUp,
                &ScreenRows::new(&layout.screens[&key(1)]),
            )
            .unwrap();
        let target_back = outcome.scrolled_back();
        assert!(session.note_scroll(outcome).is_some());

        assert_eq!(
            layout.framed(frame_at(
                &["raced 01", "raced 02", "raced 03"],
                Scrollback::new(15, target_back).unwrap()
            )),
            Ok(true)
        );
        let session = layout.visual.as_ref().expect("visual session kept");
        assert_eq!(
            session.pending_scroll, None,
            "bottom-to-scrolled-back output race landing at target_back clears pending scroll"
        );
        assert_eq!(session.cursor.viewport().scrollback(), 15);
        assert_eq!(session.cursor.viewport().scrolled_back(), target_back);

        let session = layout.visual.as_mut().expect("visual session active");
        let second = session
            .cursor
            .motion(
                Motion::HalfPageUp,
                &ScreenRows::new(&layout.screens[&key(1)]),
            )
            .unwrap();
        assert!(session.note_scroll(second).is_some());

        for frame_index in 0..PENDING_SCROLL_FRAMES_MAX {
            let line = format!("stuck {frame_index:02}");
            assert_eq!(
                layout.framed(frame_at(
                    &[line.as_str(), "raced 02", "raced 03"],
                    Scrollback::new(15, target_back).unwrap()
                )),
                Ok(true)
            );
            let session = layout.visual.as_ref().expect("visual session active");
            if frame_index + 1 < PENDING_SCROLL_FRAMES_MAX {
                assert!(session.pending_scroll.is_some());
            } else {
                assert_eq!(
                    session.pending_scroll, None,
                    "unmatched pending scroll expires after PENDING_SCROLL_FRAMES_MAX frames"
                );
                assert_eq!(session.cursor.viewport().scrolled_back(), target_back);
            }
        }
    }

    #[test]
    fn visual_session_clears_on_await_focus_clears_pointer_and_invalidates_pages_on_in_place_edit()
    {
        use luned::mux::own::frames::Scrollback;

        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        let frame_at = |rows: &[&str], scrollback: Scrollback| {
            whole(1, rows, None).with_scrollback(scrollback)
        };
        assert_eq!(
            layout.framed(frame_at(
                &["alpha 01", "alpha 02", "alpha 03"],
                Scrollback::new(10, 0).unwrap()
            )),
            Ok(true)
        );
        layout.pointer = Pointer::Shown(Selection {
            from: At { row: 0, column: 0 },
            to: At { row: 0, column: 3 },
        });
        assert!(layout.set_visual_active(true));
        assert_eq!(
            layout.pointer,
            Pointer::Free,
            "entering visual clears stale mouse selection"
        );

        let initial_generation = layout.visual.as_ref().unwrap().cache_generation;

        assert_eq!(
            layout.framed(frame_at(
                &["older 01", "older 02", "older 03"],
                Scrollback::new(10, 3).unwrap()
            )),
            Ok(true)
        );
        assert_eq!(
            layout.visual.as_ref().unwrap().cache_generation,
            initial_generation,
            "pure scroll frame keeps cached pages warm"
        );

        assert_eq!(
            layout.framed(frame_at(
                &["edited01", "older 02", "older 03"],
                Scrollback::new(10, 3).unwrap()
            )),
            Ok(true)
        );
        assert_ne!(
            layout.visual.as_ref().unwrap().cache_generation,
            initial_generation,
            "in-place screen mutation invalidates cached pages even when scrollback count is unchanged"
        );

        layout
            .visual
            .as_mut()
            .unwrap()
            .cursor
            .toggle_selection(SelectionKind::Char);
        assert!(layout.visual_selecting());
        let ask = AskNumber::of(2).unwrap();
        layout.await_focus(WaitingFor::Focus(ask), Instant::now());
        assert!(layout.visual.is_none());
        assert!(!layout.visual_selecting());
    }

    #[test]
    fn visual_pages_invalidate_when_scroll_frame_reveals_in_place_mutation() {
        use luned::mux::own::frames::Scrollback;

        use crate::visual::{PageChunk, VisualRow};

        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        let frame_at = |rows: &[&str], scrollback: Scrollback| {
            whole(1, rows, None).with_scrollback(scrollback)
        };
        assert_eq!(
            layout.framed(frame_at(
                &["running1", "running2", "running3"],
                Scrollback::new(10, 0).unwrap()
            )),
            Ok(true)
        );
        assert!(layout.set_visual_active(true));

        let initial_vp = layout.visual.as_ref().unwrap().cursor.viewport();
        let cached_rows: Vec<VisualRow> = lines(&[
            "hist 000", "hist 001", "hist 002", "hist 003", "hist 004", "hist 005", "hist 006",
            "hist 007", "older 01", "older 02", "running1", "running2", "running3",
        ])
        .iter()
        .map(VisualRow::from_line)
        .collect();
        let pages = PagedRows::new(
            initial_vp,
            ReadRowsCount::MAX,
            Box::new(
                move |from: u32, count: ReadRowsCount, _epoch: Option<u64>| {
                    let start = usize::try_from(from).unwrap();
                    let end = start
                        .saturating_add(count.as_usize())
                        .min(cached_rows.len());
                    Ok(PageFetch::Rows(
                        PageChunk::new(
                            initial_vp.size(),
                            initial_vp.scrollback(),
                            1,
                            cached_rows[start..end].to_vec(),
                        )
                        .unwrap(),
                    ))
                },
            ) as MuxFetch,
        );
        assert!(pages.row(0).unwrap().is_some(), "populate page 0 cache");

        assert_eq!(
            layout.framed(frame_at(
                &["older 01", "older 02", "running1"],
                Scrollback::new(10, 2).unwrap()
            )),
            Ok(true)
        );
        assert!(
            pages.matches_snapshot(&ScreenSnapshot::from_screen(&layout.screens[&key(1)])),
            "matching scroll frame keeps cached pages warm"
        );
        let scrolled_generation = layout.visual.as_ref().unwrap().cache_generation;

        assert_eq!(
            layout.framed(frame_at(
                &["done!   ", "running2", "running3"],
                Scrollback::new(10, 0).unwrap()
            )),
            Ok(true)
        );
        assert!(
            !pages.matches_snapshot(&ScreenSnapshot::from_screen(&layout.screens[&key(1)])),
            "scrolling back to mutated rows invalidates diverged cached pages"
        );
        assert_eq!(
            layout.framed(frame_at(
                &["hist 005", "hist 006", "hist 007"],
                Scrollback::new(10, 5).unwrap()
            )),
            Ok(true)
        );
        assert_ne!(
            layout.visual.as_ref().unwrap().cache_generation,
            scrolled_generation,
            "live rows seen in passing invalidate cached pages after scrolling away again"
        );
    }

    #[test]
    fn run_visual_read_stale_snapshot_preserves_pending_scroll_selection_and_skips_doomed_retry() {
        use std::cell::Cell;
        use std::rc::Rc;

        use luned::mux::own::frames::Scrollback;

        use crate::visual::{PageChunk, VisualRow};

        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(
            layout.laid_out(laid_on(1, view(11, (0, 0, 20, 4), Some(1)))),
            LaidOut::Shown
        );
        let frame_at = |rows: &[&str], scrollback: Scrollback| {
            whole(
                1,
                rows,
                Some(Cursor {
                    row: 0,
                    column: 0,
                    shape: CursorShape::Block,
                    blinking: false,
                }),
            )
            .with_scrollback(scrollback)
        };
        assert_eq!(
            layout.framed(frame_at(
                &["line 010", "line 011", "line 012"],
                Scrollback::new(10, 0).unwrap()
            )),
            Ok(true)
        );
        assert!(layout.set_visual_active(true));

        let session = layout.visual.as_mut().unwrap();
        let screen = &layout.screens[&key(1)];
        let snapshot = ScreenSnapshot::from_screen(screen);
        let row_labels: Vec<String> = (0..13u32).map(|row| format!("line {row:03}")).collect();
        let row_refs: Vec<&str> = row_labels.iter().map(String::as_str).collect();
        let all_rows: Vec<VisualRow> = lines(&row_refs).iter().map(VisualRow::from_line).collect();

        session.cursor.toggle_selection(SelectionKind::Line);
        let outcome = session
            .cursor
            .motion(Motion::HalfPageUp, &ScreenRows::new(screen))
            .unwrap();
        assert!(session.note_scroll(outcome).is_some());
        let expected_pending = session.pending_scroll;
        let expected_pos = session.cursor.pos();
        let expected_selection = session.cursor.selection();
        assert!(
            expected_pos.row < Viewport::of_screen(screen).viewport_top(),
            "cursor moved above the still-unscrolled screen"
        );

        let page_size = ReadRowsCount::new(4).unwrap();
        let calls = Rc::new(Cell::new(0usize));
        let epoch_state = Rc::new(Cell::new(1u64));
        let calls_for_fetch = Rc::clone(&calls);
        let epoch_for_fetch = Rc::clone(&epoch_state);
        let rows_for_fetch = all_rows.clone();
        let cursor_vp = session.cursor.viewport();
        let pages = PagedRows::new(
            cursor_vp,
            page_size,
            Box::new(
                move |from: u32, count: ReadRowsCount, expected_epoch: Option<u64>| {
                    calls_for_fetch.set(calls_for_fetch.get() + 1);
                    let live_epoch = epoch_for_fetch.get();
                    if expected_epoch.is_some_and(|want| want != live_epoch) {
                        return Ok(PageFetch::Changed);
                    }
                    let start = usize::try_from(from).unwrap();
                    let end = start
                        .saturating_add(count.as_usize())
                        .min(rows_for_fetch.len());
                    Ok(PageFetch::Rows(
                        PageChunk::new(
                            cursor_vp.size(),
                            cursor_vp.scrollback(),
                            live_epoch,
                            rows_for_fetch[start..end].to_vec(),
                        )
                        .unwrap(),
                    ))
                },
            ) as MuxFetch,
        );
        assert!(pages.row(0).unwrap().is_some());
        epoch_state.set(2);
        calls.set(0);
        let mut pages_slot = Some(pages);

        let copied = run_paged_read(
            &mut pages_slot,
            || unreachable!("warm pages are reused"),
            &mut session.cursor,
            &snapshot,
            StaleRead::Refuse,
            || false,
            |cursor, source| cursor.selected_text(source),
        )
        .unwrap()
        .expect("epoch-bump retry succeeds without truncating selection");
        assert_eq!(copied.as_deref(), Some("line 009\nline 010"));
        assert_eq!(
            session.pending_scroll, expected_pending,
            "epoch-bump retry preserves pending_scroll"
        );
        assert_eq!(
            session.cursor.pos(),
            expected_pos,
            "epoch-bump retry does not snap cursor back to stale pre-scroll screen"
        );
        assert_eq!(session.cursor.selection(), expected_selection);

        let cold_calls = Rc::new(Cell::new(0usize));
        let cold_calls_for_fetch = Rc::clone(&cold_calls);
        let cold_pages = PagedRows::new(
            cursor_vp,
            page_size,
            Box::new(
                move |_from: u32, _count: ReadRowsCount, _expected_epoch: Option<u64>| {
                    cold_calls_for_fetch.set(cold_calls_for_fetch.get() + 1);
                    Ok(PageFetch::Rows(
                        PageChunk::new(cursor_vp.size(), cursor_vp.scrollback() + 1, 3, Vec::new())
                            .unwrap(),
                    ))
                },
            ) as MuxFetch,
        );
        let mut cold_slot = Some(cold_pages);

        let err = run_paged_read(
            &mut cold_slot,
            || unreachable!("provided cold pages are used"),
            &mut session.cursor,
            &snapshot,
            StaleRead::Refuse,
            || false,
            |cursor, source| cursor.selected_text(source),
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(err, "scrollback changed while reading; try again");
        assert_eq!(
            cold_calls.get(),
            1,
            "cold scrollback mismatch does not issue a doomed retry against stale screen"
        );
        assert_eq!(session.pending_scroll, expected_pending);
        assert_eq!(session.cursor.pos(), expected_pos);
        assert_eq!(session.cursor.selection(), expected_selection);
    }

    #[test]
    fn go_prefix_steps_tabs_before_frame_arrives_and_survives_frame_arrival() {
        use show_response::laid::Shown as Said;
        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(24).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();
        viewed.watched_at = Some(Instant::now());

        let tabs_laid = |focused: u64, heard: Echoed| {
            let laid = show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 24, 6), Some(1)),
                    view(12, (0, 0, 24, 6), Some(2)),
                ],
                shown: Some(Said::Tiled(focused)),
                version: None,
                owns_size: None,
                tabs: tab_each(&[11, 12]),
            };
            Heard::Laid {
                laid: Laid::heard(laid).unwrap(),
                heard,
            }
        };

        let press = KeyEvent::new;

        assert!(matches!(
            viewed.heard(tabs_laid(12, Echoed::Through(AskNumber::HELLO))),
            Heeded::Changed
        ));
        assert_eq!(
            viewed.layout.framed(whole(2, &["own-42", "row 2 "], None)),
            Ok(true)
        );
        assert!(viewed.sync_visual(VisualSync::Active));

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('T'), KeyModifiers::SHIFT),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Tab(Order::Previous)
        ));
        assert!(!viewed.visual_pending_go());

        assert!(matches!(
            viewed.heard(tabs_laid(11, Echoed::Unnumbered)),
            Heeded::Changed
        ));
        assert!(
            viewed.layout.screens.is_empty(),
            "switching tabs drops the previous tab's screen before the new tab's frame arrives"
        );
        assert!(!viewed.sync_visual(VisualSync::Active));

        assert!(
            matches!(
                viewed.visual_key(
                    &press(KeyCode::Char('g'), KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled
                ),
                VisualKeyed::Changed
            ),
            "g enters pending-go before the focused tab's first frame arrives"
        );
        assert!(viewed.visual_pending_go());
        let area = Rect::new(0, 0, 24, 7);
        let mut buffer = Buffer::empty(area);
        let _ = viewed.draw(
            Clean::of_empty(&mut buffer, area),
            None,
            None,
            SingleKeyShortcuts::Enabled,
        );
        let rendered: String = (0..area.height)
            .map(|row| {
                (0..area.width)
                    .map(|col| buffer[(col, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains(" g… "),
            "pending g draws on the border even before the first frame arrives:\n{rendered}"
        );

        assert!(
            matches!(
                viewed.visual_key(
                    &press(KeyCode::Char('t'), KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled
                ),
                VisualKeyed::Tab(Order::Next)
            ),
            "g t steps to the next tab before the first frame arrives"
        );
        assert!(!viewed.visual_pending_go());

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(
            !viewed.visual_pending_go(),
            "g g without a loaded screen clears pending g cleanly"
        );

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(viewed.sync_visual(VisualSync::ActiveUnderOverlay));
        assert!(
            !viewed.visual_pending_go(),
            "opening an overlay clears pending g even before a frame arrives"
        );

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(viewed.sync_visual(VisualSync::Inactive(VisualExit::KeepScroll)));
        assert!(
            !viewed.visual_pending_go(),
            "leaving Normal clears pending g even before a frame arrives"
        );

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert_eq!(
            viewed.layout.framed(whole(1, &["tab-01", "row 2 "], None)),
            Ok(true)
        );
        assert!(viewed.sync_visual(VisualSync::Active));
        assert!(
            viewed.visual_pending_go(),
            "receiving the terminal's first frame preserves pending g"
        );
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('t'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Tab(Order::Next)
        ));
        assert!(!viewed.visual_pending_go());

        let now = Instant::now();
        let ask = AskNumber::of(2).unwrap();
        viewed.layout.await_focus(WaitingFor::Focus(ask), now);
        assert!(
            matches!(
                viewed.visual_key(
                    &press(KeyCode::Char('g'), KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled
                ),
                VisualKeyed::Changed
            ),
            "g enters pending-go while awaiting a terminal focus reply"
        );
        assert!(viewed.visual_pending_go());
        assert!(matches!(
            viewed.heard(tabs_laid(12, Echoed::Through(ask))),
            Heeded::Changed
        ));
        assert!(
            viewed.visual_pending_go(),
            "awaited terminal Laid preserves an in-flight g prefix"
        );
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('T'), KeyModifiers::SHIFT),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Tab(Order::Previous)
        ));
        assert!(!viewed.visual_pending_go());

        assert_eq!(
            viewed
                .layout
                .framed(whole(2, &["row 1 ", "row 2 ", "row 3 ", "row 4 "], None)),
            Ok(true)
        );
        assert!(viewed.sync_visual(VisualSync::Active));

        for ch in [
            'g', 'h', 'j', 'k', 'l', 'w', 'b', 'G', 'n', 'N', '/', 'v', 'V', 'y', 'S',
        ] {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            assert!(
                matches!(
                    viewed.visual_key(
                        &press(KeyCode::Char(ch), mods),
                        SingleKeyShortcuts::Disabled
                    ),
                    VisualKeyed::Ignored
                ),
                "bare/shifted {ch} ignored in Disabled mode"
            );
            assert!(
                matches!(
                    viewed.visual_key(&press(KeyCode::Char(ch), mods), SingleKeyShortcuts::Alt),
                    VisualKeyed::Ignored
                ),
                "bare/shifted {ch} ignored in Alt mode"
            );
            assert!(!viewed.visual_pending_go());
        }
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::ALT),
                SingleKeyShortcuts::Disabled
            ),
            VisualKeyed::Ignored
        ));
        assert!(!viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('t'), KeyModifiers::NONE),
                SingleKeyShortcuts::Alt
            ),
            VisualKeyed::Tab(Order::Next)
        ));
        assert!(!viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('T'), KeyModifiers::SHIFT),
                SingleKeyShortcuts::Alt
            ),
            VisualKeyed::Tab(Order::Previous)
        ));
        assert!(!viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Down, KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled
            ),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('d'), KeyModifiers::CONTROL),
                SingleKeyShortcuts::Disabled
            ),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('/'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_typing());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('q'), KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled
            ),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Esc, KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled
            ),
            VisualKeyed::Changed
        ));
        assert!(!viewed.visual_typing());

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('i'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(!viewed.visual_pending_go());

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('g'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.visual_pending_go());
        let welcome_laid = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![show_response::View {
                    id: 13,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 24,
                        rows: 6,
                    }),
                    found: Some(show_response::view::Found::Welcome(())),
                    phone_size: None,
                }],
                shown: Some(Said::Tiled(13)),
                version: None,
                owns_size: None,
                tabs: tab_each(&[13]),
            })
            .unwrap(),
            heard: Echoed::Unnumbered,
        };
        assert!(matches!(viewed.heard(welcome_laid), Heeded::Changed));
        assert!(
            !viewed.visual_pending_go(),
            "switching to a non-terminal view clears pending g"
        );
    }

    #[test]
    fn zoom_badge_draws_only_when_layout_shows_full_and_can_zoom_requires_multiple_panes() {
        use show_response::laid::Shown as Said;
        let views = vec![
            view(11, (0, 0, 12, 6), Some(1)),
            view(12, (12, 0, 12, 6), Some(2)),
        ];
        let mut layout = Layout::new(worktree(1), None);
        let tiled = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 24,
                rows: 6,
            }),
            views: views.clone(),
            shown: Some(Said::Tiled(11)),
            version: None,
            owns_size: None,
            tabs: vec![luned::api::LaidTab {
                views: vec![11, 12],
                focus: 11,
                full: false,
            }],
        };
        assert_eq!(layout.laid_out(Laid::heard(tiled).unwrap()), LaidOut::Shown);
        let area = Rect::new(0, 0, 24, 7);
        let mut tiled_buf = Buffer::empty(area);
        let _ = layout.draw(Clean::of_empty(&mut tiled_buf, area), None, None);
        let tiled_top = row(&tiled_buf, 1, 0, 24);
        assert!(
            !tiled_top.contains("ZOOM"),
            "tiled layout draws no zoom badge: {tiled_top}"
        );

        let full = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 24,
                rows: 6,
            }),
            views,
            shown: Some(Said::Full(11)),
            version: None,
            owns_size: None,
            tabs: vec![luned::api::LaidTab {
                views: vec![11, 12],
                focus: 11,
                full: true,
            }],
        };
        assert_eq!(layout.laid_out(Laid::heard(full).unwrap()), LaidOut::Shown);
        let mut full_buf = Buffer::empty(area);
        let _ = layout.draw(Clean::of_empty(&mut full_buf, area), None, None);
        let full_top = row(&full_buf, 1, 0, 24);
        assert!(
            full_top.contains(" ZOOM "),
            "full layout draws a visible zoom badge on the top border: {full_top}"
        );

        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(24).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();
        viewed.watched_at = Some(Instant::now());
        let single = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![view(11, (0, 0, 24, 6), Some(1))],
                shown: Some(Said::Tiled(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11],
                    focus: 11,
                    full: false,
                }],
            })
            .unwrap(),
            heard: Echoed::Through(AskNumber::HELLO),
        };
        assert!(matches!(viewed.heard(single), Heeded::Changed));
        assert!(!viewed.can_zoom(), "single-pane tab cannot be zoomed");

        let split = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 12, 6), Some(1)),
                    view(12, (12, 0, 12, 6), Some(2)),
                ],
                shown: Some(Said::Tiled(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 11,
                    full: false,
                }],
            })
            .unwrap(),
            heard: Echoed::Unnumbered,
        };
        assert!(matches!(viewed.heard(split), Heeded::Changed));
        assert!(viewed.can_zoom(), "multi-pane tab can be zoomed");
    }

    #[test]
    fn a_stretch_moves_the_far_border_and_the_near_one_on_the_last_pane() {
        let mut layout = Layout::new(worktree(1), None);
        assert_eq!(layout.stretched_side(Towards::Right), None);
        let three = |focused| {
            Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 20,
                    rows: 8,
                }),
                views: vec![
                    view(11, (0, 0, 10, 8), Some(1)),
                    view(12, (10, 0, 10, 4), Some(2)),
                    view(13, (10, 4, 10, 4), Some(3)),
                ],
                shown: Some(show_response::laid::Shown::Tiled(focused)),
                version: None,
                owns_size: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        for (focused, across, down) in [
            (11, Direction::Right, Direction::Up),
            (12, Direction::Left, Direction::Down),
            (13, Direction::Left, Direction::Up),
        ] {
            layout.laid_out(three(focused));
            assert_eq!(
                (
                    layout.stretched_side(Towards::Right),
                    layout.stretched_side(Towards::Down)
                ),
                (Some(across), Some(down)),
                "view {focused}"
            );
        }
    }

    #[test]
    fn a_zoomed_pane_s_tabs_leave_its_badge_room() {
        use show_response::laid::Shown as Said;
        let mut layout = split_layout();
        let long = ["a very long title", "another long one"];
        layout.titles = [
            (terminal(11), long[0].to_owned()),
            (terminal(13), long[1].to_owned()),
        ]
        .into();
        let mut views = halves();
        views.push(view(13, (0, 0, 20, 4), Some(3)));
        let full = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 20,
                rows: 4,
            }),
            views,
            shown: Some(Said::Full(11)),
            version: None,
            owns_size: None,
            tabs: vec![
                luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 11,
                    full: true,
                },
                luned::api::LaidTab {
                    views: vec![13],
                    focus: 13,
                    full: false,
                },
            ],
        });
        layout.laid_out(full.unwrap());
        let area = Rect::new(0, 0, 20, 5);
        let mut buffer = Buffer::empty(area);
        layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        let border = row(&buffer, 1, 0, 20);
        assert!(border.ends_with("─ ZOOM ╮"), "{border:?}");
        for (columns, rows) in [(20, 1), (20, 2), (9, 5), (1, 5)] {
            let area = Rect::new(0, 0, columns, rows);
            let mut small = Buffer::empty(area);
            layout.draw(Clean::of_empty(&mut small, area), None, None);
        }
        let spans = layout.view_tabs(terminal(11), Rect::new(0, 0, 20, 4));
        assert_eq!(spans.len(), 2, "both tabs stay on the border");
        let last = &spans[1];
        assert!(
            last.column + last.columns < 20 - 2 - ZOOM_BADGE_COLUMNS,
            "no tab lies under the badge: {spans:?}"
        );
        let narrow = layout.view_tabs(terminal(11), Rect::new(0, 0, 9, 4));
        assert!(
            !narrow.is_empty(),
            "a border too narrow for both keeps its tabs"
        );
    }

    #[test]
    fn zoom_badge_adapts_to_pane_width_and_unzooms_on_left_click() {
        use show_response::laid::Shown as Said;
        let zoomed_at = |columns: u16| {
            let mut layout = split_layout();
            let cols = u32::from(columns);
            let half = cols / 2;
            let full = Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: cols,
                    rows: 4,
                }),
                views: vec![
                    view(11, (0, 0, half, 4), Some(1)),
                    view(12, (half, 0, cols - half, 4), Some(2)),
                ],
                shown: Some(Said::Full(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 11,
                    full: true,
                }],
            })
            .unwrap();
            layout.laid_out(full);
            layout
        };

        let mut wide = zoomed_at(28);
        let wide_area = Rect::new(0, 0, 28, 5);
        let mut wide_buf = Buffer::empty(wide_area);
        wide.draw(Clean::of_empty(&mut wide_buf, wide_area), None, None);
        let wide_border = row(&wide_buf, 1, 0, 28);
        assert!(
            wide_border.ends_with("─ ZOOM (Ctrl+w z) ╮"),
            "{wide_border:?}"
        );
        let left = mouse(MouseEventKind::Down(MouseButton::Left));
        let right = mouse(MouseEventKind::Down(MouseButton::Right));
        assert_eq!(wide.moused(left, spot(1, 10), 28), Moused::Unzoom);
        assert_eq!(wide.moused(left, spot(1, 26), 28), Moused::Unzoom);
        assert_eq!(wide.moused(right, spot(1, 15), 28), Moused::Nothing);
        assert_eq!(wide.moused(left, spot(1, 2), 28), Moused::Nothing);

        let mut medium = zoomed_at(16);
        let med_area = Rect::new(0, 0, 16, 5);
        let mut med_buf = Buffer::empty(med_area);
        medium.draw(Clean::of_empty(&mut med_buf, med_area), None, None);
        let med_border = row(&med_buf, 1, 0, 16);
        assert!(med_border.ends_with("─ ZOOM ╮"), "{med_border:?}");
        assert_eq!(medium.moused(left, spot(1, 10), 16), Moused::Unzoom);
        assert_eq!(medium.moused(left, spot(1, 8), 16), Moused::Nothing);

        let mut narrow = zoomed_at(9);
        let narrow_area = Rect::new(0, 0, 9, 5);
        let mut narrow_buf = Buffer::empty(narrow_area);
        narrow.draw(Clean::of_empty(&mut narrow_buf, narrow_area), None, None);
        let narrow_border = row(&narrow_buf, 1, 0, 9);
        assert!(!narrow_border.contains("ZOOM"), "{narrow_border:?}");
        assert_eq!(narrow.moused(left, spot(1, 4), 9), Moused::Nothing);

        let clipped_area = Rect::new(0, 0, 16, 5);
        let mut clipped_buf = Buffer::empty(clipped_area);
        wide.draw(Clean::of_empty(&mut clipped_buf, clipped_area), None, None);
        let clipped_border = row(&clipped_buf, 1, 0, 16);
        assert!(clipped_border.ends_with("─ ZOOM "), "{clipped_border:?}");
        assert_eq!(wide.moused(left, spot(1, 10), 16), Moused::Unzoom);
        assert_eq!(wide.moused(left, spot(1, 15), 16), Moused::Unzoom);
        assert_eq!(wide.moused(left, spot(1, 9), 16), Moused::Nothing);
        assert_eq!(wide.moused(left, spot(1, 4), 9), Moused::Nothing);
    }

    #[test]
    fn layout_actions_return_feedback_notices_when_inapplicable() {
        use show_response::laid::Shown as Said;
        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, _heard) = crate::host::events();
        let size = layout_size(NonZeroU16::new(24).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();
        viewed.watched_at = Some(Instant::now());
        let single = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![view(11, (0, 0, 24, 6), Some(1))],
                shown: Some(Said::Tiled(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11],
                    focus: 11,
                    full: false,
                }],
            })
            .unwrap(),
            heard: Echoed::Through(AskNumber::HELLO),
        };
        assert!(matches!(viewed.heard(single), Heeded::Changed));
        assert!(!viewed.zoomed());
        assert!(!viewed.can_zoom());
        assert_eq!(viewed.pane_layout(), menu::PaneLayout::Single);
        assert!(viewed.zoom_pane().is_some());
        assert!(viewed.resize_pane(Direction::Right, Growth::Grow).is_some());
        assert!(viewed.stretch_pane(Towards::Right, Growth::Grow).is_some());
        assert!(viewed.swap_pane(Direction::Right).is_some());

        let split = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 12, 6), Some(1)),
                    view(12, (12, 0, 12, 6), Some(2)),
                ],
                shown: Some(Said::Tiled(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 11,
                    full: false,
                }],
            })
            .unwrap(),
            heard: Echoed::Unnumbered,
        };
        assert!(matches!(viewed.heard(split), Heeded::Changed));
        assert!(!viewed.zoomed());
        assert!(viewed.can_zoom());
        assert!(viewed.resize_pane(Direction::Left, Growth::Grow).is_some());
        assert!(viewed.swap_pane(Direction::Left).is_some());
        assert_eq!(
            viewed.stretch_pane(Towards::Down, Growth::Grow),
            Some("no pane above or below to resize")
        );
        assert_eq!(viewed.pane_layout(), menu::PaneLayout::Split);
        assert_eq!(viewed.resize_pane(Direction::Right, Growth::Grow), None);
        assert_eq!(viewed.stretch_pane(Towards::Right, Growth::Grow), None);
        assert_eq!(viewed.swap_pane(Direction::Right), None);
        assert_eq!(viewed.zoom_pane(), None);

        let zoomed = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 12, 6), Some(1)),
                    view(12, (12, 0, 12, 6), Some(2)),
                ],
                shown: Some(Said::Full(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 11,
                    full: true,
                }],
            })
            .unwrap(),
            heard: Echoed::Unnumbered,
        };
        assert!(matches!(viewed.heard(zoomed), Heeded::Changed));
        assert!(viewed.zoomed());
        assert_eq!(viewed.pane_layout(), menu::PaneLayout::Zoomed);
        assert!(viewed.resize_pane(Direction::Right, Growth::Grow).is_some());
        assert!(viewed.stretch_pane(Towards::Right, Growth::Grow).is_some());
        assert!(viewed.swap_pane(Direction::Right).is_some());
        assert_eq!(viewed.zoom_pane(), None);

        let stacked = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 24, 3), Some(1)),
                    view(12, (0, 3, 24, 3), Some(2)),
                ],
                shown: Some(Said::Tiled(11)),
                version: None,
                owns_size: None,
                tabs: vec![luned::api::LaidTab {
                    views: vec![11, 12],
                    focus: 11,
                    full: false,
                }],
            })
            .unwrap(),
            heard: Echoed::Unnumbered,
        };
        assert!(matches!(viewed.heard(stacked), Heeded::Changed));
        assert_eq!(
            viewed.stretch_pane(Towards::Right, Growth::Grow),
            Some("no pane to the left or right to resize")
        );
        assert_eq!(viewed.stretch_pane(Towards::Down, Growth::Grow), None);
    }

    type RowGenerator = Arc<dyn Fn(u32) -> String + Send + Sync>;

    pub(crate) struct DelayedMockMux {
        pub(crate) socket: PathBuf,
        pub(crate) read_calls: Arc<std::sync::atomic::AtomicUsize>,
        pub(crate) inflight_entered: Arc<tokio::sync::Notify>,
        pub(crate) gate: Option<Arc<tokio::sync::Semaphore>>,
        show_connected: Arc<(std::sync::atomic::AtomicBool, tokio::sync::Notify)>,
        frame_tx: tokio::sync::broadcast::Sender<api::ToViewer>,
        _dir: tempfile::TempDir,
        _task: luned::tasks::AbortOnDrop<()>,
        focus_heard: std::sync::Mutex<std::sync::mpsc::Receiver<(u32, bool)>>,
    }

    struct DelayedMuxService {
        delay: Option<lune_waits::Gap>,
        columns: u16,
        viewport_rows: u16,
        scrollback: u32,
        epoch: u64,
        row_text: RowGenerator,
        read_calls: Arc<std::sync::atomic::AtomicUsize>,
        inflight_entered: Arc<tokio::sync::Notify>,
        gate: Option<Arc<tokio::sync::Semaphore>>,
        show_connected: Arc<(std::sync::atomic::AtomicBool, tokio::sync::Notify)>,
        frame_tx: tokio::sync::broadcast::Sender<api::ToViewer>,
        focus_tx: std::sync::mpsc::Sender<(u32, bool)>,
    }

    fn mock_api_line(text: &str, columns: u16) -> api::Line {
        let mut glyphs = Vec::with_capacity(usize::from(columns));
        let mut col = 0u16;
        for ch in text.chars() {
            if col >= columns {
                break;
            }
            let shows = if ch == ' ' {
                api::glyph::Shows::Blank(api::Blank {})
            } else {
                api::glyph::Shows::Narrow(api::Narrow {
                    grapheme: ch.to_string(),
                })
            };
            glyphs.push(api::Glyph {
                shows: Some(shows),
                style: None,
            });
            col += 1;
        }
        while col < columns {
            glyphs.push(api::Glyph {
                shows: Some(api::glyph::Shows::Blank(api::Blank {})),
                style: None,
            });
            col += 1;
        }
        api::Line {
            glyphs,
            ending: api::Ending::Here.into(),
        }
    }

    #[tonic::async_trait]
    impl lune_mux::api::mux_server::Mux for DelayedMuxService {
        async fn dump(
            &self,
            _: tonic::Request<api::DumpRequest>,
        ) -> Result<tonic::Response<api::DumpResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn look(
            &self,
            _: tonic::Request<api::LookRequest>,
        ) -> Result<tonic::Response<api::Looked>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn read_rows(
            &self,
            request: tonic::Request<api::ReadRowsRequest>,
        ) -> Result<tonic::Response<api::ReadRowsResponse>, tonic::Status> {
            let req = request.into_inner();
            self.read_calls.fetch_add(1, Ordering::SeqCst);
            self.inflight_entered.notify_one();
            if let Some(gate) = &self.gate {
                gate.acquire()
                    .await
                    .expect("the mock's gate is never closed")
                    .forget();
            }
            if let Some(gap) = self.delay {
                lune_waits::apart_since(gap, lune_waits::Began::now()).await;
            }
            if req.expected_epoch.is_some_and(|want| want != self.epoch) {
                return Err(tonic::Status::aborted("epoch changed"));
            }
            let from = req.from.unwrap_or(0);
            let total_rows = self.scrollback + u32::from(self.viewport_rows);
            let end = from.saturating_add(req.count).min(total_rows);
            let mut api_lines = Vec::with_capacity(usize::try_from(end - from).unwrap());
            for row in from..end {
                let text = (self.row_text)(row);
                api_lines.push(mock_api_line(&text, self.columns));
            }
            Ok(tonic::Response::new(api::ReadRowsResponse {
                size: Some(api::Size {
                    columns: u32::from(self.columns),
                    rows: u32::from(self.viewport_rows),
                }),
                scrollback: self.scrollback,
                from,
                lines: api_lines,
                epoch: self.epoch,
            }))
        }

        async fn press(
            &self,
            _: tonic::Request<api::PressRequest>,
        ) -> Result<tonic::Response<api::PressResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn list(
            &self,
            _: tonic::Request<api::ListRequest>,
        ) -> Result<tonic::Response<api::Listing>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        type WatchStream = std::pin::Pin<
            Box<dyn tokio_stream::Stream<Item = Result<api::Watched, tonic::Status>> + Send>,
        >;

        async fn watch(
            &self,
            _: tonic::Request<api::WatchRequest>,
        ) -> Result<tonic::Response<Self::WatchStream>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn new_terminal(
            &self,
            _: tonic::Request<api::NewTerminalRequest>,
        ) -> Result<tonic::Response<api::NewTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn close_terminal(
            &self,
            _: tonic::Request<api::CloseTerminalRequest>,
        ) -> Result<tonic::Response<api::CloseTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn size_terminal(
            &self,
            _: tonic::Request<api::SizeTerminalRequest>,
        ) -> Result<tonic::Response<api::SizeTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        async fn tag_terminal(
            &self,
            _: tonic::Request<api::TagTerminalRequest>,
        ) -> Result<tonic::Response<api::TagTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("mock"))
        }

        type ShowStream = std::pin::Pin<
            Box<dyn tokio_stream::Stream<Item = Result<api::ToViewer, tonic::Status>> + Send>,
        >;

        async fn show(
            &self,
            request: tonic::Request<tonic::Streaming<api::FromViewer>>,
        ) -> Result<tonic::Response<Self::ShowStream>, tonic::Status> {
            let mut heard = request.into_inner();
            let mut rx = self.frame_tx.subscribe();
            let focus_tx = self.focus_tx.clone();
            self.show_connected.0.store(true, Ordering::Release);
            self.show_connected.1.notify_waiters();
            let (tx, out) = tokio::sync::mpsc::channel(16);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        item = rx.recv() => match item {
                            Ok(item) => {
                                if tx.send(Ok(item)).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        },
                        incoming = heard.message() => match incoming {
                            Ok(Some(api::FromViewer {
                                event:
                                    Some(api::from_viewer::Event::Typed(api::Typed {
                                        terminal: Some(terminal),
                                        event: Some(typed::Event::Focus(focus)),
                                        ..
                                    })),
                            })) => {
                                let _ = focus_tx.send((terminal.id, focus.focused));
                            }
                            Ok(Some(_)) => {}
                            Ok(None) | Err(_) => break,
                        },
                    }
                }
            });
            Ok(tonic::Response::new(Box::pin(
                tokio_stream::wrappers::ReceiverStream::new(out),
            )))
        }

        async fn info(
            &self,
            _: tonic::Request<api::InfoRequest>,
        ) -> Result<tonic::Response<api::InfoResponse>, tonic::Status> {
            Ok(tonic::Response::new(api::InfoResponse {
                version: lune_protocol::release::VERSION.to_owned(),
                built: None,
                protocol: Some(lune_protocol::PROTOCOL),
                protocol_min: Some(lune_protocol::PROTOCOL_MIN),
            }))
        }
    }

    impl DelayedMockMux {
        pub(crate) fn start(
            delay: Option<lune_waits::Gap>,
            columns: u16,
            viewport_rows: u16,
            scrollback: u32,
            gated: bool,
            row_text: RowGenerator,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("mux.sock");
            let read_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let inflight_entered = Arc::new(tokio::sync::Notify::new());
            let gate = gated.then(|| Arc::new(tokio::sync::Semaphore::new(0)));
            let show_connected = Arc::new((
                std::sync::atomic::AtomicBool::new(false),
                tokio::sync::Notify::new(),
            ));
            let (frame_tx, _) = tokio::sync::broadcast::channel(16);
            let (focus_tx, focus_heard) = std::sync::mpsc::channel();
            let service = DelayedMuxService {
                delay,
                columns,
                viewport_rows,
                scrollback,
                epoch: 1,
                row_text,
                read_calls: Arc::clone(&read_calls),
                inflight_entered: Arc::clone(&inflight_entered),
                gate: gate.clone(),
                show_connected: Arc::clone(&show_connected),
                frame_tx: frame_tx.clone(),
                focus_tx,
            };
            let handle = luned::tasks::shared();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
            let socket_for_server = socket.clone();
            let task = handle.spawn(async move {
                let listener = tokio::net::UnixListener::bind(&socket_for_server).unwrap();
                let incoming = tokio_stream::wrappers::UnixListenerStream::new(listener);
                let _ = ready_tx.send(());
                let _ = tonic::transport::Server::builder()
                    .add_service(lune_mux::api::mux_server::MuxServer::new(service))
                    .serve_with_incoming(incoming)
                    .await;
            });
            let () = lune_waits::heard("mock mux listener bound", &ready_rx);
            Self {
                socket,
                read_calls,
                inflight_entered,
                gate,
                show_connected,
                frame_tx,
                focus_heard: std::sync::Mutex::new(focus_heard),
                _dir: dir,
                _task: luned::tasks::AbortOnDrop::new(task),
            }
        }

        pub(crate) fn let_through(&self, reads: usize) {
            self.gate
                .as_ref()
                .expect("a gated mock mux")
                .add_permits(reads);
        }

        pub(crate) fn wait_show_connected(&self) {
            if self.show_connected.0.load(Ordering::Acquire) {
                return;
            }
            let connected = Arc::clone(&self.show_connected);
            luned::tasks::shared().block_on(async move {
                let notified = connected.1.notified();
                if connected.0.load(Ordering::Acquire) {
                    return;
                }
                lune_waits::awaited("viewer show stream connected to mock mux", notified).await;
            });
        }

        pub(crate) fn push_frame(
            &self,
            terminal: TerminalKey,
            columns: u16,
            rows: &[&str],
            scrollback: u32,
        ) {
            let api_lines = rows.iter().map(|row| mock_api_line(row, columns)).collect();
            let frame = api::Frame {
                terminal: Some(terminal.said()),
                size: Some(api::Size {
                    columns: u32::from(columns),
                    rows: u32::try_from(rows.len()).unwrap(),
                }),
                rows: Some(api::frame::Rows::Whole(api::Whole { lines: api_lines })),
                cursor: None,
                clusters: false,
                mouse_tracking: false,
                scrolled_back: 0,
                scrollback,
            };
            let _ = self.frame_tx.send(api::ToViewer {
                event: Some(api::to_viewer::Event::Frame(frame)),
            });
        }
    }

    fn wait_visual_read_event(inbox: &crate::host::Heard, what: &str) -> VisualReadDone {
        inbox.wait_first(lune_waits::Patience::begun(), what, |event| match event {
            Event::VisualRead { read, .. } => Some(read),
            _ => None,
        })
    }

    fn two_tabs_laid(shown: u64) -> Heard {
        Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 24, 6), Some(1)),
                    view(12, (0, 0, 24, 6), Some(2)),
                ],
                shown: Some(show_response::laid::Shown::Tiled(shown)),
                version: None,
                owns_size: None,
                tabs: tab_each(&[11, 12]),
            })
            .unwrap(),
            heard: Echoed::Through(AskNumber::HELLO),
        }
    }

    fn viewed_with_scrollback_terminal(
        socket: PathBuf,
        screen_rows: &[&str],
        scrollback: luned::mux::own::frames::Scrollback,
    ) -> (Viewed, crate::host::Heard, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, inbox) = crate::host::events();
        let size = layout_size(NonZeroU16::new(24).unwrap(), NonZeroU16::new(6).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();
        viewed.watched_at = Some(Instant::now());
        let laid = two_tabs_laid(11);
        assert!(matches!(viewed.heard(laid), Heeded::Changed));
        let screen_lines: Vec<Line> = screen_rows
            .iter()
            .map(|row| {
                let glyphs: Vec<Glyph> = row
                    .chars()
                    .map(|ch| {
                        if ch == ' ' {
                            Glyph {
                                shows: Shows::Blank,
                                style: frames::Style::PLAIN,
                            }
                        } else {
                            narrow(&ch.to_string())
                        }
                    })
                    .collect();
                Line::new(
                    glyphs,
                    Ending::Here,
                    side(u16::try_from(row.len()).unwrap()),
                )
                .unwrap()
            })
            .collect();
        let columns = side(u16::try_from(screen_rows[0].len()).unwrap());
        let size = frames::Size {
            columns,
            rows: side(u16::try_from(screen_lines.len()).unwrap()),
        };
        let frame = Frame::new(
            key(1),
            size,
            Rows::Whole(screen_lines),
            Some(Cursor {
                row: 0,
                column: 0,
                shape: CursorShape::Block,
                blinking: false,
            }),
            false,
        )
        .unwrap()
        .with_scrollback(scrollback);
        assert_eq!(viewed.layout.framed(frame), Ok(true));
        let _ = viewed.set_test_mux_socket(socket);
        assert!(viewed.sync_visual(VisualSync::Active));
        (viewed, inbox, dir)
    }

    #[test]
    fn focus_follows_the_shown_tab_and_is_told_again_after_a_reconnect() {
        use luned::mux::own::frames::Scrollback;

        let mock = DelayedMockMux::start(None, 16, 1, 0, false, Arc::new(|_| String::new()));
        let (mut viewed, _inbox, _dir) = viewed_with_scrollback_terminal(
            mock.socket.clone(),
            &["row 00000       "],
            Scrollback::new(0, 0).unwrap(),
        );
        let told = || lune_waits::heard("focus told to the mux", &mock.focus_heard.lock().unwrap());

        viewed.focus(true);
        assert_eq!(told(), (1, true));
        viewed.focus(true);
        let _ = viewed.heard(two_tabs_laid(12));
        assert_eq!(told(), (2, true));
        let _ = viewed.heard(two_tabs_laid(11));
        assert_eq!(told(), (1, true));

        viewed.unwatch();
        let _ = viewed.set_test_mux_socket(mock.socket.clone());
        let _ = viewed.heard(two_tabs_laid(11));
        assert_eq!(told(), (1, true));

        viewed.focus(false);
        assert_eq!(told(), (1, false));
    }

    #[test]
    fn visual_key_dispatches_cold_offscreen_motion_search_step_and_yank_without_blocking() {
        use luned::mux::own::frames::Scrollback;

        let scrollback = 600u32;
        let viewport_rows = 3u16;
        let columns = 16u16;
        let mock = DelayedMockMux::start(
            None,
            columns,
            viewport_rows,
            scrollback,
            true,
            Arc::new(move |row| match row {
                10 => "needle first    ".to_owned(),
                25 => "needle second   ".to_owned(),
                599 => "prevword end    ".to_owned(),
                _ => format!("row {row:05}       "),
            }),
        );
        let screen_rows = ["row 00600       ", "row 00601       ", "row 00602       "];
        let (mut viewed, inbox, _dir) = viewed_with_scrollback_terminal(
            mock.socket.clone(),
            &screen_rows,
            Scrollback::new(scrollback, 0).unwrap(),
        );
        let press = |code, modifiers| KeyEvent::new(code, modifiers);

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('u'), KeyModifiers::CONTROL),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.has_pending_visual_read());
        mock.let_through(1);
        let done = wait_visual_read_event(&inbox, "motion read finishes on background worker");
        assert!(matches!(
            viewed.visual_read_done(done),
            VisualKeyed::Changed
        ));
        assert!(!viewed.has_pending_visual_read());
        assert_eq!(viewed.visual_cursor_pos().unwrap().row, 599);

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('/'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        for ch in "needle".chars() {
            assert!(matches!(
                viewed.visual_key(
                    &press(KeyCode::Char(ch), KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled,
                ),
                VisualKeyed::Changed
            ));
        }
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Enter, KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.has_pending_visual_read());
        mock.let_through(1);
        let done = wait_visual_read_event(&inbox, "search_forward finishes on background worker");
        assert!(matches!(
            viewed.visual_read_done(done),
            VisualKeyed::Changed
        ));
        assert_eq!(viewed.visual_cursor_pos().unwrap().row, 10);

        let calls_before_step = mock.read_calls.load(Ordering::SeqCst);
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('n'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.has_pending_visual_read());
        let done = wait_visual_read_event(&inbox, "search_step finishes on background worker");
        assert!(matches!(
            viewed.visual_read_done(done),
            VisualKeyed::Changed
        ));
        assert_eq!(viewed.visual_cursor_pos().unwrap().row, 25);
        assert_eq!(
            mock.read_calls.load(Ordering::SeqCst),
            calls_before_step,
            "warm PageCache on worker serves repeated search step without extra RPCs"
        );

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('V'), KeyModifiers::SHIFT),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('y'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        assert!(viewed.has_pending_visual_read());
        let done = wait_visual_read_event(&inbox, "yank finishes on background worker");
        match viewed.visual_read_done(done) {
            VisualKeyed::Copied(excerpt) => assert_eq!(excerpt.to_string(), "needle second"),
            other => panic!(
                "expected Copied excerpt, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        assert!(!viewed.visual_selecting());
    }

    #[test]
    fn visual_read_stale_results_dropped_after_pane_switch_resize_visual_exit_and_supersede() {
        use luned::mux::own::frames::Scrollback;
        use show_response::laid::Shown as Said;

        let scrollback = 600u32;
        let mock = DelayedMockMux::start(
            Some(const { lune_waits::Gap::of(Duration::from_millis(20)) }),
            16,
            3,
            scrollback,
            false,
            Arc::new(|row| match row {
                10 => "needle target   ".to_owned(),
                _ => format!("row {row:05}       "),
            }),
        );
        let screen_rows = ["row 00600       ", "row 00601       ", "row 00602       "];
        let (mut viewed, inbox, _dir) = viewed_with_scrollback_terminal(
            mock.socket.clone(),
            &screen_rows,
            Scrollback::new(scrollback, 0).unwrap(),
        );
        let press = |code, modifiers| KeyEvent::new(code, modifiers);

        let start_search = |viewed: &mut Viewed| {
            let _ = viewed.visual_key(
                &press(KeyCode::Char('/'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            );
            for ch in "needle".chars() {
                let _ = viewed.visual_key(
                    &press(KeyCode::Char(ch), KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled,
                );
            }
            assert!(matches!(
                viewed.visual_key(
                    &press(KeyCode::Enter, KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled,
                ),
                VisualKeyed::Changed
            ));
        };

        start_search(&mut viewed);
        let stale_done = wait_visual_read_event(&inbox, "superseded search read finishes");
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('j'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        let pos_after_j = viewed.visual_cursor_pos().unwrap();
        assert!(matches!(
            viewed.visual_read_done(stale_done),
            VisualKeyed::Ignored
        ));
        assert_eq!(
            viewed.visual_cursor_pos().unwrap(),
            pos_after_j,
            "result superseded by newer keystroke must be dropped"
        );

        start_search(&mut viewed);
        let esc_done = wait_visual_read_event(&inbox, "cancelled search read finishes");
        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Esc, KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.visual_read_done(esc_done),
            VisualKeyed::Ignored
        ));
        assert_eq!(viewed.visual_cursor_pos().unwrap(), pos_after_j);

        start_search(&mut viewed);
        let resize_done = wait_visual_read_event(&inbox, "resized search read finishes");
        let resized_frame = whole(
            1,
            &["resized row 1       ", "resized row 2       "],
            Some(Cursor {
                row: 0,
                column: 0,
                shape: CursorShape::Block,
                blinking: false,
            }),
        )
        .with_scrollback(Scrollback::new(scrollback, 0).unwrap());
        assert_eq!(viewed.layout.framed(resized_frame), Ok(true));
        let pos_after_resize = viewed.visual_cursor_pos().unwrap();
        assert!(matches!(
            viewed.visual_read_done(resize_done),
            VisualKeyed::Ignored
        ));
        assert_eq!(
            viewed.visual_cursor_pos().unwrap(),
            pos_after_resize,
            "result arriving after resize must be dropped"
        );

        let restore_frame = whole(
            1,
            &screen_rows,
            Some(Cursor {
                row: 0,
                column: 0,
                shape: CursorShape::Block,
                blinking: false,
            }),
        )
        .with_scrollback(Scrollback::new(scrollback, 0).unwrap());
        assert_eq!(viewed.layout.framed(restore_frame), Ok(true));
        start_search(&mut viewed);
        let exit_done = wait_visual_read_event(&inbox, "visual exit search read finishes");
        assert!(viewed.sync_visual(VisualSync::Inactive(VisualExit::KeepScroll)));
        assert!(matches!(
            viewed.visual_read_done(exit_done),
            VisualKeyed::Ignored
        ));
        assert!(viewed.visual_cursor_pos().is_none());

        assert!(viewed.sync_visual(VisualSync::Active));
        start_search(&mut viewed);
        let pane_done = wait_visual_read_event(&inbox, "pane switch search read finishes");
        let switched_pane = Heard::Laid {
            laid: Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 24,
                    rows: 6,
                }),
                views: vec![
                    view(11, (0, 0, 24, 6), Some(1)),
                    view(12, (0, 0, 24, 6), Some(2)),
                ],
                shown: Some(Said::Tiled(12)),
                version: None,
                owns_size: None,
                tabs: tab_each(&[11, 12]),
            })
            .unwrap(),
            heard: Echoed::Unnumbered,
        };
        assert!(matches!(viewed.heard(switched_pane), Heeded::Changed));
        assert!(matches!(
            viewed.visual_read_done(pane_done),
            VisualKeyed::Ignored
        ));
    }

    #[test]
    fn a_search_reads_a_whole_budget_of_pages_on_the_worker() {
        use luned::mux::own::frames::Scrollback;

        let scrollback = 32_768u32;
        let needle_page = VISUAL_READ_PAGES_PER_KEY_MAX - 2;
        let needle_row = needle_page * ReadRowsCount::MAX.get();
        let mock = DelayedMockMux::start(
            None,
            16,
            3,
            scrollback,
            false,
            Arc::new(move |row| {
                if row == needle_row {
                    "deepneedle      ".to_owned()
                } else {
                    format!("row {row:05}       ")
                }
            }),
        );
        let (mut viewed, inbox, _dir) = viewed_with_scrollback_terminal(
            mock.socket.clone(),
            &["row 32768       ", "row 32769       ", "row 32770       "],
            Scrollback::new(scrollback, 0).unwrap(),
        );
        search(&mut viewed, "deepneedle");
        let done = wait_visual_read_event(&inbox, "a budget of pages is searched on the worker");
        assert!(matches!(
            viewed.visual_read_done(done),
            VisualKeyed::Changed
        ));
        assert_eq!(viewed.visual_cursor_pos().unwrap().row, needle_row);
        assert_eq!(
            mock.read_calls.load(Ordering::SeqCst),
            usize::try_from(VISUAL_READ_PAGES_PER_KEY_MAX).unwrap()
        );
    }

    fn search(viewed: &mut Viewed, query: &str) {
        let codes = std::iter::once(KeyCode::Char('/'))
            .chain(query.chars().map(KeyCode::Char))
            .chain(std::iter::once(KeyCode::Enter));
        for code in codes {
            assert!(matches!(
                viewed.visual_key(
                    &KeyEvent::new(code, KeyModifiers::NONE),
                    SingleKeyShortcuts::Enabled,
                ),
                VisualKeyed::Changed
            ));
        }
        assert!(viewed.has_pending_visual_read());
    }

    #[test]
    fn a_search_lands_on_its_row_after_the_view_moves_during_the_read() {
        use luned::mux::own::frames::Scrollback;

        let mock = DelayedMockMux::start(
            None,
            16,
            3,
            600,
            false,
            Arc::new(|row| match row {
                10 => "needle          ".to_owned(),
                _ => format!("row {row:05}       "),
            }),
        );
        let screen_rows = ["row 00600       ", "row 00601       ", "row 00602       "];
        for (kept, back) in [(605, 0), (605, 100), (600, 100)] {
            let (mut viewed, inbox, _dir) = viewed_with_scrollback_terminal(
                mock.socket.clone(),
                &screen_rows,
                Scrollback::new(600, 0).unwrap(),
            );
            search(&mut viewed, "needle");
            let done = wait_visual_read_event(&inbox, "the search is read");
            let frame = |scrollback| whole(1, &screen_rows, None).with_scrollback(scrollback);
            let moved = Scrollback::new(kept, back).unwrap();
            assert_eq!(viewed.layout.framed(frame(moved)), Ok(true));
            assert!(matches!(
                viewed.visual_read_done(done),
                VisualKeyed::Changed
            ));
            let session = viewed.layout.visual.as_ref().unwrap();
            assert_eq!(session.cursor.pos().row, 10);
            assert_eq!(session.cursor.viewport().scrollback(), kept);
            let asked_back = session.pending_scroll.unwrap().target_back;
            assert_eq!(asked_back, kept - 10);
            let landed = Scrollback::new(kept, asked_back).unwrap();
            assert_eq!(viewed.layout.framed(frame(landed)), Ok(true));
            assert_eq!(viewed.visual_cursor_pos().unwrap().row, 10);
        }
    }

    #[test]
    fn a_search_is_refused_after_scrollback_is_cleared_during_the_read() {
        use luned::mux::own::frames::Scrollback;

        let mock = DelayedMockMux::start(
            None,
            16,
            3,
            600,
            false,
            Arc::new(|row| match row {
                10 => "needle          ".to_owned(),
                _ => format!("row {row:05}       "),
            }),
        );
        let screen_rows = ["row 00600       ", "row 00601       ", "row 00602       "];
        let (mut viewed, inbox, _dir) = viewed_with_scrollback_terminal(
            mock.socket.clone(),
            &screen_rows,
            Scrollback::new(600, 0).unwrap(),
        );
        search(&mut viewed, "needle");
        let done = wait_visual_read_event(&inbox, "the search is read");
        let cleared = whole(1, &screen_rows, None).with_scrollback(Scrollback::new(0, 0).unwrap());
        assert_eq!(viewed.layout.framed(cleared), Ok(true));
        let before = viewed.visual_cursor_pos();
        match viewed.visual_read_done(done) {
            VisualKeyed::Note(why) => assert_eq!(why, SCROLLBACK_CHANGED),
            _ => panic!("a read of cleared rows is refused"),
        }
        assert_eq!(viewed.visual_cursor_pos(), before);
        assert!(!viewed.has_pending_visual_read());
    }

    #[test]
    fn visual_read_worker_submit_never_loses_first_request_before_signal() {
        use luned::mux::own::frames::Scrollback;

        let dir = tempfile::tempdir().unwrap();
        let missing_socket = dir.path().join("missing.sock");
        let frame = whole(
            1,
            &["row 00100       ", "row 00101       ", "row 00102       "],
            None,
        )
        .with_scrollback(Scrollback::new(100, 0).unwrap());
        let mut screens = BTreeMap::new();
        Screen::apply(&mut screens, frame).unwrap();
        let screen = screens.get(&key(1)).unwrap();
        let viewport = Viewport::of_screen(screen);
        let cursor = VisualCursor::enter(viewport, None);
        for iter in 0..256u32 {
            let (events, inbox) = crate::host::events();
            let worker = VisualReadWorker::spawn(1, key(1), events.to_loop());
            for _ in 0..(iter % 64) {
                std::hint::spin_loop();
            }
            let id = next_visual_read_id();
            worker.submit(VisualReadRequest {
                id,
                socket: missing_socket.clone(),
                cursor: cursor.clone(),
                screen: ScreenSnapshot::from_screen(screen),
                stale: StaleRead::Refuse,
                cache_generation: 0,
                op: VisualReadOp::Motion(Motion::HalfPageUp),
            });
            let done = wait_visual_read_event(&inbox, "worker delivers submitted request");
            assert_eq!(done.request_id, id);
        }
    }

    #[test]
    fn cropped_layout_keeps_cursor_in_sight_and_maps_clicks_selection_and_links() {
        let mut layout = Layout::new(worktree(1), None);
        let said = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 40,
                rows: 12,
            }),
            views: vec![view(11, (0, 0, 40, 12), Some(1))],
            shown: Some(show_response::laid::Shown::Tiled(11)),
            version: None,
            owns_size: Some(false),
            tabs: Vec::new(),
        };
        layout.laid_out(Laid::heard(said).unwrap());
        let rows: Vec<String> = (0..10)
            .map(|row| {
                if row == 8 {
                    format!("{:<38}", "01234567890123456789https://example.io")
                } else {
                    format!("{:<38}", format!("row{row:02}-0123456789abcdefghijklmnop"))
                }
            })
            .collect();
        let row_refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let cursor_at = Cursor {
            row: 8,
            column: 32,
            shape: CursorShape::Block,
            blinking: false,
        };
        let frame = whole(1, &row_refs, Some(cursor_at));
        layout.framed(frame).unwrap();

        let area = Rect::new(0, 0, 22, 6);
        let mut buffer = Buffer::empty(area);
        let (cursor, _) = layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        let cursor = cursor.expect("cropped layout keeps focused cursor in sight");
        assert!(
            Rect::new(0, 1, 22, 5).contains(cursor.position),
            "{cursor:?}"
        );

        let bar = row(&buffer, 0, 0, 22);
        assert!(bar.contains("other size"), "{bar}");
        moonlight::assert_buffer_contrast(&buffer, "cropped foreign layout");

        let crop = layout.viewport_crop(None);
        assert!(crop.offset_x > 0 && crop.offset_y > 0, "{crop:?}");
        let expected_cursor = Position::new(
            (1 + 32) - crop.offset_x,
            TAB_BAR_ROWS + ((1 + 8) - crop.offset_y),
        );
        assert_eq!(cursor.position, expected_cursor);

        let url_col = 20u16;
        let url_row = 8u16;
        let url_spot = Spot {
            column: (1 + url_col) - crop.offset_x,
            row: TAB_BAR_ROWS + ((1 + url_row) - crop.offset_y),
        };
        let pointed = layout
            .pointed(url_spot)
            .expect("link resolves at cropped cell");
        assert_eq!(pointed.from.row, url_row);
        assert_eq!(pointed.from.column, url_col);

        layout.select_from(url_spot);
        let copied = layout.selected().expect("clicking cropped link copies it");
        assert_eq!(&*copied, "https://example.io");

        let drag_start = Spot {
            column: (1 + 20) - crop.offset_x,
            row: TAB_BAR_ROWS + ((1 + 8) - crop.offset_y),
        };
        let drag_end = Spot {
            column: (1 + 24) - crop.offset_x,
            row: TAB_BAR_ROWS + ((1 + 8) - crop.offset_y),
        };
        assert!(layout.selects(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            },
            drag_start,
        ));
        layout.select_from(drag_start);
        layout.select_to(drag_end);
        let excerpt = layout.selected().expect("drag selection copies exact text");
        assert_eq!(&*excerpt, "https");

        let lines_data = lines(&row_refs);
        let tracking_frame = Frame::new(
            key(1),
            frames::Size {
                columns: side(38),
                rows: side(10),
            },
            Rows::Whole(lines_data),
            Some(cursor_at),
            true,
        )
        .unwrap();
        layout.framed(tracking_frame).unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            layout.moused(click, url_spot, area.width),
            Moused::Sent(
                key(1),
                api::Mouse {
                    modifiers: Some(api::Modifiers::default()),
                    column: u32::from(url_col),
                    row: u32::from(url_row),
                    does: Some(api::mouse::Does::Press(api::Button::Left.into())),
                },
            )
        );
    }

    #[test]
    fn larger_window_leaves_extra_space_empty_and_ignores_clicks_and_links_there() {
        let mut layout = Layout::new(worktree(1), None);
        let said = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 20,
                rows: 4,
            }),
            views: vec![view(11, (0, 0, 20, 4), Some(1))],
            shown: Some(show_response::laid::Shown::Tiled(11)),
            version: None,
            owns_size: Some(false),
            tabs: Vec::new(),
        };
        layout.laid_out(Laid::heard(said).unwrap());
        let frame = whole(
            1,
            &["https://example.io", "second line here  "],
            Some(Cursor {
                row: 0,
                column: 3,
                shape: CursorShape::Block,
                blinking: false,
            }),
        );
        layout.framed(frame).unwrap();

        let area = Rect::new(0, 0, 40, 10);
        let mut buffer = Buffer::empty(area);
        let (cursor, _) = layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        assert_eq!(cursor.map(|c| c.position), Some(Position::new(4, 2)));
        assert_eq!(row(&buffer, 2, 20, 40), " ".repeat(20));
        assert_eq!(row(&buffer, 6, 0, 40), " ".repeat(40));
        assert!(row(&buffer, 0, 0, 40).contains("other size · click or type to take"));

        let empty_right = Spot { column: 25, row: 2 };
        let empty_below = Spot { column: 5, row: 7 };
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        for spot in [empty_right, empty_below] {
            assert!(!layout.selects(click, spot));
            assert_eq!(layout.pointed(spot), None);
            assert_eq!(layout.moused(click, spot, area.width), Moused::Nothing);
        }

        let inside = Spot { column: 2, row: 2 };
        assert!(layout.selects(click, inside));
        assert!(layout.pointed(inside).is_some());
    }

    #[test]
    fn only_typing_or_pasting_takes_size_and_legacy_or_inner_clients_never_ask() {
        let mut layout = Layout::new(worktree(1), None);
        let make_laid = |owns_size| {
            Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 20,
                    rows: 4,
                }),
                views: vec![view(11, (0, 0, 20, 4), Some(1))],
                shown: Some(show_response::laid::Shown::Tiled(11)),
                version: None,
                owns_size,
                tabs: Vec::new(),
            })
            .unwrap()
        };

        layout.laid_out(make_laid(None));
        assert_eq!(layout.foreign_size(), None);
        assert!(!layout.needs_take_size());

        layout.laid_out(make_laid(Some(true)));
        assert_eq!(layout.foreign_size(), None);
        assert!(!layout.needs_take_size());

        layout.laid_out(make_laid(Some(false)));
        assert_eq!(
            layout.foreign_size(),
            Some(ForeignSize::CanTake { can_type: true })
        );
        assert!(layout.needs_take_size());

        let mut inner = Layout::new(worktree(1), Some(key(1)));
        inner.laid_out(make_laid(Some(false)));
        assert_eq!(inner.foreign_size(), Some(ForeignSize::InTerminal));
        assert!(!inner.needs_take_size());

        let press_a = key_said(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)).unwrap();
        let release_a = key_said(&KeyEvent::new_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))
        .unwrap();
        let modifier_only = key_said(&KeyEvent::new(
            KeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftControl),
            KeyModifiers::CONTROL,
        ))
        .unwrap();
        assert!(takes_size_event(&typed::Event::Key(press_a)));
        assert!(takes_size_event(&typed::Event::Paste(api::Paste {
            text: "hi".to_owned(),
        })));
        assert!(!takes_size_event(&typed::Event::Key(release_a)));
        assert!(!takes_size_event(&typed::Event::Key(modifier_only)));
        assert!(!takes_size_event(&typed::Event::Focus(api::Focus {
            focused: true,
        })));
        assert!(!takes_size_event(&typed::Event::Scroll(api::Scroll {
            back: 3,
        })));
        assert!(!takes_size_event(&typed::Event::Mouse(
            api::Mouse::default()
        )));
        let unspecified_press = api::Key {
            press: api::Press::Unspecified.into(),
            ..key_said(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)).unwrap()
        };
        assert!(!takes_size_event(&typed::Event::Key(unspecified_press)));
        let unknown_press = api::Key {
            press: 99,
            ..key_said(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)).unwrap()
        };
        assert!(!takes_size_event(&typed::Event::Key(unknown_press)));
    }

    #[test]
    fn foreign_size_bar_is_pane_aware_and_clickable_without_overlapping_tabs() {
        use show_response::view::Found as Said;

        let make_laid = |found: Said, phone_size: Option<show_request::Size>| {
            Laid::heard(show_response::Laid {
                worktree: 1,
                size: Some(show_request::Size {
                    columns: 60,
                    rows: 10,
                }),
                views: vec![show_response::View {
                    id: 11,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 60,
                        rows: 10,
                    }),
                    found: Some(found),
                    phone_size,
                }],
                shown: Some(show_response::laid::Shown::Tiled(11)),
                version: None,
                owns_size: Some(false),
                tabs: Vec::new(),
            })
            .unwrap()
        };

        let non_typing_views = [
            (Said::Review(()), None),
            (Said::Findings(()), None),
            (Said::Dashboard(()), None),
            (Said::Welcome(()), None),
            (
                Said::Sleeping(show_response::view::Sleeping {
                    harness: luned::api::Harness::ClaudeCode.into(),
                }),
                None,
            ),
            (
                Said::Key(api_key(1)),
                Some(show_request::Size {
                    columns: 40,
                    rows: 12,
                }),
            ),
        ];

        let now = Instant::now();
        let step_away = WaitingFor::Step {
            ask: AskNumber::of(2).unwrap(),
            step: NonZeroU64::new(1).unwrap(),
        };
        for (found, phone_size) in non_typing_views {
            let mut layout = Layout::new(worktree(1), None);
            layout.laid_out(make_laid(found, phone_size));
            assert_eq!(
                layout.foreign_size(),
                Some(ForeignSize::CanTake { can_type: false })
            );
            layout.await_focus(step_away, now);
            assert_eq!(
                layout.foreign_size(),
                Some(ForeignSize::CanTake { can_type: false }),
                "the hint stays put until the step is heard"
            );
            layout.forget_step(now);
            let area = Rect::new(0, 0, 80, 1);
            let mut buffer = Buffer::empty(area);
            draw_foreign_size_bar(&mut buffer, area, 0, layout.foreign_size().unwrap());
            let row: String = (0..area.width).map(|x| buffer[(x, 0)].symbol()).collect();
            assert!(row.contains(OTHER_SIZE_BAR_CLICK_HINT), "{row}");
            assert!(!row.contains("type to take"), "{row}");
            let badge_col = u16::try_from(row.find(OTHER_SIZE_BAR_CLICK_HINT).unwrap()).unwrap();
            assert_eq!(
                layout.moused(
                    mouse(MouseEventKind::Down(MouseButton::Left)),
                    Spot {
                        row: 0,
                        column: badge_col,
                    },
                    area.width,
                ),
                Moused::TakeSize
            );
            assert_eq!(
                layout.moused(
                    mouse(MouseEventKind::Down(MouseButton::Right)),
                    Spot {
                        row: 0,
                        column: badge_col,
                    },
                    area.width,
                ),
                Moused::Nothing
            );
        }

        let mut terminal_layout = Layout::new(worktree(1), None);
        terminal_layout.worktree_tabs = Some(WorktreeTabs {
            active_agent: None,
            project: ProjectId::of(1).unwrap(),
            tabs: vec![
                Tab {
                    worktree: worktree(1),
                    name: "main".to_owned(),
                },
                Tab {
                    worktree: worktree(2),
                    name: "other".to_owned(),
                },
            ],
        });
        terminal_layout.laid_out(make_laid(Said::Key(api_key(1)), None));
        assert_eq!(
            terminal_layout.foreign_size(),
            Some(ForeignSize::CanTake { can_type: true })
        );
        terminal_layout.await_focus(step_away, now);
        assert_eq!(terminal_layout.typing(), Typing::Later);
        assert_eq!(
            terminal_layout.foreign_size(),
            Some(ForeignSize::CanTake { can_type: true }),
            "the hint stays put until the step is heard"
        );
        terminal_layout.forget_step(now);

        let wide = Rect::new(0, 0, 80, 1);
        let wide_bar = terminal_layout.worktree_tab_bar(wide.width);
        let mut wide_buf = Buffer::empty(wide);
        draw_foreign_size_bar(
            &mut wide_buf,
            wide,
            wide_bar.occupied(),
            terminal_layout.foreign_size().unwrap(),
        );
        let wide_row: String = (0..wide.width).map(|x| wide_buf[(x, 0)].symbol()).collect();
        assert!(wide_row.contains(OTHER_SIZE_BAR_TYPING_HINT), "{wide_row}");
        let (badge_col, _, _) = foreign_size_bar_badge(
            wide.width,
            wide_bar.occupied(),
            terminal_layout.foreign_size().unwrap(),
        )
        .unwrap();
        assert_eq!(
            terminal_layout.moused(
                mouse(MouseEventKind::Down(MouseButton::Left)),
                Spot {
                    row: 0,
                    column: badge_col,
                },
                wide.width,
            ),
            Moused::TakeSize
        );
        let second_tab = wide_bar.spans[1].column;
        assert_eq!(
            terminal_layout.moused(
                mouse(MouseEventKind::Down(MouseButton::Left)),
                Spot {
                    row: 0,
                    column: second_tab,
                },
                wide.width,
            ),
            Moused::Go(worktree(2))
        );

        let compact = Rect::new(0, 0, 32, 1);
        let compact_bar = terminal_layout.worktree_tab_bar(compact.width);
        let mut compact_buf = Buffer::empty(compact);
        draw_foreign_size_bar(
            &mut compact_buf,
            compact,
            compact_bar.occupied(),
            terminal_layout.foreign_size().unwrap(),
        );
        let compact_row: String = (0..compact.width)
            .map(|x| compact_buf[(x, 0)].symbol())
            .collect();
        assert!(compact_row.contains(OTHER_SIZE_BAR_SHORT), "{compact_row}");
        assert!(!compact_row.contains("type to take"), "{compact_row}");
        let (compact_col, _, _) = foreign_size_bar_badge(
            compact.width,
            compact_bar.occupied(),
            terminal_layout.foreign_size().unwrap(),
        )
        .unwrap();
        assert_eq!(
            terminal_layout.moused(
                mouse(MouseEventKind::Down(MouseButton::Left)),
                Spot {
                    row: 0,
                    column: compact_col,
                },
                compact.width,
            ),
            Moused::TakeSize
        );

        let mut inner = Layout::new(worktree(1), Some(key(1)));
        inner.laid_out(make_laid(Said::Key(api_key(1)), None));
        assert_eq!(inner.foreign_size(), Some(ForeignSize::InTerminal));
        let (inner_col, _, inner_label) =
            foreign_size_bar_badge(wide.width, 0, ForeignSize::InTerminal).unwrap();
        assert_eq!(inner_label, OTHER_SIZE_BAR_SHORT);
        assert_eq!(
            inner.moused(
                mouse(MouseEventKind::Down(MouseButton::Left)),
                Spot {
                    row: 0,
                    column: inner_col,
                },
                wide.width,
            ),
            Moused::Nothing
        );
    }

    #[test]
    fn cropped_split_with_titled_left_pane_and_left_clipped_view_tabs_renders_cleanly() {
        let mut layout = Layout::new(worktree(1), None);
        let said = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 60,
                rows: 8,
            }),
            views: vec![
                view(11, (0, 0, 20, 8), Some(1)),
                view(12, (20, 0, 40, 8), Some(2)),
            ],
            shown: Some(show_response::laid::Shown::Tiled(12)),
            version: None,
            owns_size: Some(false),
            tabs: Vec::new(),
        };
        layout.laid_out(Laid::heard(said).unwrap());
        layout
            .titles
            .insert(ViewId::of(11).unwrap(), "left-shell".to_owned());
        layout
            .titles
            .insert(ViewId::of(12).unwrap(), "right-shell".to_owned());
        let right_rows: Vec<String> = (0..6).map(|r| format!("{:<38}", format!("r{r}"))).collect();
        let right_refs: Vec<&str> = right_rows.iter().map(String::as_str).collect();
        layout
            .framed(whole(
                2,
                &right_refs,
                Some(Cursor {
                    row: 1,
                    column: 35,
                    shape: CursorShape::Block,
                    blinking: false,
                }),
            ))
            .unwrap();

        let area = Rect::new(0, 0, 24, 6);
        let mut buffer = Buffer::empty(area);
        let (cursor, _) = layout.draw(Clean::of_empty(&mut buffer, area), None, None);
        assert!(cursor.is_some());
        let crop = layout.viewport_crop(None);
        assert!(crop.offset_x > 20, "{crop:?}");
        assert!(!row(&buffer, 1, 0, 24).contains("left-shell"));

        let mut tabbed = Layout::new(worktree(1), None);
        let tabbed_said = show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 40,
                rows: 8,
            }),
            views: vec![
                view(21, (0, 0, 40, 8), Some(1)),
                view(22, (0, 0, 40, 8), Some(2)),
            ],
            shown: Some(show_response::laid::Shown::Tiled(22)),
            version: None,
            owns_size: Some(false),
            tabs: tab_each(&[21, 22]),
        };
        tabbed.laid_out(Laid::heard(tabbed_said).unwrap());
        tabbed
            .titles
            .insert(ViewId::of(21).unwrap(), "alpha-tab".to_owned());
        tabbed
            .titles
            .insert(ViewId::of(22).unwrap(), "beta-tab".to_owned());
        tabbed
            .framed(whole(
                2,
                &right_refs,
                Some(Cursor {
                    row: 0,
                    column: 25,
                    shape: CursorShape::Block,
                    blinking: false,
                }),
            ))
            .unwrap();
        let tab_area = Rect::new(0, 0, 22, 6);
        let mut tab_buf = Buffer::empty(tab_area);
        let _ = tabbed.draw(Clean::of_empty(&mut tab_buf, tab_area), None, None);
        let tab_crop = tabbed.viewport_crop(None);
        assert_eq!(tab_crop.offset_x, 5, "{tab_crop:?}");
        let top_border = row(&tab_buf, 1, 0, 22);
        assert!(top_border.starts_with("pha-tab  "), "{top_border:?}");
        assert!(top_border.contains("beta-tab"), "{top_border:?}");
        assert_eq!(
            tabbed.tab_under(tab_crop.to_layout(Position::new(0, 0))),
            Some(ViewId::of(21).unwrap())
        );
        tabbed.titles.insert(terminal(21), "ｶﾞpha-tab".to_owned());
        tab_buf.reset();
        let _ = tabbed.draw(Clean::of_empty(&mut tab_buf, tab_area), None, None);
        assert_eq!(row(&tab_buf, 1, 0, 22), top_border);
        assert_eq!(
            tabbed.tab_under(tab_crop.to_layout(Position::new(8, 0))),
            Some(terminal(21))
        );
        assert_eq!(
            tabbed.tab_under(tab_crop.to_layout(Position::new(9, 0))),
            None
        );
    }

    #[test]
    fn disabled_mode_scrollback_commands_drive_visual_workflows() {
        use luned::mux::own::frames::Scrollback;

        let scrollback = 0u32;
        let screen_rows = ["alpha beta gamma", "delta alpha end ", "omega line three"];
        let mock =
            DelayedMockMux::start(None, 16, 3, scrollback, true, Arc::new(|_| String::new()));
        let (mut viewed, _inbox, _dir) = viewed_with_scrollback_terminal(
            mock.socket.clone(),
            &screen_rows,
            Scrollback::new(scrollback, 0).unwrap(),
        );
        let press = |code, modifiers| KeyEvent::new(code, modifiers);

        let initial = viewed
            .scrollback_context()
            .expect("terminal has scrollback context");
        assert!(!initial.selecting);
        assert!(!initial.has_search);

        assert!(matches!(
            viewed.visual_key(
                &press(KeyCode::Char('v'), KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled,
            ),
            VisualKeyed::Ignored
        ));
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::SelectChar),
            VisualKeyed::Changed
        ));
        assert!(viewed.scrollback_context().expect("selecting").selecting);
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::NextWord),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::PrevWord),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::Yank),
            VisualKeyed::Copied(_)
        ));
        assert!(!viewed.scrollback_context().expect("after yank").selecting);

        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::SelectLine),
            VisualKeyed::Changed
        ));
        assert!(
            viewed
                .scrollback_context()
                .expect("line selecting")
                .selecting
        );
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::Top),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::Bottom),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::Yank),
            VisualKeyed::Copied(_)
        ));

        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::Search),
            VisualKeyed::Changed
        ));
        assert!(viewed.scrollback_context().is_none());
        for ch in "alpha".chars() {
            let _ = viewed.visual_key(
                &press(KeyCode::Char(ch), KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled,
            );
        }
        let _ = viewed.visual_key(
            &press(KeyCode::Enter, KeyModifiers::NONE),
            SingleKeyShortcuts::Disabled,
        );
        assert!(
            viewed
                .scrollback_context()
                .expect("after search")
                .has_search
        );
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::NextMatch),
            VisualKeyed::Changed
        ));
        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::PrevMatch),
            VisualKeyed::Changed
        ));

        assert!(matches!(
            viewed.scrollback_command(ScrollbackCommand::TextFlash),
            VisualKeyed::Changed
        ));
        assert!(viewed.scrollback_context().is_none());
    }

    #[test]
    fn d_twice_does_not_close_board_pane_while_capturing_keys() {
        use lune_domain::agent::Harness;
        use lune_domain::flows::{
            DependencySummary, FlowLabel, FlowPlace, FlowStageKind, FlowStatus, FlowTitle,
        };
        use lune_domain::projects::Dir;
        use show_response::laid::Shown as Said;
        use std::num::NonZeroU32;
        use std::time::SystemTime;

        let dir = tempfile::tempdir().unwrap();
        let served = dir.path().join("served");
        luned::folder::make(&served).unwrap();
        let (events, _inbox) = crate::host::events();
        let size = layout_size(NonZeroU16::new(80).unwrap(), NonZeroU16::new(24).unwrap());
        let greeting = Greeting {
            foreground: None,
            background: None,
        };
        let (mut viewed, shown) = Viewed::start(
            1,
            RuntimeFolder::new(served),
            Machine::Local,
            worktree(1),
            size,
            greeting,
            None,
            &events,
        );
        shown.unwrap();

        let mut board_view = view(11, (0, 0, 80, 24), None);
        board_view.found = Some(show_response::view::Found::Board(()));
        let laid = Laid::heard(show_response::Laid {
            worktree: 1,
            size: Some(show_request::Size {
                columns: 80,
                rows: 24,
            }),
            views: vec![board_view],
            shown: Some(Said::Tiled(11)),
            version: None,
            owns_size: None,
            tabs: Vec::new(),
        })
        .unwrap();
        assert_eq!(viewed.layout.laid_out(laid), LaidOut::Shown);

        let dep = |id: u64| DependencySummary {
            target: format!("#{id}"),
            worktree: Some(worktree(id)),
            pull: None,
        };
        let flow = |id: u64, title: &str, status: FlowStatus, place: Option<FlowPlace>| {
            let at = crate::sidebar::WorktreePlace {
                project: crate::sidebar::ProjectRow::new("lune", 1),
                worktree: worktree(id),
            };
            crate::sections::FlowEntry {
                harness: Some(Harness::ClaudeCode),
                harness_next: None,
                on: Machine::Local,
                machine: None,
                go: crate::sidebar::Place::Worktree(at.clone()),
                at,
                project: "lune".to_owned(),
                name: format!("issue-{id}"),
                title: Some(FlowTitle::folded(title).unwrap()),
                step: "1/4".to_owned(),
                stage: "implement".to_owned(),
                badge: "1/4 implement".to_owned(),
                detail: None,
                limit_resets_at: None,
                status,
                landing: false,
                since: None,
                up_next: place.as_ref().and_then(|p| match p {
                    FlowPlace::Start(n) => Some(*n),
                    FlowPlace::Landing(_) => None,
                }),
                order_of: None,
                start_after: None,
                land_after: None,
                waited_on_by: 0,
                folder: Dir::parse(&format!("/w/issue-{id}")).unwrap(),
                stage_kind: Some(FlowStageKind::Implement),
                reviews: false,
                place,
                label: Some(FlowLabel::parse("label", &format!("#{id}")).unwrap()),
                land_hold: crate::sections::LandHoldEdit::Free,
                pull_request: None,
                verdict: "1/4 implement".to_owned(),
                notes: Vec::new(),
            }
        };
        let waiter = crate::sections::FlowEntry {
            start_after: Some(dep(2)),
            land_after: Some(dep(3)),
            ..flow(
                1,
                "dual waiter",
                FlowStatus::Queued,
                Some(FlowPlace::Start(NonZeroU32::new(1).unwrap())),
            )
        };
        let flows = [
            waiter,
            flow(2, "first target", FlowStatus::Running, None),
            flow(3, "second target", FlowStatus::Running, None),
        ];
        let board = flow_board::Board::of(&flow_board::Source {
            flows: flows.iter().collect(),
            orders: Vec::new(),
            landed: Vec::new(),
            project: None,
            this: "desk",
            many_machines: false,
            day_from: SystemTime::UNIX_EPOCH,
            wall: SystemTime::UNIX_EPOCH,
        });
        viewed.show_flow_board(&Arc::new(board), None, SpinnerFrame::REST);

        let view_id = ViewId::of(11).unwrap();
        let typed = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let d = typed(KeyCode::Char(CLOSE));

        assert!(viewed.showing_board());
        let _ = viewed.key(
            &typed(KeyCode::Char('a')),
            1,
            false,
            SingleKeyShortcuts::Enabled,
        );
        assert!(viewed.layout.boards[&view_id].is_capturing_keys());
        let _ = viewed.key(&d, 2, false, SingleKeyShortcuts::Enabled);
        let _ = viewed.key(&d, 3, false, SingleKeyShortcuts::Enabled);
        assert!(viewed.showing_board());
        assert_eq!(viewed.layout.focused_kind(), FocusedKind::Board);

        let _ = viewed.key(&typed(KeyCode::Esc), 4, false, SingleKeyShortcuts::Enabled);
        assert!(!viewed.layout.boards[&view_id].is_capturing_keys());

        let _ = viewed.key(
            &typed(KeyCode::Char('x')),
            5,
            false,
            SingleKeyShortcuts::Enabled,
        );
        assert!(viewed.layout.boards[&view_id].is_capturing_keys());
        assert!(matches!(
            viewed.key(&d, 6, false, SingleKeyShortcuts::Enabled),
            (Heeded::Changed, ReviewAction::None)
        ));
        assert!(!viewed.layout.boards[&view_id].is_capturing_keys());
        assert!(matches!(
            viewed.key(&d, 7, false, SingleKeyShortcuts::Enabled),
            (Heeded::Quiet, ReviewAction::None)
        ));
        assert!(viewed.showing_board());
        assert_eq!(viewed.layout.focused_kind(), FocusedKind::Board);

        let _ = viewed.key(
            &typed(KeyCode::Char('j')),
            8,
            false,
            SingleKeyShortcuts::Enabled,
        );
        let _ = viewed.key(&d, 9, false, SingleKeyShortcuts::Enabled);
        let _ = viewed.key(&d, 10, false, SingleKeyShortcuts::Enabled);
        assert!(!viewed.showing_board());
        assert_eq!(viewed.layout.focused_kind(), FocusedKind::AwaitingTerminal);
    }

    #[test]
    fn unacked_inputs_sequence_prune_replay_and_enforce_bounds() {
        use luned::mux::own::api as mux_api;

        let now = Instant::now();
        let term_a = key(1);
        let term_b = key(2);
        let key_a = typed::Event::Key(mux_api::Key {
            press: mux_api::Press::Down.into(),
            modifiers: Some(mux_api::Modifiers::default()),
            key: Some(mux_api::key::Key::Character('a'.into())),
            text: "a".to_owned(),
        });
        let paste_hi = typed::Event::Paste(mux_api::Paste {
            text: "hello".to_owned(),
        });
        let focus = typed::Event::Focus(mux_api::Focus { focused: true });
        let scroll = typed::Event::Scroll(mux_api::Scroll { back: 3 });
        let mouse = typed::Event::Mouse(mux_api::Mouse::default());

        assert!(UnackedInputs::is_replayable(&key_a));
        assert!(UnackedInputs::is_replayable(&paste_hi));
        assert!(!UnackedInputs::is_replayable(&focus));
        assert!(!UnackedInputs::is_replayable(&scroll));
        assert!(!UnackedInputs::is_replayable(&mouse));

        let mut buf = UnackedInputs::default();
        let s1 = buf.push(term_a, key_a.clone(), now).unwrap();
        let s2 = buf.push(term_a, paste_hi.clone(), now).unwrap();
        let s3 = buf.push(term_b, key_a.clone(), now).unwrap();
        assert_eq!(s1.get(), 1);
        assert_eq!(s2.get(), 2);
        assert_eq!(s3.get(), 3);
        assert_eq!(buf.total_events(), 3);

        assert_eq!(buf.take_stall_notice(now), None);
        let stall = buf.take_stall_notice(now + UNACKED_STALL_AFTER);
        assert!(stall.is_some());
        assert_eq!(buf.take_stall_notice(now + UNACKED_STALL_AFTER), None);

        assert_eq!(buf.ack(term_a, 1), 1);
        assert_eq!(buf.total_events(), 2);

        let wanted: BTreeSet<TerminalKey> = [term_a].into_iter().collect();
        let replay = buf.replay_for(&wanted);
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].0, term_a);
        assert_eq!(replay[0].1.get(), 2);

        let dropped = buf.retain_terminals(&wanted);
        assert_eq!(dropped, 1);
        assert_eq!(buf.total_events(), 1);

        assert_eq!(buf.ack(term_a, 2), 1);
        assert_eq!(buf.total_events(), 0);

        let s4 = buf.push(term_b, key_a.clone(), now).unwrap();
        assert!(
            s4 > s3,
            "sequence numbers stay strictly monotonic after retain_terminals"
        );
        assert_eq!(buf.ack(term_b, s4.get()), 1);
        assert_eq!(buf.total_events(), 0);

        let huge_paste = typed::Event::Paste(mux_api::Paste {
            text: "x".repeat(UNACKED_PASTE_BYTES_MAX + 1),
        });
        assert!(buf.push(term_a, huge_paste, now).is_err());
        assert_eq!(buf.total_events(), 0);

        for _ in 0..UNACKED_EVENTS_MAX {
            buf.push(term_a, key_a.clone(), now).unwrap();
        }
        assert!(buf.push(term_a, key_a, now).is_err());
        assert_eq!(buf.total_events(), UNACKED_EVENTS_MAX);
        assert_eq!(buf.clear_all(), UNACKED_EVENTS_MAX);
        assert_eq!(buf.total_events(), 0);
    }

    #[test]
    fn a_narrow_bar_keeps_the_active_name_before_the_overflow_cue() {
        let mut layout = split_layout();
        layout.worktree = worktree(2);
        for width in 5..=7 {
            let bar = layout.worktree_tab_bar(width);
            assert_eq!(bar.spans.len(), 1);
            assert_eq!(bar.spans[0].id, worktree(2));
            assert!(!bar.spans[0].name().is_empty(), "width={width}");
            assert!(bar.overflow_cue().is_none());
        }
        let one_cell = layout.worktree_tab_bar(8);
        assert_eq!(one_cell.spans[0].name(), "t");
        assert_eq!(one_cell.overflow_cue(), Some((6, "+1")));
        layout.worktree_tabs.as_mut().unwrap().tabs[1].name = "日本".to_owned();
        let narrow = layout.worktree_tab_bar(8);
        assert_eq!(narrow.spans[0].name(), "日本");
        assert!(narrow.overflow_cue().is_none());
        let wider = layout.worktree_tab_bar(9);
        assert_eq!(wider.spans[0].name(), "…");
        assert_eq!(wider.overflow_cue(), Some((7, "+1")));
    }

    #[test]
    fn worktree_windows_fit_short_neighbors_and_count_every_hidden_tab() {
        let mut layout = Layout::new(worktree(2), None);
        layout.worktree_tabs = Some(WorktreeTabs {
            active_agent: None,
            project: ProjectId::of(1).unwrap(),
            tabs: (1..=WORKTREES_MAX)
                .map(|id| Tab {
                    worktree: worktree(u64::try_from(id).unwrap()),
                    name: if id == 1 { "a" } else { "a-long-worktree-name" }.to_owned(),
                })
                .collect(),
        });
        let narrow = layout.worktree_tab_bar(24);
        assert_eq!(narrow.spans.len(), 1);
        assert_eq!(narrow.spans[0].id, worktree(2));
        let exact = layout.worktree_tab_bar(25);
        assert_eq!(exact.spans.len(), 2);
        assert_eq!(exact.spans[0].id, worktree(1));
        assert_eq!(exact.spans[1].columns, WORKTREE_TAB_MIN);
        assert_eq!(exact.overflow_cue(), Some((21, "+510")));
        assert_eq!(exact.occupied(), 25);

        layout.worktree_tabs.as_mut().unwrap().tabs.truncate(12);
        assert_eq!(
            layout.worktree_tab_bar(24).overflow_cue(),
            Some((21, "+10"))
        );
        let wider = layout.worktree_tab_bar(38);
        assert_eq!(wider.spans.len(), 3);
        assert_eq!(wider.overflow_cue(), Some((36, "+9")));
        assert_eq!(layout.worktree_tab_bar(u16::MAX).spans.len(), 12);
        assert_eq!(layout.worktree_tab_bar(0).spans, []);
        layout.worktree = worktree(13);
        assert_eq!(layout.worktree_tab_bar(38).spans, []);
    }

    #[test]
    fn worktree_tab_bar_windows_ten_worktrees_across_terminal_widths_with_active_and_badge() {
        let names = [
            "auth-token-retry",
            "api-v2-streaming",
            "billing-webhooks",
            "cache-key-prefix",
            "db-pool-timeouts",
            "email-digest-job",
            "form-field-focus",
            "graph-query-plan",
            "index-backfill-2",
            "queue-deadletter",
        ];
        let active = worktree(10);
        let project = ProjectId::of(1).unwrap();
        let colour = colour_of(project);
        let mut layout = Layout::new(active, None);
        layout.worktree_tabs = Some(WorktreeTabs {
            active_agent: None,
            project,
            tabs: names
                .iter()
                .enumerate()
                .map(|(index, name)| Tab {
                    worktree: worktree(u64::try_from(index + 1).unwrap()),
                    name: (*name).to_owned(),
                })
                .collect(),
        });
        let laid = Laid::heard(show_response::Laid {
            worktree: 10,
            size: Some(show_request::Size {
                columns: 80,
                rows: 10,
            }),
            views: vec![view(11, (0, 0, 80, 10), Some(1))],
            shown: Some(show_response::laid::Shown::Tiled(11)),
            version: None,
            owns_size: Some(false),
            tabs: Vec::new(),
        })
        .unwrap();
        layout.laid_out(laid);
        let foreign = layout.foreign_size().unwrap();
        let left_click = mouse(MouseEventKind::Down(MouseButton::Left));
        let sidebar_width = 32u16;

        let cases: [(u16, usize, usize, &[&str]); 3] = [
            (80, 2, 8, &["index-back…", "queue-dead…"]),
            (
                120,
                4,
                6,
                &[
                    "form-field-f…",
                    "graph-query-…",
                    "index-backfi…",
                    "queue-deadle…",
                ],
            ),
            (
                200,
                10,
                0,
                &[
                    "auth-toke…",
                    "api-v2-st…",
                    "billing-w…",
                    "cache-key…",
                    "db-pool-t…",
                    "email-dig…",
                    "form-fiel…",
                    "graph-que…",
                    "index-bac…",
                    "queue-dea…",
                ],
            ),
        ];

        for (terminal_width, expected_visible, expected_hidden, expected_names) in cases {
            let bar_width = terminal_width - sidebar_width;
            let bar = layout.worktree_tab_bar(bar_width);
            assert_eq!(bar.spans.len(), expected_visible, "width={terminal_width}");
            assert_eq!(bar.spans.len() + expected_hidden, names.len());
            let rendered_names: Vec<&str> = bar.spans.iter().map(TabSpan::name).collect();
            assert_eq!(rendered_names, expected_names, "width={terminal_width}");
            assert!(
                bar.spans.iter().all(|span| span.columns > 2 * TAB_PAD),
                "no narrow blank stub at width={terminal_width}: {:?}",
                bar.spans
            );
            let active_span = bar
                .spans
                .iter()
                .find(|span| span.id == active)
                .expect("active worktree is visible");

            let area = Rect::new(0, 0, bar_width, 4);
            let mut buffer = Buffer::empty(area);
            layout.draw(Clean::of_empty(&mut buffer, area), None, None);
            let top_row: String = (0..bar_width).map(|x| buffer[(x, 0)].symbol()).collect();

            assert!(
                top_row.contains(active_span.name()),
                "active tab missing at width={terminal_width}: {top_row:?}"
            );
            let active_cell = &buffer[(active_span.column + TAB_PAD, 0)];
            assert_eq!(active_cell.fg, moonlight::INK);
            assert_eq!(active_cell.bg, colour);

            if let Some((cue_col, cue_label)) = bar.overflow_cue() {
                assert_eq!(cue_label, format!("+{expected_hidden}"));
                let drawn_cue: String = (cue_col
                    ..cue_col + u16::try_from(cue_label.width()).unwrap())
                    .map(|x| buffer[(x, 0)].symbol())
                    .collect();
                assert_eq!(drawn_cue, cue_label, "width={terminal_width}");
                assert_eq!(buffer[(cue_col, 0)].fg, moonlight::MUTE);
                for x in cue_col..cue_col + u16::try_from(cue_label.width()).unwrap() {
                    assert_eq!(
                        layout.moused(left_click, Spot { row: 0, column: x }, bar_width),
                        Moused::Nothing,
                        "clicking overflow cue must do nothing"
                    );
                }
            } else {
                assert_eq!(expected_hidden, 0);
                assert!(
                    !top_row.contains('+'),
                    "unexpected overflow cue: {top_row:?}"
                );
            }

            let (badge_col, badge_width, badge_label) =
                foreign_size_bar_badge(bar_width, bar.occupied(), foreign)
                    .expect("other size badge stays visible");
            assert_eq!(badge_label, OTHER_SIZE_BAR_SHORT);
            assert!(
                top_row.contains(OTHER_SIZE_BAR_SHORT),
                "badge missing at width={terminal_width}: {top_row:?}"
            );
            assert_eq!(buffer[(badge_col, 0)].fg, moonlight::INK);
            assert_eq!(buffer[(badge_col, 0)].bg, moonlight::CYAN);
            for x in badge_col..badge_col + badge_width {
                assert_eq!(
                    layout.moused(left_click, Spot { row: 0, column: x }, bar_width),
                    Moused::TakeSize,
                    "clicking badge at col {x} must take size"
                );
            }

            for span in &bar.spans {
                let expected = if span.id == active {
                    Moused::Nothing
                } else {
                    Moused::Go(span.id)
                };
                for x in [span.column, span.column + span.columns - 1] {
                    assert_eq!(
                        layout.moused(left_click, Spot { row: 0, column: x }, bar_width),
                        expected,
                        "click at col {x} must match span {:?}",
                        span.id
                    );
                }
            }
        }

        layout.worktree = worktree(5);
        let centered = layout.worktree_tab_bar(88);
        assert_eq!(centered.spans.len(), 4);
        assert_eq!(centered.cue.as_deref(), Some("+6"));
        assert!(centered.spans.iter().any(|span| span.id == worktree(5)));
    }
}

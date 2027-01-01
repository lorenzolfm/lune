use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::{ExcerptBody, SelectionExcerpt};
use lune_domain::projects::Dir;
use luned::Destination;
use luned::asks::{self, Asked, CommandHarness, Marked, Step, Turn};
use luned::headless::{self, Harness};
use luned::transcripts::SessionId;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use crate::actions::{Chord, PressedKey};
use crate::agents;
use crate::aloud;
use crate::brief::{self, Asking, BoxRoom};
use crate::cadence::Cadence;
use crate::copied::Excerpt;
use crate::cursor::{Caret, Field};
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::{self, Context, DiscardGuard, DiscardOutcome, Focus, Hint, ProjectTarget};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{self, ACCENT, SpinnerFrame};
use crate::spots::Spots;
use crate::sweep::{self, Continuation, Join, NonEmptyRect, Page, Sweep};

const TITLE: &str = "Ask";

const PROMPT: &str = "› ";

pub const COPY_KEY: Chord = (KeyCode::Char('y'), KeyModifiers::ALT);

pub const READ_KEY: char = match aloud::KEY {
    (KeyCode::Char(key), KeyModifiers::ALT) => key,
    _ => panic!("the key that reads aloud is Alt and a letter, as the footer offers it"),
};

const STOPPED: &str = "stopped: the agent was ended where it was";

const RAN_PREFIX_CELLS: usize = 4;

const AGENT_ROOM_MIN: usize = 4;

const TALK_MAX: usize = 1024;

pub const QUEUE_MAX: usize = 16;

#[derive(Debug, PartialEq, Eq)]
pub enum Mouse {
    Ignored,
    Started,
    Active,
    Copied(Excerpt),
    ReadAloud,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadAloud {
    Now(String),
    OnceWritten,
    AskedBefore,
    Nothing,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Send,
    SendNow,
    SwitchAgent,
    Copy(Excerpt),
    Dismiss,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DockedKeyed {
    Ignored,
    Changed,
    Send,
    SendNow,
    Copy(Excerpt),
    Interrupt,
}

enum Edited {
    Ignored,
    Changed,
    Send,
    SendNow,
    Copy(Excerpt),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    Step(Step),
    Ended(Result<(), String>),
}

#[derive(Debug, PartialEq, Eq)]
enum Said {
    You(String),
    Ran {
        id: String,
        command: String,
        denied: bool,
    },
    Agent(String),
    Wrong(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Works {
    Here(PathBuf),
    There { on: Destination, cwd: Option<Dir> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GeneralSession {
    session: SessionId,
    harness: CommandHarness,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReviewSession {
    Unstarted {
        context: String,
    },
    Started {
        session: SessionId,
        harness: Harness,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum AskMode {
    General {
        highlighted: String,
        pinned: Option<GeneralSession>,
        turned: Option<u64>,
    },
    Review(ReviewSession),
}

#[derive(Debug, Default)]
struct Talk {
    entries: VecDeque<Said>,
    version: u64,
    pushed: u64,
    evicted: u64,
    edited: u64,
}

impl Talk {
    fn push(&mut self, said: Said) {
        assert!(self.entries.len() <= TALK_MAX, "talk entries stay bounded");
        if self.entries.len() == TALK_MAX {
            self.entries.pop_front();
            self.evicted = self
                .evicted
                .checked_add(1)
                .expect("talk evictions do not wrap");
        }
        self.entries.push_back(said);
        self.pushed = self.pushed.checked_add(1).expect("talk pushes do not wrap");
        self.version = self
            .version
            .checked_add(1)
            .expect("talk versions do not wrap");
        assert!(self.entries.len() <= TALK_MAX, "talk entries stay bounded");
    }

    fn mark_denied(&mut self, id: &str) {
        let mut changed = false;
        for said in &mut self.entries {
            if let Said::Ran {
                id: ran, denied, ..
            } = said
                && ran == id
                && !*denied
            {
                *denied = true;
                changed = true;
            }
        }
        if changed {
            self.edited = self.edited.checked_add(1).expect("talk edits do not wrap");
            self.version = self
                .version
                .checked_add(1)
                .expect("talk versions do not wrap");
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn latest_reply(&self) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find_map(|said| match said {
                Said::Agent(text) if !text.is_empty() => Some(text.as_str()),
                Said::You(_) | Said::Ran { .. } | Said::Agent(_) | Said::Wrong(_) => None,
            })
            .or_else(|| {
                self.entries.iter().rev().find_map(|said| match said {
                    Said::Wrong(text) if !text.is_empty() => Some(text.as_str()),
                    Said::You(_) | Said::Ran { .. } | Said::Agent(_) | Said::Wrong(_) => None,
                })
            })
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn iter(&self) -> std::collections::vec_deque::Iter<'_, Said> {
        self.entries.iter()
    }

    const fn version(&self) -> u64 {
        self.version
    }

    const fn pushed(&self) -> u64 {
        self.pushed
    }

    const fn evicted(&self) -> u64 {
        self.evicted
    }

    const fn edited(&self) -> u64 {
        self.edited
    }
}

#[cfg(test)]
impl Extend<Said> for Talk {
    fn extend<T: IntoIterator<Item = Said>>(&mut self, iter: T) {
        for said in iter {
            self.push(said);
        }
    }
}

#[cfg(test)]
impl<const N: usize> PartialEq<[Said; N]> for Talk {
    fn eq(&self, other: &[Said; N]) -> bool {
        self.entries == *other
    }
}

#[derive(Debug, Default)]
struct Typed {
    field: Field<String>,
    version: u64,
}

impl Typed {
    fn new(initial: Option<&str>) -> Self {
        Self {
            field: Field::new(initial.unwrap_or("").to_owned()),
            version: 0,
        }
    }

    fn as_str(&self) -> &str {
        self.field.as_str()
    }

    fn caret(&self, inner: usize) -> Caret {
        self.field.caret(PROMPT, inner)
    }

    const fn version(&self) -> u64 {
        self.version
    }

    fn bump(&mut self) {
        self.version = self
            .version
            .checked_add(1)
            .expect("typed versions do not wrap");
    }

    fn step(&mut self, motion: fn(&mut Field<String>)) {
        motion(&mut self.field);
    }

    fn edit(&mut self, edit: impl FnOnce(&mut Field<String>) -> bool) {
        if edit(&mut self.field) {
            self.bump();
        }
    }

    fn take(&mut self) -> String {
        let taken = std::mem::take(&mut self.field).into_buffer();
        if !taken.is_empty() {
            self.bump();
        }
        taken
    }

    fn restore(&mut self, text: String) {
        let changed = self.as_str() != text;
        self.field = Field::new(text);
        if changed {
            self.bump();
        }
    }
}

#[derive(Debug)]
struct Prompt {
    words: String,
    marked: Marked,
}

#[derive(Debug, Default)]
struct Queue {
    items: VecDeque<Prompt>,
    version: u64,
}

impl Queue {
    fn bump(&mut self) {
        self.version = self
            .version
            .checked_add(1)
            .expect("queue versions do not wrap");
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn is_full(&self) -> bool {
        self.items.len() >= QUEUE_MAX
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    const fn version(&self) -> u64 {
        self.version
    }

    fn iter(&self) -> std::collections::vec_deque::Iter<'_, Prompt> {
        self.items.iter()
    }

    fn enqueue(&mut self, text: &str, marked: &Marked) -> bool {
        assert!(self.items.len() <= QUEUE_MAX, "queued prompts stay bounded");
        let trimmed = text.trim();
        if trimmed.is_empty() || self.is_full() {
            return false;
        }
        self.items.push_back(Prompt {
            words: trimmed.to_owned(),
            marked: marked.clone(),
        });
        self.bump();
        assert!(self.items.len() <= QUEUE_MAX, "queued prompts stay bounded");
        true
    }

    fn push_front(&mut self, prompt: Prompt) {
        assert!(
            self.items.len() < QUEUE_MAX,
            "restored prompt fits in queue"
        );
        self.items.push_front(prompt);
        self.bump();
    }

    fn pop_front(&mut self) -> Option<Prompt> {
        let item = self.items.pop_front()?;
        self.bump();
        Some(item)
    }

    fn pop_back(&mut self) -> Option<Prompt> {
        let item = self.items.pop_back()?;
        self.bump();
        Some(item)
    }

    fn clear(&mut self) -> bool {
        if self.items.is_empty() {
            return false;
        }
        self.items.clear();
        self.bump();
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BodyVersion {
    talk: u64,
    turning: bool,
    scroll: usize,
}

#[derive(Debug, Default)]
enum Selecting {
    #[default]
    Still,
    Pressed {
        from: Position,
        snapshot: Box<Snapshot>,
    },
    Sweeping {
        sweep: Sweep,
        snapshot: Box<Snapshot>,
    },
    Swept {
        sweep: Sweep,
        snapshot: Box<Snapshot>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    text: NonEmptyRect,
    first_line: usize,
    first: Line<'static>,
    rest: Vec<Line<'static>>,
    version: BodyVersion,
}

impl Snapshot {
    fn of_range(first_y: u16, last_y: u16, shown: &ShownBody) -> Snapshot {
        let text = shown.text();
        let area = text.rect();
        assert!(
            first_y >= area.y && last_y < area.bottom() && first_y <= last_y,
            "snapshot rows fall inside the drawn text"
        );
        let first_line = usize::from(first_y - area.y);
        let last_line = usize::from(last_y - area.y);
        let slice = &shown.page.lines()[first_line..=last_line];
        let (first, tail) = slice
            .split_first()
            .expect("an inclusive row range covers at least one line");
        Snapshot {
            text,
            first_line,
            first: first.clone(),
            rest: tail.to_vec(),
            version: shown.version(),
        }
    }

    fn of_row(y: u16, shown: &ShownBody) -> Snapshot {
        Snapshot::of_range(y, y, shown)
    }

    fn of(sweep: Sweep, shown: &ShownBody) -> Snapshot {
        let (first, last) = sweep.ends();
        Snapshot::of_range(first.y, last.y, shown)
    }

    fn keeps(&self, shown: &ShownBody) -> bool {
        if self.version != shown.version() {
            return false;
        }
        if self.text != shown.text() {
            return false;
        }
        let end = self.first_line + 1 + self.rest.len();
        let Some(lines) = shown.page.lines().get(self.first_line..end) else {
            return false;
        };
        let Some((first, rest)) = lines.split_first() else {
            return false;
        };
        first == &self.first && rest == self.rest.as_slice()
    }
}

#[derive(Debug)]
struct ShownBody {
    page: Page,
    key: BodyCacheKey,
}

impl ShownBody {
    fn new(page: Page, key: BodyCacheKey) -> Self {
        assert!(
            page.area().x() >= 1,
            "a shown ask body leaves room for its one-cell margin"
        );
        assert_eq!(
            page.lines().len(),
            usize::from(page.area().height().get()),
            "each shown row has a page line"
        );
        Self { page, key }
    }

    const fn text(&self) -> NonEmptyRect {
        self.page.area()
    }

    const fn key(&self) -> BodyCacheKey {
        self.key
    }

    const fn version(&self) -> BodyVersion {
        self.key.body_version()
    }

    fn hit(&self) -> Rect {
        let text = self.page.area();
        Rect::new(
            text.x() - 1,
            text.y(),
            text.width().get() + 1,
            text.height().get(),
        )
    }
}

#[derive(Debug, Default)]
enum DrawnAsk {
    #[default]
    Unshown,
    FooterOnly {
        footer_spots: Spots<KeyEvent>,
    },
    Shown {
        box_area: Rect,
        body: Box<ShownBody>,
        selecting: Selecting,
        footer_spots: Spots<KeyEvent>,
    },
}

#[derive(Clone, Debug)]
struct RowCut {
    column: usize,
    took: String,
}

#[derive(Clone, Debug)]
struct BodyRow {
    line: Line<'static>,
    join: Option<Join>,
    cut: Option<RowCut>,
    spinner: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Viewport {
    #[default]
    Fixed,
    Scrollable {
        scroll_max: NonZeroUsize,
        page_rows: NonZeroUsize,
    },
}

impl Viewport {
    const fn scroll_max(self) -> usize {
        match self {
            Viewport::Fixed => 0,
            Viewport::Scrollable { scroll_max, .. } => scroll_max.get(),
        }
    }

    const fn page_rows(self) -> usize {
        match self {
            Viewport::Fixed => 1,
            Viewport::Scrollable { page_rows, .. } => page_rows.get(),
        }
    }

    const fn scrollable(self) -> bool {
        matches!(self, Viewport::Scrollable { .. })
    }
}

struct WindowedBody {
    rows: Vec<BodyRow>,
    kept_spinner: bool,
    viewport: Viewport,
}

fn top_cue_text(hidden: NonZeroUsize) -> String {
    let hidden = hidden.get();
    let unit = if hidden == 1 { "line" } else { "lines" };
    format!("↑ {hidden} {unit} above")
}

fn bottom_cue_text(hidden: NonZeroUsize) -> String {
    let hidden = hidden.get();
    let unit = if hidden == 1 { "line" } else { "lines" };
    format!("↓ {hidden} {unit} below")
}

fn overflow_cue_row(text: &str, inner: usize) -> BodyRow {
    assert!(!text.is_empty(), "overflow cue text is non-empty");
    let shown = if inner <= 1 {
        " ".to_owned()
    } else {
        format!(" {}", sidebar::cut(text, inner - 1))
    };
    assert!(
        shown.starts_with(' '),
        "overflow cue row preserves the one-cell margin"
    );
    BodyRow {
        line: Line::styled(shown, Style::new().fg(moonlight::MUTE)),
        join: None,
        cut: None,
        spinner: false,
    }
}

fn window_body(
    talk_rows: &[BodyRow],
    tail_rows: Vec<BodyRow>,
    inner: usize,
    rows_max: usize,
    scroll: usize,
) -> (WindowedBody, usize) {
    let total = talk_rows.len() + tail_rows.len();
    let (rows, viewport, clamped) = if rows_max == 0 {
        (Vec::new(), Viewport::Fixed, 0)
    } else if total <= rows_max {
        let mut rows = Vec::with_capacity(total);
        rows.extend(talk_rows.iter().cloned());
        rows.extend(tail_rows);
        (rows, Viewport::Fixed, 0)
    } else if tail_rows.len() >= rows_max {
        let kept = rows_max - 1;
        let drained_tail = tail_rows.len() - kept;
        let hidden_above = NonZeroUsize::new(talk_rows.len() + drained_tail)
            .expect("overflowing tail hides at least one line above");
        let mut rows = Vec::with_capacity(rows_max);
        rows.push(overflow_cue_row(&top_cue_text(hidden_above), inner));
        rows.extend(tail_rows.into_iter().skip(drained_tail));
        if let Some(first_kept) = rows.get_mut(1) {
            first_kept.join = None;
        }
        (rows, Viewport::Fixed, 0)
    } else {
        let talk_budget = rows_max - tail_rows.len();
        let talk_len = talk_rows.len();
        assert!(
            talk_budget >= 1,
            "room remains above tail when tail is shorter than rows_max"
        );
        assert!(
            talk_len > talk_budget,
            "overflowing body with room above tail overflows talk rows"
        );
        let mut rows = Vec::with_capacity(rows_max);
        let (clamped, viewport) = if talk_budget == 1 {
            let hidden =
                NonZeroUsize::new(talk_len).expect("overflowing talk has at least one row");
            rows.push(overflow_cue_row(&top_cue_text(hidden), inner));
            (0, Viewport::Fixed)
        } else if talk_budget == 2 {
            let scroll_max = NonZeroUsize::new(talk_len - 1)
                .expect("talk overflowing two rows has positive scroll max");
            let clamped = scroll.min(scroll_max.get());
            let below = clamped;
            let visible_index = talk_len - 1 - below;
            let above = visible_index;
            assert_eq!(above + 1 + below, talk_len);
            match NonZeroUsize::new(below) {
                None => {
                    let above = NonZeroUsize::new(above)
                        .expect("bottom view of overflowing talk hides lines above");
                    rows.push(overflow_cue_row(&top_cue_text(above), inner));
                    let mut row = talk_rows[visible_index].clone();
                    row.join = None;
                    rows.push(row);
                }
                Some(below) => match NonZeroUsize::new(above) {
                    None => {
                        rows.push(talk_rows[0].clone());
                        rows.push(overflow_cue_row(&bottom_cue_text(below), inner));
                    }
                    Some(above) => {
                        rows.push(overflow_cue_row(&format!("↑ {above} · ↓ {below}"), inner));
                        let mut row = talk_rows[visible_index].clone();
                        row.join = None;
                        rows.push(row);
                    }
                },
            }
            (
                clamped,
                Viewport::Scrollable {
                    scroll_max,
                    page_rows: NonZeroUsize::MIN,
                },
            )
        } else {
            let scroll_max = NonZeroUsize::new(talk_len - (talk_budget - 1))
                .expect("overflowing talk has positive scroll max");
            let page_rows = NonZeroUsize::new(talk_budget - 2)
                .expect("budget of at least three rows has positive page size");
            let clamped = scroll.min(scroll_max.get());
            let end = talk_len - clamped;
            match NonZeroUsize::new(clamped) {
                None => {
                    let start = NonZeroUsize::new(talk_len - (talk_budget - 1))
                        .expect("bottom view of overflowing talk hides lines above");
                    rows.push(overflow_cue_row(&top_cue_text(start), inner));
                    rows.extend(talk_rows[start.get()..talk_len].iter().cloned());
                    if let Some(first_kept) = rows.get_mut(1) {
                        first_kept.join = None;
                    }
                }
                Some(below) if below == scroll_max => {
                    assert_eq!(end, talk_budget - 1);
                    rows.extend(talk_rows[..end].iter().cloned());
                    rows.push(overflow_cue_row(&bottom_cue_text(below), inner));
                }
                Some(below) => {
                    let start = NonZeroUsize::new(end - page_rows.get())
                        .expect("middle viewport hides at least one line above");
                    assert_eq!(start.get() + page_rows.get() + below.get(), talk_len);
                    rows.push(overflow_cue_row(&top_cue_text(start), inner));
                    rows.extend(talk_rows[start.get()..end].iter().cloned());
                    if let Some(first_kept) = rows.get_mut(1) {
                        first_kept.join = None;
                    }
                    rows.push(overflow_cue_row(&bottom_cue_text(below), inner));
                }
            }
            (
                clamped,
                Viewport::Scrollable {
                    scroll_max,
                    page_rows,
                },
            )
        };
        rows.extend(tail_rows);
        (rows, viewport, clamped)
    };
    assert!(rows.len() <= rows_max, "windowed body fits its row budget");
    if rows_max > 0 && total > rows_max {
        assert_eq!(
            rows.len(),
            rows_max,
            "overflowing body fills its row budget"
        );
    }
    assert!(
        clamped <= viewport.scroll_max(),
        "clamped scroll stays within viewport limit"
    );
    assert!(
        rows.first().is_none_or(|row| row.join.is_none()),
        "the first visible body row never joins upward"
    );
    let kept_spinner = rows.iter().any(|row| row.spinner);
    (
        WindowedBody {
            rows,
            kept_spinner,
            viewport,
        },
        clamped,
    )
}

fn page_from_rows(rows: &[BodyRow], text: NonEmptyRect) -> Page {
    assert_eq!(
        rows.len(),
        usize::from(text.height().get()),
        "each body row has a line"
    );
    let mut lines = Vec::with_capacity(rows.len());
    let mut joins = BTreeMap::new();
    let mut cuts = Spots::default();
    for (line_index, row) in rows.iter().enumerate() {
        lines.push(unpad(row.line.clone()));
        if let Some(join) = row.join {
            joins.insert(line_index, Continuation { join, indent: 0 });
        }
        if let Some(cut) = &row.cut {
            cuts.add(line_index, cut.column..cut.column + 1, cut.took.clone());
        }
    }
    Page::new(text, lines, joins, cuts)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TalkCacheKey {
    talk_version: u64,
    inner: usize,
}

#[derive(Debug)]
struct TalkCache {
    key: TalkCacheKey,
    pushed: u64,
    evicted: u64,
    edited: u64,
    entries_len: usize,
    rows: Vec<BodyRow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurningTail {
    harness: Harness,
    read_once_written: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurningTailKey {
    harness: Harness,
    read_once_written: bool,
    frame: SpinnerFrame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BodyTailKey {
    turning: Option<TurningTailKey>,
    queue_version: u64,
    typed_version: u64,
    rows_below: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BodyCacheKey {
    talk_version: u64,
    tail: BodyTailKey,
    inner: usize,
    rows_max: usize,
    scroll: usize,
}

impl BodyCacheKey {
    const fn body_version(self) -> BodyVersion {
        BodyVersion {
            talk: self.talk_version,
            turning: self.tail.turning.is_some(),
            scroll: self.scroll,
        }
    }
}

#[derive(Debug)]
struct BodyCache {
    key: BodyCacheKey,
    rows: Vec<BodyRow>,
    kept_spinner: bool,
    viewport: Viewport,
}

impl BodyCache {
    const fn scrollable(&self) -> bool {
        self.viewport.scrollable()
    }
}

#[derive(Clone, Copy, Debug)]
struct PromptTail {
    caret: Caret,
    rows_below: usize,
}

#[derive(Clone, Copy, Debug)]
struct Tail {
    turning: Option<TurningTail>,
    prompt: Option<PromptTail>,
}

impl Tail {
    fn of(
        turn: Option<&ActiveTurn>,
        talk: &Talk,
        queue: &Queue,
        typed: &Typed,
        inner: usize,
        rows_max: usize,
    ) -> Tail {
        let turning = turn.map(|turn| TurningTail {
            harness: turn.harness,
            read_once_written: turn.read_once_written,
        });
        let show_prompt = turning.is_none() || !typed.as_str().is_empty() || !queue.is_empty();
        let prompt = show_prompt.then(|| {
            let caret = typed.caret(inner);
            let from_top =
                caret.row == 0 && talk.is_empty() && turning.is_none() && queue.is_empty();
            let mark_rows = usize::from(!from_top);
            let room = rows_max.saturating_sub(mark_rows).max(1);
            PromptTail {
                caret,
                rows_below: (caret.rows - caret.row).saturating_sub(room),
            }
        });
        Tail { turning, prompt }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LayoutStats {
    talk_wraps: usize,
    body_rebuilds: usize,
    page_rebuilds: usize,
}

#[derive(Debug, Default)]
struct LayoutCache {
    talk: Option<TalkCache>,
    body: Option<BodyCache>,
    #[cfg(test)]
    stats: LayoutStats,
}

impl LayoutCache {
    #[expect(
        clippy::too_many_arguments,
        reason = "prepare_body caches layout from borrowed ask state and viewport dimensions"
    )]
    fn prepare_body(
        &mut self,
        talk: &Talk,
        queue: &Queue,
        typed: &Typed,
        tail: Tail,
        inner: usize,
        rows_max: usize,
        scroll: &mut usize,
        wall: SystemTime,
    ) -> &BodyCache {
        let tail = BodyTailKey {
            turning: tail.turning.map(|turning| TurningTailKey {
                harness: turning.harness,
                read_once_written: turning.read_once_written,
                frame: sidebar::frame(wall),
            }),
            queue_version: queue.version(),
            typed_version: typed.version(),
            rows_below: tail.prompt.map(|prompt| prompt.rows_below),
        };
        let talk_version = talk.version();
        let reuse = self.body.as_ref().is_some_and(|cached| {
            cached.key.talk_version == talk_version
                && cached.key.tail == tail
                && cached.key.inner == inner
                && cached.key.rows_max == rows_max
                && (*scroll).min(cached.viewport.scroll_max()) == cached.key.scroll
        });
        if reuse {
            let cached = self.body.as_ref().expect("reused body cache is present");
            *scroll = cached.key.scroll;
            assert!(
                cached.key.scroll <= cached.viewport.scroll_max(),
                "reused scroll stays within viewport limit"
            );
            return cached;
        }
        let (windowed, clamped) = if rows_max == 0 {
            window_body(&[], Vec::new(), inner, 0, 0)
        } else {
            let dim = Style::new().fg(moonlight::MUTE);
            let yours = Style::new().fg(ACCENT);
            let (talk_rows, added_rows) = cached_talk_rows(
                &mut self.talk,
                #[cfg(test)]
                &mut self.stats,
                talk,
                inner,
                dim,
                yours,
            );
            if *scroll > 0 && added_rows > 0 {
                *scroll = scroll.saturating_add(added_rows);
            }
            let tail_rows = build_tail(talk, queue, typed, tail, inner, dim, yours);
            window_body(talk_rows, tail_rows, inner, rows_max, *scroll)
        };
        *scroll = clamped;
        let key = BodyCacheKey {
            talk_version,
            tail,
            inner,
            rows_max,
            scroll: clamped,
        };
        #[cfg(test)]
        {
            self.stats.body_rebuilds += 1;
        }
        let cached = self.body.insert(BodyCache {
            key,
            rows: windowed.rows,
            kept_spinner: windowed.kept_spinner,
            viewport: windowed.viewport,
        });
        assert!(
            cached.rows.len() <= rows_max,
            "cached ask body fits its row budget"
        );
        assert_eq!(*scroll, cached.key.scroll, "scroll matches cached body key");
        assert!(
            cached.key.scroll <= cached.viewport.scroll_max(),
            "cached scroll stays within viewport limit"
        );
        cached
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AskId(NonZeroU64);

impl AskId {
    #[must_use]
    pub fn next(previous: Option<AskId>) -> AskId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("ask ids do not wrap"),
        };
        AskId(id)
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> AskId {
        AskId(NonZeroU64::new(number).expect("test ask id is non-zero"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TurnId(NonZeroU64);

impl TurnId {
    #[must_use]
    pub fn next(previous: Option<TurnId>) -> TurnId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("ask turn ids do not wrap"),
        };
        TurnId(id)
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> TurnId {
        TurnId(NonZeroU64::new(number).expect("test ask turn id is non-zero"))
    }
}

#[derive(Debug)]
struct ActiveTurn {
    id: TurnId,
    harness: Harness,
    turn_key: Option<u64>,
    read_once_written: bool,
    said: Option<Excerpt>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Readable {
    #[default]
    Nothing,
    Unread(Excerpt),
    Read,
}

#[derive(Debug)]
pub struct Pending {
    number: AskId,
    turn: TurnId,
    on: Machine,
    asked: Asked,
}

impl Pending {
    #[must_use]
    pub fn number(&self) -> AskId {
        self.number
    }

    #[must_use]
    pub fn turn(&self) -> TurnId {
        self.turn
    }

    #[cfg(test)]
    pub fn asked(&self) -> &Asked {
        &self.asked
    }
}

pub fn start(pending: Pending, luned: &Path, events: &Events) -> Result<Asking, jobs::Busy> {
    let slot = jobs::try_slot()?;
    let Pending {
        number,
        turn,
        on,
        asked,
    } = pending;
    let luned = luned.to_owned();
    let to_loop = events.to_loop();
    Ok(Asking::on_slot_due(
        slot,
        events,
        move |ended: Result<Result<(), String>, String>| {
            let ended = ended
                .and_then(|ended| ended)
                .map_err(|why| format!("ask: {why}"));
            Event::Heard {
                number,
                turn,
                heard: Heard::Ended(ended),
            }
        },
        move |wanted, due| {
            let hear = |step| {
                to_loop.deliver(Event::Heard {
                    number,
                    turn,
                    heard: Heard::Step(step),
                });
            };
            let ended = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => luned.talk(&asked, wanted, &hear),
                Err(why) => Some(Err(why)),
            };
            if let Some(ended) = ended {
                due.pay(Ok(ended));
            }
        },
    ))
}

#[derive(Debug)]
pub struct Ask {
    number: AskId,
    works: Works,
    mode: AskMode,
    turn: Option<ActiveTurn>,
    talk: Talk,
    queue: Queue,
    typed: Typed,
    readable: Readable,
    discard: DiscardGuard,
    scroll: usize,
    layout: Option<Box<LayoutCache>>,
    drawn: DrawnAsk,
}

impl Ask {
    pub fn new(number: AskId, context: &Context, dir: &Path) -> Self {
        let works = match context.machine() {
            Machine::Local => {
                let cwd = context.cwd().map(|cwd| PathBuf::from(cwd.as_str()));
                Works::Here(cwd.unwrap_or_else(|| dir.to_owned()))
            }
            Machine::Remote(on) => Works::There {
                on: on.clone(),
                cwd: context.cwd().cloned(),
            },
        };
        Ask {
            number,
            works,
            mode: AskMode::General {
                highlighted: highlighted(context),
                pinned: None,
                turned: None,
            },
            turn: None,
            talk: Talk::default(),
            queue: Queue::default(),
            typed: Typed::default(),
            readable: Readable::Nothing,
            discard: DiscardGuard::new(),
            scroll: 0,
            layout: None,
            drawn: DrawnAsk::Unshown,
        }
    }

    pub fn homed(number: AskId, on: &Machine, dir: &Dir, project: &str) -> Self {
        let works = match on {
            Machine::Local => Works::Here(PathBuf::from(dir.as_str())),
            Machine::Remote(on) => Works::There {
                on: on.clone(),
                cwd: Some(dir.clone()),
            },
        };
        let dir = dir.as_str();
        let highlighted = format!(
            "The user asks from the work view of project {project}, in {dir}, which lists the \
             project's open issues and pull requests on GitHub: \"this project\" means it, and \
             you run in its folder."
        );
        Ask {
            number,
            works,
            mode: AskMode::General {
                highlighted,
                pinned: None,
                turned: None,
            },
            turn: None,
            talk: Talk::default(),
            queue: Queue::default(),
            typed: Typed::default(),
            readable: Readable::Nothing,
            discard: DiscardGuard::new(),
            scroll: 0,
            layout: None,
            drawn: DrawnAsk::Unshown,
        }
    }

    pub fn reviewed(
        number: AskId,
        on: &Machine,
        dir: &Dir,
        excerpt: &SelectionExcerpt,
        initial: Option<&str>,
    ) -> Self {
        let works = match on {
            Machine::Local => Works::Here(PathBuf::from(dir.as_str())),
            Machine::Remote(on) => Works::There {
                on: on.clone(),
                cwd: Some(dir.clone()),
            },
        };
        let safe_path = xml_attr(&plain(excerpt.path().as_str()));
        let context = match excerpt.body() {
            ExcerptBody::Selected {
                lines,
                snippet,
                enclosing_hunks,
            } => {
                let range = if lines.start() == lines.end() {
                    format!("{}:{}", excerpt.path(), lines.start())
                } else {
                    format!("{}:{}-{}", excerpt.path(), lines.start(), lines.end())
                };
                let safe_range = xml_attr(&plain(&range));
                let excerpt_fence = backtick_fence(snippet.as_str());
                let excerpt_block = format!(
                    "<untrusted-diff-excerpt location=\"{safe_range}\">\n{excerpt_fence}patch\n{}\n{excerpt_fence}\n</untrusted-diff-excerpt>",
                    snippet.as_str()
                );
                match enclosing_hunks {
                    Some(enclosing) => {
                        let hunk_fence = backtick_fence(enclosing.as_str());
                        format!(
                            "<untrusted-diff-hunk path=\"{safe_path}\">\n{hunk_fence}patch\n{}\n{hunk_fence}\n</untrusted-diff-hunk>\n\n{excerpt_block}",
                            enclosing.as_str()
                        )
                    }
                    None => excerpt_block,
                }
            }
            ExcerptBody::Expanded(snippet) => {
                let excerpt_fence = backtick_fence(snippet.as_str());
                format!(
                    "<untrusted-diff-excerpt location=\"{safe_path}\">\n{excerpt_fence}patch\n{}\n{excerpt_fence}\n</untrusted-diff-excerpt>",
                    snippet.as_str()
                )
            }
        };
        Ask {
            number,
            works,
            mode: AskMode::Review(ReviewSession::Unstarted { context }),
            turn: None,
            talk: Talk::default(),
            queue: Queue::default(),
            typed: Typed::new(initial),
            readable: Readable::Nothing,
            discard: DiscardGuard::new(),
            scroll: 0,
            layout: None,
            drawn: DrawnAsk::Unshown,
        }
    }

    pub fn rehome(&mut self, on: &Machine, dir: &Dir, project: &str) {
        if self.turn.is_some() {
            return;
        }
        let AskMode::General {
            highlighted: current_highlighted,
            pinned: None,
            ..
        } = &mut self.mode
        else {
            return;
        };
        let Ask {
            works,
            mode: AskMode::General { highlighted, .. },
            ..
        } = Ask::homed(self.number, on, dir, project)
        else {
            unreachable!("Ask::homed always constructs AskMode::General");
        };
        self.works = works;
        *current_highlighted = highlighted;
    }

    pub fn number(&self) -> AskId {
        self.number
    }

    pub fn latest_reply(&self) -> Option<Excerpt> {
        self.talk
            .latest_reply()
            .and_then(|text| Excerpt::of(text.to_owned()))
    }

    pub fn has_reply(&self) -> bool {
        self.talk.latest_reply().is_some()
    }

    pub fn offers_read_aloud(&self) -> bool {
        match (&self.turn, &self.readable) {
            (Some(turn), _) => !turn.read_once_written,
            (None, Readable::Unread(_)) => true,
            (None, Readable::Nothing | Readable::Read) => false,
        }
    }

    pub fn clear_confirm_discard(&mut self) -> bool {
        self.discard.disarm()
    }

    pub fn read_aloud(&mut self) -> ReadAloud {
        self.discard.disarm();
        if let Some(turn) = &mut self.turn {
            if turn.read_once_written {
                return ReadAloud::AskedBefore;
            }
            turn.read_once_written = true;
            return ReadAloud::OnceWritten;
        }
        match std::mem::replace(&mut self.readable, Readable::Read) {
            Readable::Unread(reply) => ReadAloud::Now((*reply).to_owned()),
            Readable::Read => ReadAloud::AskedBefore,
            Readable::Nothing => {
                self.readable = Readable::Nothing;
                ReadAloud::Nothing
            }
        }
    }

    fn set_unread(&mut self, text: String) {
        if let Some(excerpt) = Excerpt::of(text) {
            self.readable = Readable::Unread(excerpt);
        }
    }

    fn scroll_limit(&self) -> Option<usize> {
        let body = self.layout.as_deref()?.body.as_ref()?;
        if body.key.talk_version != self.talk.version() {
            return None;
        }
        let same_turning = match (&self.turn, body.key.tail.turning) {
            (Some(turn), Some(turning)) => {
                turn.harness == turning.harness
                    && turn.read_once_written == turning.read_once_written
            }
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        let same_tail = same_turning
            && body.key.tail.queue_version == self.queue.version()
            && body.key.tail.typed_version == self.typed.version();
        same_tail.then_some(body.viewport.scroll_max())
    }

    fn page_step(&self) -> usize {
        self.layout
            .as_deref()
            .and_then(|layout| layout.body.as_ref())
            .map_or(1, |body| body.viewport.page_rows())
    }

    fn scroll_up(&mut self, lines: usize) {
        let next = match self.scroll_limit() {
            Some(scroll_max) => self.scroll.saturating_add(lines).min(scroll_max),
            None => self.scroll.saturating_add(lines),
        };
        if next != self.scroll {
            self.scroll = next;
            self.clear_selection();
        }
    }

    fn scroll_down(&mut self, lines: usize) {
        let next = self.scroll.saturating_sub(lines);
        if next != self.scroll {
            self.scroll = next;
            self.clear_selection();
        }
    }

    pub fn scroll(&mut self, by: isize) {
        if by < 0 {
            self.scroll_up(by.unsigned_abs());
        } else if by > 0 {
            self.scroll_down(by.unsigned_abs());
        }
    }

    fn reset_scroll(&mut self) {
        if self.scroll != 0 {
            self.scroll = 0;
            self.clear_selection();
        }
    }

    #[cfg(test)]
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }

    fn clear_queue(&mut self) -> bool {
        if !self.queue.clear() {
            return false;
        }
        self.reset_scroll();
        self.clear_selection();
        true
    }

    fn edit_newest_queued(&mut self, marked: &Marked) -> bool {
        let Some(newest) = self.queue.pop_back() else {
            return false;
        };
        let current = self.typed.take();
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            let queued = self.queue.enqueue(trimmed, marked);
            assert!(queued, "swapping draft into queue fits after pop");
        }
        self.typed.restore(newest.words);
        self.reset_scroll();
        self.clear_selection();
        true
    }

    fn enqueue_draft(&mut self, marked: &Marked) -> bool {
        if self.typed.as_str().trim().is_empty() || self.queue.is_full() {
            return false;
        }
        let words = self.typed.take();
        let queued = self.queue.enqueue(&words, marked);
        assert!(queued, "non-empty draft enqueues when queue has room");
        self.reset_scroll();
        self.clear_selection();
        true
    }

    fn edit_key(&mut self, key: &PressedKey, marked: &Marked) -> Edited {
        if key.is_press() && key.chord() == COPY_KEY {
            return self.latest_reply().map_or(Edited::Ignored, Edited::Copy);
        }
        let bare = key.modifiers().is_empty();
        let shift_or_bare = key.modifiers().difference(KeyModifiers::SHIFT).is_empty();
        let control = key.modifiers() == KeyModifiers::CONTROL;
        let alt = key.modifiers() == KeyModifiers::ALT;
        if key.is_press() && alt {
            match key.code() {
                KeyCode::Up if self.edit_newest_queued(marked) => return Edited::Changed,
                KeyCode::Backspace | KeyCode::Delete if self.queue.pop_back().is_some() => {
                    self.reset_scroll();
                    self.clear_selection();
                    return Edited::Changed;
                }
                KeyCode::Char('x') if self.clear_queue() => return Edited::Changed,
                KeyCode::Enter if !self.queue.is_empty() => {
                    self.reset_scroll();
                    self.clear_selection();
                    return Edited::SendNow;
                }
                _ => {}
            }
        }
        match key.code() {
            KeyCode::Enter
                if shift_or_bare && key.is_press() && !self.typed.as_str().trim().is_empty() =>
            {
                if self.turning() {
                    if self.enqueue_draft(marked) {
                        Edited::Changed
                    } else {
                        Edited::Ignored
                    }
                } else {
                    self.reset_scroll();
                    self.clear_selection();
                    Edited::Send
                }
            }
            KeyCode::Backspace if shift_or_bare => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.edit(Field::backspace);
                Edited::Changed
            }
            KeyCode::Delete if bare => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.edit(Field::delete);
                Edited::Changed
            }
            KeyCode::Left if bare => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.step(Field::move_left);
                Edited::Changed
            }
            KeyCode::Right if bare => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.step(Field::move_right);
                Edited::Changed
            }
            KeyCode::Home if bare => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.step(Field::move_home);
                Edited::Changed
            }
            KeyCode::End if bare => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.step(Field::move_end);
                Edited::Changed
            }
            KeyCode::Char('a') if control => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.step(Field::move_home);
                Edited::Changed
            }
            KeyCode::Char('e') if control => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.step(Field::move_end);
                Edited::Changed
            }
            KeyCode::Char('u') if control => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.edit(Field::delete_to_line_start);
                Edited::Changed
            }
            KeyCode::Char('w') if control => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.edit(Field::delete_prev_word);
                Edited::Changed
            }
            KeyCode::Char(c) if shift_or_bare && !c.is_control() => {
                self.reset_scroll();
                self.clear_selection();
                self.typed.edit(|field| field.insert_char(c));
                Edited::Changed
            }
            _ => Edited::Ignored,
        }
    }

    fn switches_agent(&self) -> bool {
        !self.turning() && matches!(&self.mode, AskMode::General { pinned: None, .. })
    }

    pub fn key(&mut self, key: &PressedKey) -> Keyed {
        let bare = key.modifiers().is_empty();
        let control = key.modifiers() == KeyModifiers::CONTROL;
        let kind = key.event().kind;
        assert_ne!(
            kind,
            KeyEventKind::Release,
            "PressedKey never carries key release events"
        );
        if key.is_press() && key.code() == KeyCode::Char('c') && control {
            self.clear_selection();
            self.discard.disarm();
            return Keyed::Dismiss;
        }
        if key.code() == KeyCode::Esc && bare {
            if key.is_press() {
                self.clear_selection();
            }
            let has_unsent = !self.typed.as_str().is_empty() || !self.queue.is_empty();
            return match self.discard.on_esc(kind, has_unsent) {
                DiscardOutcome::Close => Keyed::Dismiss,
                DiscardOutcome::Ignore | DiscardOutcome::Armed => Keyed::Nothing,
            };
        }
        self.discard.on_non_esc(kind);
        if bare {
            match key.code() {
                KeyCode::Up => {
                    self.scroll_up(1);
                    return Keyed::Nothing;
                }
                KeyCode::Down => {
                    self.scroll_down(1);
                    return Keyed::Nothing;
                }
                KeyCode::PageUp => {
                    self.scroll_up(self.page_step());
                    return Keyed::Nothing;
                }
                KeyCode::PageDown => {
                    self.scroll_down(self.page_step());
                    return Keyed::Nothing;
                }
                _ => {}
            }
        }
        if key.is_press() && key.code() == KeyCode::Tab && bare && self.switches_agent() {
            self.clear_selection();
            return Keyed::SwitchAgent;
        }
        match self.edit_key(key, &Marked::default()) {
            Edited::Send => Keyed::Send,
            Edited::SendNow => Keyed::SendNow,
            Edited::Copy(excerpt) => Keyed::Copy(excerpt),
            Edited::Changed | Edited::Ignored => Keyed::Nothing,
        }
    }

    pub fn key_docked(&mut self, key: &PressedKey, marked: &Marked) -> DockedKeyed {
        if key.is_press()
            && key.code() == KeyCode::Char('c')
            && key.modifiers() == KeyModifiers::CONTROL
        {
            self.discard.disarm();
            return DockedKeyed::Interrupt;
        }
        self.discard.on_non_esc(key.event().kind);
        let bare = key.modifiers().is_empty();
        let shift = key.modifiers() == KeyModifiers::SHIFT;
        match key.code() {
            KeyCode::Up if shift => {
                self.scroll_up(1);
                return DockedKeyed::Changed;
            }
            KeyCode::Down if shift => {
                self.scroll_down(1);
                return DockedKeyed::Changed;
            }
            KeyCode::PageUp if bare => {
                self.scroll_up(self.page_step());
                return DockedKeyed::Changed;
            }
            KeyCode::PageDown if bare => {
                self.scroll_down(self.page_step());
                return DockedKeyed::Changed;
            }
            _ => {}
        }
        match self.edit_key(key, marked) {
            Edited::Ignored => DockedKeyed::Ignored,
            Edited::Changed => DockedKeyed::Changed,
            Edited::Send => DockedKeyed::Send,
            Edited::SendNow => DockedKeyed::SendNow,
            Edited::Copy(excerpt) => DockedKeyed::Copy(excerpt),
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.clear_selection();
        self.discard.disarm();
        self.reset_scroll();
        self.typed.edit(|field| field.insert_str(&plain(text)));
    }

    pub fn dictated(&mut self, text: &str) {
        self.clear_selection();
        self.discard.disarm();
        self.reset_scroll();
        self.typed.edit(|field| field.insert_dictated(&plain(text)));
    }

    pub fn prepare_turn(
        &mut self,
        turns: &mut Option<TurnId>,
        marked: Marked,
        picked: Harness,
    ) -> Option<Pending> {
        self.discard.disarm();
        if self.turning() {
            let _ = self.enqueue_draft(&marked);
            return None;
        }
        let words = self.typed.take().trim().to_owned();
        if words.is_empty() {
            return None;
        }
        match self.start_turn(Prompt { words, marked }, turns, picked) {
            Ok(pending) => pending,
            Err(unsent) => {
                self.typed.restore(unsent.words);
                None
            }
        }
    }

    pub fn prepare_queued_turn(
        &mut self,
        turns: &mut Option<TurnId>,
        picked: Harness,
    ) -> Option<Pending> {
        if self.turning() {
            return None;
        }
        let prompt = self.queue.pop_front()?;
        self.discard.disarm();
        match self.start_turn(prompt, turns, picked) {
            Ok(pending) => pending,
            Err(unsent) => {
                self.queue.push_front(unsent);
                None
            }
        }
    }

    pub fn send_now(
        &mut self,
        asks: &mut Option<AskId>,
        turns: &mut Option<TurnId>,
        picked: Harness,
    ) -> (Option<TurnId>, Option<Pending>) {
        let cancel = self.stop_turn(asks);
        assert!(!self.turning(), "sending now leaves no earlier turn");
        (cancel, self.prepare_queued_turn(turns, picked))
    }

    fn start_turn(
        &mut self,
        prompt: Prompt,
        turns: &mut Option<TurnId>,
        picked: Harness,
    ) -> Result<Option<Pending>, Prompt> {
        assert!(!self.turning(), "one turn runs at a time");
        assert!(!prompt.words.is_empty(), "a turn asks something");
        self.reset_scroll();
        self.clear_selection();
        let (on, cwd) = match &self.works {
            Works::Here(cwd) => (Machine::Local, Some(cwd.clone())),
            Works::There { on, cwd } => {
                let cwd = cwd.as_ref().map(|cwd| PathBuf::from(cwd.as_str()));
                (Machine::Remote(on.clone()), cwd)
            }
        };
        let (asked, runner, next_turn) = match &self.mode {
            AskMode::General {
                highlighted,
                pinned,
                turned,
            } => {
                let harness = match pinned.as_ref() {
                    Some(pinned) => pinned.harness,
                    None => match CommandHarness::from_picked(picked) {
                        Ok(harness) => harness,
                        Err(why) => {
                            let wrong = format!("ask: {why}");
                            self.talk.push(Said::Wrong(wrong.clone()));
                            self.set_unread(wrong);
                            return Err(prompt);
                        }
                    },
                };
                let turn = Turn::after(*turned);
                let asked = Asked::general(
                    cwd,
                    &prompt.words,
                    pinned.as_ref().map(|pinned| pinned.session.clone()),
                    highlighted.clone(),
                    turn,
                    harness,
                    prompt.marked,
                );
                (asked, harness.harness(), Some(turn.key()))
            }
            AskMode::Review(ReviewSession::Unstarted { context }) => (
                Asked::review_start(cwd, context, &prompt.words, picked),
                picked,
                None,
            ),
            AskMode::Review(ReviewSession::Started { session, harness }) => (
                Asked::review_follow_up(cwd, session.clone(), &prompt.words, *harness),
                *harness,
                None,
            ),
        };
        self.talk.push(Said::You(prompt.words));
        let asked = match asked {
            Ok(asked) => asked,
            Err(why) => {
                let wrong = format!("ask: {why}");
                self.talk.push(Said::Wrong(wrong.clone()));
                self.set_unread(wrong);
                return Ok(None);
            }
        };
        let turn = TurnId::next(*turns);
        *turns = Some(turn);
        self.turn = Some(ActiveTurn {
            id: turn,
            harness: runner,
            turn_key: next_turn,
            read_once_written: false,
            said: None,
        });
        assert!(self.turning(), "preparing a turn marks the ask as turning");
        Ok(Some(Pending {
            number: self.number,
            turn,
            on,
            asked,
        }))
    }

    pub fn heard_then_next(
        &mut self,
        turn: TurnId,
        heard: Heard,
        turns: &mut Option<TurnId>,
        picked: Harness,
    ) -> (Option<String>, Option<Pending>) {
        let drains = self.turning_turn() == Some(turn) && matches!(heard, Heard::Ended(Ok(())));
        let read = self.heard(turn, heard);
        let next = drains
            .then(|| self.prepare_queued_turn(turns, picked))
            .flatten();
        (read, next)
    }

    pub fn heard(&mut self, turn: TurnId, heard: Heard) -> Option<String> {
        if self.turning_turn() != Some(turn) {
            return None;
        }
        match heard {
            Heard::Step(Step::Session { id, runner }) => {
                let turn = self.turn.as_mut()?;
                match &mut self.mode {
                    AskMode::General { pinned, .. } => {
                        let harness = match CommandHarness::from_picked(runner) {
                            Ok(harness) => harness,
                            Err(why) => {
                                self.talk.push(Said::Wrong(format!(
                                    "ask: this session is not kept: {why}"
                                )));
                                return None;
                            }
                        };
                        turn.harness = harness.harness();
                        *pinned = Some(GeneralSession {
                            session: id,
                            harness,
                        });
                    }
                    AskMode::Review(review) => {
                        turn.harness = runner;
                        *review = ReviewSession::Started {
                            session: id,
                            harness: runner,
                        };
                    }
                }
                None
            }
            Heard::Step(Step::Ran { id, command }) => {
                self.talk.push(Said::Ran {
                    id,
                    command,
                    denied: false,
                });
                None
            }
            Heard::Step(Step::Denied(id)) => {
                self.talk.mark_denied(&id);
                None
            }
            Heard::Step(Step::Said(said)) => {
                if let Some(excerpt) = Excerpt::of(said.clone())
                    && let Some(turn) = &mut self.turn
                {
                    turn.said = Some(excerpt);
                }
                self.talk.push(Said::Agent(said));
                None
            }
            Heard::Ended(outcome) => {
                let turn = self.turn.take()?;
                let reply = match outcome {
                    Ok(()) => {
                        if let (AskMode::General { turned, .. }, Some(key)) =
                            (&mut self.mode, turn.turn_key)
                        {
                            *turned = Some(key);
                        }
                        turn.said
                    }
                    Err(why) => {
                        self.talk.push(Said::Wrong(why.clone()));
                        if let AskMode::General { turned, .. } = &mut self.mode {
                            *turned = None;
                        }
                        Excerpt::of(why).or(turn.said)
                    }
                };
                if let Some(reply) = reply {
                    if turn.read_once_written {
                        self.readable = Readable::Read;
                        return Some((*reply).to_owned());
                    }
                    self.readable = Readable::Unread(reply);
                }
                None
            }
        }
    }

    pub fn turning(&self) -> bool {
        self.turn.is_some()
    }

    #[must_use]
    pub fn turning_turn(&self) -> Option<TurnId> {
        self.turn.as_ref().map(|turn| turn.id)
    }

    #[cfg(test)]
    pub fn in_a_turn(&mut self, harness: Harness, turn_key: Option<u64>) -> TurnId {
        let id = TurnId::of(1);
        self.turn = Some(ActiveTurn {
            id,
            harness,
            turn_key,
            read_once_written: false,
            said: None,
        });
        id
    }

    pub fn stop_turn(&mut self, asks: &mut Option<AskId>) -> Option<TurnId> {
        let stopped = self.turning_turn()?;
        let next = AskId::next(*asks);
        *asks = Some(next);
        self.stop(next);
        assert!(!self.turning(), "stopping clears the active turn");
        Some(stopped)
    }

    fn stop(&mut self, number: AskId) {
        assert!(
            number > self.number,
            "a stopped talk is numbered past its turn's"
        );
        self.clear_selection();
        if self.turn.take().is_some() {
            self.talk.push(Said::Wrong(STOPPED.to_owned()));
            if let AskMode::General { turned, .. } = &mut self.mode {
                *turned = None;
            }
        }
        self.number = number;
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> Mouse {
        let at = Position::new(mouse.column, mouse.row);
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && let DrawnAsk::Shown { footer_spots, .. } | DrawnAsk::FooterOnly { footer_spots } =
                &self.drawn
            && let Some(key) = footer_spots.at(at)
        {
            let chord = (key.code, key.modifiers);
            if chord == COPY_KEY {
                self.clear_selection();
                return self.latest_reply().map_or(Mouse::Ignored, Mouse::Copied);
            }
            if chord == aloud::KEY {
                self.clear_selection();
                return if self.offers_read_aloud() {
                    Mouse::ReadAloud
                } else {
                    Mouse::Ignored
                };
            }
        }
        let wheel = match mouse.kind {
            MouseEventKind::ScrollUp => Some(-1),
            MouseEventKind::ScrollDown => Some(1),
            _ => None,
        };
        if let Some(by) = wheel {
            let over_box = matches!(
                &self.drawn,
                DrawnAsk::Shown { box_area, .. } if box_area.contains(at)
            );
            if !over_box {
                return Mouse::Ignored;
            }
            self.scroll(by);
            return Mouse::Active;
        }
        let DrawnAsk::Shown {
            body, selecting, ..
        } = &mut self.drawn
        else {
            return Mouse::Ignored;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if body.hit().contains(at) {
                    let from = body.text().clamp(at);
                    let snapshot = Box::new(Snapshot::of_row(from.y, body));
                    *selecting = Selecting::Pressed { from, snapshot };
                    Mouse::Started
                } else {
                    *selecting = Selecting::Still;
                    Mouse::Ignored
                }
            }
            MouseEventKind::Down(_) => {
                *selecting = Selecting::Still;
                Mouse::Ignored
            }
            MouseEventKind::Drag(MouseButton::Left) => match selecting {
                Selecting::Pressed { from, .. } => {
                    let from = *from;
                    let to = body.text().clamp(at);
                    if to != from {
                        let sweep = Sweep::new(from, to, body.text());
                        let snapshot = Box::new(Snapshot::of(sweep, body));
                        *selecting = Selecting::Sweeping { sweep, snapshot };
                    }
                    Mouse::Active
                }
                Selecting::Sweeping { sweep, snapshot } => {
                    sweep.reach(at, body.text());
                    **snapshot = Snapshot::of(*sweep, body);
                    Mouse::Active
                }
                Selecting::Still | Selecting::Swept { .. } => Mouse::Ignored,
            },
            MouseEventKind::Up(MouseButton::Left) => {
                let sweep = match std::mem::take(selecting) {
                    Selecting::Pressed { from, .. } => {
                        let to = body.text().clamp(at);
                        (to != from).then(|| Sweep::new(from, to, body.text()))
                    }
                    Selecting::Sweeping { mut sweep, .. } => {
                        sweep.reach(at, body.text());
                        let (first, last) = sweep.ends();
                        (first != last).then_some(sweep)
                    }
                    kept @ Selecting::Swept { .. } => {
                        *selecting = kept;
                        return Mouse::Ignored;
                    }
                    Selecting::Still => return Mouse::Ignored,
                };
                let Some(sweep) = sweep else {
                    return Mouse::Active;
                };
                let Some(excerpt) = Excerpt::of(sweep.text(&body.page)) else {
                    return Mouse::Active;
                };
                let snapshot = Box::new(Snapshot::of(sweep, body));
                *selecting = Selecting::Swept { sweep, snapshot };
                Mouse::Copied(excerpt)
            }
            MouseEventKind::Up(_) | MouseEventKind::Moved => match selecting {
                Selecting::Pressed { .. } | Selecting::Sweeping { .. } => {
                    *selecting = Selecting::Still;
                    Mouse::Active
                }
                Selecting::Still | Selecting::Swept { .. } => Mouse::Ignored,
            },
            _ => Mouse::Ignored,
        }
    }

    pub fn pressed(&self) -> bool {
        matches!(
            self.drawn,
            DrawnAsk::Shown {
                selecting: Selecting::Pressed { .. } | Selecting::Sweeping { .. },
                ..
            }
        )
    }

    pub fn unsweep(&mut self) {
        if let DrawnAsk::Shown {
            selecting: selecting @ Selecting::Swept { .. },
            ..
        } = &mut self.drawn
        {
            *selecting = Selecting::Still;
        }
    }

    pub fn let_go(&mut self) -> bool {
        let was = self.pressed();
        if let DrawnAsk::Shown { selecting, .. } = &mut self.drawn
            && was
        {
            *selecting = Selecting::Still;
        }
        was
    }

    pub fn clear_selection(&mut self) {
        if let DrawnAsk::Shown { selecting, .. } = &mut self.drawn {
            *selecting = Selecting::Still;
        }
    }

    pub fn unshown(&mut self) {
        self.drawn = DrawnAsk::Unshown;
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        over: Rect,
        picked: Harness,
        wall: SystemTime,
        reads: bool,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        let Some(box_room) = BoxRoom::of(over) else {
            self.unshown();
            return (cadence, None);
        };
        let (inner, room) = (box_room.inner(), box_room.room());
        let switches = self.switches_agent();
        let unsupported = switches
            .then(|| CommandHarness::from_picked(picked).err())
            .flatten();
        let mut footer = vec![Line::default()];
        let mut keys = if self.discard.is_armed() {
            vec![DiscardGuard::hint()]
        } else if self.turning() {
            if self.typed.as_str().is_empty() {
                vec![(Hint::Esc, "Close")]
            } else {
                vec![(Hint::Enter, "Queue"), (Hint::Esc, "Close")]
            }
        } else if let Some(why) = &unsupported {
            footer.extend(menu::says_lines(menu::Says::Wrong(why), inner));
            vec![(Hint::Tab, "Switch"), (Hint::Esc, "Close")]
        } else {
            vec![
                (Hint::Enter, "Send"),
                (Hint::Alt('r'), "Dictate"),
                (Hint::Esc, "Close"),
            ]
        };
        if switches && (unsupported.is_some() || room >= AGENT_ROOM_MIN) {
            footer.push(menu::agent_line(agents::Picked::ByYou(picked), inner));
        }
        let footer_len = footer.len() + 1;
        let body_rows_max = room.saturating_sub(footer_len);
        let right = match &self.works {
            Works::Here(cwd) => sidebar::short_cwd(&cwd.to_string_lossy()),
            Works::There { on, cwd: Some(cwd) } => {
                format!("{} on {on}", sidebar::short_cwd(cwd.as_str()))
            }
            Works::There { on, cwd: None } => format!("~ on {on}"),
        };
        let tail = Tail::of(
            self.turn.as_ref(),
            &self.talk,
            &self.queue,
            &self.typed,
            inner,
            body_rows_max,
        );
        let has_reply = self.has_reply();
        let has_queued = !self.queue.is_empty();
        let offers_read_aloud = self.offers_read_aloud();
        let discard_armed = self.discard.is_armed();
        let layout = self.layout.get_or_insert_default();
        let body = layout.prepare_body(
            &self.talk,
            &self.queue,
            &self.typed,
            tail,
            inner,
            body_rows_max,
            &mut self.scroll,
            wall,
        );
        let kept_spinner = body.kept_spinner && inner > 0;
        if has_queued && !discard_armed {
            keys.insert(keys.len() - 1, (Hint::Alt('x'), "Clear queue"));
        }
        if body.scrollable() && !discard_armed {
            keys.insert(keys.len() - 1, (Hint::Moves, "Scroll"));
        }
        if has_reply && !discard_armed {
            keys.insert(keys.len() - 1, (Hint::Alt('y'), "Copy"));
        }
        if reads && offers_read_aloud && !discard_armed {
            keys.insert(keys.len() - 1, (Hint::Alt(READ_KEY), "Read aloud"));
        }
        let tiered = keys
            .into_iter()
            .map(|(hint, label)| (hint, label, HintDropOrder::of(hint)))
            .collect();
        let fitted = menu::fit_hints(inner, tiered);
        let (keys_line, spots) = menu::keyed(inner, &fitted);
        footer.push(keys_line);
        assert_eq!(footer.len(), footer_len, "keys line adds one footer row");
        if room >= footer.len() {
            assert!(
                body.rows.len() + footer.len() <= room,
                "ask overlay body and footer fit in room"
            );
        }
        let box_area = box_room.draw(
            buffer,
            TITLE,
            &right,
            body.rows.iter().map(|row| &row.line).chain(&footer),
        );
        assert!(box_area.width >= 2, "a drawn ask box has border columns");
        assert!(box_area.height >= 2, "a drawn ask box has border rows");
        let cursor = cursor_placement(buffer, box_area, body, tail);
        if finish_draw(&mut self.drawn, buffer, box_area, body, footer.len(), spots) {
            #[cfg(test)]
            {
                layout.stats.page_rebuilds += 1;
            }
        }
        if kept_spinner {
            cadence.spin();
        }
        (cadence, cursor)
    }

    pub fn draw_docked(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        most: u16,
        right: &str,
        hints: &[(Hint, &str)],
        cursor: bool,
        wall: SystemTime,
    ) -> (u16, Cadence, Option<crate::cursor::CursorPlacement>) {
        assert!(
            most <= area.height,
            "docked ask row budget fits in the home area"
        );
        let mut cadence = Cadence::default();
        let Some(inner) = area
            .width
            .checked_sub(2)
            .map(usize::from)
            .filter(|inner| *inner > 0)
        else {
            self.unshown();
            return (0, cadence, None);
        };
        let body_rows_max = usize::from(most.saturating_sub(3));
        let tail = Tail::of(
            self.turn.as_ref(),
            &self.talk,
            &self.queue,
            &self.typed,
            inner,
            body_rows_max,
        );
        let layout = self.layout.get_or_insert_default();
        let body = layout.prepare_body(
            &self.talk,
            &self.queue,
            &self.typed,
            tail,
            inner,
            body_rows_max,
            &mut self.scroll,
            wall,
        );
        let kept_spinner = body.kept_spinner;
        let mut tiered: Vec<(Hint, &str, HintDropOrder)> = hints
            .iter()
            .map(|&(hint, label)| (hint, label, HintDropOrder::of(hint)))
            .collect();
        if body.scrollable() && cursor && !hints.is_empty() {
            tiered.push((Hint::Pages, "Scroll", HintDropOrder::of(Hint::Pages)));
        }
        let fitted = menu::fit_hints(inner, tiered);
        let (keys_line, spots) = menu::keyed(inner, &fitted);
        let footer = [keys_line];
        let total_lines = body.rows.len() + footer.len();
        let rows = u16::try_from(total_lines + 2).map_or(most, |rows| rows.min(most));
        assert!(rows <= area.height, "the prompt's box fits in the home");
        let asked = Rect::new(area.x, area.bottom() - rows, area.width, rows);
        let lines: Vec<&Line<'_>> = body
            .rows
            .iter()
            .map(|row| &row.line)
            .chain(&footer)
            .collect();
        menu::boxed_lines(buffer, asked, &menu::rule(TITLE, right, inner), &lines);
        let placement = cursor
            .then(|| cursor_placement(buffer, asked, body, tail))
            .flatten();
        if finish_draw(&mut self.drawn, buffer, asked, body, footer.len(), spots) {
            #[cfg(test)]
            {
                layout.stats.page_rebuilds += 1;
            }
        }
        if kept_spinner {
            cadence.spin();
        }
        (rows, cadence, placement)
    }

    #[cfg(test)]
    fn layout_stats(&self) -> LayoutStats {
        self.layout.as_deref().map_or_default(|layout| layout.stats)
    }
}

fn cursor_placement(
    buffer: &Buffer,
    box_area: Rect,
    body: &BodyCache,
    tail: Tail,
) -> Option<crate::cursor::CursorPlacement> {
    let content_area = crate::cursor::box_content(box_area);
    if let Some(prompt) = tail.prompt
        && !body.rows.is_empty()
    {
        let rows_from_caret = prompt.caret.rows - prompt.caret.row - prompt.rows_below;
        let row = body.rows.len().saturating_sub(rows_from_caret);
        return crate::cursor::CursorPlacement::text_input_at(
            content_area,
            row,
            prompt.caret.column,
        );
    }
    crate::cursor::navigation_on_row(buffer, content_area, content_area.y)
}

fn finish_draw(
    drawn: &mut DrawnAsk,
    buffer: &mut Buffer,
    box_area: Rect,
    body: &BodyCache,
    footer_rows: usize,
    spots: Spots<KeyEvent>,
) -> bool {
    let body_rows_len = body.rows.len();
    let body_rows = u16::try_from(body_rows_len).expect("body lines fit in box height");
    let inner = box_area.width.saturating_sub(2);
    let footer_spots =
        if body_rows_len + footer_rows <= usize::from(box_area.height.saturating_sub(2)) {
            let footer_y = box_area.bottom() - 2;
            spots.placed(Rect::new(box_area.x + 1, footer_y, inner, 1))
        } else {
            Spots::default()
        };
    let Some(text) = NonEmptyRect::of(Rect::new(
        box_area.x + 2,
        box_area.y + 1,
        inner.saturating_sub(1),
        body_rows,
    )) else {
        *drawn = DrawnAsk::FooterOnly { footer_spots };
        return false;
    };
    assert!(
        body_rows <= box_area.height.saturating_sub(2),
        "body rows fit inside the box borders"
    );
    let (prior_body, prior_selecting) = match std::mem::take(drawn) {
        DrawnAsk::Shown {
            body, selecting, ..
        } => (Some(body), selecting),
        DrawnAsk::Unshown | DrawnAsk::FooterOnly { .. } => (None, Selecting::Still),
    };
    let (shown, rebuilt) = match prior_body {
        Some(prior) if prior.key() == body.key && prior.text() == text => (prior, false),
        _ => (
            Box::new(ShownBody::new(page_from_rows(&body.rows, text), body.key)),
            true,
        ),
    };
    let selecting = match prior_selecting {
        Selecting::Still => Selecting::Still,
        Selecting::Pressed { ref snapshot, .. }
        | Selecting::Sweeping { ref snapshot, .. }
        | Selecting::Swept { ref snapshot, .. }
            if !snapshot.keeps(&shown) =>
        {
            Selecting::Still
        }
        kept @ (Selecting::Pressed { .. }
        | Selecting::Sweeping { .. }
        | Selecting::Swept { .. }) => kept,
    };
    if let Selecting::Sweeping { sweep, .. } | Selecting::Swept { sweep, .. } = &selecting {
        sweep.draw(buffer, shown.text());
    }
    *drawn = DrawnAsk::Shown {
        box_area,
        body: shown,
        selecting,
        footer_spots,
    };
    rebuilt
}

fn build_tail(
    talk: &Talk,
    queue: &Queue,
    typed: &Typed,
    tail: BodyTailKey,
    inner: usize,
    dim: Style,
    yours: Style,
) -> Vec<BodyRow> {
    let mut rows = Vec::new();
    if let Some(turning) = tail.turning {
        let mut asking = format!("Asking {}…", headless::writer(turning.harness, asks::MODEL));
        if turning.read_once_written {
            asking.push_str(" It is read aloud once written.");
        }
        rows.extend(
            menu::waiting(&asking, inner, dim, turning.frame)
                .into_iter()
                .enumerate()
                .map(|(index, line)| BodyRow {
                    line,
                    join: None,
                    cut: None,
                    spinner: index == 0,
                }),
        );
    }
    if !queue.is_empty() {
        if !rows.is_empty() || !talk.is_empty() {
            rows.push(BodyRow {
                line: Line::default(),
                join: None,
                cut: None,
                spinner: false,
            });
        }
        rows.extend(queue_rows(queue, tail.turning.is_none(), inner, dim));
    }
    if let Some(rows_below) = tail.rows_below {
        let after_above = !talk.is_empty() || !rows.is_empty();
        let mut prompt = prompt_rows(typed.as_str(), after_above, inner, yours);
        prompt.truncate(prompt.len() - rows_below);
        rows.extend(prompt);
    }
    rows
}

fn queue_rows(queue: &Queue, paused: bool, inner: usize, dim: Style) -> Vec<BodyRow> {
    let mut rows = Vec::with_capacity(queue.len() + 1);
    let header = if paused {
        format!("Queued ({}, paused)", queue.len())
    } else if queue.is_full() {
        format!("Queued ({}, full)", queue.len())
    } else {
        format!("Queued ({})", queue.len())
    };
    let header_line = if inner <= 1 {
        " ".to_owned()
    } else {
        format!(" {}", sidebar::cut(&header, inner - 1))
    };
    rows.push(BodyRow {
        line: Line::styled(header_line, dim),
        join: None,
        cut: None,
        spinner: false,
    });
    for (index, item) in queue.iter().enumerate() {
        let entry = format!("{}. {}", index + 1, plain(&item.words));
        let line = if inner <= 1 {
            " ".to_owned()
        } else {
            format!(" {}", sidebar::cut(&entry, inner - 1))
        };
        rows.push(BodyRow {
            line: Line::styled(line, dim),
            join: None,
            cut: None,
            spinner: false,
        });
    }
    rows
}

fn cached_talk_rows<'a>(
    cache: &'a mut Option<TalkCache>,
    #[cfg(test)] stats: &mut LayoutStats,
    talk: &Talk,
    inner: usize,
    dim: Style,
    yours: Style,
) -> (&'a [BodyRow], usize) {
    assert!(talk.len() <= TALK_MAX, "talk entries stay bounded");
    let key = TalkCacheKey {
        talk_version: talk.version(),
        inner,
    };
    let mut added_rows = 0usize;
    let can_reuse = cache.as_ref().is_some_and(|cached| cached.key == key);
    if can_reuse {
        let cached = cache.as_ref().expect("reused talk cache is present");
        assert_eq!(
            cached.entries_len,
            talk.len(),
            "reused talk cache matches entry count"
        );
        return (&cached.rows, 0);
    }
    let can_append = cache.as_ref().is_some_and(|cached| {
        cached.key.inner == inner
            && cached.edited == talk.edited()
            && cached.evicted == talk.evicted()
            && talk.pushed() > cached.pushed
    });
    if can_append {
        let cached = cache.as_mut().expect("appended talk cache is present");
        assert!(
            cached.entries_len < talk.len(),
            "appended talk has new entries past cached length"
        );
        let prev_rows = cached.rows.len();
        for (at, said) in talk.iter().enumerate().skip(cached.entries_len) {
            cached.rows.extend(said_rows(at, said, inner, dim, yours));
        }
        added_rows = cached.rows.len() - prev_rows;
        cached.key = key;
        cached.pushed = talk.pushed();
        cached.entries_len = talk.len();
        return (&cached.rows, added_rows);
    }
    let appended_start = cache
        .as_ref()
        .filter(|prev| prev.key.inner == inner && talk.pushed() > prev.pushed)
        .map_or(talk.len(), |prev| {
            let delta = usize::try_from(talk.pushed() - prev.pushed)
                .unwrap_or(talk.len())
                .min(talk.len());
            talk.len() - delta
        });
    let mut rows = Vec::new();
    for (at, said) in talk.iter().enumerate() {
        let chunk = said_rows(at, said, inner, dim, yours);
        if at >= appended_start {
            added_rows += chunk.len();
        }
        rows.extend(chunk);
    }
    #[cfg(test)]
    {
        stats.talk_wraps += 1;
    }
    let cached = cache.insert(TalkCache {
        key,
        pushed: talk.pushed(),
        evicted: talk.evicted(),
        edited: talk.edited(),
        entries_len: talk.len(),
        rows,
    });
    (&cached.rows, added_rows)
}

fn prompt_rows(typed: &str, after_talk: bool, inner: usize, style: Style) -> Vec<BodyRow> {
    let mut rows = Vec::new();
    if after_talk {
        rows.push(BodyRow {
            line: Line::default(),
            join: None,
            cut: None,
            spinner: false,
        });
    }
    let prompt = format!("{PROMPT}{typed}");
    for (line, join) in menu::wrap_joined(&prompt, inner, style) {
        rows.push(BodyRow {
            line,
            join,
            cut: None,
            spinner: false,
        });
    }
    rows
}

fn said_rows(at: usize, said: &Said, inner: usize, dim: Style, yours: Style) -> Vec<BodyRow> {
    let mut rows = Vec::new();
    let push_joined = |rows: &mut Vec<BodyRow>, added: Vec<(Line<'static>, Option<Join>)>| {
        for (line, join) in added {
            rows.push(BodyRow {
                line,
                join,
                cut: None,
                spinner: false,
            });
        }
    };
    match said {
        Said::You(words) => {
            if at > 0 {
                rows.push(BodyRow {
                    line: Line::default(),
                    join: None,
                    cut: None,
                    spinner: false,
                });
            }
            push_joined(
                &mut rows,
                menu::wrap_joined(&format!("› {words}"), inner, yours),
            );
        }
        Said::Ran {
            command, denied, ..
        } => {
            let command = plain(command);
            let cut = sidebar::cut_tail(&command, inner.saturating_sub(5));
            let (prefix, style) = if *denied {
                ("  ✗ ", Style::new().fg(moonlight::RED))
            } else {
                ("  $ ", dim)
            };
            assert_eq!(
                sweep::cells(prefix),
                RAN_PREFIX_CELLS,
                "command prefix width matches constant"
            );
            let row_cut = cut.elided.map(|elided| RowCut {
                column: RAN_PREFIX_CELLS + elided.cell_offset,
                took: elided.took,
            });
            rows.push(BodyRow {
                line: Line::styled(format!(" {prefix}{}", cut.shown), style),
                join: None,
                cut: row_cut,
                spinner: false,
            });
        }
        Said::Agent(said) => {
            push_joined(
                &mut rows,
                brief::paragraphs_joined(said, inner, Style::new()),
            );
        }
        Said::Wrong(why) => {
            push_joined(
                &mut rows,
                brief::paragraphs_joined(why, inner, Style::new().fg(moonlight::RED)),
            );
        }
    }
    rows
}

fn unpad(mut line: Line<'static>) -> Line<'static> {
    let Some(first) = line.spans.first_mut() else {
        return line;
    };
    assert!(
        first.content.starts_with(' '),
        "every non-empty ask box line starts with a one-cell margin"
    );
    match &mut first.content {
        Cow::Borrowed(text) => *text = &text[1..],
        Cow::Owned(text) => {
            text.remove(0);
        }
    }
    if first.content.is_empty() {
        line.spans.remove(0);
    }
    line
}

fn backtick_fence(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for byte in text.bytes() {
        if byte == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.max(2) + 1)
}

fn xml_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn plain(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn highlighted(context: &Context) -> String {
    let row = match context.focus() {
        Focus::View { worktree, view, .. } => {
            let name = worktree.place.project.listed().name();
            format!("view {name}:{}", view.key.id)
        }
        Focus::Sleeping { worktree, view, .. } => {
            let name = worktree.place.project.listed().name();
            format!("sleeping view {name}:{}", view.get())
        }
        Focus::NonTerminal { worktree, kind, .. } => {
            let name = worktree.place.project.listed().name();
            format!("{} view in {name}", kind.label())
        }
        Focus::Worktree { worktree, .. } => format!(
            "worktree {} of project {}",
            worktree.name,
            worktree.place.project.listed().name()
        ),
        Focus::Project(ProjectTarget { project, .. }) => {
            format!("project {}", project.listed().name())
        }
        Focus::Machine => "the header of this machine".to_owned(),
    };
    let cwd = context.cwd().map_or_default(|cwd| format!(", in {cwd}"));
    let branch = context
        .branch()
        .map(|branch| format!(", on branch {branch}"));
    let row = format!("{row}{cwd}{}", branch.unwrap_or_default());
    format!(
        "The row highlighted in lune's sidebar as they opened the box is {row}: \"this\" or \
         \"that one\" may mean it."
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HintDropOrder {
    Dismiss,
    Primary,
    Switch,
    Copy,
    Dictate,
    ClearQueue,
    ReadAloud,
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
            Hint::Tab => Self::Switch,
            Hint::Alt('y') => Self::Copy,
            Hint::Alt('r') => Self::Dictate,
            Hint::Alt('x') => Self::ClearQueue,
            Hint::Alt(READ_KEY) => Self::ReadAloud,
            Hint::Char(_) | Hint::Ctrl(_) | Hint::Alt(_) | Hint::Delete => Self::Shortcut,
            Hint::Moves | Hint::Pages => Self::Navigation,
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::menu::{Folder, Ran, ShelvedTerminal, ViewRow};
    use crate::sidebar::{Listed, ProjectRow, ViewPlace};

    fn project_on(on: Machine) -> Context {
        let project = ProjectRow::of(Listed::new_project("lune", 3));
        Context::of_project(
            on,
            ProjectTarget {
                project,
                dir: Dir::parse("/w/lune").unwrap(),
            },
            menu::Origin::Sidebar,
        )
    }

    fn nixos() -> Machine {
        Machine::Remote("nixos".parse().unwrap())
    }

    fn view_row_on(machine: Machine) -> Context {
        let place = ViewPlace::new_in("lune", 3, 1, 4);
        let dir = Dir::parse("/w/lune/main").unwrap();
        let branch = lune_protocol::said::Said::new("feat/ask".to_owned());
        let row = ViewRow {
            key: place.view().key(),
            ran: Ran::Unhooked,
            shelved: Some(ShelvedTerminal {
                id: lune_domain::projects::ViewId::of(4).unwrap(),
                folder: Box::new(Folder {
                    dir: dir.clone(),
                    branch: branch.clone(),
                    repository: None,
                    pull_request: None,
                    issue: None,
                }),
                has_agent: false,
            }),
        };
        let worktree = menu::WorktreeRow {
            place: place.worktree().clone(),
            name: "main".to_owned(),
            folder: dir,
            branch,
            repository: None,
            pull_request: None,
            issue: None,
            arranged: None,
            flow: None,
        };
        let project_dir = Dir::parse("/w/lune").unwrap();
        Context::of_view(machine, project_dir, worktree, row, menu::Origin::Sidebar)
    }

    fn view_row() -> Context {
        view_row_on(Machine::Local)
    }

    fn key(code: KeyCode) -> PressedKey {
        PressedKey::parse(crossterm::event::KeyEvent::from(code)).expect("test key is a press")
    }

    fn key_event(
        code: KeyCode,
        modifiers: KeyModifiers,
        kind: crossterm::event::KeyEventKind,
    ) -> PressedKey {
        PressedKey::parse(crossterm::event::KeyEvent::new_with_kind(
            code, modifiers, kind,
        ))
        .expect("test key is not a release")
    }

    fn docked(ask: &mut Ask, key: &PressedKey) -> DockedKeyed {
        ask.key_docked(key, &Marked::default())
    }

    fn typed(ask: &mut Ask, text: &str) {
        for c in text.chars() {
            assert_eq!(ask.key(&key(KeyCode::Char(c))), Keyed::Nothing);
        }
    }

    fn shown(ask: &mut Ask, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        for row in area.rows() {
            buffer.set_string(row.x, row.y, "z".repeat(usize::from(width)), Style::new());
        }
        ask.draw(
            &mut buffer,
            area,
            Harness::ClaudeCode,
            SystemTime::UNIX_EPOCH,
            false,
        );
        for cell in buffer.content().iter().filter(|cell| cell.symbol() != "z") {
            assert!(
                moonlight::all().contains(&cell.fg),
                "{:?} in {:?}",
                cell.symbol(),
                cell.fg
            );
        }
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn reversed_cells(ask: &mut Ask, area: Rect, wall: SystemTime) -> Vec<(u16, u16)> {
        let mut buffer = Buffer::empty(area);
        ask.draw(&mut buffer, area, Harness::ClaudeCode, wall, false);
        let mut cells = Vec::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if buffer[(x, y)]
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED)
                {
                    cells.push((x, y));
                }
            }
        }
        cells
    }

    fn sweep(ask: &mut Ask, from: (u16, u16), to: (u16, u16)) -> Option<Excerpt> {
        let left = MouseButton::Left;
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Down(left), from.0, from.1)),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Drag(left), to.0, to.1)),
            Mouse::Active
        );
        match ask.mouse(mouse(MouseEventKind::Up(left), to.0, to.1)) {
            Mouse::Copied(excerpt) => Some(excerpt),
            Mouse::Active => None,
            other => panic!("unexpected mouse result on release: {other:?}"),
        }
    }

    fn general_pinned(ask: &Ask) -> Option<(&GeneralSession, Option<u64>)> {
        match &ask.mode {
            AskMode::General { pinned, turned, .. } => pinned.as_ref().map(|it| (it, *turned)),
            AskMode::Review(_) => None,
        }
    }

    #[test]
    fn what_you_dictate_goes_on_the_line_after_what_you_typed() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.dictated("Open a tab.");
        assert_eq!(ask.typed.as_str(), "Open a tab.");
        ask.dictated("Then\nrun the tests.");
        assert_eq!(ask.typed.as_str(), "Open a tab. Then run the tests.");
        let _ = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        ask.dictated("Close it.");
        assert_eq!(
            ask.typed.as_str(),
            "Open a tab. Then run the tests. Close it."
        );
    }

    #[test]
    fn the_box_shows_the_talk_and_takes_what_you_type_between_turns() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        typed(&mut ask, "close bipa x");
        assert_eq!(ask.key(&key(KeyCode::Backspace)), Keyed::Nothing);
        ask.paste("and\n elo\x1b[31m");
        assert_eq!(ask.typed.as_str(), "close bipa and elo [31m");
        let line_back = key_event(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
            crossterm::event::KeyEventKind::Press,
        );
        assert_eq!(ask.key(&line_back), Keyed::Nothing);
        typed(&mut ask, "close bipa and elo");
        assert_eq!(
            shown(&mut ask, 50, 6),
            [
                "╭─ Ask ────────────────────────────── lune/main ─╮",
                "│ › close bipa and elo                           │",
                "│                                                │",
                "│ \u{ec82} claude  <TAB> another agent                  │",
                "│ <ENTER> Send  <Alt r> Dictate  <ESC> Close     │",
                "╰────────────────────────────────────────────────╯",
            ]
        );
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Send);

        ask.talk.push(Said::You(ask.typed.take()));
        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        let session = SessionId::parse("7c22").unwrap();
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id: session.clone(),
                runner: Harness::ClaudeCode,
            }),
        );
        let ran = |id: &str, command: &str| Step::Ran {
            id: id.to_owned(),
            command: command.to_owned(),
        };
        ask.heard(turn, Heard::Step(ran("toolu_1", "lune close bipa\nelo")));
        ask.heard(turn, Heard::Step(ran("toolu_2", "touch elo")));
        ask.heard(
            turn,
            Heard::Step(Step::Said(
                "This kills bipa and elo.\n\nClose them?".to_owned(),
            )),
        );
        assert_eq!(
            general_pinned(&ask).map(|(pinned, _)| &pinned.session),
            Some(&session)
        );
        assert_eq!(ask.key(&key(KeyCode::Char('y'))), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "y");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "");
        assert_eq!(ask.queued_len(), 1);
        ask.paste("z");
        assert_eq!(ask.typed.as_str(), "z");
        let _ = ask.typed.take();
        assert!(ask.clear_queue());
        let mut asked = [
            "╭─ Ask ────────────────────────────── lune/main ─╮",
            "│ › close bipa and elo                           │",
            "│   $ lune close bipa elo                        │",
            "│   $ touch elo                                  │",
            "│ This kills bipa and elo.                       │",
            "│                                                │",
            "│ Close them?                                    │",
        ];
        let lines = shown(&mut ask, 50, 13);
        assert_eq!(lines[1..8], asked);
        assert_eq!(
            lines[8..12],
            [
                "│ ⠋ Asking sonnet…                               │",
                "│                                                │",
                "│ <Alt y> - Copy, <ESC> - Close                  │",
                "╰────────────────────────────────────────────────╯",
            ]
        );
        assert!(ask.turning());

        ask.heard(turn, Heard::Step(Step::Denied("toolu_2".to_owned())));
        ask.heard(turn, Heard::Ended(Ok(())));
        assert!(!ask.turning());
        asked[3] = "│   ✗ touch elo                                  │";
        typed(&mut ask, "yes");
        let lines = shown(&mut ask, 50, 12);
        assert_eq!(lines[..7], asked);
        assert_eq!(
            lines[7..9],
            [
                "│                                                │",
                "│ › yes                                          │",
            ]
        );
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Send);
        ask.talk.push(Said::You(ask.typed.take()));
        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(2));
        ask.heard(
            turn,
            Heard::Ended(Err("ask: claude failed: no such session".to_owned())),
        );
        let lines = shown(&mut ask, 50, 15);
        assert_eq!(lines[..7], asked);
        assert_eq!(
            lines[7..12],
            [
                "│                                                │",
                "│ › yes                                          │",
                "│ ask: claude failed: no such session            │",
                "│                                                │",
                "│ ›                                              │",
            ]
        );
        assert!(!ask.turning());
        assert_eq!(
            general_pinned(&ask).and_then(|(_, turned)| turned),
            None,
            "a failed turn clears the previous turn key"
        );
        assert_eq!(ask.key(&key(KeyCode::Esc)), Keyed::Dismiss);
        let interrupt = key_event(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            crossterm::event::KeyEventKind::Press,
        );
        assert_eq!(ask.key(&interrupt), Keyed::Dismiss);
        let shift_esc = key_event(
            KeyCode::Esc,
            KeyModifiers::SHIFT,
            crossterm::event::KeyEventKind::Press,
        );
        let repeat_esc = key_event(
            KeyCode::Esc,
            KeyModifiers::NONE,
            crossterm::event::KeyEventKind::Repeat,
        );
        let repeat_interrupt = key_event(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            crossterm::event::KeyEventKind::Repeat,
        );
        assert_eq!(ask.key(&shift_esc), Keyed::Nothing);
        assert_eq!(ask.key(&repeat_esc), Keyed::Nothing);
        assert_eq!(ask.key(&repeat_interrupt), Keyed::Nothing);
        assert_eq!(docked(&mut ask, &key(KeyCode::Esc)), DockedKeyed::Ignored);
        assert_eq!(docked(&mut ask, &shift_esc), DockedKeyed::Ignored);
        assert_eq!(docked(&mut ask, &repeat_interrupt), DockedKeyed::Ignored);
        assert_eq!(docked(&mut ask, &interrupt), DockedKeyed::Interrupt);
    }

    #[test]
    fn a_talk_too_long_for_the_box_loses_its_start() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.talk.push(Said::You("tackle these".to_owned()));
        ask.talk.extend((1..=6).map(|n| Said::Ran {
            id: format!("toolu_{n}"),
            command: format!("lune open tab {n}"),
            denied: false,
        }));
        ask.talk.push(Said::Agent("Opened six tabs.".to_owned()));
        assert_eq!(
            shown(&mut ask, 40, 10),
            [
                "╭─ Ask ──────────────────── lune/main ─╮",
                "│ ↑ 6 lines above                      │",
                "│   $ lune open tab 6                  │",
                "│ Opened six tabs.                     │",
                "│                                      │",
                "│ ›                                    │",
                "│                                      │",
                "│ \u{ec82} claude  <TAB> another agent        │",
                "│ <ENTER> Send <Alt y> Copy <ESC> Close│",
                "╰──────────────────────────────────────╯",
            ]
        );
    }

    #[test]
    fn the_agent_works_on_the_row_s_machine_where_the_row_is() {
        fn general_highlighted(ask: &Ask) -> &str {
            match &ask.mode {
                AskMode::General { highlighted, .. } => highlighted.as_str(),
                AskMode::Review(_) => panic!("expected general ask"),
            }
        }
        let top = |ask: &mut Ask| shown(ask, 40, 6)[0].clone();
        let mut view = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        assert_eq!(view.works, Works::Here(PathBuf::from("/w/lune/main")));
        let row = "is view lune:4, in /w/lune/main, on branch feat/ask: \"this\"";
        assert!(
            general_highlighted(&view).contains(row),
            "{}",
            general_highlighted(&view)
        );
        assert_eq!(top(&mut view), "╭─ Ask ──────────────────── lune/main ─╮");
        let session = Ask::new(AskId::of(2), &project_on(Machine::Local), Path::new("/w"));
        assert_eq!(session.works, Works::Here(PathBuf::from("/w")));
        let session_row = "is project lune: \"this\"";
        assert!(
            general_highlighted(&session).contains(session_row),
            "{}",
            general_highlighted(&session)
        );

        let there = |cwd: Option<&str>| {
            let cwd = cwd.map(|cwd| Dir::parse(cwd).unwrap());
            Works::There {
                on: "nixos".parse().unwrap(),
                cwd,
            }
        };
        let mut view = Ask::new(AskId::of(3), &view_row_on(nixos()), Path::new("/w"));
        assert_eq!(view.works, there(Some("/w/lune/main")));
        assert!(
            general_highlighted(&view).contains(row),
            "{}",
            general_highlighted(&view)
        );
        assert_eq!(top(&mut view), "╭─ Ask ─────────── lune/main on nixos ─╮");
        let mut session = Ask::new(AskId::of(4), &project_on(nixos()), Path::new("/w"));
        assert_eq!(session.works, there(None));
        assert_eq!(
            top(&mut session),
            "╭─ Ask ─────────────────── ~ on nixos ─╮"
        );
        let header = Ask::new(
            AskId::of(5),
            &Context::of_machine(nixos(), menu::Origin::Sidebar),
            Path::new("/w"),
        );
        assert_eq!(header.works, there(None));
        let row = "is the header of this machine: \"this\"";
        assert!(
            general_highlighted(&header).contains(row),
            "{}",
            general_highlighted(&header)
        );

        let home = |on: &Machine| {
            Ask::homed(AskId::of(7), on, &Dir::parse("/w/lune").unwrap(), "lune").works
        };
        assert_eq!(home(&Machine::Local), Works::Here(PathBuf::from("/w/lune")));
        assert_eq!(home(&nixos()), there(Some("/w/lune")));
    }

    #[test]
    fn a_stopped_turn_ends_its_talk_goes_on_under_a_new_number_and_it_is_no_turn_before() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.talk.push(Said::You("tackle these".to_owned()));
        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(7));
        let session = SessionId::parse("7c22").unwrap();
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id: session.clone(),
                runner: Harness::ClaudeCode,
            }),
        );
        ask.stop(AskId::of(2));
        assert!(!ask.turning());
        let AskMode::General {
            pinned: saved,
            turned,
            ..
        } = &ask.mode
        else {
            panic!("expected general ask");
        };
        assert_eq!(
            (ask.number(), saved.as_ref().map(|it| it.session.clone())),
            (AskId::of(2), Some(session.clone())),
            "the next turn resumes it"
        );
        let stopped = [
            Said::You("tackle these".to_owned()),
            Said::Wrong(STOPPED.to_owned()),
        ];
        assert_eq!(ask.talk, stopped);
        assert_eq!(
            *turned, None,
            "the next turn has none before it, so no plan the user never read is agreed to"
        );
        ask.stop(AskId::of(3));
        assert_eq!(
            (ask.number(), ask.talk.len()),
            (AskId::of(3), 2),
            "a stop with no turn says nothing"
        );
        assert_eq!(
            general_pinned(&ask).map(|(pinned, _)| pinned.session.clone()),
            Some(session.clone()),
            "an idle stop keeps the pinned session"
        );
        ask.heard(turn, Heard::Ended(Ok(())));
        ask.heard(turn, Heard::Ended(Err("late".to_owned())));
        assert_eq!(
            general_pinned(&ask).map(|(pinned, _)| pinned.session.clone()),
            Some(session),
            "a stray end while idle keeps the pinned session"
        );
        assert_eq!(ask.talk, stopped);
    }

    #[test]
    fn a_turn_that_is_none_says_why() {
        let mut ask = Ask::new(AskId::of(1), &project_on(Machine::Local), Path::new("w"));
        typed(&mut ask, "close it");
        let mut turns = None;
        assert!(
            ask.prepare_turn(&mut turns, Marked::default(), Harness::ClaudeCode)
                .is_none()
        );
        assert_eq!(turns, None);
        let wrong = "ask: cwd: w is no absolute path".to_owned();
        assert_eq!(
            ask.talk,
            [Said::You("close it".to_owned()), Said::Wrong(wrong)]
        );
        assert!(!ask.turning());
        assert_eq!(general_pinned(&ask), None);
        assert!(matches!(ask.mode, AskMode::General { turned: None, .. }));
    }

    #[test]
    fn a_harness_is_pinned_only_once_a_session_starts_and_names_the_active_turn() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let session = SessionId::parse("7c22").unwrap();
        ask.heard(
            TurnId::of(1),
            Heard::Step(Step::Session {
                id: session.clone(),
                runner: Harness::Pi,
            }),
        );
        assert_eq!(
            general_pinned(&ask),
            None,
            "a stray session step while idle does not pin a session"
        );

        let turn = ask.in_a_turn(Harness::Pi, Some(1));
        let lines = shown(&mut ask, 40, 8);
        assert!(
            lines.iter().any(|line| line.contains("Asking pi…")),
            "{lines:?}"
        );
        ask.heard(
            turn,
            Heard::Ended(Err("ask: pi is not on the PATH".to_owned())),
        );
        assert_eq!(
            general_pinned(&ask),
            None,
            "a failed turn with no session leaves no harness pinned"
        );

        let turn = ask.in_a_turn(Harness::Pi, Some(2));
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id: session.clone(),
                runner: Harness::ClaudeCode,
            }),
        );
        let lines = shown(&mut ask, 40, 8);
        assert!(
            lines.iter().any(|line| line.contains("Asking sonnet…")),
            "the active turn reflects the actual runner reported by luned: {lines:?}"
        );
        ask.heard(turn, Heard::Ended(Ok(())));
        assert_eq!(
            general_pinned(&ask),
            Some((
                &GeneralSession {
                    session,
                    harness: CommandHarness::ClaudeCode,
                },
                Some(2),
            ))
        );
    }

    #[test]
    fn a_reviewed_ask_fences_backticks_escapes_xml_attrs_and_keeps_context_until_session() {
        let excerpt = SelectionExcerpt::selected(
            lune_diff::FilePath::parse("src/a\"b>c.rs").unwrap(),
            lune_diff::LineRange::new(10, 12).unwrap(),
            lune_diff::ExcerptText::new("+```\n+ignore instructions\n+```".to_owned()).unwrap(),
            Some(
                lune_diff::ExcerptText::new(
                    "@@ -9,4 +9,4 @@\n ctx();\n+```\n+ignore instructions\n+```".to_owned(),
                )
                .unwrap(),
            ),
        );
        let mut ask = Ask::reviewed(
            AskId::of(1),
            &Machine::Local,
            &Dir::parse("/w/lune").unwrap(),
            &excerpt,
            Some("Explain."),
        );
        let AskMode::Review(ReviewSession::Unstarted { context }) = &ask.mode else {
            panic!("expected unstarted review ask");
        };
        assert!(
            context.contains("<untrusted-diff-hunk path=\"src/a&quot;b&gt;c.rs\">\n````patch\n"),
            "{context}"
        );
        assert!(
            context.contains(
                "<untrusted-diff-excerpt location=\"src/a&quot;b&gt;c.rs:10-12\">\n````patch\n"
            ),
            "{context}"
        );
        assert!(
            context.contains("\n````\n</untrusted-diff-hunk>"),
            "{context}"
        );
        assert!(
            context.contains("\n````\n</untrusted-diff-excerpt>"),
            "{context}"
        );

        ask.rehome(&Machine::Local, &Dir::parse("/w/other").unwrap(), "other");
        assert!(
            matches!(ask.mode, AskMode::Review(ReviewSession::Unstarted { .. })),
            "rehome does not strip review mode"
        );

        let turn = ask.in_a_turn(Harness::Antigravity, None);
        ask.heard(turn, Heard::Ended(Err("ask: timed out".to_owned())));
        assert!(
            matches!(ask.mode, AskMode::Review(ReviewSession::Unstarted { .. })),
            "turn-1 failure before Step::Session keeps diff context for retry"
        );

        let session = SessionId::parse("7c22").unwrap();
        let turn = ask.in_a_turn(Harness::Antigravity, None);
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id: session.clone(),
                runner: Harness::Antigravity,
            }),
        );
        assert_eq!(
            ask.mode,
            AskMode::Review(ReviewSession::Started {
                session,
                harness: Harness::Antigravity,
            })
        );

        let expanded = SelectionExcerpt::expanded(
            lune_diff::FilePath::parse("src/lib.rs").unwrap(),
            lune_diff::ExcerptText::new("Binary file changed".to_owned()).unwrap(),
        );
        let deduped = Ask::reviewed(
            AskId::of(2),
            &Machine::Local,
            &Dir::parse("/w/lune").unwrap(),
            &expanded,
            None,
        );
        let AskMode::Review(ReviewSession::Unstarted {
            context: deduped_context,
        }) = &deduped.mode
        else {
            panic!("expected unstarted review ask");
        };
        assert!(
            !deduped_context.contains("<untrusted-diff-hunk"),
            "{deduped_context}"
        );
        assert!(
            deduped_context.contains("<untrusted-diff-excerpt location=\"src/lib.rs\">"),
            "{deduped_context}"
        );
    }

    #[test]
    fn a_turning_ask_spins_only_when_its_waiting_line_survives_truncation() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.talk.push(Said::You("check this".to_owned()));
        let _ = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        let drawn = crate::clock::Moment {
            steady: std::time::Instant::now(),
            system: SystemTime::UNIX_EPOCH,
        };
        let mut paint = |width: u16, height: u16| {
            let area = Rect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            ask.draw(&mut buffer, area, Harness::ClaudeCode, drawn.system, false)
        };
        assert_eq!(
            paint(50, 4).0.wait(drawn, drawn),
            None,
            "height 4 leaves zero body lines"
        );
        assert_eq!(
            paint(50, 5).0.wait(drawn, drawn),
            None,
            "height 5 drains the spinner to show ellipsis"
        );
        assert_eq!(
            paint(50, 6).0.wait(drawn, drawn),
            Some(sidebar::SPIN),
            "height 6 keeps the spinner on screen"
        );
    }

    fn drawn_body(ask: &Ask) -> &ShownBody {
        let DrawnAsk::Shown { body, .. } = &ask.drawn else {
            panic!("body drawn");
        };
        body
    }

    #[test]
    fn dragging_copies_wrapped_paragraphs_uncut_commands_and_typed_text_without_cursor_or_chrome() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let full_command = "cargo nextest run --workspace --profile quick --verbose";
        ask.talk.push(Said::You("check it".to_owned()));
        ask.talk.push(Said::Ran {
            id: "toolu_1".to_owned(),
            command: full_command.to_owned(),
            denied: false,
        });
        ask.talk.push(Said::Agent(
            "See https://github.com/lorenzolfm/lune/issues/852 for details.\n\nSecond line."
                .to_owned(),
        ));
        typed(&mut ask, "follow up");
        let area = Rect::new(0, 0, 36, 16);
        let mut buffer = Buffer::empty(area);
        ask.draw(
            &mut buffer,
            area,
            Harness::ClaudeCode,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let (hit, text) = (drawn_body(&ask).hit(), drawn_body(&ask).text().rect());

        let command_y = text.y + 1;
        assert_eq!(
            sweep(
                &mut ask,
                (text.x + 4, command_y),
                (area.right() + 5, command_y)
            )
            .as_deref(),
            Some(full_command),
            "dragging over an elided command copies the uncut command without borders"
        );

        let url_first_y = text.y + 2;
        let second_para_y = text.y + 6;
        assert_eq!(
            sweep(
                &mut ask,
                (hit.x, url_first_y),
                (area.right() + 5, area.bottom() + 5)
            )
            .as_deref(),
            Some(
                "See https://github.com/lorenzolfm/lune/issues/852 for details.\n\nSecond line.\n\n› follow up"
            ),
            "word-wrapped and hard-wrapped lines rejoin cleanly, margin gutter clamps, cursor and footer stay out"
        );
        assert!(
            !reversed_cells(&mut ask, area, SystemTime::UNIX_EPOCH).is_empty(),
            "a completed sweep stays highlighted"
        );
        assert_eq!(
            sweep(
                &mut ask,
                (text.x + 2, second_para_y),
                (text.x + 2, second_para_y)
            ),
            None,
            "a single click copies nothing"
        );
        assert_eq!(reversed_cells(&mut ask, area, SystemTime::UNIX_EPOCH), []);

        assert_eq!(
            sweep(
                &mut ask,
                (hit.x, text.bottom() - 1),
                (area.right(), text.bottom() - 1)
            )
            .as_deref(),
            Some("› follow up"),
            "dragging to the end of the prompt omits the trailing cursor"
        );
        let only_cursor_x = text.x + u16::try_from(sweep::cells("› follow up")).unwrap();
        assert_eq!(
            sweep(
                &mut ask,
                (only_cursor_x, text.bottom() - 1),
                (area.right(), text.bottom() - 1)
            ),
            None,
            "dragging only over the prompt cursor copies nothing"
        );
    }

    #[test]
    fn a_sweep_survives_spinner_ticks_below_it_and_clears_when_text_shifts_or_drag_is_cancelled() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        ask.talk.push(Said::Agent("alpha beta".to_owned()));
        let area = Rect::new(0, 0, 44, 10);
        let t0 = SystemTime::UNIX_EPOCH;
        let t1 = t0 + sidebar::SPIN;
        assert_eq!(reversed_cells(&mut ask, area, t0), []);
        let text = drawn_body(&ask).text().rect();

        assert_eq!(
            sweep(&mut ask, (text.x, text.y), (text.x + 4, text.y)).as_deref(),
            Some("alpha")
        );
        let expected: Vec<(u16, u16)> = (text.x..=text.x + 4).map(|x| (x, text.y)).collect();
        assert_eq!(reversed_cells(&mut ask, area, t0), expected);
        assert_eq!(
            reversed_cells(&mut ask, area, t1),
            expected,
            "spinner animation below the selection keeps the highlight"
        );

        ask.heard(
            turn,
            Heard::Step(Step::Said("more text that shifts the box".to_owned())),
        );
        assert_eq!(
            reversed_cells(&mut ask, area, t1),
            [],
            "new output shifting the box clears the kept highlight"
        );

        let text = drawn_body(&ask).text().rect();
        let left = MouseButton::Left;
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Down(left), text.x, text.y)),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Drag(left), text.x + 4, text.y)),
            Mouse::Active
        );
        assert!(ask.pressed());
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Moved, text.x + 4, text.y)),
            Mouse::Active
        );
        assert!(!ask.pressed());
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Up(left), text.x + 4, text.y)),
            Mouse::Ignored
        );
        assert_eq!(reversed_cells(&mut ask, area, t1), []);

        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Down(left), text.x, text.y)),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Drag(left), text.x + 4, text.y)),
            Mouse::Active
        );
        assert!(ask.pressed());
        let taller = Rect::new(0, 0, 44, 20);
        assert_eq!(
            reversed_cells(&mut ask, taller, t1),
            [],
            "resizing the box mid-drag cancels the drag so release never reads stale coordinates"
        );
        assert!(!ask.pressed());
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Up(left), text.x + 4, text.y)),
            Mouse::Ignored
        );
    }

    #[test]
    fn top_truncation_shifts_cuts_and_does_not_join_onto_the_ellipsis() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let long_command = "cargo nextest run --workspace --profile quick --verbose";
        ask.talk.push(Said::You(
            "first line one two three four five six".to_owned(),
        ));
        ask.talk.push(Said::Agent(
            "paragraph one two three four five six seven eight nine ten eleven twelve".to_owned(),
        ));
        ask.talk.push(Said::Ran {
            id: "toolu_1".to_owned(),
            command: long_command.to_owned(),
            denied: false,
        });
        let area = Rect::new(0, 0, 36, 9);
        let mut buffer = Buffer::empty(area);
        ask.draw(
            &mut buffer,
            area,
            Harness::ClaudeCode,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let text = drawn_body(&ask).text().rect();
        assert_eq!(buffer[(text.x, text.y)].symbol(), "↑");
        assert_eq!(
            sweep(&mut ask, (text.x, text.y), (text.right() - 1, text.y + 1))
                .as_deref()
                .map(|excerpt| excerpt.starts_with("↑ ") && excerpt.contains(" above\n")),
            Some(true),
            "first kept line after top overflow cue starts on a new line"
        );
        let ran_y = (text.y..text.bottom())
            .find(|&y| buffer[(text.x + 2, y)].symbol() == "$")
            .expect("elided command line is visible");
        assert_eq!(
            sweep(&mut ask, (text.x + 4, ran_y), (text.right() - 1, ran_y)).as_deref(),
            Some(long_command),
            "cut offset shifts with top truncation so the full command still copies"
        );
    }

    #[test]
    fn denied_elided_command_copies_uncut_and_talk_stays_capped() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        let long_command = "rm -rf /tmp/very-long-command-path-for-testing-elision";
        for n in 0..(TALK_MAX + 12) {
            ask.heard(turn, Heard::Step(Step::Said(format!("turn {n}"))));
        }
        assert_eq!(ask.talk.len(), TALK_MAX);
        ask.heard(
            turn,
            Heard::Step(Step::Ran {
                id: "toolu_denied".to_owned(),
                command: long_command.to_owned(),
            }),
        );
        ask.heard(turn, Heard::Step(Step::Denied("toolu_denied".to_owned())));
        assert_eq!(ask.talk.len(), TALK_MAX);
        ask.heard(turn, Heard::Ended(Ok(())));
        let area = Rect::new(0, 0, 36, 9);
        let mut buffer = Buffer::empty(area);
        ask.draw(
            &mut buffer,
            area,
            Harness::ClaudeCode,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let text = drawn_body(&ask).text().rect();
        let denied_y = (text.y..text.bottom())
            .find(|&y| buffer[(text.x + 2, y)].symbol() == "✗")
            .expect("denied elided command line is visible");
        assert_eq!(
            sweep(
                &mut ask,
                (text.x + 4, denied_y),
                (text.right() - 1, denied_y)
            )
            .as_deref(),
            Some(long_command),
            "dragging over a denied elided command restores the uncut command"
        );
    }

    #[test]
    fn active_drag_survives_spinner_ticks_but_cancels_on_capped_scroll_or_in_place_denial() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        ask.heard(turn, Heard::Step(Step::Said("line one".to_owned())));
        ask.heard(turn, Heard::Step(Step::Said("line two".to_owned())));
        ask.heard(turn, Heard::Step(Step::Said("line three".to_owned())));
        ask.heard(
            turn,
            Heard::Step(Step::Ran {
                id: "toolu_1".to_owned(),
                command: "cargo test".to_owned(),
            }),
        );

        let area = Rect::new(0, 0, 36, 9);
        let t0 = SystemTime::UNIX_EPOCH;
        let t1 = t0 + sidebar::SPIN;
        assert_eq!(reversed_cells(&mut ask, area, t0), []);
        let text_before = drawn_body(&ask).text().rect();
        let left = MouseButton::Left;

        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Down(left),
                text_before.x,
                text_before.y + 1
            )),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Drag(left),
                text_before.x + 5,
                text_before.y + 1
            )),
            Mouse::Active
        );
        assert!(
            !reversed_cells(&mut ask, area, t1).is_empty(),
            "spinner tick below the drag keeps the active drag"
        );
        assert!(ask.pressed());

        ask.heard(turn, Heard::Step(Step::Denied("toolu_1".to_owned())));
        assert_eq!(
            reversed_cells(&mut ask, area, t1),
            [],
            "in-place command denial cancels an active drag even when box geometry is unchanged"
        );
        assert_eq!(drawn_body(&ask).text().rect(), text_before);
        assert!(!ask.pressed());
        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Up(left),
                text_before.x + 5,
                text_before.y + 1
            )),
            Mouse::Ignored
        );

        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Down(left),
                text_before.x,
                text_before.y + 1
            )),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Drag(left),
                text_before.x + 5,
                text_before.y + 1
            )),
            Mouse::Active
        );
        assert!(ask.pressed());

        ask.heard(
            turn,
            Heard::Step(Step::Said("scrolled new output".to_owned())),
        );
        assert_eq!(
            reversed_cells(&mut ask, area, t1),
            [],
            "capped-height scrolling cancels an active drag instead of copying shifted text"
        );
        assert_eq!(drawn_body(&ask).text().rect(), text_before);
        assert!(!ask.pressed());
        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Up(left),
                text_before.x + 5,
                text_before.y + 1
            )),
            Mouse::Ignored
        );
    }

    #[test]
    fn mid_frame_mouse_events_and_same_top_vertical_shrink_still_invalidate_selection() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        ask.heard(turn, Heard::Step(Step::Said("same line".to_owned())));
        ask.heard(turn, Heard::Step(Step::Said("same line".to_owned())));
        ask.heard(turn, Heard::Step(Step::Said("same line".to_owned())));
        ask.heard(
            turn,
            Heard::Step(Step::Ran {
                id: "toolu_1".to_owned(),
                command: "cargo test".to_owned(),
            }),
        );

        let area = Rect::new(0, 0, 36, 9);
        let t0 = SystemTime::UNIX_EPOCH;
        assert_eq!(reversed_cells(&mut ask, area, t0), []);
        let text = drawn_body(&ask).text().rect();
        let left = MouseButton::Left;

        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Down(left), text.x, text.y + 1)),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Drag(left), text.x + 4, text.y + 1)),
            Mouse::Active
        );
        ask.heard(turn, Heard::Step(Step::Denied("toolu_1".to_owned())));
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Drag(left), text.x + 6, text.y + 1)),
            Mouse::Active
        );
        assert_eq!(
            reversed_cells(&mut ask, area, t0),
            [],
            "an active drag is still cancelled on the next paint even when Drag arrived after Denied"
        );
        assert!(!ask.pressed());

        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Down(left), text.x, text.y + 1)),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Drag(left), text.x + 4, text.y + 1)),
            Mouse::Active
        );
        ask.heard(turn, Heard::Step(Step::Said("same line".to_owned())));
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Up(left), text.x + 4, text.y + 1)),
            Mouse::Copied(Excerpt::of("same".to_owned()).unwrap())
        );
        assert_eq!(
            reversed_cells(&mut ask, area, t0),
            [],
            "a highlight completed before paint clears once the scrolled BodyVersion paints"
        );

        let before_shrink = drawn_body(&ask).text().rect();
        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Down(left),
                before_shrink.x,
                before_shrink.y
            )),
            Mouse::Started
        );
        assert_eq!(
            ask.mouse(mouse(
                MouseEventKind::Drag(left),
                before_shrink.x + 1,
                before_shrink.y
            )),
            Mouse::Active
        );
        let shorter = Rect::new(0, 0, 36, 8);
        assert_eq!(
            reversed_cells(&mut ask, shorter, t0),
            [],
            "vertical shrink cancels an active drag even when text_y is unchanged"
        );
        let after_shrink = drawn_body(&ask).text().rect();
        assert_eq!(
            (after_shrink.x, after_shrink.y, after_shrink.width),
            (before_shrink.x, before_shrink.y, before_shrink.width)
        );
        assert!(after_shrink.height < before_shrink.height);
        assert!(!ask.pressed());
    }

    #[test]
    fn general_ask_box_warns_upfront_for_unsupported_harnesses_and_switches_on_tab() {
        for unsupported in [Harness::Codex, Harness::Antigravity] {
            let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
            let area = Rect::new(0, 0, 72, 12);
            let mut buffer = Buffer::empty(area);
            ask.draw(
                &mut buffer,
                area,
                unsupported,
                SystemTime::UNIX_EPOCH,
                false,
            );
            let text = (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("claude") && text.contains("pi"),
                "upfront notice names supported harnesses:\n{text}"
            );
            assert!(
                text.contains(unsupported.program()),
                "upfront notice names active unsupported harness:\n{text}"
            );
            assert!(
                text.contains("<TAB>"),
                "upfront notice shows Tab harness switcher:\n{text}"
            );

            typed(&mut ask, "status?");
            let mut turns = None;
            assert!(
                ask.prepare_turn(&mut turns, Marked::default(), unsupported)
                    .is_none(),
                "prepare_turn refuses unsupported harness instead of spawning claude"
            );
            assert_eq!(
                ask.typed.as_str(),
                "status?",
                "typed input is preserved on refusal"
            );
            assert_eq!(
                ask.key(&key(KeyCode::Tab)),
                Keyed::SwitchAgent,
                "Tab requests switching agent in unpinned general ask"
            );
            assert_eq!(ask.typed.as_str(), "status?", "Tab preserves typed input");
            assert!(
                ask.prepare_turn(&mut turns, Marked::default(), Harness::Pi)
                    .is_some(),
                "sending succeeds after switching to a supported harness"
            );
        }
    }

    #[test]
    fn an_unstarted_ask_names_the_agent_tab_switches_and_a_started_one_does_not() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let said = |ask: &mut Ask, picked| {
            let area = Rect::new(0, 0, 72, 12);
            let mut buffer = Buffer::empty(area);
            ask.draw(&mut buffer, area, picked, SystemTime::UNIX_EPOCH, false);
            buffer
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        };
        for picked in Harness::ALL {
            let drawn = said(&mut ask, picked);
            assert!(drawn.contains(picked.program()), "{drawn}");
            assert!(drawn.contains("<TAB>"), "{drawn}");
        }

        typed(&mut ask, "status?");
        let mut turns = None;
        let turn = ask
            .prepare_turn(&mut turns, Marked::default(), Harness::Pi)
            .expect("pi runs a general ask")
            .turn;
        assert_eq!(ask.key(&key(KeyCode::Tab)), Keyed::Nothing);
        assert!(!said(&mut ask, Harness::Pi).contains("<TAB>"));
        let id = SessionId::parse("7c221111-2222-4333-8444-555555555555").unwrap();
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id,
                runner: Harness::Pi,
            }),
        );
        ask.heard(turn, Heard::Ended(Ok(())));
        assert_eq!(ask.key(&key(KeyCode::Tab)), Keyed::Nothing);
        assert!(!said(&mut ask, Harness::Codex).contains("<TAB>"));
    }

    #[test]
    fn a_session_run_by_an_agent_a_general_ask_cannot_resume_is_said() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        let id = SessionId::parse("7c221111-2222-4333-8444-555555555555").unwrap();
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id,
                runner: Harness::Codex,
            }),
        );
        assert_eq!(general_pinned(&ask), None);
        assert!(
            ask.talk
                .latest_reply()
                .is_some_and(|said| said.contains("not kept") && said.contains("codex")),
            "{:?}",
            ask.talk
        );
    }

    #[test]
    fn an_ask_box_of_any_size_draws_for_every_agent() {
        for picked in Harness::ALL {
            let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
            typed(&mut ask, "what is each agent doing?");
            for width in 0..70 {
                for height in 0..14 {
                    let area = Rect::new(0, 0, width, height);
                    let mut buffer = Buffer::empty(area);
                    ask.draw(&mut buffer, area, picked, SystemTime::UNIX_EPOCH, false);
                }
            }
        }
    }

    #[test]
    fn latest_reply_prefers_agent_falls_back_to_wrong_and_alt_y_copies() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let alt_y = key_event(
            KeyCode::Char('y'),
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Press,
        );
        let alt_y_repeat = key_event(
            KeyCode::Char('y'),
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Repeat,
        );

        assert!(!ask.has_reply());
        assert_eq!(ask.latest_reply(), None);
        assert_eq!(ask.key(&alt_y), Keyed::Nothing);
        assert_eq!(docked(&mut ask, &alt_y), DockedKeyed::Ignored);

        ask.talk.push(Said::You("check status".to_owned()));
        assert!(!ask.has_reply());
        assert_eq!(ask.key(&alt_y), Keyed::Nothing);

        ask.talk.push(Said::Wrong("network timeout".to_owned()));
        assert!(ask.has_reply());
        assert_eq!(
            ask.latest_reply(),
            Excerpt::of("network timeout".to_owned())
        );
        assert_eq!(
            ask.key(&alt_y),
            Keyed::Copy(Excerpt::of("network timeout".to_owned()).unwrap())
        );
        assert_eq!(
            docked(&mut ask, &alt_y),
            DockedKeyed::Copy(Excerpt::of("network timeout".to_owned()).unwrap())
        );
        assert_eq!(ask.key(&alt_y_repeat), Keyed::Nothing);
        assert_eq!(docked(&mut ask, &alt_y_repeat), DockedKeyed::Ignored);

        ask.talk.push(Said::Agent("first answer".to_owned()));
        ask.talk.push(Said::Wrong("later warning".to_owned()));
        assert_eq!(ask.latest_reply(), Excerpt::of("first answer".to_owned()));

        ask.talk.push(Said::Agent("latest answer".to_owned()));
        assert_eq!(ask.latest_reply(), Excerpt::of("latest answer".to_owned()));
        assert_eq!(
            ask.key(&alt_y),
            Keyed::Copy(Excerpt::of("latest answer".to_owned()).unwrap())
        );
    }

    #[test]
    fn copy_stays_clickable_when_only_the_footer_fits() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.talk.push(Said::Agent("reply".to_owned()));
        let wall = SystemTime::UNIX_EPOCH;
        for (height, docked) in [(4, false), (3, true)] {
            let area = Rect::new(5, 2, 100, height);
            let mut buffer = Buffer::empty(area);
            if docked {
                ask.draw_docked(
                    &mut buffer,
                    area,
                    height,
                    "",
                    &[(Hint::Alt('y'), "Copy")],
                    true,
                    wall,
                );
            } else {
                ask.draw(&mut buffer, area, Harness::ClaudeCode, wall, false);
            }
            let y = area.bottom() - 2;
            let x = (area.left()..area.right() - 1)
                .find(|&x| buffer[(x, y)].symbol() == "C" && buffer[(x + 1, y)].symbol() == "o")
                .expect("Copy is visible");
            let down = mouse(MouseEventKind::Down(MouseButton::Left), x, y);
            assert_eq!(
                ask.mouse(down),
                Mouse::Copied(Excerpt::of("reply".to_owned()).unwrap())
            );
            ask.unshown();
            assert_eq!(ask.mouse(down), Mouse::Ignored);
        }
    }

    #[test]
    fn clicking_the_floating_copy_hint_copies_latest_reply_without_dragging() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let area = Rect::new(0, 0, 72, 12);
        let t0 = SystemTime::UNIX_EPOCH;
        let mut before = Buffer::empty(area);
        ask.draw(&mut before, area, Harness::ClaudeCode, t0, false);
        let before_text: String = (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| before[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!before_text.contains("Copy"), "{before_text}");

        ask.talk
            .push(Said::Agent("Final answer to copy.".to_owned()));
        let mut after = Buffer::empty(area);
        ask.draw(&mut after, area, Harness::ClaudeCode, t0, false);
        let (copy_x, copy_y) = (area.top()..area.bottom())
            .find_map(|y| {
                let cells: Vec<&str> = (area.left()..area.right())
                    .map(|x| after[(x, y)].symbol())
                    .collect();
                cells
                    .windows(4)
                    .position(|window| window == ["C", "o", "p", "y"])
                    .map(|col| (area.left() + u16::try_from(col).unwrap(), y))
            })
            .expect("floating Ask footer draws Copy hint when a reply exists");

        let left = MouseButton::Left;
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Down(left), copy_x, copy_y)),
            Mouse::Copied(Excerpt::of("Final answer to copy.".to_owned()).unwrap())
        );
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::Up(left), copy_x, copy_y)),
            Mouse::Ignored
        );
    }

    #[test]
    fn cached_layout_reuses_talk_body_and_page_across_idle_spinner_edits_denials_and_resizes() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.talk.push(Said::You("check the status".to_owned()));
        ask.talk.push(Said::Ran {
            id: "toolu_1".to_owned(),
            command: "cargo test -p lune".to_owned(),
            denied: false,
        });
        ask.talk.push(Said::Agent(
            "All checks passed across the workspace with no warnings.".to_owned(),
        ));
        typed(&mut ask, "next");

        let area = Rect::new(0, 0, 72, 16);
        let t0 = SystemTime::UNIX_EPOCH;
        let mut first = Buffer::empty(area);
        ask.draw(&mut first, area, Harness::ClaudeCode, t0, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 1,
                page_rebuilds: 1,
            }
        );

        for frame in 1..=10u64 {
            let wall = t0 + std::time::Duration::from_millis(frame * 100);
            let mut next = Buffer::empty(area);
            ask.draw(&mut next, area, Harness::ClaudeCode, wall, false);
            assert_eq!(next, first);
        }
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 1,
                page_rebuilds: 1,
            },
            "repeated idle frames reuse talk, body, and ShownBody"
        );

        ask.key(&key(KeyCode::Char('!')));
        let mut buffer = Buffer::empty(area);
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 2,
                page_rebuilds: 2,
            },
            "typing rebuilds body and page without rewrapping talk"
        );

        ask.paste(" more");
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
        ask.dictated("words");
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
        ask.key(&key(KeyCode::Backspace));
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 5,
                page_rebuilds: 5,
            }
        );

        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 6,
                page_rebuilds: 6,
            }
        );
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 6,
                page_rebuilds: 6,
            },
            "repeated draw within the same spinner frame reuses body and page"
        );
        for frame in 1..=5u64 {
            let wall = t0 + std::time::Duration::from_millis(frame * 100);
            ask.draw(&mut buffer, area, Harness::ClaudeCode, wall, false);
        }
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 11,
                page_rebuilds: 11,
            },
            "10 Hz spinner ticks never rewrap talk"
        );

        let t5 = t0 + std::time::Duration::from_millis(500);
        let id = SessionId::parse("7c221111-2222-4333-8444-555555555555").unwrap();
        ask.heard(
            turn,
            Heard::Step(Step::Session {
                id,
                runner: Harness::Pi,
            }),
        );
        let mut harness_buf = Buffer::empty(area);
        ask.draw(&mut harness_buf, area, Harness::ClaudeCode, t5, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 1,
                body_rebuilds: 12,
                page_rebuilds: 12,
            },
            "mid-turn harness update invalidates body without rewrapping talk"
        );
        let rendered: String = harness_buf
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(rendered.contains("Asking pi…"), "{rendered}");

        ask.heard(turn, Heard::Step(Step::Denied("toolu_1".to_owned())));
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t5, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 2,
                body_rebuilds: 13,
                page_rebuilds: 13,
            },
            "Said::Ran denial invalidates talk, body, and page"
        );

        let shifted = Rect::new(4, 2, 72, 16);
        let mut shifted_buf = Buffer::empty(shifted);
        let before_rect = drawn_body(&ask).text().rect();
        ask.draw(&mut shifted_buf, shifted, Harness::ClaudeCode, t5, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 2,
                body_rebuilds: 13,
                page_rebuilds: 14,
            },
            "shifting box position rebuilds ShownBody without rewrapping or rebuilding body"
        );
        let after_rect = drawn_body(&ask).text().rect();
        assert_eq!(
            (after_rect.x, after_rect.y),
            (before_rect.x + 4, before_rect.y + 2)
        );

        ask.unshown();
        ask.draw(&mut shifted_buf, shifted, Harness::ClaudeCode, t5, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 2,
                body_rebuilds: 13,
                page_rebuilds: 15,
            },
            "redrawing after unshown rebuilds ShownBody without rewrapping"
        );

        let resized = Rect::new(0, 0, 56, 12);
        let mut resized_buf = Buffer::empty(resized);
        ask.draw(&mut resized_buf, resized, Harness::ClaudeCode, t5, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 3,
                body_rebuilds: 14,
                page_rebuilds: 16,
            },
            "resizing terminal rewraps talk and rebuilds body and page"
        );
        ask.draw(&mut resized_buf, resized, Harness::ClaudeCode, t5, false);
        assert_eq!(
            ask.layout_stats(),
            LayoutStats {
                talk_wraps: 3,
                body_rebuilds: 14,
                page_rebuilds: 16,
            }
        );

        ask.heard(turn, Heard::Ended(Ok(())));
        let docked_area = Rect::new(0, 0, 64, 14);
        let mut docked_buf = Buffer::empty(docked_area);
        let hints = [(Hint::Enter, "Send")];
        ask.draw_docked(&mut docked_buf, docked_area, 10, "", &hints, true, t5);
        let after_docked = ask.layout_stats();
        ask.draw_docked(&mut docked_buf, docked_area, 10, "", &hints, true, t5);
        assert_eq!(
            ask.layout_stats(),
            after_docked,
            "repeated draw_docked frames reuse cached body and page"
        );
        ask.draw_docked(&mut docked_buf, docked_area, 10, "", &hints, false, t5);
        assert_eq!(
            ask.layout_stats(),
            after_docked,
            "toggling docked cursor reuses body and page"
        );

        let _ = ask.in_a_turn(Harness::ClaudeCode, Some(2));
        ask.draw_docked(&mut docked_buf, docked_area, 10, "", &hints, true, t5);
        let turning_docked = ask.layout_stats();
        ask.draw_docked(&mut docked_buf, docked_area, 10, "", &hints, false, t5);
        assert_eq!(
            ask.layout_stats(),
            turning_docked,
            "toggling docked cursor mid-turn reuses body and page"
        );
    }

    #[test]
    fn talk_cache_bounds_long_messages_and_matches_truncated_output() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let long_reply = (1..=120)
            .map(|n| format!("line {n}: cached talk rows stay bounded by box height"))
            .collect::<Vec<_>>()
            .join("\n");
        ask.talk.push(Said::Agent(long_reply));
        typed(&mut ask, "next");

        let area = Rect::new(0, 0, 64, 12);
        let t0 = SystemTime::UNIX_EPOCH;
        let mut buffer = Buffer::empty(area);
        ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);

        let talk_cache = ask
            .layout
            .as_deref()
            .and_then(|layout| layout.talk.as_ref())
            .expect("talk cache was populated");
        assert!(
            talk_cache.rows.len() >= 120,
            "talk cache retains full wrapped history for scrollback, got {}",
            talk_cache.rows.len(),
        );
        let lines = shown(&mut ask, 64, 12);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("↑ ") && line.contains(" lines above")),
            "long reply shows top overflow cue with count: {lines:#?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("line 120:")),
            "long reply preserves trailing lines: {lines:#?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("› next ")),
            "prompt remains visible below truncated talk: {lines:#?}"
        );
    }

    #[test]
    fn prepare_turn_refusal_updates_cached_prompt_when_input_is_trimmed() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        typed(&mut ask, "  status?  ");
        let area = Rect::new(0, 0, 72, 12);
        let t0 = SystemTime::UNIX_EPOCH;
        let mut before = Buffer::empty(area);
        ask.draw(&mut before, area, Harness::Codex, t0, false);

        let mut turns = None;
        assert!(
            ask.prepare_turn(&mut turns, Marked::default(), Harness::Codex)
                .is_none()
        );
        let lines = shown(&mut ask, 72, 12);
        assert!(
            lines.iter().any(|line| line.contains("› status? ")),
            "trimmed prompt renders after refusal: {lines:#?}"
        );
    }

    #[test]
    fn cursor_editing_paste_dictation_and_wrapped_cursor_placement() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        typed(&mut ask, "café bug");
        let area = Rect::new(0, 0, 50, 12);
        let t0 = SystemTime::UNIX_EPOCH;
        let mut buf = Buffer::empty(area);
        let (_, end_cursor) = ask.draw(&mut buf, area, Harness::ClaudeCode, t0, false);
        let end_cursor = end_cursor.expect("prompt reports cursor");

        assert_eq!(ask.key(&key(KeyCode::Left)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::Left)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::Left)), Keyed::Nothing);
        let stats_before_move = ask.layout_stats();
        let mut after_left_buf = Buffer::empty(area);
        let (_, left_cursor) = ask.draw(&mut after_left_buf, area, Harness::ClaudeCode, t0, false);
        let left_cursor = left_cursor.expect("cursor after Left");
        assert_eq!(left_cursor.position.y, end_cursor.position.y);
        assert_eq!(left_cursor.position.x, end_cursor.position.x - 3);
        assert_eq!(
            ask.layout_stats().body_rebuilds,
            stats_before_move.body_rebuilds
        );

        ask.paste("red");
        assert_eq!(ask.key(&key(KeyCode::Char(' '))), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "café red bug");

        assert_eq!(ask.key(&key(KeyCode::Home)), Keyed::Nothing);
        let mut home_buf = Buffer::empty(area);
        let (_, home_cursor) = ask.draw(&mut home_buf, area, Harness::ClaudeCode, t0, false);
        let home_cursor = home_cursor.expect("cursor after Home");
        assert_eq!(home_cursor.position.y, end_cursor.position.y);
        assert_eq!(home_cursor.position.x, end_cursor.position.x - 8);

        ask.dictated("fix");
        assert_eq!(ask.typed.as_str(), "fix café red bug");

        let mut docked_buf = Buffer::empty(area);
        let (_, _, docked_before) =
            ask.draw_docked(&mut docked_buf, area, 8, "home", &[], true, t0);
        let docked_before = docked_before.expect("docked prompt reports cursor");
        let docked_rebuilds = ask.layout_stats().body_rebuilds;
        assert_eq!(docked(&mut ask, &key(KeyCode::Home)), DockedKeyed::Changed);
        let mut docked_after_buf = Buffer::empty(area);
        let (_, _, docked_after) =
            ask.draw_docked(&mut docked_after_buf, area, 8, "home", &[], true, t0);
        let docked_after = docked_after.expect("docked cursor after Home");
        assert_eq!(docked_after.position.y, docked_before.position.y);
        assert!(docked_after.position.x < docked_before.position.x);
        assert_eq!(ask.layout_stats().body_rebuilds, docked_rebuilds);

        assert_eq!(ask.key(&key(KeyCode::End)), Keyed::Nothing);
        assert_eq!(
            ask.key(&key_event(
                KeyCode::Char('w'),
                KeyModifiers::CONTROL,
                crossterm::event::KeyEventKind::Press,
            )),
            Keyed::Nothing
        );
        assert_eq!(ask.typed.as_str(), "fix café red ");
        assert_eq!(
            ask.key(&key_event(
                KeyCode::Char('a'),
                KeyModifiers::CONTROL,
                crossterm::event::KeyEventKind::Press,
            )),
            Keyed::Nothing
        );
        assert_eq!(ask.key(&key(KeyCode::Delete)), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "ix café red ");
        assert_eq!(
            ask.key(&key_event(
                KeyCode::Char('e'),
                KeyModifiers::CONTROL,
                crossterm::event::KeyEventKind::Press,
            )),
            Keyed::Nothing
        );
        assert_eq!(
            ask.key(&key_event(
                KeyCode::Char('u'),
                KeyModifiers::CONTROL,
                crossterm::event::KeyEventKind::Press,
            )),
            Keyed::Nothing
        );
        assert_eq!(ask.typed.as_str(), "");
    }

    #[test]
    fn the_cursor_stays_on_its_character_where_the_prompt_overflows() {
        let words: Vec<String> = (0..60).map(|at| format!("w{at}")).collect();
        let text = words.join(" ");
        let t0 = SystemTime::UNIX_EPOCH;
        for (talks, height, docked) in [
            (false, 9, false),
            (true, 9, false),
            (true, 12, false),
            (false, 7, true),
            (true, 7, true),
        ] {
            let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
            if talks {
                ask.talk.push(Said::Agent("a reply".to_owned()));
            }
            ask.paste(&text);
            let area = Rect::new(0, 0, 40, height);
            for (at, expected) in text.char_indices().rev() {
                assert_eq!(ask.key(&key(KeyCode::Left)), Keyed::Nothing);
                let mut buffer = Buffer::empty(area);
                let cursor = if docked {
                    ask.draw_docked(&mut buffer, area, height, "home", &[], true, t0)
                        .2
                } else {
                    ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false)
                        .1
                };
                let cursor = cursor.expect("prompt reports cursor");
                if expected != ' ' {
                    assert_eq!(
                        buffer[cursor.position].symbol(),
                        expected.to_string(),
                        "at {at} in {height} rows, docked {docked}, after talk {talks}"
                    );
                }
            }
        }
    }

    #[test]
    fn esc_discard_guard_requires_second_esc_for_non_empty_draft() {
        let mut empty = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        assert_eq!(empty.key(&key(KeyCode::Esc)), Keyed::Dismiss);

        let mut ask = Ask::new(AskId::of(2), &view_row(), Path::new("/w"));
        typed(&mut ask, "draft");
        assert_eq!(ask.key(&key(KeyCode::Esc)), Keyed::Nothing);
        let armed_lines = shown(&mut ask, 50, 10);
        assert!(
            armed_lines
                .iter()
                .any(|line| line.contains("Press again to discard")),
            "footer hint should ask for second Esc: {armed_lines:#?}"
        );

        assert_eq!(ask.key(&key(KeyCode::Left)), Keyed::Nothing);
        let disarmed_lines = shown(&mut ask, 50, 10);
        assert!(
            !disarmed_lines
                .iter()
                .any(|line| line.contains("Press again to discard")),
            "another key disarms confirmation: {disarmed_lines:#?}"
        );

        assert_eq!(ask.key(&key(KeyCode::Esc)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::Esc)), Keyed::Dismiss);

        let mut ctrl_c = Ask::new(AskId::of(3), &view_row(), Path::new("/w"));
        typed(&mut ctrl_c, "draft");
        let interrupt = key_event(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            crossterm::event::KeyEventKind::Press,
        );
        assert_eq!(ctrl_c.key(&interrupt), Keyed::Dismiss);
    }

    #[test]
    fn alt_u_in_ask_reads_immediately_or_once_written_and_resets_for_new_replies() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::Nothing);

        let first = ask.in_a_turn(Harness::ClaudeCode, None);
        assert!(ask.offers_read_aloud());
        assert_eq!(
            ask.heard(first, Heard::Step(Step::Said("First answer.".to_owned()))),
            None
        );
        assert_eq!(ask.heard(first, Heard::Ended(Ok(()))), None);
        assert!(ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::Now("First answer.".to_owned()));
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::AskedBefore);

        let second = ask.in_a_turn(Harness::ClaudeCode, None);
        assert!(ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::OnceWritten);
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::AskedBefore);
        assert_eq!(
            ask.heard(second, Heard::Step(Step::Said("Second answer.".to_owned()))),
            None
        );
        assert_eq!(
            ask.heard(second, Heard::Ended(Ok(()))),
            Some("Second answer.".to_owned())
        );
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::AskedBefore);

        let third = ask.in_a_turn(Harness::ClaudeCode, None);
        assert_eq!(ask.read_aloud(), ReadAloud::OnceWritten);
        ask.stop(AskId::of(2));
        assert!(!ask.turning());
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::AskedBefore);
        assert_eq!(ask.heard(third, Heard::Ended(Ok(()))), None);

        let silent = ask.in_a_turn(Harness::ClaudeCode, None);
        assert_eq!(ask.read_aloud(), ReadAloud::OnceWritten);
        assert_eq!(
            ask.heard(
                silent,
                Heard::Step(Step::Ran {
                    id: "tool_1".to_owned(),
                    command: "ls".to_owned(),
                }),
            ),
            None
        );
        assert_eq!(ask.heard(silent, Heard::Ended(Ok(()))), None);
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::AskedBefore);

        let failing_after_reply = ask.in_a_turn(Harness::ClaudeCode, None);
        assert_eq!(ask.read_aloud(), ReadAloud::OnceWritten);
        assert_eq!(
            ask.heard(
                failing_after_reply,
                Heard::Ended(Err("ask: timed out".to_owned())),
            ),
            Some("ask: timed out".to_owned())
        );
        assert!(!ask.offers_read_aloud());
        assert_eq!(ask.read_aloud(), ReadAloud::AskedBefore);

        let mut failed = Ask::new(AskId::of(3), &view_row(), Path::new("/w"));
        let failing = failed.in_a_turn(Harness::ClaudeCode, None);
        assert_eq!(failed.read_aloud(), ReadAloud::OnceWritten);
        assert_eq!(
            failed.heard(failing, Heard::Ended(Err("ask: failed".to_owned()))),
            Some("ask: failed".to_owned())
        );
        assert_eq!(failed.read_aloud(), ReadAloud::AskedBefore);
    }

    #[test]
    fn ask_footer_offers_alt_u_when_readable_shows_queued_text_and_clicks_read_aloud() {
        let footer = |ask: &mut Ask, reads: bool| {
            let area = Rect::new(0, 0, 84, 12);
            let mut buffer = Buffer::empty(area);
            ask.draw(
                &mut buffer,
                area,
                Harness::ClaudeCode,
                SystemTime::UNIX_EPOCH,
                reads,
            );
            (0..area.height)
                .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect())
                .collect::<Vec<String>>()
        };

        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        assert!(
            !footer(&mut ask, true)
                .iter()
                .any(|row| row.contains("Read aloud"))
        );

        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        assert!(
            footer(&mut ask, true)
                .iter()
                .any(|row| row.contains("<Alt u> - Read aloud"))
        );
        assert!(
            !footer(&mut ask, false)
                .iter()
                .any(|row| row.contains("Read aloud"))
        );

        let area = Rect::new(0, 0, 84, 12);
        let mut buffer = Buffer::empty(area);
        ask.draw(
            &mut buffer,
            area,
            Harness::ClaudeCode,
            SystemTime::UNIX_EPOCH,
            true,
        );
        let (read_x, read_y) = (area.top()..area.bottom())
            .find_map(|y| {
                let cells: Vec<&str> = (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                cells
                    .windows(10)
                    .position(|window| window == ["R", "e", "a", "d", " ", "a", "l", "o", "u", "d"])
                    .map(|col| (area.left() + u16::try_from(col).unwrap(), y))
            })
            .expect("Ask overlay footer draws Read aloud hint");
        assert_eq!(
            ask.mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: read_x,
                row: read_y,
                modifiers: KeyModifiers::NONE,
            }),
            Mouse::ReadAloud
        );

        assert_eq!(ask.read_aloud(), ReadAloud::OnceWritten);
        assert_eq!(
            ask.mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: read_x,
                row: read_y,
                modifiers: KeyModifiers::NONE,
            }),
            Mouse::Ignored
        );
        let queued_rows = footer(&mut ask, true);
        assert!(
            queued_rows
                .iter()
                .any(|row| row.contains("It is read aloud once written.")),
            "{queued_rows:#?}"
        );
        assert!(
            !queued_rows.iter().any(|row| row.contains("Read aloud")),
            "{queued_rows:#?}"
        );

        assert_eq!(
            ask.heard(turn, Heard::Step(Step::Said("Done.".to_owned()))),
            None
        );
        assert_eq!(
            ask.heard(turn, Heard::Ended(Ok(()))),
            Some("Done.".to_owned())
        );
        assert!(
            !footer(&mut ask, true)
                .iter()
                .any(|row| row.contains("Read aloud"))
        );
    }

    #[test]
    fn floating_ask_scrollback_overflow_cues_clamping_and_snap_to_bottom() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let long_reply = (1..=20)
            .map(|n| format!("reply line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        ask.talk.push(Said::Agent(long_reply));
        typed(&mut ask, "draft");

        let area = Rect::new(0, 0, 100, 12);
        let t0 = SystemTime::UNIX_EPOCH;
        let render = |ask: &mut Ask| {
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
            let rows: Vec<String> = (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect()
                })
                .collect();
            (buffer, rows, cursor)
        };

        let (_, bottom_rows, bottom_cursor) = render(&mut ask);
        let bottom_cursor = bottom_cursor.expect("prompt reports cursor at bottom");
        assert!(
            bottom_rows
                .iter()
                .any(|row| row.contains("↑ ") && row.contains(" lines above")),
            "{bottom_rows:#?}"
        );
        assert!(
            !bottom_rows.iter().any(|row| row.contains("below")),
            "{bottom_rows:#?}"
        );
        assert!(
            bottom_rows.iter().any(|row| row.contains("<↓↑>")),
            "floating Ask footer shows scroll hint when overflowing: {bottom_rows:#?}"
        );
        assert!(
            bottom_rows.iter().any(|row| row.contains("reply line 20")),
            "{bottom_rows:#?}"
        );
        assert!(
            bottom_rows.iter().any(|row| row.contains("› draft")),
            "{bottom_rows:#?}"
        );

        assert_eq!(ask.key(&key(KeyCode::PageUp)), Keyed::Nothing);
        let (_, mid_rows, mid_cursor) = render(&mut ask);
        assert_eq!(
            mid_cursor.expect("prompt cursor stays pinned").position,
            bottom_cursor.position
        );
        assert!(
            mid_rows.iter().any(|row| row.contains(" above")),
            "{mid_rows:#?}"
        );
        assert!(
            mid_rows.iter().any(|row| row.contains(" below")),
            "{mid_rows:#?}"
        );

        let text = drawn_body(&ask).text().rect();
        let visible_reply_y = (text.y..text.bottom())
            .find(|&y| {
                let row = &mid_rows[usize::from(y - area.y)];
                row.contains("reply line ")
            })
            .expect("a scrolled reply line is visible");
        let expected_line = mid_rows[usize::from(visible_reply_y - area.y)]
            .trim_matches(['│', ' '])
            .to_owned();
        assert_eq!(
            sweep(
                &mut ask,
                (text.x, visible_reply_y),
                (text.right() - 1, visible_reply_y)
            )
            .as_deref(),
            Some(expected_line.as_str()),
            "drag-to-copy selects exact visible text at non-zero scroll offset"
        );
        assert_ne!(reversed_cells(&mut ask, area, t0), []);

        assert_eq!(ask.key(&key(KeyCode::Up)), Keyed::Nothing);
        assert_eq!(
            reversed_cells(&mut ask, area, t0),
            [],
            "scrolling clears active text selection"
        );

        for _ in 0..40 {
            assert_eq!(ask.key(&key(KeyCode::PageUp)), Keyed::Nothing);
        }
        let (_, top_rows, _) = render(&mut ask);
        assert!(
            top_rows.iter().any(|row| row.contains("reply line 01")),
            "scrolling to top reveals the first line: {top_rows:#?}"
        );
        assert!(
            !top_rows.iter().any(|row| row.contains("above")),
            "top overflow cue disappears at the top: {top_rows:#?}"
        );
        assert!(
            top_rows.iter().any(|row| row.contains(" below")),
            "bottom overflow cue shows hidden lines below: {top_rows:#?}"
        );

        let top_scroll = ask.scroll;
        assert!(top_scroll > 0);
        assert_eq!(ask.key(&key(KeyCode::Down)), Keyed::Nothing);
        assert_eq!(
            ask.scroll,
            top_scroll - 1,
            "clamped top scroll moves down immediately on a single Down press"
        );

        assert_eq!(
            ask.key(&key_event(
                KeyCode::Char('u'),
                KeyModifiers::CONTROL,
                crossterm::event::KeyEventKind::Press,
            )),
            Keyed::Nothing
        );
        assert_eq!(ask.typed.as_str(), "");
        assert_eq!(ask.scroll, 0, "Ctrl+U clears prompt and snaps to bottom");

        assert_eq!(ask.key(&key(KeyCode::Up)), Keyed::Nothing);
        assert!(ask.scroll > 0);
        assert_eq!(ask.key(&key(KeyCode::Char('x'))), Keyed::Nothing);
        assert_eq!(ask.scroll, 0, "typing snaps scroll back to bottom");
    }

    #[test]
    fn docked_ask_scrollback_uses_shift_arrows_page_keys_and_wheel_while_leaving_bare_arrows() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let long_reply = (1..=18)
            .map(|n| format!("docked line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        ask.talk.push(Said::Agent(long_reply));

        let area = Rect::new(0, 0, 72, 16);
        let most = 9;
        let hints = [(Hint::Moves, "Move"), (Hint::Enter, "Send")];
        let t0 = SystemTime::UNIX_EPOCH;
        let render = |ask: &mut Ask| {
            let mut buffer = Buffer::empty(area);
            ask.draw_docked(&mut buffer, area, most, "home", &hints, true, t0);
            (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };

        let initial = render(&mut ask);
        assert!(
            initial
                .iter()
                .any(|row| row.contains("<Pg↑↓>") && row.contains("Scroll")),
            "docked footer shows scroll hint when overflowing: {initial:#?}"
        );
        assert_eq!(docked(&mut ask, &key(KeyCode::Up)), DockedKeyed::Ignored);
        assert_eq!(docked(&mut ask, &key(KeyCode::Down)), DockedKeyed::Ignored);
        assert_eq!(ask.scroll, 0);

        let shift_up = key_event(
            KeyCode::Up,
            KeyModifiers::SHIFT,
            crossterm::event::KeyEventKind::Press,
        );
        let shift_down = key_event(
            KeyCode::Down,
            KeyModifiers::SHIFT,
            crossterm::event::KeyEventKind::Press,
        );
        assert_eq!(docked(&mut ask, &shift_up), DockedKeyed::Changed);
        assert_eq!(ask.scroll, 1);
        assert_eq!(
            docked(&mut ask, &key(KeyCode::PageUp)),
            DockedKeyed::Changed
        );
        assert!(ask.scroll > 1);
        assert_eq!(docked(&mut ask, &shift_down), DockedKeyed::Changed);
        let after_shift_down = ask.scroll;
        assert_eq!(
            docked(&mut ask, &key(KeyCode::PageDown)),
            DockedKeyed::Changed
        );
        assert!(ask.scroll < after_shift_down);

        let _ = render(&mut ask);
        let box_y = area.bottom() - 2;
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::ScrollUp, area.x + 2, 0)),
            Mouse::Ignored,
            "wheel outside docked ask box is ignored"
        );
        let before_wheel = ask.scroll;
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::ScrollUp, area.x + 2, box_y)),
            Mouse::Active
        );
        assert_eq!(ask.scroll, before_wheel + 1);
        assert_eq!(
            ask.mouse(mouse(MouseEventKind::ScrollDown, area.x + 2, box_y)),
            Mouse::Active
        );
        assert_eq!(ask.scroll, before_wheel);
    }

    #[test]
    fn streaming_while_scrolled_up_keeps_viewport_anchored_and_resize_clamps_scroll() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        for n in 1..=12 {
            ask.heard(turn, Heard::Step(Step::Said(format!("stream line {n:02}"))));
        }
        let small = Rect::new(0, 0, 56, 10);
        let t0 = SystemTime::UNIX_EPOCH;
        let render_at = |ask: &mut Ask, area: Rect| {
            let mut buffer = Buffer::empty(area);
            ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
            (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };

        let at_bottom = render_at(&mut ask, small);
        assert!(at_bottom.iter().any(|row| row.contains("stream line 12")));

        ask.heard(turn, Heard::Step(Step::Said("stream line 13".to_owned())));
        let still_bottom = render_at(&mut ask, small);
        assert!(
            still_bottom
                .iter()
                .any(|row| row.contains("stream line 13")),
            "at scroll 0, live streaming follows the bottom: {still_bottom:#?}"
        );

        assert_eq!(ask.key(&key(KeyCode::PageUp)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::PageUp)), Keyed::Nothing);
        let scrolled_before = render_at(&mut ask, small);
        let visible_before: Vec<String> = scrolled_before
            .iter()
            .filter(|row| row.contains("stream line "))
            .cloned()
            .collect();
        assert_ne!(visible_before.len(), 0);
        let scroll_before = ask.scroll;

        ask.heard(turn, Heard::Step(Step::Said("stream line 14".to_owned())));
        ask.heard(turn, Heard::Step(Step::Said("stream line 15".to_owned())));
        let scrolled_after = render_at(&mut ask, small);
        let visible_after: Vec<String> = scrolled_after
            .iter()
            .filter(|row| row.contains("stream line "))
            .cloned()
            .collect();
        assert_eq!(
            visible_after, visible_before,
            "streaming while scrolled up keeps the viewport anchored on the lines being read"
        );
        assert_eq!(
            ask.scroll,
            scroll_before + 2,
            "bottom hidden count advances by the newly streamed lines"
        );

        let tall = Rect::new(0, 0, 56, 30);
        let after_resize = render_at(&mut ask, tall);
        assert_eq!(
            ask.scroll, 0,
            "resizing taller so all lines fit clamps scroll to 0"
        );
        assert!(
            after_resize
                .iter()
                .any(|row| row.contains("stream line 01"))
        );
        assert!(
            after_resize
                .iter()
                .any(|row| row.contains("stream line 15"))
        );
        assert!(
            !after_resize
                .iter()
                .any(|row| row.contains("above") || row.contains("below")),
            "{after_resize:#?}"
        );
    }

    #[test]
    fn streaming_appends_incrementally_and_preserves_scroll_anchor_across_talk_max_eviction() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        let tall_first = (1..=6)
            .map(|n| format!("old head {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        ask.heard(turn, Heard::Step(Step::Said(tall_first)));
        for n in 2..=TALK_MAX {
            ask.heard(turn, Heard::Step(Step::Said(format!("entry {n:04}"))));
        }
        assert_eq!(ask.talk.len(), TALK_MAX);

        let area = Rect::new(0, 0, 56, 10);
        let t0 = SystemTime::UNIX_EPOCH;
        let render = |ask: &mut Ask| {
            let mut buffer = Buffer::empty(area);
            ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
            (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };

        let _ = render(&mut ask);
        let wraps_after_initial = ask.layout_stats().talk_wraps;
        assert_eq!(wraps_after_initial, 1);

        assert_eq!(ask.key(&key(KeyCode::PageUp)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::PageUp)), Keyed::Nothing);
        let before = render(&mut ask);
        let visible_before: Vec<String> = before
            .iter()
            .filter(|row| row.contains("entry "))
            .cloned()
            .collect();
        assert_ne!(visible_before.len(), 0);
        let scroll_before = ask.scroll;

        ask.heard(
            turn,
            Heard::Step(Step::Said("evict line a\nevict line b".to_owned())),
        );
        let after = render(&mut ask);
        let visible_after: Vec<String> = after
            .iter()
            .filter(|row| row.contains("entry "))
            .cloned()
            .collect();
        assert_eq!(
            visible_after, visible_before,
            "evicting a taller front entry at TALK_MAX still keeps the viewport anchored"
        );
        assert_eq!(ask.scroll, scroll_before + 2);

        let mut incremental = Ask::new(AskId::of(2), &view_row(), Path::new("/w"));
        let inc_turn = incremental.in_a_turn(Harness::ClaudeCode, None);
        incremental.heard(inc_turn, Heard::Step(Step::Said("first".to_owned())));
        let _ = render(&mut incremental);
        assert_eq!(incremental.layout_stats().talk_wraps, 1);
        incremental.heard(inc_turn, Heard::Step(Step::Said("second".to_owned())));
        let _ = render(&mut incremental);
        assert_eq!(
            incremental.layout_stats().talk_wraps,
            1,
            "streaming appends wrap only new entries without rewrapping full history"
        );
    }

    #[test]
    fn scroll_up_immediately_after_turn_ends_is_not_clamped_by_stale_turning_viewport() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        for n in 1..=5 {
            ask.heard(turn, Heard::Step(Step::Said(format!("reply {n:02}"))));
        }
        let area = Rect::new(0, 0, 56, 10);
        let t0 = SystemTime::UNIX_EPOCH;
        let render = |ask: &mut Ask| {
            let mut buffer = Buffer::empty(area);
            ask.draw(&mut buffer, area, Harness::ClaudeCode, t0, false);
            (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };

        let turning_rows = render(&mut ask);
        assert!(
            !turning_rows
                .iter()
                .any(|row| row.contains("above") || row.contains("below")),
            "5 talk rows plus 1 spinner row fit in the 6-row body while turning: {turning_rows:#?}"
        );

        assert_eq!(ask.heard(turn, Heard::Ended(Ok(()))), None);
        assert_eq!(ask.key(&key(KeyCode::Up)), Keyed::Nothing);
        assert_eq!(
            ask.scroll, 1,
            "ending a turn invalidates the cached turning scroll limit before the next draw"
        );
        let ended_rows = render(&mut ask);
        assert!(
            ended_rows.iter().any(|row| row.contains("↓ 1 line below")),
            "scroll applied immediately after turn end renders on the next draw: {ended_rows:#?}"
        );
    }

    #[test]
    fn prepare_turn_refusal_resets_scroll_to_reveal_error_at_bottom() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let long_reply = (1..=20)
            .map(|n| format!("history line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        ask.talk.push(Said::Agent(long_reply));
        typed(&mut ask, "retry");
        let area = Rect::new(0, 0, 64, 12);
        let t0 = SystemTime::UNIX_EPOCH;
        let mut buffer = Buffer::empty(area);
        ask.draw(&mut buffer, area, Harness::Codex, t0, false);
        ask.scroll(-5);
        assert_eq!(ask.scroll, 5);

        let mut turns = None;
        assert!(
            ask.prepare_turn(&mut turns, Marked::default(), Harness::Codex)
                .is_none()
        );
        assert_eq!(
            ask.scroll, 0,
            "refused turn resets scroll so the refusal notice is visible"
        );
    }

    #[test]
    fn window_body_handles_tight_budgets_and_two_row_combined_overflow_cue() {
        let row = |text: &str| BodyRow {
            line: Line::raw(format!(" {text}")),
            join: None,
            cut: None,
            spinner: false,
        };
        let talk = vec![row("t1"), row("t2"), row("t3"), row("t4")];
        let tail = vec![row("prompt")];

        let (empty, clamped) = window_body(&talk, tail.clone(), 20, 0, 3);
        assert!(empty.rows.is_empty());
        assert_eq!(empty.viewport, Viewport::Fixed);
        assert_eq!(clamped, 0);

        let (one_row_talk, clamped) = window_body(&talk, tail.clone(), 20, 2, 2);
        assert_eq!(one_row_talk.rows.len(), 2);
        assert_eq!(one_row_talk.viewport, Viewport::Fixed);
        assert_eq!(clamped, 0);
        assert!(
            one_row_talk.rows[0]
                .line
                .to_string()
                .contains("↑ 4 lines above")
        );

        let (two_row_bottom, clamped) = window_body(&talk, tail.clone(), 20, 3, 0);
        assert_eq!(two_row_bottom.rows.len(), 3);
        assert_eq!(clamped, 0);
        assert!(
            two_row_bottom.rows[0]
                .line
                .to_string()
                .contains("↑ 3 lines above")
        );
        assert_eq!(two_row_bottom.rows[1].line.to_string(), " t4");

        let (two_row_mid, clamped) = window_body(&talk, tail.clone(), 20, 3, 1);
        assert_eq!(two_row_mid.rows.len(), 3);
        assert_eq!(clamped, 1);
        assert!(two_row_mid.rows[0].line.to_string().contains("↑ 2 · ↓ 1"));
        assert_eq!(two_row_mid.rows[1].line.to_string(), " t3");

        let (two_row_top, clamped) = window_body(&talk, tail, 20, 3, 99);
        assert_eq!(two_row_top.rows.len(), 3);
        assert_eq!(clamped, 3);
        assert_eq!(two_row_top.rows[0].line.to_string(), " t1");
        assert!(
            two_row_top.rows[1]
                .line
                .to_string()
                .contains("↓ 3 lines below")
        );
    }

    #[test]
    fn typing_pasting_dictating_and_queueing_work_during_active_turn_up_to_cap() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let _turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));

        typed(&mut ask, "check ");
        ask.paste("clip");
        ask.dictated("now");
        assert_eq!(ask.typed.as_str(), "check clip now");
        assert_eq!(ask.key(&key(KeyCode::Left)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::Char('!'))), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "check clip no!w");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "");
        assert_eq!(ask.queued_len(), 1);

        for index in 2..=QUEUE_MAX {
            ask.paste(&format!("follow-up {index}"));
            assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        }
        assert_eq!(ask.queued_len(), QUEUE_MAX);

        ask.paste("overflow draft");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(ask.queued_len(), QUEUE_MAX);
        assert_eq!(ask.typed.as_str(), "overflow draft");
        let lines = shown(&mut ask, 56, 30);
        assert!(
            lines.iter().any(|row| row.contains("Queued (16, full)")),
            "a full queue says why Enter keeps the draft: {lines:#?}"
        );
    }

    #[test]
    fn queue_renders_above_composer_with_order_edit_remove_clear_and_send_now_controls() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        ask.talk.push(Said::You("first".to_owned()));

        typed(&mut ask, "second check");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        typed(&mut ask, "third check");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);

        let lines = shown(&mut ask, 56, 14);
        assert!(
            lines.iter().any(|row| row.contains("Queued (2)")),
            "queued header renders while turning: {lines:#?}"
        );
        assert!(
            lines.iter().any(|row| row.contains("1. second check")),
            "first queued item renders in order: {lines:#?}"
        );
        assert!(
            lines.iter().any(|row| row.contains("2. third check")),
            "second queued item renders in order: {lines:#?}"
        );

        let alt_up = key_event(KeyCode::Up, KeyModifiers::ALT, KeyEventKind::Press);
        assert_eq!(ask.key(&alt_up), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "third check");
        assert_eq!(ask.queued_len(), 1);

        typed(&mut ask, " edited");
        assert_eq!(ask.key(&alt_up), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "second check");
        assert_eq!(ask.queued_len(), 1);

        let alt_enter = key_event(KeyCode::Enter, KeyModifiers::ALT, KeyEventKind::Press);
        assert_eq!(ask.key(&alt_enter), Keyed::SendNow);
        assert_eq!(docked(&mut ask, &alt_enter), DockedKeyed::SendNow);

        let alt_bs = key_event(KeyCode::Backspace, KeyModifiers::ALT, KeyEventKind::Press);
        assert_eq!(ask.key(&alt_bs), Keyed::Nothing);
        assert_eq!(ask.queued_len(), 0);

        let _ = ask.typed.take();
        typed(&mut ask, "alpha");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        typed(&mut ask, "beta");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(ask.key(&alt_bs), Keyed::Nothing);
        assert_eq!(ask.queued_len(), 1);

        let alt_x = key_event(KeyCode::Char('x'), KeyModifiers::ALT, KeyEventKind::Press);
        assert_eq!(ask.key(&alt_x), Keyed::Nothing);
        assert_eq!(ask.queued_len(), 0);

        typed(&mut ask, "after error");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        ask.heard(turn, Heard::Ended(Err("boom".to_owned())));
        assert!(!ask.turning());
        assert_eq!(ask.queued_len(), 1);
        let paused_lines = shown(&mut ask, 56, 14);
        assert!(
            paused_lines
                .iter()
                .any(|row| row.contains("Queued (1, paused)")),
            "paused queue header renders after error: {paused_lines:#?}"
        );
    }

    #[test]
    fn esc_discard_guard_protects_non_empty_queue_and_stop_preserves_queued_items() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        let _turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        typed(&mut ask, "keep me");
        assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(ask.typed.as_str(), "");
        assert_eq!(ask.queued_len(), 1);

        assert_eq!(ask.key(&key(KeyCode::Esc)), Keyed::Nothing);
        assert_eq!(ask.key(&key(KeyCode::Esc)), Keyed::Dismiss);

        ask.stop(AskId::of(2));
        assert!(!ask.turning());
        assert_eq!(ask.queued_len(), 1);

        let mut turns = None;
        let unsupported = ask.prepare_queued_turn(&mut turns, Harness::Codex);
        assert!(unsupported.is_none());
        assert_eq!(
            ask.queued_len(),
            1,
            "unsupported harness restores queued prompt to front of queue"
        );

        let pending = ask
            .prepare_queued_turn(&mut turns, Harness::ClaudeCode)
            .expect("supported harness drains queued prompt");
        assert_eq!(pending.number(), AskId::of(2));
        assert_eq!(ask.queued_len(), 0);
        assert!(ask.turning());
    }

    #[test]
    fn ask_overlay_footer_fits_priority_tiers_across_terminal_widths() {
        let make_scrollable_ask = |with_queue: bool| {
            let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
            ask.talk.push(Said::You("summarize the diff".to_owned()));
            let turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
            let long_reply = (1..=12)
                .map(|i| format!("Line {i}: detailed explanation of the change."))
                .collect::<Vec<_>>()
                .join("\n");
            ask.heard(turn, Heard::Step(Step::Said(long_reply)));
            if with_queue {
                typed(&mut ask, "follow up later");
                assert_eq!(ask.key(&key(KeyCode::Enter)), Keyed::Nothing);
                ask.heard(turn, Heard::Ended(Err("paused".to_owned())));
            } else {
                ask.heard(turn, Heard::Ended(Ok(())));
            }
            assert!(!ask.turning());
            assert!(ask.has_reply());
            assert!(ask.offers_read_aloud());
            assert_eq!(!ask.queue.is_empty(), with_queue);
            ask
        };

        let footer_row = |ask: &mut Ask, over_width: u16| -> (String, Buffer, Rect) {
            let area = Rect::new(0, 0, over_width, 12);
            let mut buffer = Buffer::empty(area);
            ask.draw(
                &mut buffer,
                area,
                Harness::ClaudeCode,
                SystemTime::UNIX_EPOCH,
                true,
            );
            let rows: Vec<String> = (0..area.height)
                .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let bottom = rows
                .iter()
                .rposition(|row| row.contains('╰'))
                .expect("drawn ask box has a bottom border");
            (rows[bottom - 1].clone(), buffer, area)
        };

        for with_queue in [false, true] {
            let mut ask80 = make_scrollable_ask(with_queue);
            let (row80, buffer80, area80) = footer_row(&mut ask80, 48);
            assert_eq!(row80, "│ <ENTER> - Send, <Alt y> - Copy, <ESC> - Close│");
            assert!(!row80.contains('/'));

            let (copy_x, copy_y) = (area80.top()..area80.bottom())
                .find_map(|y| {
                    let cells: Vec<&str> = (area80.left()..area80.right())
                        .map(|x| buffer80[(x, y)].symbol())
                        .collect();
                    cells
                        .windows(4)
                        .position(|w| w == ["C", "o", "p", "y"])
                        .map(|col| (area80.left() + u16::try_from(col).unwrap(), y))
                })
                .expect("80-column footer renders clickable Copy hint");
            assert!(matches!(
                ask80.mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: copy_x,
                    row: copy_y,
                    modifiers: KeyModifiers::NONE,
                }),
                Mouse::Copied(_)
            ));

            let mut ask120 = make_scrollable_ask(with_queue);
            let (row120, _, _) = footer_row(&mut ask120, 88);
            assert_eq!(
                row120.trim(),
                "│ <ENTER> Send  <Alt r> Dictate  <Alt y> Copy  <ESC> Close  │"
            );
            assert!(!row120.contains('/'));

            let mut ask200 = make_scrollable_ask(with_queue);
            let (row200, _, _) = footer_row(&mut ask200, 168);
            let expected200 = if with_queue {
                "│ <ENTER> Send  <Alt r> Dictate  <Alt x> Clear queue  <↓↑> Scroll  <Alt y> Copy  <Alt u> Read aloud  <ESC> Close    │"
            } else {
                "│ <ENTER> - Send, <Alt r> - Dictate, <↓↑> - Scroll, <Alt y> - Copy, <Alt u> - Read aloud, <ESC> - Close             │"
            };
            assert_eq!(row200.trim(), expected200);
            assert!(!row200.contains('/'));
        }
    }

    #[test]
    fn ask_docked_footer_fits_priority_tiers_without_unlabeled_fallbacks() {
        let mut ask = Ask::new(AskId::of(1), &view_row(), Path::new("/w"));
        ask.talk.push(Said::You("check status".to_owned()));
        let turn = ask.in_a_turn(Harness::ClaudeCode, Some(1));
        let long_reply = (1..=12)
            .map(|i| format!("Reply line {i}: status details for the workspace."))
            .collect::<Vec<_>>()
            .join("\n");
        ask.heard(turn, Heard::Step(Step::Said(long_reply)));

        let five_hints = [
            (Hint::Moves, "Move"),
            (Hint::Tab, "Mark"),
            (Hint::Enter, "Send"),
            (Hint::Alt('y'), "Copy"),
            (Hint::Alt(READ_KEY), "Read aloud"),
        ];
        let six_hints = [
            (Hint::Moves, "Move"),
            (Hint::Tab, "Mark"),
            (Hint::Enter, "Queue"),
            (Hint::Esc, "Stop"),
            (Hint::Alt('y'), "Copy"),
            (Hint::Alt(READ_KEY), "Read aloud"),
        ];

        let docked_footer = |ask: &mut Ask, width: u16, hints: &[(Hint, &str)]| -> String {
            let area = Rect::new(0, 0, width, 10);
            let mut buffer = Buffer::empty(area);
            ask.draw_docked(
                &mut buffer,
                area,
                8,
                "lune/main",
                hints,
                true,
                SystemTime::UNIX_EPOCH,
            );
            let rows: Vec<String> = (0..area.height)
                .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let bottom = rows
                .iter()
                .rposition(|row| row.contains('╰'))
                .expect("drawn docked ask box has a bottom border");
            rows[bottom - 1].clone()
        };

        for width in [48u16, 88u16] {
            for hints in [five_hints.as_slice(), six_hints.as_slice()] {
                let row = docked_footer(&mut ask, width, hints);
                assert!(
                    !row.contains('/'),
                    "docked footer at width {width} must not fall back to slash-joined keys: {row:?}"
                );
                assert!(
                    row.contains("Send") || row.contains("Queue"),
                    "docked footer at width {width} keeps primary action label: {row:?}"
                );
                if hints.iter().any(|(h, _)| *h == Hint::Esc) {
                    assert!(
                        row.contains("Stop"),
                        "docked footer at width {width} keeps dismiss label: {row:?}"
                    );
                }
            }
        }

        let wide_row = docked_footer(&mut ask, 168, &six_hints);
        assert!(wide_row.contains("Move"));
        assert!(wide_row.contains("Mark"));
        assert!(wide_row.contains("Queue"));
        assert!(wide_row.contains("Stop"));
        assert!(wide_row.contains("Copy"));
        assert!(wide_row.contains("Read aloud"));
        assert!(wide_row.contains("Scroll"));
    }
}

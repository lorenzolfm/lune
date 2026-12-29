use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::num::{NonZeroI32, NonZeroU16};
use std::ops::RangeInclusive;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_protocol::{MUX_SCROLLBACK_ROWS_MAX, ReadRowsCount};
use luned::mux::own::api;
use luned::mux::own::frames::{self, SIDE_MAX, Scrollback, Shows, Side, Size};
use luned::mux::own::server::RowsOutcome;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr as _;

use crate::attached::{Row, Screen};
use crate::flash::{self, TARGETS_MAX, assign_labels};
pub use crate::flash::{Badge, Label, Letter};
use crate::fuzzy::SingleLine;
use crate::moonlight;

pub const TEXT_FLASH_KEY: char = 'S';

pub const SEARCH_QUERY_BYTES_MAX: usize = 256;
pub const TEXT_FLASH_CHARS_MAX: usize = 2;
pub const TEXT_FLASH_MATCHES_MAX: usize = TARGETS_MAX;
pub const EXTRACT_ROWS_MAX: usize = 100_000;
pub const SCAN_ROWS_MAX: u32 = 100_000;
pub const CACHED_PAGES_MAX: usize = 64;
const FLASH_CANDIDATES_MAX: usize = TEXT_FLASH_MATCHES_MAX * 4;

const _: () = assert!(size_of::<usize>() >= size_of::<u32>());
const _: () = assert!(SEARCH_QUERY_BYTES_MAX > 0);
const _: () = assert!(TEXT_FLASH_CHARS_MAX == 2);
const _: () = assert!(TEXT_FLASH_MATCHES_MAX > 0);
const _: () = assert!(TEXT_FLASH_MATCHES_MAX <= TARGETS_MAX);
const _: () = assert!(EXTRACT_ROWS_MAX > 0);
const _: () = assert!(SCAN_ROWS_MAX > 0);
const _: () = assert!(SCAN_ROWS_MAX as usize <= EXTRACT_ROWS_MAX);
const _: () = assert!(CACHED_PAGES_MAX > 0);
const _: () = assert!(FLASH_CANDIDATES_MAX >= TEXT_FLASH_MATCHES_MAX);
const _: () = assert!(MUX_SCROLLBACK_ROWS_MAX <= i32::MAX as u32);
const _: () = assert!(
    MUX_SCROLLBACK_ROWS_MAX
        .checked_add(SIDE_MAX as u32)
        .is_some()
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub row: u32,
    pub column: u16,
}

impl Pos {
    #[must_use]
    pub const fn new(row: u32, column: u16) -> Self {
        Self { row, column }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScreenPos {
    pub row: u16,
    pub column: u16,
}

impl ScreenPos {
    #[must_use]
    pub const fn new(row: u16, column: u16) -> Self {
        Self { row, column }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    size: Size,
    scrollback: Scrollback,
}

impl Viewport {
    #[must_use]
    pub const fn new(columns: u16, rows: u16, scrollback: u32, scrolled_back: u32) -> Option<Self> {
        let Some(columns) = Side::new(columns) else {
            return None;
        };
        let Some(rows) = Side::new(rows) else {
            return None;
        };
        let Some(scrollback) = Scrollback::new(scrollback, scrolled_back) else {
            return None;
        };
        Some(Self {
            size: Size { columns, rows },
            scrollback,
        })
    }

    #[must_use]
    pub const fn from_parts(size: Size, scrollback: Scrollback) -> Self {
        Self { size, scrollback }
    }

    #[must_use]
    pub(crate) fn of_screen(screen: &Screen) -> Self {
        Self::from_parts(screen.size(), screen.scrollback_state())
    }

    #[must_use]
    pub const fn size(self) -> Size {
        self.size
    }

    #[must_use]
    pub const fn columns(self) -> u16 {
        self.size.columns.get()
    }

    #[must_use]
    pub const fn rows(self) -> u16 {
        self.size.rows.get()
    }

    #[must_use]
    pub const fn scrollback_state(self) -> Scrollback {
        self.scrollback
    }

    #[must_use]
    pub const fn scrollback(self) -> u32 {
        self.scrollback.kept()
    }

    #[must_use]
    pub const fn scrolled_back(self) -> u32 {
        self.scrollback.back()
    }

    #[must_use]
    pub const fn total_rows(self) -> u32 {
        self.scrollback.kept() + (self.size.rows.get() as u32)
    }

    #[must_use]
    pub const fn last_row(self) -> u32 {
        self.total_rows() - 1
    }

    #[must_use]
    pub const fn last_column(self) -> u16 {
        self.size.columns.get() - 1
    }

    #[must_use]
    pub const fn viewport_top(self) -> u32 {
        self.scrollback.kept() - self.scrollback.back()
    }

    #[must_use]
    pub const fn viewport_bottom(self) -> u32 {
        self.viewport_top() + (self.size.rows.get() as u32) - 1
    }

    #[must_use]
    pub const fn to_screen_pos(self, pos: Pos) -> Option<ScreenPos> {
        let top = self.viewport_top();
        let bottom = self.viewport_bottom();
        if pos.row < top || pos.row > bottom || pos.column >= self.size.columns.get() {
            return None;
        }
        Some(ScreenPos {
            row: (pos.row - top) as u16,
            column: pos.column,
        })
    }

    #[must_use]
    pub const fn clamp_screen_pos(self, at: ScreenPos) -> ScreenPos {
        let last_row = self.size.rows.get() - 1;
        let last_col = self.last_column();
        ScreenPos {
            row: if at.row > last_row { last_row } else { at.row },
            column: if at.column > last_col {
                last_col
            } else {
                at.column
            },
        }
    }

    #[must_use]
    pub const fn from_screen_pos(self, at: ScreenPos) -> Pos {
        let clamped = self.clamp_screen_pos(at);
        Pos {
            row: self.viewport_top() + (clamped.row as u32),
            column: clamped.column,
        }
    }

    const fn clamp_pos(self, pos: Pos) -> Pos {
        let last_row = self.last_row();
        let last_col = self.last_column();
        Pos {
            row: if pos.row > last_row {
                last_row
            } else {
                pos.row
            },
            column: if pos.column > last_col {
                last_col
            } else {
                pos.column
            },
        }
    }

    fn with_back(self, back: u32) -> Self {
        let clamped = back.min(self.scrollback.kept());
        Self {
            size: self.size,
            scrollback: Scrollback::new(self.scrollback.kept(), clamped)
                .expect("clamped back is at most kept"),
        }
    }

    fn scroll_up(self, lines: u32) -> Self {
        self.with_back(self.scrollback.back().saturating_add(lines))
    }

    fn scroll_down(self, lines: u32) -> Self {
        self.with_back(self.scrollback.back().saturating_sub(lines))
    }

    fn follow_row(self, row: u32) -> Self {
        assert!(row < self.total_rows());
        let top = self.viewport_top();
        let bottom = self.viewport_bottom();
        let next = if row < top {
            self.with_back(self.scrollback.kept() - row)
        } else if row > bottom {
            let new_top = row + 1 - u32::from(self.size.rows.get());
            self.with_back(self.scrollback.kept() - new_top)
        } else {
            self
        };
        assert!(row >= next.viewport_top());
        assert!(row <= next.viewport_bottom());
        next
    }
}

fn row_column_width(glyphs: &[Shows]) -> Option<u16> {
    let mut width: u16 = 0;
    for shows in glyphs {
        width = width.checked_add(shows.columns())?;
        if width > SIDE_MAX {
            return None;
        }
    }
    Some(width)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualRow {
    glyphs: Vec<Shows>,
    columns: u16,
}

impl VisualRow {
    #[must_use]
    pub fn new(glyphs: Vec<Shows>, max_columns: Side) -> Option<Self> {
        let columns = row_column_width(&glyphs)?;
        if columns > max_columns.get() {
            return None;
        }
        Some(Self { glyphs, columns })
    }

    #[must_use]
    pub fn from_line(line: &frames::Line) -> Self {
        let glyphs: Vec<Shows> = line
            .glyphs()
            .iter()
            .map(|glyph| glyph.shows.clone())
            .collect();
        let columns = line.columns().get();
        assert!(columns <= SIDE_MAX);
        Self { glyphs, columns }
    }

    pub(crate) fn from_attached_row(row: &Row) -> Self {
        let glyphs: Vec<Shows> = row
            .glyphs()
            .iter()
            .map(|glyph| glyph.shows.clone())
            .collect();
        let columns = row.columns().get();
        assert!(columns <= SIDE_MAX);
        Self { glyphs, columns }
    }

    #[must_use]
    pub(crate) fn matches_attached_row(&self, live: &Row) -> bool {
        self.columns == live.columns().get()
            && self.glyphs.len() == live.glyphs().len()
            && self
                .glyphs
                .iter()
                .zip(live.glyphs())
                .all(|(left, right)| left == &right.shows)
    }

    #[must_use]
    pub fn glyphs(&self) -> &[Shows] {
        &self.glyphs
    }

    #[must_use]
    pub const fn columns(&self) -> u16 {
        self.columns
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowError {
    StaleSnapshot,
    BudgetExceeded,
    Read(String),
}

impl fmt::Display for RowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleSnapshot => f.write_str("terminal scrollback changed while reading rows"),
            Self::BudgetExceeded => {
                f.write_str("scrollback read exceeded per-keystroke page limit")
            }
            Self::Read(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for RowError {}

pub trait RowSource {
    fn row(&self, row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageChunk {
    size: Size,
    scrollback: u32,
    epoch: u64,
    rows: Vec<VisualRow>,
}

impl PageChunk {
    #[must_use]
    pub fn new(size: Size, scrollback: u32, epoch: u64, rows: Vec<VisualRow>) -> Option<Self> {
        Scrollback::new(scrollback, 0)?;
        if rows.iter().any(|row| row.columns() > size.columns.get()) {
            return None;
        }
        Some(Self {
            size,
            scrollback,
            epoch,
            rows,
        })
    }

    #[must_use]
    pub fn from_rows_read(read: &frames::RowsRead) -> Self {
        let size = read.size();
        let scrollback = read.scrollback();
        let epoch = read.epoch();
        let rows = read.lines().iter().map(VisualRow::from_line).collect();
        Self {
            size,
            scrollback,
            epoch,
            rows,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageFetch {
    Rows(PageChunk),
    Changed,
}

impl PageFetch {
    #[must_use]
    pub fn from_rows_outcome(outcome: RowsOutcome) -> Self {
        match outcome {
            RowsOutcome::Changed => Self::Changed,
            RowsOutcome::Read(read) => Self::Rows(PageChunk::from_rows_read(&read)),
        }
    }
}

enum PageCache {
    Empty,
    Pinned {
        epoch: u64,
        entries: VecDeque<(u32, Vec<VisualRow>)>,
    },
}

impl PageCache {
    const fn new() -> Self {
        Self::Empty
    }

    const fn epoch(&self) -> Option<u64> {
        match self {
            Self::Empty => None,
            Self::Pinned { epoch, .. } => Some(*epoch),
        }
    }

    fn get_ref(&self, page_index: u32, offset: usize) -> Option<&VisualRow> {
        let Self::Pinned { entries, .. } = self else {
            return None;
        };
        entries
            .iter()
            .find(|(index, _)| *index == page_index)
            .and_then(|(_, rows)| rows.get(offset))
    }

    fn get(&self, page_index: u32, offset: usize) -> Option<VisualRow> {
        self.get_ref(page_index, offset).cloned()
    }

    fn insert(&mut self, epoch: u64, page_index: u32, rows: Vec<VisualRow>) {
        let entries = match self {
            Self::Empty => {
                let mut entries = VecDeque::with_capacity(CACHED_PAGES_MAX);
                entries.push_back((page_index, rows));
                *self = Self::Pinned { epoch, entries };
                return;
            }
            Self::Pinned {
                epoch: pinned,
                entries,
            } => {
                assert_eq!(*pinned, epoch, "cached pages share one pinned epoch");
                entries
            }
        };
        if let Some((_, existing)) = entries.iter_mut().find(|(index, _)| *index == page_index) {
            *existing = rows;
            return;
        }
        if entries.len() >= CACHED_PAGES_MAX {
            let removed = entries.pop_front();
            assert!(removed.is_some());
        }
        entries.push_back((page_index, rows));
        assert!(entries.len() <= CACHED_PAGES_MAX);
    }

    fn clear(&mut self) {
        *self = Self::Empty;
    }
}

pub struct PagedRows<F> {
    viewport: Viewport,
    page_size: ReadRowsCount,
    fetch: F,
    cache: RefCell<PageCache>,
}

pub struct BudgetedRows<'a, F> {
    pages: &'a PagedRows<F>,
    remaining: Cell<u32>,
}

impl<F> BudgetedRows<'_, F> {
    #[must_use]
    pub fn remaining(&self) -> u32 {
        self.remaining.get()
    }
}

impl<F> PagedRows<F>
where
    F: Fn(u32, ReadRowsCount, Option<u64>) -> Result<PageFetch, String>,
{
    #[must_use]
    pub fn new(viewport: Viewport, page_size: ReadRowsCount, fetch: F) -> Self {
        Self {
            viewport,
            page_size,
            fetch,
            cache: RefCell::new(PageCache::new()),
        }
    }

    #[must_use]
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    #[must_use]
    pub fn epoch(&self) -> Option<u64> {
        self.cache.borrow().epoch()
    }

    pub fn clear_cache(&self) {
        self.cache.borrow_mut().clear();
    }

    #[must_use]
    pub(crate) fn matches_snapshot(&self, snapshot: &ScreenSnapshot) -> bool {
        let viewport = snapshot.viewport;
        if viewport.size() != self.viewport.size()
            || viewport.scrollback() != self.viewport.scrollback()
        {
            return false;
        }
        let cache = self.cache.borrow();
        let page_size = self.page_size.get();
        let top = viewport.viewport_top();
        for (offset_row, live) in snapshot.rows.iter().enumerate() {
            let row = top + u32::try_from(offset_row).expect("screen row index fits in u32");
            let page_index = row / page_size;
            let offset = usize::try_from(row % page_size).expect("u32 fits in usize");
            if let Some(cached) = cache.get_ref(page_index, offset)
                && cached != live
            {
                return false;
            }
        }
        true
    }

    #[must_use]
    pub fn with_budget(&self, max_fetches: u32) -> BudgetedRows<'_, F> {
        BudgetedRows {
            pages: self,
            remaining: Cell::new(max_fetches),
        }
    }

    fn fetch_row(
        &self,
        row: u32,
        budget: Option<&Cell<u32>>,
    ) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
        let total_rows = self.viewport.total_rows();
        if row >= total_rows {
            return Ok(None);
        }
        let page_size = self.page_size.get();
        let page_index = row / page_size;
        let offset = usize::try_from(row % page_size).expect("u32 fits in usize");
        let cached_epoch = {
            let cache = self.cache.borrow();
            if let Some(found) = cache.get(page_index, offset) {
                return Ok(Some(Cow::Owned(found)));
            }
            cache.epoch()
        };

        let page_start = page_index
            .checked_mul(page_size)
            .expect("page_start is at most row");
        let count = page_size.min(total_rows - page_start);
        let expected_count = usize::try_from(count).expect("u32 fits in usize");
        let mut fetched = Vec::with_capacity(expected_count);
        let mut cursor = page_start;
        let page_end = page_start + count;
        let mut rounds = 0u32;
        let mut active_epoch = cached_epoch;

        while cursor < page_end && rounds < count {
            if let Some(remaining_budget) = budget {
                let left = remaining_budget.get();
                let Some(next_left) = left.checked_sub(1) else {
                    return Err(RowError::BudgetExceeded);
                };
                remaining_budget.set(next_left);
            }
            let remaining = ReadRowsCount::new(page_end - cursor)
                .expect("remaining page rows are within 1..=MUX_READ_ROWS_MAX");
            let outcome = (self.fetch)(cursor, remaining, active_epoch).map_err(RowError::Read)?;
            let PageFetch::Rows(PageChunk {
                size,
                scrollback,
                epoch,
                rows: chunk,
            }) = outcome
            else {
                self.cache.borrow_mut().clear();
                return Err(RowError::StaleSnapshot);
            };
            if size != self.viewport.size()
                || scrollback != self.viewport.scrollback()
                || active_epoch.is_some_and(|expected| expected != epoch)
            {
                self.cache.borrow_mut().clear();
                return Err(RowError::StaleSnapshot);
            }
            active_epoch = Some(epoch);
            if chunk.is_empty() {
                return Err(RowError::Read(format!(
                    "paged fetch returned 0 rows at offset {cursor} of {total_rows}"
                )));
            }
            if chunk.len() > remaining.as_usize() {
                return Err(RowError::Read(format!(
                    "paged fetch returned {} rows, more than the {remaining} requested",
                    chunk.len()
                )));
            }
            let chunk_len = u32::try_from(chunk.len()).expect("chunk len fits in u32");
            fetched.extend(chunk);
            cursor = cursor.saturating_add(chunk_len);
            rounds += 1;
        }
        assert!(fetched.len() <= expected_count);
        let result = fetched.get(offset).cloned();
        if fetched.len() == expected_count
            && let Some(epoch) = active_epoch
        {
            self.cache.borrow_mut().insert(epoch, page_index, fetched);
        }
        Ok(result.map(Cow::Owned))
    }
}

impl<F> RowSource for PagedRows<F>
where
    F: Fn(u32, ReadRowsCount, Option<u64>) -> Result<PageFetch, String>,
{
    fn row(&self, row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
        self.fetch_row(row, None)
    }
}

impl<F> RowSource for BudgetedRows<'_, F>
where
    F: Fn(u32, ReadRowsCount, Option<u64>) -> Result<PageFetch, String>,
{
    fn row(&self, row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
        self.pages.fetch_row(row, Some(&self.remaining))
    }
}

pub(crate) struct ScreenRows<'a> {
    screen: &'a Screen,
    viewport: Viewport,
}

impl<'a> ScreenRows<'a> {
    #[must_use]
    pub(crate) fn new(screen: &'a Screen) -> Self {
        Self {
            screen,
            viewport: Viewport::of_screen(screen),
        }
    }
}

impl RowSource for ScreenRows<'_> {
    fn row(&self, row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
        let top = self.viewport.viewport_top();
        let Some(offset) = row.checked_sub(top) else {
            return Ok(None);
        };
        let index = usize::try_from(offset).expect("u32 fits in usize");
        let Some(line): Option<&Row> = self.screen.lines().get(index) else {
            return Ok(None);
        };
        Ok(Some(Cow::Owned(VisualRow::from_attached_row(line))))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScreenSnapshot {
    viewport: Viewport,
    rows: Vec<VisualRow>,
}

impl ScreenSnapshot {
    #[must_use]
    pub(crate) fn from_screen(screen: &Screen) -> Self {
        let rows = screen
            .lines()
            .iter()
            .map(VisualRow::from_attached_row)
            .collect();
        Self {
            viewport: Viewport::of_screen(screen),
            rows,
        }
    }
}

impl RowSource for ScreenSnapshot {
    fn row(&self, row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
        let top = self.viewport.viewport_top();
        let Some(offset) = row.checked_sub(top) else {
            return Ok(None);
        };
        let index = usize::try_from(offset).expect("u32 fits in usize");
        Ok(self.rows.get(index).map(Cow::Borrowed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnRange {
    from: u16,
    to: u16,
}

impl ColumnRange {
    #[must_use]
    pub const fn new(from: u16, to: u16) -> Option<Self> {
        if from <= to {
            Some(Self { from, to })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn from(self) -> u16 {
        self.from
    }

    #[must_use]
    pub const fn to(self) -> u16 {
        self.to
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnSpan {
    Full,
    From(u16),
    To(u16),
    Between(ColumnRange),
}

impl ColumnSpan {
    const fn overlaps(self, start: u16, end: u16) -> bool {
        match self {
            Self::Full => true,
            Self::From(from) => end >= from,
            Self::To(to) => start <= to,
            Self::Between(range) => end >= range.from && start <= range.to,
        }
    }
}

#[must_use]
pub fn slice_row_text(row: &VisualRow, span: ColumnSpan) -> String {
    slice_shows_text(row.glyphs().iter(), span)
}

#[must_use]
pub(crate) fn slice_shows_text<'a>(
    glyphs: impl IntoIterator<Item = &'a Shows>,
    span: ColumnSpan,
) -> String {
    let mut said = String::new();
    let mut column: u16 = 0;
    for shows in glyphs {
        let next_column = column + shows.columns();
        let end = next_column - 1;
        if span.overlaps(column, end) {
            match shows {
                Shows::Blank => said.push(' '),
                Shows::Narrow(grapheme) | Shows::Wide(grapheme) => {
                    said.push_str(grapheme.as_str());
                }
            }
        }
        column = next_column;
    }
    said.trim_end().to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Down,
    Up,
    Right,
    WordNext,
    WordPrev,
    HalfPageUp,
    HalfPageDown,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    Char,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharRange {
    first: Pos,
    last: Pos,
}

impl CharRange {
    #[must_use]
    pub const fn ordered(a: Pos, b: Pos) -> Self {
        let b_before = b.row < a.row || (b.row == a.row && b.column < a.column);
        if b_before {
            Self { first: b, last: a }
        } else {
            Self { first: a, last: b }
        }
    }

    #[must_use]
    pub const fn new(first: Pos, last: Pos) -> Option<Self> {
        let ordered =
            first.row < last.row || (first.row == last.row && first.column <= last.column);
        if ordered {
            Some(Self { first, last })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn first(self) -> Pos {
        self.first
    }

    #[must_use]
    pub const fn last(self) -> Pos {
        self.last
    }

    #[must_use]
    pub fn contains(self, pos: Pos) -> bool {
        self.first <= pos && pos <= self.last
    }

    #[must_use]
    const fn single_row_columns(self) -> Option<ColumnRange> {
        if self.first.row == self.last.row {
            Some(ColumnRange {
                from: self.first.column,
                to: self.last.column,
            })
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowRange {
    first: u32,
    last: u32,
}

impl RowRange {
    #[must_use]
    pub const fn ordered(a: u32, b: u32) -> Self {
        if a <= b {
            Self { first: a, last: b }
        } else {
            Self { first: b, last: a }
        }
    }

    #[must_use]
    pub const fn new(first: u32, last: u32) -> Option<Self> {
        if first <= last {
            Some(Self { first, last })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn first(self) -> u32 {
        self.first
    }

    #[must_use]
    pub const fn last(self) -> u32 {
        self.last
    }

    #[must_use]
    pub const fn contains(self, row: u32) -> bool {
        row >= self.first && row <= self.last
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NormalizedSelection {
    Char(CharRange),
    Line(RowRange),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub cursor: Pos,
    pub kind: SelectionKind,
}

impl Selection {
    #[must_use]
    pub const fn normalized(self) -> NormalizedSelection {
        match self.kind {
            SelectionKind::Char => {
                NormalizedSelection::Char(CharRange::ordered(self.anchor, self.cursor))
            }
            SelectionKind::Line => {
                NormalizedSelection::Line(RowRange::ordered(self.anchor.row, self.cursor.row))
            }
        }
    }

    #[must_use]
    pub fn row_range(self) -> RangeInclusive<u32> {
        let first = self.anchor.row.min(self.cursor.row);
        let last = self.anchor.row.max(self.cursor.row);
        first..=last
    }

    #[must_use]
    pub fn holds(self, pos: Pos) -> bool {
        match self.normalized() {
            NormalizedSelection::Char(range) => range.contains(pos),
            NormalizedSelection::Line(range) => range.contains(pos.row),
        }
    }

    #[must_use]
    pub fn holds_screen_cell(self, viewport: Viewport, at: ScreenPos) -> bool {
        if at.row >= viewport.rows() || at.column >= viewport.columns() {
            return false;
        }
        self.holds(viewport.from_screen_pos(at))
    }

    pub fn extract_text(self, source: &dyn RowSource) -> Result<String, RowError> {
        let (first_row, last_row, char_range) = match self.normalized() {
            NormalizedSelection::Char(range) => (range.first.row, range.last.row, Some(range)),
            NormalizedSelection::Line(range) => (range.first, range.last, None),
        };
        let span = last_row.saturating_sub(first_row).saturating_add(1);
        let limit = usize::try_from(span)
            .expect("u32 fits in usize")
            .min(EXTRACT_ROWS_MAX);
        assert!(limit <= EXTRACT_ROWS_MAX);
        let mut rows = Vec::with_capacity(limit.min(1024));
        for offset in 0..limit {
            let row = first_row + u32::try_from(offset).expect("offset fits in u32");
            let Some(glyphs) = source.row(row)? else {
                break;
            };
            let column_span = match char_range {
                None => ColumnSpan::Full,
                Some(range) => match range.single_row_columns() {
                    Some(columns) => ColumnSpan::Between(columns),
                    None if row == first_row => ColumnSpan::From(range.first.column),
                    None if row == last_row => ColumnSpan::To(range.last.column),
                    None => ColumnSpan::Full,
                },
            };
            rows.push(slice_row_text(glyphs.as_ref(), column_span));
        }
        assert!(rows.len() <= limit);
        Ok(rows.join("\n"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchQueryError {
    Empty,
    TooLong,
    ControlChar,
}

impl fmt::Display for SearchQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("search query must not be empty"),
            Self::TooLong => write!(f, "search query exceeds {SEARCH_QUERY_BYTES_MAX} bytes"),
            Self::ControlChar => f.write_str("search query must not contain control characters"),
        }
    }
}

impl std::error::Error for SearchQueryError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery(SingleLine<SEARCH_QUERY_BYTES_MAX>);

impl SearchQuery {
    #[must_use]
    pub fn from_single_line(line: SingleLine<SEARCH_QUERY_BYTES_MAX>) -> Option<Self> {
        (!line.is_empty()).then_some(Self(line))
    }

    pub fn parse(text: &str) -> Result<Self, SearchQueryError> {
        if text.is_empty() {
            return Err(SearchQueryError::Empty);
        }
        if text.len() > SEARCH_QUERY_BYTES_MAX {
            return Err(SearchQueryError::TooLong);
        }
        let mut line = SingleLine::new();
        for ch in text.chars() {
            if ch.is_control() {
                return Err(SearchQueryError::ControlChar);
            }
            let pushed = line.push(ch);
            assert!(
                pushed,
                "validated search query fits within SEARCH_QUERY_BYTES_MAX"
            );
        }
        Ok(Self(line))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollDelta {
    delta: NonZeroI32,
    scrolled_back: u32,
}

impl ScrollDelta {
    #[must_use]
    pub const fn delta(self) -> NonZeroI32 {
        self.delta
    }

    #[must_use]
    pub const fn scrolled_back(self) -> u32 {
        self.scrolled_back
    }

    #[must_use]
    pub const fn event(self) -> api::Scroll {
        api::Scroll {
            back: self.delta.get(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveOutcome {
    pos: Pos,
    scrolled_back: u32,
    scroll: Option<ScrollDelta>,
}

impl MoveOutcome {
    #[must_use]
    pub const fn pos(self) -> Pos {
        self.pos
    }

    #[must_use]
    pub const fn scrolled_back(self) -> u32 {
        self.scrolled_back
    }

    #[must_use]
    pub const fn scroll(self) -> Option<ScrollDelta> {
        self.scroll
    }

    #[must_use]
    pub const fn scroll_event(self) -> Option<api::Scroll> {
        match self.scroll {
            Some(scroll) => Some(scroll.event()),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionState {
    anchor: Pos,
    kind: SelectionKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualCursor {
    viewport: Viewport,
    cursor: ScreenPos,
    selection: Option<SelectionState>,
    search: Option<SearchQuery>,
}

impl VisualCursor {
    #[must_use]
    pub fn enter(viewport: Viewport, terminal_cursor: Option<ScreenPos>) -> Self {
        let cursor = match terminal_cursor {
            Some(at) => viewport.clamp_screen_pos(at),
            None => ScreenPos::new(viewport.rows() - 1, 0),
        };
        let state = Self {
            viewport,
            cursor,
            selection: None,
            search: None,
        };
        state.assert_invariants();
        state
    }

    #[must_use]
    pub fn at(viewport: Viewport, pos: Pos) -> Self {
        let clamped = viewport.clamp_pos(pos);
        let viewport = viewport.follow_row(clamped.row);
        let cursor = viewport
            .to_screen_pos(clamped)
            .expect("follow_row places clamped pos inside viewport");
        let state = Self {
            viewport,
            cursor,
            selection: None,
            search: None,
        };
        state.assert_invariants();
        state
    }

    #[must_use]
    pub const fn pos(&self) -> Pos {
        Pos {
            row: self.viewport.viewport_top() + (self.cursor.row as u32),
            column: self.cursor.column,
        }
    }

    #[must_use]
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    #[must_use]
    pub const fn screen_pos(&self) -> ScreenPos {
        self.cursor
    }

    #[must_use]
    pub fn search_query(&self) -> Option<&str> {
        self.search.as_ref().map(SearchQuery::as_str)
    }

    #[must_use]
    pub const fn selection(&self) -> Option<Selection> {
        match self.selection {
            Some(SelectionState { anchor, kind }) => Some(Selection {
                anchor,
                cursor: self.pos(),
                kind,
            }),
            None => None,
        }
    }

    pub fn toggle_selection(&mut self, kind: SelectionKind) {
        let current = self.pos();
        self.selection = match self.selection {
            Some(state) if state.kind == kind => None,
            Some(state) => Some(SelectionState {
                anchor: state.anchor,
                kind,
            }),
            None => Some(SelectionState {
                anchor: current,
                kind,
            }),
        };
        self.assert_invariants();
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.assert_invariants();
    }

    pub fn selected_text(&self, source: &dyn RowSource) -> Result<Option<String>, RowError> {
        self.selection()
            .map(|selection| selection.extract_text(source))
            .transpose()
    }

    pub fn sync_viewport(&mut self, viewport: Viewport) {
        let current = self.pos();
        let top = viewport.viewport_top();
        let bottom = viewport.viewport_bottom();
        let clamped = Pos {
            row: current.row.clamp(top, bottom),
            column: current.column.min(viewport.last_column()),
        };
        self.viewport = viewport;
        self.cursor = viewport
            .to_screen_pos(clamped)
            .expect("clamped pos lies inside viewport");
        if let Some(selection) = &mut self.selection {
            selection.anchor = viewport.clamp_pos(selection.anchor);
        }
        self.assert_invariants();
    }

    pub fn motion(
        &mut self,
        motion: Motion,
        source: &dyn RowSource,
    ) -> Result<MoveOutcome, RowError> {
        self.assert_invariants();
        let mut next_viewport = self.viewport;
        let mut next_pos = self.pos();
        match motion {
            Motion::Left => {
                next_pos.column = step_left(next_pos.row, next_pos.column, source)?;
            }
            Motion::Right => {
                next_pos.column = step_right(
                    next_pos.row,
                    next_pos.column,
                    next_viewport.columns(),
                    source,
                )?;
            }
            Motion::Up => {
                next_pos.row = next_pos.row.saturating_sub(1);
                next_pos.column = snap_column(next_pos.row, next_pos.column, source)?;
            }
            Motion::Down => {
                next_pos.row = next_pos.row.saturating_add(1).min(next_viewport.last_row());
                next_pos.column = snap_column(next_pos.row, next_pos.column, source)?;
            }
            Motion::WordNext => {
                next_pos = word_next(next_pos, next_viewport.total_rows(), source)?;
            }
            Motion::WordPrev => {
                next_pos = word_prev(next_pos, source)?;
            }
            Motion::HalfPageUp => {
                let half = u32::from((next_viewport.rows() / 2).max(1));
                next_pos.row = next_pos.row.saturating_sub(half);
                next_viewport = next_viewport.scroll_up(half);
                next_pos.column = snap_column(next_pos.row, next_pos.column, source)?;
            }
            Motion::HalfPageDown => {
                let half = u32::from((next_viewport.rows() / 2).max(1));
                next_pos.row = next_pos
                    .row
                    .saturating_add(half)
                    .min(next_viewport.last_row());
                next_viewport = next_viewport.scroll_down(half);
                next_pos.column = snap_column(next_pos.row, next_pos.column, source)?;
            }
            Motion::Top => {
                next_pos = Pos::new(0, 0);
            }
            Motion::Bottom => {
                next_pos = Pos::new(next_viewport.last_row(), 0);
            }
        }
        Ok(self.commit_move(next_viewport, next_pos))
    }

    pub fn search_forward(
        &mut self,
        query: &SearchQuery,
        source: &dyn RowSource,
    ) -> Result<Option<MoveOutcome>, RowError> {
        self.assert_invariants();
        let found = find_in_direction(
            query,
            self.pos(),
            self.viewport.total_rows(),
            SearchDirection::Forward,
            source,
        )?;
        self.search = Some(query.clone());
        Ok(found.map(|target| self.commit_move(self.viewport, target)))
    }

    pub fn search_next(&mut self, source: &dyn RowSource) -> Result<Option<MoveOutcome>, RowError> {
        self.assert_invariants();
        let Some(query) = self.search.as_ref() else {
            return Ok(None);
        };
        let Some(found) = find_in_direction(
            query,
            self.pos(),
            self.viewport.total_rows(),
            SearchDirection::Forward,
            source,
        )?
        else {
            return Ok(None);
        };
        Ok(Some(self.commit_move(self.viewport, found)))
    }

    pub fn search_prev(&mut self, source: &dyn RowSource) -> Result<Option<MoveOutcome>, RowError> {
        self.assert_invariants();
        let Some(query) = self.search.as_ref() else {
            return Ok(None);
        };
        let Some(found) = find_in_direction(
            query,
            self.pos(),
            self.viewport.total_rows(),
            SearchDirection::Backward,
            source,
        )?
        else {
            return Ok(None);
        };
        Ok(Some(self.commit_move(self.viewport, found)))
    }

    pub(crate) fn land(
        &mut self,
        read: Self,
        moved: Option<MoveOutcome>,
    ) -> Result<Option<MoveOutcome>, RowError> {
        self.assert_invariants();
        read.assert_invariants();
        let kept = self.viewport.scrollback();
        if read.viewport.size() != self.viewport.size() || read.viewport.scrollback() > kept {
            return Err(RowError::StaleSnapshot);
        }
        let target = read.pos();
        self.search = read.search;
        let Some(moved) = moved else {
            return Ok(None);
        };
        assert_eq!(moved.pos(), target);
        let candidate = if moved.scroll().is_none() {
            self.viewport
        } else if read.viewport.scrolled_back() == 0 {
            self.viewport.with_back(0)
        } else {
            self.viewport.with_back(kept - read.viewport.viewport_top())
        };
        let landed = self.commit_move(candidate, target);
        assert_eq!(landed.pos(), target);
        Ok(Some(landed))
    }

    pub fn jump_to_screen(&mut self, at: ScreenPos) -> MoveOutcome {
        self.assert_invariants();
        let target = self.viewport.from_screen_pos(at);
        self.commit_move(self.viewport, target)
    }

    fn commit_move(&mut self, candidate_viewport: Viewport, candidate_pos: Pos) -> MoveOutcome {
        let scrolled_back_previous = self.viewport.scrolled_back();
        let clamped_pos = candidate_viewport.clamp_pos(candidate_pos);
        let final_viewport = candidate_viewport.follow_row(clamped_pos.row);
        let final_cursor = final_viewport
            .to_screen_pos(clamped_pos)
            .expect("follow_row places clamped_pos inside viewport");
        self.viewport = final_viewport;
        self.cursor = final_cursor;
        self.assert_invariants();
        let scrolled_back = self.viewport.scrolled_back();
        let scroll =
            signed_scroll_delta(scrolled_back_previous, scrolled_back).map(|delta| ScrollDelta {
                delta,
                scrolled_back,
            });
        MoveOutcome {
            pos: self.pos(),
            scrolled_back,
            scroll,
        }
    }

    fn assert_invariants(&self) {
        assert!(self.cursor.row < self.viewport.rows());
        assert!(self.cursor.column < self.viewport.columns());
        if let Some(selection) = self.selection {
            assert!(selection.anchor.row < self.viewport.total_rows());
            assert!(selection.anchor.column < self.viewport.columns());
        }
    }
}

fn signed_scroll_delta(
    scrolled_back_previous: u32,
    scrolled_back_current: u32,
) -> Option<NonZeroI32> {
    assert!(scrolled_back_previous <= MUX_SCROLLBACK_ROWS_MAX);
    assert!(scrolled_back_current <= MUX_SCROLLBACK_ROWS_MAX);
    let diff = i64::from(scrolled_back_current) - i64::from(scrolled_back_previous);
    let delta = i32::try_from(diff).expect("scrollback delta fits in i32");
    match scrolled_back_current.cmp(&scrolled_back_previous) {
        std::cmp::Ordering::Greater => assert!(delta > 0),
        std::cmp::Ordering::Less => assert!(delta < 0),
        std::cmp::Ordering::Equal => assert_eq!(delta, 0),
    }
    NonZeroI32::new(delta)
}

fn snap_column(row: u32, column: u16, source: &dyn RowSource) -> Result<u16, RowError> {
    let Some(glyphs) = source.row(row)? else {
        return Ok(column);
    };
    let mut current: u16 = 0;
    for shows in glyphs.glyphs() {
        let next = current + shows.columns();
        if column < next {
            assert!(current <= column);
            return Ok(current);
        }
        current = next;
    }
    Ok(column)
}

fn step_left(row: u32, column: u16, source: &dyn RowSource) -> Result<u16, RowError> {
    if column == 0 {
        return Ok(0);
    }
    let Some(glyphs) = source.row(row)? else {
        return Ok(column - 1);
    };
    let mut current: u16 = 0;
    let mut previous: u16 = 0;
    for shows in glyphs.glyphs() {
        let next = current + shows.columns();
        if column < next {
            let target = if column > current { current } else { previous };
            assert!(target < column);
            return Ok(target);
        }
        previous = current;
        current = next;
    }
    assert!(previous <= column);
    Ok(previous)
}

fn step_right(
    row: u32,
    column: u16,
    columns: u16,
    source: &dyn RowSource,
) -> Result<u16, RowError> {
    assert!(columns > 0);
    assert!(columns <= SIDE_MAX);
    let last_column = columns - 1;
    if column >= last_column {
        return Ok(last_column);
    }
    let Some(glyphs) = source.row(row)? else {
        let next = column + 1;
        assert!(next < columns);
        return Ok(next);
    };
    let mut current: u16 = 0;
    for shows in glyphs.glyphs() {
        let next = current + shows.columns();
        if column < next {
            let target = if next <= last_column { next } else { current };
            assert!(target < columns);
            return Ok(target);
        }
        current = next;
    }
    assert!(column < columns);
    Ok(column)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Word,
    Punct,
}

fn cell_class(shows: &Shows) -> CharClass {
    match shows {
        Shows::Blank => CharClass::Whitespace,
        Shows::Narrow(grapheme) | Shows::Wide(grapheme) => {
            let Some(first) = grapheme.as_str().chars().next() else {
                return CharClass::Whitespace;
            };
            if first.is_whitespace() {
                CharClass::Whitespace
            } else if first.is_alphanumeric() || first == '_' {
                CharClass::Word
            } else {
                CharClass::Punct
            }
        }
    }
}

fn row_cells(row: &VisualRow) -> Vec<(u16, CharClass)> {
    let glyphs = row.glyphs();
    let mut cells = Vec::with_capacity(glyphs.len());
    let mut column: u16 = 0;
    for shows in glyphs {
        cells.push((column, cell_class(shows)));
        column += shows.columns();
    }
    assert_eq!(cells.len(), glyphs.len());
    cells
}

fn cell_index_at(cells: &[(u16, CharClass)], column: u16) -> Option<usize> {
    if cells.is_empty() {
        return None;
    }
    let mut found = 0;
    for (index, &(cell_column, _)) in cells.iter().enumerate() {
        if cell_column <= column {
            found = index;
        } else {
            break;
        }
    }
    assert!(found < cells.len());
    Some(found)
}

fn word_next(start: Pos, total_rows: u32, source: &dyn RowSource) -> Result<Pos, RowError> {
    if total_rows == 0 || start.row >= total_rows {
        return Ok(start);
    }
    let mut last_word_cell: Option<Pos> = None;
    if let Some(glyphs) = source.row(start.row)? {
        let cells = row_cells(&glyphs);
        if let Some(mut index) = cell_index_at(&cells, start.column) {
            let start_class = cells[index].1;
            if start_class != CharClass::Whitespace {
                while index < cells.len() && cells[index].1 == start_class {
                    last_word_cell = Some(Pos::new(start.row, cells[index].0));
                    index += 1;
                }
            }
            while index < cells.len() && cells[index].1 == CharClass::Whitespace {
                index += 1;
            }
            if index < cells.len() {
                return Ok(Pos::new(start.row, cells[index].0));
            }
        }
    }

    let first_scan = start.row.saturating_add(1);
    let end_scan = first_scan.saturating_add(SCAN_ROWS_MAX).min(total_rows);
    assert!(end_scan.saturating_sub(first_scan) <= SCAN_ROWS_MAX);
    for row in first_scan..end_scan {
        let Some(glyphs) = source.row(row)? else {
            break;
        };
        let mut column: u16 = 0;
        for shows in glyphs.glyphs() {
            if cell_class(shows) != CharClass::Whitespace {
                return Ok(Pos::new(row, column));
            }
            column += shows.columns();
        }
    }

    Ok(last_word_cell.unwrap_or(start))
}

fn word_prev(start: Pos, source: &dyn RowSource) -> Result<Pos, RowError> {
    let mut scanned_any = false;
    if let Some(glyphs) = source.row(start.row)? {
        scanned_any = true;
        let cells = row_cells(&glyphs);
        if let Some(start_index) = cell_index_at(&cells, start.column)
            && start_index > 0
        {
            let mut index = start_index - 1;
            while cells[index].1 == CharClass::Whitespace {
                if index == 0 {
                    break;
                }
                index -= 1;
            }
            if cells[index].1 != CharClass::Whitespace {
                let target_class = cells[index].1;
                while index > 0 && cells[index - 1].1 == target_class {
                    index -= 1;
                }
                return Ok(Pos::new(start.row, cells[index].0));
            }
        }
    }

    let first_scan = start.row.saturating_sub(SCAN_ROWS_MAX);
    assert!(start.row - first_scan <= SCAN_ROWS_MAX);
    let mut earliest_scanned = start.row;
    for row in (first_scan..start.row).rev() {
        let Some(glyphs) = source.row(row)? else {
            break;
        };
        scanned_any = true;
        earliest_scanned = row;
        let cells = row_cells(&glyphs);
        let Some(mut index) = cells
            .iter()
            .rposition(|&(_, class)| class != CharClass::Whitespace)
        else {
            continue;
        };
        let target_class = cells[index].1;
        while index > 0 && cells[index - 1].1 == target_class {
            index -= 1;
        }
        return Ok(Pos::new(row, cells[index].0));
    }

    if scanned_any {
        Ok(Pos::new(earliest_scanned, 0))
    } else {
        Ok(start)
    }
}

struct RowChar {
    character: char,
    column: u16,
    cell_width: u16,
    starts_cell: bool,
}

fn row_chars(row: &VisualRow) -> Vec<RowChar> {
    let glyphs = row.glyphs();
    let Some(last_non_blank) = glyphs
        .iter()
        .rposition(|shows| !matches!(shows, Shows::Blank))
    else {
        return Vec::new();
    };
    let mut chars = Vec::with_capacity(last_non_blank + 1);
    let mut column: u16 = 0;
    for shows in &glyphs[..=last_non_blank] {
        let width = shows.columns();
        match shows {
            Shows::Blank => chars.push(RowChar {
                character: ' ',
                column,
                cell_width: width,
                starts_cell: true,
            }),
            Shows::Narrow(grapheme) | Shows::Wide(grapheme) => {
                for (offset, character) in grapheme.as_str().chars().enumerate() {
                    chars.push(RowChar {
                        character,
                        column,
                        cell_width: width,
                        starts_cell: offset == 0,
                    });
                }
            }
        }
        column += width;
    }
    chars
}

fn chars_match(haystack: char, needle: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        haystack == needle
    } else if haystack.is_ascii() && needle.is_ascii() {
        haystack.eq_ignore_ascii_case(&needle)
    } else {
        haystack.to_lowercase().eq(needle.to_lowercase())
    }
}

fn row_matches_at(row: &VisualRow, needle: &[char], case_sensitive: bool) -> Vec<u16> {
    if needle.is_empty() {
        return Vec::new();
    }
    let chars = row_chars(row);
    if needle.len() > chars.len() {
        return Vec::new();
    }
    let mut columns = Vec::new();
    let max_start = chars.len() - needle.len();
    for start in 0..=max_start {
        if !chars[start].starts_cell {
            continue;
        }
        let matched = needle.iter().enumerate().all(|(offset, &wanted)| {
            chars_match(chars[start + offset].character, wanted, case_sensitive)
        });
        if matched {
            columns.push(chars[start].column);
        }
    }
    assert!(columns.len() <= chars.len());
    columns
}

fn step_row_forward(start_row: u32, step: u32, total_rows: u32) -> u32 {
    assert!(total_rows > 0);
    assert!(start_row < total_rows);
    let offset = step % total_rows;
    let to_end = total_rows - start_row;
    let row = if offset < to_end {
        start_row + offset
    } else {
        offset - to_end
    };
    assert!(row < total_rows);
    row
}

fn step_row_backward(start_row: u32, step: u32, total_rows: u32) -> u32 {
    assert!(total_rows > 0);
    assert!(start_row < total_rows);
    let offset = step % total_rows;
    let row = if offset <= start_row {
        start_row - offset
    } else {
        total_rows - (offset - start_row)
    };
    assert!(row < total_rows);
    row
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchDirection {
    Forward,
    Backward,
}

fn find_in_direction(
    query: &SearchQuery,
    start: Pos,
    total_rows: u32,
    direction: SearchDirection,
    source: &dyn RowSource,
) -> Result<Option<Pos>, RowError> {
    if total_rows == 0 {
        return Ok(None);
    }
    let query = query.as_str();
    assert!(start.row < total_rows);
    let case_sensitive = query.chars().any(char::is_uppercase);
    let needle: Vec<char> = query.chars().collect();
    let steps_max = if total_rows <= SCAN_ROWS_MAX {
        total_rows
    } else {
        SCAN_ROWS_MAX - 1
    };
    assert!(steps_max <= SCAN_ROWS_MAX);
    for step in 0..=steps_max {
        let row = match direction {
            SearchDirection::Forward => step_row_forward(start.row, step, total_rows),
            SearchDirection::Backward => step_row_backward(start.row, step, total_rows),
        };
        let Some(glyphs) = source.row(row)? else {
            continue;
        };
        let matches = row_matches_at(&glyphs, &needle, case_sensitive);
        let found_column = match direction {
            SearchDirection::Forward => {
                if step == 0 {
                    matches.into_iter().find(|&column| column > start.column)
                } else if step == total_rows {
                    matches.into_iter().find(|&column| column <= start.column)
                } else {
                    matches.into_iter().next()
                }
            }
            SearchDirection::Backward => {
                if step == 0 {
                    matches
                        .into_iter()
                        .rev()
                        .find(|&column| column < start.column)
                } else if step == total_rows {
                    matches
                        .into_iter()
                        .rev()
                        .find(|&column| column >= start.column)
                } else {
                    matches.into_iter().next_back()
                }
            }
        };
        if let Some(column) = found_column {
            return Ok(Some(Pos::new(row, column)));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlashMatch {
    pub at: ScreenPos,
    pub columns: NonZeroU16,
    pub badge: Option<Badge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashOutcome {
    Stay,
    Cancel,
    Jump(ScreenPos),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypedChars {
    One(char),
    Two(char, char),
}

impl TypedChars {
    const fn one(first: char) -> Self {
        Self::One(first)
    }

    const fn two(first: char, second: char) -> Self {
        Self::Two(first, second)
    }

    const fn first_char(self) -> char {
        match self {
            Self::One(first) | Self::Two(first, _) => first,
        }
    }

    const fn is_two(self) -> bool {
        matches!(self, Self::Two(_, _))
    }

    fn case_sensitive(self) -> bool {
        match self {
            Self::One(first) => first.is_uppercase(),
            Self::Two(first, second) => first.is_uppercase() || second.is_uppercase(),
        }
    }
}

impl fmt::Display for TypedChars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::One(first) => write!(f, "{first}"),
            Self::Two(first, second) => write!(f, "{first}{second}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FlashEntry {
    at: ScreenPos,
    columns: NonZeroU16,
    label: Option<Label>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PrefixEntry {
    at: ScreenPos,
    columns: NonZeroU16,
    second: Letter,
}

#[derive(Clone, Debug)]
enum FlashStage {
    Empty,
    Typing {
        typed: TypedChars,
        entries: Vec<FlashEntry>,
    },
    Prefix {
        typed: TypedChars,
        lead: Letter,
        first: PrefixEntry,
        rest: Vec<PrefixEntry>,
        all_entries: Vec<FlashEntry>,
    },
}

#[derive(Clone, Debug)]
pub struct TextFlash {
    rows: Vec<VisualRow>,
    origin: ScreenPos,
    stage: FlashStage,
}

impl TextFlash {
    #[must_use]
    pub fn open(rows: Vec<VisualRow>, origin: ScreenPos) -> Option<Self> {
        if rows.is_empty() || rows.len() > usize::from(SIDE_MAX) {
            return None;
        }
        Some(Self {
            rows,
            origin,
            stage: FlashStage::Empty,
        })
    }

    #[must_use]
    pub(crate) fn from_screen(screen: &Screen, origin: ScreenPos) -> Self {
        let rows: Vec<VisualRow> = screen
            .lines()
            .iter()
            .map(VisualRow::from_attached_row)
            .collect();
        Self::open(rows, origin).expect("a screen's rows are within 1..=SIDE_MAX")
    }

    #[must_use]
    pub(crate) fn matches_screen(&self, screen: &Screen) -> bool {
        let lines = screen.lines();
        assert!(self.rows.len() <= usize::from(SIDE_MAX));
        assert!(lines.len() <= usize::from(SIDE_MAX));
        if self.rows.len() != lines.len() {
            return false;
        }
        self.rows
            .iter()
            .zip(lines)
            .all(|(saved, live)| saved.matches_attached_row(live))
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        matches!(self.stage, FlashStage::Empty)
    }

    #[must_use]
    pub const fn has_matches(&self) -> bool {
        match &self.stage {
            FlashStage::Empty => false,
            FlashStage::Typing { entries, .. } => !entries.is_empty(),
            FlashStage::Prefix { .. } => true,
        }
    }

    #[must_use]
    pub fn typed(&self) -> String {
        match &self.stage {
            FlashStage::Empty => String::new(),
            FlashStage::Typing { typed, .. } | FlashStage::Prefix { typed, .. } => {
                typed.to_string()
            }
        }
    }

    #[must_use]
    pub const fn lead(&self) -> Option<Letter> {
        match &self.stage {
            FlashStage::Empty | FlashStage::Typing { .. } => None,
            FlashStage::Prefix { lead, .. } => Some(*lead),
        }
    }

    #[must_use]
    pub fn matches(&self) -> Vec<FlashMatch> {
        match &self.stage {
            FlashStage::Empty => Vec::new(),
            FlashStage::Typing { entries, .. } => entries
                .iter()
                .map(|entry| FlashMatch {
                    at: entry.at,
                    columns: entry.columns,
                    badge: entry.label.map(Badge::from_label),
                })
                .collect(),
            FlashStage::Prefix {
                lead, first, rest, ..
            } => std::iter::once(first)
                .chain(rest.iter())
                .map(|entry| FlashMatch {
                    at: entry.at,
                    columns: entry.columns,
                    badge: Some(Badge::Second {
                        first: *lead,
                        second: entry.second,
                    }),
                })
                .collect(),
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> FlashOutcome {
        if key.kind == KeyEventKind::Release {
            return FlashOutcome::Stay;
        }
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            return FlashOutcome::Cancel;
        }
        if !key.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
            return FlashOutcome::Stay;
        }
        if key.kind == KeyEventKind::Repeat && key.code != KeyCode::Backspace {
            return FlashOutcome::Stay;
        }
        match key.code {
            KeyCode::Esc => FlashOutcome::Cancel,
            KeyCode::Backspace => self.backspace(),
            KeyCode::Enter => self.enter(),
            KeyCode::Char(character) => self.push_char(character),
            _ => FlashOutcome::Stay,
        }
    }

    pub fn backspace(&mut self) -> FlashOutcome {
        match std::mem::replace(&mut self.stage, FlashStage::Empty) {
            FlashStage::Empty => FlashOutcome::Cancel,
            FlashStage::Prefix {
                typed, all_entries, ..
            } => {
                self.stage = FlashStage::Typing {
                    typed,
                    entries: all_entries,
                };
                FlashOutcome::Stay
            }
            FlashStage::Typing { typed, .. } => {
                match typed {
                    TypedChars::One(_) => {
                        self.stage = FlashStage::Empty;
                    }
                    TypedChars::Two(first, _) => {
                        let next_typed = TypedChars::one(first);
                        let entries =
                            compute_flash_entries(&self.rows, self.origin, next_typed, None);
                        self.stage = FlashStage::Typing {
                            typed: next_typed,
                            entries,
                        };
                    }
                }
                FlashOutcome::Stay
            }
        }
    }

    pub fn push_char(&mut self, character: char) -> FlashOutcome {
        if character.is_control() {
            return FlashOutcome::Stay;
        }
        match &mut self.stage {
            FlashStage::Prefix { first, rest, .. } => {
                let Some(second_key) = Letter::from_ascii(character) else {
                    return FlashOutcome::Stay;
                };
                let found = std::iter::once(&*first)
                    .chain(rest.iter())
                    .find(|entry| entry.second == second_key);
                match found {
                    Some(entry) => FlashOutcome::Jump(entry.at),
                    None => FlashOutcome::Stay,
                }
            }
            FlashStage::Empty => {
                let next_typed = TypedChars::one(character);
                let entries = compute_flash_entries(&self.rows, self.origin, next_typed, None);
                self.stage = FlashStage::Typing {
                    typed: next_typed,
                    entries,
                };
                FlashOutcome::Stay
            }
            FlashStage::Typing { typed, entries } => {
                if let Some(key_letter) = Letter::from_ascii(character) {
                    if let Some(entry) = entries
                        .iter()
                        .find(|entry| entry.label == Some(Label::One(key_letter)))
                    {
                        return FlashOutcome::Jump(entry.at);
                    }
                    let mut prefix_hits = entries.iter().filter_map(|entry| match entry.label {
                        Some(Label::Two(first, second)) if first == key_letter => {
                            Some(PrefixEntry {
                                at: entry.at,
                                columns: entry.columns,
                                second,
                            })
                        }
                        _ => None,
                    });
                    if let Some(first) = prefix_hits.next() {
                        let rest: Vec<PrefixEntry> = prefix_hits.collect();
                        let typed = *typed;
                        let all_entries = std::mem::take(entries);
                        self.stage = FlashStage::Prefix {
                            typed,
                            lead: key_letter,
                            first,
                            rest,
                            all_entries,
                        };
                        return FlashOutcome::Stay;
                    }
                }
                if !typed.is_two() {
                    let next_typed = TypedChars::two(typed.first_char(), character);
                    let next_entries =
                        compute_flash_entries(&self.rows, self.origin, next_typed, Some(entries));
                    self.stage = FlashStage::Typing {
                        typed: next_typed,
                        entries: next_entries,
                    };
                }
                FlashOutcome::Stay
            }
        }
    }

    fn enter(&self) -> FlashOutcome {
        match &self.stage {
            FlashStage::Empty | FlashStage::Prefix { .. } => FlashOutcome::Stay,
            FlashStage::Typing { entries, .. } => match entries.first() {
                Some(entry) => FlashOutcome::Jump(entry.at),
                None => FlashOutcome::Stay,
            },
        }
    }
}

struct FlashCandidate {
    at: ScreenPos,
    columns: NonZeroU16,
    next_letter: Option<Letter>,
}

fn compute_flash_entries(
    rows: &[VisualRow],
    origin: ScreenPos,
    typed: TypedChars,
    previous_entries: Option<&[FlashEntry]>,
) -> Vec<FlashEntry> {
    assert!(rows.len() <= usize::from(SIDE_MAX));
    let previous: HashMap<ScreenPos, Label> = previous_entries
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.label.map(|label| (entry.at, label)))
                .collect()
        })
        .unwrap_or_default();
    let needle_buf = match typed {
        TypedChars::One(first) => ([first, '\0'], 1usize),
        TypedChars::Two(first, second) => ([first, second], 2usize),
    };
    let needle = &needle_buf.0[..needle_buf.1];
    let case_sensitive = typed.case_sensitive();
    let mut found = Vec::with_capacity(TEXT_FLASH_MATCHES_MAX);
    for (row_index, row_glyphs) in rows.iter().enumerate() {
        let row = u16::try_from(row_index).expect("rows len fits in SIDE_MAX <= u16::MAX");
        collect_row_flash_matches(row, row_glyphs, needle, case_sensitive, &mut found);
        if found.len() >= FLASH_CANDIDATES_MAX {
            found.sort_by_key(|entry| (manhattan_distance(entry.at, origin), entry.at));
            found.truncate(TEXT_FLASH_MATCHES_MAX);
        }
    }
    found.sort_by_key(|entry| (manhattan_distance(entry.at, origin), entry.at));
    if found.len() > TEXT_FLASH_MATCHES_MAX {
        found.truncate(TEXT_FLASH_MATCHES_MAX);
    }
    let allow_more_typing = !typed.is_two();
    let mut excluded = 0u32;
    if allow_more_typing {
        for entry in &found {
            if let Some(next_letter) = entry.next_letter {
                excluded |= next_letter.bit();
            }
        }
    }
    let preserved: Vec<Option<Label>> = if previous.is_empty() {
        Vec::new()
    } else {
        found
            .iter()
            .map(|entry| previous.get(&entry.at).copied())
            .collect()
    };
    let labels = assign_labels(found.len(), excluded, &preserved);
    assert_eq!(found.len(), labels.len());
    let entries: Vec<FlashEntry> = found
        .into_iter()
        .zip(labels)
        .map(|(candidate, label)| FlashEntry {
            at: candidate.at,
            columns: candidate.columns,
            label,
        })
        .collect();
    assert!(entries.len() <= TEXT_FLASH_MATCHES_MAX);
    entries
}

fn collect_row_flash_matches(
    row: u16,
    glyphs: &VisualRow,
    needle: &[char],
    case_sensitive: bool,
    out: &mut Vec<FlashCandidate>,
) {
    assert_ne!(needle.len(), 0);
    assert!(needle.len() <= TEXT_FLASH_CHARS_MAX);
    let chars = row_chars(glyphs);
    if needle.len() > chars.len() {
        return;
    }
    let max_start = chars.len() - needle.len();
    let mut index = 0usize;
    while index <= max_start {
        if !chars[index].starts_cell {
            index += 1;
            continue;
        }
        let matched = needle.iter().enumerate().all(|(offset, &wanted)| {
            chars_match(chars[index + offset].character, wanted, case_sensitive)
        });
        if matched {
            let start_column = chars[index].column;
            let last_char = &chars[index + needle.len() - 1];
            let end_column = last_char.column + last_char.cell_width;
            let columns = NonZeroU16::new(end_column - start_column)
                .expect("matched flash span covers at least one column");
            let mut after = index + needle.len();
            while after < chars.len() && chars[after].column < end_column {
                after += 1;
            }
            assert!(after > index);
            let next_letter = chars
                .get(index + needle.len())
                .and_then(|next| Letter::from_ascii(next.character));
            out.push(FlashCandidate {
                at: ScreenPos::new(row, start_column),
                columns,
                next_letter,
            });
            index = after;
        } else {
            index += 1;
        }
    }
}

fn manhattan_distance(a: ScreenPos, b: ScreenPos) -> u32 {
    u32::from(a.row.abs_diff(b.row)) + u32::from(a.column.abs_diff(b.column))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BorderBounds {
    pub views: Rect,
    pub outer: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BorderStatus<'a> {
    pub left_prompt: Option<&'a str>,
    pub right_scroll: Option<&'a str>,
}

#[cfg(test)]
pub(crate) fn draw_cursor_cell(buffer: &mut Buffer, area: Rect, at: ScreenPos, selecting: bool) {
    draw_cursor_cell_cropped(buffer, area, at, 0, 0, selecting);
}

pub(crate) fn draw_cursor_cell_cropped(
    buffer: &mut Buffer,
    area: Rect,
    at: ScreenPos,
    skip_columns: u16,
    skip_rows: u16,
    selecting: bool,
) -> Option<Position> {
    assert_eq!(
        buffer.area.intersection(area),
        area,
        "visual cursor is painted inside the buffer"
    );
    let row = at.row.checked_sub(skip_rows)?;
    let column = at.column.checked_sub(skip_columns)?;
    if row >= area.height || column >= area.width {
        return None;
    }
    let style = Style::new().fg(moonlight::INK).bg(if selecting {
        moonlight::MAUVE
    } else {
        moonlight::ACCENT
    });
    let x = area.x + column;
    let y = area.y + row;
    let cell = buffer
        .cell_mut((x, y))
        .expect("visual cursor cell lies inside buffer");
    let was_skip = cell.diff_option == CellDiffOption::Skip;
    let is_wide =
        matches!(cell.diff_option, CellDiffOption::ForcedWidth(width) if width.get() == 2);
    cell.set_style(style);
    if was_skip && column > 0 {
        let leading = buffer
            .cell_mut((x - 1, y))
            .expect("leading wide-glyph cell lies inside buffer");
        leading.set_style(style);
    }
    if is_wide && column + 1 < area.width {
        let spacer = buffer
            .cell_mut((x + 1, y))
            .expect("trailing wide-glyph spacer lies inside buffer");
        spacer.set_style(style);
    }
    Some(Position::new(x, y))
}

fn overwrite_narrow_cell(
    buffer: &mut Buffer,
    area: Rect,
    at: ScreenPos,
    letter: Letter,
    style: Style,
) {
    assert_eq!(
        buffer.area.intersection(area),
        area,
        "narrow cell overwrite lies inside the buffer"
    );
    assert!(at.row < area.height);
    assert!(at.column < area.width);
    let x = area.x + at.column;
    let y = area.y + at.row;
    let diff_option = buffer
        .cell((x, y))
        .expect("overwritten cell lies inside buffer")
        .diff_option;
    let was_skip = diff_option == CellDiffOption::Skip;
    let was_wide = matches!(diff_option, CellDiffOption::ForcedWidth(width) if width.get() == 2);
    if was_skip && at.column > 0 {
        let left = buffer
            .cell_mut((x - 1, y))
            .expect("leading wide-glyph cell lies inside buffer");
        let left_style = left.style();
        left.reset();
        left.set_symbol(" ");
        left.set_style(left_style);
    }
    if was_wide && at.column + 1 < area.width {
        let right = buffer
            .cell_mut((x + 1, y))
            .expect("trailing wide-glyph spacer lies inside buffer");
        let right_style = right.style();
        right.reset();
        right.set_symbol(" ");
        right.set_style(right_style);
    }
    let cell = buffer
        .cell_mut((x, y))
        .expect("overwritten cell lies inside buffer");
    let mut utf8 = [0u8; 4];
    cell.reset();
    cell.set_symbol(letter.as_char().encode_utf8(&mut utf8));
    cell.set_style(style);
}

#[cfg(test)]
pub(crate) fn draw_text_flash(buffer: &mut Buffer, area: Rect, flash: &TextFlash) {
    draw_text_flash_cropped(buffer, area, flash, 0, 0);
}

pub(crate) fn draw_text_flash_cropped(
    buffer: &mut Buffer,
    area: Rect,
    flash: &TextFlash,
    skip_columns: u16,
    skip_rows: u16,
) {
    assert_eq!(
        buffer.area.intersection(area),
        area,
        "text flash is painted inside the buffer"
    );
    if area.is_empty() || flash.is_empty() {
        return;
    }
    let matches = flash.matches();
    assert!(
        matches.len() <= TEXT_FLASH_MATCHES_MAX,
        "text flash matches stay within label bound"
    );
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = buffer
                .cell_mut((x, y))
                .expect("dimmed cell lies inside buffer");
            moonlight::mute_cell(cell);
        }
    }
    let match_style = Style::new()
        .fg(moonlight::YELLOW)
        .bg(moonlight::RAISED)
        .add_modifier(Modifier::BOLD);
    let active_badge = flash::badge_style();
    let done_badge = flash::prefix_done_style();
    for found in matches {
        let Some(row) = found.at.row.checked_sub(skip_rows) else {
            continue;
        };
        if row >= area.height {
            continue;
        }
        let match_end = found.at.column.saturating_add(found.columns.get());
        if match_end <= skip_columns {
            continue;
        }
        let vis_start = found.at.column.saturating_sub(skip_columns);
        if vis_start >= area.width {
            continue;
        }
        let vis_end = (match_end - skip_columns).min(area.width);
        let y = area.y + row;
        for column in vis_start..vis_end {
            let cell = buffer
                .cell_mut((area.x + column, y))
                .expect("matched cell lies inside buffer");
            cell.set_style(match_style);
        }
        let Some(badge) = found.badge else {
            continue;
        };
        let Some(badge_col) = found.at.column.checked_sub(skip_columns) else {
            continue;
        };
        if badge_col >= area.width {
            continue;
        }
        let badge_at = ScreenPos::new(row, badge_col);
        match badge {
            Badge::One(first) => {
                overwrite_narrow_cell(buffer, area, badge_at, first, active_badge);
            }
            Badge::Two(first, second) => {
                draw_two_letter_badge(
                    buffer,
                    area,
                    badge_at,
                    first,
                    second,
                    active_badge,
                    active_badge,
                );
            }
            Badge::Second { first, second } => {
                draw_two_letter_badge(
                    buffer,
                    area,
                    badge_at,
                    first,
                    second,
                    done_badge,
                    active_badge,
                );
            }
        }
    }
}

fn draw_two_letter_badge(
    buffer: &mut Buffer,
    area: Rect,
    at: ScreenPos,
    first: Letter,
    second: Letter,
    first_style: Style,
    second_style: Style,
) {
    let start_column = if area.width >= 2 {
        at.column.min(area.width - 2)
    } else {
        at.column
    };
    overwrite_narrow_cell(
        buffer,
        area,
        ScreenPos::new(at.row, start_column),
        first,
        first_style,
    );
    if start_column + 1 < area.width {
        overwrite_narrow_cell(
            buffer,
            area,
            ScreenPos::new(at.row, start_column + 1),
            second,
            second_style,
        );
    }
}

pub(crate) fn draw_border_status(
    buffer: &mut Buffer,
    bounds: BorderBounds,
    status: BorderStatus<'_>,
) -> Option<Rect> {
    assert_eq!(
        buffer.area.intersection(bounds.views),
        bounds.views,
        "visual border status lies inside the buffer"
    );
    if bounds.outer.height < 2 || bounds.outer.width < 4 {
        return None;
    }
    let bottom = bounds.outer.bottom() - 1;
    let inner_left = bounds.outer.left().saturating_add(1);
    let inner_right = bounds
        .outer
        .right()
        .saturating_sub(1)
        .min(bounds.views.right())
        .min(buffer.area.right());
    if inner_left >= inner_right || !bounds.views.contains(Position::new(inner_left, bottom)) {
        return None;
    }
    assert!(inner_left < inner_right);
    let mut left_end = inner_left;
    if let Some(prompt) = status.left_prompt {
        let room = usize::from(inner_right - inner_left);
        let style = Style::new()
            .fg(moonlight::INK)
            .bg(moonlight::YELLOW)
            .add_modifier(Modifier::BOLD);
        buffer.set_stringn(inner_left, bottom, prompt, room, style);
        let width = u16::try_from(prompt.width().min(room)).expect("prompt width fits in u16");
        left_end = inner_left + width;
        assert!(left_end <= inner_right);
    }
    if let Some(scroll) = status.right_scroll {
        let scroll_width = u16::try_from(scroll.width()).unwrap_or(u16::MAX);
        let gap = u16::from(status.left_prompt.is_some());
        let available = inner_right - left_end;
        if scroll_width > 0 && scroll_width.saturating_add(gap) <= available {
            let x = inner_right - scroll_width;
            assert!(x >= left_end + gap);
            let style = Style::new()
                .fg(moonlight::ACCENT)
                .add_modifier(Modifier::BOLD);
            buffer.set_stringn(x, bottom, scroll, usize::from(scroll_width), style);
        }
    }
    (left_end > inner_left).then(|| Rect::new(inner_left, bottom, left_end - inner_left, 1))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::num::{NonZeroU16, NonZeroU32};

    use lune_domain::mux::{OwnMade, TerminalKey};
    use luned::mux::own::frames::{
        Ending, Frame, Glyph, Grapheme, Line, Rows, RowsRead, Scrollback, Side, Size, Style,
    };

    use super::*;
    use crate::attached::{self, At, ScreenHighlight, Selection as MouseSelection};

    fn letter(c: char) -> Letter {
        Letter::from_ascii(c).unwrap()
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn shows_row(columns: u16, text: &str) -> Vec<Shows> {
        let mut row = Vec::new();
        let mut col = 0u16;
        for ch in text.chars() {
            let wide = !ch.is_ascii();
            let width = if wide { 2 } else { 1 };
            if col + width > columns {
                break;
            }
            if ch == ' ' {
                row.push(Shows::Blank);
            } else {
                let grapheme = Grapheme::new(ch.to_string()).unwrap();
                row.push(if wide {
                    Shows::Wide(grapheme)
                } else {
                    Shows::Narrow(grapheme)
                });
            }
            col += width;
        }
        while col < columns {
            row.push(Shows::Blank);
            col += 1;
        }
        row
    }

    fn visual_row(columns: u16, text: &str) -> VisualRow {
        VisualRow::new(shows_row(columns, text), Side::new(columns).unwrap()).unwrap()
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct LinesBuffer {
        size: Size,
        scrollback: u32,
        rows: Vec<VisualRow>,
    }

    impl LinesBuffer {
        fn new(columns: u16, screen_rows: u16, rows: Vec<Vec<Shows>>) -> Option<Self> {
            let columns_side = Side::new(columns)?;
            let rows_side = Side::new(screen_rows)?;
            let total = u32::try_from(rows.len()).ok()?;
            let scrollback = total.checked_sub(u32::from(rows_side.get()))?;
            Scrollback::new(scrollback, 0)?;
            let mut validated = Vec::with_capacity(rows.len());
            for line in rows {
                validated.push(VisualRow::new(line, columns_side)?);
            }
            Some(Self {
                size: Size {
                    columns: columns_side,
                    rows: rows_side,
                },
                scrollback,
                rows: validated,
            })
        }

        fn viewport(&self, scrolled_back: u32) -> Option<Viewport> {
            let scrollback = Scrollback::new(self.scrollback, scrolled_back)?;
            Some(Viewport::from_parts(self.size, scrollback))
        }
    }

    impl RowSource for LinesBuffer {
        fn row(&self, row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
            let index = usize::try_from(row).expect("u32 fits in usize");
            Ok(self.rows.get(index).map(Cow::Borrowed))
        }
    }

    fn scroll_delta(outcome: MoveOutcome) -> i32 {
        outcome.scroll().map_or(0, |scroll| scroll.delta().get())
    }

    fn buffer_from_lines(columns: u16, screen_rows: u16, lines: &[&str]) -> LinesBuffer {
        let rows: Vec<Vec<Shows>> = lines.iter().map(|line| shows_row(columns, line)).collect();
        LinesBuffer::new(columns, screen_rows, rows).unwrap()
    }

    fn screen_from_lines(
        columns: u16,
        lines: &[&str],
        scrolled_back: u32,
        scrollback: u32,
    ) -> Screen {
        let terminal = TerminalKey {
            id: NonZeroU32::new(1).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let rows_count = u16::try_from(lines.len()).unwrap();
        let size = Size {
            columns: Side::new(columns).unwrap(),
            rows: Side::new(rows_count).unwrap(),
        };
        let frame_lines: Vec<Line> = lines
            .iter()
            .map(|text| {
                let glyphs: Vec<Glyph> = shows_row(columns, text)
                    .into_iter()
                    .map(|shows| Glyph {
                        shows,
                        style: Style::PLAIN,
                    })
                    .collect();
                Line::new(glyphs, Ending::Here, size.columns).unwrap()
            })
            .collect();
        let frame = Frame::new(terminal, size, Rows::Whole(frame_lines), None, false)
            .unwrap()
            .with_scrollback(Scrollback::new(scrollback, scrolled_back).unwrap());
        let mut screens = BTreeMap::new();
        Screen::apply(&mut screens, frame).unwrap();
        screens.remove(&terminal).unwrap()
    }

    #[test]
    fn hjkl_motions_follow_scrollback_and_respect_bounds_and_wide_glyphs() {
        let lines: Vec<String> = (0..12).map(|i| format!("row{i:02} a中b")).collect();
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let buffer = buffer_from_lines(16, 4, &line_refs);
        let viewport = buffer.viewport(0).unwrap();
        assert_eq!(viewport.scrollback(), 8);
        assert_eq!(viewport.viewport_top(), 8);
        assert_eq!(viewport.viewport_bottom(), 11);

        let mut cursor = VisualCursor::enter(viewport, Some(ScreenPos::new(0, 6)));
        assert_eq!(cursor.pos(), Pos::new(8, 6));

        let right1 = cursor.motion(Motion::Right, &buffer).unwrap();
        assert_eq!(right1.pos(), Pos::new(8, 7));
        assert_eq!(scroll_delta(right1), 0);

        let right_over_wide = cursor.motion(Motion::Right, &buffer).unwrap();
        assert_eq!(right_over_wide.pos(), Pos::new(8, 9));

        let left_back_onto_wide = cursor.motion(Motion::Left, &buffer).unwrap();
        assert_eq!(left_back_onto_wide.pos(), Pos::new(8, 7));

        let up_scrolls = cursor.motion(Motion::Up, &buffer).unwrap();
        assert_eq!(up_scrolls.pos(), Pos::new(7, 7));
        assert_eq!(up_scrolls.scrolled_back(), 1);
        assert_eq!(scroll_delta(up_scrolls), 1);
        assert_eq!(up_scrolls.scroll_event(), Some(api::Scroll { back: 1 }));
        assert_eq!(cursor.screen_pos(), ScreenPos::new(0, 7));

        for _ in 0..3 {
            let outcome = cursor.motion(Motion::Down, &buffer).unwrap();
            assert_eq!(scroll_delta(outcome), 0);
        }
        assert_eq!(cursor.pos(), Pos::new(10, 7));
        assert_eq!(cursor.viewport().scrolled_back(), 1);

        let down_scrolls = cursor.motion(Motion::Down, &buffer).unwrap();
        assert_eq!(down_scrolls.pos(), Pos::new(11, 7));
        assert_eq!(down_scrolls.scrolled_back(), 0);
        assert_eq!(scroll_delta(down_scrolls), -1);
        assert_eq!(down_scrolls.scroll_event(), Some(api::Scroll { back: -1 }));
    }

    #[test]
    fn word_motions_navigate_words_punctuation_and_scrollback_rows() {
        let buffer = buffer_from_lines(
            24,
            3,
            &[
                "alpha_1  beta.gamma(2)",
                "",
                "   delta   ",
                "eps  zeta",
                "eta",
            ],
        );
        let viewport = buffer.viewport(2).unwrap();
        let mut cursor = VisualCursor::at(viewport, Pos::new(0, 0));

        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(0, 9)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(0, 13)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(0, 14)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(0, 19)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(0, 20)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(0, 21)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(2, 3)
        );

        let into_screen = cursor.motion(Motion::WordNext, &buffer).unwrap();
        assert_eq!(into_screen.pos(), Pos::new(3, 0));
        assert_eq!(into_screen.scrolled_back(), 1);
        assert_eq!(scroll_delta(into_screen), -1);

        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos(),
            Pos::new(3, 5)
        );
        let to_last = cursor.motion(Motion::WordNext, &buffer).unwrap();
        assert_eq!(to_last.pos(), Pos::new(4, 0));
        assert_eq!(to_last.scrolled_back(), 0);

        let end_of_last = cursor.motion(Motion::WordNext, &buffer).unwrap();
        assert_eq!(end_of_last.pos(), Pos::new(4, 2));

        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(4, 0)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(3, 5)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(3, 0)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(2, 3)
        );

        let back_to_scrollback = cursor.motion(Motion::WordPrev, &buffer).unwrap();
        assert_eq!(back_to_scrollback.pos(), Pos::new(0, 21));
        assert_eq!(back_to_scrollback.scrolled_back(), 2);
        assert_eq!(scroll_delta(back_to_scrollback), 2);

        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 20)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 19)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 14)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 13)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 9)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 0)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos(),
            Pos::new(0, 0)
        );
    }

    #[test]
    fn half_page_top_bottom_and_to_bottom_update_cursor_and_scroll_offset() {
        let lines: Vec<String> = (0..30).map(|i| format!("line-{i:02}")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let buffer = buffer_from_lines(16, 10, &refs);
        let viewport = buffer.viewport(0).unwrap();
        let mut cursor = VisualCursor::enter(viewport, None);
        assert_eq!(cursor.pos(), Pos::new(29, 0));
        assert_eq!(cursor.viewport().scrolled_back(), 0);

        let up1 = cursor.motion(Motion::HalfPageUp, &buffer).unwrap();
        assert_eq!(up1.pos(), Pos::new(24, 0));
        assert_eq!(up1.scrolled_back(), 5);
        assert_eq!(scroll_delta(up1), 5);

        let up2 = cursor.motion(Motion::HalfPageUp, &buffer).unwrap();
        assert_eq!(up2.pos(), Pos::new(19, 0));
        assert_eq!(up2.scrolled_back(), 10);
        assert_eq!(scroll_delta(up2), 5);

        let top = cursor.motion(Motion::Top, &buffer).unwrap();
        assert_eq!(top.pos(), Pos::new(0, 0));
        assert_eq!(top.scrolled_back(), 20);
        assert_eq!(scroll_delta(top), 10);

        let down1 = cursor.motion(Motion::HalfPageDown, &buffer).unwrap();
        assert_eq!(down1.pos(), Pos::new(5, 0));
        assert_eq!(down1.scrolled_back(), 15);
        assert_eq!(scroll_delta(down1), -5);

        let bottom = cursor.motion(Motion::Bottom, &buffer).unwrap();
        assert_eq!(bottom.pos(), Pos::new(29, 0));
        assert_eq!(bottom.scrolled_back(), 0);
        assert_eq!(scroll_delta(bottom), -15);

        cursor.motion(Motion::Top, &buffer).unwrap();
        cursor.toggle_selection(SelectionKind::Line);
        cursor.clear_selection();
        let reset = cursor.motion(Motion::Bottom, &buffer).unwrap();
        assert_eq!(reset.pos(), Pos::new(29, 0));
        assert_eq!(reset.scrolled_back(), 0);
        assert_eq!(scroll_delta(reset), -20);
        assert_eq!(cursor.selection(), None);
    }

    #[test]
    fn search_forward_next_prev_wraps_smart_case_and_follows_scrollback() {
        let buffer = buffer_from_lines(
            24,
            3,
            &[
                "first foo and Foo",
                "plain line",
                "middle fOo",
                "wide 中 foo end",
                "bottom line",
                "prompt$",
            ],
        );
        let viewport = buffer.viewport(0).unwrap();
        let mut cursor = VisualCursor::enter(viewport, None);
        assert_eq!(cursor.pos(), Pos::new(5, 0));

        assert_eq!(SearchQuery::parse(""), Err(SearchQueryError::Empty));
        assert_eq!(
            SearchQuery::parse(&"a".repeat(SEARCH_QUERY_BYTES_MAX + 1)),
            Err(SearchQueryError::TooLong)
        );
        assert_eq!(
            SearchQuery::parse("a\nb"),
            Err(SearchQueryError::ControlChar)
        );
        let missing = SearchQuery::parse("missing").unwrap();
        assert_eq!(cursor.search_forward(&missing, &buffer).unwrap(), None);
        assert_eq!(cursor.pos(), Pos::new(5, 0));

        let foo = SearchQuery::parse("foo").unwrap();
        let first = cursor.search_forward(&foo, &buffer).unwrap().unwrap();
        assert_eq!(first.pos(), Pos::new(0, 6));
        assert_eq!(first.scrolled_back(), 3);
        assert_eq!(scroll_delta(first), 3);
        assert_eq!(cursor.search_query(), Some("foo"));

        let second = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(second.pos(), Pos::new(0, 14));
        assert_eq!(scroll_delta(second), 0);

        let third = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(third.pos(), Pos::new(2, 7));

        let fourth = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(fourth.pos(), Pos::new(3, 8));
        assert_eq!(fourth.scrolled_back(), 2);
        assert_eq!(scroll_delta(fourth), -1);

        let wrapped = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(wrapped.pos(), Pos::new(0, 6));
        assert_eq!(wrapped.scrolled_back(), 3);

        let prev = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(prev.pos(), Pos::new(3, 8));
        assert_eq!(prev.scrolled_back(), 2);

        let prev2 = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(prev2.pos(), Pos::new(2, 7));

        let prev3 = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(prev3.pos(), Pos::new(0, 14));

        let prev4 = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(prev4.pos(), Pos::new(0, 6));

        let exact_query = SearchQuery::parse("Foo").unwrap();
        let exact = cursor
            .search_forward(&exact_query, &buffer)
            .unwrap()
            .unwrap();
        assert_eq!(exact.pos(), Pos::new(0, 14));
        let exact_wrap = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(exact_wrap.pos(), Pos::new(0, 14));
        let exact_prev_wrap = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(exact_prev_wrap.pos(), Pos::new(0, 14));
    }

    #[test]
    fn selection_across_scrolled_off_rows_returns_exact_text() {
        let lines: Vec<String> = (0..12).map(|i| format!("row-{i:02} content")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let buffer = buffer_from_lines(20, 4, &refs);
        let viewport = buffer.viewport(0).unwrap();
        let fetches = Cell::new(0u32);
        let paged = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |from, count, _epoch| {
                fetches.set(fetches.get() + 1);
                let start = usize::try_from(from).unwrap();
                let end = (start + count.as_usize()).min(12);
                Ok(PageFetch::Rows(
                    PageChunk::new(
                        viewport.size(),
                        viewport.scrollback(),
                        7,
                        (start..end).map(|i| visual_row(20, refs[i])).collect(),
                    )
                    .unwrap(),
                ))
            },
        );

        let mut cursor = VisualCursor::at(viewport, Pos::new(10, 5));
        cursor.toggle_selection(SelectionKind::Char);
        cursor.motion(Motion::Top, &paged).unwrap();
        cursor.motion(Motion::Down, &paged).unwrap();
        cursor.motion(Motion::Right, &paged).unwrap();
        cursor.motion(Motion::Right, &paged).unwrap();
        assert_eq!(cursor.pos(), Pos::new(1, 2));
        assert_eq!(cursor.viewport().scrolled_back(), 8);

        let selected = cursor.selected_text(&paged).unwrap().unwrap();
        let expected = concat!(
            "w-01 content\n",
            "row-02 content\n",
            "row-03 content\n",
            "row-04 content\n",
            "row-05 content\n",
            "row-06 content\n",
            "row-07 content\n",
            "row-08 content\n",
            "row-09 content\n",
            "row-10"
        );
        assert_eq!(selected, expected);
        assert!(
            fetches.get() <= 3,
            "paged reader batched fetches: {}",
            fetches.get()
        );

        cursor.toggle_selection(SelectionKind::Line);
        assert_eq!(
            cursor.selection().unwrap().normalized(),
            NormalizedSelection::Line(RowRange::new(1, 10).unwrap())
        );
        let line_selected = cursor.selected_text(&paged).unwrap().unwrap();
        let expected_lines: Vec<&str> = (1..=10).map(|i| refs[i]).collect();
        assert_eq!(line_selected, expected_lines.join("\n"));
    }

    #[test]
    fn char_and_line_selection_on_screen_match_mouse_selection_exactly() {
        let lines = [
            "hello world   ",
            "a中b👍c tail",
            "   indented",
            "last line!",
        ];
        let screen = screen_from_lines(16, &lines, 4, 10);
        let viewport = Viewport::of_screen(&screen);
        let source = ScreenRows::new(&screen);
        let top = viewport.viewport_top();
        assert_eq!(top, 6);

        let char_cases = [
            (At { row: 0, column: 0 }, At { row: 0, column: 4 }),
            (At { row: 0, column: 6 }, At { row: 2, column: 7 }),
            (At { row: 2, column: 7 }, At { row: 0, column: 6 }),
            (At { row: 1, column: 1 }, At { row: 1, column: 5 }),
            (At { row: 1, column: 2 }, At { row: 1, column: 4 }),
            (At { row: 0, column: 2 }, At { row: 3, column: 9 }),
            (At { row: 1, column: 1 }, At { row: 1, column: 1 }),
        ];
        for (from, to) in char_cases {
            let mouse_text = attached::text(&screen, MouseSelection { from, to });
            let mut cursor =
                VisualCursor::at(viewport, Pos::new(top + u32::from(from.row), from.column));
            cursor.toggle_selection(SelectionKind::Char);
            cursor.jump_to_screen(ScreenPos::new(to.row, to.column));
            let visual_text = cursor.selected_text(&source).unwrap().unwrap();
            assert_eq!(
                visual_text, mouse_text,
                "char selection mismatch for {from:?}..={to:?}"
            );
        }

        let line_cases = [(0u16, 0u16), (0, 3), (3, 1), (1, 2)];
        for (from_row, to_row) in line_cases {
            let first_row = from_row.min(to_row);
            let last_row = from_row.max(to_row);
            let mouse_text = attached::text(
                &screen,
                MouseSelection {
                    from: At {
                        row: first_row,
                        column: 0,
                    },
                    to: At {
                        row: last_row,
                        column: viewport.last_column(),
                    },
                },
            );
            let mut cursor = VisualCursor::at(viewport, Pos::new(top + u32::from(from_row), 3));
            cursor.toggle_selection(SelectionKind::Line);
            cursor.jump_to_screen(ScreenPos::new(to_row, 1));
            let visual_text = cursor.selected_text(&source).unwrap().unwrap();
            assert_eq!(
                visual_text, mouse_text,
                "line selection mismatch for {from_row}..={to_row}"
            );
        }
    }

    #[test]
    fn text_flash_labels_one_and_two_char_matches_and_picks_one() {
        let screen = screen_from_lines(24, &["foo bar fox", "fa fb fc", "wide 中 fox end"], 0, 0);
        let mut flash = TextFlash::from_screen(&screen, ScreenPos::new(1, 0));
        assert_eq!(flash.matches(), []);

        assert_eq!(flash.push_char('f'), FlashOutcome::Stay);
        assert_eq!(flash.typed(), "f");
        let after_one = flash.matches();
        assert_eq!(after_one.len(), 6);
        for item in &after_one {
            if let Some(Badge::One(label) | Badge::Two(label, _)) = item.badge {
                assert!(
                    !matches!(label.as_char(), 'o' | 'a' | 'b' | 'c'),
                    "continuation letter {} must not be assigned as label",
                    label.as_char()
                );
            }
        }

        assert_eq!(flash.push_char('o'), FlashOutcome::Stay);
        assert_eq!(flash.typed(), "fo");
        let after_two = flash.matches();
        assert_eq!(after_two.len(), 3);
        let wide_match = after_two
            .iter()
            .find(|item| item.at == ScreenPos::new(2, 8))
            .unwrap();
        assert_eq!(wide_match.columns.get(), 2);
        let Some(Badge::One(pick)) = wide_match.badge else {
            panic!(
                "expected single-letter badge on 3 matches, got {:?}",
                wide_match.badge
            );
        };
        assert_eq!(
            flash.push_char(pick.as_char()),
            FlashOutcome::Jump(ScreenPos::new(2, 8))
        );

        let mut cursor =
            VisualCursor::enter(Viewport::of_screen(&screen), Some(ScreenPos::new(0, 0)));
        cursor.toggle_selection(SelectionKind::Char);
        cursor.jump_to_screen(ScreenPos::new(2, 8));
        assert_eq!(cursor.pos(), Pos::new(2, 8));
        assert_eq!(cursor.selection().unwrap().anchor, Pos::new(0, 0));
    }

    #[test]
    fn text_flash_overflows_to_two_letter_labels_and_handles_prefix_and_backspace() {
        let rows: Vec<VisualRow> = (0..4)
            .map(|_| visual_row(20, "x x x x x x x x x x"))
            .collect();
        let mut flash = TextFlash::open(rows, ScreenPos::new(0, 0)).unwrap();
        assert_eq!(flash.push_char('x'), FlashOutcome::Stay);
        let matches = flash.matches();
        assert_eq!(matches.len(), 40);
        let two_letter = matches
            .iter()
            .find_map(|item| match item.badge {
                Some(Badge::Two(first, second)) => Some((item.at, first, second)),
                _ => None,
            })
            .expect("40 matches require two-letter overflow labels");

        assert_eq!(flash.push_char(two_letter.1.as_char()), FlashOutcome::Stay);
        assert_eq!(flash.lead(), Some(two_letter.1));
        assert!(flash.matches().iter().all(|item| {
            matches!(item.badge, Some(Badge::Second { first, .. }) if first == two_letter.1)
        }));

        assert_eq!(flash.backspace(), FlashOutcome::Stay);
        assert_eq!(flash.lead(), None);
        assert_eq!(flash.typed(), "x");

        assert_eq!(flash.push_char(two_letter.1.as_char()), FlashOutcome::Stay);
        assert_eq!(
            flash.push_char(two_letter.2.as_char()),
            FlashOutcome::Jump(two_letter.0)
        );

        let mut cancel_flash =
            TextFlash::open(vec![visual_row(8, "abc")], ScreenPos::new(0, 0)).unwrap();
        assert_eq!(cancel_flash.backspace(), FlashOutcome::Cancel);
        assert_eq!(
            cancel_flash.key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            FlashOutcome::Cancel
        );
        assert_eq!(
            cancel_flash.key(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            FlashOutcome::Cancel
        );
        assert_eq!(cancel_flash.key(&key('b')), FlashOutcome::Stay);
        assert_eq!(
            cancel_flash.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            FlashOutcome::Jump(ScreenPos::new(0, 1))
        );

        assert!(TextFlash::open(Vec::new(), ScreenPos::new(0, 0)).is_none());
        let too_many_rows: Vec<VisualRow> = (0..=usize::from(SIDE_MAX))
            .map(|_| visual_row(4, "a"))
            .collect();
        assert!(TextFlash::open(too_many_rows, ScreenPos::new(0, 0)).is_none());
    }

    #[test]
    fn sync_viewport_clamps_cursor_and_anchor_and_paged_rows_evicts_bounded_cache() {
        let viewport = Viewport::new(10, 4, 6, 2).unwrap();
        let mut cursor = VisualCursor::at(viewport, Pos::new(5, 8));
        cursor.toggle_selection(SelectionKind::Char);
        cursor.sync_viewport(Viewport::new(5, 2, 1, 0).unwrap());
        assert_eq!(cursor.pos(), Pos::new(2, 4));
        assert_eq!(cursor.selection().unwrap().anchor, Pos::new(2, 4));

        let fetches = Cell::new(0u32);
        let total = u32::try_from(CACHED_PAGES_MAX + 4).unwrap();
        let paged_viewport = Viewport::new(4, 1, total - 1, 0).unwrap();
        let paged = PagedRows::new(paged_viewport, ReadRowsCount::ONE, |from, count, _epoch| {
            assert_eq!(count, ReadRowsCount::ONE);
            fetches.set(fetches.get() + 1);
            Ok(PageFetch::Rows(
                PageChunk::new(
                    paged_viewport.size(),
                    paged_viewport.scrollback(),
                    1,
                    vec![visual_row(4, &format!("{from:04}"))],
                )
                .unwrap(),
            ))
        });
        for row in 0..total {
            assert_eq!(
                slice_row_text(paged.row(row).unwrap().unwrap().as_ref(), ColumnSpan::Full),
                format!("{row:04}")
            );
        }
        let after_fill = fetches.get();
        assert_eq!(after_fill, total);
        let _ = paged.row(total - 1).unwrap().unwrap();
        assert_eq!(fetches.get(), after_fill);
        let _ = paged.row(0).unwrap().unwrap();
        assert_eq!(fetches.get(), after_fill + 1);
        paged.clear_cache();
        let _ = paged.row(total - 1).unwrap().unwrap();
        assert_eq!(fetches.get(), after_fill + 2);
        assert_eq!(letter('a').as_char(), 'a');
        assert_eq!(NonZeroU16::new(4).unwrap().get(), 4);
    }

    #[test]
    fn failed_motion_and_search_keep_cursor_atomic_and_in_viewport() {
        let viewport = Viewport::new(8, 4, 10, 0).unwrap();
        let failing = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |_from, _count, _epoch| Err("mux disconnected".to_owned()),
        );

        let mut cursor = VisualCursor::enter(viewport, Some(ScreenPos::new(0, 2)));
        assert_eq!(cursor.pos(), Pos::new(10, 2));
        assert_eq!(cursor.screen_pos(), ScreenPos::new(0, 2));

        assert!(cursor.motion(Motion::Up, &failing).is_err());
        assert_eq!(cursor.pos(), Pos::new(10, 2));
        assert_eq!(cursor.screen_pos(), ScreenPos::new(0, 2));
        assert_eq!(cursor.viewport(), viewport);

        assert!(cursor.motion(Motion::HalfPageUp, &failing).is_err());
        assert_eq!(cursor.pos(), Pos::new(10, 2));
        assert_eq!(cursor.viewport().scrolled_back(), 0);

        let scrolled_vp = Viewport::new(8, 4, 10, 4).unwrap();
        let mut scrolled_cursor = VisualCursor::enter(scrolled_vp, Some(ScreenPos::new(3, 2)));
        assert!(scrolled_cursor.motion(Motion::Down, &failing).is_err());
        assert_eq!(scrolled_cursor.pos(), Pos::new(9, 2));
        assert_eq!(scrolled_cursor.viewport(), scrolled_vp);

        assert!(
            scrolled_cursor
                .motion(Motion::HalfPageDown, &failing)
                .is_err()
        );
        assert_eq!(scrolled_cursor.pos(), Pos::new(9, 2));
        assert_eq!(scrolled_cursor.viewport(), scrolled_vp);

        let needle = SearchQuery::parse("needle").unwrap();
        assert!(scrolled_cursor.search_forward(&needle, &failing).is_err());
        assert_eq!(scrolled_cursor.search_query(), None);
        assert_eq!(scrolled_cursor.pos(), Pos::new(9, 2));

        scrolled_cursor.clear_selection();
        let reset = scrolled_cursor.motion(Motion::Bottom, &failing).unwrap();
        assert_eq!(reset.scrolled_back(), 0);
        assert_eq!(scrolled_cursor.screen_pos(), ScreenPos::new(3, 0));
    }

    #[test]
    fn paged_rows_rejects_stale_epoch_and_mismatched_geometry() {
        let viewport = Viewport::new(8, 4, 12, 0).unwrap();
        let current_epoch = Cell::new(1u64);
        let paged = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |from, count, expected_epoch| {
                let epoch = current_epoch.get();
                if expected_epoch.is_some_and(|expected| expected != epoch) {
                    return Ok(PageFetch::Changed);
                }
                let rows = (from..from + count.get())
                    .map(|idx| visual_row(8, &format!("r{idx:02}")))
                    .collect();
                Ok(PageFetch::Rows(
                    PageChunk::new(viewport.size(), viewport.scrollback(), epoch, rows).unwrap(),
                ))
            },
        );
        assert_eq!(
            slice_row_text(paged.row(0).unwrap().unwrap().as_ref(), ColumnSpan::Full),
            "r00"
        );
        assert_eq!(paged.epoch(), Some(1));

        current_epoch.set(2);
        assert_eq!(paged.row(4), Err(RowError::StaleSnapshot));
        assert_eq!(paged.epoch(), None);

        let resized = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |_from, _count, _epoch| {
                Ok(PageFetch::Rows(
                    PageChunk::new(
                        Size::of(12, 4).unwrap(),
                        12,
                        3,
                        vec![visual_row(12, "wider")],
                    )
                    .unwrap(),
                ))
            },
        );
        assert_eq!(resized.row(0), Err(RowError::StaleSnapshot));

        let vertically_resized = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |_from, _count, _epoch| {
                Ok(PageFetch::Rows(
                    PageChunk::new(Size::of(8, 2).unwrap(), 14, 4, vec![visual_row(8, "r00")])
                        .unwrap(),
                ))
            },
        );
        assert_eq!(vertically_resized.row(0), Err(RowError::StaleSnapshot));
    }

    #[test]
    fn boundaries_reject_overflow_and_surface_fetch_errors_without_retrying() {
        assert_eq!(Viewport::new(SIDE_MAX + 1, 4, 0, 0), None);
        assert_eq!(Viewport::new(4, SIDE_MAX + 1, 0, 0), None);
        assert_eq!(Viewport::new(4, 4, MUX_SCROLLBACK_ROWS_MAX + 1, 0), None);
        assert_eq!(Scrollback::new(MUX_SCROLLBACK_ROWS_MAX + 1, 0), None);
        assert_eq!(Scrollback::new(3, 4), None);
        assert_eq!(ColumnRange::new(5, 2), None);
        assert!(ColumnRange::new(2, 5).is_some());

        assert_eq!(
            signed_scroll_delta(0, MUX_SCROLLBACK_ROWS_MAX).map(NonZeroI32::get),
            Some(i32::MAX)
        );
        assert_eq!(
            signed_scroll_delta(MUX_SCROLLBACK_ROWS_MAX, 0).map(NonZeroI32::get),
            Some(-i32::MAX)
        );
        assert_eq!(signed_scroll_delta(5, 5), None);
        assert_eq!(CharRange::new(Pos::new(2, 0), Pos::new(1, 0)), None);
        assert_eq!(RowRange::new(5, 2), None);
        assert!(
            PageChunk::new(
                Size::of(4, 4).unwrap(),
                0,
                1,
                vec![visual_row(8, "too wide")]
            )
            .is_none()
        );
        assert!(
            PageChunk::new(
                Size::of(4, 4).unwrap(),
                MUX_SCROLLBACK_ROWS_MAX + 1,
                1,
                Vec::new()
            )
            .is_none()
        );

        let overflow_response = api::ReadRowsResponse {
            size: Some(api::Size {
                columns: 4,
                rows: 4,
            }),
            scrollback: MUX_SCROLLBACK_ROWS_MAX + 1,
            from: 0,
            lines: Vec::new(),
            epoch: 1,
        };
        assert!(RowsRead::heard(overflow_response).is_err());

        assert_eq!(step_row_forward(u32::MAX - 1, 1, u32::MAX), 0);
        assert_eq!(step_row_forward(u32::MAX - 1, 2, u32::MAX), 1);
        assert_eq!(step_row_backward(0, 1, u32::MAX), u32::MAX - 1);
        assert_eq!(step_row_backward(1, 2, u32::MAX), u32::MAX - 1);

        let viewport = Viewport::new(8, 4, 16, 0).unwrap();
        let fetches = Cell::new(0u32);
        let failing = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |_from, _count, _epoch| {
                fetches.set(fetches.get() + 1);
                Err("mux disconnected".to_owned())
            },
        );
        let mut cursor = VisualCursor::enter(viewport, None);
        let needle = SearchQuery::parse("needle").unwrap();
        assert!(cursor.search_forward(&needle, &failing).is_err());
        assert_eq!(fetches.get(), 1, "search stops on first fetch error");
        cursor.toggle_selection(SelectionKind::Line);
        assert!(cursor.selected_text(&failing).is_err());

        let small_vp = Viewport::new(8, 4, 0, 0).unwrap();
        let oversized = PagedRows::new(
            small_vp,
            ReadRowsCount::new(2).unwrap(),
            |_from, _count, _epoch| {
                Ok(PageFetch::Rows(
                    PageChunk::new(
                        small_vp.size(),
                        0,
                        1,
                        vec![visual_row(8, "a"), visual_row(8, "b"), visual_row(8, "c")],
                    )
                    .unwrap(),
                ))
            },
        );
        assert!(matches!(oversized.row(0), Err(RowError::Read(_))));

        let partial_fetches = Cell::new(0u32);
        let partial = PagedRows::new(
            small_vp,
            ReadRowsCount::new(4).unwrap(),
            |_from, _count, _epoch| {
                partial_fetches.set(partial_fetches.get() + 1);
                Ok(PageFetch::Rows(
                    PageChunk::new(small_vp.size(), 0, 1, Vec::new()).unwrap(),
                ))
            },
        );
        assert!(matches!(partial.row(0), Err(RowError::Read(_))));
        assert!(matches!(partial.row(0), Err(RowError::Read(_))));
        assert_eq!(
            partial_fetches.get(),
            2,
            "unexpected empty reads surface as errors and are not poisoned into the page cache"
        );
        assert_eq!(partial.epoch(), None);

        let budgeted_source = PagedRows::new(
            viewport,
            ReadRowsCount::new(4).unwrap(),
            |from, count, _epoch| {
                let rows = (from..from + count.get())
                    .map(|idx| visual_row(8, &format!("r{idx:02}")))
                    .collect();
                Ok(PageFetch::Rows(
                    PageChunk::new(viewport.size(), viewport.scrollback(), 1, rows).unwrap(),
                ))
            },
        );
        let budgeted = budgeted_source.with_budget(1);
        assert!(budgeted.row(0).unwrap().is_some());
        assert_eq!(budgeted.remaining(), 0);
        assert_eq!(budgeted.row(4), Err(RowError::BudgetExceeded));
    }

    #[test]
    fn word_prev_stops_at_available_rows_without_jumping_into_unread_scrollback() {
        struct EmptySource;
        impl RowSource for EmptySource {
            fn row(&self, _row: u32) -> Result<Option<Cow<'_, VisualRow>>, RowError> {
                Ok(None)
            }
        }

        let screen = screen_from_lines(16, &["", "   alpha", "beta"], 0, 500);
        let viewport = Viewport::of_screen(&screen);
        let source = ScreenRows::new(&screen);
        assert_eq!(viewport.viewport_top(), 500);

        let mut cursor = VisualCursor::enter(viewport, Some(ScreenPos::new(1, 3)));
        assert_eq!(cursor.pos(), Pos::new(501, 3));

        let prev = cursor.motion(Motion::WordPrev, &source).unwrap();
        assert_eq!(prev.pos(), Pos::new(500, 0));
        assert_eq!(scroll_delta(prev), 0);
        assert_eq!(prev.scrolled_back(), 0);

        let at_top = cursor.motion(Motion::WordPrev, &source).unwrap();
        assert_eq!(at_top.pos(), Pos::new(500, 0));
        assert_eq!(scroll_delta(at_top), 0);

        let mut unavailable = VisualCursor::enter(viewport, Some(ScreenPos::new(2, 5)));
        let stayed = unavailable.motion(Motion::WordPrev, &EmptySource).unwrap();
        assert_eq!(stayed.pos(), Pos::new(502, 5));
        assert_eq!(scroll_delta(stayed), 0);
    }

    #[test]
    fn text_flash_does_not_exclude_next_cell_letter_past_combining_mark() {
        let glyphs = vec![
            Shows::Narrow(Grapheme::new("e\u{0301}".to_owned()).unwrap()),
            Shows::Narrow(Grapheme::new("a".to_owned()).unwrap()),
            Shows::Blank,
            Shows::Blank,
        ];
        let row = VisualRow::new(glyphs, Side::new(4).unwrap()).unwrap();
        let mut flash = TextFlash::open(vec![row], ScreenPos::new(0, 0)).unwrap();
        assert_eq!(flash.push_char('e'), FlashOutcome::Stay);
        let matches = flash.matches();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].badge, Some(Badge::One(letter('a'))));
        assert_eq!(
            flash.push_char('a'),
            FlashOutcome::Jump(ScreenPos::new(0, 0))
        );
    }

    #[test]
    fn draw_text_flash_clears_wide_glyph_spacer_when_overwriting_with_badge() {
        let screen = screen_from_lines(6, &["a日b  "], 0, 0);
        let area = Rect::new(0, 0, 6, 1);
        let mut buffer = Buffer::empty(area);
        let _ = crate::attached::draw_screen(&mut buffer, area, &screen, ScreenHighlight::None);
        assert_eq!(buffer[(1, 0)].symbol(), "日");
        assert_eq!(buffer[(2, 0)].diff_option, CellDiffOption::Skip);

        let mut flash = TextFlash::from_screen(&screen, ScreenPos::new(0, 0));
        assert_eq!(flash.push_char('日'), FlashOutcome::Stay);
        draw_text_flash(&mut buffer, area, &flash);
        assert_eq!(buffer[(1, 0)].style().bg, Some(moonlight::YELLOW));
        assert_ne!(
            buffer[(2, 0)].diff_option,
            CellDiffOption::Skip,
            "trailing spacer of overwritten wide glyph is cleared"
        );
        assert_eq!(buffer[(2, 0)].symbol(), " ");
    }

    #[test]
    fn draw_cursor_cell_highlights_leading_cell_when_on_wide_glyph_trailing_spacer() {
        let screen = screen_from_lines(6, &["a日b  "], 0, 0);
        let area = Rect::new(0, 0, 6, 1);
        let mut buffer = Buffer::empty(area);
        let _ = crate::attached::draw_screen(&mut buffer, area, &screen, ScreenHighlight::None);
        assert_eq!(buffer[(1, 0)].symbol(), "日");
        assert_eq!(buffer[(2, 0)].diff_option, CellDiffOption::Skip);

        draw_cursor_cell(&mut buffer, area, ScreenPos::new(0, 2), true);
        assert_eq!(
            buffer[(1, 0)].style().bg,
            Some(moonlight::MAUVE),
            "cursor on trailing wide-glyph spacer highlights the leading glyph cell"
        );
        assert_eq!(buffer[(2, 0)].style().bg, Some(moonlight::MAUVE));
    }

    #[test]
    fn draw_border_status_renders_exact_fit_scroll_without_prompt_and_keeps_gap_with_prompt() {
        let bounds = BorderBounds {
            views: Rect::new(0, 0, 10, 3),
            outer: Rect::new(0, 0, 10, 3),
        };
        let mut buffer = Buffer::empty(bounds.views);
        draw_border_status(
            &mut buffer,
            bounds,
            BorderStatus {
                left_prompt: None,
                right_scroll: Some(" [1/10] "),
            },
        );
        let bottom: String = (1..9).map(|x| buffer[(x, 2)].symbol()).collect();
        assert_eq!(
            bottom, " [1/10] ",
            "exact-fit scroll indicator draws when no left prompt is present"
        );

        let mut crowded = Buffer::empty(bounds.views);
        draw_border_status(
            &mut crowded,
            bounds,
            BorderStatus {
                left_prompt: Some(" g… "),
                right_scroll: Some("[12]"),
            },
        );
        assert_eq!(
            crowded[(5, 2)].symbol(),
            " ",
            "scroll indicator does not collide with left prompt without a 1-cell gap"
        );
    }

    #[test]
    fn draw_text_flash_keeps_muted_child_cells_readable_across_themes() {
        use ratatui::style::{Color, Style as RatatuiStyle};

        let screen = screen_from_lines(8, &["abcd xy "], 0, 0);
        let area = Rect::new(0, 0, 8, 1);
        let mut buffer = Buffer::empty(area);
        let _ = crate::attached::draw_screen(&mut buffer, area, &screen, ScreenHighlight::None);
        buffer[(0, 0)].set_style(
            RatatuiStyle::new()
                .fg(moonlight::foreign(0x10, 0x10, 0x10))
                .bg(moonlight::foreign(0xff, 0xff, 0xff))
                .add_modifier(Modifier::DIM),
        );
        buffer[(1, 0)].set_style(
            RatatuiStyle::new()
                .fg(moonlight::foreign(0xf0, 0xf0, 0xf0))
                .bg(moonlight::foreign(0x20, 0x20, 0x20))
                .add_modifier(Modifier::REVERSED),
        );
        buffer[(2, 0)].set_style(
            RatatuiStyle::new()
                .fg(moonlight::foreign(0xff, 0xff, 0xff))
                .bg(moonlight::foreign(0x80, 0x80, 0x80)),
        );
        buffer[(3, 0)].set_style(
            RatatuiStyle::new()
                .fg(Color::Indexed(0))
                .bg(Color::Indexed(15))
                .add_modifier(Modifier::DIM),
        );
        let mut flash = TextFlash::from_screen(&screen, ScreenPos::new(0, 0));
        assert_eq!(flash.push_char('x'), FlashOutcome::Stay);
        draw_text_flash(&mut buffer, area, &flash);
        moonlight::assert_buffer_contrast(&buffer, "text flash over styled child pane");
    }
}

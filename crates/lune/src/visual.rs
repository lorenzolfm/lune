use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ops::RangeInclusive;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_protocol::MUX_READ_ROWS_MAX;
use luned::mux::own::api;
use luned::mux::own::frames::{self, SIDE_MAX, Shows};

use crate::attached::{Row, Screen};
pub use crate::flash::{Badge, Label, Letter};
use crate::flash::{TARGETS_MAX, assign_labels};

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
    columns: u16,
    rows: u16,
    scrollback: u32,
    scrolled_back: u32,
}

impl Viewport {
    #[must_use]
    pub const fn new(columns: u16, rows: u16, scrollback: u32, scrolled_back: u32) -> Option<Self> {
        if columns == 0 || columns > SIDE_MAX {
            return None;
        }
        if rows == 0 || rows > SIDE_MAX {
            return None;
        }
        if scrolled_back > scrollback {
            return None;
        }
        if scrollback.checked_add(rows as u32).is_none() {
            return None;
        }
        Some(Self {
            columns,
            rows,
            scrollback,
            scrolled_back,
        })
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "called from key handling in #1059; tested in unit tests"
        )
    )]
    #[must_use]
    pub(crate) fn of_screen(screen: &Screen) -> Self {
        let size = screen.size();
        Self::new(
            size.columns.get(),
            size.rows.get(),
            screen.scrollback(),
            screen.scrolled_back(),
        )
        .expect("a screen's viewport dimensions and scrollback are valid")
    }

    #[must_use]
    pub const fn columns(self) -> u16 {
        self.columns
    }

    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows
    }

    #[must_use]
    pub const fn scrollback(self) -> u32 {
        self.scrollback
    }

    #[must_use]
    pub const fn scrolled_back(self) -> u32 {
        self.scrolled_back
    }

    fn assert_valid(self) {
        assert!(self.columns > 0);
        assert!(self.columns <= SIDE_MAX);
        assert!(self.rows > 0);
        assert!(self.rows <= SIDE_MAX);
        assert!(self.scrolled_back <= self.scrollback);
        assert!(self.scrollback.checked_add(u32::from(self.rows)).is_some());
    }

    #[must_use]
    pub const fn total_rows(self) -> u32 {
        self.scrollback + (self.rows as u32)
    }

    #[must_use]
    pub const fn last_row(self) -> u32 {
        self.total_rows() - 1
    }

    #[must_use]
    pub const fn last_column(self) -> u16 {
        self.columns - 1
    }

    #[must_use]
    pub const fn viewport_top(self) -> u32 {
        self.scrollback - self.scrolled_back
    }

    #[must_use]
    pub const fn viewport_bottom(self) -> u32 {
        self.viewport_top() + (self.rows as u32) - 1
    }

    #[must_use]
    pub const fn to_screen_pos(self, pos: Pos) -> Option<ScreenPos> {
        let top = self.viewport_top();
        let bottom = self.viewport_bottom();
        if pos.row < top || pos.row > bottom || pos.column >= self.columns {
            return None;
        }
        Some(ScreenPos {
            row: (pos.row - top) as u16,
            column: pos.column,
        })
    }

    #[must_use]
    pub fn from_screen_pos(self, at: ScreenPos) -> Pos {
        self.assert_valid();
        let row = self.viewport_top() + u32::from(at.row.min(self.rows - 1));
        let column = at.column.min(self.last_column());
        assert!(row >= self.viewport_top());
        assert!(row <= self.viewport_bottom());
        assert!(column < self.columns);
        Pos { row, column }
    }

    fn clamp_pos(self, pos: Pos) -> Pos {
        self.assert_valid();
        let clamped = Pos {
            row: pos.row.min(self.last_row()),
            column: pos.column.min(self.last_column()),
        };
        assert!(clamped.row < self.total_rows());
        assert!(clamped.column < self.columns);
        clamped
    }
}

pub trait RowSource {
    fn total_rows(&self) -> u32;
    fn columns(&self) -> u16;
    fn row(&self, row: u32) -> Result<Option<Cow<'_, [Shows]>>, String>;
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
pub struct LinesBuffer {
    columns: u16,
    screen_rows: u16,
    scrollback: u32,
    rows: Vec<Vec<Shows>>,
}

impl LinesBuffer {
    #[must_use]
    pub fn new(columns: u16, screen_rows: u16, rows: Vec<Vec<Shows>>) -> Option<Self> {
        if columns == 0 || columns > SIDE_MAX || screen_rows == 0 || screen_rows > SIDE_MAX {
            return None;
        }
        let total = u32::try_from(rows.len()).ok()?;
        let scrollback = total.checked_sub(u32::from(screen_rows))?;
        Viewport::new(columns, screen_rows, scrollback, 0)?;
        for line in &rows {
            let width = row_column_width(line)?;
            if width > columns {
                return None;
            }
        }
        Some(Self {
            columns,
            screen_rows,
            scrollback,
            rows,
        })
    }

    #[must_use]
    pub fn from_frame_lines(
        columns: u16,
        screen_rows: u16,
        lines: &[frames::Line],
    ) -> Option<Self> {
        let rows: Vec<Vec<Shows>> = lines
            .iter()
            .map(|line| {
                line.glyphs()
                    .iter()
                    .map(|glyph| glyph.shows.clone())
                    .collect()
            })
            .collect();
        Self::new(columns, screen_rows, rows)
    }

    #[must_use]
    pub fn viewport(&self, scrolled_back: u32) -> Option<Viewport> {
        Viewport::new(
            self.columns,
            self.screen_rows,
            self.scrollback,
            scrolled_back,
        )
    }

    #[must_use]
    pub fn visible_rows(&self, viewport: Viewport) -> Vec<Vec<Shows>> {
        viewport.assert_valid();
        let top = usize::try_from(viewport.viewport_top()).expect("u32 fits in usize");
        let count = usize::from(viewport.rows);
        let start = top.min(self.rows.len());
        let end = start.saturating_add(count).min(self.rows.len());
        assert!(end - start <= count);
        self.rows[start..end].to_vec()
    }
}

impl RowSource for LinesBuffer {
    fn total_rows(&self) -> u32 {
        self.scrollback + u32::from(self.screen_rows)
    }

    fn columns(&self) -> u16 {
        self.columns
    }

    fn row(&self, row: u32) -> Result<Option<Cow<'_, [Shows]>>, String> {
        let index = usize::try_from(row).expect("u32 fits in usize");
        Ok(self
            .rows
            .get(index)
            .map(|line| Cow::Borrowed(line.as_slice())))
    }
}

struct PageCache {
    pages: HashMap<u32, Vec<Vec<Shows>>>,
    order: VecDeque<u32>,
}

impl PageCache {
    fn new() -> Self {
        Self {
            pages: HashMap::with_capacity(CACHED_PAGES_MAX),
            order: VecDeque::with_capacity(CACHED_PAGES_MAX),
        }
    }

    fn insert(&mut self, page_index: u32, rows: Vec<Vec<Shows>>) {
        assert_eq!(self.pages.len(), self.order.len());
        if !self.pages.contains_key(&page_index) {
            if self.pages.len() >= CACHED_PAGES_MAX {
                let oldest = self
                    .order
                    .pop_front()
                    .expect("non-empty page cache always has an eviction entry");
                let removed = self.pages.remove(&oldest);
                assert!(removed.is_some());
            }
            self.order.push_back(page_index);
        }
        self.pages.insert(page_index, rows);
        assert_eq!(self.pages.len(), self.order.len());
        assert!(self.pages.len() <= CACHED_PAGES_MAX);
    }
}

pub struct PagedRows<F> {
    columns: u16,
    total_rows: u32,
    page_size: u32,
    fetch: F,
    cache: RefCell<PageCache>,
}

impl<F> PagedRows<F>
where
    F: Fn(u32, u32) -> Result<Vec<Vec<Shows>>, String>,
{
    #[must_use]
    pub fn new(columns: u16, total_rows: u32, page_size: u32, fetch: F) -> Option<Self> {
        if columns == 0
            || columns > SIDE_MAX
            || total_rows == 0
            || page_size == 0
            || page_size > MUX_READ_ROWS_MAX
        {
            return None;
        }
        Some(Self {
            columns,
            total_rows,
            page_size,
            fetch,
            cache: RefCell::new(PageCache::new()),
        })
    }

    pub fn clear_cache(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.pages.clear();
        cache.order.clear();
        assert_eq!(cache.pages.len(), 0);
        assert_eq!(cache.order.len(), 0);
    }
}

impl<F> RowSource for PagedRows<F>
where
    F: Fn(u32, u32) -> Result<Vec<Vec<Shows>>, String>,
{
    fn total_rows(&self) -> u32 {
        self.total_rows
    }

    fn columns(&self) -> u16 {
        self.columns
    }

    fn row(&self, row: u32) -> Result<Option<Cow<'_, [Shows]>>, String> {
        assert!(self.page_size > 0);
        assert!(self.page_size <= MUX_READ_ROWS_MAX);
        if row >= self.total_rows {
            return Ok(None);
        }
        let page_index = row / self.page_size;
        let offset = usize::try_from(row % self.page_size).expect("u32 fits in usize");
        if let Some(found) = self
            .cache
            .borrow()
            .pages
            .get(&page_index)
            .and_then(|page| page.get(offset))
            .cloned()
        {
            return Ok(Some(Cow::Owned(found)));
        }
        let page_start = page_index
            .checked_mul(self.page_size)
            .expect("page_start is at most row");
        let count = self.page_size.min(self.total_rows - page_start);
        assert!((1..=MUX_READ_ROWS_MAX).contains(&count));
        let expected_count = usize::try_from(count).expect("u32 fits in usize");
        let mut fetched = Vec::with_capacity(expected_count);
        let mut cursor = page_start;
        let page_end = page_start + count;
        let mut rounds = 0u32;
        while cursor < page_end && rounds < count {
            let remaining = page_end - cursor;
            let remaining_max = usize::try_from(remaining).expect("u32 fits in usize");
            let chunk = (self.fetch)(cursor, remaining)?;
            if chunk.is_empty() {
                break;
            }
            if chunk.len() > remaining_max {
                return Err(format!(
                    "paged fetch returned {} rows, more than the {remaining} requested",
                    chunk.len()
                ));
            }
            for line in &chunk {
                if row_column_width(line).is_none() {
                    return Err(format!(
                        "paged fetch returned a row wider than SIDE_MAX ({SIDE_MAX})"
                    ));
                }
            }
            let chunk_len = u32::try_from(chunk.len()).expect("chunk len fits in u32");
            fetched.extend(chunk);
            cursor = cursor.saturating_add(chunk_len);
            rounds += 1;
        }
        assert!(fetched.len() <= expected_count);
        let result = fetched.get(offset).cloned();
        if fetched.len() == expected_count {
            self.cache.borrow_mut().insert(page_index, fetched);
        }
        Ok(result.map(Cow::Owned))
    }
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "called from key handling in #1059; tested in unit tests"
    )
)]
pub(crate) struct ScreenRows<'a> {
    screen: &'a Screen,
    viewport: Viewport,
}

impl<'a> ScreenRows<'a> {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "called from key handling in #1059; tested in unit tests"
        )
    )]
    #[must_use]
    pub(crate) fn new(screen: &'a Screen) -> Self {
        Self {
            screen,
            viewport: Viewport::of_screen(screen),
        }
    }
}

impl RowSource for ScreenRows<'_> {
    fn total_rows(&self) -> u32 {
        self.viewport.total_rows()
    }

    fn columns(&self) -> u16 {
        self.viewport.columns
    }

    fn row(&self, row: u32) -> Result<Option<Cow<'_, [Shows]>>, String> {
        let top = self.viewport.viewport_top();
        let Some(offset) = row.checked_sub(top) else {
            return Ok(None);
        };
        let index = usize::try_from(offset).expect("u32 fits in usize");
        let Some(line): Option<&Row> = self.screen.lines().get(index) else {
            return Ok(None);
        };
        let glyphs: Vec<Shows> = line
            .glyphs()
            .iter()
            .map(|glyph| glyph.shows.clone())
            .collect();
        Ok(Some(Cow::Owned(glyphs)))
    }
}

#[must_use]
pub fn slice_row_text<'a>(
    glyphs: impl IntoIterator<Item = &'a Shows>,
    from: u16,
    to: u16,
) -> String {
    assert!(from <= to, "slice_row_text range {from}..={to} is inverted");
    let mut said = String::new();
    let mut column: u16 = 0;
    for shows in glyphs {
        let width = shows.columns();
        let next_column = column
            .checked_add(width)
            .expect("row width does not overflow u16");
        assert!(
            next_column <= SIDE_MAX,
            "row width {next_column} exceeds SIDE_MAX ({SIDE_MAX})"
        );
        let end = next_column - 1;
        if end >= from && column <= to {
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
pub struct Selection {
    pub anchor: Pos,
    pub cursor: Pos,
    pub kind: SelectionKind,
}

impl Selection {
    #[must_use]
    pub fn normalized(self) -> (Pos, Pos) {
        match self.kind {
            SelectionKind::Char => {
                if self.cursor < self.anchor {
                    (self.cursor, self.anchor)
                } else {
                    (self.anchor, self.cursor)
                }
            }
            SelectionKind::Line => {
                let first_row = self.anchor.row.min(self.cursor.row);
                let last_row = self.anchor.row.max(self.cursor.row);
                (Pos::new(first_row, 0), Pos::new(last_row, u16::MAX))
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
        match self.kind {
            SelectionKind::Char => {
                let (first, last) = self.normalized();
                first <= pos && pos <= last
            }
            SelectionKind::Line => self.row_range().contains(&pos.row),
        }
    }

    #[must_use]
    pub fn holds_screen_cell(self, viewport: Viewport, at: ScreenPos) -> bool {
        if at.row >= viewport.rows || at.column >= viewport.columns {
            return false;
        }
        self.holds(viewport.from_screen_pos(at))
    }

    pub fn extract_text(self, source: &dyn RowSource) -> Result<String, String> {
        let (first, last) = self.normalized();
        assert!(first <= last);
        let span = last.row.saturating_sub(first.row).saturating_add(1);
        let limit = usize::try_from(span)
            .expect("u32 fits in usize")
            .min(EXTRACT_ROWS_MAX);
        assert!(limit <= EXTRACT_ROWS_MAX);
        let mut rows = Vec::with_capacity(limit.min(1024));
        for offset in 0..limit {
            let row = first.row + u32::try_from(offset).expect("offset fits in u32");
            let Some(glyphs) = source.row(row)? else {
                break;
            };
            let from = if row == first.row { first.column } else { 0 };
            let to = if row == last.row {
                last.column
            } else {
                u16::MAX
            };
            assert!(from <= to);
            rows.push(slice_row_text(glyphs.as_ref(), from, to));
        }
        assert!(rows.len() <= limit);
        Ok(rows.join("\n"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveOutcome {
    pub pos: Pos,
    pub scroll_delta: i32,
    pub scrolled_back: u32,
}

impl MoveOutcome {
    #[must_use]
    pub const fn scroll_event(self) -> Option<api::Scroll> {
        if self.scroll_delta == 0 {
            None
        } else {
            Some(api::Scroll {
                back: self.scroll_delta,
            })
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
    pos: Pos,
    selection: Option<SelectionState>,
    search: Option<String>,
}

impl VisualCursor {
    #[must_use]
    pub fn enter(viewport: Viewport, terminal_cursor: Option<ScreenPos>) -> Self {
        viewport.assert_valid();
        let pos = match terminal_cursor {
            Some(at) => viewport.from_screen_pos(at),
            None => Pos::new(viewport.viewport_bottom(), 0),
        };
        let cursor = Self {
            viewport,
            pos,
            selection: None,
            search: None,
        };
        cursor.assert_invariants();
        cursor
    }

    #[must_use]
    pub fn at(mut viewport: Viewport, pos: Pos) -> Self {
        viewport.assert_valid();
        let pos = viewport.clamp_pos(pos);
        follow_row(&mut viewport, pos.row);
        let cursor = Self {
            viewport,
            pos,
            selection: None,
            search: None,
        };
        cursor.assert_invariants();
        cursor
    }

    #[must_use]
    pub const fn pos(&self) -> Pos {
        self.pos
    }

    #[must_use]
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    #[must_use]
    pub const fn screen_pos(&self) -> Option<ScreenPos> {
        self.viewport.to_screen_pos(self.pos)
    }

    #[must_use]
    pub fn search_query(&self) -> Option<&str> {
        self.search.as_deref()
    }

    #[must_use]
    pub const fn selection(&self) -> Option<Selection> {
        match self.selection {
            Some(SelectionState { anchor, kind }) => Some(Selection {
                anchor,
                cursor: self.pos,
                kind,
            }),
            None => None,
        }
    }

    pub fn start_selection(&mut self, kind: SelectionKind) {
        self.selection = match self.selection {
            Some(state) => Some(SelectionState {
                anchor: state.anchor,
                kind,
            }),
            None => Some(SelectionState {
                anchor: self.pos,
                kind,
            }),
        };
        self.assert_invariants();
    }

    pub fn toggle_selection(&mut self, kind: SelectionKind) {
        self.selection = match self.selection {
            Some(state) if state.kind == kind => None,
            Some(state) => Some(SelectionState {
                anchor: state.anchor,
                kind,
            }),
            None => Some(SelectionState {
                anchor: self.pos,
                kind,
            }),
        };
        self.assert_invariants();
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.assert_invariants();
    }

    pub fn selected_text(&self, source: &dyn RowSource) -> Result<Option<String>, String> {
        self.selection()
            .map(|selection| selection.extract_text(source))
            .transpose()
    }

    pub fn sync_viewport(&mut self, viewport: Viewport) {
        viewport.assert_valid();
        self.viewport = viewport;
        let top = viewport.viewport_top();
        let bottom = viewport.viewport_bottom();
        self.pos = Pos {
            row: self.pos.row.clamp(top, bottom),
            column: self.pos.column.min(viewport.last_column()),
        };
        if let Some(selection) = &mut self.selection {
            selection.anchor = viewport.clamp_pos(selection.anchor);
        }
        self.assert_invariants();
    }

    pub fn motion(
        &mut self,
        motion: Motion,
        source: &dyn RowSource,
    ) -> Result<MoveOutcome, String> {
        self.assert_invariants();
        let scrolled_back_previous = self.viewport.scrolled_back;
        match motion {
            Motion::Left => {
                self.pos.column = step_left(self.pos.row, self.pos.column, source)?;
            }
            Motion::Right => {
                self.pos.column =
                    step_right(self.pos.row, self.pos.column, self.viewport.columns, source)?;
            }
            Motion::Up => {
                self.pos.row = self.pos.row.saturating_sub(1);
                self.pos.column = snap_column(self.pos.row, self.pos.column, source)?;
            }
            Motion::Down => {
                self.pos.row = self.pos.row.saturating_add(1).min(self.viewport.last_row());
                self.pos.column = snap_column(self.pos.row, self.pos.column, source)?;
            }
            Motion::WordNext => {
                self.pos = word_next(self.pos, self.viewport.total_rows(), source)?;
            }
            Motion::WordPrev => {
                self.pos = word_prev(self.pos, source)?;
            }
            Motion::HalfPageUp => {
                let half = u32::from((self.viewport.rows / 2).max(1));
                self.pos.row = self.pos.row.saturating_sub(half);
                self.viewport.scrolled_back = self
                    .viewport
                    .scrolled_back
                    .saturating_add(half)
                    .min(self.viewport.scrollback);
                self.pos.column = snap_column(self.pos.row, self.pos.column, source)?;
            }
            Motion::HalfPageDown => {
                let half = u32::from((self.viewport.rows / 2).max(1));
                self.pos.row = self
                    .pos
                    .row
                    .saturating_add(half)
                    .min(self.viewport.last_row());
                self.viewport.scrolled_back = self.viewport.scrolled_back.saturating_sub(half);
                self.pos.column = snap_column(self.pos.row, self.pos.column, source)?;
            }
            Motion::Top => {
                self.pos = Pos::new(0, 0);
            }
            Motion::Bottom => {
                self.pos = Pos::new(self.viewport.last_row(), 0);
            }
        }
        Ok(self.finish_move(scrolled_back_previous))
    }

    pub fn search_forward(
        &mut self,
        query: &str,
        source: &dyn RowSource,
    ) -> Result<Option<MoveOutcome>, String> {
        let trimmed_query = truncate_utf8(query, SEARCH_QUERY_BYTES_MAX);
        if trimmed_query.is_empty() {
            return Ok(None);
        }
        self.search = Some(trimmed_query.to_owned());
        self.search_next(source)
    }

    pub fn search_next(&mut self, source: &dyn RowSource) -> Result<Option<MoveOutcome>, String> {
        self.assert_invariants();
        let Some(query) = self.search.as_deref() else {
            return Ok(None);
        };
        let Some(found) = find_forward(query, self.pos, self.viewport.total_rows(), source)? else {
            return Ok(None);
        };
        let scrolled_back_previous = self.viewport.scrolled_back;
        self.pos = found;
        Ok(Some(self.finish_move(scrolled_back_previous)))
    }

    pub fn search_prev(&mut self, source: &dyn RowSource) -> Result<Option<MoveOutcome>, String> {
        self.assert_invariants();
        let Some(query) = self.search.as_deref() else {
            return Ok(None);
        };
        let Some(found) = find_backward(query, self.pos, self.viewport.total_rows(), source)?
        else {
            return Ok(None);
        };
        let scrolled_back_previous = self.viewport.scrolled_back;
        self.pos = found;
        Ok(Some(self.finish_move(scrolled_back_previous)))
    }

    pub fn jump_to_screen(&mut self, at: ScreenPos) -> MoveOutcome {
        self.assert_invariants();
        let scrolled_back_previous = self.viewport.scrolled_back;
        self.pos = self.viewport.from_screen_pos(at);
        self.finish_move(scrolled_back_previous)
    }

    pub fn to_bottom(&mut self) -> MoveOutcome {
        self.assert_invariants();
        let scrolled_back_previous = self.viewport.scrolled_back;
        self.selection = None;
        self.pos = Pos::new(self.viewport.last_row(), 0);
        self.viewport.scrolled_back = 0;
        self.finish_move(scrolled_back_previous)
    }

    fn finish_move(&mut self, scrolled_back_previous: u32) -> MoveOutcome {
        self.pos = self.viewport.clamp_pos(self.pos);
        follow_row(&mut self.viewport, self.pos.row);
        self.assert_invariants();
        let scroll_delta = signed_scroll_delta(scrolled_back_previous, self.viewport.scrolled_back);
        MoveOutcome {
            pos: self.pos,
            scroll_delta,
            scrolled_back: self.viewport.scrolled_back,
        }
    }

    fn assert_invariants(&self) {
        self.viewport.assert_valid();
        assert!(self.pos.row < self.viewport.total_rows());
        assert!(self.pos.column < self.viewport.columns);
        assert!(
            self.pos.row >= self.viewport.viewport_top(),
            "cursor row {} above viewport top {}",
            self.pos.row,
            self.viewport.viewport_top()
        );
        assert!(
            self.pos.row <= self.viewport.viewport_bottom(),
            "cursor row {} below viewport bottom {}",
            self.pos.row,
            self.viewport.viewport_bottom()
        );
        if let Some(selection) = self.selection {
            assert!(selection.anchor.row < self.viewport.total_rows());
            assert!(selection.anchor.column < self.viewport.columns);
        }
    }
}

fn follow_row(viewport: &mut Viewport, row: u32) {
    viewport.assert_valid();
    assert!(row < viewport.total_rows());
    let top = viewport.viewport_top();
    let bottom = viewport.viewport_bottom();
    if row < top {
        viewport.scrolled_back = viewport.scrollback - row;
    } else if row > bottom {
        let new_top = row + 1 - u32::from(viewport.rows);
        viewport.scrolled_back = viewport.scrollback - new_top;
    }
    assert!(viewport.scrolled_back <= viewport.scrollback);
    assert!(row >= viewport.viewport_top());
    assert!(row <= viewport.viewport_bottom());
}

fn signed_scroll_delta(scrolled_back_previous: u32, scrolled_back_current: u32) -> i32 {
    let delta = if scrolled_back_current >= scrolled_back_previous {
        i32::try_from(scrolled_back_current - scrolled_back_previous).unwrap_or(i32::MAX)
    } else {
        let diff = scrolled_back_previous - scrolled_back_current;
        i32::try_from(diff).map_or(i32::MIN, |magnitude| -magnitude)
    };
    match scrolled_back_current.cmp(&scrolled_back_previous) {
        std::cmp::Ordering::Greater => assert!(delta > 0),
        std::cmp::Ordering::Less => assert!(delta < 0),
        std::cmp::Ordering::Equal => assert_eq!(delta, 0),
    }
    delta
}

fn snap_column(row: u32, column: u16, source: &dyn RowSource) -> Result<u16, String> {
    let Some(glyphs) = source.row(row)? else {
        return Ok(column);
    };
    let mut current: u16 = 0;
    for shows in glyphs.iter() {
        let width = shows.columns();
        let next = current
            .checked_add(width)
            .expect("row width does not overflow u16");
        assert!(next <= SIDE_MAX);
        if column < next {
            assert!(current <= column);
            return Ok(current);
        }
        current = next;
    }
    Ok(column)
}

fn step_left(row: u32, column: u16, source: &dyn RowSource) -> Result<u16, String> {
    if column == 0 {
        return Ok(0);
    }
    let Some(glyphs) = source.row(row)? else {
        return Ok(column - 1);
    };
    let mut current: u16 = 0;
    let mut previous: u16 = 0;
    for shows in glyphs.iter() {
        let width = shows.columns();
        let next = current
            .checked_add(width)
            .expect("row width does not overflow u16");
        assert!(next <= SIDE_MAX);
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

fn step_right(row: u32, column: u16, columns: u16, source: &dyn RowSource) -> Result<u16, String> {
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
    for shows in glyphs.iter() {
        let width = shows.columns();
        let next = current
            .checked_add(width)
            .expect("row width does not overflow u16");
        assert!(next <= SIDE_MAX);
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

fn row_cells(glyphs: &[Shows]) -> Vec<(u16, CharClass)> {
    assert!(glyphs.len() <= usize::from(SIDE_MAX));
    let mut cells = Vec::with_capacity(glyphs.len());
    let mut column: u16 = 0;
    for shows in glyphs {
        cells.push((column, cell_class(shows)));
        column = column
            .checked_add(shows.columns())
            .expect("row width does not overflow u16");
        assert!(column <= SIDE_MAX);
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

fn word_next(start: Pos, total_rows: u32, source: &dyn RowSource) -> Result<Pos, String> {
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
        for shows in glyphs.iter() {
            if cell_class(shows) != CharClass::Whitespace {
                return Ok(Pos::new(row, column));
            }
            column = column
                .checked_add(shows.columns())
                .expect("row width does not overflow u16");
            assert!(column <= SIDE_MAX);
        }
    }

    Ok(last_word_cell.unwrap_or(start))
}

fn word_prev(start: Pos, source: &dyn RowSource) -> Result<Pos, String> {
    if let Some(glyphs) = source.row(start.row)? {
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
    for row in (first_scan..start.row).rev() {
        let Some(glyphs) = source.row(row)? else {
            break;
        };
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

    Ok(Pos::new(first_scan, 0))
}

struct RowChar {
    character: char,
    column: u16,
    cell_width: u16,
    starts_cell: bool,
}

fn row_chars(glyphs: &[Shows]) -> Vec<RowChar> {
    assert!(glyphs.len() <= usize::from(SIDE_MAX));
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
        let next_column = column
            .checked_add(width)
            .expect("row width does not overflow u16");
        assert!(next_column <= SIDE_MAX);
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
        column = next_column;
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

fn row_matches_at(glyphs: &[Shows], needle: &[char], case_sensitive: bool) -> Vec<u16> {
    if needle.is_empty() {
        return Vec::new();
    }
    let chars = row_chars(glyphs);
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

fn find_forward(
    query: &str,
    start: Pos,
    total_rows: u32,
    source: &dyn RowSource,
) -> Result<Option<Pos>, String> {
    if query.is_empty() || total_rows == 0 {
        return Ok(None);
    }
    assert!(start.row < total_rows);
    assert!(query.len() <= SEARCH_QUERY_BYTES_MAX);
    let case_sensitive = query.chars().any(char::is_uppercase);
    let needle: Vec<char> = query.chars().collect();
    let steps_max = total_rows.min(SCAN_ROWS_MAX);
    assert!(steps_max <= SCAN_ROWS_MAX);
    for step in 0..=steps_max {
        let row = step_row_forward(start.row, step, total_rows);
        let Some(glyphs) = source.row(row)? else {
            continue;
        };
        let matches = row_matches_at(&glyphs, &needle, case_sensitive);
        let found_column = if step == 0 {
            matches.into_iter().find(|&column| column > start.column)
        } else if step == total_rows {
            matches.into_iter().find(|&column| column <= start.column)
        } else {
            matches.into_iter().next()
        };
        if let Some(column) = found_column {
            return Ok(Some(Pos::new(row, column)));
        }
    }
    Ok(None)
}

fn find_backward(
    query: &str,
    start: Pos,
    total_rows: u32,
    source: &dyn RowSource,
) -> Result<Option<Pos>, String> {
    if query.is_empty() || total_rows == 0 {
        return Ok(None);
    }
    assert!(start.row < total_rows);
    assert!(query.len() <= SEARCH_QUERY_BYTES_MAX);
    let case_sensitive = query.chars().any(char::is_uppercase);
    let needle: Vec<char> = query.chars().collect();
    let steps_max = total_rows.min(SCAN_ROWS_MAX);
    assert!(steps_max <= SCAN_ROWS_MAX);
    for step in 0..=steps_max {
        let row = step_row_backward(start.row, step, total_rows);
        let Some(glyphs) = source.row(row)? else {
            continue;
        };
        let matches = row_matches_at(&glyphs, &needle, case_sensitive);
        let found_column = if step == 0 {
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
        };
        if let Some(column) = found_column {
            return Ok(Some(Pos::new(row, column)));
        }
    }
    Ok(None)
}

fn truncate_utf8(text: &str, bytes_max: usize) -> &str {
    if text.len() <= bytes_max {
        return text;
    }
    let mut end = bytes_max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    assert!(end <= bytes_max);
    assert!(text.is_char_boundary(end));
    &text[..end]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlashMatch {
    pub at: ScreenPos,
    pub columns: u16,
    pub badge: Option<Badge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashOutcome {
    Stay,
    Cancel,
    Jump(ScreenPos),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FlashEntry {
    at: ScreenPos,
    columns: u16,
    next_letter: Option<Letter>,
    label: Option<Label>,
}

#[derive(Clone, Debug)]
pub struct TextFlash {
    rows: Vec<Vec<Shows>>,
    origin: ScreenPos,
    typed: String,
    entries: Vec<FlashEntry>,
    lead: Option<Letter>,
}

impl TextFlash {
    #[must_use]
    pub fn open(rows: Vec<Vec<Shows>>, origin: ScreenPos) -> Self {
        assert!(
            rows.len() <= usize::from(SIDE_MAX),
            "TextFlash rows {} exceed SIDE_MAX ({SIDE_MAX})",
            rows.len()
        );
        for line in &rows {
            assert!(
                row_column_width(line).is_some(),
                "TextFlash row width exceeds SIDE_MAX ({SIDE_MAX})"
            );
        }
        Self {
            rows,
            origin,
            typed: String::new(),
            entries: Vec::new(),
            lead: None,
        }
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "called from key handling in #1059; tested in unit tests"
        )
    )]
    #[must_use]
    pub(crate) fn from_screen(screen: &Screen, origin: ScreenPos) -> Self {
        let rows: Vec<Vec<Shows>> = screen
            .lines()
            .iter()
            .map(|row| {
                row.glyphs()
                    .iter()
                    .map(|glyph| glyph.shows.clone())
                    .collect()
            })
            .collect();
        Self::open(rows, origin)
    }

    #[must_use]
    pub fn typed(&self) -> &str {
        &self.typed
    }

    #[must_use]
    pub const fn lead(&self) -> Option<Letter> {
        self.lead
    }

    fn entry_match(&self, entry: &FlashEntry) -> Option<FlashMatch> {
        let badge = match (self.lead, entry.label) {
            (None, label) => label.map(Badge::from_label),
            (Some(lead), Some(Label::Two(first, second))) if first == lead => {
                Some(Badge::Second { first, second })
            }
            (Some(_), _) => return None,
        };
        Some(FlashMatch {
            at: entry.at,
            columns: entry.columns,
            badge,
        })
    }

    #[must_use]
    pub fn matches(&self) -> Vec<FlashMatch> {
        self.entries
            .iter()
            .filter_map(|entry| self.entry_match(entry))
            .collect()
    }

    #[must_use]
    pub fn match_at(&self, at: ScreenPos) -> Option<FlashMatch> {
        self.entries
            .iter()
            .find(|entry| entry.at == at)
            .and_then(|entry| self.entry_match(entry))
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
        if self.lead.take().is_some() {
            self.assert_invariants();
            return FlashOutcome::Stay;
        }
        if self.typed.pop().is_none() {
            return FlashOutcome::Cancel;
        }
        self.recompute(false);
        FlashOutcome::Stay
    }

    pub fn push_char(&mut self, character: char) -> FlashOutcome {
        if character.is_control() {
            return FlashOutcome::Stay;
        }
        if let Some(lead) = self.lead {
            let Some(second_key) = Letter::from_ascii(character) else {
                return FlashOutcome::Stay;
            };
            let found = self.entries.iter().find(|entry| {
                matches!(
                    entry.label,
                    Some(Label::Two(first, second)) if first == lead && second == second_key
                )
            });
            return match found {
                Some(entry) => FlashOutcome::Jump(entry.at),
                None => FlashOutcome::Stay,
            };
        }

        if !self.typed.is_empty()
            && let Some(key_letter) = Letter::from_ascii(character)
        {
            if let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.label == Some(Label::One(key_letter)))
            {
                return FlashOutcome::Jump(entry.at);
            }
            let has_prefix = self.entries.iter().any(
                |entry| matches!(entry.label, Some(Label::Two(first, _)) if first == key_letter),
            );
            if has_prefix {
                self.lead = Some(key_letter);
                self.assert_invariants();
                return FlashOutcome::Stay;
            }
        }

        if self.typed.chars().count() < TEXT_FLASH_CHARS_MAX {
            let preserve = !self.typed.is_empty();
            self.typed.push(character);
            self.recompute(preserve);
        }
        self.assert_invariants();
        FlashOutcome::Stay
    }

    fn enter(&self) -> FlashOutcome {
        if self.lead.is_some() {
            return FlashOutcome::Stay;
        }
        match self.entries.first() {
            Some(entry) => FlashOutcome::Jump(entry.at),
            None => FlashOutcome::Stay,
        }
    }

    fn recompute(&mut self, preserve: bool) {
        assert!(self.rows.len() <= usize::from(SIDE_MAX));
        let previous: HashMap<ScreenPos, Label> = if preserve {
            self.entries
                .iter()
                .filter_map(|entry| entry.label.map(|label| (entry.at, label)))
                .collect()
        } else {
            HashMap::new()
        };
        self.entries.clear();
        self.lead = None;
        if self.typed.is_empty() {
            self.assert_invariants();
            return;
        }
        let needle: Vec<char> = self.typed.chars().collect();
        assert_ne!(needle.len(), 0);
        assert!(needle.len() <= TEXT_FLASH_CHARS_MAX);
        let case_sensitive = needle.iter().any(|character| character.is_uppercase());
        let origin = self.origin;
        let mut found = Vec::with_capacity(TEXT_FLASH_MATCHES_MAX);
        for (row_index, glyphs) in self.rows.iter().enumerate() {
            let row = u16::try_from(row_index).expect("rows len fits in SIDE_MAX <= u16::MAX");
            collect_row_flash_matches(row, glyphs, &needle, case_sensitive, &mut found);
            if found.len() >= FLASH_CANDIDATES_MAX {
                found.sort_by_key(|entry| (manhattan_distance(entry.at, origin), entry.at));
                found.truncate(TEXT_FLASH_MATCHES_MAX);
            }
        }
        found.sort_by_key(|entry| (manhattan_distance(entry.at, origin), entry.at));
        if found.len() > TEXT_FLASH_MATCHES_MAX {
            found.truncate(TEXT_FLASH_MATCHES_MAX);
        }
        let allow_more_typing = needle.len() < TEXT_FLASH_CHARS_MAX;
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
        for (entry, label) in found.iter_mut().zip(labels) {
            entry.label = label;
        }
        self.entries = found;
        self.assert_invariants();
    }

    fn assert_invariants(&self) {
        assert!(self.rows.len() <= usize::from(SIDE_MAX));
        assert!(self.typed.chars().count() <= TEXT_FLASH_CHARS_MAX);
        assert!(self.entries.len() <= TEXT_FLASH_MATCHES_MAX);
        if let Some(lead) = self.lead {
            assert!(
                self.entries.iter().any(
                    |entry| matches!(entry.label, Some(Label::Two(first, _)) if first == lead)
                ),
                "active flash prefix always has a matching two-letter label"
            );
        }
    }
}

fn collect_row_flash_matches(
    row: u16,
    glyphs: &[Shows],
    needle: &[char],
    case_sensitive: bool,
    out: &mut Vec<FlashEntry>,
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
            let end_column = last_char
                .column
                .checked_add(last_char.cell_width)
                .expect("row width does not overflow u16");
            assert!(end_column <= SIDE_MAX);
            assert!(end_column > start_column);
            let columns = end_column - start_column;
            let mut after = index + needle.len();
            while after < chars.len() && chars[after].column < end_column {
                after += 1;
            }
            assert!(after > index);
            let next_letter = chars
                .get(after)
                .and_then(|next| Letter::from_ascii(next.character));
            out.push(FlashEntry {
                at: ScreenPos::new(row, start_column),
                columns,
                next_letter,
                label: None,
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
    use crate::attached::{self, At, Selection as MouseSelection};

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
            .with_scrollback(Scrollback {
                kept: scrollback,
                back: scrolled_back,
            })
            .unwrap();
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
        assert_eq!(right1.pos, Pos::new(8, 7));
        assert_eq!(right1.scroll_delta, 0);

        let right_over_wide = cursor.motion(Motion::Right, &buffer).unwrap();
        assert_eq!(right_over_wide.pos, Pos::new(8, 9));

        let left_back_onto_wide = cursor.motion(Motion::Left, &buffer).unwrap();
        assert_eq!(left_back_onto_wide.pos, Pos::new(8, 7));

        let up_scrolls = cursor.motion(Motion::Up, &buffer).unwrap();
        assert_eq!(up_scrolls.pos, Pos::new(7, 7));
        assert_eq!(up_scrolls.scrolled_back, 1);
        assert_eq!(up_scrolls.scroll_delta, 1);
        assert_eq!(up_scrolls.scroll_event(), Some(api::Scroll { back: 1 }));
        assert_eq!(cursor.screen_pos(), Some(ScreenPos::new(0, 7)));

        for _ in 0..3 {
            let outcome = cursor.motion(Motion::Down, &buffer).unwrap();
            assert_eq!(outcome.scroll_delta, 0);
        }
        assert_eq!(cursor.pos(), Pos::new(10, 7));
        assert_eq!(cursor.viewport().scrolled_back(), 1);

        let down_scrolls = cursor.motion(Motion::Down, &buffer).unwrap();
        assert_eq!(down_scrolls.pos, Pos::new(11, 7));
        assert_eq!(down_scrolls.scrolled_back, 0);
        assert_eq!(down_scrolls.scroll_delta, -1);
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
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(0, 9)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(0, 13)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(0, 14)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(0, 19)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(0, 20)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(0, 21)
        );
        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(2, 3)
        );

        let into_screen = cursor.motion(Motion::WordNext, &buffer).unwrap();
        assert_eq!(into_screen.pos, Pos::new(3, 0));
        assert_eq!(into_screen.scrolled_back, 1);
        assert_eq!(into_screen.scroll_delta, -1);

        assert_eq!(
            cursor.motion(Motion::WordNext, &buffer).unwrap().pos,
            Pos::new(3, 5)
        );
        let to_last = cursor.motion(Motion::WordNext, &buffer).unwrap();
        assert_eq!(to_last.pos, Pos::new(4, 0));
        assert_eq!(to_last.scrolled_back, 0);

        let end_of_last = cursor.motion(Motion::WordNext, &buffer).unwrap();
        assert_eq!(end_of_last.pos, Pos::new(4, 2));

        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(4, 0)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(3, 5)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(3, 0)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(2, 3)
        );

        let back_to_scrollback = cursor.motion(Motion::WordPrev, &buffer).unwrap();
        assert_eq!(back_to_scrollback.pos, Pos::new(0, 21));
        assert_eq!(back_to_scrollback.scrolled_back, 2);
        assert_eq!(back_to_scrollback.scroll_delta, 2);

        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(0, 20)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(0, 19)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(0, 14)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(0, 13)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(0, 9)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
            Pos::new(0, 0)
        );
        assert_eq!(
            cursor.motion(Motion::WordPrev, &buffer).unwrap().pos,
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
        assert_eq!(up1.pos, Pos::new(24, 0));
        assert_eq!(up1.scrolled_back, 5);
        assert_eq!(up1.scroll_delta, 5);

        let up2 = cursor.motion(Motion::HalfPageUp, &buffer).unwrap();
        assert_eq!(up2.pos, Pos::new(19, 0));
        assert_eq!(up2.scrolled_back, 10);
        assert_eq!(up2.scroll_delta, 5);

        let top = cursor.motion(Motion::Top, &buffer).unwrap();
        assert_eq!(top.pos, Pos::new(0, 0));
        assert_eq!(top.scrolled_back, 20);
        assert_eq!(top.scroll_delta, 10);

        let down1 = cursor.motion(Motion::HalfPageDown, &buffer).unwrap();
        assert_eq!(down1.pos, Pos::new(5, 0));
        assert_eq!(down1.scrolled_back, 15);
        assert_eq!(down1.scroll_delta, -5);

        let bottom = cursor.motion(Motion::Bottom, &buffer).unwrap();
        assert_eq!(bottom.pos, Pos::new(29, 0));
        assert_eq!(bottom.scrolled_back, 0);
        assert_eq!(bottom.scroll_delta, -15);

        cursor.motion(Motion::Top, &buffer).unwrap();
        cursor.start_selection(SelectionKind::Line);
        let reset = cursor.to_bottom();
        assert_eq!(reset.pos, Pos::new(29, 0));
        assert_eq!(reset.scrolled_back, 0);
        assert_eq!(reset.scroll_delta, -20);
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

        assert_eq!(cursor.search_forward("", &buffer).unwrap(), None);
        assert_eq!(cursor.search_forward("missing", &buffer).unwrap(), None);
        assert_eq!(cursor.pos(), Pos::new(5, 0));

        let first = cursor.search_forward("foo", &buffer).unwrap().unwrap();
        assert_eq!(first.pos, Pos::new(0, 6));
        assert_eq!(first.scrolled_back, 3);
        assert_eq!(first.scroll_delta, 3);
        assert_eq!(cursor.search_query(), Some("foo"));

        let second = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(second.pos, Pos::new(0, 14));
        assert_eq!(second.scroll_delta, 0);

        let third = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(third.pos, Pos::new(2, 7));

        let fourth = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(fourth.pos, Pos::new(3, 8));
        assert_eq!(fourth.scrolled_back, 2);
        assert_eq!(fourth.scroll_delta, -1);

        let wrapped = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(wrapped.pos, Pos::new(0, 6));
        assert_eq!(wrapped.scrolled_back, 3);

        let prev = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(prev.pos, Pos::new(3, 8));
        assert_eq!(prev.scrolled_back, 2);

        let prev2 = cursor.search_prev(&buffer).unwrap().unwrap();
        assert_eq!(prev2.pos, Pos::new(2, 7));

        let exact = cursor.search_forward("Foo", &buffer).unwrap().unwrap();
        assert_eq!(exact.pos, Pos::new(0, 14));
        let exact_wrap = cursor.search_next(&buffer).unwrap().unwrap();
        assert_eq!(exact_wrap.pos, Pos::new(0, 14));
    }

    #[test]
    fn selection_across_scrolled_off_rows_returns_exact_text() {
        let lines: Vec<String> = (0..12).map(|i| format!("row-{i:02} content")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let buffer = buffer_from_lines(20, 4, &refs);
        let fetches = Cell::new(0u32);
        let paged = PagedRows::new(20, 12, 4, |from, count| {
            fetches.set(fetches.get() + 1);
            let start = usize::try_from(from).unwrap();
            let end = (start + usize::try_from(count).unwrap()).min(12);
            Ok((start..end).map(|i| shows_row(20, refs[i])).collect())
        })
        .unwrap();

        let viewport = buffer.viewport(0).unwrap();
        let mut cursor = VisualCursor::at(viewport, Pos::new(10, 5));
        cursor.start_selection(SelectionKind::Char);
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
            cursor.start_selection(SelectionKind::Char);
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
            cursor.start_selection(SelectionKind::Line);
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
        assert_eq!(wide_match.columns, 2);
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
        cursor.start_selection(SelectionKind::Char);
        cursor.jump_to_screen(ScreenPos::new(2, 8));
        assert_eq!(cursor.pos(), Pos::new(2, 8));
        assert_eq!(cursor.selection().unwrap().anchor, Pos::new(0, 0));
    }

    #[test]
    fn text_flash_overflows_to_two_letter_labels_and_handles_prefix_and_backspace() {
        let rows: Vec<Vec<Shows>> = (0..4)
            .map(|_| shows_row(20, "x x x x x x x x x x"))
            .collect();
        let mut flash = TextFlash::open(rows, ScreenPos::new(0, 0));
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

        let mut cancel_flash = TextFlash::open(vec![shows_row(8, "abc")], ScreenPos::new(0, 0));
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
    }

    #[test]
    fn sync_viewport_clamps_cursor_and_anchor_and_paged_rows_evicts_bounded_cache() {
        let viewport = Viewport::new(10, 4, 6, 2).unwrap();
        let mut cursor = VisualCursor::at(viewport, Pos::new(5, 8));
        cursor.start_selection(SelectionKind::Char);
        cursor.sync_viewport(Viewport::new(5, 2, 1, 0).unwrap());
        assert_eq!(cursor.pos(), Pos::new(2, 4));
        assert_eq!(cursor.selection().unwrap().anchor, Pos::new(2, 4));

        let fetches = Cell::new(0u32);
        let total = u32::try_from(CACHED_PAGES_MAX + 4).unwrap();
        let paged = PagedRows::new(4, total, 1, |from, count| {
            assert_eq!(count, 1);
            fetches.set(fetches.get() + 1);
            Ok(vec![shows_row(4, &format!("{from:04}"))])
        })
        .unwrap();
        for row in 0..total {
            assert_eq!(
                slice_row_text(paged.row(row).unwrap().unwrap().as_ref(), 0, u16::MAX),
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
    fn boundaries_reject_overflow_and_surface_fetch_errors_without_retrying() {
        assert_eq!(Viewport::new(SIDE_MAX + 1, 4, 0, 0), None);
        assert_eq!(Viewport::new(4, SIDE_MAX + 1, 0, 0), None);
        assert_eq!(Viewport::new(4, 4, u32::MAX, 0), None);

        let overflow_response = api::ReadRowsResponse {
            size: Some(api::Size {
                columns: 4,
                rows: 4,
            }),
            scrollback: u32::MAX - 2,
            from: 0,
            lines: Vec::new(),
        };
        assert!(RowsRead::heard(overflow_response).is_err());

        let terminal = TerminalKey {
            id: NonZeroU32::new(1).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let size = Size::of(4, 2).unwrap();
        let empty_line = |size: Size| {
            let glyphs = shows_row(size.columns.get(), "")
                .into_iter()
                .map(|shows| Glyph {
                    shows,
                    style: Style::PLAIN,
                })
                .collect();
            Line::new(glyphs, Ending::Here, size.columns).unwrap()
        };
        let frame = Frame::new(
            terminal,
            size,
            Rows::Whole(vec![empty_line(size), empty_line(size)]),
            None,
            false,
        )
        .unwrap();
        assert!(
            frame
                .with_scrollback(Scrollback {
                    kept: u32::MAX,
                    back: 0,
                })
                .is_err()
        );

        assert_eq!(step_row_forward(u32::MAX - 1, 1, u32::MAX), 0);
        assert_eq!(step_row_forward(u32::MAX - 1, 2, u32::MAX), 1);
        assert_eq!(step_row_backward(0, 1, u32::MAX), u32::MAX - 1);
        assert_eq!(step_row_backward(1, 2, u32::MAX), u32::MAX - 1);

        let fetches = Cell::new(0u32);
        let failing = PagedRows::new(8, 20, 4, |_from, _count| {
            fetches.set(fetches.get() + 1);
            Err("mux disconnected".to_owned())
        })
        .unwrap();
        let viewport = Viewport::new(8, 4, 16, 0).unwrap();
        let mut cursor = VisualCursor::enter(viewport, None);
        assert!(cursor.search_forward("needle", &failing).is_err());
        assert_eq!(fetches.get(), 1, "search stops on first fetch error");
        cursor.start_selection(SelectionKind::Line);
        assert!(cursor.selected_text(&failing).is_err());

        let oversized = PagedRows::new(8, 4, 2, |_from, _count| {
            Ok(vec![
                shows_row(8, "a"),
                shows_row(8, "b"),
                shows_row(8, "c"),
            ])
        })
        .unwrap();
        assert!(oversized.row(0).is_err());

        let partial_fetches = Cell::new(0u32);
        let partial = PagedRows::new(8, 4, 4, |_from, _count| {
            partial_fetches.set(partial_fetches.get() + 1);
            Ok(Vec::new())
        })
        .unwrap();
        assert_eq!(partial.row(0).unwrap(), None);
        assert_eq!(partial.row(0).unwrap(), None);
        assert_eq!(
            partial_fetches.get(),
            2,
            "empty short reads are not poisoned into the page cache"
        );
    }
}

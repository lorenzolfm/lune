mod answering;
#[cfg(any(test, feature = "screen-fuzz"))]
pub mod fuzz;
mod input;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::num::{NonZeroU16, NonZeroUsize};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use libghostty_vt::effect::{
    ClipboardLocation, ClipboardWrite, ClipboardWriteError, ConformanceLevel,
    DeviceAttributeFeature, DeviceAttributes, DeviceType, PrimaryDeviceAttributes,
    SecondaryDeviceAttributes, TertiaryDeviceAttributes,
};
use libghostty_vt::fmt::{Extras, Format, Formatter};
use libghostty_vt::grid_ref::{GridRef, TrackedGridRef};
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point, Space};
use libghostty_vt::render::{CellIteration, CellIterator, RowIteration, RowIterator};
use libghostty_vt::screen::{CellContentTag, CellWide};
use libghostty_vt::selection::Selection;
use libghostty_vt::{Error, RenderState, Terminal};
use lune_protocol::clipboard::ClipboardText;
pub use lune_protocol::grapheme::Grapheme;
pub use lune_protocol::row_shift::RowShift;
use lune_protocol::{CLIPBOARD_BYTES_MAX, ReadRowsCount};

pub use libghostty_vt::color::Rgb as RgbColor;
pub use libghostty_vt::render::CursorVisualStyle as CursorShape;
pub use libghostty_vt::style::{Style, StyleColor, Underline};

use answering::Answering;
pub use answering::Answers;
pub use input::{Click, Wheel};

pub use crate::asked::Size;
use crate::marks::{Mark, Marks};
use crate::program_status::{EndedProgramStatuses, ProgramStatuses, Snapshot};

const NAME: &str = concat!("lune-mux ", env!("CARGO_PKG_VERSION"));

const ATTRIBUTES: DeviceAttributes = DeviceAttributes {
    primary: PrimaryDeviceAttributes::new(
        ConformanceLevel::LEVEL_2,
        &[
            DeviceAttributeFeature::COLUMNS_132,
            DeviceAttributeFeature::SELECTIVE_ERASE,
            DeviceAttributeFeature::ANSI_COLOR,
            DeviceAttributeFeature::CLIPBOARD,
        ],
    ),
    secondary: SecondaryDeviceAttributes {
        device_type: DeviceType::VT220,
        firmware_version: 0,
        rom_cartridge: 0,
    },
    tertiary: TertiaryDeviceAttributes { unit_id: 0 },
};

pub const SCROLLBACK_BYTES_MAX: usize = 50_000_000;

pub const SCROLLBACK_BYTES_NONE: usize = 0;

pub const READ_ROWS_MAX: usize = lune_protocol::MUX_READ_ROWS_MAX as usize;

const GRAPHEME_CHARS_MAX: usize = 4096;

const SHIFT_HISTORY_MAX: usize = 32;

const SHIFT_SEARCH_MAX: usize = 64;

const _: () = assert!(READ_ROWS_MAX > 0);
const _: () = assert!(GRAPHEME_CHARS_MAX >= 16);
const _: () = assert!(SHIFT_HISTORY_MAX > 0);
const _: () = assert!(SHIFT_SEARCH_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Glyph {
    Blank,
    Narrow(Grapheme),
    Wide(Grapheme),
}

impl Glyph {
    #[must_use]
    pub fn columns(&self) -> usize {
        match self {
            Glyph::Blank | Glyph::Narrow(_) => 1,
            Glyph::Wide(_) => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub glyph: Glyph,
    pub style: Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Here,
    Wraps,
    WrapsWide,
}

#[derive(Clone, Debug, Eq)]
pub struct Line {
    cells: Arc<[Cell]>,
    ending: Ending,
}

impl PartialEq for Line {
    fn eq(&self, other: &Self) -> bool {
        self.ending == other.ending
            && (Arc::ptr_eq(&self.cells, &other.cells) || self.cells == other.cells)
    }
}

impl Line {
    #[must_use]
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    #[must_use]
    pub fn ending(&self) -> Ending {
        self.ending
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: u16,
    pub column: u16,
    pub shape: CursorShape,
    pub blinking: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    size: Size,
    lines: Vec<Line>,
    cursor: Option<Cursor>,
}

impl View {
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    #[must_use]
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    #[must_use]
    pub fn cursor(&self) -> Option<Cursor> {
        self.cursor
    }

    #[must_use]
    pub fn since(&self, before: &View) -> Since {
        self.since_with(before, true)
    }

    #[must_use]
    pub fn since_changed(&self, before: &View) -> Since {
        self.since_with(before, false)
    }

    fn since_with(&self, before: &View, allow_scroll: bool) -> Since {
        if before.size != self.size {
            return Since::Whole;
        }
        assert_eq!(self.lines.len(), before.lines.len());
        assert_eq!(self.lines.len(), usize::from(self.size.get().1));
        let changed: Vec<u16> = self
            .lines
            .iter()
            .zip(&before.lines)
            .enumerate()
            .filter(|(_, (line, before))| line != before)
            .map(|(index, _)| row_index(index))
            .collect();
        if !allow_scroll || changed.len() <= 1 || self.lines.len() <= 1 {
            return Since::Changed(changed);
        }
        let before_hashes: Vec<u64> = before.lines.iter().map(line_hash).collect();
        let after_hashes: Vec<u64> = self.lines.iter().map(line_hash).collect();
        if let Some((by, rows)) = detect_scroll_shift(
            &before_hashes,
            &after_hashes,
            changed.len(),
            |new_y, old_y| self.lines[new_y] == before.lines[old_y],
        ) {
            return Since::Scrolled { by, rows };
        }
        Since::Changed(changed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Draw(u64);

impl Draw {
    fn next(self) -> Draw {
        Draw(
            self.0
                .checked_add(1)
                .expect("a screen draws fewer than u64::MAX times"),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Since {
    Whole,
    Changed(Vec<u16>),
    Scrolled { by: RowShift, rows: Vec<u16> },
}

struct DrawDelta {
    draw: Draw,
    shift: Option<RowShift>,
    rows: Vec<u16>,
}

static SCREEN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenId(u64);

impl ScreenId {
    fn next() -> ScreenId {
        let id = SCREEN_ID.fetch_add(1, Ordering::Relaxed);
        assert_ne!(id, 0, "screen ids do not wrap around");
        ScreenId(id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScrollbackGeneration(u64);

impl ScrollbackGeneration {
    fn next(self) -> ScrollbackGeneration {
        ScrollbackGeneration(
            self.0
                .checked_add(1)
                .expect("a screen invalidates scrollback fewer than u64::MAX times"),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrolledAnchor {
    top: usize,
    scrollback_rows: NonZeroUsize,
}

impl ScrolledAnchor {
    #[must_use]
    pub fn top(self) -> usize {
        self.top
    }

    #[must_use]
    pub fn scrollback_rows(self) -> usize {
        self.scrollback_rows.get()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrolledView {
    view: View,
    screen_id: ScreenId,
    generation: ScrollbackGeneration,
    anchor: ScrolledAnchor,
}

impl ScrolledView {
    #[must_use]
    pub fn view(&self) -> &View {
        &self.view
    }

    #[must_use]
    pub fn into_view(self) -> View {
        self.view
    }

    #[must_use]
    pub fn anchor(&self) -> ScrolledAnchor {
        self.anchor
    }

    #[must_use]
    pub fn since(&self, before: &ScrolledView) -> Since {
        if before.view.size != self.view.size {
            return Since::Whole;
        }
        assert_eq!(self.view.lines.len(), before.view.lines.len());
        let row_count = self.view.lines.len();
        assert_eq!(row_count, usize::from(self.view.size.get().1));
        assert!(self.anchor.scrollback_rows.get() <= row_count);
        assert!(before.anchor.scrollback_rows.get() <= row_count);
        if self.screen_id != before.screen_id || self.generation != before.generation {
            return self.view.since(&before.view);
        }
        let delta = self.anchor.top.abs_diff(before.anchor.top);
        if delta == 0 || delta >= row_count {
            return self.view.since(&before.view);
        }
        let count = NonZeroU16::new(row_index(delta))
            .expect("an anchor shift between 1 and row_count - 1 is non-zero");
        let shift = if self.anchor.top > before.anchor.top {
            RowShift::Up(count)
        } else {
            RowShift::Down(count)
        };
        let mut rows = Vec::with_capacity(delta);
        for row in 0..row_count {
            let differs = shift
                .source(row, row_count)
                .is_none_or(|source| self.view.lines[row] != before.view.lines[source]);
            if differs {
                rows.push(row_index(row));
            }
        }
        assert!(rows.len() >= delta);
        assert!(rows.len() <= row_count);
        let mut changed_count = 0;
        for (after_line, before_line) in self.view.lines.iter().zip(&before.view.lines) {
            if after_line != before_line {
                changed_count += 1;
                if changed_count > rows.len() {
                    return Since::Scrolled { by: shift, rows };
                }
            }
        }
        if changed_count == 0 {
            return Since::Changed(Vec::new());
        }
        rows.clear();
        for (row, (after_line, before_line)) in
            self.view.lines.iter().zip(&before.view.lines).enumerate()
        {
            if after_line != before_line {
                rows.push(row_index(row));
            }
        }
        assert_eq!(rows.len(), changed_count);
        Since::Changed(rows)
    }

    #[must_use]
    pub fn since_changed(&self, before: &ScrolledView) -> Since {
        self.view.since_changed(&before.view)
    }
}

struct Kept {
    view: View,
    line_hashes: Vec<u64>,
    changed_draws: Vec<Draw>,
    draw_whole: Draw,
    draw: Draw,
    epoch: u64,
    deltas: VecDeque<DrawDelta>,
    delta_base: Draw,
}

impl Kept {
    fn push_delta(&mut self, delta: DrawDelta) {
        if self.deltas.len() == SHIFT_HISTORY_MAX {
            let evicted = self.deltas.pop_front().expect("full history has an entry");
            self.delta_base = evicted.draw;
        }
        self.deltas.push_back(delta);
    }
}

pub struct Drawn<'s> {
    kept: &'s Kept,
}

impl Drawn<'_> {
    #[must_use]
    pub fn view(&self) -> &View {
        &self.kept.view
    }

    #[must_use]
    pub fn draw(&self) -> Draw {
        self.kept.draw
    }

    #[must_use]
    pub fn since(&self, before: Draw) -> Since {
        self.since_with(before, true)
    }

    #[must_use]
    pub fn since_changed(&self, before: Draw) -> Since {
        self.since_with(before, false)
    }

    fn since_with(&self, before: Draw, allow_scroll: bool) -> Since {
        assert!(
            before <= self.kept.draw,
            "{before:?} is after {:?}",
            self.kept.draw
        );
        assert!(self.kept.draw_whole <= self.kept.draw);
        if before < self.kept.draw_whole {
            return Since::Whole;
        }
        let changed: Vec<u16> = self
            .kept
            .changed_draws
            .iter()
            .enumerate()
            .filter(|(_, changed)| **changed > before)
            .map(|(index, _)| row_index(index))
            .collect();
        if !allow_scroll || changed.len() <= 1 || before < self.kept.delta_base {
            return Since::Changed(changed);
        }
        if let Some((by, rows)) = self.compose_scroll(before, changed.len()) {
            return Since::Scrolled { by, rows };
        }
        Since::Changed(changed)
    }

    fn compose_scroll(&self, before: Draw, changed_count: usize) -> Option<(RowShift, Vec<u16>)> {
        let mut by = 0;
        let mut dirty = vec![false; self.kept.view.lines.len()];
        for delta in self.kept.deltas.iter().filter(|delta| delta.draw > before) {
            if let Some(shift) = delta.shift {
                by += shift.by();
                shift.rotate(&mut dirty);
            }
            for &index in &delta.rows {
                dirty[usize::from(index)] = true;
            }
        }
        let shift = RowShift::within(by, self.kept.view.size.rows()).ok()?;
        let rows: Vec<u16> = dirty
            .iter()
            .enumerate()
            .filter(|(_, is_dirty)| **is_dirty)
            .map(|(index, _)| row_index(index))
            .collect();
        (rows.len() < changed_count).then_some((shift, rows))
    }
}

fn row_index(index: usize) -> u16 {
    u16::try_from(index).expect("a terminal's rows are counted in a u16")
}

fn hash_style_color(color: StyleColor, hasher: &mut DefaultHasher) {
    match color {
        StyleColor::None => 0u8.hash(hasher),
        StyleColor::Palette(index) => {
            1u8.hash(hasher);
            index.0.hash(hasher);
        }
        StyleColor::Rgb(rgb) => {
            2u8.hash(hasher);
            rgb.r.hash(hasher);
            rgb.g.hash(hasher);
            rgb.b.hash(hasher);
        }
    }
}

fn line_hash(line: &Line) -> u64 {
    let mut hasher = DefaultHasher::new();
    match line.ending {
        Ending::Here => 0u8.hash(&mut hasher),
        Ending::Wraps => 1u8.hash(&mut hasher),
        Ending::WrapsWide => 2u8.hash(&mut hasher),
    }
    line.cells.len().hash(&mut hasher);
    for cell in line.cells() {
        match &cell.glyph {
            Glyph::Blank => 0u8.hash(&mut hasher),
            Glyph::Narrow(grapheme) => {
                1u8.hash(&mut hasher);
                grapheme.as_str().hash(&mut hasher);
            }
            Glyph::Wide(grapheme) => {
                2u8.hash(&mut hasher);
                grapheme.as_str().hash(&mut hasher);
            }
        }
        if cell.style == Style::default() {
            0u8.hash(&mut hasher);
        } else {
            1u8.hash(&mut hasher);
            hash_style_color(cell.style.fg_color, &mut hasher);
            hash_style_color(cell.style.bg_color, &mut hasher);
            hash_style_color(cell.style.underline_color, &mut hasher);
            cell.style.bold.hash(&mut hasher);
            cell.style.italic.hash(&mut hasher);
            cell.style.faint.hash(&mut hasher);
            cell.style.blink.hash(&mut hasher);
            cell.style.inverse.hash(&mut hasher);
            cell.style.invisible.hash(&mut hasher);
            cell.style.strikethrough.hash(&mut hasher);
            cell.style.overline.hash(&mut hasher);
            let underline: u8 = match cell.style.underline {
                Underline::Single => 1,
                Underline::Double => 2,
                Underline::Curly => 3,
                Underline::Dotted => 4,
                Underline::Dashed => 5,
                _ => 0,
            };
            underline.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn shift_mismatch_estimate(
    before_hashes: &[u64],
    after_hashes: &[u64],
    shift: RowShift,
    limit: usize,
) -> usize {
    let row_count = before_hashes.len();
    let mut count = shift.count();
    for (row, after) in after_hashes.iter().enumerate() {
        let Some(source) = shift.source(row, row_count) else {
            continue;
        };
        if before_hashes[source] != *after {
            count += 1;
            if count >= limit {
                return limit;
            }
        }
    }
    count
}

fn detect_scroll_shift(
    before_hashes: &[u64],
    after_hashes: &[u64],
    changed_count: usize,
    lines_equal: impl Fn(usize, usize) -> bool,
) -> Option<(RowShift, Vec<u16>)> {
    let row_count = before_hashes.len();
    assert_eq!(after_hashes.len(), row_count);
    assert!(changed_count <= row_count);
    let mut best_shift: Option<RowShift> = None;
    let mut best_estimate = changed_count;
    for count in (1..changed_count).take(SHIFT_SEARCH_MAX) {
        if count >= best_estimate {
            break;
        }
        let count = NonZeroU16::new(row_index(count)).expect("the search starts at 1 row");
        for shift in [RowShift::Up(count), RowShift::Down(count)] {
            let estimate =
                shift_mismatch_estimate(before_hashes, after_hashes, shift, best_estimate);
            if estimate < best_estimate {
                best_estimate = estimate;
                best_shift = Some(shift);
            }
        }
    }
    let shift = best_shift?;
    let rows: Vec<u16> = (0..row_count)
        .filter(|&row| {
            shift
                .source(row, row_count)
                .is_none_or(|source| !lines_equal(row, source))
        })
        .map(row_index)
        .collect();
    (rows.len() < changed_count).then_some((shift, rows))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardOp {
    Copy(ClipboardText),
    Clear,
}

pub struct Written {
    pub answers: Answers,
    pub marks: Vec<Mark>,
    pub resume_reports: VecDeque<Vec<u8>>,
    pub copied: Option<ClipboardOp>,
    pub pushed: Pushed,
    pub resized: bool,
    pub evicted: bool,
}

impl Written {
    #[must_use]
    pub fn scrollback_invalidated(&self) -> bool {
        self.resized || self.evicted || matches!(self.pushed, Pushed::Lost)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    Rows(usize),
    Lost,
}

impl Pushed {
    #[must_use]
    pub fn then(self, next: Pushed) -> Pushed {
        match (self, next) {
            (Pushed::Rows(rows), Pushed::Rows(more)) => Pushed::Rows(rows + more),
            (Pushed::Lost, _) | (_, Pushed::Lost) => Pushed::Lost,
        }
    }

    #[must_use]
    pub fn moved(self, back: usize, scrollback: usize) -> usize {
        if back == 0 {
            return 0;
        }
        let moved = match self {
            Pushed::Rows(rows) => back + rows,
            Pushed::Lost => scrollback,
        };
        moved.min(scrollback)
    }
}

pub struct Screen {
    id: ScreenId,
    answering: Answering,
    size: Size,
    marks: Marks,
    statuses: Rc<RefCell<ProgramStatuses>>,
    copied: Rc<RefCell<Option<ClipboardOp>>>,
    render: RenderState<'static>,
    kept: Option<Kept>,
    draw_last: Draw,
    scrollback_generation: ScrollbackGeneration,
    epoch: u64,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    scratch_text: String,
    scratch_cells: Vec<Cell>,
    input: input::Encoders,
}

impl Screen {
    pub fn new(size: Size, scrollback_bytes: usize) -> Result<Screen, Error> {
        let mut answering = Answering::new(size, scrollback_bytes)?;
        let statuses = Rc::new(RefCell::new(ProgramStatuses::default()));
        let heard = Rc::clone(&statuses);
        let copied = Rc::new(RefCell::new(None));
        let kept_copy = Rc::clone(&copied);
        let (made, answers) = answering.drive(|terminal| {
            terminal
                .set_clipboard_write_max_bytes(Some(CLIPBOARD_BYTES_MAX))?
                .on_xtversion(|_| Some(NAME))?
                .on_device_attributes(|_| Some(ATTRIBUTES))?
                .on_clipboard_write(move |_, request| match clipboard_text(&request) {
                    Ok(ClipboardOp::Copy(text)) => {
                        *kept_copy.borrow_mut() = Some(ClipboardOp::Copy(text));
                        request.reply(Ok(()), false);
                    }
                    Ok(ClipboardOp::Clear) => {
                        *kept_copy.borrow_mut() = Some(ClipboardOp::Clear);
                        request.reply(Err(ClipboardWriteError::Unsupported), false);
                    }
                    Err(error) => request.reply(Err(error), false),
                })?
                .on_program_status(move |_, report| {
                    heard.borrow_mut().apply(report, SystemTime::now());
                })?
                .set_mode(Mode::GRAPHEME_CLUSTER, true)
                .map(|_| ())
        });
        made?;
        assert!(answers.is_empty(), "a new screen answered {answers:?}");
        Ok(Screen {
            id: ScreenId::next(),
            answering,
            size,
            marks: Marks::default(),
            statuses,
            copied,
            render: RenderState::new()?,
            kept: None,
            draw_last: Draw(0),
            scrollback_generation: ScrollbackGeneration(0),
            epoch: 1,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            scratch_text: String::new(),
            scratch_cells: Vec::new(),
            input: input::Encoders::new()?,
        })
    }

    fn invalidate_scrollback(&mut self) {
        self.scrollback_generation = self.scrollback_generation.next();
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<Written, Error> {
        assert!(self.copied.borrow().is_none(), "a copy outside a write");
        let (columns, rows) = self.size.get();
        let scanner = &mut self.marks;
        let statuses = &self.statuses;
        let mut resized_back = false;
        let (wrote, answers) = self.answering.drive(|terminal| {
            let end = ScrollbackEnd::of(terminal);
            let mut marks = Vec::new();
            let mut resume_reports = VecDeque::new();
            scanner.write(
                terminal,
                bytes,
                &mut marks,
                &mut resume_reports,
                |mark| match mark {
                    Mark::Prompt => statuses.borrow_mut().prompt_started(),
                    Mark::Command(_) => statuses.borrow_mut().command_started(),
                    Mark::Done(_) => {}
                },
            )?;
            if (terminal.cols()?, terminal.rows()?) != (columns, rows) {
                resized_back = true;
                terminal.resize(columns, rows, 0, 0)?;
            }
            assert_eq!((terminal.cols()?, terminal.rows()?), (columns, rows));
            let (pushed, evicted) = end
                .and_then(|end| end.pushed(terminal))
                .unwrap_or((Pushed::Lost, false));
            Ok((marks, resume_reports, pushed, evicted))
        });
        let copied = self.copied.borrow_mut().take();
        if resized_back {
            self.kept = None;
        }
        let (marks, resume_reports, pushed, evicted) = match wrote {
            Ok(wrote) => wrote,
            Err(error) => {
                self.invalidate_scrollback();
                return Err(error);
            }
        };
        if !bytes.is_empty() {
            self.epoch = self.epoch.wrapping_add(1);
        }
        let written = Written {
            answers,
            marks,
            resume_reports,
            copied,
            pushed,
            resized: resized_back,
            evicted,
        };
        if written.scrollback_invalidated() {
            self.invalidate_scrollback();
        }
        Ok(written)
    }

    #[must_use]
    pub fn program_statuses(&self) -> Snapshot {
        self.statuses.borrow().snapshot()
    }

    #[must_use]
    pub fn program_statuses_version(&self) -> u64 {
        self.statuses.borrow().version()
    }

    pub fn program_exited(&mut self) -> EndedProgramStatuses {
        self.statuses.borrow_mut().exited()
    }

    pub fn resize(&mut self, size: Size) -> Result<Answers, Error> {
        let (columns, rows) = size.get();
        self.kept = None;
        self.invalidate_scrollback();
        let (resized, answers) = self
            .answering
            .drive(|terminal| terminal.resize(columns, rows, 0, 0));
        resized?;
        self.size = size;
        self.epoch = self.epoch.wrapping_add(1);
        Ok(answers)
    }

    pub fn colour(
        &mut self,
        foreground: Option<RgbColor>,
        background: Option<RgbColor>,
    ) -> Result<(), Error> {
        let (set, answers) = self.answering.drive(|terminal| {
            terminal
                .set_default_fg_color(foreground)?
                .set_default_bg_color(background)
                .map(|_| ())
        });
        assert!(answers.is_empty(), "setting colours answered {answers:?}");
        set
    }

    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    #[must_use]
    pub fn clusters(&self) -> bool {
        self.mode(Mode::GRAPHEME_CLUSTER)
    }

    #[must_use]
    pub fn tracks_mouse(&self) -> bool {
        let terminal = self.answering.terminal();
        terminal
            .is_mouse_tracking()
            .expect("a terminal says whether it tracks the mouse")
    }

    #[must_use]
    pub fn syncs(&self) -> bool {
        self.mode(Mode::SYNC_OUTPUT)
    }

    pub fn unsync(&mut self) -> Result<(), Error> {
        let (set, answers) = self
            .answering
            .drive(|terminal| terminal.set_mode(Mode::SYNC_OUTPUT, false).map(|_| ()));
        assert!(
            answers.is_empty(),
            "turning off mode 2026 answered {answers:?}"
        );
        set
    }

    fn mode(&self, mode: Mode) -> bool {
        self.answering
            .terminal()
            .mode(mode)
            .expect("a terminal says its modes")
    }

    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[must_use]
    pub fn scrollback(&self) -> usize {
        let terminal = self.answering.terminal();
        terminal
            .scrollback_rows()
            .expect("a terminal says its scrollback")
    }

    #[must_use]
    pub fn title(&self) -> Option<String> {
        let title = self.answering.terminal().title().ok()?;
        str::from_utf8(title).ok().map(str::to_owned)
    }

    #[must_use]
    pub fn pwd(&self) -> Option<String> {
        let pwd = self.answering.terminal().pwd().ok()?;
        str::from_utf8(pwd).ok().map(str::to_owned)
    }

    pub fn drawn(&mut self) -> Result<Drawn<'_>, Error> {
        let terminal = self.answering.terminal();
        let (columns, rows) = self.size.get();
        let (column_count, row_count) = (usize::from(columns), usize::from(rows));
        let snapshot = self.render.update(terminal)?;
        assert_eq!((snapshot.cols()?, snapshot.rows()?), (columns, rows));
        let cursor = cursor(&snapshot, self.size)?;
        let mut iteration = self.rows.update(&snapshot)?;
        let draw = self.draw_last.next();
        self.draw_last = draw;
        let kept = if let Some(mut kept) = self.kept.take() {
            assert_eq!(kept.view.size, self.size);
            assert_eq!(kept.view.lines.len(), row_count);
            assert_eq!(kept.line_hashes.len(), row_count);
            let mut changed = kept.view.cursor != cursor;
            kept.view.cursor = cursor;
            let mut updates: Vec<(usize, Line)> = Vec::new();
            let mut y_min = 0;
            while let Some((y, row)) = iteration.next_dirty().map(|(y, row)| (usize::from(y), row))
            {
                assert!(y >= y_min, "rows ascend, but {y} came after {}", y_min - 1);
                assert!(y < row_count, "row {y} of the screen's {row_count}");
                y_min = y + 1;
                let wraps = row.raw_row()?.is_wrapped()?;
                let ending = line(
                    &mut self.cells.update(row)?,
                    column_count,
                    wraps,
                    &mut self.scratch_text,
                    &mut self.scratch_cells,
                )?;
                let existing = &kept.view.lines[y];
                if existing.ending != ending || existing.cells() != self.scratch_cells.as_slice() {
                    let cells = Arc::from_iter(self.scratch_cells.drain(..));
                    updates.push((y, Line { cells, ending }));
                    changed = true;
                }
            }
            if !updates.is_empty() {
                let mut after_hashes = kept.line_hashes.clone();
                let mut update_index = vec![None; row_count];
                for (slot, (y, updated_line)) in updates.iter().enumerate() {
                    after_hashes[*y] = line_hash(updated_line);
                    update_index[*y] = Some(slot);
                }
                let scrolled = detect_scroll_shift(
                    &kept.line_hashes,
                    &after_hashes,
                    updates.len(),
                    |new_y, old_y| {
                        let new_line = update_index[new_y]
                            .map_or(&kept.view.lines[new_y], |slot| &updates[slot].1);
                        new_line == &kept.view.lines[old_y]
                    },
                );
                let mut changed_rows = Vec::with_capacity(updates.len());
                for (y, updated_line) in updates {
                    kept.view.lines[y] = updated_line;
                    kept.changed_draws[y] = draw;
                    changed_rows.push(row_index(y));
                }
                kept.line_hashes = after_hashes;
                let (shift, rows) = match scrolled {
                    Some((shift, rows)) => (Some(shift), rows),
                    None => (None, changed_rows),
                };
                kept.push_delta(DrawDelta { draw, shift, rows });
            }
            if changed {
                kept.draw = draw;
            }
            kept.epoch = self.epoch;
            kept
        } else {
            let initial_lines = lines(
                &mut iteration,
                &mut self.cells,
                &mut self.scratch_text,
                &mut self.scratch_cells,
                column_count,
                row_count,
            )?;
            let line_hashes = initial_lines.iter().map(line_hash).collect();
            Kept {
                view: View {
                    size: self.size,
                    lines: initial_lines,
                    cursor,
                },
                line_hashes,
                changed_draws: vec![draw; row_count],
                draw_whole: draw,
                draw,
                epoch: self.epoch,
                deltas: VecDeque::new(),
                delta_base: draw,
            }
        };
        self.scratch_text.clear();
        self.scratch_cells.clear();
        snapshot.clean()?;
        assert_eq!(kept.changed_draws.len(), kept.view.lines.len());
        assert!(kept.draw_whole <= kept.draw);
        assert!(kept.draw <= self.draw_last);
        Ok(Drawn {
            kept: self.kept.insert(kept),
        })
    }

    pub fn scrolled(&mut self, back: usize) -> Result<View, Error> {
        self.scrolled_from(back, None).map(ScrolledView::into_view)
    }

    pub fn scrolled_from(
        &mut self,
        back: usize,
        cached: Option<&ScrolledView>,
    ) -> Result<ScrolledView, Error> {
        assert!(back > 0, "a view back is above the bottom");
        let scrollback = self.scrollback();
        assert!(back <= scrollback, "{back} rows back");
        let (columns, rows) = self.size.get();
        let row_count = usize::from(rows);
        let top = scrollback - back;
        let scrollback_count = back.min(row_count);
        let scrollback_rows =
            NonZeroUsize::new(scrollback_count).expect("a scrolled view shows scrollback");
        let reusable = cached.filter(|cache| {
            cache.screen_id == self.id
                && cache.generation == self.scrollback_generation
                && cache.view.size() == self.size
        });
        if let Some(cache) = reusable {
            assert!(
                cache.anchor.scrollback_rows.get() <= cache.view.lines().len(),
                "cached scrollback rows exceed view height"
            );
            assert!(
                cache
                    .anchor
                    .top
                    .checked_add(cache.anchor.scrollback_rows.get())
                    .is_some_and(|end| end <= scrollback),
                "cached scrollback anchor exceeds scrollback"
            );
        }
        let mut lines = Vec::with_capacity(row_count);
        let terminal = self.answering.terminal();
        for view_y in 0..scrollback_count {
            let screen_y = top + view_y;
            let reused = reusable.and_then(|cache| {
                let offset = screen_y.checked_sub(cache.anchor.top)?;
                (offset < cache.anchor.scrollback_rows.get()).then(|| &cache.view.lines()[offset])
            });
            if let Some(line) = reused {
                lines.push(line.clone());
            } else {
                let y = u32::try_from(screen_y).map_err(|_| Error::InvalidValue)?;
                lines.push(read_styled_row(
                    terminal,
                    columns,
                    RowPoint::Screen(y),
                    &mut self.scratch_text,
                    &mut self.scratch_cells,
                )?);
            }
        }
        self.scratch_text.clear();
        self.scratch_cells.clear();
        let cursor = if back < row_count {
            let drawn = self.drawn()?;
            let active_count = row_count - back;
            lines.extend(drawn.view().lines()[..active_count].iter().cloned());
            drawn.view().cursor().and_then(|cursor| {
                let shifted_row = usize::from(cursor.row).checked_add(back)?;
                (shifted_row < row_count).then(|| Cursor {
                    row: row_index(shifted_row),
                    ..cursor
                })
            })
        } else {
            None
        };
        assert_eq!(lines.len(), row_count);
        Ok(ScrolledView {
            view: View {
                size: self.size,
                lines,
                cursor,
            },
            screen_id: self.id,
            generation: self.scrollback_generation,
            anchor: ScrolledAnchor {
                top,
                scrollback_rows,
            },
        })
    }

    #[cfg(any(test, feature = "screen-fuzz"))]
    fn whole(&mut self) -> Result<View, Error> {
        self.kept = None;
        let terminal = self.answering.terminal();
        let (columns, rows) = self.size.get();
        let (column_count, row_count) = (usize::from(columns), usize::from(rows));
        let snapshot = self.render.update(terminal)?;
        let cursor = cursor(&snapshot, self.size)?;
        let lines = lines(
            &mut self.rows.update(&snapshot)?,
            &mut self.cells,
            &mut self.scratch_text,
            &mut self.scratch_cells,
            column_count,
            row_count,
        )?;
        self.scratch_text.clear();
        self.scratch_cells.clear();
        snapshot.clean()?;
        Ok(View {
            size: self.size,
            lines,
            cursor,
        })
    }

    pub fn dumped_screen(&self) -> Result<String, Error> {
        let terminal = self.answering.terminal();
        let mut formatter = shown_only(terminal)?;
        formatter
            .set_format(Format::Vt)?
            .set_trim(true)?
            .set_extras(Extras::NONE)?;
        let bytes = formatter.format_alloc(None)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn dumped_text(&self) -> Result<String, Error> {
        let mut formatter = Formatter::new(self.answering.terminal())?;
        formatter
            .set_format(Format::Plain)?
            .set_unwrap(true)?
            .set_trim(true)?;
        let bytes = formatter.format_alloc(None)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn read_rows(&self, from: usize, count: ReadRowsCount) -> Result<Vec<Line>, Error> {
        let count = count.as_usize();
        assert!(count <= READ_ROWS_MAX);
        let scrollback = self.scrollback();
        let (columns, rows) = self.size.get();
        let total = scrollback.saturating_add(usize::from(rows));
        if from >= total {
            return Ok(Vec::new());
        }
        let end = from.saturating_add(count).min(total);
        let expected = end - from;
        assert!(expected <= READ_ROWS_MAX);
        let kept_lines = self
            .kept
            .as_ref()
            .filter(|kept| kept.epoch == self.epoch && kept.view.size == self.size)
            .map(|kept| kept.view.lines.as_slice());
        let default_style = Style::default();
        let terminal = self.answering.terminal();
        let mut lines = Vec::with_capacity(expected);
        let mut scratch_text = String::new();
        let mut scratch_cells = Vec::new();
        for row_index in from..end {
            if let Some(active_index) = row_index.checked_sub(scrollback) {
                if let Some(active_lines) = kept_lines {
                    lines.push(plain_line(&active_lines[active_index], default_style));
                    continue;
                }
                let y = u32::try_from(active_index).map_err(|_| Error::InvalidValue)?;
                lines.push(read_row(
                    terminal,
                    columns,
                    RowPoint::Active(y),
                    &mut scratch_text,
                    &mut scratch_cells,
                )?);
            } else {
                let y = u32::try_from(row_index).map_err(|_| Error::InvalidValue)?;
                lines.push(read_row(
                    terminal,
                    columns,
                    RowPoint::Screen(y),
                    &mut scratch_text,
                    &mut scratch_cells,
                )?);
            }
        }
        assert_eq!(lines.len(), expected);
        Ok(lines)
    }

    pub fn looked(&self) -> Result<Looked, Error> {
        let terminal = self.answering.terminal();
        let mut formatter = shown_only(terminal)?;
        formatter
            .set_format(Format::Plain)?
            .set_unwrap(true)?
            .set_trim(true)?;
        let bytes = formatter.format_alloc(None)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let rows = usize::from(terminal.rows()?);
        assert!(
            text.lines().count() <= rows,
            "{} lines of {rows} rows",
            text.lines().count()
        );
        Ok(Looked::of(text))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looked {
    pub text: String,
    pub shown: u64,
}

impl Looked {
    fn of(text: String) -> Looked {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        Looked {
            shown: hasher.finish(),
            text,
        }
    }
}

const CLIPBOARD_CONTENTS_MAX: usize = 64;

const _: () = assert!(CLIPBOARD_CONTENTS_MAX > 0);

fn clipboard_text(request: &ClipboardWrite<'_>) -> Result<ClipboardOp, ClipboardWriteError> {
    if request.location() != ClipboardLocation::Standard {
        return Err(ClipboardWriteError::Unsupported);
    }
    let contents = request.contents();
    if contents.len() == 0 {
        return Ok(ClipboardOp::Clear);
    }
    if contents.len() > CLIPBOARD_CONTENTS_MAX {
        return Err(ClipboardWriteError::InvalidData);
    }
    let mut plain = None;
    for content in contents {
        if content.mime.eq_ignore_ascii_case(b"text/plain") {
            plain = Some(content.data);
            break;
        }
        if plain.is_none() && clipboard_text_plain_with_parameters(content.mime) {
            plain = Some(content.data);
        }
    }
    let data = plain.ok_or(ClipboardWriteError::Unsupported)?;
    if data.is_empty() {
        return Ok(ClipboardOp::Clear);
    }
    if data.len() > CLIPBOARD_BYTES_MAX {
        return Err(ClipboardWriteError::InvalidData);
    }
    let text = str::from_utf8(data).map_err(|_| ClipboardWriteError::InvalidData)?;
    let text = ClipboardText::new(text.to_owned()).map_err(|_| ClipboardWriteError::InvalidData)?;
    Ok(ClipboardOp::Copy(text))
}

fn clipboard_text_plain_with_parameters(mime: &[u8]) -> bool {
    const PREFIX: &[u8] = b"text/plain;";
    const { assert!(PREFIX.is_ascii()) };
    mime.get(..PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
}

fn shown_only<'t, 'alloc, 'cb>(
    terminal: &'t Terminal<'alloc, 'cb>,
) -> Result<Formatter<'t, 'alloc, 'cb>, Error> {
    let corner = |x, y| terminal.grid_ref(Point::Active(Coordinate { x, y }));
    let last = (terminal.cols()? - 1, u32::from(terminal.rows()?) - 1);
    let shown = Selection::new(corner(0, 0)?, corner(last.0, last.1)?, false);
    let mut formatter = Formatter::new(terminal)?;
    #[expect(
        unsafe_code,
        reason = "a formatter takes a range only as a selection, unchecked. Both corners are of \
                  `terminal`'s active screen, taken from it just now, and the formatter borrows \
                  it as they do. It copies the selection, so `shown` may end before it does"
    )]
    unsafe { formatter.set_selection(Some(&shown)) }?;
    Ok(formatter)
}

struct ScrollbackEnd {
    screen: libghostty_vt::screen::Screen,
    rows_before: usize,
    last: Option<TrackedGridRef>,
}

impl ScrollbackEnd {
    fn of(terminal: &Terminal<'_, '_>) -> Result<ScrollbackEnd, Error> {
        let rows_before = terminal.scrollback_rows()?;
        let last = match rows_before.checked_sub(1) {
            Some(index) => {
                let y = u32::try_from(index).expect("a scrollback row fits a screen coordinate");
                Some(terminal.track_grid_ref(Point::Screen(Coordinate { x: 0, y }))?)
            }
            None => None,
        };
        Ok(ScrollbackEnd {
            screen: terminal.active_screen()?,
            rows_before,
            last,
        })
    }

    fn pushed(&self, terminal: &Terminal<'_, '_>) -> Result<(Pushed, bool), Error> {
        if terminal.active_screen()? != self.screen {
            return Ok((Pushed::Lost, false));
        }
        let rows = terminal.scrollback_rows()?;
        let Some(last) = &self.last else {
            return Ok((Pushed::Rows(rows), false));
        };
        let Some(at) = last.point(Space::Screen)? else {
            return Ok((Pushed::Lost, false));
        };
        let kept = usize::try_from(at.y).expect("a screen coordinate fits a usize") + 1;
        let evicted = kept != self.rows_before;
        Ok(match rows.checked_sub(kept) {
            Some(pushed) => (Pushed::Rows(pushed), evicted),
            None => (Pushed::Lost, false),
        })
    }
}

fn cursor(
    snapshot: &libghostty_vt::render::Snapshot<'static, '_>,
    size: Size,
) -> Result<Option<Cursor>, Error> {
    let (columns, rows) = size.get();
    let cursor = match snapshot.cursor_viewport()? {
        Some(at) if snapshot.cursor_visible()? => Some(Cursor {
            row: at.y,
            column: at.x,
            shape: snapshot.cursor_visual_style()?,
            blinking: snapshot.cursor_blinking()?,
        }),
        _ => None,
    };
    if let Some(cursor) = cursor {
        assert!(cursor.row < rows, "{cursor:?} below {rows} rows");
        assert!(
            cursor.column < columns,
            "{cursor:?} right of {columns} columns"
        );
    }
    Ok(cursor)
}

fn lines(
    rows: &mut RowIteration<'static, '_>,
    cells: &mut CellIterator<'static>,
    scratch_text: &mut String,
    scratch_cells: &mut Vec<Cell>,
    column_count: usize,
    row_count: usize,
) -> Result<Vec<Line>, Error> {
    let mut lines = Vec::with_capacity(row_count);
    while let Some(row) = rows.next() {
        assert!(
            lines.len() < row_count,
            "more lines than the screen's {row_count}"
        );
        let wraps = row.raw_row()?.is_wrapped()?;
        let ending = line(
            &mut cells.update(row)?,
            column_count,
            wraps,
            scratch_text,
            scratch_cells,
        )?;
        lines.push(Line {
            cells: Arc::from_iter(scratch_cells.drain(..)),
            ending,
        });
    }
    assert_eq!(lines.len(), row_count);
    Ok(lines)
}

enum CellGlyph {
    None,
    Padding,
    One(Glyph),
    TwoBlanks,
}

fn plain_line(line: &Line, default_style: Style) -> Line {
    if line.cells.iter().all(|cell| cell.style == default_style) {
        line.clone()
    } else {
        Line {
            cells: Arc::from_iter(line.cells.iter().map(|cell| Cell {
                glyph: cell.glyph.clone(),
                style: default_style,
            })),
            ending: line.ending,
        }
    }
}

fn cell_bg_style(
    raw: libghostty_vt::screen::Cell,
    content_tag: CellContentTag,
    mut style: Style,
) -> Result<Style, Error> {
    match content_tag {
        CellContentTag::BgColorPalette => {
            style.bg_color = StyleColor::Palette(raw.bg_color_palette()?);
        }
        CellContentTag::BgColorRgb => style.bg_color = StyleColor::Rgb(raw.bg_color_rgb()?),
        CellContentTag::Codepoint | CellContentTag::CodepointGrapheme => {}
    }
    Ok(style)
}

fn cell_style(cell: &CellIteration<'static, '_>) -> Result<Style, Error> {
    let raw = cell.raw_cell()?;
    cell_bg_style(raw, raw.content_tag()?, cell.style()?)
}

fn grid_ref_style(
    grid_ref: &GridRef<'_>,
    raw: libghostty_vt::screen::Cell,
    content_tag: CellContentTag,
    has_styling: bool,
    default_style: Style,
) -> Result<Style, Error> {
    let base = if has_styling {
        grid_ref.style()?
    } else {
        default_style
    };
    cell_bg_style(raw, content_tag, base)
}

fn classify_cell(
    wide: CellWide,
    text: &str,
    column: usize,
    column_count: usize,
    spacer_owed: bool,
) -> CellGlyph {
    assert!(column < column_count, "column {column} past {column_count}");
    assert_eq!(
        spacer_owed,
        wide == CellWide::SpacerTail,
        "{wide:?} in column {column}"
    );
    match wide {
        CellWide::Narrow => match Grapheme::sanitized_str(text) {
            None => CellGlyph::One(Glyph::Blank),
            Some(grapheme) => CellGlyph::One(Glyph::Narrow(grapheme)),
        },
        CellWide::Wide => {
            assert_ne!(text, "", "a wide cell that shows nothing");
            match Grapheme::sanitized_str(text) {
                None => CellGlyph::TwoBlanks,
                Some(grapheme) => CellGlyph::One(Glyph::Wide(grapheme)),
            }
        }
        CellWide::SpacerTail => {
            assert_eq!(text, "", "a spacer that shows {text:?}");
            CellGlyph::None
        }
        CellWide::SpacerHead => {
            assert_eq!(column + 1, column_count, "padding in column {column}");
            assert_eq!(text, "", "padding that shows {text:?}");
            CellGlyph::Padding
        }
    }
}

fn finish_ending(
    kept: &[Cell],
    column: usize,
    column_count: usize,
    wraps: bool,
    padded: bool,
) -> Ending {
    assert_eq!(column, column_count);
    assert!(
        wraps || !padded,
        "a wide glyph wraps early only out of a row that wraps"
    );
    let ending = match (padded, wraps) {
        (true, _) => Ending::WrapsWide,
        (false, true) => Ending::Wraps,
        (false, false) => Ending::Here,
    };
    assert_eq!(
        kept.iter().map(|cell| cell.glyph.columns()).sum::<usize>()
            + usize::from(ending == Ending::WrapsWide),
        column_count,
    );
    ending
}

fn finish_line(
    kept: &mut Vec<Cell>,
    column: usize,
    column_count: usize,
    wraps: bool,
    padded: bool,
) -> Line {
    let ending = finish_ending(kept, column, column_count, wraps, padded);
    Line {
        cells: Arc::from_iter(kept.drain(..)),
        ending,
    }
}

#[derive(Clone, Copy)]
enum RowPoint {
    Screen(u32),
    Active(u32),
}

impl RowPoint {
    fn at(self, x: u16) -> Point {
        match self {
            Self::Screen(y) => Point::Screen(Coordinate { x, y }),
            Self::Active(y) => Point::Active(Coordinate { x, y }),
        }
    }
}

#[derive(Clone, Copy)]
enum RowStyle {
    Plain,
    Styled,
}

fn read_row(
    terminal: &Terminal<'_, '_>,
    columns: u16,
    row: RowPoint,
    text: &mut String,
    kept: &mut Vec<Cell>,
) -> Result<Line, Error> {
    read_row_with_style(terminal, columns, row, RowStyle::Plain, text, kept)
}

fn read_styled_row(
    terminal: &Terminal<'_, '_>,
    columns: u16,
    row: RowPoint,
    text: &mut String,
    kept: &mut Vec<Cell>,
) -> Result<Line, Error> {
    read_row_with_style(terminal, columns, row, RowStyle::Styled, text, kept)
}

fn read_row_with_style(
    terminal: &Terminal<'_, '_>,
    columns: u16,
    row: RowPoint,
    row_style: RowStyle,
    text: &mut String,
    kept: &mut Vec<Cell>,
) -> Result<Line, Error> {
    assert!(columns > 0);
    assert!(columns <= crate::asked::SIDE_MAX);
    let column_count = usize::from(columns);
    kept.clear();
    kept.reserve(column_count);
    let default_style = Style::default();
    let mut visited = 0usize;
    let mut spacer_owed = false;
    let mut padded = false;
    let mut wraps = false;
    let mut row_has_grapheme = false;
    let mut row_styled = false;
    let mut empty_raw = None;
    let mut stack_buffer = ['\0'; 16];
    let mut char_buffer = [0u8; 4];
    for x in 0..columns {
        let grid_ref = terminal.grid_ref(row.at(x))?;
        if x == 0 {
            let raw_row = grid_ref.row()?;
            wraps = raw_row.is_wrapped()?;
            row_has_grapheme = raw_row.has_grapheme_cluster()?;
            row_styled = match row_style {
                RowStyle::Plain => false,
                RowStyle::Styled => raw_row.is_styled()?,
            };
        }
        let raw = grid_ref.cell()?;
        if !spacer_owed && empty_raw == Some(raw) {
            kept.push(Cell {
                glyph: Glyph::Blank,
                style: default_style,
            });
            visited += 1;
            continue;
        }
        let wide = raw.wide()?;
        match wide {
            CellWide::SpacerTail => {
                assert!(spacer_owed, "{wide:?} in column {visited}");
                spacer_owed = false;
                visited += 1;
                continue;
            }
            CellWide::SpacerHead => {
                assert!(!spacer_owed, "{wide:?} in column {visited}");
                assert_eq!(visited + 1, column_count, "padding in column {visited}");
                padded = true;
                visited += 1;
                continue;
            }
            CellWide::Narrow | CellWide::Wide => {}
        }
        let codepoint = raw.codepoint()?;
        let content_tag = if codepoint == 0 {
            match row_style {
                RowStyle::Plain => CellContentTag::Codepoint,
                RowStyle::Styled => raw.content_tag()?,
            }
        } else if row_has_grapheme {
            raw.content_tag()?
        } else {
            CellContentTag::Codepoint
        };
        let cell_text = if codepoint == 0
            || matches!(
                content_tag,
                CellContentTag::BgColorPalette | CellContentTag::BgColorRgb
            ) {
            ""
        } else if content_tag == CellContentTag::Codepoint {
            let ch = char::from_u32(codepoint).ok_or(Error::InvalidValue)?;
            ch.encode_utf8(&mut char_buffer)
        } else {
            text.clear();
            match grid_ref.graphemes(&mut stack_buffer) {
                Ok(0) => {}
                Ok(len) => text.extend(stack_buffer[..len].iter().copied()),
                Err(Error::OutOfSpace { required }) => {
                    if required > GRAPHEME_CHARS_MAX {
                        return Err(Error::InvalidValue);
                    }
                    let mut heap_buffer = vec!['\0'; required];
                    let len = grid_ref.graphemes(&mut heap_buffer)?;
                    text.extend(heap_buffer[..len].iter().copied());
                }
                Err(error) => return Err(error),
            }
            text.as_str()
        };
        let glyph = classify_cell(wide, cell_text, visited, column_count, spacer_owed);
        spacer_owed = wide == CellWide::Wide;
        match glyph {
            CellGlyph::None => {}
            CellGlyph::Padding => padded = true,
            CellGlyph::One(glyph) => {
                let style = match row_style {
                    RowStyle::Plain => {
                        if wide == CellWide::Narrow && codepoint == 0 {
                            empty_raw = Some(raw);
                        }
                        default_style
                    }
                    RowStyle::Styled => {
                        let has_styling = row_styled && raw.has_styling()?;
                        if wide == CellWide::Narrow
                            && codepoint == 0
                            && content_tag == CellContentTag::Codepoint
                            && !has_styling
                        {
                            empty_raw = Some(raw);
                            default_style
                        } else {
                            grid_ref_style(&grid_ref, raw, content_tag, has_styling, default_style)?
                        }
                    }
                };
                kept.push(Cell { glyph, style });
            }
            CellGlyph::TwoBlanks => {
                let style = match row_style {
                    RowStyle::Plain => default_style,
                    RowStyle::Styled => {
                        let has_styling = row_styled && raw.has_styling()?;
                        grid_ref_style(&grid_ref, raw, content_tag, has_styling, default_style)?
                    }
                };
                kept.push(Cell {
                    glyph: Glyph::Blank,
                    style,
                });
                kept.push(Cell {
                    glyph: Glyph::Blank,
                    style,
                });
            }
        }
        visited += 1;
    }
    assert!(!spacer_owed, "row ends with an unresolved wide spacer");
    Ok(finish_line(kept, visited, column_count, wraps, padded))
}

fn line(
    cells: &mut CellIteration<'static, '_>,
    column_count: usize,
    wraps: bool,
    scratch_text: &mut String,
    scratch_cells: &mut Vec<Cell>,
) -> Result<Ending, Error> {
    scratch_cells.clear();
    scratch_cells.reserve(column_count);
    let mut column = 0;
    let mut spacer_owed = false;
    let mut padded = false;
    while let Some(cell) = cells.next() {
        assert!(column < column_count, "more cells than {column_count}");
        scratch_text.clear();
        cell.graphemes_utf8(scratch_text)?;
        let wide = cell.raw_cell()?.wide()?;
        let glyph = classify_cell(wide, scratch_text, column, column_count, spacer_owed);
        spacer_owed = wide == CellWide::Wide;
        match glyph {
            CellGlyph::None => {}
            CellGlyph::Padding => padded = true,
            CellGlyph::One(glyph) => {
                let style = cell_style(cell)?;
                scratch_cells.push(Cell { glyph, style });
            }
            CellGlyph::TwoBlanks => {
                let style = cell_style(cell)?;
                scratch_cells.push(Cell {
                    glyph: Glyph::Blank,
                    style,
                });
                scratch_cells.push(Cell {
                    glyph: Glyph::Blank,
                    style,
                });
            }
        }
        column += 1;
    }
    assert!(!spacer_owed, "line ends with an unresolved wide spacer");
    Ok(finish_ending(
        scratch_cells,
        column,
        column_count,
        wraps,
        padded,
    ))
}

#[cfg(test)]
mod tests {

    use super::*;

    fn size(columns: u16, rows: u16) -> Size {
        Size::new(columns, rows).unwrap()
    }

    fn screen(columns: u16, rows: u16) -> Screen {
        Screen::new(size(columns, rows), 0).unwrap()
    }

    fn scrolling(columns: u16, rows: u16) -> Screen {
        Screen::new(size(columns, rows), 10_000).unwrap()
    }

    fn shifted(by: i32, rows: u16) -> RowShift {
        RowShift::within(by, NonZeroU16::new(rows).unwrap()).unwrap()
    }

    fn answered(screen: &mut Screen, bytes: &[u8]) -> Vec<u8> {
        screen.write(bytes).unwrap().answers.bytes().to_vec()
    }

    fn read(bytes: &str) -> Vec<Line> {
        let mut screen = screen(10, 2);
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        screen.drawn().unwrap().view().lines().to_vec()
    }

    fn glyphs(line: &Line) -> Vec<Glyph> {
        line.cells().iter().map(|cell| cell.glyph.clone()).collect()
    }

    fn first(bytes: &str, count: usize) -> Vec<Glyph> {
        glyphs(&read(bytes)[0])[..count].to_vec()
    }

    fn narrow(text: &str) -> Glyph {
        Glyph::Narrow(Grapheme::new(text.to_owned()).unwrap())
    }

    fn wide(text: &str) -> Glyph {
        Glyph::Wide(Grapheme::new(text.to_owned()).unwrap())
    }

    #[test]
    fn a_skin_tone_is_one_wide_glyph_with_its_emoji() {
        assert_eq!(first("👍🏽x", 2), [wide("👍🏽"), narrow("x")]);
    }

    #[test]
    fn a_family_of_emoji_is_one_wide_glyph() {
        assert_eq!(
            first("👨\u{200d}👩\u{200d}👧x", 2),
            [wide("👨\u{200d}👩\u{200d}👧"), narrow("x")]
        );
    }

    #[test]
    fn a_combining_mark_is_in_the_glyph_of_its_letter() {
        assert_eq!(first("e\u{301}x", 2), [narrow("e\u{301}"), narrow("x")]);
    }

    #[test]
    fn a_written_space_is_not_blank() {
        assert_eq!(
            first("a b", 4),
            [narrow("a"), narrow(" "), narrow("b"), Glyph::Blank]
        );
    }

    #[test]
    fn a_wide_glyph_too_long_for_its_line_wraps() {
        let lines = read("123456789👍");
        assert_eq!(lines[0].ending(), Ending::WrapsWide);
        assert_eq!(lines[1].ending(), Ending::Here);
        assert_eq!(lines[0].cells().len(), 9);
        assert_eq!(lines[1].cells()[0].glyph, wide("👍"));
    }

    #[test]
    fn a_row_wraps_where_its_text_goes_on_and_not_where_a_newline_ends_it() {
        let lines = read("0123456789ab");
        assert_eq!(lines[0].ending(), Ending::Wraps);
        assert_eq!(lines[1].ending(), Ending::Here);
        let lines = read("0123456789\r\nab");
        let ended = lines[0].ending();
        assert_eq!(
            ended,
            Ending::Here,
            "text that fills its row and then ends does not wrap"
        );
    }

    #[test]
    fn a_program_may_turn_off_joining_graphemes() {
        let mut screen = screen(10, 2);
        assert!(screen.clusters());
        assert_eq!(answered(&mut screen, "\x1b[?2027l👍🏽".as_bytes()), b"");
        assert!(!screen.clusters());
        assert_eq!(
            glyphs(&screen.drawn().unwrap().view().lines()[0])[..2],
            [wide("👍"), wide("🏽")]
        );
    }

    #[test]
    fn a_program_that_asks_the_terminals_name_is_answered() {
        let mut screen = screen(10, 2);
        let answer = String::from_utf8(answered(&mut screen, b"\x1b[>q")).unwrap();
        assert_eq!(answer, format!("\x1bP>|{NAME}\x1b\\"));
        assert!(
            answered(&mut screen, b"x").is_empty(),
            "an answer is given once"
        );
    }

    #[test]
    fn a_screen_stops_holding_what_its_program_draws_as_told() {
        let mut screen = screen(10, 2);
        assert_eq!(answered(&mut screen, b"\x1b[?2026h"), b"");
        assert!(screen.syncs());
        screen.unsync().unwrap();
        assert!(!screen.syncs());
    }

    #[test]
    fn a_program_that_asks_the_terminals_attributes_is_answered() {
        let mut screen = screen(10, 2);
        let answer = String::from_utf8(answered(&mut screen, b"\x1b[c")).unwrap();
        assert_eq!(answer, "\x1b[?62;1;6;22;52c");
    }

    #[test]
    fn a_glyph_keeps_its_style() {
        let mut screen = screen(4, 1);
        assert_eq!(answered(&mut screen, b"\x1b[1;31ma\x1b[0;44m\x1b[K"), b"");
        let cells = screen.drawn().unwrap().view().lines()[0].cells().to_vec();
        assert_eq!(cells[0].glyph, narrow("a"));
        assert!(cells[0].style.bold);
        assert!(matches!(cells[0].style.fg_color, StyleColor::Palette(index) if index.0 == 1));
        assert_eq!(cells[1].glyph, Glyph::Blank);
        assert!(matches!(cells[1].style.bg_color, StyleColor::Palette(index) if index.0 == 4));
    }

    #[test]
    fn a_view_back_in_the_scrollback_shows_older_lines() {
        let mut screen = scrolling(4, 2);
        assert_eq!(answered(&mut screen, b"1\r\n2\r\n3\r\n4"), b"");
        assert_eq!(screen.scrollback(), 2);
        let live = screen.drawn().unwrap().view().clone();
        assert_eq!(glyphs(&live.lines()[0])[0], narrow("3"));
        assert_eq!(
            live.cursor().map(|cursor| (cursor.row, cursor.column)),
            Some((1, 1))
        );
        let back = screen.scrolled(2).unwrap();
        assert_eq!(glyphs(&back.lines()[0])[0], narrow("1"));
        assert_eq!(glyphs(&back.lines()[1])[0], narrow("2"));
        assert_eq!(back.cursor(), None);
        assert_eq!(
            screen.drawn().unwrap().view().clone(),
            live,
            "the view goes back to the bottom"
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum Step {
        Write(&'static str),
        Resize(u16, u16),
        ProgramResize(&'static str),
        LookBack(usize),
    }

    const FRAMES: &[&[Step]] = &[
        &[Step::Write("one\r\ntwo\r\nthree")],
        &[Step::Write("\x1b[2;1Hx")],
        &[Step::Write("\x1b[1;1H0123456789abc")],
        &[Step::Write("\x1b[1;1H\x1b[K")],
        &[Step::Write("\x1b[3;10H中")],
        &[Step::Write("\x1b[31mred\x1b[0m")],
        &[Step::Write("\x1b[?25h")],
        &[Step::Write("\x1b[2;1H\x1b[L")],
        &[Step::Write("\x1b[1;1H\x1b[2P")],
        &[Step::Write("\x1b[?25l")],
        &[Step::Write("\x1b[?25h\x1b[3 q")],
        &[Step::Write("\x1b[5;1H\r\nmore\r\nlines\r\nscroll")],
        &[Step::Write("\x1b[1;1Hunseen"), Step::LookBack(2)],
        &[Step::LookBack(2)],
        &[Step::Write("\x1b[2;4r\x1b[4;1H\nregion\x1b[r")],
        &[Step::Write("\x1b[?1049halt\r\nscreen")],
        &[Step::Write("\x1b[?1049l")],
        &[Step::Write("\x1b[5;1H\x1b[41m\x1b[K\x1b[0m")],
        &[Step::ProgramResize("\x1b[?40h\x1b[?3hwide")],
        &[Step::Write("\x1b[2;1Hafter")],
        &[Step::ProgramResize("\x1b[?3l")],
        &[Step::Resize(8, 4)],
        &[Step::Write("\x1b[4;1Hnarrow")],
        &[Step::Resize(12, 6)],
        &[Step::Write("\x1b[2J\x1b[Hcleared")],
        &[Step::Write("\x1b[3;1Hlonger than five")],
        &[Step::Resize(12, 3), Step::Resize(12, 6)],
        &[Step::Resize(5, 6), Step::Resize(12, 6)],
    ];

    fn stepped(screen: &mut Screen, step: Step) {
        match step {
            Step::Write(bytes) | Step::ProgramResize(bytes) => {
                assert_eq!(answered(screen, bytes.as_bytes()), b"");
            }
            Step::Resize(columns, rows) => {
                assert_eq!(screen.resize(size(columns, rows)).unwrap().bytes(), b"");
            }
            Step::LookBack(back) => {
                screen.scrolled(back).unwrap();
            }
        }
    }

    fn read_whole(frames: &[&[Step]]) -> View {
        let mut screen = scrolling(10, 5);
        for &step in frames.iter().copied().flatten() {
            stepped(&mut screen, step);
        }
        screen.drawn().unwrap().view().clone()
    }

    #[test]
    fn a_screen_drawn_from_its_dirty_rows_shows_what_a_whole_read_shows() {
        let mut screen = scrolling(10, 5);
        let drawn = screen.drawn().unwrap();
        let (mut draw, mut before) = (drawn.draw(), drawn.view().clone());
        for (index, &frame) in FRAMES.iter().enumerate() {
            for &step in frame {
                stepped(&mut screen, step);
            }
            let drawn = screen.drawn().unwrap();
            let whole = read_whole(&FRAMES[..=index]);
            assert_eq!(*drawn.view(), whole, "after {frame:?}");
            let resized = frame
                .iter()
                .any(|step| matches!(step, Step::Resize(..) | Step::ProgramResize(_)));
            let since = if resized {
                Since::Whole
            } else {
                whole.since(&before)
            };
            assert_eq!(drawn.since(draw), since, "after {frame:?}");
            (draw, before) = (drawn.draw(), whole);
        }
    }

    #[test]
    fn a_change_to_one_row_reads_only_that_row() {
        let mut screen = screen(10, 3);
        assert_eq!(answered(&mut screen, b"a\r\nb\r\nc"), b"");
        let draw = screen.drawn().unwrap().draw();
        let kept = screen.kept.as_mut().unwrap();
        let unread = kept.view.lines[0].clone();
        kept.view.lines[1] = unread.clone();
        assert_eq!(answered(&mut screen, b"\rd"), b"");
        let drawn = screen.drawn().unwrap();
        assert_eq!(drawn.since(draw), Since::Changed(vec![2]));
        assert_eq!(glyphs(&drawn.view().lines()[2])[0], narrow("d"));
        assert_eq!(drawn.view().lines()[1], unread, "a clean row is read again");
    }

    #[test]
    fn a_resize_answers_a_program_that_asked_to_be_told() {
        let mut screen = screen(10, 2);
        assert_eq!(answered(&mut screen, b"\x1b[?2048h"), b"");
        let answer = screen.resize(size(20, 5));
        assert_eq!(answer.unwrap().bytes(), b"\x1b[48;5;20;0;0t");
        assert_eq!(screen.size(), size(20, 5));
    }

    #[test]
    fn a_pwd_that_is_not_utf_8_is_none() {
        let mut screen = screen(10, 2);
        assert_eq!(
            answered(&mut screen, b"\x1b]0;top\x07\x1b]7;file://h/\xfe\x07"),
            b""
        );
        assert_eq!(screen.title().as_deref(), Some("top"));
        assert_eq!(screen.pwd(), None);
    }

    #[test]
    fn the_dumps_have_the_text_and_the_screen() {
        let mut screen = scrolling(5, 2);
        assert_eq!(
            answered(&mut screen, b"one\r\ntwo\r\n\x1b[31mred\x1b[0m"),
            b""
        );
        assert_eq!(screen.dumped_text().unwrap(), "one\ntwo\nred");
        let dumped = screen.dumped_screen().unwrap();
        assert_eq!(dumped, "two\r\n\x1b[0m\x1b[38;5;1mred\x1b[0m", "{dumped:?}");
    }

    #[test]
    fn a_repeat_after_a_variation_selector_in_margins_is_read() {
        let mut screen = screen(6, 1);
        let bytes = "\x1b[?7l\x1b[?69h👍\u{fe0e}\x1b[?1049l\x1b[3b\x1b[2;5s\x1b[3b\u{fe0e}";
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        assert_eq!(screen.dumped_text().unwrap(), "👍👍👍\u{fe0e}");
    }

    #[test]
    fn a_joiner_after_a_repeat_in_margins_is_read() {
        let mut screen = screen(5, 2);
        let bytes = "\x1b[?69h\x1b[1;2r中\x1b[3;9s\x1b[3b☺\u{200d}👍";
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        assert_eq!(screen.dumped_text().unwrap(), "中中   ☺\u{200d}👍");
    }

    #[test]
    fn a_program_does_not_resize_its_screen() {
        let mut screen = screen(10, 2);
        let edge = b"\x1b[999C\x1b[6n";
        assert_eq!(answered(&mut screen, b"ab\x1b[?40h\x1b[?3h"), b"");
        assert_eq!(answered(&mut screen, edge), b"\x1b[1;10R");
        let view = screen.drawn().unwrap().view().clone();
        assert!(view.lines().iter().all(|line| line.cells().len() == 10));
        assert_eq!(glyphs(&view.lines()[0])[0], Glyph::Blank);
        assert_eq!(answered(&mut screen, b"\x1b[?3hcd"), b"");
        let view = screen.drawn().unwrap().view().clone();
        assert_eq!(
            glyphs(&view.lines()[0])[..3],
            [narrow("c"), narrow("d"), Glyph::Blank]
        );
        assert_eq!(
            view.cursor().map(|cursor| (cursor.row, cursor.column)),
            Some((0, 2))
        );
        assert_eq!(answered(&mut screen, b"\x1b[?3l"), b"");
        assert_eq!(answered(&mut screen, edge), b"\x1b[1;10R");
    }

    #[test]
    fn a_write_says_the_rows_it_pushed_into_the_scrollback() {
        let mut screen = scrolling(10, 2);
        assert_eq!(
            screen.write(b"1\r\n2\r\n3\r\n4").unwrap().pushed,
            Pushed::Rows(2)
        );
        let pruned = (0..100_000).any(|_| {
            let before = screen.scrollback();
            assert_eq!(screen.write(b"\r\nx").unwrap().pushed, Pushed::Rows(1));
            screen.scrollback() < before
        });
        assert!(pruned, "the scrollback let go of no rows");
        let past = "\r\nx".repeat(2 * screen.scrollback());
        assert_eq!(screen.write(past.as_bytes()).unwrap().pushed, Pushed::Lost);
        assert_eq!(screen.write(b"\x1b[3J").unwrap().pushed, Pushed::Lost);
    }

    #[test]
    fn a_write_to_the_other_screen_loses_the_rows() {
        let mut screen = scrolling(10, 2);
        assert_eq!(
            screen.write(b"1\r\n2\r\n3\x1b[?1049h").unwrap().pushed,
            Pushed::Lost
        );
        assert_eq!(
            screen.write(b"a\r\nb\r\nc").unwrap().pushed,
            Pushed::Rows(0)
        );
    }

    #[test]
    fn a_view_back_stays_on_its_rows_or_goes_to_the_top() {
        assert_eq!(Pushed::Rows(3).moved(2, 10), 5);
        assert_eq!(Pushed::Rows(3).moved(9, 10), 10);
        assert_eq!(Pushed::Lost.moved(2, 10), 10);
        assert_eq!(
            [Pushed::Rows(3).moved(0, 10), Pushed::Lost.moved(0, 10)],
            [0, 0]
        );
        assert_eq!(Pushed::Rows(1).then(Pushed::Rows(2)), Pushed::Rows(3));
        assert_eq!(Pushed::Rows(1).then(Pushed::Lost), Pushed::Lost);
        assert_eq!(Pushed::Lost.then(Pushed::Rows(2)), Pushed::Lost);
    }

    #[test]
    fn a_write_gives_back_the_marks_it_ends() {
        let mut screen = screen(10, 2);
        assert_eq!(
            screen.write(b"\x1b]133;A\x07$ \x1b]133;D").unwrap().marks,
            [Mark::Prompt]
        );
        assert_eq!(
            screen.write(b";1\x07").unwrap().marks,
            [Mark::Done(Some(1))]
        );
    }

    #[test]
    fn an_osc_7501_probe_is_answered_before_da1() {
        let mut screen = screen(10, 2);
        let reply = String::from_utf8(answered(&mut screen, b"\x1b]7501;?\x1b\\\x1b[c")).unwrap();
        let probe = reply
            .find("\x1b]7501;?")
            .expect("the terminal answers the OSC 7501 probe");
        let da1 = reply.find("\x1b[?62;").expect("the terminal answers DA1");
        assert!(probe < da1, "probe reply must precede DA1 reply: {reply:?}");
    }

    #[test]
    fn osc_7501_keeps_records_inherits_app_sanitizes_and_clears_subtrees() {
        use crate::program_status::{OscBlockedKind, ProgramPhase};

        let mut screen = screen(10, 2);
        let msg = "YWxsb3cg4oCuZGFuZ2Vy";
        let title = "c3Vi4oCLdGFzaw==";
        let bytes = format!(
            "\x1b]7501;state=blocked:kind=permission:app=claude-code:msg={msg}\x1b\\\
             \x1b]7501;state=working:id=agent-1:title={title}:progress=42\x1b\\\
             \x1b]7501;state=working:id=agent-1/step\x1b\\\
             \x1b]7501;state=done:id=agent-10\x1b\\"
        );
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        let snapshot = screen.program_statuses();
        let root = snapshot.root.as_ref().unwrap();
        assert_eq!(
            root.phase,
            ProgramPhase::Blocked {
                kind: Some(OscBlockedKind::Permission),
                message: Some(
                    crate::program_status::Message::parse("message", "allow danger").unwrap()
                ),
            }
        );
        assert_eq!(
            root.app
                .as_ref()
                .map(crate::program_status::AppName::as_str),
            Some("claude-code")
        );
        assert_eq!(snapshot.children().len(), 3);
        assert_eq!(snapshot.children()[0].id.as_str(), "agent-1");
        assert_eq!(
            snapshot.children()[0]
                .status
                .app
                .as_ref()
                .map(crate::program_status::AppName::as_str),
            Some("claude-code")
        );
        assert_eq!(
            snapshot.children()[0]
                .status
                .title
                .as_ref()
                .map(crate::program_status::Title::as_str),
            Some("subtask")
        );
        assert_eq!(
            snapshot.children()[0].status.phase,
            ProgramPhase::Working {
                progress: crate::program_status::Progress::new(42)
            }
        );
        assert_eq!(snapshot.children()[1].id.as_str(), "agent-1/step");
        assert_eq!(
            snapshot.children()[1]
                .status
                .app
                .as_ref()
                .map(crate::program_status::AppName::as_str),
            Some("claude-code")
        );
        assert_eq!(snapshot.children()[2].id.as_str(), "agent-10");
        assert_eq!(
            snapshot.children()[2]
                .status
                .app
                .as_ref()
                .map(crate::program_status::AppName::as_str),
            Some("claude-code")
        );

        assert_eq!(
            answered(&mut screen, b"\x1b]7501;state=clear:id=agent-1\x07"),
            b""
        );
        let snapshot = screen.program_statuses();
        assert!(snapshot.root.is_some());
        let ids: Vec<&str> = snapshot
            .children()
            .iter()
            .map(|it| it.id.as_str())
            .collect();
        assert_eq!(ids, ["agent-10"]);

        assert_eq!(answered(&mut screen, b"\x1b]7501;state=done\x07"), b"");
        let snapshot = screen.program_statuses();
        let root = snapshot.root.as_ref().unwrap();
        assert_eq!(root.phase, ProgramPhase::Done { message: None });
        assert_eq!(root.app, None);

        assert_eq!(answered(&mut screen, b"\x1b]7501;state=clear\x07"), b"");
        assert!(screen.program_statuses().is_empty());
    }

    #[test]
    fn osc_133_a_drops_working_and_blocked_in_byte_order_and_keeps_done_and_error() {
        use crate::program_status::{ProgramPhase, TerminalPhase};

        let mut screen = screen(10, 2);
        let bytes = concat!(
            "\x1b]7501;state=working:app=claude-code\x07",
            "\x1b]7501;state=done:id=finished\x07",
            "\x1b]7501;state=error:id=failed\x07",
            "\x1b]133;A\x07",
            "\x1b]7501;state=working:app=claude-code:id=next\x07",
        );
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        let snapshot = screen.program_statuses();
        assert_eq!(snapshot.root, None);
        let kept: Vec<(&str, &ProgramPhase)> = snapshot
            .children()
            .iter()
            .map(|it| (it.id.as_str(), &it.status.phase))
            .collect();
        assert_eq!(
            kept,
            [
                ("failed", &ProgramPhase::Error { message: None }),
                ("finished", &ProgramPhase::Done { message: None }),
                ("next", &ProgramPhase::Working { progress: None }),
            ]
        );

        assert_eq!(answered(&mut screen, b"\x1b]133;A\x07"), b"");
        let kept: Vec<String> = screen
            .program_statuses()
            .children()
            .iter()
            .map(|it| it.id.as_str().to_owned())
            .collect();
        assert_eq!(kept, ["failed", "finished"]);

        assert_eq!(
            answered(&mut screen, b"\x1b]7501;state=idle:app=pi\x07"),
            b""
        );
        let ended = screen.program_exited();
        assert_eq!(ended.root, None);
        let ended_ids: Vec<(&str, &TerminalPhase)> = ended
            .children()
            .iter()
            .map(|it| (it.id.as_str(), &it.status.phase))
            .collect();
        assert_eq!(
            ended_ids,
            [
                ("failed", &TerminalPhase::Error { message: None }),
                ("finished", &TerminalPhase::Done { message: None }),
            ]
        );

        assert_eq!(answered(&mut screen, b"\x1bc"), b"");
        assert!(screen.program_statuses().is_empty());
    }

    #[test]
    fn osc_7501_evicts_oldest_child_without_evicting_root() {
        use std::fmt::Write as _;

        let mut screen = screen(10, 2);
        let mut bytes = String::from("\x1b]7501;state=working:app=claude-code\x07");
        for i in 0..=crate::program_status::RECORDS_MAX {
            let _ = write!(bytes, "\x1b]7501;state=working:id=r{i:03}\x07");
        }
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        let snapshot = screen.program_statuses();
        assert_eq!(
            snapshot
                .root
                .as_ref()
                .and_then(|r| r.app.as_ref())
                .map(crate::program_status::AppName::as_str),
            Some("claude-code"),
            "subagent eviction must never evict the root record"
        );
        let ids: Vec<String> = snapshot
            .children()
            .iter()
            .map(|it| it.id.as_str().to_owned())
            .collect();
        assert_eq!(ids.len(), crate::program_status::RECORDS_MAX);
        assert!(!ids.contains(&"r000".to_owned()));
        assert!(ids.contains(&"r001".to_owned()));
        assert!(ids.contains(&format!("r{:03}", crate::program_status::RECORDS_MAX)));
        assert_eq!(
            snapshot.children()[0]
                .status
                .app
                .as_ref()
                .map(crate::program_status::AppName::as_str),
            Some("claude-code"),
            "children still inherit app from the retained root record"
        );
    }

    #[test]
    fn osc_7501_bounds_id_depth_and_keeps_version_steady_on_plain_output() {
        let mut screen = screen(10, 2);
        assert_eq!(screen.program_statuses_version(), 0);
        assert_eq!(answered(&mut screen, b"plain output\r\n"), b"");
        assert_eq!(screen.program_statuses_version(), 0);

        let too_deep = (0..=crate::program_status::ID_DEPTH_MAX)
            .map(|index| format!("s{index}"))
            .collect::<Vec<_>>()
            .join("/");
        let sequence = format!("\x1b]7501;state=working:id={too_deep}\x07");
        assert_eq!(answered(&mut screen, sequence.as_bytes()), b"");
        assert!(screen.program_statuses().is_empty());
        assert_eq!(screen.program_statuses_version(), 0);

        assert_eq!(
            answered(&mut screen, b"\x1b]7501;state=working:app=pi\x07"),
            b""
        );
        let after_working = screen.program_statuses_version();
        assert!(after_working > 0);
        assert_eq!(answered(&mut screen, b"more plain output\r\n"), b"");
        assert_eq!(screen.program_statuses_version(), after_working);
    }

    #[test]
    fn osc_133_a_and_exit_preserve_inherited_app_on_retained_children() {
        let mut screen = screen(10, 2);
        let bytes = concat!(
            "\x1b]7501;state=working:app=claude-code\x07",
            "\x1b]7501;state=done:id=finished\x07",
            "\x1b]7501;state=working:id=parent:app=pi\x07",
            "\x1b]7501;state=error:id=parent/failed\x07",
            "\x1b]133;A\x07",
        );
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        let snapshot = screen.program_statuses();
        assert_eq!(snapshot.root, None);
        let kept: Vec<(&str, Option<&str>)> = snapshot
            .children()
            .iter()
            .map(|it| {
                (
                    it.id.as_str(),
                    it.status
                        .app
                        .as_ref()
                        .map(crate::program_status::AppName::as_str),
                )
            })
            .collect();
        assert_eq!(
            kept,
            [
                ("finished", Some("claude-code")),
                ("parent/failed", Some("pi"))
            ]
        );

        let more = concat!(
            "\x1b]7501;state=working:app=antigravity\x07",
            "\x1b]7501;state=done:id=after\x07",
        );
        assert_eq!(answered(&mut screen, more.as_bytes()), b"");
        let ended = screen.program_exited();
        assert_eq!(ended.root, None);
        let ended_kept: Vec<(&str, Option<&str>)> = ended
            .children()
            .iter()
            .map(|it| {
                (
                    it.id.as_str(),
                    it.status
                        .app
                        .as_ref()
                        .map(crate::program_status::AppName::as_str),
                )
            })
            .collect();
        assert_eq!(
            ended_kept,
            [
                ("after", Some("antigravity")),
                ("finished", Some("claude-code")),
                ("parent/failed", Some("pi")),
            ]
        );
    }

    #[test]
    fn osc_133_c_clears_retained_statuses_in_byte_order() {
        use crate::program_status::ProgramPhase;

        let mut screen = screen(10, 2);
        let before = concat!(
            "\x1b]7501;state=done:app=claude-code\x07",
            "\x1b]7501;state=error:id=failed\x07",
            "\x1b]133;A\x07",
        );
        assert_eq!(answered(&mut screen, before.as_bytes()), b"");
        assert!(screen.program_statuses().root.is_some());
        assert_eq!(screen.program_statuses().children().len(), 1);

        let next = "\x1b]133;C\x07\x1b]7501;state=working:app=pi:id=next\x07";
        assert_eq!(answered(&mut screen, next.as_bytes()), b"");
        let snapshot = screen.program_statuses();
        assert_eq!(snapshot.root, None);
        assert_eq!(snapshot.children().len(), 1);
        assert_eq!(snapshot.children()[0].id.as_str(), "next");
        assert_eq!(
            snapshot.children()[0].status.phase,
            ProgramPhase::Working { progress: None }
        );
        assert_eq!(
            snapshot.children()[0]
                .status
                .app
                .as_ref()
                .map(crate::program_status::AppName::as_str),
            Some("pi")
        );

        assert_eq!(answered(&mut screen, b"\x1b]133;C\x07"), b"");
        assert!(screen.program_statuses().is_empty());
    }

    #[test]
    fn osc_52_clipboard_writes_return_utf8_text_and_ignore_queries_or_other_selections() {
        let copy = |text: &str| {
            Some(ClipboardOp::Copy(
                ClipboardText::new(text.to_owned()).unwrap(),
            ))
        };
        let mut screen = screen(20, 4);
        let written = screen.write(b"\x1b]52;c;aGVsbG8gd29ybGQ=\x07").unwrap();
        assert_eq!(written.copied, copy("hello world"));
        assert!(written.answers.is_empty());

        let written = screen.write(b"\x1b]52;;Y2Fm6Q==\x1b\\").unwrap();
        assert_eq!(written.copied, None, "invalid utf-8 is ignored");

        let written = screen.write(b"\x1b]52;;Y2Fmw6k=\x1b\\").unwrap();
        assert_eq!(written.copied, copy("café"));

        let written = screen
            .write(b"\x1b]52;c;Zmlyc3Q=\x07\x1b]52;c;c2Vjb25k\x07")
            .unwrap();
        assert_eq!(written.copied, copy("second"));

        let written = screen
            .write(b"\x1b]52;c;Zmlyc3Q=\x07\x1b]52;c;\x07")
            .unwrap();
        assert_eq!(
            written.copied,
            Some(ClipboardOp::Clear),
            "an empty clear supersedes an earlier copy in the same write"
        );

        let chunked = b"\x1b]52;c;c3BsaXQ=\x1b\\";
        let first = screen.write(&chunked[..9]).unwrap();
        assert_eq!(first.copied, None);
        let rest = screen.write(&chunked[9..]).unwrap();
        assert_eq!(rest.copied, copy("split"));

        assert_eq!(
            screen.write(b"\x1b]52;p;aGVsbG8=\x07").unwrap().copied,
            None
        );
        assert_eq!(
            screen.write(b"\x1b]52;s;aGVsbG8=\x07").unwrap().copied,
            None
        );
        assert_eq!(
            screen.write(b"\x1b]52;c;\x07").unwrap().copied,
            Some(ClipboardOp::Clear)
        );
        assert_eq!(screen.write(b"\x1b]52;c;!!!\x07").unwrap().copied, None);

        let query = screen.write(b"\x1b]52;c;?\x07").unwrap();
        assert_eq!(query.copied, None);
        assert!(query.answers.is_empty(), "clipboard queries are refused");
    }

    #[test]
    fn osc_5522_clipboard_writes_reply_and_enforce_bounds() {
        let mut screen = screen(20, 4);
        let ok = concat!(
            "\x1b]5522;type=write:id=a\x1b\\",
            "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbjtjaGFyc2V0PXV0Zi04;SGk=\x1b\\",
            "\x1b]5522;type=wdata\x1b\\",
        );
        let written = screen.write(ok.as_bytes()).unwrap();
        assert_eq!(
            written.copied,
            Some(ClipboardOp::Copy(
                ClipboardText::new("Hi".to_owned()).unwrap()
            ))
        );
        assert_eq!(
            written.answers.bytes(),
            b"\x1b]5522;type=write:status=DONE:id=a\x1b\\"
        );

        let primary = concat!(
            "\x1b]5522;type=write:loc=primary:id=b\x1b\\",
            "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;SGk=\x1b\\",
            "\x1b]5522;type=wdata\x1b\\",
        );
        let written = screen.write(primary.as_bytes()).unwrap();
        assert_eq!(written.copied, None);
        assert_eq!(
            written.answers.bytes(),
            b"\x1b]5522;type=write:status=ENOSYS:id=b\x1b\\"
        );

        let image = concat!(
            "\x1b]5522;type=write:id=c\x1b\\",
            "\x1b]5522;type=wdata:mime=aW1hZ2UvcG5n;SGk=\x1b\\",
            "\x1b]5522;type=wdata\x1b\\",
        );
        let written = screen.write(image.as_bytes()).unwrap();
        assert_eq!(written.copied, None);
        assert_eq!(
            written.answers.bytes(),
            b"\x1b]5522;type=write:status=ENOSYS:id=c\x1b\\"
        );

        let encode_mime = |raw: &[u8]| {
            const ALPHABET: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let (chunks, remainder) = raw.as_chunks::<3>();
            assert_eq!(remainder, b"");
            let mut out = String::with_capacity(chunks.len() * 4);
            for chunk in chunks {
                let bits =
                    (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
                for shift in [18, 12, 6, 0] {
                    out.push(char::from(ALPHABET[((bits >> shift) & 0x3f) as usize]));
                }
            }
            out
        };
        let mut too_many = String::from("\x1b]5522;type=write:id=d\x1b\\");
        for index in 0..CLIPBOARD_CONTENTS_MAX {
            let mime = encode_mime(format!("text/x-{index:02}").as_bytes());
            std::fmt::Write::write_fmt(
                &mut too_many,
                format_args!("\x1b]5522;type=wdata:mime={mime};SGk=\x1b\\"),
            )
            .unwrap();
        }
        let target_mime = encode_mime(b"text/x-00");
        std::fmt::Write::write_fmt(
            &mut too_many,
            format_args!("\x1b]5522;type=walias:mime={target_mime};dGV4dC9wbGFpbg==\x1b\\"),
        )
        .unwrap();
        too_many.push_str("\x1b]5522;type=wdata\x1b\\");
        let written = screen.write(too_many.as_bytes()).unwrap();
        assert_eq!(written.copied, None);
        assert_eq!(
            written.answers.bytes(),
            b"\x1b]5522;type=write:status=EINVAL:id=d\x1b\\"
        );

        let clear = concat!(
            "\x1b]5522;type=write:id=e\x1b\\",
            "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;SGk=\x1b\\",
            "\x1b]5522;type=wdata\x1b\\",
            "\x1b]5522;type=write:id=f\x1b\\",
            "\x1b]5522;type=wdata\x1b\\",
        );
        let written = screen.write(clear.as_bytes()).unwrap();
        assert_eq!(written.copied, Some(ClipboardOp::Clear));
        assert_eq!(
            written.answers.bytes(),
            b"\x1b]5522;type=write:status=DONE:id=e\x1b\\\x1b]5522;type=write:status=ENOSYS:id=f\x1b\\"
        );

        let over = "AAAA".repeat((CLIPBOARD_BYTES_MAX / 3) + 2);
        let huge = format!("\x1b]52;c;{over}\x07");
        assert_eq!(screen.write(huge.as_bytes()).unwrap().copied, None);
    }

    #[test]
    fn control_characters_in_cells_never_reach_a_glyph_or_frame() {
        let mut screen = screen(12, 1);
        let bytes = "\x1b[44m\x7fa\u{0080}\u{009b}b中\x7f👍\u{0080}";
        assert_eq!(answered(&mut screen, bytes.as_bytes()), b"");
        let drawn = screen.drawn().unwrap();
        let cells = drawn.view().lines()[0].cells();
        for cell in cells {
            match &cell.glyph {
                Glyph::Blank => {}
                Glyph::Narrow(text) | Glyph::Wide(text) => {
                    assert_ne!(text.as_str(), "");
                    assert!(
                        !text.chars().any(char::is_control),
                        "cell kept control character in {text:?}"
                    );
                }
            }
        }
        assert_eq!(cells[0].glyph, Glyph::Blank);
        assert!(matches!(
            cells[0].style.bg_color,
            StyleColor::Palette(index) if index.0 == 4
        ));
        assert_eq!(cells[1].glyph, narrow("a"));
        assert!(cells.iter().any(|cell| cell.glyph == wide("中")));
        assert!(cells.iter().any(|cell| cell.glyph == wide("👍")));
        let wire = crate::frame::line_said(&drawn.view().lines()[0]);
        assert_eq!(wire.glyphs.len(), cells.len());
    }

    #[test]
    fn read_rows_matches_drawn_and_scrolled_across_scrollback_and_wide_glyphs() {
        let mut screen = scrolling(8, 3);
        let payload = concat!(
            "line01\r\n",
            "a中b👍c\r\n",
            "1234567中\r\n",
            "line04\r\n",
            "line05\r\n",
            "line06\r\n",
            "bottom"
        );
        assert_eq!(answered(&mut screen, payload.as_bytes()), b"");
        let scrollback = screen.scrollback();
        assert!(scrollback >= 4, "scrollback has {scrollback} rows");
        let total = scrollback + 3;
        let all = screen
            .read_rows(
                0,
                ReadRowsCount::new(u32::try_from(total).unwrap()).unwrap(),
            )
            .unwrap();
        assert_eq!(all.len(), total);

        let drawn = screen.drawn().unwrap().view().lines().to_vec();
        for (offset, expected) in drawn.iter().enumerate() {
            let actual = &all[scrollback + offset];
            assert_eq!(actual.ending(), expected.ending());
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }

        let scrolled = screen.scrolled(scrollback).unwrap().lines().to_vec();
        for (offset, expected) in scrolled.iter().enumerate() {
            let actual = &all[offset];
            assert_eq!(actual.ending(), expected.ending());
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }

        assert_eq!(
            screen
                .read_rows(total, ReadRowsCount::new(5).unwrap())
                .unwrap(),
            []
        );
        assert_eq!(
            screen
                .read_rows(total - 2, ReadRowsCount::new(10).unwrap())
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn read_rows_works_on_alternate_screen() {
        let mut screen = scrolling(10, 3);
        let initial_epoch = screen.epoch();
        assert_eq!(
            answered(
                &mut screen,
                b"p1\r\np2\r\np3\r\np4\r\np5\x1b[?1049halt1\r\nalt2"
            ),
            b""
        );
        assert_ne!(screen.epoch(), initial_epoch);
        assert_eq!(screen.scrollback(), 0);
        let rows = screen
            .read_rows(0, ReadRowsCount::new(10).unwrap())
            .unwrap();
        assert_eq!(rows.len(), 3);
        let drawn = screen.drawn().unwrap().view().lines().to_vec();
        for (actual, expected) in rows.iter().zip(&drawn) {
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }
    }

    #[test]
    fn program_triggered_resize_sets_written_resized() {
        let mut screen = scrolling(10, 5);
        assert!(!screen.write(b"hello\r\n").unwrap().resized);
        assert!(screen.write(b"\x1b[?40h\x1b[?3hwide").unwrap().resized);
        assert!(!screen.write(b"after\r\n").unwrap().resized);
        assert!(screen.write(b"\x1b[?3l").unwrap().resized);
        assert!(!screen.write(b"done\r\n").unwrap().resized);
    }

    #[test]
    fn drawn_and_scrolled_preserve_spaces_wide_combining_long_clusters_and_reread_every_row() {
        let mut screen = scrolling(14, 4);
        let long_cluster = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let payload =
            format!("r0\r\nr1\r\na b e\u{0301} 中👍🏽\r\n{long_cluster} z\r\n1234567890123👍");
        assert_eq!(answered(&mut screen, payload.as_bytes()), b"");

        let first_drawn = screen.drawn().unwrap();
        let first_draw = first_drawn.draw();
        let first_view = first_drawn.view().clone();

        let scrolled_view = screen.scrolled(2).unwrap();
        assert_eq!(scrolled_view.size(), size(14, 4));
        assert_eq!(
            glyphs(&scrolled_view.lines()[0])[..2],
            [narrow("r"), narrow("0")]
        );
        assert_eq!(
            glyphs(&scrolled_view.lines()[2])[..8],
            [
                narrow("a"),
                narrow(" "),
                narrow("b"),
                narrow(" "),
                narrow("e\u{0301}"),
                narrow(" "),
                wide("中"),
                wide("👍🏽"),
            ]
        );

        let after_reread = screen.drawn().unwrap();
        assert_eq!(after_reread.view(), &first_view);
        assert_eq!(after_reread.draw(), first_draw);
        assert_eq!(after_reread.since(first_draw), Since::Changed(Vec::new()));

        assert_eq!(answered(&mut screen, b"\x1b[1;1H!"), b"");
        let updated = screen.drawn().unwrap();
        assert_eq!(updated.since(first_draw), Since::Changed(vec![0]));
        assert_eq!(updated.view().lines()[0].cells()[0].glyph, narrow("!"));
        assert_eq!(updated.view().lines()[1], first_view.lines()[1]);
        assert_eq!(updated.view().lines()[2], first_view.lines()[2]);
        assert_eq!(updated.view().lines()[3], first_view.lines()[3]);
        assert_eq!(
            updated.view().lines()[1].cells()[0].glyph,
            wide(long_cluster)
        );
        assert_eq!(updated.view().lines()[2].ending(), Ending::WrapsWide);
    }

    #[test]
    fn scrolling_by_one_line_emits_a_single_row_shift_and_legacy_keeps_changed() {
        let mut screen = scrolling(20, 6);
        assert_eq!(
            answered(&mut screen, b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5"),
            b""
        );
        let first_draw = screen.drawn().unwrap().draw();

        assert_eq!(answered(&mut screen, b"\r\nl6"), b"");
        let drawn = screen.drawn().unwrap();
        assert_eq!(
            drawn.since(first_draw),
            Since::Scrolled {
                by: shifted(1, 6),
                rows: vec![5],
            }
        );
        assert_eq!(
            drawn.since_changed(first_draw),
            Since::Changed(vec![0, 1, 2, 3, 4, 5])
        );
    }

    #[test]
    fn multi_draw_scroll_history_composes_shifts_and_falls_back_when_evicted_or_reversed() {
        let mut screen = scrolling(20, 6);
        assert_eq!(
            answered(&mut screen, b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5"),
            b""
        );
        let draw0 = screen.drawn().unwrap().draw();

        assert_eq!(answered(&mut screen, b"\r\nl6"), b"");
        let draw1 = screen.drawn().unwrap().draw();

        assert_eq!(answered(&mut screen, b"\r\nl7"), b"");
        let drawn2 = screen.drawn().unwrap();
        let second_draw = drawn2.draw();
        assert_eq!(
            drawn2.since(draw1),
            Since::Scrolled {
                by: shifted(1, 6),
                rows: vec![5],
            }
        );
        assert_eq!(
            drawn2.since(draw0),
            Since::Scrolled {
                by: shifted(2, 6),
                rows: vec![4, 5],
            }
        );

        assert_eq!(answered(&mut screen, b"\x1b[1;1HEDIT"), b"");
        let drawn3 = screen.drawn().unwrap();
        assert_eq!(
            drawn3.since(draw0),
            Since::Scrolled {
                by: shifted(2, 6),
                rows: vec![0, 4, 5],
            }
        );
        assert_eq!(drawn3.since(second_draw), Since::Changed(vec![0]));

        for step in 0..=SHIFT_HISTORY_MAX {
            let line = format!("\x1b[1;1Htick{step:02}");
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
            let _ = screen.drawn().unwrap();
        }
        let evicted = screen.drawn().unwrap();
        assert!(matches!(evicted.since(draw0), Since::Changed(_)));

        let mut reverse = scrolling(20, 6);
        assert_eq!(
            answered(&mut reverse, b"r0\r\nr1\r\nr2\r\nr3\r\nr4\r\nr5"),
            b""
        );
        let rev0 = reverse.drawn().unwrap().draw();
        assert_eq!(answered(&mut reverse, b"\r\nr6"), b"");
        let _ = reverse.drawn().unwrap();
        assert_eq!(answered(&mut reverse, b"\x1b[1;1H\x1bMtop"), b"");
        let rev2 = reverse.drawn().unwrap();
        assert!(matches!(rev2.since(rev0), Since::Changed(_)));
    }

    #[test]
    fn a_viewer_behind_the_shift_history_gets_changed_rows_not_a_shift_that_lacks_an_edit() {
        let kept = 8;
        let shifts = u16::try_from(SHIFT_HISTORY_MAX).unwrap();
        let rows = shifts + kept;
        let mut screen = scrolling(20, rows);
        for index in 1..rows {
            let line = format!("old{index:02}\r\n");
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
        }
        let unedited = screen.drawn().unwrap().draw();
        assert_eq!(answered(&mut screen, b"edit"), b"");
        let edited = screen.drawn().unwrap().draw();
        for index in 0..shifts {
            let line = format!("\r\nnew{index:02}");
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
            assert!(screen.drawn().unwrap().draw() > edited);
        }

        let drawn = screen.drawn().unwrap();
        assert_eq!(
            drawn.since(edited),
            Since::Scrolled {
                by: shifted(shifts.into(), rows),
                rows: (kept..rows).collect(),
            }
        );
        assert_eq!(drawn.since(unedited), Since::Changed((0..rows).collect()));
    }

    #[test]
    fn scrollback_navigation_emits_upward_and_downward_scroll_shifts() {
        let mut screen = scrolling(20, 6);
        for index in 0..16 {
            let line = if index == 0 {
                format!("line-{index:02}")
            } else {
                format!("\r\nline-{index:02}")
            };
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
        }
        let at_back_4 = screen.scrolled(4).unwrap();
        let at_back_6 = screen.scrolled(6).unwrap();
        assert_eq!(
            at_back_6.since(&at_back_4),
            Since::Scrolled {
                by: shifted(-2, 6),
                rows: vec![0, 1],
            }
        );
        assert_eq!(
            at_back_4.since(&at_back_6),
            Since::Scrolled {
                by: shifted(2, 6),
                rows: vec![4, 5],
            }
        );
        assert!(matches!(
            at_back_6.since_changed(&at_back_4),
            Since::Changed(_)
        ));
    }

    fn viewport_scrolled_reference(screen: &mut Screen, back: usize) -> View {
        let delta = isize::try_from(back).unwrap();
        let ((), answers) = screen.answering.drive(|terminal| {
            terminal.scroll_viewport(libghostty_vt::terminal::ScrollViewport::Delta(-delta));
        });
        assert!(answers.is_empty());
        let view = screen.whole().unwrap();
        let ((), answers) = screen.answering.drive(|terminal| {
            terminal.scroll_viewport(libghostty_vt::terminal::ScrollViewport::Bottom);
        });
        assert!(answers.is_empty());
        view
    }

    #[test]
    fn scrolled_and_scrolled_from_match_viewport_render_across_styles_overlap_deltas_and_eviction()
    {
        use std::fmt::Write as _;
        let mut screen = scrolling(14, 4);
        let mut reference = scrolling(14, 4);
        let long_cluster = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let payload = format!(
            "\x1b[1;3;4;31;44mbold\x1b[0m \x1b[48;5;200m   \x1b[0m\r\n\
             \x1b[48;2;12;34;56m\x1b[Krgb-bg\x1b[0m\r\n\
             \x1b[38;2;255;128;0ma b e\u{0301} 中👍🏽\x1b[0m\r\n\
             {long_cluster} z\r\n\
             1234567890123👍\r\n\
             \x1b[41m\x1b[K\x1b[0m\r\n\
             active-0\r\n\
             active-1\x1b[2;3H"
        );
        assert_eq!(answered(&mut screen, payload.as_bytes()), b"");
        assert_eq!(answered(&mut reference, payload.as_bytes()), b"");
        let _ = screen.drawn().unwrap();

        let scrollback = screen.scrollback();
        assert!(scrollback >= 4);

        let mut prev = screen.scrolled_from(2, None).unwrap();
        assert_eq!(prev.view(), &viewport_scrolled_reference(&mut reference, 2));
        assert_eq!(
            prev.view()
                .cursor()
                .map(|cursor| (cursor.row, cursor.column)),
            Some((3, 2))
        );
        assert_eq!(prev.anchor().top(), scrollback - 2);
        assert_eq!(prev.anchor().scrollback_rows(), 2);

        for next_back in [3, 4, 2, 1, 4, 3] {
            let next = screen.scrolled_from(next_back, Some(&prev)).unwrap();
            let expected = viewport_scrolled_reference(&mut reference, next_back);
            assert_eq!(next.view(), &expected, "mismatch at back={next_back}");
            assert_eq!(next.anchor().top(), scrollback - next_back);
            assert_eq!(next.anchor().scrollback_rows(), next_back.min(4));
            prev = next;
        }

        let mut other = scrolling(14, 4);
        assert_eq!(
            answered(&mut other, b"o0\r\no1\r\no2\r\no3\r\no4\r\no5\r\no6"),
            b""
        );
        let foreign = other.scrolled_from(2, None).unwrap();
        let ignoring_foreign = screen.scrolled_from(2, Some(&foreign)).unwrap();
        assert_eq!(
            ignoring_foreign.view(),
            &viewport_scrolled_reference(&mut reference, 2)
        );

        let before_clear = screen.scrolled_from(2, None).unwrap();
        assert_eq!(
            answered(
                &mut screen,
                b"\x1b[3Jnew0\r\nnew1\r\nnew2\r\nnew3\r\nnew4\r\nnew5"
            ),
            b""
        );
        assert_eq!(
            answered(
                &mut reference,
                b"\x1b[3Jnew0\r\nnew1\r\nnew2\r\nnew3\r\nnew4\r\nnew5"
            ),
            b""
        );
        let after_clear = screen.scrolled_from(2, Some(&before_clear)).unwrap();
        assert_eq!(
            after_clear.view(),
            &viewport_scrolled_reference(&mut reference, 2)
        );

        let before_roundtrip_resize = screen.scrolled_from(2, None).unwrap();
        let _ = screen.resize(size(6, 4)).unwrap();
        let _ = screen.resize(size(14, 4)).unwrap();
        let _ = reference.resize(size(6, 4)).unwrap();
        let _ = reference.resize(size(14, 4)).unwrap();
        if screen.scrollback() >= 2 {
            let after_roundtrip_resize = screen
                .scrolled_from(2, Some(&before_roundtrip_resize))
                .unwrap();
            assert_eq!(
                after_roundtrip_resize.view(),
                &viewport_scrolled_reference(&mut reference, 2)
            );
        }

        assert_eq!(answered(&mut screen, b"\x1b[4;1Htail"), b"");
        assert_eq!(answered(&mut reference, b"\x1b[4;1Htail"), b"");
        let clipped = screen.scrolled(1).unwrap();
        assert_eq!(clipped, viewport_scrolled_reference(&mut reference, 1));
        assert_eq!(clipped.cursor(), None);

        let mut capped = Screen::new(size(200, 4), 1).unwrap();
        let mut capped_ref = Screen::new(size(200, 4), 1).unwrap();
        for index in 0..8 {
            let line = format!("warm-{index:02}\r\n");
            let _ = capped.write(line.as_bytes()).unwrap();
            let _ = capped_ref.write(line.as_bytes()).unwrap();
        }
        let stale_before_eviction = capped.scrolled_from(3, None).unwrap();
        let mut saw_eviction = false;
        for chunk in 0..200 {
            let mut batch = String::new();
            for line in 0..32 {
                let index = chunk * 32 + line;
                let _ = write!(
                    batch,
                    "\x1b[38;5;{}mcap-{index:04}\x1b[0m\r\n",
                    (index % 200) + 16
                );
            }
            let written = capped.write(batch.as_bytes()).unwrap();
            let _ = capped_ref.write(batch.as_bytes()).unwrap();
            if written.evicted {
                assert!(written.scrollback_invalidated());
                saw_eviction = true;
                break;
            }
        }
        assert!(saw_eviction, "expected small scrollback cap to evict rows");
        let cap_scrollback = capped.scrollback();
        for back in [1, 3, 4, cap_scrollback.min(8)] {
            assert_eq!(
                capped
                    .scrolled_from(back, Some(&stale_before_eviction))
                    .unwrap()
                    .view(),
                &viewport_scrolled_reference(&mut capped_ref, back),
                "post-eviction mismatch at back={back}"
            );
        }
    }

    #[test]
    fn whole_invalidates_kept_before_subsequent_partial_overlap_scrolled_reads() {
        let mut screen = scrolling(12, 4);
        assert_eq!(
            answered(&mut screen, b"r0\r\nr1\r\nr2\r\nr3\r\nr4\r\nr5"),
            b""
        );
        let first = screen.scrolled(2).unwrap();
        assert_eq!(glyphs(&first.lines()[2])[..2], [narrow("r"), narrow("2")]);

        assert_eq!(answered(&mut screen, b"\x1b[1;1HEDIT"), b"");
        let whole = screen.whole().unwrap();
        assert_eq!(
            glyphs(&whole.lines()[0])[..4],
            [narrow("E"), narrow("D"), narrow("I"), narrow("T")]
        );

        let second = screen.scrolled(2).unwrap();
        assert_eq!(second.lines()[2], whole.lines()[0]);
        assert_eq!(second.lines()[3], whole.lines()[1]);
    }

    #[test]
    fn scrolled_preserves_dirty_row_iteration_in_drawn() {
        let mut screen = scrolling(20, 6);
        for index in 0..14 {
            let line = format!("row-{index:02}\r\n");
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
        }
        assert_eq!(answered(&mut screen, b"\x1b[4;1H"), b"");
        let first_draw = screen.drawn().unwrap().draw();

        let _ = screen.scrolled(2).unwrap();
        let _ = screen.scrolled(6).unwrap();
        let snapshot = screen.render.update(screen.answering.terminal()).unwrap();
        let mut iter = screen.rows.update(&snapshot).unwrap();
        let dirty_after_scrolled: Vec<u16> =
            std::iter::from_fn(|| iter.next_dirty().map(|(y, _)| y)).collect();
        assert_eq!(dirty_after_scrolled, Vec::<u16>::new());
        snapshot.clean().unwrap();

        assert_eq!(answered(&mut screen, b"\rSECOND"), b"");
        let _ = screen.scrolled(6).unwrap();
        let snapshot = screen.render.update(screen.answering.terminal()).unwrap();
        let mut iter = screen.rows.update(&snapshot).unwrap();
        let dirty_after_one_edit: Vec<u16> =
            std::iter::from_fn(|| iter.next_dirty().map(|(y, _)| y)).collect();
        assert_eq!(dirty_after_one_edit, vec![3]);

        let drawn = screen.drawn().unwrap();
        assert_eq!(drawn.since(first_draw), Since::Changed(vec![3]));
    }

    #[test]
    fn scrolled_from_shares_cell_buffers_with_arc_for_reused_scrollback_and_active_rows() {
        let mut screen = scrolling(20, 6);
        for index in 0..16 {
            let line = if index == 0 {
                format!("line-{index:02}")
            } else {
                format!("\r\nline-{index:02}")
            };
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
        }
        let first = screen.scrolled_from(2, None).unwrap();
        let second = screen.scrolled_from(4, Some(&first)).unwrap();
        assert!(Arc::ptr_eq(
            &second.view().lines()[2].cells,
            &first.view().lines()[0].cells
        ));
        assert!(Arc::ptr_eq(
            &second.view().lines()[3].cells,
            &first.view().lines()[1].cells
        ));
        assert!(Arc::ptr_eq(
            &second.view().lines()[4].cells,
            &first.view().lines()[2].cells
        ));
        assert!(Arc::ptr_eq(
            &second.view().lines()[5].cells,
            &first.view().lines()[3].cells
        ));

        let third = screen.scrolled_from(2, Some(&second)).unwrap();
        assert!(Arc::ptr_eq(
            &third.view().lines()[0].cells,
            &second.view().lines()[2].cells
        ));
        assert!(Arc::ptr_eq(
            &third.view().lines()[1].cells,
            &second.view().lines()[3].cells
        ));
        let drawn = screen.drawn().unwrap();
        assert!(Arc::ptr_eq(
            &third.view().lines()[2].cells,
            &drawn.view().lines()[0].cells
        ));
        assert!(Arc::ptr_eq(
            &third.view().lines()[5].cells,
            &drawn.view().lines()[3].cells
        ));
        let scratch_capacity = screen.scratch_cells.capacity();
        assert!(scratch_capacity >= 20);
        assert_eq!(answered(&mut screen, b"\x1b[1;1Hupdated"), b"");
        let _ = screen.drawn().unwrap();
        assert_eq!(screen.scratch_cells.capacity(), scratch_capacity);
        let _ = screen.scrolled_from(6, None).unwrap();
        assert_eq!(screen.scratch_cells.capacity(), scratch_capacity);
    }

    #[test]
    fn scrolled_view_since_matches_view_since_and_legacy_since_changed() {
        let mut screen = scrolling(20, 6);
        for index in 0..20 {
            let line = if index == 0 {
                format!("line-{index:02}")
            } else {
                format!("\r\nline-{index:02}")
            };
            assert_eq!(answered(&mut screen, line.as_bytes()), b"");
        }

        let at_back_4 = screen.scrolled_from(4, None).unwrap();
        let at_back_6 = screen.scrolled_from(6, Some(&at_back_4)).unwrap();
        let at_back_12 = screen.scrolled_from(12, Some(&at_back_6)).unwrap();
        let at_back_4_again = screen.scrolled_from(4, Some(&at_back_6)).unwrap();

        assert_eq!(
            at_back_6.since(&at_back_4),
            Since::Scrolled {
                by: shifted(-2, 6),
                rows: vec![0, 1],
            }
        );
        assert_eq!(
            at_back_6.since(&at_back_4),
            at_back_6.view().since(at_back_4.view())
        );
        assert_eq!(
            at_back_4_again.since(&at_back_6),
            Since::Scrolled {
                by: shifted(2, 6),
                rows: vec![4, 5],
            }
        );
        assert_eq!(
            at_back_4_again.since(&at_back_6),
            at_back_4_again.view().since(at_back_6.view())
        );
        assert_eq!(
            at_back_6.since_changed(&at_back_4),
            at_back_6.view().since_changed(at_back_4.view())
        );
        assert!(matches!(
            at_back_6.since_changed(&at_back_4),
            Since::Changed(_)
        ));
        assert_eq!(
            at_back_4_again.since(&at_back_4),
            at_back_4_again.view().since(at_back_4.view())
        );
        assert_eq!(
            at_back_12.since(&at_back_4),
            at_back_12.view().since(at_back_4.view())
        );

        let partial_before = screen.scrolled_from(2, None).unwrap();
        assert_eq!(answered(&mut screen, b"\x1b[1;1HEDITED"), b"");
        let partial_after = screen.scrolled_from(4, Some(&partial_before)).unwrap();
        assert_eq!(
            partial_after.since(&partial_before),
            Since::Scrolled {
                by: shifted(-2, 6),
                rows: vec![0, 1, 4],
            }
        );
        assert_eq!(
            partial_after.since(&partial_before),
            partial_after.view().since(partial_before.view())
        );

        let mut blank = scrolling(20, 6);
        for _ in 0..16 {
            assert_eq!(answered(&mut blank, b"\r\n"), b"");
        }
        let blank_4 = blank.scrolled_from(4, None).unwrap();
        let blank_6 = blank.scrolled_from(6, Some(&blank_4)).unwrap();
        assert_eq!(blank_6.since(&blank_4), Since::Changed(Vec::new()));
        assert_eq!(
            blank_6.since(&blank_4),
            blank_6.view().since(blank_4.view())
        );

        let mut sparse = scrolling(20, 6);
        assert_eq!(answered(&mut sparse, b"only-line"), b"");
        for _ in 0..12 {
            assert_eq!(answered(&mut sparse, b"\r\n"), b"");
        }
        let sparse_scrollback = sparse.scrollback();
        let sparse_before = sparse.scrolled_from(sparse_scrollback - 1, None).unwrap();
        let sparse_after = sparse
            .scrolled_from(sparse_scrollback, Some(&sparse_before))
            .unwrap();
        assert_eq!(sparse_after.since(&sparse_before), Since::Changed(vec![0]));
        assert_eq!(
            sparse_after.since(&sparse_before),
            sparse_after.view().since(sparse_before.view())
        );

        let sparse_tie_before = sparse.scrolled_from(sparse_scrollback, None).unwrap();
        let sparse_tie_after = sparse
            .scrolled_from(sparse_scrollback - 2, Some(&sparse_tie_before))
            .unwrap();
        assert_eq!(
            sparse_tie_after.since(&sparse_tie_before),
            Since::Changed(vec![0])
        );
        assert_eq!(
            sparse_tie_after.since(&sparse_tie_before),
            sparse_tie_after.view().since(sparse_tie_before.view())
        );
    }

    #[test]
    fn scrolled_view_since_falls_back_on_generation_screen_and_size_mismatch() {
        let mut screen = scrolling(14, 4);
        assert_eq!(
            answered(&mut screen, b"a0\r\na1\r\na2\r\na3\r\na4\r\na5\r\na6\r\na7"),
            b""
        );
        let before_clear = screen.scrolled_from(2, None).unwrap();
        assert_eq!(
            answered(
                &mut screen,
                b"\x1b[3Jb0\r\nb1\r\nb2\r\nb3\r\nb4\r\nb5\r\nb6\r\nb7"
            ),
            b""
        );
        let after_clear = screen.scrolled_from(3, Some(&before_clear)).unwrap();
        assert_ne!(after_clear.generation, before_clear.generation);
        assert_eq!(
            after_clear.since(&before_clear),
            after_clear.view().since(before_clear.view())
        );

        let before_resize = screen.scrolled_from(2, None).unwrap();
        let _ = screen.resize(size(10, 4)).unwrap();
        let smaller = screen.scrolled_from(2, None).unwrap();
        assert_eq!(smaller.since(&before_resize), Since::Whole);

        let _ = screen.resize(size(14, 4)).unwrap();
        let after_roundtrip = screen.scrolled_from(3, Some(&before_resize)).unwrap();
        assert_ne!(after_roundtrip.generation, before_resize.generation);
        assert_eq!(
            after_roundtrip.since(&before_resize),
            after_roundtrip.view().since(before_resize.view())
        );

        let mut other = scrolling(14, 4);
        assert_eq!(
            answered(&mut other, b"o0\r\no1\r\no2\r\no3\r\no4\r\no5\r\no6\r\no7"),
            b""
        );
        let foreign = other.scrolled_from(3, None).unwrap();
        assert_ne!(foreign.screen_id, after_roundtrip.screen_id);
        assert_eq!(
            foreign.since(&after_roundtrip),
            foreign.view().since(after_roundtrip.view())
        );
    }

    #[test]
    fn read_rows_reuses_fresh_kept_and_falls_back_when_absent_or_stale() {
        let mut screen = scrolling(12, 4);
        let payload = concat!(
            "sb0\r\n",
            "sb1\r\n",
            "plain-active\r\n",
            "\x1b[1;31;44mstyled\x1b[0m \x1b[48;5;200m  \x1b[0m\r\n",
            "12345678901中"
        );
        assert_eq!(answered(&mut screen, payload.as_bytes()), b"");
        let scrollback = screen.scrollback();
        assert!(scrollback >= 2);
        let total = scrollback + 4;
        let count = ReadRowsCount::new(u32::try_from(total).unwrap()).unwrap();

        assert!(screen.kept.is_none());
        let before_drawn = screen.read_rows(0, count).unwrap();
        assert_eq!(before_drawn.len(), total);

        let drawn = screen.drawn().unwrap().view().lines().to_vec();
        assert_eq!(
            screen.kept.as_ref().map(|kept| kept.epoch),
            Some(screen.epoch())
        );
        let while_fresh = screen.read_rows(0, count).unwrap();
        assert_eq!(while_fresh, before_drawn);
        let default_style = Style::default();
        for line in &while_fresh {
            assert!(
                line.cells().iter().all(|cell| cell.style == default_style),
                "read_rows must emit plain default styles"
            );
        }
        assert!(Arc::ptr_eq(&while_fresh[scrollback].cells, &drawn[0].cells));
        for (offset, expected) in drawn.iter().enumerate() {
            let actual = &while_fresh[scrollback + offset];
            assert_eq!(actual.ending(), expected.ending());
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }

        let scrolled = screen.scrolled(scrollback).unwrap().lines().to_vec();
        for (offset, expected) in scrolled.iter().take(scrollback).enumerate() {
            let actual = &while_fresh[offset];
            assert_eq!(actual.ending(), expected.ending());
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }

        assert_eq!(answered(&mut screen, b"\x1b[1;1HUPDATED"), b"");
        assert_ne!(
            screen.kept.as_ref().map(|kept| kept.epoch),
            Some(screen.epoch())
        );
        let while_stale = screen.read_rows(0, count).unwrap();
        let drawn_after_write = screen.drawn().unwrap().view().lines().to_vec();
        for (offset, expected) in drawn_after_write.iter().enumerate() {
            let actual = &while_stale[scrollback + offset];
            assert_eq!(actual.ending(), expected.ending());
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }

        assert_eq!(
            screen.kept.as_ref().map(|kept| kept.epoch),
            Some(screen.epoch())
        );
        assert_eq!(answered(&mut screen, b"\x1b[?1049halt-0\r\nalt-1"), b"");
        assert_ne!(
            screen.kept.as_ref().map(|kept| kept.epoch),
            Some(screen.epoch())
        );
        let alt_rows = screen.read_rows(0, ReadRowsCount::new(4).unwrap()).unwrap();
        let alt_drawn = screen.drawn().unwrap().view().lines().to_vec();
        assert_eq!(alt_rows.len(), alt_drawn.len());
        for (actual, expected) in alt_rows.iter().zip(&alt_drawn) {
            assert_eq!(actual.ending(), expected.ending());
            assert!(
                actual
                    .cells()
                    .iter()
                    .all(|cell| cell.style == default_style)
            );
            let actual_glyphs: Vec<&Glyph> = actual.cells().iter().map(|c| &c.glyph).collect();
            let expected_glyphs: Vec<&Glyph> = expected.cells().iter().map(|c| &c.glyph).collect();
            assert_eq!(actual_glyphs, expected_glyphs);
        }
    }

    #[test]
    fn styled_scrollback_short_circuits_match_viewport_reference() {
        let mut screen = scrolling(14, 5);
        let mut reference = scrolling(14, 5);
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let payload = format!(
            "\r\n\
             plain-row\r\n\
             \x1b[48;5;196m\x1b[K\x1b[0m\r\n\
             \x1b[48;2;10;20;30m\x1b[K\x1b[0m\r\n\
             \x1b[1;33;44m中\x1b[0m \x1b[48;2;5;6;7m  \x1b[0m\r\n\
             1234567890123中\r\n\
             \x1b[38;5;82me\u{0301} 👍🏽 {family}\x1b[0m\r\n\
             {family} e\u{0301}\r\n\
             active-0\r\n\
             active-1\r\n\
             active-2\r\n\
             active-3"
        );
        assert_eq!(answered(&mut screen, payload.as_bytes()), b"");
        assert_eq!(answered(&mut reference, payload.as_bytes()), b"");
        let _ = screen.drawn().unwrap();

        let scrollback = screen.scrollback();
        assert!(scrollback >= 8, "scrollback has {scrollback} rows");
        for back in 1..=scrollback {
            let actual = screen.scrolled_from(back, None).unwrap();
            let expected = viewport_scrolled_reference(&mut reference, back);
            assert_eq!(actual.view(), &expected, "mismatch at back={back}");
        }
    }
}

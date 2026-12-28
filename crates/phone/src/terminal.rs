use std::borrow::Cow;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, PoisonError};

pub use lune_domain::projects::layout::SIDE_MAX;
use lune_domain::projects::{Side, Size};
use lune_protocol::grapheme::Grapheme;
use lune_protocol::moonlight;
use lune_protocol::mux::v1 as mux;
use lune_protocol::row_shift::RowShift;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Code, Status};

use crate::api::{self, frames_request, hold_size_request, hold_size_response, show_request};
use crate::core::Rpc;
use crate::model::TerminalKey;
use crate::unanswered::{Refusals, Unanswered};

pub const SAID_HELD: usize = 256;

pub const SIZE_SAID_HELD: usize = 64;

pub const PASTED_BYTES_MAX: usize = 512 * 1024;

const FIRST_WORDS: usize = 2;

const HOLD_EVENTS_MAX: usize = 2;

const HOLD_TRANSITIONS_MAX: usize = HOLD_EVENTS_MAX + 1;

const NEXT_ATTEMPTS_MAX: usize = 2;

const _: () = assert!(FIRST_WORDS <= SAID_HELD);
const _: () = assert!(SIZE_SAID_HELD > 1);
const _: () = assert!(PASTED_BYTES_MAX < lune_protocol::CLIPBOARD_BYTES_MAX);
const _: () = assert!(SIDE_MAX < u16::MAX);
const _: () = assert!(HOLD_EVENTS_MAX == 2);
const _: () = assert!(HOLD_TRANSITIONS_MAX == HOLD_EVENTS_MAX + 1);
const _: () = assert!(NEXT_ATTEMPTS_MAX == 2);

const CLOSED: &str = "the phone closed this terminal";

const HELD: &str = "the view holds the sender of what it is shown";

#[uniffi::export]
#[must_use]
pub fn terminal_side_max() -> u16 {
    SIDE_MAX
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Object)]
#[uniffi::export(Eq, Hash)]
pub struct TerminalSize(Size);

#[uniffi::export]
impl TerminalSize {
    #[uniffi::constructor]
    pub fn new(columns: u16, rows: u16) -> Result<Arc<TerminalSize>, Unanswered> {
        TerminalSize::of(columns, rows).map(Arc::new)
    }

    #[must_use]
    pub fn columns(&self) -> u16 {
        self.0.columns.get()
    }

    #[must_use]
    pub fn rows(&self) -> u16 {
        self.0.rows.get()
    }
}

impl TerminalSize {
    pub fn of(columns: u16, rows: u16) -> Result<TerminalSize, Unanswered> {
        Size::of(columns.into(), rows.into())
            .map(TerminalSize)
            .map_err(|why| Unanswered::refused(format!("size: {why}")))
    }

    #[must_use]
    pub(crate) fn domain(self) -> Size {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a way a run is drawn apart from the rest, in any combination"
)]
pub struct Run {
    pub column: u16,
    pub width: u16,
    pub text: String,
    pub foreground: Rgb,
    pub background: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underlined: bool,
    pub struck: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Row {
    pub runs: Vec<Run>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    BlockHollow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Cursor {
    pub row: u16,
    pub column: u16,
    pub shape: CursorShape,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Grid {
    pub width: u16,
    pub rows: Vec<Row>,
    pub cursor: Option<Cursor>,
    pub scrolled_back: u32,
    pub scrollback: u32,
    pub foreground: Rgb,
    pub background: Rgb,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ChangedRow {
    pub index: u16,
    pub row: Row,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum GridScroll {
    Up { rows: u16 },
    Down { rows: u16 },
}

impl From<RowShift> for GridScroll {
    fn from(shift: RowShift) -> GridScroll {
        match shift {
            RowShift::Up(rows) => GridScroll::Up { rows: rows.get() },
            RowShift::Down(rows) => GridScroll::Down { rows: rows.get() },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct GridDelta {
    pub scroll: Option<GridScroll>,
    pub rows: Vec<ChangedRow>,
    pub cursor: Option<Cursor>,
    pub scrolled_back: u32,
    pub scrollback: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Framed {
    Shown { grid: Grid },
    Changed { delta: GridDelta },
    Closed,
    Lost { why: String },
    Refused { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum End {
    Closed,
    Lost { why: String },
    Refused { why: String },
}

impl End {
    fn unanswered(unanswered: Unanswered) -> End {
        match unanswered {
            Unanswered::Refused { why } => End::Refused {
                why: why.into_message(),
            },
            Unanswered::InDoubt { why } => End::Lost {
                why: why.into_message(),
            },
        }
    }

    fn of(status: &Status) -> End {
        End::unanswered(Unanswered::of(status, Refusals::Others))
    }

    fn unread(why: impl std::fmt::Display) -> End {
        End::unanswered(Unanswered::unread(why))
    }

    fn framed(&self) -> Framed {
        match self {
            End::Closed => Framed::Closed,
            End::Lost { why } => Framed::Lost { why: why.clone() },
            End::Refused { why } => Framed::Refused { why: why.clone() },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum KeyName {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
}

impl KeyName {
    fn named(self) -> mux::Named {
        match self {
            KeyName::Enter => mux::Named::Enter,
            KeyName::Tab => mux::Named::Tab,
            KeyName::Backspace => mux::Named::Backspace,
            KeyName::Escape => mux::Named::Escape,
            KeyName::Up => mux::Named::Up,
            KeyName::Down => mux::Named::Down,
            KeyName::Left => mux::Named::Left,
            KeyName::Right => mux::Named::Right,
        }
    }
}

struct Palette {
    foreground: Rgb,
    background: Rgb,
    ansi: [Rgb; 16],
}

const fn rgb(red: u8, green: u8, blue: u8) -> Rgb {
    Rgb { red, green, blue }
}

const fn rgb_of(moonlight::Rgb { red, green, blue }: moonlight::Rgb) -> Rgb {
    rgb(red, green, blue)
}

const fn same(one: Rgb, other: Rgb) -> bool {
    one.red == other.red && one.green == other.green && one.blue == other.blue
}

impl From<moonlight::Rgb> for Rgb {
    fn from(colour: moonlight::Rgb) -> Rgb {
        rgb_of(colour)
    }
}

const MOONLIGHT: Palette = Palette {
    foreground: rgb_of(moonlight::TEXT),
    background: rgb_of(moonlight::INK),
    ansi: [
        rgb_of(moonlight::LIFTED),
        rgb_of(moonlight::RED),
        rgb_of(moonlight::GREEN),
        rgb_of(moonlight::YELLOW),
        rgb_of(moonlight::BLUE),
        rgb_of(moonlight::MAUVE),
        rgb_of(moonlight::CYAN),
        rgb_of(moonlight::TEXT),
        rgb_of(moonlight::MUTE),
        rgb_of(moonlight::RED),
        rgb_of(moonlight::GREEN),
        rgb_of(moonlight::YELLOW),
        rgb_of(moonlight::BLUE),
        rgb_of(moonlight::MAUVE),
        rgb_of(moonlight::CYAN),
        rgb_of(moonlight::TEXT),
    ],
};

const _: () = assert!(!same(MOONLIGHT.foreground, MOONLIGHT.background));
const _: () = {
    let mut index = 0;
    while index < MOONLIGHT.ansi.len() {
        assert!(!same(MOONLIGHT.ansi[index], MOONLIGHT.background));
        index += 1;
    }
};

fn greeting() -> mux::Greeting {
    let mux_rgb = |Rgb { red, green, blue }: Rgb| mux::Rgb {
        red: red.into(),
        green: green.into(),
        blue: blue.into(),
    };
    let colours = mux::Colours {
        foreground: Some(mux_rgb(MOONLIGHT.foreground)),
        background: Some(mux_rgb(MOONLIGHT.background)),
    };
    mux::Greeting {
        colours: Some(colours),
        runs_in: None,
        scroll_frames: true,
    }
}

fn indexed(index: u8) -> Rgb {
    let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
    match index {
        0..=15 => MOONLIGHT.ansi[usize::from(index)],
        16..=231 => {
            let cube = index - 16;
            rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6))
        }
        232..=255 => {
            let grey = 8 + 10 * (index - 232);
            rgb(grey, grey, grey)
        }
    }
}

fn colour(colour: Option<&mux::Colour>) -> Result<Option<Rgb>, String> {
    let Some(colour) = colour else {
        return Ok(None);
    };
    let byte = |value: u32| u8::try_from(value).ok();
    let read = match colour.is.as_ref().ok_or("a colour is none")? {
        mux::colour::Is::Palette(index) => byte(*index).map(indexed),
        mux::colour::Is::Rgb(given) => match (byte(given.red), byte(given.green), byte(given.blue))
        {
            (Some(red), Some(green), Some(blue)) => Some(rgb(red, green, blue)),
            _ => None,
        },
    };
    read.map(Some)
        .ok_or_else(|| format!("the colour {colour:?} is of none a terminal has"))
}

fn halfway(from: Rgb, to: Rgb) -> Rgb {
    let mid = u8::midpoint;
    rgb(
        mid(from.red, to.red),
        mid(from.green, to.green),
        mid(from.blue, to.blue),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a way a run is drawn apart from the rest, in any combination"
)]
struct Look {
    foreground: Rgb,
    background: Option<Rgb>,
    bold: bool,
    italic: bool,
    underlined: bool,
    struck: bool,
}

impl Look {
    fn of(style: Option<&mux::Style>) -> Result<Look, String> {
        let Some(style) = style else {
            let plain = Look {
                foreground: MOONLIGHT.foreground,
                background: None,
                bold: false,
                italic: false,
                underlined: false,
                struck: false,
            };
            return Ok(plain);
        };
        let mut foreground = colour(style.foreground.as_ref())?.unwrap_or(MOONLIGHT.foreground);
        let mut background = colour(style.background.as_ref())?;
        if style.inverse {
            (foreground, background) =
                (background.unwrap_or(MOONLIGHT.background), Some(foreground));
        }
        let behind = background.unwrap_or(MOONLIGHT.background);
        if style.faint {
            foreground = halfway(foreground, behind);
        }
        if style.invisible {
            foreground = behind;
        }
        let underlined = !matches!(
            mux::Underline::try_from(style.underline),
            Ok(mux::Underline::None | mux::Underline::Unspecified) | Err(_)
        );
        Ok(Look {
            foreground,
            background,
            bold: style.bold,
            italic: style.italic,
            underlined,
            struck: style.strikethrough,
        })
    }

    fn draws(self, text: &str) -> bool {
        self.background.is_some()
            || self.underlined
            || self.struck
            || text.chars().any(|it| it != ' ')
    }
}

struct Open {
    look: Look,
    column: u16,
    text: String,
    width: u16,
}

impl Open {
    fn run(self) -> Option<Run> {
        let Open {
            look,
            column,
            text,
            width,
        } = self;
        if !look.draws(&text) {
            return None;
        }
        let Look {
            foreground,
            background,
            bold,
            italic,
            underlined,
            struck,
        } = look;
        Some(Run {
            column,
            width,
            text,
            foreground,
            background,
            bold,
            italic,
            underlined,
            struck,
        })
    }
}

fn row(line: mux::Line, width: u16) -> Result<Row, String> {
    assert!(width > 0);
    assert!(width <= SIDE_MAX);
    let ending = mux::Ending::try_from(line.ending).unwrap_or(mux::Ending::Unspecified);
    let blank_end = match ending {
        mux::Ending::Here | mux::Ending::Wraps => 0,
        mux::Ending::WrapsWide => 1,
        mux::Ending::Unspecified => {
            return Err("a row of a frame does not say how it ends".to_owned());
        }
    };
    let mut runs: Vec<Run> = Vec::new();
    let mut open: Option<Open> = None;
    let mut column: u16 = 0;
    let mut said = String::with_capacity(usize::from(width));
    for glyph in line.glyphs {
        let look = Look::of(glyph.style.as_ref())?;
        let (text, glyph_width) = match glyph.shows.ok_or("a glyph shows nothing")? {
            mux::glyph::Shows::Blank(mux::Blank {}) => (Cow::Borrowed(" "), 1),
            mux::glyph::Shows::Narrow(mux::Narrow { grapheme: given }) => (
                Cow::Owned(
                    Grapheme::new(given)
                        .map_err(|error| error.to_string())?
                        .into_string(),
                ),
                1,
            ),
            mux::glyph::Shows::Wide(mux::Wide { grapheme: given }) => (
                Cow::Owned(
                    Grapheme::new(given)
                        .map_err(|error| error.to_string())?
                        .into_string(),
                ),
                2,
            ),
        };
        let past = column
            .checked_add(glyph_width)
            .filter(|past| *past <= width);
        let past = past.ok_or_else(|| format!("a row of {width} columns has glyphs past it"))?;
        said.push_str(&text);
        match &mut open {
            Some(held) if glyph_width == 1 && held.look == look => {
                held.text.push_str(&text);
                held.width += 1;
            }
            _ => {
                runs.extend(open.take().and_then(Open::run));
                open = Some(Open {
                    look,
                    column,
                    text: text.into_owned(),
                    width: glyph_width,
                });
            }
        }
        if glyph_width == 2 {
            runs.extend(open.take().and_then(Open::run));
        }
        column = past;
    }
    runs.extend(open.take().and_then(Open::run));
    if column + blank_end != width {
        return Err(format!(
            "a row of {width} columns has glyphs of {}",
            column + blank_end
        ));
    }
    let mut drawn_to: u16 = 0;
    for run in &runs {
        assert!(
            drawn_to <= run.column,
            "a row's runs go left to right, apart: {runs:?}"
        );
        drawn_to = run.column + run.width;
    }
    assert!(
        drawn_to <= width,
        "a row's runs end inside its {width} columns: {runs:?}"
    );
    let text = match said.trim_end_matches(' ').len() {
        0 => String::new(),
        trimmed => {
            said.truncate(trimmed);
            said
        }
    };
    Ok(Row { runs, text })
}

struct ChangedRows {
    dirty: Vec<bool>,
    painted: Vec<(usize, Row)>,
}

fn changed_rows(rows: Vec<mux::Row>, size: Size) -> Result<ChangedRows, String> {
    let (width, height) = size.get();
    let mut dirty = vec![false; usize::from(height)];
    let mut painted = Vec::with_capacity(rows.len().min(dirty.len()));
    for mux::Row { index, line } in rows {
        let at = usize::try_from(index).ok().filter(|at| *at < dirty.len());
        let at = at.ok_or_else(|| format!("a frame has no row {index}"))?;
        if std::mem::replace(&mut dirty[at], true) {
            return Err(format!("a frame changes row {index} twice"));
        }
        painted.push((at, row(line.ok_or("a row of a frame has no line")?, width)?));
    }
    Ok(ChangedRows { dirty, painted })
}

fn frame_size(size: Option<mux::Size>) -> Result<Size, String> {
    let size = size.ok_or("a frame has no size")?;
    let columns = Side::of("columns", size.columns)
        .map_err(|_| format!("a frame's columns are {}", size.columns))?;
    let rows =
        Side::of("rows", size.rows).map_err(|_| format!("a frame's rows are {}", size.rows))?;
    Ok(Size { columns, rows })
}

fn shown_size(grid: &Grid) -> Size {
    let rows = u32::try_from(grid.rows.len()).expect("a grid has at most SIDE_MAX rows");
    Size::of(u32::from(grid.width), rows).expect("a shown grid has a valid size")
}

enum Pending {
    None,
    Whole,
    Changed {
        shift: Option<RowShift>,
        dirty: Vec<bool>,
    },
}

enum CombinedShift {
    Kept(Option<RowShift>),
    Whole,
}

fn combine_shift(prior: Option<RowShift>, shift: RowShift, rows: NonZeroU16) -> CombinedShift {
    let combined = prior.map_or(0, RowShift::by) + shift.by();
    let Some(magnitude) = u16::try_from(combined.unsigned_abs())
        .ok()
        .filter(|count| *count < rows.get())
    else {
        return CombinedShift::Whole;
    };
    match NonZeroU16::new(magnitude) {
        None => CombinedShift::Kept(None),
        Some(count) if combined > 0 => CombinedShift::Kept(Some(RowShift::Up(count))),
        Some(count) => CombinedShift::Kept(Some(RowShift::Down(count))),
    }
}

struct Shown {
    grid: Grid,
    pending: Pending,
}

enum Seen {
    Opening,
    Shown(Shown),
    Ended(End),
}

struct Painter {
    terminal: mux::TerminalKey,
}

impl Painter {
    fn new(terminal: mux::TerminalKey) -> Painter {
        Painter { terminal }
    }

    fn painted(&self, seen: &mut Seen, frame: mux::Frame) -> Result<bool, String> {
        if let Seen::Ended(_) = seen {
            return Ok(false);
        }
        if frame.terminal.as_ref() != Some(&self.terminal) {
            return Err(format!(
                "a frame is of {:?}, which the phone does not show",
                frame.terminal
            ));
        }
        let size = frame_size(frame.size)?;
        let (width, height) = size.get();
        let (scrolled_back, scrollback) = (frame.scrolled_back, frame.scrollback);
        if scrolled_back > scrollback {
            return Err(format!(
                "a frame is {scrolled_back} lines back of the {scrollback} it keeps"
            ));
        }
        let cursor = frame
            .cursor
            .map(|cursor| cursor_of(&cursor, size))
            .transpose()?;
        match frame.rows.ok_or("a frame has no rows")? {
            mux::frame::Rows::Whole(mux::Whole { lines }) => {
                if lines.len() != usize::from(height) {
                    return Err(format!("a frame of {height} rows has {}", lines.len()));
                }
                let rows = lines.into_iter().map(|line| row(line, width));
                let rows = rows.collect::<Result<_, _>>()?;
                let (foreground, background) = (MOONLIGHT.foreground, MOONLIGHT.background);
                let grid = Grid {
                    width,
                    rows,
                    cursor,
                    scrolled_back,
                    scrollback,
                    foreground,
                    background,
                };
                *seen = Seen::Shown(Shown {
                    grid,
                    pending: Pending::Whole,
                });
            }
            mux::frame::Rows::Changed(mux::Changed { rows }) => {
                let shown = match seen {
                    Seen::Shown(shown) if shown_size(&shown.grid) == size => shown,
                    Seen::Opening | Seen::Shown(_) | Seen::Ended(_) => {
                        return Err(format!(
                            "a frame changes rows of a {width}x{height} screen the phone has not seen whole"
                        ));
                    }
                };
                let ChangedRows {
                    dirty: changed,
                    painted,
                } = changed_rows(rows, size)?;
                match &mut shown.pending {
                    Pending::Whole => {
                        for (at, row) in painted {
                            shown.grid.rows[at] = row;
                        }
                    }
                    Pending::None => {
                        for (at, row) in painted {
                            shown.grid.rows[at] = row;
                        }
                        shown.pending = Pending::Changed {
                            shift: None,
                            dirty: changed,
                        };
                    }
                    Pending::Changed { dirty, .. } => {
                        assert_eq!(dirty.len(), shown.grid.rows.len());
                        for (at, row) in painted {
                            shown.grid.rows[at] = row;
                            dirty[at] = true;
                        }
                    }
                }
                (
                    shown.grid.cursor,
                    shown.grid.scrolled_back,
                    shown.grid.scrollback,
                ) = (cursor, scrolled_back, scrollback);
            }
            mux::frame::Rows::Scrolled(mux::Scrolled { by, rows }) => {
                let shown = match seen {
                    Seen::Shown(shown) if shown_size(&shown.grid) == size => shown,
                    Seen::Opening | Seen::Shown(_) | Seen::Ended(_) => {
                        return Err(format!(
                            "a frame scrolls rows of a {width}x{height} screen the phone has not seen whole"
                        ));
                    }
                };
                let shift =
                    RowShift::within(by, size.rows.cells()).map_err(|error| error.to_string())?;
                let ChangedRows {
                    dirty: changed,
                    painted,
                } = changed_rows(rows, size)?;
                shift
                    .said_by(painted.iter().map(|(at, _)| *at), usize::from(height))
                    .map_err(|error| error.to_string())?;
                shift.rotate(&mut shown.grid.rows);
                match &mut shown.pending {
                    Pending::Whole => {
                        for (at, row) in painted {
                            shown.grid.rows[at] = row;
                        }
                    }
                    Pending::None => {
                        for (at, row) in painted {
                            shown.grid.rows[at] = row;
                        }
                        shown.pending = Pending::Changed {
                            shift: Some(shift),
                            dirty: changed,
                        };
                    }
                    Pending::Changed {
                        shift: prior,
                        dirty,
                    } => match combine_shift(*prior, shift, size.rows.cells()) {
                        CombinedShift::Whole => {
                            for (at, row) in painted {
                                shown.grid.rows[at] = row;
                            }
                            shown.pending = Pending::Whole;
                        }
                        CombinedShift::Kept(combined) => {
                            assert_eq!(dirty.len(), shown.grid.rows.len());
                            *prior = combined;
                            shift.rotate(dirty);
                            for (at, row) in painted {
                                shown.grid.rows[at] = row;
                                dirty[at] = true;
                            }
                        }
                    },
                }
                (
                    shown.grid.cursor,
                    shown.grid.scrolled_back,
                    shown.grid.scrollback,
                ) = (cursor, scrolled_back, scrollback);
            }
        }
        Ok(true)
    }
}

fn cursor_of(cursor: &mux::Cursor, size: Size) -> Result<Cursor, String> {
    let (width, height) = size.get();
    let off = || {
        format!(
            "the cursor is off the frame, at {}:{}",
            cursor.row, cursor.column
        )
    };
    let row = u16::try_from(cursor.row)
        .ok()
        .filter(|row| *row < height)
        .ok_or_else(off)?;
    let column = u16::try_from(cursor.column)
        .ok()
        .filter(|column| *column < width)
        .ok_or_else(off)?;
    let shape = match mux::CursorShape::try_from(cursor.shape) {
        Ok(mux::CursorShape::Bar) => CursorShape::Bar,
        Ok(mux::CursorShape::Underline) => CursorShape::Underline,
        Ok(mux::CursorShape::BlockHollow) => CursorShape::BlockHollow,
        Ok(mux::CursorShape::Block | mux::CursorShape::Unspecified) | Err(_) => CursorShape::Block,
    };
    Ok(Cursor { row, column, shape })
}

fn modifiers(ctrl: bool, shift: bool) -> mux::Modifiers {
    mux::Modifiers {
        shift,
        alt: false,
        ctrl,
        super_key: false,
    }
}

fn key(named: mux::Named, ctrl: bool) -> mux::typed::Event {
    mux::typed::Event::Key(mux::Key {
        press: mux::Press::Down.into(),
        modifiers: Some(modifiers(ctrl, false)),
        key: Some(mux::key::Key::Named(named.into())),
        text: String::new(),
    })
}

fn paste(text: &str) -> Result<mux::typed::Event, String> {
    if text.is_empty() {
        return Err("there is no text to paste".to_owned());
    }
    if text.len() > PASTED_BYTES_MAX {
        return Err(format!(
            "the phone pastes {PASTED_BYTES_MAX} bytes at most, not {}",
            text.len()
        ));
    }
    Ok(mux::typed::Event::Paste(mux::Paste {
        text: text.to_owned(),
    }))
}

fn keystroke(text: &str, ctrl: bool) -> Result<Option<mux::typed::Event>, String> {
    let mut characters = text.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        if text.is_empty() {
            return Ok(None);
        }
        if ctrl {
            return Err(format!(
                "ctrl goes with one key, not the {} characters of {text:?}",
                text.chars().count()
            ));
        }
        return paste(text).map(Some);
    };
    match character {
        '\n' | '\r' => return Ok(Some(key(mux::Named::Enter, ctrl))),
        '\t' => return Ok(Some(key(mux::Named::Tab, ctrl))),
        character if character.is_control() => {
            return Err(format!("{character:?} is no key the phone types"));
        }
        _ => {}
    }
    let mut lower = character.to_lowercase();
    let unshifted = match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => character,
    };
    Ok(Some(mux::typed::Event::Key(mux::Key {
        press: mux::Press::Down.into(),
        modifiers: Some(modifiers(ctrl, unshifted != character)),
        key: Some(mux::key::Key::Character(unshifted.into())),
        text: character.to_string(),
    })))
}

fn shown(tell: &watch::Sender<Seen>, painter: &Painter, frame: mux::Frame) -> Result<(), String> {
    let mut unread = Ok(());
    tell.send_if_modified(|seen| {
        painter.painted(seen, frame).unwrap_or_else(|why| {
            unread = Err(why);
            false
        })
    });
    unread
}

fn ended(tell: &watch::Sender<Seen>, end: End) {
    tell.send_if_modified(|seen| {
        if let Seen::Ended(_) = seen {
            return false;
        }
        *seen = Seen::Ended(end);
        true
    });
}

async fn read(
    rpc: Rpc,
    painter: Painter,
    words: mpsc::Receiver<api::FramesRequest>,
    tell: &watch::Sender<Seen>,
) -> End {
    let opened = rpc
        .unary(Refusals::Others, |mut daemon| async move {
            daemon.frames(ReceiverStream::new(words)).await
        })
        .await;
    let mut frames = match opened {
        Ok(frames) => frames,
        Err(unanswered) => return End::unanswered(unanswered),
    };
    loop {
        let event = match frames.message().await {
            Ok(Some(mux::ToViewer { event: Some(event) })) => event,
            Ok(Some(mux::ToViewer { event: None })) => {
                return End::unread("a word of the frames says nothing");
            }
            Ok(None) => {
                return End::Lost {
                    why: "luned ended the terminal's frames".to_owned(),
                };
            }
            Err(status) => return End::of(&status),
        };
        match event {
            mux::to_viewer::Event::Frame(frame) => {
                if let Err(why) = shown(tell, &painter, frame) {
                    return End::unread(why);
                }
            }
            mux::to_viewer::Event::Closed(mux::Closed { terminal }) => {
                if terminal.as_ref() == Some(&painter.terminal) {
                    return End::Closed;
                }
                return End::unread(format!(
                    "{terminal:?} closed, which the phone does not show"
                ));
            }
            mux::to_viewer::Event::Refused(mux::Refused { reason }) => {
                return End::Refused { why: reason };
            }
            mux::to_viewer::Event::Copied(_) => {}
        }
    }
}

#[derive(uniffi::Object)]
pub struct TerminalView {
    terminal: mux::TerminalKey,
    says: mpsc::Sender<api::FramesRequest>,
    tell: Arc<watch::Sender<Seen>>,
    seen: tokio::sync::Mutex<watch::Receiver<Seen>>,
    reading: JoinHandle<()>,
}

fn word(event: mux::from_viewer::Event) -> api::FramesRequest {
    let from_viewer = mux::FromViewer { event: Some(event) };
    api::FramesRequest {
        event: Some(frames_request::Event::Said(from_viewer)),
    }
}

impl TerminalView {
    pub(crate) fn open(
        rpc: Rpc,
        handle: &Handle,
        on: Option<api::On>,
        key: &TerminalKey,
    ) -> Arc<TerminalView> {
        let api::TerminalKey { id, made_at } = key.to_api();
        let terminal = mux::TerminalKey { id, made_at };
        let (says, heard) = mpsc::channel(SAID_HELD);
        let hello = frames_request::Hello {
            on,
            greeting: Some(greeting()),
        };
        let hello = api::FramesRequest {
            event: Some(frames_request::Event::Hello(hello)),
        };
        let showing = mux::Showing {
            terminals: vec![terminal],
        };
        let first: [api::FramesRequest; FIRST_WORDS] =
            [hello, word(mux::from_viewer::Event::Showing(showing))];
        for first_word in first {
            says.try_send(first_word)
                .expect("the first words fit before any other is said");
        }
        let painter = Painter::new(terminal);
        let (tell, seen) = watch::channel(Seen::Opening);
        let tell = Arc::new(tell);
        let telling = Arc::clone(&tell);
        let reading = handle.spawn(async move {
            let end = read(rpc, painter, heard, &telling).await;
            ended(&telling, end);
        });
        let seen = tokio::sync::Mutex::new(seen);
        Arc::new(TerminalView {
            terminal,
            says,
            tell,
            seen,
            reading,
        })
    }

    fn say(&self, event: mux::typed::Event) -> Result<(), Unanswered> {
        if let Seen::Ended(_) = *self.tell.borrow() {
            return Err(Unanswered::refused("the terminal is shown no more"));
        }
        let typed = mux::Typed {
            terminal: Some(self.terminal),
            event: Some(event),
        };
        match self
            .says
            .try_send(word(mux::from_viewer::Event::Typed(typed)))
        {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(Unanswered::refused(format!(
                "{SAID_HELD} words to luned wait already"
            ))),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(Unanswered::refused("the terminal is shown no more"))
            }
        }
    }
}

fn take_framed(seen: &mut Seen) -> Option<Framed> {
    match seen {
        Seen::Opening => None,
        Seen::Ended(end) => Some(end.framed()),
        Seen::Shown(shown) => match std::mem::replace(&mut shown.pending, Pending::None) {
            Pending::None => None,
            Pending::Whole => Some(Framed::Shown {
                grid: shown.grid.clone(),
            }),
            Pending::Changed { shift, dirty } => {
                assert_eq!(dirty.len(), shown.grid.rows.len());
                assert!(shown.grid.scrolled_back <= shown.grid.scrollback);
                let dirty_count = dirty.iter().filter(|is_dirty| **is_dirty).count();
                let mut rows = Vec::with_capacity(dirty_count);
                for (index, is_dirty) in dirty.into_iter().enumerate() {
                    if is_dirty {
                        let row_index =
                            u16::try_from(index).expect("a grid has at most SIDE_MAX rows");
                        rows.push(ChangedRow {
                            index: row_index,
                            row: shown.grid.rows[index].clone(),
                        });
                    }
                }
                assert_eq!(rows.len(), dirty_count);
                if let Some(shift) = shift {
                    assert!(shift.count() < shown.grid.rows.len());
                    assert!(
                        shift
                            .said_by(
                                rows.iter().map(|changed| usize::from(changed.index)),
                                shown.grid.rows.len(),
                            )
                            .is_ok()
                    );
                }
                let scroll = shift
                    .filter(|_| dirty_count < shown.grid.rows.len())
                    .map(GridScroll::from);
                Some(Framed::Changed {
                    delta: GridDelta {
                        scroll,
                        rows,
                        cursor: shown.grid.cursor,
                        scrolled_back: shown.grid.scrolled_back,
                        scrollback: shown.grid.scrollback,
                    },
                })
            }
        },
    }
}

#[uniffi::export]
impl TerminalView {
    pub async fn next(&self) -> Framed {
        let mut seen = self.seen.lock().await;
        for _ in 0..NEXT_ATTEMPTS_MAX {
            seen.mark_unchanged();
            let mut framed = None;
            self.tell.send_if_modified(|current| {
                framed = take_framed(current);
                false
            });
            if let Some(framed) = framed {
                return framed;
            }
            seen.changed().await.expect(HELD);
        }
        unreachable!("a watch wakeup only fires when a frame or end is pending")
    }

    pub fn typed(&self, text: &str, ctrl: bool) -> Result<(), Unanswered> {
        match keystroke(text, ctrl).map_err(Unanswered::refused)? {
            Some(event) => self.say(event),
            None => Ok(()),
        }
    }

    pub fn pasted(&self, text: &str) -> Result<(), Unanswered> {
        self.say(paste(text).map_err(Unanswered::refused)?)
    }

    pub fn pressed(&self, key: KeyName, ctrl: bool) -> Result<(), Unanswered> {
        self.say(self::key(key.named(), ctrl))
    }

    pub fn scroll(&self, back: i32) -> Result<(), Unanswered> {
        self.say(mux::typed::Event::Scroll(mux::Scroll { back }))
    }

    pub fn close(&self) {
        self.reading.abort();
        ended(
            &self.tell,
            End::Lost {
                why: CLOSED.to_owned(),
            },
        );
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HoldEnd {
    TakenBack,
    Closed,
    Unsupported,
    Released,
    Lost { why: String },
    Refused { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HoldStart {
    Held,
    Ended { end: HoldEnd },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HoldResize {
    Sent,
    Ended,
}

impl HoldEnd {
    fn unanswered(unanswered: Unanswered) -> HoldEnd {
        match unanswered {
            Unanswered::Refused { why } => HoldEnd::Refused {
                why: why.into_message(),
            },
            Unanswered::InDoubt { why } => HoldEnd::Lost {
                why: why.into_message(),
            },
        }
    }

    fn of(status: &Status) -> HoldEnd {
        if status.code() == Code::Unimplemented {
            return HoldEnd::Unsupported;
        }
        HoldEnd::unanswered(Unanswered::of(status, Refusals::Others))
    }

    fn unread(why: impl std::fmt::Display) -> HoldEnd {
        HoldEnd::unanswered(Unanswered::unread(why))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HoldSeen {
    Opening,
    Held,
    Ended(HoldEnd),
}

fn api_size(size: Size) -> show_request::Size {
    let (columns, rows) = size.get();
    show_request::Size {
        columns: columns.into(),
        rows: rows.into(),
    }
}

fn hold_ended(tell: &watch::Sender<HoldSeen>, end: HoldEnd) {
    tell.send_if_modified(|seen| {
        if let HoldSeen::Ended(_) = seen {
            return false;
        }
        *seen = HoldSeen::Ended(end);
        true
    });
}

async fn read_hold(
    rpc: Rpc,
    words: mpsc::Receiver<api::HoldSizeRequest>,
    tell: &watch::Sender<HoldSeen>,
) -> HoldEnd {
    let opened = rpc
        .unary_or_unimplemented(Refusals::Others, |mut daemon| async move {
            daemon.hold_size(ReceiverStream::new(words)).await
        })
        .await;
    let mut responses = match opened {
        Ok(Some(responses)) => responses,
        Ok(None) => return HoldEnd::Unsupported,
        Err(unanswered) => return HoldEnd::unanswered(unanswered),
    };
    for _ in 0..HOLD_EVENTS_MAX {
        let event = match responses.message().await {
            Ok(Some(api::HoldSizeResponse { event: Some(event) })) => event,
            Ok(Some(api::HoldSizeResponse { event: None })) => {
                return HoldEnd::unread("a word of the size hold says nothing");
            }
            Ok(None) => {
                return HoldEnd::Lost {
                    why: "luned ended the terminal's size hold".to_owned(),
                };
            }
            Err(status) => return HoldEnd::of(&status),
        };
        match event {
            hold_size_response::Event::Held(()) => {
                let mut confirmed = false;
                tell.send_if_modified(|seen| {
                    if matches!(seen, HoldSeen::Opening) {
                        *seen = HoldSeen::Held;
                        confirmed = true;
                        true
                    } else {
                        false
                    }
                });
                if !confirmed {
                    return HoldEnd::unread("luned confirmed the size hold twice");
                }
            }
            hold_size_response::Event::TakenBack(()) => return HoldEnd::TakenBack,
            hold_size_response::Event::Closed(()) => return HoldEnd::Closed,
        }
    }
    HoldEnd::unread("luned sent more words than a size hold allows")
}

struct ActiveHold {
    says: mpsc::Sender<api::HoldSizeRequest>,
    last: Size,
}

#[derive(uniffi::Object)]
pub struct SizeHold {
    active: Arc<Mutex<Option<ActiveHold>>>,
    tell: Arc<watch::Sender<HoldSeen>>,
    seen: tokio::sync::Mutex<watch::Receiver<HoldSeen>>,
    reading: JoinHandle<()>,
}

impl SizeHold {
    pub(crate) fn open(
        rpc: Rpc,
        handle: &Handle,
        on: Option<api::On>,
        key: &TerminalKey,
        size: Size,
    ) -> Arc<SizeHold> {
        let (says, heard) = mpsc::channel(SIZE_SAID_HELD);
        let hello = hold_size_request::Hello {
            on,
            terminal: Some(key.to_api()),
            size: Some(api_size(size)),
        };
        let first = api::HoldSizeRequest {
            event: Some(hold_size_request::Event::Hello(hello)),
        };
        says.try_send(first)
            .expect("the first word fits before any other is said");
        let active = Arc::new(Mutex::new(Some(ActiveHold { says, last: size })));
        let active_reading = Arc::clone(&active);
        let (tell, seen) = watch::channel(HoldSeen::Opening);
        let tell = Arc::new(tell);
        let telling = Arc::clone(&tell);
        let reading = handle.spawn(async move {
            let end = read_hold(rpc, heard, &telling).await;
            let _ = active_reading
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            hold_ended(&telling, end);
        });
        Arc::new(SizeHold {
            active,
            tell,
            seen: tokio::sync::Mutex::new(seen),
            reading,
        })
    }
}

#[uniffi::export]
impl SizeHold {
    pub async fn started(&self) -> HoldStart {
        let mut seen = self.seen.lock().await;
        for _ in 0..HOLD_TRANSITIONS_MAX {
            {
                let now = seen.borrow_and_update();
                match &*now {
                    HoldSeen::Opening => {}
                    HoldSeen::Held => return HoldStart::Held,
                    HoldSeen::Ended(end) => return HoldStart::Ended { end: end.clone() },
                }
            }
            seen.changed().await.expect(HELD);
        }
        unreachable!("HoldSeen leaves Opening in one transition")
    }

    pub async fn ended(&self) -> HoldEnd {
        let mut seen = self.seen.lock().await;
        for _ in 0..HOLD_TRANSITIONS_MAX {
            {
                let now = seen.borrow_and_update();
                if let HoldSeen::Ended(end) = &*now {
                    return end.clone();
                }
            }
            seen.changed().await.expect(HELD);
        }
        unreachable!("HoldSeen reaches Ended in at most two transitions")
    }

    pub fn resize(&self, size: &TerminalSize) -> Result<HoldResize, Unanswered> {
        if let HoldSeen::Ended(_) = *self.tell.borrow() {
            return Ok(HoldResize::Ended);
        }
        let size = size.domain();
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(active) = active.as_mut() else {
            return Ok(HoldResize::Ended);
        };
        if active.last == size {
            return Ok(HoldResize::Sent);
        }
        let word = api::HoldSizeRequest {
            event: Some(hold_size_request::Event::Size(api_size(size))),
        };
        match active.says.try_send(word) {
            Ok(()) => {
                active.last = size;
                Ok(HoldResize::Sent)
            }
            Err(mpsc::error::TrySendError::Full(_)) => Err(Unanswered::refused(format!(
                "{SIZE_SAID_HELD} sizes to luned wait already"
            ))),
            Err(mpsc::error::TrySendError::Closed(_)) => Ok(HoldResize::Ended),
        }
    }

    pub fn release(&self) {
        let _ = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.reading.abort();
        hold_ended(&self.tell, HoldEnd::Released);
    }
}

impl Drop for SizeHold {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Screen {
        painter: Painter,
        seen: Seen,
    }

    impl Screen {
        fn new() -> Screen {
            Screen {
                painter: Painter::new(key_of()),
                seen: Seen::Opening,
            }
        }

        fn apply(&mut self, frame: mux::Frame) -> Result<Grid, String> {
            assert!(
                self.painter.painted(&mut self.seen, frame)?,
                "a frame before the end draws"
            );
            Ok(self.grid())
        }

        fn grid(&self) -> Grid {
            match &self.seen {
                Seen::Shown(shown) => shown.grid.clone(),
                Seen::Opening | Seen::Ended(_) => panic!("the screen shows no grid"),
            }
        }
    }

    fn key_of() -> mux::TerminalKey {
        mux::TerminalKey {
            id: 2,
            made_at: Some(prost_types::Timestamp {
                seconds: 60,
                nanos: 0,
            }),
        }
    }

    fn narrow(grapheme: &str) -> mux::Glyph {
        let shows = mux::glyph::Shows::Narrow(mux::Narrow {
            grapheme: grapheme.to_owned(),
        });
        mux::Glyph {
            shows: Some(shows),
            style: None,
        }
    }

    fn wide(grapheme: &str) -> mux::Glyph {
        let shows = mux::glyph::Shows::Wide(mux::Wide {
            grapheme: grapheme.to_owned(),
        });
        mux::Glyph {
            shows: Some(shows),
            style: None,
        }
    }

    fn blank() -> mux::Glyph {
        mux::Glyph {
            shows: Some(mux::glyph::Shows::Blank(mux::Blank {})),
            style: None,
        }
    }

    fn styled(glyph: mux::Glyph, style: mux::Style) -> mux::Glyph {
        mux::Glyph {
            style: Some(style),
            ..glyph
        }
    }

    fn line(glyphs: Vec<mux::Glyph>) -> mux::Line {
        mux::Line {
            glyphs,
            ending: mux::Ending::Here.into(),
        }
    }

    fn whole(columns: u32, lines: Vec<mux::Line>) -> mux::Frame {
        let rows = u32::try_from(lines.len()).unwrap();
        mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size { columns, rows }),
            rows: Some(mux::frame::Rows::Whole(mux::Whole { lines })),
            ..mux::Frame::default()
        }
    }

    fn changed(columns: u32, rows: u32, changed: Vec<(u32, mux::Line)>) -> mux::Frame {
        let rows_said = changed.into_iter().map(|(index, line)| mux::Row {
            index,
            line: Some(line),
        });
        mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size { columns, rows }),
            rows: Some(mux::frame::Rows::Changed(mux::Changed {
                rows: rows_said.collect(),
            })),
            ..mux::Frame::default()
        }
    }

    fn texts<'a>(grid: &'a Grid) -> Vec<Vec<(u16, &'a str)>> {
        let run = |run: &'a Run| (run.column, run.text.as_str());
        grid.rows
            .iter()
            .map(|row| row.runs.iter().map(run).collect())
            .collect()
    }

    fn palette_colour(index: u32) -> mux::Colour {
        mux::Colour {
            is: Some(mux::colour::Is::Palette(index)),
        }
    }

    #[test]
    fn a_row_is_drawn_in_runs_of_one_look_with_a_wide_glyph_alone_and_blank_ends_left_out() {
        let mut screen = Screen::new();
        let red = mux::Style {
            foreground: Some(palette_colour(1)),
            ..mux::Style::default()
        };
        let glyphs = vec![
            narrow("l"),
            narrow("s"),
            blank(),
            styled(narrow("x"), red),
            wide("日"),
            narrow("y"),
            blank(),
            blank(),
        ];
        let grid = screen
            .apply(whole(9, vec![line(glyphs), line(vec![blank(); 9])]))
            .unwrap();
        assert_eq!(
            texts(&grid),
            vec![vec![(0, "ls "), (3, "x"), (4, "日"), (6, "y  ")], vec![]]
        );
        let runs = &grid.rows[0].runs;
        assert_eq!((runs[2].width, runs[3].width), (2, 3));
        assert_eq!(runs[1].foreground, MOONLIGHT.ansi[1]);
        assert_eq!(
            runs[0].foreground, MOONLIGHT.foreground,
            "a glyph of no colour is in the palette's"
        );
        assert_eq!(
            (grid.foreground, grid.background),
            (MOONLIGHT.foreground, MOONLIGHT.background)
        );
    }

    #[test]
    fn a_row_reads_as_its_text_with_blanks_between_and_none_after() {
        let mut screen = Screen::new();
        let marked = mux::Style {
            background: Some(palette_colour(4)),
            ..mux::Style::default()
        };
        let glyphs = vec![
            blank(),
            narrow("l"),
            narrow("s"),
            blank(),
            blank(),
            wide("日"),
            narrow("y"),
            styled(blank(), marked),
            blank(),
        ];
        let grid = screen
            .apply(whole(10, vec![line(glyphs), line(vec![blank(); 10])]))
            .unwrap();
        let text: Vec<&str> = grid.rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(text, vec![" ls  日y", ""]);
        assert_eq!(
            grid.rows[0].runs.last().map(|run| run.text.as_str()),
            Some(" "),
            "a marked blank is drawn, yet read as nothing at the row's end"
        );
    }

    #[test]
    fn a_changed_frame_redraws_only_its_rows_of_the_screen_seen_whole_before() {
        let mut screen = Screen::new();
        let unseen = screen.apply(changed(1, 2, vec![(0, line(vec![narrow("a")]))]));
        assert!(unseen.unwrap_err().contains("has not seen whole"));
        screen
            .apply(whole(
                1,
                vec![line(vec![narrow("a")]), line(vec![narrow("b")])],
            ))
            .unwrap();
        let grid = screen
            .apply(changed(1, 2, vec![(1, line(vec![narrow("c")]))]))
            .unwrap();
        assert_eq!(texts(&grid), vec![vec![(0, "a")], vec![(0, "c")]]);
        let resized = screen.apply(changed(2, 2, vec![(1, line(vec![narrow("c"), blank()]))]));
        assert!(
            resized.unwrap_err().contains("has not seen whole"),
            "a new size comes whole"
        );
        let twice = changed(
            1,
            2,
            vec![(0, line(vec![narrow("d")])), (0, line(vec![narrow("e")]))],
        );
        assert_eq!(
            screen.apply(twice).unwrap_err(),
            "a frame changes row 0 twice"
        );
        let past = changed(1, 2, vec![(2, line(vec![narrow("d")]))]);
        assert_eq!(screen.apply(past).unwrap_err(), "a frame has no row 2");
        assert_eq!(
            screen.grid(),
            grid,
            "a frame that does not draw leaves the screen as it was"
        );
    }

    #[test]
    fn a_frame_that_does_not_fit_its_size_or_terminal_does_not_draw() {
        let mut screen = Screen::new();
        let short = screen.apply(whole(3, vec![line(vec![narrow("a")])]));
        assert_eq!(short.unwrap_err(), "a row of 3 columns has glyphs of 1");
        let long = screen.apply(whole(2, vec![line(vec![narrow("a"), wide("日")])]));
        assert_eq!(long.unwrap_err(), "a row of 2 columns has glyphs past it");
        let early = mux::Line {
            glyphs: vec![narrow("a")],
            ending: mux::Ending::WrapsWide.into(),
        };
        assert!(
            screen.apply(whole(2, vec![early])).is_ok(),
            "a wide glyph wrapped early leaves its cell blank"
        );
        let rows = mux::Frame {
            size: Some(mux::Size {
                columns: 1,
                rows: 2,
            }),
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert_eq!(screen.apply(rows).unwrap_err(), "a frame of 2 rows has 1");
        let other = mux::TerminalKey { id: 3, ..key_of() };
        let elsewhere = mux::Frame {
            terminal: Some(other),
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert!(
            screen
                .apply(elsewhere)
                .unwrap_err()
                .contains("which the phone does not show")
        );
        let huge = whole(
            u32::from(SIDE_MAX) + 1,
            vec![line(vec![blank(); usize::from(SIDE_MAX) + 1])],
        );
        assert_eq!(
            screen.apply(huge).unwrap_err(),
            "a frame's columns are 1001"
        );
        let escape = screen.apply(whole(1, vec![line(vec![narrow("\u{1b}")])]));
        assert!(escape.unwrap_err().contains("control character"));
        let back = mux::Frame {
            scrolled_back: 4,
            scrollback: 3,
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert_eq!(
            screen.apply(back).unwrap_err(),
            "a frame is 4 lines back of the 3 it keeps"
        );
        let cursor = Some(mux::Cursor {
            row: 0,
            column: 1,
            ..mux::Cursor::default()
        });
        let off = mux::Frame {
            cursor,
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert_eq!(
            screen.apply(off).unwrap_err(),
            "the cursor is off the frame, at 0:1"
        );
        let cursor = Some(mux::Cursor {
            row: 0,
            column: 0,
            shape: mux::CursorShape::Bar.into(),
            blinking: true,
        });
        let on = screen
            .apply(mux::Frame {
                cursor,
                ..whole(1, vec![line(vec![narrow("a")])])
            })
            .unwrap();
        assert_eq!(
            on.cursor,
            Some(Cursor {
                row: 0,
                column: 0,
                shape: CursorShape::Bar
            })
        );
    }

    #[test]
    fn a_look_turns_inverse_faint_and_invisible_into_the_colours_it_paints() {
        let look = |style: mux::Style| Look::of(Some(&style)).unwrap();
        let blue = mux::Colour {
            is: Some(mux::colour::Is::Rgb(mux::Rgb {
                red: 0,
                green: 0,
                blue: 200,
            })),
        };
        let inverse = look(mux::Style {
            background: Some(blue),
            inverse: true,
            ..mux::Style::default()
        });
        assert_eq!(
            (inverse.foreground, inverse.background),
            (rgb(0, 0, 200), Some(MOONLIGHT.foreground))
        );
        let plain_inverse = look(mux::Style {
            inverse: true,
            ..mux::Style::default()
        });
        assert_eq!(
            (plain_inverse.foreground, plain_inverse.background),
            (MOONLIGHT.background, Some(MOONLIGHT.foreground))
        );
        let bright_white = Some(palette_colour(15));
        let faint = look(mux::Style {
            foreground: bright_white,
            faint: true,
            ..mux::Style::default()
        });
        assert_eq!(
            faint.foreground,
            halfway(MOONLIGHT.ansi[15], MOONLIGHT.background)
        );
        let hidden = look(mux::Style {
            invisible: true,
            ..mux::Style::default()
        });
        assert_eq!(hidden.foreground, MOONLIGHT.background);
        let curly = look(mux::Style {
            underline: mux::Underline::Curly.into(),
            ..mux::Style::default()
        });
        assert!(curly.underlined);
        assert!(
            !look(mux::Style {
                underline: mux::Underline::None.into(),
                ..mux::Style::default()
            })
            .underlined
        );
        let past = mux::Style {
            foreground: Some(palette_colour(256)),
            ..mux::Style::default()
        };
        assert!(
            Look::of(Some(&past))
                .unwrap_err()
                .contains("is of none a terminal has")
        );
    }

    #[test]
    fn the_256_colours_are_the_phone_s_sixteen_then_xterm_s_cube_and_greys() {
        assert_eq!(indexed(4), MOONLIGHT.ansi[4]);
        assert_eq!(indexed(16), rgb(0, 0, 0));
        assert_eq!(indexed(196), rgb(255, 0, 0));
        assert_eq!(indexed(110), rgb(135, 175, 215));
        assert_eq!(indexed(231), rgb(255, 255, 255));
        assert_eq!(indexed(232), rgb(8, 8, 8));
        assert_eq!(indexed(255), rgb(238, 238, 238));
    }

    fn pressed(
        event: Result<Option<mux::typed::Event>, String>,
    ) -> (mux::key::Key, bool, bool, String) {
        match event {
            Ok(Some(mux::typed::Event::Key(mux::Key {
                key: Some(key),
                modifiers: Some(modifiers),
                text,
                press,
            }))) => {
                assert_eq!(press, i32::from(mux::Press::Down));
                (key, modifiers.ctrl, modifiers.shift, text)
            }
            other => panic!("a key, not {other:?}"),
        }
    }

    fn character(typed: char) -> mux::key::Key {
        mux::key::Key::Character(typed.into())
    }

    fn named(named: mux::Named) -> mux::key::Key {
        mux::key::Key::Named(named.into())
    }

    #[test]
    fn a_keystroke_goes_up_as_a_key_and_more_than_one_character_as_a_paste_with_no_ctrl() {
        assert_eq!(
            pressed(keystroke("a", false)),
            (character('a'), false, false, "a".to_owned())
        );
        assert_eq!(
            pressed(keystroke("A", false)),
            (character('a'), false, true, "A".to_owned())
        );
        assert_eq!(
            pressed(keystroke("c", true)),
            (character('c'), true, false, "c".to_owned())
        );
        assert_eq!(
            pressed(keystroke("\n", false)),
            (named(mux::Named::Enter), false, false, String::new())
        );
        assert_eq!(
            pressed(keystroke("\t", true)),
            (named(mux::Named::Tab), true, false, String::new())
        );
        assert_eq!(
            pressed(keystroke("!", false)),
            (character('!'), false, false, "!".to_owned())
        );
        let pasted = keystroke("git status\n", false);
        assert_eq!(
            pasted,
            Ok(Some(mux::typed::Event::Paste(mux::Paste {
                text: "git status\n".to_owned()
            })))
        );
        let ctrl_pasted = keystroke("ab", true);
        assert_eq!(
            ctrl_pasted,
            Err("ctrl goes with one key, not the 2 characters of \"ab\"".to_owned())
        );
        assert_eq!(keystroke("", true), Ok(None));
        assert_eq!(
            keystroke("\u{7}", false),
            Err("'\\u{7}' is no key the phone types".to_owned())
        );
        assert_eq!(
            pressed(Ok(Some(key(KeyName::Escape.named(), false)))),
            (named(mux::Named::Escape), false, false, String::new())
        );
    }

    #[test]
    fn a_paste_is_never_a_key_and_is_refused_when_empty_or_over_the_most() {
        let most = "x".repeat(PASTED_BYTES_MAX);
        for text in ["\n", "y", "git status\n", most.as_str()] {
            let pasted = mux::typed::Event::Paste(mux::Paste {
                text: text.to_owned(),
            });
            assert!(paste(text) == Ok(pasted), "{} bytes", text.len());
        }
        assert_eq!(paste(""), Err("there is no text to paste".to_owned()));
        let over = format!("{most}x");
        let refused = "the phone pastes 524288 bytes at most, not 524289";
        assert_eq!(paste(&over), Err(refused.to_owned()));
        assert_eq!(keystroke(&over, false), Err(refused.to_owned()));
    }

    #[test]
    fn a_greeting_tells_luned_moonlight_s_colours() {
        let colours = greeting().colours.unwrap();
        let moonlight::Rgb { red, green, blue } = moonlight::INK;
        let ink = mux::Rgb {
            red: red.into(),
            green: green.into(),
            blue: blue.into(),
        };
        assert_eq!(colours.background, Some(ink));
        assert_eq!(greeting().runs_in, None);
    }

    #[test]
    fn a_frame_after_the_end_changes_nothing() {
        let painter = Painter::new(key_of());
        let (tell, seen) = watch::channel(Seen::Opening);
        shown(&tell, &painter, whole(1, vec![line(vec![narrow("a")])])).unwrap();
        ended(&tell, End::Closed);
        ended(
            &tell,
            End::Refused {
                why: "later".to_owned(),
            },
        );
        shown(&tell, &painter, whole(1, vec![line(vec![narrow("b")])])).unwrap();
        assert!(matches!(*seen.borrow(), Seen::Ended(End::Closed)));
    }

    #[test]
    fn the_view_tells_the_latest_screen_once_and_then_its_end() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let painter = Painter::new(key_of());
        let (tell, heard) = mpsc::channel(SAID_HELD);
        let (tell_seen, seen) = watch::channel(Seen::Opening);
        let tell_seen = Arc::new(tell_seen);
        let reading = runtime.spawn(async {});
        let terminal = key_of();
        let seen = tokio::sync::Mutex::new(seen);
        let view = TerminalView {
            terminal,
            says: tell,
            tell: Arc::clone(&tell_seen),
            seen,
            reading,
        };
        shown(
            &tell_seen,
            &painter,
            whole(1, vec![line(vec![narrow("a")])]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            whole(1, vec![line(vec![narrow("b")])]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("a screen is shown");
        };
        assert_eq!(
            texts(&grid),
            vec![vec![(0, "b")]],
            "frames piled up show only the latest"
        );
        let painted_later = async {
            tokio::task::yield_now().await;
            shown(
                &tell_seen,
                &painter,
                whole(1, vec![line(vec![narrow("c")])]),
            )
            .unwrap();
        };
        let (later, ()) = runtime.block_on(async { tokio::join!(view.next(), painted_later) });
        let Framed::Shown { grid } = later else {
            panic!("a screen painted while the view waits is shown");
        };
        assert_eq!(texts(&grid), vec![vec![(0, "c")]]);
        ended(&tell_seen, End::Closed);
        assert_eq!(runtime.block_on(view.next()), Framed::Closed);
        assert_eq!(
            runtime.block_on(view.next()),
            Framed::Closed,
            "an end is told again to each ask"
        );
        let typed = view.typed("x", false);
        assert!(
            matches!(typed, Err(Unanswered::Refused { .. })),
            "{typed:?}"
        );
        drop(heard);
    }

    #[test]
    fn size_hold_validates_deduplicates_resizes_and_reports_held_then_end() {
        assert!(TerminalSize::of(0, 24).is_err());
        assert!(TerminalSize::of(80, 0).is_err());
        assert!(TerminalSize::of(SIDE_MAX + 1, 24).is_err());
        assert!(TerminalSize::of(80, SIDE_MAX + 1).is_err());
        let initial = TerminalSize::of(42, 20).unwrap();
        assert_eq!((initial.columns(), initial.rows()), (42, 20));
        let resized = TerminalSize::of(50, 25).unwrap();
        let after_end = TerminalSize::of(60, 30).unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (says, mut heard) = mpsc::channel(SIZE_SAID_HELD);
        let (tell, seen) = watch::channel(HoldSeen::Opening);
        let tell = Arc::new(tell);
        let reading = runtime.spawn(async {});
        let hold = SizeHold {
            active: Arc::new(Mutex::new(Some(ActiveHold {
                says,
                last: initial.domain(),
            }))),
            tell: Arc::clone(&tell),
            seen: tokio::sync::Mutex::new(seen),
            reading,
        };
        assert_eq!(hold.resize(&initial).unwrap(), HoldResize::Sent);
        assert!(
            heard.try_recv().is_err(),
            "an unchanged size sends nothing over the wire"
        );
        assert_eq!(hold.resize(&resized).unwrap(), HoldResize::Sent);
        let sent = heard.try_recv().unwrap();
        assert_eq!(
            sent.event,
            Some(hold_size_request::Event::Size(show_request::Size {
                columns: 50,
                rows: 25,
            }))
        );

        tell.send_replace(HoldSeen::Held);
        assert_eq!(runtime.block_on(hold.started()), HoldStart::Held);
        hold_ended(&tell, HoldEnd::TakenBack);
        assert_eq!(runtime.block_on(hold.ended()), HoldEnd::TakenBack);
        assert_eq!(runtime.block_on(hold.ended()), HoldEnd::TakenBack);
        assert_eq!(hold.resize(&after_end).unwrap(), HoldResize::Ended);

        let (says2, _heard2) = mpsc::channel(SIZE_SAID_HELD);
        let (tell2, seen2) = watch::channel(HoldSeen::Opening);
        let released = SizeHold {
            active: Arc::new(Mutex::new(Some(ActiveHold {
                says: says2,
                last: initial.domain(),
            }))),
            tell: Arc::new(tell2),
            seen: tokio::sync::Mutex::new(seen2),
            reading: runtime.spawn(async {}),
        };
        released.release();
        assert_eq!(
            runtime.block_on(released.started()),
            HoldStart::Ended {
                end: HoldEnd::Released
            }
        );
        assert_eq!(runtime.block_on(released.ended()), HoldEnd::Released);
    }

    fn test_view(
        runtime: &tokio::runtime::Runtime,
    ) -> (
        Painter,
        Arc<watch::Sender<Seen>>,
        mpsc::Receiver<api::FramesRequest>,
        TerminalView,
    ) {
        let painter = Painter::new(key_of());
        let (tell, heard) = mpsc::channel(SAID_HELD);
        let (tell_seen, seen) = watch::channel(Seen::Opening);
        let tell_seen = Arc::new(tell_seen);
        let view = TerminalView {
            terminal: key_of(),
            says: tell,
            tell: Arc::clone(&tell_seen),
            seen: tokio::sync::Mutex::new(seen),
            reading: runtime.spawn(async {}),
        };
        (painter, tell_seen, heard, view)
    }

    #[test]
    fn incremental_changed_frames_emit_only_modified_rows_and_coalesce_unread_updates() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let initial = whole(
            3,
            vec![
                line(vec![narrow("a"), blank(), blank()]),
                line(vec![narrow("b"), blank(), blank()]),
                line(vec![narrow("c"), blank(), blank()]),
                line(vec![narrow("d"), blank(), blank()]),
            ],
        );
        shown(&tell_seen, &painter, initial).unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("first frame must be Framed::Shown");
        };
        assert_eq!(grid.rows.len(), 4);

        let single = mux::Frame {
            cursor: Some(mux::Cursor {
                row: 2,
                column: 1,
                shape: mux::CursorShape::Bar.into(),
                blinking: false,
            }),
            scrolled_back: 1,
            scrollback: 10,
            ..changed(
                3,
                4,
                vec![(2, line(vec![narrow("x"), narrow("y"), blank()]))],
            )
        };
        shown(&tell_seen, &painter, single).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("single-row Rows::Changed must emit Framed::Changed, not Framed::Shown");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 2);
        assert_eq!(delta.rows[0].row.text, "xy");
        assert_eq!(
            delta.cursor,
            Some(Cursor {
                row: 2,
                column: 1,
                shape: CursorShape::Bar,
            })
        );
        assert_eq!((delta.scrolled_back, delta.scrollback), (1, 10));

        shown(
            &tell_seen,
            &painter,
            changed(3, 4, vec![(3, line(vec![narrow("1"), blank(), blank()]))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            changed(
                3,
                4,
                vec![
                    (0, line(vec![narrow("2"), blank(), blank()])),
                    (3, line(vec![narrow("3"), blank(), blank()])),
                ],
            ),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("coalesced Rows::Changed must emit Framed::Changed");
        };
        let indices: Vec<u16> = delta.rows.iter().map(|changed| changed.index).collect();
        let row_texts: Vec<&str> = delta
            .rows
            .iter()
            .map(|changed| changed.row.text.as_str())
            .collect();
        assert_eq!(indices, vec![0, 3]);
        assert_eq!(row_texts, vec!["2", "3"]);

        let cursor_only = mux::Frame {
            cursor: Some(mux::Cursor {
                row: 1,
                column: 2,
                shape: mux::CursorShape::Underline.into(),
                blinking: false,
            }),
            scrolled_back: 0,
            scrollback: 10,
            ..changed(3, 4, vec![])
        };
        shown(&tell_seen, &painter, cursor_only).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("cursor-only Rows::Changed must emit Framed::Changed");
        };
        assert_eq!(delta.rows, Vec::new());
        assert_eq!(
            delta.cursor,
            Some(Cursor {
                row: 1,
                column: 2,
                shape: CursorShape::Underline,
            })
        );
        assert_eq!((delta.scrolled_back, delta.scrollback), (0, 10));

        let painted_later = async {
            tokio::task::yield_now().await;
            shown(
                &tell_seen,
                &painter,
                changed(3, 4, vec![(1, line(vec![narrow("w"), blank(), blank()]))]),
            )
            .unwrap();
        };
        let (later, ()) = runtime.block_on(async { tokio::join!(view.next(), painted_later) });
        let Framed::Changed { delta } = later else {
            panic!("Rows::Changed while view.next() awaits must emit Framed::Changed");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 1);
        assert_eq!(delta.rows[0].row.text, "w");

        shown(
            &tell_seen,
            &painter,
            changed(3, 4, vec![(0, line(vec![narrow("k"), blank(), blank()]))]),
        )
        .unwrap();
        let bad = shown(
            &tell_seen,
            &painter,
            changed(3, 4, vec![(4, line(vec![narrow("e"), blank(), blank()]))]),
        );
        assert_eq!(bad.unwrap_err(), "a frame has no row 4");
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("failed Rows::Changed must leave prior pending delta intact");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 0);
        assert_eq!(delta.rows[0].row.text, "k");
    }

    #[test]
    fn scrolled_frame_shifts_rows_in_place_and_rejects_invalid_shifts_without_clobbering_pending() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let scrolled_frame = |by: i32, rows: Vec<(u32, mux::Line)>| mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: 3,
                rows: 4,
            }),
            rows: Some(mux::frame::Rows::Scrolled(mux::Scrolled {
                by,
                rows: rows
                    .into_iter()
                    .map(|(index, row_line)| mux::Row {
                        index,
                        line: Some(row_line),
                    })
                    .collect(),
            })),
            cursor: None,
            clusters: true,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 12,
        };
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);

        assert!(
            shown(&tell_seen, &painter, scrolled_frame(1, vec![(3, r("e"))])).is_err(),
            "scrolled frame before whole must fail"
        );

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        let Framed::Shown { .. } = runtime.block_on(view.next()) else {
            panic!("initial whole frame");
        };

        shown(&tell_seen, &painter, scrolled_frame(1, vec![(3, r("e"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("scrolled frame emits Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 3);
        assert_eq!(delta.rows[0].row.text, "e");
        assert_eq!((delta.scrolled_back, delta.scrollback), (0, 12));

        let mut down = scrolled_frame(-2, vec![(0, r("x")), (1, r("y"))]);
        down.scrolled_back = 2;
        shown(&tell_seen, &painter, down).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("downward scrolled frame emits Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 2 }));
        let changed_rows: Vec<(u16, &str)> = delta
            .rows
            .iter()
            .map(|row| (row.index, row.row.text.as_str()))
            .collect();
        assert_eq!(changed_rows, vec![(0, "x"), (1, "y")]);
        assert_eq!((delta.scrolled_back, delta.scrollback), (2, 12));

        shown(&tell_seen, &painter, changed(3, 4, vec![(0, r("k"))])).unwrap();
        assert_eq!(
            shown(&tell_seen, &painter, scrolled_frame(0, vec![(0, r("z"))])).unwrap_err(),
            "a scrolled frame shifts by 0 rows"
        );
        assert_eq!(
            shown(&tell_seen, &painter, scrolled_frame(4, vec![(0, r("z"))])).unwrap_err(),
            "a frame of 4 rows cannot scroll by 4"
        );
        assert_eq!(
            shown(
                &tell_seen,
                &painter,
                scrolled_frame(i32::MIN, vec![(0, r("z"))])
            )
            .unwrap_err(),
            format!("a frame of 4 rows cannot scroll by {}", i32::MIN)
        );
        assert_eq!(
            shown(
                &tell_seen,
                &painter,
                scrolled_frame(1, vec![(0, r("z")), (0, r("q"))]),
            )
            .unwrap_err(),
            "a frame changes row 0 twice"
        );
        assert_eq!(
            shown(&tell_seen, &painter, scrolled_frame(2, vec![(3, r("z"))])).unwrap_err(),
            "a frame scrolled by 2 says 1 of the rows it reveals"
        );
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("failed Scrolled must leave prior pending delta intact");
        };
        assert_eq!(delta.scroll, None);
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 0);
        assert_eq!(delta.rows[0].row.text, "k");
    }

    fn apply_delta(grid: &mut Grid, delta: GridDelta) {
        let revealed = match delta.scroll {
            None => 0..0,
            Some(GridScroll::Up { rows }) => {
                let shift = usize::from(rows);
                assert!(shift > 0 && shift < grid.rows.len());
                for index in 0..(grid.rows.len() - shift) {
                    grid.rows[index] = grid.rows[index + shift].clone();
                }
                (grid.rows.len() - shift)..grid.rows.len()
            }
            Some(GridScroll::Down { rows }) => {
                let shift = usize::from(rows);
                assert!(shift > 0 && shift < grid.rows.len());
                for index in (shift..grid.rows.len()).rev() {
                    grid.rows[index] = grid.rows[index - shift].clone();
                }
                0..shift
            }
        };
        let mut seen_revealed = vec![false; revealed.len()];
        let mut covered_revealed = 0;
        for changed in delta.rows {
            let index = usize::from(changed.index);
            assert!(index < grid.rows.len());
            if revealed.contains(&index) {
                let offset = index - revealed.start;
                assert!(!seen_revealed[offset]);
                seen_revealed[offset] = true;
                covered_revealed += 1;
            }
            grid.rows[index] = changed.row;
        }
        assert_eq!(covered_revealed, revealed.len());
        grid.cursor = delta.cursor;
        grid.scrolled_back = delta.scrolled_back;
        grid.scrollback = delta.scrollback;
    }

    fn scrolled(cols: u32, rows: u32, by: i32, updates: Vec<(u32, mux::Line)>) -> mux::Frame {
        mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: cols,
                rows,
            }),
            rows: Some(mux::frame::Rows::Scrolled(mux::Scrolled {
                by,
                rows: updates
                    .into_iter()
                    .map(|(index, row_line)| mux::Row {
                        index,
                        line: Some(row_line),
                    })
                    .collect(),
            })),
            cursor: None,
            clusters: true,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 20,
        }
    }

    #[test]
    fn coalesced_scrolls_and_mixed_frames_preserve_grid_state() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);
        let row_texts =
            |grid: &Grid| -> Vec<String> { grid.rows.iter().map(|row| row.text.clone()).collect() };

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("e"))])).unwrap();
        let Framed::Shown { grid: mut client } = runtime.block_on(view.next()) else {
            panic!("unread Whole followed by Scrolled must stay Framed::Shown");
        };
        assert_eq!(row_texts(&client), vec!["b", "c", "d", "e"]);

        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("f"))])).unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("g"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("two coalesced single-row scrolls must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 2 }));
        let pairs: Vec<(u16, String)> = delta
            .rows
            .iter()
            .map(|changed| (changed.index, changed.row.text.clone()))
            .collect();
        assert_eq!(pairs, vec![(2, "f".to_owned()), (3, "g".to_owned())]);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["d", "e", "f", "g"]);

        shown(&tell_seen, &painter, changed(3, 4, vec![(1, r("E"))])).unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("h"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("Changed followed by Scrolled must coalesce into Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
        let pairs: Vec<(u16, String)> = delta
            .rows
            .iter()
            .map(|changed| (changed.index, changed.row.text.clone()))
            .collect();
        assert_eq!(pairs, vec![(0, "E".to_owned()), (3, "h".to_owned())]);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["E", "f", "g", "h"]);

        shown(&tell_seen, &painter, scrolled(3, 4, -1, vec![(0, r("D"))])).unwrap();
        shown(&tell_seen, &painter, changed(3, 4, vec![(2, r("F"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("Scrolled followed by Changed must coalesce into Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 1 }));
        let pairs: Vec<(u16, String)> = delta
            .rows
            .iter()
            .map(|changed| (changed.index, changed.row.text.clone()))
            .collect();
        assert_eq!(pairs, vec![(0, "D".to_owned()), (2, "F".to_owned())]);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["D", "E", "F", "g"]);
    }

    #[test]
    fn opposite_direction_scrolls_coalesce_to_net_shift() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);
        let row_texts =
            |grid: &Grid| -> Vec<String> { grid.rows.iter().map(|row| row.text.clone()).collect() };

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        let Framed::Shown { grid: mut client } = runtime.block_on(view.next()) else {
            panic!("initial whole frame");
        };

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("e")), (3, r("f"))]),
        )
        .unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, -1, vec![(0, r("x"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("opposite-direction scrolls with positive net shift must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["x", "c", "d", "e"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("m")), (3, r("n"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("p")), (1, r("q"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("opposite-direction scrolls cancelling to zero must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, None);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["p", "q", "d", "e"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("r")), (3, r("s"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -3, vec![(0, r("u")), (1, r("v")), (2, r("w"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("opposite-direction scrolls with negative net shift must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 1 }));
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["u", "v", "w", "d"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 3, vec![(1, r("1")), (2, r("2")), (3, r("3"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("4")), (1, r("5"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(0, r("S")), (2, r("6")), (3, r("7"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("multi-step opposite scrolls with extra dirty row must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, None);
        assert_eq!(delta.rows.len(), 4);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["S", "1", "6", "7"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 3, vec![(1, r("8")), (2, r("9")), (3, r("0"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("A")), (1, r("B"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("C")), (3, r("D"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("multi-step opposite scrolls preserving one row must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 3 }));
        assert_eq!(delta.rows.len(), 3);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["7", "8", "C", "D"]);
    }

    #[test]
    fn coalesced_scroll_reaching_or_exceeding_height_promotes_to_shown() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);
        let row_texts =
            |grid: &Grid| -> Vec<String> { grid.rows.iter().map(|row| row.text.clone()).collect() };

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        let Framed::Shown { .. } = runtime.block_on(view.next()) else {
            panic!("initial whole frame");
        };

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("e")), (3, r("f"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("g")), (3, r("h"))]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("coalesced upward scroll reaching height must promote to Framed::Shown");
        };
        assert_eq!(row_texts(&grid), vec!["e", "f", "g", "h"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("w")), (1, r("x"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -3, vec![(0, r("p")), (1, r("q")), (2, r("r"))]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("coalesced downward scroll exceeding height must promote to Framed::Shown");
        };
        assert_eq!(row_texts(&grid), vec!["p", "q", "r", "w"]);
    }

    #[test]
    fn whole_frame_or_resize_resets_dirty_tracking_to_full_snapshot() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        shown(
            &tell_seen,
            &painter,
            whole(
                2,
                vec![
                    line(vec![narrow("a"), blank()]),
                    line(vec![narrow("b"), blank()]),
                ],
            ),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            changed(2, 2, vec![(1, line(vec![narrow("z"), blank()]))]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("unread Whole followed by Changed must emit Framed::Shown");
        };
        assert_eq!(texts(&grid), vec![vec![(0, "a ")], vec![(0, "z ")]]);

        shown(
            &tell_seen,
            &painter,
            changed(2, 2, vec![(0, line(vec![narrow("q"), blank()]))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            whole(
                3,
                vec![
                    line(vec![narrow("r"), narrow("s"), blank()]),
                    line(vec![blank(), blank(), blank()]),
                    line(vec![narrow("t"), blank(), blank()]),
                ],
            ),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("resize Whole after unread Changed must emit Framed::Shown");
        };
        assert_eq!(grid.width, 3);
        assert_eq!(grid.rows.len(), 3);
        assert_eq!(
            grid.rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["rs", "", "t"]
        );

        shown(
            &tell_seen,
            &painter,
            changed(3, 3, vec![(1, line(vec![narrow("m"), blank(), blank()]))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("Changed after resized Shown must emit Framed::Changed");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 1);
        assert_eq!(delta.rows[0].row.text, "m");

        shown(
            &tell_seen,
            &painter,
            changed(3, 3, vec![(0, line(vec![narrow("p"), blank(), blank()]))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            whole(
                3,
                vec![
                    line(vec![narrow("u"), blank(), blank()]),
                    line(vec![narrow("v"), blank(), blank()]),
                    line(vec![narrow("w"), blank(), blank()]),
                ],
            ),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("same-size Whole after unread Changed must emit Framed::Shown");
        };
        assert_eq!(
            grid.rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["u", "v", "w"]
        );
    }

    #[test]
    fn row_preserves_runs_and_text_for_blank_narrow_wide_and_styled_glyphs() {
        let styled_bg = mux::Style {
            background: Some(palette_colour(2)),
            bold: true,
            ..mux::Style::default()
        };
        let styled_ul = mux::Style {
            underline: mux::Underline::Single.into(),
            ..mux::Style::default()
        };
        let built = row(
            line(vec![
                blank(),
                blank(),
                narrow("h"),
                narrow("i"),
                blank(),
                wide("漢"),
                styled(blank(), styled_bg),
                styled(blank(), styled_bg),
                styled(narrow("z"), styled_ul),
                blank(),
                blank(),
            ]),
            12,
        )
        .unwrap();
        assert_eq!(built.text, "  hi 漢  z");
        let run_summary: Vec<_> = built
            .runs
            .iter()
            .map(|run| {
                (
                    run.column,
                    run.width,
                    run.text.as_str(),
                    run.background,
                    run.bold,
                    run.underlined,
                )
            })
            .collect();
        assert_eq!(
            run_summary,
            vec![
                (0, 5, "  hi ", None, false, false),
                (5, 2, "漢", None, false, false),
                (7, 2, "  ", Some(MOONLIGHT.ansi[2]), true, false),
                (9, 1, "z", None, false, true),
            ]
        );

        let all_blank = row(line(vec![blank(); 8]), 8).unwrap();
        assert_eq!(all_blank.runs, Vec::new());
        assert_eq!(all_blank.text, "");
    }

    fn bench_line(columns: usize, seed: usize) -> mux::Line {
        let mut glyphs = Vec::with_capacity(columns);
        let text_len = 80.min(columns);
        for col in 0..text_len {
            let ch = char::from(b'a' + u8::try_from((col + seed) % 26).unwrap());
            let mut buf = [0u8; 4];
            glyphs.push(narrow(ch.encode_utf8(&mut buf)));
        }
        for _ in text_len..columns {
            glyphs.push(blank());
        }
        line(glyphs)
    }

    fn row_bytes(row: &Row) -> usize {
        let runs_bytes: usize = row
            .runs
            .iter()
            .map(|run| std::mem::size_of::<Run>() + run.text.len())
            .sum();
        std::mem::size_of::<Row>() + row.text.len() + runs_bytes
    }

    #[test]
    fn incremental_delta_harness_100x200_marshals_only_changed_rows() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let rows: u16 = 100;
        let cols: u16 = 200;
        let initial_lines: Vec<mux::Line> = (0..usize::from(rows))
            .map(|i| bench_line(usize::from(cols), i))
            .collect();
        shown(&tell_seen, &painter, whole(u32::from(cols), initial_lines)).unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("initial frame must be Framed::Shown");
        };
        assert_eq!(grid.rows.len(), usize::from(rows));

        let iterations: usize = 1000;
        let rows_u32 = u32::from(rows);
        let cols_u32 = u32::from(cols);
        let single_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                changed(
                    cols_u32,
                    rows_u32,
                    vec![(
                        u32::try_from(i).unwrap() % rows_u32,
                        bench_line(usize::from(cols), i),
                    )],
                )
            })
            .collect();
        let mut single_rows = 0usize;
        let mut single_bytes = 0usize;
        for frame in single_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("single-row update must emit Framed::Changed");
            };
            single_rows += delta.rows.len();
            single_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(single_rows, iterations);
        assert!(single_bytes > 0);

        let multi_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                let updates = (0..10u16)
                    .map(|k| {
                        (
                            (u32::try_from(i).unwrap() + u32::from(k)) % rows_u32,
                            bench_line(usize::from(cols), i + usize::from(k)),
                        )
                    })
                    .collect();
                changed(cols_u32, rows_u32, updates)
            })
            .collect();
        let mut multi_rows = 0usize;
        let mut multi_bytes = 0usize;
        for frame in multi_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("10-row update must emit Framed::Changed");
            };
            multi_rows += delta.rows.len();
            multi_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(multi_rows, iterations * 10);
        assert!(multi_bytes > single_bytes);
    }

    #[test]
    fn scrolled_delta_harness_100x200_marshals_only_revealed_rows() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let rows: u16 = 100;
        let cols: u16 = 200;
        let initial_lines: Vec<mux::Line> = (0..usize::from(rows))
            .map(|i| bench_line(usize::from(cols), i))
            .collect();
        shown(&tell_seen, &painter, whole(u32::from(cols), initial_lines)).unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("initial frame must be Framed::Shown");
        };
        let whole_grid_bytes: usize = grid.rows.iter().map(row_bytes).sum();
        assert_eq!(grid.rows.len(), usize::from(rows));

        let iterations: usize = 1000;
        let rows_u32 = u32::from(rows);
        let cols_u32 = u32::from(cols);

        let single_scroll_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                scrolled(
                    cols_u32,
                    rows_u32,
                    1,
                    vec![(rows_u32 - 1, bench_line(usize::from(cols), i))],
                )
            })
            .collect();
        let mut single_rows = 0usize;
        let mut single_bytes = 0usize;
        for frame in single_scroll_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("single-row scroll must emit Framed::Changed");
            };
            assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
            single_rows += delta.rows.len();
            single_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(single_rows, iterations);
        assert!(single_bytes > 0);
        assert!(single_bytes * 50 < whole_grid_bytes * iterations);

        let multi_scroll_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                let updates = (0..5u32)
                    .map(|k| {
                        (
                            k,
                            bench_line(usize::from(cols), i + usize::try_from(k).unwrap()),
                        )
                    })
                    .collect();
                scrolled(cols_u32, rows_u32, -5, updates)
            })
            .collect();
        let mut multi_rows = 0usize;
        let mut multi_bytes = 0usize;
        for frame in multi_scroll_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("5-row scroll must emit Framed::Changed");
            };
            assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 5 }));
            multi_rows += delta.rows.len();
            multi_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(multi_rows, iterations * 5);
        assert!(multi_bytes > single_bytes);
        assert!(multi_bytes * 10 < whole_grid_bytes * iterations);
    }
}

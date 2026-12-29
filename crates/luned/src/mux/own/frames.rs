use std::collections::BTreeMap;

use lune_domain::mux::TerminalKey;
pub use lune_domain::projects::layout::{SIDE_MAX, Side, Size};
use lune_protocol::clipboard::ClipboardText;
pub use lune_protocol::grapheme::{Grapheme, GraphemeError};
use lune_protocol::packed_frame::{
    DecodedCell, PACKED_STYLES_MAX, PackedColour, PackedEnding, StyleSpec, decode_line,
    decode_styles_with,
};
pub use lune_protocol::row_shift::RowShift;

use super::api;

const _: () = assert!(
    (SIDE_MAX as usize) * (SIDE_MAX as usize) <= PACKED_STYLES_MAX,
    "every cell of a maximum-size frame can hold a distinct packed style"
);

pub(super) fn size_heard(what: &str, size: Option<api::Size>) -> Result<Size, String> {
    let size = size.ok_or_else(|| format!("{what} has no size"))?;
    let cells = |name: &str, count: u32| {
        let cells = u16::try_from(count).ok().and_then(Side::new);
        cells.ok_or_else(|| format!("{what}'s {name} are {count}"))
    };
    Ok(Size {
        columns: cells("columns", size.columns)?,
        rows: cells("rows", size.rows)?,
    })
}

pub(super) fn colours(foreground: Option<[u8; 3]>, background: Option<[u8; 3]>) -> api::Colours {
    let rgb = |[red, green, blue]: [u8; 3]| api::Rgb {
        red: red.into(),
        green: green.into(),
        blue: blue.into(),
    };
    api::Colours {
        foreground: foreground.map(rgb),
        background: background.map(rgb),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shows {
    Blank,
    Narrow(Grapheme),
    Wide(Grapheme),
}

impl Shows {
    #[must_use]
    pub fn columns(&self) -> u16 {
        match self {
            Shows::Blank | Shows::Narrow(_) => 1,
            Shows::Wide(_) => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub shows: Shows,
    pub style: Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    Palette(u8),
    Rgb([u8; 3]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is an attribute a terminal sets apart from the rest, in any combination"
)]
pub struct Style {
    pub foreground: Option<Colour>,
    pub background: Option<Colour>,
    pub underline_colour: Option<Colour>,
    pub bold: bool,
    pub faint: bool,
    pub italic: bool,
    pub underlined: bool,
    pub blink: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
}

impl Style {
    pub const PLAIN: Style = Style {
        foreground: None,
        background: None,
        underline_colour: None,
        bold: false,
        faint: false,
        italic: false,
        underlined: false,
        blink: false,
        inverse: false,
        invisible: false,
        strikethrough: false,
    };
}

impl Default for Style {
    fn default() -> Style {
        Style::PLAIN
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Here,
    Wraps,
    WrapsWide,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    glyphs: Vec<Glyph>,
    ending: Ending,
    columns: Side,
}

impl Line {
    #[must_use]
    pub fn glyphs(&self) -> &[Glyph] {
        &self.glyphs
    }

    #[must_use]
    pub fn columns(&self) -> Side {
        self.columns
    }

    #[must_use]
    pub fn into_parts(self) -> (Vec<Glyph>, Ending, Side) {
        (self.glyphs, self.ending, self.columns)
    }

    #[must_use]
    pub fn wraps_wide(&self) -> bool {
        self.ending == Ending::WrapsWide
    }

    #[must_use]
    pub fn wraps(&self) -> bool {
        self.ending != Ending::Here
    }

    pub fn new(glyphs: Vec<Glyph>, ending: Ending, columns: Side) -> Result<Line, String> {
        let max = glyphs_max(columns, ending);
        if glyphs.len() > max {
            return Err(format!(
                "a row of {columns} columns has {} glyphs",
                glyphs.len()
            ));
        }
        assert!(glyphs.len() <= max);
        let taken = glyphs
            .iter()
            .fold(usize::from(ending == Ending::WrapsWide), |total, glyph| {
                total.saturating_add(usize::from(glyph.shows.columns()))
            });
        if taken != usize::from(columns.get()) {
            return Err(format!("a row of {columns} columns has glyphs of {taken}"));
        }
        assert_eq!(taken, usize::from(columns.get()));
        Ok(Line {
            glyphs,
            ending,
            columns,
        })
    }

    pub fn heard(line: Option<api::Line>, columns: Side) -> Result<Line, String> {
        let line = line.ok_or("a row of a frame has no line")?;
        let ending = match line.ending() {
            api::Ending::Here => Ending::Here,
            api::Ending::Wraps => Ending::Wraps,
            api::Ending::WrapsWide => Ending::WrapsWide,
            api::Ending::Unspecified => {
                return Err("a row of a frame does not say how it ends".into());
            }
        };
        let max = glyphs_max(columns, ending);
        if line.glyphs.len() > max {
            return Err(format!(
                "a row of {columns} columns has {} glyphs",
                line.glyphs.len()
            ));
        }
        assert!(line.glyphs.len() <= max);
        let glyphs = line
            .glyphs
            .into_iter()
            .map(glyph)
            .collect::<Result<Vec<_>, _>>()?;
        let parsed = Line::new(glyphs, ending, columns)?;
        assert_eq!(parsed.columns(), columns);
        Ok(parsed)
    }

    pub fn heard_packed(
        line: Option<api::PackedLine>,
        columns: Side,
        styles: &[Style],
    ) -> Result<Line, String> {
        let line = line.ok_or("a row of a frame has no line")?;
        let mut glyphs = Vec::with_capacity(usize::from(columns.get()));
        let ending = decode_line(
            &line,
            columns.cells(),
            styles,
            &Style::PLAIN,
            |cell, style| {
                let shows = match cell {
                    DecodedCell::Blank => Shows::Blank,
                    DecodedCell::Narrow(grapheme) => Shows::Narrow(grapheme),
                    DecodedCell::Wide(grapheme) => Shows::Wide(grapheme),
                };
                glyphs.push(Glyph {
                    shows,
                    style: *style,
                });
            },
        )?;
        let ending = match ending {
            PackedEnding::Here => Ending::Here,
            PackedEnding::Wraps => Ending::Wraps,
            PackedEnding::WrapsWide => Ending::WrapsWide,
        };
        let parsed = Line::new(glyphs, ending, columns)?;
        assert_eq!(parsed.columns(), columns);
        Ok(parsed)
    }
}

fn style_from_spec(spec: StyleSpec) -> Style {
    let colour = |colour: Option<PackedColour>| {
        colour.map(|colour| match colour {
            PackedColour::Palette(index) => Colour::Palette(index),
            PackedColour::Rgb(rgb) => Colour::Rgb(rgb),
        })
    };
    Style {
        foreground: colour(spec.foreground),
        background: colour(spec.background),
        underline_colour: colour(spec.underline_colour),
        bold: spec.bold,
        faint: spec.faint,
        italic: spec.italic,
        underlined: spec.underline.is_underlined(),
        blink: spec.blink,
        inverse: spec.inverse,
        invisible: spec.invisible,
        strikethrough: spec.strikethrough,
    }
}

fn glyphs_max(columns: Side, ending: Ending) -> usize {
    let reserved = usize::from(ending == Ending::WrapsWide);
    let max = usize::from(columns.get()) - reserved;
    assert!(max <= usize::from(SIDE_MAX));
    assert_eq!(max + reserved, usize::from(columns.get()));
    max
}

fn glyph(glyph: api::Glyph) -> Result<Glyph, String> {
    let shows = match glyph.shows.ok_or("a glyph shows nothing")? {
        api::glyph::Shows::Blank(api::Blank {}) => Shows::Blank,
        api::glyph::Shows::Narrow(api::Narrow { grapheme }) => {
            Shows::Narrow(Grapheme::new(grapheme).map_err(|error| error.to_string())?)
        }
        api::glyph::Shows::Wide(api::Wide { grapheme }) => {
            Shows::Wide(Grapheme::new(grapheme).map_err(|error| error.to_string())?)
        }
    };
    Ok(Glyph {
        shows,
        style: style_heard(glyph.style)?,
    })
}

fn style_heard(style: Option<api::Style>) -> Result<Style, String> {
    let Some(style) = style else {
        return Ok(Style::PLAIN);
    };
    let underlined = match api::Underline::try_from(style.underline) {
        Ok(api::Underline::None) => false,
        Ok(
            api::Underline::Single
            | api::Underline::Double
            | api::Underline::Curly
            | api::Underline::Dotted
            | api::Underline::Dashed,
        ) => true,
        Ok(api::Underline::Unspecified) | Err(_) => {
            return Err("a glyph's style does not say its underline".to_owned());
        }
    };
    Ok(Style {
        foreground: colour_heard(style.foreground)?,
        background: colour_heard(style.background)?,
        underline_colour: colour_heard(style.underline_colour)?,
        bold: style.bold,
        faint: style.faint,
        italic: style.italic,
        underlined,
        blink: style.blink,
        inverse: style.inverse,
        invisible: style.invisible,
        strikethrough: style.strikethrough,
    })
}

fn colour_heard(colour: Option<api::Colour>) -> Result<Option<Colour>, String> {
    let Some(colour) = colour else {
        return Ok(None);
    };
    let byte = |value: u32| u8::try_from(value).ok();
    let read = match colour.is.as_ref().ok_or("a colour is none")? {
        api::colour::Is::Palette(index) => byte(*index).map(Colour::Palette),
        api::colour::Is::Rgb(rgb) => match (byte(rgb.red), byte(rgb.green), byte(rgb.blue)) {
            (Some(red), Some(green), Some(blue)) => Some(Colour::Rgb([red, green, blue])),
            _ => None,
        },
    };
    let none = || format!("the colour {colour:?} is of none a terminal has");
    read.map(Some).ok_or_else(none)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rows {
    Whole(Vec<Line>),
    Changed(Vec<(u16, Line)>),
    Scrolled {
        by: RowShift,
        rows: Vec<(u16, Line)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    BlockHollow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: u16,
    pub column: u16,
    pub shape: CursorShape,
    pub blinking: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copied {
    terminal: TerminalKey,
    text: ClipboardText,
}

impl Copied {
    #[must_use]
    pub fn new(terminal: TerminalKey, text: ClipboardText) -> Copied {
        Copied { terminal, text }
    }

    #[must_use]
    pub fn into_parts(self) -> (TerminalKey, ClipboardText) {
        (self.terminal, self.text)
    }

    pub(super) fn heard(copied: api::Copied) -> Result<Copied, String> {
        let terminal = TerminalKey::read(copied.terminal)?;
        let text = ClipboardText::new(copied.text).map_err(|error| error.to_string())?;
        Ok(Copied::new(terminal, text))
    }
}

const _: () = assert!(
    lune_protocol::MUX_SCROLLBACK_ROWS_MAX
        .checked_add(SIDE_MAX as u32)
        .is_some()
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollback {
    kept: u32,
    back: u32,
}

impl Scrollback {
    pub const ZERO: Self = Self { kept: 0, back: 0 };

    #[must_use]
    pub const fn new(kept: u32, back: u32) -> Option<Self> {
        if kept > lune_protocol::MUX_SCROLLBACK_ROWS_MAX || back > kept {
            return None;
        }
        Some(Self { kept, back })
    }

    #[must_use]
    pub const fn kept(self) -> u32 {
        self.kept
    }

    #[must_use]
    pub const fn back(self) -> u32 {
        self.back
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowsRead {
    size: Size,
    scrollback: u32,
    from: u32,
    lines: Vec<Line>,
    epoch: u64,
}

impl RowsRead {
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    #[must_use]
    pub const fn scrollback(&self) -> u32 {
        self.scrollback
    }

    #[must_use]
    pub const fn total_rows(&self) -> u32 {
        self.scrollback + (self.size.rows.get() as u32)
    }

    #[must_use]
    pub const fn from(&self) -> u32 {
        self.from
    }

    #[must_use]
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn heard(response: api::ReadRowsResponse) -> Result<RowsRead, String> {
        let size = size_heard("read rows", response.size)?;
        let max = usize::try_from(lune_protocol::MUX_READ_ROWS_MAX)
            .expect("MUX_READ_ROWS_MAX fits in usize");
        if response.lines.len() > max {
            return Err(format!(
                "read rows returned {} lines, over the limit of {max}",
                response.lines.len()
            ));
        }
        if response.scrollback > lune_protocol::MUX_SCROLLBACK_ROWS_MAX {
            return Err(format!(
                "read rows scrollback {} exceeds {}",
                response.scrollback,
                lune_protocol::MUX_SCROLLBACK_ROWS_MAX
            ));
        }
        let total_rows = response.scrollback + u32::from(size.rows.get());
        if !response.lines.is_empty() {
            let line_count = u64::try_from(response.lines.len()).expect("lines len fits in u64");
            let end = u64::from(response.from) + line_count;
            if end > u64::from(total_rows) {
                return Err(format!(
                    "read rows returned {}..{end}, past {total_rows} total rows",
                    response.from
                ));
            }
        }
        let lines = response
            .lines
            .into_iter()
            .map(|line| Line::heard(Some(line), size.columns))
            .collect::<Result<Vec<_>, _>>()?;
        assert!(lines.len() <= max);
        Ok(RowsRead {
            size,
            scrollback: response.scrollback,
            from: response.from,
            lines,
            epoch: response.epoch,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parts {
    pub terminal: TerminalKey,
    pub size: Size,
    pub rows: Rows,
    pub cursor: Option<Cursor>,
    pub tracks_mouse: bool,
    pub scrollback: Scrollback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    terminal: TerminalKey,
    size: Size,
    rows: Rows,
    cursor: Option<Cursor>,
    tracks_mouse: bool,
    scrollback: Scrollback,
}

impl Frame {
    pub fn new(
        terminal: TerminalKey,
        size: Size,
        rows: Rows,
        cursor: Option<Cursor>,
        tracks_mouse: bool,
    ) -> Result<Frame, String> {
        let rows_max = usize::from(size.rows.get());
        let lines: Vec<&Line> = match &rows {
            Rows::Whole(lines) => {
                if lines.len() != rows_max {
                    return Err(format!("a frame of {} rows has {}", size.rows, lines.len()));
                }
                lines.iter().collect()
            }
            Rows::Changed(rows) => {
                validate_changed_rows(rows, size)?;
                rows.iter().map(|(_, line)| line).collect()
            }
            Rows::Scrolled { by, rows } => {
                shift_within(by.by(), size)?;
                validate_changed_rows(rows, size)?;
                validate_revealed_rows(*by, rows, size)?;
                rows.iter().map(|(_, line)| line).collect()
            }
        };
        if let Some(line) = lines
            .into_iter()
            .find(|line| line.columns() != size.columns)
        {
            let taken = line.columns();
            return Err(format!(
                "a row of {} columns has glyphs of {taken}",
                size.columns
            ));
        }
        let cursor = cursor_in_bounds(cursor, size)?;
        Ok(Frame {
            terminal,
            size,
            rows,
            cursor,
            tracks_mouse,
            scrollback: Scrollback::ZERO,
        })
    }

    #[must_use]
    pub const fn with_scrollback(mut self, scrollback: Scrollback) -> Frame {
        self.scrollback = scrollback;
        self
    }

    #[must_use]
    pub const fn scrollback_state(&self) -> Scrollback {
        self.scrollback
    }

    #[must_use]
    pub const fn scrolled_back(&self) -> u32 {
        self.scrollback.back()
    }

    #[must_use]
    pub const fn scrollback(&self) -> u32 {
        self.scrollback.kept()
    }

    #[must_use]
    pub fn terminal(&self) -> TerminalKey {
        self.terminal
    }

    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    #[must_use]
    pub fn rows(&self) -> &Rows {
        &self.rows
    }

    #[must_use]
    pub fn into_parts(self) -> Parts {
        Parts {
            terminal: self.terminal,
            size: self.size,
            rows: self.rows,
            cursor: self.cursor,
            tracks_mouse: self.tracks_mouse,
            scrollback: self.scrollback,
        }
    }

    #[must_use]
    pub fn cursor(&self) -> Option<Cursor> {
        self.cursor
    }

    #[must_use]
    pub fn tracks_mouse(&self) -> bool {
        self.tracks_mouse
    }

    pub fn coalesce(self, incoming: Frame) -> Result<Frame, String> {
        enum DeltaRows {
            Changed(Vec<(u16, Line)>),
            Scrolled {
                by: RowShift,
                rows: Vec<(u16, Line)>,
            },
        }

        assert_eq!(
            self.terminal, incoming.terminal,
            "coalesced frames belong to the same terminal"
        );
        let delta = match incoming.rows {
            Rows::Whole(_) => return Ok(incoming),
            Rows::Changed(rows) => DeltaRows::Changed(rows),
            Rows::Scrolled { by, rows } => DeltaRows::Scrolled { by, rows },
        };
        let size = incoming.size;
        if self.size != size {
            let sides = |size: Size| format!("{}x{}", size.columns, size.rows);
            let (had, got) = (sides(self.size), sides(size));
            let verb = match delta {
                DeltaRows::Changed(_) => "changes",
                DeltaRows::Scrolled { .. } => "scrolls",
            };
            return Err(format!("a frame of {got} {verb} the rows of {had}"));
        }
        let height = usize::from(size.rows.get());
        let rows = match (self.rows, delta) {
            (Rows::Whole(mut lines), DeltaRows::Changed(changed)) => {
                for (index, line) in changed {
                    lines[usize::from(index)] = line;
                }
                Rows::Whole(lines)
            }
            (Rows::Whole(mut lines), DeltaRows::Scrolled { by, rows }) => {
                by.rotate(&mut lines);
                for (index, line) in rows {
                    lines[usize::from(index)] = line;
                }
                Rows::Whole(lines)
            }
            (Rows::Changed(previous), DeltaRows::Changed(changed)) => {
                Rows::Changed(merge_changed_rows(previous, changed))
            }
            (Rows::Scrolled { by, rows: previous }, DeltaRows::Changed(changed)) => {
                Rows::Scrolled {
                    by,
                    rows: merge_changed_rows(previous, changed),
                }
            }
            (Rows::Changed(previous), DeltaRows::Scrolled { by, rows }) => Rows::Scrolled {
                by,
                rows: shift_and_overlay_rows(previous, by, rows, height)
                    .into_iter()
                    .collect(),
            },
            (
                Rows::Scrolled {
                    by: first,
                    rows: previous,
                },
                DeltaRows::Scrolled { by: second, rows },
            ) => {
                let merged = shift_and_overlay_rows(previous, second, rows, height);
                let total = first.by() + second.by();
                if total == 0 {
                    Rows::Changed(merged.into_iter().collect())
                } else if let Ok(combined) = RowShift::within(total, size.rows.cells()) {
                    Rows::Scrolled {
                        by: combined,
                        rows: merged.into_iter().collect(),
                    }
                } else {
                    assert_eq!(
                        merged.len(),
                        height,
                        "a combined scroll past the screen height covers every row"
                    );
                    Rows::Whole(merged.into_values().collect())
                }
            }
        };
        Ok(Frame {
            terminal: self.terminal,
            size,
            rows,
            cursor: incoming.cursor,
            tracks_mouse: incoming.tracks_mouse,
            scrollback: incoming.scrollback,
        })
    }

    fn heard_with<L, R, C>(
        envelope: FrameEnvelope<L, R>,
        prepare: impl FnOnce(Size) -> Result<C, String>,
        into_row: impl FnMut(R) -> (u32, Option<L>),
        mut decode_line: impl FnMut(Option<L>, Side, &C) -> Result<Line, String>,
    ) -> Result<Frame, String> {
        let terminal = TerminalKey::read(envelope.terminal)?;
        let size = size_heard("a frame", envelope.size)?;
        if envelope.scrolled_back > envelope.scrollback {
            return Err(format!(
                "a frame is {} lines back of the {} it keeps",
                envelope.scrolled_back, envelope.scrollback
            ));
        }
        let Some(scrollback) = Scrollback::new(envelope.scrollback, envelope.scrolled_back) else {
            return Err(format!(
                "a frame's {} scrollback lines exceed {}",
                envelope.scrollback,
                lune_protocol::MUX_SCROLLBACK_ROWS_MAX
            ));
        };
        assert!(scrollback.back() <= scrollback.kept());
        assert!(scrollback.kept() <= lune_protocol::MUX_SCROLLBACK_ROWS_MAX);
        let raw_rows = envelope.rows.ok_or("a frame has no rows")?;
        let context = prepare(size)?;
        let rows = rows_heard_with(raw_rows, size, into_row, |line| {
            decode_line(line, size.columns, &context)
        })?;
        let cursor = envelope
            .cursor
            .map(|cursor| cursor_heard(&cursor))
            .transpose()?;
        let cursor = cursor_in_bounds(cursor, size)?;
        if let Some(cursor) = cursor {
            assert!(cursor.row < size.rows.get());
            assert!(cursor.column < size.columns.get());
        }
        Ok(Frame {
            terminal,
            size,
            rows,
            cursor,
            tracks_mouse: envelope.mouse_tracking,
            scrollback,
        })
    }

    pub(super) fn heard(frame: api::Frame) -> Result<Frame, String> {
        let rows = frame.rows.map(|rows| match rows {
            api::frame::Rows::Whole(api::Whole { lines }) => RawRows::Whole(lines),
            api::frame::Rows::Changed(api::Changed { rows }) => RawRows::Changed(rows),
            api::frame::Rows::Scrolled(api::Scrolled { by, rows }) => {
                RawRows::Scrolled { by, rows }
            }
        });
        Frame::heard_with(
            FrameEnvelope {
                terminal: frame.terminal,
                size: frame.size,
                scrollback: frame.scrollback,
                scrolled_back: frame.scrolled_back,
                rows,
                cursor: frame.cursor,
                mouse_tracking: frame.mouse_tracking,
            },
            |_| Ok(()),
            |row| (row.index, row.line),
            |line, columns, ()| Line::heard(line, columns),
        )
    }

    pub(super) fn heard_packed(frame: api::PackedFrame) -> Result<Frame, String> {
        let raw_styles = frame.styles;
        let rows = frame.rows.map(|rows| match rows {
            api::packed_frame::Rows::Whole(api::PackedWhole { lines }) => RawRows::Whole(lines),
            api::packed_frame::Rows::Changed(api::PackedChanged { rows }) => RawRows::Changed(rows),
            api::packed_frame::Rows::Scrolled(api::PackedScrolled { by, rows }) => {
                RawRows::Scrolled { by, rows }
            }
        });
        Frame::heard_with(
            FrameEnvelope {
                terminal: frame.terminal,
                size: frame.size,
                scrollback: frame.scrollback,
                scrolled_back: frame.scrolled_back,
                rows,
                cursor: frame.cursor,
                mouse_tracking: frame.mouse_tracking,
            },
            |size| {
                let styles_max = usize::from(size.columns.get()) * usize::from(size.rows.get());
                assert!(styles_max > 0);
                assert!(styles_max <= PACKED_STYLES_MAX);
                let styles = decode_styles_with(&raw_styles, styles_max, style_from_spec)?;
                assert!(styles.len() <= styles_max);
                Ok(styles)
            },
            |row| (row.index, row.line),
            |line, columns, styles| Line::heard_packed(line, columns, styles),
        )
    }
}

struct FrameEnvelope<L, R> {
    terminal: Option<api::TerminalKey>,
    size: Option<api::Size>,
    scrollback: u32,
    scrolled_back: u32,
    rows: Option<RawRows<L, R>>,
    cursor: Option<api::Cursor>,
    mouse_tracking: bool,
}

enum RawRows<L, R> {
    Whole(Vec<L>),
    Changed(Vec<R>),
    Scrolled { by: i32, rows: Vec<R> },
}

fn rows_heard_with<L, R>(
    raw_rows: RawRows<L, R>,
    size: Size,
    into_row: impl FnMut(R) -> (u32, Option<L>),
    mut decode_line: impl FnMut(Option<L>) -> Result<Line, String>,
) -> Result<Rows, String> {
    let rows_max = usize::from(size.rows.get());
    assert!(rows_max > 0);
    assert!(rows_max <= usize::from(SIDE_MAX));
    match raw_rows {
        RawRows::Whole(lines) => {
            if lines.len() != rows_max {
                return Err(format!("a frame of {} rows has {}", size.rows, lines.len()));
            }
            let mut decoded = Vec::with_capacity(rows_max);
            for line in lines {
                let line = decode_line(Some(line))?;
                assert_eq!(line.columns(), size.columns);
                decoded.push(line);
            }
            assert_eq!(decoded.len(), rows_max);
            Ok(Rows::Whole(decoded))
        }
        RawRows::Changed(rows) => {
            let rows = changed_rows_heard_with(rows, size, into_row, decode_line)?;
            assert!(rows.len() <= rows_max);
            Ok(Rows::Changed(rows))
        }
        RawRows::Scrolled { by, rows } => {
            let by = shift_within(by, size)?;
            let rows = changed_rows_heard_with(rows, size, into_row, decode_line)?;
            validate_revealed_rows(by, &rows, size)?;
            assert!(by.count() < rows_max);
            assert!(rows.len() <= rows_max);
            Ok(Rows::Scrolled { by, rows })
        }
    }
}

fn changed_rows_heard_with<R, L>(
    rows: Vec<R>,
    size: Size,
    mut into_parts: impl FnMut(R) -> (u32, L),
    mut decode_line: impl FnMut(L) -> Result<Line, String>,
) -> Result<Vec<(u16, Line)>, String> {
    let rows_max = usize::from(size.rows.get());
    if rows.len() > rows_max {
        return Err(format!(
            "a frame of {} rows changes {}",
            size.rows,
            rows.len()
        ));
    }
    let expected_count = rows.len();
    assert!(expected_count <= rows_max);
    let mut seen = vec![false; rows_max];
    let mut changed = Vec::with_capacity(expected_count);
    for row in rows {
        let (raw_index, line) = into_parts(row);
        let index = u16::try_from(raw_index)
            .ok()
            .filter(|it| *it < size.rows.get())
            .ok_or_else(|| format!("a frame has no row {raw_index}"))?;
        assert!(index < size.rows.get());
        if std::mem::replace(&mut seen[usize::from(index)], true) {
            return Err(format!("a frame changes row {index} twice"));
        }
        let line = decode_line(line)?;
        assert_eq!(line.columns(), size.columns);
        changed.push((index, line));
    }
    assert_eq!(changed.len(), expected_count);
    assert!(changed.len() <= rows_max);
    Ok(changed)
}

fn merge_changed_rows(previous: Vec<(u16, Line)>, incoming: Vec<(u16, Line)>) -> Vec<(u16, Line)> {
    let mut merged: BTreeMap<u16, Line> = previous.into_iter().collect();
    for (index, line) in incoming {
        merged.insert(index, line);
    }
    merged.into_iter().collect()
}

fn shift_and_overlay_rows(
    previous: Vec<(u16, Line)>,
    by: RowShift,
    incoming: Vec<(u16, Line)>,
    height: usize,
) -> BTreeMap<u16, Line> {
    let mut merged = BTreeMap::new();
    let shift = by.count();
    for (source, line) in previous {
        let source = usize::from(source);
        let destination = match by {
            RowShift::Up(_) => source.checked_sub(shift),
            RowShift::Down(_) => source.checked_add(shift).filter(|row| *row < height),
        };
        if let Some(destination) = destination {
            let index = u16::try_from(destination).expect("shifted row index fits in u16");
            merged.insert(index, line);
        }
    }
    for (index, line) in incoming {
        merged.insert(index, line);
    }
    merged
}

fn shift_within(by: i32, size: Size) -> Result<RowShift, String> {
    RowShift::within(by, size.rows.cells()).map_err(|error| error.to_string())
}

fn validate_revealed_rows(by: RowShift, rows: &[(u16, Line)], size: Size) -> Result<(), String> {
    let said = rows.iter().map(|(index, _)| usize::from(*index));
    by.said_by(said, usize::from(size.rows.get()))
        .map_err(|error| error.to_string())
}

fn validate_changed_rows(rows: &[(u16, Line)], size: Size) -> Result<(), String> {
    let rows_max = usize::from(size.rows.get());
    if rows.len() > rows_max {
        return Err(format!(
            "a frame of {} rows changes {}",
            size.rows,
            rows.len()
        ));
    }
    let mut changed = vec![false; rows_max];
    for (index, _) in rows {
        let Some(seen) = changed.get_mut(usize::from(*index)) else {
            return Err(format!("a frame has no row {index}"));
        };
        if std::mem::replace(seen, true) {
            return Err(format!("a frame changes row {index} twice"));
        }
    }
    Ok(())
}

fn cursor_in_bounds(cursor: Option<Cursor>, size: Size) -> Result<Option<Cursor>, String> {
    if let Some(cursor) = cursor
        && (cursor.row >= size.rows.get() || cursor.column >= size.columns.get())
    {
        let at = format!("{}:{}", cursor.row, cursor.column);
        return Err(format!("the cursor is off the frame, at {at}"));
    }
    Ok(cursor)
}

fn cursor_heard(cursor: &api::Cursor) -> Result<Cursor, String> {
    let off = || {
        format!(
            "the cursor is off the frame, at {}:{}",
            cursor.row, cursor.column
        )
    };
    let row = u16::try_from(cursor.row).map_err(|_| off())?;
    let column = u16::try_from(cursor.column).map_err(|_| off())?;
    let shape = match api::CursorShape::try_from(cursor.shape) {
        Ok(api::CursorShape::Block) => CursorShape::Block,
        Ok(api::CursorShape::Bar) => CursorShape::Bar,
        Ok(api::CursorShape::Underline) => CursorShape::Underline,
        Ok(api::CursorShape::BlockHollow) => CursorShape::BlockHollow,
        Ok(api::CursorShape::Unspecified) | Err(_) => {
            return Err("the cursor does not say its shape".to_owned());
        }
    };
    Ok(Cursor {
        row,
        column,
        shape,
        blinking: cursor.blinking,
    })
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU16, NonZeroU32};

    use super::*;
    use crate::mux::own::OwnMade;

    fn key() -> TerminalKey {
        TerminalKey {
            id: NonZeroU32::new(2).unwrap(),
            made: OwnMade::from_nanos(60),
        }
    }

    fn narrow(grapheme: &str) -> api::Glyph {
        let shows = api::glyph::Shows::Narrow(api::Narrow {
            grapheme: grapheme.to_owned(),
        });
        api::Glyph {
            shows: Some(shows),
            style: None,
        }
    }

    fn wide(grapheme: &str) -> api::Glyph {
        let shows = api::glyph::Shows::Wide(api::Wide {
            grapheme: grapheme.to_owned(),
        });
        api::Glyph {
            shows: Some(shows),
            style: None,
        }
    }

    fn frame(columns: u32, lines: Vec<api::Line>) -> api::Frame {
        let rows = u32::try_from(lines.len()).unwrap();
        api::Frame {
            terminal: Some(key().said()),
            size: Some(api::Size { columns, rows }),
            rows: Some(api::frame::Rows::Whole(api::Whole { lines })),
            cursor: None,
            ..api::Frame::default()
        }
    }

    #[test]
    fn a_frame_reads_where_its_rows_add_up_to_its_size() {
        let line = |glyphs: Vec<api::Glyph>, ending: api::Ending| api::Line {
            glyphs,
            ending: ending.into(),
        };
        let read = Frame::heard(frame(
            3,
            vec![
                line(vec![narrow("a"), wide("日")], api::Ending::Here),
                line(vec![narrow("a"), narrow("b")], api::Ending::WrapsWide),
                line(
                    vec![narrow("a"), narrow("b"), narrow("c")],
                    api::Ending::Wraps,
                ),
            ],
        ))
        .unwrap();
        let Rows::Whole(lines) = &read.rows else {
            panic!("whole rows")
        };
        let two = Shows::Wide(Grapheme::new("日".to_owned()).unwrap());
        assert_eq!(lines[0].glyphs()[1].shows, two);
        assert!(!lines[0].wraps());
        assert!(lines[1].wraps_wide());
        assert!(
            lines[1].wraps(),
            "a wide glyph that wraps early wraps its row"
        );
        assert!(lines[2].wraps());
        assert!(!lines[2].wraps_wide());
        let unsaid = Frame::heard(frame(
            3,
            vec![line(vec![narrow("a")], api::Ending::Unspecified)],
        ));
        assert_eq!(
            unsaid.unwrap_err(),
            "a row of a frame does not say how it ends"
        );
        let unknown = api::Line {
            glyphs: vec![narrow("a")],
            ending: 9,
        };
        assert!(
            Frame::heard(frame(1, vec![unknown])).is_err(),
            "nor in a word of a newer mux's"
        );
        let short = Frame::heard(frame(3, vec![line(vec![narrow("a")], api::Ending::Here)]));
        assert_eq!(short.unwrap_err(), "a row of 3 columns has glyphs of 1");
        let long = vec![line(vec![narrow("a"), wide("日")], api::Ending::Here)];
        let long = Frame::heard(frame(2, long));
        assert_eq!(long.unwrap_err(), "a row of 2 columns has glyphs of 3");
    }

    #[test]
    fn a_frame_that_does_not_fit_its_size_does_not_read() {
        let row = api::Line {
            glyphs: vec![narrow("a")],
            ending: api::Ending::Here.into(),
        };
        let mut two = frame(1, vec![row.clone(), row.clone()]);
        two.size = Some(api::Size {
            columns: 1,
            rows: 1,
        });
        assert_eq!(Frame::heard(two).unwrap_err(), "a frame of 1 rows has 2");
        let nobody = api::Frame {
            terminal: None,
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(Frame::heard(nobody).unwrap_err(), "a terminal with no key");
        let changed = api::Changed {
            rows: vec![api::Row {
                index: 1,
                line: Some(row.clone()),
            }],
        };
        let past = api::Frame {
            rows: Some(api::frame::Rows::Changed(changed)),
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(Frame::heard(past).unwrap_err(), "a frame has no row 1");
        let twice = |index| api::Row {
            index,
            line: Some(row.clone()),
        };
        let too_many = api::Frame {
            rows: Some(api::frame::Rows::Changed(api::Changed {
                rows: vec![twice(0), twice(0)],
            })),
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(
            Frame::heard(too_many).unwrap_err(),
            "a frame of 1 rows changes 2"
        );
        let changed = api::Changed {
            rows: vec![twice(0), twice(0)],
        };
        let again = api::Frame {
            size: Some(api::Size {
                columns: 1,
                rows: 2,
            }),
            rows: Some(api::frame::Rows::Changed(changed)),
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(
            Frame::heard(again).unwrap_err(),
            "a frame changes row 0 twice"
        );
        let cursor = Some(api::Cursor {
            row: 0,
            column: 1,
            shape: api::CursorShape::Block.into(),
            blinking: false,
        });
        let off = api::Frame {
            cursor,
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(
            Frame::heard(off).unwrap_err(),
            "the cursor is off the frame, at 0:1"
        );
        let unsaid_shape = Some(api::Cursor {
            row: 0,
            column: 0,
            ..api::Cursor::default()
        });
        let unsaid = api::Frame {
            cursor: unsaid_shape,
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(
            Frame::heard(unsaid).unwrap_err(),
            "the cursor does not say its shape"
        );
        let unknown_shape = Some(api::Cursor {
            row: 0,
            column: 0,
            shape: 99,
            blinking: false,
        });
        let unknown = api::Frame {
            cursor: unknown_shape,
            ..frame(1, vec![row.clone()])
        };
        assert_eq!(
            Frame::heard(unknown).unwrap_err(),
            "the cursor does not say its shape"
        );
        let none = api::Frame {
            size: Some(api::Size {
                columns: 0,
                rows: 1,
            }),
            ..frame(1, vec![row])
        };
        assert_eq!(Frame::heard(none).unwrap_err(), "a frame's columns are 0");
        let escape = api::Line {
            glyphs: vec![narrow("\u{1b}")],
            ending: api::Ending::Here.into(),
        };
        assert!(
            Frame::heard(frame(1, vec![escape]))
                .unwrap_err()
                .contains("control character")
        );
        let past_scrollback = api::Frame {
            scrolled_back: 4,
            scrollback: 3,
            ..frame(
                1,
                vec![api::Line {
                    glyphs: vec![narrow("a")],
                    ending: api::Ending::Here.into(),
                }],
            )
        };
        assert_eq!(
            Frame::heard(past_scrollback).unwrap_err(),
            "a frame is 4 lines back of the 3 it keeps"
        );
    }

    #[test]
    fn a_glyph_of_a_colour_no_terminal_has_does_not_read() {
        let no_underline = api::Style {
            underline: api::Underline::None.into(),
            ..api::Style::default()
        };
        let coloured = |is| {
            let foreground = Some(api::Colour { is });
            let style = Some(api::Style {
                foreground,
                ..no_underline
            });
            glyph(api::Glyph {
                style,
                ..narrow("a")
            })
        };
        let foreground = |glyph: Result<Glyph, String>| glyph.unwrap().style.foreground;
        let rgb = |red| {
            Some(api::colour::Is::Rgb(api::Rgb {
                red,
                green: 0,
                blue: 255,
            }))
        };
        let palette = foreground(coloured(Some(api::colour::Is::Palette(255))));
        assert_eq!(palette, Some(Colour::Palette(255)));
        assert_eq!(
            foreground(coloured(rgb(255))),
            Some(Colour::Rgb([255, 0, 255]))
        );
        assert!(
            coloured(Some(api::colour::Is::Palette(256)))
                .unwrap_err()
                .contains("none a")
        );
        assert!(
            coloured(rgb(256))
                .unwrap_err()
                .contains("is of none a terminal has")
        );
        assert_eq!(coloured(None).unwrap_err(), "a colour is none");
        let plain = glyph(api::Glyph {
            style: Some(no_underline),
            ..narrow("a")
        });
        assert_eq!(plain, glyph(narrow("a")));
        assert_eq!(glyph(narrow("a")).unwrap().style, Style::PLAIN);
        assert_eq!(Style::PLAIN, Style::default());
        let unsaid = glyph(api::Glyph {
            style: Some(api::Style::default()),
            ..narrow("a")
        });
        assert_eq!(
            unsaid.unwrap_err(),
            "a glyph's style does not say its underline"
        );
        let unknown = api::Style {
            underline: 99,
            ..api::Style::default()
        };
        let unknown = glyph(api::Glyph {
            style: Some(unknown),
            ..narrow("a")
        });
        assert_eq!(
            unknown.unwrap_err(),
            "a glyph's style does not say its underline"
        );
    }

    #[test]
    fn a_frame_is_made_only_of_its_size() {
        let size = Size {
            columns: Side::new(2).unwrap(),
            rows: Side::MIN,
        };
        let line = |columns: u16| {
            let glyph = Glyph {
                shows: Shows::Blank,
                style: Style::PLAIN,
            };
            let glyphs = vec![glyph; usize::from(columns)];
            Line::new(glyphs, Ending::Here, Side::new(columns).unwrap()).unwrap()
        };
        let two = line(2);
        let cursor = |column| {
            Some(Cursor {
                row: 0,
                column,
                shape: CursorShape::Bar,
                blinking: false,
            })
        };
        let made = |rows, cursor| Frame::new(key(), size, rows, cursor, false);
        assert!(made(Rows::Whole(vec![two.clone()]), cursor(1)).is_ok());
        let none = made(Rows::Whole(Vec::new()), None);
        assert_eq!(none.unwrap_err(), "a frame of 1 rows has 0");
        let past = made(Rows::Changed(vec![(1, two.clone())]), None);
        assert_eq!(past.unwrap_err(), "a frame has no row 1");
        let too_many = made(
            Rows::Changed(vec![(0, two.clone()), (0, two.clone())]),
            None,
        );
        assert_eq!(too_many.unwrap_err(), "a frame of 1 rows changes 2");
        let two_rows = Size {
            columns: Side::new(2).unwrap(),
            rows: Side::new(2).unwrap(),
        };
        let twice = Frame::new(
            key(),
            two_rows,
            Rows::Changed(vec![(0, two.clone()), (0, two.clone())]),
            None,
            false,
        );
        assert_eq!(twice.unwrap_err(), "a frame changes row 0 twice");
        let off = made(Rows::Whole(vec![two]), cursor(2));
        assert_eq!(off.unwrap_err(), "the cursor is off the frame, at 0:2");
        let narrow = made(Rows::Whole(vec![line(1)]), None);
        assert_eq!(narrow.unwrap_err(), "a row of 2 columns has glyphs of 1");
        assert!(
            Grapheme::new("\u{1b}[2J".to_owned())
                .unwrap_err()
                .to_string()
                .contains("control character")
        );
        assert_eq!(
            Grapheme::new(String::new()).unwrap_err().to_string(),
            "a glyph has no grapheme"
        );
    }

    #[test]
    fn a_size_is_held_to_what_the_server_takes() {
        let cells = |count| NonZeroU16::new(count).unwrap();
        let size = Size::within(cells(4000), cells(30));
        assert_eq!((size.columns.get(), size.rows.get()), (SIDE_MAX, 30));
    }

    #[test]
    fn a_copied_event_requires_a_key_and_bounded_non_empty_text() {
        let heard = Copied::heard(api::Copied {
            terminal: Some(key().said()),
            text: "copied text".to_owned(),
        })
        .unwrap();
        assert_eq!(
            heard.into_parts(),
            (key(), ClipboardText::new("copied text".to_owned()).unwrap())
        );

        let missing = Copied::heard(api::Copied {
            terminal: None,
            text: "x".to_owned(),
        });
        assert_eq!(missing.unwrap_err(), "a terminal with no key");

        let empty = Copied::heard(api::Copied {
            terminal: Some(key().said()),
            text: String::new(),
        });
        assert_eq!(empty.unwrap_err(), "a copy has no text");

        let huge = Copied::heard(api::Copied {
            terminal: Some(key().said()),
            text: "a".repeat(lune_protocol::CLIPBOARD_BYTES_MAX + 1),
        });
        assert!(huge.unwrap_err().contains("over"));
    }

    #[test]
    fn a_scrolled_frame_validates_shift_range_and_row_indices() {
        let size_proto = Some(api::Size {
            columns: 2,
            rows: 3,
        });
        let row_proto = |index: u32, ch: &str| api::Row {
            index,
            line: Some(api::Line {
                glyphs: vec![narrow(ch), narrow(" ")],
                ending: api::Ending::Here.into(),
            }),
        };
        let frame_proto = |by: i32, rows: Vec<api::Row>| api::Frame {
            terminal: Some(key().said()),
            size: size_proto,
            rows: Some(api::frame::Rows::Scrolled(api::Scrolled { by, rows })),
            cursor: None,
            clusters: true,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 0,
        };

        let up = Frame::heard(frame_proto(1, vec![row_proto(2, "a")])).unwrap();
        assert!(matches!(
            up.rows(),
            Rows::Scrolled { by, rows } if by.by() == 1 && rows.len() == 1 && rows[0].0 == 2
        ));

        let down =
            Frame::heard(frame_proto(-2, vec![row_proto(0, "x"), row_proto(1, "y")])).unwrap();
        assert!(matches!(
            down.rows(),
            Rows::Scrolled { by, rows } if by.by() == -2 && rows.len() == 2
        ));

        assert_eq!(
            Frame::heard(frame_proto(0, vec![row_proto(0, "a")])).unwrap_err(),
            "a scrolled frame shifts by 0 rows"
        );
        assert_eq!(
            Frame::heard(frame_proto(3, vec![row_proto(0, "a")])).unwrap_err(),
            "a frame of 3 rows cannot scroll by 3"
        );
        assert_eq!(
            Frame::heard(frame_proto(-3, vec![row_proto(0, "a")])).unwrap_err(),
            "a frame of 3 rows cannot scroll by -3"
        );
        assert_eq!(
            Frame::heard(frame_proto(i32::MIN, vec![row_proto(0, "a")])).unwrap_err(),
            format!("a frame of 3 rows cannot scroll by {}", i32::MIN)
        );
        assert_eq!(
            Frame::heard(frame_proto(1, vec![row_proto(3, "a")])).unwrap_err(),
            "a frame has no row 3"
        );
        assert_eq!(
            Frame::heard(frame_proto(1, vec![row_proto(2, "a"), row_proto(2, "b")])).unwrap_err(),
            "a frame changes row 2 twice"
        );
        assert_eq!(
            Frame::heard(frame_proto(2, vec![row_proto(0, "a"), row_proto(2, "b")])).unwrap_err(),
            "a frame scrolled by 2 says 1 of the rows it reveals"
        );
        assert_eq!(
            Frame::heard(frame_proto(-1, Vec::new())).unwrap_err(),
            "a frame scrolled by -1 says 0 of the rows it reveals"
        );

        let three_rows = Size {
            columns: Side::new(2).unwrap(),
            rows: Side::new(3).unwrap(),
        };
        let two = Line::new(
            vec![
                Glyph {
                    shows: Shows::Blank,
                    style: Style::PLAIN,
                };
                2
            ],
            Ending::Here,
            Side::new(2).unwrap(),
        )
        .unwrap();
        assert!(
            Frame::new(
                key(),
                three_rows,
                Rows::Scrolled {
                    by: RowShift::Up(NonZeroU16::MIN),
                    rows: vec![(2, two.clone())],
                },
                None,
                false,
            )
            .is_ok()
        );
        assert_eq!(
            Frame::new(
                key(),
                three_rows,
                Rows::Scrolled {
                    by: RowShift::Up(NonZeroU16::new(3).unwrap()),
                    rows: vec![(2, two.clone())],
                },
                None,
                false,
            )
            .unwrap_err(),
            "a frame of 3 rows cannot scroll by 3"
        );
        assert_eq!(
            Frame::new(
                key(),
                three_rows,
                Rows::Scrolled {
                    by: RowShift::Down(NonZeroU16::MIN),
                    rows: vec![(2, two)],
                },
                None,
                false,
            )
            .unwrap_err(),
            "a frame scrolled by -1 says 0 of the rows it reveals"
        );
    }

    fn text_line(text: &str, columns: u16) -> Line {
        let side = Side::new(columns).unwrap();
        let mut glyphs: Vec<Glyph> = text
            .chars()
            .map(|ch| Glyph {
                shows: Shows::Narrow(Grapheme::new(ch.to_string()).unwrap()),
                style: Style::PLAIN,
            })
            .collect();
        while glyphs.len() < usize::from(columns) {
            glyphs.push(Glyph {
                shows: Shows::Blank,
                style: Style::PLAIN,
            });
        }
        Line::new(glyphs, Ending::Here, side).unwrap()
    }

    fn apply_frame(screen: &mut Vec<Line>, frame: &Frame) {
        match frame.rows() {
            Rows::Whole(lines) => *screen = lines.clone(),
            Rows::Changed(rows) => {
                for (index, line) in rows {
                    screen[usize::from(*index)] = line.clone();
                }
            }
            Rows::Scrolled { by, rows } => {
                by.rotate(screen);
                for (index, line) in rows {
                    screen[usize::from(*index)] = line.clone();
                }
            }
        }
    }

    #[test]
    fn coalescing_frames_is_lossless_across_whole_changed_scrolled_and_size_changes() {
        let size = Size {
            columns: Side::new(4).unwrap(),
            rows: Side::new(4).unwrap(),
        };
        let line = |text: &str| text_line(text, 4);
        let initial = vec![line("row0"), line("row1"), line("row2"), line("row3")];
        let cursor_a = Some(Cursor {
            row: 1,
            column: 2,
            shape: CursorShape::Block,
            blinking: false,
        });
        let cursor_b = Some(Cursor {
            row: 3,
            column: 1,
            shape: CursorShape::Bar,
            blinking: true,
        });
        let scroll_a = Scrollback::new(10, 2).unwrap();
        let scroll_b = Scrollback::new(25, 0).unwrap();

        let whole_a = Frame::new(key(), size, Rows::Whole(initial.clone()), cursor_a, false)
            .unwrap()
            .with_scrollback(scroll_a);
        let changed_b = Frame::new(
            key(),
            size,
            Rows::Changed(vec![(1, line("mod1")), (3, line("mod3"))]),
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        let merged_whole = whole_a.clone().coalesce(changed_b.clone()).unwrap();
        assert_eq!(merged_whole.cursor(), cursor_b);
        assert!(merged_whole.tracks_mouse());
        assert_eq!(merged_whole.scrollback_state(), scroll_b);
        assert_eq!(
            merged_whole.rows(),
            &Rows::Whole(vec![line("row0"), line("mod1"), line("row2"), line("mod3")])
        );

        let changed_a = Frame::new(
            key(),
            size,
            Rows::Changed(vec![(0, line("chg0")), (1, line("chg1"))]),
            cursor_a,
            false,
        )
        .unwrap()
        .with_scrollback(scroll_a);
        let merged_changed = changed_a.clone().coalesce(changed_b.clone()).unwrap();
        assert_eq!(merged_changed.cursor(), cursor_b);
        assert!(merged_changed.tracks_mouse());
        assert_eq!(merged_changed.scrollback_state(), scroll_b);
        assert_eq!(
            merged_changed.rows(),
            &Rows::Changed(vec![
                (0, line("chg0")),
                (1, line("mod1")),
                (3, line("mod3")),
            ])
        );

        let whole_replacement = Frame::new(
            key(),
            size,
            Rows::Whole(vec![line("new0"), line("new1"), line("new2"), line("new3")]),
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        assert_eq!(
            changed_a.clone().coalesce(whole_replacement.clone()),
            Ok(whole_replacement)
        );

        let resized = Size {
            columns: Side::new(3).unwrap(),
            rows: Side::new(2).unwrap(),
        };
        let resized_frame = Frame::new(
            key(),
            resized,
            Rows::Whole(vec![text_line("aa", 3), text_line("bb", 3)]),
            None,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        assert_eq!(
            whole_a.clone().coalesce(resized_frame.clone()),
            Ok(resized_frame.clone())
        );

        let resized_changed = Frame::new(
            key(),
            resized,
            Rows::Changed(vec![(0, text_line("cc", 3))]),
            None,
            false,
        )
        .unwrap();
        assert!(
            whole_a.clone().coalesce(resized_changed).is_err(),
            "a changed frame cannot coalesce across a size change"
        );
        let resized_scrolled = Frame::new(
            key(),
            resized,
            Rows::Scrolled {
                by: RowShift::Up(NonZeroU16::new(1).unwrap()),
                rows: vec![(1, text_line("dd", 3))],
            },
            None,
            false,
        )
        .unwrap();
        assert!(
            whole_a.clone().coalesce(resized_scrolled).is_err(),
            "a scrolled frame cannot coalesce across a size change"
        );
        assert!(
            resized_frame.coalesce(changed_b.clone()).is_err(),
            "a delta targeting an older size cannot discard a pending resize"
        );

        let scrolled_up_1 = Frame::new(
            key(),
            size,
            Rows::Scrolled {
                by: RowShift::Up(NonZeroU16::new(1).unwrap()),
                rows: vec![(0, line("top0")), (3, line("rev3"))],
            },
            cursor_a,
            false,
        )
        .unwrap()
        .with_scrollback(scroll_a);
        let scrolled_down_1 = Frame::new(
            key(),
            size,
            Rows::Scrolled {
                by: RowShift::Down(NonZeroU16::new(1).unwrap()),
                rows: vec![(0, line("rev0"))],
            },
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        let scrolled_up_2 = Frame::new(
            key(),
            size,
            Rows::Scrolled {
                by: RowShift::Up(NonZeroU16::new(2).unwrap()),
                rows: vec![(2, line("up2a")), (3, line("up2b"))],
            },
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        let scrolled_down_2 = Frame::new(
            key(),
            size,
            Rows::Scrolled {
                by: RowShift::Down(NonZeroU16::new(2).unwrap()),
                rows: vec![(0, line("dn2a")), (1, line("dn2b"))],
            },
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        let scrolled_up_3 = Frame::new(
            key(),
            size,
            Rows::Scrolled {
                by: RowShift::Up(NonZeroU16::new(3).unwrap()),
                rows: vec![(1, line("up3a")), (2, line("up3b")), (3, line("up3c"))],
            },
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);
        let scrolled_down_3 = Frame::new(
            key(),
            size,
            Rows::Scrolled {
                by: RowShift::Down(NonZeroU16::new(3).unwrap()),
                rows: vec![(0, line("dn3a")), (1, line("dn3b")), (2, line("dn3c"))],
            },
            cursor_b,
            true,
        )
        .unwrap()
        .with_scrollback(scroll_b);

        let pairs = [
            (whole_a.clone(), scrolled_up_1.clone()),
            (changed_a.clone(), scrolled_up_1.clone()),
            (changed_a.clone(), scrolled_down_1.clone()),
            (scrolled_up_1.clone(), changed_b.clone()),
            (scrolled_up_1.clone(), scrolled_down_1.clone()),
            (scrolled_up_2.clone(), scrolled_down_1.clone()),
            (scrolled_down_2.clone(), scrolled_up_1.clone()),
            (scrolled_up_1.clone(), scrolled_up_2.clone()),
            (scrolled_up_2.clone(), scrolled_up_3.clone()),
            (scrolled_down_2.clone(), scrolled_down_3.clone()),
        ];
        for (first, second) in pairs {
            let mut sequential = initial.clone();
            apply_frame(&mut sequential, &first);
            apply_frame(&mut sequential, &second);

            let coalesced = first.coalesce(second.clone()).unwrap();
            let validated = Frame::new(
                coalesced.terminal(),
                coalesced.size(),
                coalesced.rows().clone(),
                coalesced.cursor(),
                coalesced.tracks_mouse(),
            )
            .expect("coalesced frame preserves Frame invariants");
            assert_eq!(validated.rows(), coalesced.rows());
            assert_eq!(coalesced.cursor(), second.cursor());
            assert_eq!(coalesced.tracks_mouse(), second.tracks_mouse());
            assert_eq!(coalesced.scrollback_state(), second.scrollback_state());

            let mut combined = initial.clone();
            apply_frame(&mut combined, &coalesced);
            assert_eq!(combined, sequential);
        }
    }

    #[test]
    fn packed_frame_round_trip_matches_legacy_cell_for_cell() {
        use lune_protocol::packed_frame::{
            CellRef, PackedColour, PackedEnding, PackedUnderline, StyleSpec, StyleTable,
            encode_line,
        };

        enum TestCell {
            Blank,
            Narrow(Grapheme),
            Wide(Grapheme),
        }

        impl TestCell {
            fn narrow(text: &str) -> Self {
                Self::Narrow(Grapheme::from_str(text).unwrap())
            }

            fn wide(text: &str) -> Self {
                Self::Wide(Grapheme::from_str(text).unwrap())
            }

            fn as_ref(&self) -> CellRef<'_> {
                match self {
                    Self::Blank => CellRef::Blank,
                    Self::Narrow(grapheme) => CellRef::Narrow(grapheme),
                    Self::Wide(grapheme) => CellRef::Wide(grapheme),
                }
            }
        }

        fn api_colour(colour: Option<PackedColour>) -> Option<api::Colour> {
            match colour? {
                PackedColour::Palette(index) => Some(api::Colour {
                    is: Some(api::colour::Is::Palette(u32::from(index))),
                }),
                PackedColour::Rgb([red, green, blue]) => Some(api::Colour {
                    is: Some(api::colour::Is::Rgb(api::Rgb {
                        red: u32::from(red),
                        green: u32::from(green),
                        blue: u32::from(blue),
                    })),
                }),
            }
        }

        fn api_underline(underline: PackedUnderline) -> i32 {
            match underline {
                PackedUnderline::None => api::Underline::None.into(),
                PackedUnderline::Single => api::Underline::Single.into(),
                PackedUnderline::Double => api::Underline::Double.into(),
                PackedUnderline::Curly => api::Underline::Curly.into(),
                PackedUnderline::Dotted => api::Underline::Dotted.into(),
                PackedUnderline::Dashed => api::Underline::Dashed.into(),
            }
        }

        fn api_style(spec: StyleSpec) -> Option<api::Style> {
            if spec == StyleSpec::PLAIN {
                return None;
            }
            Some(api::Style {
                foreground: api_colour(spec.foreground),
                background: api_colour(spec.background),
                underline_colour: api_colour(spec.underline_colour),
                bold: spec.bold,
                italic: spec.italic,
                faint: spec.faint,
                blink: spec.blink,
                inverse: spec.inverse,
                invisible: spec.invisible,
                strikethrough: spec.strikethrough,
                overline: spec.overline,
                underline: api_underline(spec.underline),
            })
        }

        fn build_pair(
            rows: &[(PackedEnding, Vec<(TestCell, StyleSpec)>)],
            table: &mut StyleTable,
        ) -> (Vec<api::Line>, Vec<api::PackedLine>) {
            let mut legacy = Vec::with_capacity(rows.len());
            let mut packed = Vec::with_capacity(rows.len());
            for (ending, cells) in rows {
                let glyphs = cells
                    .iter()
                    .map(|(cell, style)| {
                        let shows = match cell {
                            TestCell::Blank => api::glyph::Shows::Blank(api::Blank {}),
                            TestCell::Narrow(grapheme) => api::glyph::Shows::Narrow(api::Narrow {
                                grapheme: grapheme.as_str().to_owned(),
                            }),
                            TestCell::Wide(grapheme) => api::glyph::Shows::Wide(api::Wide {
                                grapheme: grapheme.as_str().to_owned(),
                            }),
                        };
                        api::Glyph {
                            shows: Some(shows),
                            style: api_style(*style),
                        }
                    })
                    .collect();
                legacy.push(api::Line {
                    glyphs,
                    ending: ending.to_api().into(),
                });

                packed.push(encode_line(*ending, cells, table, |(cell, style)| {
                    (cell.as_ref(), *style)
                }));
            }
            (legacy, packed)
        }

        let rgb_style = StyleSpec {
            foreground: Some(PackedColour::Rgb([12, 34, 56])),
            background: Some(PackedColour::Rgb([200, 210, 220])),
            underline_colour: Some(PackedColour::Rgb([255, 0, 128])),
            bold: true,
            italic: true,
            faint: false,
            blink: true,
            inverse: false,
            invisible: false,
            strikethrough: true,
            overline: true,
            underline: PackedUnderline::Curly,
        };
        let palette_style = StyleSpec {
            foreground: Some(PackedColour::Palette(7)),
            background: Some(PackedColour::Palette(255)),
            underline_colour: Some(PackedColour::Palette(0)),
            bold: false,
            italic: false,
            faint: true,
            blink: false,
            inverse: true,
            invisible: true,
            strikethrough: false,
            overline: false,
            underline: PackedUnderline::Dashed,
        };
        let underlines = [
            PackedUnderline::None,
            PackedUnderline::Single,
            PackedUnderline::Double,
            PackedUnderline::Curly,
            PackedUnderline::Dotted,
            PackedUnderline::Dashed,
        ];

        let plain = StyleSpec::PLAIN;
        let row0 = vec![
            (TestCell::narrow("H"), plain),
            (TestCell::narrow("i"), plain),
            (TestCell::Blank, plain),
            (TestCell::Blank, rgb_style),
            (TestCell::narrow("R"), rgb_style),
            (TestCell::narrow("G"), palette_style),
            (TestCell::Blank, plain),
            (TestCell::Blank, plain),
        ];
        let row1 = vec![
            (TestCell::wide("日"), rgb_style),
            (TestCell::wide("👨‍👩‍👧‍👦"), plain),
            (TestCell::narrow("a\u{0301}"), palette_style),
            (TestCell::narrow("x"), plain),
            (TestCell::Blank, plain),
            (TestCell::Blank, plain),
        ];
        let row2_wraps_wide = vec![
            (
                TestCell::narrow("a"),
                StyleSpec {
                    underline: underlines[0],
                    ..plain
                },
            ),
            (
                TestCell::narrow("b"),
                StyleSpec {
                    underline: underlines[1],
                    ..plain
                },
            ),
            (
                TestCell::narrow("c"),
                StyleSpec {
                    underline: underlines[2],
                    ..plain
                },
            ),
            (
                TestCell::narrow("d"),
                StyleSpec {
                    underline: underlines[3],
                    ..plain
                },
            ),
            (
                TestCell::narrow("e"),
                StyleSpec {
                    underline: underlines[4],
                    ..plain
                },
            ),
            (
                TestCell::narrow("f"),
                StyleSpec {
                    underline: underlines[5],
                    ..plain
                },
            ),
            (TestCell::Blank, plain),
        ];

        let raw_rows = vec![
            (PackedEnding::Here, row0),
            (PackedEnding::Wraps, row1),
            (PackedEnding::WrapsWide, row2_wraps_wide),
        ];

        let cursor = Some(api::Cursor {
            row: 1,
            column: 4,
            shape: api::CursorShape::Bar.into(),
            blinking: true,
        });
        let size = Some(api::Size {
            columns: 8,
            rows: 3,
        });

        let mut table = StyleTable::new();
        let (legacy_lines, packed_lines) = build_pair(&raw_rows, &mut table);
        let styles = table.into_styles();

        let whole_legacy = Frame::heard(api::Frame {
            terminal: Some(key().said()),
            size,
            rows: Some(api::frame::Rows::Whole(api::Whole {
                lines: legacy_lines.clone(),
            })),
            cursor,
            clusters: true,
            mouse_tracking: true,
            scrolled_back: 2,
            scrollback: 50,
        })
        .unwrap();
        let whole_packed = Frame::heard_packed(api::PackedFrame {
            terminal: Some(key().said()),
            size,
            styles: styles.clone(),
            rows: Some(api::packed_frame::Rows::Whole(api::PackedWhole {
                lines: packed_lines.clone(),
            })),
            cursor,
            clusters: true,
            mouse_tracking: true,
            scrolled_back: 2,
            scrollback: 50,
        })
        .unwrap();
        assert_eq!(whole_packed, whole_legacy);

        let changed_legacy = Frame::heard(api::Frame {
            terminal: Some(key().said()),
            size,
            rows: Some(api::frame::Rows::Changed(api::Changed {
                rows: vec![
                    api::Row {
                        index: 0,
                        line: Some(legacy_lines[0].clone()),
                    },
                    api::Row {
                        index: 2,
                        line: Some(legacy_lines[2].clone()),
                    },
                ],
            })),
            cursor,
            clusters: false,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 10,
        })
        .unwrap();
        let changed_packed = Frame::heard_packed(api::PackedFrame {
            terminal: Some(key().said()),
            size,
            styles: styles.clone(),
            rows: Some(api::packed_frame::Rows::Changed(api::PackedChanged {
                rows: vec![
                    api::PackedRow {
                        index: 0,
                        line: Some(packed_lines[0].clone()),
                    },
                    api::PackedRow {
                        index: 2,
                        line: Some(packed_lines[2].clone()),
                    },
                ],
            })),
            cursor,
            clusters: false,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 10,
        })
        .unwrap();
        assert_eq!(changed_packed, changed_legacy);

        let scrolled_legacy = Frame::heard(api::Frame {
            terminal: Some(key().said()),
            size,
            rows: Some(api::frame::Rows::Scrolled(api::Scrolled {
                by: -1,
                rows: vec![api::Row {
                    index: 0,
                    line: Some(legacy_lines[2].clone()),
                }],
            })),
            cursor: None,
            clusters: true,
            mouse_tracking: true,
            scrolled_back: 1,
            scrollback: 25,
        })
        .unwrap();
        let scrolled_packed = Frame::heard_packed(api::PackedFrame {
            terminal: Some(key().said()),
            size,
            styles,
            rows: Some(api::packed_frame::Rows::Scrolled(api::PackedScrolled {
                by: -1,
                rows: vec![api::PackedRow {
                    index: 0,
                    line: Some(packed_lines[2].clone()),
                }],
            })),
            cursor: None,
            clusters: true,
            mouse_tracking: true,
            scrolled_back: 1,
            scrollback: 25,
        })
        .unwrap();
        assert_eq!(scrolled_packed, scrolled_legacy);
    }

    #[test]
    fn packed_frame_rejects_scrollback_missing_rows_bad_indices_duplicates_and_cursors() {
        use lune_protocol::packed_frame::{
            CellRef, PackedEnding, StyleSpec, StyleTable, encode_line,
        };

        let mut table = StyleTable::new();
        let line = encode_line(
            PackedEnding::Here,
            &[(CellRef::Blank, StyleSpec::PLAIN)],
            &mut table,
            |cell| *cell,
        );
        let styles = table.into_styles();

        let base = |rows: Option<api::packed_frame::Rows>| api::PackedFrame {
            terminal: Some(key().said()),
            size: Some(api::Size {
                columns: 1,
                rows: 2,
            }),
            styles: styles.clone(),
            rows,
            cursor: None,
            clusters: false,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 0,
        };

        let whole = || {
            Some(api::packed_frame::Rows::Whole(api::PackedWhole {
                lines: vec![line.clone(), line.clone()],
            }))
        };

        let past_scrollback = api::PackedFrame {
            scrolled_back: 4,
            scrollback: 3,
            ..base(whole())
        };
        assert_eq!(
            Frame::heard_packed(past_scrollback).unwrap_err(),
            "a frame is 4 lines back of the 3 it keeps"
        );

        let too_much_scrollback = api::PackedFrame {
            scrollback: lune_protocol::MUX_SCROLLBACK_ROWS_MAX + 1,
            ..base(whole())
        };
        assert_eq!(
            Frame::heard_packed(too_much_scrollback).unwrap_err(),
            format!(
                "a frame's {} scrollback lines exceed {}",
                lune_protocol::MUX_SCROLLBACK_ROWS_MAX + 1,
                lune_protocol::MUX_SCROLLBACK_ROWS_MAX
            )
        );

        let missing_rows = api::PackedFrame {
            styles: vec![
                api::PackedStyle {
                    foreground: u32::MAX,
                    background: u32::MAX,
                    underline_colour: u32::MAX,
                    flags: u32::MAX,
                };
                3
            ],
            ..base(None)
        };
        assert_eq!(
            Frame::heard_packed(missing_rows).unwrap_err(),
            "a frame has no rows"
        );

        let bad_index = base(Some(api::packed_frame::Rows::Changed(api::PackedChanged {
            rows: vec![api::PackedRow {
                index: 2,
                line: None,
            }],
        })));
        assert_eq!(
            Frame::heard_packed(bad_index).unwrap_err(),
            "a frame has no row 2"
        );

        let overflow_index = base(Some(api::packed_frame::Rows::Changed(api::PackedChanged {
            rows: vec![api::PackedRow {
                index: u32::from(u16::MAX) + 1,
                line: None,
            }],
        })));
        assert_eq!(
            Frame::heard_packed(overflow_index).unwrap_err(),
            format!("a frame has no row {}", u32::from(u16::MAX) + 1)
        );

        let duplicate = base(Some(api::packed_frame::Rows::Changed(api::PackedChanged {
            rows: vec![
                api::PackedRow {
                    index: 0,
                    line: Some(line.clone()),
                },
                api::PackedRow {
                    index: 0,
                    line: None,
                },
            ],
        })));
        assert_eq!(
            Frame::heard_packed(duplicate).unwrap_err(),
            "a frame changes row 0 twice"
        );

        let too_many_changed = base(Some(api::packed_frame::Rows::Changed(api::PackedChanged {
            rows: vec![
                api::PackedRow {
                    index: 0,
                    line: Some(line.clone()),
                },
                api::PackedRow {
                    index: 1,
                    line: Some(line.clone()),
                },
                api::PackedRow {
                    index: 0,
                    line: Some(line.clone()),
                },
            ],
        })));
        assert_eq!(
            Frame::heard_packed(too_many_changed).unwrap_err(),
            "a frame of 2 rows changes 3"
        );

        let cursor_off = api::PackedFrame {
            cursor: Some(api::Cursor {
                row: 0,
                column: 1,
                shape: api::CursorShape::Block.into(),
                blinking: false,
            }),
            ..base(whole())
        };
        assert_eq!(
            Frame::heard_packed(cursor_off).unwrap_err(),
            "the cursor is off the frame, at 0:1"
        );

        let too_many_styles = api::PackedFrame {
            styles: vec![api::PackedStyle::default(); 3],
            ..base(whole())
        };
        assert_eq!(
            Frame::heard_packed(too_many_styles).unwrap_err(),
            "a packed frame has 3 styles, over the limit of 2"
        );

        let short_whole = base(Some(api::packed_frame::Rows::Whole(api::PackedWhole {
            lines: vec![line.clone()],
        })));
        assert_eq!(
            Frame::heard_packed(short_whole).unwrap_err(),
            "a frame of 2 rows has 1"
        );

        let missing_revealed = base(Some(api::packed_frame::Rows::Scrolled(
            api::PackedScrolled {
                by: 1,
                rows: vec![api::PackedRow {
                    index: 0,
                    line: Some(line.clone()),
                }],
            },
        )));
        assert_eq!(
            Frame::heard_packed(missing_revealed).unwrap_err(),
            "a frame scrolled by 1 says 0 of the rows it reveals"
        );

        let cursor_unsaid = api::PackedFrame {
            cursor: Some(api::Cursor {
                row: 0,
                column: 0,
                ..api::Cursor::default()
            }),
            ..base(whole())
        };
        assert_eq!(
            Frame::heard_packed(cursor_unsaid).unwrap_err(),
            "the cursor does not say its shape"
        );
    }
}

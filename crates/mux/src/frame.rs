use lune_protocol::MUX_SCROLLBACK_ROWS_MAX;
use lune_protocol::packed_frame::{
    CellRef, PACKED_STYLES_MAX, PackedColour, PackedEnding, PackedUnderline, StyleSpec, StyleTable,
    encode_line,
};

use crate::api;
use crate::asked::{SIDE_MAX, TerminalKey};

const _: () = assert!(
    (SIDE_MAX as usize) * (SIDE_MAX as usize) <= PACKED_STYLES_MAX,
    "every cell of a maximum-size frame can hold a distinct packed style"
);
use crate::screen::{
    Cell, Cursor, CursorShape, Ending, Glyph, Line, Since, Style, StyleColor, Underline, View,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollback {
    back: u32,
    total: u32,
}

impl Scrollback {
    #[must_use]
    pub fn new(back: usize, total: usize) -> Option<Self> {
        let back = u32::try_from(back).ok()?;
        let total = u32::try_from(total).ok()?;
        (total <= MUX_SCROLLBACK_ROWS_MAX && back <= total).then_some(Self { back, total })
    }

    #[must_use]
    pub fn at_bottom(total: usize) -> Option<Self> {
        let total = u32::try_from(total).ok()?;
        (total <= MUX_SCROLLBACK_ROWS_MAX).then_some(Self { back: 0, total })
    }

    #[must_use]
    pub fn scrolled(back: usize, total: usize) -> Option<Self> {
        let scrollback = Self::new(back, total)?;
        (scrollback.back > 0).then_some(scrollback)
    }

    #[must_use]
    pub fn back(self) -> u32 {
        self.back
    }

    #[must_use]
    pub fn total(self) -> u32 {
        self.total
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flags {
    pub clusters: bool,
    pub tracks: bool,
    pub scrollback: Scrollback,
}

fn assert_rows(since: &Since, row_count: usize) {
    let rows = match since {
        Since::Whole => return,
        Since::Changed(rows) => rows,
        Since::Scrolled { by, rows } => {
            let said = by.said_by(rows.iter().map(|&row| usize::from(row)), row_count);
            assert_eq!(said, Ok(()));
            rows
        }
    };
    assert!(rows.is_sorted_by(|above, below| above < below));
    assert!(
        rows.last()
            .is_none_or(|&last| usize::from(last) < row_count)
    );
}

fn frame_said(
    terminal: TerminalKey,
    view: &View,
    rows: api::frame::Rows,
    flags: Flags,
) -> api::Frame {
    api::Frame {
        terminal: Some(terminal.said()),
        size: Some(view.size().said()),
        rows: Some(rows),
        cursor: view.cursor().map(cursor_said),
        clusters: flags.clusters,
        mouse_tracking: flags.tracks,
        scrolled_back: flags.scrollback.back(),
        scrollback: flags.scrollback.total(),
    }
}

#[derive(Default)]
struct CachedLine {
    remaining: usize,
    encoded: Option<api::Line>,
}

impl CachedLine {
    fn take(&mut self, line: &Line) -> api::Line {
        assert!(self.remaining > 0);
        self.remaining -= 1;
        if self.remaining == 0 {
            self.encoded.take().unwrap_or_else(|| line_said(line))
        } else {
            self.encoded.get_or_insert_with(|| line_said(line)).clone()
        }
    }
}

pub fn batch<'a>(
    terminal: TerminalKey,
    view: &View,
    diffs: impl ExactSizeIterator<Item = &'a Since> + Clone,
    flags: Flags,
) -> impl Iterator<Item = api::Frame> {
    let mut cache = Vec::<CachedLine>::new();
    if diffs.len() > 1 {
        cache.resize_with(view.lines().len(), CachedLine::default);
        for since in diffs.clone() {
            assert_rows(since, cache.len());
            match since {
                Since::Changed(rows) | Since::Scrolled { rows, .. } => {
                    for &index in rows {
                        cache[usize::from(index)].remaining += 1;
                    }
                }
                Since::Whole => {
                    for line in &mut cache {
                        line.remaining += 1;
                    }
                }
            }
        }
    }
    diffs.map(move |since| {
        if cache.is_empty() {
            return said(terminal, view, since, flags);
        }
        said_with(terminal, view, since, flags, |index| {
            cache[index].take(&view.lines()[index])
        })
    })
}

#[must_use]
pub fn said(terminal: TerminalKey, view: &View, since: &Since, flags: Flags) -> api::Frame {
    assert_rows(since, view.lines().len());
    said_with(terminal, view, since, flags, |index| {
        line_said(&view.lines()[index])
    })
}

fn said_with(
    terminal: TerminalKey,
    view: &View,
    since: &Since,
    flags: Flags,
    mut line: impl FnMut(usize) -> api::Line,
) -> api::Frame {
    let mut rows_said = |rows: &[u16]| {
        rows.iter()
            .map(|&index| api::Row {
                index: index.into(),
                line: Some(line(usize::from(index))),
            })
            .collect()
    };
    let rows = match since {
        Since::Changed(rows) => api::frame::Rows::Changed(api::Changed {
            rows: rows_said(rows),
        }),
        Since::Scrolled { by, rows } => api::frame::Rows::Scrolled(api::Scrolled {
            by: by.by(),
            rows: rows_said(rows),
        }),
        Since::Whole => api::frame::Rows::Whole(api::Whole {
            lines: (0..view.lines().len()).map(line).collect(),
        }),
    };
    frame_said(terminal, view, rows, flags)
}

#[must_use]
pub fn line_said(line: &Line) -> api::Line {
    api::Line {
        glyphs: line.cells().iter().map(glyph_said).collect(),
        ending: match line.ending() {
            Ending::Here => api::Ending::Here,
            Ending::Wraps => api::Ending::Wraps,
            Ending::WrapsWide => api::Ending::WrapsWide,
        }
        .into(),
    }
}

fn glyph_said(cell: &Cell) -> api::Glyph {
    let shows = match &cell.glyph {
        Glyph::Blank => api::glyph::Shows::Blank(api::Blank {}),
        Glyph::Narrow(grapheme) => api::glyph::Shows::Narrow(api::Narrow {
            grapheme: grapheme.as_str().to_owned(),
        }),
        Glyph::Wide(grapheme) => api::glyph::Shows::Wide(api::Wide {
            grapheme: grapheme.as_str().to_owned(),
        }),
    };
    let style = (cell.style != Style::default()).then(|| style_said(&cell.style));
    api::Glyph {
        shows: Some(shows),
        style,
    }
}

fn style_said(style: &Style) -> api::Style {
    let underline = match style.underline {
        Underline::Single => api::Underline::Single,
        Underline::Double => api::Underline::Double,
        Underline::Curly => api::Underline::Curly,
        Underline::Dotted => api::Underline::Dotted,
        Underline::Dashed => api::Underline::Dashed,
        _ => api::Underline::None,
    };
    api::Style {
        foreground: colour_said(style.fg_color),
        background: colour_said(style.bg_color),
        underline_colour: colour_said(style.underline_color),
        bold: style.bold,
        italic: style.italic,
        faint: style.faint,
        blink: style.blink,
        inverse: style.inverse,
        invisible: style.invisible,
        strikethrough: style.strikethrough,
        overline: style.overline,
        underline: underline.into(),
    }
}

fn colour_said(colour: StyleColor) -> Option<api::Colour> {
    let is = match colour {
        StyleColor::None => return None,
        StyleColor::Palette(index) => api::colour::Is::Palette(index.0.into()),
        StyleColor::Rgb(rgb) => api::colour::Is::Rgb(api::Rgb {
            red: rgb.r.into(),
            green: rgb.g.into(),
            blue: rgb.b.into(),
        }),
    };
    Some(api::Colour { is: Some(is) })
}

fn cursor_said(cursor: Cursor) -> api::Cursor {
    let shape = match cursor.shape {
        CursorShape::Bar => api::CursorShape::Bar,
        CursorShape::Underline => api::CursorShape::Underline,
        CursorShape::BlockHollow => api::CursorShape::BlockHollow,
        _ => api::CursorShape::Block,
    };
    api::Cursor {
        row: cursor.row.into(),
        column: cursor.column.into(),
        shape: shape.into(),
        blinking: cursor.blinking,
    }
}

fn ending_packed(ending: Ending) -> PackedEnding {
    match ending {
        Ending::Here => PackedEnding::Here,
        Ending::Wraps => PackedEnding::Wraps,
        Ending::WrapsWide => PackedEnding::WrapsWide,
    }
}

fn colour_spec(colour: StyleColor) -> Option<PackedColour> {
    match colour {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(PackedColour::Palette(index.0)),
        StyleColor::Rgb(rgb) => Some(PackedColour::Rgb([rgb.r, rgb.g, rgb.b])),
    }
}

fn style_spec(style: &Style) -> StyleSpec {
    let underline = match style.underline {
        Underline::Single => PackedUnderline::Single,
        Underline::Double => PackedUnderline::Double,
        Underline::Curly => PackedUnderline::Curly,
        Underline::Dotted => PackedUnderline::Dotted,
        Underline::Dashed => PackedUnderline::Dashed,
        _ => PackedUnderline::None,
    };
    StyleSpec {
        foreground: colour_spec(style.fg_color),
        background: colour_spec(style.bg_color),
        underline_colour: colour_spec(style.underline_color),
        bold: style.bold,
        italic: style.italic,
        faint: style.faint,
        blink: style.blink,
        inverse: style.inverse,
        invisible: style.invisible,
        strikethrough: style.strikethrough,
        overline: style.overline,
        underline,
    }
}

#[must_use]
pub fn line_said_packed(line: &Line, styles: &mut StyleTable) -> api::PackedLine {
    encode_line(ending_packed(line.ending()), line.cells(), styles, |cell| {
        let glyph = match &cell.glyph {
            Glyph::Blank => CellRef::Blank,
            Glyph::Narrow(grapheme) => CellRef::Narrow(grapheme),
            Glyph::Wide(grapheme) => CellRef::Wide(grapheme),
        };
        (glyph, style_spec(&cell.style))
    })
}

pub fn batch_packed<'a>(
    terminal: TerminalKey,
    view: &View,
    diffs: impl ExactSizeIterator<Item = &'a Since>,
    flags: Flags,
) -> impl Iterator<Item = api::PackedFrame> {
    diffs.map(move |since| said_packed(terminal, view, since, flags))
}

#[must_use]
pub fn said_packed(
    terminal: TerminalKey,
    view: &View,
    since: &Since,
    flags: Flags,
) -> api::PackedFrame {
    assert_rows(since, view.lines().len());
    let mut styles = StyleTable::new();
    let rows = match since {
        Since::Changed(rows) => api::packed_frame::Rows::Changed(api::PackedChanged {
            rows: rows
                .iter()
                .map(|&index| api::PackedRow {
                    index: index.into(),
                    line: Some(line_said_packed(
                        &view.lines()[usize::from(index)],
                        &mut styles,
                    )),
                })
                .collect(),
        }),
        Since::Scrolled { by, rows } => api::packed_frame::Rows::Scrolled(api::PackedScrolled {
            by: by.by(),
            rows: rows
                .iter()
                .map(|&index| api::PackedRow {
                    index: index.into(),
                    line: Some(line_said_packed(
                        &view.lines()[usize::from(index)],
                        &mut styles,
                    )),
                })
                .collect(),
        }),
        Since::Whole => api::packed_frame::Rows::Whole(api::PackedWhole {
            lines: view
                .lines()
                .iter()
                .map(|line| line_said_packed(line, &mut styles))
                .collect(),
        }),
    };
    api::PackedFrame {
        terminal: Some(terminal.said()),
        size: Some(view.size().said()),
        rows: Some(rows),
        cursor: view.cursor().map(cursor_said),
        clusters: flags.clusters,
        mouse_tracking: flags.tracks,
        scrolled_back: flags.scrollback.back(),
        scrollback: flags.scrollback.total(),
        styles: styles.into_styles(),
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use super::{Flags, MUX_SCROLLBACK_ROWS_MAX, Scrollback, batch, said};
    use crate::api;
    use crate::asked::TerminalKey;
    use crate::screen::{RowShift, SCROLLBACK_BYTES_NONE, Screen, Since, Size};

    #[test]
    fn scrollback_rejects_back_beyond_total_and_overflow() {
        assert_eq!(Scrollback::new(4, 3), None);
        assert_eq!(Scrollback::scrolled(0, 3), None);
        assert_eq!(Scrollback::scrolled(4, 3), None);
        let over_limit = usize::try_from(MUX_SCROLLBACK_ROWS_MAX).unwrap() + 1;
        assert_eq!(Scrollback::at_bottom(over_limit), None);
        assert_eq!(Scrollback::new(0, over_limit), None);
        if usize::BITS > u32::BITS {
            let over = usize::try_from(u32::MAX).unwrap() + 1;
            assert_eq!(Scrollback::at_bottom(over), None);
            assert_eq!(Scrollback::new(0, over), None);
        }

        let bottom = Scrollback::at_bottom(10).unwrap();
        assert_eq!((bottom.back(), bottom.total()), (0, 10));

        let scrolled = Scrollback::scrolled(5, 10).unwrap();
        assert_eq!((scrolled.back(), scrolled.total()), (5, 10));
    }

    #[test]
    fn line_cache_matches_said_across_whole_and_overlapping_changed_rows() {
        let mut screen = Screen::new(Size::new(16, 4).unwrap(), SCROLLBACK_BYTES_NONE).unwrap();
        screen
            .write(
                b"row0 a b\r\nrow1 \xe4\xb8\xad\r\nrow2 \xf0\x9f\x91\x8d\xf0\x9f\x8f\xbd\r\nrow3",
            )
            .unwrap();
        let drawn = screen.drawn().unwrap();
        let view = drawn.view();
        let key = TerminalKey::parse(
            "terminal",
            Some(api::TerminalKey {
                id: 7,
                made_at: Some(prost_types::Timestamp {
                    seconds: 60,
                    nanos: 0,
                }),
            }),
        )
        .unwrap();
        let flags = Flags {
            clusters: true,
            tracks: false,
            scrollback: Scrollback::at_bottom(0).unwrap(),
        };

        let diffs = [
            Since::Changed(vec![0, 2]),
            Since::Scrolled {
                by: RowShift::Up(NonZeroU16::MIN),
                rows: vec![3],
            },
            Since::Changed(vec![1, 2, 3]),
            Since::Whole,
            Since::Changed(Vec::new()),
        ];

        for count in 0..=diffs.len() {
            let diffs = &diffs[..count];
            let frames = batch(key, view, diffs.iter(), flags);
            assert!(frames.eq(diffs.iter().map(|diff| said(key, view, diff, flags))));
        }
    }

    #[test]
    fn a_styled_one_line_scroll_cuts_wire_bytes_by_most_of_the_screens_rows() {
        use prost::Message as _;

        let key = TerminalKey::parse(
            "terminal",
            Some(api::TerminalKey {
                id: 1,
                made_at: Some(prost_types::Timestamp {
                    seconds: 60,
                    nanos: 0,
                }),
            }),
        )
        .unwrap();

        for (columns, rows, min_ratio) in [(80u16, 24u16, 18usize), (160u16, 50u16, 35usize)] {
            let mut screen =
                Screen::new(Size::new(columns, rows).unwrap(), SCROLLBACK_BYTES_NONE).unwrap();
            let prefix_len = usize::from(columns).saturating_sub(10);
            let filler = "x".repeat(prefix_len);
            for line_no in 0..rows {
                let text = if line_no == 0 {
                    format!(
                        "\x1b[38;5;{}mL{line_no:03} {filler}\x1b[0m",
                        16 + (line_no % 200)
                    )
                } else {
                    format!(
                        "\r\n\x1b[38;5;{}mL{line_no:03} {filler}\x1b[0m",
                        16 + (line_no % 200)
                    )
                };
                screen.write(text.as_bytes()).unwrap();
            }
            let initial_draw = screen.drawn().unwrap().draw();
            let next_line = format!("\r\n\x1b[38;5;196mNEXT {filler}\x1b[0m");
            screen.write(next_line.as_bytes()).unwrap();
            let drawn = screen.drawn().unwrap();
            let scrolled_since = drawn.since(initial_draw);
            let legacy_since = drawn.since_changed(initial_draw);
            assert_eq!(
                scrolled_since,
                Since::Scrolled {
                    by: RowShift::Up(NonZeroU16::MIN),
                    rows: vec![rows - 1],
                }
            );
            let flags = Flags {
                clusters: true,
                tracks: false,
                scrollback: Scrollback::at_bottom(0).unwrap(),
            };
            let scrolled_bytes = said(key, drawn.view(), &scrolled_since, flags)
                .encode_to_vec()
                .len();
            let legacy_bytes = said(key, drawn.view(), &legacy_since, flags)
                .encode_to_vec()
                .len();
            assert!(
                legacy_bytes / scrolled_bytes >= min_ratio,
                "{columns}x{rows}: scrolled={scrolled_bytes}B vs legacy={legacy_bytes}B"
            );
        }
    }
}

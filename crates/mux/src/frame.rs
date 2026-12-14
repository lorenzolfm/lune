use lune_protocol::MUX_SCROLLBACK_ROWS_MAX;

use crate::api;
use crate::asked::TerminalKey;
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

fn assert_changed_rows(rows: &[u16], row_count: usize) {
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

pub struct LineCache<'v> {
    view: &'v View,
    lines: Vec<Option<api::Line>>,
    uses: Vec<usize>,
}

impl<'v> LineCache<'v> {
    #[must_use]
    pub fn new(view: &'v View) -> Self {
        let row_count = view.lines().len();
        Self {
            view,
            lines: vec![None; row_count],
            uses: vec![0; row_count],
        }
    }

    pub fn reserve_since(&mut self, since: &Since) {
        match since {
            Since::Changed(rows) => {
                assert_changed_rows(rows, self.view.lines().len());
                for &index in rows {
                    self.uses[usize::from(index)] += 1;
                }
            }
            Since::Whole => {
                for count in &mut self.uses {
                    *count += 1;
                }
            }
        }
    }

    #[must_use]
    pub fn said(&mut self, terminal: TerminalKey, since: &Since, flags: Flags) -> api::Frame {
        let rows = match since {
            Since::Changed(rows) => {
                assert_changed_rows(rows, self.view.lines().len());
                api::frame::Rows::Changed(api::Changed {
                    rows: rows
                        .iter()
                        .map(|&index| api::Row {
                            index: index.into(),
                            line: Some(self.line(usize::from(index))),
                        })
                        .collect(),
                })
            }
            Since::Whole => api::frame::Rows::Whole(api::Whole {
                lines: (0..self.view.lines().len())
                    .map(|index| self.line(index))
                    .collect(),
            }),
        };
        frame_said(terminal, self.view, rows, flags)
    }

    fn line(&mut self, index: usize) -> api::Line {
        let remaining = &mut self.uses[index];
        if *remaining <= 1 {
            *remaining = 0;
            self.lines[index]
                .take()
                .unwrap_or_else(|| line_said(&self.view.lines()[index]))
        } else {
            *remaining -= 1;
            self.lines[index]
                .get_or_insert_with(|| line_said(&self.view.lines()[index]))
                .clone()
        }
    }
}

#[must_use]
pub fn said(terminal: TerminalKey, view: &View, since: &Since, flags: Flags) -> api::Frame {
    let rows = match since {
        Since::Changed(rows) => {
            assert_changed_rows(rows, view.lines().len());
            api::frame::Rows::Changed(api::Changed {
                rows: rows
                    .iter()
                    .map(|&index| api::Row {
                        index: index.into(),
                        line: Some(line_said(&view.lines()[usize::from(index)])),
                    })
                    .collect(),
            })
        }
        Since::Whole => api::frame::Rows::Whole(api::Whole {
            lines: view.lines().iter().map(line_said).collect(),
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

#[cfg(test)]
mod tests {
    use super::{Flags, LineCache, MUX_SCROLLBACK_ROWS_MAX, Scrollback, said};
    use crate::api;
    use crate::asked::TerminalKey;
    use crate::screen::{SCROLLBACK_BYTES_NONE, Screen, Since, Size};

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
            Since::Changed(vec![1, 2, 3]),
            Since::Whole,
            Since::Changed(Vec::new()),
        ];

        let mut cache = LineCache::new(view);
        for diff in &diffs {
            cache.reserve_since(diff);
        }
        for diff in &diffs {
            assert_eq!(cache.said(key, diff, flags), said(key, view, diff, flags));
        }
    }
}

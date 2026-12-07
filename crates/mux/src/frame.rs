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

#[must_use]
pub fn said(terminal: TerminalKey, view: &View, since: &Since, flags: Flags) -> api::Frame {
    let size = view.size();
    let rows = match since {
        Since::Changed(rows) => {
            assert!(rows.is_sorted_by(|above, below| above < below));
            assert!(
                rows.last()
                    .is_none_or(|&last| usize::from(last) < view.lines().len())
            );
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
    api::Frame {
        terminal: Some(terminal.said()),
        size: Some(size.said()),
        rows: Some(rows),
        cursor: view.cursor().map(cursor_said),
        clusters: flags.clusters,
        mouse_tracking: flags.tracks,
        scrolled_back: flags.scrollback.back(),
        scrollback: flags.scrollback.total(),
    }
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
    use super::{MUX_SCROLLBACK_ROWS_MAX, Scrollback};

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
}

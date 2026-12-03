use crate::api;
use crate::asked::TerminalKey;
use crate::screen::{
    Cell, Cursor, CursorShape, Ending, Glyph, Line, Since, Style, StyleColor, Underline, View,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flags {
    pub clusters: bool,
    pub tracks: bool,
    pub back: usize,
    pub scrollback: usize,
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
    let count =
        |count: usize| u32::try_from(count).expect("a terminal's scrollback is counted in a u32");
    api::Frame {
        terminal: Some(terminal.said()),
        size: Some(size.said()),
        rows: Some(rows),
        cursor: view.cursor().map(cursor_said),
        clusters: flags.clusters,
        mouse_tracking: flags.tracks,
        scrolled_back: count(flags.back),
        scrollback: count(flags.scrollback),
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
        Glyph::Narrow(grapheme) => {
            assert_ne!(grapheme, "");
            assert!(!grapheme.chars().any(char::is_control));
            api::glyph::Shows::Narrow(api::Narrow {
                grapheme: grapheme.clone(),
            })
        }
        Glyph::Wide(grapheme) => {
            assert_ne!(grapheme, "");
            assert!(!grapheme.chars().any(char::is_control));
            api::glyph::Shows::Wide(api::Wide {
                grapheme: grapheme.clone(),
            })
        }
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

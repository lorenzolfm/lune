use std::fmt;

use lune_mux::screen::{self as mux, SCROLLBACK_BYTES_NONE, Screen};
use luned::mux::own::frames::{Glyph, Line, Shows, Size};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use crate::attached::{self, Row};

pub fn read(bytes: &[u8], size: Size) -> Result<Vec<Line>, String> {
    let failed = |error: &dyn fmt::Display| format!("lune could not read the screen: {error}");
    let cells = mux::Size {
        columns: size.columns.cells(),
        rows: size.rows.cells(),
    };
    let mut screen = Screen::new(cells, SCROLLBACK_BYTES_NONE).map_err(|error| failed(&error))?;
    screen.write(bytes).map_err(|error| failed(&error))?;
    let drawn = screen.drawn().map_err(|error| failed(&error))?;
    let lines = drawn
        .view()
        .lines()
        .iter()
        .map(|line| Line::heard(Some(lune_mux::line_said(line)), size.columns))
        .collect::<Result<Vec<Line>, String>>()
        .map_err(|error| failed(&error))?;
    assert_eq!(
        lines.len(),
        usize::from(size.rows.get()),
        "a screen gives a line for every row"
    );
    Ok(lines)
}

#[must_use]
pub fn used(line: &Line) -> bool {
    line.glyphs().iter().any(shows)
}

fn shows(glyph: &Glyph) -> bool {
    let drawn = match &glyph.shows {
        Shows::Blank => false,
        Shows::Narrow(grapheme) | Shows::Wide(grapheme) => !grapheme.as_str().trim().is_empty(),
    };
    let style = &glyph.style;
    let marked = [
        style.background.is_some(),
        style.inverse,
        style.strikethrough,
        style.underlined,
    ];
    drawn || marked.contains(&true)
}

pub fn show(rows: &[Row], buffer: &mut Buffer, area: Rect, top: usize) {
    assert!(top <= rows.len(), "row {top} of {}", rows.len());
    attached::draw_rows(buffer, area, &rows[top..], |_| Modifier::empty());
}

#[cfg(test)]
mod tests {
    use luned::mux::own::frames::Side;
    use ratatui::buffer::CellDiffOption;
    use ratatui::style::Color;

    use super::*;

    fn size(columns: u16, rows: u16) -> Size {
        Size {
            columns: Side::new(columns).unwrap(),
            rows: Side::new(rows).unwrap(),
        }
    }

    fn rows(bytes: &[u8], columns: u16, lines: u16) -> Vec<Row> {
        let lines = read(bytes, size(columns, lines)).unwrap();
        lines.into_iter().map(Row::from).collect()
    }

    fn drawn(columns: u16, lines: u16, bytes: &[u8]) -> Buffer {
        let rows = rows(bytes, columns, lines);
        let mut buffer = Buffer::empty(Rect::new(0, 0, columns + 4, lines + 2));
        show(&rows, &mut buffer, Rect::new(2, 1, columns, lines), 0);
        buffer
    }

    fn line(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn a_preview_holds_each_glyph_to_the_width_the_mux_gave_it() {
        let buffer = drawn(4, 1, "日x".as_bytes());
        assert_eq!(line(&buffer, 1), "  日 x   ");
        let pinned = |x: u16| buffer[(x, 1)].diff_option;
        assert_eq!(
            pinned(2),
            CellDiffOption::ForcedWidth(2.try_into().unwrap())
        );
        assert_eq!(pinned(3), CellDiffOption::Skip);
        assert_eq!(
            pinned(4),
            CellDiffOption::ForcedWidth(1.try_into().unwrap())
        );
    }

    #[test]
    fn the_colours_a_terminal_names_are_left_to_its_theme() {
        let buffer = drawn(
            4,
            1,
            b"\x1b[31;44ma\x1b[38;5;200mb\x1b[38;2;1;2;3mc\x1b[0md",
        );
        assert_eq!(buffer[(2, 1)].style().fg, Some(Color::Indexed(1)));
        assert_eq!(buffer[(2, 1)].style().bg, Some(Color::Indexed(4)));
        assert_eq!(buffer[(3, 1)].style().fg, Some(Color::Indexed(200)));
        assert_eq!(buffer[(4, 1)].style().fg, Some(Color::Rgb(1, 2, 3)));
        assert_eq!(buffer[(5, 1)].style().fg, Some(Color::Reset));
    }

    #[test]
    fn bold_and_underline_carry_over() {
        let buffer = drawn(2, 1, b"\x1b[1;4ma");
        let modifiers = buffer[(2, 1)].style().add_modifier;
        assert!(modifiers.contains(Modifier::BOLD | Modifier::UNDERLINED));
    }

    #[test]
    fn a_line_is_used_by_what_it_shows_and_by_a_background_but_not_by_blanks() {
        let lines = read(b"a\r\n\r\n\x1b[44m \x1b[0m\r\n\x1b[31m  ", size(3, 4)).unwrap();
        let used: Vec<bool> = lines.iter().map(used).collect();
        assert_eq!(used, [true, false, true, false]);
    }

    #[test]
    fn the_rows_from_the_top_are_drawn() {
        let rows = rows(b"one\r\ntwo\r\nsix", 3, 3);
        let area = Rect::new(0, 0, 3, 2);
        let mut buffer = Buffer::empty(area);
        show(&rows, &mut buffer, area, 1);
        assert_eq!(line(&buffer, 0), "two");
        assert_eq!(line(&buffer, 1), "six");
    }
}

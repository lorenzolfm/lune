use std::fmt;
use std::num::NonZeroU16;

use lune_mux::screen::{Cell, Glyph, Line, Screen, Size, Style, StyleColor, Underline, View};
use luned::mux::own::frames;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::attached;

pub fn read(bytes: &[u8], columns: NonZeroU16, rows: NonZeroU16) -> Result<View, String> {
    let failed = |error: &dyn fmt::Display| format!("lune could not read the screen: {error}");
    let mut screen = Screen::new(Size { columns, rows }, 0).map_err(|error| failed(&error))?;
    screen.write(bytes).map_err(|error| failed(&error))?;
    let view = screen.view(0).map_err(|error| failed(&error))?;
    assert_eq!(
        view.lines().len(),
        usize::from(rows.get()),
        "a view holds every row of its screen"
    );
    Ok(view)
}

#[must_use]
pub fn used(line: &Line) -> bool {
    line.cells().iter().any(shows)
}

fn shows(cell: &Cell) -> bool {
    let drawn = match &cell.glyph {
        Glyph::Blank => false,
        Glyph::Narrow(grapheme) | Glyph::Wide(grapheme) => !grapheme.trim().is_empty(),
    };
    if drawn {
        return true;
    }
    let style = &cell.style;
    let marked = [
        style.bg_color != StyleColor::None,
        style.inverse,
        style.strikethrough,
        style.underline != Underline::None,
    ];
    marked.contains(&true)
}

pub fn show(view: &View, buffer: &mut Buffer, area: Rect, top: usize) {
    assert!(
        top <= view.lines().len(),
        "row {top} of {}",
        view.lines().len()
    );
    for (y, line) in (area.top()..area.bottom()).zip(&view.lines()[top..]) {
        let mut x = area.left();
        for cell in line.cells() {
            let room = area.right().saturating_sub(x);
            if room == 0 {
                break;
            }
            let columns = u16::try_from(cell.glyph.columns()).expect("a glyph is one or two wide");
            let style = attached::styled(&frame_style(&cell.style));
            match &cell.glyph {
                Glyph::Narrow(grapheme) => paint(buffer, (x, y), grapheme, style),
                Glyph::Wide(grapheme) if room >= 2 => {
                    paint(buffer, (x, y), grapheme, style);
                    paint(buffer, (x + 1, y), " ", style);
                }
                Glyph::Blank | Glyph::Wide(_) => paint(buffer, (x, y), " ", style),
            }
            x = x.saturating_add(columns);
        }
    }
}

fn paint(buffer: &mut Buffer, position: (u16, u16), symbol: &str, style: ratatui::style::Style) {
    if let Some(painted) = buffer.cell_mut(position) {
        painted.reset();
        painted.set_symbol(symbol);
        painted.set_style(style);
    }
}

fn frame_style(style: &Style) -> frames::Style {
    frames::Style {
        foreground: frame_colour(style.fg_color),
        background: frame_colour(style.bg_color),
        underline_colour: frame_colour(style.underline_color),
        bold: style.bold,
        faint: style.faint,
        italic: style.italic,
        underlined: style.underline != Underline::None,
        blink: style.blink,
        inverse: style.inverse,
        invisible: style.invisible,
        strikethrough: style.strikethrough,
    }
}

fn frame_colour(colour: StyleColor) -> Option<frames::Colour> {
    match colour {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(frames::Colour::Palette(index.0)),
        StyleColor::Rgb(rgb) => Some(frames::Colour::Rgb([rgb.r, rgb.g, rgb.b])),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Modifier};

    use super::*;

    fn side(count: u16) -> NonZeroU16 {
        NonZeroU16::new(count).unwrap()
    }

    fn drawn(columns: u16, lines: u16, bytes: &[u8]) -> Buffer {
        let view = read(bytes, side(columns), side(lines)).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, columns + 4, lines + 2));
        show(&view, &mut buffer, Rect::new(2, 1, columns, lines), 0);
        buffer
    }

    fn line(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn the_screen_is_drawn_where_its_area_starts() {
        let buffer = drawn(6, 2, b"ab\r\ncd");
        assert_eq!(line(&buffer, 1), "  ab      ");
        assert_eq!(line(&buffer, 2), "  cd      ");
    }

    #[test]
    fn a_wide_character_takes_two_columns_and_draws_once() {
        let buffer = drawn(4, 1, "日x".as_bytes());
        assert_eq!(buffer[(2, 1)].symbol(), "日");
        assert_eq!(buffer[(4, 1)].symbol(), "x");
    }

    #[test]
    fn a_wide_character_with_one_column_left_in_the_area_draws_a_blank() {
        let view = read("x日".as_bytes(), side(3), side(1)).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 1));
        show(&view, &mut buffer, Rect::new(0, 0, 2, 1), 0);
        assert_eq!(line(&buffer, 0), "x  ");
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
        let view = read(b"a\r\n\r\n\x1b[44m \x1b[0m\r\n\x1b[31m  ", side(3), side(4)).unwrap();
        let used: Vec<bool> = view.lines().iter().map(used).collect();
        assert_eq!(used, [true, false, true, false]);
    }

    #[test]
    fn the_rows_from_the_top_are_drawn() {
        let view = read(b"one\r\ntwo\r\nsix", side(3), side(3)).unwrap();
        let area = Rect::new(0, 0, 3, 2);
        let mut buffer = Buffer::empty(area);
        show(&view, &mut buffer, area, 1);
        assert_eq!(line(&buffer, 0), "two");
        assert_eq!(line(&buffer, 1), "six");
    }
}

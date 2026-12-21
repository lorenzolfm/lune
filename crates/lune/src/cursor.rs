use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::text::Line;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorRole {
    TextInput,
    NavigationRow,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPlacement {
    pub position: Position,
    pub role: CursorRole,
}

impl CursorPlacement {
    #[must_use]
    pub fn text_input(position: Position, within: Rect) -> Option<Self> {
        Self::clamped(position, within, CursorRole::TextInput)
    }

    #[must_use]
    pub fn text_input_at(within: Rect, row: usize, column: u16) -> Option<Self> {
        let row = u16::try_from(row).unwrap_or(u16::MAX);
        Self::text_input(
            Position::new(
                within.x.saturating_add(column),
                within.y.saturating_add(row),
            ),
            within,
        )
    }

    #[must_use]
    pub fn navigation_row(position: Position, within: Rect) -> Option<Self> {
        Self::clamped(position, within, CursorRole::NavigationRow)
    }

    #[must_use]
    pub fn terminal(position: Position, within: Rect) -> Option<Self> {
        Self::clamped(position, within, CursorRole::Terminal)
    }

    #[must_use]
    pub fn clamped(position: Position, within: Rect, role: CursorRole) -> Option<Self> {
        if within.is_empty() {
            return None;
        }
        let max_x = within.right().saturating_sub(1);
        let max_y = within.bottom().saturating_sub(1);
        Some(Self {
            position: Position::new(
                position.x.clamp(within.x, max_x),
                position.y.clamp(within.y, max_y),
            ),
            role,
        })
    }

    #[must_use]
    pub fn clamp_to(self, within: Rect) -> Option<Self> {
        Self::clamped(self.position, within, self.role)
    }
}

fn is_chrome_glyph(symbol: &str) -> bool {
    matches!(
        symbol,
        "" | " " | "▸" | "▹" | "▾" | "│" | "─" | "╭" | "╮" | "╰" | "╯" | "›" | ">"
    )
}

#[must_use]
pub fn lead_cell(buffer: &Buffer, area: Rect, y: u16) -> Option<Position> {
    if area.is_empty() {
        return None;
    }
    let y = y.clamp(area.y, area.bottom().saturating_sub(1));
    let mut first_non_space = None;
    for x in area.left()..area.right() {
        let Some(cell) = buffer.cell((x, y)) else {
            continue;
        };
        let symbol = cell.symbol();
        if !symbol.trim().is_empty() {
            if first_non_space.is_none() {
                first_non_space = Some(Position::new(x, y));
            }
            if !is_chrome_glyph(symbol) {
                return Some(Position::new(x, y));
            }
        }
    }
    Some(first_non_space.unwrap_or_else(|| Position::new(area.x, y)))
}

#[must_use]
pub fn navigation_on_row(buffer: &Buffer, area: Rect, y: u16) -> Option<CursorPlacement> {
    let position = lead_cell(buffer, area, y)?;
    CursorPlacement::navigation_row(position, area)
}

#[must_use]
pub fn navigation_at(buffer: &Buffer, area: Rect, row: usize) -> Option<CursorPlacement> {
    let row = u16::try_from(row).unwrap_or(u16::MAX);
    navigation_on_row(buffer, area, area.y.saturating_add(row))
}

#[must_use]
pub fn box_content(bordered: Rect) -> Rect {
    bordered.inner(Margin::new(1, 1))
}

#[must_use]
pub fn wrapped_end(lines: &[Line<'_>]) -> (usize, u16) {
    match lines.last() {
        Some(last) => {
            let row = lines.len() - 1;
            let col = u16::try_from(last.width()).unwrap_or(u16::MAX);
            (row, col)
        }
        None => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect};
    use ratatui::text::Line;

    use super::*;

    #[test]
    fn clamps_positions_inside_rect_and_rejects_empty() {
        assert_eq!(
            CursorPlacement::text_input(Position::new(0, 0), Rect::default()),
            None
        );
        let area = Rect::new(4, 2, 10, 5);
        assert_eq!(
            CursorPlacement::text_input(Position::new(50, 50), area),
            Some(CursorPlacement {
                position: Position::new(13, 6),
                role: CursorRole::TextInput,
            })
        );
        assert_eq!(
            CursorPlacement::navigation_row(Position::new(0, 0), area),
            Some(CursorPlacement {
                position: Position::new(4, 2),
                role: CursorRole::NavigationRow,
            })
        );
    }

    #[test]
    fn lead_cell_skips_spaces_and_row_markers() {
        let area = Rect::new(0, 0, 20, 2);
        let mut buffer = Buffer::empty(area);
        buffer.set_string(0, 0, " ▸ main", ratatui::style::Style::new());
        assert_eq!(lead_cell(&buffer, area, 0), Some(Position::new(3, 0)));
        assert_eq!(lead_cell(&buffer, area, 1), Some(Position::new(0, 1)));
        buffer.set_string(0, 1, "▹ main", ratatui::style::Style::new());
        assert_eq!(lead_cell(&buffer, area, 1), Some(Position::new(2, 1)));
    }

    #[test]
    fn wrapped_end_reports_last_line_and_width() {
        let lines = vec![Line::raw(" › hello"), Line::raw(" world")];
        assert_eq!(wrapped_end(&lines), (1, 6));
        assert_eq!(wrapped_end(&[]), (0, 0));
    }
}

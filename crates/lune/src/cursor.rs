use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
#[cfg(test)]
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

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

#[cfg(test)]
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

#[must_use]
pub fn prev_char_boundary(text: &str, at: usize) -> usize {
    assert!(at <= text.len());
    assert!(text.is_char_boundary(at));
    text[..at]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

#[must_use]
pub fn next_char_boundary(text: &str, at: usize) -> usize {
    assert!(at <= text.len());
    assert!(text.is_char_boundary(at));
    text[at..]
        .chars()
        .next()
        .map_or(text.len(), |ch| at + ch.len_utf8())
}

#[must_use]
pub fn line_start(text: &str, at: usize) -> usize {
    assert!(at <= text.len());
    assert!(text.is_char_boundary(at));
    text[..at].rfind('\n').map_or(0, |nl| nl + 1)
}

#[must_use]
pub fn line_end(text: &str, at: usize) -> usize {
    assert!(at <= text.len());
    assert!(text.is_char_boundary(at));
    text[at..].find('\n').map_or(text.len(), |rel| at + rel)
}

fn byte_at_char_col(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map_or(line.len(), |(idx, _)| idx)
}

#[must_use]
pub fn move_up(text: &str, at: usize) -> usize {
    let cur_start = line_start(text, at);
    if cur_start == 0 {
        return at;
    }
    let col = text[cur_start..at].chars().count();
    let prev_end = cur_start - 1;
    let prev_start = line_start(text, prev_end);
    prev_start + byte_at_char_col(&text[prev_start..prev_end], col)
}

#[must_use]
pub fn move_down(text: &str, at: usize) -> usize {
    let cur_end = line_end(text, at);
    if cur_end == text.len() {
        return at;
    }
    let cur_start = line_start(text, at);
    let col = text[cur_start..at].chars().count();
    let next_start = cur_end + 1;
    let next_end = line_end(text, next_start);
    next_start + byte_at_char_col(&text[next_start..next_end], col)
}

#[must_use]
pub fn word_delete_start(text: &str, at: usize) -> usize {
    let start = line_start(text, at);
    let mut pos = at;
    while pos > start {
        let prev = prev_char_boundary(text, pos);
        let ch = text[prev..pos].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        pos = prev;
    }
    while pos > start {
        let prev = prev_char_boundary(text, pos);
        let ch = text[prev..pos].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            break;
        }
        pos = prev;
    }
    pos
}

pub fn insert_char(text: &mut String, cursor: &mut usize, ch: char) {
    assert!(*cursor <= text.len());
    assert!(text.is_char_boundary(*cursor));
    text.insert(*cursor, ch);
    *cursor += ch.len_utf8();
}

pub fn insert_str(text: &mut String, cursor: &mut usize, inserted: &str) -> bool {
    assert!(*cursor <= text.len());
    assert!(text.is_char_boundary(*cursor));
    if inserted.is_empty() {
        return false;
    }
    text.insert_str(*cursor, inserted);
    *cursor += inserted.len();
    true
}

pub fn insert_dictated(text: &mut String, cursor: &mut usize, dictated: &str) -> bool {
    assert!(*cursor <= text.len());
    assert!(text.is_char_boundary(*cursor));
    if dictated.is_empty() {
        return false;
    }
    let need_leading_space =
        *cursor > 0 && !text[..*cursor].ends_with(' ') && !dictated.starts_with(' ');
    let need_trailing_space =
        *cursor < text.len() && !text[*cursor..].starts_with(' ') && !dictated.ends_with(' ');
    if need_leading_space {
        text.insert(*cursor, ' ');
        *cursor += 1;
    }
    text.insert_str(*cursor, dictated);
    *cursor += dictated.len();
    if need_trailing_space {
        text.insert(*cursor, ' ');
    }
    true
}

pub fn backspace(text: &mut String, cursor: &mut usize) -> bool {
    assert!(*cursor <= text.len());
    assert!(text.is_char_boundary(*cursor));
    if *cursor == 0 {
        return false;
    }
    let prev = prev_char_boundary(text, *cursor);
    text.drain(prev..*cursor);
    *cursor = prev;
    true
}

pub fn delete(text: &mut String, cursor: &mut usize) -> bool {
    assert!(*cursor <= text.len());
    assert!(text.is_char_boundary(*cursor));
    if *cursor >= text.len() {
        return false;
    }
    let next = next_char_boundary(text, *cursor);
    text.drain(*cursor..next);
    true
}

pub fn delete_to_line_start(text: &mut String, cursor: &mut usize) -> bool {
    let start = line_start(text, *cursor);
    if start >= *cursor {
        return false;
    }
    text.drain(start..*cursor);
    *cursor = start;
    true
}

pub fn delete_prev_word(text: &mut String, cursor: &mut usize) -> bool {
    let start = word_delete_start(text, *cursor);
    if start >= *cursor {
        return false;
    }
    text.drain(start..*cursor);
    *cursor = start;
    true
}

fn wrapped_visual_rows(line: &str, width: usize) -> Vec<Range<usize>> {
    if line.is_empty() {
        return std::iter::once(0..0).collect();
    }
    let room = width.saturating_sub(2).max(1);
    let mut chunks: Vec<Range<usize>> = Vec::new();
    if line.trim_matches(' ').is_empty() {
        chunks.push(0..line.len());
    } else {
        let mut chunk_start = 0usize;
        let mut chunk_end = 0usize;
        let mut chunk_width = 0usize;
        let mut byte_pos = 0usize;
        for (word_index, word) in line.split(' ').enumerate() {
            if word_index > 0 {
                byte_pos += 1;
            }
            let word_start = byte_pos;
            let word_end = word_start + word.len();
            let word_width = word.width();
            let has_chunk = chunk_end > chunk_start;
            let spaced = usize::from(has_chunk);
            if has_chunk && chunk_width + spaced + word_width > room {
                chunks.push(chunk_start..chunk_end);
                chunk_start = word_start;
                chunk_end = word_end;
                chunk_width = word_width;
            } else if has_chunk {
                chunk_end = word_end;
                chunk_width += 1 + word_width;
            } else {
                chunk_start = word_start;
                chunk_end = word_end;
                chunk_width = word_width;
            }
            byte_pos = word_end;
        }
        if chunk_end > chunk_start {
            chunks.push(chunk_start..chunk_end);
        }
    }
    let mut visual_rows = Vec::new();
    for chunk in chunks {
        let mut row_start = chunk.start;
        let mut taken = 0usize;
        for (rel, grapheme) in line[chunk.clone()].grapheme_indices(true) {
            let g_start = chunk.start + rel;
            let g_width = crate::sweep::cells(grapheme);
            if taken + g_width > room {
                visual_rows.push(row_start..g_start);
                row_start = g_start;
                taken = 0;
            }
            taken += g_width;
        }
        if row_start < chunk.end {
            visual_rows.push(row_start..chunk.end);
        }
    }
    if visual_rows.is_empty() {
        visual_rows.push(0..0);
    }
    visual_rows
}

fn locate_in_rows(line: &str, rows: &[Range<usize>], target: usize) -> (usize, u16) {
    let clamped = target.min(line.len());
    for (row_index, row) in rows.iter().enumerate() {
        let next_start = rows.get(row_index + 1).map(|next| next.start);
        let at_row_end = clamped == row.end && next_start != Some(row.end);
        if clamped < row.end || at_row_end {
            let slice_end = clamped.max(row.start).min(row.end);
            let col = 1 + crate::sweep::cells(&line[row.start..slice_end]);
            return (row_index, u16::try_from(col).unwrap_or(u16::MAX));
        }
    }
    let Some(last_index) = rows.len().checked_sub(1) else {
        return (0, 1);
    };
    let last = &rows[last_index];
    let col = 1 + crate::sweep::cells(&line[last.clone()]);
    (last_index, u16::try_from(col).unwrap_or(u16::MAX))
}

#[must_use]
pub fn wrapped_cursor(prefix: &str, text: &str, cursor: usize, width: usize) -> (usize, u16) {
    let clamped = cursor.min(text.len());
    assert!(text.is_char_boundary(clamped));
    let full = format!("{prefix}{text}");
    let rows = wrapped_visual_rows(&full, width);
    locate_in_rows(&full, &rows, prefix.len() + clamped)
}

#[must_use]
pub fn wrapped_paragraphs_cursor(
    prefix: &str,
    text: &str,
    cursor: usize,
    width: usize,
) -> (usize, u16) {
    let clamped = cursor.min(text.len());
    assert!(text.is_char_boundary(clamped));
    let mut line_start_byte = 0usize;
    let mut row_offset = 0usize;
    for (line_index, segment) in text.split('\n').enumerate() {
        let line_end_byte = line_start_byte + segment.len();
        let full = if line_index == 0 {
            format!("{prefix}{segment}")
        } else {
            segment.to_owned()
        };
        let rows = wrapped_visual_rows(&full, width);
        if clamped <= line_end_byte {
            let offset = if line_index == 0 { prefix.len() } else { 0 };
            let (row, col) = locate_in_rows(&full, &rows, offset + (clamped - line_start_byte));
            return (row_offset + row, col);
        }
        row_offset += rows.len();
        line_start_byte = line_end_byte + 1;
    }
    (row_offset, 1)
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

    #[test]
    fn utf8_cursor_movement_and_mid_buffer_edits() {
        let mut text = "café 日本語".to_owned();
        let mut cursor = text.len();

        cursor = prev_char_boundary(&text, cursor);
        assert_eq!(&text[cursor..], "語");
        cursor = prev_char_boundary(&text, cursor);
        assert_eq!(&text[cursor..], "本語");
        cursor = next_char_boundary(&text, cursor);
        assert_eq!(&text[cursor..], "語");

        assert!(backspace(&mut text, &mut cursor));
        assert_eq!(text, "café 日語");
        assert!(delete(&mut text, &mut cursor));
        assert_eq!(text, "café 日");

        cursor = line_start(&text, cursor);
        assert_eq!(cursor, 0);
        assert!(insert_str(&mut text, &mut cursor, "hi "));
        assert_eq!(text, "hi café 日");
        assert_eq!(cursor, 3);

        cursor = line_end(&text, cursor);
        assert_eq!(cursor, text.len());
        assert!(delete_prev_word(&mut text, &mut cursor));
        assert_eq!(text, "hi café ");
        assert!(delete_prev_word(&mut text, &mut cursor));
        assert_eq!(text, "hi ");
        assert!(delete_to_line_start(&mut text, &mut cursor));
        assert_eq!(text, "");
        assert_eq!(cursor, 0);
    }

    #[test]
    fn vertical_movement_and_dictation_preserve_utf8_boundaries() {
        let multiline = "café\nab\n日本語xyz";
        let end_of_third = multiline.len();
        let up_to_second = move_up(multiline, end_of_third);
        assert_eq!(up_to_second, "café\nab".len());
        let up_to_first = move_up(multiline, up_to_second);
        assert_eq!(up_to_first, "ca".len());
        let down_to_second = move_down(multiline, up_to_first);
        assert_eq!(down_to_second, "café\nab".len());
        let down_to_third = move_down(multiline, down_to_second);
        assert_eq!(&multiline[down_to_third..], "語xyz");

        let mut text = "fix bug".to_owned();
        let mut cursor = 4;
        assert!(insert_dictated(&mut text, &mut cursor, "urgent"));
        assert_eq!(text, "fix urgent bug");
        assert_eq!(cursor, 10);
    }

    #[test]
    fn wrapped_cursor_tracks_multibyte_chars_and_trailing_spaces() {
        assert_eq!(wrapped_cursor("› ", "", 0, 20), (0, 3));
        assert_eq!(wrapped_cursor("› ", "ok ", 3, 20), (0, 6));
        assert_eq!(wrapped_cursor("› ", "ok ", 0, 20), (0, 3));

        let wide = "café 日本";
        assert_eq!(wrapped_cursor("› ", wide, "café ".len(), 20), (0, 8));
        assert_eq!(wrapped_cursor("› ", wide, "café 日".len(), 20), (0, 10));

        assert_eq!(wrapped_cursor("› ", "hello world", 5, 9), (0, 8));
        assert_eq!(wrapped_cursor("› ", "hello world", 6, 9), (1, 1));
        assert_eq!(wrapped_cursor("› ", "hello world", 11, 9), (1, 6));

        let multi = "ok \n日本語\n";
        assert_eq!(wrapped_paragraphs_cursor("› ", multi, 3, 20), (0, 6));
        assert_eq!(wrapped_paragraphs_cursor("› ", multi, 4, 20), (1, 1));
        assert_eq!(
            wrapped_paragraphs_cursor("› ", multi, "ok \n日".len(), 20),
            (1, 3)
        );
        assert_eq!(
            wrapped_paragraphs_cursor("› ", multi, multi.len(), 20),
            (2, 1)
        );
    }
}

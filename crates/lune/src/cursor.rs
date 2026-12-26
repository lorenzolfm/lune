use std::ops::Range;

use luned::ack::NoteBuffer;
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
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

pub trait EditBuffer {
    fn as_str(&self) -> &str;
    fn remove_range(&mut self, range: Range<usize>);
}

impl EditBuffer for String {
    fn as_str(&self) -> &str {
        self
    }

    fn remove_range(&mut self, range: Range<usize>) {
        self.drain(range);
    }
}

impl EditBuffer for NoteBuffer {
    fn as_str(&self) -> &str {
        NoteBuffer::as_str(self)
    }

    fn remove_range(&mut self, range: Range<usize>) {
        NoteBuffer::remove_range(self, range);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    pub row: usize,
    pub column: u16,
    pub rows: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field<B> {
    buffer: B,
    cursor: usize,
}

impl<B: EditBuffer> Field<B> {
    #[must_use]
    pub fn new(buffer: B) -> Self {
        let cursor = buffer.as_str().len();
        Self { buffer, cursor }
    }

    #[must_use]
    pub fn buffer(&self) -> &B {
        &self.buffer
    }

    #[must_use]
    pub fn into_buffer(self) -> B {
        self.buffer
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.buffer.as_str()
    }

    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }

    #[must_use]
    pub fn split_at_cursor(&self) -> (&str, &str) {
        self.as_str().split_at(self.cursor)
    }

    pub fn move_left(&mut self) {
        self.cursor = prev_boundary(self.as_str(), self.cursor);
    }

    pub fn move_right(&mut self) {
        self.cursor = next_boundary(self.as_str(), self.cursor);
    }

    pub fn move_up(&mut self) {
        let text = self.as_str();
        let start = line_start(text, self.cursor);
        if start > 0 {
            let above = line_start(text, start - 1);
            self.cursor = at_column(text, above, column(text, start, self.cursor));
        }
    }

    pub fn move_down(&mut self) {
        let text = self.as_str();
        let end = line_end(text, self.cursor);
        if end < text.len() {
            let start = line_start(text, self.cursor);
            self.cursor = at_column(text, end + 1, column(text, start, self.cursor));
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = line_start(self.as_str(), self.cursor);
    }

    pub fn move_end(&mut self) {
        self.cursor = line_end(self.as_str(), self.cursor);
    }

    pub fn backspace(&mut self) -> bool {
        self.remove(prev_boundary(self.as_str(), self.cursor)..self.cursor)
    }

    pub fn delete(&mut self) -> bool {
        self.remove(self.cursor..next_boundary(self.as_str(), self.cursor))
    }

    pub fn delete_to_line_start(&mut self) -> bool {
        self.remove(line_start(self.as_str(), self.cursor)..self.cursor)
    }

    pub fn delete_to_line_end(&mut self) -> bool {
        self.remove(self.cursor..line_end(self.as_str(), self.cursor))
    }

    pub fn delete_prev_word(&mut self) -> bool {
        self.remove(word_start(self.as_str(), self.cursor)..self.cursor)
    }

    fn remove(&mut self, range: Range<usize>) -> bool {
        if range.is_empty() {
            return false;
        }
        self.cursor = range.start;
        self.buffer.remove_range(range);
        true
    }

    #[must_use]
    pub fn caret(&self, prefix: &str, width: usize) -> Caret {
        let text = drawn(self.as_str());
        let mut found = None;
        let mut rows = 0;
        let mut start = 0;
        for (line_index, line) in text.split('\n').enumerate() {
            let lead = if line_index == 0 { prefix } else { "" };
            let shown = format!("{lead}{line}");
            let wrapped = wrapped_visual_rows(&shown, width);
            let end = start + line.len();
            if (start..=end).contains(&self.cursor) {
                let target = lead.len() + self.cursor - start;
                let (row, column) = locate_in_rows(&shown, &wrapped, target);
                found = Some((rows + row, column));
            }
            rows += wrapped.len();
            start = end + 1;
        }
        let (row, column) = found.expect("the cursor lies on a line of its text");
        assert!(row < rows, "the cursor lies on a drawn row");
        Caret { row, column, rows }
    }
}

impl Field<String> {
    pub fn insert_char(&mut self, ch: char) -> bool {
        self.insert_str(ch.encode_utf8(&mut [0; 4]))
    }

    pub fn insert_str(&mut self, inserted: &str) -> bool {
        self.buffer.insert_str(self.cursor, inserted);
        self.cursor += inserted.len();
        !inserted.is_empty()
    }

    pub fn insert_dictated(&mut self, dictated: &str) -> bool {
        if dictated.is_empty() {
            return false;
        }
        let (before, after) = self.buffer.split_at(self.cursor);
        let leads = !before.is_empty() && !before.ends_with(' ') && !dictated.starts_with(' ');
        let trails = !after.is_empty() && !after.starts_with(' ') && !dictated.ends_with(' ');
        if trails {
            self.buffer.insert(self.cursor, ' ');
        }
        if leads {
            self.insert_char(' ');
        }
        self.insert_str(dictated)
    }
}

impl Field<NoteBuffer> {
    pub fn insert_char(&mut self, ch: char) -> Result<(), String> {
        self.cursor = self.buffer.insert_char(self.cursor, ch)?;
        Ok(())
    }

    pub fn paste(&mut self, text: &str, scan_bytes_max: usize) -> bool {
        let inserted = self.buffer.paste_at(self.cursor, text, scan_bytes_max);
        self.cursor += inserted;
        inserted > 0
    }
}

#[must_use]
pub fn drawn(text: &str) -> String {
    text.replace('\t', " ")
}

fn prev_boundary(text: &str, at: usize) -> usize {
    text[..at]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(start, _)| start)
}

fn next_boundary(text: &str, at: usize) -> usize {
    text[at..]
        .graphemes(true)
        .next()
        .map_or(at, |grapheme| at + grapheme.len())
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |newline| newline + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..]
        .find('\n')
        .map_or(text.len(), |newline| at + newline)
}

fn word_start(text: &str, at: usize) -> usize {
    let start = line_start(text, at);
    let kept = text[start..at]
        .trim_end()
        .trim_end_matches(|c: char| !c.is_whitespace());
    start + kept.len()
}

fn column(text: &str, line_start: usize, at: usize) -> usize {
    text[line_start..at].graphemes(true).count()
}

fn at_column(text: &str, line_start: usize, column: usize) -> usize {
    let line = &text[line_start..line_end(text, line_start)];
    line.grapheme_indices(true)
        .nth(column)
        .map_or(line_start + line.len(), |(at, _)| line_start + at)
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
    assert!(!rows.is_empty(), "a wrapped line has at least one row");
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
    let last_index = rows.len() - 1;
    let last = &rows[last_index];
    let col = 1 + crate::sweep::cells(&line[last.clone()]);
    (last_index, u16::try_from(col).unwrap_or(u16::MAX))
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect};
    use ratatui::style::Style;

    use super::*;

    fn field(text: &str, cursor: usize) -> Field<String> {
        let mut field = Field::new(text.to_owned());
        while field.cursor > cursor {
            field.move_left();
        }
        assert_eq!(field.cursor, cursor, "{text:?} has a boundary at {cursor}");
        field
    }

    fn placed(text: &str, cursor: usize, width: usize) -> (usize, u16) {
        let caret = field(text, cursor).caret("› ", width);
        (caret.row, caret.column)
    }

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
    fn utf8_cursor_movement_and_mid_buffer_edits() {
        let mut edited = Field::new("café 日本語".to_owned());
        edited.move_left();
        edited.move_left();
        edited.move_right();
        assert_eq!(&edited.as_str()[edited.cursor..], "語");

        assert!(edited.backspace());
        assert_eq!(edited.as_str(), "café 日語");
        assert!(edited.delete());
        assert_eq!(edited.as_str(), "café 日");
        assert!(!edited.delete());

        edited.move_home();
        assert!(!edited.backspace());
        assert!(edited.insert_str("hi "));
        assert!(!edited.insert_str(""));
        assert_eq!((edited.as_str(), edited.cursor), ("hi café 日", 3));

        edited.move_end();
        assert!(edited.delete_prev_word());
        assert_eq!(edited.as_str(), "hi café ");
        assert!(edited.delete_prev_word());
        assert_eq!(edited.as_str(), "hi ");
        assert!(edited.delete_to_line_start());
        assert!(!edited.delete_to_line_start());
        assert_eq!((edited.as_str(), edited.cursor), ("", 0));
    }

    #[test]
    fn deleting_to_the_line_end_keeps_the_lines_below() {
        let mut edited = field("café\nab", 1);
        assert!(edited.delete_to_line_end());
        assert!(!edited.delete_to_line_end());
        assert_eq!((edited.as_str(), edited.cursor), ("c\nab", 1));
    }

    #[test]
    fn a_step_or_a_deletion_takes_a_whole_grapheme() {
        for grapheme in ["e\u{301}", "👩\u{200d}💻", "🇧🇷"] {
            let mut edited = Field::new(format!("a{grapheme}b"));
            edited.move_left();
            edited.move_left();
            assert_eq!(edited.cursor, 1, "{grapheme:?}");
            edited.move_right();
            assert_eq!(edited.cursor, 1 + grapheme.len(), "{grapheme:?}");
            assert!(edited.backspace());
            assert_eq!(edited.as_str(), "ab");
            assert!(edited.insert_str(grapheme));
            edited.move_left();
            assert!(edited.delete());
            assert_eq!(edited.as_str(), "ab");
        }
    }

    #[test]
    fn vertical_movement_keeps_the_column_and_stops_at_the_ends() {
        let mut edited = Field::new("café\nab\n日本語xyz".to_owned());
        edited.move_down();
        assert_eq!(edited.cursor, edited.as_str().len());
        edited.move_up();
        assert_eq!(&edited.as_str()[..edited.cursor], "café\nab");
        edited.move_up();
        assert_eq!(&edited.as_str()[..edited.cursor], "ca");
        edited.move_up();
        assert_eq!(&edited.as_str()[..edited.cursor], "ca");
        edited.move_down();
        assert_eq!(&edited.as_str()[..edited.cursor], "café\nab");
        edited.move_down();
        assert_eq!(&edited.as_str()[edited.cursor..], "語xyz");
    }

    #[test]
    fn dictation_is_spaced_from_the_words_around_it() {
        for (text, cursor, spaced, after) in [
            ("fix bug", 4, "fix urgent bug", 10),
            ("fix bug", 3, "fix urgent bug", 10),
            ("bug", 0, "urgent bug", 6),
            ("", 0, "urgent", 6),
        ] {
            let mut edited = field(text, cursor);
            assert!(edited.insert_dictated("urgent"));
            assert_eq!((edited.as_str(), edited.cursor), (spaced, after));
        }
    }

    #[test]
    fn caret_tracks_multibyte_chars_and_trailing_spaces() {
        assert_eq!(placed("", 0, 20), (0, 3));
        assert_eq!(placed("ok ", 3, 20), (0, 6));
        assert_eq!(placed("ok ", 0, 20), (0, 3));

        let wide = "café 日本";
        assert_eq!(placed(wide, "café ".len(), 20), (0, 8));
        assert_eq!(placed(wide, "café 日".len(), 20), (0, 10));

        assert_eq!(placed("hello world", 5, 9), (0, 8));
        assert_eq!(placed("hello world", 6, 9), (1, 1));
        assert_eq!(placed("hello world", 11, 9), (1, 6));

        let multi = "ok \n日本語\n";
        assert_eq!(placed(multi, 3, 20), (0, 6));
        assert_eq!(placed(multi, 4, 20), (1, 1));
        assert_eq!(placed(multi, "ok \n日".len(), 20), (1, 3));
        assert_eq!(placed(multi, multi.len(), 20), (2, 1));
        assert_eq!(placed("a\tb", 2, 20), (0, 5));
    }

    #[test]
    fn caret_rows_match_the_rows_the_menu_wraps() {
        let texts = [
            "",
            "one",
            "hello wide world of words",
            "two  spaces   three    four",
            "trailing spaces     ",
            "averyveryverylongwordthatneverfits then short",
            "日本語 日本語日本語日本語 café",
            "👩\u{200d}💻 👩\u{200d}💻👩\u{200d}💻 e\u{301}e\u{301}e\u{301}e\u{301}",
        ];
        for text in texts {
            let shown = format!("› {text}");
            for width in 0..24 {
                let drawn: Vec<String> = crate::menu::wrap(&shown, width, Style::new())
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                let rows: Vec<String> = wrapped_visual_rows(&shown, width)
                    .into_iter()
                    .map(|row| format!(" {}", &shown[row]))
                    .collect();
                assert_eq!(rows, drawn, "{text:?} at {width}");
            }
        }
    }
}

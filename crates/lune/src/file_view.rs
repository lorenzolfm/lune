use std::env;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::highlight::{Language, SyntaxRole, TokenSpan, highlight_line};
use lune_protocol::diff::RelativePath;
use luned::files::{FileBody, ReadFileContent};
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::cursor::{self, CursorPlacement};
use crate::fuzzy::SingleLine;
use crate::menu::{self, PaneKey};
use crate::moonlight;
use crate::sidebar;
use crate::sweep;

const SEARCH_QUERY_BYTES_MAX: usize = 128;
const ERROR_MESSAGE_BYTES_MAX: usize = 2048;
const ERROR_MESSAGE_SCAN_CHARS_MAX: usize = ERROR_MESSAGE_BYTES_MAX * 4;
const DEFAULT_ERROR_MESSAGE: &str = "Could not read file";
const MOUSE_SCROLL_LINES: usize = 3;
const TAB_SPACES: &str = "    ";
const HEADER_ROWS: u16 = 1;
const BANNER_ROWS: u16 = 1;
const FOOTER_ROWS: u16 = 1;
const FOOTER_HINTS: &str =
    " j/k scroll · Ctrl-d/Ctrl-u half page · / search · n/N match · g/G top/bottom · e edit ";
const SEARCH_TYPING_HINTS: &str = "Enter find · Esc cancel";
const SEARCH_BROWSE_HINTS: &str = "n/N match · Esc clear";
const SEARCH_BROWSE_EMPTY_HINTS: &str = "Esc clear";

const _: () = assert!(ERROR_MESSAGE_BYTES_MAX >= DEFAULT_ERROR_MESSAGE.len());
const _: () = assert!(ERROR_MESSAGE_SCAN_CHARS_MAX >= ERROR_MESSAGE_BYTES_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileAction {
    None,
    Redraw,
    Edit { path: RelativePath, line: usize },
}

impl FileAction {
    fn redraw_if(changed: bool) -> Self {
        if changed {
            FileAction::Redraw
        } else {
            FileAction::None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileCommand {
    Edit,
    Search,
    NextMatch,
    PrevMatch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FilePaneContext {
    #[default]
    NonText,
    Text {
        has_matches: bool,
    },
}

impl FilePaneContext {
    #[must_use]
    pub const fn fits(self, command: FileCommand) -> bool {
        match (command, self) {
            (FileCommand::Edit, _) | (FileCommand::Search, FilePaneContext::Text { .. }) => true,
            (
                FileCommand::NextMatch | FileCommand::PrevMatch,
                FilePaneContext::Text { has_matches },
            ) => has_matches,
            (
                FileCommand::Search | FileCommand::NextMatch | FileCommand::PrevMatch,
                FilePaneContext::NonText,
            ) => false,
        }
    }
}

type Query = SingleLine<SEARCH_QUERY_BYTES_MAX>;

mod file_search {
    use luned::keys::SingleKeyShortcuts;

    use super::{
        CodeLines, Query, SEARCH_BROWSE_EMPTY_HINTS, SEARCH_BROWSE_HINTS, SEARCH_TYPING_HINTS,
    };
    use crate::{menu, sidebar, sweep};

    pub(super) struct SearchFooter {
        pub(super) text: String,
        pub(super) cursor_col: Option<u16>,
    }

    #[derive(Clone, Debug, Default)]
    enum SearchMatches {
        #[default]
        Empty,
        Found {
            lines: Vec<usize>,
            active: usize,
        },
    }

    impl SearchMatches {
        fn of(lines: Vec<usize>) -> Self {
            if lines.is_empty() {
                return Self::Empty;
            }
            assert!(
                lines.windows(2).all(|pair| pair[0] < pair[1]),
                "search matches are strictly ascending for binary search"
            );
            Self::Found { lines, active: 0 }
        }

        fn is_empty(&self) -> bool {
            matches!(self, Self::Empty)
        }

        fn contains(&self, line_index: usize) -> bool {
            match self {
                Self::Empty => false,
                Self::Found { lines, .. } => lines.binary_search(&line_index).is_ok(),
            }
        }

        fn current_line(&self) -> Option<usize> {
            match self {
                Self::Empty => None,
                Self::Found { lines, active } => {
                    assert!(*active < lines.len(), "active search match stays in bounds");
                    Some(lines[*active])
                }
            }
        }

        fn step(&mut self, forward: bool) {
            let Self::Found { lines, active } = self else {
                return;
            };
            let len = lines.len();
            assert!(len > 0, "found search matches are non-empty");
            assert!(*active < len, "active search match stays in bounds");
            let by = if forward { 1 } else { len - 1 };
            *active = (*active + by) % len;
            assert!(*active < len, "stepped search match stays in bounds");
        }

        fn count_label(&self) -> String {
            match self {
                Self::Empty => "0 matches".to_owned(),
                Self::Found { lines, active } => {
                    assert!(*active < lines.len(), "active search match stays in bounds");
                    format!("{}/{}", *active + 1, lines.len())
                }
            }
        }
    }

    #[derive(Clone, Debug, Default)]
    struct ActiveSearch {
        query: Query,
        matches: SearchMatches,
    }

    impl ActiveSearch {
        fn needle(&self) -> String {
            self.query.as_str().to_ascii_lowercase()
        }

        fn recompute(&mut self, lines: &CodeLines) {
            let needle = self.needle();
            if needle.is_empty() {
                self.matches = SearchMatches::Empty;
                return;
            }
            let found: Vec<usize> = lines
                .texts()
                .enumerate()
                .filter(|(_, text)| text.to_ascii_lowercase().contains(&needle))
                .map(|(index, _)| index)
                .collect();
            self.matches = SearchMatches::of(found);
        }

        fn footer(
            &self,
            typing: bool,
            shortcuts: SingleKeyShortcuts,
            width: usize,
        ) -> SearchFooter {
            const QUERY_COLUMNS_MIN: usize = 4;
            let count = self.matches.count_label();
            let raw_hints = if typing {
                SEARCH_TYPING_HINTS
            } else if self.matches.is_empty() {
                SEARCH_BROWSE_EMPTY_HINTS
            } else {
                SEARCH_BROWSE_HINTS
            };
            let hints = menu::pane_hints(raw_hints, shortcuts);
            assert!(!hints.is_empty(), "search footer always retains Esc hint");
            let status = format!("  ({count})");
            let prefix = if width > 2 { " /" } else { "/" };
            let room = width.saturating_sub(prefix.len());
            let query = self.query.as_str();
            let cursor_cells = usize::from(typing);
            let field_width_min = (sweep::cells(query) + cursor_cells).min(QUERY_COLUMNS_MIN);
            let (field_width, trailer) = match room.checked_sub(status.len()) {
                Some(field_width) if field_width >= field_width_min => {
                    (field_width, format!("{status}  {hints} "))
                }
                _ => (room, String::new()),
            };
            if !typing {
                let fitted = sidebar::tail(query, field_width);
                return SearchFooter {
                    text: format!("{prefix}{fitted}{trailer}"),
                    cursor_col: None,
                };
            }
            let viewport = self.query.viewport(field_width);
            let prefix_cols = u16::try_from(prefix.len()).expect("search prefix fits a u16");
            let cursor_col = prefix_cols.saturating_add(viewport.cursor_col);
            assert!(
                usize::from(cursor_col) <= prefix.len() + field_width,
                "search cursor stays within the query field"
            );
            SearchFooter {
                text: format!("{prefix}{}{trailer}", viewport.text),
                cursor_col: Some(cursor_col),
            }
        }
    }

    #[derive(Clone, Debug, Default)]
    enum SearchMode {
        #[default]
        Inactive,
        Typing(ActiveSearch),
        Browsing(ActiveSearch),
    }

    #[derive(Clone, Debug, Default)]
    pub(super) struct FileSearch(SearchMode);

    impl FileSearch {
        pub(super) fn is_typing(&self) -> bool {
            matches!(self.0, SearchMode::Typing(_))
        }

        fn active(&self) -> Option<&ActiveSearch> {
            match &self.0 {
                SearchMode::Inactive => None,
                SearchMode::Typing(state) | SearchMode::Browsing(state) => Some(state),
            }
        }

        pub(super) fn has_matches(&self) -> bool {
            self.current_line().is_some()
        }

        pub(super) fn contains_match(&self, line_index: usize) -> bool {
            self.active()
                .is_some_and(|state| state.matches.contains(line_index))
        }

        pub(super) fn needle(&self) -> String {
            self.active().map_or_else(String::new, ActiveSearch::needle)
        }

        pub(super) fn current_line(&self) -> Option<usize> {
            self.active()?.matches.current_line()
        }

        pub(super) fn start(&mut self) {
            let existing = std::mem::take(&mut self.0);
            self.0 = match existing {
                SearchMode::Inactive => SearchMode::Typing(ActiveSearch::default()),
                SearchMode::Typing(state) | SearchMode::Browsing(state) => {
                    SearchMode::Typing(state)
                }
            };
        }

        pub(super) fn commit(&mut self) {
            assert!(self.is_typing(), "only a typed search can be committed");
            if let SearchMode::Typing(state) = std::mem::take(&mut self.0)
                && !state.query.is_empty()
            {
                self.0 = SearchMode::Browsing(state);
            }
        }

        pub(super) fn clear(&mut self) -> bool {
            let was_active = !matches!(self.0, SearchMode::Inactive);
            self.0 = SearchMode::Inactive;
            was_active
        }

        pub(super) fn edit_query(
            &mut self,
            lines: &CodeLines,
            edit: impl FnOnce(&mut Query) -> bool,
        ) -> bool {
            let SearchMode::Typing(state) = &mut self.0 else {
                return false;
            };
            if !edit(&mut state.query) {
                return false;
            }
            state.recompute(lines);
            true
        }

        pub(super) fn step(&mut self, forward: bool) {
            match &mut self.0 {
                SearchMode::Inactive => {}
                SearchMode::Typing(state) | SearchMode::Browsing(state) => {
                    state.matches.step(forward);
                }
            }
        }

        pub(super) fn footer(
            &self,
            shortcuts: SingleKeyShortcuts,
            width: usize,
        ) -> Option<SearchFooter> {
            let state = self.active()?;
            assert!(self.is_typing() || !state.query.is_empty());
            Some(state.footer(self.is_typing(), shortcuts, width))
        }
    }
}

use file_search::FileSearch;

#[derive(Clone, Debug)]
struct ErrorMessage(String);

impl ErrorMessage {
    fn new(raw: &str) -> Self {
        let mut out = String::with_capacity(raw.len().min(ERROR_MESSAGE_BYTES_MAX));
        let mut pending_space = false;
        for ch in raw.chars().take(ERROR_MESSAGE_SCAN_CHARS_MAX) {
            if ch.is_control() || ch.is_whitespace() {
                if !out.is_empty() {
                    pending_space = true;
                }
                continue;
            }
            let space_bytes = usize::from(pending_space);
            if out.len() + space_bytes + ch.len_utf8() > ERROR_MESSAGE_BYTES_MAX {
                break;
            }
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
        if out.is_empty() {
            out.push_str(DEFAULT_ERROR_MESSAGE);
        }
        assert!(!out.is_empty(), "sanitized error message is never empty");
        assert!(
            out.len() <= ERROR_MESSAGE_BYTES_MAX,
            "sanitized error message stays within byte bound"
        );
        assert!(
            !out.chars().any(char::is_control),
            "sanitized error message contains no control characters"
        );
        Self(out)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

mod code_lines {
    use lune_diff::highlight::{Language, TokenSpan, highlight_line};

    use super::sanitize_line;

    #[derive(Clone, Debug)]
    struct CodeLine {
        text: String,
        tokens: Option<Vec<TokenSpan>>,
    }

    #[derive(Clone, Debug)]
    pub(super) struct CodeLines {
        language: Language,
        lines: Vec<CodeLine>,
    }

    impl CodeLines {
        pub(super) fn new(language: Language, content: &str) -> Self {
            let lines = content
                .lines()
                .map(|raw| CodeLine {
                    text: sanitize_line(raw),
                    tokens: None,
                })
                .collect();
            Self { language, lines }
        }

        pub(super) const fn language(&self) -> Language {
            self.language
        }

        pub(super) fn len(&self) -> usize {
            self.lines.len()
        }

        pub(super) fn is_empty(&self) -> bool {
            self.lines.is_empty()
        }

        pub(super) fn texts(&self) -> impl Iterator<Item = &str> {
            self.lines.iter().map(|line| line.text.as_str())
        }

        pub(super) fn iter_highlighted(
            &mut self,
            start: usize,
            count: usize,
        ) -> impl Iterator<Item = (usize, &str, &[TokenSpan])> {
            let language = self.language;
            self.lines
                .iter_mut()
                .enumerate()
                .skip(start)
                .take(count)
                .map(move |(index, line)| {
                    let tokens = line
                        .tokens
                        .get_or_insert_with(|| highlight_line(&line.text, language));
                    (index, line.text.as_str(), tokens.as_slice())
                })
        }

        #[cfg(test)]
        pub(super) fn cached_indices(&self) -> Vec<usize> {
            self.lines
                .iter()
                .enumerate()
                .filter_map(|(index, line)| line.tokens.is_some().then_some(index))
                .collect()
        }

        #[cfg(test)]
        pub(super) fn line_at(&self, index: usize) -> (&str, Option<&[TokenSpan]>) {
            let line = &self.lines[index];
            (line.text.as_str(), line.tokens.as_deref())
        }
    }
}

use code_lines::CodeLines;

#[derive(Clone, Debug)]
struct FileText {
    lines: CodeLines,
    cut_from: Option<u64>,
    scroll: usize,
    cursor: usize,
    viewport_height: usize,
    search: FileSearch,
}

impl FileText {
    fn new(path: &RelativePath, content: &str, cut_from: Option<u64>) -> Self {
        let language = Language::from_path(path.as_str());
        let lines = CodeLines::new(language, content);
        Self {
            lines,
            cut_from,
            scroll: 0,
            cursor: 0,
            viewport_height: 1,
            search: FileSearch::default(),
        }
    }

    fn clamp_cursor(&mut self) {
        let height = self.viewport_height.max(1);
        self.cursor = self.cursor.min(self.lines.len().saturating_sub(1));
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll.saturating_add(height) {
            self.scroll = self.cursor + 1 - height;
        }
        self.scroll = self.scroll.min(self.lines.len().saturating_sub(height));
    }

    fn move_cursor(&mut self, next: usize) -> bool {
        let before = (self.cursor, self.scroll);
        self.cursor = next;
        self.clamp_cursor();
        before != (self.cursor, self.scroll)
    }

    fn move_down(&mut self, lines: usize) -> bool {
        self.move_cursor(self.cursor.saturating_add(lines))
    }

    fn move_up(&mut self, lines: usize) -> bool {
        self.move_cursor(self.cursor.saturating_sub(lines))
    }

    fn jump_to_match(&mut self) -> bool {
        let Some(line) = self.search.current_line() else {
            return false;
        };
        self.move_cursor(line);
        true
    }

    fn step_match(&mut self, forward: bool) -> bool {
        self.search.step(forward);
        self.jump_to_match()
    }

    fn start_search(&mut self) -> bool {
        self.search.start();
        true
    }

    fn clear_search(&mut self) -> bool {
        self.search.clear()
    }

    fn edit_query(&mut self, edit: impl FnOnce(&mut Query) -> bool) -> bool {
        if !self.search.edit_query(&self.lines, edit) {
            return false;
        }
        self.jump_to_match();
        true
    }

    fn search_key(&mut self, key: &KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        match key.code {
            KeyCode::Esc => self.clear_search(),
            KeyCode::Enter => {
                self.search.commit();
                self.jump_to_match();
                true
            }
            KeyCode::Backspace => self.edit_query(Query::pop),
            KeyCode::Char(typed) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.edit_query(|query| query.push(typed))
            }
            _ => false,
        }
    }

    fn pane_key(&mut self, key: PaneKey) -> bool {
        let half_page = (self.viewport_height / 2).max(1);
        match key {
            PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => self.move_down(1),
            PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => self.move_up(1),
            PaneKey::Ctrl('d') | PaneKey::Bare(KeyCode::PageDown) => self.move_down(half_page),
            PaneKey::Ctrl('u') | PaneKey::Bare(KeyCode::PageUp) => self.move_up(half_page),
            PaneKey::Shortcut('g') | PaneKey::Bare(KeyCode::Home) => self.move_cursor(0),
            PaneKey::Shortcut('G') | PaneKey::Bare(KeyCode::End) => self.move_cursor(usize::MAX),
            PaneKey::Bare(KeyCode::Esc) => self.clear_search(),
            _ => false,
        }
    }

    fn rows_above(&self) -> u16 {
        HEADER_ROWS + self.cut_from.map_or(0, |_| BANNER_ROWS)
    }

    fn mouse(&mut self, mouse: MouseEvent, local: Position) {
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                self.move_down(MOUSE_SCROLL_LINES);
            }
            MouseEventKind::ScrollUp => {
                self.move_up(MOUSE_SCROLL_LINES);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(row) = local.y.checked_sub(self.rows_above()).map(usize::from) else {
                    return;
                };
                let line = self.scroll.saturating_add(row);
                if row < self.viewport_height && line < self.lines.len() {
                    self.move_cursor(line);
                }
            }
            _ => {}
        }
    }

    fn draw(
        &mut self,
        path: &RelativePath,
        buffer: &mut Buffer,
        area: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<CursorPlacement> {
        assert!(area.width > 0, "file text draw requires non-zero width");
        assert!(area.height > 0, "file text draw requires non-zero height");
        let bottom = area.bottom();
        let place = if self.lines.is_empty() {
            "0 lines".to_owned()
        } else {
            format!("{}/{}", self.cursor + 1, self.lines.len())
        };
        let language = language_label(self.lines.language());
        draw_pinned_header(
            buffer,
            area,
            path.as_str(),
            &format!("[{language}]  {place}"),
        );

        let footer = (area.height > HEADER_ROWS + FOOTER_ROWS).then(|| bottom - FOOTER_ROWS);
        let body_bottom = footer.unwrap_or(bottom);
        if let Some(total_bytes) = self.cut_from {
            let size = format_byte_size(total_bytes);
            let banner = format!(
                "Only the start of this file is shown ({size}){}",
                edit_hint(shortcuts)
            );
            draw_banner(buffer, area, body_bottom, &banner);
        }
        let body = area.y.saturating_add(self.rows_above()).min(body_bottom);
        assert!(body <= body_bottom, "body start does not pass body bottom");
        self.viewport_height = usize::from(body_bottom - body).max(1);
        self.clamp_cursor();

        if self.lines.is_empty() {
            if self.cut_from.is_none() && body < body_bottom {
                let placeholder = format!(" Empty file{}", edit_hint(shortcuts));
                let style = Style::new().fg(moonlight::MUTE);
                buffer.set_stringn(area.x, body, placeholder, usize::from(area.width), style);
            }
        } else {
            let digits = self.lines.len().to_string().len().max(3);
            let needle = self.search.needle();
            let visible = usize::from(body_bottom - body);
            let shown = self.lines.iter_highlighted(self.scroll, visible);
            for (y, (index, line, tokens)) in (body..body_bottom).zip(shown) {
                let backdrop = if index == self.cursor {
                    Some(moonlight::CURSOR)
                } else if self.search.contains_match(index) {
                    Some(moonlight::SELECTED)
                } else {
                    None
                };
                let number = if let Some(backdrop) = backdrop {
                    fill_row(buffer, area, y, Style::new().bg(backdrop));
                    moonlight::on(moonlight::MUTE, backdrop)
                } else {
                    Style::new().fg(moonlight::MUTE)
                };
                let mut spans = vec![Span::styled(format!("{:>digits$}  ", index + 1), number)];
                let room = usize::from(area.width).saturating_sub(digits + 2);
                spans.extend(highlighted_spans(line, tokens, backdrop, &needle, room));
                draw_spans(buffer, area, y, &spans);
            }
        }

        if let Some(footer) = footer {
            let style = Style::new().bg(moonlight::HEADER).fg(moonlight::MUTE);
            if let Some(search_footer) = self.search.footer(shortcuts, usize::from(area.width)) {
                draw_bar(buffer, area, footer, &search_footer.text, style);
                if let Some(cursor_col) = search_footer.cursor_col {
                    return CursorPlacement::text_input(
                        Position::new(area.x.saturating_add(cursor_col), footer),
                        area,
                    );
                }
            } else {
                let told = menu::pane_hints(FOOTER_HINTS, shortcuts);
                draw_bar(buffer, area, footer, &told, style);
            }
        }
        let row = u16::try_from(self.cursor - self.scroll).unwrap_or(u16::MAX);
        let body_row = body.saturating_add(row).min(body_bottom.saturating_sub(1));
        cursor::navigation_on_row(buffer, area, body_row)
    }
}

#[derive(Clone, Debug)]
enum FilePaneState {
    Unread,
    Reading,
    Text(Box<FileText>),
    Binary { total_bytes: u64 },
    Failed(ErrorMessage),
}

#[derive(Clone, Debug)]
pub struct FilePane {
    path: RelativePath,
    state: FilePaneState,
}

impl FilePane {
    #[must_use]
    pub fn new(path: RelativePath) -> Self {
        Self {
            path,
            state: FilePaneState::Unread,
        }
    }

    #[must_use]
    pub fn path(&self) -> &RelativePath {
        &self.path
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        matches!(&self.state, FilePaneState::Text(text) if text.search.is_typing())
    }

    pub fn mark_unread(&mut self) {
        self.state = FilePaneState::Unread;
    }

    pub fn start_read(&mut self) -> Option<RelativePath> {
        if !matches!(self.state, FilePaneState::Unread) {
            return None;
        }
        self.state = FilePaneState::Reading;
        Some(self.path.clone())
    }

    pub fn loaded(&mut self, read: Result<ReadFileContent, String>) {
        self.state = match read {
            Ok(ReadFileContent {
                total_bytes,
                body: FileBody::Text { content, truncated },
            }) => FilePaneState::Text(Box::new(FileText::new(
                &self.path,
                &content,
                truncated.then_some(total_bytes),
            ))),
            Ok(ReadFileContent {
                total_bytes,
                body: FileBody::Binary,
            }) => FilePaneState::Binary { total_bytes },
            Err(why) => FilePaneState::Failed(ErrorMessage::new(&why)),
        };
    }

    pub fn pane_context(&self) -> FilePaneContext {
        match &self.state {
            FilePaneState::Text(text) => FilePaneContext::Text {
                has_matches: text.search.has_matches(),
            },
            FilePaneState::Unread
            | FilePaneState::Reading
            | FilePaneState::Binary { .. }
            | FilePaneState::Failed(_) => FilePaneContext::NonText,
        }
    }

    pub fn run_command(&mut self, command: FileCommand) -> FileAction {
        let text = match &mut self.state {
            FilePaneState::Text(text) => Some(text),
            _ => None,
        };
        match command {
            FileCommand::Edit => FileAction::Edit {
                line: text.map_or(1, |text| text.cursor + 1),
                path: self.path.clone(),
            },
            FileCommand::Search => {
                FileAction::redraw_if(text.is_some_and(|text| text.start_search()))
            }
            FileCommand::NextMatch => {
                FileAction::redraw_if(text.is_some_and(|text| text.step_match(true)))
            }
            FileCommand::PrevMatch => {
                FileAction::redraw_if(text.is_some_and(|text| text.step_match(false)))
            }
        }
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> FileAction {
        if let FilePaneState::Text(text) = &mut self.state
            && text.search.is_typing()
        {
            return FileAction::redraw_if(text.search_key(key));
        }
        let key = PaneKey::of(key, shortcuts);
        match key {
            PaneKey::Shortcut('e') => self.run_command(FileCommand::Edit),
            PaneKey::Shortcut('/') => self.run_command(FileCommand::Search),
            PaneKey::Shortcut('n') => self.run_command(FileCommand::NextMatch),
            PaneKey::Shortcut('N') => self.run_command(FileCommand::PrevMatch),
            _ => {
                let text = match &mut self.state {
                    FilePaneState::Text(text) => Some(text),
                    _ => None,
                };
                FileAction::redraw_if(text.is_some_and(|text| text.pane_key(key)))
            }
        }
    }

    pub fn paste(&mut self, pasted: &str) -> bool {
        match &mut self.state {
            FilePaneState::Text(text) if text.search.is_typing() => {
                text.edit_query(|query| query.push_str(pasted))
            }
            _ => false,
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent, local: Position) {
        if let FilePaneState::Text(text) = &mut self.state {
            text.mouse(mouse, local);
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<CursorPlacement> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let width = usize::from(area.width);
        let mute = Style::new().fg(moonlight::MUTE);
        let path = &self.path;
        let placement = match &mut self.state {
            FilePaneState::Unread | FilePaneState::Reading => {
                let told = format!("Loading {path}…");
                buffer.set_stringn(area.x, area.y, told, width, mute);
                cursor::navigation_on_row(buffer, area, area.y)
            }
            FilePaneState::Failed(why) => {
                draw_pinned_header(buffer, area, path.as_str(), "[Error]");
                let bottom = area.bottom();
                let footer =
                    (area.height > HEADER_ROWS + FOOTER_ROWS).then(|| bottom - FOOTER_ROWS);
                let body_bottom = footer.unwrap_or(bottom);
                let body = area.y.saturating_add(HEADER_ROWS).min(body_bottom);
                let (text_x, wrap_width) = if width > 2 {
                    (area.x + 1, width - 2)
                } else {
                    (area.x, width)
                };
                let message = why.as_str();
                assert!(
                    !message.is_empty(),
                    "failed file error message is non-empty"
                );
                assert!(wrap_width > 0, "error wrap width is positive");
                for (y, line) in (body..body_bottom).zip(textwrap::wrap(message, wrap_width)) {
                    buffer.set_stringn(text_x, y, line.as_ref(), wrap_width, mute);
                }
                if let Some(footer) = footer {
                    let style = Style::new().bg(moonlight::HEADER).fg(moonlight::MUTE);
                    let told = format!(" {}", edit_action_hint(shortcuts));
                    draw_bar(buffer, area, footer, &told, style);
                }
                cursor::navigation_on_row(buffer, area, area.y)
            }
            FilePaneState::Binary { total_bytes } => {
                draw_pinned_header(buffer, area, path.as_str(), "[Binary]");
                let size = format_byte_size(*total_bytes);
                let banner = format!("Binary file ({size}), no preview{}", edit_hint(shortcuts));
                draw_banner(buffer, area, area.bottom(), &banner);
                cursor::navigation_on_row(buffer, area, area.y)
            }
            FilePaneState::Text(text) => text.draw(path, buffer, area, shortcuts),
        };
        if focused { placement } else { None }
    }
}

#[must_use]
pub fn tab_label(path: &RelativePath) -> &str {
    let path = path.as_str();
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn edit_action_hint(shortcuts: SingleKeyShortcuts) -> String {
    let key = menu::pane_keys("e", shortcuts)
        .unwrap_or_else(|| menu::space_keys(crate::actions::Action::FileEdit));
    format!("{key} opens it in $EDITOR")
}

fn edit_hint(shortcuts: SingleKeyShortcuts) -> String {
    format!(" · {}", edit_action_hint(shortcuts))
}

fn fill_row(buffer: &mut Buffer, area: Rect, y: u16, style: Style) {
    for x in area.left()..area.right() {
        if let Some(cell) = buffer.cell_mut((x, y)) {
            cell.set_char(' ').set_style(style);
        }
    }
}

fn draw_bar(buffer: &mut Buffer, area: Rect, y: u16, told: &str, style: Style) {
    fill_row(buffer, area, y, style);
    buffer.set_stringn(area.x, y, told, usize::from(area.width), style);
}

fn draw_pinned_header(buffer: &mut Buffer, area: Rect, left: &str, right: &str) {
    assert!(
        area.height >= HEADER_ROWS,
        "pinned header requires at least one row"
    );
    let right_width = sweep::cells(right);
    assert!(right_width > 0, "pinned header requires non-empty metadata");
    let style = Style::new().bg(moonlight::HEADER).fg(moonlight::TEXT);
    fill_row(buffer, area, area.y, style);
    let width = usize::from(area.width);
    if width == 0 {
        return;
    }
    if right_width >= width {
        buffer.set_stringn(area.x, area.y, right, width, style);
        return;
    }
    let right_margin = usize::from(width >= right_width + 2);
    let right_offset = width - right_width - right_margin;
    assert!(right_offset < width, "right header fits within width");
    let right_x = area
        .x
        .saturating_add(u16::try_from(right_offset).expect("right offset fits a u16"));
    buffer.set_stringn(right_x, area.y, right, right_width, style);
    let gap = if right_offset >= 4 { 2 } else { 1 };
    let left_budget = right_offset.saturating_sub(1 + gap);
    if left_budget > 0 {
        assert!(
            1 + left_budget < right_offset,
            "left header text leaves a gap before pinned metadata"
        );
        let fitted = sidebar::tail(left, left_budget);
        buffer.set_stringn(area.x + 1, area.y, fitted, left_budget, style);
    }
}

fn format_byte_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const UNITS: [(u64, &str); 3] = [(KIB, "KiB"), (MIB, "MiB"), (GIB, "GiB")];
    const TENTHS_PROMOTE_MIN: u128 = 10_240;
    const _: () = assert!(TENTHS_PROMOTE_MIN == 10 * KIB as u128);

    if bytes < KIB {
        return format!("{bytes} B");
    }
    let mut unit_index = if bytes < MIB {
        0
    } else if bytes < GIB {
        1
    } else {
        2
    };
    let rounded_tenths = |unit: u64| -> u128 {
        let unit = u128::from(unit);
        (u128::from(bytes) * 10 + unit / 2) / unit
    };
    let mut tenths = rounded_tenths(UNITS[unit_index].0);
    if tenths >= TENTHS_PROMOTE_MIN && unit_index + 1 < UNITS.len() {
        unit_index += 1;
        tenths = rounded_tenths(UNITS[unit_index].0);
    }
    assert!(
        unit_index + 1 == UNITS.len() || tenths < TENTHS_PROMOTE_MIN,
        "at most one unit promotion is needed after rounding"
    );
    let label = UNITS[unit_index].1;
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 {
        format!("{whole} {label}")
    } else {
        format!("{whole}.{frac} {label}")
    }
}

fn draw_banner(buffer: &mut Buffer, area: Rect, bottom: u16, told: &str) {
    let y = area.y.saturating_add(HEADER_ROWS);
    if y < bottom {
        let style = Style::new().bg(moonlight::HEADER).fg(moonlight::YELLOW);
        draw_bar(buffer, area, y, &format!(" {told}"), style);
    }
}

fn draw_spans(buffer: &mut Buffer, area: Rect, y: u16, spans: &[Span<'_>]) {
    let mut x = area.x;
    for span in spans {
        let room = usize::from(area.right().saturating_sub(x));
        if room == 0 {
            return;
        }
        (x, _) = buffer.set_stringn(x, y, &span.content, room, span.style);
    }
}

#[must_use]
pub fn sanitize_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\t' {
            out.push_str(TAB_SPACES);
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

#[must_use]
pub fn role_color(role: SyntaxRole) -> Color {
    match role {
        SyntaxRole::Plain | SyntaxRole::Punctuation => moonlight::TEXT,
        SyntaxRole::Keyword => moonlight::MAUVE,
        SyntaxRole::Type => moonlight::BLUE,
        SyntaxRole::String => moonlight::GREEN,
        SyntaxRole::Number => moonlight::PEACH,
        SyntaxRole::Comment => moonlight::MUTE,
        SyntaxRole::Macro | SyntaxRole::Heading | SyntaxRole::Operator => moonlight::CYAN,
        SyntaxRole::Attribute => moonlight::YELLOW,
    }
}

const fn language_label(language: Language) -> &'static str {
    match language {
        Language::Rust => "Rust",
        Language::Nix => "Nix",
        Language::TypeScript => "TypeScript",
        Language::Python => "Python",
        Language::Go => "Go",
        Language::Swift => "Swift",
        Language::Shell => "Shell",
        Language::Proto => "Proto",
        Language::Toml => "TOML",
        Language::Json => "JSON",
        Language::Yaml => "YAML",
        Language::Markdown => "Markdown",
        Language::Plain => "Text",
    }
}

fn visible_prefix(line: &str, mut columns: usize) -> &str {
    if columns >= line.len() {
        return line;
    }
    for (start, grapheme) in line.grapheme_indices(true) {
        let width = usize::from(grapheme.cell_width());
        if width > columns {
            return &line[..start];
        }
        columns -= width;
    }
    line
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Highlight {
    Syntax(SyntaxRole),
    Match,
}

fn highlighted_spans(
    line: &str,
    tokens: &[TokenSpan],
    bg: Option<Color>,
    needle: &str,
    columns: usize,
) -> Vec<Span<'static>> {
    let visible = visible_prefix(line, columns);
    let search_end =
        line.floor_char_boundary(visible.len().saturating_add(needle.len()).min(line.len()));
    let folded = if needle.is_empty() {
        String::new()
    } else {
        line[..search_end].to_ascii_lowercase()
    };
    let mut hits = folded
        .match_indices(needle)
        .filter(|(_, hit)| !hit.is_empty())
        .peekable();
    let mut syntax = tokens.iter().peekable();
    let mut spans = Vec::new();
    let mut start = 0;
    let mut role = Highlight::Syntax(SyntaxRole::Plain);
    for (at, grapheme) in visible.grapheme_indices(true) {
        while syntax.next_if(|token| token.end <= at).is_some() {}
        while hits
            .next_if(|(offset, hit)| offset + hit.len() <= at)
            .is_some()
        {}
        let next = if hits
            .peek()
            .is_some_and(|(offset, _)| *offset < at + grapheme.len())
        {
            Highlight::Match
        } else {
            Highlight::Syntax(
                syntax
                    .peek()
                    .filter(|token| token.start <= at)
                    .map_or(SyntaxRole::Plain, |token| token.role),
            )
        };
        if next != role {
            if start < at {
                spans.push(styled_slice(&visible[start..at], role, bg));
            }
            start = at;
            role = next;
        }
    }
    if start < visible.len() {
        spans.push(styled_slice(&visible[start..], role, bg));
    }
    spans
}

fn styled_slice(text: &str, role: Highlight, bg: Option<Color>) -> Span<'static> {
    assert_ne!(text, "");
    let style = match (role, bg) {
        (Highlight::Syntax(role), Some(bg)) => moonlight::on(role_color(role), bg),
        (Highlight::Syntax(role), None) => Style::new().fg(role_color(role)),
        (Highlight::Match, _) => Style::new()
            .fg(moonlight::INK)
            .bg(moonlight::YELLOW)
            .add_modifier(Modifier::BOLD),
    };
    Span::styled(text.to_owned(), style)
}

#[must_use]
pub fn highlight_snippet(
    path: &RelativePath,
    content: &str,
    max_lines: usize,
) -> Vec<Line<'static>> {
    let language = Language::from_path(path.as_str());
    content
        .lines()
        .take(max_lines)
        .map(|raw| {
            let text = sanitize_line(raw);
            let tokens = highlight_line(&text, language);
            Line::from(highlighted_spans(&text, &tokens, None, "", usize::MAX))
        })
        .collect()
}

#[must_use]
pub fn editor_argv(path: &RelativePath, line: usize) -> Vec<String> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|editor| !editor.trim().is_empty());
    editor_argv_for(editor.as_deref(), path, line)
}

fn editor_argv_for(editor: Option<&str>, path: &RelativePath, line: usize) -> Vec<String> {
    let mut argv: Vec<String> = editor
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if argv.is_empty() {
        argv.push("vi".to_owned());
    }
    let program = argv[0].rsplit('/').next().unwrap_or_default();
    let program = program.to_ascii_lowercase();
    let path = format!("./{path}");
    match program.as_str() {
        "vim" | "nvim" | "vi" | "nano" | "emacs" | "emacsclient" | "kak" | "less" | "micro" => {
            argv.extend([format!("+{line}"), path]);
        }
        "hx" | "helix" | "zed" => argv.push(format!("{path}:{line}")),
        "code" | "code-insiders" | "cursor" => {
            argv.extend(["--goto".to_owned(), format!("{path}:{line}")]);
        }
        _ => argv.push(path),
    }
    argv
}

#[cfg(test)]
mod tests {
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use lune_diff::highlight::{Language, highlight_line};
    use lune_protocol::diff::RelativePath;
    use luned::files::{FileBody, ReadFileContent};
    use luned::keys::SingleKeyShortcuts::{self, Alt, Disabled, Enabled};
    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect};
    use ratatui::style::{Color, Modifier};

    use super::{
        FileAction, FilePane, FilePaneState, editor_argv_for, format_byte_size, highlight_snippet,
        tab_label,
    };
    use crate::cursor::{CursorPlacement, CursorRole};
    use crate::moonlight;

    const MAIN: &str = "fn main() {\n    let x = 42;\n    println!(\"{x}\");\n}\n";

    fn relative(path: &str) -> RelativePath {
        RelativePath::parse(path.to_owned()).unwrap()
    }

    fn text(content: &str) -> ReadFileContent {
        ReadFileContent {
            total_bytes: content.len() as u64,
            body: FileBody::Text {
                content: content.to_owned(),
                truncated: false,
            },
        }
    }

    fn pane_of(path: &str, read: ReadFileContent) -> FilePane {
        let mut pane = FilePane::new(relative(path));
        assert_eq!(pane.start_read(), Some(relative(path)));
        pane.loaded(Ok(read));
        pane
    }

    fn render(pane: &mut FilePane, width: u16, height: u16, mode: SingleKeyShortcuts) -> Buffer {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, true, mode);
        buffer
    }

    fn drawn(
        pane: &mut FilePane,
        width: u16,
        height: u16,
        mode: SingleKeyShortcuts,
    ) -> Vec<String> {
        let buffer = render(pane, width, height, mode);
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    fn press(
        pane: &mut FilePane,
        code: KeyCode,
        modifiers: KeyModifiers,
        mode: SingleKeyShortcuts,
    ) -> FileAction {
        pane.key(&KeyEvent::new(code, modifiers), mode)
    }

    fn edit_at(path: &str, line: usize) -> FileAction {
        FileAction::Edit {
            path: relative(path),
            line,
        }
    }

    #[test]
    fn a_pane_is_read_once_until_it_is_marked_unread() {
        let mut pane = FilePane::new(relative("src/main.rs"));
        assert!(drawn(&mut pane, 40, 3, Enabled)[0].contains("Loading src/main.rs"));
        assert_eq!(pane.start_read(), Some(relative("src/main.rs")));
        assert_eq!(pane.start_read(), None, "a read is under way");
        pane.loaded(Err("no such file".to_owned()));
        let rows = drawn(&mut pane, 40, 3, Enabled);
        assert!(rows[0].contains("src/main.rs"), "{rows:?}");
        assert!(rows[0].contains("[Error]"), "{rows:?}");
        assert!(rows[1].contains("no such file"), "{rows:?}");
        assert!(rows[2].contains("e opens it in $EDITOR"), "{rows:?}");
        assert_eq!(pane.start_read(), None, "a failed read is not retried");
        pane.mark_unread();
        assert_eq!(pane.start_read(), Some(relative("src/main.rs")));
    }

    #[test]
    fn a_text_file_is_drawn_searched_and_edited_at_the_found_line() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        assert_eq!(tab_label(pane.path()), "main.rs");
        let rows = drawn(&mut pane, 60, 8, Enabled);
        assert!(rows[0].starts_with(" src/main.rs"), "{rows:?}");
        assert!(rows[0].ends_with("[Rust]  1/4 "), "{rows:?}");
        assert!(rows[2].contains("2      let x = 42;"), "{rows:?}");

        let none = KeyModifiers::NONE;
        let slash = press(&mut pane, KeyCode::Char('/'), none, Enabled);
        assert_eq!(slash, FileAction::Redraw);
        assert!(pane.is_capturing_keys());
        for typed in "print".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        press(&mut pane, KeyCode::Enter, none, Enabled);
        assert!(!pane.is_capturing_keys());
        assert!(drawn(&mut pane, 60, 8, Enabled)[7].contains("/print  (1/1)"));
        let edit = press(&mut pane, KeyCode::Char('e'), none, Enabled);
        assert_eq!(edit, edit_at("src/main.rs", 3));
    }

    #[test]
    fn a_paste_goes_into_the_search_only_while_it_is_typed() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        assert!(!pane.paste("let"), "no search takes the paste");
        press(&mut pane, KeyCode::Char('/'), KeyModifiers::NONE, Enabled);
        assert!(pane.paste("let x\n"));
        assert!(drawn(&mut pane, 60, 8, Enabled)[7].contains("/let x  (1/1)"));
        press(&mut pane, KeyCode::Enter, KeyModifiers::NONE, Enabled);
        let edit = press(&mut pane, KeyCode::Char('e'), KeyModifiers::NONE, Enabled);
        assert_eq!(edit, edit_at("src/main.rs", 2));
    }

    #[test]
    fn single_keys_follow_the_shortcut_mode_and_the_footer_says_so() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        let j = KeyCode::Char('j');
        assert_eq!(
            press(&mut pane, j, KeyModifiers::NONE, Alt),
            FileAction::None
        );
        assert_eq!(
            press(&mut pane, j, KeyModifiers::ALT, Alt),
            FileAction::Redraw
        );
        assert!(drawn(&mut pane, 100, 8, Alt)[7].contains("Alt j/k scroll"));

        for typed in ['j', 'k', 'g', 'G', '/', 'n', 'N', 'e'] {
            for modifiers in [KeyModifiers::NONE, KeyModifiers::ALT] {
                let action = press(&mut pane, KeyCode::Char(typed), modifiers, Disabled);
                assert_eq!(action, FileAction::None, "{typed} {modifiers:?}");
            }
        }
        let down = press(&mut pane, KeyCode::Down, KeyModifiers::NONE, Disabled);
        assert_eq!(down, FileAction::Redraw, "arrows work in every mode");
        let footer = drawn(&mut pane, 100, 8, Disabled)[7].clone();
        assert!(footer.contains("Ctrl-d/Ctrl-u half page"), "{footer}");
        assert!(!footer.contains("edit"), "{footer}");
    }

    #[test]
    fn a_click_moves_the_cursor_to_a_drawn_line_and_never_from_the_footer() {
        let mut pane = pane_of("big.log", text(&["line"; 20].join("\n")));
        drawn(&mut pane, 40, 6, Enabled);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        pane.mouse(click, Position::new(0, 3));
        assert!(drawn(&mut pane, 40, 6, Enabled)[0].contains("3/20"));
        pane.mouse(click, Position::new(0, 5));
        assert!(drawn(&mut pane, 40, 6, Enabled)[0].contains("3/20"));
    }

    #[test]
    fn binary_and_truncated_files_say_so() {
        let binary = ReadFileContent {
            total_bytes: 4096,
            body: FileBody::Binary,
        };
        let mut pane = pane_of("image.png", binary);
        let binary_buf = render(&mut pane, 80, 6, Enabled);
        moonlight::assert_buffer_contrast(&binary_buf, "binary file state");
        let rows = drawn(&mut pane, 80, 6, Enabled);
        assert!(rows[0].starts_with(" image.png"), "{rows:?}");
        assert!(rows[0].ends_with("[Binary] "), "{rows:?}");
        assert!(rows[1].contains("Binary file (4 KiB)"), "{rows:?}");
        assert!(rows[1].contains("e opens it in $EDITOR"), "{rows:?}");
        let disabled_rows = drawn(&mut pane, 80, 6, Disabled);
        assert!(
            disabled_rows[1].contains("Space l e opens it in $EDITOR"),
            "{disabled_rows:?}"
        );

        let truncated = ReadFileContent {
            total_bytes: 999_999,
            body: FileBody::Text {
                content: "line 1\nline 2\n".to_owned(),
                truncated: true,
            },
        };
        let mut pane = pane_of("big.log", truncated);
        let truncated_buf = render(&mut pane, 80, 6, Enabled);
        moonlight::assert_buffer_contrast(&truncated_buf, "truncated file state");
        let rows = drawn(&mut pane, 80, 6, Enabled);
        assert!(rows[1].contains("976.6 KiB"), "{rows:?}");
        assert!(rows[2].contains("line 1"), "{rows:?}");
    }

    #[test]
    fn a_pane_of_any_size_draws() {
        let truncated = ReadFileContent {
            total_bytes: 262_144,
            body: FileBody::Text {
                content: MAIN.to_owned(),
                truncated: true,
            },
        };
        let binary = ReadFileContent {
            total_bytes: 4096,
            body: FileBody::Binary,
        };
        for read in [
            Ok(text(MAIN)),
            Ok(text("")),
            Ok(truncated),
            Ok(binary),
            Err("permission denied while reading file".to_owned()),
        ] {
            let mut pane = FilePane::new(relative("src/main.rs"));
            pane.start_read();
            pane.loaded(read);
            for height in 0..5 {
                for width in 0..8 {
                    drawn(&mut pane, width, height, Enabled);
                }
            }
        }
    }

    #[test]
    fn an_editor_opens_at_the_line_and_never_reads_a_file_name_as_an_option() {
        let argv = |editor, path| editor_argv_for(editor, &relative(path), 12);
        for (editor, expected) in [
            (Some("nvim"), vec!["nvim", "+12", "./src/lib.rs"]),
            (Some("micro"), vec!["micro", "+12", "./src/lib.rs"]),
            (Some("hx"), vec!["hx", "./src/lib.rs:12"]),
            (
                Some("/usr/bin/code -w"),
                vec!["/usr/bin/code", "-w", "--goto", "./src/lib.rs:12"],
            ),
            (Some("ed"), vec!["ed", "./src/lib.rs"]),
            (None, vec!["vi", "+12", "./src/lib.rs"]),
        ] {
            assert_eq!(argv(editor, "src/lib.rs"), expected);
        }
        assert_eq!(argv(Some("vim"), "+q!"), ["vim", "+12", "./+q!"]);
        assert_eq!(argv(Some("ed"), "-x"), ["ed", "./-x"]);
    }

    #[test]
    fn highlight_snippet_caps_lines() {
        let content = "fn a() {}\nfn b() {}\nfn c() {}\n";
        let lines = highlight_snippet(&relative("foo.rs"), content, 2);
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn file_pane_rows_and_search_matches_keep_readable_contrast() {
        const SOURCE: &str = "// needle on cursor\nfn needle() {\n    // needle in comment\n    let value = \"needle\";\n}\n";
        let mut pane = pane_of("src/main.rs", text(SOURCE));
        let plain = render(&mut pane, 60, 8, Enabled);
        moonlight::assert_buffer_contrast(&plain, "file pane without search");

        let none = KeyModifiers::NONE;
        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        for typed in "needle".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        press(&mut pane, KeyCode::Enter, none, Enabled);

        let searched = render(&mut pane, 60, 8, Enabled);
        moonlight::assert_buffer_contrast(&searched, "file pane with search matches");

        let cursor_gutter = &searched[(2, 1)];
        assert_eq!(cursor_gutter.symbol(), "1");
        assert_eq!(cursor_gutter.fg, moonlight::MUTE);
        assert_eq!(cursor_gutter.bg, moonlight::CURSOR);

        let cursor_comment = &searched[(5, 1)];
        assert_eq!(cursor_comment.symbol(), "/");
        assert_eq!(cursor_comment.fg, moonlight::MUTE);
        assert_eq!(cursor_comment.bg, moonlight::CURSOR);

        let code_match_gutter = &searched[(2, 2)];
        assert_eq!(code_match_gutter.symbol(), "2");
        assert_eq!(code_match_gutter.fg, moonlight::TEXT);
        assert_eq!(code_match_gutter.bg, moonlight::SELECTED);

        let keyword_on_match = &searched[(5, 2)];
        assert_eq!(keyword_on_match.symbol(), "f");
        assert_eq!(keyword_on_match.fg, moonlight::MAUVE);
        assert_eq!(keyword_on_match.bg, moonlight::SELECTED);

        let inline_hit = &searched[(8, 2)];
        assert_eq!(inline_hit.symbol(), "n");
        assert_eq!(inline_hit.fg, moonlight::INK);
        assert_eq!(inline_hit.bg, moonlight::YELLOW);
        assert!(inline_hit.modifier.contains(Modifier::BOLD));

        let comment_match_gutter = &searched[(2, 3)];
        assert_eq!(comment_match_gutter.symbol(), "3");
        assert_eq!(comment_match_gutter.fg, moonlight::TEXT);
        assert_eq!(comment_match_gutter.bg, moonlight::SELECTED);

        let comment_prefix_on_match = &searched[(9, 3)];
        assert_eq!(comment_prefix_on_match.symbol(), "/");
        assert_eq!(comment_prefix_on_match.fg, moonlight::TEXT);
        assert_eq!(comment_prefix_on_match.bg, moonlight::SELECTED);

        let comment_inline_hit = &searched[(12, 3)];
        assert_eq!(comment_inline_hit.symbol(), "n");
        assert_eq!(comment_inline_hit.fg, moonlight::INK);
        assert_eq!(comment_inline_hit.bg, moonlight::YELLOW);
        assert!(comment_inline_hit.modifier.contains(Modifier::BOLD));

        let comment_suffix_on_match = &searched[(19, 3)];
        assert_eq!(comment_suffix_on_match.symbol(), "i");
        assert_eq!(comment_suffix_on_match.fg, moonlight::TEXT);
        assert_eq!(comment_suffix_on_match.bg, moonlight::SELECTED);

        let string_on_match = &searched[(21, 4)];
        assert_eq!(string_on_match.symbol(), "\"");
        assert_eq!(string_on_match.fg, moonlight::GREEN);
        assert_eq!(string_on_match.bg, moonlight::SELECTED);

        let unmatched_gutter = &searched[(2, 5)];
        assert_eq!(unmatched_gutter.symbol(), "5");
        assert_eq!(unmatched_gutter.fg, moonlight::MUTE);
        assert_eq!(unmatched_gutter.bg, Color::Reset);
    }

    #[test]
    fn file_pane_commands_and_context_work_in_disabled_mode() {
        use super::FileCommand;

        let mut pane = pane_of("src/main.rs", text(MAIN));
        let initial = pane.pane_context();
        assert!(initial.fits(FileCommand::Edit));
        assert!(initial.fits(FileCommand::Search));
        assert!(!initial.fits(FileCommand::NextMatch));
        assert!(!initial.fits(FileCommand::PrevMatch));

        assert_eq!(
            pane.run_command(FileCommand::Edit),
            edit_at("src/main.rs", 1)
        );
        assert_eq!(pane.run_command(FileCommand::Search), FileAction::Redraw);
        assert!(pane.is_capturing_keys());
        for ch in "let".chars() {
            assert_eq!(
                press(&mut pane, KeyCode::Char(ch), KeyModifiers::NONE, Disabled),
                FileAction::Redraw
            );
        }
        assert_eq!(
            press(&mut pane, KeyCode::Enter, KeyModifiers::NONE, Disabled),
            FileAction::Redraw
        );
        assert!(!pane.is_capturing_keys());
        let matched = pane.pane_context();
        assert!(matched.fits(FileCommand::NextMatch));
        assert!(matched.fits(FileCommand::PrevMatch));
        assert_eq!(pane.run_command(FileCommand::NextMatch), FileAction::Redraw);
        assert_eq!(pane.run_command(FileCommand::PrevMatch), FileAction::Redraw);
    }

    #[test]
    fn syntax_tokens_are_cached_lazily_only_for_drawn_lines() {
        const fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<FilePane>();

        let content = (0..20)
            .map(|index| format!("fn line_{index}() -> usize {{ {index} }}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut pane = pane_of("src/lib.rs", text(&content));

        let cached_indices = |pane: &FilePane| -> Vec<usize> {
            let FilePaneState::Text(text) = &pane.state else {
                panic!("expected text state");
            };
            text.lines.cached_indices()
        };

        assert_eq!(cached_indices(&pane), Vec::<usize>::new());

        drawn(&mut pane, 60, 0, Enabled);
        assert_eq!(cached_indices(&pane), Vec::<usize>::new());

        drawn(&mut pane, 60, 5, Enabled);
        assert_eq!(cached_indices(&pane), vec![0, 1, 2]);

        let cloned = pane.clone();
        assert_eq!(cached_indices(&cloned), vec![0, 1, 2]);

        press(&mut pane, KeyCode::Char('G'), KeyModifiers::NONE, Enabled);
        drawn(&mut pane, 60, 5, Enabled);
        assert_eq!(cached_indices(&pane), vec![0, 1, 2, 17, 18, 19]);

        let FilePaneState::Text(text) = &pane.state else {
            panic!("expected text state");
        };
        for index in [0, 1, 2, 17, 18, 19] {
            let (line_text, cached) = text.lines.line_at(index);
            assert_eq!(
                cached,
                Some(highlight_line(line_text, Language::Rust).as_slice())
            );
        }
    }

    #[test]
    fn narrow_split_header_left_truncates_path_and_pins_metadata() {
        let long_path = "workspace/services/billing/crates/lune/src/file_view.rs";
        let mut pane = pane_of(long_path, text(MAIN));

        let rows_32 = drawn(&mut pane, 32, 6, Enabled);
        assert!(rows_32[0].starts_with(" …"), "{rows_32:?}");
        assert!(rows_32[0].contains("file_view.rs"), "{rows_32:?}");
        assert!(rows_32[0].ends_with("[Rust]  1/4 "), "{rows_32:?}");

        let rows_24 = drawn(&mut pane, 24, 6, Enabled);
        assert!(rows_24[0].starts_with(" …"), "{rows_24:?}");
        assert!(rows_24[0].ends_with("[Rust]  1/4 "), "{rows_24:?}");

        let unicode_path = "crates/日本語/深いディレクトリ/ファイル.rs";
        let mut unicode_pane = pane_of(unicode_path, text(MAIN));
        let rows_unicode = drawn(&mut unicode_pane, 24, 6, Enabled);
        assert!(rows_unicode[0].starts_with(" …"), "{rows_unicode:?}");
        assert!(
            rows_unicode[0].ends_with("[Rust]  1/4 "),
            "{rows_unicode:?}"
        );

        let binary = ReadFileContent {
            total_bytes: 262_144,
            body: FileBody::Binary,
        };
        let mut bin_pane = pane_of(long_path, binary);
        let bin_rows = drawn(&mut bin_pane, 24, 6, Enabled);
        assert!(bin_rows[0].starts_with(" …"), "{bin_rows:?}");
        assert!(bin_rows[0].ends_with("[Binary] "), "{bin_rows:?}");
    }

    #[test]
    fn search_highlights_every_match_on_a_line_while_preserving_syntax_colors() {
        const SOURCE: &str = "let foo = \"FOO and foo\";\n";
        let mut pane = pane_of("src/main.rs", text(SOURCE));
        let none = KeyModifiers::NONE;
        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        for typed in "foo".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        press(&mut pane, KeyCode::Enter, none, Enabled);

        let buffer = render(&mut pane, 40, 5, Enabled);
        moonlight::assert_buffer_contrast(&buffer, "multi-match line search");

        let kw = &buffer[(5, 1)];
        assert_eq!(kw.symbol(), "l");
        assert_eq!(kw.fg, moonlight::MAUVE);
        assert_eq!(kw.bg, moonlight::CURSOR);

        for x in [9u16, 16, 24] {
            for offset in 0..3 {
                let cell = &buffer[(x + offset, 1)];
                assert_eq!(cell.fg, moonlight::INK, "col {}", x + offset);
                assert_eq!(cell.bg, moonlight::YELLOW, "col {}", x + offset);
                assert!(cell.modifier.contains(Modifier::BOLD), "col {}", x + offset);
            }
        }

        let between = &buffer[(20, 1)];
        assert_eq!(between.symbol(), "a");
        assert_eq!(between.fg, moonlight::GREEN);
        assert_eq!(between.bg, moonlight::CURSOR);
    }

    #[test]
    fn escape_cancels_typing_search_in_one_press_and_enter_commits_for_navigation() {
        const SOURCE: &str = "alpha\nbeta\nalpha\n";
        let mut pane = pane_of("notes.txt", text(SOURCE));
        let none = KeyModifiers::NONE;

        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        assert!(pane.is_capturing_keys());
        for typed in "alpha".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        assert_eq!(
            press(&mut pane, KeyCode::Esc, none, Enabled),
            FileAction::Redraw
        );
        assert!(!pane.is_capturing_keys());
        let after_cancel = drawn(&mut pane, 90, 6, Enabled);
        assert!(after_cancel[5].contains("j/k scroll"), "{after_cancel:?}");
        assert!(!after_cancel[5].contains("/alpha"), "{after_cancel:?}");

        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        for typed in "alpha".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        press(&mut pane, KeyCode::Enter, none, Enabled);
        assert!(!pane.is_capturing_keys());
        assert_eq!(
            press(&mut pane, KeyCode::Char('n'), none, Enabled),
            FileAction::Redraw
        );
        let browsing = drawn(&mut pane, 80, 6, Enabled);
        assert!(browsing[5].contains("/alpha  (2/2)"), "{browsing:?}");
        assert_eq!(
            press(&mut pane, KeyCode::Esc, none, Enabled),
            FileAction::Redraw
        );
        let after_clear = drawn(&mut pane, 90, 6, Enabled);
        assert!(after_clear[5].contains("j/k scroll"), "{after_clear:?}");
    }

    #[test]
    fn search_footer_shows_mode_adapted_hints_while_typing_and_browsing() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        let none = KeyModifiers::NONE;
        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        for typed in "let".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        for mode in [Enabled, Alt, Disabled] {
            let footer = drawn(&mut pane, 80, 8, mode)[7].clone();
            assert!(
                footer.contains("Enter find · Esc cancel"),
                "{mode:?}: {footer}"
            );
        }

        press(&mut pane, KeyCode::Enter, none, Enabled);
        let enabled = drawn(&mut pane, 80, 8, Enabled)[7].clone();
        assert!(enabled.contains("n/N match · Esc clear"), "{enabled}");
        let alt = drawn(&mut pane, 80, 8, Alt)[7].clone();
        assert!(alt.contains("Alt n/N match · Esc clear"), "{alt}");
        let disabled = drawn(&mut pane, 80, 8, Disabled)[7].clone();
        assert!(disabled.contains("Esc clear"), "{disabled}");
        assert!(!disabled.contains("n/N match"), "{disabled}");
    }

    #[test]
    fn byte_sizes_format_across_units() {
        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(1023), "1023 B");
        assert_eq!(format_byte_size(1024), "1 KiB");
        assert_eq!(format_byte_size(1536), "1.5 KiB");
        assert_eq!(format_byte_size(4096), "4 KiB");
        assert_eq!(format_byte_size(262_144), "256 KiB");
        assert_eq!(format_byte_size(999_999), "976.6 KiB");
        assert_eq!(format_byte_size(1_048_575), "1 MiB");
        assert_eq!(format_byte_size(1_048_576), "1 MiB");
        assert_eq!(format_byte_size(1_572_864), "1.5 MiB");
        assert_eq!(format_byte_size(1_073_741_823), "1 GiB");
        assert_eq!(format_byte_size(1_073_741_824), "1 GiB");
        assert_eq!(format_byte_size(u64::MAX), "17179869184 GiB");
    }

    #[test]
    fn empty_file_renders_muted_placeholder_with_edit_hint_and_contrast() {
        let mut pane = pane_of("empty.rs", text(""));
        let buffer = render(&mut pane, 60, 6, Enabled);
        moonlight::assert_buffer_contrast(&buffer, "empty file state");
        let rows = drawn(&mut pane, 60, 6, Enabled);
        assert!(rows[0].ends_with("[Rust]  0 lines "), "{rows:?}");
        assert!(rows[1].contains("Empty file"), "{rows:?}");
        assert!(rows[1].contains("e opens it in $EDITOR"), "{rows:?}");
        assert_eq!(buffer[(1, 1)].fg, moonlight::MUTE);

        let disabled_rows = drawn(&mut pane, 60, 6, Disabled);
        assert!(
            disabled_rows[1].contains("Space l e opens it in $EDITOR"),
            "{disabled_rows:?}"
        );
    }

    #[test]
    fn truncated_empty_text_does_not_claim_empty_file() {
        let truncated_empty = ReadFileContent {
            total_bytes: 12_288,
            body: FileBody::Text {
                content: String::new(),
                truncated: true,
            },
        };
        let mut pane = pane_of("huge.txt", truncated_empty);
        let rows = drawn(&mut pane, 80, 6, Enabled);
        assert!(
            rows[1].contains("Only the start of this file is shown (12 KiB)"),
            "{rows:?}"
        );
        assert!(!rows[2].contains("Empty file"), "{rows:?}");
    }

    #[test]
    fn failed_file_renders_header_wrapped_error_edit_hint_and_contrast() {
        let mut pane = FilePane::new(relative("crates/lune/src/secret.rs"));
        pane.start_read();
        pane.loaded(Err(
            "permission denied while opening file from remote daemon host".to_owned(),
        ));

        let buffer = render(&mut pane, 36, 6, Enabled);
        moonlight::assert_buffer_contrast(&buffer, "failed file state");
        let rows = drawn(&mut pane, 36, 6, Enabled);
        assert!(rows[0].contains("secret.rs"), "{rows:?}");
        assert!(rows[0].ends_with("[Error] "), "{rows:?}");
        let body = rows[1..5].join(" ");
        assert!(body.contains("permission denied"), "{rows:?}");
        assert!(body.contains("remote daemon host"), "{rows:?}");
        assert!(
            rows[1].contains("permission") && rows[2].contains("from")
                || rows[2].contains("opening"),
            "{rows:?}"
        );
        assert!(rows[5].contains("e opens it in $EDITOR"), "{rows:?}");

        let disabled_rows = drawn(&mut pane, 60, 6, Disabled);
        assert!(
            disabled_rows[5].contains("Space l e opens it in $EDITOR"),
            "{disabled_rows:?}"
        );
    }

    #[test]
    fn failed_file_sanitizes_control_chars_bounds_length_and_handles_blank_reason() {
        let mut pane = FilePane::new(relative("src/secret.rs"));
        pane.start_read();
        pane.loaded(Err("\x1b[31mrpc\x07\nfailed\x7f".to_owned()));

        let buffer = render(&mut pane, 40, 5, Enabled);
        moonlight::assert_buffer_contrast(&buffer, "sanitized failed file state");
        for pos in buffer.area.positions() {
            assert!(
                !buffer[pos].symbol().chars().any(char::is_control),
                "control char leaked at {pos:?}: {:?}",
                buffer[pos].symbol()
            );
        }
        let rows = drawn(&mut pane, 40, 5, Enabled);
        assert!(rows[1].contains("[31mrpc failed"), "{rows:?}");

        pane.loaded(Err(" \n\t\x1b ".to_owned()));
        let fallback = drawn(&mut pane, 40, 5, Enabled);
        assert!(fallback[1].contains("Could not read file"), "{fallback:?}");

        pane.loaded(Err("x".repeat(super::ERROR_MESSAGE_BYTES_MAX * 4)));
        let FilePaneState::Failed(message) = &pane.state else {
            panic!("expected failed state");
        };
        assert_eq!(message.as_str().len(), super::ERROR_MESSAGE_BYTES_MAX);
    }

    #[test]
    fn pinned_header_preserves_grapheme_clusters_when_truncating() {
        let nfd_path = "very/long/directory/cafe\u{0301}.rs";
        let mut nfd_pane = pane_of(nfd_path, text(MAIN));
        let nfd_rows = drawn(&mut nfd_pane, 19, 4, Enabled);
        assert!(nfd_rows[0].ends_with("[Rust]  1/4 "), "{nfd_rows:?}");
        assert!(
            !nfd_rows[0].contains("…\u{0301}"),
            "combining accent must not attach to ellipsis: {nfd_rows:?}"
        );
        assert!(nfd_rows[0].starts_with(" ….rs"), "{nfd_rows:?}");

        let zwj_path = "very/long/directory/a👩\u{200d}💻.rs";
        let mut zwj_pane = pane_of(zwj_path, text(MAIN));
        let zwj_rows = drawn(&mut zwj_pane, 20, 4, Enabled);
        assert!(zwj_rows[0].ends_with("[Rust]  1/4 "), "{zwj_rows:?}");
        assert!(
            !zwj_rows[0].contains("…\u{200d}"),
            "ZWJ sequence must not be split at ellipsis: {zwj_rows:?}"
        );

        let vs16_path = "very/long/directory/❤\u{fe0f}.rs";
        let mut vs16_pane = pane_of(vs16_path, text(MAIN));
        let vs16_rows = drawn(&mut vs16_pane, 20, 4, Enabled);
        assert!(vs16_rows[0].ends_with("[Rust]  1/4 "), "{vs16_rows:?}");
        assert!(
            !vs16_rows[0].contains("…\u{fe0f}"),
            "variation selector must not attach to ellipsis: {vs16_rows:?}"
        );
    }

    #[test]
    fn search_footer_hides_match_navigation_on_zero_matches_and_exits_on_empty_enter() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        let none = KeyModifiers::NONE;

        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        press(&mut pane, KeyCode::Enter, none, Enabled);
        assert!(!pane.is_capturing_keys());
        let after_empty_enter = drawn(&mut pane, 90, 6, Enabled);
        assert!(
            after_empty_enter[5].contains("j/k scroll"),
            "{after_empty_enter:?}"
        );

        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        for typed in "nomatch".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        press(&mut pane, KeyCode::Enter, none, Enabled);
        let empty_browse = drawn(&mut pane, 80, 6, Enabled)[5].clone();
        assert!(
            empty_browse.contains("/nomatch  (0 matches)"),
            "{empty_browse}"
        );
        assert!(empty_browse.contains("Esc clear"), "{empty_browse}");
        assert!(!empty_browse.contains("n/N match"), "{empty_browse}");
    }

    #[test]
    fn search_highlights_visible_matches_on_a_long_tokenized_line() {
        let repeated = "let a = 1; ".repeat(2000);
        let mut pane = pane_of("src/big.rs", text(&repeated));
        let none = KeyModifiers::NONE;
        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        press(&mut pane, KeyCode::Char('a'), none, Enabled);
        press(&mut pane, KeyCode::Enter, none, Enabled);

        let buffer = render(&mut pane, 80, 5, Enabled);
        moonlight::assert_buffer_contrast(&buffer, "many tokens and matches");
        assert_eq!(buffer[(9, 1)].symbol(), "a");
        assert_eq!(buffer[(9, 1)].fg, moonlight::INK);
        assert_eq!(buffer[(9, 1)].bg, moonlight::YELLOW);
        assert_eq!(buffer[(20, 1)].symbol(), "a");
        assert_eq!(buffer[(20, 1)].fg, moonlight::INK);
        assert_eq!(buffer[(20, 1)].bg, moonlight::YELLOW);
    }

    #[test]
    fn matching_part_of_a_grapheme_keeps_the_entire_cell_and_following_text() {
        let mut pane = pane_of("notes.txt", text("e e\u{301}!"));
        press(&mut pane, KeyCode::Char('/'), KeyModifiers::NONE, Enabled);
        assert!(pane.paste("e"));
        let buffer = render(&mut pane, 16, 4, Enabled);
        assert_eq!(buffer[(7, 1)].symbol(), "e\u{301}");
        assert_eq!(buffer[(7, 1)].bg, moonlight::YELLOW);
        assert_eq!(buffer[(8, 1)].symbol(), "!");
        assert_eq!(buffer[(8, 1)].bg, moonlight::CURSOR);
    }

    #[test]
    fn visible_matches_include_the_start_of_a_hit_across_the_right_edge() {
        let line = "abc".repeat(100_000);
        let spans = super::highlighted_spans(&line, &[], None, "bc", 5);
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[3].content, "b");
        assert_eq!(spans[3].style.bg, Some(moonlight::YELLOW));
        assert_eq!(super::visible_prefix("a界b", 2), "a");
        assert_eq!(super::visible_prefix("a界b", 3), "a界");
    }

    fn draw_cursor(
        pane: &mut FilePane,
        area: Rect,
        focused: bool,
        mode: SingleKeyShortcuts,
    ) -> (Vec<String>, Option<CursorPlacement>) {
        let mut buffer = Buffer::empty(area);
        let cursor = pane.draw(&mut buffer, area, focused, mode);
        let rows = (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect();
        (rows, cursor)
    }

    #[test]
    fn narrow_search_footer_scrolls_query_and_tracks_hardware_cursor() {
        let mut pane = pane_of("notes.txt", text("a long query ending in 界"));
        press(&mut pane, KeyCode::Char('/'), KeyModifiers::NONE, Enabled);
        assert!(pane.paste("a long query ending in 界"));

        let area = Rect::new(0, 0, 20, 4);
        let (rows, cursor) = draw_cursor(&mut pane, area, true, Enabled);
        let footer = &rows[3];
        assert!(footer.starts_with(" /"), "{footer}");
        assert!(footer.contains('界'), "{footer}");
        assert!(footer.contains("  (1/1)"), "{footer}");
        assert!(!footer.contains('_'), "{footer}");
        assert_eq!(
            cursor,
            Some(CursorPlacement {
                position: Position::new(12, 3),
                role: CursorRole::TextInput,
            })
        );

        let very_narrow = Rect::new(0, 0, 10, 4);
        let (narrow_rows, narrow_cursor) = draw_cursor(&mut pane, very_narrow, true, Enabled);
        assert!(narrow_rows[3].starts_with(" /"), "{narrow_rows:?}");
        assert!(narrow_rows[3].contains('界'), "{narrow_rows:?}");
        assert!(!narrow_rows[3].contains("(1/1)"), "{narrow_rows:?}");
        assert_eq!(
            narrow_cursor,
            Some(CursorPlacement {
                position: Position::new(9, 3),
                role: CursorRole::TextInput,
            })
        );

        press(&mut pane, KeyCode::Enter, KeyModifiers::NONE, Enabled);
        let (browsed_rows, browsed_cursor) = draw_cursor(&mut pane, area, true, Enabled);
        let browsed_footer = &browsed_rows[3];
        assert!(browsed_footer.contains('界'), "{browsed_footer}");
        assert!(browsed_footer.contains("  (1/1)"), "{browsed_footer}");
        assert_eq!(
            browsed_cursor.map(|placement| (placement.position.y, placement.role)),
            Some((1, CursorRole::NavigationRow))
        );
    }

    #[test]
    fn browsed_search_footer_spends_no_cell_on_a_cursor_and_marks_a_cut_query() {
        let mut pane = pane_of("notes.txt", text("hello"));
        press(&mut pane, KeyCode::Char('/'), KeyModifiers::NONE, Enabled);
        assert!(pane.paste("hello"));
        assert!(drawn(&mut pane, 14, 4, Enabled)[3].starts_with(" /ello  (1/1)"));

        press(&mut pane, KeyCode::Enter, KeyModifiers::NONE, Enabled);
        assert_eq!(drawn(&mut pane, 14, 4, Enabled)[3], " /hello  (1/1)");
        assert_eq!(drawn(&mut pane, 13, 4, Enabled)[3], " /…llo  (1/1)");
        assert_eq!(drawn(&mut pane, 7, 4, Enabled)[3], " /hello");
        assert_eq!(drawn(&mut pane, 6, 4, Enabled)[3], " /…llo");
    }

    #[test]
    fn file_search_cursor_tracks_empty_ascii_wide_and_post_search_navigation() {
        let mut pane = pane_of("src/main.rs", text("fn main() {\n    let 日本 = 42;\n}\n"));
        let area = Rect::new(5, 3, 40, 6);
        let footer_y = area.bottom() - 1;
        let none = KeyModifiers::NONE;

        let (_, initial) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            initial.map(|placement| (placement.position.y, placement.role)),
            Some((area.y + 1, CursorRole::NavigationRow))
        );

        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        let (_, empty_cursor) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            empty_cursor,
            Some(CursorPlacement {
                position: Position::new(area.x + 2, footer_y),
                role: CursorRole::TextInput,
            })
        );

        for typed in "let ".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        let (_, ascii_cursor) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            ascii_cursor,
            Some(CursorPlacement {
                position: Position::new(area.x + 6, footer_y),
                role: CursorRole::TextInput,
            })
        );

        for typed in "日本".chars() {
            press(&mut pane, KeyCode::Char(typed), none, Enabled);
        }
        let (_, wide_cursor) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            wide_cursor,
            Some(CursorPlacement {
                position: Position::new(area.x + 10, footer_y),
                role: CursorRole::TextInput,
            })
        );

        press(&mut pane, KeyCode::Backspace, none, Enabled);
        let (_, after_backspace) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            after_backspace,
            Some(CursorPlacement {
                position: Position::new(area.x + 8, footer_y),
                role: CursorRole::TextInput,
            })
        );

        let (_, unfocused) = draw_cursor(&mut pane, area, false, Enabled);
        assert_eq!(unfocused, None);

        press(&mut pane, KeyCode::Enter, none, Enabled);
        let (_, after_enter) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            after_enter.map(|placement| (placement.position.y, placement.role)),
            Some((area.y + 2, CursorRole::NavigationRow))
        );

        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        press(&mut pane, KeyCode::Esc, none, Enabled);
        let (_, after_esc) = draw_cursor(&mut pane, area, true, Enabled);
        assert_eq!(
            after_esc.map(|placement| (placement.position.y, placement.role)),
            Some((area.y + 2, CursorRole::NavigationRow))
        );
    }

    #[test]
    fn file_search_cursor_handles_short_and_tiny_panes_and_non_text_states() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        let none = KeyModifiers::NONE;
        press(&mut pane, KeyCode::Char('/'), none, Enabled);
        assert!(pane.paste("let"));

        let short_area = Rect::new(2, 4, 30, 2);
        let (_, short_cursor) = draw_cursor(&mut pane, short_area, true, Enabled);
        assert_eq!(
            short_cursor.map(|placement| (placement.position.y, placement.role)),
            Some((short_area.y + 1, CursorRole::NavigationRow))
        );

        for width in [1, 2] {
            let tiny = Rect::new(3, 1, width, 4);
            let (_, tiny_cursor) = draw_cursor(&mut pane, tiny, true, Enabled);
            let placement = tiny_cursor.expect("non-empty focused pane emits cursor");
            assert_eq!(placement.role, CursorRole::TextInput);
            assert_eq!(placement.position.y, tiny.bottom() - 1);
            assert!(placement.position.x >= tiny.left() && placement.position.x < tiny.right());
        }

        let area = Rect::new(0, 0, 40, 5);
        let mut unread = FilePane::new(relative("src/main.rs"));
        assert_eq!(
            draw_cursor(&mut unread, area, true, Enabled)
                .1
                .map(|placement| placement.role),
            Some(CursorRole::NavigationRow)
        );
        assert_eq!(draw_cursor(&mut unread, area, false, Enabled).1, None);

        let _ = unread.start_read();
        assert_eq!(
            draw_cursor(&mut unread, area, true, Enabled)
                .1
                .map(|placement| placement.role),
            Some(CursorRole::NavigationRow)
        );

        unread.loaded(Err("boom".to_owned()));
        assert_eq!(
            draw_cursor(&mut unread, area, true, Enabled)
                .1
                .map(|placement| placement.role),
            Some(CursorRole::NavigationRow)
        );

        unread.loaded(Ok(ReadFileContent {
            total_bytes: 16,
            body: FileBody::Binary,
        }));
        assert_eq!(
            draw_cursor(&mut unread, area, true, Enabled)
                .1
                .map(|placement| placement.role),
            Some(CursorRole::NavigationRow)
        );
    }
}

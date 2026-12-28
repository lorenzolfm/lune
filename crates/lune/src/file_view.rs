use std::env;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::highlight::{Language, SyntaxRole, TokenSpan, highlight_line};
use lune_protocol::diff::RelativePath;
use luned::files::{FileBody, ReadFileContent};
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::cursor::{self, CursorPlacement};
use crate::fuzzy::SingleLine;
use crate::menu::{self, PaneKey};
use crate::moonlight;

const SEARCH_QUERY_BYTES_MAX: usize = 128;
const MOUSE_SCROLL_LINES: usize = 3;
const TAB_SPACES: &str = "    ";
const HEADER_ROWS: u16 = 1;
const BANNER_ROWS: u16 = 1;
const FOOTER_ROWS: u16 = 1;
const FOOTER_HINTS: &str =
    " j/k scroll · Ctrl-d/Ctrl-u half page · / search · n/N match · g/G top/bottom · e edit ";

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

#[derive(Clone, Debug, Default)]
struct FileSearch {
    query: Query,
    typing: bool,
    matches: Vec<usize>,
    active: usize,
}

impl FileSearch {
    fn is_active(&self) -> bool {
        self.typing || !self.query.is_empty()
    }

    fn needle(&self) -> String {
        self.query.as_str().to_ascii_lowercase()
    }

    fn recompute(&mut self, lines: &CodeLines) {
        let needle = self.needle();
        self.active = 0;
        self.matches.clear();
        if needle.is_empty() {
            return;
        }
        self.matches.extend(
            lines
                .texts()
                .enumerate()
                .filter(|(_, text)| text.to_ascii_lowercase().contains(&needle))
                .map(|(index, _)| index),
        );
    }

    fn current_line(&self) -> Option<usize> {
        self.matches.get(self.active).copied()
    }

    fn step(&mut self, forward: bool) {
        let len = self.matches.len();
        if len == 0 {
            return;
        }
        let by = if forward { 1 } else { len - 1 };
        self.active = (self.active + by) % len;
    }

    fn footer(&self) -> String {
        let count = if self.matches.is_empty() {
            "0 matches".to_owned()
        } else {
            format!("{}/{}", self.active + 1, self.matches.len())
        };
        let caret = if self.typing { "_" } else { "" };
        format!(" /{}{caret}  ({count})", self.query)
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
        self.search.typing = true;
        true
    }

    fn clear_search(&mut self) -> bool {
        let was_active = self.search.is_active();
        self.search = FileSearch::default();
        was_active
    }

    fn edit_query(&mut self, edit: impl FnOnce(&mut Query) -> bool) -> bool {
        if !edit(&mut self.search.query) {
            return false;
        }
        self.search.recompute(&self.lines);
        self.jump_to_match();
        true
    }

    fn search_key(&mut self, key: &KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        match key.code {
            KeyCode::Esc => {
                self.search.typing = false;
                true
            }
            KeyCode::Enter => {
                self.search.typing = false;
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
    ) -> u16 {
        let bottom = area.bottom();
        let place = if self.lines.is_empty() {
            "0 lines".to_owned()
        } else {
            format!("{}/{}", self.cursor + 1, self.lines.len())
        };
        let language = language_label(self.lines.language());
        draw_header(buffer, area, &format!(" {path}  [{language}]  {place}"));

        let footer = (area.height > HEADER_ROWS + FOOTER_ROWS).then(|| bottom - FOOTER_ROWS);
        let body_bottom = footer.unwrap_or(bottom);
        if let Some(total_bytes) = self.cut_from {
            let banner = format!(
                "Only the start of this file is shown ({total_bytes} bytes){}",
                edit_hint(shortcuts)
            );
            draw_banner(buffer, area, body_bottom, &banner);
        }
        let body = area.y.saturating_add(self.rows_above()).min(body_bottom);
        self.viewport_height = usize::from(body_bottom - body).max(1);
        self.clamp_cursor();

        let digits = self.lines.len().max(1).to_string().len().max(3);
        let needle = self.search.needle();
        let visible = usize::from(body_bottom - body);
        let shown = self.lines.iter_highlighted(self.scroll, visible);
        for (y, (index, line, tokens)) in (body..body_bottom).zip(shown) {
            let backdrop = if index == self.cursor {
                Some(moonlight::CURSOR)
            } else if self.search.matches.binary_search(&index).is_ok() {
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
            spans.extend(highlighted_spans(line, tokens, backdrop, &needle));
            draw_spans(buffer, area, y, &spans);
        }

        if let Some(footer) = footer {
            let style = Style::new().bg(moonlight::HEADER).fg(moonlight::MUTE);
            let told = if self.search.is_active() {
                self.search.footer().into()
            } else {
                menu::pane_hints(FOOTER_HINTS, shortcuts)
            };
            draw_bar(buffer, area, footer, &told, style);
            if self.search.typing {
                return footer;
            }
        }
        let row = u16::try_from(self.cursor - self.scroll).unwrap_or(u16::MAX);
        body.saturating_add(row).min(body_bottom.saturating_sub(1))
    }
}

#[derive(Clone, Debug)]
enum FilePaneState {
    Unread,
    Reading,
    Text(Box<FileText>),
    Binary { total_bytes: u64 },
    Failed(String),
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
        matches!(&self.state, FilePaneState::Text(text) if text.search.typing)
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
            Err(why) => FilePaneState::Failed(why),
        };
    }

    pub fn pane_context(&self) -> FilePaneContext {
        match &self.state {
            FilePaneState::Text(text) => FilePaneContext::Text {
                has_matches: !text.search.matches.is_empty(),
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
            && text.search.typing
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
            FilePaneState::Text(text) if text.search.typing => {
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
        let cursor_row = match &mut self.state {
            FilePaneState::Unread | FilePaneState::Reading => {
                let told = format!("Loading {path}…");
                buffer.set_stringn(area.x, area.y, told, width, mute);
                area.y
            }
            FilePaneState::Failed(why) => {
                let header = Style::new().fg(moonlight::RED).add_modifier(Modifier::BOLD);
                let told = format!("Could not read {path}");
                buffer.set_stringn(area.x, area.y, told, width, header);
                if area.height > 1 {
                    buffer.set_stringn(area.x, area.y + 1, why, width, mute);
                }
                area.y
            }
            FilePaneState::Binary { total_bytes } => {
                draw_header(buffer, area, &format!(" {path}  [Binary]"));
                let banner = format!(
                    "Binary file ({total_bytes} bytes), no preview{}",
                    edit_hint(shortcuts)
                );
                draw_banner(buffer, area, area.bottom(), &banner);
                area.y
            }
            FilePaneState::Text(text) => text.draw(path, buffer, area, shortcuts),
        };
        focused.then(|| cursor::navigation_on_row(buffer, area, cursor_row))?
    }
}

#[must_use]
pub fn tab_label(path: &RelativePath) -> &str {
    let path = path.as_str();
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn edit_hint(shortcuts: SingleKeyShortcuts) -> String {
    let key = menu::pane_keys("e", shortcuts)
        .unwrap_or_else(|| menu::space_keys(crate::actions::Action::FileEdit));
    format!(" · {key} opens it in $EDITOR")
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

fn draw_header(buffer: &mut Buffer, area: Rect, told: &str) {
    let style = Style::new().bg(moonlight::HEADER).fg(moonlight::TEXT);
    draw_bar(buffer, area, area.y, told, style);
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

fn highlighted_spans(
    line: &str,
    tokens: &[TokenSpan],
    bg: Option<Color>,
    needle: &str,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let query_hit = (!needle.is_empty())
        .then(|| line.to_ascii_lowercase().find(needle))
        .flatten()
        .map(|start| (start, start + needle.len()));

    for token in tokens {
        let start = token.start.min(line.len());
        let end = token.end.min(line.len());
        if start > pos {
            push_styled_slice(
                &mut spans,
                line,
                pos,
                start,
                SyntaxRole::Plain,
                bg,
                query_hit,
            );
        }
        if end > start {
            push_styled_slice(&mut spans, line, start, end, token.role, bg, query_hit);
            pos = end;
        }
    }
    if pos < line.len() {
        push_styled_slice(
            &mut spans,
            line,
            pos,
            line.len(),
            SyntaxRole::Plain,
            bg,
            query_hit,
        );
    }
    spans
}

fn push_styled_slice(
    out: &mut Vec<Span<'static>>,
    line: &str,
    start: usize,
    end: usize,
    role: SyntaxRole,
    bg: Option<Color>,
    query_hit: Option<(usize, usize)>,
) {
    let base = if let Some(bg) = bg {
        moonlight::on(role_color(role), bg)
    } else {
        Style::new().fg(role_color(role))
    };
    let Some((hit_start, hit_end)) = query_hit else {
        if let Some(slice) = line.get(start..end) {
            out.push(Span::styled(slice.to_owned(), base));
        }
        return;
    };
    let overlap_start = start.max(hit_start);
    let overlap_end = end.min(hit_end);
    if overlap_start >= overlap_end {
        if let Some(slice) = line.get(start..end) {
            out.push(Span::styled(slice.to_owned(), base));
        }
        return;
    }
    if start < overlap_start
        && let Some(slice) = line.get(start..overlap_start)
    {
        out.push(Span::styled(slice.to_owned(), base));
    }
    if let Some(slice) = line.get(overlap_start..overlap_end) {
        let match_style = Style::new()
            .fg(moonlight::INK)
            .bg(moonlight::YELLOW)
            .add_modifier(Modifier::BOLD);
        out.push(Span::styled(slice.to_owned(), match_style));
    }
    if overlap_end < end
        && let Some(slice) = line.get(overlap_end..end)
    {
        out.push(Span::styled(slice.to_owned(), base));
    }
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
            Line::from(highlighted_spans(&text, &tokens, None, ""))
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
        FileAction, FilePane, FilePaneState, editor_argv_for, highlight_snippet, tab_label,
    };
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
        assert!(rows[0].contains("Could not read src/main.rs"), "{rows:?}");
        assert!(rows[1].contains("no such file"), "{rows:?}");
        assert_eq!(pane.start_read(), None, "a failed read is not retried");
        pane.mark_unread();
        assert_eq!(pane.start_read(), Some(relative("src/main.rs")));
    }

    #[test]
    fn a_text_file_is_drawn_searched_and_edited_at_the_found_line() {
        let mut pane = pane_of("src/main.rs", text(MAIN));
        assert_eq!(tab_label(pane.path()), "main.rs");
        let rows = drawn(&mut pane, 60, 8, Enabled);
        assert!(rows[0].contains("src/main.rs  [Rust]  1/4"), "{rows:?}");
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
        assert!(drawn(&mut pane, 60, 8, Enabled)[7].contains("/let x_  (1/1)"));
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
        let rows = drawn(&mut pane, 80, 6, Enabled);
        assert!(rows[1].contains("Binary file (4096 bytes)"), "{rows:?}");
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
        let rows = drawn(&mut pane, 80, 6, Enabled);
        assert!(rows[1].contains("999999 bytes"), "{rows:?}");
        assert!(rows[2].contains("line 1"), "{rows:?}");
    }

    #[test]
    fn a_pane_of_any_size_draws() {
        for read in [text(MAIN), text("")] {
            let mut pane = pane_of("src/main.rs", read);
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
}

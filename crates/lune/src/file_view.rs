use std::env;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::highlight::{Language, SyntaxRole, TokenSpan, highlight_line};
use luned::files::ReadFileContent;
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr as _;

use crate::cursor::CursorPlacement;
use crate::fuzzy::SingleLine;
use crate::moonlight;

pub const TAB: &str = "File";

const SEARCH_QUERY_BYTES_MAX: usize = 128;
const MOUSE_SCROLL_LINES: usize = 3;
const TAB_SPACES: &str = "    ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileAction {
    None,
    Redraw,
    Edit { path: String, line: usize },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FileSearch {
    query: SingleLine<SEARCH_QUERY_BYTES_MAX>,
    typing: bool,
    matches: Vec<usize>,
    active: Option<usize>,
}

impl FileSearch {
    fn is_active(&self) -> bool {
        self.typing || !self.query.is_empty()
    }

    fn recompute(&mut self, lines: &[String]) {
        self.matches.clear();
        let needle = self.query.as_str().to_ascii_lowercase();
        if needle.is_empty() {
            self.active = None;
            return;
        }
        for (idx, line) in lines.iter().enumerate() {
            if line.to_ascii_lowercase().contains(&needle) {
                self.matches.push(idx);
            }
        }
        self.active = (!self.matches.is_empty()).then_some(0);
    }

    fn current_line(&self) -> Option<usize> {
        let idx = self.active?;
        self.matches.get(idx).copied()
    }

    fn step(&mut self, forward: bool) -> Option<usize> {
        if self.matches.is_empty() {
            self.active = None;
            return None;
        }
        let len = self.matches.len();
        let next = match self.active {
            None => 0,
            Some(idx) if forward => (idx + 1) % len,
            Some(idx) => (idx + len - 1) % len,
        };
        self.active = Some(next);
        self.matches.get(next).copied()
    }
}

#[derive(Clone, Debug)]
struct LoadedFile {
    path: String,
    language: Language,
    lines: Vec<String>,
    highlighted: Vec<Vec<TokenSpan>>,
    binary: bool,
    truncated: bool,
    total_bytes: u64,
    scroll: usize,
    cursor: usize,
    viewport_height: usize,
    search: FileSearch,
}

impl LoadedFile {
    fn from_read(read: ReadFileContent) -> Self {
        let language = Language::from_path(&read.path);
        let lines: Vec<String> = if read.binary {
            Vec::new()
        } else {
            read.content.lines().map(sanitize_line).collect()
        };
        let highlighted: Vec<Vec<TokenSpan>> = lines
            .iter()
            .map(|line| highlight_line(line, language))
            .collect();
        Self {
            path: read.path,
            language,
            lines,
            highlighted,
            binary: read.binary,
            truncated: read.truncated,
            total_bytes: read.total_bytes,
            scroll: 0,
            cursor: 0,
            viewport_height: 1,
            search: FileSearch::default(),
        }
    }

    fn clamp_cursor(&mut self) {
        if self.lines.is_empty() {
            self.cursor = 0;
            self.scroll = 0;
            return;
        }
        let max_line = self.lines.len() - 1;
        self.cursor = self.cursor.min(max_line);
        let height = self.viewport_height.max(1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll.saturating_add(height) {
            self.scroll = self.cursor + 1 - height;
        }
        let max_scroll = self.lines.len().saturating_sub(height);
        self.scroll = self.scroll.min(max_scroll);
    }

    fn move_cursor(&mut self, next: usize) -> bool {
        let before = (self.cursor, self.scroll);
        self.cursor = next;
        self.clamp_cursor();
        before != (self.cursor, self.scroll)
    }

    fn scroll_by(&mut self, delta: isize) -> bool {
        if self.lines.is_empty() {
            return false;
        }
        let before = (self.cursor, self.scroll);
        let max_line = self.lines.len() - 1;
        let next = if delta >= 0 {
            self.cursor.saturating_add(delta as usize).min(max_line)
        } else {
            self.cursor.saturating_sub(delta.unsigned_abs())
        };
        self.cursor = next;
        self.clamp_cursor();
        before != (self.cursor, self.scroll)
    }

    fn banner(&self) -> Option<String> {
        if self.binary {
            Some(format!(
                "Binary file ({} bytes) — preview unavailable. Press 'e' to open in $EDITOR.",
                self.total_bytes
            ))
        } else if self.truncated {
            Some(format!(
                "Truncated display (file is {} bytes). Press 'e' to open full file in $EDITOR.",
                self.total_bytes
            ))
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
enum FilePaneState {
    Empty,
    Loading { path: String },
    Loaded(Box<LoadedFile>),
    Failed { path: String, error: String },
}

#[derive(Clone, Debug)]
pub struct FilePane {
    state: FilePaneState,
}

impl Default for FilePane {
    fn default() -> Self {
        Self::empty()
    }
}

impl FilePane {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            state: FilePaneState::Empty,
        }
    }

    #[must_use]
    pub fn loading(path: String) -> Self {
        Self {
            state: FilePaneState::Loading { path },
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match &self.state {
            FilePaneState::Empty => None,
            FilePaneState::Loading { path } | FilePaneState::Failed { path, .. } => Some(path),
            FilePaneState::Loaded(file) => Some(&file.path),
        }
    }

    #[must_use]
    pub fn tab_label(&self) -> String {
        match self.path() {
            Some(path) => path.rsplit('/').next().unwrap_or(path).to_owned(),
            None => TAB.to_owned(),
        }
    }

    #[must_use]
    pub fn status_title(&self) -> String {
        match self.path() {
            Some(path) => path.to_owned(),
            None => TAB.to_owned(),
        }
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        matches!(&self.state, FilePaneState::Loaded(file) if file.search.typing)
    }

    pub fn apply_loaded(&mut self, result: Result<ReadFileContent, String>) -> bool {
        let path = self.path().unwrap_or_default().to_owned();
        match result {
            Ok(read) => {
                self.state = FilePaneState::Loaded(Box::new(LoadedFile::from_read(read)));
                true
            }
            Err(error) => {
                self.state = FilePaneState::Failed { path, error };
                true
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent, _shortcuts: SingleKeyShortcuts) -> FileAction {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return FileAction::None;
        }
        let FilePaneState::Loaded(file) = &mut self.state else {
            if key.code == KeyCode::Char('e')
                && key.modifiers.is_empty()
                && let Some(path) = self.path()
            {
                return FileAction::Edit {
                    path: path.to_owned(),
                    line: 1,
                };
            }
            return FileAction::None;
        };

        if file.search.typing {
            match key.code {
                KeyCode::Esc => {
                    file.search.typing = false;
                    return FileAction::Redraw;
                }
                KeyCode::Enter => {
                    file.search.typing = false;
                    if let Some(line) = file.search.current_line() {
                        file.move_cursor(line);
                    }
                    return FileAction::Redraw;
                }
                KeyCode::Backspace => {
                    if file.search.query.pop() {
                        file.search.recompute(&file.lines);
                        if let Some(line) = file.search.current_line() {
                            file.move_cursor(line);
                        }
                        return FileAction::Redraw;
                    }
                    return FileAction::None;
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if file.search.query.push(c) {
                        file.search.recompute(&file.lines);
                        if let Some(line) = file.search.current_line() {
                            file.move_cursor(line);
                        }
                        return FileAction::Redraw;
                    }
                    return FileAction::None;
                }
                _ => return FileAction::None,
            }
        }

        let half_page = (file.viewport_height / 2).max(1) as isize;
        match (key.code, key.modifiers) {
            (KeyCode::Char('j') | KeyCode::Down, KeyModifiers::NONE) => {
                if file.scroll_by(1) {
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('k') | KeyCode::Up, KeyModifiers::NONE) => {
                if file.scroll_by(-1) {
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL)
            | (KeyCode::PageDown, KeyModifiers::NONE) => {
                if file.scroll_by(half_page) {
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) | (KeyCode::PageUp, KeyModifiers::NONE) => {
                if file.scroll_by(-half_page) {
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('g') | KeyCode::Home, KeyModifiers::NONE) => {
                if file.move_cursor(0) {
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('G'), KeyModifiers::SHIFT | KeyModifiers::NONE)
            | (KeyCode::End, KeyModifiers::NONE) => {
                let last = file.lines.len().saturating_sub(1);
                if file.move_cursor(last) {
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('/'), KeyModifiers::NONE) => {
                file.search.typing = true;
                FileAction::Redraw
            }
            (KeyCode::Char('n'), KeyModifiers::NONE) => {
                if let Some(line) = file.search.step(true) {
                    file.move_cursor(line);
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Char('N'), KeyModifiers::SHIFT | KeyModifiers::NONE) => {
                if let Some(line) = file.search.step(false) {
                    file.move_cursor(line);
                    FileAction::Redraw
                } else {
                    FileAction::None
                }
            }
            (KeyCode::Esc, KeyModifiers::NONE) if !file.search.query.is_empty() => {
                file.search.query.clear();
                file.search.matches.clear();
                file.search.active = None;
                FileAction::Redraw
            }
            (KeyCode::Char('e'), KeyModifiers::NONE) => FileAction::Edit {
                path: file.path.clone(),
                line: file.cursor.saturating_add(1),
            },
            _ => FileAction::None,
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent, local: Position) {
        let FilePaneState::Loaded(file) = &mut self.state else {
            return;
        };
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                file.scroll_by(MOUSE_SCROLL_LINES as isize);
            }
            MouseEventKind::ScrollUp => {
                file.scroll_by(-(MOUSE_SCROLL_LINES as isize));
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let header_rows: u16 = if file.banner().is_some() { 2 } else { 1 };
                if local.y >= header_rows {
                    let row = usize::from(local.y - header_rows);
                    let target = file.scroll.saturating_add(row);
                    if target < file.lines.len() {
                        file.move_cursor(target);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        _shortcuts: SingleKeyShortcuts,
    ) -> Option<CursorPlacement> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let width = usize::from(area.width);
        match &mut self.state {
            FilePaneState::Empty => {
                let style = Style::new().fg(moonlight::MUTE);
                buffer.set_stringn(area.x, area.y, "No file selected", width, style);
                focused.then(|| crate::cursor::navigation_on_row(buffer, area, area.y))?
            }
            FilePaneState::Loading { path } => {
                let style = Style::new().fg(moonlight::MUTE);
                let text = format!("Loading {path}…");
                buffer.set_stringn(area.x, area.y, &text, width, style);
                focused.then(|| crate::cursor::navigation_on_row(buffer, area, area.y))?
            }
            FilePaneState::Failed { path, error } => {
                let header = Style::new().fg(moonlight::RED).add_modifier(Modifier::BOLD);
                buffer.set_stringn(
                    area.x,
                    area.y,
                    format!("Could not read {path}"),
                    width,
                    header,
                );
                if area.height > 1 {
                    let body = Style::new().fg(moonlight::MUTE);
                    buffer.set_stringn(area.x, area.y + 1, error, width, body);
                }
                focused.then(|| crate::cursor::navigation_on_row(buffer, area, area.y))?
            }
            FilePaneState::Loaded(file) => {
                let header_style = Style::new().bg(moonlight::HEADER).fg(moonlight::TEXT);
                for x in area.x..area.x + area.width {
                    if let Some(cell) = buffer.cell_mut((x, area.y)) {
                        cell.set_char(' ').set_style(header_style);
                    }
                }
                let line_info = if file.lines.is_empty() {
                    "0 lines".to_owned()
                } else {
                    format!("{}/{}", file.cursor + 1, file.lines.len())
                };
                let lang_name = language_label(file.language);
                let header_text = format!(" {}  [{lang_name}]  {line_info}", file.path);
                buffer.set_stringn(area.x, area.y, &header_text, width, header_style);

                let mut y = area.y + 1;
                let bottom = area.y + area.height;
                let has_footer = area.height >= 3;
                let content_bottom = if has_footer { bottom - 1 } else { bottom };

                if let Some(banner) = file.banner()
                    && y < content_bottom
                {
                    let banner_style = Style::new().bg(moonlight::HEADER).fg(moonlight::YELLOW);
                    for x in area.x..area.x + area.width {
                        if let Some(cell) = buffer.cell_mut((x, y)) {
                            cell.set_char(' ').set_style(banner_style);
                        }
                    }
                    buffer.set_stringn(area.x, y, format!(" {banner}"), width, banner_style);
                    y += 1;
                }

                let body_rows = usize::from(content_bottom.saturating_sub(y));
                file.viewport_height = body_rows.max(1);
                file.clamp_cursor();

                if !file.binary {
                    let digits = file.lines.len().max(1).to_string().len().max(3);
                    let gutter_width = digits + 2;
                    let code_width = width.saturating_sub(gutter_width);
                    let query_lower = file.search.query.as_str().to_ascii_lowercase();

                    for row_offset in 0..body_rows {
                        let line_idx = file.scroll + row_offset;
                        let draw_y = y + row_offset as u16;
                        if line_idx >= file.lines.len() {
                            break;
                        }
                        let is_cursor = line_idx == file.cursor;
                        let is_match = file.search.matches.contains(&line_idx);
                        let row_bg = if is_cursor {
                            Some(moonlight::CURSOR)
                        } else if is_match {
                            Some(moonlight::SELECTED)
                        } else {
                            None
                        };
                        if let Some(bg) = row_bg {
                            let bg_style = Style::new().bg(bg);
                            for x in area.x..area.x + area.width {
                                if let Some(cell) = buffer.cell_mut((x, draw_y)) {
                                    cell.set_char(' ').set_style(bg_style);
                                }
                            }
                        }
                        let mut num_style = Style::new().fg(moonlight::MUTE);
                        if let Some(bg) = row_bg {
                            num_style = num_style.bg(bg);
                        }
                        let gutter = format!("{:>width$} ", line_idx + 1, width = digits);
                        buffer.set_stringn(area.x, draw_y, &gutter, width, num_style);

                        if code_width > 0 {
                            let line_text = &file.lines[line_idx];
                            let spans = &file.highlighted[line_idx];
                            let styled = render_highlighted_line(
                                line_text,
                                spans,
                                row_bg,
                                if query_lower.is_empty() {
                                    None
                                } else {
                                    Some(query_lower.as_str())
                                },
                            );
                            let code_x = area.x.saturating_add(gutter_width as u16);
                            let mut col = code_x;
                            let max_x = area.x + area.width;
                            for span in styled.spans {
                                if col >= max_x {
                                    break;
                                }
                                let avail = usize::from(max_x - col);
                                buffer.set_stringn(
                                    col,
                                    draw_y,
                                    span.content.as_ref(),
                                    avail,
                                    span.style,
                                );
                                let used = span.content.as_ref().width().min(avail);
                                col = col.saturating_add(used as u16);
                            }
                        }
                    }
                }

                if has_footer {
                    let footer_y = bottom - 1;
                    let footer_style = Style::new().bg(moonlight::HEADER).fg(moonlight::MUTE);
                    for x in area.x..area.x + area.width {
                        if let Some(cell) = buffer.cell_mut((x, footer_y)) {
                            cell.set_char(' ').set_style(footer_style);
                        }
                    }
                    let footer_text = if file.search.is_active() {
                        let count = if file.search.matches.is_empty() {
                            "0 matches".to_owned()
                        } else {
                            format!(
                                "{}/{}",
                                file.search.active.map_or(0, |i| i + 1),
                                file.search.matches.len()
                            )
                        };
                        let cursor_mark = if file.search.typing { "_" } else { "" };
                        format!(" /{}{}  ({count})", file.search.query.as_str(), cursor_mark)
                    } else {
                        " j/k scroll  / search  n/N match  g/G top/bottom  e edit in $EDITOR"
                            .to_owned()
                    };
                    buffer.set_stringn(area.x, footer_y, &footer_text, width, footer_style);
                }

                if focused {
                    let cursor_y = if file.search.typing && has_footer {
                        bottom - 1
                    } else {
                        let rel = file.cursor.saturating_sub(file.scroll);
                        y.saturating_add(rel as u16)
                            .min(content_bottom.saturating_sub(1))
                    };
                    crate::cursor::navigation_on_row(buffer, area, cursor_y)
                } else {
                    None
                }
            }
        }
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

fn render_highlighted_line(
    line: &str,
    tokens: &[TokenSpan],
    bg: Option<Color>,
    query_lower: Option<&str>,
) -> Line<'static> {
    if line.is_empty() {
        return Line::default();
    }
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let query_hit = query_lower.and_then(|q| {
        if q.is_empty() {
            None
        } else {
            line.to_ascii_lowercase()
                .find(q)
                .map(|start| (start, start + q.len()))
        }
    });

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
    Line::from(spans)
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
    let mut base = Style::new().fg(role_color(role));
    if let Some(bg) = bg {
        base = base.bg(bg);
    }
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
pub fn highlight_snippet(path: &str, content: &str, max_lines: usize) -> Vec<Line<'static>> {
    let language = Language::from_path(path);
    content
        .lines()
        .take(max_lines)
        .map(|raw| {
            let line = sanitize_line(raw);
            let tokens = highlight_line(&line, language);
            render_highlighted_line(&line, &tokens, None, None)
        })
        .collect()
}

#[must_use]
pub fn editor_argv(path: &str, line: usize) -> Vec<String> {
    let editor = env::var("VISUAL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("EDITOR").ok().filter(|v| !v.trim().is_empty()));
    editor_argv_for(editor.as_deref(), path, line)
}

#[must_use]
pub fn editor_argv_for(editor: Option<&str>, path: &str, line: usize) -> Vec<String> {
    let raw = editor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("vi");
    let mut parts: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
    if parts.is_empty() {
        parts.push("vi".to_owned());
    }
    let program = parts[0]
        .rsplit('/')
        .next()
        .unwrap_or(parts[0].as_str())
        .to_ascii_lowercase();
    let line = line.max(1);
    match program.as_str() {
        "vim" | "nvim" | "vi" | "nano" | "emacs" | "emacsclient" | "kak" | "less" => {
            parts.push(format!("+{line}"));
            parts.push(path.to_owned());
        }
        "hx" | "helix" | "micro" | "zed" => {
            parts.push(format!("{path}:{line}"));
        }
        "code" | "code-insiders" | "cursor" => {
            parts.push("--goto".to_owned());
            parts.push(format!("{path}:{line}"));
        }
        _ => {
            parts.push(path.to_owned());
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use luned::files::ReadFileContent;
    use luned::keys::SingleKeyShortcuts;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::{FileAction, FilePane, editor_argv_for, highlight_snippet};

    fn sample_read() -> ReadFileContent {
        ReadFileContent {
            path: "src/main.rs".to_owned(),
            content: "fn main() {\n    let x = 42;\n    println!(\"{x}\");\n}\n".to_owned(),
            truncated: false,
            binary: false,
            total_bytes: 52,
        }
    }

    #[test]
    fn renders_line_numbers_syntax_highlighting_and_supports_search_and_edit() {
        let mut pane = FilePane::loading("src/main.rs".to_owned());
        assert_eq!(pane.tab_label(), "main.rs");
        pane.apply_loaded(Ok(sample_read()));

        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 8));
        pane.draw(
            &mut buf,
            Rect::new(0, 0, 60, 8),
            true,
            SingleKeyShortcuts::Enabled,
        );
        let row0: String = (0..60).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row0.contains("src/main.rs"));
        assert!(row0.contains("[Rust]"));

        assert_eq!(
            pane.key(
                KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            FileAction::Redraw
        );
        assert!(pane.is_capturing_keys());
        for ch in ['p', 'r', 'i', 'n', 't'] {
            pane.key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            );
        }
        pane.key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled,
        );
        assert!(!pane.is_capturing_keys());
        assert_eq!(
            pane.key(
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            FileAction::Edit {
                path: "src/main.rs".to_owned(),
                line: 3,
            }
        );
    }

    #[test]
    fn renders_binary_and_truncation_banners_without_crashing() {
        let mut pane = FilePane::loading("image.png".to_owned());
        pane.apply_loaded(Ok(ReadFileContent {
            path: "image.png".to_owned(),
            content: String::new(),
            truncated: false,
            binary: true,
            total_bytes: 4096,
        }));
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 6));
        pane.draw(
            &mut buf,
            Rect::new(0, 0, 80, 6),
            true,
            SingleKeyShortcuts::Enabled,
        );
        let banner: String = (0..80).map(|x| buf[(x, 1)].symbol()).collect();
        assert!(banner.contains("Binary file"));

        let mut truncated = FilePane::loading("big.log".to_owned());
        truncated.apply_loaded(Ok(ReadFileContent {
            path: "big.log".to_owned(),
            content: "line 1\nline 2\n".to_owned(),
            truncated: true,
            binary: false,
            total_bytes: 999_999,
        }));
        let mut buf2 = Buffer::empty(Rect::new(0, 0, 80, 6));
        truncated.draw(
            &mut buf2,
            Rect::new(0, 0, 80, 6),
            true,
            SingleKeyShortcuts::Enabled,
        );
        let banner2: String = (0..80).map(|x| buf2[(x, 1)].symbol()).collect();
        assert!(banner2.contains("Truncated"));
    }

    #[test]
    fn editor_argv_for_formats_line_jump_for_common_editors() {
        assert_eq!(
            editor_argv_for(Some("nvim"), "src/lib.rs", 12),
            vec!["nvim", "+12", "src/lib.rs"]
        );
        assert_eq!(
            editor_argv_for(Some("hx"), "src/lib.rs", 12),
            vec!["hx", "src/lib.rs:12"]
        );
        assert_eq!(
            editor_argv_for(Some("code"), "src/lib.rs", 12),
            vec!["code", "--goto", "src/lib.rs:12"]
        );
        assert_eq!(
            editor_argv_for(None, "src/lib.rs", 1),
            vec!["vi", "+1", "src/lib.rs"]
        );
    }

    #[test]
    fn highlight_snippet_caps_lines() {
        let lines = highlight_snippet("foo.rs", "fn a() {}\nfn b() {}\nfn c() {}\n", 2);
        assert_eq!(lines.len(), 2);
    }
}

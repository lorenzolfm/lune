use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::reviews::{
    FINDING_BODY_BYTES_MAX, FINDINGS_FILE, FINDINGS_MAX, FindingId, FindingTag, MARKDOWN_BYTES_MAX,
    REVIEW_JSON_BYTES_MAX, REVIEW_JSON_FILE, ReviewFinding, ReviewReport, extract_findings_summary,
    render_findings_markdown,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::brief::{self, BoxRoom};
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::sidebar::{self, ACCENT};

const PASTE_SCAN_BYTES_MAX: usize = FINDING_BODY_BYTES_MAX * 2;

const _: () = assert!(PASTE_SCAN_BYTES_MAX >= FINDING_BODY_BYTES_MAX);

static SAVE_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindingCounts {
    pub comments: usize,
    pub follow_ups: usize,
    pub drops: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFindings {
    pub dir: PathBuf,
    pub report: ReviewReport,
    pub pr_summary: Option<String>,
    pub save_error: Option<String>,
}

impl LoadedFindings {
    #[must_use]
    pub fn finding(&self, id: &FindingId) -> Option<&ReviewFinding> {
        self.report.findings.iter().find(|f| f.id == *id)
    }

    #[must_use]
    pub fn finding_mut(&mut self, id: &FindingId) -> Option<&mut ReviewFinding> {
        self.report.findings.iter_mut().find(|f| f.id == *id)
    }

    #[must_use]
    pub fn counts(&self) -> FindingCounts {
        assert!(self.report.findings.len() <= FINDINGS_MAX);
        let mut counts = FindingCounts::default();
        for finding in &self.report.findings {
            match finding.tag {
                FindingTag::Comment => counts.comments += 1,
                FindingTag::FollowUp => counts.follow_ups += 1,
                FindingTag::Drop => counts.drops += 1,
            }
        }
        assert_eq!(
            counts.comments + counts.follow_ups + counts.drops,
            self.report.findings.len()
        );
        counts
    }

    pub fn save(&mut self) -> Result<(), String> {
        match save_review_dir(&self.dir, &self.report, self.pr_summary.as_deref()) {
            Ok(()) => {
                self.save_error = None;
                Ok(())
            }
            Err(why) => {
                self.save_error = Some(why.clone());
                Err(why)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    Absent,
    Loaded(Box<LoadedFindings>),
    Failed { dir: PathBuf, error: String },
}

#[must_use]
pub fn load_review_dir(dir: &Path, expected_head: &GitOid) -> LoadOutcome {
    let json_path = dir.join(REVIEW_JSON_FILE);
    let raw = match read_text_bounded(&json_path, REVIEW_JSON_BYTES_MAX) {
        Ok(Some(text)) => text,
        Ok(None) => return LoadOutcome::Absent,
        Err(error) => {
            return LoadOutcome::Failed {
                dir: dir.to_owned(),
                error,
            };
        }
    };
    let report = match ReviewReport::parse(&raw) {
        Ok(report) => report,
        Err(error) => {
            return LoadOutcome::Failed {
                dir: dir.to_owned(),
                error,
            };
        }
    };
    if let Err(error) = report.validate_for_head(expected_head) {
        return LoadOutcome::Failed {
            dir: dir.to_owned(),
            error,
        };
    }

    let findings_path = dir.join(FINDINGS_FILE);
    let pr_summary = match read_text_bounded(&findings_path, MARKDOWN_BYTES_MAX) {
        Ok(Some(markdown)) => {
            extract_findings_summary(&markdown).or_else(|| report.summary.clone())
        }
        Ok(None) => report.summary.clone(),
        Err(error) => {
            return LoadOutcome::Failed {
                dir: dir.to_owned(),
                error,
            };
        }
    };

    LoadOutcome::Loaded(Box::new(LoadedFindings {
        dir: dir.to_owned(),
        report,
        pr_summary,
        save_error: None,
    }))
}

pub fn save_review_dir(
    dir: &Path,
    report: &ReviewReport,
    pr_summary: Option<&str>,
) -> Result<(), String> {
    report.validate()?;
    let encoded =
        serde_json::to_string_pretty(report).map_err(|error| format!("review.json: {error}"))?;
    let encoded_with_newline = format!("{encoded}\n");
    if encoded_with_newline.len() > REVIEW_JSON_BYTES_MAX {
        return Err(format!(
            "{REVIEW_JSON_FILE}: encoded size ({} bytes) exceeds {REVIEW_JSON_BYTES_MAX} bytes",
            encoded_with_newline.len()
        ));
    }
    let markdown = render_findings_markdown(report, pr_summary);
    if markdown.len() > MARKDOWN_BYTES_MAX {
        return Err(format!(
            "{FINDINGS_FILE}: rendered size ({} bytes) exceeds {MARKDOWN_BYTES_MAX} bytes",
            markdown.len()
        ));
    }
    assert!(encoded_with_newline.len() <= REVIEW_JSON_BYTES_MAX);
    assert!(markdown.len() <= MARKDOWN_BYTES_MAX);
    write_file_atomic(&dir.join(REVIEW_JSON_FILE), &encoded_with_newline)?;
    write_file_atomic(&dir.join(FINDINGS_FILE), &markdown)?;
    Ok(())
}

fn read_text_bounded(path: &Path, bytes_max: usize) -> Result<Option<String>, String> {
    assert!(bytes_max > 0);
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let limit = u64::try_from(bytes_max).expect("usize fits u64");
    let read_limit = limit
        .checked_add(1)
        .expect("bytes_max + 1 fits u64 without overflow");
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > bytes_max {
        return Err(format!("{}: exceeds {bytes_max} bytes", path.display()));
    }
    let text = String::from_utf8(bytes)
        .map_err(|error| format!("{}: not valid UTF-8: {error}", path.display()))?;
    assert!(text.len() <= bytes_max);
    Ok(Some(text))
}

fn write_file_atomic(path: &Path, contents: &str) -> Result<(), String> {
    assert!(
        path.file_name().is_some(),
        "atomic write target has a file name: {}",
        path.display()
    );
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let nonce = SAVE_NONCE.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("review");
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{nonce}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        if let Some(parent) = path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|error| format!("{}: {error}", path.display()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorOutcome {
    Continue,
    Cancel,
    Save(String),
}

#[derive(Clone, Debug)]
pub struct DraftEditor {
    pub finding_id: FindingId,
    pub location: String,
    pub summary: String,
    pub from_tag: FindingTag,
    pub target_tag: FindingTag,
    pub return_to_list: bool,
    text: String,
    cursor: usize,
    scroll: usize,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VerticalDirection {
    Up,
    Down,
}

fn is_allowed_draft_char(ch: char) -> bool {
    !ch.is_control() || ch == '\n' || ch == '\t'
}

fn sanitize_draft_input(raw: &str, bytes_budget: usize, scan_bytes_max: usize) -> (String, bool) {
    let mut out = String::with_capacity(raw.len().min(bytes_budget));
    let mut scanned_bytes = 0usize;
    let mut truncated = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        scanned_bytes = scanned_bytes.saturating_add(ch.len_utf8());
        if scanned_bytes > scan_bytes_max {
            truncated = true;
            break;
        }
        let normalized = if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
                scanned_bytes = scanned_bytes.saturating_add(1);
            }
            '\n'
        } else {
            ch
        };
        if !is_allowed_draft_char(normalized) {
            continue;
        }
        let next_len = out.len().saturating_add(normalized.len_utf8());
        if next_len > bytes_budget {
            truncated = true;
            break;
        }
        out.push(normalized);
    }
    assert!(out.len() <= bytes_budget);
    (out, truncated)
}

impl DraftEditor {
    #[must_use]
    pub fn new(
        finding: &ReviewFinding,
        target_tag: FindingTag,
        return_to_list: bool,
    ) -> DraftEditor {
        let raw = finding.body.as_deref().unwrap_or("");
        let (text, _) = sanitize_draft_input(raw, FINDING_BODY_BYTES_MAX, FINDING_BODY_BYTES_MAX);
        let cursor = text.len();
        assert!(text.len() <= FINDING_BODY_BYTES_MAX);
        assert!(text.is_char_boundary(cursor));
        DraftEditor {
            finding_id: finding.id.clone(),
            location: finding.location_label(),
            summary: finding.summary.clone(),
            from_tag: finding.tag,
            target_tag,
            return_to_list,
            text,
            cursor,
            scroll: 0,
            error: None,
        }
    }

    pub fn paste(&mut self, pasted: &str) -> bool {
        let before = self.text.len();
        let remaining_budget = FINDING_BODY_BYTES_MAX.saturating_sub(self.text.len());
        let (insert, truncated) =
            sanitize_draft_input(pasted, remaining_budget, PASTE_SCAN_BYTES_MAX);
        if !insert.is_empty() {
            assert!(self.text.is_char_boundary(self.cursor));
            self.text.insert_str(self.cursor, &insert);
            self.cursor += insert.len();
            self.error = None;
        }
        if truncated {
            self.error = Some(format!(
                "paste truncated at {FINDING_BODY_BYTES_MAX} byte limit"
            ));
        }
        assert!(self.text.len() <= FINDING_BODY_BYTES_MAX);
        assert!(self.text.is_char_boundary(self.cursor));
        self.text.len() != before
    }

    pub fn key(&mut self, key: &KeyEvent) -> EditorOutcome {
        if key.kind == KeyEventKind::Release {
            return EditorOutcome::Continue;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let alt = key.modifiers == KeyModifiers::ALT;
        let bare = key.modifiers.is_empty();
        let shift_or_bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();

        match key.code {
            KeyCode::Esc if bare => return EditorOutcome::Cancel,
            KeyCode::Char('s') if ctrl => return self.try_save(),
            KeyCode::Enter if ctrl || alt => return self.try_save(),
            KeyCode::Enter if shift_or_bare => {
                self.insert_char('\n');
            }
            KeyCode::Tab if bare => {
                let _ = self.paste("  ");
            }
            KeyCode::Backspace if bare || ctrl => {
                if self.cursor > 0 {
                    let prev = self.prev_char_boundary(self.cursor);
                    self.text.drain(prev..self.cursor);
                    self.cursor = prev;
                    self.error = None;
                }
            }
            KeyCode::Delete if bare => {
                if self.cursor < self.text.len() {
                    let next = self.next_char_boundary(self.cursor);
                    self.text.drain(self.cursor..next);
                    self.error = None;
                }
            }
            KeyCode::Left if bare => {
                if self.cursor > 0 {
                    self.cursor = self.prev_char_boundary(self.cursor);
                }
            }
            KeyCode::Right if bare => {
                if self.cursor < self.text.len() {
                    self.cursor = self.next_char_boundary(self.cursor);
                }
            }
            KeyCode::Up if bare => self.move_vertical(VerticalDirection::Up),
            KeyCode::Down if bare => self.move_vertical(VerticalDirection::Down),
            KeyCode::Home if bare => self.cursor = self.line_start(self.cursor),
            KeyCode::End if bare => self.cursor = self.line_end(self.cursor),
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(self.cursor),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(self.cursor),
            KeyCode::Char('u') if ctrl => {
                let start = self.line_start(self.cursor);
                if start < self.cursor {
                    self.text.drain(start..self.cursor);
                    self.cursor = start;
                    self.error = None;
                }
            }
            KeyCode::Char('w') if ctrl => {
                let start = self.line_start(self.cursor);
                let mut at = self.cursor;
                while at > start {
                    let prev = self.prev_char_boundary(at);
                    assert!(prev < at);
                    let ch = self.text[prev..at].chars().next().unwrap_or(' ');
                    if !ch.is_whitespace() {
                        break;
                    }
                    at = prev;
                }
                while at > start {
                    let prev = self.prev_char_boundary(at);
                    assert!(prev < at);
                    let ch = self.text[prev..at].chars().next().unwrap_or(' ');
                    if ch.is_whitespace() {
                        break;
                    }
                    at = prev;
                }
                if at < self.cursor {
                    self.text.drain(at..self.cursor);
                    self.cursor = at;
                    self.error = None;
                }
            }
            KeyCode::Char(ch) if shift_or_bare && !ch.is_control() => {
                self.insert_char(ch);
            }
            _ => {}
        }
        assert!(self.text.is_char_boundary(self.cursor));
        EditorOutcome::Continue
    }

    fn try_save(&mut self) -> EditorOutcome {
        if self.target_tag == FindingTag::Comment && self.text.trim().is_empty() {
            self.error = Some("comment finding requires a non-empty draft".to_owned());
            return EditorOutcome::Continue;
        }
        if self.text.len() > FINDING_BODY_BYTES_MAX {
            self.error = Some(format!("draft exceeds {FINDING_BODY_BYTES_MAX} bytes"));
            return EditorOutcome::Continue;
        }
        if self.text.as_bytes().contains(&0) {
            self.error = Some("draft must not contain NUL bytes".to_owned());
            return EditorOutcome::Continue;
        }
        EditorOutcome::Save(self.text.clone())
    }

    fn insert_char(&mut self, ch: char) {
        if self.text.len().saturating_add(ch.len_utf8()) > FINDING_BODY_BYTES_MAX {
            self.error = Some(format!("draft reached {FINDING_BODY_BYTES_MAX} byte limit"));
            return;
        }
        assert!(self.text.is_char_boundary(self.cursor));
        self.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
        self.error = None;
    }

    fn prev_char_boundary(&self, at: usize) -> usize {
        assert!(at <= self.text.len());
        assert!(self.text.is_char_boundary(at));
        self.text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx)
    }

    fn next_char_boundary(&self, at: usize) -> usize {
        assert!(at <= self.text.len());
        assert!(self.text.is_char_boundary(at));
        self.text[at..]
            .chars()
            .next()
            .map_or(self.text.len(), |ch| at + ch.len_utf8())
    }

    fn line_start(&self, at: usize) -> usize {
        assert!(at <= self.text.len());
        assert!(self.text.is_char_boundary(at));
        self.text[..at].rfind('\n').map_or(0, |nl| nl + 1)
    }

    fn line_end(&self, at: usize) -> usize {
        assert!(at <= self.text.len());
        assert!(self.text.is_char_boundary(at));
        self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |rel| at + rel)
    }

    fn move_vertical(&mut self, direction: VerticalDirection) {
        let cur_start = self.line_start(self.cursor);
        let col = self.text[cur_start..self.cursor].chars().count();
        match direction {
            VerticalDirection::Up => {
                if cur_start == 0 {
                    return;
                }
                let prev_end = cur_start - 1;
                let prev_start = self.line_start(prev_end);
                self.cursor = byte_at_char_col(&self.text[prev_start..prev_end], col) + prev_start;
            }
            VerticalDirection::Down => {
                let cur_end = self.line_end(self.cursor);
                if cur_end >= self.text.len() {
                    return;
                }
                let next_start = cur_end + 1;
                let next_end = self.line_end(next_start);
                self.cursor = byte_at_char_col(&self.text[next_start..next_end], col) + next_start;
            }
        }
        assert!(self.text.is_char_boundary(self.cursor));
    }

    pub fn draw(&mut self, buffer: &mut Buffer, area: Rect) {
        let Some(box_room) = BoxRoom::of(area) else {
            return;
        };
        let inner = box_room.inner();
        let room = box_room.room();
        if inner < 4 || room < 5 {
            return;
        }
        let dim = Style::new().fg(moonlight::MUTE);
        let title = if self.from_tag == self.target_tag {
            "Edit draft"
        } else {
            "Retag → comment"
        };
        let right = format!("{} · {}", self.finding_id, self.location);

        let mut header = Vec::new();
        if self.from_tag != self.target_tag {
            header.extend(brief::paragraphs(
                &format!(
                    "Changing {} from {} to comment (draft required):",
                    self.finding_id, self.from_tag
                ),
                inner,
                Style::new().fg(moonlight::YELLOW),
            ));
        }
        header.extend(brief::paragraphs(&self.summary, inner, dim));
        header.push(Line::default());

        let mut footer = Vec::new();
        if let Some(error) = &self.error {
            footer.extend(brief::paragraphs(
                error,
                inner,
                Style::new().fg(moonlight::RED),
            ));
        }
        footer.push(Line::default());
        footer.push(menu::keys_line(
            inner,
            &[
                (Hint::Ctrl('s'), "Save"),
                (Hint::Enter, "Newline"),
                (Hint::Esc, "Cancel"),
            ],
        ));

        let editor_width = inner.saturating_sub(2).max(1);
        let (visual_lines, cursor_row) = wrap_editable_lines(&self.text, self.cursor, editor_width);
        let editor_room = room
            .saturating_sub(header.len().saturating_add(footer.len()))
            .max(1);
        if cursor_row < self.scroll {
            self.scroll = cursor_row;
        } else if cursor_row >= self.scroll + editor_room {
            self.scroll = cursor_row + 1 - editor_room;
        }
        let max_scroll = visual_lines.len().saturating_sub(editor_room);
        self.scroll = self.scroll.min(max_scroll);

        let mut lines = header;
        let visible = visual_lines
            .into_iter()
            .skip(self.scroll)
            .take(editor_room)
            .collect::<Vec<_>>();
        let shown_count = visible.len();
        lines.extend(visible);
        let min_body = 3usize.min(editor_room);
        for _ in shown_count..min_body {
            lines.push(Line::raw(" "));
        }
        lines.extend(footer);
        let _ = box_room.draw(buffer, title, &right, &lines);
    }
}

fn byte_at_char_col(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map_or(line.len(), |(byte, _)| byte)
}

fn wrap_editable_lines(text: &str, cursor: usize, width: usize) -> (Vec<Line<'static>>, usize) {
    assert!(text.is_char_boundary(cursor));
    assert!(width > 0);

    let text_style = Style::new().fg(moonlight::TEXT);
    let cursor_style = Style::new()
        .fg(moonlight::INK)
        .bg(ACCENT)
        .add_modifier(Modifier::BOLD);

    let mut out = Vec::new();
    let mut cursor_row = 0usize;
    let mut line_start = 0usize;

    for logical in text.split('\n') {
        let line_end = line_start + logical.len();
        let cursor_in_line =
            (cursor >= line_start && cursor <= line_end).then(|| cursor - line_start);

        let mut chunks: Vec<(usize, usize)> = Vec::new();
        let mut chunk_start = 0usize;
        let mut chunk_cols = 0usize;
        for (idx, ch) in logical.char_indices() {
            let ch_width = if ch == '\t' {
                4
            } else {
                ch.width().unwrap_or(0)
            };
            if chunk_cols > 0 && chunk_cols + ch_width > width {
                chunks.push((chunk_start, idx));
                chunk_start = idx;
                chunk_cols = 0;
            }
            chunk_cols += ch_width;
        }
        chunks.push((chunk_start, logical.len()));

        for (chunk_idx, &(start, end)) in chunks.iter().enumerate() {
            let is_last_chunk = chunk_idx + 1 == chunks.len();
            let slice = &logical[start..end];
            let cursor_rel = cursor_in_line.and_then(|rel| {
                if rel >= start && (rel < end || (is_last_chunk && rel == end)) {
                    Some(rel - start)
                } else {
                    None
                }
            });
            let mut spans = vec![Span::raw(" ")];
            if let Some(rel) = cursor_rel {
                cursor_row = out.len();
                let before = sanitize_display(&slice[..rel]);
                if !before.is_empty() {
                    spans.push(Span::styled(before, text_style));
                }
                if rel < slice.len() {
                    let ch = slice[rel..].chars().next().expect("cursor inside slice");
                    let next = rel + ch.len_utf8();
                    let glyph = if ch == '\t' {
                        "    ".to_owned()
                    } else if ch.is_control() {
                        " ".to_owned()
                    } else {
                        ch.to_string()
                    };
                    spans.push(Span::styled(glyph, cursor_style));
                    let after = sanitize_display(&slice[next..]);
                    if !after.is_empty() {
                        spans.push(Span::styled(after, text_style));
                    }
                } else {
                    spans.push(Span::styled(" ", cursor_style));
                }
            } else {
                spans.push(Span::styled(sanitize_display(slice), text_style));
            }
            out.push(Line::from(spans));
        }

        line_start = line_end.saturating_add(1);
    }

    assert_ne!(out.len(), 0);
    assert!(cursor_row < out.len());
    (out, cursor_row)
}

fn sanitize_display(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\t' {
            out.push_str("    ");
        } else if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListOutcome {
    Continue,
    Close,
    Jump(usize),
    Edit(usize),
    Tag(usize),
    ToggleSkip(usize),
}

#[derive(Clone, Debug, Default)]
pub struct FindingsListState {
    cursor: usize,
    scroll: usize,
}

impl FindingsListState {
    #[must_use]
    pub fn open(report: &ReviewReport, selected: Option<&FindingId>) -> FindingsListState {
        let grouped = grouped_finding_indices(report);
        let cursor = selected
            .and_then(|id| {
                grouped
                    .iter()
                    .position(|&idx| report.findings[idx].id == *id)
            })
            .unwrap_or(0);
        FindingsListState { cursor, scroll: 0 }
    }

    pub fn key(&mut self, key: &KeyEvent, report: &ReviewReport) -> ListOutcome {
        if key.kind == KeyEventKind::Release {
            return ListOutcome::Continue;
        }
        let grouped = grouped_finding_indices(report);
        let len = grouped.len();
        if len > 0 {
            self.cursor = self.cursor.min(len - 1);
        } else {
            self.cursor = 0;
        }
        let bare = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        let ctrl = key.modifiers == KeyModifiers::CONTROL;

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') if bare => ListOutcome::Close,
            KeyCode::Char('F') if shift || bare => ListOutcome::Close,
            KeyCode::Char('j') | KeyCode::Down if bare => {
                if len > 0 {
                    self.cursor = (self.cursor + 1).min(len - 1);
                }
                ListOutcome::Continue
            }
            KeyCode::Char('k') | KeyCode::Up if bare => {
                self.cursor = self.cursor.saturating_sub(1);
                ListOutcome::Continue
            }
            KeyCode::Char('d') if ctrl => {
                if len > 0 {
                    self.cursor = self.cursor.saturating_add(5).min(len - 1);
                }
                ListOutcome::Continue
            }
            KeyCode::Char('u') if ctrl => {
                self.cursor = self.cursor.saturating_sub(5);
                ListOutcome::Continue
            }
            KeyCode::PageDown if bare => {
                if len > 0 {
                    self.cursor = self.cursor.saturating_add(10).min(len - 1);
                }
                ListOutcome::Continue
            }
            KeyCode::PageUp if bare => {
                self.cursor = self.cursor.saturating_sub(10);
                ListOutcome::Continue
            }
            KeyCode::Char('g') | KeyCode::Home if bare => {
                self.cursor = 0;
                ListOutcome::Continue
            }
            KeyCode::Char('G') if shift || bare => {
                self.cursor = len.saturating_sub(1);
                ListOutcome::Continue
            }
            KeyCode::End if bare => {
                self.cursor = len.saturating_sub(1);
                ListOutcome::Continue
            }
            KeyCode::Enter if bare => grouped
                .get(self.cursor)
                .copied()
                .map_or(ListOutcome::Close, ListOutcome::Jump),
            KeyCode::Char('i' | 'e') if bare => grouped
                .get(self.cursor)
                .copied()
                .map_or(ListOutcome::Continue, ListOutcome::Edit),
            KeyCode::Char('t') if bare => grouped
                .get(self.cursor)
                .copied()
                .map_or(ListOutcome::Continue, ListOutcome::Tag),
            KeyCode::Char('x') if bare => grouped
                .get(self.cursor)
                .copied()
                .map_or(ListOutcome::Continue, ListOutcome::ToggleSkip),
            _ => ListOutcome::Continue,
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        loaded: &LoadedFindings,
        out_of_diff: &[bool],
    ) {
        assert_eq!(out_of_diff.len(), loaded.report.findings.len());
        let Some(box_room) = BoxRoom::of(area) else {
            return;
        };
        let inner = box_room.inner();
        let room = box_room.room();
        if inner < 6 || room < 5 {
            return;
        }
        let counts = loaded.counts();
        let right = format!(
            "{}c · {}f · {}d",
            counts.comments, counts.follow_ups, counts.drops
        );

        let mut rows: Vec<Line<'static>> = Vec::new();
        let summary_text = loaded
            .pr_summary
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("No PR summary in findings.md.");
        rows.extend(brief::paragraphs(
            summary_text,
            inner,
            Style::new().fg(moonlight::TEXT),
        ));
        rows.push(Line::default());

        let mut buckets: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for (idx, finding) in loaded.report.findings.iter().enumerate() {
            let bucket = match finding.tag {
                FindingTag::Comment => 0,
                FindingTag::FollowUp => 1,
                FindingTag::Drop => 2,
            };
            buckets[bucket].push(idx);
        }
        let total = loaded.report.findings.len();
        if total == 0 {
            self.cursor = 0;
        } else {
            self.cursor = self.cursor.min(total - 1);
        }

        let mut selected_row = 0usize;
        let mut flat_pos = 0usize;
        for (bucket_idx, tag) in FindingTag::ALL.iter().copied().enumerate() {
            let group = &buckets[bucket_idx];
            let heading_color = tag_color(tag);
            rows.push(Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    format!("{} ({})", tag.as_str(), group.len()),
                    Style::new().fg(heading_color).add_modifier(Modifier::BOLD),
                ),
            ]));
            if group.is_empty() {
                rows.push(Line::styled("   (none)", Style::new().fg(moonlight::MUTE)));
            } else {
                for &idx in group {
                    let finding = &loaded.report.findings[idx];
                    let active = flat_pos == self.cursor;
                    if active {
                        selected_row = rows.len();
                    }
                    let off_diff = out_of_diff[idx];
                    rows.push(format_finding_list_row(finding, off_diff, active, inner));
                    flat_pos += 1;
                }
            }
            rows.push(Line::default());
        }
        assert_eq!(flat_pos, total);

        let footer = [
            Line::default(),
            menu::keys_line(
                inner,
                &[
                    (Hint::Enter, "Jump"),
                    (Hint::Char('i'), "Edit"),
                    (Hint::Char('t'), "Tag"),
                    (Hint::Char('x'), "Skip"),
                    (Hint::Esc, "Close"),
                ],
            ),
        ];
        let body_room = room.saturating_sub(footer.len()).max(1);
        if self.cursor == 0 && selected_row < body_room {
            self.scroll = 0;
        } else if selected_row < self.scroll {
            self.scroll = selected_row;
        } else if selected_row >= self.scroll + body_room {
            self.scroll = selected_row + 1 - body_room;
        }
        let max_scroll = rows.len().saturating_sub(body_room);
        self.scroll = self.scroll.min(max_scroll);

        let mut lines: Vec<Line<'static>> =
            rows.into_iter().skip(self.scroll).take(body_room).collect();
        lines.extend(footer);
        let _ = box_room.draw(buffer, "Review findings", &right, &lines);
    }
}

#[must_use]
pub fn grouped_finding_indices(report: &ReviewReport) -> Vec<usize> {
    assert!(report.findings.len() <= FINDINGS_MAX);
    let mut out = Vec::with_capacity(report.findings.len());
    for tag in FindingTag::ALL {
        for (idx, finding) in report.findings.iter().enumerate() {
            if finding.tag == tag {
                out.push(idx);
            }
        }
    }
    assert_eq!(out.len(), report.findings.len());
    out
}

fn format_finding_list_row(
    finding: &ReviewFinding,
    off_diff: bool,
    active: bool,
    inner: usize,
) -> Line<'static> {
    let bg = if active {
        moonlight::LIFTED
    } else {
        Color::Reset
    };
    let mut badges = String::new();
    if off_diff {
        badges.push_str(" [off-diff]");
    }
    if finding.edited {
        badges.push_str(" [edited]");
    }
    if finding.skipped {
        badges.push_str(" [skipped]");
    }
    if finding.posted_url.is_some() {
        badges.push_str(" [posted]");
    }
    let marker = if active { " ▸ " } else { "   " };
    let loc = format!("{}  {}", finding.id, finding.location_label());
    let prefix_width = marker.width() + loc.width() + badges.width() + 2;
    let summary_room = inner.saturating_sub(prefix_width);
    let summary = if summary_room > 0 {
        format!("  {}", sidebar::cut(finding.summary.trim(), summary_room))
    } else {
        String::new()
    };
    let text_fg = if finding.skipped {
        moonlight::MUTE
    } else {
        moonlight::TEXT
    };
    let mut spans = vec![
        Span::styled(marker, Style::new().fg(ACCENT).bg(bg)),
        Span::styled(
            loc,
            Style::new()
                .fg(if active { ACCENT } else { moonlight::BLUE })
                .bg(bg)
                .add_modifier(if active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
    ];
    if off_diff {
        spans.push(Span::styled(
            " [off-diff]",
            Style::new().fg(moonlight::YELLOW).bg(bg),
        ));
    }
    if finding.edited {
        spans.push(Span::styled(
            " [edited]",
            Style::new().fg(moonlight::CYAN).bg(bg),
        ));
    }
    if finding.skipped {
        spans.push(Span::styled(
            " [skipped]",
            Style::new().fg(moonlight::MUTE).bg(bg),
        ));
    }
    if finding.posted_url.is_some() {
        spans.push(Span::styled(
            " [posted]",
            Style::new().fg(moonlight::GREEN).bg(bg),
        ));
    }
    if !summary.is_empty() {
        spans.push(Span::styled(summary, Style::new().fg(text_fg).bg(bg)));
    }
    Line::from(spans)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagOutcome {
    Continue,
    Cancel,
    Pick(FindingTag),
}

#[derive(Clone, Debug)]
pub struct TagPickerState {
    pub finding_id: FindingId,
    pub location: String,
    pub summary: String,
    pub current_tag: FindingTag,
    pub return_to_list: bool,
    cursor: usize,
}

impl TagPickerState {
    #[must_use]
    pub fn open(finding: &ReviewFinding, return_to_list: bool) -> TagPickerState {
        let cursor = FindingTag::ALL
            .iter()
            .position(|&tag| tag == finding.tag)
            .unwrap_or(0);
        TagPickerState {
            finding_id: finding.id.clone(),
            location: finding.location_label(),
            summary: finding.summary.clone(),
            current_tag: finding.tag,
            return_to_list,
            cursor,
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> TagOutcome {
        if key.kind == KeyEventKind::Release {
            return TagOutcome::Continue;
        }
        let bare = key.modifiers.is_empty();
        match key.code {
            KeyCode::Esc if bare => TagOutcome::Cancel,
            KeyCode::Char('c') if bare => TagOutcome::Pick(FindingTag::Comment),
            KeyCode::Char('f') if bare => TagOutcome::Pick(FindingTag::FollowUp),
            KeyCode::Char('d') if bare => TagOutcome::Pick(FindingTag::Drop),
            KeyCode::Char('j') | KeyCode::Down if bare => {
                self.cursor = (self.cursor + 1).min(FindingTag::ALL.len() - 1);
                TagOutcome::Continue
            }
            KeyCode::Char('k') | KeyCode::Up if bare => {
                self.cursor = self.cursor.saturating_sub(1);
                TagOutcome::Continue
            }
            KeyCode::Enter if bare => {
                assert!(self.cursor < FindingTag::ALL.len());
                TagOutcome::Pick(FindingTag::ALL[self.cursor])
            }
            _ => TagOutcome::Continue,
        }
    }

    pub fn draw(&self, buffer: &mut Buffer, area: Rect) {
        let Some(box_room) = BoxRoom::of(area) else {
            return;
        };
        let inner = box_room.inner();
        if inner < 6 || box_room.room() < 6 {
            return;
        }
        let mut lines = brief::paragraphs(&self.summary, inner, Style::new().fg(moonlight::MUTE));
        lines.push(Line::default());

        let choices = [
            ('c', FindingTag::Comment, "inline PR comment (needs draft)"),
            ('f', FindingTag::FollowUp, "real finding outside PR scope"),
            ('d', FindingTag::Drop, "noise, duplicate, or wrong"),
        ];
        for (idx, (hotkey, tag, desc)) in choices.iter().enumerate() {
            assert_eq!(*tag, FindingTag::ALL[idx]);
            let active = idx == self.cursor;
            let current = *tag == self.current_tag;
            let bg = if active {
                moonlight::LIFTED
            } else {
                Color::Reset
            };
            let dot = if current { "●" } else { " " };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {dot} {hotkey}  "),
                    Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<10}", tag.as_str()),
                    Style::new()
                        .fg(tag_color(*tag))
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    sidebar::cut(desc, inner.saturating_sub(18)),
                    Style::new().fg(moonlight::TEXT).bg(bg),
                ),
            ]));
        }
        lines.push(Line::default());
        lines.push(menu::keys_line(
            inner,
            &[
                (Hint::Char('c'), "comment"),
                (Hint::Char('f'), "follow-up"),
                (Hint::Char('d'), "drop"),
                (Hint::Esc, "Cancel"),
            ],
        ));
        let right = format!("{} · {}", self.finding_id, self.location);
        let _ = box_room.draw(buffer, "Change finding tag", &right, &lines);
    }
}

#[must_use]
pub const fn tag_color(tag: FindingTag) -> Color {
    match tag {
        FindingTag::Comment => moonlight::GREEN,
        FindingTag::FollowUp => moonlight::YELLOW,
        FindingTag::Drop => moonlight::MUTE,
    }
}

#[must_use]
pub fn wrap_box_text(text: &str, cols_max: usize) -> Vec<String> {
    if cols_max == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let cleaned = sanitize_display(raw_line);
        if cleaned.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_cols = 0usize;
        for word in cleaned.split_inclusive(' ') {
            let trimmed_word = word.trim_end_matches(' ');
            let trimmed_width = trimmed_word.width();
            let word_width = word.width();
            if current_cols > 0 && current_cols + trimmed_width > cols_max {
                out.push(current.trim_end().to_owned());
                current.clear();
                current_cols = 0;
            }
            if word_width <= cols_max {
                current.push_str(word);
                current_cols += word_width;
            } else if trimmed_width <= cols_max {
                current.push_str(trimmed_word);
                out.push(current.trim_end().to_owned());
                current.clear();
                current_cols = 0;
            } else {
                for ch in word.chars() {
                    if current_cols == 0 && ch == ' ' {
                        continue;
                    }
                    let ch_width = ch.width().unwrap_or(0);
                    if current_cols > 0 && current_cols + ch_width > cols_max {
                        out.push(current.trim_end().to_owned());
                        current.clear();
                        current_cols = 0;
                        if ch == ' ' {
                            continue;
                        }
                    }
                    current.push(ch);
                    current_cols += ch_width;
                }
            }
        }
        if !current.is_empty() || out.is_empty() {
            out.push(current.trim_end().to_owned());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use lune_domain::reviews::{DiffSide, FindingSkill, ReviewPath};

    use super::*;

    fn sample_finding(body: Option<&str>) -> ReviewFinding {
        ReviewFinding {
            id: FindingId::parse("f1").unwrap(),
            tag: FindingTag::Comment,
            skill: FindingSkill::ThermoNuclear,
            path: ReviewPath::parse("src/lib.rs").unwrap(),
            line: NonZeroU32::new(10).unwrap(),
            start_line: None,
            side: DiffSide::Right,
            summary: "check bounds".to_owned(),
            body: body.map(str::to_owned),
            skipped: false,
            edited: false,
            posted_url: None,
        }
    }

    #[test]
    fn wrap_box_text_does_not_emit_blank_line_for_exact_width_words() {
        assert_eq!(wrap_box_text("hello world", 5), vec!["hello", "world"]);
        assert_eq!(wrap_box_text("hello world", 6), vec!["hello", "world"]);
        assert_eq!(wrap_box_text("abcdefg", 3), vec!["abc", "def", "g"]);
        assert_eq!(wrap_box_text("", 10), vec![""]);
        assert_eq!(wrap_box_text("abc", 0), Vec::<String>::new());
    }

    #[test]
    fn draft_editor_paste_bounds_large_control_input_and_sanitizes_cursor_glyph() {
        let finding = sample_finding(Some("hi\x1bthere\r\nnext"));
        let mut editor = DraftEditor::new(&finding, FindingTag::Comment, false);
        assert_eq!(editor.text, "hithere\nnext");

        let (lines, row) = wrap_editable_lines("a\x1bb", 1, 20);
        assert_eq!(row, 0);
        let rendered: String = lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(!rendered.contains('\x1b'));

        let huge_control = "\x07".repeat(PASTE_SCAN_BYTES_MAX + 128);
        assert!(!editor.paste(&huge_control));
        assert!(editor.error.is_some());
    }

    #[test]
    fn load_review_dir_surfaces_unreadable_findings_markdown_instead_of_swallowing() {
        let dir = tempfile::tempdir().unwrap();
        let head = GitOid::parse(&"1".repeat(40)).unwrap();
        let report = ReviewReport {
            head_sha: head.clone(),
            summary: None,
            findings: vec![sample_finding(Some("draft"))],
        };
        save_review_dir(dir.path(), &report, Some("Original summary.")).unwrap();

        std::fs::write(dir.path().join(FINDINGS_FILE), [0xff, 0xfe, 0xfd]).unwrap();
        assert!(matches!(
            load_review_dir(dir.path(), &head),
            LoadOutcome::Failed { .. }
        ));
    }
}

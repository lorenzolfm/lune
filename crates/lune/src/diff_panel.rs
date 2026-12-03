use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TryRecvError, TrySendError};
use std::thread;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::patch::{Block, FileBody, FileChange, FilePatch, FilePath, Hunk, Patch};
use lune_domain::projects::WorktreeId;
use luned::log;
use notify::{EventKind, RecursiveMode, Watcher as _};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::actions::DIFF_PANEL;
use crate::host::{Event, ToLoop};
use crate::machines::Machine;
use crate::moonlight;
use crate::review::LoadedDiff;
use crate::sidebar::ACCENT;

pub const PANEL_WIDTH_MAX: u16 = 96;

const WATCH_DIRS_MAX: usize = 512;
const WATCH_QUEUE_MAX: usize = 64;

const SKIP_DIRS: [&str; 9] = [
    ".git",
    "target",
    "node_modules",
    ".direnv",
    "build",
    "dist",
    ".next",
    ".cache",
    "vendor",
];

const ADD_BG: Color = Color::Rgb(0x21, 0x33, 0x2e);
const DEL_BG: Color = Color::Rgb(0x36, 0x22, 0x30);
const CURSOR_BG: Color = Color::Rgb(0x2b, 0x29, 0x40);
const HEADER_BG: Color = Color::Rgb(0x23, 0x24, 0x34);

const _: () = assert!(PANEL_WIDTH_MAX >= 20);
const _: () = assert!(WATCH_DIRS_MAX > 0);
const _: () = assert!(WATCH_QUEUE_MAX > 0);

#[must_use]
pub fn panel_width(right_width: u16) -> u16 {
    if right_width < 2 {
        return 0;
    }
    (right_width / 2).min(PANEL_WIDTH_MAX).min(right_width - 1)
}

#[must_use]
pub fn split_right(right: Rect, open: bool) -> (Rect, Rect) {
    let empty = Rect::new(right.right(), right.y, 0, right.height);
    if !open {
        return (right, empty);
    }
    let width = panel_width(right.width);
    if width == 0 {
        return (right, empty);
    }
    let views_width = right.width - width;
    let views = Rect::new(right.x, right.y, views_width, right.height);
    let panel = Rect::new(views.right(), right.y, width, right.height);
    assert_eq!(views.width + panel.width, right.width);
    assert_eq!(views.height, right.height);
    assert_eq!(panel.height, right.height);
    (views, panel)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffPanelAction {
    None,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineKind {
    Context,
    Deleted,
    Added,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelRow {
    FileHeader {
        file_idx: usize,
    },
    HunkHeader {
        file_idx: usize,
        hunk_idx: usize,
    },
    Context {
        file_idx: usize,
        hunk_idx: usize,
        block_idx: usize,
        line_idx: usize,
    },
    Deleted {
        file_idx: usize,
        hunk_idx: usize,
        block_idx: usize,
        line_idx: usize,
    },
    Added {
        file_idx: usize,
        hunk_idx: usize,
        block_idx: usize,
        line_idx: usize,
    },
    Notice {
        file_idx: usize,
    },
}

impl PanelRow {
    const fn file_idx(self) -> usize {
        match self {
            PanelRow::FileHeader { file_idx }
            | PanelRow::HunkHeader { file_idx, .. }
            | PanelRow::Context { file_idx, .. }
            | PanelRow::Deleted { file_idx, .. }
            | PanelRow::Added { file_idx, .. }
            | PanelRow::Notice { file_idx } => file_idx,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RowAnchor {
    File(FilePath),
    FileNotice(FilePath),
    Hunk {
        path: FilePath,
        old_start: u32,
        new_start: u32,
    },
    Line {
        path: FilePath,
        kind: LineKind,
        old_line: Option<u32>,
        new_line: Option<u32>,
    },
}

#[derive(Debug)]
struct LoadedState {
    diff: Arc<LoadedDiff>,
    revision: NonZeroU64,
    stale: Option<String>,
    folded: BTreeSet<FilePath>,
    rows: Vec<PanelRow>,
    cursor: usize,
    scroll: usize,
}

impl LoadedState {
    fn new(diff: Arc<LoadedDiff>, revision: NonZeroU64) -> LoadedState {
        let folded = BTreeSet::new();
        let rows = build_rows(diff.patch(), &folded);
        LoadedState {
            diff,
            revision,
            stale: None,
            folded,
            rows,
            cursor: 0,
            scroll: 0,
        }
    }

    fn reload(&mut self, diff: Arc<LoadedDiff>, revision: NonZeroU64) {
        let anchor = self.cursor_anchor();
        let old_cursor = self.cursor;
        let offset = self.cursor.saturating_sub(self.scroll);
        let present: BTreeSet<&FilePath> = diff.patch().files.iter().map(FilePatch::path).collect();
        self.folded.retain(|path| present.contains(path));
        self.diff = diff;
        self.revision = revision;
        self.stale = None;
        self.rows = build_rows(self.diff.patch(), &self.folded);
        if self.rows.is_empty() {
            self.cursor = 0;
            self.scroll = 0;
            return;
        }
        let next = anchor
            .as_ref()
            .and_then(|saved| resolve_anchor(saved, self.diff.patch(), &self.rows))
            .unwrap_or_else(|| old_cursor.min(self.rows.len() - 1));
        self.cursor = next.min(self.rows.len() - 1);
        self.scroll = self.cursor.saturating_sub(offset).min(self.cursor);
    }

    fn cursor_anchor(&self) -> Option<RowAnchor> {
        let row = *self.rows.get(self.cursor)?;
        row_anchor(row, self.diff.patch())
    }

    fn move_by(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.cursor = 0;
            return;
        }
        let last = self.rows.len() - 1;
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    fn toggle_fold_at_cursor(&mut self) {
        let Some(&row) = self.rows.get(self.cursor) else {
            return;
        };
        let file_idx = row.file_idx();
        let Some(file) = self.diff.patch().files.get(file_idx) else {
            return;
        };
        let path = file.path().clone();
        let on_header = matches!(row, PanelRow::FileHeader { .. });
        if on_header {
            if !self.folded.remove(&path) {
                self.folded.insert(path.clone());
            }
        } else {
            self.folded.insert(path.clone());
        }
        let offset = self.cursor.saturating_sub(self.scroll);
        self.rows = build_rows(self.diff.patch(), &self.folded);
        if let Some(header_row) = self.rows.iter().position(
            |entry| matches!(entry, PanelRow::FileHeader { file_idx: idx } if *idx == file_idx),
        ) {
            self.cursor = header_row;
            if on_header {
                self.scroll = self.cursor.saturating_sub(offset).min(self.cursor);
            } else {
                self.scroll = self.scroll.min(self.cursor);
            }
        } else if !self.rows.is_empty() {
            self.cursor = self.cursor.min(self.rows.len() - 1);
            self.scroll = self.scroll.min(self.cursor);
        } else {
            self.cursor = 0;
            self.scroll = 0;
        }
    }

    fn jump_file(&mut self, forward: bool) {
        let Some(&row) = self.rows.get(self.cursor) else {
            return;
        };
        let current = row.file_idx();
        let files = self.diff.patch().files.len();
        if files == 0 {
            return;
        }
        let target = if forward {
            if current + 1 < files {
                current + 1
            } else {
                return;
            }
        } else if current > 0 {
            current - 1
        } else {
            0
        };
        if let Some(index) = self.rows.iter().position(
            |entry| matches!(entry, PanelRow::FileHeader { file_idx } if *file_idx == target),
        ) {
            self.cursor = index;
        }
    }

    fn keep_visible(&mut self, body_height: usize, body_width: usize) {
        if self.rows.is_empty() || body_height == 0 {
            self.scroll = 0;
            return;
        }
        self.cursor = self.cursor.min(self.rows.len() - 1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
            return;
        }
        let mut used = 0usize;
        for row_idx in self.scroll..=self.cursor {
            used = used.saturating_add(row_visual_height(
                self.rows[row_idx],
                self.diff.patch(),
                &self.folded,
                body_width,
            ));
        }
        while used > body_height && self.scroll < self.cursor {
            let dropped = row_visual_height(
                self.rows[self.scroll],
                self.diff.patch(),
                &self.folded,
                body_width,
            );
            used = used.saturating_sub(dropped);
            self.scroll += 1;
        }
    }
}

#[derive(Debug)]
enum PanelState {
    Loading,
    Failed { why: String, revision: NonZeroU64 },
    Loaded(LoadedState),
}

#[derive(Debug)]
pub struct DiffPanel {
    label: String,
    state: PanelState,
    last_area: Rect,
    visible_rows: Vec<usize>,
}

impl DiffPanel {
    #[must_use]
    pub fn loading(label: String) -> DiffPanel {
        DiffPanel {
            label,
            state: PanelState::Loading,
            last_area: Rect::default(),
            visible_rows: Vec::new(),
        }
    }

    #[must_use]
    pub fn loaded(
        &mut self,
        response: Result<Arc<LoadedDiff>, String>,
        revision: NonZeroU64,
    ) -> bool {
        let current_revision = match &self.state {
            PanelState::Loading => None,
            PanelState::Failed { revision, .. } => Some(*revision),
            PanelState::Loaded(loaded) => Some(loaded.revision),
        };
        if current_revision.is_some_and(|current| revision < current) {
            return false;
        }
        match response {
            Ok(diff) => match &mut self.state {
                PanelState::Loaded(loaded) => loaded.reload(diff, revision),
                PanelState::Loading | PanelState::Failed { .. } => {
                    self.state = PanelState::Loaded(LoadedState::new(diff, revision));
                }
            },
            Err(why) => match &mut self.state {
                PanelState::Loaded(loaded) => {
                    loaded.revision = revision;
                    loaded.stale = Some(why);
                }
                PanelState::Loading | PanelState::Failed { .. } => {
                    self.state = PanelState::Failed { why, revision };
                }
            },
        }
        self.keep_visible();
        true
    }

    pub fn resize(&mut self, area: Rect) {
        self.last_area = area;
        self.keep_visible();
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent) -> DiffPanelAction {
        if key.kind == KeyEventKind::Release {
            return DiffPanelAction::None;
        }
        let bare = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if (bare && key.code == KeyCode::Esc)
            || ((bare || shift) && key.code == KeyCode::Char(DIFF_PANEL))
        {
            return DiffPanelAction::Close;
        }
        let body = body_rect(inner_rect(self.last_area));
        let page = isize::try_from(usize::from(body.height).max(1)).unwrap_or(1);
        let half = (page + 1) / 2;
        let PanelState::Loaded(loaded) = &mut self.state else {
            return DiffPanelAction::None;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down if bare => loaded.move_by(1),
            KeyCode::Char('k') | KeyCode::Up if bare => loaded.move_by(-1),
            KeyCode::Enter if bare => loaded.toggle_fold_at_cursor(),
            KeyCode::Char('n') if bare => loaded.jump_file(true),
            KeyCode::Char('N') if shift || bare => loaded.jump_file(false),
            KeyCode::PageDown if bare => loaded.move_by(page),
            KeyCode::PageUp if bare => loaded.move_by(-page),
            KeyCode::Char('d') if ctrl => loaded.move_by(half),
            KeyCode::Char('u') if ctrl => loaded.move_by(-half),
            KeyCode::Char('g') | KeyCode::Home if bare => loaded.cursor = 0,
            KeyCode::Char('G') if shift || bare => {
                loaded.cursor = loaded.rows.len().saturating_sub(1);
            }
            KeyCode::End if bare => {
                loaded.cursor = loaded.rows.len().saturating_sub(1);
            }
            _ => {}
        }
        self.keep_visible();
        DiffPanelAction::None
    }

    pub fn mouse(&mut self, mouse: MouseEvent, at: Position) {
        let area = self.last_area;
        if area.is_empty() || !area.contains(at) {
            return;
        }
        let inner = inner_rect(area);
        let body = body_rect(inner);
        let PanelState::Loaded(loaded) = &mut self.state else {
            return;
        };
        match mouse.kind {
            MouseEventKind::ScrollDown => loaded.move_by(3),
            MouseEventKind::ScrollUp => loaded.move_by(-3),
            MouseEventKind::Down(MouseButton::Left) if body.contains(at) => {
                let offset = usize::from(at.y - body.y);
                if let Some(&row_idx) = self.visible_rows.get(offset)
                    && row_idx < loaded.rows.len()
                {
                    let already_selected = loaded.cursor == row_idx;
                    loaded.cursor = row_idx;
                    if already_selected
                        && matches!(loaded.rows[row_idx], PanelRow::FileHeader { .. })
                    {
                        loaded.toggle_fold_at_cursor();
                    }
                }
            }
            _ => {}
        }
        self.keep_visible();
    }

    pub fn draw(&mut self, buffer: &mut Buffer, area: Rect) {
        self.last_area = area;
        self.visible_rows.clear();
        if area.is_empty() {
            return;
        }
        let border_style = Style::new().fg(ACCENT);
        for y in area.top()..area.bottom() {
            buffer.set_string(area.x, y, "│", border_style);
        }
        let inner = inner_rect(area);
        if inner.is_empty() {
            return;
        }
        for y in inner.top()..inner.bottom() {
            fill_row(buffer, Rect::new(inner.x, y, inner.width, 1), Style::new());
        }
        let header = Rect::new(inner.x, inner.y, inner.width, 1);
        let has_footer = inner.height >= 2;
        let footer = if has_footer {
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1)
        } else {
            Rect::default()
        };
        let body = body_rect(inner);
        match &mut self.state {
            PanelState::Loading => {
                draw_loading_header(buffer, header, &self.label);
                if !body.is_empty() {
                    draw_message(buffer, body, "reading changes…", moonlight::MUTE);
                }
            }
            PanelState::Failed { why, .. } => {
                draw_failed_header(buffer, header, &self.label);
                if !body.is_empty() {
                    draw_message(buffer, body, why, moonlight::RED);
                }
            }
            PanelState::Loaded(loaded) => {
                let width = usize::from(body.width);
                let height = usize::from(body.height);
                loaded.keep_visible(height, width);
                draw_loaded_header(
                    buffer,
                    header,
                    &self.label,
                    &loaded.diff,
                    loaded.stale.as_deref(),
                );
                if !body.is_empty() {
                    if loaded.diff.patch().files.is_empty() {
                        draw_empty_diff(buffer, body, &loaded.diff);
                    } else {
                        draw_rows(buffer, body, loaded, &mut self.visible_rows);
                    }
                }
            }
        }
        if has_footer {
            draw_footer(buffer, footer);
        }
    }

    fn keep_visible(&mut self) {
        let body = body_rect(inner_rect(self.last_area));
        if let PanelState::Loaded(loaded) = &mut self.state {
            loaded.keep_visible(usize::from(body.height), usize::from(body.width));
        }
    }

    #[cfg(test)]
    pub(crate) fn cursor_location(&self) -> Option<(String, Option<u32>, Option<u32>)> {
        let PanelState::Loaded(loaded) = &self.state else {
            return None;
        };
        let row = *loaded.rows.get(loaded.cursor)?;
        let diff_patch = loaded.diff.patch();
        let file = diff_patch.files.get(row.file_idx())?;
        let file_path = file.path().as_str().to_owned();
        match row {
            PanelRow::Context {
                hunk_idx,
                block_idx,
                line_idx,
                ..
            } => {
                let line = context_line(file, hunk_idx, block_idx, line_idx)?;
                Some((file_path, Some(line.old_line), Some(line.new_line)))
            }
            PanelRow::Deleted {
                hunk_idx,
                block_idx,
                line_idx,
                ..
            } => {
                let line = deleted_line(file, hunk_idx, block_idx, line_idx)?;
                Some((file_path, Some(line.line), None))
            }
            PanelRow::Added {
                hunk_idx,
                block_idx,
                line_idx,
                ..
            } => {
                let line = added_line(file, hunk_idx, block_idx, line_idx)?;
                Some((file_path, None, Some(line.line)))
            }
            PanelRow::FileHeader { .. } | PanelRow::HunkHeader { .. } | PanelRow::Notice { .. } => {
                Some((file_path, None, None))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_folded(&self, path: &str) -> bool {
        let PanelState::Loaded(loaded) = &self.state else {
            return false;
        };
        loaded.folded.iter().any(|entry| entry.as_str() == path)
    }

    #[cfg(test)]
    pub(crate) fn row_count(&self) -> usize {
        match &self.state {
            PanelState::Loaded(loaded) => loaded.rows.len(),
            PanelState::Loading | PanelState::Failed { .. } => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn cursor(&self) -> usize {
        match &self.state {
            PanelState::Loaded(loaded) => loaded.cursor,
            PanelState::Loading | PanelState::Failed { .. } => 0,
        }
    }
}

fn inner_rect(area: Rect) -> Rect {
    if area.width <= 1 {
        return Rect::default();
    }
    Rect::new(area.x + 1, area.y, area.width - 1, area.height)
}

fn body_rect(inner: Rect) -> Rect {
    if inner.height <= 2 || inner.width == 0 {
        return Rect::default();
    }
    Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 2)
}

fn build_rows(patch: &Patch, folded: &BTreeSet<FilePath>) -> Vec<PanelRow> {
    let mut rows = Vec::new();
    for (file_idx, file) in patch.files.iter().enumerate() {
        rows.push(PanelRow::FileHeader { file_idx });
        if folded.contains(file.path()) {
            continue;
        }
        match &file.body {
            FileBody::Binary => rows.push(PanelRow::Notice { file_idx }),
            FileBody::Text(hunks) if hunks.is_empty() => rows.push(PanelRow::Notice { file_idx }),
            FileBody::Text(hunks) => {
                for (hunk_idx, hunk) in hunks.iter().enumerate() {
                    rows.push(PanelRow::HunkHeader { file_idx, hunk_idx });
                    for (block_idx, block) in hunk.blocks.iter().enumerate() {
                        match block {
                            Block::Context(lines) => {
                                for line_idx in 0..lines.len() {
                                    rows.push(PanelRow::Context {
                                        file_idx,
                                        hunk_idx,
                                        block_idx,
                                        line_idx,
                                    });
                                }
                            }
                            Block::Changed(changed) => {
                                for line_idx in 0..changed.deleted().len() {
                                    rows.push(PanelRow::Deleted {
                                        file_idx,
                                        hunk_idx,
                                        block_idx,
                                        line_idx,
                                    });
                                }
                                for line_idx in 0..changed.added().len() {
                                    rows.push(PanelRow::Added {
                                        file_idx,
                                        hunk_idx,
                                        block_idx,
                                        line_idx,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    rows
}

fn context_line(
    file: &FilePatch,
    hunk_idx: usize,
    block_idx: usize,
    line_idx: usize,
) -> Option<&lune_diff::patch::ContextLine> {
    let hunk = file.hunks().get(hunk_idx)?;
    let Block::Context(lines) = hunk.blocks.get(block_idx)? else {
        return None;
    };
    lines.get(line_idx)
}

fn deleted_line(
    file: &FilePatch,
    hunk_idx: usize,
    block_idx: usize,
    line_idx: usize,
) -> Option<&lune_diff::patch::ChangedLine> {
    let hunk = file.hunks().get(hunk_idx)?;
    let Block::Changed(changed) = hunk.blocks.get(block_idx)? else {
        return None;
    };
    changed.deleted().get(line_idx)
}

fn added_line(
    file: &FilePatch,
    hunk_idx: usize,
    block_idx: usize,
    line_idx: usize,
) -> Option<&lune_diff::patch::ChangedLine> {
    let hunk = file.hunks().get(hunk_idx)?;
    let Block::Changed(changed) = hunk.blocks.get(block_idx)? else {
        return None;
    };
    changed.added().get(line_idx)
}

fn row_anchor(row: PanelRow, patch: &Patch) -> Option<RowAnchor> {
    let file = patch.files.get(row.file_idx())?;
    let file_path = file.path().clone();
    match row {
        PanelRow::FileHeader { .. } => Some(RowAnchor::File(file_path)),
        PanelRow::Notice { .. } => Some(RowAnchor::FileNotice(file_path)),
        PanelRow::HunkHeader { hunk_idx, .. } => {
            let hunk = file.hunks().get(hunk_idx)?;
            Some(RowAnchor::Hunk {
                path: file_path,
                old_start: hunk.old_start,
                new_start: hunk.new_start,
            })
        }
        PanelRow::Context {
            hunk_idx,
            block_idx,
            line_idx,
            ..
        } => {
            let line = context_line(file, hunk_idx, block_idx, line_idx)?;
            Some(RowAnchor::Line {
                path: file_path,
                kind: LineKind::Context,
                old_line: Some(line.old_line),
                new_line: Some(line.new_line),
            })
        }
        PanelRow::Deleted {
            hunk_idx,
            block_idx,
            line_idx,
            ..
        } => {
            let line = deleted_line(file, hunk_idx, block_idx, line_idx)?;
            Some(RowAnchor::Line {
                path: file_path,
                kind: LineKind::Deleted,
                old_line: Some(line.line),
                new_line: None,
            })
        }
        PanelRow::Added {
            hunk_idx,
            block_idx,
            line_idx,
            ..
        } => {
            let line = added_line(file, hunk_idx, block_idx, line_idx)?;
            Some(RowAnchor::Line {
                path: file_path,
                kind: LineKind::Added,
                old_line: None,
                new_line: Some(line.line),
            })
        }
    }
}

fn resolve_anchor(anchor: &RowAnchor, patch: &Patch, rows: &[PanelRow]) -> Option<usize> {
    let anchor_path = match anchor {
        RowAnchor::File(file_path)
        | RowAnchor::FileNotice(file_path)
        | RowAnchor::Hunk {
            path: file_path, ..
        }
        | RowAnchor::Line {
            path: file_path, ..
        } => file_path,
    };
    let file_idx = patch
        .files
        .iter()
        .position(|file| file.path() == anchor_path)?;
    let file = &patch.files[file_idx];
    let file_header = rows
        .iter()
        .position(|row| matches!(row, PanelRow::FileHeader { file_idx: idx } if *idx == file_idx));
    match anchor {
        RowAnchor::File(_) => file_header,
        RowAnchor::FileNotice(_) => rows
            .iter()
            .position(|row| matches!(row, PanelRow::Notice { file_idx: idx } if *idx == file_idx))
            .or(file_header),
        RowAnchor::Hunk {
            old_start,
            new_start,
            ..
        } => {
            let exact = rows.iter().position(|row| {
                let PanelRow::HunkHeader {
                    file_idx: idx,
                    hunk_idx,
                } = *row
                else {
                    return false;
                };
                idx == file_idx
                    && file.hunks().get(hunk_idx).is_some_and(|hunk| {
                        hunk.old_start == *old_start && hunk.new_start == *new_start
                    })
            });
            exact
                .or_else(|| {
                    rows.iter()
                        .enumerate()
                        .filter_map(|(pos, row)| {
                            let PanelRow::HunkHeader {
                                file_idx: idx,
                                hunk_idx,
                            } = *row
                            else {
                                return None;
                            };
                            if idx != file_idx {
                                return None;
                            }
                            let hunk = file.hunks().get(hunk_idx)?;
                            Some((hunk.new_start.abs_diff(*new_start), pos))
                        })
                        .min_by_key(|&(distance, _)| distance)
                        .map(|(_, pos)| pos)
                })
                .or(file_header)
        }
        RowAnchor::Line {
            kind,
            old_line,
            new_line,
            ..
        } => resolve_line_anchor(file_idx, file, *kind, *old_line, *new_line, rows).or(file_header),
    }
}

fn resolve_line_anchor(
    file_idx: usize,
    file: &FilePatch,
    kind: LineKind,
    old_line: Option<u32>,
    new_line: Option<u32>,
    rows: &[PanelRow],
) -> Option<usize> {
    let mut best_same_line: Option<usize> = None;
    let mut nearest: Option<(u32, usize)> = None;
    for (pos, &row) in rows.iter().enumerate() {
        if row.file_idx() != file_idx {
            continue;
        }
        let (row_kind, row_old, row_new) = match row {
            PanelRow::Context {
                hunk_idx,
                block_idx,
                line_idx,
                ..
            } => {
                let Some(line) = context_line(file, hunk_idx, block_idx, line_idx) else {
                    continue;
                };
                (LineKind::Context, Some(line.old_line), Some(line.new_line))
            }
            PanelRow::Deleted {
                hunk_idx,
                block_idx,
                line_idx,
                ..
            } => {
                let Some(line) = deleted_line(file, hunk_idx, block_idx, line_idx) else {
                    continue;
                };
                (LineKind::Deleted, Some(line.line), None)
            }
            PanelRow::Added {
                hunk_idx,
                block_idx,
                line_idx,
                ..
            } => {
                let Some(line) = added_line(file, hunk_idx, block_idx, line_idx) else {
                    continue;
                };
                (LineKind::Added, None, Some(line.line))
            }
            PanelRow::FileHeader { .. } | PanelRow::HunkHeader { .. } | PanelRow::Notice { .. } => {
                continue;
            }
        };
        let same_new = new_line.is_some() && new_line == row_new;
        let same_old = old_line.is_some() && old_line == row_old;
        if row_kind == kind && (same_new || same_old) {
            return Some(pos);
        }
        if (same_new || same_old) && best_same_line.is_none() {
            best_same_line = Some(pos);
        }
        let distance = match (new_line, row_new, old_line, row_old) {
            (Some(a), Some(b), _, _) | (_, _, Some(a), Some(b)) => Some(a.abs_diff(b)),
            _ => None,
        };
        if let Some(dist) = distance
            && nearest.is_none_or(|(best, _)| dist < best)
        {
            nearest = Some((dist, pos));
        }
    }
    best_same_line.or_else(|| nearest.map(|(_, pos)| pos))
}

fn row_visual_height(
    row: PanelRow,
    patch: &Patch,
    folded: &BTreeSet<FilePath>,
    width: usize,
) -> usize {
    let PanelRow::FileHeader { file_idx } = row else {
        return 1;
    };
    let Some(file) = patch.files.get(file_idx) else {
        return 1;
    };
    file_header_lines(file, folded.contains(file.path()), width)
        .len()
        .max(1)
}

fn fill_row(buffer: &mut Buffer, area: Rect, style: Style) {
    for x in area.left()..area.right() {
        if let Some(cell) = buffer.cell_mut((x, area.y)) {
            cell.set_symbol(" ");
            cell.set_style(style);
        }
    }
}

fn draw_loading_header(buffer: &mut Buffer, area: Rect, label: &str) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let full = format!(" diff: {label} · loading…");
    let medium = format!(" diff: {label}");
    let narrow = format!(" {label}");
    let text = if full.width() <= width {
        full
    } else if medium.width() <= width {
        medium
    } else if narrow.width() <= width {
        narrow
    } else {
        label.to_owned()
    };
    buffer.set_stringn(
        area.x,
        area.y,
        &text,
        width,
        Style::new().fg(moonlight::MUTE).bg(bg),
    );
}

fn draw_failed_header(buffer: &mut Buffer, area: Rect, label: &str) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let full = format!(" diff: {label} · failed");
    let medium = format!(" diff: {label}");
    let narrow = format!(" {label}");
    let text = if full.width() <= width {
        full
    } else if medium.width() <= width {
        medium
    } else if narrow.width() <= width {
        narrow
    } else {
        label.to_owned()
    };
    buffer.set_stringn(
        area.x,
        area.y,
        &text,
        width,
        Style::new().fg(moonlight::RED).bg(bg),
    );
}

fn draw_loaded_header(
    buffer: &mut Buffer,
    area: Rect,
    label: &str,
    diff: &LoadedDiff,
    stale: Option<&str>,
) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let patch = diff.patch();
    let title = if label.is_empty() {
        diff.head().as_str()
    } else {
        label
    };
    let stats_text = if patch.added > 0 || patch.deleted > 0 {
        Some((format!("+{}", patch.added), format!("-{}", patch.deleted)))
    } else {
        None
    };
    let files_word = if patch.files.len() == 1 {
        "file"
    } else {
        "files"
    };
    let count_text = format!(" · {} {files_word}", patch.files.len());
    let extra_tag = if stale.is_some() {
        Some((" · stale", moonlight::RED))
    } else if patch.truncated {
        Some((" · truncated", moonlight::YELLOW))
    } else {
        None
    };

    let prefix_len = " diff: ".width();
    let title_len = title.width();
    let stats_len = stats_text
        .as_ref()
        .map_or(0, |(a, d)| 2 + a.width() + 1 + d.width());
    let count_len = count_text.width();
    let extra_len = extra_tag.map_or(0, |(tag, _)| tag.width());

    let (show_prefix, show_stats, show_count, show_extra) =
        if prefix_len + title_len + stats_len + count_len + extra_len <= width {
            (true, stats_text.is_some(), true, extra_tag.is_some())
        } else if prefix_len + title_len + stats_len + extra_len <= width {
            (true, stats_text.is_some(), false, extra_tag.is_some())
        } else if prefix_len + title_len + stats_len <= width {
            (true, stats_text.is_some(), false, false)
        } else if prefix_len + title_len <= width {
            (true, false, false, false)
        } else {
            (false, false, false, false)
        };

    let mut spans = Vec::new();
    if show_prefix {
        spans.push(Span::styled(
            " diff: ",
            Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
        ));
    } else if title_len < width {
        spans.push(Span::styled(" ", Style::new().bg(bg)));
    }
    spans.push(Span::styled(
        title.to_owned(),
        Style::new()
            .fg(moonlight::TEXT)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    ));
    if show_stats && let Some((added, deleted)) = stats_text {
        spans.push(Span::styled("  ", Style::new().bg(bg)));
        spans.push(Span::styled(
            added,
            Style::new()
                .fg(moonlight::GREEN)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" ", Style::new().bg(bg)));
        spans.push(Span::styled(
            deleted,
            Style::new()
                .fg(moonlight::RED)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if show_count {
        spans.push(Span::styled(
            count_text,
            Style::new().fg(moonlight::MUTE).bg(bg),
        ));
    }
    if show_extra && let Some((tag, color)) = extra_tag {
        spans.push(Span::styled(tag, Style::new().fg(color).bg(bg)));
    }
    buffer.set_line(area.x, area.y, &Line::from(spans), area.width);
}

fn draw_footer(buffer: &mut Buffer, area: Rect) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let tiers = [
        " j/k move · Enter fold · n/N file · D/Esc close",
        " j/k · Enter fold · n/N file · Esc close",
        " j/k · n/N · Esc",
        " Esc",
    ];
    let text = tiers
        .into_iter()
        .find(|tier| tier.width() <= width)
        .unwrap_or("Esc");
    buffer.set_stringn(
        area.x,
        area.y,
        text,
        width,
        Style::new().fg(moonlight::MUTE).bg(bg),
    );
}

fn draw_message(buffer: &mut Buffer, body: Rect, text: &str, fg: Color) {
    let width = usize::from(body.width).saturating_sub(2).max(1);
    let style = Style::new().fg(fg);
    for (offset, line) in wrap_text(text, width).into_iter().enumerate() {
        let Ok(offset_u16) = u16::try_from(offset) else {
            break;
        };
        let y = body.y.saturating_add(1).saturating_add(offset_u16);
        if y >= body.bottom() {
            break;
        }
        let x = body.x.saturating_add(1).min(body.right());
        let avail = usize::from(body.right().saturating_sub(x));
        buffer.set_stringn(x, y, &line, avail, style);
    }
}

fn draw_empty_diff(buffer: &mut Buffer, body: Rect, diff: &LoadedDiff) {
    let width = usize::from(body.width).saturating_sub(2);
    let full = format!("No changes between {} and {}.", diff.base(), diff.head());
    let text = if full.width() <= width {
        full
    } else {
        "No changes.".to_owned()
    };
    draw_message(buffer, body, &text, moonlight::MUTE);
}

fn draw_rows(buffer: &mut Buffer, body: Rect, loaded: &LoadedState, visible_rows: &mut Vec<usize>) {
    let width = usize::from(body.width);
    let patch = loaded.diff.patch();
    let mut y = body.top();
    for (row_idx, &row) in loaded.rows.iter().enumerate().skip(loaded.scroll) {
        if y >= body.bottom() {
            break;
        }
        let active = row_idx == loaded.cursor;
        match row {
            PanelRow::FileHeader { file_idx } => {
                let Some(file) = patch.files.get(file_idx) else {
                    continue;
                };
                let folded = loaded.folded.contains(file.path());
                let lines = file_header_lines(file, folded, width);
                let bg = if active { CURSOR_BG } else { HEADER_BG };
                for line in lines {
                    if y >= body.bottom() {
                        break;
                    }
                    fill_row(
                        buffer,
                        Rect::new(body.x, y, body.width, 1),
                        Style::new().bg(bg),
                    );
                    let styled = rebackground_line(line, bg);
                    buffer.set_line(body.x, y, &styled, body.width);
                    visible_rows.push(row_idx);
                    y += 1;
                }
            }
            PanelRow::HunkHeader { file_idx, hunk_idx } => {
                let Some(hunk) = patch
                    .files
                    .get(file_idx)
                    .and_then(|file| file.hunks().get(hunk_idx))
                else {
                    continue;
                };
                let bg = if active { CURSOR_BG } else { Color::Reset };
                fill_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Style::new().bg(bg),
                );
                let text = format_hunk_header(hunk, width);
                let style = Style::new().fg(moonlight::CYAN).bg(bg);
                buffer.set_stringn(body.x, y, &text, width, style);
                visible_rows.push(row_idx);
                y += 1;
            }
            PanelRow::Context {
                file_idx,
                hunk_idx,
                block_idx,
                line_idx,
            } => {
                let Some(file) = patch.files.get(file_idx) else {
                    continue;
                };
                let Some(line) = context_line(file, hunk_idx, block_idx, line_idx) else {
                    continue;
                };
                let bg = if active { CURSOR_BG } else { Color::Reset };
                draw_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Some(line.new_line),
                    ' ',
                    &line.text,
                    moonlight::TEXT,
                    moonlight::MUTE,
                    bg,
                );
                visible_rows.push(row_idx);
                y += 1;
            }
            PanelRow::Deleted {
                file_idx,
                hunk_idx,
                block_idx,
                line_idx,
            } => {
                let Some(file) = patch.files.get(file_idx) else {
                    continue;
                };
                let Some(line) = deleted_line(file, hunk_idx, block_idx, line_idx) else {
                    continue;
                };
                let bg = if active { CURSOR_BG } else { DEL_BG };
                draw_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Some(line.line),
                    '-',
                    &line.text,
                    moonlight::RED,
                    moonlight::RED,
                    bg,
                );
                visible_rows.push(row_idx);
                y += 1;
            }
            PanelRow::Added {
                file_idx,
                hunk_idx,
                block_idx,
                line_idx,
            } => {
                let Some(file) = patch.files.get(file_idx) else {
                    continue;
                };
                let Some(line) = added_line(file, hunk_idx, block_idx, line_idx) else {
                    continue;
                };
                let bg = if active { CURSOR_BG } else { ADD_BG };
                draw_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Some(line.line),
                    '+',
                    &line.text,
                    moonlight::GREEN,
                    moonlight::GREEN,
                    bg,
                );
                visible_rows.push(row_idx);
                y += 1;
            }
            PanelRow::Notice { file_idx } => {
                let Some(file) = patch.files.get(file_idx) else {
                    continue;
                };
                let bg = if active { CURSOR_BG } else { Color::Reset };
                fill_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Style::new().bg(bg),
                );
                let message = notice_text(file, width);
                buffer.set_stringn(
                    body.x,
                    y,
                    message,
                    width,
                    Style::new().fg(moonlight::MUTE).bg(bg),
                );
                visible_rows.push(row_idx);
                y += 1;
            }
        }
    }
}

fn notice_text(file: &FilePatch, width: usize) -> &'static str {
    if file.is_binary() {
        if "  binary file".width() <= width {
            "  binary file"
        } else {
            " binary"
        }
    } else if matches!(file.change, FileChange::Renamed { .. }) {
        if "  renamed (no line changes)".width() <= width {
            "  renamed (no line changes)"
        } else {
            " renamed"
        }
    } else if "  empty file".width() <= width {
        "  empty file"
    } else {
        " empty"
    }
}

fn rebackground_line(line: Line<'static>, bg: Color) -> Line<'static> {
    Line::from(
        line.spans
            .into_iter()
            .map(|mut span| {
                span.style = span.style.bg(bg);
                span
            })
            .collect::<Vec<_>>(),
    )
}

fn status_color(file: &FilePatch) -> Color {
    match file.status() {
        lune_diff::patch::FileStatus::Added => moonlight::GREEN,
        lune_diff::patch::FileStatus::Deleted => moonlight::RED,
        lune_diff::patch::FileStatus::Modified => moonlight::YELLOW,
        lune_diff::patch::FileStatus::Renamed => moonlight::CYAN,
    }
}

fn file_header_lines(file: &FilePatch, folded: bool, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let chevron = if folded { "▸" } else { "▾" };
    let badge = file.status().badge();
    let badge_color = status_color(file);
    let path = file.path().as_str();
    let renamed_display = match &file.change {
        FileChange::Renamed { old, new } => Some(format!("{} → {}", old.as_str(), new.as_str())),
        FileChange::Added(_) | FileChange::Deleted(_) | FileChange::Modified(_) => None,
    };
    let stats = if file.added > 0 || file.deleted > 0 {
        Some((format!("+{}", file.added), format!("-{}", file.deleted)))
    } else {
        None
    };
    let stats_width = stats.as_ref().map_or(0, |(added, deleted)| {
        2 + added.width() + 1 + deleted.width()
    });

    let prefix_with_badge = format!(" {chevron} {badge} ");
    let prefix_plain = format!(" {chevron} ");

    let build_single = |with_badge: bool, name: &str, with_stats: bool| -> Line<'static> {
        let mut spans = vec![Span::styled(
            format!(" {chevron} "),
            Style::new().fg(moonlight::MUTE),
        )];
        if with_badge {
            spans.push(Span::styled(
                format!("{badge} "),
                Style::new().fg(badge_color).add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(Span::styled(
            name.to_owned(),
            Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        ));
        if with_stats && let Some((added, deleted)) = &stats {
            let used: usize = spans.iter().map(Span::width).sum();
            let stats_len = added.width() + 1 + deleted.width();
            let pad = width.saturating_sub(used + stats_len).max(2);
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(
                added.clone(),
                Style::new().fg(moonlight::GREEN),
            ));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                deleted.clone(),
                Style::new().fg(moonlight::RED),
            ));
        }
        Line::from(spans)
    };

    if let Some(renamed) = &renamed_display
        && prefix_with_badge.width() + renamed.width() + stats_width <= width
    {
        return vec![build_single(true, renamed, stats.is_some())];
    }
    if prefix_with_badge.width() + path.width() + stats_width <= width {
        return vec![build_single(true, path, stats.is_some())];
    }
    if prefix_plain.width() + path.width() + stats_width <= width {
        return vec![build_single(false, path, stats.is_some())];
    }
    if prefix_plain.width() + path.width() <= width {
        return vec![build_single(false, path, false)];
    }

    let indent_width = if width >= 5 { 3 } else { 0 };
    let chunk_width = width.saturating_sub(indent_width).max(1);
    let chunks = wrap_path(path, chunk_width);
    let mut lines = Vec::with_capacity(chunks.len());
    let last_index = chunks.len().saturating_sub(1);
    for (index, chunk) in chunks.into_iter().enumerate() {
        let mut spans = Vec::new();
        if indent_width > 0 {
            if index == 0 {
                spans.push(Span::styled(
                    format!(" {chevron} "),
                    Style::new().fg(moonlight::MUTE),
                ));
            } else {
                spans.push(Span::raw("   "));
            }
        }
        spans.push(Span::styled(
            chunk,
            Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        ));
        if index == last_index
            && let Some((added, deleted)) = &stats
        {
            let used: usize = spans.iter().map(Span::width).sum();
            let stats_len = added.width() + 1 + deleted.width();
            if used + 2 + stats_len <= width {
                let pad = width - used - stats_len;
                spans.push(Span::raw(" ".repeat(pad)));
                spans.push(Span::styled(
                    added.clone(),
                    Style::new().fg(moonlight::GREEN),
                ));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(
                    deleted.clone(),
                    Style::new().fg(moonlight::RED),
                ));
            }
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn wrap_path(path: &str, max_width: usize) -> Vec<String> {
    assert!(max_width > 0, "wrapped path line holds at least one cell");
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let segments = split_path_segments(path);
    for segment in segments {
        let seg_width = segment.width();
        if current_width + seg_width <= max_width {
            current.push_str(segment);
            current_width += seg_width;
            continue;
        }
        if !current.is_empty() && seg_width <= max_width {
            lines.push(current);
            current = String::new();
            segment.clone_into(&mut current);
            current_width = seg_width;
            continue;
        }
        for grapheme in segment.graphemes(true) {
            let gw = grapheme.width();
            if current_width > 0 && current_width + gw > max_width {
                lines.push(current);
                current = String::new();
                current_width = 0;
            }
            current.push_str(grapheme);
            current_width += gw;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn split_path_segments(path: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in path.char_indices() {
        if ch == '/' {
            let end = idx + ch.len_utf8();
            out.push(&path[start..end]);
            start = end;
        }
    }
    if start < path.len() {
        out.push(&path[start..]);
    }
    out
}

fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    assert!(max_width > 0, "wrapped text line holds at least one cell");
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for word in text.split_whitespace() {
        let ww = word.width();
        if current.is_empty() {
            if ww <= max_width {
                current.push_str(word);
                current_width = ww;
            } else {
                for chunk in wrap_path(word, max_width) {
                    lines.push(chunk);
                }
            }
        } else if current_width + 1 + ww <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + ww;
        } else {
            lines.push(current);
            current = String::new();
            if ww <= max_width {
                word.clone_into(&mut current);
                current_width = ww;
            } else {
                current_width = 0;
                for chunk in wrap_path(word, max_width) {
                    lines.push(chunk);
                }
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn format_hunk_header(hunk: &Hunk, width: usize) -> String {
    let full = format!(" {}", hunk.header_text());
    if full.width() <= width {
        return full;
    }
    let no_heading = format!(
        " @@ -{},{} +{},{} @@",
        hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count
    );
    if no_heading.width() <= width {
        return no_heading;
    }
    let compact = format!(" @@ +{},{} @@", hunk.new_start, hunk.new_count);
    if compact.width() <= width {
        return compact;
    }
    " @@".to_owned()
}

fn draw_code_row(
    buffer: &mut Buffer,
    area: Rect,
    line_num: Option<u32>,
    sign: char,
    text: &str,
    fg: Color,
    num_fg: Color,
    bg: Color,
) {
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let clean = sanitize_code(text);
    let (gutter, sign_text) = if width >= 16 {
        let num = line_num.map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
        (format!(" {num} "), format!("{sign} "))
    } else if width >= 10 {
        let num = line_num.map_or_else(String::new, |n| format!("{n}"));
        (num, format!("{sign}"))
    } else {
        (String::new(), format!("{sign}"))
    };
    let line = Line::from(vec![
        Span::styled(gutter, Style::new().fg(num_fg).bg(bg)),
        Span::styled(
            sign_text,
            Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(clean, Style::new().fg(fg).bg(bg)),
    ]);
    buffer.set_line(area.x, area.y, &line, area.width);
}

fn sanitize_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => out.push_str("    "),
            '\0'..='\x1f' | '\x7f' => {}
            other => out.push(other),
        }
    }
    out
}

enum WatchMsg {
    Changed(Option<PathBuf>),
    Stop,
}

pub struct WorktreeWatch {
    stopped: Arc<AtomicBool>,
    sender: mpsc::SyncSender<WatchMsg>,
}

impl WorktreeWatch {
    #[must_use]
    pub fn start(
        root: PathBuf,
        on: Machine,
        worktree: WorktreeId,
        events: ToLoop,
    ) -> WorktreeWatch {
        let stopped = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel::<WatchMsg>(WATCH_QUEUE_MAX);
        let worker_stop = Arc::clone(&stopped);
        let callback_tx = tx.clone();
        let spawned = thread::Builder::new()
            .name("diff-watch".to_owned())
            .spawn(move || {
                run_watch(
                    &root,
                    &on,
                    worktree,
                    &events,
                    &worker_stop,
                    callback_tx,
                    &rx,
                );
            });
        if let Err(error) = spawned {
            log::say(&format!("diff panel watch did not start: {error}"));
        }
        WorktreeWatch {
            stopped,
            sender: tx,
        }
    }
}

impl Drop for WorktreeWatch {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.sender.try_send(WatchMsg::Stop);
    }
}

fn should_skip_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| SKIP_DIRS.contains(&name))
}

fn is_ignored_event(event: &notify::Event) -> bool {
    if event.kind.is_access() {
        return true;
    }
    !event.paths.is_empty()
        && event.paths.iter().all(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        })
}

fn watch_tree(watcher: &mut notify::RecommendedWatcher, start: &Path, seen: &mut HashSet<PathBuf>) {
    let mut queue = VecDeque::new();
    queue.push_back(start.to_path_buf());
    while let Some(dir) = queue.pop_front() {
        if seen.len() >= WATCH_DIRS_MAX {
            break;
        }
        if seen.contains(&dir) {
            continue;
        }
        if watcher.watch(&dir, RecursiveMode::NonRecursive).is_err() {
            continue;
        }
        seen.insert(dir.clone());
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if seen.len() + queue.len() >= WATCH_DIRS_MAX {
                break;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let child = entry.path();
            if should_skip_dir(&child) {
                continue;
            }
            queue.push_back(child);
        }
    }
    assert!(
        seen.len() <= WATCH_DIRS_MAX,
        "diff panel watches stay within WATCH_DIRS_MAX"
    );
}

fn run_watch(
    root: &Path,
    on: &Machine,
    worktree: WorktreeId,
    events: &ToLoop,
    stopped: &AtomicBool,
    callback_tx: mpsc::SyncSender<WatchMsg>,
    rx: &mpsc::Receiver<WatchMsg>,
) {
    let mut watcher =
        match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else {
                let _ = callback_tx.try_send(WatchMsg::Changed(None));
                return;
            };
            if is_ignored_event(&event) {
                return;
            }
            let created_dir = if matches!(event.kind, EventKind::Create(_)) {
                event
                    .paths
                    .iter()
                    .find(|path| !should_skip_dir(path) && path.is_dir())
                    .cloned()
            } else {
                None
            };
            match callback_tx.try_send(WatchMsg::Changed(created_dir)) {
                Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
            }
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                log::say(&format!("diff panel watch could not start: {error}"));
                return;
            }
        };
    let mut seen = HashSet::new();
    watch_tree(&mut watcher, root, &mut seen);
    while !stopped.load(Ordering::Acquire) {
        let first = match rx.recv() {
            Ok(WatchMsg::Stop) | Err(_) => break,
            Ok(WatchMsg::Changed(dir)) => dir,
        };
        let mut new_dirs = Vec::new();
        if let Some(dir) = first {
            new_dirs.push(dir);
        }
        let mut should_stop = stopped.load(Ordering::Acquire);
        loop {
            match rx.try_recv() {
                Ok(WatchMsg::Stop) | Err(TryRecvError::Disconnected) => {
                    should_stop = true;
                    break;
                }
                Ok(WatchMsg::Changed(Some(dir))) => new_dirs.push(dir),
                Ok(WatchMsg::Changed(None)) => {}
                Err(TryRecvError::Empty) => break,
            }
        }
        if should_stop {
            break;
        }
        for dir in new_dirs {
            if !should_skip_dir(&dir) {
                watch_tree(&mut watcher, &dir, &mut seen);
            }
        }
        if events
            .send(Event::DiffPanelChanged {
                on: on.clone(),
                worktree,
            })
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lune_protocol::diff::ReadDiff;
    use lune_protocol::said::Said;

    fn loaded_from(patch_bytes: &[u8]) -> Arc<LoadedDiff> {
        let base = Said::new("main".to_owned()).unwrap();
        let head = Said::new("feat".to_owned()).unwrap();
        let read = ReadDiff::new(base, head, patch_bytes.to_vec(), false, Vec::new()).unwrap();
        Arc::new(LoadedDiff::of_diff(&read))
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn shift_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    fn sample_patch() -> &'static [u8] {
        br"diff --git a/crates/alpha/src/first.rs b/crates/alpha/src/first.rs
index 1111111..2222222 100644
--- a/crates/alpha/src/first.rs
+++ b/crates/alpha/src/first.rs
@@ -1,3 +1,4 @@ fn one()
 fn one() {
-    let old = 1;
+    let fresh = 2;
+    let extra = 3;
 }
diff --git a/crates/beta/src/second.rs b/crates/beta/src/second.rs
index 3333333..4444444 100644
--- a/crates/beta/src/second.rs
+++ b/crates/beta/src/second.rs
@@ -10,2 +10,3 @@ fn two()
 fn two() {
+    println!();
 }
"
    }

    fn render_lines(panel: &mut DiffPanel, width: u16, height: u16) -> (Buffer, Vec<String>) {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        panel.draw(&mut buffer, area);
        let mut lines = Vec::new();
        for y in 0..height {
            let mut row = String::new();
            for x in 0..width {
                row.push_str(buffer[(x, y)].symbol());
            }
            lines.push(row);
        }
        (buffer, lines)
    }

    #[test]
    fn navigation_fold_file_jumps_and_close_keys_work() {
        let mut panel = DiffPanel::loading("feat".to_owned());
        panel.resize(Rect::new(0, 0, 60, 20));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));

        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );

        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), Some(1), Some(1)))
        );

        assert_eq!(panel.key(&key(KeyCode::Char('n'))), DiffPanelAction::None);
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/beta/src/second.rs".to_owned(), None, None))
        );

        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('N'))),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );

        let before_fold = panel.row_count();
        assert_eq!(panel.key(&key(KeyCode::Enter)), DiffPanelAction::None);
        assert!(panel.is_folded("crates/alpha/src/first.rs"));
        assert!(panel.row_count() < before_fold);

        assert_eq!(panel.key(&key(KeyCode::Enter)), DiffPanelAction::None);
        assert!(!panel.is_folded("crates/alpha/src/first.rs"));
        assert_eq!(panel.row_count(), before_fold);

        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Enter)), DiffPanelAction::None);
        assert!(panel.is_folded("crates/alpha/src/first.rs"));
        assert_eq!(panel.cursor(), 0);

        assert_eq!(panel.key(&key(KeyCode::Esc)), DiffPanelAction::Close);
        assert_eq!(
            panel.key(&shift_key(KeyCode::Char(DIFF_PANEL))),
            DiffPanelAction::Close
        );
    }

    #[test]
    fn reload_preserves_cursor_file_and_line_and_fold_state() {
        let mut panel = DiffPanel::loading("feat".to_owned());
        panel.resize(Rect::new(0, 0, 60, 20));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));

        assert_eq!(panel.key(&key(KeyCode::Enter)), DiffPanelAction::None);
        assert!(panel.is_folded("crates/alpha/src/first.rs"));

        assert_eq!(panel.key(&key(KeyCode::Char('n'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/beta/src/second.rs".to_owned(), None, Some(11)))
        );

        let updated = br#"diff --git a/crates/aaa/new_file.rs b/crates/aaa/new_file.rs
new file mode 100644
--- /dev/null
+++ b/crates/aaa/new_file.rs
@@ -0,0 +1,2 @@
+fn added_above() {}
+fn another() {}
diff --git a/crates/alpha/src/first.rs b/crates/alpha/src/first.rs
index 1111111..2222222 100644
--- a/crates/alpha/src/first.rs
+++ b/crates/alpha/src/first.rs
@@ -1,3 +1,4 @@ fn one()
 fn one() {
-    let old = 1;
+    let fresh = 2;
+    let extra = 3;
 }
diff --git a/crates/beta/src/second.rs b/crates/beta/src/second.rs
index 3333333..5555555 100644
--- a/crates/beta/src/second.rs
+++ b/crates/beta/src/second.rs
@@ -10,2 +10,3 @@ fn two()
 fn two() {
+    println!("updated");
 }
"#;
        assert!(panel.loaded(Ok(loaded_from(updated)), NonZeroU64::new(2).unwrap()));
        assert!(panel.is_folded("crates/alpha/src/first.rs"));
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/beta/src/second.rs".to_owned(), None, Some(11)))
        );

        assert!(!panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
    }

    #[test]
    fn narrow_panel_sheds_details_and_keeps_file_names_whole_without_cutting() {
        let long_path = "crates/very_long_directory/nested/important_module.rs";
        let patch = format!(
            "diff --git a/{long_path} b/{long_path}\n\
             --- a/{long_path}\n\
             +++ b/{long_path}\n\
             @@ -1,2 +1,3 @@ fn demo()\n\
              line one\n\
             -removed\n\
             +added\n\
             +more\n"
        );
        let mut panel = DiffPanel::loading("issue-1013".to_owned());
        assert!(panel.loaded(
            Ok(loaded_from(patch.as_bytes())),
            NonZeroU64::new(1).unwrap()
        ));

        let (buf, lines) = render_lines(&mut panel, 28, 16);
        let joined = lines[1..6]
            .iter()
            .map(|line| line.trim_start_matches('│').trim())
            .collect::<Vec<_>>()
            .join("");
        assert!(
            joined.contains(long_path),
            "narrow panel must show full path without cutting: {lines:#?}"
        );
        assert!(
            !joined.contains('…'),
            "narrow panel must not cut file names with ellipsis: {lines:#?}"
        );

        let mut saw_red = false;
        let mut saw_green = false;
        for y in 1..15 {
            for x in 1..28 {
                let fg = buf[(x, y)].fg;
                if fg == moonlight::RED {
                    saw_red = true;
                }
                if fg == moonlight::GREEN {
                    saw_green = true;
                }
            }
        }
        assert!(saw_red, "removed line must be colored red");
        assert!(saw_green, "added line must be colored green");
    }

    #[test]
    fn split_right_narrows_views_and_respects_bounds() {
        let right = Rect::new(26, 0, 100, 30);
        let (views, diff) = split_right(right, false);
        assert_eq!(views, right);
        assert!(diff.is_empty());

        let (views, diff) = split_right(right, true);
        assert!(views.width < right.width);
        assert_eq!(views.width + diff.width, right.width);
        assert_eq!(diff.x, views.right());
        assert_eq!(views.height, right.height);
        assert_eq!(diff.height, right.height);

        let tiny = Rect::new(0, 0, 1, 10);
        let (views, diff) = split_right(tiny, true);
        assert_eq!(views, tiny);
        assert!(diff.is_empty());
    }

    #[test]
    fn worktree_watch_notifies_when_a_file_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (events, heard) = crate::host::events();
        let worktree = WorktreeId::of(7).unwrap();
        let watch = WorktreeWatch::start(
            dir.path().to_path_buf(),
            Machine::Local,
            worktree,
            events.to_loop(),
        );
        let mut seq = 0u32;
        lune_waits::eventually("watcher reports written file", || {
            seq += 1;
            fs::write(
                dir.path().join("agent.rs"),
                format!("const N: u32 = {seq};\n"),
            )
            .unwrap();
            while let Ok(event) = heard.try_recv() {
                if matches!(
                    event,
                    Event::DiffPanelChanged {
                        on: Machine::Local,
                        worktree: seen,
                    } if seen == worktree
                ) {
                    return Some(());
                }
            }
            None
        });
        drop(watch);
    }
}

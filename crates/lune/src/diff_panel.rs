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

const WATCH_DIRECTORIES_MAX: usize = 512;
const WATCH_ENTRIES_PER_DIRECTORY_MAX: usize = 4096;
const WATCH_QUEUE_MAX: usize = 64;

const SKIP_DIRECTORIES: [&str; 9] = [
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

const ADDED_BACKGROUND: Color = Color::Rgb(0x21, 0x33, 0x2e);
const DELETED_BACKGROUND: Color = Color::Rgb(0x36, 0x22, 0x30);
const CURSOR_BACKGROUND: Color = Color::Rgb(0x2b, 0x29, 0x40);
const HEADER_BACKGROUND: Color = Color::Rgb(0x23, 0x24, 0x34);

const _: () = assert!(PANEL_WIDTH_MAX >= 20);
const _: () = assert!(WATCH_DIRECTORIES_MAX > 0);
const _: () = assert!(WATCH_ENTRIES_PER_DIRECTORY_MAX >= WATCH_DIRECTORIES_MAX);
const _: () = assert!(WATCH_QUEUE_MAX > 0);
const _: () = assert!(u16::MAX as usize <= isize::MAX as usize);

#[must_use]
pub fn panel_width(right_width: u16) -> u16 {
    if right_width < 2 {
        return 0;
    }
    let width = (right_width / 2).min(PANEL_WIDTH_MAX);
    assert!(width > 0, "open panel takes at least one column");
    assert!(
        width <= PANEL_WIDTH_MAX,
        "panel stays within PANEL_WIDTH_MAX"
    );
    assert!(width < right_width, "panel leaves room for views");
    width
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
    assert_eq!(panel.x, views.right());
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
struct LineAddress {
    file: usize,
    hunk: usize,
    block: usize,
    line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelRow {
    FileHeader {
        file_index: usize,
    },
    HunkHeader {
        file_index: usize,
        hunk_index: usize,
    },
    Context(LineAddress),
    Deleted(LineAddress),
    Added(LineAddress),
    Notice {
        file_index: usize,
    },
}

impl PanelRow {
    const fn file_index(self) -> usize {
        match self {
            PanelRow::FileHeader { file_index }
            | PanelRow::HunkHeader { file_index, .. }
            | PanelRow::Context(LineAddress {
                file: file_index, ..
            })
            | PanelRow::Deleted(LineAddress {
                file: file_index, ..
            })
            | PanelRow::Added(LineAddress {
                file: file_index, ..
            })
            | PanelRow::Notice { file_index } => file_index,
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
    stale: bool,
    folded: BTreeSet<FilePath>,
    rows: Vec<PanelRow>,
    cursor: usize,
    scroll: usize,
}

impl LoadedState {
    fn new(diff: Arc<LoadedDiff>, revision: NonZeroU64) -> LoadedState {
        let folded = BTreeSet::new();
        let rows = build_rows(diff.patch(), &folded);
        let state = LoadedState {
            diff,
            revision,
            stale: false,
            folded,
            rows,
            cursor: 0,
            scroll: 0,
        };
        state.assert_invariants();
        state
    }

    fn assert_invariants(&self) {
        assert_eq!(
            self.rows.is_empty(),
            self.diff.patch().files.is_empty(),
            "rows exist whenever patch has files"
        );
        if self.rows.is_empty() {
            assert_eq!(self.cursor, 0, "empty diff cursor stays at zero");
            assert_eq!(self.scroll, 0, "empty diff scroll stays at zero");
        } else {
            assert!(self.cursor < self.rows.len(), "cursor stays inside rows");
            assert!(self.scroll <= self.cursor, "scroll never passes cursor");
        }
    }

    fn reload(&mut self, diff: Arc<LoadedDiff>, revision: NonZeroU64) {
        assert!(
            revision > self.revision,
            "reload revision strictly advances"
        );
        let anchor = self.cursor_anchor();
        let old_cursor = self.cursor;
        let offset = self.cursor.saturating_sub(self.scroll);
        let present: BTreeSet<&FilePath> = diff.patch().files.iter().map(FilePatch::path).collect();
        self.folded.retain(|path| present.contains(path));
        self.diff = diff;
        self.revision = revision;
        self.stale = false;
        self.rows = build_rows(self.diff.patch(), &self.folded);
        if self.rows.is_empty() {
            self.cursor = 0;
            self.scroll = 0;
            self.assert_invariants();
            return;
        }
        let next = anchor
            .as_ref()
            .and_then(|saved| resolve_anchor(saved, self.diff.patch(), &self.rows))
            .unwrap_or_else(|| old_cursor.min(self.rows.len() - 1));
        self.cursor = next.min(self.rows.len() - 1);
        self.scroll = self.cursor.saturating_sub(offset).min(self.cursor);
        self.assert_invariants();
    }

    fn cursor_anchor(&self) -> Option<RowAnchor> {
        let &row = self.rows.get(self.cursor)?;
        Some(row_anchor(row, self.diff.patch()))
    }

    fn move_by(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.cursor = 0;
            return;
        }
        let last = self.rows.len() - 1;
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
        assert!(
            self.cursor < self.rows.len(),
            "moved cursor stays inside rows"
        );
    }

    fn toggle_fold_at_cursor(&mut self) {
        let Some(&row) = self.rows.get(self.cursor) else {
            return;
        };
        let file_index = row.file_index();
        assert!(
            file_index < self.diff.patch().files.len(),
            "panel row references an existing file"
        );
        let path = self.diff.patch().files[file_index].path().clone();
        let on_header = matches!(row, PanelRow::FileHeader { .. });
        if on_header {
            if !self.folded.remove(&path) {
                self.folded.insert(path);
            }
        } else {
            self.folded.insert(path);
        }
        let offset = self.cursor.saturating_sub(self.scroll);
        self.rows = build_rows(self.diff.patch(), &self.folded);
        let header_row = self
            .rows
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    PanelRow::FileHeader {
                        file_index: entry_file_index
                    } if *entry_file_index == file_index
                )
            })
            .expect("folded file still has its header row");
        self.cursor = header_row;
        if on_header {
            self.scroll = self.cursor.saturating_sub(offset).min(self.cursor);
        } else {
            self.scroll = self.scroll.min(self.cursor);
        }
        self.assert_invariants();
    }

    fn jump_file(&mut self, forward: bool) {
        let Some(&row) = self.rows.get(self.cursor) else {
            return;
        };
        let file_index_current = row.file_index();
        let files_count = self.diff.patch().files.len();
        assert!(
            file_index_current < files_count,
            "current row references an existing file"
        );
        let file_index_target = if forward {
            if file_index_current + 1 < files_count {
                file_index_current + 1
            } else {
                return;
            }
        } else {
            file_index_current.saturating_sub(1)
        };
        assert!(
            file_index_target < files_count,
            "target file index stays within files_count"
        );
        self.cursor = self
            .rows
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    PanelRow::FileHeader { file_index } if *file_index == file_index_target
                )
            })
            .expect("target file has its header row");
        assert!(
            self.cursor < self.rows.len(),
            "jumped cursor stays inside rows"
        );
    }

    fn keep_visible(&mut self, body: Rect) {
        let body_height = usize::from(body.height);
        let body_width = usize::from(body.width);
        if self.rows.is_empty() {
            self.cursor = 0;
            self.scroll = 0;
            return;
        }
        self.cursor = self.cursor.min(self.rows.len() - 1);
        if body_height == 0 {
            self.scroll = self.cursor.min(self.scroll);
            return;
        }
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
            self.assert_invariants();
            return;
        }
        let mut used = row_visual_height(self.rows[self.cursor], self.diff.patch(), body_width);
        assert!(used >= 1, "every row occupies at least one visual line");
        let mut top = self.cursor;
        let mut steps = 0usize;
        while top > self.scroll {
            let previous = top - 1;
            let row_height = row_visual_height(self.rows[previous], self.diff.patch(), body_width);
            assert!(
                row_height >= 1,
                "every row occupies at least one visual line"
            );
            if used.saturating_add(row_height) > body_height {
                break;
            }
            used += row_height;
            top = previous;
            steps += 1;
            assert!(
                steps <= body_height,
                "viewport scroll search stays bounded by body_height"
            );
        }
        self.scroll = top;
        self.assert_invariants();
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
}

impl DiffPanel {
    #[must_use]
    pub fn loading(label: String) -> DiffPanel {
        DiffPanel {
            label,
            state: PanelState::Loading,
            last_area: Rect::default(),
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
        if current_revision.is_some_and(|current| revision <= current) {
            return false;
        }
        assert!(
            current_revision.is_none_or(|current| revision > current),
            "accepted diff revision strictly advances"
        );
        match response {
            Ok(diff) => match &mut self.state {
                PanelState::Loaded(loaded) => loaded.reload(diff, revision),
                PanelState::Loading | PanelState::Failed { .. } => {
                    self.state = PanelState::Loaded(LoadedState::new(diff, revision));
                }
            },
            Err(why) => match &mut self.state {
                PanelState::Loaded(loaded) => {
                    log::say(&format!("diff panel reload failed: {why}"));
                    loaded.revision = revision;
                    loaded.stale = true;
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
        match key.code {
            KeyCode::Esc if bare => return DiffPanelAction::Close,
            KeyCode::Char(DIFF_PANEL) if bare || shift => return DiffPanelAction::Close,
            _ => {}
        }
        let body = body_rect(inner_rect(self.last_area));
        let page_rows = usize::from(body.height).max(1);
        let half_rows = page_rows.div_ceil(2);
        let page = isize::try_from(page_rows).expect("u16 body height fits in isize");
        let half = isize::try_from(half_rows).expect("u16 half height fits in isize");
        assert!(half >= 1, "half-page jump moves at least one row");
        assert!(half <= page, "half-page jump never exceeds full page");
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
                loaded.keep_visible(body);
                assert!(at.y >= body.y, "body.contains guarantees y >= body.y");
                let offset = usize::from(at.y - body.y);
                if let Some(row_index) = row_at_body_offset(loaded, body, offset) {
                    assert!(
                        row_index < loaded.rows.len(),
                        "clicked row index lies inside rows"
                    );
                    let already_selected = loaded.cursor == row_index;
                    loaded.cursor = row_index;
                    if already_selected
                        && matches!(loaded.rows[row_index], PanelRow::FileHeader { .. })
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
                loaded.keep_visible(body);
                draw_loaded_header(buffer, header, &self.label, &loaded.diff, loaded.stale);
                if !body.is_empty() {
                    if loaded.diff.patch().files.is_empty() {
                        draw_empty_diff(buffer, body, &loaded.diff);
                    } else {
                        draw_rows(buffer, body, loaded);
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
            loaded.keep_visible(body);
        }
    }

    #[cfg(test)]
    pub(crate) fn cursor_location(&self) -> Option<(String, Option<u32>, Option<u32>)> {
        let PanelState::Loaded(loaded) = &self.state else {
            return None;
        };
        let row = *loaded.rows.get(loaded.cursor)?;
        let diff_patch = loaded.diff.patch();
        let file = &diff_patch.files[row.file_index()];
        let file_path = file.path().as_str().to_owned();
        match row {
            PanelRow::Context(address) => {
                let line = context_line(file, address);
                Some((file_path, Some(line.old_line), Some(line.new_line)))
            }
            PanelRow::Deleted(address) => {
                let line = deleted_line(file, address);
                Some((file_path, Some(line.line), None))
            }
            PanelRow::Added(address) => {
                let line = added_line(file, address);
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

    #[cfg(test)]
    pub(crate) fn is_stale(&self) -> bool {
        matches!(&self.state, PanelState::Loaded(loaded) if loaded.stale)
    }

    #[cfg(test)]
    pub(crate) fn failed_reason(&self) -> Option<&str> {
        match &self.state {
            PanelState::Failed { why, .. } => Some(why.as_str()),
            PanelState::Loading | PanelState::Loaded(_) => None,
        }
    }
}

fn row_at_body_offset(loaded: &LoadedState, body: Rect, target_offset: usize) -> Option<usize> {
    let body_height = usize::from(body.height);
    let body_width = usize::from(body.width);
    assert!(target_offset < body_height, "click offset lies inside body");
    let mut visual_row = 0usize;
    for (row_index, &row) in loaded.rows.iter().enumerate().skip(loaded.scroll) {
        if visual_row >= body_height {
            break;
        }
        let height = row_visual_height(row, loaded.diff.patch(), body_width);
        assert!(height >= 1, "every row occupies at least one visual line");
        if target_offset < visual_row.saturating_add(height) {
            return Some(row_index);
        }
        visual_row = visual_row.saturating_add(height);
    }
    None
}

fn inner_rect(area: Rect) -> Rect {
    if area.width <= 1 {
        return Rect::default();
    }
    let inner = Rect::new(area.x + 1, area.y, area.width - 1, area.height);
    assert_eq!(inner.width + 1, area.width, "border takes one column");
    assert_eq!(inner.right(), area.right(), "inner reaches area right edge");
    inner
}

fn body_rect(inner: Rect) -> Rect {
    if inner.height <= 2 || inner.width == 0 {
        return Rect::default();
    }
    let body = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 2);
    assert_eq!(
        body.height + 2,
        inner.height,
        "header and footer take two rows"
    );
    assert_eq!(body.width, inner.width, "body spans full inner width");
    body
}

fn build_rows(patch: &Patch, folded: &BTreeSet<FilePath>) -> Vec<PanelRow> {
    assert!(
        patch.files.len() <= lune_diff::patch::FILES_MAX,
        "patch files stay within FILES_MAX"
    );
    let mut rows = Vec::new();
    for (file_index, file) in patch.files.iter().enumerate() {
        rows.push(PanelRow::FileHeader { file_index });
        if folded.contains(file.path()) {
            continue;
        }
        match &file.body {
            FileBody::Binary => rows.push(PanelRow::Notice { file_index }),
            FileBody::Text(hunks) if hunks.is_empty() => rows.push(PanelRow::Notice { file_index }),
            FileBody::Text(hunks) => {
                for (hunk_index, hunk) in hunks.iter().enumerate() {
                    rows.push(PanelRow::HunkHeader {
                        file_index,
                        hunk_index,
                    });
                    for (block_index, block) in hunk.blocks.iter().enumerate() {
                        match block {
                            Block::Context(lines) => {
                                for line_index in 0..lines.len() {
                                    rows.push(PanelRow::Context(LineAddress {
                                        file: file_index,
                                        hunk: hunk_index,
                                        block: block_index,
                                        line: line_index,
                                    }));
                                }
                            }
                            Block::Changed(changed) => {
                                for line_index in 0..changed.deleted().len() {
                                    rows.push(PanelRow::Deleted(LineAddress {
                                        file: file_index,
                                        hunk: hunk_index,
                                        block: block_index,
                                        line: line_index,
                                    }));
                                }
                                for line_index in 0..changed.added().len() {
                                    rows.push(PanelRow::Added(LineAddress {
                                        file: file_index,
                                        hunk: hunk_index,
                                        block: block_index,
                                        line: line_index,
                                    }));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(
        rows.is_empty(),
        patch.files.is_empty(),
        "non-empty patch emits at least one file header row"
    );
    rows
}

fn context_line(file: &FilePatch, address: LineAddress) -> &lune_diff::patch::ContextLine {
    let hunks = file.hunks();
    assert!(
        address.hunk < hunks.len(),
        "context row references an existing hunk"
    );
    let hunk = &hunks[address.hunk];
    assert!(
        address.block < hunk.blocks.len(),
        "context row references an existing block"
    );
    let Block::Context(lines) = &hunk.blocks[address.block] else {
        unreachable!("context row references a context block");
    };
    assert!(
        address.line < lines.len(),
        "context row references an existing line"
    );
    &lines[address.line]
}

fn deleted_line(file: &FilePatch, address: LineAddress) -> &lune_diff::patch::ChangedLine {
    let hunks = file.hunks();
    assert!(
        address.hunk < hunks.len(),
        "deleted row references an existing hunk"
    );
    let hunk = &hunks[address.hunk];
    assert!(
        address.block < hunk.blocks.len(),
        "deleted row references an existing block"
    );
    let Block::Changed(changed) = &hunk.blocks[address.block] else {
        unreachable!("deleted row references a changed block");
    };
    let deleted = changed.deleted();
    assert!(
        address.line < deleted.len(),
        "deleted row references an existing line"
    );
    &deleted[address.line]
}

fn added_line(file: &FilePatch, address: LineAddress) -> &lune_diff::patch::ChangedLine {
    let hunks = file.hunks();
    assert!(
        address.hunk < hunks.len(),
        "added row references an existing hunk"
    );
    let hunk = &hunks[address.hunk];
    assert!(
        address.block < hunk.blocks.len(),
        "added row references an existing block"
    );
    let Block::Changed(changed) = &hunk.blocks[address.block] else {
        unreachable!("added row references a changed block");
    };
    let added = changed.added();
    assert!(
        address.line < added.len(),
        "added row references an existing line"
    );
    &added[address.line]
}

fn row_anchor(row: PanelRow, patch: &Patch) -> RowAnchor {
    let file_index = row.file_index();
    assert!(
        file_index < patch.files.len(),
        "panel row references an existing file"
    );
    let file = &patch.files[file_index];
    let file_path = file.path().clone();
    match row {
        PanelRow::FileHeader { .. } => RowAnchor::File(file_path),
        PanelRow::Notice { .. } => RowAnchor::FileNotice(file_path),
        PanelRow::HunkHeader { hunk_index, .. } => {
            let hunks = file.hunks();
            assert!(
                hunk_index < hunks.len(),
                "hunk header row references an existing hunk"
            );
            let hunk = &hunks[hunk_index];
            RowAnchor::Hunk {
                path: file_path,
                old_start: hunk.old_start,
                new_start: hunk.new_start,
            }
        }
        PanelRow::Context(address) => {
            let line = context_line(file, address);
            RowAnchor::Line {
                path: file_path,
                kind: LineKind::Context,
                old_line: Some(line.old_line),
                new_line: Some(line.new_line),
            }
        }
        PanelRow::Deleted(address) => {
            let line = deleted_line(file, address);
            RowAnchor::Line {
                path: file_path,
                kind: LineKind::Deleted,
                old_line: Some(line.line),
                new_line: None,
            }
        }
        PanelRow::Added(address) => {
            let line = added_line(file, address);
            RowAnchor::Line {
                path: file_path,
                kind: LineKind::Added,
                old_line: None,
                new_line: Some(line.line),
            }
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
    let file_index = patch
        .files
        .iter()
        .position(|file| file.path() == anchor_path)?;
    let file = &patch.files[file_index];
    let file_header = rows.iter().position(|row| {
        matches!(
            row,
            PanelRow::FileHeader {
                file_index: row_file_index
            } if *row_file_index == file_index
        )
    });
    match anchor {
        RowAnchor::File(_) => file_header,
        RowAnchor::FileNotice(_) => rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    PanelRow::Notice {
                        file_index: row_file_index
                    } if *row_file_index == file_index
                )
            })
            .or(file_header),
        RowAnchor::Hunk {
            old_start,
            new_start,
            ..
        } => {
            let exact = rows.iter().position(|row| {
                let PanelRow::HunkHeader {
                    file_index: row_file_index,
                    hunk_index,
                } = *row
                else {
                    return false;
                };
                if row_file_index != file_index {
                    return false;
                }
                let hunk = &file.hunks()[hunk_index];
                hunk.old_start == *old_start && hunk.new_start == *new_start
            });
            exact
                .or_else(|| {
                    rows.iter()
                        .enumerate()
                        .filter_map(|(position, row)| {
                            let PanelRow::HunkHeader {
                                file_index: row_file_index,
                                hunk_index,
                            } = *row
                            else {
                                return None;
                            };
                            if row_file_index != file_index {
                                return None;
                            }
                            let hunk = &file.hunks()[hunk_index];
                            Some((hunk.new_start.abs_diff(*new_start), position))
                        })
                        .min_by_key(|&(distance, _)| distance)
                        .map(|(_, position)| position)
                })
                .or(file_header)
        }
        RowAnchor::Line {
            kind,
            old_line,
            new_line,
            ..
        } => {
            resolve_line_anchor(file_index, file, *kind, *old_line, *new_line, rows).or(file_header)
        }
    }
}

fn resolve_line_anchor(
    file_index: usize,
    file: &FilePatch,
    kind: LineKind,
    old_line: Option<u32>,
    new_line: Option<u32>,
    rows: &[PanelRow],
) -> Option<usize> {
    let mut best_same_line: Option<usize> = None;
    let mut nearest: Option<(u32, usize)> = None;
    for (position, &row) in rows.iter().enumerate() {
        if row.file_index() != file_index {
            continue;
        }
        let (row_kind, row_old, row_new) = match row {
            PanelRow::Context(address) => {
                let line = context_line(file, address);
                (LineKind::Context, Some(line.old_line), Some(line.new_line))
            }
            PanelRow::Deleted(address) => {
                let line = deleted_line(file, address);
                (LineKind::Deleted, Some(line.line), None)
            }
            PanelRow::Added(address) => {
                let line = added_line(file, address);
                (LineKind::Added, None, Some(line.line))
            }
            PanelRow::FileHeader { .. } | PanelRow::HunkHeader { .. } | PanelRow::Notice { .. } => {
                continue;
            }
        };
        let same_new = new_line.is_some() && new_line == row_new;
        let same_old = old_line.is_some() && old_line == row_old;
        let same_line = same_new || same_old;
        if same_line {
            if row_kind == kind {
                return Some(position);
            }
            if best_same_line.is_none() {
                best_same_line = Some(position);
            }
        }
        let distance = match (new_line, row_new, old_line, row_old) {
            (Some(a), Some(b), _, _) | (_, _, Some(a), Some(b)) => Some(a.abs_diff(b)),
            _ => None,
        };
        if let Some(delta) = distance
            && nearest.is_none_or(|(best, _)| delta < best)
        {
            nearest = Some((delta, position));
        }
    }
    best_same_line.or_else(|| nearest.map(|(_, position)| position))
}

fn row_visual_height(row: PanelRow, patch: &Patch, width: usize) -> usize {
    let PanelRow::FileHeader { file_index } = row else {
        return 1;
    };
    assert!(
        file_index < patch.files.len(),
        "file header row references an existing file"
    );
    let file = &patch.files[file_index];
    file_header_height(file, width)
}

fn file_header_height(file: &FilePatch, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    let path = file.path().as_str();
    let prefix_plain_width = 3usize;
    if prefix_plain_width + path.width() <= width {
        return 1;
    }
    let indent_width = if width >= 5 { 3 } else { 0 };
    let chunk_width = width.saturating_sub(indent_width).max(1);
    let count = wrap_path_line_count(path, chunk_width);
    assert!(count >= 1, "wrapped file header occupies at least one line");
    count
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
    stale: bool,
) {
    let background = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(background));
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
    let extra_tag = if stale {
        Some((" · stale", moonlight::RED))
    } else if patch.truncated {
        Some((" · truncated", moonlight::YELLOW))
    } else {
        None
    };

    let prefix_width = " diff: ".width();
    let title_width = title.width();
    let stats_width = stats_text.as_ref().map_or(0, |(added, deleted)| {
        2 + added.width() + 1 + deleted.width()
    });
    let count_width = count_text.width();
    let extra_width = extra_tag.map_or(0, |(tag, _)| tag.width());

    let (show_prefix, show_stats, show_count, show_extra) =
        if prefix_width + title_width + stats_width + count_width + extra_width <= width {
            (true, stats_text.is_some(), true, extra_tag.is_some())
        } else if prefix_width + title_width + stats_width + extra_width <= width {
            (true, stats_text.is_some(), false, extra_tag.is_some())
        } else if prefix_width + title_width + extra_width <= width {
            (true, false, false, extra_tag.is_some())
        } else if prefix_width + title_width + stats_width <= width {
            (true, stats_text.is_some(), false, false)
        } else if prefix_width + title_width <= width {
            (true, false, false, false)
        } else {
            (false, false, false, false)
        };

    let mut spans = Vec::new();
    if show_prefix {
        spans.push(Span::styled(
            " diff: ",
            Style::new()
                .fg(ACCENT)
                .bg(background)
                .add_modifier(Modifier::BOLD),
        ));
    } else if title_width < width {
        spans.push(Span::styled(" ", Style::new().bg(background)));
    }
    spans.push(Span::styled(
        title.to_owned(),
        Style::new()
            .fg(moonlight::TEXT)
            .bg(background)
            .add_modifier(Modifier::BOLD),
    ));
    if show_stats && let Some((added, deleted)) = stats_text {
        spans.push(Span::styled("  ", Style::new().bg(background)));
        spans.push(Span::styled(
            added,
            Style::new()
                .fg(moonlight::GREEN)
                .bg(background)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" ", Style::new().bg(background)));
        spans.push(Span::styled(
            deleted,
            Style::new()
                .fg(moonlight::RED)
                .bg(background)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if show_count {
        spans.push(Span::styled(
            count_text,
            Style::new().fg(moonlight::MUTE).bg(background),
        ));
    }
    if show_extra && let Some((tag, color)) = extra_tag {
        spans.push(Span::styled(tag, Style::new().fg(color).bg(background)));
    }
    buffer.set_line(area.x, area.y, &Line::from(spans), area.width);
}

fn draw_footer(buffer: &mut Buffer, area: Rect) {
    let background = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(background));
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
        Style::new().fg(moonlight::MUTE).bg(background),
    );
}

fn draw_message(buffer: &mut Buffer, body: Rect, text: &str, fg: Color) {
    let lines_max = usize::from(body.height.saturating_sub(1));
    if lines_max == 0 {
        return;
    }
    let width = usize::from(body.width).saturating_sub(2).max(1);
    let style = Style::new().fg(fg);
    let wrapped = wrap_text(text, width, lines_max);
    assert!(
        wrapped.len() <= lines_max,
        "wrapped message lines stay within viewport height"
    );
    for (offset, line) in wrapped.into_iter().enumerate() {
        let offset_u16 = u16::try_from(offset).expect("offset fits in u16 body height");
        let y = body.y.saturating_add(1).saturating_add(offset_u16);
        assert!(y < body.bottom(), "message line lies inside body");
        let x = body.x.saturating_add(1).min(body.right());
        let available = usize::from(body.right().saturating_sub(x));
        buffer.set_stringn(x, y, &line, available, style);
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

#[derive(Clone, Copy)]
struct CodeRowStyle {
    text: Color,
    gutter: Color,
    background: Color,
}

fn draw_rows(buffer: &mut Buffer, body: Rect, loaded: &LoadedState) {
    let width = usize::from(body.width);
    let patch = loaded.diff.patch();
    let mut y = body.top();
    for (row_index, &row) in loaded.rows.iter().enumerate().skip(loaded.scroll) {
        if y >= body.bottom() {
            break;
        }
        let active = row_index == loaded.cursor;
        match row {
            PanelRow::FileHeader { file_index } => {
                assert!(
                    file_index < patch.files.len(),
                    "file header row references an existing file"
                );
                let file = &patch.files[file_index];
                let folded = loaded.folded.contains(file.path());
                let lines = file_header_lines(file, folded, width);
                let background = if active {
                    CURSOR_BACKGROUND
                } else {
                    HEADER_BACKGROUND
                };
                for line in lines {
                    if y >= body.bottom() {
                        break;
                    }
                    fill_row(
                        buffer,
                        Rect::new(body.x, y, body.width, 1),
                        Style::new().bg(background),
                    );
                    let styled = rebackground_line(line, background);
                    buffer.set_line(body.x, y, &styled, body.width);
                    y += 1;
                }
            }
            PanelRow::HunkHeader {
                file_index,
                hunk_index,
            } => {
                assert!(
                    file_index < patch.files.len(),
                    "hunk header row references an existing file"
                );
                let hunks = patch.files[file_index].hunks();
                assert!(
                    hunk_index < hunks.len(),
                    "hunk header row references an existing hunk"
                );
                let hunk = &hunks[hunk_index];
                let background = if active {
                    CURSOR_BACKGROUND
                } else {
                    Color::Reset
                };
                fill_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Style::new().bg(background),
                );
                let text = format_hunk_header(hunk, width);
                let style = Style::new().fg(moonlight::CYAN).bg(background);
                buffer.set_stringn(body.x, y, &text, width, style);
                y += 1;
            }
            PanelRow::Context(address) => {
                assert!(
                    address.file < patch.files.len(),
                    "context row references an existing file"
                );
                let line = context_line(&patch.files[address.file], address);
                let background = if active {
                    CURSOR_BACKGROUND
                } else {
                    Color::Reset
                };
                draw_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Some(line.new_line),
                    ' ',
                    &line.text,
                    CodeRowStyle {
                        text: moonlight::TEXT,
                        gutter: moonlight::MUTE,
                        background,
                    },
                );
                y += 1;
            }
            PanelRow::Deleted(address) => {
                assert!(
                    address.file < patch.files.len(),
                    "deleted row references an existing file"
                );
                let line = deleted_line(&patch.files[address.file], address);
                let background = if active {
                    CURSOR_BACKGROUND
                } else {
                    DELETED_BACKGROUND
                };
                draw_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Some(line.line),
                    '-',
                    &line.text,
                    CodeRowStyle {
                        text: moonlight::RED,
                        gutter: moonlight::RED,
                        background,
                    },
                );
                y += 1;
            }
            PanelRow::Added(address) => {
                assert!(
                    address.file < patch.files.len(),
                    "added row references an existing file"
                );
                let line = added_line(&patch.files[address.file], address);
                let background = if active {
                    CURSOR_BACKGROUND
                } else {
                    ADDED_BACKGROUND
                };
                draw_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Some(line.line),
                    '+',
                    &line.text,
                    CodeRowStyle {
                        text: moonlight::GREEN,
                        gutter: moonlight::GREEN,
                        background,
                    },
                );
                y += 1;
            }
            PanelRow::Notice { file_index } => {
                assert!(
                    file_index < patch.files.len(),
                    "notice row references an existing file"
                );
                let file = &patch.files[file_index];
                let background = if active {
                    CURSOR_BACKGROUND
                } else {
                    Color::Reset
                };
                fill_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    Style::new().bg(background),
                );
                let message = notice_text(file, width);
                buffer.set_stringn(
                    body.x,
                    y,
                    message,
                    width,
                    Style::new().fg(moonlight::MUTE).bg(background),
                );
                y += 1;
            }
        }
    }
    assert!(y <= body.bottom(), "drawn rows never overflow body");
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
            let stats_body_width = added.width() + 1 + deleted.width();
            assert!(
                used + 2 + stats_body_width <= width,
                "single-line file header stats fit inside width"
            );
            let pad = width - used - stats_body_width;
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
        let lines = vec![build_single(true, renamed, stats.is_some())];
        assert_eq!(lines.len(), file_header_height(file, width));
        return lines;
    }
    if prefix_with_badge.width() + path.width() + stats_width <= width {
        let lines = vec![build_single(true, path, stats.is_some())];
        assert_eq!(lines.len(), file_header_height(file, width));
        return lines;
    }
    if prefix_plain.width() + path.width() + stats_width <= width {
        let lines = vec![build_single(false, path, stats.is_some())];
        assert_eq!(lines.len(), file_header_height(file, width));
        return lines;
    }
    if prefix_plain.width() + path.width() <= width {
        let lines = vec![build_single(false, path, false)];
        assert_eq!(lines.len(), file_header_height(file, width));
        return lines;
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
            let stats_body_width = added.width() + 1 + deleted.width();
            if used + 2 + stats_body_width <= width {
                let pad = width - used - stats_body_width;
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
    assert_eq!(
        lines.len(),
        file_header_height(file, width),
        "rendered file header lines match computed visual height"
    );
    lines
}

fn wrap_path_line_count(path: &str, width_max: usize) -> usize {
    assert!(width_max > 0, "wrapped path line holds at least one cell");
    let mut lines_count = 0usize;
    let mut current_width = 0usize;
    let mut current_non_empty = false;
    for segment in path.split_inclusive('/') {
        let segment_width = segment.width();
        if current_width + segment_width <= width_max {
            current_width += segment_width;
            current_non_empty = true;
            continue;
        }
        if current_non_empty && segment_width <= width_max {
            lines_count += 1;
            current_width = segment_width;
            current_non_empty = true;
            continue;
        }
        for grapheme in segment.graphemes(true) {
            let grapheme_width = grapheme.width();
            if current_width > 0 && current_width + grapheme_width > width_max {
                lines_count += 1;
                current_width = 0;
            }
            current_width += grapheme_width;
            current_non_empty = true;
        }
    }
    if current_non_empty || lines_count == 0 {
        lines_count += 1;
    }
    assert!(lines_count >= 1, "wrapped path emits at least one line");
    lines_count
}

fn wrap_path(path: &str, width_max: usize) -> Vec<String> {
    assert!(width_max > 0, "wrapped path line holds at least one cell");
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for segment in path.split_inclusive('/') {
        let segment_width = segment.width();
        if current_width + segment_width <= width_max {
            current.push_str(segment);
            current_width += segment_width;
            continue;
        }
        if !current.is_empty() && segment_width <= width_max {
            lines.push(current);
            current = String::new();
            segment.clone_into(&mut current);
            current_width = segment_width;
            continue;
        }
        for grapheme in segment.graphemes(true) {
            let grapheme_width = grapheme.width();
            if current_width > 0 && current_width + grapheme_width > width_max {
                lines.push(current);
                current = String::new();
                current_width = 0;
            }
            current.push_str(grapheme);
            current_width += grapheme_width;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    assert!(!lines.is_empty(), "wrapped path emits at least one line");
    lines
}

fn push_wrapped_token(token: &str, width_max: usize, lines_max: usize, lines: &mut Vec<String>) {
    assert!(width_max > 0, "wrapped token line holds at least one cell");
    let mut current = String::new();
    let mut current_width = 0usize;
    for grapheme in token.graphemes(true) {
        if lines.len() >= lines_max {
            return;
        }
        let grapheme_width = grapheme.width();
        if current_width > 0 && current_width + grapheme_width > width_max {
            lines.push(current);
            if lines.len() >= lines_max {
                return;
            }
            current = String::new();
            current_width = 0;
        }
        current.push_str(grapheme);
        current_width += grapheme_width;
    }
    if !current.is_empty() && lines.len() < lines_max {
        lines.push(current);
    }
}

fn wrap_text(text: &str, width_max: usize, lines_max: usize) -> Vec<String> {
    assert!(width_max > 0, "wrapped text line holds at least one cell");
    assert!(lines_max > 0, "wrapped text accepts at least one line");
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for word in text.split_whitespace() {
        if lines.len() >= lines_max {
            break;
        }
        let word_width = word.width();
        if current.is_empty() {
            if word_width <= width_max {
                current.push_str(word);
                current_width = word_width;
            } else {
                push_wrapped_token(word, width_max, lines_max, &mut lines);
            }
        } else if current_width + 1 + word_width <= width_max {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + word_width;
        } else {
            lines.push(current);
            current = String::new();
            current_width = 0;
            if lines.len() >= lines_max {
                break;
            }
            if word_width <= width_max {
                word.clone_into(&mut current);
                current_width = word_width;
            } else {
                push_wrapped_token(word, width_max, lines_max, &mut lines);
            }
        }
    }
    if lines.len() < lines_max && (!current.is_empty() || lines.is_empty()) {
        lines.push(current);
    }
    assert!(!lines.is_empty(), "wrapped text emits at least one line");
    assert!(
        lines.len() <= lines_max,
        "wrapped text stays within lines_max"
    );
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
    line_number: Option<u32>,
    sign: char,
    text: &str,
    style: CodeRowStyle,
) {
    fill_row(buffer, area, Style::new().bg(style.background));
    let width = usize::from(area.width);
    let clean = sanitize_code(text);
    let (gutter, sign_text) = if width >= 16 {
        let formatted =
            line_number.map_or_else(|| "    ".to_owned(), |number| format!("{number:>4}"));
        (format!(" {formatted} "), format!("{sign} "))
    } else if width >= 10 {
        let formatted = line_number.map_or_else(String::new, |number| format!("{number}"));
        (formatted, format!("{sign}"))
    } else {
        (String::new(), format!("{sign}"))
    };
    let line = Line::from(vec![
        Span::styled(gutter, Style::new().fg(style.gutter).bg(style.background)),
        Span::styled(
            sign_text,
            Style::new()
                .fg(style.text)
                .bg(style.background)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(clean, Style::new().fg(style.text).bg(style.background)),
    ]);
    buffer.set_line(area.x, area.y, &line, area.width);
}

fn sanitize_code(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\t' => output.push_str("    "),
            '\0'..='\x1f' | '\x7f' => {}
            other => output.push(other),
        }
    }
    output
}

enum WatchMessage {
    Changed(Option<PathBuf>),
    Stop,
}

pub struct WorktreeWatch {
    stopped: Arc<AtomicBool>,
    sender: mpsc::SyncSender<WatchMessage>,
}

impl WorktreeWatch {
    #[must_use]
    pub fn start(
        root: PathBuf,
        on: Machine,
        worktree: WorktreeId,
        events: ToLoop,
    ) -> WorktreeWatch {
        assert!(
            !root.as_os_str().is_empty(),
            "worktree watch starts with a non-empty root path"
        );
        let stopped = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel::<WatchMessage>(WATCH_QUEUE_MAX);
        let worker_stop = Arc::clone(&stopped);
        let callback_sender = sender.clone();
        let spawned = thread::Builder::new()
            .name("diff-watch".to_owned())
            .spawn(move || {
                run_watch(
                    &root,
                    &on,
                    worktree,
                    &events,
                    &worker_stop,
                    callback_sender,
                    &receiver,
                );
            });
        if let Err(error) = spawned {
            log::say(&format!("diff panel watch did not start: {error}"));
        }
        WorktreeWatch { stopped, sender }
    }
}

impl Drop for WorktreeWatch {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        assert!(
            self.stopped.load(Ordering::Acquire),
            "stop flag is visible before waking watcher"
        );
        match self.sender.try_send(WatchMessage::Stop) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }
}

fn should_skip_directory(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| SKIP_DIRECTORIES.contains(&name))
}

fn is_real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn is_ignored_event(event: &notify::Event) -> bool {
    if event.kind.is_access() {
        return true;
    }
    !event.paths.is_empty()
        && event.paths.iter().all(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("lock"))
        })
}

fn watch_tree(watcher: &mut notify::RecommendedWatcher, start: &Path, seen: &mut HashSet<PathBuf>) {
    assert!(
        seen.len() <= WATCH_DIRECTORIES_MAX,
        "watch table enters watch_tree within WATCH_DIRECTORIES_MAX"
    );
    if !is_real_directory(start) {
        return;
    }
    let mut logged_error = false;
    let mut queue = VecDeque::new();
    queue.push_back(start.to_path_buf());
    while let Some(directory) = queue.pop_front() {
        if seen.len() >= WATCH_DIRECTORIES_MAX {
            break;
        }
        if seen.contains(&directory) {
            continue;
        }
        if let Err(error) = watcher.watch(&directory, RecursiveMode::NonRecursive) {
            if !logged_error {
                log::say(&format!(
                    "diff panel watch failed for {}: {error}",
                    directory.display()
                ));
                logged_error = true;
            }
            continue;
        }
        seen.insert(directory.clone());
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                if !logged_error {
                    log::say(&format!(
                        "diff panel read_dir failed for {}: {error}",
                        directory.display()
                    ));
                    logged_error = true;
                }
                continue;
            }
        };
        let mut entries_scanned = 0usize;
        for entry in entries {
            if entries_scanned >= WATCH_ENTRIES_PER_DIRECTORY_MAX {
                break;
            }
            entries_scanned += 1;
            if seen.len() + queue.len() >= WATCH_DIRECTORIES_MAX {
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if !logged_error {
                        log::say(&format!("diff panel watch entry failed: {error}"));
                        logged_error = true;
                    }
                    continue;
                }
            };
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    if !logged_error {
                        log::say(&format!("diff panel watch file type failed: {error}"));
                        logged_error = true;
                    }
                    continue;
                }
            };
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let child = entry.path();
            if should_skip_directory(&child) || seen.contains(&child) {
                continue;
            }
            queue.push_back(child);
        }
        assert!(
            entries_scanned <= WATCH_ENTRIES_PER_DIRECTORY_MAX,
            "directory entry scan stays within WATCH_ENTRIES_PER_DIRECTORY_MAX"
        );
    }
    assert!(
        seen.len() <= WATCH_DIRECTORIES_MAX,
        "diff panel watches stay within WATCH_DIRECTORIES_MAX"
    );
}

fn run_watch(
    root: &Path,
    on: &Machine,
    worktree: WorktreeId,
    events: &ToLoop,
    stopped: &AtomicBool,
    callback_sender: mpsc::SyncSender<WatchMessage>,
    receiver: &mpsc::Receiver<WatchMessage>,
) {
    assert!(
        !root.as_os_str().is_empty(),
        "run_watch starts with a non-empty root path"
    );
    let mut watcher =
        match notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let event = match result {
                Ok(event) => event,
                Err(error) => {
                    log::say(&format!("diff panel watch error: {error}"));
                    match callback_sender.try_send(WatchMessage::Changed(None)) {
                        Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
                    }
                    return;
                }
            };
            if is_ignored_event(&event) {
                return;
            }
            let created_directory = if matches!(event.kind, EventKind::Create(_)) {
                event
                    .paths
                    .iter()
                    .find(|path| !should_skip_directory(path) && is_real_directory(path))
                    .cloned()
            } else {
                None
            };
            match callback_sender.try_send(WatchMessage::Changed(created_directory)) {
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
        assert!(
            seen.len() <= WATCH_DIRECTORIES_MAX,
            "watcher event loop keeps watched directories bounded"
        );
        let first = match receiver.recv() {
            Ok(WatchMessage::Stop) | Err(_) => break,
            Ok(WatchMessage::Changed(directory)) => directory,
        };
        let mut new_directories = Vec::new();
        if let Some(directory) = first {
            new_directories.push(directory);
        }
        let mut should_stop = stopped.load(Ordering::Acquire);
        for _ in 0..WATCH_QUEUE_MAX {
            match receiver.try_recv() {
                Ok(WatchMessage::Stop) | Err(TryRecvError::Disconnected) => {
                    should_stop = true;
                    break;
                }
                Ok(WatchMessage::Changed(Some(directory))) => {
                    if new_directories.len() < WATCH_QUEUE_MAX {
                        new_directories.push(directory);
                    }
                }
                Ok(WatchMessage::Changed(None)) => {}
                Err(TryRecvError::Empty) => break,
            }
        }
        if should_stop {
            break;
        }
        assert!(
            new_directories.len() <= WATCH_QUEUE_MAX,
            "batched watch directories stay within WATCH_QUEUE_MAX"
        );
        for directory in new_directories {
            if !should_skip_directory(&directory) {
                watch_tree(&mut watcher, &directory, &mut seen);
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

    #[test]
    fn failed_load_and_stale_reload_reject_duplicate_or_older_revisions() {
        let mut panel = DiffPanel::loading("feat".to_owned());
        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        let rev3 = NonZeroU64::new(3).unwrap();
        let rev4 = NonZeroU64::new(4).unwrap();

        assert!(panel.loaded(Err("rpc unavailable".to_owned()), rev1));
        assert_eq!(panel.failed_reason(), Some("rpc unavailable"));
        assert!(!panel.loaded(Ok(loaded_from(sample_patch())), rev1));

        let (_, failed_lines) = render_lines(&mut panel, 40, 10);
        let failed_text = failed_lines.join("\n");
        assert!(failed_text.contains("failed"), "{failed_text}");
        assert!(failed_text.contains("rpc unavailable"), "{failed_text}");

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev2));
        assert_eq!(panel.failed_reason(), None);
        assert!(!panel.is_stale());
        assert!(!panel.loaded(Ok(loaded_from(sample_patch())), rev2));

        assert!(panel.loaded(Err("refresh timed out".to_owned()), rev3));
        assert!(panel.is_stale());
        assert!(panel.row_count() > 0);
        let (_, narrow_stale_lines) = render_lines(&mut panel, 24, 10);
        assert!(
            narrow_stale_lines[0].contains("stale"),
            "narrow header preserves stale tag over stats: {}",
            narrow_stale_lines[0]
        );

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev4));
        assert!(!panel.is_stale());
    }

    #[test]
    fn mouse_click_selects_and_folds_without_prior_draw() {
        let long_path = "crates/very_long_directory/nested/important_module.rs";
        let patch = format!(
            "diff --git a/{long_path} b/{long_path}\n\
             --- a/{long_path}\n\
             +++ b/{long_path}\n\
             @@ -1,1 +1,2 @@\n\
              line one\n\
             +added\n"
        );
        let mut panel = DiffPanel::loading("feat".to_owned());
        panel.resize(Rect::new(0, 0, 28, 16));
        assert!(panel.loaded(
            Ok(loaded_from(patch.as_bytes())),
            NonZeroU64::new(1).unwrap()
        ));
        assert!(!panel.is_folded(long_path));

        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 2,
            modifiers: KeyModifiers::NONE,
        };
        panel.mouse(click, Position::new(4, 2));
        assert!(
            panel.is_folded(long_path),
            "clicking wrapped file header folds without needing a prior draw"
        );
    }

    #[test]
    fn wrap_text_caps_output_at_lines_max_for_oversized_error() {
        let huge = "x".repeat(50_000);
        let lines = wrap_text(&huge, 20, 4);
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|line| line.width() <= 20));
    }

    #[cfg(unix)]
    #[test]
    fn watch_tree_ignores_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("src");
        fs::create_dir(&real_dir).unwrap();
        let linked = root.path().join("linked");
        symlink(outside.path(), &linked).unwrap();

        assert!(is_real_directory(&real_dir));
        assert!(!is_real_directory(&linked));

        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        let mut seen = HashSet::new();
        watch_tree(&mut watcher, &linked, &mut seen);
        assert!(seen.is_empty(), "watch_tree never watches a symlink root");

        watch_tree(&mut watcher, root.path(), &mut seen);
        assert!(seen.contains(root.path()));
        assert!(seen.contains(&real_dir));
        assert!(!seen.contains(&linked));
    }
}

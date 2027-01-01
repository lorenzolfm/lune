use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError, TrySendError};
use std::thread;
use std::time::{Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use lune_diff::patch::{Block, FileBody, FileChange, FilePatch, FilePath, Hunk, Patch};
use lune_diff::viewer::{CommentBatch, CommentBuffer, CommentId, CommentSide, LOCAL_COMMENTS_MAX};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::said::Said;
use luned::keys::SingleKeyShortcuts;
use luned::log;
use luned::source_control::StageChange;
use notify::{EventKind, PathsMut, RecursiveMode, Watcher};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::actions::DIFF_PANEL;
use crate::cadence::Cadence;
use crate::folder_watch::{self, Poll, System};
use crate::host::{Event, ToLoop};
use crate::menu::{self, PaneKey};
use crate::moonlight;
use crate::review::LoadedDiff;
use crate::review_findings::{
    COMMENT_RESTORED_NOTICE, CommentDialog, CommentOutcome, LocalDraft,
    WORKTREE_COMMENTS_LIMIT_NOTICE, comment_buffer_full_notice, comment_deleted_notice,
    sanitize_display, wrap_box_text,
};
use crate::sidebar::ACCENT;
use crate::source_control_drawer::{
    DrawerAction, DrawerFooterState, SourceControlAsk, SourceControlDrawer,
};

pub const PANEL_WIDTH_MAX: u16 = 96;

const WATCH_DIRECTORIES_MAX: usize = 512;
const WATCH_ENTRIES_PER_DIRECTORY_MAX: usize = folder_watch::ENTRIES_MAX;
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

const ADDED_BACKGROUND: Color = moonlight::ADDED;
const DELETED_BACKGROUND: Color = moonlight::DELETED;
const CURSOR_BACKGROUND: Color = moonlight::CURSOR;
const SELECT_BACKGROUND: Color = moonlight::SELECTED;
const HEADER_BACKGROUND: Color = moonlight::HEADER;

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
pub enum DiffPanelCommand {
    Reload,
    NextFile,
    PrevFile,
    ToggleSelect,
    AddComment,
    EditComment,
    BrowseComments,
    SendComments,
    UndoDeleteComment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffPanelContext {
    pub has_comments: bool,
    pub rows: Option<DiffPanelRows>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffPanelRows {
    pub on_comment: bool,
    pub can_undo: bool,
}

impl DiffPanelContext {
    #[must_use]
    pub fn fits(self, command: DiffPanelCommand) -> bool {
        match command {
            DiffPanelCommand::Reload => true,
            DiffPanelCommand::BrowseComments | DiffPanelCommand::SendComments => self.has_comments,
            DiffPanelCommand::NextFile
            | DiffPanelCommand::PrevFile
            | DiffPanelCommand::ToggleSelect
            | DiffPanelCommand::AddComment => self.rows.is_some(),
            DiffPanelCommand::EditComment => self.rows.is_some_and(|rows| rows.on_comment),
            DiffPanelCommand::UndoDeleteComment => self.rows.is_some_and(|rows| rows.can_undo),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffPanelAction {
    None,
    Close,
    Reload,
    SendComments(CommentBatch),
    Info(&'static str),
    Notice(String),
    SourceControl(SourceControlAsk),
    FixCommitWithAgent(String),
}

impl From<DrawerAction> for DiffPanelAction {
    fn from(action: DrawerAction) -> DiffPanelAction {
        match action {
            DrawerAction::None => DiffPanelAction::None,
            DrawerAction::Ask(ask) => DiffPanelAction::SourceControl(ask),
            DrawerAction::FixCommitWithAgent(why) => DiffPanelAction::FixCommitWithAgent(why),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeKind {
    Binary,
    RenamedWithoutChanges,
    EmptyFile,
    NoLineChanges,
}

mod address {
    use lune_diff::patch::{Block, ChangedLine, ContextLine, FilePatch};

    #[derive(Clone, Copy)]
    enum RowKind {
        Context,
        Deleted,
        Added,
    }

    impl RowKind {
        const fn label(self) -> &'static str {
            match self {
                RowKind::Context => "context",
                RowKind::Deleted => "deleted",
                RowKind::Added => "added",
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct BlockLineAddress {
        file: usize,
        hunk: usize,
        block: usize,
        line: usize,
    }

    impl BlockLineAddress {
        const fn new(file: usize, hunk: usize, block: usize, line: usize) -> Self {
            Self {
                file,
                hunk,
                block,
                line,
            }
        }

        const fn file(self) -> usize {
            self.file
        }

        fn resolve<'a, T>(
            self,
            file: &'a FilePatch,
            kind: RowKind,
            extract: impl FnOnce(&'a Block) -> &'a [T],
        ) -> &'a T {
            let row_kind = kind.label();
            let hunks = file.hunks();
            assert!(
                self.hunk < hunks.len(),
                "{row_kind} row references an existing hunk"
            );
            let hunk = &hunks[self.hunk];
            assert!(
                self.block < hunk.blocks.len(),
                "{row_kind} row references an existing block"
            );
            let lines = extract(&hunk.blocks[self.block]);
            assert!(
                self.line < lines.len(),
                "{row_kind} row references an existing line"
            );
            &lines[self.line]
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct ContextAddress(BlockLineAddress);

    impl ContextAddress {
        pub(super) const fn new(file: usize, hunk: usize, block: usize, line: usize) -> Self {
            Self(BlockLineAddress::new(file, hunk, block, line))
        }

        pub(super) const fn file(self) -> usize {
            self.0.file()
        }

        pub(super) fn get(self, file: &FilePatch) -> &ContextLine {
            self.0.resolve(file, RowKind::Context, |block| match block {
                Block::Context(lines) => lines,
                Block::Changed(_) => {
                    unreachable!("ContextAddress is only constructed for Context blocks")
                }
            })
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct DeletedAddress(BlockLineAddress);

    impl DeletedAddress {
        pub(super) const fn new(file: usize, hunk: usize, block: usize, line: usize) -> Self {
            Self(BlockLineAddress::new(file, hunk, block, line))
        }

        pub(super) const fn file(self) -> usize {
            self.0.file()
        }

        pub(super) fn get(self, file: &FilePatch) -> &ChangedLine {
            self.0.resolve(file, RowKind::Deleted, |block| match block {
                Block::Changed(changed) => changed.deleted(),
                Block::Context(_) => {
                    unreachable!("DeletedAddress is only constructed for Changed blocks")
                }
            })
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct AddedAddress(BlockLineAddress);

    impl AddedAddress {
        pub(super) const fn new(file: usize, hunk: usize, block: usize, line: usize) -> Self {
            Self(BlockLineAddress::new(file, hunk, block, line))
        }

        pub(super) const fn file(self) -> usize {
            self.0.file()
        }

        pub(super) fn get(self, file: &FilePatch) -> &ChangedLine {
            self.0.resolve(file, RowKind::Added, |block| match block {
                Block::Changed(changed) => changed.added(),
                Block::Context(_) => {
                    unreachable!("AddedAddress is only constructed for Changed blocks")
                }
            })
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum CodeRowAddress {
        Context(ContextAddress),
        Deleted(DeletedAddress),
        Added(AddedAddress),
    }

    impl CodeRowAddress {
        pub(super) const fn file(self) -> usize {
            match self {
                Self::Context(address) => address.file(),
                Self::Deleted(address) => address.file(),
                Self::Added(address) => address.file(),
            }
        }

        pub(super) const fn label(self) -> &'static str {
            match self {
                Self::Context(_) => RowKind::Context.label(),
                Self::Deleted(_) => RowKind::Deleted.label(),
                Self::Added(_) => RowKind::Added.label(),
            }
        }
    }
}

use address::{AddedAddress, CodeRowAddress, ContextAddress, DeletedAddress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileRow {
    FileHeader {
        file_index: usize,
    },
    HunkHeader {
        file_index: usize,
        hunk_index: usize,
    },
    Code(CodeRowAddress),
    Notice {
        file_index: usize,
        kind: NoticeKind,
    },
}

impl FileRow {
    const fn file_index(self) -> usize {
        match self {
            FileRow::FileHeader { file_index }
            | FileRow::HunkHeader { file_index, .. }
            | FileRow::Notice { file_index, .. } => file_index,
            FileRow::Code(address) => address.file(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelRow {
    File(FileRow),
    Truncated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineAnchor {
    Context { old_line: u32, new_line: u32 },
    Deleted { old_line: u32 },
    Added { new_line: u32 },
}

impl LineAnchor {
    const fn same_kind(self, other: LineAnchor) -> bool {
        matches!(
            (self, other),
            (LineAnchor::Context { .. }, LineAnchor::Context { .. })
                | (LineAnchor::Deleted { .. }, LineAnchor::Deleted { .. })
                | (LineAnchor::Added { .. }, LineAnchor::Added { .. })
        )
    }

    const fn old_line(self) -> Option<u32> {
        match self {
            LineAnchor::Context { old_line, .. } | LineAnchor::Deleted { old_line } => {
                Some(old_line)
            }
            LineAnchor::Added { .. } => None,
        }
    }

    const fn new_line(self) -> Option<u32> {
        match self {
            LineAnchor::Context { new_line, .. } | LineAnchor::Added { new_line } => Some(new_line),
            LineAnchor::Deleted { .. } => None,
        }
    }

    const fn same_line(self, other: LineAnchor) -> bool {
        let same_new = match (self.new_line(), other.new_line()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        let same_old = match (self.old_line(), other.old_line()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        same_new || same_old
    }

    const fn distance_to(self, other: LineAnchor) -> Option<u32> {
        match (
            self.new_line(),
            other.new_line(),
            self.old_line(),
            other.old_line(),
        ) {
            (Some(a), Some(b), _, _) | (_, _, Some(a), Some(b)) => Some(a.abs_diff(b)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileAnchor {
    File,
    Notice,
    Hunk { old_start: u32, new_start: u32 },
    Line(LineAnchor),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RowAnchor {
    InFile { path: FilePath, kind: FileAnchor },
    Truncated,
}

mod populated {
    use std::collections::BTreeSet;
    use std::ops::RangeInclusive;

    use lune_diff::patch::{FilePatch, FilePath, NonEmpty, Patch};
    use lune_diff::viewer::{CommentAnchor, CommentSide, ExcerptBuffer, LineRange};
    use ratatui::layout::Rect;

    use super::{
        CodeRowAddress, CommentCache, FileRow, PanelRow, build_rows, resolve_anchor, row_anchor,
        row_at_body_offset, row_visual_height,
    };

    #[derive(Debug)]
    pub(super) struct Rows {
        folded: BTreeSet<FilePath>,
        entries: NonEmpty<PanelRow>,
        cursor: usize,
        scroll: usize,
        selection_anchor: Option<usize>,
    }

    impl Rows {
        pub(super) fn new(patch: &Patch) -> Option<Rows> {
            let folded = BTreeSet::new();
            let entries = NonEmpty::new(build_rows(patch, &folded))?;
            let state = Rows {
                folded,
                entries,
                cursor: 0,
                scroll: 0,
                selection_anchor: None,
            };
            state.assert_invariants(patch);
            Some(state)
        }

        pub(super) fn assert_invariants(&self, patch: &Patch) {
            assert!(
                !patch.files.is_empty(),
                "populated rows belong to a non-empty patch"
            );
            assert!(self.cursor < self.entries.len(), "cursor stays inside rows");
            assert!(self.scroll <= self.cursor, "scroll never passes cursor");
        }

        pub(super) fn rows(&self) -> &[PanelRow] {
            self.entries.as_slice()
        }

        pub(super) const fn cursor(&self) -> usize {
            self.cursor
        }

        pub(super) const fn scroll(&self) -> usize {
            self.scroll
        }

        pub(super) fn current_row(&self) -> PanelRow {
            self.entries[self.cursor]
        }

        pub(super) const fn is_selecting(&self) -> bool {
            self.selection_anchor.is_some()
        }

        pub(super) fn toggle_select(&mut self) {
            self.selection_anchor = match self.selection_anchor {
                Some(_) => None,
                None => Some(self.cursor),
            };
        }

        pub(super) fn clear_select(&mut self) {
            self.selection_anchor = None;
        }

        pub(super) fn selection_range(&self) -> Option<RangeInclusive<usize>> {
            let anchor = self.selection_anchor?;
            let clamped = anchor.min(self.entries.len() - 1);
            if clamped <= self.cursor {
                Some(clamped..=self.cursor)
            } else {
                Some(self.cursor..=clamped)
            }
        }

        pub(super) fn selected_comment_anchor(&self, patch: &Patch) -> Option<CommentAnchor> {
            let range = self.selection_range().unwrap_or(self.cursor..=self.cursor);
            let start = (*range.start()).min(self.entries.len() - 1);
            let end = (*range.end()).min(self.entries.len() - 1);
            let PanelRow::File(first_row) = self.entries[start] else {
                return None;
            };
            let file_index = first_row.file_index();
            let file = patch.files.get(file_index)?;
            let mut new_lines: Option<LineRange> = None;
            let mut old_lines: Option<LineRange> = None;
            let mut snippet = ExcerptBuffer::default();
            let extend_lines = |lines: &mut Option<LineRange>, line: u32| match lines {
                Some(span) => span.extend(line),
                None => *lines = Some(LineRange::single(line)),
            };
            for row_index in start..=end {
                let PanelRow::File(row) = self.entries[row_index] else {
                    break;
                };
                if row.file_index() != file_index {
                    break;
                }
                let (prefix, text, lines, number) = match row {
                    FileRow::Code(CodeRowAddress::Added(address)) => {
                        let line = address.get(file);
                        ('+', line.text.as_str(), &mut new_lines, line.line)
                    }
                    FileRow::Code(CodeRowAddress::Deleted(address)) => {
                        let line = address.get(file);
                        ('-', line.text.as_str(), &mut old_lines, line.line)
                    }
                    FileRow::Code(CodeRowAddress::Context(address)) => {
                        let line = address.get(file);
                        (' ', line.text.as_str(), &mut new_lines, line.new_line)
                    }
                    FileRow::FileHeader { .. }
                    | FileRow::HunkHeader { .. }
                    | FileRow::Notice { .. } => continue,
                };
                if !snippet.try_push_line(Some(prefix), text) {
                    break;
                }
                extend_lines(lines, number);
            }
            let (lines, side) = match (new_lines, old_lines) {
                (Some(lines), _) => (lines, CommentSide::Right),
                (None, Some(lines)) => (lines, CommentSide::Left),
                (None, None) => return None,
            };
            let snippet = snippet.finish()?;
            Some(CommentAnchor::new(
                file.path().clone(),
                lines,
                side,
                snippet,
            ))
        }

        pub(super) fn is_folded(&self, path: &FilePath) -> bool {
            self.folded.contains(path)
        }

        #[cfg(test)]
        pub(super) fn is_folded_str(&self, path: &str) -> bool {
            self.folded.iter().any(|entry| entry.as_str() == path)
        }

        pub(super) fn reload(mut self, old_patch: &Patch, new_patch: &Patch) -> Option<Rows> {
            let anchor = row_anchor(self.current_row(), old_patch);
            let old_cursor = self.cursor;
            let offset = self.cursor.saturating_sub(self.scroll);
            let present: BTreeSet<&FilePath> =
                new_patch.files.iter().map(FilePatch::path).collect();
            self.folded.retain(|path| present.contains(path));
            let entries = NonEmpty::new(build_rows(new_patch, &self.folded))?;
            let last = entries.len() - 1;
            let next = resolve_anchor(&anchor, new_patch, entries.as_slice())
                .unwrap_or_else(|| old_cursor.min(last));
            let cursor = next.min(last);
            let scroll = cursor.saturating_sub(offset).min(cursor);
            let state = Rows {
                folded: self.folded,
                entries,
                cursor,
                scroll,
                selection_anchor: None,
            };
            state.assert_invariants(new_patch);
            Some(state)
        }

        pub(super) fn move_by(
            &mut self,
            patch: &Patch,
            comments: &CommentCache,
            delta: isize,
            body: Rect,
        ) {
            let last = self.entries.len() - 1;
            self.cursor = self.cursor.saturating_add_signed(delta).min(last);
            self.scroll = self.scroll.min(self.cursor);
            self.keep_visible(patch, comments, body);
        }

        pub(super) fn jump_start(&mut self, patch: &Patch, comments: &CommentCache, body: Rect) {
            self.cursor = 0;
            self.scroll = 0;
            self.selection_anchor = None;
            self.keep_visible(patch, comments, body);
        }

        pub(super) fn jump_end(&mut self, patch: &Patch, comments: &CommentCache, body: Rect) {
            self.cursor = self.entries.len() - 1;
            self.selection_anchor = None;
            self.keep_visible(patch, comments, body);
        }

        pub(super) fn toggle_fold_at_cursor(
            &mut self,
            patch: &Patch,
            comments: &CommentCache,
            body: Rect,
        ) {
            let PanelRow::File(row) = self.current_row() else {
                return;
            };
            let file_index = row.file_index();
            assert!(
                file_index < patch.files.len(),
                "panel row references an existing file"
            );
            let file_path = patch.files[file_index].path().clone();
            let on_header = matches!(row, FileRow::FileHeader { .. });
            if on_header {
                if !self.folded.remove(&file_path) {
                    self.folded.insert(file_path);
                }
            } else {
                self.folded.insert(file_path);
            }
            let offset = self.cursor.saturating_sub(self.scroll);
            self.entries = NonEmpty::new(build_rows(patch, &self.folded))
                .expect("non-empty patch always emits file header rows");
            let header_row = self
                .entries
                .iter()
                .position(|entry| {
                    matches!(
                        entry,
                        PanelRow::File(FileRow::FileHeader {
                            file_index: entry_file_index
                        }) if *entry_file_index == file_index
                    )
                })
                .expect("folded file still has its header row");
            self.cursor = header_row;
            self.selection_anchor = None;
            if on_header {
                self.scroll = self.cursor.saturating_sub(offset).min(self.cursor);
            } else {
                self.scroll = self.scroll.min(self.cursor);
            }
            self.keep_visible(patch, comments, body);
        }

        pub(super) fn jump_file(
            &mut self,
            patch: &Patch,
            comments: &CommentCache,
            forward: bool,
            body: Rect,
        ) {
            let files_count = patch.files.len();
            assert!(
                files_count > 0,
                "populated rows belong to a non-empty patch"
            );
            let file_index_target = match self.current_row() {
                PanelRow::File(row) => {
                    let file_index_current = row.file_index();
                    assert!(
                        file_index_current < files_count,
                        "current row references an existing file"
                    );
                    if forward {
                        if file_index_current + 1 < files_count {
                            file_index_current + 1
                        } else {
                            return;
                        }
                    } else {
                        file_index_current.saturating_sub(1)
                    }
                }
                PanelRow::Truncated => {
                    if forward {
                        return;
                    }
                    files_count - 1
                }
            };
            assert!(
                file_index_target < files_count,
                "target file index stays within files_count"
            );
            self.jump_to_header(patch, comments, file_index_target, body);
        }

        pub(super) fn jump_to_path(
            &mut self,
            patch: &Patch,
            comments: &CommentCache,
            selected: &str,
            body: Rect,
        ) {
            let selected_folder = selected.ends_with('/');
            let shown = patch.files.iter().position(|file| {
                file.path() == selected
                    || (selected_folder && file.path().as_str().starts_with(selected))
            });
            if let Some(file_index) = shown {
                self.jump_to_header(patch, comments, file_index, body);
            }
        }

        fn jump_to_header(
            &mut self,
            patch: &Patch,
            comments: &CommentCache,
            file_index_target: usize,
            body: Rect,
        ) {
            self.cursor = self
                .entries
                .iter()
                .position(|entry| {
                    matches!(
                        entry,
                        PanelRow::File(FileRow::FileHeader { file_index }) if *file_index == file_index_target
                    )
                })
                .expect("target file has its header row");
            self.scroll = self.scroll.min(self.cursor);
            self.selection_anchor = None;
            self.keep_visible(patch, comments, body);
        }

        pub(super) fn click_at(
            &mut self,
            patch: &Patch,
            comments: &CommentCache,
            body: Rect,
            offset: usize,
        ) {
            self.keep_visible(patch, comments, body);
            if let Some(row_index) = row_at_body_offset(self, patch, comments, body, offset) {
                assert!(
                    row_index < self.entries.len(),
                    "clicked row index lies inside rows"
                );
                let already_selected = self.cursor == row_index;
                self.cursor = row_index;
                self.scroll = self.scroll.min(self.cursor);
                if already_selected
                    && matches!(
                        self.entries[row_index],
                        PanelRow::File(FileRow::FileHeader { .. })
                    )
                {
                    self.toggle_fold_at_cursor(patch, comments, body);
                    return;
                }
                self.keep_visible(patch, comments, body);
            }
        }

        pub(super) fn keep_visible(&mut self, patch: &Patch, comments: &CommentCache, body: Rect) {
            let body_height = usize::from(body.height);
            let body_width = usize::from(body.width);
            if body_height == 0 {
                self.scroll = self.scroll.min(self.cursor);
                self.assert_invariants(patch);
                return;
            }
            if self.cursor < self.scroll {
                self.scroll = self.cursor;
                self.assert_invariants(patch);
                return;
            }
            let mut used =
                row_visual_height(self.entries[self.cursor], patch, comments, body_width);
            assert!(used >= 1, "every row occupies at least one visual line");
            let mut top = self.cursor;
            let mut steps = 0usize;
            while top > self.scroll {
                let previous = top - 1;
                let row_height =
                    row_visual_height(self.entries[previous], patch, comments, body_width);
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
            self.assert_invariants(patch);
        }
    }
}

#[derive(Debug)]
enum LoadedContent {
    Empty,
    Populated(populated::Rows),
}

#[derive(Debug)]
struct LoadedState {
    diff: Arc<LoadedDiff>,
    revision: NonZeroU64,
    stale: Option<String>,
    content: LoadedContent,
}

impl LoadedState {
    fn new(diff: Arc<LoadedDiff>, revision: NonZeroU64) -> LoadedState {
        let content = match populated::Rows::new(diff.patch()) {
            Some(rows) => LoadedContent::Populated(rows),
            None => LoadedContent::Empty,
        };
        LoadedState {
            diff,
            revision,
            stale: None,
            content,
        }
    }

    fn reload(&mut self, diff: Arc<LoadedDiff>, revision: NonZeroU64) {
        assert!(
            revision > self.revision,
            "reload revision strictly advances"
        );
        let old_diff = Arc::clone(&self.diff);
        let old_content = std::mem::replace(&mut self.content, LoadedContent::Empty);
        self.content = match old_content {
            LoadedContent::Populated(rows) => match rows.reload(old_diff.patch(), diff.patch()) {
                Some(reloaded) => LoadedContent::Populated(reloaded),
                None => LoadedContent::Empty,
            },
            LoadedContent::Empty => match populated::Rows::new(diff.patch()) {
                Some(rows) => LoadedContent::Populated(rows),
                None => LoadedContent::Empty,
            },
        };
        self.diff = diff;
        self.revision = revision;
        self.stale = None;
    }

    fn keep_visible(&mut self, comments: &CommentCache, body: Rect) {
        if let LoadedContent::Populated(rows) = &mut self.content {
            rows.keep_visible(self.diff.patch(), comments, body);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CommentCacheKey {
    body_width: usize,
    comment_revision: u64,
}

#[derive(Debug)]
struct CachedComment {
    id: CommentId,
    header: String,
    wrapped_body: Vec<String>,
}

impl CachedComment {
    fn visual_height(&self) -> usize {
        1 + self.wrapped_body.len()
    }
}

#[derive(Debug)]
struct CommentCache {
    key: CommentCacheKey,
    entries: Vec<CachedComment>,
    by_anchor: HashMap<FilePath, HashMap<(CommentSide, u32), Vec<usize>>>,
}

impl CommentCache {
    fn for_row(&self, row: PanelRow, patch: &Patch) -> RowComments<'_> {
        if self.entries.is_empty() {
            return RowComments::empty(&self.entries);
        }
        let PanelRow::File(file_row) = row else {
            return RowComments::empty(&self.entries);
        };
        let Some(file) = patch.files.get(file_row.file_index()) else {
            return RowComments::empty(&self.entries);
        };
        let Some(by_line) = self.by_anchor.get(file.path()) else {
            return RowComments::empty(&self.entries);
        };
        match file_row {
            FileRow::Code(CodeRowAddress::Added(address)) => {
                let first = by_line
                    .get(&(CommentSide::Right, address.get(file).line))
                    .map_or(&[][..], Vec::as_slice);
                RowComments::new(&self.entries, first, &[])
            }
            FileRow::Code(CodeRowAddress::Deleted(address)) => {
                let first = by_line
                    .get(&(CommentSide::Left, address.get(file).line))
                    .map_or(&[][..], Vec::as_slice);
                RowComments::new(&self.entries, first, &[])
            }
            FileRow::Code(CodeRowAddress::Context(address)) => {
                let line = address.get(file);
                let left = by_line
                    .get(&(CommentSide::Left, line.old_line))
                    .map_or(&[][..], Vec::as_slice);
                let right = by_line
                    .get(&(CommentSide::Right, line.new_line))
                    .map_or(&[][..], Vec::as_slice);
                RowComments::new(&self.entries, left, right)
            }
            FileRow::FileHeader { .. } | FileRow::HunkHeader { .. } | FileRow::Notice { .. } => {
                RowComments::empty(&self.entries)
            }
        }
    }
}

struct RowComments<'a> {
    entries: &'a [CachedComment],
    first: &'a [usize],
    second: &'a [usize],
}

impl<'a> RowComments<'a> {
    const fn empty(entries: &'a [CachedComment]) -> RowComments<'a> {
        RowComments {
            entries,
            first: &[],
            second: &[],
        }
    }

    const fn new(
        entries: &'a [CachedComment],
        first: &'a [usize],
        second: &'a [usize],
    ) -> RowComments<'a> {
        RowComments {
            entries,
            first,
            second,
        }
    }

    const fn is_empty(&self) -> bool {
        self.first.is_empty() && self.second.is_empty()
    }
}

impl<'a> Iterator for RowComments<'a> {
    type Item = &'a CachedComment;

    fn next(&mut self) -> Option<Self::Item> {
        let index = match (self.first.first(), self.second.first()) {
            (Some(&left), Some(&right)) => {
                if left <= right {
                    self.first = &self.first[1..];
                    left
                } else {
                    self.second = &self.second[1..];
                    right
                }
            }
            (Some(&left), None) => {
                self.first = &self.first[1..];
                left
            }
            (None, Some(&right)) => {
                self.second = &self.second[1..];
                right
            }
            (None, None) => return None,
        };
        Some(&self.entries[index])
    }
}

fn build_comment_cache(comments: &CommentBuffer, key: CommentCacheKey) -> CommentCache {
    if comments.is_empty() {
        return CommentCache {
            key,
            entries: Vec::new(),
            by_anchor: HashMap::new(),
        };
    }
    let body_cols = compact_comment_body_cols(key.body_width);
    let mut entries = Vec::with_capacity(comments.len());
    let mut by_anchor: HashMap<FilePath, HashMap<(CommentSide, u32), Vec<usize>>> = HashMap::new();
    for (index, comment) in comments.comments().iter().enumerate() {
        let anchor = comment.anchor();
        let header = format!(" [C{}] {}", comment.id().get(), anchor.location_label());
        let wrapped_body = wrap_box_text(comment.body(), body_cols);
        entries.push(CachedComment {
            id: comment.id(),
            header,
            wrapped_body,
        });
        by_anchor
            .entry(anchor.path().clone())
            .or_default()
            .entry((anchor.side(), anchor.lines().end()))
            .or_default()
            .push(index);
    }
    CommentCache {
        key,
        entries,
        by_anchor,
    }
}

#[derive(Debug)]
enum PanelState {
    Loading,
    Failed { why: String, revision: NonZeroU64 },
    Loaded(LoadedState),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffStep {
    NextFile,
    PreviousFile,
    PageDown,
    PageUp,
    HalfPageDown,
    HalfPageUp,
}

impl DiffStep {
    const fn of(key: PaneKey) -> Option<DiffStep> {
        match key {
            PaneKey::Shortcut('n') => Some(DiffStep::NextFile),
            PaneKey::Shortcut('N') => Some(DiffStep::PreviousFile),
            PaneKey::Bare(KeyCode::PageDown) => Some(DiffStep::PageDown),
            PaneKey::Bare(KeyCode::PageUp) => Some(DiffStep::PageUp),
            PaneKey::Ctrl('d') => Some(DiffStep::HalfPageDown),
            PaneKey::Ctrl('u') => Some(DiffStep::HalfPageUp),
            PaneKey::Shortcut(_) | PaneKey::Ctrl(_) | PaneKey::Bare(_) | PaneKey::Other => None,
        }
    }
}

#[derive(Debug)]
pub struct DiffPanel {
    label: Said,
    state: PanelState,
    comments: CommentBuffer,
    comment_cache: Option<CommentCache>,
    #[cfg(test)]
    comment_cache_rebuilds: usize,
    editor: Option<CommentDialog>,
    source_control: SourceControlDrawer,
    last_area: Rect,
}

impl DiffPanel {
    #[must_use]
    pub fn loading(label: Said) -> DiffPanel {
        DiffPanel {
            label,
            state: PanelState::Loading,
            comments: CommentBuffer::new(),
            comment_cache: None,
            #[cfg(test)]
            comment_cache_rebuilds: 0,
            editor: None,
            source_control: SourceControlDrawer::new(),
            last_area: Rect::default(),
        }
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        self.editor.is_some() || self.source_control.has_modal()
    }

    #[must_use]
    pub fn context(&self) -> Option<DiffPanelContext> {
        if self.is_capturing_keys() || self.source_control.is_open() {
            return None;
        }
        let rows = match &self.state {
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(_),
                ..
            }) => Some(DiffPanelRows {
                on_comment: self.cached_comment_at_cursor().is_some(),
                can_undo: self.comments.can_undo(),
            }),
            PanelState::Loading
            | PanelState::Failed { .. }
            | PanelState::Loaded(LoadedState {
                content: LoadedContent::Empty,
                ..
            }) => None,
        };
        Some(DiffPanelContext {
            has_comments: !self.comments.is_empty(),
            rows,
        })
    }

    pub fn run_command(
        &mut self,
        command: DiffPanelCommand,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> DiffPanelAction {
        if self.is_capturing_keys() || self.source_control.is_open() {
            return DiffPanelAction::None;
        }
        match command {
            DiffPanelCommand::Reload => DiffPanelAction::Reload,
            DiffPanelCommand::BrowseComments => {
                self.editor = CommentDialog::browse(&self.comments);
                DiffPanelAction::None
            }
            DiffPanelCommand::SendComments => self.send_comments(),
            DiffPanelCommand::NextFile => {
                self.step(DiffStep::NextFile);
                DiffPanelAction::None
            }
            DiffPanelCommand::PrevFile => {
                self.step(DiffStep::PreviousFile);
                DiffPanelAction::None
            }
            DiffPanelCommand::ToggleSelect => {
                if let PanelState::Loaded(loaded) = &mut self.state
                    && let LoadedContent::Populated(rows) = &mut loaded.content
                {
                    rows.toggle_select();
                }
                DiffPanelAction::None
            }
            DiffPanelCommand::AddComment => self.open_new_comment_editor(shortcuts),
            DiffPanelCommand::EditComment => {
                self.open_edit_comment_at_cursor();
                DiffPanelAction::None
            }
            DiffPanelCommand::UndoDeleteComment => self.undo_delete_comment(has_capacity),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn source_control(&self) -> &SourceControlDrawer {
        &self.source_control
    }

    pub fn source_control_mut(&mut self) -> &mut SourceControlDrawer {
        &mut self.source_control
    }

    #[must_use]
    pub fn comments(&self) -> &CommentBuffer {
        &self.comments
    }

    pub fn set_comments(&mut self, comments: CommentBuffer) {
        if matches!(self.editor, Some(CommentDialog::Browse { .. })) {
            self.editor = None;
        }
        self.comments = comments;
        self.comment_cache = None;
        self.keep_visible();
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if let Some(panel_editor) = self.editor.as_mut() {
            return panel_editor.paste(text);
        }
        self.source_control.paste(text)
    }

    #[must_use]
    pub fn set_label(&mut self, label: Said) -> bool {
        if self.label == label {
            return false;
        }
        self.label = label;
        true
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
    #[cfg(test)]
    pub fn key(&mut self, key: &KeyEvent) -> DiffPanelAction {
        self.key_with_capacity(key, true, SingleKeyShortcuts::Enabled)
    }

    pub fn key_with_capacity(
        &mut self,
        key: &KeyEvent,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> DiffPanelAction {
        if key.kind == KeyEventKind::Release {
            return DiffPanelAction::None;
        }
        if self.editor.is_some() {
            return self.modal_key(key, has_capacity, shortcuts);
        }
        let pane_key = PaneKey::of(key, shortcuts);
        if !self.source_control.has_modal()
            && let Some(step) = DiffStep::of(pane_key)
        {
            self.step(step);
            return DiffPanelAction::None;
        }
        if self.source_control.is_open() {
            return self.drawer_key(key, shortcuts);
        }
        if pane_key == PaneKey::Shortcut('s') && key.kind == KeyEventKind::Press {
            return self.source_control.open().into();
        }
        if pane_key == PaneKey::Shortcut(DIFF_PANEL) {
            return DiffPanelAction::Close;
        }
        if pane_key == PaneKey::Bare(KeyCode::Esc) {
            if let PanelState::Loaded(loaded) = &mut self.state
                && let LoadedContent::Populated(rows) = &mut loaded.content
                && rows.is_selecting()
            {
                rows.clear_select();
                return DiffPanelAction::None;
            }
            return DiffPanelAction::Close;
        }
        if pane_key == PaneKey::Shortcut('r') && key.kind == KeyEventKind::Press {
            return self.run_command(DiffPanelCommand::Reload, has_capacity, shortcuts);
        }
        if pane_key == PaneKey::Shortcut('C') {
            return self.run_command(DiffPanelCommand::BrowseComments, has_capacity, shortcuts);
        }
        if pane_key == PaneKey::Shortcut('S') && key.kind == KeyEventKind::Press {
            return self.run_command(DiffPanelCommand::SendComments, has_capacity, shortcuts);
        }
        let body = self.content_body();
        if !matches!(
            self.state,
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(_),
                ..
            })
        ) {
            return DiffPanelAction::None;
        }
        self.ensure_comment_cache(usize::from(body.width));
        let PanelState::Loaded(loaded) = &mut self.state else {
            return DiffPanelAction::None;
        };
        let LoadedContent::Populated(rows) = &mut loaded.content else {
            return DiffPanelAction::None;
        };
        let patch = loaded.diff.patch();
        match pane_key {
            PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => {
                let comments = self
                    .comment_cache
                    .as_ref()
                    .expect("comment cache initialized");
                rows.move_by(patch, comments, 1, body);
            }
            PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => {
                let comments = self
                    .comment_cache
                    .as_ref()
                    .expect("comment cache initialized");
                rows.move_by(patch, comments, -1, body);
            }
            PaneKey::Bare(KeyCode::Enter) => {
                let comments = self
                    .comment_cache
                    .as_ref()
                    .expect("comment cache initialized");
                rows.toggle_fold_at_cursor(patch, comments, body);
            }
            PaneKey::Bare(KeyCode::Home) | PaneKey::Shortcut('g') => {
                let comments = self
                    .comment_cache
                    .as_ref()
                    .expect("comment cache initialized");
                rows.jump_start(patch, comments, body);
            }
            PaneKey::Bare(KeyCode::End) | PaneKey::Shortcut('G') => {
                let comments = self
                    .comment_cache
                    .as_ref()
                    .expect("comment cache initialized");
                rows.jump_end(patch, comments, body);
            }
            PaneKey::Shortcut('v') => {
                return self.run_command(DiffPanelCommand::ToggleSelect, has_capacity, shortcuts);
            }
            PaneKey::Shortcut('c') => {
                return self.run_command(DiffPanelCommand::AddComment, has_capacity, shortcuts);
            }
            PaneKey::Shortcut('i') => {
                return self.run_command(DiffPanelCommand::EditComment, has_capacity, shortcuts);
            }
            PaneKey::Bare(KeyCode::Delete | KeyCode::Backspace) | PaneKey::Shortcut('d')
                if key.kind == KeyEventKind::Press =>
            {
                return self.delete_comment_at_cursor(shortcuts);
            }
            PaneKey::Shortcut('u') if key.kind == KeyEventKind::Press => {
                return self.run_command(
                    DiffPanelCommand::UndoDeleteComment,
                    has_capacity,
                    shortcuts,
                );
            }
            _ => {}
        }
        DiffPanelAction::None
    }

    fn modal_key(
        &mut self,
        key: &KeyEvent,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> DiffPanelAction {
        let editor = self.editor.as_mut().expect("editor holds keys");
        match editor.key(key, &mut self.comments, has_capacity, shortcuts) {
            CommentOutcome::Continue => DiffPanelAction::None,
            CommentOutcome::Cancel => {
                self.editor = None;
                DiffPanelAction::None
            }
            CommentOutcome::Changed => {
                self.editor = None;
                self.keep_visible();
                DiffPanelAction::None
            }
            CommentOutcome::Deleted => {
                self.editor = None;
                self.keep_visible();
                DiffPanelAction::Info(comment_deleted_notice(shortcuts))
            }
            CommentOutcome::Restored => {
                self.keep_visible();
                DiffPanelAction::Info(COMMENT_RESTORED_NOTICE)
            }
            CommentOutcome::Notice(message) => DiffPanelAction::Notice(message),
        }
    }

    fn open_new_comment_editor(&mut self, shortcuts: SingleKeyShortcuts) -> DiffPanelAction {
        if self.comments.len() >= LOCAL_COMMENTS_MAX {
            return DiffPanelAction::Notice(comment_buffer_full_notice(shortcuts));
        }
        let PanelState::Loaded(loaded) = &mut self.state else {
            return DiffPanelAction::None;
        };
        let LoadedContent::Populated(rows) = &mut loaded.content else {
            return DiffPanelAction::None;
        };
        let Some(anchor) = rows.selected_comment_anchor(loaded.diff.patch()) else {
            return DiffPanelAction::Notice("select a diff line to add a comment".to_owned());
        };
        rows.clear_select();
        self.editor = Some(CommentDialog::draft(LocalDraft::Create(anchor)));
        DiffPanelAction::None
    }

    fn current_comment_id(&mut self) -> Option<CommentId> {
        let body_width = usize::from(self.content_body().width);
        self.ensure_comment_cache(body_width);
        self.cached_comment_at_cursor()
    }

    fn cached_comment_at_cursor(&self) -> Option<CommentId> {
        let PanelState::Loaded(loaded) = &self.state else {
            return None;
        };
        let LoadedContent::Populated(rows) = &loaded.content else {
            return None;
        };
        let comments = self
            .comment_cache
            .as_ref()
            .expect("comment cache initialized");
        comments
            .for_row(rows.current_row(), loaded.diff.patch())
            .next()
            .map(|comment| comment.id)
    }

    fn open_edit_comment_at_cursor(&mut self) {
        let Some(id) = self.current_comment_id() else {
            return;
        };
        let Some(comment) = self.comments.get(id) else {
            return;
        };
        self.editor = Some(CommentDialog::draft(LocalDraft::Edit(comment.clone())));
    }

    fn delete_comment_at_cursor(&mut self, shortcuts: SingleKeyShortcuts) -> DiffPanelAction {
        let Some(id) = self.current_comment_id() else {
            return DiffPanelAction::None;
        };
        if self.comments.delete(id) {
            self.keep_visible();
            return DiffPanelAction::Info(comment_deleted_notice(shortcuts));
        }
        DiffPanelAction::None
    }

    fn undo_delete_comment(&mut self, has_capacity: bool) -> DiffPanelAction {
        if !self.comments.can_undo() {
            return DiffPanelAction::None;
        }
        if self.comments.is_empty() && !has_capacity {
            return DiffPanelAction::Notice(WORKTREE_COMMENTS_LIMIT_NOTICE.to_owned());
        }
        match self.comments.undo_delete() {
            Ok(Some(_)) => {
                self.keep_visible();
                DiffPanelAction::Info(COMMENT_RESTORED_NOTICE)
            }
            Ok(None) => DiffPanelAction::None,
            Err(err) => DiffPanelAction::Notice(err.to_string()),
        }
    }

    fn send_comments(&self) -> DiffPanelAction {
        match self.comments.format_batch(luned::ANSWER_BYTES_MAX) {
            Ok(batch) => DiffPanelAction::SendComments(batch),
            Err(err) => DiffPanelAction::Notice(err.to_string()),
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent, at: Position) {
        if self.is_capturing_keys() {
            return;
        }
        let area = self.last_area;
        if area.is_empty() || !area.contains(at) {
            return;
        }
        let body = self.content_body();
        if body.is_empty() || !body.contains(at) {
            return;
        }
        if !matches!(
            self.state,
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(_),
                ..
            })
        ) {
            return;
        }
        self.ensure_comment_cache(usize::from(body.width));
        let comments = self
            .comment_cache
            .as_ref()
            .expect("comment cache initialized");
        let PanelState::Loaded(loaded) = &mut self.state else {
            return;
        };
        let LoadedContent::Populated(rows) = &mut loaded.content else {
            return;
        };
        let patch = loaded.diff.patch();
        match mouse.kind {
            MouseEventKind::ScrollDown => rows.move_by(patch, comments, 3, body),
            MouseEventKind::ScrollUp => rows.move_by(patch, comments, -3, body),
            MouseEventKind::Down(MouseButton::Left) => {
                assert!(at.y >= body.y, "body.contains guarantees y >= body.y");
                assert!(
                    at.y < body.bottom(),
                    "body.contains guarantees y < body.bottom()"
                );
                let offset = usize::from(at.y - body.y);
                rows.click_at(patch, comments, body, offset);
            }
            _ => {}
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        wall: SystemTime,
        shortcuts: SingleKeyShortcuts,
        has_free_agent: bool,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        self.last_area = area;
        if area.is_empty() {
            return (Cadence::default(), None);
        }
        let border_style = Style::new().fg(ACCENT);
        for y in area.top()..area.bottom() {
            buffer.set_string(area.x, y, "│", border_style);
        }
        let inner = inner_rect(area);
        if inner.is_empty() {
            return (Cadence::default(), None);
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
        let full_body = body_rect(inner);
        let (body, drawer_area) = self.source_control.split_body(full_body);
        let has_comments = !self.comments.is_empty();
        if matches!(
            self.state,
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(_),
                ..
            })
        ) {
            let cache_width = usize::from(self.content_body().width);
            self.ensure_comment_cache(cache_width);
        }
        let comment_cache = self.comment_cache.as_ref();
        let mut active_cursor: Option<crate::cursor::CursorPlacement> = None;
        let footer_mode = match &mut self.state {
            PanelState::Loading => {
                draw_status_header(buffer, header, &self.label, "loading…", moonlight::MUTE);
                if !body.is_empty() {
                    draw_message(buffer, body, "reading changes…", moonlight::MUTE);
                }
                FooterMode::Idle {
                    has_comments,
                    retry: false,
                }
            }
            PanelState::Failed { why, .. } => {
                draw_status_header(buffer, header, &self.label, "failed", moonlight::RED);
                if !body.is_empty() {
                    draw_message(buffer, body, why, moonlight::RED);
                }
                FooterMode::Idle {
                    has_comments,
                    retry: true,
                }
            }
            PanelState::Loaded(loaded) => {
                draw_loaded_header(
                    buffer,
                    header,
                    &self.label,
                    &loaded.diff,
                    loaded.stale.is_some(),
                    self.comments.len(),
                );
                let (banner, content_body) = split_stale_banner(body, loaded.stale.as_deref());
                if let Some((banner_area, why)) = banner {
                    draw_stale_banner(buffer, banner_area, why, shortcuts);
                }
                match &mut loaded.content {
                    LoadedContent::Empty => {
                        if !content_body.is_empty() {
                            draw_empty_diff(buffer, content_body, &loaded.diff);
                        }
                        FooterMode::Idle {
                            has_comments,
                            retry: loaded.stale.is_some(),
                        }
                    }
                    LoadedContent::Populated(rows) => {
                        let comments = comment_cache.expect("comment cache initialized");
                        assert_eq!(
                            comments.key.body_width,
                            usize::from(content_body.width),
                            "comment cache matches content body width"
                        );
                        rows.keep_visible(loaded.diff.patch(), comments, content_body);
                        if !content_body.is_empty() {
                            let active_y = draw_rows(
                                buffer,
                                content_body,
                                loaded.diff.patch(),
                                rows,
                                comments,
                            );
                            active_cursor = active_y.and_then(|y| {
                                crate::cursor::navigation_on_row(buffer, content_body, y)
                            });
                        }
                        if rows.is_selecting() {
                            FooterMode::Selecting
                        } else if loaded.stale.is_some() {
                            FooterMode::Stale { has_comments }
                        } else {
                            FooterMode::Normal { has_comments }
                        }
                    }
                }
            }
        };
        if !drawer_area.is_empty() {
            let drawer_cursor = self
                .source_control
                .draw_drawer(buffer, drawer_area, shortcuts);
            active_cursor = drawer_cursor.or(active_cursor);
        }
        if has_footer && !self.source_control.has_modal() {
            let effective_footer = if self.source_control.is_open() {
                FooterMode::SourceControl(self.source_control.footer_state())
            } else {
                footer_mode
            };
            draw_footer(buffer, footer, effective_footer, shortcuts);
        }
        if let Some(panel_editor) = &mut self.editor {
            return (
                Cadence::default(),
                panel_editor.draw(buffer, inner, shortcuts),
            );
        }
        if self.source_control.has_modal() {
            return self
                .source_control
                .draw_modal(buffer, inner, wall, has_free_agent, shortcuts);
        }
        (
            Cadence::default(),
            active_cursor.or_else(|| crate::cursor::navigation_on_row(buffer, inner, header.y)),
        )
    }

    fn content_body(&self) -> Rect {
        let full_body = body_rect(inner_rect(self.last_area));
        let (body, _) = self.source_control.split_body(full_body);
        let stale = match &self.state {
            PanelState::Loaded(loaded) => loaded.stale.as_deref(),
            PanelState::Loading | PanelState::Failed { .. } => None,
        };
        split_stale_banner(body, stale).1
    }

    fn drawer_key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> DiffPanelAction {
        let before = self.source_control.selected_path().map(str::to_owned);
        let action = self.source_control.key(key, shortcuts);
        let after = self.source_control.selected_path().map(str::to_owned);
        if after != before
            && let Some(selected) = after
        {
            self.with_rows(|rows, patch, comments, body| {
                rows.jump_to_path(patch, comments, &selected, body);
            });
        }
        action.into()
    }

    fn step(&mut self, step: DiffStep) {
        self.with_rows(|rows, patch, comments, body| {
            let page_rows = usize::from(body.height).max(1);
            let half_rows = page_rows.div_ceil(2);
            let page = isize::try_from(page_rows).expect("u16 body height fits in isize");
            let half = isize::try_from(half_rows).expect("u16 half height fits in isize");
            assert!(half >= 1, "half-page jump moves at least one row");
            assert!(half <= page, "half-page jump never exceeds full page");
            match step {
                DiffStep::NextFile => rows.jump_file(patch, comments, true, body),
                DiffStep::PreviousFile => rows.jump_file(patch, comments, false, body),
                DiffStep::PageDown => rows.move_by(patch, comments, page, body),
                DiffStep::PageUp => rows.move_by(patch, comments, -page, body),
                DiffStep::HalfPageDown => rows.move_by(patch, comments, half, body),
                DiffStep::HalfPageUp => rows.move_by(patch, comments, -half, body),
            }
        });
    }

    fn with_rows(&mut self, act: impl FnOnce(&mut populated::Rows, &Patch, &CommentCache, Rect)) {
        let body = self.content_body();
        if !matches!(
            self.state,
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(_),
                ..
            })
        ) {
            return;
        }
        self.ensure_comment_cache(usize::from(body.width));
        if let PanelState::Loaded(loaded) = &mut self.state
            && let LoadedContent::Populated(rows) = &mut loaded.content
        {
            let comments = self
                .comment_cache
                .as_ref()
                .expect("comment cache initialized");
            act(rows, loaded.diff.patch(), comments, body);
        }
    }

    fn ensure_comment_cache(&mut self, body_width: usize) {
        let key = CommentCacheKey {
            body_width,
            comment_revision: self.comments.revision(),
        };
        let hit = self
            .comment_cache
            .as_ref()
            .is_some_and(|cache| cache.key == key);
        if !hit {
            #[cfg(test)]
            {
                self.comment_cache_rebuilds += 1;
            }
            self.comment_cache = Some(build_comment_cache(&self.comments, key));
        }
    }

    fn keep_visible(&mut self) {
        let body = self.content_body();
        if !matches!(
            self.state,
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(_),
                ..
            })
        ) {
            return;
        }
        self.ensure_comment_cache(usize::from(body.width));
        let comments = self
            .comment_cache
            .as_ref()
            .expect("comment cache initialized");
        if let PanelState::Loaded(loaded) = &mut self.state {
            loaded.keep_visible(comments, body);
        }
    }

    #[cfg(test)]
    pub(crate) fn cursor_location(&self) -> Option<(String, Option<u32>, Option<u32>)> {
        let PanelState::Loaded(loaded) = &self.state else {
            return None;
        };
        let LoadedContent::Populated(rows) = &loaded.content else {
            return None;
        };
        let PanelRow::File(row) = rows.current_row() else {
            return None;
        };
        let diff_patch = loaded.diff.patch();
        let file = &diff_patch.files[row.file_index()];
        let file_path = file.path().as_str().to_owned();
        match row {
            FileRow::Code(CodeRowAddress::Context(address)) => {
                let line = address.get(file);
                Some((file_path, Some(line.old_line), Some(line.new_line)))
            }
            FileRow::Code(CodeRowAddress::Deleted(address)) => {
                let line = address.get(file);
                Some((file_path, Some(line.line), None))
            }
            FileRow::Code(CodeRowAddress::Added(address)) => {
                let line = address.get(file);
                Some((file_path, None, Some(line.line)))
            }
            FileRow::FileHeader { .. } | FileRow::HunkHeader { .. } | FileRow::Notice { .. } => {
                Some((file_path, None, None))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_folded(&self, path: &str) -> bool {
        let PanelState::Loaded(loaded) = &self.state else {
            return false;
        };
        let LoadedContent::Populated(rows) = &loaded.content else {
            return false;
        };
        rows.is_folded_str(path)
    }

    #[cfg(test)]
    pub(crate) fn row_count(&self) -> usize {
        match &self.state {
            PanelState::Loaded(loaded) => match &loaded.content {
                LoadedContent::Populated(rows) => rows.rows().len(),
                LoadedContent::Empty => 0,
            },
            PanelState::Loading | PanelState::Failed { .. } => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn cursor(&self) -> usize {
        match &self.state {
            PanelState::Loaded(loaded) => match &loaded.content {
                LoadedContent::Populated(rows) => rows.cursor(),
                LoadedContent::Empty => 0,
            },
            PanelState::Loading | PanelState::Failed { .. } => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_stale(&self) -> bool {
        matches!(&self.state, PanelState::Loaded(loaded) if loaded.stale.is_some())
    }

    #[cfg(test)]
    pub(crate) fn stale_reason(&self) -> Option<&str> {
        match &self.state {
            PanelState::Loaded(loaded) => loaded.stale.as_deref(),
            PanelState::Loading | PanelState::Failed { .. } => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn failed_reason(&self) -> Option<&str> {
        match &self.state {
            PanelState::Failed { why, .. } => Some(why.as_str()),
            PanelState::Loading | PanelState::Loaded(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn label(&self) -> &str {
        self.label.as_str()
    }
}

fn row_at_body_offset(
    rows: &populated::Rows,
    patch: &Patch,
    comments: &CommentCache,
    body: Rect,
    target_offset: usize,
) -> Option<usize> {
    let body_height = usize::from(body.height);
    let body_width = usize::from(body.width);
    assert!(target_offset < body_height, "click offset lies inside body");
    let mut visual_row = 0usize;
    for (row_index, &row) in rows.rows().iter().enumerate().skip(rows.scroll()) {
        if visual_row >= body_height {
            break;
        }
        let height = row_visual_height(row, patch, comments, body_width);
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

fn split_stale_banner(body: Rect, stale: Option<&str>) -> (Option<(Rect, &str)>, Rect) {
    let Some(why) = stale else {
        return (None, body);
    };
    if body.is_empty() {
        return (None, body);
    }
    let banner = Rect::new(body.x, body.y, body.width, 1);
    let rest = if body.height > 1 {
        Rect::new(body.x, body.y + 1, body.width, body.height - 1)
    } else {
        Rect::default()
    };
    assert_eq!(banner.height, 1, "stale banner occupies one row");
    assert_eq!(
        banner.height + rest.height,
        body.height,
        "stale banner and content partition body height"
    );
    if !rest.is_empty() {
        assert_eq!(
            rest.y,
            banner.bottom(),
            "content body starts directly below stale banner"
        );
    }
    (Some((banner, why)), rest)
}

fn build_rows(patch: &Patch, folded: &BTreeSet<FilePath>) -> Vec<PanelRow> {
    assert!(
        patch.files.len() <= lune_diff::patch::FILES_MAX,
        "patch files stay within FILES_MAX"
    );
    let mut rows = Vec::new();
    for (file_index, file) in patch.files.iter().enumerate() {
        rows.push(PanelRow::File(FileRow::FileHeader { file_index }));
        if folded.contains(file.path()) {
            continue;
        }
        match &file.body {
            FileBody::Binary => rows.push(PanelRow::File(FileRow::Notice {
                file_index,
                kind: NoticeKind::Binary,
            })),
            FileBody::Text(hunks) if hunks.is_empty() => {
                let kind = match file.change {
                    FileChange::Renamed { .. } => NoticeKind::RenamedWithoutChanges,
                    FileChange::Added(_) | FileChange::Deleted(_) => NoticeKind::EmptyFile,
                    FileChange::Modified(_) => NoticeKind::NoLineChanges,
                };
                rows.push(PanelRow::File(FileRow::Notice { file_index, kind }));
            }
            FileBody::Text(hunks) => {
                for (hunk_index, hunk) in hunks.iter().enumerate() {
                    rows.push(PanelRow::File(FileRow::HunkHeader {
                        file_index,
                        hunk_index,
                    }));
                    for (block_index, block) in hunk.blocks.iter().enumerate() {
                        match block {
                            Block::Context(lines) => {
                                for line_index in 0..lines.len() {
                                    rows.push(PanelRow::File(FileRow::Code(
                                        CodeRowAddress::Context(ContextAddress::new(
                                            file_index,
                                            hunk_index,
                                            block_index,
                                            line_index,
                                        )),
                                    )));
                                }
                            }
                            Block::Changed(changed) => {
                                for line_index in 0..changed.deleted().len() {
                                    rows.push(PanelRow::File(FileRow::Code(
                                        CodeRowAddress::Deleted(DeletedAddress::new(
                                            file_index,
                                            hunk_index,
                                            block_index,
                                            line_index,
                                        )),
                                    )));
                                }
                                for line_index in 0..changed.added().len() {
                                    rows.push(PanelRow::File(FileRow::Code(
                                        CodeRowAddress::Added(AddedAddress::new(
                                            file_index,
                                            hunk_index,
                                            block_index,
                                            line_index,
                                        )),
                                    )));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if !patch.files.is_empty() && patch.truncated {
        rows.push(PanelRow::Truncated);
        assert!(
            matches!(rows.last(), Some(PanelRow::Truncated)),
            "truncated non-empty patch ends with truncated row"
        );
    }
    assert_eq!(
        rows.is_empty(),
        patch.files.is_empty(),
        "non-empty patch emits at least one file header row"
    );
    rows
}

fn row_anchor(row: PanelRow, patch: &Patch) -> RowAnchor {
    let PanelRow::File(row) = row else {
        return RowAnchor::Truncated;
    };
    let file_index = row.file_index();
    assert!(
        file_index < patch.files.len(),
        "panel row references an existing file"
    );
    let file = &patch.files[file_index];
    let file_path = file.path().clone();
    let kind = match row {
        FileRow::FileHeader { .. } => FileAnchor::File,
        FileRow::Notice { .. } => FileAnchor::Notice,
        FileRow::HunkHeader { hunk_index, .. } => {
            let hunks = file.hunks();
            assert!(
                hunk_index < hunks.len(),
                "hunk header row references an existing hunk"
            );
            let hunk = &hunks[hunk_index];
            FileAnchor::Hunk {
                old_start: hunk.old_start,
                new_start: hunk.new_start,
            }
        }
        FileRow::Code(CodeRowAddress::Context(address)) => {
            let line = address.get(file);
            FileAnchor::Line(LineAnchor::Context {
                old_line: line.old_line,
                new_line: line.new_line,
            })
        }
        FileRow::Code(CodeRowAddress::Deleted(address)) => {
            let line = address.get(file);
            FileAnchor::Line(LineAnchor::Deleted {
                old_line: line.line,
            })
        }
        FileRow::Code(CodeRowAddress::Added(address)) => {
            let line = address.get(file);
            FileAnchor::Line(LineAnchor::Added {
                new_line: line.line,
            })
        }
    };
    RowAnchor::InFile {
        path: file_path,
        kind,
    }
}

fn resolve_anchor(anchor: &RowAnchor, patch: &Patch, rows: &[PanelRow]) -> Option<usize> {
    let RowAnchor::InFile {
        path: anchor_path,
        kind,
    } = anchor
    else {
        return rows
            .iter()
            .position(|row| matches!(row, PanelRow::Truncated));
    };
    let file_index = patch
        .files
        .iter()
        .position(|file| file.path() == anchor_path)?;
    let file = &patch.files[file_index];
    let file_header = rows.iter().position(|row| {
        matches!(
            row,
            PanelRow::File(FileRow::FileHeader {
                file_index: row_file_index
            }) if *row_file_index == file_index
        )
    });
    match kind {
        FileAnchor::File => file_header,
        FileAnchor::Notice => rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    PanelRow::File(FileRow::Notice {
                        file_index: row_file_index,
                        ..
                    }) if *row_file_index == file_index
                )
            })
            .or(file_header),
        FileAnchor::Hunk {
            old_start,
            new_start,
        } => {
            let exact = rows.iter().position(|row| {
                let PanelRow::File(FileRow::HunkHeader {
                    file_index: row_file_index,
                    hunk_index,
                }) = *row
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
                            let PanelRow::File(FileRow::HunkHeader {
                                file_index: row_file_index,
                                hunk_index,
                            }) = *row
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
        FileAnchor::Line(line) => {
            resolve_line_anchor(file_index, file, *line, rows).or(file_header)
        }
    }
}

fn resolve_line_anchor(
    file_index: usize,
    file: &FilePatch,
    target: LineAnchor,
    rows: &[PanelRow],
) -> Option<usize> {
    let mut best_same_line: Option<usize> = None;
    let mut nearest: Option<(u32, usize)> = None;
    for (position, &row) in rows.iter().enumerate() {
        let PanelRow::File(file_row) = row else {
            continue;
        };
        if file_row.file_index() != file_index {
            continue;
        }
        let candidate = match file_row {
            FileRow::Code(CodeRowAddress::Context(address)) => {
                let line = address.get(file);
                LineAnchor::Context {
                    old_line: line.old_line,
                    new_line: line.new_line,
                }
            }
            FileRow::Code(CodeRowAddress::Deleted(address)) => {
                let line = address.get(file);
                LineAnchor::Deleted {
                    old_line: line.line,
                }
            }
            FileRow::Code(CodeRowAddress::Added(address)) => {
                let line = address.get(file);
                LineAnchor::Added {
                    new_line: line.line,
                }
            }
            FileRow::FileHeader { .. } | FileRow::HunkHeader { .. } | FileRow::Notice { .. } => {
                continue;
            }
        };
        if target.same_line(candidate) {
            if target.same_kind(candidate) {
                return Some(position);
            }
            if best_same_line.is_none() {
                best_same_line = Some(position);
            }
        }
        if let Some(delta) = target.distance_to(candidate)
            && nearest.is_none_or(|(best, _)| delta < best)
        {
            nearest = Some((delta, position));
        }
    }
    best_same_line.or_else(|| nearest.map(|(_, position)| position))
}

fn compact_comment_body_cols(width: usize) -> usize {
    width.saturating_sub(3).max(1)
}

fn row_visual_height(row: PanelRow, patch: &Patch, comments: &CommentCache, width: usize) -> usize {
    let base = match row {
        PanelRow::File(FileRow::FileHeader { file_index }) => {
            assert!(
                file_index < patch.files.len(),
                "file header row references an existing file"
            );
            file_header_height(&patch.files[file_index], width)
        }
        _ => 1,
    };
    let extra: usize = comments
        .for_row(row, patch)
        .map(CachedComment::visual_height)
        .sum();
    base.saturating_add(extra)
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

fn draw_status_header(buffer: &mut Buffer, area: Rect, label: &Said, status: &str, fg: Color) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let label = label.as_str();
    let full = format!(" diff: {label} · {status}");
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
    buffer.set_stringn(area.x, area.y, &text, width, Style::new().fg(fg).bg(bg));
}

#[derive(Clone, Copy)]
enum FooterMode {
    Selecting,
    SourceControl(DrawerFooterState),
    Idle { has_comments: bool, retry: bool },
    Stale { has_comments: bool },
    Normal { has_comments: bool },
}

#[derive(Clone, Copy)]
struct StatusTags {
    items: [(&'static str, Color); 2],
    len: usize,
}

impl StatusTags {
    fn new(stale: bool, truncated: bool, compact: bool) -> StatusTags {
        let mut items = [("", Color::Reset); 2];
        let mut len = 0usize;
        if stale {
            let label = if compact { " stale" } else { " · stale" };
            items[len] = (label, moonlight::RED);
            len += 1;
        }
        if truncated {
            let label = if compact { " trunc" } else { " · truncated" };
            items[len] = (label, moonlight::YELLOW);
            len += 1;
        }
        assert!(len <= items.len(), "status tags stay bounded at two items");
        StatusTags { items, len }
    }

    fn as_slice(&self) -> &[(&'static str, Color)] {
        &self.items[..self.len]
    }

    fn width(&self) -> usize {
        self.as_slice().iter().map(|(tag, _)| tag.width()).sum()
    }
}

#[derive(Clone, Copy)]
enum HeaderLeading {
    Prefix,
    Space,
    None,
}

#[derive(Clone, Copy)]
enum HeaderDetail {
    StatsAndCount,
    StatsOnly,
    TitleOnly,
}

#[derive(Clone, Copy)]
enum HeaderTags {
    Full,
    Compact,
}

struct HeaderLayout {
    leading: HeaderLeading,
    detail: HeaderDetail,
    tags: HeaderTags,
    show_notes: bool,
    rendered_title: String,
}

fn draw_loaded_header(
    buffer: &mut Buffer,
    area: Rect,
    label: &Said,
    diff: &LoadedDiff,
    stale: bool,
    comment_count: usize,
) {
    assert_eq!(area.height, 1, "loaded header draws into a single row");
    let background = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(background));
    let width = usize::from(area.width);
    if width == 0 {
        return;
    }
    let patch = diff.patch();
    let title = label.as_str();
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
    let full_tags = StatusTags::new(stale, patch.truncated, false);
    let compact_tags = StatusTags::new(stale, patch.truncated, true);
    let notes_text = if comment_count > 0 {
        let word = if comment_count == 1 { "note" } else { "notes" };
        Some(format!(" · {comment_count} {word}"))
    } else {
        None
    };

    let prefix_width = " diff: ".width();
    let title_width = title.width();
    let stats_width = stats_text.as_ref().map_or(0, |(added, deleted)| {
        2 + added.width() + 1 + deleted.width()
    });
    let count_width = count_text.width();
    let notes_width = notes_text.as_ref().map_or(0, |text| text.width());
    let full_tags_width = full_tags.width();
    let compact_tags_width = compact_tags.width();
    let has_notes = notes_text.is_some();

    let layout =
        if prefix_width + title_width + stats_width + count_width + full_tags_width + notes_width
            <= width
        {
            HeaderLayout {
                leading: HeaderLeading::Prefix,
                detail: HeaderDetail::StatsAndCount,
                tags: HeaderTags::Full,
                show_notes: has_notes,
                rendered_title: title.to_owned(),
            }
        } else if prefix_width + title_width + stats_width + full_tags_width + notes_width <= width
        {
            HeaderLayout {
                leading: HeaderLeading::Prefix,
                detail: HeaderDetail::StatsOnly,
                tags: HeaderTags::Full,
                show_notes: has_notes,
                rendered_title: title.to_owned(),
            }
        } else if prefix_width + title_width + full_tags_width + notes_width <= width {
            HeaderLayout {
                leading: HeaderLeading::Prefix,
                detail: HeaderDetail::TitleOnly,
                tags: HeaderTags::Full,
                show_notes: has_notes,
                rendered_title: title.to_owned(),
            }
        } else if 1 + title_width + full_tags_width + notes_width <= width {
            HeaderLayout {
                leading: HeaderLeading::Space,
                detail: HeaderDetail::TitleOnly,
                tags: HeaderTags::Full,
                show_notes: has_notes,
                rendered_title: title.to_owned(),
            }
        } else if compact_tags_width < full_tags_width
            && 1 + title_width + compact_tags_width + notes_width <= width
        {
            HeaderLayout {
                leading: HeaderLeading::Space,
                detail: HeaderDetail::TitleOnly,
                tags: HeaderTags::Compact,
                show_notes: has_notes,
                rendered_title: title.to_owned(),
            }
        } else if has_notes && 1 + 2 + compact_tags_width + notes_width <= width {
            let title_budget = width - 1 - compact_tags_width - notes_width;
            let fitted = truncate_with_ellipsis(title, title_budget);
            HeaderLayout {
                leading: HeaderLeading::Space,
                detail: HeaderDetail::TitleOnly,
                tags: if compact_tags_width > 0 {
                    HeaderTags::Compact
                } else {
                    HeaderTags::Full
                },
                show_notes: true,
                rendered_title: fitted,
            }
        } else if compact_tags_width > 0 {
            let remaining = width.saturating_sub(compact_tags_width);
            let title_budget = remaining.saturating_sub(1);
            let fitted = if title_budget > 0 {
                truncate_with_ellipsis(title, title_budget)
            } else {
                String::new()
            };
            let leading = if fitted.is_empty() {
                HeaderLeading::None
            } else {
                HeaderLeading::Space
            };
            HeaderLayout {
                leading,
                detail: HeaderDetail::TitleOnly,
                tags: HeaderTags::Compact,
                show_notes: false,
                rendered_title: fitted,
            }
        } else {
            let title_budget = width.saturating_sub(1).max(1);
            let fitted = truncate_with_ellipsis(title, title_budget);
            let leading = if fitted.width() < width {
                HeaderLeading::Space
            } else {
                HeaderLeading::None
            };
            HeaderLayout {
                leading,
                detail: HeaderDetail::TitleOnly,
                tags: HeaderTags::Full,
                show_notes: false,
                rendered_title: fitted,
            }
        };

    let mut spans = Vec::new();
    let chosen_tags = match layout.tags {
        HeaderTags::Full => full_tags.as_slice(),
        HeaderTags::Compact => compact_tags.as_slice(),
    };
    match layout.leading {
        HeaderLeading::Prefix => {
            spans.push(Span::styled(
                " diff: ",
                Style::new()
                    .fg(ACCENT)
                    .bg(background)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        HeaderLeading::Space => {
            spans.push(Span::styled(" ", Style::new().bg(background)));
        }
        HeaderLeading::None => {}
    }
    if !layout.rendered_title.is_empty() {
        spans.push(Span::styled(
            layout.rendered_title,
            Style::new()
                .fg(moonlight::TEXT)
                .bg(background)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if matches!(
        layout.detail,
        HeaderDetail::StatsAndCount | HeaderDetail::StatsOnly
    ) && let Some((added, deleted)) = stats_text
    {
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
    if matches!(layout.detail, HeaderDetail::StatsAndCount) {
        spans.push(Span::styled(
            count_text,
            Style::new().fg(moonlight::MUTE).bg(background),
        ));
    }
    for (index, &(tag, color)) in chosen_tags.iter().enumerate() {
        let rendered = if spans.is_empty() && index == 0 {
            tag.trim_start()
        } else {
            tag
        };
        spans.push(Span::styled(
            rendered,
            Style::new().fg(color).bg(background),
        ));
    }
    if layout.show_notes
        && let Some(notes) = notes_text
    {
        spans.push(Span::styled(
            notes,
            Style::new()
                .fg(moonlight::CYAN)
                .bg(background)
                .add_modifier(Modifier::BOLD),
        ));
    }
    buffer.set_line(area.x, area.y, &Line::from(spans), area.width);
}

fn draw_stale_banner(buffer: &mut Buffer, area: Rect, why: &str, shortcuts: SingleKeyShortcuts) {
    assert_eq!(area.height, 1, "stale banner draws into a single row");
    let background = DELETED_BACKGROUND;
    let style = Style::new().fg(moonlight::RED).bg(background);
    fill_row(buffer, area, style);
    let width = usize::from(area.width);
    if width == 0 {
        return;
    }
    let sanitized = sanitize_display(why);
    let clean: String = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !clean.chars().any(char::is_control),
        "sanitized stale banner reason contains no control characters"
    );
    let suffix = menu::pane_key_label('r', shortcuts)
        .map_or_else(String::new, |retry| format!(" · {retry} retry"));
    let compact_retry = format!(" stale{suffix}");
    let text = if clean.is_empty() {
        if compact_retry.width() <= width {
            compact_retry
        } else {
            " stale".to_owned()
        }
    } else {
        let prefix = " stale: ";
        let full = format!("{prefix}{clean}{suffix}");
        if full.width() <= width {
            full
        } else if prefix.width() + 1 + suffix.width() <= width {
            let budget = width - prefix.width() - suffix.width();
            let trimmed = truncate_with_ellipsis(&clean, budget);
            format!("{prefix}{trimmed}{suffix}")
        } else if compact_retry.width() <= width {
            compact_retry
        } else {
            format!("{prefix}{clean}")
        }
    };
    buffer.set_stringn(area.x, area.y, &text, width, style);
}

fn draw_footer(buffer: &mut Buffer, area: Rect, mode: FooterMode, shortcuts: SingleKeyShortcuts) {
    let background = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(background));
    let width = usize::from(area.width);
    let (tiers, fg): (&[&'static str], Color) = match mode {
        FooterMode::Selecting => (
            &[
                " VISUAL · j/k extend · c comment · Esc clear",
                " VISUAL · c comment · Esc",
                " VISUAL",
            ],
            moonlight::MAUVE,
        ),
        FooterMode::Idle {
            has_comments: false,
            retry: true,
        } => (
            &[
                " s git · r retry · D/Esc close",
                " s git · r retry · Esc",
                " r retry · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::SourceControl(DrawerFooterState::ReloadOnly) => (
            &[
                " r reload · s/Esc close",
                " r reload · Esc",
                " Esc close",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::SourceControl(DrawerFooterState::Failed) => (
            &[
                " r retry · s/Esc close",
                " r retry · Esc",
                " Esc close",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::SourceControl(DrawerFooterState::Clean) => (
            &[
                " A amend · p push · P PR · r reload · s/Esc close",
                " p push · P PR · r reload · s/Esc close",
                " p push · P PR · r reload · Esc",
                " r reload · s/Esc close",
                " r reload · Esc",
                " Esc close",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::SourceControl(DrawerFooterState::Populated(StageChange::Stage)) => (
            &[
                " Enter stage · a all · U unstage · c commit · A amend · p push · P PR · r reload · s/Esc close",
                " Enter stage · c commit · A amend · p push · P PR · r reload · s/Esc close",
                " Enter stage · c commit · p push · P PR · r reload · s/Esc close",
                " Enter stage · c commit · p push · P PR · s/Esc close",
                " c commit · p push · P PR · r reload · Esc",
                " c commit · p push · P PR · Esc",
                " r reload · s/Esc close",
                " r reload · Esc",
                " Esc close",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::SourceControl(DrawerFooterState::Populated(StageChange::Unstage)) => (
            &[
                " Enter unstage · a all · U unstage all · c commit · A amend · p push · P PR · r reload · s/Esc",
                " Enter unstage · c commit · A amend · p push · P PR · r reload · s/Esc close",
                " Enter unstage · c commit · p push · P PR · r reload · s/Esc close",
                " Enter unstage · c commit · p push · P PR · s/Esc close",
                " c commit · p push · P PR · r reload · Esc",
                " c commit · p push · P PR · Esc",
                " r reload · s/Esc close",
                " r reload · Esc",
                " Esc close",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Idle {
            has_comments: true,
            retry: true,
        } => (
            &[
                " C list · S send · s git · r retry · D/Esc close",
                " C list · S send · s git · r retry · Esc",
                " C list · S send · r retry · Esc",
                " C list · S send · Esc",
                " r retry · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Idle {
            has_comments: true,
            retry: false,
        } => (
            &[
                " C list · S send · s git · r reload · D/Esc close",
                " C list · S send · s git · r reload · Esc",
                " C list · S send · r reload · Esc",
                " C list · S send · Esc",
                " r reload · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Idle {
            has_comments: false,
            retry: false,
        } => (
            &[
                " s git · r reload · D/Esc close",
                " s git · r reload · Esc",
                " r reload · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Stale { has_comments: true } => (
            &[
                " j/k move · v sel · c note · C list · S send · s git · r retry · Esc close",
                " v sel · c note · C list · S send · s git · r retry · Esc",
                " C list · S send · s git · r retry · Esc",
                " C list · S send · r retry · Esc",
                " r retry · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Stale {
            has_comments: false,
        } => (
            &[
                " j/k move · v sel · c note · Enter fold · n/N file · s git · r retry · D/Esc close",
                " j/k · Enter fold · n/N · s git · r retry · Esc",
                " j/k · s git · r retry · Esc",
                " j/k · r retry · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Normal { has_comments: true } => (
            &[
                " j/k move · v sel · c note · i edit · d del · C list · S send · s git · r reload · Esc close",
                " v sel · c note · i/d · C list · S send · s git · r reload · Esc",
                " C list · S send · s git · r reload · Esc",
                " C list · S send · r reload · Esc",
                " C list · S send · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
        FooterMode::Normal {
            has_comments: false,
        } => (
            &[
                " j/k move · v sel · c note · Enter fold · n/N file · s git · r reload · D/Esc close",
                " j/k · v sel · c note · n/N · s git · r reload · Esc",
                " j/k · c note · s git · r reload · Esc",
                " j/k · s git · r reload · Esc",
                " j/k · r reload · Esc",
                " r · Esc",
                " Esc",
            ],
            moonlight::MUTE,
        ),
    };
    let text = tiers
        .iter()
        .map(|tier| menu::pane_hints(tier, shortcuts))
        .find(|tier| tier.width() <= width)
        .unwrap_or(Cow::Borrowed("Esc"));
    buffer.set_stringn(
        area.x,
        area.y,
        text,
        width,
        Style::new().fg(fg).bg(background),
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

fn draw_rows(
    buffer: &mut Buffer,
    body: Rect,
    patch: &Patch,
    rows: &populated::Rows,
    comments: &CommentCache,
) -> Option<u16> {
    let width = usize::from(body.width);
    let selection = rows.selection_range();
    let mut y = body.top();
    let mut active_y = None;
    for (row_index, &row) in rows.rows().iter().enumerate().skip(rows.scroll()) {
        if y >= body.bottom() {
            break;
        }
        let active = row_index == rows.cursor();
        if active {
            active_y = Some(y);
        }
        let selected = selection
            .as_ref()
            .is_some_and(|range| range.contains(&row_index));
        match row {
            PanelRow::File(FileRow::FileHeader { file_index }) => {
                assert!(
                    file_index < patch.files.len(),
                    "file header row references an existing file"
                );
                let file = &patch.files[file_index];
                let folded = rows.is_folded(file.path());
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
            PanelRow::File(FileRow::HunkHeader {
                file_index,
                hunk_index,
            }) => {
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
            PanelRow::File(FileRow::Code(address)) => {
                draw_addressed_code_row(
                    buffer,
                    Rect::new(body.x, y, body.width, 1),
                    patch,
                    address,
                    crate::indicators::DiffRowMark::of(active, selected),
                );
                y += 1;
            }
            PanelRow::File(FileRow::Notice { file_index, kind }) => {
                assert!(
                    file_index < patch.files.len(),
                    "notice row references an existing file"
                );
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
                let message = notice_text(kind, width);
                buffer.set_stringn(
                    body.x,
                    y,
                    message,
                    width,
                    Style::new().fg(moonlight::MUTE).bg(background),
                );
                y += 1;
            }
            PanelRow::Truncated => {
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
                let message = truncated_row_text(width);
                buffer.set_stringn(
                    body.x,
                    y,
                    message,
                    width,
                    Style::new().fg(moonlight::YELLOW).bg(background),
                );
                y += 1;
            }
        }
        let attached = comments.for_row(row, patch);
        if !attached.is_empty() && y < body.bottom() {
            draw_compact_comments(buffer, body, &mut y, attached, active);
        }
    }
    assert!(y <= body.bottom(), "drawn rows never overflow body");
    active_y
}

fn truncated_row_text(width: usize) -> &'static str {
    let tiers = [
        "  diff truncated (size or line limit reached)",
        "  diff truncated (limit reached)",
        " diff truncated",
        " truncated",
    ];
    let fallback = "truncated";
    let chosen = tiers
        .into_iter()
        .find(|tier| tier.width() <= width)
        .unwrap_or(fallback);
    if width >= fallback.width() {
        assert!(
            chosen.width() <= width,
            "selected truncation message fits within width"
        );
    }
    chosen
}

fn draw_compact_comments(
    buffer: &mut Buffer,
    body: Rect,
    y: &mut u16,
    comments: RowComments<'_>,
    active: bool,
) {
    let width = usize::from(body.width);
    let bar_fg = if active {
        moonlight::CYAN
    } else {
        moonlight::BLUE
    };
    let bg = if active {
        CURSOR_BACKGROUND
    } else {
        HEADER_BACKGROUND
    };
    let cue = crate::indicators::comment_focus_cue(active);
    let bar_style = Style::new().fg(bar_fg).bg(bg);
    let mut header_style = Style::new().fg(moonlight::CYAN).bg(bg);
    if cue.header_bold {
        header_style = header_style.add_modifier(Modifier::BOLD);
    }
    let text_style = Style::new().fg(moonlight::TEXT).bg(bg);
    for comment in comments {
        if *y >= body.bottom() {
            break;
        }
        fill_row(
            buffer,
            Rect::new(body.x, *y, body.width, 1),
            Style::new().bg(bg),
        );
        buffer.set_stringn(body.x, *y, cue.bar, width, bar_style);
        if body.width > 1 {
            let room = width - 1;
            let label = comment.header.trim_start();
            let prefixed = format!(" {}{label}", cue.header_prefix);
            let header = if prefixed.width() <= room {
                prefixed.as_str()
            } else {
                comment.header.as_str()
            };
            buffer.set_stringn(body.x + 1, *y, header, room, header_style);
        }
        *y += 1;
        for line in &comment.wrapped_body {
            if *y >= body.bottom() {
                break;
            }
            fill_row(
                buffer,
                Rect::new(body.x, *y, body.width, 1),
                Style::new().bg(bg),
            );
            buffer.set_stringn(body.x, *y, cue.bar, width, bar_style);
            if body.width > 2 {
                buffer.set_stringn(body.x + 2, *y, line, width.saturating_sub(2), text_style);
            }
            *y += 1;
        }
    }
}

fn notice_text(kind: NoticeKind, width: usize) -> &'static str {
    let (full, short) = match kind {
        NoticeKind::Binary => ("  binary file", " binary"),
        NoticeKind::RenamedWithoutChanges => ("  renamed (no line changes)", " renamed"),
        NoticeKind::EmptyFile => ("  empty file", " empty"),
        NoticeKind::NoLineChanges => ("  no line changes", " unchanged"),
    };
    if full.width() <= width { full } else { short }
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

fn truncate_to_width(text: &str, max_width: usize) -> (String, usize) {
    let mut output = String::new();
    let mut used = 0usize;
    for grapheme in text.graphemes(true) {
        let grapheme_width = grapheme.width();
        if used.saturating_add(grapheme_width) > max_width {
            break;
        }
        output.push_str(grapheme);
        used += grapheme_width;
    }
    assert!(used <= max_width, "truncated text stays within max_width");
    (output, used)
}

fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width == 1 {
        return "…".to_owned();
    }
    let (mut prefix, used) = truncate_to_width(text, max_width - 1);
    assert!(
        used < max_width,
        "ellipsized prefix leaves room for trailing ellipsis"
    );
    prefix.push('…');
    assert!(
        prefix.width() <= max_width,
        "ellipsized text stays within max_width"
    );
    prefix
}

fn draw_addressed_code_row(
    buffer: &mut Buffer,
    area: Rect,
    patch: &Patch,
    address: CodeRowAddress,
    mark: crate::indicators::DiffRowMark,
) {
    let file_index = address.file();
    assert!(
        file_index < patch.files.len(),
        "{} row references an existing file",
        address.label()
    );
    let file = &patch.files[file_index];
    let (line_number, sign, text, unmarked_style) = match address {
        CodeRowAddress::Context(address) => {
            let line = address.get(file);
            (
                line.new_line,
                ' ',
                line.text.as_str(),
                CodeRowStyle {
                    text: moonlight::TEXT,
                    gutter: moonlight::MUTE,
                    background: Color::Reset,
                },
            )
        }
        CodeRowAddress::Deleted(address) => {
            let line = address.get(file);
            (
                line.line,
                '-',
                line.text.as_str(),
                CodeRowStyle {
                    text: moonlight::RED,
                    gutter: moonlight::RED,
                    background: DELETED_BACKGROUND,
                },
            )
        }
        CodeRowAddress::Added(address) => {
            let line = address.get(file);
            (
                line.line,
                '+',
                line.text.as_str(),
                CodeRowStyle {
                    text: moonlight::GREEN,
                    gutter: moonlight::GREEN,
                    background: ADDED_BACKGROUND,
                },
            )
        }
    };
    let background = match mark {
        crate::indicators::DiffRowMark::Cursor | crate::indicators::DiffRowMark::CursorSelected => {
            CURSOR_BACKGROUND
        }
        crate::indicators::DiffRowMark::Selected => SELECT_BACKGROUND,
        crate::indicators::DiffRowMark::None => unmarked_style.background,
    };
    draw_code_row(
        buffer,
        area,
        line_number,
        sign,
        text,
        mark,
        CodeRowStyle {
            background,
            ..unmarked_style
        },
    );
}

fn draw_code_row(
    buffer: &mut Buffer,
    area: Rect,
    line_number: u32,
    sign: char,
    text: &str,
    mark: crate::indicators::DiffRowMark,
    style: CodeRowStyle,
) {
    assert_eq!(area.height, 1, "code row draws into a single row");
    fill_row(buffer, area, Style::new().bg(style.background));
    let width = usize::from(area.width);
    if width == 0 {
        return;
    }
    let clean = sanitize_code(text);
    let show_mark = width >= 10;
    let (gutter, sign_text) = if width >= 16 {
        (format!("{line_number:>4} "), format!("{sign} "))
    } else if width >= 10 {
        (format!("{line_number}"), format!("{sign}"))
    } else {
        (String::new(), format!("{sign}"))
    };
    let mark_width = usize::from(show_mark);
    let prefix_width = mark_width + gutter.width() + sign_text.width();
    let code_budget = width.saturating_sub(prefix_width);
    let mut spans = Vec::with_capacity(4);
    if show_mark {
        let mark_style = if mark.is_active() {
            Style::new()
                .fg(moonlight::CYAN)
                .bg(style.background)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(style.gutter).bg(style.background)
        };
        spans.push(Span::styled(mark.glyph(), mark_style));
    }
    spans.push(Span::styled(
        gutter,
        Style::new().fg(style.gutter).bg(style.background),
    ));
    spans.push(Span::styled(
        sign_text,
        Style::new()
            .fg(style.text)
            .bg(style.background)
            .add_modifier(Modifier::BOLD),
    ));
    if clean.width() <= code_budget {
        spans.push(Span::styled(
            clean,
            Style::new().fg(style.text).bg(style.background),
        ));
    } else if code_budget > 0 {
        let visible_budget = code_budget - 1;
        let (fitted, used) = truncate_to_width(&clean, visible_budget);
        if !fitted.is_empty() {
            spans.push(Span::styled(
                fitted,
                Style::new().fg(style.text).bg(style.background),
            ));
        }
        let pad = visible_budget.saturating_sub(used);
        assert_eq!(
            used + pad + 1,
            code_budget,
            "overflow code row fills code budget through ellipsis"
        );
        if pad > 0 {
            spans.push(Span::styled(
                " ".repeat(pad),
                Style::new().bg(style.background),
            ));
        }
        spans.push(Span::styled(
            "…",
            Style::new().fg(moonlight::MUTE).bg(style.background),
        ));
    }
    let line = moonlight::line_on(Line::from(spans), style.background);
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

enum WatchEvent {
    Plain,
    Created(PathBuf),
    Removed(PathBuf),
}

enum WatchMessage {
    Changed(WatchEvent),
    Stop,
}

pub struct WorktreeWatch {
    stopped: Arc<AtomicBool>,
    sender: mpsc::SyncSender<WatchMessage>,
}

impl WorktreeWatch {
    pub fn start(
        system: &System,
        root: &Dir,
        worktree: WorktreeId,
        events: ToLoop,
    ) -> Result<WorktreeWatch, String> {
        let stopped = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel::<WatchMessage>(WATCH_QUEUE_MAX);
        let watcher = HeardBy(sender.clone())
            .watcher(system)
            .map_err(|error| format!("diff panel watch could not start: {error}"))?;
        let root_path = PathBuf::from(root.as_str());
        let worker_stop = Arc::clone(&stopped);
        thread::Builder::new()
            .name("diff-watch".to_owned())
            .spawn(move || {
                let tell = || {
                    !worker_stop.load(Ordering::Acquire)
                        && events.send(Event::DiffPanelChanged { worktree }).is_ok()
                };
                let stream = TreeStream::of(watcher, &tell);
                run_watch(stream, &root_path, &worker_stop, &receiver);
            })
            .map_err(|error| format!("diff panel watch did not start: {error}"))?;
        Ok(WorktreeWatch { stopped, sender })
    }
}

struct HeardBy(mpsc::SyncSender<WatchMessage>);

impl HeardBy {
    fn watcher(self, system: &System) -> notify::Result<Box<dyn Watcher + Send>> {
        system.watcher(move |event| self.hear(event))
    }

    fn tell(&self, event: WatchEvent) {
        match self.0.try_send(WatchMessage::Changed(event)) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }

    fn hear(&self, event: notify::Result<notify::Event>) {
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                log::say(&format!("diff panel watch error: {error}"));
                self.tell(WatchEvent::Plain);
                return;
            }
        };
        if is_ignored_event(&event) {
            return;
        }
        self.tell(match event.kind {
            EventKind::Create(_) => event
                .paths
                .iter()
                .find(|path| !should_skip_directory(path) && is_real_directory(path))
                .cloned()
                .map_or(WatchEvent::Plain, WatchEvent::Created),
            EventKind::Remove(_) => event
                .paths
                .first()
                .cloned()
                .map_or(WatchEvent::Plain, WatchEvent::Removed),
            _ => WatchEvent::Plain,
        });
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
    !event.paths.is_empty() && !event.paths.iter().any(|path| is_heard(path))
}

fn is_heard(path: &Path) -> bool {
    path.extension()
        .is_none_or(|extension| !extension.eq_ignore_ascii_case("lock"))
}

#[derive(Clone, Copy)]
struct TreeScan<'a> {
    root: &'a Path,
    stopped: &'a AtomicBool,
}

impl TreeScan<'_> {
    fn poll(self, polled: &mut Option<Poll>) -> bool {
        let began = Instant::now();
        let folders = collect_watch_directories(&[self.root], &HashSet::new(), self.stopped);
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        let directories = folders.iter().map(PathBuf::as_path);
        if let Some(poll) = polled {
            poll.changed(began, directories, &is_heard)
        } else {
            *polled = Some(Poll::begun_at(began, directories, &is_heard));
            true
        }
    }
}

struct TreeStream<'a> {
    watcher: Box<dyn Watcher + Send>,
    polled: Option<Poll>,
    tell: &'a dyn Fn() -> bool,
}

impl<'a> TreeStream<'a> {
    fn of(watcher: Box<dyn Watcher + Send>, tell: &'a dyn Fn() -> bool) -> TreeStream<'a> {
        TreeStream {
            watcher,
            polled: None,
            tell,
        }
    }

    fn is_refused(&self) -> bool {
        self.polled.is_some()
    }

    fn edit(&mut self, scan: TreeScan<'_>, edit: impl FnOnce(&mut dyn PathsMut) + Send) {
        let refused_before = self.is_refused();
        let watcher = &mut self.watcher;
        let (polled, tell) = (&mut self.polled, self.tell);
        let committed = thread::scope(|scope| {
            let (placing, placed) = mpsc::sync_channel::<Infallible>(0);
            let worker = thread::Builder::new()
                .name("diff-place".to_owned())
                .spawn_scoped(scope, move || {
                    let _placing = placing;
                    let mut paths = watcher.paths_mut();
                    edit(&mut *paths);
                    paths.commit()
                })
                .map_err(notify::Error::io)?;
            poll_until_placed(&placed, polled, scan, tell);
            worker
                .join()
                .unwrap_or_else(|panicked| std::panic::resume_unwind(panicked))
        });
        match committed {
            Ok(()) => {
                if refused_before {
                    log::say("the diff panel's worktree is watched again");
                }
                if self.polled.take().is_some() {
                    tell();
                }
            }
            Err(error) => {
                if !refused_before {
                    log::say(&format!(
                        "the diff panel's worktree is polled, as no watch starts: {error}"
                    ));
                }
                if self.polled.is_none() {
                    scan.poll(&mut self.polled);
                }
            }
        }
    }
}

fn poll_until_placed(
    placed: &mpsc::Receiver<Infallible>,
    polled: &mut Option<Poll>,
    scan: TreeScan<'_>,
    tell: &dyn Fn() -> bool,
) {
    while !scan.stopped.load(Ordering::Acquire) {
        let rest = polled.as_ref().map_or(folder_watch::POLL, Poll::rest);
        match placed.recv_timeout(rest) {
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if scan.poll(polled) && !tell() {
            return;
        }
    }
}

fn evict_watched_paths(
    stream: &mut TreeStream<'_>,
    scan: TreeScan<'_>,
    roots: &[PathBuf],
    seen: &mut HashSet<PathBuf>,
) -> bool {
    if roots.is_empty() || seen.is_empty() {
        return false;
    }
    let evicted: Vec<PathBuf> = seen
        .iter()
        .filter(|watched| roots.iter().any(|root| watched.starts_with(root)))
        .cloned()
        .collect();
    if evicted.is_empty() {
        return false;
    }
    let watched_before = seen.len();
    stream.edit(scan, |paths| {
        for path in &evicted {
            let _ = paths.remove(path);
            assert!(seen.remove(path));
        }
    });
    seen.len() < watched_before
}

fn collect_watch_directories(
    starts: &[&Path],
    seen: &HashSet<PathBuf>,
    stopped: &AtomicBool,
) -> Vec<PathBuf> {
    assert!(
        seen.len() <= WATCH_DIRECTORIES_MAX,
        "watch table enters collection within WATCH_DIRECTORIES_MAX"
    );
    let mut logged_error = false;
    let mut queue = VecDeque::new();
    let mut planned = HashSet::new();
    let mut pending = Vec::new();
    for &start in starts {
        if stopped.load(Ordering::Acquire) {
            return Vec::new();
        }
        if seen.len() + pending.len() >= WATCH_DIRECTORIES_MAX {
            break;
        }
        if !is_real_directory(start) {
            continue;
        }
        let path = start.to_path_buf();
        if !planned.insert(path.clone()) {
            continue;
        }
        if !seen.contains(&path) {
            pending.push(path.clone());
        }
        queue.push_back(path);
    }
    while let Some(directory) = queue.pop_front() {
        if stopped.load(Ordering::Acquire) {
            return Vec::new();
        }
        if seen.len() + pending.len() >= WATCH_DIRECTORIES_MAX {
            break;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                if !logged_error && error.kind() != ErrorKind::NotFound {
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
            if stopped.load(Ordering::Acquire) {
                return Vec::new();
            }
            if entries_scanned >= WATCH_ENTRIES_PER_DIRECTORY_MAX {
                break;
            }
            entries_scanned += 1;
            if seen.len() + pending.len() >= WATCH_DIRECTORIES_MAX {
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
            if should_skip_directory(&child) || !planned.insert(child.clone()) {
                continue;
            }
            if !seen.contains(&child) {
                pending.push(child.clone());
            }
            queue.push_back(child);
        }
        assert!(
            entries_scanned <= WATCH_ENTRIES_PER_DIRECTORY_MAX,
            "directory entry scan stays within WATCH_ENTRIES_PER_DIRECTORY_MAX"
        );
    }
    assert!(
        seen.len() + pending.len() <= WATCH_DIRECTORIES_MAX,
        "collected watch directories stay within WATCH_DIRECTORIES_MAX"
    );
    pending
}

fn watch_trees(
    stream: &mut TreeStream<'_>,
    scan: TreeScan<'_>,
    starts: &[&Path],
    seen: &mut HashSet<PathBuf>,
) -> bool {
    assert!(
        seen.len() <= WATCH_DIRECTORIES_MAX,
        "watch table enters watch_trees within WATCH_DIRECTORIES_MAX"
    );
    let pending = collect_watch_directories(starts, seen, scan.stopped);
    if pending.is_empty() || scan.stopped.load(Ordering::Acquire) {
        return false;
    }
    let watched_before = seen.len();
    stream.edit(scan, |paths| {
        let mut logged_error = false;
        for directory in pending {
            match paths.add(&directory, RecursiveMode::NonRecursive) {
                Ok(()) => assert!(seen.insert(directory)),
                Err(error) => {
                    if !logged_error {
                        log::say(&format!(
                            "diff panel watch failed for {}: {error}",
                            directory.display()
                        ));
                        logged_error = true;
                    }
                }
            }
        }
    });
    assert!(
        seen.len() <= WATCH_DIRECTORIES_MAX,
        "diff panel watches stay within WATCH_DIRECTORIES_MAX"
    );
    seen.len() > watched_before
}

fn watch_unwatched(stream: &mut TreeStream<'_>, scan: TreeScan<'_>, seen: &mut HashSet<PathBuf>) {
    while watch_trees(stream, scan, &[scan.root], seen) {}
}

fn follow_directories(
    stream: &mut TreeStream<'_>,
    scan: TreeScan<'_>,
    removed_paths: Vec<PathBuf>,
    created_directories: &[PathBuf],
    seen: &mut HashSet<PathBuf>,
) {
    let mut evict_roots = removed_paths;
    for directory in created_directories {
        if seen.contains(directory) {
            evict_roots.push(directory.clone());
        }
    }
    let evicted = evict_watched_paths(stream, scan, &evict_roots, seen);
    let starts: Vec<&Path> = created_directories
        .iter()
        .map(PathBuf::as_path)
        .filter(|directory| !should_skip_directory(directory))
        .collect();
    let added = watch_trees(stream, scan, &starts, seen);
    if evicted || added {
        watch_unwatched(stream, scan, seen);
    }
}

fn record_watch_event(
    event: WatchEvent,
    removed_paths: &mut Vec<PathBuf>,
    created_directories: &mut Vec<PathBuf>,
) {
    match event {
        WatchEvent::Plain => {}
        WatchEvent::Created(directory) => {
            if created_directories.len() < WATCH_QUEUE_MAX {
                created_directories.push(directory);
            }
        }
        WatchEvent::Removed(path) => {
            if removed_paths.len() < WATCH_QUEUE_MAX {
                removed_paths.push(path);
            }
        }
    }
}

fn look_again(
    stream: &mut TreeStream<'_>,
    scan: TreeScan<'_>,
    seen: &mut HashSet<PathBuf>,
    reconcile: Option<&mut Poll>,
) -> bool {
    let standing = !stream.is_refused();
    if standing {
        let poll = reconcile.expect("only a watch with a reconciliation interval wakes");
        if !poll.changed(Instant::now(), seen.iter().map(PathBuf::as_path), &is_heard) {
            return false;
        }
    }
    let gone: Vec<PathBuf> = seen
        .iter()
        .filter(|directory| !is_real_directory(directory))
        .cloned()
        .collect();
    evict_watched_paths(stream, scan, &gone, seen);
    watch_unwatched(stream, scan, seen);
    if stream.is_refused() {
        stream.edit(scan, |_| {});
    }
    standing || (stream.is_refused() && scan.poll(&mut stream.polled))
}

enum Drained {
    Changed,
    Stopped,
}

fn follow_events(
    first: WatchEvent,
    stream: &mut TreeStream<'_>,
    scan: TreeScan<'_>,
    seen: &mut HashSet<PathBuf>,
    receiver: &mpsc::Receiver<WatchMessage>,
) -> Drained {
    let mut removed_paths = Vec::new();
    let mut created_directories = Vec::new();
    record_watch_event(first, &mut removed_paths, &mut created_directories);
    for _ in 0..WATCH_QUEUE_MAX {
        match receiver.try_recv() {
            Ok(WatchMessage::Stop) | Err(TryRecvError::Disconnected) => return Drained::Stopped,
            Ok(WatchMessage::Changed(event)) => {
                record_watch_event(event, &mut removed_paths, &mut created_directories);
            }
            Err(TryRecvError::Empty) => break,
        }
    }
    if scan.stopped.load(Ordering::Acquire) {
        return Drained::Stopped;
    }
    assert!(
        removed_paths.len() <= WATCH_QUEUE_MAX,
        "batched removed watch paths stay within WATCH_QUEUE_MAX"
    );
    assert!(
        created_directories.len() <= WATCH_QUEUE_MAX,
        "batched watch directories stay within WATCH_QUEUE_MAX"
    );
    follow_directories(stream, scan, removed_paths, &created_directories, seen);
    Drained::Changed
}

fn run_watch(
    mut stream: TreeStream<'_>,
    root: &Path,
    stopped: &AtomicBool,
    receiver: &mpsc::Receiver<WatchMessage>,
) {
    let mut seen = HashSet::new();
    let scan = TreeScan { root, stopped };
    watch_unwatched(&mut stream, scan, &mut seen);
    let mut reconcile = folder_watch::WATCHED_POLL.map(|interval| {
        let poll = Poll::begun(seen.iter().map(PathBuf::as_path), &is_heard);
        (interval, poll)
    });
    let tell = stream.tell;
    if !tell() {
        return;
    }
    while !stopped.load(Ordering::Acquire) {
        assert!(
            seen.len() <= WATCH_DIRECTORIES_MAX,
            "watcher event loop keeps watched directories bounded"
        );
        let rest = stream.polled.as_ref().map(Poll::rest).or_else(|| {
            reconcile
                .as_ref()
                .map(|(interval, poll)| (*interval).max(poll.rest()))
        });
        let heard = match rest {
            None => receiver.recv().ok(),
            Some(rest) => match receiver.recv_timeout(rest) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Disconnected) => None,
                Err(RecvTimeoutError::Timeout) => {
                    let poll = reconcile.as_mut().map(|(_, poll)| poll);
                    if look_again(&mut stream, scan, &mut seen, poll) && !tell() {
                        break;
                    }
                    continue;
                }
            },
        };
        let Some(WatchMessage::Changed(first)) = heard else {
            break;
        };
        match follow_events(first, &mut stream, scan, &mut seen, receiver) {
            Drained::Changed => {}
            Drained::Stopped => break,
        }
        if !tell() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder_watch::simulated::{Answer, Simulated};
    use crate::review_findings::COMMENT_DELETED_NOTICE;
    use crate::source_control_drawer::SourceControlAnswer;
    use crossterm::event::KeyModifiers;
    use lune_protocol::diff::ReadDiff;
    use lune_protocol::said::Said;
    use luned::source_control::{FileState, WorktreeFile, WorktreeStatus};
    use notify::event::{CreateKind, ModifyKind, RemoveKind};

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    fn loaded_from(patch_bytes: &[u8]) -> Arc<LoadedDiff> {
        let base = said("main");
        let head = said("feat");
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
        let _ = panel.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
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
        let mut panel = DiffPanel::loading(said("feat"));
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
        let mut panel = DiffPanel::loading(said("feat"));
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
        let mut panel = DiffPanel::loading(said("issue-1013"));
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
    fn failed_load_and_stale_reload_reject_duplicate_or_older_revisions() {
        let mut panel = DiffPanel::loading(said("feat"));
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
        let mut panel = DiffPanel::loading(said("feat"));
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
    fn mouse_ignores_clicks_and_scrolls_while_source_control_modal_is_open() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        assert_eq!(
            panel.key(&key(KeyCode::Char('s'))),
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );
        assert_eq!(panel.key(&key(KeyCode::Char('c'))), DiffPanelAction::None);
        assert!(panel.source_control().has_modal());
        assert!(panel.is_capturing_keys());

        let body = panel.content_body();
        assert!(!body.is_empty());
        let at = Position::new(body.x + 2, body.y);
        let initial = panel.cursor_location();
        assert!(!panel.is_folded("crates/alpha/src/first.rs"));

        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::ScrollDown,
        ] {
            let event = MouseEvent {
                kind,
                column: at.x,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            };
            panel.mouse(event, at);
            assert_eq!(panel.cursor_location(), initial);
            assert!(!panel.is_folded("crates/alpha/src/first.rs"));
        }

        assert_eq!(panel.key(&key(KeyCode::Esc)), DiffPanelAction::None);
        assert!(!panel.source_control().has_modal());
        assert!(!panel.is_capturing_keys());
        panel.mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: at.x,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            },
            at,
        );
        let moved = panel.cursor_location();
        assert_ne!(moved, initial);
        assert!(panel.cursor() > 0);
        assert!(panel.cursor() + 1 < panel.row_count());

        assert_eq!(panel.key(&key(KeyCode::Char('c'))), DiffPanelAction::None);
        assert!(panel.source_control().has_modal());
        assert!(panel.is_capturing_keys());
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::ScrollDown,
            MouseEventKind::ScrollUp,
        ] {
            let event = MouseEvent {
                kind,
                column: at.x,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            };
            panel.mouse(event, at);
            assert_eq!(panel.cursor_location(), moved);
            assert!(!panel.is_folded("crates/alpha/src/first.rs"));
        }

        assert_eq!(panel.key(&key(KeyCode::Esc)), DiffPanelAction::None);
        assert!(!panel.source_control().has_modal());
        panel.mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: at.x,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            },
            at,
        );
        assert_eq!(panel.cursor_location(), initial);
    }

    #[test]
    fn mouse_scroll_ignores_drawer_area_and_panel_chrome_but_scrolls_body() {
        let area = Rect::new(0, 0, 72, 24);
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(area);
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        assert_eq!(
            panel.key(&key(KeyCode::Char('s'))),
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );

        let inner = inner_rect(area);
        let full_body = body_rect(inner);
        let (body, drawer_area) = panel.source_control.split_body(full_body);
        assert!(!body.is_empty());
        assert!(!drawer_area.is_empty());
        assert_eq!(panel.content_body(), body);

        let outside_positions = [
            Position::new(area.x, body.y),
            Position::new(inner.x + 2, inner.y),
            Position::new(inner.x + 2, inner.bottom() - 1),
            Position::new(drawer_area.x + 2, drawer_area.y),
        ];

        let initial = panel.cursor_location();
        for outside in outside_positions {
            let scroll = MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: outside.x,
                row: outside.y,
                modifiers: KeyModifiers::NONE,
            };
            panel.mouse(scroll, outside);
            assert_eq!(panel.cursor_location(), initial);
        }

        let inside = Position::new(body.x + 2, body.y);
        panel.mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: inside.x,
                row: inside.y,
                modifiers: KeyModifiers::NONE,
            },
            inside,
        );
        let moved = panel.cursor_location();
        assert_ne!(moved, initial);

        for outside in outside_positions {
            for kind in [
                MouseEventKind::ScrollUp,
                MouseEventKind::Down(MouseButton::Left),
            ] {
                panel.mouse(
                    MouseEvent {
                        kind,
                        column: outside.x,
                        row: outside.y,
                        modifiers: KeyModifiers::NONE,
                    },
                    outside,
                );
                assert_eq!(panel.cursor_location(), moved);
            }
        }

        panel.mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: inside.x,
                row: inside.y,
                modifiers: KeyModifiers::NONE,
            },
            inside,
        );
        assert_eq!(panel.cursor_location(), initial);
    }

    #[test]
    fn mouse_scroll_ignores_stale_banner_and_empty_body() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 16));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        assert!(panel.loaded(
            Err("refresh timed out".to_owned()),
            NonZeroU64::new(2).unwrap()
        ));
        assert!(panel.is_stale());

        let body = panel.content_body();
        assert!(!body.is_empty());
        let banner_pos = Position::new(body.x + 2, body.y - 1);
        let initial = panel.cursor_location();
        panel.mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: banner_pos.x,
                row: banner_pos.y,
                modifiers: KeyModifiers::NONE,
            },
            banner_pos,
        );
        assert_eq!(panel.cursor_location(), initial);

        let body_pos = Position::new(body.x + 2, body.y);
        panel.mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: body_pos.x,
                row: body_pos.y,
                modifiers: KeyModifiers::NONE,
            },
            body_pos,
        );
        let after_scroll = panel.cursor_location();
        assert_ne!(after_scroll, initial);

        panel.resize(Rect::new(0, 0, 72, 3));
        assert!(panel.content_body().is_empty());
        for kind in [
            MouseEventKind::ScrollDown,
            MouseEventKind::ScrollUp,
            MouseEventKind::Down(MouseButton::Left),
        ] {
            panel.mouse(
                MouseEvent {
                    kind,
                    column: 2,
                    row: 1,
                    modifiers: KeyModifiers::NONE,
                },
                Position::new(2, 1),
            );
            assert_eq!(panel.cursor_location(), after_scroll);
        }
    }

    #[test]
    fn wrap_text_caps_output_at_lines_max_for_oversized_error() {
        let huge = "x".repeat(50_000);
        let lines = wrap_text(&huge, 20, 4);
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|line| line.width() <= 20));
    }

    const WRITTEN: EventKind = EventKind::Modify(ModifyKind::Any);
    const MADE: EventKind = EventKind::Create(CreateKind::Folder);
    const GONE: EventKind = EventKind::Remove(RemoveKind::Folder);

    const SETTLED: lune_waits::Gap = lune_waits::Gap::of(std::time::Duration::from_millis(200));

    fn tree(folders: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let scratch = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        for folder in folders {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        (scratch, root)
    }

    fn untold() -> bool {
        true
    }

    struct Followed {
        simulated: Simulated,
        stream: TreeStream<'static>,
        seen: HashSet<PathBuf>,
        running: AtomicBool,
    }

    impl Followed {
        fn none() -> Followed {
            let simulated = Simulated::that(Answer::Stands);
            let watcher = simulated.system().watcher(|_| {}).unwrap();
            Followed {
                simulated,
                stream: TreeStream::of(watcher, &untold),
                seen: HashSet::new(),
                running: AtomicBool::new(false),
            }
        }

        fn all_of(root: &Path) -> Followed {
            let mut followed = Followed::none();
            followed.watch(root);
            followed
        }

        fn watch(&mut self, root: &Path) {
            let scan = TreeScan {
                root,
                stopped: &self.running,
            };
            watch_unwatched(&mut self.stream, scan, &mut self.seen);
        }

        fn follow(&mut self, root: &Path, removed: &[&Path], created: &[&Path]) {
            let owned = |paths: &[&Path]| paths.iter().map(|&path| path.to_owned()).collect();
            let (removed, created): (Vec<PathBuf>, Vec<PathBuf>) = (owned(removed), owned(created));
            let Followed {
                stream,
                seen,
                running,
                ..
            } = self;
            let scan = TreeScan {
                root,
                stopped: running,
            };
            follow_directories(stream, scan, removed, &created, seen);
        }

        fn is_on(&self, folders: &[&Path]) {
            let folders: BTreeSet<PathBuf> = folders.iter().map(|&path| path.to_owned()).collect();
            assert_eq!(self.seen.iter().cloned().collect::<BTreeSet<_>>(), folders);
            assert_eq!(self.simulated.watched(), folders);
        }
    }

    struct Watched {
        simulated: Simulated,
        _watch: WorktreeWatch,
        heard: crate::host::Heard,
        worktree: WorktreeId,
        _events: crate::host::Events,
    }

    impl Watched {
        fn opened(root: &Path, answer: Answer) -> Watched {
            let simulated = Simulated::that(answer);
            let dir = Dir::parse(root.to_str().unwrap()).unwrap();
            let (events, heard) = crate::host::events();
            let worktree = WorktreeId::of(7).unwrap();
            let system = simulated.system();
            let watch = WorktreeWatch::start(&system, &dir, worktree, events.to_loop()).unwrap();
            Watched {
                simulated,
                _watch: watch,
                heard,
                worktree,
                _events: events,
            }
        }

        fn told(&self, what: &str) {
            lune_waits::eventually(what, || match self.heard.try_recv().ok()? {
                Event::DiffPanelChanged { worktree } => (worktree == self.worktree).then_some(()),
                _ => panic!("a worktree's watch tells of its changes alone"),
            });
        }

        fn stands_on(&self, folders: &[&Path]) {
            let folders: BTreeSet<PathBuf> = folders.iter().map(|&path| path.to_owned()).collect();
            lune_waits::eventually("the system watches the worktree's folders", || {
                (self.simulated.watched() == folders).then_some(())
            });
        }
    }

    #[test]
    fn watch_unwatched_ignores_directory_symlinks() {
        let (_scratch, root) = tree(&["src"]);
        let (_outside, outside) = tree(&[]);
        let (real_dir, linked) = (root.join("src"), root.join("linked"));
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        assert!(is_real_directory(&real_dir));
        assert!(!is_real_directory(&linked));

        let mut followed = Followed::none();
        followed.watch(&linked);
        followed.is_on(&[]);

        followed.running.store(true, Ordering::Release);
        followed.watch(&root);
        followed.is_on(&[]);

        followed.running.store(false, Ordering::Release);
        followed.watch(&root);
        followed.is_on(&[&root, &real_dir]);
    }

    #[test]
    fn evict_watched_paths_removes_deleted_subtree_and_allows_rewatching() {
        let (_scratch, root) = tree(&["src/nested", "src_other"]);
        let (removed, sibling) = (root.join("src"), root.join("src_other"));
        let nested = removed.join("nested");
        let mut followed = Followed::all_of(&root);
        followed.is_on(&[&root, &removed, &nested, &sibling]);

        fs::remove_dir_all(&removed).unwrap();
        let gone = std::slice::from_ref(&removed);
        let scan = TreeScan {
            root: &root,
            stopped: &followed.running,
        };
        evict_watched_paths(&mut followed.stream, scan, gone, &mut followed.seen);
        followed.is_on(&[&root, &sibling]);

        fs::create_dir_all(&nested).unwrap();
        followed.watch(&removed);
        followed.is_on(&[&root, &removed, &nested, &sibling]);
    }

    #[test]
    fn a_directory_recreated_before_its_removal_is_handled_stays_watched() {
        let (_scratch, root) = tree(&["module/gone"]);
        let recreated = root.join("module");
        let nested = recreated.join("nested");
        let mut followed = Followed::all_of(&root);

        followed.is_on(&[&root, &recreated, &recreated.join("gone")]);
        fs::remove_dir_all(&recreated).unwrap();
        fs::create_dir_all(&nested).unwrap();
        followed.follow(&root, &[&recreated], &[]);
        followed.is_on(&[&root, &recreated, &nested]);
    }

    #[test]
    fn a_directory_whose_creation_went_unheard_is_watched_with_the_next_one() {
        let (_scratch, root) = tree(&[]);
        let mut followed = Followed::all_of(&root);

        let (unheard, heard) = (root.join("unheard"), root.join("heard"));
        fs::create_dir(&unheard).unwrap();
        fs::create_dir(&heard).unwrap();
        followed.follow(&root, &[], &[&heard]);
        followed.is_on(&[&root, &unheard, &heard]);
    }

    #[test]
    fn a_worktree_is_told_of_as_its_watch_stands_and_at_a_write() {
        let (_scratch, root) = tree(&["src"]);
        let watched = Watched::opened(&root, Answer::Stands);
        watched.stands_on(&[&root, &root.join("src")]);
        watched.told("what was written before the watch stood");

        let file = root.join("src/agent.rs");
        fs::write(&file, "").unwrap();
        assert!(watched.simulated.tells(WRITTEN, &file));
        watched.told("a write in a watched folder");

        assert!(watched.simulated.tells(WRITTEN, &root.join("Cargo.lock")));
        lune_waits::never("a lock file is told of", || {
            watched.heard.try_recv().ok().map(drop)
        });
    }

    #[test]
    fn worktree_watch_rewatches_directory_after_delete_and_recreate() {
        let (_scratch, root) = tree(&["module"]);
        let module = root.join("module");
        let watched = Watched::opened(&root, Answer::Stands);
        watched.stands_on(&[&root, &module]);
        watched.told("the watch stands");

        fs::remove_dir(&module).unwrap();
        assert!(watched.simulated.tells(GONE, &module));
        watched.told("a folder gone");
        watched.stands_on(&[&root]);

        fs::create_dir(&module).unwrap();
        assert!(watched.simulated.tells(MADE, &module));
        watched.told("a folder made again");
        watched.stands_on(&[&root, &module]);

        assert!(watched.simulated.tells(WRITTEN, &module.join("lib.rs")));
        watched.told("a write in the folder made again");
    }

    #[test]
    fn a_worktree_the_system_refuses_to_watch_is_polled_until_it_has_room() {
        let (_scratch, root) = tree(&[]);
        let watched = Watched::opened(&root, Answer::Refuses);
        watched.told("the watch is refused");
        fs::write(root.join("agent.rs"), "").unwrap();
        watched.told("a write is polled");
        let module = root.join("module");
        fs::create_dir(&module).unwrap();
        watched.told("a new folder is polled");
        fs::write(module.join("lib.rs"), "").unwrap();
        watched.told("a write in a new folder is polled");
        assert_eq!(watched.simulated.watched(), BTreeSet::new());

        watched.simulated.answers(Answer::Stands);
        watched.stands_on(&[&root, &module]);
        watched.told("what was written before there was room");
        assert!(watched.simulated.tells(WRITTEN, &module.join("lib.rs")));
        watched.told("a write is heard");
    }

    #[test]
    fn a_worktree_is_polled_while_the_system_takes_its_time_to_watch_it() {
        let (_scratch, root) = tree(&["src"]);
        let src = root.join("src");
        let watched = Watched::opened(&root, Answer::Stalls);
        watched.told("what was written since the panel was read");
        fs::write(src.join("first.rs"), "").unwrap();
        watched.told("a write before the watch stands");
        assert!(watched.simulated.is_placing());
        watched.simulated.answers(Answer::Stands);
        watched.stands_on(&[&root, &src]);
        watched.told("the watch stands");
        lune_waits::goes_quiet("the watch settles after placement", || {
            watched.heard.try_recv().ok()
        });

        watched.simulated.answers(Answer::Stalls);
        let module = root.join("module");
        fs::create_dir(&module).unwrap();
        assert!(watched.simulated.tells(MADE, &module));
        watched.told("a new folder, before it is watched");
        fs::write(module.join("lib.rs"), "").unwrap();
        watched.told("a write in it before it is watched");
        fs::write(src.join("first.rs"), "written").unwrap();
        watched.told("a write beside it");
        assert!(watched.simulated.is_placing());
        watched.simulated.answers(Answer::Stands);
        watched.stands_on(&[&root, &src, &module]);
        watched.told("the new folder is watched");
    }

    #[test]
    fn a_folder_created_during_placement_is_polled_before_the_watch_stands() {
        let (_scratch, root) = tree(&[]);
        let watched = Watched::opened(&root, Answer::Stalls);
        watched.told("the initial scan");
        let nested = root.join("src/nested");
        fs::create_dir_all(&nested).unwrap();
        watched.told("the new folders");
        fs::write(nested.join("lib.rs"), "first").unwrap();
        watched.told("a write inside the new folders");
        assert!(watched.simulated.is_placing());
        watched.simulated.answers(Answer::Stands);
        watched.stands_on(&[&root, &root.join("src"), &nested]);
    }

    #[test]
    fn a_slow_refusal_does_not_count_as_time_spent_scanning() {
        let (_scratch, root) = tree(&[]);
        let simulated = Simulated::that(Answer::Refuses);
        let watcher = simulated.system().watcher(drop).unwrap();
        let tell = || {
            assert!(simulated.is_placing());
            simulated.answers(Answer::Refuses);
            true
        };
        let mut stream = TreeStream::of(watcher, &tell);
        let stopped = AtomicBool::new(false);
        let scan = TreeScan {
            root: &root,
            stopped: &stopped,
        };
        let mut seen = HashSet::new();
        watch_unwatched(&mut stream, scan, &mut seen);
        assert!(stream.is_refused());
        simulated.answers(Answer::Stalls);
        fs::create_dir(root.join("src")).unwrap();
        let began = lune_waits::Began::now();
        look_again(&mut stream, scan, &mut seen, None);
        let retry = began.lasted();
        retry.at_least(folder_watch::POLL, "the retry waited for a poll");
        let poll = stream.polled.as_ref().unwrap();
        retry.at_least(poll.rest() / 2, "backoff excludes the stalled placement");
    }

    #[test]
    fn a_write_right_after_the_watch_is_refused_is_polled() {
        write_during_notification(Answer::Refuses);
    }

    #[test]
    fn a_write_during_a_slow_watch_notification_is_polled() {
        write_during_notification(Answer::Stalls);
    }

    fn write_during_notification(answer: Answer) {
        let (_scratch, root) = tree(&["src"]);
        fs::write(root.join("src/agent.rs"), "before").unwrap();
        lune_waits::apart(SETTLED);
        let simulated = Simulated::that(Answer::Stands);
        let (sender, receiver) = mpsc::sync_channel(WATCH_QUEUE_MAX);
        let watcher = HeardBy(sender.clone())
            .watcher(&simulated.system())
            .unwrap();
        let (tells, told) = mpsc::channel();
        let writes = Arc::new(AtomicBool::new(false));
        let following = {
            let (root, writes) = (root.clone(), Arc::clone(&writes));
            thread::spawn(move || {
                let tell = || {
                    if writes.swap(false, Ordering::SeqCst) {
                        fs::write(root.join("src/agent.rs"), "after").unwrap();
                        lune_waits::apart(SETTLED);
                    }
                    tells.send(()).is_ok()
                };
                let running = AtomicBool::new(false);
                run_watch(TreeStream::of(watcher, &tell), &root, &running, &receiver);
            })
        };
        let () = lune_waits::heard("the watch stands", &told);

        simulated.answers(answer);
        writes.store(true, Ordering::SeqCst);
        let module = root.join("module");
        fs::create_dir(&module).unwrap();
        assert!(simulated.tells(MADE, &module));
        let () = lune_waits::heard("a new folder", &told);
        let () = lune_waits::heard("a write as the new folder is told of", &told);
        assert_eq!(simulated.watched(), BTreeSet::new());

        simulated.answers(Answer::Stands);
        sender.send(WatchMessage::Stop).unwrap();
        following.join().unwrap();
    }

    #[test]
    fn a_worktree_change_the_system_never_reports_is_reconciled() {
        let (_scratch, root) = tree(&["module"]);
        let module = root.join("module");
        let mut followed = Followed::all_of(&root);
        let mut poll = Poll::begun(followed.seen.iter().map(PathBuf::as_path), &is_heard);
        let mut reconcile = |followed: &mut Followed| {
            look_again(
                &mut followed.stream,
                TreeScan {
                    root: &root,
                    stopped: &followed.running,
                },
                &mut followed.seen,
                Some(&mut poll),
            )
        };
        assert!(!reconcile(&mut followed));
        fs::write(module.join("agent.rs"), "").unwrap();
        assert!(reconcile(&mut followed));
        fs::remove_dir_all(&module).unwrap();
        assert!(reconcile(&mut followed));
        followed.is_on(&[&root]);
        fs::create_dir(&module).unwrap();
        assert!(reconcile(&mut followed));
        followed.is_on(&[&root, &module]);
        fs::write(module.join("again.rs"), "").unwrap();
        assert!(reconcile(&mut followed));
    }

    #[test]
    fn mode_only_modified_file_shows_no_line_changes_instead_of_empty_file() {
        let mode_only = b"diff --git a/bin/run.sh b/bin/run.sh\n\
old mode 100644\n\
new mode 100755\n";
        let mut panel = DiffPanel::loading(said("feat"));
        assert!(panel.loaded(Ok(loaded_from(mode_only)), NonZeroU64::new(1).unwrap()));
        let (_, lines) = render_lines(&mut panel, 48, 10);
        let text = lines.join("\n");
        assert!(text.contains("no line changes"), "{text}");
        assert!(!text.contains("empty file"), "{text}");
    }

    #[test]
    fn empty_diff_ignores_navigation_and_set_label_updates_header() {
        let mut panel = DiffPanel::loading(said("worktree 1"));
        panel.resize(Rect::new(0, 0, 48, 10));
        assert!(panel.loaded(Ok(loaded_from(b"")), NonZeroU64::new(1).unwrap()));
        assert_eq!(panel.row_count(), 0);
        assert_eq!(panel.cursor_location(), None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('g'))), DiffPanelAction::None);
        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('G'))),
            DiffPanelAction::None
        );
        assert_eq!(panel.key(&key(KeyCode::Enter)), DiffPanelAction::None);

        assert!(!panel.set_label(said("worktree 1")));
        assert!(panel.set_label(said("issue-1013")));
        assert_eq!(panel.label(), "issue-1013");
        let (_, lines) = render_lines(&mut panel, 48, 10);
        assert!(lines[0].contains("issue-1013"), "{}", lines[0]);
    }

    fn truncated_loaded_from(patch_bytes: &[u8]) -> Arc<LoadedDiff> {
        let base = said("main");
        let head = said("feat");
        let read = ReadDiff::new(base, head, patch_bytes.to_vec(), true, Vec::new()).unwrap();
        Arc::new(LoadedDiff::of_diff(&read))
    }

    #[test]
    fn reload_key_works_in_loading_failed_empty_and_loaded_states() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 60, 12));
        assert_eq!(panel.key(&key(KeyCode::Char('r'))), DiffPanelAction::Reload);
        assert_eq!(
            panel.key(&KeyEvent::new_with_kind(
                KeyCode::Char('r'),
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            )),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('R'))),
            DiffPanelAction::None
        );

        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        let rev3 = NonZeroU64::new(3).unwrap();

        assert!(panel.loaded(Err("git failed".to_owned()), rev1));
        assert_eq!(panel.key(&key(KeyCode::Char('r'))), DiffPanelAction::Reload);
        let (_, failed_lines) = render_lines(&mut panel, 60, 12);
        assert!(
            failed_lines[11].contains("r retry"),
            "failed footer should hint r retry: {}",
            failed_lines[11]
        );

        assert!(panel.loaded(Ok(loaded_from(b"")), rev2));
        assert_eq!(panel.key(&key(KeyCode::Char('r'))), DiffPanelAction::Reload);
        let (_, empty_lines) = render_lines(&mut panel, 60, 12);
        assert!(
            empty_lines[11].contains("r reload"),
            "loaded footer should hint r reload: {}",
            empty_lines[11]
        );

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev3));
        assert_eq!(panel.key(&key(KeyCode::Char('r'))), DiffPanelAction::Reload);
    }

    #[test]
    fn stale_reload_shows_error_banner_and_retry_hint_and_clears_on_success() {
        let mut panel = DiffPanel::loading(said("feat"));
        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        let rev3 = NonZeroU64::new(3).unwrap();

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev1));
        assert!(panel.loaded(Err("patch fetch timed out".to_owned()), rev2));
        assert!(panel.is_stale());
        assert_eq!(panel.stale_reason(), Some("patch fetch timed out"));

        let (_, lines) = render_lines(&mut panel, 60, 12);
        assert!(lines[0].contains("stale"), "{}", lines[0]);
        assert!(
            lines[1].contains("stale: patch fetch timed out · r retry"),
            "stale banner should show error reason and retry hint: {}",
            lines[1]
        );
        assert!(
            lines[11].contains("r retry"),
            "stale footer should hint r retry: {}",
            lines[11]
        );

        let (_, narrow_lines) = render_lines(&mut panel, 28, 12);
        assert!(
            narrow_lines[1].contains("stale:") && narrow_lines[1].contains("r retry"),
            "narrow stale banner should keep retry hint: {}",
            narrow_lines[1]
        );

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev3));
        assert!(!panel.is_stale());
        assert_eq!(panel.stale_reason(), None);
        let (_, recovered) = render_lines(&mut panel, 60, 12);
        assert!(!recovered[1].contains("stale:"), "{}", recovered[1]);
        assert!(recovered[11].contains("r reload"), "{}", recovered[11]);
    }

    #[test]
    fn stale_banner_sanitizes_control_chars_and_handles_blank_reason() {
        let mut panel = DiffPanel::loading(said("feat"));
        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        let rev3 = NonZeroU64::new(3).unwrap();

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev1));
        assert!(panel.loaded(Err("\x1b[31mrpc\x07\nfailed\x7f".to_owned()), rev2));
        let (buf, lines) = render_lines(&mut panel, 60, 12);
        assert!(
            lines[1].contains("stale: [31mrpc failed · r retry"),
            "control chars should be sanitized in stale banner: {}",
            lines[1]
        );
        for x in 1..60u16 {
            assert!(
                !buf[(x, 1)].symbol().chars().any(char::is_control),
                "stale banner cell must not contain control chars"
            );
        }

        assert!(panel.loaded(Err(" \n\t\x1b ".to_owned()), rev3));
        let (_, blank_lines) = render_lines(&mut panel, 60, 12);
        assert!(
            blank_lines[1].contains("stale · r retry"),
            "blank stale reason should omit dangling colon: {}",
            blank_lines[1]
        );
        assert!(
            !blank_lines[1].contains("stale:"),
            "blank stale reason should not show stale colon: {}",
            blank_lines[1]
        );
    }

    #[test]
    fn narrow_loaded_header_keeps_both_stale_and_truncated_badges() {
        let mut panel = DiffPanel::loading(said("very-long-worktree-feature-branch"));
        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();

        assert!(panel.loaded(Ok(truncated_loaded_from(sample_patch())), rev1));
        assert!(panel.loaded(Err("daemon busy".to_owned()), rev2));

        let (_, wide_lines) = render_lines(&mut panel, 90, 10);
        assert!(wide_lines[0].contains("stale"), "{}", wide_lines[0]);
        assert!(wide_lines[0].contains("truncated"), "{}", wide_lines[0]);

        for width in [28u16, 20u16] {
            let (buf, lines) = render_lines(&mut panel, width, 10);
            assert!(
                lines[0].contains("stale"),
                "width {width} header must keep stale badge: {}",
                lines[0]
            );
            assert!(
                lines[0].contains("trunc"),
                "width {width} header must keep trunc badge: {}",
                lines[0]
            );
            let mut saw_red = false;
            let mut saw_yellow = false;
            for x in 1..width {
                let fg = buf[(x, 0)].fg;
                if fg == moonlight::RED {
                    saw_red = true;
                }
                if fg == moonlight::YELLOW {
                    saw_yellow = true;
                }
            }
            assert!(saw_red, "width {width} header should style stale in red");
            assert!(
                saw_yellow,
                "width {width} header should style trunc in yellow"
            );
        }
    }

    #[test]
    fn narrow_loaded_header_never_clips_notes_mid_word() {
        let mut panel = DiffPanel::loading(said("short"));
        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev1));
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('c'),
            KeyCode::Char('x'),
        ] {
            assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        }
        assert_eq!(
            panel.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            DiffPanelAction::None
        );

        let (_, narrow_lines) = render_lines(&mut panel, 16, 10);
        assert!(
            narrow_lines[0].contains("· 1 note"),
            "narrow header with notes should truncate title instead of clipping note word: {}",
            narrow_lines[0]
        );

        assert!(panel.loaded(Err("daemon busy".to_owned()), rev2));
        let (_, stale_with_notes) = render_lines(&mut panel, 20, 10);
        assert!(
            stale_with_notes[0].contains("stale"),
            "stale header with notes keeps stale badge: {}",
            stale_with_notes[0]
        );
        assert!(
            stale_with_notes[0].contains("· 1 note"),
            "stale header with notes keeps complete note suffix: {}",
            stale_with_notes[0]
        );
    }

    #[test]
    fn truncated_patch_appends_row_and_handles_navigation_fold_and_reload() {
        let mut plain = DiffPanel::loading(said("feat"));
        assert!(plain.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        let plain_rows = plain.row_count();

        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 56, 16));
        assert!(panel.loaded(
            Ok(truncated_loaded_from(sample_patch())),
            NonZeroU64::new(1).unwrap()
        ));
        assert_eq!(panel.row_count(), plain_rows + 1);

        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('G'))),
            DiffPanelAction::None
        );
        assert_eq!(panel.cursor(), panel.row_count() - 1);
        assert_eq!(panel.cursor_location(), None);

        assert_eq!(panel.key(&key(KeyCode::Enter)), DiffPanelAction::None);
        assert_eq!(panel.cursor(), panel.row_count() - 1);

        assert_eq!(panel.key(&key(KeyCode::Char('n'))), DiffPanelAction::None);
        assert_eq!(panel.cursor(), panel.row_count() - 1);

        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('N'))),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/beta/src/second.rs".to_owned(), None, None))
        );

        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('G'))),
            DiffPanelAction::None
        );
        let (buf, lines) = render_lines(&mut panel, 56, 16);
        let joined = lines[1..15].join("\n");
        assert!(
            joined.contains("diff truncated"),
            "truncated body row should be rendered: {joined}"
        );
        let mut saw_yellow_body = false;
        for y in 1..15 {
            for x in 1..56 {
                if buf[(x, y)].fg == moonlight::YELLOW {
                    saw_yellow_body = true;
                }
            }
        }
        assert!(saw_yellow_body, "truncated row should be styled yellow");

        assert!(panel.loaded(
            Ok(truncated_loaded_from(sample_patch())),
            NonZeroU64::new(2).unwrap()
        ));
        assert_eq!(panel.cursor(), panel.row_count() - 1);
        assert_eq!(panel.cursor_location(), None);

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(3).unwrap()));
        assert_eq!(panel.row_count(), plain_rows);
        assert!(panel.cursor() < panel.row_count());
    }

    #[test]
    fn wide_code_rows_show_right_edge_ellipsis_without_breaking_unicode() {
        let patch = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,3 +1,3 @@\n",
            " short\n",
            "-let very_long_identifier_name = 1234567890_abcdef;\n",
            "+let msg = \"日本語テスト文字列オーバーフロー\";\n",
        );
        let mut panel = DiffPanel::loading(said("feat"));
        assert!(panel.loaded(
            Ok(loaded_from(patch.as_bytes())),
            NonZeroU64::new(1).unwrap()
        ));

        let width = 30u16;
        let (buf, lines) = render_lines(&mut panel, width, 10);
        let short_row = lines
            .iter()
            .position(|line| line.contains("short"))
            .expect("short line rendered");
        assert!(
            !lines[short_row].contains('…'),
            "short code row should not show overflow marker: {}",
            lines[short_row]
        );

        let ascii_row = lines
            .iter()
            .position(|line| line.contains("let very_long"))
            .expect("long ascii line rendered");
        assert_eq!(
            buf[(width - 1, u16::try_from(ascii_row).unwrap())].symbol(),
            "…",
            "overflowing ascii code row should end with ellipsis: {}",
            lines[ascii_row]
        );
        assert_eq!(
            buf[(width - 1, u16::try_from(ascii_row).unwrap())].fg,
            moonlight::MUTE
        );

        let unicode_row = lines
            .iter()
            .position(|line| line.contains("let msg"))
            .expect("long unicode line rendered");
        assert_eq!(
            buf[(width - 1, u16::try_from(unicode_row).unwrap())].symbol(),
            "…",
            "overflowing unicode code row should end with ellipsis: {}",
            lines[unicode_row]
        );
        assert_eq!(
            buf[(width - 1, u16::try_from(unicode_row).unwrap())].fg,
            moonlight::readable_on(moonlight::MUTE, ADDED_BACKGROUND)
        );
    }

    #[test]
    fn diff_panel_load_reload_and_render_leave_lazy_decorations_uninitialized() {
        let assert_patch_undecorated = |patch: &Patch| {
            for file in &patch.files {
                for hunk in file.hunks() {
                    for block in &hunk.blocks {
                        match block {
                            Block::Context(lines) => {
                                for line in lines.as_slice() {
                                    assert!(
                                        !line.is_syntax_cached(),
                                        "DiffPanel must not compute context syntax spans"
                                    );
                                }
                            }
                            Block::Changed(changed) => {
                                assert!(
                                    !changed.is_emphasis_cached(),
                                    "DiffPanel must not compute word emphasis spans"
                                );
                                for line in changed.deleted() {
                                    assert!(
                                        !line.is_syntax_cached(),
                                        "DiffPanel must not compute deleted syntax spans"
                                    );
                                }
                                for line in changed.added() {
                                    assert!(
                                        !line.is_syntax_cached(),
                                        "DiffPanel must not compute added syntax spans"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        };

        let initial = loaded_from(sample_patch());
        let mut panel = DiffPanel::loading(said("feat"));
        assert!(panel.loaded(Ok(Arc::clone(&initial)), NonZeroU64::new(1).unwrap()));
        let _ = render_lines(&mut panel, 64, 24);
        assert_patch_undecorated(initial.patch());

        let reloaded = loaded_from(sample_patch());
        assert!(panel.loaded(Ok(Arc::clone(&reloaded)), NonZeroU64::new(2).unwrap()));
        let _ = render_lines(&mut panel, 64, 24);
        assert_patch_undecorated(reloaded.patch());
    }

    #[test]
    fn long_selections_anchor_only_lines_in_the_excerpt() {
        let raw = format!(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -0,0 +1,3 @@\n+{}\n+{}\n+third\n",
            "x".repeat(8192),
            "y".repeat(8192)
        );
        let mut panel = DiffPanel::loading(said("feat"));
        assert!(panel.loaded(Ok(loaded_from(raw.as_bytes())), NonZeroU64::MIN));
        for ch in ['j', 'j', 'v', 'j', 'j', 'c'] {
            assert_eq!(panel.key(&key(KeyCode::Char(ch))), DiffPanelAction::None);
        }
        assert!(panel.paste("first only"));
        let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(
            panel.key_with_capacity(&save, false, SingleKeyShortcuts::Enabled),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        assert!(panel.comments().is_empty());
        assert_eq!(panel.key(&save), DiffPanelAction::None);
        let note = &panel.comments().comments()[0];
        assert_eq!(note.anchor().lines().end(), 1);
        assert!(
            note.anchor()
                .snippet()
                .as_str()
                .ends_with("... [truncated]")
        );
        assert_eq!(note.body(), "first only");
    }

    #[test]
    fn pending_list_targets_overlapping_notes_and_keeps_an_open_edit_after_delivery() {
        let raw = b"diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -0,0 +1 @@\n+line\n";
        let mut panel = DiffPanel::loading(said("feat"));
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::MIN));
        let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        let press =
            |panel: &mut DiffPanel, code| assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        press(&mut panel, KeyCode::Char('j'));
        press(&mut panel, KeyCode::Char('j'));
        for text in ["first", "second"] {
            press(&mut panel, KeyCode::Char('c'));
            assert!(panel.paste(text));
            assert_eq!(panel.key(&save), DiffPanelAction::None);
        }
        press(&mut panel, KeyCode::Char('C'));
        let (_, lines) = render_lines(&mut panel, 72, 16);
        assert!(lines.join("\n").contains("Pending comments"));
        press(&mut panel, KeyCode::Down);
        assert_eq!(
            panel.key(&key(KeyCode::Delete)),
            DiffPanelAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert_eq!(panel.comments().len(), 1);
        assert_eq!(panel.comments().comments()[0].body(), "first");
        assert_eq!(
            panel.key(&key(KeyCode::Char('u'))),
            DiffPanelAction::Info(COMMENT_RESTORED_NOTICE)
        );
        assert_eq!(panel.comments().len(), 2);
        press(&mut panel, KeyCode::Char('C'));
        press(&mut panel, KeyCode::Down);
        assert_eq!(
            panel.key(&key(KeyCode::Backspace)),
            DiffPanelAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert_eq!(panel.comments().len(), 1);
        press(&mut panel, KeyCode::Char('C'));
        press(&mut panel, KeyCode::Enter);
        assert!(panel.paste(" updated"));
        panel.set_comments(CommentBuffer::new());
        assert_eq!(panel.key(&save), DiffPanelAction::None);
        assert_eq!(panel.comments().comments()[0].body(), "first updated");
    }

    #[test]
    fn inline_comments_visual_select_author_render_edit_delete_and_send() {
        let raw = b"diff --git a/src/app.rs b/src/app.rs\n\
--- a/src/app.rs\n\
+++ b/src/app.rs\n\
@@ -1,2 +1,3 @@\n\
 fn run() {\n\
-    old();\n\
+    step_one();\n\
+    step_two();\n\
 }\n";
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 16));
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::new(1).unwrap()));

        assert!(matches!(
            panel.key(&shift_key(KeyCode::Char('S'))),
            DiffPanelAction::Notice(_)
        ));

        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('v'),
            KeyCode::Char('j'),
        ] {
            assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        }
        assert_eq!(panel.key(&key(KeyCode::Esc)), DiffPanelAction::None);

        for code in [KeyCode::Char('v'), KeyCode::Char('k'), KeyCode::Char('c')] {
            assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        }
        assert!(panel.is_capturing_keys());
        assert!(panel.paste("Combine these two calls"));
        assert_eq!(panel.key(&ctrl_s), DiffPanelAction::None);
        assert!(!panel.is_capturing_keys());
        assert_eq!(panel.comments().len(), 1);

        let (_, lines) = render_lines(&mut panel, 72, 16);
        let screen = lines.join("\n");
        assert!(screen.contains("▎"), "expected compact bar:\n{screen}");
        assert!(screen.contains("[C1]"), "expected C1 badge:\n{screen}");
        assert!(
            screen.contains("Combine these two calls"),
            "expected comment body:\n{screen}"
        );
        assert!(
            screen.contains("1 note"),
            "expected header note count:\n{screen}"
        );

        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('i'))), DiffPanelAction::None);
        assert!(panel.is_capturing_keys());
        assert!(panel.paste(" now"));
        assert_eq!(panel.key(&ctrl_s), DiffPanelAction::None);
        assert_eq!(
            panel.comments().comments()[0].body(),
            "Combine these two calls now"
        );

        let action = panel.key(&shift_key(KeyCode::Char('S')));
        let DiffPanelAction::SendComments(batch) = action else {
            panic!("expected DiffPanelAction::SendComments, got {action:?}");
        };
        assert_eq!(batch.snapshot().len(), 1);
        assert!(batch.prompt().contains("src/app.rs"));
        assert!(batch.prompt().contains("Combine these two calls now"));

        assert_eq!(
            panel.key(&key(KeyCode::Char('d'))),
            DiffPanelAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert!(panel.comments().is_empty());
        assert_eq!(
            panel.key(&key(KeyCode::Char('u'))),
            DiffPanelAction::Info(COMMENT_RESTORED_NOTICE)
        );
        assert_eq!(panel.comments().len(), 1);
        assert_eq!(
            panel.key(&key(KeyCode::Backspace)),
            DiffPanelAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert!(panel.comments().is_empty());
    }

    #[test]
    fn hardware_cursor_stays_on_the_active_row_below_a_comment() {
        let raw = b"diff --git a/src/app.rs b/src/app.rs\n\
--- a/src/app.rs\n\
+++ b/src/app.rs\n\
@@ -1,2 +1,2 @@\n\
 fn run() {\n\
-    old();\n\
+    new();\n";
        let mut panel = DiffPanel::loading(said("feat"));
        let area = Rect::new(0, 0, 72, 20);
        panel.resize(area);
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::new(1).unwrap()));
        for code in ['j', 'j', 'c'] {
            assert_eq!(panel.key(&key(KeyCode::Char(code))), DiffPanelAction::None);
        }
        assert!(panel.paste("name the caller"));
        let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(panel.key(&save), DiffPanelAction::None);

        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        let mut buffer = Buffer::empty(area);
        let (_, cursor) = panel.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let cursor = cursor.expect("a row is active");
        let y = cursor.position.y;
        let row_at =
            |y: u16| -> String { (0..area.width).map(|x| buffer[(x, y)].symbol()).collect() };
        assert!(
            row_at(y - 1).contains("name the caller"),
            "{}",
            row_at(y - 1)
        );
        assert!(row_at(y).contains("new();"), "{}", row_at(y));
    }

    #[test]
    fn compact_comments_and_code_rows_render_non_color_cues_under_colourless() {
        let raw = b"diff --git a/src/app.rs b/src/app.rs\n\
--- a/src/app.rs\n\
+++ b/src/app.rs\n\
@@ -1,2 +1,3 @@\n\
 fn run() {\n\
-    old();\n\
+    step_one();\n\
+    step_two();\n\
 }\n";
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 16));
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::new(1).unwrap()));

        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('c'),
        ] {
            assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        }
        assert!(panel.paste("Check old call"));
        assert_eq!(panel.key(&ctrl_s), DiffPanelAction::None);

        let area = Rect::new(0, 0, 72, 16);
        let mut active_buf = Buffer::empty(area);
        let _ = panel.draw(
            &mut active_buf,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
        moonlight::Look::Colourless.recolour(&mut active_buf);
        let active_lines: Vec<String> = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| active_buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let active_screen = active_lines.join("\n");
        assert!(active_screen.contains("┃ ▸ [C1]"), "{active_screen}");
        let header_y = active_lines
            .iter()
            .position(|line| line.contains("┃ ▸ [C1]"))
            .expect("active comment header row");
        let header_y = u16::try_from(header_y).unwrap();
        assert!(
            active_buf[(3, header_y)].modifier.contains(Modifier::BOLD),
            "active comment header is bold under Colourless"
        );
        assert!(
            active_lines.iter().any(|line| line.starts_with("│▸   1 +")),
            "cursor marker on added row:\n{active_screen}"
        );

        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        let mut inactive_buf = Buffer::empty(area);
        let _ = panel.draw(
            &mut inactive_buf,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
        moonlight::Look::Colourless.recolour(&mut inactive_buf);
        let inactive_lines: Vec<String> = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| inactive_buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let inactive_screen = inactive_lines.join("\n");
        assert!(inactive_screen.contains("▎ [C1]"), "{inactive_screen}");
        assert!(!inactive_screen.contains("▸ [C1]"), "{inactive_screen}");
        assert!(
            inactive_lines
                .iter()
                .any(|line| line.starts_with("│▸   2 +")),
            "cursor marker on second added row:\n{inactive_screen}"
        );

        assert_eq!(panel.key(&key(KeyCode::Char('v'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('k'))), DiffPanelAction::None);
        let mut selected_buf = Buffer::empty(area);
        let _ = panel.draw(
            &mut selected_buf,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
        moonlight::Look::Colourless.recolour(&mut selected_buf);
        let selected_lines: Vec<String> = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| selected_buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let selected_screen = selected_lines.join("\n");
        assert!(
            selected_lines
                .iter()
                .any(|line| line.starts_with("│◆   1 +")),
            "cursor-selected marker on added row:\n{selected_screen}"
        );
        assert!(
            selected_lines
                .iter()
                .any(|line| line.starts_with("││   2 +")),
            "selected marker on second added row:\n{selected_screen}"
        );

        for (width, expect_marker) in [(16u16, true), (10u16, true), (9u16, false)] {
            let narrow = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(narrow);
            draw_code_row(
                &mut buf,
                narrow,
                7,
                '+',
                "let x = 1;",
                crate::indicators::DiffRowMark::Cursor,
                CodeRowStyle {
                    text: moonlight::GREEN,
                    gutter: moonlight::GREEN,
                    background: CURSOR_BACKGROUND,
                },
            );
            let rendered: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
            assert_eq!(rendered.starts_with('▸'), expect_marker, "{rendered:?}");
        }
    }

    #[test]
    fn focused_comment_drops_its_prefix_before_it_clips_the_location() {
        let raw = b"diff --git a/src/app.rs b/src/app.rs\n\
--- a/src/app.rs\n\
+++ b/src/app.rs\n\
@@ -1,1 +1,2 @@\n\
 fn run() {}\n\
+fn stop() {}\n";
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 16));
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::new(1).unwrap()));
        for code in [KeyCode::Char('j'), KeyCode::Char('j'), KeyCode::Char('c')] {
            assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        }
        assert!(panel.paste("Why"));
        assert_eq!(
            panel.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            DiffPanelAction::None
        );

        let label = panel.comments().comments()[0].anchor().location_label();
        let plain = format!("┃ [C1] {label}");
        let prefixed = format!("┃ ▸ [C1] {label}");
        let border = 1;
        let prefixed_width = u16::try_from(prefixed.width()).unwrap() + border;
        for (width, expected) in [
            (prefixed_width, &prefixed),
            (prefixed_width - 1, &plain),
            (prefixed_width - 2, &plain),
        ] {
            panel.resize(Rect::new(0, 0, width, 16));
            let (_, lines) = render_lines(&mut panel, width, 16);
            let screen = lines.join("\n");
            assert!(screen.contains(expected.as_str()), "{width}:\n{screen}");
        }
    }

    #[test]
    fn code_rows_and_overflow_ellipses_maintain_readable_contrast_across_themes() {
        let raw = b"diff --git a/src/sample.rs b/src/sample.rs\n\
--- a/src/sample.rs\n\
+++ a/src/sample.rs\n\
@@ -1,3 +1,3 @@\n\
 fn context_line_that_is_long_enough_to_overflow_narrow_panel() {\n\
-    let removed_line_that_is_long_enough_to_overflow_narrow_panel = 1;\n\
+    let added_line_that_is_long_enough_to_overflow_narrow_panel = 2;\n\
 }\n";
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 36, 14));
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::new(1).unwrap()));

        let (unselected_buf, _) = render_lines(&mut panel, 36, 14);
        assert!(
            unselected_buf
                .content()
                .iter()
                .any(|cell| cell.symbol() == "…" && cell.bg == ADDED_BACKGROUND),
            "added row should render overflow ellipsis"
        );
        moonlight::assert_buffer_contrast(&unselected_buf, "diff panel unselected rows");

        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('v'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
        ] {
            assert_eq!(panel.key(&key(code)), DiffPanelAction::None);
        }
        let (selected_buf, _) = render_lines(&mut panel, 36, 14);
        assert!(
            selected_buf
                .content()
                .iter()
                .any(|cell| cell.symbol() == "…" && cell.bg == SELECT_BACKGROUND),
            "selected row should render overflow ellipsis"
        );
        moonlight::assert_buffer_contrast(&selected_buf, "diff panel selected rows");
    }

    fn make_anchor(
        path: &str,
        line: u32,
        side: CommentSide,
        text: &str,
    ) -> lune_diff::viewer::CommentAnchor {
        let mut snippet = lune_diff::viewer::ExcerptBuffer::default();
        assert!(snippet.try_push_line(Some(' '), text));
        lune_diff::viewer::CommentAnchor::new(
            FilePath::parse(path).unwrap(),
            lune_diff::viewer::LineRange::single(line),
            side,
            snippet.finish().unwrap(),
        )
    }

    #[test]
    fn comment_cache_reuses_across_draws_and_invalidates_on_mutations_and_resizes() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 60, 20));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));

        let mut initial = CommentBuffer::new();
        initial
            .add(
                make_anchor(
                    "crates/alpha/src/first.rs",
                    2,
                    CommentSide::Right,
                    "let fresh = 2;",
                ),
                "initial body text that wraps cleanly",
            )
            .unwrap();
        let initial_rev = initial.revision();
        panel.set_comments(initial);

        let (_, first_frame) = render_lines(&mut panel, 60, 20);
        let rebuilds_after_first = panel.comment_cache_rebuilds;
        for _ in 0..5 {
            let (_, frame) = render_lines(&mut panel, 60, 20);
            assert_eq!(frame, first_frame);
        }
        assert_eq!(
            panel.comment_cache_rebuilds, rebuilds_after_first,
            "repeated draws at identical width and revision must reuse comment cache"
        );

        panel.resize(Rect::new(0, 0, 60, 24));
        let _ = render_lines(&mut panel, 60, 24);
        assert_eq!(
            panel.comment_cache_rebuilds, rebuilds_after_first,
            "height-only resize must reuse comment cache"
        );

        panel.resize(Rect::new(0, 0, 36, 24));
        let _ = render_lines(&mut panel, 36, 24);
        assert_eq!(
            panel.comment_cache_rebuilds,
            rebuilds_after_first + 1,
            "width change must rebuild comment cache"
        );
        let rebuilds_after_resize = panel.comment_cache_rebuilds;

        let mut replacement = CommentBuffer::new();
        replacement
            .add(
                make_anchor(
                    "crates/alpha/src/first.rs",
                    2,
                    CommentSide::Right,
                    "let fresh = 2;",
                ),
                "replacement buffer same revision",
            )
            .unwrap();
        assert_eq!(
            replacement.revision(),
            initial_rev,
            "replacement buffer exercises same numeric revision edge case"
        );
        panel.set_comments(replacement);
        let (_, replaced_lines) = render_lines(&mut panel, 36, 24);
        assert!(
            panel.comment_cache_rebuilds > rebuilds_after_resize,
            "set_comments must invalidate cache even when numeric revision matches"
        );
        let replaced_screen = replaced_lines.join("\n");
        assert!(
            replaced_screen.contains("replacement buffer"),
            "expected replacement comment body:\n{replaced_screen}"
        );
        assert!(
            !replaced_screen.contains("initial body text"),
            "stale cached comment must not remain:\n{replaced_screen}"
        );

        for _ in 0..4 {
            assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        }
        let rebuilds_before_edit = panel.comment_cache_rebuilds;
        assert_eq!(panel.key(&key(KeyCode::Char('i'))), DiffPanelAction::None);
        assert!(panel.paste(" edited"));
        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(panel.key(&ctrl_s), DiffPanelAction::None);
        let (_, edited_lines) = render_lines(&mut panel, 60, 24);
        assert!(panel.comment_cache_rebuilds > rebuilds_before_edit);
        assert!(edited_lines.join("\n").contains("edited"));

        let rebuilds_before_delete = panel.comment_cache_rebuilds;
        assert_eq!(
            panel.key(&key(KeyCode::Char('d'))),
            DiffPanelAction::Info(COMMENT_DELETED_NOTICE)
        );
        let (_, deleted_lines) = render_lines(&mut panel, 60, 24);
        assert!(panel.comment_cache_rebuilds > rebuilds_before_delete);
        assert!(!deleted_lines.join("\n").contains("[C1]"));
    }

    #[test]
    fn comment_cache_preserves_order_for_context_added_and_deleted_rows() {
        let raw = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,3 +1,4 @@\n",
            " fn demo() {\n",
            "-    old();\n",
            "+    first();\n",
            "+    second();\n",
            " }\n",
        );
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        assert!(panel.loaded(Ok(loaded_from(raw.as_bytes())), NonZeroU64::new(1).unwrap()));

        let mut comments = CommentBuffer::new();
        let c1 = comments
            .add(
                make_anchor("src/lib.rs", 4, CommentSide::Right, "}"),
                "context right first",
            )
            .unwrap();
        let c2 = comments
            .add(
                make_anchor("src/lib.rs", 3, CommentSide::Left, "}"),
                "context left second",
            )
            .unwrap();
        let _c3 = comments
            .add(
                make_anchor("src/lib.rs", 4, CommentSide::Right, "}"),
                "context right third",
            )
            .unwrap();
        let _c4 = comments
            .add(
                make_anchor("src/lib.rs", 2, CommentSide::Left, "old();"),
                "deleted note",
            )
            .unwrap();
        let _c5 = comments
            .add(
                make_anchor("src/lib.rs", 3, CommentSide::Right, "second();"),
                "added note",
            )
            .unwrap();
        panel.set_comments(comments);

        let (_, lines) = render_lines(&mut panel, 72, 24);
        let screen = lines.join("\n");
        let pos_deleted = screen
            .find("deleted note")
            .expect("deleted comment rendered");
        let pos_added = screen.find("added note").expect("added comment rendered");
        let pos_c1 = screen
            .find("context right first")
            .expect("C1 context right rendered");
        let pos_c2 = screen
            .find("context left second")
            .expect("C2 context left rendered");
        let pos_c3 = screen
            .find("context right third")
            .expect("C3 context right rendered");
        assert!(pos_deleted < pos_added);
        assert!(pos_added < pos_c1);
        assert!(pos_c1 < pos_c2);
        assert!(pos_c2 < pos_c3);

        assert_eq!(
            panel.key(&shift_key(KeyCode::Char('G'))),
            DiffPanelAction::None
        );
        assert_eq!(panel.current_comment_id(), Some(c1));

        let mut left_first = CommentBuffer::new();
        let l1 = left_first
            .add(
                make_anchor("src/lib.rs", 3, CommentSide::Left, "}"),
                "left comes first",
            )
            .unwrap();
        let _r2 = left_first
            .add(
                make_anchor("src/lib.rs", 4, CommentSide::Right, "}"),
                "right comes second",
            )
            .unwrap();
        panel.set_comments(left_first);
        assert_eq!(panel.current_comment_id(), Some(l1));
        assert_ne!(c1, c2);
    }

    #[test]
    fn comment_cache_handles_empty_buffer_and_zero_width() {
        let empty = CommentBuffer::new();
        let empty_cache = build_comment_cache(
            &empty,
            CommentCacheKey {
                body_width: 60,
                comment_revision: empty.revision(),
            },
        );
        assert_eq!(empty_cache.entries.capacity(), 0);
        assert_eq!(empty_cache.by_anchor.capacity(), 0);

        let mut comments = CommentBuffer::new();
        comments
            .add(
                make_anchor("src/lib.rs", 1, CommentSide::Right, "fn a() {}"),
                "abc",
            )
            .unwrap();
        let zero_width_cache = build_comment_cache(
            &comments,
            CommentCacheKey {
                body_width: 0,
                comment_revision: comments.revision(),
            },
        );
        assert_eq!(compact_comment_body_cols(0), 1);
        assert_eq!(
            zero_width_cache.entries[0].wrapped_body,
            wrap_box_text("abc", 1)
        );
        assert_eq!(zero_width_cache.entries[0].visual_height(), 4);

        let mut panel = DiffPanel::loading(said("feat"));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        panel.set_comments(comments);
        let _ = render_lines(&mut panel, 0, 0);
        let _ = render_lines(&mut panel, 2, 4);
    }

    #[test]
    fn comment_cache_stays_constant_across_repeated_frames_with_max_comments() {
        use std::fmt::Write as _;

        let mut raw = String::from(
            "diff --git a/src/many.rs b/src/many.rs\n\
--- a/src/many.rs\n\
+++ b/src/many.rs\n\
@@ -0,0 +1,64 @@\n",
        );
        for line in 1..=LOCAL_COMMENTS_MAX {
            let _ = writeln!(raw, "+let value_{line} = {line};");
        }

        let mut comments = CommentBuffer::new();
        let body = "This comment body exercises word wrapping across multiple lines in the compact diff panel box.";
        for line in 1..=LOCAL_COMMENTS_MAX {
            let line_no = u32::try_from(line).unwrap();
            comments
                .add(
                    make_anchor(
                        "src/many.rs",
                        line_no,
                        CommentSide::Right,
                        &format!("let value_{line} = {line};"),
                    ),
                    body,
                )
                .unwrap();
        }
        assert_eq!(comments.len(), LOCAL_COMMENTS_MAX);

        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 30));
        assert!(panel.loaded(Ok(loaded_from(raw.as_bytes())), NonZeroU64::new(1).unwrap()));
        panel.set_comments(comments);

        let area = Rect::new(0, 0, 72, 30);
        let mut buffer = Buffer::empty(area);
        let _ = panel.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let rebuilds_after_first = panel.comment_cache_rebuilds;

        for _ in 0..100 {
            let _ = panel.draw(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                SingleKeyShortcuts::Enabled,
                false,
            );
        }

        assert_eq!(
            panel.comment_cache_rebuilds, rebuilds_after_first,
            "100 repeated frames with 64 comments must not rebuild comment cache"
        );
    }

    #[test]
    fn source_control_drawer_toggles_and_preserves_panel_width() {
        assert_eq!(panel_width(300), PANEL_WIDTH_MAX);

        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 30));
        assert!(!panel.source_control().is_open());

        let action = panel.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(
            action,
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );
        assert!(panel.source_control().is_open());

        let open_commit = panel.key(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(open_commit, DiffPanelAction::None);
        assert!(panel.is_capturing_keys());

        let area = Rect::new(0, 0, 72, 30);
        let mut buffer = Buffer::empty(area);
        let _ = panel.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            SingleKeyShortcuts::Enabled,
            false,
        );
    }

    #[test]
    fn diff_panel_respects_single_key_shortcuts_modes_and_preserves_editor_typing() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));

        for ch in [
            'D', 'r', 'C', 'S', 'j', 'k', 'n', 'N', 'g', 'G', 'v', 'c', 'i', 'd', 'u',
        ] {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            let ev = KeyEvent::new(KeyCode::Char(ch), mods);
            assert_eq!(
                panel.key_with_capacity(&ev, true, SingleKeyShortcuts::Disabled),
                DiffPanelAction::None,
                "bare/shifted {ch} suppressed in Disabled mode"
            );
            assert_eq!(
                panel.key_with_capacity(&ev, true, SingleKeyShortcuts::Alt),
                DiffPanelAction::None,
                "bare/shifted {ch} suppressed in Alt mode"
            );
        }
        assert!(!panel.is_capturing_keys());

        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('R'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                true,
                SingleKeyShortcuts::Alt
            ),
            DiffPanelAction::Reload
        );
        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(
                    KeyCode::Char(DIFF_PANEL),
                    KeyModifiers::ALT | KeyModifiers::SHIFT
                ),
                true,
                SingleKeyShortcuts::Alt
            ),
            DiffPanelAction::Close
        );

        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Down), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Down), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys(), "Alt+c opens comment editor");
        for ch in ['h', 'i'] {
            assert_eq!(
                panel.key_with_capacity(
                    &key(KeyCode::Char(ch)),
                    true,
                    SingleKeyShortcuts::Disabled
                ),
                DiffPanelAction::None
            );
        }
        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                true,
                SingleKeyShortcuts::Disabled
            ),
            DiffPanelAction::None
        );
        assert!(!panel.is_capturing_keys());
        assert_eq!(panel.comments().len(), 1);
        assert_eq!(panel.comments().comments()[0].body(), "hi");

        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Delete), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::Info("comment deleted")
        );
        assert!(panel.comments().is_empty());
        assert_eq!(
            panel.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            DiffPanelAction::Info(COMMENT_RESTORED_NOTICE)
        );
        assert_eq!(panel.comments().len(), 1);
        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::Close
        );
    }

    fn drawer_status(files: Vec<WorktreeFile>) -> SourceControlAnswer {
        SourceControlAnswer::Status(Ok(WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: Some("main".to_owned()),
            upstream: None,
            files,
            in_progress: None,
            head_message: None,
        }))
    }

    #[test]
    fn footer_hints_surface_source_control_and_retry_across_widths() {
        let mut panel = DiffPanel::loading(said("feat"));
        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        let rev3 = NonZeroU64::new(3).unwrap();

        assert!(panel.loaded(Err("git failed".to_owned()), rev1));
        let (_, failed_wide) = render_lines(&mut panel, 60, 12);
        assert!(failed_wide[11].contains("s git"), "{}", failed_wide[11]);
        assert!(failed_wide[11].contains("r retry"), "{}", failed_wide[11]);
        let (_, failed_narrow) = render_lines(&mut panel, 6, 12);
        assert!(failed_narrow[11].contains("Esc"), "{}", failed_narrow[11]);

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev2));
        let (_, normal_wide) = render_lines(&mut panel, 96, 12);
        assert!(normal_wide[11].contains("s git"), "{}", normal_wide[11]);
        let (_, normal_medium) = render_lines(&mut panel, 32, 12);
        assert!(normal_medium[11].contains("s git"), "{}", normal_medium[11]);
        let (_, normal_narrow) = render_lines(&mut panel, 6, 12);
        assert!(normal_narrow[11].contains("Esc"), "{}", normal_narrow[11]);

        assert!(panel.loaded(Err("refresh timed out".to_owned()), rev3));
        let (_, stale_wide) = render_lines(&mut panel, 96, 12);
        assert!(stale_wide[11].contains("s git"), "{}", stale_wide[11]);
        assert!(stale_wide[11].contains("r retry"), "{}", stale_wide[11]);
        let (_, stale_narrow) = render_lines(&mut panel, 6, 12);
        assert!(stale_narrow[11].contains("Esc"), "{}", stale_narrow[11]);

        assert_eq!(
            panel.key(&key(KeyCode::Char('s'))),
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );
        let (_, drawer_loading) = render_lines(&mut panel, PANEL_WIDTH_MAX, 16);
        assert!(
            drawer_loading[15].contains("r reload · s/Esc close"),
            "{}",
            drawer_loading[15]
        );
        assert!(
            !drawer_loading[15].contains("Enter stage"),
            "{}",
            drawer_loading[15]
        );

        let status = drawer_status(vec![WorktreeFile {
            path: "crates/alpha/src/first.rs".to_owned(),
            state: FileState::Unstaged,
        }]);
        assert!(!panel.source_control_mut().answered(status));
        let (_, drawer_wide) = render_lines(&mut panel, PANEL_WIDTH_MAX, 16);
        for hint in [
            "Enter stage",
            "a all",
            "U unstage",
            "c commit",
            "A amend",
            "p push",
            "P PR",
            "r reload",
            "s/Esc close",
        ] {
            assert!(drawer_wide[15].contains(hint), "{}", drawer_wide[15]);
        }
        assert!(
            !drawer_wide[15].contains("U unstage all"),
            "{}",
            drawer_wide[15]
        );
        assert!(!drawer_wide[15].contains("r retry"), "{}", drawer_wide[15]);
        for (width, hint) in [
            (84, "A amend"),
            (56, "Enter stage"),
            (44, "r reload"),
            (34, "c commit"),
            (24, "r reload · s/Esc close"),
        ] {
            let (_, drawer) = render_lines(&mut panel, width, 16);
            assert!(drawer[15].contains(hint), "{width}: {}", drawer[15]);
        }
        let (_, drawer_compact) = render_lines(&mut panel, 18, 16);
        assert!(
            drawer_compact[15].contains("r reload · Esc"),
            "{}",
            drawer_compact[15]
        );
        let (_, drawer_narrow) = render_lines(&mut panel, 12, 16);
        assert!(
            drawer_narrow[15].contains("Esc close"),
            "{}",
            drawer_narrow[15]
        );
    }

    fn render_footer_with(
        panel: &mut DiffPanel,
        width: u16,
        shortcuts: SingleKeyShortcuts,
    ) -> String {
        let area = Rect::new(0, 0, width, 16);
        let mut buffer = Buffer::empty(area);
        let _ = panel.draw(&mut buffer, area, SystemTime::UNIX_EPOCH, shortcuts, false);
        (0..width).map(|x| buffer[(x, 15)].symbol()).collect()
    }

    #[test]
    fn a_draft_owns_the_panel_hints_and_animates_only_with_motion_enabled() {
        let mut panel = DiffPanel::loading(said("feat"));
        let _ = panel.key(&key(KeyCode::Char('s')));
        let _ = panel.key(&key(KeyCode::Char('c')));
        let draft = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert!(matches!(
            panel.key(&draft),
            DiffPanelAction::SourceControl(SourceControlAsk::Draft(_))
        ));

        let area = Rect::new(0, 0, 72, 20);
        let draw = |panel: &mut DiffPanel, reduced, wall| {
            crate::sidebar::with_reduced_motion(reduced, || {
                let mut buffer = Buffer::empty(area);
                let (cadence, cursor) =
                    panel.draw(&mut buffer, area, wall, SingleKeyShortcuts::Enabled, false);
                assert_eq!(
                    cursor.unwrap().role,
                    crate::cursor::CursorRole::NavigationRow
                );
                assert_eq!(cadence.spinning(), !reduced);
                buffer
            })
        };
        let first = SystemTime::UNIX_EPOCH;
        let next = first + std::time::Duration::from_millis(100);
        assert_ne!(
            draw(&mut panel, false, first),
            draw(&mut panel, false, next)
        );
        assert_eq!(draw(&mut panel, true, first), draw(&mut panel, true, next));

        let (_, rows) = render_lines(&mut panel, area.width, area.height);
        assert!(rows.iter().any(|row| row.contains("Cancel draft")));
        assert_eq!(rows.last().unwrap().trim_end(), "│");
        let _ = panel.key(&key(KeyCode::Esc));
        assert!(panel.source_control().has_modal());
        let _ = panel.key(&key(KeyCode::Esc));
        assert!(!panel.source_control().has_modal());
        assert!(
            render_footer_with(&mut panel, area.width, SingleKeyShortcuts::Enabled)
                .contains("Esc close")
        );
    }

    #[test]
    fn drawer_footer_follows_pending_actions_and_the_selected_file() {
        let mut panel = DiffPanel::loading(said("feat"));
        assert_eq!(
            panel.key(&key(KeyCode::Char('s'))),
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );
        let file = |state| WorktreeFile {
            path: "file".to_owned(),
            state,
        };
        let status = drawer_status(vec![file(FileState::PartlyStaged)]);
        assert!(!panel.source_control_mut().answered(status));
        let footer = |panel: &mut DiffPanel, shortcuts| {
            render_footer_with(panel, PANEL_WIDTH_MAX, shortcuts)
        };
        let enabled = SingleKeyShortcuts::Enabled;
        assert!(footer(&mut panel, enabled).contains("Enter stage"));
        let enter = key(KeyCode::Enter);
        assert!(matches!(
            panel.key(&enter),
            DiffPanelAction::SourceControl(SourceControlAsk::Stage {
                change: StageChange::Stage,
                ..
            })
        ));
        assert_eq!(panel.key(&enter), DiffPanelAction::None);
        assert_eq!(
            footer(&mut panel, enabled).trim_end(),
            "│ r reload · s/Esc close"
        );
        assert_eq!(
            footer(&mut panel, SingleKeyShortcuts::Disabled).trim_end(),
            "│ Esc close"
        );
        let staged = SourceControlAnswer::Staged(Ok(vec![file(FileState::Staged)]));
        assert!(!panel.source_control_mut().answered(staged));
        let wide = footer(&mut panel, enabled);
        assert!(wide.contains("U unstage all"), "{wide}");
        assert!(wide.trim_end().ends_with("s/Esc"), "{wide}");
        for mode in [
            enabled,
            SingleKeyShortcuts::Alt,
            SingleKeyShortcuts::Disabled,
        ] {
            let shown = footer(&mut panel, mode);
            assert!(shown.contains("Enter unstage"), "{shown}");
        }
        assert!(matches!(
            panel.key(&enter),
            DiffPanelAction::SourceControl(SourceControlAsk::Stage {
                change: StageChange::Unstage,
                ..
            })
        ));
    }

    #[test]
    fn failed_refresh_of_cached_drawer_status_offers_retry() {
        let mut panel = DiffPanel::loading(said("feat"));
        let read = DiffPanelAction::SourceControl(SourceControlAsk::Status);
        assert_eq!(panel.key(&key(KeyCode::Char('s'))), read);
        assert!(
            !panel
                .source_control_mut()
                .answered(drawer_status(Vec::new()))
        );
        assert_eq!(panel.key(&key(KeyCode::Char('r'))), read);
        assert!(
            !panel
                .source_control_mut()
                .answered(SourceControlAnswer::Status(Err("offline".to_owned())))
        );
        let retry = render_footer_with(&mut panel, 96, SingleKeyShortcuts::Alt);
        assert_eq!(retry.trim_end(), "│ Alt R retry · Alt s/Esc close");
        assert_eq!(panel.key(&key(KeyCode::Char('r'))), read);
        assert!(
            !panel
                .source_control_mut()
                .answered(drawer_status(Vec::new()))
        );
        assert!(
            render_footer_with(&mut panel, 96, SingleKeyShortcuts::Enabled).contains("r reload")
        );
    }

    #[test]
    fn idle_and_drawer_footers_gate_hints_by_state_across_panel_widths() {
        let mut panel = DiffPanel::loading(said("feat"));
        for width in [24, 44, 84, 96] {
            let footer = render_footer_with(&mut panel, width, SingleKeyShortcuts::Enabled);
            assert!(footer.contains("s git"), "{width}: {footer}");
            assert!(footer.contains("r reload"), "{width}: {footer}");
            for dead in ["j/k", "v sel", "c note", "Enter fold", "n/N"] {
                assert!(!footer.contains(dead), "{width}: {footer}");
            }
        }
        assert_eq!(
            render_footer_with(&mut panel, 24, SingleKeyShortcuts::Enabled),
            "│ s git · r reload · Esc"
        );
        assert_eq!(
            render_footer_with(&mut panel, 44, SingleKeyShortcuts::Enabled).trim_end(),
            "│ s git · r reload · D/Esc close"
        );
        let disabled_loading = render_footer_with(&mut panel, 44, SingleKeyShortcuts::Disabled);
        assert_eq!(disabled_loading.trim_end(), "│ Esc close");

        let rev1 = NonZeroU64::new(1).unwrap();
        let rev2 = NonZeroU64::new(2).unwrap();
        let rev3 = NonZeroU64::new(3).unwrap();
        let rev4 = NonZeroU64::new(4).unwrap();

        assert!(panel.loaded(Ok(loaded_from(b"")), rev1));
        for width in [24, 44, 84, 96] {
            let footer = render_footer_with(&mut panel, width, SingleKeyShortcuts::Enabled);
            assert!(footer.contains("s git"), "{width}: {footer}");
            assert!(footer.contains("r reload"), "{width}: {footer}");
            for dead in ["j/k", "v sel", "c note", "Enter fold", "n/N"] {
                assert!(!footer.contains(dead), "{width}: {footer}");
            }
        }

        assert!(panel.loaded(Err("refresh timed out".to_owned()), rev2));
        for width in [24, 44, 84, 96] {
            let footer = render_footer_with(&mut panel, width, SingleKeyShortcuts::Enabled);
            assert!(footer.contains("s git"), "{width}: {footer}");
            assert!(footer.contains("r retry"), "{width}: {footer}");
            for dead in ["j/k", "v sel", "c note", "Enter fold", "n/N"] {
                assert!(!footer.contains(dead), "{width}: {footer}");
            }
        }

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), rev3));
        let _ = render_footer_with(&mut panel, 84, SingleKeyShortcuts::Enabled);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('c'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('x'))), DiffPanelAction::None);
        assert_eq!(
            panel.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            DiffPanelAction::None
        );
        assert_eq!(panel.comments().len(), 1);

        let mut reopened = DiffPanel::loading(said("feat"));
        reopened.set_comments(panel.comments().clone());
        assert!(
            render_footer_with(&mut reopened, 84, SingleKeyShortcuts::Enabled)
                .contains("C list · S send")
        );
        assert!(reopened.loaded(Err("offline".to_owned()), rev1));
        let failed = render_footer_with(&mut reopened, 84, SingleKeyShortcuts::Enabled);
        assert!(
            failed.contains("C list · S send · s git · r retry"),
            "{failed}"
        );

        assert!(panel.loaded(Ok(loaded_from(b"")), rev4));
        let empty_with_notes = render_footer_with(&mut panel, 84, SingleKeyShortcuts::Enabled);
        for hint in ["C list", "S send", "s git", "r reload", "D/Esc close"] {
            assert!(empty_with_notes.contains(hint), "{empty_with_notes}");
        }
        assert!(!empty_with_notes.contains("j/k"), "{empty_with_notes}");

        let rev5 = NonZeroU64::new(5).unwrap();
        assert!(panel.loaded(Err("stale empty".to_owned()), rev5));
        let stale_empty_with_notes =
            render_footer_with(&mut panel, 84, SingleKeyShortcuts::Enabled);
        for hint in ["C list", "S send", "s git", "r retry", "D/Esc close"] {
            assert!(
                stale_empty_with_notes.contains(hint),
                "{stale_empty_with_notes}"
            );
        }
        assert!(
            !stale_empty_with_notes.contains("j/k"),
            "{stale_empty_with_notes}"
        );

        assert_eq!(
            panel.key(&key(KeyCode::Char('s'))),
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );
        assert!(
            !panel
                .source_control_mut()
                .answered(SourceControlAnswer::Status(Err(
                    "not a git repository".to_owned()
                )))
        );
        for width in [24, 44, 84, 96] {
            let footer = render_footer_with(&mut panel, width, SingleKeyShortcuts::Enabled);
            assert_eq!(footer.trim_end(), "│ r retry · s/Esc close", "{width}");
        }
        assert_eq!(
            render_footer_with(&mut panel, 44, SingleKeyShortcuts::Disabled).trim_end(),
            "│ Esc close"
        );

        assert!(
            !panel
                .source_control_mut()
                .answered(drawer_status(Vec::new()))
        );
        assert_eq!(
            render_footer_with(&mut panel, 24, SingleKeyShortcuts::Enabled),
            "│ r reload · s/Esc close"
        );
        assert_eq!(
            render_footer_with(&mut panel, 44, SingleKeyShortcuts::Enabled).trim_end(),
            "│ p push · P PR · r reload · s/Esc close"
        );
        assert_eq!(
            render_footer_with(&mut panel, 84, SingleKeyShortcuts::Enabled).trim_end(),
            "│ A amend · p push · P PR · r reload · s/Esc close"
        );
        assert_eq!(
            render_footer_with(&mut panel, 96, SingleKeyShortcuts::Enabled).trim_end(),
            "│ A amend · p push · P PR · r reload · s/Esc close"
        );
        for width in [24, 44, 84, 96] {
            let footer = render_footer_with(&mut panel, width, SingleKeyShortcuts::Enabled);
            for dead in ["Enter stage", "a all", "U unstage", "c commit"] {
                assert!(!footer.contains(dead), "{width}: {footer}");
            }
        }
        assert_eq!(
            render_footer_with(&mut panel, 44, SingleKeyShortcuts::Disabled).trim_end(),
            "│ Esc close"
        );
    }

    #[test]
    fn drawer_open_forwards_diff_scroll_keys_and_isolates_modals() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        assert_eq!(
            panel.key(&key(KeyCode::Char('s'))),
            DiffPanelAction::SourceControl(SourceControlAsk::Status)
        );
        assert!(panel.source_control().is_open());
        assert!(!panel.source_control().has_modal());

        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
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

        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(panel.key(&ctrl_d), DiffPanelAction::None);
        let after_ctrl_d = panel.cursor_location();
        assert_ne!(
            after_ctrl_d,
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );
        assert_eq!(panel.key(&ctrl_u), DiffPanelAction::None);
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );

        assert_eq!(panel.key(&key(KeyCode::PageDown)), DiffPanelAction::None);
        let after_page_down = panel.cursor_location();
        assert_ne!(
            after_page_down,
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );
        assert_eq!(panel.key(&key(KeyCode::PageUp)), DiffPanelAction::None);
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );

        assert_eq!(panel.key(&key(KeyCode::Char('c'))), DiffPanelAction::None);
        assert!(panel.source_control().has_modal());
        let before_modal = panel.cursor_location();
        for ev in [
            key(KeyCode::Char('n')),
            shift_key(KeyCode::Char('N')),
            ctrl_d,
            ctrl_u,
            key(KeyCode::PageDown),
            key(KeyCode::PageUp),
        ] {
            assert_eq!(panel.key(&ev), DiffPanelAction::None);
            assert_eq!(panel.cursor_location(), before_modal);
        }
    }

    #[test]
    fn an_untracked_folder_selected_in_the_drawer_shows_its_first_file() {
        use crate::source_control_drawer::SourceControlAnswer;
        use luned::source_control::{FileState, WorktreeFile, WorktreeStatus};

        let files = ["crates/be", "crates/beta/", "crates/alph/", "crates/"];
        let status = WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: Some("main".to_owned()),
            upstream: None,
            files: files
                .map(|path| WorktreeFile {
                    path: path.to_owned(),
                    state: FileState::Untracked,
                })
                .to_vec(),
            in_progress: None,
            head_message: None,
        };
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        let _ = panel.key(&key(KeyCode::Char('s')));
        let _ = panel
            .source_control_mut()
            .answered(SourceControlAnswer::Status(Ok(status)));

        let first = "crates/alpha/src/first.rs";
        let second = "crates/beta/src/second.rs";
        for (step, selected, shown) in [
            ('j', "crates/beta/", second),
            ('j', "crates/alph/", second),
            ('j', "crates/", first),
            ('k', "crates/alph/", first),
            ('k', "crates/beta/", second),
            ('k', "crates/be", second),
        ] {
            assert_eq!(panel.key(&key(KeyCode::Char(step))), DiffPanelAction::None);
            assert_eq!(panel.source_control().selected_path(), Some(selected));
            assert_eq!(
                panel.cursor_location(),
                Some((shown.to_owned(), None, None)),
                "{selected}"
            );
        }
    }

    #[test]
    fn drawer_selection_syncs_diff_cursor_and_ignores_missing_or_unloaded() {
        use crate::source_control_drawer::SourceControlAnswer;
        use luned::source_control::{FileState, WorktreeFile, WorktreeStatus};

        let status = WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: Some("main".to_owned()),
            upstream: None,
            files: vec![
                WorktreeFile {
                    path: "crates/alpha/src/first.rs".to_owned(),
                    state: FileState::Unstaged,
                },
                WorktreeFile {
                    path: "untracked.rs".to_owned(),
                    state: FileState::Untracked,
                },
                WorktreeFile {
                    path: "crates/beta/src/second.rs".to_owned(),
                    state: FileState::Staged,
                },
            ],
            in_progress: None,
            head_message: None,
        };

        let mut loading_panel = DiffPanel::loading(said("feat"));
        loading_panel.resize(Rect::new(0, 0, 72, 24));
        let _ = loading_panel.key(&key(KeyCode::Char('s')));
        let _ = loading_panel
            .source_control_mut()
            .answered(SourceControlAnswer::Status(Ok(status.clone())));
        assert_eq!(
            loading_panel.key(&key(KeyCode::Char('j'))),
            DiffPanelAction::None
        );
        assert_eq!(loading_panel.cursor_location(), None);

        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        let _ = panel.key(&key(KeyCode::Char('s')));
        let _ = panel
            .source_control_mut()
            .answered(SourceControlAnswer::Status(Ok(status)));

        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.source_control().selected_path(), Some("untracked.rs"));
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );

        assert_eq!(panel.key(&key(KeyCode::Down)), DiffPanelAction::None);
        assert_eq!(
            panel.source_control().selected_path(),
            Some("crates/beta/src/second.rs")
        );
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/beta/src/second.rs".to_owned(), None, None))
        );

        assert_eq!(panel.key(&key(KeyCode::Char('k'))), DiffPanelAction::None);
        assert_eq!(panel.source_control().selected_path(), Some("untracked.rs"));
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/beta/src/second.rs".to_owned(), None, None))
        );

        assert_eq!(panel.key(&key(KeyCode::Up)), DiffPanelAction::None);
        assert_eq!(
            panel.source_control().selected_path(),
            Some("crates/alpha/src/first.rs")
        );
        assert_eq!(
            panel.cursor_location(),
            Some(("crates/alpha/src/first.rs".to_owned(), None, None))
        );
    }

    fn selecting(panel: &DiffPanel) -> bool {
        matches!(
            &panel.state,
            PanelState::Loaded(LoadedState {
                content: LoadedContent::Populated(rows),
                ..
            }) if rows.is_selecting()
        )
    }

    #[test]
    fn disabled_mode_menu_commands_drive_stranded_diff_panel_workflows() {
        let mut panel = DiffPanel::loading(said("feat"));
        panel.resize(Rect::new(0, 0, 72, 24));
        let loading_ctx = panel.context().expect("loading panel exposes context");
        assert_eq!(loading_ctx.rows, None);
        assert_eq!(
            panel.run_command(DiffPanelCommand::Reload, true, SingleKeyShortcuts::Disabled,),
            DiffPanelAction::Reload
        );

        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        let loaded_ctx = panel.context().expect("loaded panel exposes context");
        assert!(loaded_ctx.fits(DiffPanelCommand::NextFile));
        assert!(!loaded_ctx.fits(DiffPanelCommand::SendComments));

        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Char('r')), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::None
        );

        let before = panel.cursor_location();
        assert_eq!(
            panel.run_command(
                DiffPanelCommand::NextFile,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        assert_ne!(panel.cursor_location(), before);
        assert_eq!(
            panel.run_command(
                DiffPanelCommand::PrevFile,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        assert_eq!(panel.cursor_location(), before);

        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Down), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Down), true, SingleKeyShortcuts::Disabled),
            DiffPanelAction::None
        );
        assert_eq!(
            panel.run_command(
                DiffPanelCommand::ToggleSelect,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        assert!(selecting(&panel));
        assert_eq!(
            panel.run_command(
                DiffPanelCommand::AddComment,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        assert!(panel.context().is_none());
        for ch in "check this".chars() {
            let _ = panel.key_with_capacity(
                &key(KeyCode::Char(ch)),
                true,
                SingleKeyShortcuts::Disabled,
            );
        }
        let _ = panel.key_with_capacity(
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            true,
            SingleKeyShortcuts::Disabled,
        );
        assert!(!panel.is_capturing_keys());
        let with_comment = panel.context().expect("comment saved");
        assert!(with_comment.fits(DiffPanelCommand::SendComments));
        assert!(with_comment.fits(DiffPanelCommand::EditComment));

        assert_eq!(
            panel.run_command(
                DiffPanelCommand::EditComment,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        let _ = panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Disabled);

        assert_eq!(
            panel.run_command(
                DiffPanelCommand::BrowseComments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        let _ = panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Disabled);

        assert!(matches!(
            panel.run_command(
                DiffPanelCommand::SendComments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::SendComments(_)
        ));
        assert_eq!(
            panel.run_command(
                DiffPanelCommand::BrowseComments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::None
        );
        let _ = panel.key_with_capacity(&key(KeyCode::Delete), true, SingleKeyShortcuts::Disabled);
        let _ = panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Disabled);
        let undoes = panel.context().expect("undo available");
        assert!(undoes.fits(DiffPanelCommand::UndoDeleteComment));
        assert_eq!(
            panel.run_command(
                DiffPanelCommand::UndoDeleteComment,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            DiffPanelAction::Info("comment restored")
        );
        assert!(panel.context().expect("restored").has_comments);
    }

    #[test]
    fn line_addresses_resolve_file_and_lines() {
        let loaded = loaded_from(sample_patch());
        let file = &loaded.patch().files[0];

        let context = ContextAddress::new(0, 0, 0, 0);
        assert_eq!(context.file(), 0);
        assert_eq!(
            FileRow::Code(CodeRowAddress::Context(context)).file_index(),
            0
        );
        let context_line = context.get(file);
        assert_eq!(context_line.old_line, 1);
        assert_eq!(context_line.new_line, 1);
        assert_eq!(context_line.text, "fn one() {");

        let deleted = DeletedAddress::new(0, 0, 1, 0);
        assert_eq!(deleted.file(), 0);
        assert_eq!(
            FileRow::Code(CodeRowAddress::Deleted(deleted)).file_index(),
            0
        );
        let deleted_line = deleted.get(file);
        assert_eq!(deleted_line.line, 2);
        assert_eq!(deleted_line.text, "    let old = 1;");

        let added = AddedAddress::new(0, 0, 1, 1);
        assert_eq!(added.file(), 0);
        assert_eq!(FileRow::Code(CodeRowAddress::Added(added)).file_index(), 0);
        let added_line = added.get(file);
        assert_eq!(added_line.line, 3);
        assert_eq!(added_line.text, "    let extra = 3;");
    }

    #[test]
    #[should_panic(expected = "context row references an existing hunk")]
    fn context_address_panics_on_out_of_bounds_hunk() {
        let loaded = loaded_from(sample_patch());
        let _ = ContextAddress::new(0, 1, 0, 0).get(&loaded.patch().files[0]);
    }

    #[test]
    #[should_panic(expected = "deleted row references an existing block")]
    fn deleted_address_panics_on_out_of_bounds_block() {
        let loaded = loaded_from(sample_patch());
        let _ = DeletedAddress::new(0, 0, 3, 0).get(&loaded.patch().files[0]);
    }

    #[test]
    #[should_panic(expected = "added row references an existing line")]
    fn added_address_panics_on_out_of_bounds_line() {
        let loaded = loaded_from(sample_patch());
        let _ = AddedAddress::new(0, 0, 1, 2).get(&loaded.patch().files[0]);
    }

    #[test]
    #[should_panic(expected = "ContextAddress is only constructed for Context blocks")]
    fn context_address_panics_on_changed_block() {
        let loaded = loaded_from(sample_patch());
        let _ = ContextAddress::new(0, 0, 1, 0).get(&loaded.patch().files[0]);
    }

    #[test]
    #[should_panic(expected = "DeletedAddress is only constructed for Changed blocks")]
    fn deleted_address_panics_on_context_block() {
        let loaded = loaded_from(sample_patch());
        let _ = DeletedAddress::new(0, 0, 0, 0).get(&loaded.patch().files[0]);
    }

    #[test]
    #[should_panic(expected = "AddedAddress is only constructed for Changed blocks")]
    fn added_address_panics_on_context_block() {
        let loaded = loaded_from(sample_patch());
        let _ = AddedAddress::new(0, 0, 0, 0).get(&loaded.patch().files[0]);
    }

    #[test]
    fn local_comment_dialog_inherits_two_press_esc_guard() {
        let mut panel = DiffPanel::loading(said("feat"));
        let area = Rect::new(0, 0, 72, 24);
        panel.resize(area);
        assert!(panel.loaded(Ok(loaded_from(sample_patch())), NonZeroU64::new(1).unwrap()));
        let _ = panel.key_with_capacity(&key(KeyCode::Down), true, SingleKeyShortcuts::Enabled);
        let _ = panel.key_with_capacity(&key(KeyCode::Down), true, SingleKeyShortcuts::Enabled);

        let render = |panel: &mut DiffPanel| {
            let mut buffer = Buffer::empty(area);
            let _ = panel.draw(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                SingleKeyShortcuts::Enabled,
                false,
            );
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let repeat_esc =
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);

        assert_eq!(
            panel.run_command(
                DiffPanelCommand::AddComment,
                true,
                SingleKeyShortcuts::Enabled
            ),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        assert_eq!(
            panel.key_with_capacity(&repeat_esc, true, SingleKeyShortcuts::Enabled),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        assert_eq!(
            panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Enabled),
            DiffPanelAction::None
        );
        assert!(!panel.is_capturing_keys());

        assert_eq!(
            panel.run_command(
                DiffPanelCommand::AddComment,
                true,
                SingleKeyShortcuts::Enabled
            ),
            DiffPanelAction::None
        );
        assert!(panel.is_capturing_keys());
        let _ =
            panel.key_with_capacity(&key(KeyCode::Char('x')), true, SingleKeyShortcuts::Enabled);
        let _ = panel.key_with_capacity(&repeat_esc, true, SingleKeyShortcuts::Enabled);
        assert!(panel.is_capturing_keys());
        assert!(!render(&mut panel).contains("Press again to discard"));

        let _ = panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Enabled);
        assert!(panel.is_capturing_keys());
        assert!(render(&mut panel).contains("Press again to discard"));
        let _ = panel.key_with_capacity(&repeat_esc, true, SingleKeyShortcuts::Enabled);
        assert!(panel.is_capturing_keys());

        assert!(panel.paste(" more"));
        assert!(!render(&mut panel).contains("Press again to discard"));

        let _ = panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Enabled);
        assert!(panel.is_capturing_keys());
        assert!(render(&mut panel).contains("Press again to discard"));
        let _ = panel.key_with_capacity(&key(KeyCode::Esc), true, SingleKeyShortcuts::Enabled);
        assert!(!panel.is_capturing_keys());
    }

    #[test]
    fn status_headers_fall_back_across_widths_with_expected_colors() {
        let label = said("feature-branch");
        let label_str = label.as_str();
        let border = 1u16;

        for (is_failed, status, expected_fg) in [
            (false, "loading…", moonlight::MUTE),
            (true, "failed", moonlight::RED),
        ] {
            let mut panel = DiffPanel::loading(label.clone());
            if is_failed {
                assert!(panel.loaded(
                    Err("git unavailable".to_owned()),
                    NonZeroU64::new(1).unwrap()
                ));
            }
            let full = format!(" diff: {label_str} · {status}");
            let medium = format!(" diff: {label_str}");
            let narrow = format!(" {label_str}");
            let bare = label_str.to_owned();

            let cases = [
                (u16::try_from(full.width()).unwrap(), full.as_str()),
                (u16::try_from(full.width() - 1).unwrap(), medium.as_str()),
                (u16::try_from(medium.width() - 1).unwrap(), narrow.as_str()),
                (u16::try_from(narrow.width() - 1).unwrap(), bare.as_str()),
            ];

            for (header_width, expected_text) in cases {
                let total_width = header_width + border;
                panel.resize(Rect::new(0, 0, total_width, 6));
                let (buffer, lines) = render_lines(&mut panel, total_width, 6);
                let rendered_header = lines[0].strip_prefix('│').unwrap();
                assert_eq!(
                    rendered_header.trim_end(),
                    expected_text,
                    "status={status} width={header_width}"
                );
                for x in border..total_width {
                    assert_eq!(
                        buffer[(x, 0)].bg,
                        moonlight::SURFACE,
                        "status={status} width={header_width} x={x}"
                    );
                }
                let text_len = u16::try_from(expected_text.width()).unwrap();
                for x in border..(border + text_len) {
                    assert_eq!(
                        buffer[(x, 0)].fg,
                        expected_fg,
                        "status={status} width={header_width} x={x}"
                    );
                }
            }
        }
    }

    #[test]
    fn code_rows_apply_kind_styling_and_background_precedence() {
        let raw = concat!(
            "diff --git a/src/sample.rs b/src/sample.rs\n",
            "--- a/src/sample.rs\n",
            "+++ b/src/sample.rs\n",
            "@@ -1,2 +1,2 @@\n",
            " fn keep() {}\n",
            "-let old = 1;\n",
            "+let new = 2;\n",
        )
        .as_bytes();
        let mut panel = DiffPanel::loading(said("feat"));
        let width = 48u16;
        let height = 12u16;
        panel.resize(Rect::new(0, 0, width, height));
        assert!(panel.loaded(Ok(loaded_from(raw)), NonZeroU64::new(1).unwrap()));

        let find_row = |lines: &[String], needle: &str| -> u16 {
            u16::try_from(
                lines
                    .iter()
                    .position(|line| line.contains(needle))
                    .expect("row present"),
            )
            .unwrap()
        };

        let expected_on = |fg: Color, bg: Color| -> Color {
            moonlight::line_on(Line::from(Span::styled("x", Style::new().fg(fg))), bg).spans[0]
                .style
                .fg
                .unwrap()
        };

        let assert_row_style = |buffer: &Buffer,
                                lines: &[String],
                                y: u16,
                                expected_prefix: &str,
                                expected_gutter_fg: Color,
                                expected_text_fg: Color,
                                expected_bg: Color| {
            let content = lines[usize::from(y)].strip_prefix('│').unwrap();
            assert!(
                content.contains(expected_prefix),
                "row {y} missing {expected_prefix:?}: {content:?}"
            );
            assert_eq!(
                buffer[(5, y)].fg,
                expected_on(expected_gutter_fg, expected_bg),
                "gutter fg at row {y}"
            );
            assert_eq!(
                buffer[(7, y)].fg,
                expected_on(expected_text_fg, expected_bg),
                "sign fg at row {y}"
            );
            assert_eq!(
                buffer[(10, y)].fg,
                expected_on(expected_text_fg, expected_bg),
                "code fg at row {y}"
            );
            for x in 1..width {
                assert_eq!(buffer[(x, y)].bg, expected_bg, "bg at ({x}, {y})");
            }
        };

        let (buf_default, lines_default) = render_lines(&mut panel, width, height);
        let ctx_y = find_row(&lines_default, "fn keep()");
        let del_y = find_row(&lines_default, "let old = 1;");
        let add_y = find_row(&lines_default, "let new = 2;");
        assert_row_style(
            &buf_default,
            &lines_default,
            ctx_y,
            "   1   fn keep()",
            moonlight::MUTE,
            moonlight::TEXT,
            Color::Reset,
        );
        assert_row_style(
            &buf_default,
            &lines_default,
            del_y,
            "   2 - let old = 1;",
            moonlight::RED,
            moonlight::RED,
            DELETED_BACKGROUND,
        );
        assert_row_style(
            &buf_default,
            &lines_default,
            add_y,
            "   2 + let new = 2;",
            moonlight::GREEN,
            moonlight::GREEN,
            ADDED_BACKGROUND,
        );

        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        let (buf_ctx_active, lines_ctx_active) = render_lines(&mut panel, width, height);
        assert_row_style(
            &buf_ctx_active,
            &lines_ctx_active,
            ctx_y,
            "▸   1   fn keep()",
            moonlight::MUTE,
            moonlight::TEXT,
            CURSOR_BACKGROUND,
        );
        assert_row_style(
            &buf_ctx_active,
            &lines_ctx_active,
            del_y,
            "   2 - let old = 1;",
            moonlight::RED,
            moonlight::RED,
            DELETED_BACKGROUND,
        );
        assert_row_style(
            &buf_ctx_active,
            &lines_ctx_active,
            add_y,
            "   2 + let new = 2;",
            moonlight::GREEN,
            moonlight::GREEN,
            ADDED_BACKGROUND,
        );

        assert_eq!(panel.key(&key(KeyCode::Char('v'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('j'))), DiffPanelAction::None);
        let (buf_selected, lines_selected) = render_lines(&mut panel, width, height);
        assert_row_style(
            &buf_selected,
            &lines_selected,
            ctx_y,
            "│   1   fn keep()",
            moonlight::MUTE,
            moonlight::TEXT,
            SELECT_BACKGROUND,
        );
        assert_row_style(
            &buf_selected,
            &lines_selected,
            del_y,
            "│   2 - let old = 1;",
            moonlight::RED,
            moonlight::RED,
            SELECT_BACKGROUND,
        );
        assert_row_style(
            &buf_selected,
            &lines_selected,
            add_y,
            "◆   2 + let new = 2;",
            moonlight::GREEN,
            moonlight::GREEN,
            CURSOR_BACKGROUND,
        );

        assert_eq!(panel.key(&key(KeyCode::Esc)), DiffPanelAction::None);
        assert_eq!(panel.key(&key(KeyCode::Char('k'))), DiffPanelAction::None);
        let (buf_del_active, lines_del_active) = render_lines(&mut panel, width, height);
        assert_row_style(
            &buf_del_active,
            &lines_del_active,
            ctx_y,
            "   1   fn keep()",
            moonlight::MUTE,
            moonlight::TEXT,
            Color::Reset,
        );
        assert_row_style(
            &buf_del_active,
            &lines_del_active,
            del_y,
            "▸   2 - let old = 1;",
            moonlight::RED,
            moonlight::RED,
            CURSOR_BACKGROUND,
        );
        assert_row_style(
            &buf_del_active,
            &lines_del_active,
            add_y,
            "   2 + let new = 2;",
            moonlight::GREEN,
            moonlight::GREEN,
            ADDED_BACKGROUND,
        );
    }

    #[test]
    #[should_panic(expected = "context row references an existing file")]
    fn context_code_row_rejects_out_of_bounds_file_index() {
        let loaded = loaded_from(sample_patch());
        let area = Rect::new(0, 0, 40, 1);
        let mut buffer = Buffer::empty(area);
        draw_addressed_code_row(
            &mut buffer,
            area,
            loaded.patch(),
            CodeRowAddress::Context(ContextAddress::new(loaded.patch().files.len(), 0, 0, 0)),
            crate::indicators::DiffRowMark::None,
        );
    }

    #[test]
    #[should_panic(expected = "deleted row references an existing file")]
    fn deleted_code_row_rejects_out_of_bounds_file_index() {
        let loaded = loaded_from(sample_patch());
        let area = Rect::new(0, 0, 40, 1);
        let mut buffer = Buffer::empty(area);
        draw_addressed_code_row(
            &mut buffer,
            area,
            loaded.patch(),
            CodeRowAddress::Deleted(DeletedAddress::new(loaded.patch().files.len(), 0, 0, 0)),
            crate::indicators::DiffRowMark::None,
        );
    }

    #[test]
    #[should_panic(expected = "added row references an existing file")]
    fn added_code_row_rejects_out_of_bounds_file_index() {
        let loaded = loaded_from(sample_patch());
        let area = Rect::new(0, 0, 40, 1);
        let mut buffer = Buffer::empty(area);
        draw_addressed_code_row(
            &mut buffer,
            area,
            loaded.patch(),
            CodeRowAddress::Added(AddedAddress::new(loaded.patch().files.len(), 0, 0, 0)),
            crate::indicators::DiffRowMark::None,
        );
    }
}

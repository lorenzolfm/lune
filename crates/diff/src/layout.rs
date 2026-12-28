use std::num::NonZeroUsize;
use std::ops::Range;

use crate::highlight::TokenSpan;
use crate::patch::{Block, ChangedBlock, ChangedLine, ContextLine, FileBody, Patch};
use crate::words::ByteSpan;

const DRIFT_ROWS_MAX: usize = 10;

const _: () = assert!(DRIFT_ROWS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContextRef {
    file: usize,
    hunk: usize,
    block: usize,
    line: usize,
}

impl ContextRef {
    #[must_use]
    pub const fn file(self) -> usize {
        self.file
    }

    #[must_use]
    pub const fn hunk(self) -> usize {
        self.hunk
    }

    #[must_use]
    pub fn get(self, patch: &Patch) -> &ContextLine {
        let block = &patch.files[self.file].hunks()[self.hunk].blocks[self.block];
        match block {
            Block::Context(lines) => &lines[self.line],
            Block::Changed(_) => unreachable!("ContextRef is only constructed for Context blocks"),
        }
    }

    #[must_use]
    pub fn syntax(self, patch: &Patch) -> &[TokenSpan] {
        let file = &patch.files[self.file];
        let block = &file.hunks()[self.hunk].blocks[self.block];
        match block {
            Block::Context(lines) => lines[self.line].syntax(file.language()),
            Block::Changed(_) => unreachable!("ContextRef is only constructed for Context blocks"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangedSide {
    Deleted,
    Added,
}

impl ChangedSide {
    const fn ref_name(self) -> &'static str {
        match self {
            ChangedSide::Deleted => "DeletedRef",
            ChangedSide::Added => "AddedRef",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChangedRef {
    file: usize,
    hunk: usize,
    block: usize,
    line: usize,
}

impl ChangedRef {
    const fn file(self) -> usize {
        self.file
    }

    const fn hunk(self) -> usize {
        self.hunk
    }

    fn block(self, patch: &Patch, side: ChangedSide) -> &ChangedBlock {
        match &patch.files[self.file].hunks()[self.hunk].blocks[self.block] {
            Block::Changed(changed) => changed,
            Block::Context(_) => {
                unreachable!("{} is only constructed for Changed blocks", side.ref_name())
            }
        }
    }

    fn get(self, patch: &Patch, side: ChangedSide) -> &ChangedLine {
        let changed = self.block(patch, side);
        match side {
            ChangedSide::Deleted => &changed.deleted()[self.line],
            ChangedSide::Added => &changed.added()[self.line],
        }
    }

    fn syntax(self, patch: &Patch, side: ChangedSide) -> &[TokenSpan] {
        let language = patch.files[self.file].language();
        self.get(patch, side).syntax(language)
    }

    fn emphasis(self, patch: &Patch, side: ChangedSide) -> &[ByteSpan] {
        let changed = self.block(patch, side);
        match side {
            ChangedSide::Deleted => changed.deleted_emphasis(self.line),
            ChangedSide::Added => changed.added_emphasis(self.line),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeletedRef(ChangedRef);

impl DeletedRef {
    #[must_use]
    pub const fn file(self) -> usize {
        self.0.file()
    }

    #[must_use]
    pub const fn hunk(self) -> usize {
        self.0.hunk()
    }

    #[must_use]
    pub fn get(self, patch: &Patch) -> &ChangedLine {
        self.0.get(patch, ChangedSide::Deleted)
    }

    #[must_use]
    pub fn syntax(self, patch: &Patch) -> &[TokenSpan] {
        self.0.syntax(patch, ChangedSide::Deleted)
    }

    #[must_use]
    pub fn emphasis(self, patch: &Patch) -> &[ByteSpan] {
        self.0.emphasis(patch, ChangedSide::Deleted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddedRef(ChangedRef);

impl AddedRef {
    #[must_use]
    pub const fn file(self) -> usize {
        self.0.file()
    }

    #[must_use]
    pub const fn hunk(self) -> usize {
        self.0.hunk()
    }

    #[must_use]
    pub fn get(self, patch: &Patch) -> &ChangedLine {
        self.0.get(patch, ChangedSide::Added)
    }

    #[must_use]
    pub fn syntax(self, patch: &Patch) -> &[TokenSpan] {
        self.0.syntax(patch, ChangedSide::Added)
    }

    #[must_use]
    pub fn emphasis(self, patch: &Patch) -> &[ByteSpan] {
        self.0.emphasis(patch, ChangedSide::Added)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeftRow {
    HunkHeader {
        file: usize,
        hunk: usize,
        text: String,
    },
    Context {
        line: u32,
        at: ContextRef,
    },
    Deleted {
        line: u32,
        at: DeletedRef,
    },
}

impl LeftRow {
    #[must_use]
    pub const fn file_index(&self) -> usize {
        match self {
            LeftRow::HunkHeader { file, .. } => *file,
            LeftRow::Context { at, .. } => at.file(),
            LeftRow::Deleted { at, .. } => at.file(),
        }
    }

    #[must_use]
    pub const fn hunk_index(&self) -> usize {
        match self {
            LeftRow::HunkHeader { hunk, .. } => *hunk,
            LeftRow::Context { at, .. } => at.hunk(),
            LeftRow::Deleted { at, .. } => at.hunk(),
        }
    }

    #[must_use]
    pub const fn line_number(&self) -> Option<u32> {
        match self {
            LeftRow::Context { line, .. } | LeftRow::Deleted { line, .. } => Some(*line),
            LeftRow::HunkHeader { .. } => None,
        }
    }

    #[must_use]
    pub fn text<'a>(&'a self, patch: &'a Patch) -> &'a str {
        match self {
            LeftRow::HunkHeader { text, .. } => text,
            LeftRow::Context { at, .. } => &at.get(patch).text,
            LeftRow::Deleted { at, .. } => &at.get(patch).text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RightRow {
    HunkHeader {
        file: usize,
        hunk: usize,
        text: String,
    },
    Context {
        line: u32,
        at: ContextRef,
    },
    Added {
        line: u32,
        at: AddedRef,
    },
}

impl RightRow {
    #[must_use]
    pub const fn file_index(&self) -> usize {
        match self {
            RightRow::HunkHeader { file, .. } => *file,
            RightRow::Context { at, .. } => at.file(),
            RightRow::Added { at, .. } => at.file(),
        }
    }

    #[must_use]
    pub const fn hunk_index(&self) -> usize {
        match self {
            RightRow::HunkHeader { hunk, .. } => *hunk,
            RightRow::Context { at, .. } => at.hunk(),
            RightRow::Added { at, .. } => at.hunk(),
        }
    }

    #[must_use]
    pub const fn line_number(&self) -> Option<u32> {
        match self {
            RightRow::Context { line, .. } | RightRow::Added { line, .. } => Some(*line),
            RightRow::HunkHeader { .. } => None,
        }
    }

    #[must_use]
    pub fn text<'a>(&'a self, patch: &'a Patch) -> &'a str {
        match self {
            RightRow::HunkHeader { text, .. } => text,
            RightRow::Context { at, .. } => &at.get(patch).text,
            RightRow::Added { at, .. } => &at.get(patch).text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitPair {
    LeftOnly(LeftRow),
    RightOnly(RightRow),
    Both { left: LeftRow, right: RightRow },
}

impl SplitPair {
    #[must_use]
    pub const fn left(&self) -> Option<&LeftRow> {
        match self {
            SplitPair::LeftOnly(left) | SplitPair::Both { left, .. } => Some(left),
            SplitPair::RightOnly(_) => None,
        }
    }

    #[must_use]
    pub const fn right(&self) -> Option<&RightRow> {
        match self {
            SplitPair::RightOnly(right) | SplitPair::Both { right, .. } => Some(right),
            SplitPair::LeftOnly(_) => None,
        }
    }

    #[must_use]
    pub const fn file_index(&self) -> usize {
        match self {
            SplitPair::LeftOnly(left) => left.file_index(),
            SplitPair::RightOnly(right) | SplitPair::Both { right, .. } => right.file_index(),
        }
    }

    #[must_use]
    pub const fn primary_line(&self) -> Option<u32> {
        match self {
            SplitPair::LeftOnly(left) => left.line_number(),
            SplitPair::RightOnly(right) => right.line_number(),
            SplitPair::Both { left, right } => match right.line_number() {
                Some(line) => Some(line),
                None => left.line_number(),
            },
        }
    }

    #[must_use]
    pub const fn has_line(&self, target: u32) -> bool {
        let on_right = match self.right() {
            Some(right) => matches!(right.line_number(), Some(n) if n == target),
            None => false,
        };
        let on_left = match self.left() {
            Some(left) => matches!(left.line_number(), Some(n) if n == target),
            None => false,
        };
        on_right || on_left
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitLine {
    FileHeader { file: usize },
    BinaryNotice { file: usize },
    Pair(SplitPair),
}

impl SplitLine {
    #[must_use]
    pub const fn file_index(&self) -> usize {
        match self {
            SplitLine::FileHeader { file } | SplitLine::BinaryNotice { file } => *file,
            SplitLine::Pair(pair) => pair.file_index(),
        }
    }

    #[must_use]
    pub const fn primary_line(&self) -> Option<u32> {
        match self {
            SplitLine::FileHeader { .. } | SplitLine::BinaryNotice { .. } => None,
            SplitLine::Pair(pair) => pair.primary_line(),
        }
    }

    #[must_use]
    pub const fn has_line(&self, target: u32) -> bool {
        match self {
            SplitLine::FileHeader { .. } | SplitLine::BinaryNotice { .. } => false,
            SplitLine::Pair(pair) => pair.has_line(target),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSpan {
    start: usize,
    count: NonZeroUsize,
}

impl RowSpan {
    #[must_use]
    pub const fn new(start: usize, count: NonZeroUsize) -> RowSpan {
        RowSpan { start, count }
    }

    #[must_use]
    pub fn from_range(start: usize, end: usize) -> Option<RowSpan> {
        let len = end.checked_sub(start)?;
        Some(RowSpan {
            start,
            count: NonZeroUsize::new(len)?,
        })
    }

    #[must_use]
    pub const fn start(self) -> usize {
        self.start
    }

    #[must_use]
    pub const fn end(self) -> usize {
        self.start + self.count.get()
    }

    #[must_use]
    pub const fn count(self) -> NonZeroUsize {
        self.count
    }

    #[must_use]
    pub const fn to_range(self) -> Range<usize> {
        self.start..self.end()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RibbonKind {
    Modified,
    Inserted,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RibbonShape {
    Modified { left: RowSpan, right: RowSpan },
    Inserted { left_seam: usize, right: RowSpan },
    Deleted { left: RowSpan, right_seam: usize },
}

impl RibbonShape {
    #[must_use]
    pub const fn kind(self) -> RibbonKind {
        match self {
            RibbonShape::Modified { .. } => RibbonKind::Modified,
            RibbonShape::Inserted { .. } => RibbonKind::Inserted,
            RibbonShape::Deleted { .. } => RibbonKind::Deleted,
        }
    }

    #[must_use]
    pub const fn spans(self) -> (Range<usize>, Range<usize>) {
        match self {
            RibbonShape::Modified { left, right } => (left.to_range(), right.to_range()),
            RibbonShape::Inserted { left_seam, right } => (left_seam..left_seam, right.to_range()),
            RibbonShape::Deleted { left, right_seam } => (left.to_range(), right_seam..right_seam),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ribbon {
    pub shape: RibbonShape,
    pub file: usize,
    pub hunk: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSpan {
    pub file: usize,
    pub start_row: usize,
    pub end_row: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkAnchor {
    pub file: usize,
    pub hunk: usize,
    pub row: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitLayout {
    pub rows: Vec<SplitLine>,
    pub ribbons: Vec<Ribbon>,
    pub files: Vec<FileSpan>,
    pub hunks: Vec<HunkAnchor>,
}

impl SplitLayout {
    #[must_use]
    pub fn build(patch: &Patch) -> SplitLayout {
        let mut rows = Vec::new();
        let mut ribbons = Vec::new();
        let mut files = Vec::new();
        let mut hunks = Vec::new();
        let mut pending_left: Vec<LeftRow> = Vec::new();
        let mut pending_right: Vec<RightRow> = Vec::new();

        for (file_index, file) in patch.files.iter().enumerate() {
            let start_row = rows.len();
            rows.push(SplitLine::FileHeader { file: file_index });
            match &file.body {
                FileBody::Binary => {
                    rows.push(SplitLine::BinaryNotice { file: file_index });
                }
                FileBody::Text(file_hunks) => {
                    for (hunk_index, hunk) in file_hunks.iter().enumerate() {
                        if pending_left.len().abs_diff(pending_right.len()) > DRIFT_ROWS_MAX {
                            flush_pair_rows(&mut rows, &mut pending_left, &mut pending_right);
                        }
                        let anchor = rows.len() + pending_left.len().min(pending_right.len());
                        hunks.push(HunkAnchor {
                            file: file_index,
                            hunk: hunk_index,
                            row: anchor,
                        });
                        let header = hunk.header_text();
                        pending_left.push(LeftRow::HunkHeader {
                            file: file_index,
                            hunk: hunk_index,
                            text: header.clone(),
                        });
                        pending_right.push(RightRow::HunkHeader {
                            file: file_index,
                            hunk: hunk_index,
                            text: header,
                        });
                        for (block_index, block) in hunk.blocks.iter().enumerate() {
                            match block {
                                Block::Context(lines) => {
                                    for (line_index, ctx) in lines.iter().enumerate() {
                                        let at = ContextRef {
                                            file: file_index,
                                            hunk: hunk_index,
                                            block: block_index,
                                            line: line_index,
                                        };
                                        pending_left.push(LeftRow::Context {
                                            line: ctx.old_line,
                                            at,
                                        });
                                        pending_right.push(RightRow::Context {
                                            line: ctx.new_line,
                                            at,
                                        });
                                    }
                                }
                                Block::Changed(changed) => {
                                    let left_start = rows.len() + pending_left.len();
                                    for (line_index, del) in changed.deleted().iter().enumerate() {
                                        let at = DeletedRef(ChangedRef {
                                            file: file_index,
                                            hunk: hunk_index,
                                            block: block_index,
                                            line: line_index,
                                        });
                                        pending_left.push(LeftRow::Deleted { line: del.line, at });
                                    }
                                    let right_start = rows.len() + pending_right.len();
                                    for (line_index, add) in changed.added().iter().enumerate() {
                                        let at = AddedRef(ChangedRef {
                                            file: file_index,
                                            hunk: hunk_index,
                                            block: block_index,
                                            line: line_index,
                                        });
                                        pending_right.push(RightRow::Added { line: add.line, at });
                                    }
                                    let shape = match changed {
                                        ChangedBlock::Modified { deleted, added, .. } => {
                                            RibbonShape::Modified {
                                                left: RowSpan::new(left_start, deleted.count()),
                                                right: RowSpan::new(right_start, added.count()),
                                            }
                                        }
                                        ChangedBlock::Added(added) => RibbonShape::Inserted {
                                            left_seam: left_start,
                                            right: RowSpan::new(right_start, added.count()),
                                        },
                                        ChangedBlock::Deleted(deleted) => RibbonShape::Deleted {
                                            left: RowSpan::new(left_start, deleted.count()),
                                            right_seam: right_start,
                                        },
                                    };
                                    ribbons.push(Ribbon {
                                        shape,
                                        file: file_index,
                                        hunk: hunk_index,
                                    });
                                }
                            }
                        }
                    }
                    flush_pair_rows(&mut rows, &mut pending_left, &mut pending_right);
                }
            }
            push_file_span(&mut files, file_index, start_row, rows.len());
        }
        assert_layout_invariants(patch, &files, &hunks, rows.len(), LayoutKind::Split);
        for ribbon in &ribbons {
            let (left, right) = ribbon.shape.spans();
            assert!(left.end <= rows.len(), "ribbon left end fits layout");
            assert!(right.end <= rows.len(), "ribbon right end fits layout");
        }
        SplitLayout {
            rows,
            ribbons,
            files,
            hunks,
        }
    }

    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutKind {
    Split,
    Unified,
}

impl LayoutKind {
    const fn label(self) -> &'static str {
        match self {
            LayoutKind::Split => "split",
            LayoutKind::Unified => "unified",
        }
    }
}

fn push_file_span(files: &mut Vec<FileSpan>, file: usize, start_row: usize, end_row: usize) {
    assert!(
        start_row < end_row,
        "every file emits at least its header row"
    );
    files.push(FileSpan {
        file,
        start_row,
        end_row,
    });
}

fn assert_layout_invariants(
    patch: &Patch,
    files: &[FileSpan],
    hunks: &[HunkAnchor],
    row_count: usize,
    layout: LayoutKind,
) {
    let label = layout.label();
    assert_eq!(
        files.len(),
        patch.files.len(),
        "every patch file has a {label} span"
    );
    for anchor in hunks {
        assert!(anchor.row < row_count, "{label} hunk anchor fits layout");
    }
}

fn flush_pair_rows(
    rows: &mut Vec<SplitLine>,
    pending_left: &mut Vec<LeftRow>,
    pending_right: &mut Vec<RightRow>,
) {
    let count = pending_left.len().max(pending_right.len());
    let mut left_iter = pending_left.drain(..);
    let mut right_iter = pending_right.drain(..);
    for _ in 0..count {
        let pair = match (left_iter.next(), right_iter.next()) {
            (Some(left), Some(right)) => {
                assert_eq!(
                    left.file_index(),
                    right.file_index(),
                    "paired split sides belong to the same file"
                );
                SplitPair::Both { left, right }
            }
            (Some(left), None) => SplitPair::LeftOnly(left),
            (None, Some(right)) => SplitPair::RightOnly(right),
            (None, None) => unreachable!("pair loop runs up to max pending length"),
        };
        rows.push(SplitLine::Pair(pair));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnifiedRow {
    FileHeader {
        file: usize,
    },
    BinaryNotice {
        file: usize,
    },
    HunkHeader {
        file: usize,
        hunk: usize,
        text: String,
    },
    Context {
        old_line: u32,
        new_line: u32,
        at: ContextRef,
    },
    Deleted {
        old_line: u32,
        at: DeletedRef,
    },
    Added {
        new_line: u32,
        at: AddedRef,
    },
}

impl UnifiedRow {
    #[must_use]
    pub const fn file_index(&self) -> usize {
        match self {
            UnifiedRow::FileHeader { file }
            | UnifiedRow::BinaryNotice { file }
            | UnifiedRow::HunkHeader { file, .. } => *file,
            UnifiedRow::Context { at, .. } => at.file(),
            UnifiedRow::Deleted { at, .. } => at.file(),
            UnifiedRow::Added { at, .. } => at.file(),
        }
    }

    #[must_use]
    pub const fn primary_line(&self) -> Option<u32> {
        match self {
            UnifiedRow::Context { new_line, .. } | UnifiedRow::Added { new_line, .. } => {
                Some(*new_line)
            }
            UnifiedRow::Deleted { old_line, .. } => Some(*old_line),
            UnifiedRow::FileHeader { .. }
            | UnifiedRow::BinaryNotice { .. }
            | UnifiedRow::HunkHeader { .. } => None,
        }
    }

    #[must_use]
    pub const fn hunk_index(&self) -> Option<usize> {
        match self {
            UnifiedRow::HunkHeader { hunk, .. } => Some(*hunk),
            UnifiedRow::Context { at, .. } => Some(at.hunk()),
            UnifiedRow::Deleted { at, .. } => Some(at.hunk()),
            UnifiedRow::Added { at, .. } => Some(at.hunk()),
            UnifiedRow::FileHeader { .. } | UnifiedRow::BinaryNotice { .. } => None,
        }
    }

    #[must_use]
    pub fn text<'a>(&'a self, patch: &'a Patch) -> &'a str {
        match self {
            UnifiedRow::FileHeader { file } => {
                assert!(*file < patch.files.len(), "file header index in bounds");
                patch.files[*file].path().as_str()
            }
            UnifiedRow::BinaryNotice { .. } => "Binary file changed",
            UnifiedRow::HunkHeader { text, .. } => text,
            UnifiedRow::Context { at, .. } => &at.get(patch).text,
            UnifiedRow::Deleted { at, .. } => &at.get(patch).text,
            UnifiedRow::Added { at, .. } => &at.get(patch).text,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnifiedLayout {
    pub rows: Vec<UnifiedRow>,
    pub files: Vec<FileSpan>,
    pub hunks: Vec<HunkAnchor>,
}

impl UnifiedLayout {
    #[must_use]
    pub fn build(patch: &Patch) -> UnifiedLayout {
        let mut rows = Vec::new();
        let mut files = Vec::new();
        let mut hunks = Vec::new();

        for (file_index, file) in patch.files.iter().enumerate() {
            let start_row = rows.len();
            rows.push(UnifiedRow::FileHeader { file: file_index });
            match &file.body {
                FileBody::Binary => {
                    rows.push(UnifiedRow::BinaryNotice { file: file_index });
                }
                FileBody::Text(file_hunks) => {
                    for (hunk_index, hunk) in file_hunks.iter().enumerate() {
                        hunks.push(HunkAnchor {
                            file: file_index,
                            hunk: hunk_index,
                            row: rows.len(),
                        });
                        rows.push(UnifiedRow::HunkHeader {
                            file: file_index,
                            hunk: hunk_index,
                            text: hunk.header_text(),
                        });
                        for (block_index, block) in hunk.blocks.iter().enumerate() {
                            match block {
                                Block::Context(lines) => {
                                    for (line_index, ctx) in lines.iter().enumerate() {
                                        let at = ContextRef {
                                            file: file_index,
                                            hunk: hunk_index,
                                            block: block_index,
                                            line: line_index,
                                        };
                                        rows.push(UnifiedRow::Context {
                                            old_line: ctx.old_line,
                                            new_line: ctx.new_line,
                                            at,
                                        });
                                    }
                                }
                                Block::Changed(changed) => {
                                    for (line_index, del) in changed.deleted().iter().enumerate() {
                                        let at = DeletedRef(ChangedRef {
                                            file: file_index,
                                            hunk: hunk_index,
                                            block: block_index,
                                            line: line_index,
                                        });
                                        rows.push(UnifiedRow::Deleted {
                                            old_line: del.line,
                                            at,
                                        });
                                    }
                                    for (line_index, add) in changed.added().iter().enumerate() {
                                        let at = AddedRef(ChangedRef {
                                            file: file_index,
                                            hunk: hunk_index,
                                            block: block_index,
                                            line: line_index,
                                        });
                                        rows.push(UnifiedRow::Added {
                                            new_line: add.line,
                                            at,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            push_file_span(&mut files, file_index, start_row, rows.len());
        }
        assert_layout_invariants(patch, &files, &hunks, rows.len(), LayoutKind::Unified);
        UnifiedLayout { rows, files, hunks }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTI_HUNK: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ a/src/lib.rs
@@ -1,6 +1,4 @@
 a
-b
-c
-d
+x
 e
@@ -10,3 +8,5 @@
 f
+g
+h
 i
";

    #[test]
    fn unpadded_split_flows_compactly_and_connects_spans_with_ribbons() {
        let patch = Patch::parse(MULTI_HUNK.as_bytes());
        let split = SplitLayout::build(&patch);
        assert_eq!(split.ribbons.len(), 2);

        let RibbonShape::Modified { left, right } = split.ribbons[0].shape else {
            panic!("expected modified ribbon");
        };
        assert_eq!(left.count().get(), 3);
        assert_eq!(right.count().get(), 1);
        assert_eq!(left.start(), right.start());

        let RibbonShape::Inserted { left_seam, right } = split.ribbons[1].shape else {
            panic!("expected inserted ribbon");
        };
        assert_eq!(right.count().get(), 2);
        assert!(left_seam > right.start());
    }

    #[test]
    fn unified_layout_preserves_every_line_and_hunk_anchor() {
        let patch = Patch::parse(MULTI_HUNK.as_bytes());
        let unified = UnifiedLayout::build(&patch);
        assert_eq!(unified.files.len(), 1);
        assert_eq!(unified.hunks.len(), 2);
        assert!(matches!(
            unified.rows[unified.hunks[0].row],
            UnifiedRow::HunkHeader { hunk: 0, .. }
        ));
        assert!(matches!(
            unified.rows[unified.hunks[1].row],
            UnifiedRow::HunkHeader { hunk: 1, .. }
        ));
    }

    const MULTI_FILE_WITH_BINARY: &str = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +1,3 @@
 fn compute() -> usize {
-    let count = old_value + 1;
+    let count = new_value + 1;
     count
@@ -10,2 +10,1 @@
 fn drop_me() {}
-let unused = 0;
diff --git a/assets/logo.png b/assets/logo.png
Binary files a/assets/logo.png and b/assets/logo.png differ
diff --git a/src/added.rs b/src/added.rs
--- /dev/null
+++ b/src/added.rs
@@ -0,0 +1,2 @@
+pub fn fresh() -> bool {
+    true
";

    #[test]
    fn deleted_and_added_refs_resolve_line_syntax_and_emphasis_in_both_layouts() {
        let patch = Patch::parse(MULTI_FILE_WITH_BINARY.as_bytes());
        let split = SplitLayout::build(&patch);
        let unified = UnifiedLayout::build(&patch);

        let split_deleted: Vec<DeletedRef> = split
            .rows
            .iter()
            .filter_map(|row| match row {
                SplitLine::Pair(pair) => match pair.left() {
                    Some(LeftRow::Deleted { at, .. }) => Some(*at),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        let split_added: Vec<AddedRef> = split
            .rows
            .iter()
            .filter_map(|row| match row {
                SplitLine::Pair(pair) => match pair.right() {
                    Some(RightRow::Added { at, .. }) => Some(*at),
                    _ => None,
                },
                _ => None,
            })
            .collect();

        let unified_deleted: Vec<DeletedRef> = unified
            .rows
            .iter()
            .filter_map(|row| match row {
                UnifiedRow::Deleted { at, .. } => Some(*at),
                _ => None,
            })
            .collect();
        let unified_added: Vec<AddedRef> = unified
            .rows
            .iter()
            .filter_map(|row| match row {
                UnifiedRow::Added { at, .. } => Some(*at),
                _ => None,
            })
            .collect();

        assert_eq!(split_deleted, unified_deleted);
        assert_eq!(split_added, unified_added);
        assert_eq!(split_deleted.len(), 2);
        assert_eq!(split_added.len(), 3);

        let modified_del = split_deleted[0];
        assert_eq!(modified_del.file(), 0);
        assert_eq!(modified_del.hunk(), 0);
        let del_line = modified_del.get(&patch);
        assert_eq!(del_line.text, "    let count = old_value + 1;");
        assert_ne!(modified_del.syntax(&patch), []);
        let del_emphasis = modified_del.emphasis(&patch);
        assert_ne!(del_emphasis, []);
        assert!(
            del_emphasis
                .iter()
                .any(|span| &del_line.text[span.start..span.end] == "old_value")
        );

        let modified_add = split_added[0];
        assert_eq!(modified_add.file(), 0);
        assert_eq!(modified_add.hunk(), 0);
        let add_line = modified_add.get(&patch);
        assert_eq!(add_line.text, "    let count = new_value + 1;");
        assert_ne!(modified_add.syntax(&patch), []);
        let add_emphasis = modified_add.emphasis(&patch);
        assert_ne!(add_emphasis, []);
        assert!(
            add_emphasis
                .iter()
                .any(|span| &add_line.text[span.start..span.end] == "new_value")
        );

        let delete_only = split_deleted[1];
        assert_eq!(delete_only.file(), 0);
        assert_eq!(delete_only.hunk(), 1);
        assert_eq!(delete_only.get(&patch).text, "let unused = 0;");
        assert_eq!(delete_only.emphasis(&patch), []);

        let add_only = split_added[1];
        assert_eq!(add_only.file(), 2);
        assert_eq!(add_only.hunk(), 0);
        assert_eq!(add_only.get(&patch).text, "pub fn fresh() -> bool {");
        assert_ne!(add_only.syntax(&patch), []);
        assert_eq!(add_only.emphasis(&patch), []);
    }

    #[test]
    fn multi_file_and_binary_file_spans_and_anchors_hold_in_both_layouts() {
        let patch = Patch::parse(MULTI_FILE_WITH_BINARY.as_bytes());
        let split = SplitLayout::build(&patch);
        let unified = UnifiedLayout::build(&patch);

        assert_eq!(split.files.len(), 3);
        assert_eq!(unified.files.len(), 3);
        assert_eq!(split.hunks.len(), 3);
        assert_eq!(unified.hunks.len(), 3);

        for (index, span) in split.files.iter().enumerate() {
            assert_eq!(span.file, index);
            assert!(span.start_row < span.end_row);
            assert!(matches!(
                split.rows[span.start_row],
                SplitLine::FileHeader { file } if file == index
            ));
        }
        assert_eq!(split.files[0].end_row, split.files[1].start_row);
        assert_eq!(split.files[1].end_row, split.files[2].start_row);
        assert_eq!(split.files[2].end_row, split.rows.len());
        assert_eq!(split.files[1].end_row - split.files[1].start_row, 2);
        assert!(matches!(
            split.rows[split.files[1].start_row + 1],
            SplitLine::BinaryNotice { file: 1 }
        ));

        for (index, span) in unified.files.iter().enumerate() {
            assert_eq!(span.file, index);
            assert!(span.start_row < span.end_row);
            assert!(matches!(
                unified.rows[span.start_row],
                UnifiedRow::FileHeader { file } if file == index
            ));
        }
        assert_eq!(unified.files[0].end_row, unified.files[1].start_row);
        assert_eq!(unified.files[1].end_row, unified.files[2].start_row);
        assert_eq!(unified.files[2].end_row, unified.rows.len());
        assert_eq!(unified.files[1].end_row - unified.files[1].start_row, 2);
        assert!(matches!(
            unified.rows[unified.files[1].start_row + 1],
            UnifiedRow::BinaryNotice { file: 1 }
        ));

        for anchor in &split.hunks {
            assert!(anchor.row < split.rows.len());
            let file_span = split.files[anchor.file];
            assert!(anchor.row >= file_span.start_row && anchor.row < file_span.end_row);
        }
        for anchor in &unified.hunks {
            assert!(anchor.row < unified.rows.len());
            let file_span = unified.files[anchor.file];
            assert!(anchor.row >= file_span.start_row && anchor.row < file_span.end_row);
            assert!(matches!(
                unified.rows[anchor.row],
                UnifiedRow::HunkHeader { file, hunk, .. }
                    if file == anchor.file && hunk == anchor.hunk
            ));
        }
    }

    #[test]
    fn empty_and_binary_only_patches_satisfy_layout_invariants() {
        let empty = Patch::parse(b"");
        let empty_split = SplitLayout::build(&empty);
        let empty_unified = UnifiedLayout::build(&empty);
        assert_eq!(empty_split, SplitLayout::default());
        assert_eq!(empty_unified, UnifiedLayout::default());

        let binary_only = Patch::parse(
            b"diff --git a/bin.dat b/bin.dat\nBinary files a/bin.dat and b/bin.dat differ\n",
        );
        let bin_split = SplitLayout::build(&binary_only);
        let bin_unified = UnifiedLayout::build(&binary_only);
        assert_eq!(bin_split.files.len(), 1);
        assert_eq!(bin_split.files[0].start_row, 0);
        assert_eq!(bin_split.files[0].end_row, 2);
        assert_eq!(bin_split.hunks.as_slice(), []);
        assert_eq!(bin_split.ribbons.as_slice(), []);
        assert_eq!(bin_unified.files.len(), 1);
        assert_eq!(bin_unified.files[0].start_row, 0);
        assert_eq!(bin_unified.files[0].end_row, 2);
        assert_eq!(bin_unified.hunks.as_slice(), []);
    }

    #[test]
    #[should_panic(expected = "DeletedRef is only constructed for Changed blocks")]
    fn deleted_ref_panics_when_indexing_context_block() {
        let patch = Patch::parse(MULTI_HUNK.as_bytes());
        let invalid = DeletedRef(ChangedRef {
            file: 0,
            hunk: 0,
            block: 0,
            line: 0,
        });
        let _ = invalid.get(&patch);
    }

    #[test]
    #[should_panic(expected = "AddedRef is only constructed for Changed blocks")]
    fn added_ref_panics_when_indexing_context_block() {
        let patch = Patch::parse(MULTI_HUNK.as_bytes());
        let invalid = AddedRef(ChangedRef {
            file: 0,
            hunk: 0,
            block: 0,
            line: 0,
        });
        let _ = invalid.get(&patch);
    }
}

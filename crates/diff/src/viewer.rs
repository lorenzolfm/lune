use std::collections::{BTreeSet, VecDeque};
use std::fmt::{self, Write as _};
use std::num::{NonZeroU8, NonZeroU64, NonZeroUsize};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use crate::layout::{
    ContextRef, LeftRow, RightRow, SplitLayout, SplitLine, UnifiedLayout, UnifiedRow,
};
use crate::patch::{Block, FileBody, FileChange, FilePatch, FilePath, Hunk, LINE_BYTES_MAX, Patch};
use crate::ribbon::GUTTER_COLS;
use crate::tree::{FileTree, TreeNode};

pub const LINE_NUMBER_COLS: u16 = 5;

pub const SPLIT_MIN_WIDTH: u16 = 88;

pub const SPLIT_HARD_MIN_WIDTH: u16 = LINE_NUMBER_COLS * 2 + GUTTER_COLS + 7;

pub const SEARCH_QUERY_BYTES_MAX: usize = 256;

const SEARCH_MATCHES_MAX: usize = 4096;

const SEARCH_HISTORY_MATCHES_MAX: usize = SEARCH_MATCHES_MAX * 4;

pub const EXCERPT_LINES_MAX: usize = 200;

pub const EXCERPT_BYTES_MAX: usize = 16 * 1024;

pub const LOCAL_COMMENTS_MAX: usize = 64;

pub const LOCAL_COMMENT_UNDO_MAX: usize = LOCAL_COMMENTS_MAX;

pub const LOCAL_COMMENT_BODY_BYTES_MAX: usize = 4 * 1024;

pub const COMMENT_BATCH_BYTES_MAX: usize = 64 * 1024;

const EXCERPT_TRUNCATED_MARKER: &str = "... [truncated]";

const EXCERPT_NEWLINE_BYTES: usize = 1;

const EXCERPT_CONTENT_BYTES_MAX: usize =
    EXCERPT_BYTES_MAX - EXCERPT_TRUNCATED_MARKER.len() - EXCERPT_NEWLINE_BYTES;

const _: () = assert!(SPLIT_HARD_MIN_WIDTH <= SPLIT_MIN_WIDTH);
const _: () = assert!(SEARCH_QUERY_BYTES_MAX > 0);
const _: () = assert!(SEARCH_MATCHES_MAX > 0);
const _: () = assert!(SEARCH_HISTORY_MATCHES_MAX >= SEARCH_MATCHES_MAX);
const _: () = assert!(EXCERPT_LINES_MAX > 0);
const _: () = assert!(EXCERPT_BYTES_MAX >= EXCERPT_TRUNCATED_MARKER.len() + 64);
const _: () = assert!(LOCAL_COMMENTS_MAX > 0);
const _: () = assert!(LOCAL_COMMENT_UNDO_MAX > 0);
const _: () = assert!(LOCAL_COMMENT_BODY_BYTES_MAX > 0);
const _: () = assert!(COMMENT_BATCH_BYTES_MAX >= LOCAL_COMMENT_BODY_BYTES_MAX);
const _: () = assert!(
    EXCERPT_CONTENT_BYTES_MAX + EXCERPT_NEWLINE_BYTES + EXCERPT_TRUNCATED_MARKER.len()
        == EXCERPT_BYTES_MAX
);
const _: () =
    assert!(LINE_BYTES_MAX + "Renamed from  with no content changes".len() <= EXCERPT_BYTES_MAX);
const _: () = assert!(LINE_BYTES_MAX + 64 <= EXCERPT_CONTENT_BYTES_MAX);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutMode {
    #[default]
    Auto,
    Split,
    Unified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveLayout {
    Split,
    Unified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery(String);

impl SearchQuery {
    #[must_use]
    pub fn new(raw: String) -> Option<SearchQuery> {
        (!raw.is_empty() && raw.len() <= SEARCH_QUERY_BYTES_MAX).then_some(SearchQuery(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedSearch {
    query: SearchQuery,
    found: Option<SearchMatches>,
}

impl CommittedSearch {
    #[must_use]
    pub fn query(&self) -> &str {
        self.query.as_str()
    }

    #[must_use]
    pub fn found(&self) -> Option<&SearchMatches> {
        self.found.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerFocus {
    Diff {
        selection_anchor: Option<usize>,
    },
    SearchEditing {
        query: String,
        found: Option<SearchMatches>,
    },
    Tree,
}

impl ViewerFocus {
    #[must_use]
    pub const fn is_tree(&self) -> bool {
        matches!(self, ViewerFocus::Tree)
    }

    #[must_use]
    pub const fn is_search_editing(&self) -> bool {
        matches!(self, ViewerFocus::SearchEditing { .. })
    }

    #[must_use]
    pub const fn selection_anchor(&self) -> Option<usize> {
        match self {
            ViewerFocus::Diff { selection_anchor } => *selection_anchor,
            ViewerFocus::SearchEditing { .. } | ViewerFocus::Tree => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatches {
    matches: Vec<SearchMatch>,
    current: usize,
}

impl SearchMatches {
    fn new(matches: Vec<SearchMatch>, cursor: usize) -> Option<SearchMatches> {
        if matches.is_empty() {
            return None;
        }
        let current = matches
            .iter()
            .position(|entry| entry.row >= cursor)
            .unwrap_or(0);
        Some(SearchMatches { matches, current })
    }

    #[must_use]
    pub fn matches(&self) -> &[SearchMatch] {
        &self.matches
    }

    #[must_use]
    pub fn count(&self) -> NonZeroUsize {
        NonZeroUsize::new(self.matches.len()).expect("SearchMatches is non-empty")
    }

    #[must_use]
    pub const fn current_index(&self) -> usize {
        self.current
    }

    #[must_use]
    pub fn current(&self) -> SearchMatch {
        self.matches[self.current]
    }

    fn step_next(&mut self) -> SearchMatch {
        self.current = (self.current + 1) % self.matches.len();
        self.matches[self.current]
    }

    fn step_prev(&mut self) -> SearchMatch {
        self.current = if self.current == 0 {
            self.matches.len() - 1
        } else {
            self.current - 1
        };
        self.matches[self.current]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRange {
    start: u32,
    end: u32,
}

impl LineRange {
    #[must_use]
    pub const fn single(line: u32) -> LineRange {
        LineRange {
            start: line,
            end: line,
        }
    }

    #[must_use]
    pub fn new(start: u32, end: u32) -> Option<LineRange> {
        (start <= end).then_some(LineRange { start, end })
    }

    pub fn extend(&mut self, line: u32) {
        self.start = self.start.min(line);
        self.end = self.end.max(line);
    }

    #[must_use]
    pub const fn start(self) -> u32 {
        self.start
    }

    #[must_use]
    pub const fn end(self) -> u32 {
        self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExcerptError {
    Empty,
    TooLarge { bytes: usize },
    ContainsNul,
}

impl fmt::Display for ExcerptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExcerptError::Empty => f.write_str("excerpt text is empty"),
            ExcerptError::TooLarge { bytes } => {
                write!(f, "excerpt text is {bytes} bytes, over {EXCERPT_BYTES_MAX}")
            }
            ExcerptError::ContainsNul => f.write_str("excerpt text contains a NUL byte"),
        }
    }
}

impl std::error::Error for ExcerptError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcerptText(String);

impl ExcerptText {
    pub fn new(text: String) -> Result<ExcerptText, ExcerptError> {
        if text.is_empty() {
            return Err(ExcerptError::Empty);
        }
        if text.len() > EXCERPT_BYTES_MAX {
            return Err(ExcerptError::TooLarge { bytes: text.len() });
        }
        if text.as_bytes().contains(&0) {
            return Err(ExcerptError::ContainsNul);
        }
        Ok(ExcerptText(text))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl AsRef<str> for ExcerptText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ExcerptText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for ExcerptText {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ExcerptText {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExcerptBody {
    Selected {
        lines: LineRange,
        snippet: ExcerptText,
        enclosing_hunks: Option<ExcerptText>,
    },
    Expanded(ExcerptText),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionExcerpt {
    path: FilePath,
    body: ExcerptBody,
}

impl SelectionExcerpt {
    #[must_use]
    pub fn selected(
        path: FilePath,
        lines: LineRange,
        snippet: ExcerptText,
        enclosing_hunks: Option<ExcerptText>,
    ) -> SelectionExcerpt {
        let enclosing_hunks = enclosing_hunks.filter(|enclosing| enclosing != &snippet);
        SelectionExcerpt {
            path,
            body: ExcerptBody::Selected {
                lines,
                snippet,
                enclosing_hunks,
            },
        }
    }

    #[must_use]
    pub fn expanded(path: FilePath, text: ExcerptText) -> SelectionExcerpt {
        SelectionExcerpt {
            path,
            body: ExcerptBody::Expanded(text),
        }
    }

    #[must_use]
    pub fn path(&self) -> &FilePath {
        &self.path
    }

    #[must_use]
    pub fn body(&self) -> &ExcerptBody {
        &self.body
    }

    #[must_use]
    pub const fn lines(&self) -> Option<LineRange> {
        match &self.body {
            ExcerptBody::Selected { lines, .. } => Some(*lines),
            ExcerptBody::Expanded(_) => None,
        }
    }

    #[must_use]
    pub fn snippet(&self) -> &str {
        match &self.body {
            ExcerptBody::Selected { snippet, .. } | ExcerptBody::Expanded(snippet) => {
                snippet.as_str()
            }
        }
    }

    #[must_use]
    pub fn enclosing_hunks(&self) -> Option<&str> {
        match &self.body {
            ExcerptBody::Selected {
                enclosing_hunks, ..
            } => enclosing_hunks.as_ref().map(ExcerptText::as_str),
            ExcerptBody::Expanded(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommentSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommentId(NonZeroU64);

impl CommentId {
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for CommentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "C{}", self.0.get())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentError {
    EmptyBody,
    BodyTooLarge { bytes: usize },
    BodyContainsNul,
    BufferFull,
    NotFound,
    EmptyBatch,
    BatchTooLarge { bytes: usize, max: usize },
}

impl fmt::Display for CommentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommentError::EmptyBody => f.write_str("comment text cannot be empty"),
            CommentError::BodyTooLarge { bytes } => write!(
                f,
                "comment text is {bytes} bytes, over {LOCAL_COMMENT_BODY_BYTES_MAX}"
            ),
            CommentError::BodyContainsNul => f.write_str("comment text must not contain NUL bytes"),
            CommentError::BufferFull => {
                write!(
                    f,
                    "comment buffer reached {LOCAL_COMMENTS_MAX} comment limit"
                )
            }
            CommentError::NotFound => f.write_str("comment not found"),
            CommentError::EmptyBatch => f.write_str("no pending comments to send"),
            CommentError::BatchTooLarge { bytes, max } => {
                write!(f, "comment batch is {bytes} bytes, over {max} byte limit")
            }
        }
    }
}

impl std::error::Error for CommentError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentAnchor {
    path: FilePath,
    lines: LineRange,
    side: CommentSide,
    snippet: ExcerptText,
}

impl CommentAnchor {
    #[must_use]
    pub fn new(
        path: FilePath,
        lines: LineRange,
        side: CommentSide,
        snippet: ExcerptText,
    ) -> CommentAnchor {
        CommentAnchor {
            path,
            lines,
            side,
            snippet,
        }
    }

    #[must_use]
    pub fn path(&self) -> &FilePath {
        &self.path
    }

    #[must_use]
    pub const fn lines(&self) -> LineRange {
        self.lines
    }

    #[must_use]
    pub const fn side(&self) -> CommentSide {
        self.side
    }

    #[must_use]
    pub fn snippet(&self) -> &ExcerptText {
        &self.snippet
    }

    #[must_use]
    pub fn location_label(&self) -> String {
        let base = if self.lines.start() == self.lines.end() {
            format!("{}:{}", self.path, self.lines.start())
        } else {
            format!("{}:{}-{}", self.path, self.lines.start(), self.lines.end())
        };
        match self.side {
            CommentSide::Right => base,
            CommentSide::Left => format!("{base} [old]"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineComment {
    id: CommentId,
    anchor: CommentAnchor,
    body: String,
}

impl InlineComment {
    #[must_use]
    pub const fn id(&self) -> CommentId {
        self.id
    }

    #[must_use]
    pub fn anchor(&self) -> &CommentAnchor {
        &self.anchor
    }

    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentBatch {
    snapshot: CommentBuffer,
    prompt: String,
}

impl CommentBatch {
    #[must_use]
    pub fn snapshot(&self) -> &CommentBuffer {
        &self.snapshot
    }

    #[must_use]
    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    #[must_use]
    pub fn into_prompt(self) -> String {
        self.prompt
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DeletedComment {
    index: usize,
    comment: InlineComment,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommentBuffer {
    next_id: u64,
    revision: u64,
    comments: Arc<Vec<InlineComment>>,
    undo: Arc<Vec<DeletedComment>>,
}

fn validate_comment_body(body: &str) -> Result<String, CommentError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(CommentError::EmptyBody);
    }
    if trimmed.len() > LOCAL_COMMENT_BODY_BYTES_MAX {
        return Err(CommentError::BodyTooLarge {
            bytes: trimmed.len(),
        });
    }
    if trimmed.as_bytes().contains(&0) {
        return Err(CommentError::BodyContainsNul);
    }
    Ok(trimmed.to_owned())
}

fn append_prompt_text(prompt: &mut String, text: &str) {
    for ch in text.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            prompt.extend(ch.escape_unicode());
        } else {
            prompt.push(ch);
        }
    }
}

impl CommentBuffer {
    #[must_use]
    pub fn new() -> CommentBuffer {
        CommentBuffer::default()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.comments.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.comments.len()
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn comments(&self) -> &[InlineComment] {
        &self.comments
    }

    #[must_use]
    pub fn get(&self, id: CommentId) -> Option<&InlineComment> {
        self.comments.iter().find(|comment| comment.id == id)
    }

    pub fn add(&mut self, anchor: CommentAnchor, body: &str) -> Result<CommentId, CommentError> {
        if self.comments.len() >= LOCAL_COMMENTS_MAX {
            return Err(CommentError::BufferFull);
        }
        let body = validate_comment_body(body)?;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("comment ids do not wrap");
        let id = CommentId(NonZeroU64::new(self.next_id).expect("incremented id is non-zero"));
        Arc::make_mut(&mut self.comments).push(InlineComment { id, anchor, body });
        self.revision = self.revision.wrapping_add(1);
        assert!(self.comments.len() <= LOCAL_COMMENTS_MAX);
        Ok(id)
    }

    pub fn edit(&mut self, id: CommentId, body: &str) -> Result<(), CommentError> {
        let body = validate_comment_body(body)?;
        let Some(entry) = Arc::make_mut(&mut self.comments)
            .iter_mut()
            .find(|comment| comment.id == id)
        else {
            return Err(CommentError::NotFound);
        };
        entry.body = body;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn delete(&mut self, id: CommentId) -> bool {
        let Some(index) = self.comments.iter().position(|comment| comment.id == id) else {
            return false;
        };
        let removed = Arc::make_mut(&mut self.comments).remove(index);
        let undo = Arc::make_mut(&mut self.undo);
        undo.push(DeletedComment {
            index,
            comment: removed,
        });
        if undo.len() > LOCAL_COMMENT_UNDO_MAX {
            undo.remove(0);
        }
        assert!(self.undo.len() <= LOCAL_COMMENT_UNDO_MAX);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn undo_delete(&mut self) -> Result<Option<CommentId>, CommentError> {
        if self.undo.is_empty() {
            return Ok(None);
        }
        if self.comments.len() >= LOCAL_COMMENTS_MAX {
            return Err(CommentError::BufferFull);
        }
        let restored = Arc::make_mut(&mut self.undo)
            .pop()
            .expect("non-empty undo stack has a top entry");
        let id = restored.comment.id;
        assert!(self.get(id).is_none());
        let comments = Arc::make_mut(&mut self.comments);
        let insert_at = restored.index.min(comments.len());
        comments.insert(insert_at, restored.comment);
        self.revision = self.revision.wrapping_add(1);
        assert!(id.get() <= self.next_id);
        assert!(self.comments.len() <= LOCAL_COMMENTS_MAX);
        Ok(Some(id))
    }

    #[must_use]
    pub fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.comments, &other.comments)
    }

    pub fn remove_sent(&mut self, sent: &Self) {
        if self.same_snapshot(sent) {
            self.clear();
            return;
        }
        let before = self.len();
        Arc::make_mut(&mut self.comments).retain(|comment| sent.get(comment.id) != Some(comment));
        Arc::make_mut(&mut self.undo)
            .retain(|deleted| sent.get(deleted.comment.id) != Some(&deleted.comment));
        if self.len() != before {
            self.revision = self.revision.wrapping_add(1);
        }
        assert!(self.len() <= before);
    }

    pub fn clear(&mut self) {
        if !self.comments.is_empty() || !self.undo.is_empty() {
            self.comments = Arc::default();
            self.undo = Arc::default();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn format_batch(&self, max_bytes: usize) -> Result<CommentBatch, CommentError> {
        let max_bytes = max_bytes.min(COMMENT_BATCH_BYTES_MAX);
        if self.comments.is_empty() {
            return Err(CommentError::EmptyBatch);
        }
        assert!(self.comments.len() <= LOCAL_COMMENTS_MAX);
        let mut prompt = String::new();
        let count = self.comments.len();
        let word = if count == 1 { "comment" } else { "comments" };
        writeln!(
            prompt,
            "Please address the following {count} review {word} on the current diff:"
        )
        .expect("writing to String is infallible");

        for (index, comment) in self.comments.iter().enumerate() {
            let location = comment.anchor.location_label();
            write!(prompt, "\n{}. `", index + 1).expect("writing to String is infallible");
            for ch in location.chars() {
                if ch.is_control() || ch == '`' {
                    prompt.extend(ch.escape_unicode());
                } else {
                    prompt.push(ch);
                }
            }
            prompt.push_str("`\n\n");
            for line in comment.anchor.snippet().as_str().split('\n') {
                prompt.push_str("    ");
                append_prompt_text(&mut prompt, line);
                prompt.push('\n');
            }
            prompt.push('\n');
            append_prompt_text(&mut prompt, &comment.body);
            prompt.push('\n');
            if prompt.len() > max_bytes {
                return Err(CommentError::BatchTooLarge {
                    bytes: prompt.len(),
                    max: max_bytes,
                });
            }
        }
        assert!(prompt.len() <= max_bytes);
        Ok(CommentBatch {
            snapshot: self.clone(),
            prompt,
        })
    }
}

#[derive(Clone, Debug, Default)]
struct SearchHistory {
    prefixes: VecDeque<Vec<SearchMatch>>,
    match_count: usize,
}

impl SearchHistory {
    fn push(&mut self, matches: Vec<SearchMatch>) {
        assert!(matches.len() <= SEARCH_MATCHES_MAX);
        assert!(self.prefixes.len() < SEARCH_QUERY_BYTES_MAX - 1);
        while self.match_count + matches.len() > SEARCH_HISTORY_MATCHES_MAX {
            let oldest = self.prefixes.pop_front().expect("history exceeds capacity");
            self.match_count -= oldest.len();
        }
        self.match_count += matches.len();
        self.prefixes.push_back(matches);
        assert!(self.match_count <= SEARCH_HISTORY_MATCHES_MAX);
    }

    fn pop(&mut self) -> Option<Vec<SearchMatch>> {
        let matches = self.prefixes.pop_back()?;
        assert!(matches.len() <= self.match_count);
        self.match_count -= matches.len();
        assert!(!self.prefixes.is_empty() || self.match_count == 0);
        Some(matches)
    }
}

#[derive(Clone, Debug)]
pub struct Viewer {
    patch: Arc<Patch>,
    split: SplitLayout,
    unified: UnifiedLayout,
    tree: FileTree,
    base: String,
    head: String,
    mode: LayoutMode,
    active_layout: ActiveLayout,
    sidebar_open: bool,
    focus: ViewerFocus,
    scroll: usize,
    cursor: usize,
    tree_cursor: usize,
    committed_search: Option<CommittedSearch>,
    search_history: SearchHistory,
    viewed: BTreeSet<String>,
    folded: BTreeSet<String>,
}

fn effective_layout(mode: LayoutMode, diff_width: u16) -> ActiveLayout {
    if diff_width < SPLIT_HARD_MIN_WIDTH {
        return ActiveLayout::Unified;
    }
    match mode {
        LayoutMode::Auto => {
            if diff_width >= SPLIT_MIN_WIDTH {
                ActiveLayout::Split
            } else {
                ActiveLayout::Unified
            }
        }
        LayoutMode::Split => ActiveLayout::Split,
        LayoutMode::Unified => ActiveLayout::Unified,
    }
}

impl Viewer {
    #[must_use]
    pub fn new(patch: impl Into<Arc<Patch>>, base: String, head: String) -> Viewer {
        let patch = patch.into();
        let split = SplitLayout::build(&patch);
        let unified = UnifiedLayout::build(&patch);
        assert_eq!(
            split.files.len(),
            patch.files.len(),
            "split layout covers all files"
        );
        assert_eq!(
            unified.files.len(),
            patch.files.len(),
            "unified layout covers all files"
        );
        let folded = BTreeSet::new();
        let tree = FileTree::build(&patch, &folded);
        let sidebar_open = patch.files.len() > 1;
        Viewer {
            patch,
            split,
            unified,
            tree,
            base,
            head,
            mode: LayoutMode::Auto,
            active_layout: ActiveLayout::Split,
            sidebar_open,
            focus: ViewerFocus::Diff {
                selection_anchor: None,
            },
            scroll: 0,
            cursor: 0,
            tree_cursor: 0,
            committed_search: None,
            search_history: SearchHistory::default(),
            viewed: BTreeSet::new(),
            folded,
        }
    }

    #[must_use]
    pub fn patch(&self) -> &Patch {
        &self.patch
    }

    #[must_use]
    pub fn split(&self) -> &SplitLayout {
        &self.split
    }

    #[must_use]
    pub fn unified(&self) -> &UnifiedLayout {
        &self.unified
    }

    #[must_use]
    pub fn tree(&self) -> &FileTree {
        &self.tree
    }

    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    #[must_use]
    pub fn head(&self) -> &str {
        &self.head
    }

    #[must_use]
    pub const fn mode(&self) -> LayoutMode {
        self.mode
    }

    #[must_use]
    pub const fn active_layout(&self) -> ActiveLayout {
        self.active_layout
    }

    #[cfg(test)]
    #[must_use]
    const fn is_split(&self) -> bool {
        matches!(self.active_layout, ActiveLayout::Split)
    }

    #[must_use]
    pub const fn is_sidebar_open(&self) -> bool {
        self.sidebar_open
    }

    #[must_use]
    pub const fn is_tree_focused(&self) -> bool {
        self.focus.is_tree()
    }

    #[must_use]
    pub const fn focus(&self) -> &ViewerFocus {
        &self.focus
    }

    #[must_use]
    pub const fn scroll(&self) -> usize {
        self.scroll
    }

    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    #[must_use]
    pub const fn tree_cursor(&self) -> usize {
        self.tree_cursor
    }

    #[must_use]
    pub const fn is_selecting(&self) -> bool {
        self.focus.selection_anchor().is_some()
    }

    #[must_use]
    pub fn committed_search(&self) -> Option<&CommittedSearch> {
        self.committed_search.as_ref()
    }

    #[must_use]
    pub fn active_search_query(&self) -> Option<&str> {
        match &self.focus {
            ViewerFocus::SearchEditing { query, .. } => {
                (!query.is_empty()).then_some(query.as_str())
            }
            ViewerFocus::Diff { .. } | ViewerFocus::Tree => {
                self.committed_search.as_ref().map(CommittedSearch::query)
            }
        }
    }

    #[must_use]
    pub fn active_search_matcher(&self) -> Option<SearchMatcher> {
        PreparedNeedle::new(self.active_search_query()?).map(SearchMatcher)
    }

    #[cfg(test)]
    #[must_use]
    fn active_search_matches(&self) -> Option<&SearchMatches> {
        match &self.focus {
            ViewerFocus::SearchEditing { found, .. } => found.as_ref(),
            ViewerFocus::Diff { .. } | ViewerFocus::Tree => self
                .committed_search
                .as_ref()
                .and_then(CommittedSearch::found),
        }
    }

    #[must_use]
    pub fn viewed_count(&self) -> usize {
        self.viewed.len()
    }

    pub fn reload(&mut self, patch: impl Into<Arc<Patch>>, base: String, head: String) {
        let anchor = self.cursor_location();
        self.patch = patch.into();
        self.base = base;
        self.head = head;
        self.split = SplitLayout::build(&self.patch);
        self.unified = UnifiedLayout::build(&self.patch);
        assert_eq!(
            self.split.files.len(),
            self.patch.files.len(),
            "reloaded split covers files"
        );
        assert_eq!(
            self.unified.files.len(),
            self.patch.files.len(),
            "reloaded unified covers files"
        );
        self.tree = FileTree::build(&self.patch, &self.folded);
        if self.tree.entries.is_empty() {
            self.unfocus_sidebar();
        }
        let present: BTreeSet<&str> = self
            .patch
            .files
            .iter()
            .map(|file| file.path().as_str())
            .collect();
        self.viewed.retain(|path| present.contains(path.as_str()));
        self.clear_select();
        if let Some((path, line)) = anchor {
            self.restore_cursor(&path, line);
        } else {
            self.clamp_cursor();
        }
        self.recompute_search();
        if self.tree_cursor >= self.tree.entries.len() {
            self.tree_cursor = self.tree.entries.len().saturating_sub(1);
        }
    }

    pub fn sync_tree_availability(&mut self, can_show_tree: bool) {
        if !can_show_tree || self.tree.entries.is_empty() {
            self.unfocus_sidebar();
        }
    }

    pub fn sync_layout(&mut self, diff_width: u16) {
        let next = effective_layout(self.mode, diff_width);
        if next != self.active_layout {
            self.switch_layout(next);
        }
    }

    fn switch_layout(&mut self, next: ActiveLayout) {
        let anchor = self.cursor_location();
        self.active_layout = next;
        self.clear_select();
        if let Some((path, line)) = anchor {
            self.restore_cursor(&path, line);
        } else {
            self.clamp_cursor();
        }
        self.recompute_search();
    }

    #[must_use]
    pub fn row_count(&self) -> usize {
        match self.active_layout {
            ActiveLayout::Split => self.split.row_count(),
            ActiveLayout::Unified => self.unified.rows.len(),
        }
    }

    pub fn toggle_layout(&mut self, diff_width: u16) {
        self.sync_layout(diff_width);
        if diff_width < SPLIT_HARD_MIN_WIDTH {
            return;
        }
        self.mode = match self.active_layout {
            ActiveLayout::Split => LayoutMode::Unified,
            ActiveLayout::Unified => LayoutMode::Split,
        };
        self.sync_layout(diff_width);
    }

    pub fn toggle_sidebar(&mut self) {
        if self.sidebar_open {
            self.sidebar_open = false;
            self.unfocus_sidebar();
        } else {
            self.sidebar_open = true;
        }
    }

    pub fn toggle_focus(&mut self, can_show_tree: bool) {
        if !can_show_tree || self.tree.entries.is_empty() {
            self.unfocus_sidebar();
            return;
        }
        if self.focus.is_tree() {
            self.focus = ViewerFocus::Diff {
                selection_anchor: None,
            };
        } else {
            self.search_history = SearchHistory::default();
            self.sidebar_open = true;
            self.focus = ViewerFocus::Tree;
        }
    }

    pub fn unfocus_sidebar(&mut self) {
        if self.focus.is_tree() {
            self.focus = ViewerFocus::Diff {
                selection_anchor: None,
            };
        }
    }

    pub fn toggle_viewed(&mut self) {
        let Some(file_index) = self.current_file() else {
            return;
        };
        assert!(
            file_index < self.patch.files.len(),
            "current file index in bounds"
        );
        let path = self.patch.files[file_index].path().as_str().to_owned();
        if !self.viewed.remove(&path) {
            self.viewed.insert(path);
        }
    }

    #[must_use]
    pub fn is_viewed(&self, file_index: usize) -> bool {
        self.patch
            .files
            .get(file_index)
            .is_some_and(|file| self.viewed.contains(file.path().as_str()))
    }

    #[must_use]
    pub fn is_folded(&self, path: &str) -> bool {
        self.folded.contains(path)
    }

    #[must_use]
    fn diff_file_at(&self, row: usize) -> Option<usize> {
        match self.active_layout {
            ActiveLayout::Split => self.split.rows.get(row).map(SplitLine::file_index),
            ActiveLayout::Unified => self.unified.rows.get(row).map(UnifiedRow::file_index),
        }
    }

    #[must_use]
    pub fn current_file(&self) -> Option<usize> {
        if self.focus.is_tree() {
            return self
                .tree
                .entries
                .get(self.tree_cursor)
                .and_then(|entry| match entry.node {
                    TreeNode::File { file, .. } => Some(file),
                    TreeNode::Dir { .. } => None,
                });
        }
        self.diff_file_at(self.cursor)
    }

    pub fn move_down(&mut self, step: usize, viewport: usize) {
        if self.focus.is_tree() {
            let max = self.tree.entries.len().saturating_sub(1);
            self.tree_cursor = self.tree_cursor.saturating_add(step).min(max);
            return;
        }
        let max = self.row_count().saturating_sub(1);
        self.cursor = self.cursor.saturating_add(step).min(max);
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn move_up(&mut self, step: usize, viewport: usize) {
        if self.focus.is_tree() {
            self.tree_cursor = self.tree_cursor.saturating_sub(step);
            return;
        }
        self.cursor = self.cursor.saturating_sub(step);
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn scroll_tree_by(&mut self, delta: isize) {
        let max = self.tree.entries.len().saturating_sub(1);
        self.tree_cursor = if delta >= 0 {
            self.tree_cursor
                .saturating_add(delta.unsigned_abs())
                .min(max)
        } else {
            self.tree_cursor.saturating_sub(delta.unsigned_abs())
        };
    }

    pub fn scroll_by(&mut self, delta: isize, viewport: usize) {
        let count = self.row_count();
        let max_scroll = count.saturating_sub(viewport.max(1));
        self.scroll = if delta >= 0 {
            self.scroll
                .saturating_add(delta.unsigned_abs())
                .min(max_scroll)
        } else {
            self.scroll.saturating_sub(delta.unsigned_abs())
        };
        if count > 0 {
            let end = self
                .scroll
                .saturating_add(viewport.saturating_sub(1))
                .min(count - 1);
            self.cursor = self.cursor.clamp(self.scroll, end);
            assert!(
                self.cursor < count,
                "cursor remains within rows after scroll"
            );
            self.sync_tree_cursor();
        }
    }

    pub fn top(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            self.tree_cursor = 0;
            return;
        }
        self.cursor = 0;
        self.scroll = 0;
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn bottom(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            self.tree_cursor = self.tree.entries.len().saturating_sub(1);
            return;
        }
        self.cursor = self.row_count().saturating_sub(1);
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn next_hunk(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            return;
        }
        let hunks = match self.active_layout {
            ActiveLayout::Split => &self.split.hunks,
            ActiveLayout::Unified => &self.unified.hunks,
        };
        if let Some(target) = hunks.iter().find(|hunk| hunk.row > self.cursor) {
            self.cursor = target.row;
            self.scroll = target.row.saturating_sub(2);
            self.keep_visible(viewport);
            self.sync_tree_cursor();
        }
    }

    pub fn prev_hunk(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            return;
        }
        let hunks = match self.active_layout {
            ActiveLayout::Split => &self.split.hunks,
            ActiveLayout::Unified => &self.unified.hunks,
        };
        if let Some(target) = hunks.iter().rev().find(|hunk| hunk.row < self.cursor) {
            self.cursor = target.row;
            self.scroll = target.row.saturating_sub(2);
            self.keep_visible(viewport);
            self.sync_tree_cursor();
        }
    }

    pub fn next_file(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            return;
        }
        let files = match self.active_layout {
            ActiveLayout::Split => &self.split.files,
            ActiveLayout::Unified => &self.unified.files,
        };
        if let Some(target) = files.iter().find(|file| file.start_row > self.cursor) {
            self.jump_row(target.start_row, viewport);
        }
    }

    pub fn prev_file(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            return;
        }
        let files = match self.active_layout {
            ActiveLayout::Split => &self.split.files,
            ActiveLayout::Unified => &self.unified.files,
        };
        if let Some(target) = files.iter().rev().find(|file| file.start_row < self.cursor) {
            self.jump_row(target.start_row, viewport);
        }
    }

    pub fn activate_tree_index(&mut self, index: usize, viewport: usize) {
        assert!(viewport > 0, "review viewport has at least one row");
        if index < self.tree.entries.len() {
            self.tree_cursor = index;
            self.activate_tree_entry(viewport);
            if !self.tree.entries.is_empty() {
                assert!(
                    self.tree_cursor < self.tree.entries.len(),
                    "tree cursor stays within tree entries"
                );
            }
        }
    }

    pub fn activate_tree_entry(&mut self, viewport: usize) {
        let Some(entry) = self.tree.entries.get(self.tree_cursor).cloned() else {
            return;
        };
        match entry.node {
            TreeNode::Dir { path, .. } => {
                if !self.folded.remove(&path) {
                    self.folded.insert(path);
                }
                self.tree = FileTree::build(&self.patch, &self.folded);
                if self.tree_cursor >= self.tree.entries.len() {
                    self.tree_cursor = self.tree.entries.len().saturating_sub(1);
                }
            }
            TreeNode::File { file, .. } => {
                self.jump_to_file(file, viewport);
                self.unfocus_sidebar();
            }
        }
    }

    pub fn click_diff_row(&mut self, row: usize, viewport: usize) {
        if row >= self.row_count() {
            return;
        }
        self.unfocus_sidebar();
        self.cursor = row;
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn jump_to_file(&mut self, file: usize, viewport: usize) {
        let files = match self.active_layout {
            ActiveLayout::Split => &self.split.files,
            ActiveLayout::Unified => &self.unified.files,
        };
        if let Some(span) = files.iter().find(|span| span.file == file) {
            self.jump_row(span.start_row, viewport);
        }
    }

    pub fn jump_to_row(&mut self, row: usize, viewport: usize) {
        if row < self.row_count() {
            self.jump_row(row, viewport);
            assert_eq!(self.cursor, row);
            assert!(self.cursor < self.row_count());
        }
    }

    fn jump_row(&mut self, row: usize, viewport: usize) {
        self.cursor = row;
        self.scroll = row;
        self.clear_select();
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn toggle_select(&mut self) {
        if let ViewerFocus::Diff { selection_anchor } = &mut self.focus {
            *selection_anchor = match *selection_anchor {
                Some(_) => None,
                None => Some(self.cursor),
            };
        }
    }

    pub fn clear_select(&mut self) {
        if let ViewerFocus::Diff { selection_anchor } = &mut self.focus {
            *selection_anchor = None;
        }
    }

    #[must_use]
    pub fn selection_range(&self) -> Option<RangeInclusive<usize>> {
        let anchor = self.focus.selection_anchor()?;
        let range = if anchor <= self.cursor {
            anchor..=self.cursor
        } else {
            self.cursor..=anchor
        };
        assert!(range.start() <= range.end(), "selection range is ordered");
        Some(range)
    }

    #[must_use]
    pub fn selected_comment_anchor(&self) -> Option<CommentAnchor> {
        let extracted = self.extract_selection()?;
        let (lines, side) = match (extracted.new_lines, extracted.old_lines) {
            (Some(lines), _) => (lines, CommentSide::Right),
            (None, Some(lines)) => (lines, CommentSide::Left),
            (None, None) => return None,
        };
        let snippet = extracted.selected.finish()?;
        Some(CommentAnchor::new(extracted.path, lines, side, snippet))
    }

    #[must_use]
    pub fn selected_excerpt(&self) -> Option<SelectionExcerpt> {
        let extracted = self.extract_selection()?;
        let file = &self.patch.files[extracted.file_index];
        if let Some(lines) = extracted.new_lines.or(extracted.old_lines) {
            assert!(
                !extracted.touched_hunks.is_empty(),
                "code line selection touches at least one hunk"
            );
            let selected_snippet = extracted.selected.finish()?;
            let enclosing =
                format_hunks_excerpt(file.hunks(), extracted.touched_hunks.iter().copied())?;
            Some(SelectionExcerpt::selected(
                extracted.path,
                lines,
                selected_snippet,
                Some(enclosing),
            ))
        } else if !extracted.touched_hunks.is_empty() {
            let expanded =
                format_hunks_excerpt(file.hunks(), extracted.touched_hunks.iter().copied())?;
            Some(SelectionExcerpt::expanded(extracted.path, expanded))
        } else {
            let expanded = format_file_excerpt(file)?;
            Some(SelectionExcerpt::expanded(extracted.path, expanded))
        }
    }

    fn extract_selection(&self) -> Option<ExtractedSelection> {
        enum CodeLine {
            Old(u32),
            New(u32),
        }
        let count = self.row_count();
        if count == 0 {
            return None;
        }
        let range = self.selection_range().unwrap_or(self.cursor..=self.cursor);
        let start_row = (*range.start()).min(count - 1);
        let end_row = (*range.end()).min(count - 1);
        assert!(start_row <= end_row, "excerpt row range is ordered");
        let file_index = self.diff_file_at(start_row)?;
        assert!(
            file_index < self.patch.files.len(),
            "excerpt file index in bounds"
        );
        let file = &self.patch.files[file_index];
        let path = file.path().clone();
        let mut new_lines: Option<LineRange> = None;
        let mut old_lines: Option<LineRange> = None;
        let mut selected = ExcerptBuffer::default();
        let mut touched_hunks = BTreeSet::new();
        let mut seen_context: BTreeSet<ContextRef> = BTreeSet::new();
        let mut seen_hunk_headers: BTreeSet<usize> = BTreeSet::new();
        let extend_lines = |lines: &mut Option<LineRange>, line: u32| match lines {
            Some(span) => span.extend(line),
            None => *lines = Some(LineRange::single(line)),
        };

        for row_index in start_row..=end_row {
            if self.diff_file_at(row_index) != Some(file_index) {
                break;
            }
            if selected.at_line_limit() {
                selected.mark_truncated();
                break;
            }
            match self.active_layout {
                ActiveLayout::Split => {
                    let row = &self.split.rows[row_index];
                    let SplitLine::Pair(pair) = row else {
                        continue;
                    };
                    if let Some(left) = pair.left() {
                        assert_eq!(
                            left.file_index(),
                            file_index,
                            "split pair left side belongs to selected file"
                        );
                        let hunk_index = left.hunk_index();
                        assert!(
                            hunk_index < file.hunks().len(),
                            "split left hunk index in bounds"
                        );
                        touched_hunks.insert(hunk_index);
                    }
                    if let Some(right) = pair.right() {
                        assert_eq!(
                            right.file_index(),
                            file_index,
                            "split pair right side belongs to selected file"
                        );
                        let hunk_index = right.hunk_index();
                        assert!(
                            hunk_index < file.hunks().len(),
                            "split right hunk index in bounds"
                        );
                        touched_hunks.insert(hunk_index);
                    }
                    let same_context = matches!(
                        (pair.left(), pair.right()),
                        (
                            Some(LeftRow::Context { at: left_at, .. }),
                            Some(RightRow::Context { at: right_at, .. })
                        ) if left_at == right_at
                    );
                    let same_hunk_header = matches!(
                        (pair.left(), pair.right()),
                        (
                            Some(LeftRow::HunkHeader { hunk: left_hunk, .. }),
                            Some(RightRow::HunkHeader { hunk: right_hunk, .. })
                        ) if left_hunk == right_hunk
                    );
                    if let Some(left) = pair.left() {
                        let left_entry = match left {
                            LeftRow::Deleted { line, .. } => Some((
                                Some('-'),
                                left.text(&self.patch),
                                Some(CodeLine::Old(*line)),
                            )),
                            LeftRow::Context { at, .. }
                                if !same_context && seen_context.insert(*at) =>
                            {
                                let context = at.get(&self.patch);
                                Some((
                                    Some(' '),
                                    context.text.as_str(),
                                    Some(CodeLine::New(context.new_line)),
                                ))
                            }
                            LeftRow::HunkHeader { hunk, text, .. }
                                if !same_hunk_header && seen_hunk_headers.insert(*hunk) =>
                            {
                                Some((None, text.as_str(), None))
                            }
                            LeftRow::Context { .. } | LeftRow::HunkHeader { .. } => None,
                        };
                        if let Some((prefix, text, code_line)) = left_entry {
                            if !selected.try_push_line(prefix, text) {
                                break;
                            }
                            match code_line {
                                Some(CodeLine::New(line)) => extend_lines(&mut new_lines, line),
                                Some(CodeLine::Old(line)) => extend_lines(&mut old_lines, line),
                                None => {}
                            }
                        }
                    }
                    if let Some(right) = pair.right() {
                        let right_entry = match right {
                            RightRow::Added { line, .. } => Some((
                                Some('+'),
                                right.text(&self.patch),
                                Some(CodeLine::New(*line)),
                            )),
                            RightRow::Context { at, line } if seen_context.insert(*at) => Some((
                                Some(' '),
                                right.text(&self.patch),
                                Some(CodeLine::New(*line)),
                            )),
                            RightRow::HunkHeader { hunk, text, .. }
                                if seen_hunk_headers.insert(*hunk) =>
                            {
                                Some((None, text.as_str(), None))
                            }
                            RightRow::Context { .. } | RightRow::HunkHeader { .. } => None,
                        };
                        if let Some((prefix, text, code_line)) = right_entry {
                            if !selected.try_push_line(prefix, text) {
                                break;
                            }
                            match code_line {
                                Some(CodeLine::New(line)) => extend_lines(&mut new_lines, line),
                                Some(CodeLine::Old(line)) => extend_lines(&mut old_lines, line),
                                None => {}
                            }
                        }
                    }
                }
                ActiveLayout::Unified => {
                    let row = &self.unified.rows[row_index];
                    if let Some(hunk_index) = row.hunk_index() {
                        assert!(
                            hunk_index < file.hunks().len(),
                            "unified hunk index in bounds"
                        );
                        touched_hunks.insert(hunk_index);
                    }
                    let entry = match row {
                        UnifiedRow::Added { new_line, .. } => Some((
                            Some('+'),
                            row.text(&self.patch),
                            Some(CodeLine::New(*new_line)),
                        )),
                        UnifiedRow::Deleted { old_line, .. } => Some((
                            Some('-'),
                            row.text(&self.patch),
                            Some(CodeLine::Old(*old_line)),
                        )),
                        UnifiedRow::Context { new_line, .. } => Some((
                            Some(' '),
                            row.text(&self.patch),
                            Some(CodeLine::New(*new_line)),
                        )),
                        UnifiedRow::HunkHeader { text, .. } => Some((None, text.as_str(), None)),
                        UnifiedRow::FileHeader { .. } | UnifiedRow::BinaryNotice { .. } => None,
                    };
                    if let Some((prefix, text, code_line)) = entry {
                        if !selected.try_push_line(prefix, text) {
                            break;
                        }
                        match code_line {
                            Some(CodeLine::New(line)) => extend_lines(&mut new_lines, line),
                            Some(CodeLine::Old(line)) => extend_lines(&mut old_lines, line),
                            None => {}
                        }
                    }
                }
            }
        }

        Some(ExtractedSelection {
            file_index,
            path,
            new_lines,
            old_lines,
            selected,
            touched_hunks,
        })
    }

    pub fn start_search(&mut self) {
        self.committed_search = None;
        self.search_history = SearchHistory::default();
        self.focus = ViewerFocus::SearchEditing {
            query: String::new(),
            found: None,
        };
    }

    pub fn search_push(&mut self, ch: char, viewport: usize) {
        let ViewerFocus::SearchEditing { query, found } = &mut self.focus else {
            return;
        };
        if query.len() + ch.len_utf8() > SEARCH_QUERY_BYTES_MAX {
            return;
        }
        let has_prefix = !query.is_empty();
        let can_narrow = ch.is_ascii() || (!query.is_ascii() && ch != '\u{0307}');
        let previous = found
            .take()
            .map_or_else(Vec::new, |matches| matches.matches);
        query.push(ch);
        assert!(query.len() <= SEARCH_QUERY_BYTES_MAX);
        let needle = self
            .active_search_query()
            .expect("push makes query non-empty");
        let matches = if has_prefix && can_narrow {
            self.narrow_matches(needle, &previous)
        } else {
            self.compute_matches(needle)
        };
        if has_prefix {
            self.search_history.push(previous);
        }
        self.set_edit_matches(matches, viewport);
    }

    pub fn search_pop(&mut self, viewport: usize) {
        let ViewerFocus::SearchEditing { query, found } = &mut self.focus else {
            return;
        };
        if query.pop().is_none() {
            return;
        }
        if query.is_empty() {
            *found = None;
            assert!(self.search_history.prefixes.is_empty());
            return;
        }
        let matches = match self.search_history.pop() {
            Some(previous) => SearchMatches::new(previous, self.cursor),
            None => self.compute_matches(self.active_search_query().expect("non-empty prefix")),
        };
        self.set_edit_matches(matches, viewport);
    }

    fn set_edit_matches(&mut self, matches: Option<SearchMatches>, viewport: usize) {
        let ViewerFocus::SearchEditing { found, .. } = &mut self.focus else {
            unreachable!("only search edits move to a new match");
        };
        *found = matches;
        if let Some(target) = found.as_ref().map(SearchMatches::current) {
            assert!(target.row < self.row_count());
            self.jump_to_match(target, viewport);
        }
    }

    pub fn search_commit(&mut self) {
        let previous = std::mem::replace(
            &mut self.focus,
            ViewerFocus::Diff {
                selection_anchor: None,
            },
        );
        match previous {
            ViewerFocus::SearchEditing { query, found } => {
                self.search_history = SearchHistory::default();
                self.committed_search =
                    SearchQuery::new(query).map(|query| CommittedSearch { query, found });
            }
            other => {
                self.focus = other;
            }
        }
    }

    pub fn search_cancel(&mut self) {
        if self.focus.is_search_editing() {
            self.focus = ViewerFocus::Diff {
                selection_anchor: None,
            };
        }
        self.search_history = SearchHistory::default();
        self.committed_search = None;
    }

    pub fn search_next(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            return;
        }
        let target = match &mut self.focus {
            ViewerFocus::SearchEditing {
                found: Some(matches),
                ..
            } => Some(matches.step_next()),
            ViewerFocus::Diff { .. } => self
                .committed_search
                .as_mut()
                .and_then(|committed| committed.found.as_mut())
                .map(SearchMatches::step_next),
            ViewerFocus::SearchEditing { found: None, .. } | ViewerFocus::Tree => None,
        };
        if let Some(target) = target {
            self.jump_to_match(target, viewport);
        }
    }

    pub fn search_prev(&mut self, viewport: usize) {
        if self.focus.is_tree() {
            return;
        }
        let target = match &mut self.focus {
            ViewerFocus::SearchEditing {
                found: Some(matches),
                ..
            } => Some(matches.step_prev()),
            ViewerFocus::Diff { .. } => self
                .committed_search
                .as_mut()
                .and_then(|committed| committed.found.as_mut())
                .map(SearchMatches::step_prev),
            ViewerFocus::SearchEditing { found: None, .. } | ViewerFocus::Tree => None,
        };
        if let Some(target) = target {
            self.jump_to_match(target, viewport);
        }
    }

    fn match_row(&self, row_index: usize, needle: &PreparedNeedle) -> Option<usize> {
        match self.active_layout {
            ActiveLayout::Split => match &self.split.rows[row_index] {
                SplitLine::FileHeader { file } => {
                    needle.find_in(self.patch.files[*file].path().as_str())
                }
                SplitLine::BinaryNotice { .. } => needle.find_in("Binary file changed"),
                SplitLine::Pair(pair) => pair
                    .right()
                    .and_then(|right| needle.find_in(right.text(&self.patch)))
                    .or_else(|| {
                        pair.left()
                            .and_then(|left| needle.find_in(left.text(&self.patch)))
                    }),
            },
            ActiveLayout::Unified => needle.find_in(self.unified.rows[row_index].text(&self.patch)),
        }
        .map(|range| range.start)
    }

    fn compute_matches(&self, needle: &str) -> Option<SearchMatches> {
        self.scan_matches(needle, 0..self.row_count())
    }

    fn narrow_matches(&self, needle: &str, previous: &[SearchMatch]) -> Option<SearchMatches> {
        let last = previous.last()?;
        assert!(previous.len() <= SEARCH_MATCHES_MAX);
        assert!(last.row < self.row_count());
        let resume = if previous.len() == SEARCH_MATCHES_MAX {
            last.row + 1
        } else {
            self.row_count()
        };
        let candidates = previous.iter().map(|entry| entry.row);
        self.scan_matches(needle, candidates.chain(resume..self.row_count()))
    }

    fn scan_matches(
        &self,
        needle: &str,
        rows: impl Iterator<Item = usize>,
    ) -> Option<SearchMatches> {
        let prepared = PreparedNeedle::new(needle)?;
        let matches: Vec<_> = rows
            .filter_map(|row| {
                let column = self.match_row(row, &prepared)?;
                Some(SearchMatch { row, column })
            })
            .take(SEARCH_MATCHES_MAX)
            .collect();
        assert!(matches.len() <= SEARCH_MATCHES_MAX);
        debug_assert!(matches.windows(2).all(|pair| pair[0].row < pair[1].row));
        SearchMatches::new(matches, self.cursor)
    }

    fn recompute_search(&mut self) {
        self.search_history = SearchHistory::default();
        if let ViewerFocus::SearchEditing { query, .. } = &self.focus {
            let built = self.compute_matches(query);
            if let ViewerFocus::SearchEditing { found, .. } = &mut self.focus {
                *found = built;
            }
        }
        if let Some(needle) = self
            .committed_search
            .as_ref()
            .map(|committed| committed.query.as_str().to_owned())
        {
            let built = self.compute_matches(&needle);
            if let Some(committed) = &mut self.committed_search {
                committed.found = built;
            }
        }
    }

    fn jump_to_match(&mut self, found: SearchMatch, viewport: usize) {
        self.cursor = found.row;
        self.keep_visible(viewport);
        self.sync_tree_cursor();
    }

    pub fn keep_visible(&mut self, viewport: usize) {
        let count = self.row_count();
        if count == 0 {
            self.cursor = 0;
            self.scroll = 0;
            return;
        }
        self.cursor = self.cursor.min(count - 1);
        let viewport = viewport.max(1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + viewport {
            self.scroll = self.cursor + 1 - viewport;
        }
        let max_scroll = count.saturating_sub(viewport);
        self.scroll = self.scroll.min(max_scroll);
        assert!(self.cursor < count, "cursor stays within row count");
        assert!(self.scroll <= max_scroll, "scroll stays within max_scroll");
    }

    fn clamp_cursor(&mut self) {
        let max = self.row_count().saturating_sub(1);
        self.cursor = self.cursor.min(max);
        self.scroll = self.scroll.min(self.cursor);
        assert!(self.scroll <= self.cursor, "scroll never passes cursor");
    }

    fn sync_tree_cursor(&mut self) {
        if let Some(file) = self.diff_file_at(self.cursor)
            && let Some(index) = self.tree.index_of_file(file)
        {
            self.tree_cursor = index;
        }
    }

    fn cursor_location(&self) -> Option<(String, Option<u32>)> {
        let file_index = self.diff_file_at(self.cursor)?;
        assert!(
            file_index < self.patch.files.len(),
            "cursor file index in bounds"
        );
        let path = self.patch.files[file_index].path().as_str().to_owned();
        let line = match self.active_layout {
            ActiveLayout::Split => self
                .split
                .rows
                .get(self.cursor)
                .and_then(SplitLine::primary_line),
            ActiveLayout::Unified => self
                .unified
                .rows
                .get(self.cursor)
                .and_then(UnifiedRow::primary_line),
        };
        Some((path, line))
    }

    fn restore_cursor(&mut self, path: &str, line: Option<u32>) {
        let Some(file_index) = self
            .patch
            .files
            .iter()
            .position(|file| file.path().as_str() == path)
        else {
            self.clamp_cursor();
            return;
        };
        let files = match self.active_layout {
            ActiveLayout::Split => &self.split.files,
            ActiveLayout::Unified => &self.unified.files,
        };
        let Some(span) = files.iter().find(|span| span.file == file_index) else {
            self.clamp_cursor();
            return;
        };
        if let Some(target_line) = line {
            let found = (span.start_row..span.end_row).find(|&index| match self.active_layout {
                ActiveLayout::Split => self.split.rows[index].has_line(target_line),
                ActiveLayout::Unified => {
                    self.unified.rows[index].primary_line() == Some(target_line)
                }
            });
            if let Some(row) = found {
                self.cursor = row;
                self.scroll = self.scroll.min(row);
                return;
            }
        }
        self.cursor = span.start_row;
        self.scroll = span.start_row;
    }
}

struct ExtractedSelection {
    file_index: usize,
    path: FilePath,
    new_lines: Option<LineRange>,
    old_lines: Option<LineRange>,
    selected: ExcerptBuffer,
    touched_hunks: BTreeSet<usize>,
}

#[derive(Default)]
pub struct ExcerptBuffer {
    text: String,
    lines_count: usize,
    truncated: bool,
}

impl ExcerptBuffer {
    const fn at_line_limit(&self) -> bool {
        self.lines_count >= EXCERPT_LINES_MAX
    }

    fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    #[must_use]
    pub fn try_push_line(&mut self, prefix: Option<char>, line: &str) -> bool {
        if self.lines_count < EXCERPT_LINES_MAX {
            let pushed = push_excerpt_line(&mut self.text, prefix, line, EXCERPT_CONTENT_BYTES_MAX);
            if pushed {
                self.lines_count += 1;
                assert!(
                    self.lines_count <= EXCERPT_LINES_MAX,
                    "excerpt line count stays within EXCERPT_LINES_MAX"
                );
                return true;
            }
        }
        self.truncated = true;
        false
    }

    #[must_use]
    pub fn finish(mut self) -> Option<ExcerptText> {
        assert!(
            self.lines_count <= EXCERPT_LINES_MAX,
            "excerpt line count stays within EXCERPT_LINES_MAX"
        );
        if self.truncated {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(EXCERPT_TRUNCATED_MARKER);
        }
        assert!(
            self.text.len() <= EXCERPT_BYTES_MAX,
            "formatted excerpt stays within EXCERPT_BYTES_MAX"
        );
        ExcerptText::new(self.text).ok()
    }
}

fn format_file_excerpt(file: &FilePatch) -> Option<ExcerptText> {
    match &file.body {
        FileBody::Binary => {
            let text = match &file.change {
                FileChange::Added(_) => "Binary file added".to_owned(),
                FileChange::Deleted(_) => "Binary file deleted".to_owned(),
                FileChange::Modified(_) => "Binary file changed".to_owned(),
                FileChange::Renamed { old, .. } => format!("Binary file renamed from {old}"),
            };
            ExcerptText::new(text).ok()
        }
        FileBody::Text(hunks) if hunks.is_empty() => {
            let text = match &file.change {
                FileChange::Added(_) => "New empty file (no diff hunks)".to_owned(),
                FileChange::Deleted(_) => "Deleted empty file (no diff hunks)".to_owned(),
                FileChange::Renamed { old, .. } => {
                    format!("Renamed from {old} with no content changes")
                }
                FileChange::Modified(_) => "File changed with no text diff hunks".to_owned(),
            };
            ExcerptText::new(text).ok()
        }
        FileBody::Text(hunks) => format_hunks_excerpt(hunks, 0..hunks.len()),
    }
}

fn format_hunks_excerpt<I>(hunks: &[Hunk], indices: I) -> Option<ExcerptText>
where
    I: IntoIterator<Item = usize>,
{
    let mut excerpt = ExcerptBuffer::default();

    'hunks: for hunk_index in indices {
        assert!(
            hunk_index < hunks.len(),
            "hunk index stays within file hunks"
        );
        let hunk = &hunks[hunk_index];
        let header = hunk.header_text();
        if !excerpt.try_push_line(None, &header) {
            break 'hunks;
        }

        for block in &hunk.blocks {
            match block {
                Block::Context(lines) => {
                    for context_line in lines.iter() {
                        if !excerpt.try_push_line(Some(' '), &context_line.text) {
                            break 'hunks;
                        }
                    }
                }
                Block::Changed(changed) => {
                    for deleted_line in changed.deleted() {
                        if !excerpt.try_push_line(Some('-'), &deleted_line.text) {
                            break 'hunks;
                        }
                    }
                    for added_line in changed.added() {
                        if !excerpt.try_push_line(Some('+'), &added_line.text) {
                            break 'hunks;
                        }
                    }
                }
            }
        }
    }

    excerpt.finish()
}

fn push_excerpt_line(
    out: &mut String,
    prefix: Option<char>,
    text: &str,
    byte_budget: usize,
) -> bool {
    let separator = usize::from(!out.is_empty());
    let prefix_len = prefix.map_or(0, char::len_utf8);
    let needed = separator + prefix_len + text.len();
    if out.len().saturating_add(needed) > byte_budget {
        return false;
    }
    if separator > 0 {
        out.push('\n');
    }
    if let Some(ch) = prefix {
        out.push(ch);
    }
    out.push_str(text);
    assert!(
        out.len() <= byte_budget,
        "excerpt line respects byte budget"
    );
    true
}

pub struct SearchMatcher(PreparedNeedle);

impl SearchMatcher {
    #[must_use]
    pub fn find_in(&self, haystack: &str) -> Option<Range<usize>> {
        self.0.find_in(haystack)
    }
}

enum PreparedNeedle {
    AsciiSingle {
        lower: u8,
        upper: u8,
    },
    AsciiMulti {
        lower: Vec<u8>,
        skip: Box<[NonZeroU8; 256]>,
    },
    Unicode {
        folded: Vec<char>,
        has_non_ascii: bool,
    },
}

impl PreparedNeedle {
    fn new(needle: &str) -> Option<PreparedNeedle> {
        if needle.is_empty() {
            return None;
        }
        if needle.is_ascii() {
            let bytes = needle.as_bytes();
            if bytes.len() == 1 {
                let lower = bytes[0].to_ascii_lowercase();
                return Some(PreparedNeedle::AsciiSingle {
                    lower,
                    upper: lower.to_ascii_uppercase(),
                });
            }
            let lower: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
            let len = lower.len();
            let shift_for = |distance| {
                NonZeroU8::new(u8::try_from(distance).unwrap_or(u8::MAX))
                    .expect("a mismatch always advances the search")
            };
            let default_shift = shift_for(len);
            let mut skip = Box::new([default_shift; 256]);
            for (index, &byte) in lower[..len - 1].iter().enumerate() {
                let shift = shift_for(len - 1 - index);
                skip[usize::from(byte)] = shift;
                skip[usize::from(byte.to_ascii_uppercase())] = shift;
            }
            return Some(PreparedNeedle::AsciiMulti { lower, skip });
        }
        let folded: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
        assert!(!folded.is_empty(), "lowercasing preserves non-empty input");
        let has_non_ascii = folded.iter().any(|ch| !ch.is_ascii());
        Some(PreparedNeedle::Unicode {
            folded,
            has_non_ascii,
        })
    }

    fn find_in(&self, haystack: &str) -> Option<Range<usize>> {
        if haystack.is_empty() {
            return None;
        }
        match self {
            PreparedNeedle::AsciiSingle { lower, upper } => {
                let hay_bytes = haystack.as_bytes();
                let start = hay_bytes.iter().position(|&b| b == *lower || b == *upper)?;
                let end = start + 1;
                assert!(end <= haystack.len(), "ASCII match stays in haystack");
                assert!(
                    haystack.is_char_boundary(start),
                    "ASCII match start aligned"
                );
                assert!(haystack.is_char_boundary(end), "ASCII match end aligned");
                Some(start..end)
            }
            PreparedNeedle::AsciiMulti { lower, skip } => {
                let hay_bytes = haystack.as_bytes();
                let len = lower.len();
                if len > hay_bytes.len() {
                    return None;
                }
                let last = len - 1;
                let last_lower = lower[last];
                let last_upper = last_lower.to_ascii_uppercase();
                let prefix = &lower[..last];
                let max_start = hay_bytes.len() - len;
                let mut start = 0;
                while start <= max_start {
                    let tail = hay_bytes[start + last];
                    if (tail == last_lower || tail == last_upper)
                        && hay_bytes[start..start + last].eq_ignore_ascii_case(prefix)
                    {
                        let end = start + len;
                        assert!(end <= haystack.len(), "ASCII match stays in haystack");
                        assert!(
                            haystack.is_char_boundary(start),
                            "ASCII match start aligned"
                        );
                        assert!(haystack.is_char_boundary(end), "ASCII match end aligned");
                        return Some(start..end);
                    }
                    start += usize::from(skip[usize::from(tail)].get());
                }
                None
            }
            PreparedNeedle::Unicode {
                folded,
                has_non_ascii,
            } => {
                if *has_non_ascii && haystack.is_ascii() {
                    return None;
                }
                let first_folded = folded[0];
                let mut starts = haystack.char_indices();
                while let Some((start, first_ch)) = starts.next() {
                    let mut matched = 0;
                    let mut ok = true;
                    let mut end = start + first_ch.len_utf8();

                    if first_ch.is_ascii() {
                        if first_ch.to_ascii_lowercase() != first_folded {
                            continue;
                        }
                        matched = 1;
                    } else {
                        for ch in first_ch.to_lowercase() {
                            if matched < folded.len() && ch == folded[matched] {
                                matched += 1;
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if !ok {
                            continue;
                        }
                    }

                    if matched == folded.len() {
                        assert!(start < end, "Unicode match is non-empty");
                        assert!(end <= haystack.len(), "Unicode match stays in haystack");
                        assert!(
                            haystack.is_char_boundary(start),
                            "Unicode match start aligned"
                        );
                        assert!(haystack.is_char_boundary(end), "Unicode match end aligned");
                        return Some(start..end);
                    }

                    let mut rest = starts.clone();
                    for (pos, next_ch) in rest.by_ref() {
                        if next_ch.is_ascii() {
                            if next_ch.to_ascii_lowercase() == folded[matched] {
                                matched += 1;
                            } else {
                                ok = false;
                                break;
                            }
                        } else {
                            let mut step_matched = true;
                            for ch in next_ch.to_lowercase() {
                                if matched < folded.len() && ch == folded[matched] {
                                    matched += 1;
                                } else {
                                    step_matched = false;
                                    break;
                                }
                            }
                            if !step_matched {
                                ok = false;
                                break;
                            }
                        }
                        end = pos + next_ch.len_utf8();
                        if matched == folded.len() {
                            break;
                        }
                    }
                    if ok && matched == folded.len() {
                        assert!(start < end, "Unicode match is non-empty");
                        assert!(end <= haystack.len(), "Unicode match stays in haystack");
                        assert!(
                            haystack.is_char_boundary(start),
                            "Unicode match start aligned"
                        );
                        assert!(haystack.is_char_boundary(end), "Unicode match end aligned");
                        return Some(start..end);
                    }
                }
                None
            }
        }
    }
}

#[cfg(test)]
#[must_use]
fn find_case_insensitive_range(haystack: &str, needle: &str) -> Option<Range<usize>> {
    if needle.is_empty()
        || haystack.is_empty()
        || (needle.is_ascii() && needle.len() > haystack.len())
    {
        return None;
    }
    PreparedNeedle::new(needle)?.find_in(haystack)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 fn alpha() {
-    old_call();
+    new_call();
 }
diff --git a/src/b.rs b/src/b.rs
--- a/src/b.rs
+++ b/src/b.rs
@@ -1,2 +1,3 @@
 fn beta() {
+    added_line();
 }
";

    #[test]
    fn navigation_search_selection_and_reload_preserve_state() {
        let patch = Patch::parse(SAMPLE.as_bytes());
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        assert!(viewer.is_sidebar_open());
        viewer.sync_layout(120);
        assert!(viewer.is_split());
        viewer.sync_layout(60);
        assert!(!viewer.is_split());
        viewer.sync_layout(120);
        assert!(viewer.is_split());

        viewer.next_file(20);
        assert_eq!(viewer.current_file(), Some(1));
        viewer.toggle_viewed();
        assert!(viewer.is_viewed(1));

        viewer.start_search();
        for ch in "NEW_CALL".chars() {
            viewer.search_push(ch, 20);
        }
        viewer.search_commit();
        assert_eq!(
            viewer.active_search_matches().map(|m| m.count().get()),
            Some(1)
        );
        assert_eq!(viewer.current_file(), Some(0));

        viewer.toggle_select();
        let excerpt = viewer.selected_excerpt().unwrap();
        assert_eq!(excerpt.path(), "src/a.rs");
        assert!(excerpt.snippet().contains("new_call"));
        assert!(excerpt.lines().is_some_and(|l| l.start() <= l.end()));

        let reloaded = Patch::parse(SAMPLE.as_bytes());
        viewer.reload(reloaded, "main".to_owned(), "feat".to_owned());
        assert!(viewer.is_viewed(1));
        assert_eq!(viewer.current_file(), Some(0));
    }

    #[test]
    fn resize_across_threshold_reanchors_cursor_clears_selection_and_recomputes_search() {
        let patch = Patch::parse(SAMPLE.as_bytes());
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        viewer.sync_layout(120);
        assert!(viewer.is_split());

        viewer.start_search();
        for ch in "added_line".chars() {
            viewer.search_push(ch, 20);
        }
        viewer.search_commit();
        let split_match_row = viewer.active_search_matches().unwrap().current().row;
        viewer.toggle_select();
        assert!(viewer.is_selecting());

        viewer.sync_layout(60);
        assert!(!viewer.is_split());
        assert!(
            !viewer.is_selecting(),
            "layout switch clears stale selection"
        );
        let unified_match_row = viewer.active_search_matches().unwrap().current().row;
        assert_ne!(unified_match_row, split_match_row);
        assert_eq!(viewer.current_file(), Some(1));
        assert!(
            viewer.unified().rows[unified_match_row]
                .text(viewer.patch())
                .contains("added_line")
        );

        viewer.toggle_layout(60);
        assert!(viewer.is_split());
        viewer.sync_layout(SPLIT_HARD_MIN_WIDTH - 1);
        assert!(
            !viewer.is_split(),
            "narrow width below SPLIT_HARD_MIN_WIDTH forces unified layout"
        );
    }

    #[test]
    fn sidebar_focus_cannot_target_hidden_or_empty_tree_and_empty_search_commits_idle() {
        let patch = Patch::parse(SAMPLE.as_bytes());
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        viewer.toggle_focus(false);
        assert!(!viewer.is_tree_focused());

        viewer.toggle_select();
        assert!(viewer.is_selecting());
        viewer.toggle_focus(true);
        assert!(viewer.is_tree_focused());
        assert!(!viewer.is_selecting());
        viewer.toggle_select();
        assert!(!viewer.is_selecting());

        viewer.top(20);
        assert_eq!(
            viewer.current_file(),
            None,
            "directory entry in focused tree names no file"
        );
        viewer.toggle_viewed();
        assert_eq!(
            viewer.viewed_count(),
            0,
            "toggling viewed on a directory does not mark an unrelated diff file"
        );

        viewer.sync_tree_availability(false);
        assert!(viewer.is_sidebar_open());
        assert!(!viewer.is_tree_focused());

        viewer.start_search();
        assert!(viewer.focus().is_search_editing());
        viewer.search_commit();
        assert_eq!(viewer.committed_search(), None);
        assert_eq!(
            *viewer.focus(),
            ViewerFocus::Diff {
                selection_anchor: None
            }
        );
    }

    #[test]
    fn excerpt_is_bounded_and_search_query_is_capped() {
        use std::fmt::Write as _;

        let mut huge = String::new();
        for index in 0..500 {
            let _ = writeln!(huge, "let line_{index} = {};", "x".repeat(80));
        }
        let mut patch = Patch::parse(b"");
        patch.push_untracked(FilePath::parse("src/huge.rs").unwrap(), &huge);
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        let file_header_excerpt = viewer.selected_excerpt().unwrap();
        assert!(file_header_excerpt.snippet().len() <= EXCERPT_BYTES_MAX);
        assert!(
            file_header_excerpt
                .snippet()
                .ends_with(EXCERPT_TRUNCATED_MARKER)
        );
        assert_eq!(file_header_excerpt.enclosing_hunks(), None);

        viewer.next_hunk(20);
        let hunk_header_excerpt = viewer.selected_excerpt().unwrap();
        assert!(hunk_header_excerpt.snippet().len() <= EXCERPT_BYTES_MAX);
        assert!(
            hunk_header_excerpt
                .snippet()
                .ends_with(EXCERPT_TRUNCATED_MARKER)
        );
        assert_eq!(hunk_header_excerpt.enclosing_hunks(), None);

        viewer.top(20);
        viewer.toggle_select();
        viewer.bottom(20);
        let excerpt = viewer.selected_excerpt().unwrap();
        assert!(excerpt.snippet().len() <= EXCERPT_BYTES_MAX);
        assert!(excerpt.snippet().ends_with(EXCERPT_TRUNCATED_MARKER));

        viewer.start_search();
        for _ in 0..SEARCH_QUERY_BYTES_MAX + 50 {
            viewer.search_push('a', 20);
        }
        assert_eq!(
            viewer.active_search_query().map(str::len),
            Some(SEARCH_QUERY_BYTES_MAX)
        );
    }

    #[test]
    fn case_insensitive_search_preserves_original_utf8_byte_offsets() {
        let text = "İfoo Bar";
        let range = find_case_insensitive_range(text, "bar").unwrap();
        assert_eq!(&text[range], "Bar");

        let unicode = "İstanbul";
        let range = find_case_insensitive_range(unicode, "bul").unwrap();
        assert_eq!(&unicode[range], "bul");

        let dotted = "prefix İ suffix";
        let range = find_case_insensitive_range(dotted, "İ").unwrap();
        assert_eq!(&dotted[range], "İ");
    }

    #[test]
    fn excerpt_uses_diff_cursor_file_stays_within_one_file_and_deduplicates_drifted_split_lines() {
        let patch = Patch::parse(SAMPLE.as_bytes());
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        viewer.sync_layout(120);
        viewer.move_down(3, 20);
        viewer.toggle_focus(true);
        viewer.bottom(20);
        assert_eq!(viewer.current_file(), Some(1));
        let excerpt = viewer.selected_excerpt().unwrap();
        assert_eq!(excerpt.path(), "src/a.rs");
        assert_eq!(excerpt.snippet(), "-    old_call();\n+    new_call();");
        assert_eq!(
            excerpt.enclosing_hunks(),
            Some("@@ -1,3 +1,3 @@\n fn alpha() {\n-    old_call();\n+    new_call();\n }")
        );

        viewer.toggle_layout(120);
        assert_eq!(
            viewer.diff_file_at(viewer.cursor()),
            Some(0),
            "layout switch while tree is focused keeps diff cursor on its own file"
        );
        viewer.toggle_layout(120);

        viewer.unfocus_sidebar();
        viewer.toggle_select();
        viewer.bottom(20);
        let across = viewer.selected_excerpt().unwrap();
        assert_eq!(across.path(), "src/a.rs");
        assert!(!across.snippet().contains("added_line"));

        let drifted = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ a/src/a.rs
@@ -1,4 +1,2 @@
-one
-two
-three
+one_new
 tail_ctx
";
        let mut split_viewer = Viewer::new(
            Patch::parse(drifted.as_bytes()),
            "main".to_owned(),
            "feat".to_owned(),
        );
        split_viewer.sync_layout(120);
        split_viewer.bottom(20);
        let tail = split_viewer.selected_excerpt().unwrap();
        assert!(tail.snippet().contains(" tail_ctx"), "{:?}", tail.snippet());

        split_viewer.click_diff_row(2, 20);
        split_viewer.toggle_select();
        split_viewer.bottom(20);
        let all_drifted = split_viewer.selected_excerpt().unwrap();
        assert_eq!(
            all_drifted.snippet().matches(" tail_ctx").count(),
            1,
            "drifted context line is emitted once: {:?}",
            all_drifted.snippet()
        );

        let two_hunk_drift = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ a/src/a.rs
@@ -1,3 +1,2 @@
-old_one
-old_two
+new_one
 tail_first
@@ -20,2 +19,2 @@
-old_second
+new_second
 tail_second
";
        let mut drift_viewer = Viewer::new(
            Patch::parse(two_hunk_drift.as_bytes()),
            "main".to_owned(),
            "feat".to_owned(),
        );
        drift_viewer.sync_layout(120);
        drift_viewer.click_diff_row(4, 20);
        let mixed = drift_viewer.selected_excerpt().unwrap();
        assert!(
            mixed.snippet().contains(" tail_first"),
            "drifted left context paired with next hunk header is preserved: {:?}",
            mixed.snippet()
        );
    }

    #[test]
    fn excerpt_expands_headers_binary_empty_and_dir_click_preserves_focus() {
        let patch = Patch::parse(SAMPLE.as_bytes());
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        viewer.sync_layout(120);

        for width in [120, 60] {
            viewer.sync_layout(width);
            viewer.top(20);
            let on_file_header = viewer.selected_excerpt().unwrap();
            assert_eq!(on_file_header.path(), "src/a.rs");
            assert_eq!(on_file_header.lines(), None);
            assert_eq!(on_file_header.enclosing_hunks(), None);
            assert!(
                on_file_header.snippet().contains("-    old_call();"),
                "{on_file_header:?}"
            );
            assert!(
                on_file_header.snippet().contains("+    new_call();"),
                "{on_file_header:?}"
            );

            viewer.next_hunk(20);
            let on_hunk_header = viewer.selected_excerpt().unwrap();
            assert_eq!(on_hunk_header.path(), "src/a.rs");
            assert_eq!(on_hunk_header.enclosing_hunks(), None);
            assert!(
                on_hunk_header.snippet().contains("@@ -1,3 +1,3 @@"),
                "{on_hunk_header:?}"
            );
            assert!(
                on_hunk_header.snippet().contains("-    old_call();"),
                "{on_hunk_header:?}"
            );
            assert!(
                on_hunk_header.snippet().contains("+    new_call();"),
                "{on_hunk_header:?}"
            );
        }

        viewer.sync_layout(60);
        viewer.top(20);
        viewer.next_hunk(20);
        viewer.toggle_select();
        viewer.move_down(4, 20);
        let full_hunk = viewer.selected_excerpt().unwrap();
        assert_eq!(
            full_hunk.enclosing_hunks(),
            None,
            "identical enclosing hunk is not duplicated"
        );
        viewer.clear_select();

        let special = "\
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
diff --git a/old.png b/new.png
rename from old.png
rename to new.png
Binary files a/old.png and b/new.png differ
diff --git a/empty.txt b/empty.txt
new file mode 100644
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
diff --git a/old.txt b/new.txt
similarity index 100%
rename from old.txt
rename to new.txt
";
        let mut special_viewer = Viewer::new(
            Patch::parse(special.as_bytes()),
            "main".to_owned(),
            "feat".to_owned(),
        );
        for width in [120, 60] {
            special_viewer.sync_layout(width);
            for row in 0..special_viewer.row_count() {
                special_viewer.click_diff_row(row, 20);
                let excerpt = special_viewer.selected_excerpt().unwrap();
                assert!(
                    !excerpt.snippet().is_empty(),
                    "width {width} row {row}: {excerpt:?}"
                );
            }
        }

        let multi_hunk = "\
diff --git a/src/multi.rs b/src/multi.rs
--- a/src/multi.rs
+++ a/src/multi.rs
@@ -1,3 +1,3 @@
 fn first() {
-    one();
+    two();
 }
@@ -20,3 +20,3 @@
 fn second() {
-    three();
+    four();
 }
";
        let mut multi_viewer = Viewer::new(
            Patch::parse(multi_hunk.as_bytes()),
            "main".to_owned(),
            "feat".to_owned(),
        );
        for width in [120, 60] {
            multi_viewer.sync_layout(width);
            multi_viewer.top(20);
            multi_viewer.move_down(3, 20);
            multi_viewer.toggle_select();
            multi_viewer.move_down(5, 20);
            let across_hunks = multi_viewer.selected_excerpt().unwrap();
            let enclosing = across_hunks
                .enclosing_hunks()
                .expect("partial multi-hunk selection includes both enclosing hunks");
            assert!(enclosing.contains("@@ -1,3 +1,3 @@"), "{enclosing}");
            assert!(enclosing.contains(" fn first() {"), "{enclosing}");
            assert!(enclosing.contains("@@ -20,3 +20,3 @@"), "{enclosing}");
            assert!(enclosing.contains(" fn second() {"), "{enclosing}");
            multi_viewer.clear_select();
        }

        let sample_path = FilePath::parse("src/a.rs").unwrap();
        assert_eq!(ExcerptText::new(String::new()), Err(ExcerptError::Empty));
        assert_eq!(
            ExcerptText::new("\0".to_owned()),
            Err(ExcerptError::ContainsNul)
        );
        assert_eq!(
            ExcerptText::new("x".repeat(EXCERPT_BYTES_MAX + 1)),
            Err(ExcerptError::TooLarge {
                bytes: EXCERPT_BYTES_MAX + 1
            })
        );
        let ok = ExcerptText::new("+ok".to_owned()).unwrap();
        let deduped =
            SelectionExcerpt::selected(sample_path, LineRange::single(1), ok.clone(), Some(ok));
        assert_eq!(deduped.snippet(), "+ok");
        assert_eq!(deduped.enclosing_hunks(), None);

        assert!(viewer.is_sidebar_open());
        assert!(!viewer.is_tree_focused());
        let dir_index = viewer
            .tree()
            .entries
            .iter()
            .position(|entry| matches!(entry.node, TreeNode::Dir { .. }))
            .expect("SAMPLE has a src directory node");
        viewer.activate_tree_index(dir_index, 20);
        assert!(
            !viewer.is_tree_focused(),
            "clicking a directory folds it without trapping focus in the file tree"
        );

        let shifted = "\
diff --git a/src/shifted.rs b/src/shifted.rs
--- a/src/shifted.rs
+++ b/src/shifted.rs
@@ -10,4 +60,3 @@
 fn moved() {
-    old_a();
-    old_b();
+    new_a();
 }
";
        let mut shifted_viewer = Viewer::new(
            Patch::parse(shifted.as_bytes()),
            "main".to_owned(),
            "feat".to_owned(),
        );
        shifted_viewer.sync_layout(120);
        shifted_viewer.click_diff_row(3, 20);
        let modified_row = shifted_viewer.selected_excerpt().unwrap();
        assert_eq!(
            modified_row.lines(),
            Some(LineRange::single(61)),
            "single modified split row uses new-file line instead of old..=new range"
        );
        shifted_viewer.click_diff_row(5, 20);
        let drifted_ctx = shifted_viewer.selected_excerpt().unwrap();
        assert_eq!(
            drifted_ctx.lines(),
            Some(LineRange::single(62)),
            "drifted left-only context line uses its new-file line"
        );
        shifted_viewer.sync_layout(60);
        shifted_viewer.click_diff_row(3, 20);
        let pure_delete = shifted_viewer.selected_excerpt().unwrap();
        assert_eq!(
            pure_delete.lines(),
            Some(LineRange::single(11)),
            "pure deletion uses old-file line"
        );
        shifted_viewer.toggle_select();
        shifted_viewer.move_down(2, 20);
        let unified_pair = shifted_viewer.selected_excerpt().unwrap();
        assert_eq!(
            unified_pair.lines(),
            Some(LineRange::single(61)),
            "unified selection with deletions and additions prefers new-file lines"
        );

        shifted_viewer.start_search();
        shifted_viewer.search_push('m', 20);
        shifted_viewer.search_commit();
        assert!(shifted_viewer.committed_search().is_some());
        shifted_viewer.start_search();
        assert_eq!(
            shifted_viewer.committed_search(),
            None,
            "starting a new search clears stale committed search"
        );
    }

    #[test]
    fn comment_anchor_and_buffer_lifecycle() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,4 @@
 fn keep() {
-    old_call();
+    new_call();
+    extra_call();
 }
";
        let mut viewer = Viewer::new(
            Patch::parse(diff.as_bytes()),
            "main".to_owned(),
            "feat".to_owned(),
        );
        viewer.sync_layout(60);
        viewer.click_diff_row(0, 20);
        assert!(viewer.selected_comment_anchor().is_none());

        viewer.click_diff_row(3, 20);
        let deleted = viewer
            .selected_comment_anchor()
            .expect("deleted line anchors on left side");
        assert_eq!(deleted.path().as_str(), "src/lib.rs");
        assert_eq!(deleted.lines(), LineRange::single(11));
        assert_eq!(deleted.side(), CommentSide::Left);
        assert_eq!(deleted.location_label(), "src/lib.rs:11 [old]");

        viewer.click_diff_row(4, 20);
        viewer.toggle_select();
        viewer.move_down(1, 20);
        let added_range = viewer
            .selected_comment_anchor()
            .expect("added range anchors on right side");
        assert_eq!(added_range.lines(), LineRange::new(11, 12).expect("valid"));
        assert_eq!(added_range.side(), CommentSide::Right);
        assert_eq!(added_range.location_label(), "src/lib.rs:11-12");
        assert!(added_range.snippet().as_str().contains("+    new_call();"));
        assert!(
            added_range
                .snippet()
                .as_str()
                .contains("+    extra_call();")
        );

        let mut buffer = CommentBuffer::new();
        assert!(buffer.is_empty());
        assert_eq!(
            buffer.add(deleted.clone(), "   "),
            Err(CommentError::EmptyBody)
        );
        let first = buffer
            .add(deleted, "why remove old_call?")
            .expect("first comment added");
        let second = buffer
            .add(added_range, "guard extra_call on error")
            .expect("second comment added");
        assert_eq!(buffer.len(), 2);

        buffer
            .edit(second, "handle error from extra_call")
            .expect("second comment edited");
        assert_eq!(
            buffer.get(second).expect("exists").body(),
            "handle error from extra_call"
        );

        let batch = buffer
            .format_batch(COMMENT_BATCH_BYTES_MAX)
            .expect("batch formats within limit");
        assert!(batch.snapshot().same_snapshot(&buffer));
        assert!(batch.prompt.contains("2 review comments"));
        assert!(batch.prompt.contains("`src/lib.rs:11 [old]`"));
        assert!(batch.prompt.contains("`src/lib.rs:11-12`"));
        assert!(batch.prompt.contains("handle error from extra_call"));

        let too_small = buffer.format_batch(32);
        assert!(matches!(too_small, Err(CommentError::BatchTooLarge { .. })));

        buffer.edit(second, "revised after sending").unwrap();
        buffer.remove_sent(batch.snapshot());
        assert!(buffer.get(first).is_none());
        assert_eq!(buffer.get(second).unwrap().body(), "revised after sending");
        assert_eq!(buffer.len(), 1);
        assert!(buffer.delete(second));
        assert!(buffer.is_empty());
        assert_eq!(
            buffer.format_batch(COMMENT_BATCH_BYTES_MAX),
            Err(CommentError::EmptyBatch)
        );
    }

    #[test]
    fn sent_snapshot_preserves_replacements_and_escapes_terminal_controls() {
        let anchor = CommentAnchor::new(
            FilePath::parse("file`\n.rs").unwrap(),
            LineRange::single(1),
            CommentSide::Right,
            ExcerptText::new("+\u{1b}text\n ```".to_owned()).unwrap(),
        );
        let mut comments = CommentBuffer::new();
        let first = comments.add(anchor.clone(), "check this").unwrap();
        let batch = comments.format_batch(COMMENT_BATCH_BYTES_MAX).unwrap();
        assert!(!batch.prompt().contains('\u{1b}'));
        assert!(batch.prompt().contains("file\\u{60}\\u{a}.rs"));
        assert!(batch.prompt().contains("\n     ```\n"));
        assert!(comments.delete(first));
        let replacement = comments.add(anchor, "check this").unwrap();
        assert_ne!(first, replacement);
        comments.remove_sent(batch.snapshot());
        assert_eq!(comments.get(replacement).unwrap().body(), "check this");
    }

    #[test]
    fn comment_buffer_enforces_capacity_and_body_bounds() {
        let anchor = CommentAnchor::new(
            FilePath::parse("src/main.rs").expect("valid path"),
            LineRange::single(1),
            CommentSide::Right,
            ExcerptText::new("+fn main() {}".to_owned()).expect("valid excerpt"),
        );
        let mut buffer = CommentBuffer::new();
        let oversized = "x".repeat(LOCAL_COMMENT_BODY_BYTES_MAX + 1);
        assert!(matches!(
            buffer.add(anchor.clone(), &oversized),
            Err(CommentError::BodyTooLarge { .. })
        ));
        assert_eq!(
            buffer.add(anchor.clone(), "bad\0text"),
            Err(CommentError::BodyContainsNul)
        );
        for index in 0..LOCAL_COMMENTS_MAX {
            let _ = buffer
                .add(anchor.clone(), &format!("note {index}"))
                .expect("within capacity");
        }
        assert_eq!(
            buffer.add(anchor, "overflow"),
            Err(CommentError::BufferFull)
        );
    }

    #[test]
    fn prepared_needle_matches_ascii_bmh_and_unicode_folding_edges() {
        assert_eq!(find_case_insensitive_range("", "a"), None);
        assert_eq!(find_case_insensitive_range("abc", ""), None);
        assert_eq!(find_case_insensitive_range("ab", "abc"), None);

        assert_eq!(find_case_insensitive_range("xyzA123", "a"), Some(3..4));
        assert_eq!(find_case_insensitive_range("aaa", "AA"), Some(0..2));
        assert_eq!(find_case_insensitive_range("aaba", "ABA"), Some(1..4));
        assert_eq!(find_case_insensitive_range("cbab", "AB"), Some(2..4));
        assert_eq!(find_case_insensitive_range("İfoo Bar", "BAR"), Some(6..9));

        let long_needle = format!("{}Z", "a".repeat(260));
        let long_haystack = format!("prefix {}z suffix", "A".repeat(260));
        let range = find_case_insensitive_range(&long_haystack, &long_needle).unwrap();
        assert_eq!(range.len(), long_needle.len());
        assert!(long_haystack[range].eq_ignore_ascii_case(&long_needle));

        assert_eq!(
            find_case_insensitive_range("foo K bar", "\u{212a}"),
            Some(4..5)
        );
        assert_eq!(
            find_case_insensitive_range("foo k bar", "\u{212a}"),
            Some(4..5)
        );
        let kelvin_haystack = "foo \u{212a}é bar";
        assert_eq!(
            find_case_insensitive_range(kelvin_haystack, "ké").map(|r| &kelvin_haystack[r]),
            Some("\u{212a}é")
        );

        assert_eq!(find_case_insensitive_range("üİ", "üi"), None);
        assert_eq!(
            find_case_insensitive_range("üİ", "üi\u{0307}").map(|r| &"üİ"[r]),
            Some("üİ")
        );
        assert_eq!(
            find_case_insensitive_range("i\u{307}foo", "İ").map(|r| &"i\u{307}foo"[r]),
            Some("i\u{307}")
        );
    }

    fn assert_matches_equal_full_scan(viewer: &Viewer, context: &str) {
        let query = viewer.active_search_query().unwrap_or("");
        let expected = viewer.compute_matches(query);
        let actual = viewer.active_search_matches().cloned();
        assert_eq!(actual, expected, "{context} (query={query:?})");
    }

    #[test]
    fn backspace_reanchors_cached_matches_at_the_current_row() {
        let patch = Patch::parse(SAMPLE.as_bytes());
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());
        viewer.start_search();
        viewer.search_push('f', 20);
        viewer.search_push('n', 20);
        viewer.search_next(20);
        assert_eq!(viewer.current_file(), Some(1));
        let row = viewer.cursor();
        viewer.search_pop(20);
        assert_eq!(viewer.cursor(), row);
        assert_matches_equal_full_scan(&viewer, "pop after navigation");
        viewer.search_push('n', 20);
        viewer.search_commit();
        assert!(viewer.search_history.prefixes.is_empty());
        assert_eq!(viewer.active_search_query(), Some("fn"));
        viewer.search_cancel();
        assert!(viewer.active_search_matcher().is_none());
    }

    #[test]
    fn incremental_search_push_and_pop_match_full_scan_for_ascii_unicode_and_kelvin() {
        let diff = "\
diff --git a/src/search.rs b/src/search.rs
--- a/src/search.rs
+++ b/src/search.rs
@@ -1,8 +1,8 @@
 fn alpha_one() {
-    left_only_alpha();
+    right_alpha_beta();
 }
 fn unicode_cases() {
-    let kelvin = \"\u{212a}é_old\";
+    let kelvin = \"\u{212a}é_new\";
     let dotted = \"üİ_value\";
     let plain = \"café_latte\";
 }
";
        let patch = Arc::new(Patch::parse(diff.as_bytes()));
        for width in [120, 60] {
            let mut viewer = Viewer::new(Arc::clone(&patch), "main".to_owned(), "feat".to_owned());
            viewer.sync_layout(width);

            viewer.start_search();
            for ch in "alpha_beta_missing".chars() {
                viewer.search_push(ch, 20);
                assert_matches_equal_full_scan(&viewer, "ascii push");
            }
            assert!(viewer.active_search_matches().is_none());
            for _ in 0.."_missing".len() {
                viewer.search_pop(20);
                assert_matches_equal_full_scan(&viewer, "ascii pop from zero-match");
            }
            assert!(viewer.active_search_matches().is_some());

            for _ in 0.."alpha_beta".len() {
                viewer.search_pop(20);
                assert_matches_equal_full_scan(&viewer, "ascii pop to empty");
            }
            assert!(viewer.active_search_matches().is_none());
            viewer.search_pop(20);
            assert_eq!(viewer.active_search_query(), None);

            viewer.start_search();
            for ch in "left_only_alpha".chars() {
                viewer.search_push(ch, 20);
                assert_matches_equal_full_scan(&viewer, "left pane fallback push");
            }
            for _ in 0..5 {
                viewer.search_pop(20);
                assert_matches_equal_full_scan(&viewer, "left pane fallback pop");
            }

            viewer.start_search();
            viewer.search_push('k', 20);
            assert_matches_equal_full_scan(&viewer, "kelvin ascii prefix");
            viewer.search_push('é', 20);
            assert_matches_equal_full_scan(&viewer, "kelvin non-ascii transition");
            assert!(
                viewer.active_search_matches().is_some(),
                "ké must match U+212A + é after transitioning from ASCII prefix k"
            );
            viewer.search_pop(20);
            assert_matches_equal_full_scan(&viewer, "kelvin pop back to ascii");

            viewer.start_search();
            for ch in ['ü', 'i', '\u{0307}'] {
                viewer.search_push(ch, 20);
                assert_matches_equal_full_scan(&viewer, "combining dot above push");
            }
            assert!(viewer.active_search_matches().is_some());
            viewer.search_pop(20);
            assert_matches_equal_full_scan(&viewer, "combining dot above pop");
        }
    }

    #[test]
    fn incremental_search_resumes_after_truncation_and_clears_on_reload_or_layout_switch() {
        use std::fmt::Write as _;

        let mut content = String::new();
        for index in 0..(SEARCH_MATCHES_MAX + 50) {
            writeln!(content, "let item_head_{index} = 1;").unwrap();
        }
        for index in 0..20 {
            writeln!(content, "let item_tail_{index} = 2;").unwrap();
        }
        let mut patch = Patch::parse(b"");
        patch.push_untracked(FilePath::parse("src/many.rs").unwrap(), &content);
        let patch = Arc::new(patch);

        let mut viewer = Viewer::new(Arc::clone(&patch), "main".to_owned(), "feat".to_owned());
        viewer.sync_layout(120);
        viewer.start_search();

        for ch in "item_".chars() {
            viewer.search_push(ch, 20);
            assert_matches_equal_full_scan(&viewer, "truncated prefix push");
        }
        assert_eq!(
            viewer.active_search_matches().map(|m| m.count().get()),
            Some(SEARCH_MATCHES_MAX)
        );
        assert!(
            viewer
                .active_search_matches()
                .unwrap()
                .matches()
                .last()
                .unwrap()
                .row
                + 1
                < viewer.row_count(),
            "prefix scan should stop early at SEARCH_MATCHES_MAX"
        );

        for ch in "tail".chars() {
            viewer.search_push(ch, 20);
            assert_matches_equal_full_scan(&viewer, "resume after truncation push");
        }
        assert_eq!(
            viewer.active_search_matches().map(|m| m.count().get()),
            Some(20)
        );

        for _ in 0.."tail".len() {
            viewer.search_pop(20);
            assert_matches_equal_full_scan(&viewer, "pop back to truncated prefix");
        }
        assert_eq!(
            viewer.active_search_matches().map(|m| m.count().get()),
            Some(SEARCH_MATCHES_MAX)
        );

        viewer.sync_layout(60);
        assert!(viewer.search_history.prefixes.is_empty());
        assert_matches_equal_full_scan(&viewer, "after layout switch");
        viewer.search_pop(20);
        assert_matches_equal_full_scan(&viewer, "pop after layout switch");
        viewer.search_push('_', 20);
        assert_matches_equal_full_scan(&viewer, "push after layout switch");

        viewer.reload(Arc::clone(&patch), "main".to_owned(), "feat".to_owned());
        assert!(viewer.search_history.prefixes.is_empty());
        assert_matches_equal_full_scan(&viewer, "after reload");
        viewer.search_pop(20);
        assert_matches_equal_full_scan(&viewer, "pop after reload");

        viewer.start_search();
        for ch in "let item_head_".chars() {
            viewer.search_push(ch, 20);
            assert!(viewer.search_history.match_count <= SEARCH_HISTORY_MATCHES_MAX);
            assert_matches_equal_full_scan(&viewer, "bounded history push");
        }
        for _ in 0.."let item_head_".len() {
            viewer.search_pop(20);
            assert_matches_equal_full_scan(&viewer, "bounded history pop");
        }
        assert_eq!(viewer.active_search_query(), None);
        assert_eq!(viewer.search_history.match_count, 0);
    }

    #[test]
    fn comment_buffer_undo_restores_in_order_respects_bounds_and_preserves_snapshots() {
        let anchor_at = |line: u32| {
            CommentAnchor::new(
                FilePath::parse("src/lib.rs").unwrap(),
                LineRange::single(line),
                CommentSide::Right,
                ExcerptText::new(format!("line {line}")).unwrap(),
            )
        };

        let mut buf = CommentBuffer::new();
        assert!(!buf.can_undo());
        assert_eq!(buf.undo_delete(), Ok(None));

        let first = buf.add(anchor_at(1), "first").unwrap();
        let second = buf.add(anchor_at(2), "second").unwrap();
        let third = buf.add(anchor_at(3), "third").unwrap();
        let before_delete = buf.clone();
        assert!(buf.same_snapshot(&before_delete));

        assert!(buf.delete(second));
        assert!(buf.can_undo());
        assert!(!buf.same_snapshot(&before_delete));
        assert_eq!(buf.len(), 2);

        let restored = buf.undo_delete().unwrap();
        assert_eq!(restored, Some(second));
        assert!(!buf.can_undo());
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.comments()[0].id(), first);
        assert_eq!(buf.comments()[1].id(), second);
        assert_eq!(buf.comments()[1].anchor().lines(), LineRange::single(2));
        assert_eq!(buf.comments()[2].id(), third);

        let sent = buf.clone();
        let unsent = buf.add(anchor_at(4), "unsent").unwrap();
        assert!(buf.delete(unsent));
        assert!(buf.delete(first));
        buf.remove_sent(&sent);
        assert!(buf.is_empty());
        assert_eq!(buf.undo_delete(), Ok(Some(unsent)));
        assert_eq!(
            buf.undo_delete(),
            Ok(None),
            "a comment that was sent does not come back"
        );

        let mut capped = CommentBuffer::new();
        for index in 0..LOCAL_COMMENTS_MAX {
            let line = u32::try_from(index + 1).unwrap();
            capped
                .add(anchor_at(line), &format!("note {index}"))
                .unwrap();
        }
        let dropped = capped.comments()[0].id();
        assert!(capped.delete(dropped));
        capped.add(anchor_at(999), "replacement").unwrap();
        assert_eq!(capped.undo_delete(), Err(CommentError::BufferFull));
        assert!(capped.can_undo());
        assert_eq!(capped.len(), LOCAL_COMMENTS_MAX);

        let mut bounded = CommentBuffer::new();
        let mut deleted_ids = Vec::new();
        for index in 0..(LOCAL_COMMENT_UNDO_MAX + 5) {
            let line = u32::try_from(index + 1).unwrap();
            let id = bounded
                .add(anchor_at(line), &format!("item {index}"))
                .unwrap();
            assert!(bounded.delete(id));
            deleted_ids.push(id);
        }
        let mut restored_count = 0;
        while let Ok(Some(id)) = bounded.undo_delete() {
            assert_eq!(id, deleted_ids.pop().unwrap());
            restored_count += 1;
        }
        assert_eq!(restored_count, LOCAL_COMMENT_UNDO_MAX);
        assert!(!bounded.can_undo());
    }
}

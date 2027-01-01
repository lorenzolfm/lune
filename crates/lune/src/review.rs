use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io;
use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};
use std::sync::Arc;

use base64::Engine as _;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::highlight::{SyntaxRole, TokenSpan};
use lune_diff::layout::{ContextRef, LeftRow, Ribbon, RightRow, SplitLine, UnifiedRow};
use lune_diff::patch::{FilePath, PATCH_BYTES_MAX, Patch};
use lune_diff::ribbon::{
    GUTTER_COLS, RibbonCell, RibbonImage, RibbonPalette, rasterize_cells, rasterize_rgba,
};
use lune_diff::tree::TreeNode;
use lune_diff::viewer::{
    ActiveLayout, COMMENT_BATCH_BYTES_MAX, CommentBatch, CommentBuffer, CommentId, CommentSide,
    CommittedSearch, InlineComment, LINE_NUMBER_COLS, LOCAL_COMMENTS_MAX, SPLIT_HARD_MIN_WIDTH,
    SearchMatcher, SearchMatches, SelectionExcerpt, Viewer, ViewerFocus,
};
use lune_diff::words::ByteSpan;
use lune_domain::flows::GitOid;
use lune_domain::reviews::{DiffSide, FINDINGS_MAX, FindingId, ReviewFinding, ReviewReport};
use lune_protocol::diff::{ReadDiff, RelativePath};
use lune_protocol::moonlight::{ColorScheme, Contrast};
use lune_protocol::said::Said;
use luned::api::ReadDiffResponse;
use luned::flows::review_store::UpdateOutcome;
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::menu::{self, PaneKey};
use crate::moonlight;
use crate::review_findings::{
    COMMENT_RESTORED_NOTICE, CommentDialog, CommentOutcome, DraftEditor, DraftPurpose,
    EditorOutcome, FindingsUnavailableReason, LoadOutcome, LoadedFindings, LocalDraft,
    ReviewMutation, ReviewMutationErrorKind, ReviewMutationOp, ReviewMutationOrigin, ReviewSource,
    WORKTREE_COMMENTS_LIMIT_NOTICE, comment_buffer_full_notice, comment_deleted_notice,
    no_findings_picked_notice, nothing_picked_notice, sanitize_display, short_sha, tag_color,
    wrap_box_text,
};
use crate::sidebar::{self, ACCENT};
use crate::sweep;

pub const TAB: &str = "review";

pub const KITTY_BASE_ID: NonZeroU32 = NonZeroU32::new(4700).expect("kitty base id is non-zero");

const SIDEBAR_WIDTH_COLS: u16 = 28;
const SIDEBAR_PANE_COLS_MIN: u16 = 74;
const KITTY_CHUNK_BYTES: usize = 4096;

const _: () = assert!(PATCH_BYTES_MAX == lune_protocol::PATCH_BYTES_MAX);
const _: () = assert!(COMMENT_BATCH_BYTES_MAX == luned::ANSWER_BYTES_MAX);
const _: () = assert!(SIDEBAR_WIDTH_COLS < SIDEBAR_PANE_COLS_MIN);
const _: () = assert!(KITTY_CHUNK_BYTES > 0);
const _: () = assert!(KITTY_CHUNK_BYTES.is_multiple_of(4));

const DEL_BG: Color = moonlight::DELETED;
const DEL_EMPH_BG: Color = moonlight::DELETED_EMPHASIS;
const ADD_BG: Color = moonlight::ADDED;
const ADD_EMPH_BG: Color = moonlight::ADDED_EMPHASIS;
const CURSOR_BG: Color = moonlight::CURSOR;
const SELECT_BG: Color = moonlight::SELECTED;
const SEARCH_BG: Color = moonlight::FOUND;

const RIBBON_CELL_PALETTE: RibbonPalette =
    moonlight::ribbon_palette(ColorScheme::Dark, Contrast::Standard);

#[derive(Clone, Debug)]
pub struct LoadedDiff {
    base: Said,
    head: Said,
    head_oid: Option<GitOid>,
    patch: Arc<Patch>,
}

impl LoadedDiff {
    pub fn of_wire(raw: ReadDiffResponse) -> Result<LoadedDiff, String> {
        let diff = ReadDiff::of_api(raw)?;
        Ok(LoadedDiff::of_diff(&diff))
    }

    #[must_use]
    pub fn of_diff(diff: &ReadDiff) -> LoadedDiff {
        let mut patch = Patch::parse(diff.patch());
        patch.truncated |= diff.truncated();
        for file in diff.untracked() {
            if let Some(path) = FilePath::parse(file.path().as_str()) {
                patch.push_untracked(path, file.content());
            }
        }
        let head_oid = diff.head_oid().cloned();
        LoadedDiff {
            base: diff.base().clone(),
            head: diff.head().clone(),
            head_oid,
            patch: Arc::new(patch),
        }
    }

    #[must_use]
    pub fn base(&self) -> &Said {
        &self.base
    }

    #[must_use]
    pub fn head(&self) -> &Said {
        &self.head
    }

    #[must_use]
    pub fn head_oid(&self) -> Option<&GitOid> {
        self.head_oid.as_ref()
    }

    #[must_use]
    pub fn patch(&self) -> &Arc<Patch> {
        &self.patch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewCommand {
    NextFinding,
    PrevFinding,
    EditDraft,
    TogglePick,
    ActOnPicked,
    FileFollowUp,
    ReloadFindings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDiffCommand {
    Reload,
    AddComment,
    EditComment,
    BrowseComments,
    SendComments,
    UndoDeleteComment,
    NextHunk,
    PrevHunk,
    NextFile,
    PrevFile,
    ToggleLayout,
    ToggleFileTree,
    MarkFileViewed,
    ToggleSelect,
    Search,
    NextMatch,
    PrevMatch,
    ExplainSelection,
    AskSelection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewDiffContext {
    pub has_comments: bool,
    pub focus: ReviewDiffFocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDiffFocus {
    Unloaded,
    Tree,
    Diff {
        cursor: ReviewDiffCursor,
        has_excerpt: bool,
        has_search: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDiffCursor {
    Selecting,
    OnLine { has_comment: bool, can_undo: bool },
}

impl ReviewDiffContext {
    #[must_use]
    pub const fn fits(self, command: ReviewDiffCommand) -> bool {
        match (command, self.focus) {
            (ReviewDiffCommand::Reload, _)
            | (
                ReviewDiffCommand::ToggleFileTree | ReviewDiffCommand::MarkFileViewed,
                ReviewDiffFocus::Tree | ReviewDiffFocus::Diff { .. },
            )
            | (
                ReviewDiffCommand::AddComment
                | ReviewDiffCommand::NextHunk
                | ReviewDiffCommand::PrevHunk
                | ReviewDiffCommand::NextFile
                | ReviewDiffCommand::PrevFile
                | ReviewDiffCommand::ToggleLayout
                | ReviewDiffCommand::ToggleSelect
                | ReviewDiffCommand::Search,
                ReviewDiffFocus::Diff { .. },
            ) => true,
            (ReviewDiffCommand::BrowseComments, _)
            | (ReviewDiffCommand::SendComments, ReviewDiffFocus::Diff { .. }) => self.has_comments,
            (
                ReviewDiffCommand::NextMatch | ReviewDiffCommand::PrevMatch,
                ReviewDiffFocus::Diff { has_search, .. },
            ) => has_search,
            (
                ReviewDiffCommand::ExplainSelection | ReviewDiffCommand::AskSelection,
                ReviewDiffFocus::Diff { has_excerpt, .. },
            ) => has_excerpt,
            (
                ReviewDiffCommand::EditComment,
                ReviewDiffFocus::Diff {
                    cursor: ReviewDiffCursor::OnLine { has_comment, .. },
                    ..
                },
            ) => has_comment,
            (
                ReviewDiffCommand::UndoDeleteComment,
                ReviewDiffFocus::Diff {
                    cursor: ReviewDiffCursor::OnLine { can_undo, .. },
                    ..
                },
            ) => can_undo,
            (
                ReviewDiffCommand::EditComment | ReviewDiffCommand::UndoDeleteComment,
                ReviewDiffFocus::Diff {
                    cursor: ReviewDiffCursor::Selecting,
                    ..
                },
            )
            | (_, ReviewDiffFocus::Unloaded | ReviewDiffFocus::Tree) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewFindingsContext {
    #[default]
    None,
    SummaryOnly,
    Findings,
    OnFinding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewAction {
    None,
    Reload,
    Explain(SelectionExcerpt),
    Ask(SelectionExcerpt),
    Info(&'static str),
    Notice(String),
    MutateFindings(Box<ReviewMutation>),
    OpenFindings {
        selected: Option<FindingId>,
    },
    JumpToDiff {
        finding_id: FindingId,
        pr: lune_protocol::github::GitHubPullPage,
        head_sha: GitOid,
    },
    StartFix {
        pr: Option<lune_protocol::github::GitHubPullPage>,
        reviewed_head: GitOid,
        finding_ids: Vec<FindingId>,
    },
    PostComments {
        pr: Option<lune_protocol::github::GitHubPullPage>,
    },
    AckPull {
        pr: Option<lune_protocol::github::GitHubPullPage>,
    },
    EditFile {
        path: RelativePath,
        line: usize,
    },
    FileFollowUp {
        pr: Option<lune_protocol::github::GitHubPullPage>,
        source: ReviewSource,
        head_sha: GitOid,
        finding: Box<ReviewFinding>,
    },
    SendComments(CommentBatch),
    Jump(crate::dashboard::Jump),
    ResolveNeed(crate::dashboard::NeedTarget),
    ToggleAutomationPause(crate::dashboard::AutomationTarget),
    RunAutomationNow(crate::dashboard::AutomationTarget),
    InspectAutomation(crate::dashboard::AutomationTarget),
    Board(crate::flow_board::BoardAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RibbonRect {
    pub x: u16,
    pub y: u16,
    pub width: NonZeroU16,
    pub height: NonZeroU16,
}

impl RibbonRect {
    #[must_use]
    pub fn from_rect(rect: Rect) -> Option<RibbonRect> {
        Some(RibbonRect {
            x: rect.x,
            y: rect.y,
            width: NonZeroU16::new(rect.width)?,
            height: NonZeroU16::new(rect.height)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyCanvas {
    pub cell_px: (NonZeroU16, NonZeroU16),
    pub palette: RibbonPalette,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyTarget {
    pub canvas: KittyCanvas,
    pub image_id: NonZeroU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RibbonCacheKey {
    pub rect: RibbonRect,
    pub scroll: usize,
    pub revision: NonZeroU64,
    pub canvas: KittyCanvas,
}

#[derive(Clone, Debug)]
pub struct RibbonOverlay {
    pub image_id: NonZeroU32,
    pub rect: RibbonRect,
    pub key: RibbonCacheKey,
    pub image: Arc<RibbonImage>,
}

#[derive(Debug)]
struct DiffFailure(String);

impl DiffFailure {
    const BYTES_MAX: usize = 2048;

    fn new(raw: &str) -> Self {
        let truncated = raw.len() > Self::BYTES_MAX;
        let end = if truncated {
            raw.floor_char_boundary(Self::BYTES_MAX - '…'.len_utf8())
        } else {
            raw.len()
        };
        let mut text = raw[..end]
            .trim_matches(|ch: char| ch.is_whitespace() || ch.is_control())
            .to_owned();
        if text.is_empty() {
            text.push_str("Could not read changes");
        } else if truncated {
            text.push('…');
        }
        assert_ne!(text, "");
        assert!(text.len() <= Self::BYTES_MAX);
        Self(text)
    }
}

#[derive(Debug)]
enum PaneState {
    Loading,
    Failed {
        why: DiffFailure,
        revision: NonZeroU64,
    },
    Loaded {
        viewer: Box<Viewer>,
        revision: NonZeroU64,
        stale: Option<DiffFailure>,
    },
}

#[derive(Debug)]
struct LoadedFindingsState {
    loaded: LoadedFindings,
    selected_finding: Option<FindingId>,
    editor: Option<DraftEditor>,
}

#[derive(Debug)]
enum FindingsState {
    Unavailable(FindingsUnavailableReason),
    Absent,
    Loaded(Box<LoadedFindingsState>),
    Failed {
        source: ReviewSource,
        head_oid: GitOid,
        error: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindingAnchor {
    InDiff {
        diff_row: usize,
        start_in_diff: bool,
    },
    OffDiffInFile {
        diff_row: usize,
    },
    OffDiffUnattached,
}

impl FindingAnchor {
    const fn diff_row(self) -> Option<usize> {
        match self {
            FindingAnchor::InDiff { diff_row, .. } | FindingAnchor::OffDiffInFile { diff_row } => {
                Some(diff_row)
            }
            FindingAnchor::OffDiffUnattached => None,
        }
    }

    const fn is_out_of_diff(self) -> bool {
        match self {
            FindingAnchor::InDiff { start_in_diff, .. } => !start_in_diff,
            FindingAnchor::OffDiffInFile { .. } | FindingAnchor::OffDiffUnattached => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayRow {
    Diff(usize),
    CommentBox { box_index: usize, line_index: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoxContent {
    Finding(usize),
    LocalComment(usize),
}

#[derive(Clone, Debug)]
struct RenderedBox {
    content: BoxContent,
    out_of_diff: bool,
    body_lines: Vec<String>,
}

impl RenderedBox {
    fn height(&self) -> usize {
        self.body_lines.len().saturating_add(2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepDirection {
    Next,
    Prev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FindingAnchorCacheKey {
    diff_revision: NonZeroU64,
    active_layout: ActiveLayout,
    findings_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CommentAnchorCacheKey {
    diff_revision: NonZeroU64,
    active_layout: ActiveLayout,
    comments_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RibbonCellCacheKey {
    diff_revision: NonZeroU64,
    first_row: usize,
    span_rows: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DisplayCacheKey {
    diff_revision: NonZeroU64,
    active_layout: ActiveLayout,
    diff_width: u16,
    findings_revision: u64,
    comments_revision: u64,
}

#[derive(Clone, Debug, Default)]
struct DisplayPlan {
    rows: Vec<DisplayRow>,
    boxes: Vec<RenderedBox>,
    diff_to_display: Vec<usize>,
    finding_box_span: Vec<Option<(usize, usize)>>,
}

#[derive(Debug)]
pub struct ReviewPane {
    state: PaneState,
    head_oid: Option<GitOid>,
    findings: FindingsState,
    findings_revision: u64,
    local_comments: CommentBuffer,
    local_editor: Option<CommentDialog>,
    display_scroll: usize,
    last_area: Rect,
    tree_scroll: usize,
    cached_finding_anchors: Option<(FindingAnchorCacheKey, Vec<FindingAnchor>)>,
    cached_comment_anchors: Option<(CommentAnchorCacheKey, Vec<FindingAnchor>)>,
    cached_plan: Option<(DisplayCacheKey, DisplayPlan)>,
    cached_ribbon: Option<(RibbonCacheKey, Option<Arc<RibbonImage>>)>,
    cached_ribbon_cells: Option<(RibbonCellCacheKey, RibbonBatch)>,
}

impl ReviewPane {
    #[must_use]
    pub fn loading() -> ReviewPane {
        ReviewPane {
            state: PaneState::Loading,
            head_oid: None,
            findings: FindingsState::Unavailable(FindingsUnavailableReason::NoReviewYet),
            findings_revision: 0,
            local_comments: CommentBuffer::new(),
            local_editor: None,
            display_scroll: 0,
            last_area: Rect::default(),
            tree_scroll: 0,
            cached_finding_anchors: None,
            cached_comment_anchors: None,
            cached_plan: None,
            cached_ribbon: None,
            cached_ribbon_cells: None,
        }
    }

    #[must_use]
    pub fn local_comments(&self) -> &CommentBuffer {
        &self.local_comments
    }

    pub fn set_local_comments(&mut self, comments: CommentBuffer) {
        if !self.local_comments.same_snapshot(&comments) {
            if matches!(self.local_editor, Some(CommentDialog::Browse { .. })) {
                self.local_editor = None;
            }
            self.local_comments = comments;
            self.invalidate_local_comments();
        }
    }

    fn invalidate_findings(&mut self) {
        self.findings_revision = self.findings_revision.wrapping_add(1);
        self.cached_finding_anchors = None;
        self.cached_plan = None;
    }

    fn invalidate_local_comments(&mut self) {
        self.cached_comment_anchors = None;
        self.cached_plan = None;
    }

    fn invalidate_diff(&mut self) {
        self.cached_finding_anchors = None;
        self.cached_comment_anchors = None;
        self.cached_plan = None;
        self.cached_ribbon = None;
        self.cached_ribbon_cells = None;
    }

    #[must_use]
    pub fn head_oid(&self) -> Option<&GitOid> {
        self.head_oid.as_ref()
    }

    #[must_use]
    pub fn loaded(
        &mut self,
        response: Result<Arc<LoadedDiff>, String>,
        revision: NonZeroU64,
    ) -> bool {
        let current_revision = match &self.state {
            PaneState::Loading => None,
            PaneState::Failed { revision, .. } | PaneState::Loaded { revision, .. } => {
                Some(*revision)
            }
        };
        if current_revision.is_some_and(|current| revision < current) {
            return false;
        }
        match response.map_err(|why| DiffFailure::new(&why)) {
            Ok(diff) => {
                self.invalidate_diff();
                let head_changed = self.head_oid != diff.head_oid;
                self.head_oid.clone_from(&diff.head_oid);
                if head_changed {
                    let _ = self.clear_findings();
                }
                match &mut self.state {
                    PaneState::Loaded {
                        viewer,
                        revision: current_revision,
                        stale,
                    } => {
                        viewer.reload(
                            Arc::clone(&diff.patch),
                            diff.base.as_str().to_owned(),
                            diff.head.as_str().to_owned(),
                        );
                        *current_revision = revision;
                        *stale = None;
                    }
                    PaneState::Loading | PaneState::Failed { .. } => {
                        let viewer = Box::new(Viewer::new(
                            Arc::clone(&diff.patch),
                            diff.base.as_str().to_owned(),
                            diff.head.as_str().to_owned(),
                        ));
                        self.state = PaneState::Loaded {
                            viewer,
                            revision,
                            stale: None,
                        };
                    }
                }
                if !self.last_area.is_empty() {
                    let _ = self.sync_geometry(self.last_area);
                }
            }
            Err(why) => match &mut self.state {
                PaneState::Loaded {
                    revision: current_revision,
                    stale,
                    ..
                } => {
                    *current_revision = revision;
                    *stale = Some(why);
                }
                PaneState::Loading | PaneState::Failed { .. } => {
                    self.state = PaneState::Failed { why, revision };
                }
            },
        }
        true
    }

    #[must_use]
    pub fn needs_findings_sync(
        &self,
        source: &ReviewSource,
        expected_head: &GitOid,
        force: bool,
    ) -> bool {
        if let FindingsState::Loaded(state) = &self.findings
            && state.editor.is_some()
            && state.loaded.source == *source
            && state.loaded.report.head_sha() == expected_head
        {
            return false;
        }
        if !force {
            match &self.findings {
                FindingsState::Loaded(state)
                    if state.loaded.source == *source
                        && state.loaded.report.head_sha() == expected_head =>
                {
                    return false;
                }
                FindingsState::Failed {
                    source: cached_source,
                    head_oid,
                    ..
                } if cached_source == source && head_oid == expected_head => {
                    return false;
                }
                FindingsState::Unavailable(_)
                | FindingsState::Absent
                | FindingsState::Loaded(_)
                | FindingsState::Failed { .. } => {}
            }
        }
        true
    }

    #[must_use]
    pub fn apply_findings_sync(
        &mut self,
        source: ReviewSource,
        expected_head: GitOid,
        outcome: LoadOutcome,
        force: bool,
    ) -> bool {
        if !self.needs_findings_sync(&source, &expected_head, force) {
            return false;
        }
        self.apply_findings_outcome(source, expected_head, outcome)
    }

    pub fn apply_mutation_result(
        &mut self,
        mutation: &ReviewMutation,
        outcome: Result<UpdateOutcome, String>,
    ) -> (bool, Option<String>) {
        let matches_loaded = matches!(
            &self.findings,
            FindingsState::Loaded(state)
                if state.loaded.source == mutation.source
                    && *state.loaded.report.head_sha() == mutation.head_sha
        );
        if !matches_loaded {
            return (false, None);
        }
        match outcome {
            Ok(UpdateOutcome::Saved { report, pr_summary }) => {
                if let FindingsState::Loaded(state) = &mut self.findings {
                    state.loaded.report = report;
                    state.loaded.pr_summary = pr_summary;
                }
                self.invalidate_findings();
                if mutation.keep_visible && !self.last_area.is_empty() {
                    let (_, diff_area, _) = self.sync_geometry(self.last_area);
                    self.keep_display_visible(diff_area, None);
                }
                (true, None)
            }
            Ok(UpdateOutcome::Conflict {
                latest_report,
                latest_summary,
            }) => {
                let (editor_msg, notice_msg) = if mutation.source.is_remote() {
                    (
                        "review findings changed on the remote machine and were reloaded; press Ctrl+S again to apply your draft",
                        "review findings changed on the remote machine; reloaded latest findings",
                    )
                } else {
                    (
                        "review.json changed on disk and was reloaded; press Ctrl+S again to apply your draft",
                        "review.json changed on disk; reloaded latest findings",
                    )
                };
                if let FindingsState::Loaded(state) = &mut self.findings {
                    state.loaded.report = latest_report;
                    state.loaded.pr_summary = latest_summary;
                    if state
                        .selected_finding
                        .as_ref()
                        .is_some_and(|id| state.loaded.finding(id).is_none())
                    {
                        state.selected_finding = None;
                    }
                    if let Some(mut editor) = mutation.recovery_editor.clone()
                        && state.editor.is_none()
                    {
                        editor.error = Some(editor_msg.to_owned());
                        state.editor = Some(*editor);
                    }
                }
                self.invalidate_findings();
                if mutation.keep_visible && !self.last_area.is_empty() {
                    let (_, diff_area, _) = self.sync_geometry(self.last_area);
                    self.keep_display_visible(diff_area, None);
                }
                (true, Some(notice_msg.to_owned()))
            }
            Err(why) => {
                if let Some(mut editor) = mutation.recovery_editor.clone()
                    && let FindingsState::Loaded(state) = &mut self.findings
                    && state.editor.is_none()
                {
                    editor.error = Some(format!("save failed: {why}"));
                    state.editor = Some(*editor);
                }
                (true, Some(mutation.error_kind.format_notice(&why)))
            }
        }
    }

    pub fn apply_external_update(
        &mut self,
        source: &ReviewSource,
        report: &ReviewReport,
        pr_summary: Option<&String>,
    ) -> bool {
        let FindingsState::Loaded(state) = &mut self.findings else {
            return false;
        };
        if state.loaded.source != *source || state.loaded.report.head_sha() != report.head_sha() {
            return false;
        }
        if state.loaded.report == *report && state.loaded.pr_summary.as_ref() == pr_summary {
            return false;
        }
        state.loaded.report = report.clone();
        state.loaded.pr_summary = pr_summary.cloned();
        if state
            .selected_finding
            .as_ref()
            .is_some_and(|id| state.loaded.finding(id).is_none())
        {
            state.selected_finding = None;
        }
        self.invalidate_findings();
        true
    }

    #[must_use]
    pub fn set_findings_unavailable(&mut self, reason: FindingsUnavailableReason) -> bool {
        if let FindingsState::Loaded(state) = &self.findings
            && state.editor.is_some()
        {
            return false;
        }
        if matches!(&self.findings, FindingsState::Unavailable(current) if *current == reason) {
            return false;
        }
        self.findings = FindingsState::Unavailable(reason);
        self.display_scroll = 0;
        self.invalidate_findings();
        true
    }

    #[must_use]
    pub fn set_findings_loading_if_unloaded(&mut self) -> bool {
        if matches!(&self.findings, FindingsState::Loaded(_)) {
            return false;
        }
        self.set_findings_unavailable(FindingsUnavailableReason::Loading)
    }

    #[must_use]
    pub fn clear_findings(&mut self) -> bool {
        self.set_findings_unavailable(FindingsUnavailableReason::NoReviewYet)
    }

    fn apply_findings_outcome(
        &mut self,
        source: ReviewSource,
        head_oid: GitOid,
        outcome: LoadOutcome,
    ) -> bool {
        let prev = std::mem::replace(
            &mut self.findings,
            FindingsState::Unavailable(FindingsUnavailableReason::NoReviewYet),
        );
        match outcome {
            LoadOutcome::Absent => {
                let had = !matches!(
                    prev,
                    FindingsState::Unavailable(FindingsUnavailableReason::NoReviewYet)
                        | FindingsState::Absent
                );
                self.findings = FindingsState::Absent;
                self.display_scroll = 0;
                if had {
                    self.invalidate_findings();
                }
                had
            }
            LoadOutcome::Failed { error } => {
                self.findings = FindingsState::Failed {
                    source,
                    head_oid,
                    error,
                };
                self.invalidate_findings();
                true
            }
            LoadOutcome::Loaded(loaded) => {
                let (prev_selected, prev_editor) = match prev {
                    FindingsState::Loaded(state) => (state.selected_finding, state.editor),
                    FindingsState::Unavailable(_)
                    | FindingsState::Absent
                    | FindingsState::Failed { .. } => (None, None),
                };
                let selected_finding = prev_selected.filter(|id| loaded.finding(id).is_some());
                let editor_stale = match &prev_editor {
                    Some(editor) => editor
                        .finding_id()
                        .and_then(|id| loaded.finding(id))
                        .is_none_or(ReviewFinding::is_terminal),
                    None => false,
                };
                let editor = if editor_stale { None } else { prev_editor };
                self.findings = FindingsState::Loaded(Box::new(LoadedFindingsState {
                    loaded: *loaded,
                    selected_finding,
                    editor,
                }));
                self.invalidate_findings();
                true
            }
        }
    }

    pub fn jump_to_finding_id(&mut self, id: &FindingId) -> bool {
        let index = match &self.findings {
            FindingsState::Loaded(state) => state
                .loaded
                .report
                .findings()
                .iter()
                .position(|finding| finding.id() == id),
            _ => None,
        };
        let Some(index) = index else {
            return false;
        };
        let (_, body, _) = if self.last_area.is_empty() {
            (Rect::default(), Rect::new(0, 0, 80, 24), false)
        } else {
            self.sync_geometry(self.last_area)
        };
        self.jump_to_finding_index(index, body);
        true
    }

    #[must_use]
    pub fn findings_context(&self) -> ReviewFindingsContext {
        let FindingsState::Loaded(state) = &self.findings else {
            return ReviewFindingsContext::None;
        };
        if state.loaded.report.findings().is_empty() {
            return ReviewFindingsContext::SummaryOnly;
        }
        if self.current_finding_id().is_some() {
            ReviewFindingsContext::OnFinding
        } else {
            ReviewFindingsContext::Findings
        }
    }

    #[must_use]
    pub fn diff_context(&self) -> ReviewDiffContext {
        let focus = match &self.state {
            PaneState::Loading | PaneState::Failed { .. } => ReviewDiffFocus::Unloaded,
            PaneState::Loaded { viewer, .. } if viewer.is_tree_focused() => ReviewDiffFocus::Tree,
            PaneState::Loaded { viewer, .. } => ReviewDiffFocus::Diff {
                cursor: if viewer.is_selecting() {
                    ReviewDiffCursor::Selecting
                } else {
                    ReviewDiffCursor::OnLine {
                        has_comment: self.current_local_comment_id().is_some(),
                        can_undo: self.local_comments.can_undo(),
                    }
                },
                has_excerpt: viewer.selected_excerpt().is_some(),
                has_search: viewer.committed_search().is_some(),
            },
        };
        ReviewDiffContext {
            has_comments: !self.local_comments.is_empty(),
            focus,
        }
    }

    #[must_use]
    pub fn tab_label(&self) -> String {
        match &self.state {
            PaneState::Loaded { viewer, .. }
                if viewer.patch().added > 0 || viewer.patch().deleted > 0 =>
            {
                format!(
                    "{TAB} +{} -{}",
                    viewer.patch().added,
                    viewer.patch().deleted
                )
            }
            _ => TAB.to_owned(),
        }
    }

    #[must_use]
    pub fn is_loading(&self) -> bool {
        matches!(self.state, PaneState::Loading)
    }

    #[must_use]
    pub fn is_searching(&self) -> bool {
        matches!(
            &self.state,
            PaneState::Loaded { viewer, .. } if viewer.focus().is_search_editing()
        )
    }

    fn has_modal(&self) -> bool {
        self.local_editor.is_some()
            || matches!(
                &self.findings,
                FindingsState::Loaded(state) if state.editor.is_some()
            )
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        self.is_searching() || self.has_modal()
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if let Some(local) = &mut self.local_editor {
            return local.paste(text);
        }
        if let FindingsState::Loaded(state) = &mut self.findings
            && let Some(editor) = &mut state.editor
        {
            return editor.paste(text);
        }
        false
    }

    pub fn run_command(
        &mut self,
        command: ReviewCommand,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        if self.is_capturing_keys() {
            return ReviewAction::None;
        }
        let body = self.synced_body();
        match command {
            ReviewCommand::NextFinding => {
                self.step_finding(StepDirection::Next, body);
                ReviewAction::None
            }
            ReviewCommand::PrevFinding => {
                self.step_finding(StepDirection::Prev, body);
                ReviewAction::None
            }
            ReviewCommand::EditDraft => self.open_edit_for_current(),
            ReviewCommand::TogglePick => self.toggle_pick_for_current(),
            ReviewCommand::ActOnPicked => self.act_on_picked(shortcuts),
            ReviewCommand::FileFollowUp => self.file_followup_for_current(),
            ReviewCommand::ReloadFindings => ReviewAction::Reload,
        }
    }

    pub fn run_diff_command(
        &mut self,
        command: ReviewDiffCommand,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        if self.is_capturing_keys() {
            return ReviewAction::None;
        }
        let body = self.synced_body();
        self.diff_command(command, body, has_capacity, shortcuts)
    }

    fn synced_body(&mut self) -> Rect {
        if self.last_area.is_empty() {
            return Rect::default();
        }
        let (_, body, _) = self.sync_geometry(self.last_area);
        body
    }

    fn diff_command(
        &mut self,
        command: ReviewDiffCommand,
        body: Rect,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        let viewport = usize::from(body.height).max(1);
        match command {
            ReviewDiffCommand::Reload => return ReviewAction::Reload,
            ReviewDiffCommand::BrowseComments => {
                self.local_editor = CommentDialog::browse(&self.local_comments);
            }
            ReviewDiffCommand::AddComment => {
                if self.diff_viewer().is_some() {
                    return self.open_new_local_comment_editor(shortcuts);
                }
            }
            ReviewDiffCommand::SendComments => {
                if self.diff_viewer().is_some() {
                    return self.send_local_comments();
                }
            }
            ReviewDiffCommand::EditComment => {
                if self.diff_viewer().is_some_and(|it| !it.is_selecting()) {
                    let _ = self.open_edit_local_comment_at_cursor();
                }
            }
            ReviewDiffCommand::UndoDeleteComment => {
                if self.diff_viewer().is_some_and(|it| !it.is_selecting()) {
                    return self.undo_delete_local_comment(body, has_capacity);
                }
            }
            ReviewDiffCommand::ToggleFileTree => {
                if let PaneState::Loaded { viewer, .. } = &mut self.state {
                    viewer.toggle_sidebar();
                    self.resettle_geometry();
                }
            }
            ReviewDiffCommand::MarkFileViewed => {
                if let PaneState::Loaded { viewer, .. } = &mut self.state {
                    viewer.toggle_viewed();
                }
            }
            ReviewDiffCommand::NextHunk => {
                self.move_diff_cursor(body, |viewer| viewer.next_hunk(viewport));
            }
            ReviewDiffCommand::PrevHunk => {
                self.move_diff_cursor(body, |viewer| viewer.prev_hunk(viewport));
            }
            ReviewDiffCommand::NextFile => {
                self.move_diff_cursor(body, |viewer| viewer.next_file(viewport));
            }
            ReviewDiffCommand::PrevFile => {
                self.move_diff_cursor(body, |viewer| viewer.prev_file(viewport));
            }
            ReviewDiffCommand::ToggleLayout => {
                self.move_diff_cursor(body, |viewer| viewer.toggle_layout(body.width));
            }
            ReviewDiffCommand::NextMatch => {
                self.move_diff_cursor(body, |viewer| viewer.search_next(viewport));
            }
            ReviewDiffCommand::PrevMatch => {
                self.move_diff_cursor(body, |viewer| viewer.search_prev(viewport));
            }
            ReviewDiffCommand::ToggleSelect => {
                if let Some(viewer) = self.diff_viewer() {
                    viewer.toggle_select();
                }
            }
            ReviewDiffCommand::Search => {
                if let Some(viewer) = self.diff_viewer() {
                    viewer.start_search();
                }
            }
            ReviewDiffCommand::ExplainSelection => {
                let excerpt = self.diff_viewer().and_then(|it| it.selected_excerpt());
                return excerpt.map_or(ReviewAction::None, ReviewAction::Explain);
            }
            ReviewDiffCommand::AskSelection => {
                let excerpt = self.diff_viewer().and_then(|it| it.selected_excerpt());
                return excerpt.map_or(ReviewAction::None, ReviewAction::Ask);
            }
        }
        ReviewAction::None
    }

    fn diff_viewer(&mut self) -> Option<&mut Viewer> {
        match &mut self.state {
            PaneState::Loaded { viewer, .. } if !viewer.is_tree_focused() => Some(viewer),
            PaneState::Loaded { .. } | PaneState::Loading | PaneState::Failed { .. } => None,
        }
    }

    fn move_diff_cursor(&mut self, body: Rect, step: impl FnOnce(&mut Viewer)) {
        if let Some(viewer) = self.diff_viewer() {
            step(viewer);
            self.sync_selection_from_cursor(body);
        }
    }

    fn resettle_geometry(&mut self) {
        if self.last_area.is_empty() {
            return;
        }
        let body = self.synced_body();
        self.keep_display_visible(body, None);
    }

    #[cfg(test)]
    pub fn key(&mut self, key: &KeyEvent) -> ReviewAction {
        self.key_with_capacity(key, true, SingleKeyShortcuts::Enabled)
    }

    pub fn key_with_capacity(
        &mut self,
        key: &KeyEvent,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        if key.kind == KeyEventKind::Release {
            return ReviewAction::None;
        }
        let (_, body, can_show_tree) = if self.last_area.is_empty() {
            (Rect::default(), Rect::default(), false)
        } else {
            self.sync_geometry(self.last_area)
        };
        if self.has_modal() {
            return self.modal_key(key, body, has_capacity, shortcuts);
        }
        if self.is_searching() {
            return self.search_key(key, body);
        }
        let pane_key = PaneKey::of(key, shortcuts);
        if pane_key == PaneKey::Shortcut('r') {
            return self.diff_command(ReviewDiffCommand::Reload, body, has_capacity, shortcuts);
        }
        let viewport = usize::from(body.height).max(1);
        let half_page = viewport.div_ceil(2);

        if pane_key == PaneKey::Shortcut('C') {
            return self.diff_command(
                ReviewDiffCommand::BrowseComments,
                body,
                has_capacity,
                shortcuts,
            );
        }
        let in_diff = matches!(
            &self.state,
            PaneState::Loaded { viewer, .. } if !viewer.is_tree_focused() && !viewer.is_selecting()
        );
        if in_diff {
            match pane_key {
                PaneKey::Shortcut('F') => {
                    return ReviewAction::OpenFindings {
                        selected: self.current_finding_id(),
                    };
                }
                PaneKey::Shortcut(')') => {
                    self.step_finding(StepDirection::Next, body);
                    return ReviewAction::None;
                }
                PaneKey::Shortcut('(') => {
                    self.step_finding(StepDirection::Prev, body);
                    return ReviewAction::None;
                }
                PaneKey::Shortcut('i') => {
                    if self.current_finding_id().is_some() {
                        return self.open_edit_for_current();
                    }
                    if self.open_edit_local_comment_at_cursor() {
                        return ReviewAction::None;
                    }
                    return self.open_edit_for_current();
                }
                PaneKey::Bare(KeyCode::Delete | KeyCode::Backspace) | PaneKey::Shortcut('d')
                    if key.kind == KeyEventKind::Press =>
                {
                    return self.delete_local_comment_at_cursor(body, shortcuts);
                }
                PaneKey::Shortcut('u') if key.kind == KeyEventKind::Press => {
                    return self.diff_command(
                        ReviewDiffCommand::UndoDeleteComment,
                        body,
                        has_capacity,
                        shortcuts,
                    );
                }
                PaneKey::Shortcut('x') => {
                    return self.toggle_pick_for_current();
                }
                PaneKey::Shortcut('a') => {
                    return self.act_on_picked(shortcuts);
                }
                _ => {}
            }
        }

        let can_comment = matches!(
            &self.state,
            PaneState::Loaded { viewer, .. } if !viewer.is_tree_focused()
        );
        if can_comment {
            match pane_key {
                PaneKey::Shortcut('c') => {
                    return self.diff_command(
                        ReviewDiffCommand::AddComment,
                        body,
                        has_capacity,
                        shortcuts,
                    );
                }
                PaneKey::Shortcut('S') if key.kind == KeyEventKind::Press => {
                    return self.diff_command(
                        ReviewDiffCommand::SendComments,
                        body,
                        has_capacity,
                        shortcuts,
                    );
                }
                _ => {}
            }
        }

        let PaneState::Loaded { viewer, .. } = &mut self.state else {
            return ReviewAction::None;
        };
        let diff_focused = match viewer.focus() {
            ViewerFocus::Tree => false,
            ViewerFocus::Diff { .. } => true,
            ViewerFocus::SearchEditing { .. } => {
                unreachable!("search editing is handled before mode dispatch")
            }
        };
        let mut geometry_changed = false;
        let mut cursor_moved = false;
        match pane_key {
            PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => {
                viewer.move_down(1, viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => {
                viewer.move_up(1, viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Ctrl('d') => {
                viewer.move_down(half_page, viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Ctrl('u') => {
                viewer.move_up(half_page, viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Bare(KeyCode::PageDown) => {
                viewer.move_down(viewport, viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Bare(KeyCode::PageUp) => {
                viewer.move_up(viewport, viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Bare(KeyCode::Home) | PaneKey::Shortcut('g') => {
                viewer.top(viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Bare(KeyCode::End) | PaneKey::Shortcut('G') => {
                viewer.bottom(viewport);
                cursor_moved = diff_focused;
            }
            PaneKey::Shortcut('f') => {
                return self.diff_command(
                    ReviewDiffCommand::ToggleFileTree,
                    body,
                    has_capacity,
                    shortcuts,
                );
            }
            PaneKey::Bare(KeyCode::Tab) => {
                viewer.toggle_focus(can_show_tree);
                geometry_changed = true;
            }
            PaneKey::Shortcut('m') => {
                return self.diff_command(
                    ReviewDiffCommand::MarkFileViewed,
                    body,
                    has_capacity,
                    shortcuts,
                );
            }
            _ => {
                if diff_focused {
                    match pane_key {
                        PaneKey::Shortcut(']') => {
                            return self.diff_command(
                                ReviewDiffCommand::NextHunk,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('[') => {
                            return self.diff_command(
                                ReviewDiffCommand::PrevHunk,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('}') => {
                            return self.diff_command(
                                ReviewDiffCommand::NextFile,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('{') => {
                            return self.diff_command(
                                ReviewDiffCommand::PrevFile,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('s') => {
                            return self.diff_command(
                                ReviewDiffCommand::ToggleLayout,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('v') => {
                            return self.diff_command(
                                ReviewDiffCommand::ToggleSelect,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('/') => {
                            return self.diff_command(
                                ReviewDiffCommand::Search,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('n') => {
                            return self.diff_command(
                                ReviewDiffCommand::NextMatch,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('N') => {
                            return self.diff_command(
                                ReviewDiffCommand::PrevMatch,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Bare(KeyCode::Esc) => {
                            if viewer.is_selecting() {
                                viewer.clear_select();
                            } else if viewer.committed_search().is_some() {
                                viewer.search_cancel();
                            } else if let FindingsState::Loaded(state) = &mut self.findings {
                                state.selected_finding = None;
                            }
                        }
                        PaneKey::Shortcut('e') => {
                            return self.diff_command(
                                ReviewDiffCommand::ExplainSelection,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        PaneKey::Shortcut('?') => {
                            return self.diff_command(
                                ReviewDiffCommand::AskSelection,
                                body,
                                has_capacity,
                                shortcuts,
                            );
                        }
                        _ => {}
                    }
                } else {
                    match pane_key {
                        PaneKey::Bare(KeyCode::Enter) => {
                            viewer.activate_tree_entry(viewport);
                            cursor_moved = true;
                        }
                        PaneKey::Bare(KeyCode::Esc) => viewer.unfocus_sidebar(),
                        _ => {}
                    }
                }
            }
        }
        if geometry_changed {
            self.resettle_geometry();
        }
        if cursor_moved {
            self.sync_selection_from_cursor(body);
        }
        ReviewAction::None
    }

    fn modal_key(
        &mut self,
        key: &KeyEvent,
        body: Rect,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        if let Some(local) = &mut self.local_editor {
            return match local.key(key, &mut self.local_comments, has_capacity, shortcuts) {
                CommentOutcome::Continue => ReviewAction::None,
                CommentOutcome::Cancel => {
                    self.local_editor = None;
                    ReviewAction::None
                }
                CommentOutcome::Changed => {
                    self.local_editor = None;
                    self.invalidate_local_comments();
                    if !body.is_empty() {
                        self.keep_display_visible(body, None);
                    }
                    ReviewAction::None
                }
                CommentOutcome::Deleted => {
                    self.local_editor = None;
                    self.invalidate_local_comments();
                    if !body.is_empty() {
                        self.keep_display_visible(body, None);
                    }
                    ReviewAction::Info(comment_deleted_notice(shortcuts))
                }
                CommentOutcome::Restored => {
                    self.invalidate_local_comments();
                    if !body.is_empty() {
                        self.keep_display_visible(body, None);
                    }
                    ReviewAction::Info(COMMENT_RESTORED_NOTICE)
                }
                CommentOutcome::Notice(message) => ReviewAction::Notice(message),
            };
        }
        let mut editor = {
            let FindingsState::Loaded(state) = &mut self.findings else {
                return ReviewAction::None;
            };
            let Some(editor) = state.editor.take() else {
                return ReviewAction::None;
            };
            editor
        };
        match editor.key(key) {
            EditorOutcome::Continue => {
                if let FindingsState::Loaded(state) = &mut self.findings {
                    state.editor = Some(editor);
                }
                ReviewAction::None
            }
            EditorOutcome::Cancel => ReviewAction::None,
            EditorOutcome::Save(draft) => {
                let Some(finding_id) = editor.finding_id().cloned() else {
                    return ReviewAction::None;
                };
                let FindingsState::Loaded(state) = &self.findings else {
                    return ReviewAction::None;
                };
                let op = match editor.purpose {
                    DraftPurpose::Edit { .. } => ReviewMutationOp::EditFindingDraft {
                        id: finding_id,
                        draft,
                    },
                    DraftPurpose::PickWithDraft => ReviewMutationOp::PickFindingWithDraft {
                        id: finding_id,
                        draft,
                    },
                };
                ReviewAction::MutateFindings(Box::new(ReviewMutation {
                    origin: ReviewMutationOrigin::ReviewPane,
                    source: state.loaded.source.clone(),
                    head_sha: state.loaded.report.head_sha().clone(),
                    expected_revision: state.loaded.report.revision(),
                    op,
                    error_kind: ReviewMutationErrorKind::ReviewSave,
                    recovery_editor: Some(Box::new(editor)),
                    keep_visible: true,
                }))
            }
        }
    }

    fn toggle_pick_for_current(&mut self) -> ReviewAction {
        let Some(id) = self.current_finding_id() else {
            return ReviewAction::None;
        };
        let FindingsState::Loaded(state) = &mut self.findings else {
            return ReviewAction::None;
        };
        state.selected_finding = Some(id.clone());
        let Some(finding) = state.loaded.finding(&id) else {
            return ReviewAction::None;
        };
        if finding.is_posted() {
            return ReviewAction::Notice(format!(
                "finding {} is already posted to GitHub",
                finding.id()
            ));
        }
        if finding.is_fixed() {
            return ReviewAction::Notice(format!("finding {} is already fixed", finding.id()));
        }
        if let Some(url) = finding.issue_url() {
            return ReviewAction::Notice(format!(
                "finding {} is already filed as {}",
                finding.id(),
                url.issue_number()
            ));
        }
        if finding.needs_draft_to_pick(state.loaded.report.mode()) {
            state.editor = Some(DraftEditor::pick_with_draft(finding));
            return ReviewAction::None;
        }
        ReviewAction::MutateFindings(Box::new(ReviewMutation {
            origin: ReviewMutationOrigin::ReviewPane,
            source: state.loaded.source.clone(),
            head_sha: state.loaded.report.head_sha().clone(),
            expected_revision: state.loaded.report.revision(),
            op: ReviewMutationOp::ToggleFindingPicked { id },
            error_kind: ReviewMutationErrorKind::ReviewSave,
            recovery_editor: None,
            keep_visible: false,
        }))
    }

    fn act_on_picked(&self, shortcuts: SingleKeyShortcuts) -> ReviewAction {
        let FindingsState::Loaded(state) = &self.findings else {
            return ReviewAction::None;
        };
        let picked_ids: Vec<FindingId> = state
            .loaded
            .report
            .picked_findings()
            .map(|finding| finding.id().clone())
            .collect();
        if state.loaded.report.mode().is_own_pr() {
            if picked_ids.is_empty() {
                return ReviewAction::Notice(no_findings_picked_notice(shortcuts));
            }
            return ReviewAction::StartFix {
                pr: None,
                reviewed_head: state.loaded.report.head_sha().clone(),
                finding_ids: picked_ids,
            };
        }
        let picked_replies = state.loaded.report.postable_replies().count();
        if !picked_ids.is_empty() || picked_replies > 0 {
            ReviewAction::PostComments { pr: None }
        } else if state
            .loaded
            .report
            .draft_ack()
            .is_some_and(|ack| !ack.is_posted())
        {
            ReviewAction::AckPull { pr: None }
        } else {
            ReviewAction::Notice(nothing_picked_notice(shortcuts))
        }
    }

    fn open_edit_for_current(&mut self) -> ReviewAction {
        let Some(id) = self.current_finding_id() else {
            return ReviewAction::None;
        };
        let FindingsState::Loaded(state) = &mut self.findings else {
            return ReviewAction::None;
        };
        state.selected_finding = Some(id.clone());
        let mode = state.loaded.report.mode();
        let Some(finding) = state.loaded.finding(&id) else {
            return ReviewAction::None;
        };
        if finding.is_posted() {
            return ReviewAction::Notice("review: posted findings cannot be edited".to_owned());
        }
        if finding.is_fixed() {
            return ReviewAction::Notice("review: fixed findings cannot be edited".to_owned());
        }
        if finding.is_filed() {
            return ReviewAction::Notice("review: filed findings cannot be edited".to_owned());
        }
        state.editor = Some(DraftEditor::edit(finding, mode));
        ReviewAction::None
    }

    fn file_followup_for_current(&mut self) -> ReviewAction {
        let Some(id) = self.current_finding_id() else {
            return ReviewAction::Notice(
                "Select a follow-up finding to file as a GitHub issue".to_owned(),
            );
        };
        let FindingsState::Loaded(state) = &mut self.findings else {
            return ReviewAction::None;
        };
        state.selected_finding = Some(id.clone());
        let finding = match state.loaded.report.check_finding_fileable(&id) {
            Ok(finding) => finding.clone(),
            Err(lune_domain::reviews::FollowUpBlocked::NotFound) => return ReviewAction::None,
            Err(blocked) => return ReviewAction::Notice(blocked.message(&id)),
        };
        ReviewAction::FileFollowUp {
            pr: None,
            source: state.loaded.source.clone(),
            head_sha: state.loaded.report.head_sha().clone(),
            finding: Box::new(finding),
        }
    }

    fn open_new_local_comment_editor(&mut self, shortcuts: SingleKeyShortcuts) -> ReviewAction {
        if self.local_comments.len() >= LOCAL_COMMENTS_MAX {
            return ReviewAction::Notice(comment_buffer_full_notice(shortcuts));
        }
        let PaneState::Loaded { viewer, .. } = &mut self.state else {
            return ReviewAction::None;
        };
        let Some(anchor) = viewer.selected_comment_anchor() else {
            return ReviewAction::Notice("select a diff line to add a comment".to_owned());
        };
        viewer.clear_select();
        self.local_editor = Some(CommentDialog::draft(LocalDraft::Create(anchor)));
        ReviewAction::None
    }

    fn current_local_comment_id(&self) -> Option<CommentId> {
        let PaneState::Loaded { viewer, .. } = &self.state else {
            return None;
        };
        if self.local_comments.is_empty() {
            return None;
        }
        let cursor = viewer.cursor();
        let anchors = self.current_local_anchors(viewer);
        for (idx, anchor) in anchors.iter().enumerate() {
            if anchor.diff_row() == Some(cursor) {
                return self
                    .local_comments
                    .comments()
                    .get(idx)
                    .map(InlineComment::id);
            }
        }
        None
    }

    fn current_local_anchors(&self, viewer: &Viewer) -> Cow<'_, [FindingAnchor]> {
        if self.local_comments.is_empty() {
            return Cow::Borrowed(&[]);
        }
        if let PaneState::Loaded { revision, .. } = &self.state {
            let key = CommentAnchorCacheKey {
                diff_revision: *revision,
                active_layout: viewer.active_layout(),
                comments_revision: self.local_comments.revision(),
            };
            if let Some((cached_key, anchors)) = &self.cached_comment_anchors
                && *cached_key == key
            {
                return Cow::Borrowed(anchors.as_slice());
            }
        }
        Cow::Owned(anchor_local_comments(
            viewer,
            self.local_comments.comments(),
        ))
    }

    fn open_edit_local_comment_at_cursor(&mut self) -> bool {
        let Some(id) = self.current_local_comment_id() else {
            return false;
        };
        let Some(comment) = self.local_comments.get(id) else {
            return false;
        };
        self.local_editor = Some(CommentDialog::draft(LocalDraft::Edit(comment.clone())));
        true
    }

    fn delete_local_comment_at_cursor(
        &mut self,
        body: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> ReviewAction {
        let Some(id) = self.current_local_comment_id() else {
            return ReviewAction::None;
        };
        if !self.local_comments.delete(id) {
            return ReviewAction::None;
        }
        self.invalidate_local_comments();
        if !body.is_empty() {
            self.keep_display_visible(body, None);
        }
        ReviewAction::Info(comment_deleted_notice(shortcuts))
    }

    fn undo_delete_local_comment(&mut self, body: Rect, has_capacity: bool) -> ReviewAction {
        if !self.local_comments.can_undo() {
            return ReviewAction::None;
        }
        if self.local_comments.is_empty() && !has_capacity {
            return ReviewAction::Notice(WORKTREE_COMMENTS_LIMIT_NOTICE.to_owned());
        }
        match self.local_comments.undo_delete() {
            Ok(Some(_)) => {
                self.invalidate_local_comments();
                if !body.is_empty() {
                    self.keep_display_visible(body, None);
                }
                ReviewAction::Info(COMMENT_RESTORED_NOTICE)
            }
            Ok(None) => ReviewAction::None,
            Err(err) => ReviewAction::Notice(err.to_string()),
        }
    }

    fn send_local_comments(&self) -> ReviewAction {
        match self.local_comments.format_batch(luned::ANSWER_BYTES_MAX) {
            Ok(batch) => ReviewAction::SendComments(batch),
            Err(err) => ReviewAction::Notice(err.to_string()),
        }
    }

    fn ensure_display_plan(&mut self, diff_width: u16) -> Option<&DisplayPlan> {
        let PaneState::Loaded {
            viewer, revision, ..
        } = &self.state
        else {
            return None;
        };
        let loaded = match &self.findings {
            FindingsState::Loaded(state) => Some(&state.loaded),
            _ => None,
        };
        if loaded.is_none() && self.local_comments.is_empty() {
            return None;
        }
        let diff_revision = *revision;
        let active_layout = viewer.active_layout();
        let key = DisplayCacheKey {
            diff_revision,
            active_layout,
            diff_width,
            findings_revision: self.findings_revision,
            comments_revision: self.local_comments.revision(),
        };
        let hit = self
            .cached_plan
            .as_ref()
            .is_some_and(|(cached_key, _)| *cached_key == key);
        if !hit {
            let findings = loaded.map_or(&[][..], |it| it.report.findings());
            let finding_anchors = if findings.is_empty() {
                &[][..]
            } else {
                let anchor_key = FindingAnchorCacheKey {
                    diff_revision,
                    active_layout,
                    findings_revision: self.findings_revision,
                };
                let anchor_hit = self
                    .cached_finding_anchors
                    .as_ref()
                    .is_some_and(|(cached_key, _)| *cached_key == anchor_key);
                if !anchor_hit {
                    let anchors = anchor_findings(viewer, findings);
                    self.cached_finding_anchors = Some((anchor_key, anchors));
                }
                self.cached_finding_anchors
                    .as_ref()
                    .map_or(&[][..], |(_, anchors)| anchors.as_slice())
            };
            let comment_anchors = if self.local_comments.is_empty() {
                &[][..]
            } else {
                let comment_key = CommentAnchorCacheKey {
                    diff_revision,
                    active_layout,
                    comments_revision: self.local_comments.revision(),
                };
                let comment_hit = self
                    .cached_comment_anchors
                    .as_ref()
                    .is_some_and(|(cached_key, _)| *cached_key == comment_key);
                if !comment_hit {
                    let anchors = anchor_local_comments(viewer, self.local_comments.comments());
                    self.cached_comment_anchors = Some((comment_key, anchors));
                }
                self.cached_comment_anchors
                    .as_ref()
                    .map_or(&[][..], |(_, anchors)| anchors.as_slice())
            };
            let plan = build_display_plan(
                viewer,
                loaded,
                &self.local_comments,
                finding_anchors,
                comment_anchors,
                diff_width,
            );
            self.cached_plan = Some((key, plan));
        }
        self.cached_plan.as_ref().map(|(_, plan)| plan)
    }

    fn current_anchors(
        &self,
        viewer: &Viewer,
        loaded: &LoadedFindings,
    ) -> Cow<'_, [FindingAnchor]> {
        if loaded.report.findings().is_empty() {
            return Cow::Borrowed(&[]);
        }
        if let PaneState::Loaded { revision, .. } = &self.state {
            let key = FindingAnchorCacheKey {
                diff_revision: *revision,
                active_layout: viewer.active_layout(),
                findings_revision: self.findings_revision,
            };
            if let Some((cached_key, anchors)) = &self.cached_finding_anchors
                && *cached_key == key
            {
                return Cow::Borrowed(anchors.as_slice());
            }
        }
        Cow::Owned(anchor_findings(viewer, loaded.report.findings()))
    }

    fn current_finding_id(&self) -> Option<FindingId> {
        let FindingsState::Loaded(state) = &self.findings else {
            return None;
        };
        if let Some(id) = &state.selected_finding
            && state.loaded.finding(id).is_some()
        {
            return Some(id.clone());
        }
        let PaneState::Loaded { viewer, .. } = &self.state else {
            return None;
        };
        let anchors = self.current_anchors(viewer, &state.loaded);
        let cursor = viewer.cursor();
        for (idx, anchor) in anchors.iter().enumerate() {
            if anchor.diff_row() == Some(cursor)
                && shows_inline_box(&state.loaded.report.findings()[idx])
            {
                return Some(state.loaded.report.findings()[idx].id().clone());
            }
        }
        None
    }

    fn finding_navigation_order(&self) -> Vec<usize> {
        let FindingsState::Loaded(state) = &self.findings else {
            return Vec::new();
        };
        let mut indices: Vec<usize> = (0..state.loaded.report.findings().len()).collect();
        let PaneState::Loaded { viewer, .. } = &self.state else {
            return indices;
        };
        let anchors = self.current_anchors(viewer, &state.loaded);
        indices.sort_by_key(|&idx| {
            let key_row = match anchors[idx] {
                FindingAnchor::OffDiffUnattached => (0usize, 0usize),
                FindingAnchor::InDiff { diff_row, .. }
                | FindingAnchor::OffDiffInFile { diff_row } => (1usize, diff_row),
            };
            (key_row, idx)
        });
        indices
    }

    fn step_finding(&mut self, direction: StepDirection, body: Rect) {
        let order = self.finding_navigation_order();
        if order.is_empty() {
            return;
        }
        let current_id = self.current_finding_id();
        let FindingsState::Loaded(state) = &self.findings else {
            return;
        };
        let current_pos = current_id.as_ref().and_then(|id| {
            order
                .iter()
                .position(|&idx| state.loaded.report.findings()[idx].id() == id)
        });
        let next_pos = match (current_pos, direction) {
            (Some(pos), StepDirection::Next) => (pos + 1) % order.len(),
            (Some(0) | None, StepDirection::Prev) => order.len() - 1,
            (Some(pos), StepDirection::Prev) => pos - 1,
            (None, StepDirection::Next) => 0,
        };
        self.jump_to_finding_index(order[next_pos], body);
    }

    fn jump_to_finding_index(&mut self, finding_index: usize, body: Rect) {
        let (finding_id, anchor_row) = {
            let FindingsState::Loaded(state) = &self.findings else {
                return;
            };
            let Some(finding) = state.loaded.report.findings().get(finding_index) else {
                return;
            };
            let anchor_row = match &self.state {
                PaneState::Loaded { viewer, .. } => {
                    let anchors = self.current_anchors(viewer, &state.loaded);
                    anchors[finding_index].diff_row()
                }
                PaneState::Loading | PaneState::Failed { .. } => None,
            };
            (finding.id().clone(), anchor_row)
        };
        if let FindingsState::Loaded(state) = &mut self.findings {
            state.selected_finding = Some(finding_id);
        }
        let viewport = usize::from(body.height).max(1);
        if let PaneState::Loaded { viewer, .. } = &mut self.state {
            viewer.unfocus_sidebar();
            if let Some(diff_row) = anchor_row {
                viewer.jump_to_row(diff_row, viewport);
            }
        }
        self.keep_display_visible(body, Some(finding_index));
    }

    fn sync_selection_from_cursor(&mut self, body: Rect) {
        let next = match (&self.state, &self.findings) {
            (PaneState::Loaded { viewer, .. }, FindingsState::Loaded(state)) => {
                let anchors = self.current_anchors(viewer, &state.loaded);
                let cursor = viewer.cursor();
                let keep = state.selected_finding.as_ref().and_then(|id| {
                    state
                        .loaded
                        .report
                        .findings()
                        .iter()
                        .position(|f| f.id() == id)
                        .filter(|&idx| anchors[idx].diff_row() == Some(cursor))
                        .map(|_| id.clone())
                });
                keep.or_else(|| {
                    anchors
                        .iter()
                        .enumerate()
                        .find(|(idx, anchor)| {
                            anchor.diff_row() == Some(cursor)
                                && shows_inline_box(&state.loaded.report.findings()[*idx])
                        })
                        .map(|(idx, _)| state.loaded.report.findings()[idx].id().clone())
                })
            }
            _ => None,
        };
        if let FindingsState::Loaded(state) = &mut self.findings {
            state.selected_finding = next;
        }
        self.keep_display_visible(body, None);
    }

    fn keep_display_visible(&mut self, body: Rect, focus_finding: Option<usize>) {
        let (cursor, viewer_scroll) = match &self.state {
            PaneState::Loaded { viewer, .. } => (viewer.cursor(), viewer.scroll()),
            PaneState::Loading | PaneState::Failed { .. } => return,
        };
        if !matches!(self.findings, FindingsState::Loaded(_)) && self.local_comments.is_empty() {
            self.display_scroll = viewer_scroll;
            return;
        }
        let viewport = usize::from(body.height).max(1);
        if self.ensure_display_plan(body.width).is_none() {
            self.display_scroll = viewer_scroll;
            return;
        }
        let Some((_, plan)) = &self.cached_plan else {
            self.display_scroll = viewer_scroll;
            return;
        };
        if plan.boxes.is_empty() {
            self.display_scroll = viewer_scroll;
            return;
        }
        let comment_anchors = self
            .cached_comment_anchors
            .as_ref()
            .map_or(&[][..], |(_, anchors)| anchors.as_slice());
        let (focus_start, focus_end) = if let Some(idx) = focus_finding
            && let Some((box_start, box_end)) = plan.finding_box_span.get(idx).copied().flatten()
        {
            let diff_start = plan
                .diff_to_display
                .get(cursor)
                .copied()
                .map_or(box_start, |d| d.min(box_start));
            (diff_start, box_end.saturating_sub(1).max(diff_start))
        } else if let Some(&disp) = plan.diff_to_display.get(cursor) {
            let end = if comment_anchors
                .iter()
                .any(|anchor| anchor.diff_row() == Some(cursor))
            {
                plan.diff_to_display
                    .get(cursor + 1)
                    .copied()
                    .unwrap_or(plan.rows.len())
                    .saturating_sub(1)
            } else {
                disp
            };
            (disp, end)
        } else {
            (0, 0)
        };
        let scroll_max = plan.rows.len().saturating_sub(viewport);
        if focus_start < self.display_scroll {
            self.display_scroll = focus_start;
        } else if focus_end >= self.display_scroll + viewport {
            let want = focus_end + 1 - viewport;
            self.display_scroll = want.min(focus_start);
        }
        self.display_scroll = self.display_scroll.min(scroll_max);
    }

    fn focused_display_row(&self, viewer: &Viewer) -> usize {
        let boxed = self
            .cached_plan
            .as_ref()
            .filter(|(_, plan)| !plan.boxes.is_empty())
            .and_then(|(_, plan)| plan.diff_to_display.get(viewer.cursor()));
        match boxed {
            Some(row) => row.saturating_sub(self.display_scroll),
            None => viewer.cursor().saturating_sub(viewer.scroll()),
        }
    }

    fn search_key(&mut self, key: &KeyEvent, body: Rect) -> ReviewAction {
        let viewport = usize::from(body.height).max(1);
        let PaneState::Loaded { viewer, .. } = &mut self.state else {
            return ReviewAction::None;
        };
        let bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match key.code {
            KeyCode::Esc => viewer.search_cancel(),
            KeyCode::Enter => viewer.search_commit(),
            KeyCode::Backspace => viewer.search_pop(viewport),
            KeyCode::Char(ch) if bare => viewer.search_push(ch, viewport),
            _ => {}
        }
        self.sync_selection_from_cursor(body);
        ReviewAction::None
    }

    pub fn mouse(&mut self, mouse: MouseEvent, local: Position) {
        if self.has_modal() {
            return;
        }
        let area = self.last_area;
        if area.is_empty() {
            return;
        }
        let (tree_area, diff_area, _) = self.sync_geometry(area);
        let viewport = usize::from(diff_area.height).max(1);
        let has_boxes = self
            .ensure_display_plan(diff_area.width)
            .is_some_and(|plan| !plan.boxes.is_empty());
        let diff_top = diff_area.y.saturating_sub(area.y);
        let diff_bottom = diff_area.bottom().saturating_sub(area.y);
        let in_tree = !tree_area.is_empty() && local.x < tree_area.width;

        match mouse.kind {
            MouseEventKind::ScrollDown => {
                if in_tree {
                    if let PaneState::Loaded { viewer, .. } = &mut self.state {
                        viewer.scroll_tree_by(3);
                    }
                } else if has_boxes {
                    if let Some((_, plan)) = &self.cached_plan {
                        let scroll_max = plan.rows.len().saturating_sub(viewport);
                        self.display_scroll = self.display_scroll.saturating_add(3).min(scroll_max);
                    }
                } else if let PaneState::Loaded { viewer, .. } = &mut self.state {
                    viewer.scroll_by(3, viewport);
                }
            }
            MouseEventKind::ScrollUp => {
                if in_tree {
                    if let PaneState::Loaded { viewer, .. } = &mut self.state {
                        viewer.scroll_tree_by(-3);
                    }
                } else if has_boxes {
                    self.display_scroll = self.display_scroll.saturating_sub(3);
                } else if let PaneState::Loaded { viewer, .. } = &mut self.state {
                    viewer.scroll_by(-3, viewport);
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if local.y >= diff_top && local.y < diff_bottom =>
            {
                let body_row = usize::from(local.y - diff_top);
                if in_tree {
                    let index = self.tree_scroll.saturating_add(body_row);
                    if let PaneState::Loaded { viewer, .. } = &mut self.state {
                        viewer.activate_tree_index(index, viewport);
                    }
                    self.sync_selection_from_cursor(diff_area);
                } else if has_boxes {
                    let disp_index = self.display_scroll.saturating_add(body_row);
                    let hit = self.cached_plan.as_ref().and_then(|(_, plan)| {
                        match plan.rows.get(disp_index).copied() {
                            Some(DisplayRow::Diff(diff_row)) => Some(Ok(diff_row)),
                            Some(DisplayRow::CommentBox { box_index, .. }) => {
                                match plan.boxes[box_index].content {
                                    BoxContent::Finding(idx) => Some(Err(idx)),
                                    BoxContent::LocalComment(idx) => self
                                        .cached_comment_anchors
                                        .as_ref()
                                        .and_then(|(_, anchors)| anchors.get(idx))
                                        .and_then(|a| a.diff_row())
                                        .map(Ok),
                                }
                            }
                            None => None,
                        }
                    });
                    match hit {
                        Some(Ok(diff_row)) => {
                            if let PaneState::Loaded { viewer, .. } = &mut self.state {
                                viewer.click_diff_row(diff_row, viewport);
                            }
                            self.sync_selection_from_cursor(diff_area);
                        }
                        Some(Err(finding_idx)) => {
                            self.jump_to_finding_index(finding_idx, diff_area);
                        }
                        None => {}
                    }
                } else {
                    if let PaneState::Loaded { viewer, .. } = &mut self.state {
                        let index = viewer.scroll().saturating_add(body_row);
                        viewer.click_diff_row(index, viewport);
                    }
                    self.sync_selection_from_cursor(diff_area);
                }
            }
            _ => {}
        }
    }

    fn findings_banner(&self) -> Option<FindingsBanner> {
        match &self.findings {
            FindingsState::Failed { error, .. } => Some(FindingsBanner {
                text: format!(" review.json error: {error}"),
                presses: &[],
                color: moonlight::RED,
            }),
            FindingsState::Unavailable(reason) => reason.diff_banner().map(|text| {
                let color = match reason {
                    FindingsUnavailableReason::Failed(_) => moonlight::RED,
                    FindingsUnavailableReason::Loading => moonlight::MUTE,
                    FindingsUnavailableReason::NoReviewYet
                    | FindingsUnavailableReason::PrUnknown
                    | FindingsUnavailableReason::HeadMoved { .. }
                    | FindingsUnavailableReason::Unreachable { .. }
                    | FindingsUnavailableReason::DaemonTooOld { .. } => moonlight::YELLOW,
                };
                let presses: &[_] = match reason {
                    FindingsUnavailableReason::HeadMoved { .. } => &[('F', "to open findings")],
                    _ => &[],
                };
                FindingsBanner {
                    text: format!(" {text}"),
                    presses,
                    color,
                }
            }),
            FindingsState::Absent => None,
            FindingsState::Loaded(state) => {
                let report = &state.loaded.report;
                let replies = report.postable_replies().count();
                let comments = report.postable_comments().count();
                if replies > 0 {
                    let reply_word = if replies == 1 { "reply" } else { "replies" };
                    let text = if comments > 0 {
                        let comment_word = if comments == 1 { "comment" } else { "comments" };
                        format!(" {replies} {reply_word} and {comments} {comment_word} drafted")
                    } else {
                        format!(" {replies} {reply_word} drafted")
                    };
                    Some(FindingsBanner {
                        text,
                        presses: &[('a', "to post"), ('F', "to edit")],
                        color: moonlight::CYAN,
                    })
                } else {
                    report
                        .draft_ack()
                        .filter(|ack| !ack.is_posted())
                        .map(|ack| FindingsBanner {
                            text: format!(
                                " Ready to {} {}",
                                ack.kind().tag(),
                                crate::review_findings::short_sha(report.head_sha())
                            ),
                            presses: &[('a', "to ACK"), ('F', "for details")],
                            color: moonlight::GREEN,
                        })
                }
            }
        }
    }

    fn selected_non_box_finding(&self) -> Option<(usize, &ReviewFinding)> {
        let FindingsState::Loaded(state) = &self.findings else {
            return None;
        };
        let id = state.selected_finding.as_ref()?;
        let (idx, finding) = state
            .loaded
            .report
            .findings()
            .iter()
            .enumerate()
            .find(|(_, f)| f.id() == id)?;
        (!shows_inline_box(finding)).then_some((idx, finding))
    }

    #[cfg(test)]
    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        kitty: Option<KittyTarget>,
    ) -> (
        Option<RibbonOverlay>,
        Option<crate::cursor::CursorPlacement>,
    ) {
        self.draw_with_shortcuts(buffer, area, focused, kitty, SingleKeyShortcuts::Enabled)
    }

    pub fn draw_with_shortcuts(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        kitty: Option<KittyTarget>,
        shortcuts: SingleKeyShortcuts,
    ) -> (
        Option<RibbonOverlay>,
        Option<crate::cursor::CursorPlacement>,
    ) {
        self.last_area = area;
        if area.is_empty() {
            return (None, None);
        }
        let header = Rect::new(area.x, area.y, area.width, 1);
        let footer_y = area.bottom().saturating_sub(1);
        let has_footer = area.height >= 2;
        let footer = if has_footer {
            Rect::new(area.x, footer_y, area.width, 1)
        } else {
            Rect::default()
        };
        let banner = (area.height >= 3).then(|| self.findings_banner()).flatten();
        let has_selected_strip = self.selected_non_box_finding().is_some() && area.height >= 4;
        let (tree_area, diff_area, can_show_tree) = self.sync_geometry(area);
        let needs_scroll_update = self.cached_plan.as_ref().map_or_else(
            || !self.local_comments.is_empty(),
            |(key, _)| key.diff_width != diff_area.width,
        );
        let _ = self.ensure_display_plan(diff_area.width);
        if needs_scroll_update {
            self.keep_display_visible(diff_area, None);
        }

        if let Some(banner) = banner {
            let banner_area = Rect::new(area.x, area.y + 1, area.width, 1);
            let presses = menu::press_hint(banner.presses, shortcuts);
            let text = format!("{}{presses}", banner.text);
            draw_banner(buffer, banner_area, &text, banner.color);
        }

        let suppress_kitty = self.has_modal();
        let kitty_target = if suppress_kitty { None } else { kitty };

        let overlay = match &mut self.state {
            PaneState::Loading => {
                draw_banner(
                    buffer,
                    header,
                    " review · loading changes…",
                    moonlight::MUTE,
                );
                if !diff_area.is_empty() {
                    let message = " reading worktree changes…";
                    buffer.set_stringn(
                        diff_area.x,
                        diff_area.y + 1.min(diff_area.height.saturating_sub(1)),
                        message,
                        usize::from(diff_area.width),
                        Style::new().fg(moonlight::MUTE),
                    );
                }
                None
            }
            PaneState::Failed { why, .. } => {
                draw_banner(
                    buffer,
                    header,
                    " review · failed to read changes",
                    moonlight::RED,
                );
                draw_message(buffer, diff_area, why);
                None
            }
            PaneState::Loaded {
                viewer,
                revision,
                stale,
            } => {
                let viewport = usize::from(diff_area.height).max(1);
                viewer.keep_visible(viewport);
                draw_header(
                    buffer,
                    header,
                    viewer,
                    stale.as_ref(),
                    &self.findings,
                    self.local_comments.len(),
                    shortcuts,
                );
                if !tree_area.is_empty() {
                    let tree_height = usize::from(tree_area.height).max(1);
                    if viewer.tree_cursor() < self.tree_scroll {
                        self.tree_scroll = viewer.tree_cursor();
                    } else if viewer.tree_cursor() >= self.tree_scroll + tree_height {
                        self.tree_scroll = viewer.tree_cursor() + 1 - tree_height;
                    }
                    draw_tree(buffer, tree_area, viewer, self.tree_scroll, focused);
                    let separator_x = tree_area.right();
                    if separator_x < area.right() {
                        let separator_style = Style::new().fg(moonlight::RULE);
                        for y in tree_area.top()..tree_area.bottom() {
                            buffer.set_string(separator_x, y, "│", separator_style);
                        }
                    }
                }
                let cached_plan = self.cached_plan.as_ref().map(|(_, plan)| plan);
                let has_boxes = cached_plan.is_some_and(|plan| !plan.boxes.is_empty());

                if viewer.patch().files.is_empty() && !has_boxes {
                    if !diff_area.is_empty() {
                        let message = format!(
                            " No changes between {} and {}.",
                            viewer.base(),
                            viewer.head()
                        );
                        buffer.set_stringn(
                            diff_area.x,
                            diff_area.y + 1.min(diff_area.height.saturating_sub(1)),
                            &message,
                            usize::from(diff_area.width),
                            Style::new().fg(moonlight::MUTE),
                        );
                    }
                    None
                } else if has_boxes && let Some(plan) = cached_plan {
                    let scroll_max = plan.rows.len().saturating_sub(viewport);
                    self.display_scroll = self.display_scroll.min(scroll_max);
                    let (loaded_findings, selected_finding) = match &self.findings {
                        FindingsState::Loaded(state) => {
                            (Some(&state.loaded), state.selected_finding.as_ref())
                        }
                        _ => (None, None),
                    };
                    let comment_anchors = self
                        .cached_comment_anchors
                        .as_ref()
                        .map_or(&[][..], |(_, anchors)| anchors.as_slice());
                    draw_with_comment_boxes(
                        buffer,
                        diff_area,
                        viewer,
                        *revision,
                        loaded_findings,
                        &self.local_comments,
                        comment_anchors,
                        plan,
                        self.display_scroll,
                        selected_finding,
                        focused,
                        &mut self.cached_ribbon_cells,
                        shortcuts,
                    );
                    None
                } else {
                    match viewer.active_layout() {
                        ActiveLayout::Split => draw_split(
                            buffer,
                            diff_area,
                            viewer,
                            *revision,
                            focused,
                            kitty_target,
                            &mut self.cached_ribbon,
                            &mut self.cached_ribbon_cells,
                        ),
                        ActiveLayout::Unified => {
                            draw_unified(buffer, diff_area, viewer, focused);
                            None
                        }
                    }
                }
            }
        };

        if has_selected_strip && let Some((idx, finding)) = self.selected_non_box_finding() {
            let off_diff = self
                .cached_finding_anchors
                .as_ref()
                .and_then(|(_, anchors)| anchors.get(idx))
                .is_some_and(|anchor| anchor.is_out_of_diff());
            let strip_area = Rect::new(area.x, footer_y.saturating_sub(1), area.width, 1);
            draw_selected_finding_strip(buffer, strip_area, finding, off_diff);
        }

        let search_cursor = if has_footer {
            let findings_context = self.findings_context();
            draw_hints(
                buffer,
                footer,
                HintMode::of(&self.state, findings_context, can_show_tree),
                shortcuts,
            )
        } else {
            None
        };

        let editor_cursor = if let Some(local) = &mut self.local_editor {
            local.draw(buffer, area, shortcuts)
        } else if let FindingsState::Loaded(state) = &mut self.findings
            && let Some(editor) = &mut state.editor
        {
            editor.draw(buffer, area)
        } else {
            None
        };

        let pane_cursor = editor_cursor
            .or(search_cursor)
            .or_else(|| match &self.state {
                PaneState::Loaded { viewer, .. } => {
                    if viewer.is_tree_focused() && !tree_area.is_empty() {
                        let row = viewer.tree_cursor().saturating_sub(self.tree_scroll);
                        crate::cursor::navigation_at(buffer, tree_area, row)
                    } else if !diff_area.is_empty() {
                        let row = self.focused_display_row(viewer);
                        crate::cursor::navigation_at(buffer, diff_area, row)
                    } else {
                        crate::cursor::navigation_on_row(buffer, area, header.y)
                    }
                }
                PaneState::Loading | PaneState::Failed { .. } => {
                    crate::cursor::navigation_on_row(buffer, area, header.y)
                }
            });

        (overlay, pane_cursor)
    }

    fn sync_geometry(&mut self, area: Rect) -> (Rect, Rect, bool) {
        let can_show_tree = match &self.state {
            PaneState::Loaded { viewer, .. } => {
                area.width >= SIDEBAR_PANE_COLS_MIN && !viewer.tree().entries.is_empty()
            }
            PaneState::Loading | PaneState::Failed { .. } => false,
        };
        if let PaneState::Loaded { viewer, .. } = &mut self.state {
            viewer.sync_tree_availability(can_show_tree);
        }
        let (tree_area, diff_area) = self.split_areas(area);
        if let PaneState::Loaded { viewer, .. } = &mut self.state {
            viewer.sync_layout(diff_area.width);
        }
        (tree_area, diff_area, can_show_tree)
    }

    fn split_areas(&self, area: Rect) -> (Rect, Rect) {
        let top_chrome: u16 = if self.findings_banner().is_some() && area.height >= 3 {
            2
        } else {
            1
        };
        let bottom_chrome: u16 = if self.selected_non_box_finding().is_some() && area.height >= 4 {
            2
        } else {
            1
        };
        let body_y = area.y.saturating_add(top_chrome).min(area.bottom());
        let body_height = area
            .height
            .saturating_sub(top_chrome.saturating_add(bottom_chrome));
        let body = Rect::new(area.x, body_y, area.width, body_height);
        let show_tree = matches!(
            &self.state,
            PaneState::Loaded { viewer, .. }
                if viewer.is_sidebar_open() && !viewer.tree().entries.is_empty()
        ) && area.width >= SIDEBAR_PANE_COLS_MIN;
        let (tree, diff) = if show_tree {
            let tree_width = SIDEBAR_WIDTH_COLS.min(area.width / 3);
            let tree = Rect::new(body.x, body.y, tree_width, body.height);
            let diff_x = body.x.saturating_add(tree_width).saturating_add(1);
            let diff_width = area.right().saturating_sub(diff_x);
            (tree, Rect::new(diff_x, body.y, diff_width, body.height))
        } else {
            (Rect::default(), body)
        };
        assert!(tree.right() <= area.right(), "tree area fits pane width");
        assert!(diff.right() <= area.right(), "diff area fits pane width");
        assert!(diff.bottom() <= area.bottom(), "diff area fits pane height");
        (tree, diff)
    }
}

fn comment_box_text_cols(diff_width: u16) -> usize {
    let box_width = if diff_width >= 8 {
        diff_width - 2
    } else {
        diff_width
    };
    usize::from(box_width).saturating_sub(4).max(1)
}

struct AnchorTarget<'a> {
    path: &'a str,
    side: DiffSide,
    line: u32,
    start_line: Option<u32>,
}

fn anchor_targets(viewer: &Viewer, targets: &[AnchorTarget<'_>]) -> Vec<FindingAnchor> {
    let file_count = viewer.patch().files.len();
    let path_to_file: HashMap<&str, usize> = viewer
        .patch()
        .files
        .iter()
        .enumerate()
        .map(|(file_index, file)| (file.path().as_str(), file_index))
        .collect();
    let old_path_to_file: HashMap<&str, usize> = viewer
        .patch()
        .files
        .iter()
        .enumerate()
        .filter_map(|(file_index, file)| {
            file.change.old_path().map(|old| (old.as_str(), file_index))
        })
        .collect();

    let mut target_file: Vec<Option<usize>> = Vec::with_capacity(targets.len());
    let mut by_file: Vec<Vec<usize>> = vec![Vec::new(); file_count];
    let mut line_rows: Vec<Option<usize>> = vec![None; targets.len()];
    let mut start_present: Vec<bool> = Vec::with_capacity(targets.len());
    let mut file_headers: Vec<Option<usize>> = vec![None; file_count];

    for (idx, target) in targets.iter().enumerate() {
        start_present.push(target.start_line.is_none());
        let file_index = path_to_file.get(target.path).copied().or_else(|| {
            (target.side == DiffSide::Left)
                .then(|| old_path_to_file.get(target.path).copied())
                .flatten()
        });
        target_file.push(file_index);
        if let Some(file_index) = file_index {
            by_file[file_index].push(idx);
        }
    }

    match viewer.active_layout() {
        ActiveLayout::Split => {
            for (row_idx, row) in viewer.split().rows.iter().enumerate() {
                match row {
                    SplitLine::FileHeader { file } => {
                        if let Some(slot) = file_headers.get_mut(*file) {
                            slot.get_or_insert(row_idx);
                        }
                    }
                    SplitLine::Pair(pair) => {
                        if let Some(right) = pair.right()
                            && let Some(line_num) = right.line_number()
                            && let Some(indices) = by_file.get(right.file_index())
                        {
                            for &idx in indices {
                                let target = &targets[idx];
                                if target.side == DiffSide::Right {
                                    if line_num == target.line {
                                        line_rows[idx].get_or_insert(row_idx);
                                    }
                                    if target.start_line == Some(line_num) {
                                        start_present[idx] = true;
                                    }
                                }
                            }
                        }
                        if let Some(left) = pair.left()
                            && let Some(line_num) = left.line_number()
                            && let Some(indices) = by_file.get(left.file_index())
                        {
                            for &idx in indices {
                                let target = &targets[idx];
                                if target.side == DiffSide::Left {
                                    if line_num == target.line {
                                        line_rows[idx].get_or_insert(row_idx);
                                    }
                                    if target.start_line == Some(line_num) {
                                        start_present[idx] = true;
                                    }
                                }
                            }
                        }
                    }
                    SplitLine::BinaryNotice { .. } => {}
                }
            }
        }
        ActiveLayout::Unified => {
            for (row_idx, row) in viewer.unified().rows.iter().enumerate() {
                match row {
                    UnifiedRow::FileHeader { file } => {
                        if let Some(slot) = file_headers.get_mut(*file) {
                            slot.get_or_insert(row_idx);
                        }
                    }
                    UnifiedRow::Added { new_line, at } => {
                        if let Some(indices) = by_file.get(at.file()) {
                            for &idx in indices {
                                let target = &targets[idx];
                                if target.side == DiffSide::Right {
                                    if *new_line == target.line {
                                        line_rows[idx].get_or_insert(row_idx);
                                    }
                                    if target.start_line == Some(*new_line) {
                                        start_present[idx] = true;
                                    }
                                }
                            }
                        }
                    }
                    UnifiedRow::Deleted { old_line, at } => {
                        if let Some(indices) = by_file.get(at.file()) {
                            for &idx in indices {
                                let target = &targets[idx];
                                if target.side == DiffSide::Left {
                                    if *old_line == target.line {
                                        line_rows[idx].get_or_insert(row_idx);
                                    }
                                    if target.start_line == Some(*old_line) {
                                        start_present[idx] = true;
                                    }
                                }
                            }
                        }
                    }
                    UnifiedRow::Context {
                        old_line,
                        new_line,
                        at,
                    } => {
                        if let Some(indices) = by_file.get(at.file()) {
                            for &idx in indices {
                                let target = &targets[idx];
                                let line_num = match target.side {
                                    DiffSide::Right => *new_line,
                                    DiffSide::Left => *old_line,
                                };
                                if line_num == target.line {
                                    line_rows[idx].get_or_insert(row_idx);
                                }
                                if target.start_line == Some(line_num) {
                                    start_present[idx] = true;
                                }
                            }
                        }
                    }
                    UnifiedRow::HunkHeader { .. } | UnifiedRow::BinaryNotice { .. } => {}
                }
            }
        }
    }

    let mut out = Vec::with_capacity(targets.len());
    for idx in 0..targets.len() {
        let anchor = match target_file[idx] {
            None => FindingAnchor::OffDiffUnattached,
            Some(file_index) => match line_rows[idx] {
                Some(diff_row) => FindingAnchor::InDiff {
                    diff_row,
                    start_in_diff: start_present[idx],
                },
                None => match file_headers[file_index] {
                    Some(diff_row) => FindingAnchor::OffDiffInFile { diff_row },
                    None => FindingAnchor::OffDiffUnattached,
                },
            },
        };
        out.push(anchor);
    }
    assert_eq!(out.len(), targets.len());
    out
}

fn anchor_findings(viewer: &Viewer, findings: &[ReviewFinding]) -> Vec<FindingAnchor> {
    assert!(findings.len() <= FINDINGS_MAX);
    let targets: Vec<AnchorTarget<'_>> = findings
        .iter()
        .map(|finding| AnchorTarget {
            path: finding.path().as_str(),
            side: finding.side(),
            line: finding.line().get(),
            start_line: finding.start_line().map(NonZeroU32::get),
        })
        .collect();
    anchor_targets(viewer, &targets)
}

fn shows_inline_box(finding: &ReviewFinding) -> bool {
    finding.tag().default_picked()
        || finding.is_picked()
        || finding.is_fixed()
        || finding.is_posted()
        || finding.is_filed()
        || finding.not_fixed_reason().is_some()
}

fn anchor_local_comments(viewer: &Viewer, comments: &[InlineComment]) -> Vec<FindingAnchor> {
    let targets: Vec<AnchorTarget<'_>> = comments
        .iter()
        .map(|comment| {
            let anchor = comment.anchor();
            AnchorTarget {
                path: anchor.path().as_str(),
                side: match anchor.side() {
                    CommentSide::Left => DiffSide::Left,
                    CommentSide::Right => DiffSide::Right,
                },
                line: anchor.lines().end(),
                start_line: None,
            }
        })
        .collect();
    anchor_targets(viewer, &targets)
}

fn build_display_plan(
    viewer: &Viewer,
    loaded: Option<&LoadedFindings>,
    local_comments: &CommentBuffer,
    anchors: &[FindingAnchor],
    comment_anchors: &[FindingAnchor],
    diff_width: u16,
) -> DisplayPlan {
    let findings = loaded.map_or(&[][..], |it| it.report.findings());
    assert_eq!(anchors.len(), findings.len());
    assert_eq!(comment_anchors.len(), local_comments.len());
    let inner_cols = comment_box_text_cols(diff_width);
    let mut boxes = Vec::new();
    let mut unattached = Vec::new();
    let mut by_diff_row: Vec<Vec<usize>> = vec![Vec::new(); viewer.row_count()];

    for (idx, finding) in findings.iter().enumerate() {
        if !shows_inline_box(finding) {
            continue;
        }
        let text = finding.body_str().unwrap_or(finding.summary().as_str());
        let body_lines = wrap_box_text(text, inner_cols);
        let box_index = boxes.len();
        boxes.push(RenderedBox {
            content: BoxContent::Finding(idx),
            out_of_diff: anchors[idx].is_out_of_diff(),
            body_lines,
        });
        match anchors[idx] {
            FindingAnchor::OffDiffUnattached => unattached.push(box_index),
            FindingAnchor::InDiff { diff_row, .. } | FindingAnchor::OffDiffInFile { diff_row } => {
                if let Some(slot) = by_diff_row.get_mut(diff_row) {
                    slot.push(box_index);
                } else {
                    unattached.push(box_index);
                }
            }
        }
    }

    for (idx, comment) in local_comments.comments().iter().enumerate() {
        let body_lines = wrap_box_text(comment.body(), inner_cols);
        let box_index = boxes.len();
        boxes.push(RenderedBox {
            content: BoxContent::LocalComment(idx),
            out_of_diff: comment_anchors[idx].is_out_of_diff(),
            body_lines,
        });
        match comment_anchors[idx] {
            FindingAnchor::OffDiffUnattached => unattached.push(box_index),
            FindingAnchor::InDiff { diff_row, .. } | FindingAnchor::OffDiffInFile { diff_row } => {
                if let Some(slot) = by_diff_row.get_mut(diff_row) {
                    slot.push(box_index);
                } else {
                    unattached.push(box_index);
                }
            }
        }
    }

    let mut rows = Vec::with_capacity(viewer.row_count() + boxes.len() * 4);
    let mut diff_to_display = vec![0usize; viewer.row_count()];
    let mut finding_box_span = vec![None; findings.len()];

    for box_index in unattached {
        let start = rows.len();
        let height = boxes[box_index].height();
        for line_index in 0..height {
            rows.push(DisplayRow::CommentBox {
                box_index,
                line_index,
            });
        }
        if let BoxContent::Finding(finding_index) = boxes[box_index].content {
            finding_box_span[finding_index] = Some((start, rows.len()));
        }
    }

    for (diff_row, attached) in by_diff_row.into_iter().enumerate() {
        diff_to_display[diff_row] = rows.len();
        rows.push(DisplayRow::Diff(diff_row));
        for box_index in attached {
            let start = rows.len();
            let height = boxes[box_index].height();
            for line_index in 0..height {
                rows.push(DisplayRow::CommentBox {
                    box_index,
                    line_index,
                });
            }
            if let BoxContent::Finding(finding_index) = boxes[box_index].content {
                finding_box_span[finding_index] = Some((start, rows.len()));
            }
        }
    }

    assert_eq!(diff_to_display.len(), viewer.row_count());
    assert_eq!(finding_box_span.len(), findings.len());
    assert!(rows.len() >= viewer.row_count());
    DisplayPlan {
        rows,
        boxes,
        diff_to_display,
        finding_box_span,
    }
}

fn draw_banner(buffer: &mut Buffer, area: Rect, text: &str, color: Color) {
    let style = Style::new().fg(color).bg(moonlight::SURFACE);
    fill_row(buffer, area, style);
    let clean = sanitize_display(text);
    buffer.set_stringn(area.x, area.y, &clean, usize::from(area.width), style);
}

fn draw_message(buffer: &mut Buffer, body: Rect, failure: &DiffFailure) {
    if body.is_empty() {
        return;
    }
    let padding = u16::from(body.width > 2);
    let x = body.x + padding;
    let width = usize::from(body.width - 2 * padding);
    assert!(width > 0);
    let wrapped = wrap_box_text(&failure.0, width);
    let top = body.y + u16::from(wrapped.len() < usize::from(body.height));
    assert!(body.contains(Position::new(x, top)));
    let style = Style::new().fg(moonlight::RED);
    for (y, line) in (top..body.bottom()).zip(wrapped) {
        buffer.set_stringn(x, y, line, width, style);
    }
}

fn header_alerts(
    viewer: &Viewer,
    stale: Option<&DiffFailure>,
    findings: &FindingsState,
    bg: Color,
) -> Vec<Span<'static>> {
    let mut alerts = Vec::new();
    if matches!(findings, FindingsState::Failed { .. }) {
        alerts.push(Span::styled(
            " · invalid review.json",
            Style::new()
                .fg(moonlight::RED)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if viewer.patch().truncated {
        alerts.push(Span::styled(
            " · [truncated]",
            Style::new().fg(moonlight::YELLOW).bg(bg),
        ));
    }
    if let Some(why) = stale {
        alerts.push(Span::styled(
            format!(" · stale: {}", sanitize_display(&why.0)),
            Style::new().fg(moonlight::RED).bg(bg),
        ));
    }
    alerts
}

fn take_budget(remaining: &mut usize, cost: usize) -> bool {
    if cost <= *remaining {
        *remaining -= cost;
        true
    } else {
        false
    }
}

fn draw_header(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    stale: Option<&DiffFailure>,
    findings: &FindingsState,
    local_comment_count: usize,
    shortcuts: SingleKeyShortcuts,
) {
    assert_eq!(area.height, 1, "review header occupies one row");
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let max_width = usize::from(area.width);
    let title = " review";
    let alerts = header_alerts(viewer, stale, findings, bg);
    let alerts_width: usize = alerts.iter().map(|span| sweep::cells(&span.content)).sum();
    let mut remaining = max_width.saturating_sub(sweep::cells(title) + alerts_width);

    let notes = (local_comment_count > 0)
        .then(|| {
            let word = if local_comment_count == 1 {
                "note"
            } else {
                "notes"
            };
            format!(" · {local_comment_count} {word}")
        })
        .filter(|text| take_budget(&mut remaining, sweep::cells(text)));

    let mut findings_text = match findings {
        FindingsState::Loaded(findings_state) => {
            let total = findings_state.loaded.report.findings().len();
            let picked = findings_state.loaded.counts().picked;
            assert!(picked <= total);
            Some(format!(" · findings {picked}/{total}"))
        }
        FindingsState::Failed { .. } | FindingsState::Unavailable(_) | FindingsState::Absent => {
            None
        }
    }
    .filter(|text| take_budget(&mut remaining, sweep::cells(text)));

    let mut spans = vec![Span::styled(
        title,
        Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
    )];
    let branch_prefix = " · ";
    let branch_prefix_width = sweep::cells(branch_prefix);
    if remaining > branch_prefix_width {
        let branch = format!("{} → {}", viewer.base(), viewer.head());
        let fitted = sidebar::cut(&branch, remaining - branch_prefix_width);
        let text = format!("{branch_prefix}{fitted}");
        let width = sweep::cells(&text);
        assert!(width <= remaining);
        remaining -= width;
        spans.push(Span::styled(text, Style::new().fg(moonlight::TEXT).bg(bg)));
    }
    if viewer.patch().added > 0 || viewer.patch().deleted > 0 {
        let added = format!("  +{}", viewer.patch().added);
        let deleted = format!(" -{}", viewer.patch().deleted);
        if take_budget(
            &mut remaining,
            sweep::cells(&added) + sweep::cells(&deleted),
        ) {
            let bold = Style::new().bg(bg).add_modifier(Modifier::BOLD);
            spans.push(Span::styled(added, bold.fg(moonlight::GREEN)));
            spans.push(Span::styled(deleted, bold.fg(moonlight::RED)));
        }
    }

    if let Some(text) = &mut findings_text {
        let suffix = " picked";
        if take_budget(&mut remaining, sweep::cells(suffix)) {
            text.push_str(suffix);
        }
    }
    let files = viewer.patch().files.len();
    let mut meta = format!("  · {files} files");
    if take_budget(&mut remaining, sweep::cells(&meta)) {
        let progress = format!(" · {}/{files} ✓", viewer.viewed_count());
        if take_budget(&mut remaining, sweep::cells(&progress)) {
            meta.push_str(&progress);
            let mode = match viewer.active_layout() {
                ActiveLayout::Split => " · [split]",
                ActiveLayout::Unified => " · [unified]",
            };
            if take_budget(&mut remaining, sweep::cells(mode)) {
                meta.push_str(mode);
            }
        }
        spans.push(Span::styled(meta, Style::new().fg(moonlight::MUTE).bg(bg)));
    }
    if let Some(mut text) = notes {
        let hints = menu::pane_hints("C list · S send", shortcuts);
        if !hints.is_empty() {
            let suffix = format!(" ({hints})");
            if take_budget(&mut remaining, sweep::cells(&suffix)) {
                text.push_str(&suffix);
            }
        }
        spans.push(Span::styled(
            text,
            Style::new()
                .fg(moonlight::CYAN)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(text) = findings_text {
        spans.push(Span::styled(
            text,
            Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
        ));
    }
    spans.extend(alerts);
    let line = Line::from(spans);
    buffer.set_line(area.x, area.y, &line, area.width);
}

fn draw_selected_finding_strip(
    buffer: &mut Buffer,
    area: Rect,
    finding: &ReviewFinding,
    off_diff: bool,
) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let check = if finding.is_terminal() {
        "[✓]"
    } else if finding.is_picked() {
        "[x]"
    } else {
        "[ ]"
    };
    let mut spans = vec![
        Span::styled(
            format!(" {check} [{}]", finding.tag().as_str()),
            Style::new()
                .fg(tag_color(finding.tag()))
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} · {}", finding.id(), finding.location_label()),
            Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
        ),
    ];
    if off_diff {
        spans.push(Span::styled(
            " [⚠ line not in diff]",
            Style::new()
                .fg(moonlight::YELLOW)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if finding.is_edited() {
        spans.push(Span::styled(
            " [edited]",
            Style::new().fg(moonlight::CYAN).bg(bg),
        ));
    }
    if let Some(sha) = finding.fixed_sha() {
        spans.push(Span::styled(
            format!(" [fixed in {}]", short_sha(sha)),
            Style::new().fg(moonlight::GREEN).bg(bg),
        ));
    }
    if let Some(reason) = finding.not_fixed_reason() {
        spans.push(Span::styled(
            format!(" [not fixed: {}]", sidebar::cut(reason.as_str(), 28)),
            Style::new().fg(moonlight::YELLOW).bg(bg),
        ));
    }
    if let Some(url) = finding.issue_url() {
        spans.push(Span::styled(
            format!(" [filed: {}]", url.issue_number()),
            Style::new().fg(moonlight::GREEN).bg(bg),
        ));
    }
    let detail = finding.body_str().unwrap_or(finding.summary().as_str());
    let first_line = sanitize_display(detail.lines().next().unwrap_or(""));
    spans.push(Span::styled(
        format!(" — {first_line}"),
        Style::new().fg(moonlight::TEXT).bg(bg),
    ));
    let line = Line::from(spans);
    buffer.set_line(area.x, area.y, &line, area.width);
}

struct FindingsBanner {
    text: String,
    presses: &'static [(char, &'static str)],
    color: Color,
}

#[derive(Clone, Copy)]
enum HintMode<'a> {
    Loading,
    Failed,
    SearchEditing {
        query: &'a str,
        found: Option<&'a SearchMatches>,
    },
    Tree,
    Visual,
    SearchCommitted(&'a CommittedSearch),
    Normal {
        context: ReviewFindingsContext,
        can_show_tree: bool,
    },
}

impl<'a> HintMode<'a> {
    fn of(
        state: &'a PaneState,
        findings_context: ReviewFindingsContext,
        can_show_tree: bool,
    ) -> HintMode<'a> {
        match state {
            PaneState::Loading => HintMode::Loading,
            PaneState::Failed { .. } => HintMode::Failed,
            PaneState::Loaded { viewer, .. } => match viewer.focus() {
                ViewerFocus::SearchEditing { query, found } => HintMode::SearchEditing {
                    query: query.as_str(),
                    found: found.as_ref(),
                },
                ViewerFocus::Tree => HintMode::Tree,
                ViewerFocus::Diff {
                    selection_anchor: Some(_),
                } => HintMode::Visual,
                ViewerFocus::Diff {
                    selection_anchor: None,
                } => match viewer.committed_search() {
                    Some(committed) => HintMode::SearchCommitted(committed),
                    None => HintMode::Normal {
                        context: findings_context,
                        can_show_tree,
                    },
                },
            },
        }
    }
}

fn normal_hint_tiers(context: ReviewFindingsContext) -> &'static [&'static str] {
    match context {
        ReviewFindingsContext::OnFinding => &[
            " )/( finding · F findings · x pick · i edit · a act · c comment · S send · ]/[ hunk · }/{ file · e explain · ? ask · dd close",
            " )/( finding · F findings · x pick · i edit · a act · c comment · S send · ]/[ hunk · dd close",
            " )/( finding · F findings · x pick · a act · c comment · S send · dd close",
            " )/( finding · x pick · a act · c comment · dd close",
            " )/( finding · x pick · dd close",
            " dd close",
        ],
        ReviewFindingsContext::Findings => &[
            " )/( finding · F findings · a act · c comment · S send · j/k move · ]/[ hunk · }/{ file · v select · e explain · ? ask · dd close",
            " )/( finding · F findings · a act · c comment · S send · j/k move · ]/[ hunk · dd close",
            " )/( finding · F findings · a act · c comment · S send · dd close",
            " )/( finding · a act · c comment · S send · dd close",
            " )/( finding · a act · dd close",
            " dd close",
        ],
        ReviewFindingsContext::SummaryOnly => &[
            " F findings · c comment · S send · j/k move · ]/[ hunk · }/{ file · v select · e explain · ? ask · s split · f files · m viewed · dd close",
            " F findings · c comment · S send · j/k move · ]/[ hunk · }/{ file · s split · f files · dd close",
            " F findings · c comment · S send · j/k move · ]/[ hunk · dd close",
            " F findings · c comment · S send · j/k move · dd close",
            " F findings · c comment · dd close",
            " dd close",
        ],
        ReviewFindingsContext::None => &[
            " c comment · i edit · Del delete · C list · S send · v select · j/k move · ]/[ hunk · }/{ file · e explain · ? ask · s split · f files · / search · dd close",
            " c comment · i edit · Del delete · C list · S send · v select · j/k move · ]/[ hunk · }/{ file · s split · f files · / search · dd close",
            " c comment · i edit · C list · S send · j/k move · ]/[ hunk · }/{ file · s split · f files · / search · dd close",
            " c comment · S send · j/k move · ]/[ hunk · f files · / search · dd close",
            " c comment · j/k move · / search · dd close",
            " j/k move · / search · dd close",
            " / search · dd close",
            " dd close",
        ],
    }
}

fn draw_hints(
    buffer: &mut Buffer,
    area: Rect,
    mode: HintMode<'_>,
    shortcuts: SingleKeyShortcuts,
) -> Option<crate::cursor::CursorPlacement> {
    assert_eq!(area.height, 1, "review hints bar occupies one row");
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let width = usize::from(area.width);
    let (tiers, fallbacks, fg): (&[&'static str], &[&str], Color) = match mode {
        HintMode::SearchEditing { query, found } => {
            return draw_search_hint(buffer, area, bg, query, true, found, shortcuts);
        }
        HintMode::SearchCommitted(search) => {
            return draw_search_hint(
                buffer,
                area,
                bg,
                search.query(),
                false,
                search.found(),
                shortcuts,
            );
        }
        HintMode::Loading | HintMode::Failed => (
            &[" r reload · dd close", " dd close"],
            &[" Space menu", "Space"],
            moonlight::MUTE,
        ),
        HintMode::Tree => (
            &[
                " FILES · j/k move · Enter open/fold · m viewed · Tab diff · Esc back",
                " FILES · j/k move · Enter open/fold · Tab diff · Esc back",
                " FILES · Enter open/fold · Tab diff · Esc",
                " FILES · Tab diff · Esc",
                " FILES · Esc",
            ],
            &[" FILES", "Esc"],
            ACCENT,
        ),
        HintMode::Visual => (
            &[
                " VISUAL · j/k extend · c comment · e explain · ? ask · Esc clear",
                " VISUAL · j/k extend · c comment · Esc clear",
                " VISUAL · c comment · Esc",
                " VISUAL · Esc",
            ],
            &[" VISUAL", "Esc"],
            moonlight::MAUVE,
        ),
        HintMode::Normal {
            context,
            can_show_tree,
        } => {
            let tiers = if shortcuts == SingleKeyShortcuts::Disabled {
                &[][..]
            } else {
                normal_hint_tiers(context)
            };
            let fallbacks = &[
                " Space menu · ↑/↓ move · Tab pane",
                " Space menu · ↑/↓ move",
                " Space menu",
                "Space",
            ];
            (
                tiers,
                &fallbacks[usize::from(!can_show_tree)..],
                moonlight::MUTE,
            )
        }
    };
    let text = tiers
        .iter()
        .map(|tier| menu::pane_hints(tier, shortcuts))
        .find(|tier| !tier.is_empty() && sweep::cells(tier) <= width)
        .or_else(|| {
            fallbacks
                .iter()
                .copied()
                .find(|tier| sweep::cells(tier) <= width)
                .map(Cow::Borrowed)
        })
        .unwrap_or(Cow::Borrowed("…"));
    assert!(sweep::cells(&text) <= width, "review hint fits its row");
    assert!(!text.is_empty(), "review hints text is non-empty");
    buffer.set_stringn(area.x, area.y, text, width, Style::new().fg(fg).bg(bg));
    None
}

fn draw_search_hint(
    buffer: &mut Buffer,
    area: Rect,
    bg: Color,
    query: &str,
    editing: bool,
    found: Option<&SearchMatches>,
    shortcuts: SingleKeyShortcuts,
) -> Option<crate::cursor::CursorPlacement> {
    const QUERY_COLUMNS_MIN: usize = 4;
    let width = usize::from(area.width);
    let prefix = if width > 2 { " /" } else { "/" };
    let count = match found {
        None => "0 matches".to_owned(),
        Some(matches) => format!("{}/{}", matches.current_index() + 1, matches.count()),
    };
    let raw_hints = if editing {
        "Enter find · Esc cancel"
    } else if found.is_none() {
        "Esc clear"
    } else {
        "n/N match · Esc clear"
    };
    let hints = menu::pane_hints(raw_hints, shortcuts);
    assert!(!hints.is_empty(), "search footer always retains Esc hint");
    let status = format!("  ({count})");
    let full_trailer = format!("{status}  {hints} ");
    let room = width.saturating_sub(prefix.len());
    let cursor_cells = usize::from(editing);
    let min_field = sweep::cells(query).min(QUERY_COLUMNS_MIN) + cursor_cells;
    let full_trailer_width = sweep::cells(&full_trailer);
    let status_width = sweep::cells(&status);
    let (field_width, trailer) = if room >= full_trailer_width + min_field {
        (room - full_trailer_width, full_trailer)
    } else if room >= status_width + min_field {
        (room - status_width, status)
    } else {
        (room, String::new())
    };
    let query_room = field_width.saturating_sub(cursor_cells);
    let fitted = sidebar::tail(query, query_room);
    let fitted_width = sweep::cells(&fitted);
    assert!(fitted_width <= query_room);
    let mut spans = vec![
        Span::styled(
            prefix,
            Style::new()
                .fg(moonlight::YELLOW)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(fitted.as_str(), Style::new().fg(moonlight::TEXT).bg(bg)),
    ];
    if editing {
        spans.push(Span::styled(" ", Style::new().fg(moonlight::TEXT).bg(bg)));
    }
    if !trailer.is_empty() {
        spans.push(Span::styled(
            trailer.as_str(),
            Style::new().fg(moonlight::MUTE).bg(bg),
        ));
    }
    let line = Line::from(spans);
    buffer.set_line(area.x, area.y, &line, area.width);
    editing
        .then(|| {
            let col = u16::try_from(prefix.len() + fitted_width).expect("query fits the footer");
            crate::cursor::CursorPlacement::text_input(
                ratatui::layout::Position::new(area.x.saturating_add(col), area.y),
                area,
            )
        })
        .flatten()
}

fn draw_tree(buffer: &mut Buffer, area: Rect, viewer: &Viewer, scroll: usize, focused: bool) {
    let width = usize::from(area.width);
    let content_width = width.saturating_sub(moonlight::SELECTION_GUTTER);
    let gutter = u16::try_from(moonlight::SELECTION_GUTTER).expect("selection gutter fits u16");
    let content_x = area.x.saturating_add(gutter);
    let content_area_width = area.width.saturating_sub(gutter);
    let tree_focused = focused && viewer.is_tree_focused();
    for (offset, y) in (area.top()..area.bottom()).enumerate() {
        let index = scroll.saturating_add(offset);
        let Some(entry) = viewer.tree().entries.get(index) else {
            break;
        };
        let active = index == viewer.tree_cursor();
        let selection = if active && tree_focused {
            moonlight::SelectionState::Focused
        } else if active {
            moonlight::SelectionState::Resting
        } else {
            moonlight::SelectionState::None
        };
        let indent = " ".repeat((entry.depth * 2).min(content_width / 2));
        let line = match &entry.node {
            TreeNode::Dir {
                name,
                path,
                added,
                deleted,
            } => {
                let stats = format!(" +{added} -{deleted}");
                let chevron = if viewer.is_folded(path) { "▸" } else { "▾" };
                let lead = format!("{indent}{chevron} ");
                let room = content_width.saturating_sub(lead.width() + stats.width() + 1);
                let shown = sidebar::cut(name, room);
                let pad =
                    content_width.saturating_sub(lead.width() + shown.width() + stats.width());
                Line::from(vec![
                    Span::styled(lead, Style::new().fg(moonlight::MUTE)),
                    Span::styled(shown, Style::new().fg(moonlight::BLUE)),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(format!(" +{added}"), Style::new().fg(moonlight::GREEN)),
                    Span::styled(format!(" -{deleted}"), Style::new().fg(moonlight::RED)),
                ])
            }
            TreeNode::File {
                file,
                name,
                status,
                added,
                deleted,
            } => {
                let seen = viewer.is_viewed(*file);
                let (badge, badge_color) = if seen {
                    ("✓", moonlight::GREEN)
                } else {
                    let color = match status {
                        lune_diff::FileStatus::Added => moonlight::GREEN,
                        lune_diff::FileStatus::Deleted => moonlight::RED,
                        lune_diff::FileStatus::Renamed => moonlight::CYAN,
                        lune_diff::FileStatus::Modified => moonlight::YELLOW,
                    };
                    (status.badge(), color)
                };
                let stats = format!(" +{added} -{deleted}");
                let lead = format!("{indent}{badge} ");
                let room = content_width.saturating_sub(lead.width() + stats.width() + 1);
                let shown = sidebar::cut(name, room);
                let pad =
                    content_width.saturating_sub(lead.width() + shown.width() + stats.width());
                let name_fg = if seen {
                    moonlight::MUTE
                } else {
                    moonlight::TEXT
                };
                Line::from(vec![
                    Span::styled(lead, Style::new().fg(badge_color)),
                    Span::styled(shown, Style::new().fg(name_fg)),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(format!(" +{added}"), Style::new().fg(moonlight::GREEN)),
                    Span::styled(format!(" -{deleted}"), Style::new().fg(moonlight::RED)),
                ])
            }
        };
        if content_area_width > 0 {
            buffer.set_line(content_x, y, &line, content_area_width);
        }
        moonlight::paint_selection_row(
            buffer,
            Rect::new(area.x, y, area.width, 1),
            selection,
            selection.pane_ground(),
        );
    }
}

#[derive(Clone, Copy)]
struct SplitColumns {
    left_x: u16,
    left_width: u16,
    old_number_x: u16,
    old_mark_x: u16,
    gutter_x: u16,
    new_mark_x: u16,
    new_number_x: u16,
    right_x: u16,
    right_width: u16,
}

impl SplitColumns {
    fn of(area: Rect) -> SplitColumns {
        let center_width = LINE_NUMBER_COLS + 1 + GUTTER_COLS + 1 + LINE_NUMBER_COLS;
        assert!(
            area.width >= SPLIT_HARD_MIN_WIDTH,
            "ActiveLayout::Split requires diff width >= SPLIT_HARD_MIN_WIDTH"
        );
        let code_total = area.width - center_width;
        let left_width = code_total / 2;
        let right_width = code_total - left_width;
        let left_x = area.x;
        let old_number_x = left_x + left_width;
        let old_mark_x = old_number_x + LINE_NUMBER_COLS;
        let gutter_x = old_mark_x + 1;
        let new_mark_x = gutter_x + GUTTER_COLS;
        let new_number_x = new_mark_x + 1;
        let right_x = new_number_x + LINE_NUMBER_COLS;
        assert!(
            left_width > 0 && right_width > 0,
            "both split code columns are positive"
        );
        assert_eq!(
            right_x + right_width,
            area.right(),
            "split columns tile diff area"
        );
        SplitColumns {
            left_x,
            left_width,
            old_number_x,
            old_mark_x,
            gutter_x,
            new_mark_x,
            new_number_x,
            right_x,
            right_width,
        }
    }
}

#[derive(Debug)]
struct RibbonBatch {
    first_row: usize,
    rows: Vec<Vec<RibbonCell>>,
}

impl RibbonBatch {
    fn visible_diff_span(
        visible_plan_rows: &[DisplayRow],
        visible_rows: usize,
    ) -> Option<(usize, usize)> {
        assert!(
            visible_plan_rows.len() <= visible_rows,
            "visible display rows fit viewport height"
        );
        let mut diff_span: Option<(usize, usize)> = None;
        for &disp_row in visible_plan_rows {
            if let DisplayRow::Diff(row_index) = disp_row {
                diff_span = Some(match diff_span {
                    None => (row_index, row_index),
                    Some((first, last)) => {
                        assert_eq!(
                            last.checked_add(1),
                            Some(row_index),
                            "display plan diff rows are consecutive"
                        );
                        (first, row_index)
                    }
                });
            }
        }
        let (first_row, last_row) = diff_span?;
        let span_rows = last_row - first_row + 1;
        assert!(
            span_rows <= visible_rows,
            "visible diff rows fit in viewport"
        );
        Some((first_row, span_rows))
    }

    fn cached<'a>(
        cache: &'a mut Option<(RibbonCellCacheKey, RibbonBatch)>,
        ribbons: &[Ribbon],
        diff_revision: NonZeroU64,
        first_row: usize,
        span_rows: usize,
    ) -> &'a RibbonBatch {
        let key = RibbonCellCacheKey {
            diff_revision,
            first_row,
            span_rows,
        };
        let hit = cache
            .as_ref()
            .is_some_and(|(cached_key, _)| *cached_key == key);
        if !hit {
            let rows = rasterize_cells(
                ribbons,
                first_row,
                span_rows,
                GUTTER_COLS,
                RIBBON_CELL_PALETTE,
            );
            assert_eq!(
                rows.len(),
                span_rows,
                "rasterized ribbon grid matches diff row span"
            );
            *cache = Some((key, RibbonBatch { first_row, rows }));
        }
        &cache.as_ref().expect("ribbon batch cached").1
    }

    fn row(&self, row_index: usize) -> &[RibbonCell] {
        assert!(
            row_index >= self.first_row,
            "diff row precedes rasterized ribbon batch"
        );
        let offset = row_index - self.first_row;
        assert!(
            offset < self.rows.len(),
            "diff row exceeds rasterized ribbon batch"
        );
        &self.rows[offset]
    }
}

enum CommentDiffLayout<'a> {
    Unified,
    SplitTooNarrow,
    SplitCommentOnly,
    Split {
        columns: SplitColumns,
        ribbons: &'a RibbonBatch,
    },
}

fn draw_with_comment_boxes(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    revision: NonZeroU64,
    loaded: Option<&LoadedFindings>,
    local_comments: &CommentBuffer,
    comment_anchors: &[FindingAnchor],
    plan: &DisplayPlan,
    display_scroll: usize,
    selected_finding: Option<&FindingId>,
    focused: bool,
    cached_ribbon_cells: &mut Option<(RibbonCellCacheKey, RibbonBatch)>,
    shortcuts: SingleKeyShortcuts,
) {
    if area.is_empty() {
        return;
    }
    let visible_rows = usize::from(area.height);
    let end = display_scroll
        .saturating_add(visible_rows)
        .min(plan.rows.len());
    let Some(visible_plan_rows) = plan.rows.get(display_scroll..end) else {
        return;
    };
    assert!(
        visible_plan_rows.len() <= visible_rows,
        "visible display rows fit viewport height"
    );
    let finding_hint = menu::pane_hints(" i edit · t tag · x skip ", shortcuts);
    let comment_hint = menu::pane_hints(" i edit · Del delete · C list · S send ", shortcuts);
    let selection = viewer.selection_range();
    let matcher = viewer.active_search_matcher();
    let search = matcher.as_ref();
    let diff_layout = match viewer.active_layout() {
        ActiveLayout::Unified => CommentDiffLayout::Unified,
        ActiveLayout::Split if area.width < SPLIT_HARD_MIN_WIDTH => {
            CommentDiffLayout::SplitTooNarrow
        }
        ActiveLayout::Split => {
            let columns = SplitColumns::of(area);
            match RibbonBatch::visible_diff_span(visible_plan_rows, visible_rows) {
                Some((first_row, span_rows)) => {
                    let ribbons = RibbonBatch::cached(
                        cached_ribbon_cells,
                        &viewer.split().ribbons,
                        revision,
                        first_row,
                        span_rows,
                    );
                    CommentDiffLayout::Split { columns, ribbons }
                }
                None => CommentDiffLayout::SplitCommentOnly,
            }
        }
    };

    for (offset, &disp_row) in visible_plan_rows.iter().enumerate() {
        let y_offset = u16::try_from(offset).expect("visible row offset fits u16");
        let y = area.y + y_offset;
        match disp_row {
            DisplayRow::Diff(row_index) => {
                let is_cursor =
                    focused && !viewer.is_tree_focused() && row_index == viewer.cursor();
                let is_selected = selection
                    .as_ref()
                    .is_some_and(|range| range.contains(&row_index));
                match &diff_layout {
                    CommentDiffLayout::Split { columns, ribbons } => {
                        draw_split_single_row(
                            buffer,
                            area,
                            *columns,
                            y,
                            viewer,
                            row_index,
                            is_cursor,
                            is_selected,
                            search,
                            Some(ribbons.row(row_index)),
                        );
                    }
                    CommentDiffLayout::SplitTooNarrow => {}
                    CommentDiffLayout::SplitCommentOnly => {
                        unreachable!("visible diff row has a rasterized ribbon batch");
                    }
                    CommentDiffLayout::Unified => draw_unified_single_row(
                        buffer,
                        area,
                        y,
                        viewer,
                        row_index,
                        is_cursor,
                        is_selected,
                        search,
                    ),
                }
            }
            DisplayRow::CommentBox {
                box_index,
                line_index,
            } => {
                assert!(box_index < plan.boxes.len());
                let rendered = &plan.boxes[box_index];
                let row_area = Rect::new(area.x, y, area.width, 1);
                match rendered.content {
                    BoxContent::Finding(finding_index) => {
                        if let Some(loaded) = loaded
                            && let Some(finding) = loaded.report.findings().get(finding_index)
                        {
                            let is_selected = selected_finding.is_some_and(|id| id == finding.id());
                            let inactive_border_fg = if finding.is_terminal() {
                                moonlight::GREEN
                            } else if !finding.is_picked() {
                                moonlight::MUTE
                            } else {
                                moonlight::BLUE
                            };
                            let body_fg = if finding.is_skipped() {
                                moonlight::MUTE
                            } else {
                                moonlight::TEXT
                            };
                            draw_rounded_comment_box_line(
                                buffer,
                                row_area,
                                rendered,
                                line_index,
                                is_selected && focused,
                                CommentBoxStyle {
                                    inactive_border_fg,
                                    active_hint: &finding_hint,
                                    body_fg,
                                },
                                || finding_comment_box_header(finding, rendered.out_of_diff),
                            );
                        }
                    }
                    BoxContent::LocalComment(comment_index) => {
                        if let Some(comment) = local_comments.comments().get(comment_index) {
                            let active = focused
                                && !viewer.is_tree_focused()
                                && comment_anchors
                                    .get(comment_index)
                                    .and_then(|anchor| anchor.diff_row())
                                    == Some(viewer.cursor());
                            draw_rounded_comment_box_line(
                                buffer,
                                row_area,
                                rendered,
                                line_index,
                                active,
                                CommentBoxStyle {
                                    inactive_border_fg: moonlight::CYAN,
                                    active_hint: &comment_hint,
                                    body_fg: moonlight::TEXT,
                                },
                                || local_comment_box_header(comment, rendered.out_of_diff),
                            );
                        }
                    }
                }
            }
        }
    }
}

fn draw_split_single_row(
    buffer: &mut Buffer,
    area: Rect,
    columns: SplitColumns,
    y: u16,
    viewer: &Viewer,
    row_index: usize,
    is_cursor: bool,
    is_selected: bool,
    search: Option<&SearchMatcher>,
    ribbon_cells: Option<&[RibbonCell]>,
) {
    let Some(row) = viewer.split().rows.get(row_index) else {
        return;
    };
    match row {
        SplitLine::FileHeader { file } => {
            draw_file_banner(
                buffer,
                Rect::new(area.x, y, area.width, 1),
                viewer,
                *file,
                header_state(viewer, row_index, is_cursor),
            );
        }
        SplitLine::BinaryNotice { .. } => {
            buffer.set_stringn(
                columns.left_x,
                y,
                "Binary file changed",
                usize::from(columns.left_width),
                Style::new().fg(moonlight::YELLOW),
            );
            buffer.set_stringn(
                columns.right_x,
                y,
                "Binary file changed",
                usize::from(columns.right_width),
                Style::new().fg(moonlight::YELLOW),
            );
        }
        SplitLine::Pair(pair) => {
            let patch = viewer.patch();
            if let Some(left) = pair.left() {
                draw_split_pane_row(
                    buffer,
                    Rect::new(columns.left_x, y, columns.left_width, 1),
                    columns.old_number_x,
                    columns.old_mark_x,
                    SplitPaneRow::from_left(left, patch),
                    is_cursor,
                    is_selected,
                    search,
                );
            }
            if let Some(right) = pair.right() {
                draw_split_pane_row(
                    buffer,
                    Rect::new(columns.right_x, y, columns.right_width, 1),
                    columns.new_number_x,
                    columns.new_mark_x,
                    SplitPaneRow::from_right(right, patch),
                    is_cursor,
                    is_selected,
                    search,
                );
            }
            if let Some(cells) = ribbon_cells {
                for (column, cell) in cells.iter().enumerate() {
                    let col_offset = u16::try_from(column).expect("gutter column offset fits u16");
                    let x = columns.gutter_x + col_offset;
                    if x < area.right() {
                        let mut style = Style::new();
                        if let Some(fg) = cell.fg {
                            style = style.fg(Color::Rgb(fg.r, fg.g, fg.b));
                        }
                        if let Some(bg) = cell.bg {
                            style = style.bg(Color::Rgb(bg.r, bg.g, bg.b));
                        }
                        let mut utf8 = [0u8; 4];
                        buffer.set_string(x, y, cell.glyph.encode_utf8(&mut utf8), style);
                    }
                }
            }
        }
    }
}

fn draw_unified_single_row(
    buffer: &mut Buffer,
    area: Rect,
    y: u16,
    viewer: &Viewer,
    row_index: usize,
    is_cursor: bool,
    is_selected: bool,
    search: Option<&SearchMatcher>,
) {
    let Some(row) = viewer.unified().rows.get(row_index) else {
        return;
    };
    let row_mark = crate::indicators::DiffRowMark::of(is_cursor, is_selected);
    let prefix_width = LINE_NUMBER_COLS + 1 + LINE_NUMBER_COLS + 3;
    let (old_text, new_text, marker, marker_fg, base_bg, emphasis_bg, text, syntax, emphasis) =
        match row {
            UnifiedRow::FileHeader { file } => {
                draw_file_banner(
                    buffer,
                    Rect::new(area.x, y, area.width, 1),
                    viewer,
                    *file,
                    header_state(viewer, row_index, is_cursor),
                );
                return;
            }
            UnifiedRow::HunkHeader { text, .. } => {
                let state = header_state(viewer, row_index, is_cursor);
                let bg = header_ground(state);
                fill_row(
                    buffer,
                    Rect::new(area.x, y, area.width, 1),
                    Style::new().bg(bg),
                );
                let shown = sidebar::cut(
                    text,
                    usize::from(area.width).saturating_sub(moonlight::SELECTION_GUTTER),
                );
                let line = moonlight::selection_line(
                    Line::from(Span::styled(shown, Style::new().fg(moonlight::CYAN).bg(bg))),
                    state,
                    bg,
                );
                buffer.set_line(area.x, y, &line, area.width);
                return;
            }
            UnifiedRow::BinaryNotice { .. } => {
                buffer.set_stringn(
                    area.x,
                    y,
                    " Binary file changed",
                    usize::from(area.width),
                    Style::new().fg(moonlight::YELLOW),
                );
                return;
            }
            UnifiedRow::Context {
                old_line,
                new_line,
                at,
            } => {
                let patch = viewer.patch();
                let line = at.get(patch);
                (
                    format_line_number(*old_line),
                    format_line_number(*new_line),
                    " ",
                    moonlight::MUTE,
                    row_bg(Color::Reset, is_cursor, is_selected),
                    None,
                    line.text.as_str(),
                    at.syntax(patch),
                    &[][..],
                )
            }
            UnifiedRow::Deleted { old_line, at } => {
                let patch = viewer.patch();
                let line = at.get(patch);
                (
                    format_line_number(*old_line),
                    blank_line_number(),
                    "-",
                    moonlight::RED,
                    row_bg(DEL_BG, is_cursor, is_selected),
                    Some(DEL_EMPH_BG),
                    line.text.as_str(),
                    at.syntax(patch),
                    at.emphasis(patch),
                )
            }
            UnifiedRow::Added { new_line, at } => {
                let patch = viewer.patch();
                let line = at.get(patch);
                (
                    blank_line_number(),
                    format_line_number(*new_line),
                    "+",
                    moonlight::GREEN,
                    row_bg(ADD_BG, is_cursor, is_selected),
                    Some(ADD_EMPH_BG),
                    line.text.as_str(),
                    at.syntax(patch),
                    at.emphasis(patch),
                )
            }
        };

    if base_bg != Color::Reset {
        fill_row(
            buffer,
            Rect::new(area.x, y, area.width, 1),
            Style::new().bg(base_bg),
        );
    }
    let gutter = moonlight::line_on(
        Line::from(vec![
            Span::styled(old_text, Style::new().fg(moonlight::MUTE).bg(base_bg)),
            Span::styled(
                row_mark.glyph(),
                Style::new()
                    .fg(ACCENT)
                    .bg(base_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(new_text, Style::new().fg(moonlight::MUTE).bg(base_bg)),
            Span::styled(" ", Style::new().bg(base_bg)),
            Span::styled(
                marker,
                Style::new()
                    .fg(marker_fg)
                    .bg(base_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", Style::new().bg(base_bg)),
        ]),
        base_bg,
    );
    buffer.set_line(area.x, y, &gutter, area.width.min(prefix_width));
    if area.width <= prefix_width {
        return;
    }
    let code_rect = Rect::new(area.x + prefix_width, y, area.width - prefix_width, 1);
    draw_styled_code(
        buffer,
        code_rect,
        text,
        syntax,
        emphasis,
        base_bg,
        emphasis_bg,
        search,
    );
}

struct CommentBoxHeader {
    title: String,
    badges: Vec<(Cow<'static, str>, Color)>,
}

#[derive(Clone, Copy)]
struct CommentBoxStyle<'a> {
    inactive_border_fg: Color,
    active_hint: &'a str,
    body_fg: Color,
}

fn finding_comment_box_header(finding: &ReviewFinding, out_of_diff: bool) -> CommentBoxHeader {
    let checkbox = if finding.is_terminal() {
        "[✓]"
    } else if finding.is_picked() {
        "[x]"
    } else {
        "[ ]"
    };
    let mut title = format!(
        " {checkbox} {} · {}",
        finding.id(),
        finding.location_label()
    );
    if finding.side() == DiffSide::Left {
        title.push_str(" [LEFT]");
    }
    write!(title, " · {}", finding.skill()).expect("writing to String is infallible");
    let mut badges = Vec::new();
    if out_of_diff {
        badges.push((Cow::Borrowed(" ⚠ line not in diff"), moonlight::YELLOW));
    }
    if finding.is_edited() {
        badges.push((Cow::Borrowed(" [edited]"), moonlight::CYAN));
    }
    if let Some(sha) = finding.fixed_sha() {
        badges.push((
            Cow::Owned(format!(" [fixed in {}]", short_sha(sha))),
            moonlight::GREEN,
        ));
    }
    if let Some(reason) = finding.not_fixed_reason() {
        badges.push((
            Cow::Owned(format!(
                " [not fixed: {}]",
                sidebar::cut(reason.as_str(), 28)
            )),
            moonlight::YELLOW,
        ));
    }
    if finding.is_posted() {
        badges.push((Cow::Borrowed(" [posted]"), moonlight::GREEN));
    }
    if let Some(url) = finding.issue_url() {
        badges.push((
            Cow::Owned(format!(" [filed: {}]", url.issue_number())),
            moonlight::GREEN,
        ));
    }
    CommentBoxHeader { title, badges }
}

fn local_comment_box_header(comment: &InlineComment, out_of_diff: bool) -> CommentBoxHeader {
    let title = format!(
        " [note] {} · {}",
        comment.id(),
        comment.anchor().location_label()
    );
    let mut badges = Vec::new();
    if out_of_diff {
        badges.push((Cow::Borrowed(" ⚠ line not in diff"), moonlight::YELLOW));
    }
    CommentBoxHeader { title, badges }
}

fn draw_rounded_comment_box_line(
    buffer: &mut Buffer,
    row_area: Rect,
    rendered: &RenderedBox,
    line_index: usize,
    active: bool,
    style: CommentBoxStyle<'_>,
    build_header: impl FnOnce() -> CommentBoxHeader,
) {
    assert!(line_index < rendered.height());
    if row_area.width < 6 {
        return;
    }
    let (box_x, box_w) = if row_area.width >= 8 {
        (row_area.x + 1, row_area.width - 2)
    } else {
        (row_area.x, row_area.width)
    };
    let box_rect = Rect::new(box_x, row_area.y, box_w, 1);
    let bg = moonlight::SURFACE;
    let border_fg = if active {
        ACCENT
    } else if rendered.out_of_diff {
        moonlight::YELLOW
    } else {
        style.inactive_border_fg
    };
    let border_style = if active {
        Style::new()
            .fg(border_fg)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(border_fg).bg(bg)
    };
    fill_row(buffer, box_rect, Style::new().bg(bg));
    let inner_width = usize::from(box_w).saturating_sub(2);
    let last_line = rendered.height().saturating_sub(1);

    if line_index == 0 {
        let CommentBoxHeader { title, badges } = build_header();
        let badges_width: usize = badges.iter().map(|(text, _)| text.width()).sum();
        let title_room = inner_width.saturating_sub(badges_width + 3);
        let shown_title = sidebar::cut(&title, title_room);
        let used = 1 + shown_title.width() + badges_width + 1;
        let fill_dashes = inner_width.saturating_sub(used);

        let mut spans = vec![
            Span::styled("╭─", border_style),
            Span::styled(
                shown_title,
                Style::new()
                    .fg(if active { ACCENT } else { moonlight::TEXT })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        for (badge, color) in badges {
            spans.push(Span::styled(
                badge,
                Style::new().fg(color).bg(bg).add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(Span::styled(" ", Style::new().bg(bg)));
        if fill_dashes > 0 {
            spans.push(Span::styled("─".repeat(fill_dashes), border_style));
        }
        spans.push(Span::styled("╮", border_style));
        buffer.set_line(box_x, row_area.y, &Line::from(spans), box_w);
    } else if line_index == last_line {
        let hint = if active { style.active_hint } else { "" };
        let line = if !hint.is_empty() && inner_width >= hint.width() + 2 {
            let right_dashes = inner_width.saturating_sub(hint.width() + 1);
            Line::from(vec![
                Span::styled("╰─", border_style),
                Span::styled(hint, Style::new().fg(moonlight::MUTE).bg(bg)),
                Span::styled("─".repeat(right_dashes), border_style),
                Span::styled("╯", border_style),
            ])
        } else {
            Line::from(vec![
                Span::styled("╰", border_style),
                Span::styled("─".repeat(inner_width), border_style),
                Span::styled("╯", border_style),
            ])
        };
        buffer.set_line(box_x, row_area.y, &line, box_w);
    } else {
        let body_idx = line_index - 1;
        let text = rendered.body_lines.get(body_idx).map_or("", String::as_str);
        let text_room = inner_width.saturating_sub(2);
        assert_eq!(text_room, comment_box_text_cols(row_area.width));
        let shown = sidebar::cut(text, text_room);
        let pad = text_room.saturating_sub(shown.width());
        let line = Line::from(vec![
            Span::styled("│ ", border_style),
            Span::styled(shown, Style::new().fg(style.body_fg).bg(bg)),
            Span::styled(" ".repeat(pad), Style::new().bg(bg)),
            Span::styled(" │", border_style),
        ]);
        buffer.set_line(box_x, row_area.y, &line, box_w);
    }
}

fn draw_split(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    revision: NonZeroU64,
    focused: bool,
    kitty: Option<KittyTarget>,
    cached_ribbon: &mut Option<(RibbonCacheKey, Option<Arc<RibbonImage>>)>,
    cached_ribbon_cells: &mut Option<(RibbonCellCacheKey, RibbonBatch)>,
) -> Option<RibbonOverlay> {
    if area.is_empty() {
        return None;
    }
    let columns = SplitColumns::of(area);
    let visible_rows = usize::from(area.height);
    let selection = viewer.selection_range();
    let matcher = viewer.active_search_matcher();
    let search = matcher.as_ref();
    let fallback_batch = if kitty.is_some() {
        None
    } else {
        Some(RibbonBatch::cached(
            cached_ribbon_cells,
            &viewer.split().ribbons,
            revision,
            viewer.scroll(),
            visible_rows,
        ))
    };

    for offset in 0..visible_rows {
        let row_index = viewer.scroll() + offset;
        if row_index >= viewer.split().rows.len() {
            break;
        }
        let y_offset = u16::try_from(offset).expect("visible row offset fits u16");
        let y = area.y + y_offset;
        let is_cursor = focused && !viewer.is_tree_focused() && row_index == viewer.cursor();
        let is_selected = selection
            .as_ref()
            .is_some_and(|range| range.contains(&row_index));
        let ribbon_cells = fallback_batch.map(|batch| batch.row(row_index));
        draw_split_single_row(
            buffer,
            area,
            columns,
            y,
            viewer,
            row_index,
            is_cursor,
            is_selected,
            search,
            ribbon_cells,
        );
    }

    let kitty = kitty?;
    let gutter_rect = RibbonRect::from_rect(Rect::new(
        columns.gutter_x,
        area.y,
        GUTTER_COLS,
        area.height,
    ))?;
    let key = RibbonCacheKey {
        rect: gutter_rect,
        scroll: viewer.scroll(),
        revision,
        canvas: kitty.canvas,
    };
    let image = match cached_ribbon {
        Some((cached_key, cached_image)) if *cached_key == key => cached_image.clone(),
        _ => {
            let built = rasterize_rgba(
                &viewer.split().ribbons,
                viewer.scroll(),
                visible_rows,
                GUTTER_COLS,
                kitty.canvas.cell_px,
                kitty.canvas.palette,
            )
            .map(Arc::new);
            *cached_ribbon = Some((key, built.clone()));
            built
        }
    }?;
    Some(RibbonOverlay {
        image_id: kitty.image_id,
        rect: gutter_rect,
        key,
        image,
    })
}

fn draw_line_number_and_bg(
    buffer: &mut Buffer,
    code_rect: Rect,
    number_x: u16,
    mark_x: u16,
    base_bg: Color,
    number_fg: Color,
    line_number: Option<u32>,
    is_cursor: bool,
    is_selected: bool,
) {
    if base_bg != Color::Reset {
        fill_row(buffer, code_rect, Style::new().bg(base_bg));
        fill_row(
            buffer,
            Rect::new(number_x, code_rect.y, LINE_NUMBER_COLS, 1),
            Style::new().bg(base_bg),
        );
    }
    if let Some(number) = line_number {
        let number_text = format_line_number(number);
        let mut style = moonlight::on(number_fg, base_bg);
        if is_cursor {
            style = style.add_modifier(Modifier::BOLD);
        }
        buffer.set_stringn(
            number_x,
            code_rect.y,
            &number_text,
            usize::from(LINE_NUMBER_COLS),
            style,
        );
    }
    let mark = crate::indicators::DiffRowMark::of(is_cursor, is_selected);
    if mark.is_active() {
        buffer.set_stringn(
            mark_x,
            code_rect.y,
            mark.glyph(),
            1,
            moonlight::on(ACCENT, base_bg).add_modifier(Modifier::BOLD),
        );
    }
}

fn format_line_number(number: u32) -> String {
    let cols = usize::from(LINE_NUMBER_COLS);
    if number < 100_000 {
        format!("{number:>cols$}")
    } else {
        let tail = number % 10_000;
        format!("…{tail:04}")
    }
}

fn blank_line_number() -> String {
    " ".repeat(usize::from(LINE_NUMBER_COLS))
}

#[derive(Clone, Copy)]
enum SplitPaneRow<'a> {
    Code {
        line: u32,
        text: &'a str,
        syntax: &'a [TokenSpan],
        emphasis: &'a [ByteSpan],
        base_bg: Color,
        number_fg: Color,
        emphasis_bg: Option<Color>,
    },
    HunkHeader {
        text: &'a str,
    },
}

impl<'a> SplitPaneRow<'a> {
    fn from_left(row: &'a LeftRow, patch: &'a Patch) -> Self {
        match row {
            LeftRow::Deleted { line, at } => Self::Code {
                line: *line,
                text: &at.get(patch).text,
                syntax: at.syntax(patch),
                emphasis: at.emphasis(patch),
                base_bg: DEL_BG,
                number_fg: moonlight::RED,
                emphasis_bg: Some(DEL_EMPH_BG),
            },
            LeftRow::Context { line, at } => Self::context(*line, *at, patch),
            LeftRow::HunkHeader { text, .. } => Self::HunkHeader { text },
        }
    }

    fn from_right(row: &'a RightRow, patch: &'a Patch) -> Self {
        match row {
            RightRow::Added { line, at } => Self::Code {
                line: *line,
                text: &at.get(patch).text,
                syntax: at.syntax(patch),
                emphasis: at.emphasis(patch),
                base_bg: ADD_BG,
                number_fg: moonlight::GREEN,
                emphasis_bg: Some(ADD_EMPH_BG),
            },
            RightRow::Context { line, at } => Self::context(*line, *at, patch),
            RightRow::HunkHeader { text, .. } => Self::HunkHeader { text },
        }
    }

    fn context(line: u32, at: ContextRef, patch: &'a Patch) -> Self {
        Self::Code {
            line,
            text: &at.get(patch).text,
            syntax: at.syntax(patch),
            emphasis: &[],
            base_bg: Color::Reset,
            number_fg: moonlight::MUTE,
            emphasis_bg: None,
        }
    }
}

fn draw_split_pane_row(
    buffer: &mut Buffer,
    code_rect: Rect,
    number_x: u16,
    mark_x: u16,
    row: SplitPaneRow<'_>,
    is_cursor: bool,
    is_selected: bool,
    search: Option<&SearchMatcher>,
) {
    match row {
        SplitPaneRow::Code {
            line,
            text,
            syntax,
            emphasis,
            base_bg,
            number_fg,
            emphasis_bg,
        } => {
            let base_bg = row_bg(base_bg, is_cursor, is_selected);
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                mark_x,
                base_bg,
                number_fg,
                Some(line),
                is_cursor,
                is_selected,
            );
            draw_styled_code(
                buffer,
                code_rect,
                text,
                syntax,
                emphasis,
                base_bg,
                emphasis_bg,
                search,
            );
        }
        SplitPaneRow::HunkHeader { text } => {
            let base_bg = moonlight::SURFACE;
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                mark_x,
                base_bg,
                moonlight::CYAN,
                None,
                is_cursor,
                is_selected,
            );
            let shown = sidebar::cut(text, usize::from(code_rect.width));
            buffer.set_stringn(
                code_rect.x,
                code_rect.y,
                &shown,
                usize::from(code_rect.width),
                Style::new().fg(moonlight::CYAN).bg(base_bg),
            );
        }
    }
}

fn draw_unified(buffer: &mut Buffer, area: Rect, viewer: &Viewer, focused: bool) {
    let visible_rows = usize::from(area.height);
    let selection = viewer.selection_range();
    let matcher = viewer.active_search_matcher();
    let search = matcher.as_ref();

    for offset in 0..visible_rows {
        let row_index = viewer.scroll() + offset;
        if row_index >= viewer.unified().rows.len() {
            break;
        }
        let y_offset = u16::try_from(offset).expect("visible row offset fits u16");
        let y = area.y + y_offset;
        let is_cursor = focused && !viewer.is_tree_focused() && row_index == viewer.cursor();
        let is_selected = selection
            .as_ref()
            .is_some_and(|range| range.contains(&row_index));
        draw_unified_single_row(
            buffer,
            area,
            y,
            viewer,
            row_index,
            is_cursor,
            is_selected,
            search,
        );
    }
}

fn header_state(viewer: &Viewer, row_index: usize, is_cursor: bool) -> moonlight::SelectionState {
    if is_cursor {
        moonlight::SelectionState::Focused
    } else if row_index == viewer.cursor() {
        moonlight::SelectionState::Resting
    } else {
        moonlight::SelectionState::None
    }
}

const fn header_ground(state: moonlight::SelectionState) -> Color {
    match state {
        moonlight::SelectionState::Focused => moonlight::SELECTION_FOCUSED,
        moonlight::SelectionState::Resting | moonlight::SelectionState::None => moonlight::SURFACE,
    }
}

fn draw_file_banner(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    file_index: usize,
    state: moonlight::SelectionState,
) {
    assert!(
        file_index < viewer.patch().files.len(),
        "banner file index in bounds"
    );
    let file = &viewer.patch().files[file_index];
    let bg = header_ground(state);
    fill_row(buffer, area, Style::new().bg(bg));
    let seen = viewer.is_viewed(file_index);
    let badge = if seen { "✓" } else { file.status().badge() };
    let badge_color = if seen {
        moonlight::GREEN
    } else {
        moonlight::YELLOW
    };
    let line = moonlight::selection_line(
        Line::from(vec![
            Span::styled(
                format!("{badge} "),
                Style::new()
                    .fg(badge_color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                file.path().as_str().to_owned(),
                Style::new()
                    .fg(moonlight::TEXT)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  +{}", file.added),
                Style::new().fg(moonlight::GREEN).bg(bg),
            ),
            Span::styled(
                format!(" -{}", file.deleted),
                Style::new().fg(moonlight::RED).bg(bg),
            ),
        ]),
        state,
        bg,
    );
    buffer.set_line(area.x, area.y, &line, area.width);
}

fn draw_styled_code(
    buffer: &mut Buffer,
    rect: Rect,
    text: &str,
    syntax: &[TokenSpan],
    emphasis: &[ByteSpan],
    base_bg: Color,
    emphasis_bg: Option<Color>,
    search: Option<&SearchMatcher>,
) {
    if rect.is_empty() || text.is_empty() {
        return;
    }
    let search_range = search.and_then(|matcher| matcher.find_in(text));
    let max_cols = usize::from(rect.width);
    let mut column = 0usize;
    let mut syntax_index = 0usize;
    let mut emphasis_index = 0usize;
    let mut cached_fg: Option<(Color, Color, Color)> = None;

    for (byte_index, ch) in text.char_indices() {
        let (display, char_width) = if ch == '\t' {
            ("    ", 4)
        } else if ch.is_control() {
            continue;
        } else {
            ("", ch.width().unwrap_or(0))
        };
        if char_width == 0 {
            continue;
        }
        if column + char_width > max_cols {
            if max_cols >= 1 && column < max_cols {
                let tail = u16::try_from(max_cols - 1).expect("rect width fits u16");
                buffer.set_string(
                    rect.x + tail,
                    rect.y,
                    "…",
                    moonlight::on(moonlight::MUTE, base_bg),
                );
            }
            break;
        }
        while syntax_index < syntax.len() && syntax[syntax_index].end <= byte_index {
            syntax_index += 1;
        }
        while emphasis_index < emphasis.len() && emphasis[emphasis_index].end <= byte_index {
            emphasis_index += 1;
        }
        let role = syntax
            .get(syntax_index)
            .filter(|span| byte_index >= span.start && byte_index < span.end)
            .map_or(SyntaxRole::Plain, |span| span.role);
        let in_emphasis = emphasis_bg.is_some()
            && emphasis
                .get(emphasis_index)
                .is_some_and(|span| byte_index >= span.start && byte_index < span.end);
        let in_search = search_range
            .as_ref()
            .is_some_and(|range| range.contains(&byte_index));
        let bg = if in_search {
            SEARCH_BG
        } else if in_emphasis {
            emphasis_bg.unwrap_or(base_bg)
        } else {
            base_bg
        };
        let raw_fg = if in_search {
            moonlight::YELLOW
        } else {
            role_color(role)
        };
        let fg = match cached_fg {
            Some((cached_raw, cached_ground, resolved))
                if cached_raw == raw_fg && cached_ground == bg =>
            {
                resolved
            }
            _ => {
                let resolved = moonlight::readable_on(raw_fg, bg);
                cached_fg = Some((raw_fg, bg, resolved));
                resolved
            }
        };
        let mut style = Style::new().fg(fg).bg(bg);
        if in_emphasis {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if in_search {
            style = style.add_modifier(Modifier::BOLD);
        }
        let x_offset = u16::try_from(column).expect("code column fits u16");
        let x = rect.x + x_offset;
        if display.is_empty() {
            let mut utf8 = [0u8; 4];
            buffer.set_string(x, rect.y, ch.encode_utf8(&mut utf8), style);
        } else {
            buffer.set_string(x, rect.y, display, style);
        }
        column += char_width;
    }
}

fn role_color(role: SyntaxRole) -> Color {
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

fn row_bg(base: Color, is_cursor: bool, is_selected: bool) -> Color {
    if is_selected {
        SELECT_BG
    } else if is_cursor {
        if base == Color::Reset {
            CURSOR_BG
        } else {
            base
        }
    } else {
        base
    }
}

fn fill_row(buffer: &mut Buffer, area: Rect, style: Style) {
    for x in area.left()..area.right() {
        if let Some(cell) = buffer.cell_mut((x, area.y)) {
            cell.set_symbol(" ");
            cell.set_style(style);
        }
    }
}

pub fn emit_kitty_ribbon(out: &mut impl io::Write, overlay: &RibbonOverlay) -> io::Result<()> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(overlay.image.rgba());
    let bytes = encoded.as_bytes();
    let row = overlay.rect.y.saturating_add(1);
    let col = overlay.rect.x.saturating_add(1);
    write!(out, "\x1b7\x1b[{row};{col}H")?;
    let mut offset = 0usize;
    let mut first = true;
    while offset < bytes.len() {
        let end = (offset + KITTY_CHUNK_BYTES).min(bytes.len());
        let more = u8::from(end < bytes.len());
        let chunk = std::str::from_utf8(&bytes[offset..end]).expect("base64 is ascii");
        if first {
            write!(
                out,
                "\x1b_Ga=T,f=32,s={},v={},c={},r={},i={},p=1,q=2,C=1,m={more};{chunk}\x1b\\",
                overlay.image.width(),
                overlay.image.height(),
                overlay.rect.width,
                overlay.rect.height,
                overlay.image_id,
            )?;
            first = false;
        } else {
            write!(out, "\x1b_Gm={more};{chunk}\x1b\\")?;
        }
        offset = end;
    }
    assert_eq!(offset, bytes.len(), "entire base64 payload emitted");
    write!(out, "\x1b8")
}

pub fn clear_kitty_ribbon(out: &mut impl io::Write, image_id: NonZeroU32) -> io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_findings::COMMENT_DELETED_NOTICE;

    const SAMPLE: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,4 @@
 fn main() {
-    let x = 1;
+    let x = 2;
 }
";

    fn rev(n: u64) -> NonZeroU64 {
        NonZeroU64::new(n).unwrap()
    }

    fn canvas_of(scheme: ColorScheme) -> KittyCanvas {
        KittyCanvas {
            cell_px: (NonZeroU16::new(8).unwrap(), NonZeroU16::new(16).unwrap()),
            palette: moonlight::ribbon_palette(scheme, Contrast::Standard),
        }
    }

    fn kitty_of(scheme: ColorScheme) -> KittyTarget {
        KittyTarget {
            canvas: canvas_of(scheme),
            image_id: KITTY_BASE_ID,
        }
    }

    fn kitty() -> KittyTarget {
        kitty_of(ColorScheme::Dark)
    }

    fn loaded_diff(patch: &str) -> Arc<LoadedDiff> {
        Arc::new(
            LoadedDiff::of_wire(ReadDiffResponse {
                base: "main".to_owned(),
                head: "feat".to_owned(),
                head_oid: None,
                patch: patch.as_bytes().to_vec(),
                truncated: false,
                untracked: Vec::new(),
            })
            .unwrap(),
        )
    }

    #[test]
    fn search_highlights_both_sides_while_editing_and_after_commit() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        for width in [160, 60] {
            let area = Rect::new(0, 0, width, 12);
            pane.draw(&mut Buffer::empty(area), area, true, None);
            for ch in "/LET".chars() {
                pane.key(&KeyEvent::from(KeyCode::Char(ch)));
            }
            for key in [KeyCode::Enter, KeyCode::Esc] {
                let mut buffer = Buffer::empty(area);
                pane.draw(&mut buffer, area, true, None);
                let highlighted: String = buffer
                    .content()
                    .iter()
                    .filter(|cell| cell.bg == SEARCH_BG)
                    .map(ratatui::buffer::Cell::symbol)
                    .collect();
                assert_eq!(highlighted, "letlet");
                pane.key(&KeyEvent::from(key));
            }
        }
    }

    #[test]
    fn both_layouts_draw_syntax_and_word_emphasis_and_decorate_only_visible_lines() {
        let mut patch = SAMPLE.to_owned();
        patch.push_str("@@ -100,200 +100,200 @@\n");
        for _ in 0..200 {
            patch.push_str(" let hidden = 1;\n");
        }
        for width in [160, 60] {
            let loaded = loaded_diff(&patch);
            let mut pane = ReviewPane::loading();
            assert!(pane.loaded(Ok(Arc::clone(&loaded)), rev(1)));
            let area = Rect::new(0, 0, width, 12);
            let mut buffer = Buffer::empty(area);
            pane.draw(&mut buffer, area, true, None);

            let drawn = |symbol: &str, fg: Color, bg: Color| {
                area.positions().any(|position| {
                    let cell = &buffer[position];
                    cell.symbol() == symbol && cell.fg == fg && cell.bg == bg
                })
            };
            let number = role_color(SyntaxRole::Number);
            let keyword = role_color(SyntaxRole::Keyword);
            assert!(drawn("1", number, DEL_EMPH_BG), "deleted at width {width}");
            assert!(drawn("2", number, ADD_EMPH_BG), "added at width {width}");
            assert!(drawn("l", keyword, DEL_BG), "deleted at width {width}");
            assert!(drawn("l", keyword, ADD_BG), "added at width {width}");
            assert!(
                area.positions()
                    .any(|position| buffer[position].symbol() == "f"
                        && buffer[position].fg == keyword),
                "context at width {width}"
            );

            let hunks = loaded.patch().files[0].hunks();
            let lune_diff::Block::Context(lines) = &hunks[1].blocks[0] else {
                panic!("the second hunk is context");
            };
            assert!(
                !lines[199].is_syntax_cached(),
                "off-screen at width {width}"
            );
        }
    }

    #[test]
    fn draws_split_view_with_unicode_fallback_and_kitty_overlay() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert_eq!(pane.tab_label(), "review +1 -1");

        let area = Rect::new(0, 0, 110, 10);
        let mut buf = Buffer::empty(area);
        let (none, _) = pane.draw(&mut buf, area, true, None);
        assert!(none.is_none());
        let header: String = (0..area.width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(header.contains("main → feat"), "{header}");
        assert!(header.contains("+1 -1"), "{header}");

        let mut buf_kitty = Buffer::empty(area);
        let (overlay, _) = pane.draw(&mut buf_kitty, area, true, Some(kitty()));
        let overlay = overlay.expect("split review emits kitty ribbon overlay");
        assert_eq!(overlay.rect.width.get(), GUTTER_COLS);
        let mut wire = Vec::new();
        emit_kitty_ribbon(&mut wire, &overlay).unwrap();
        let wire = String::from_utf8(wire).unwrap();
        assert!(wire.contains("\x1b_Ga=T,f=32,"));
        assert!(wire.contains(",q=2,C=1,"));

        let second = pane
            .draw(&mut buf_kitty, area, true, Some(kitty()))
            .0
            .expect("cached overlay reuses rasterized image");
        assert!(Arc::ptr_eq(&overlay.image, &second.image));
    }

    #[test]
    fn stale_revision_does_not_overwrite_newer_loaded_or_failed_diff() {
        let mut pane = ReviewPane::loading();
        let newer = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1,3 @@
 a
+b
+c
";
        assert!(pane.loaded(Ok(loaded_diff(newer)), rev(5)));
        assert_eq!(pane.tab_label(), "review +2 -0");
        assert!(!pane.loaded(Ok(loaded_diff(SAMPLE)), rev(4)));
        assert_eq!(pane.tab_label(), "review +2 -0");

        let mut failed_pane = ReviewPane::loading();
        assert!(failed_pane.loaded(Err("newer failure".to_owned()), rev(5)));
        assert!(!failed_pane.loaded(Ok(loaded_diff(SAMPLE)), rev(4)));
        assert!(matches!(
            failed_pane.state,
            PaneState::Failed { revision, .. } if revision == rev(5)
        ));
    }

    #[test]
    fn keys_drive_explain_ask_and_narrow_pane_never_disagrees_on_layout() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        let area = Rect::new(0, 0, 110, 10);
        let mut buf = Buffer::empty(area);
        pane.draw(&mut buf, area, true, None);

        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        let explain = pane.key(&KeyEvent::from(KeyCode::Char('e')));
        assert!(matches!(explain, ReviewAction::Explain(ref ex) if ex.path() == "src/lib.rs"));
        let ask = pane.key(&KeyEvent::from(KeyCode::Char('?')));
        assert!(matches!(ask, ReviewAction::Ask(ref ex) if ex.path() == "src/lib.rs"));

        let narrow = Rect::new(0, 0, SPLIT_HARD_MIN_WIDTH - 1, 10);
        let mut narrow_buf = Buffer::empty(narrow);
        pane.draw(&mut narrow_buf, narrow, true, None);
        let header: String = (0..narrow.width)
            .map(|x| narrow_buf[(x, 0)].symbol())
            .collect();
        assert!(!header.contains("[split]"), "{header}");

        let mut clear_wire = Vec::new();
        clear_kitty_ribbon(&mut clear_wire, KITTY_BASE_ID).unwrap();
        assert_eq!(
            String::from_utf8(clear_wire).unwrap(),
            format!("\x1b_Ga=d,d=I,i={KITTY_BASE_ID},q=2\x1b\\")
        );
    }

    #[test]
    fn folded_directory_shows_collapsed_chevron_and_five_digit_lines_keep_unified_markers() {
        let patch = "\
diff --git a/crates/a/one.rs b/crates/a/one.rs
--- a/crates/a/one.rs
+++ a/crates/a/one.rs
@@ -10000,2 +10000,2 @@
-old_big();
+new_big();
 ctx();
diff --git a/crates/a/two.rs b/crates/a/two.rs
--- a/crates/a/two.rs
+++ a/crates/a/two.rs
@@ -1 +1,2 @@
 keep();
+more();
";
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(patch)), rev(1)));
        let area = Rect::new(0, 0, 120, 10);
        let mut buf = Buffer::empty(area);
        pane.draw(&mut buf, area, true, None);
        let row1: String = (0..28).map(|x| buf[(x, 1)].symbol()).collect();
        assert!(row1.contains('▾'), "{row1}");
        assert!(row1.contains("+2 -1"), "{row1}");
        assert_eq!(
            (buf[(28, 1)].symbol(), buf[(28, 1)].fg),
            ("│", moonlight::RULE)
        );
        moonlight::assert_buffer_contrast(&buf, "review tree and diff");
        let split_row: String = (29..120).map(|x| buf[(x, 3)].symbol()).collect();
        assert!(split_row.contains("10000"), "{split_row}");

        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert_eq!(
            pane.key(&KeyEvent::from(KeyCode::Char('e'))),
            ReviewAction::None
        );
        let mut tree_buf = Buffer::empty(area);
        pane.draw(&mut tree_buf, area, true, None);
        let tree_hints: String = (0..area.width)
            .map(|x| tree_buf[(x, area.height - 1)].symbol())
            .collect();
        assert!(tree_hints.contains("FILES"), "{tree_hints}");
        assert!(!tree_hints.contains("e explain"), "{tree_hints}");
        assert!(!tree_hints.contains("? ask"), "{tree_hints}");
        pane.key(&KeyEvent::from(KeyCode::Enter));
        let mut folded_buf = Buffer::empty(area);
        pane.draw(&mut folded_buf, area, true, None);
        let folded_row1: String = (0..28).map(|x| folded_buf[(x, 1)].symbol()).collect();
        assert!(folded_row1.contains('▸'), "{folded_row1}");

        pane.key(&KeyEvent::from(KeyCode::Tab));
        pane.key(&KeyEvent::from(KeyCode::Char('s')));
        let mut unified_buf = Buffer::empty(area);
        pane.draw(&mut unified_buf, area, true, None);
        let del_row: String = (29..80).map(|x| unified_buf[(x, 3)].symbol()).collect();
        assert!(del_row.contains("10000"), "{del_row}");
        assert!(del_row.contains(" - old_big();"), "{del_row}");
        assert_eq!(format_line_number(123_456), "…3456");

        let mut loading_pane = ReviewPane::loading();
        let mut loading_buf = Buffer::empty(area);
        loading_pane.draw(&mut loading_buf, area, true, None);
        let loading_hints: String = (0..area.width)
            .map(|x| loading_buf[(x, area.height - 1)].symbol())
            .collect();
        assert!(loading_hints.contains("r reload"), "{loading_hints}");
        assert!(!loading_hints.contains("e explain"), "{loading_hints}");

        pane.key(&KeyEvent::from(KeyCode::Char('/')));
        pane.key(&KeyEvent::from(KeyCode::Char('k')));
        pane.key(&KeyEvent::from(KeyCode::Enter));
        pane.key(&KeyEvent::from(KeyCode::Char('v')));
        pane.key(&KeyEvent::from(KeyCode::Tab));
        let mut tree_over_search_buf = Buffer::empty(area);
        pane.draw(&mut tree_over_search_buf, area, true, None);
        let tree_over_search: String = (0..area.width)
            .map(|x| tree_over_search_buf[(x, area.height - 1)].symbol())
            .collect();
        assert!(tree_over_search.contains("FILES"), "{tree_over_search}");
        pane.key(&KeyEvent::from(KeyCode::Char('v')));
        pane.key(&KeyEvent::from(KeyCode::Char('/')));
        pane.key(&KeyEvent::from(KeyCode::Esc));
        let mut after_esc_buf = Buffer::empty(area);
        pane.draw(&mut after_esc_buf, area, true, None);
        let after_esc: String = (0..area.width)
            .map(|x| after_esc_buf[(x, area.height - 1)].symbol())
            .collect();
        assert!(
            !after_esc.contains("FILES"),
            "Esc leaves FILES even after v and / in tree focus: {after_esc}"
        );
    }

    fn buffer_text(buf: &Buffer, area: Rect) -> String {
        let mut lines = Vec::new();
        for y in area.top()..area.bottom() {
            let row: String = (area.left()..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect();
            lines.push(row);
        }
        lines.join("\n")
    }

    fn sync_findings_from_disk(
        pane: &mut ReviewPane,
        dir: &std::path::Path,
        sha: &GitOid,
        force: bool,
    ) -> bool {
        let source = ReviewSource::Local(dir.to_path_buf());
        if !pane.needs_findings_sync(&source, sha, force) {
            return false;
        }
        let outcome = crate::review_findings::load_review_dir(dir, sha);
        pane.apply_findings_sync(source, sha.clone(), outcome, force)
    }

    fn key_and_apply_mutation(pane: &mut ReviewPane, key: &KeyEvent) -> ReviewAction {
        let action = pane.key(key);
        if let ReviewAction::MutateFindings(ref mutation) = action {
            let outcome = crate::review_findings::execute_review_mutation(mutation, None);
            let (_, notice) = pane.apply_mutation_result(mutation, outcome);
            if let Some(msg) = notice {
                return ReviewAction::Notice(msg);
            }
        }
        action
    }

    #[test]
    fn a_search_that_moves_the_cursor_off_a_finding_leaves_it_unselected() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{"head_sha":"{sha}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Magic constant 2","body":"named constant?"}}]}}"#
        );
        std::fs::write(dir.path().join("findings.md"), "# Review Findings\n").unwrap();
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        let area = Rect::new(0, 0, 110, 24);
        pane.draw(&mut Buffer::empty(area), area, true, None);

        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        assert_eq!(
            pane.current_finding_id().as_ref().map(FindingId::as_str),
            Some("f1")
        );

        pane.key(&KeyEvent::from(KeyCode::Char('/')));
        for ch in "main".chars() {
            pane.key(&KeyEvent::from(KeyCode::Char(ch)));
        }
        pane.key(&KeyEvent::from(KeyCode::Enter));

        assert_eq!(pane.current_finding_id(), None);
        pane.key(&KeyEvent::from(KeyCode::Char('x')));
        let saved = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(dir.path().join("review.json")).unwrap(),
        )
        .unwrap();
        assert!(saved.findings()[0].is_picked());
    }

    #[test]
    fn renders_comment_boxes_marks_off_diff_and_persists_edits_and_picks() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let findings_md =
            "# Review Findings\n\nUpdates `x` in `src/lib.rs` to 2.\n\n## Comments\n- f1\n";
        let review_json = format!(
            r#"{{
  "head_sha": "{sha}",
  "summary": "Fallback summary",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 2,
      "side": "RIGHT",
      "summary": "Magic constant 2",
      "body": "should this be a named constant?"
    }},
    {{
      "id": "f2",
      "tag": "comment",
      "skill": "illegal-states",
      "path": "src/lib.rs",
      "line": 99,
      "side": "RIGHT",
      "summary": "Stale line outside diff",
      "body": "this line moved out of the diff"
    }},
    {{
      "id": "f3",
      "tag": "follow-up",
      "skill": "illegal-states",
      "path": "src/lib.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "Extract main helper",
      "body": "follow-up: extract helper"
    }},
    {{
      "id": "f4",
      "tag": "drop",
      "skill": "both",
      "path": "src/lib.rs",
      "line": 2,
      "side": "LEFT",
      "summary": "Already covered"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("findings.md"), findings_md).unwrap();
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));

        let area = Rect::new(0, 0, 110, 24);
        let mut buf = Buffer::empty(area);
        pane.draw(&mut buf, area, true, None);
        let screen = buffer_text(&buf, area);
        assert!(
            screen.contains("should this be a named constant?"),
            "in-diff comment box is drawn under its line:\n{screen}"
        );
        assert!(
            screen.contains("⚠ line not in diff"),
            "off-diff comment box is clearly marked:\n{screen}"
        );
        assert!(
            screen.contains("findings 2/4 picked"),
            "header counts picked findings:\n{screen}"
        );

        let f1_id = FindingId::parse("f1").unwrap();
        assert!(pane.jump_to_finding_id(&f1_id));
        assert_eq!(
            pane.key(&KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT)),
            ReviewAction::OpenFindings {
                selected: Some(f1_id.clone())
            }
        );

        pane.key(&KeyEvent::from(KeyCode::Char('i')));
        assert!(pane.is_capturing_keys());
        pane.key(&KeyEvent::from(KeyCode::Enter));
        assert!(pane.paste("second line of draft"));
        let edit_action = key_and_apply_mutation(
            &mut pane,
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        assert!(matches!(edit_action, ReviewAction::MutateFindings(_)));
        assert!(!pane.is_capturing_keys());

        let saved_json = std::fs::read_to_string(dir.path().join("review.json")).unwrap();
        let saved_report = lune_domain::reviews::ReviewReport::parse(&saved_json).unwrap();
        let f1 = saved_report
            .findings()
            .iter()
            .find(|f| f.id().as_str() == "f1")
            .unwrap();
        assert_eq!(
            f1.body_str(),
            Some("should this be a named constant?\nsecond line of draft")
        );
        assert!(f1.is_edited(), "hand-edited draft is marked edited=true");
        let saved_md = std::fs::read_to_string(dir.path().join("findings.md")).unwrap();
        assert!(saved_md.contains("Updates `x` in `src/lib.rs` to 2."));
        assert!(saved_md.contains("second line of draft"));
        assert!(saved_md.contains("[edited]"));

        assert!(matches!(
            key_and_apply_mutation(&mut pane, &KeyEvent::from(KeyCode::Char('x'))),
            ReviewAction::MutateFindings(_)
        ));
        let after_unpick = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(dir.path().join("review.json")).unwrap(),
        )
        .unwrap();
        let f1_unpicked = after_unpick
            .findings()
            .iter()
            .find(|f| f.id().as_str() == "f1")
            .unwrap();
        assert!(!f1_unpicked.is_picked());

        let f4_id = FindingId::parse("f4").unwrap();
        assert!(pane.jump_to_finding_id(&f4_id));
        assert_eq!(
            pane.key(&KeyEvent::from(KeyCode::Char('x'))),
            ReviewAction::None
        );
        assert!(pane.is_capturing_keys());
        pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(pane.is_capturing_keys());
        assert!(pane.paste("actually worth asking about?"));
        assert!(matches!(
            key_and_apply_mutation(
                &mut pane,
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
            ),
            ReviewAction::MutateFindings(_)
        ));
        assert!(!pane.is_capturing_keys());

        let after_pick = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(dir.path().join("review.json")).unwrap(),
        )
        .unwrap();
        let f4 = after_pick
            .findings()
            .iter()
            .find(|f| f.id().as_str() == "f4")
            .unwrap();
        assert!(f4.is_picked());
        assert_eq!(f4.body_str(), Some("actually worth asking about?"));
        assert!(f4.is_edited());
    }

    #[test]
    fn absent_dir_auto_loads_when_review_json_appears_and_handles_summary_only_and_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"c".repeat(40)).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(!sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        assert_eq!(pane.findings_context(), ReviewFindingsContext::None);

        let summary_only =
            format!(r#"{{"head_sha": "{sha}", "summary": "Clean PR", "findings": []}}"#);
        std::fs::write(dir.path().join("review.json"), summary_only).unwrap();
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        assert_eq!(pane.findings_context(), ReviewFindingsContext::SummaryOnly);

        let with_finding = format!(
            r#"{{
  "head_sha": "{sha}",
  "revision": 1,
  "summary": "Has finding",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 2,
      "side": "RIGHT",
      "summary": "Check x",
      "body": "first draft"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("review.json"), with_finding).unwrap();
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, true));
        assert_eq!(pane.findings_context(), ReviewFindingsContext::Findings);

        let external = format!(
            r#"{{
  "head_sha": "{sha}",
  "revision": 2,
  "summary": "Updated externally",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 2,
      "side": "RIGHT",
      "summary": "Check x",
      "body": "external draft"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("review.json"), external).unwrap();
        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        assert_eq!(pane.findings_context(), ReviewFindingsContext::OnFinding);
        let notice = key_and_apply_mutation(&mut pane, &KeyEvent::from(KeyCode::Char('x')));
        assert!(matches!(notice, ReviewAction::Notice(ref msg) if msg.contains("reloaded")));
        let FindingsState::Loaded(ref state) = pane.findings else {
            panic!("findings should remain loaded after conflict reload");
        };
        assert_eq!(state.loaded.report.revision(), 2);
        assert_eq!(
            state.loaded.report.findings()[0].body_str(),
            Some("external draft")
        );
        assert!(!state.loaded.report.findings()[0].is_skipped());
    }

    #[test]
    fn invalid_review_json_shows_error_instead_of_crashing() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"b".repeat(40)).unwrap();
        std::fs::write(dir.path().join("review.json"), "{ not valid json").unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));

        let area = Rect::new(0, 0, 110, 12);
        let mut buf = Buffer::empty(area);
        pane.draw(&mut buf, area, true, None);
        let screen = buffer_text(&buf, area);
        assert!(
            screen.contains("invalid review.json"),
            "header indicates invalid review.json:\n{screen}"
        );
        assert!(
            screen.contains("review.json error:"),
            "error banner describes parse failure:\n{screen}"
        );
        assert_eq!(
            pane.key(&KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT)),
            ReviewAction::OpenFindings { selected: None }
        );
        assert_eq!(
            pane.key(&KeyEvent::from(KeyCode::Char(')'))),
            ReviewAction::None
        );

        std::fs::write(
            dir.path().join("review.json"),
            format!(r#"{{"head_sha":"{sha}","findings":[],"\u001b]52;c;abc\u0007":1}}"#),
        )
        .unwrap();
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, true));
        let mut esc_buf = Buffer::empty(area);
        pane.draw(&mut esc_buf, area, true, None);
        let esc_screen = buffer_text(&esc_buf, area);
        assert!(!esc_screen.contains('\x1b'), "banner must strip ESC");
        assert!(!esc_screen.contains('\x07'), "banner must strip BEL");
    }

    #[test]
    fn draft_editor_preserves_unsaved_text_on_conflict_and_retries_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"d".repeat(40)).unwrap();
        let make_json = |revision: u64, body: &str| {
            format!(
                r#"{{"head_sha":"{sha}","revision":{revision},"summary":"S","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check x","body":{body:?}}}]}}"#
            )
        };
        std::fs::write(dir.path().join("review.json"), make_json(1, "initial")).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        pane.key(&KeyEvent::from(KeyCode::Char('i')));
        assert!(pane.paste(" plus my careful edit"));

        std::fs::write(dir.path().join("review.json"), make_json(2, "external")).unwrap();
        assert!(
            !sync_findings_from_disk(&mut pane, dir.path(), &sha, true),
            "forced background sync must not drop an active draft editor"
        );

        let conflict = key_and_apply_mutation(
            &mut pane,
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        assert!(matches!(conflict, ReviewAction::Notice(ref msg) if msg.contains("reloaded")));
        assert!(
            pane.has_modal(),
            "draft editor must stay open after conflict so typed text is not lost"
        );

        let retry = key_and_apply_mutation(
            &mut pane,
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        assert!(matches!(retry, ReviewAction::MutateFindings(_)));
        assert!(!pane.has_modal());
        let saved =
            ReviewReport::parse(&std::fs::read_to_string(dir.path().join("review.json")).unwrap())
                .unwrap();
        assert_eq!(saved.revision(), 3);
        assert_eq!(
            saved.findings()[0].body_str(),
            Some("initial plus my careful edit")
        );
    }

    #[test]
    fn a_pick_that_conflicts_leaves_a_draft_opened_since_open() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"d".repeat(40)).unwrap();
        let make_json = |revision: u64, body: &str| {
            format!(
                r#"{{"head_sha":"{sha}","revision":{revision},"summary":"S","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check x","body":{body:?}}}]}}"#
            )
        };
        std::fs::write(dir.path().join("review.json"), make_json(1, "initial")).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        let ReviewAction::MutateFindings(pick) = pane.key(&KeyEvent::from(KeyCode::Char('x')))
        else {
            panic!("x on a finding asks for a save");
        };
        pane.key(&KeyEvent::from(KeyCode::Char('i')));
        assert!(pane.paste(" typed while the pick was saving"));

        std::fs::write(dir.path().join("review.json"), make_json(2, "external")).unwrap();
        let conflict = crate::review_findings::execute_review_mutation(&pick, None);
        assert!(matches!(conflict, Ok(UpdateOutcome::Conflict { .. })));
        let (_, notice) = pane.apply_mutation_result(&pick, conflict);
        assert!(notice.is_some_and(|msg| msg.contains("reloaded")));
        assert!(
            pane.has_modal(),
            "a conflict on an earlier pick must not close the draft typed since"
        );
        let save = key_and_apply_mutation(
            &mut pane,
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        assert!(matches!(save, ReviewAction::MutateFindings(_)));
        let saved =
            ReviewReport::parse(&std::fs::read_to_string(dir.path().join("review.json")).unwrap())
                .unwrap();
        assert_eq!(
            saved.findings()[0].body_str(),
            Some("initial typed while the pick was saving")
        );
    }

    #[test]
    fn set_findings_unavailable_preserves_open_draft_editor() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"d".repeat(40)).unwrap();
        let json = format!(
            r#"{{"head_sha":"{sha}","revision":1,"summary":"S","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check x","body":"initial"}}]}}"#
        );
        std::fs::write(dir.path().join("review.json"), json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        pane.key(&KeyEvent::from(KeyCode::Char('i')));
        assert!(pane.paste(" unsaved draft"));
        assert!(pane.has_modal());

        assert!(
            !pane.set_findings_unavailable(FindingsUnavailableReason::Unreachable {
                machine: "far".to_owned(),
            }),
            "transient disconnect must not destroy an open diff finding draft"
        );
        assert!(pane.has_modal());
    }

    #[test]
    fn hardware_cursor_stays_on_the_active_row_below_a_comment_box() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        let area = Rect::new(0, 0, 60, 24);
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, true, None);
        let press = |pane: &mut ReviewPane, code| pane.key(&KeyEvent::from(code));
        let marked_row = |pane: &mut ReviewPane| {
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = pane.draw(&mut buffer, area, true, None);
            let y = cursor.expect("a loaded review has a cursor").position.y;
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        for _ in 0..8 {
            if marked_row(&mut pane).contains("let x = 1;") {
                break;
            }
            press(&mut pane, KeyCode::Char('j'));
        }
        assert!(marked_row(&mut pane).contains("let x = 1;"));
        press(&mut pane, KeyCode::Char('c'));
        assert!(pane.paste("why one?"));
        pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(!pane.is_capturing_keys());

        press(&mut pane, KeyCode::Char('j'));
        let row = marked_row(&mut pane);
        assert!(row.contains("let x = 2;"), "{row}");
    }

    #[test]
    fn split_comment_boxes_batch_ribbon_rasterization_matches_single_row() {
        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,6 +1,8 @@
 fn alpha() {
-    let a = 1;
+    let a = 10;
+    let b = 20;
+    let c = 30;
 }
 fn beta() {
     let keep = true;
@@ -10,5 +12,4 @@
 fn gamma() {
-    let gone = 1;
-    let also_gone = 2;
+    let replaced = 3;
 }
";
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"e".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{
  "head_sha": "{sha}",
  "summary": "Ribbon equivalence check",
  "findings": [
    {{
      "id": "f_off",
      "tag": "comment",
      "skill": "illegal-states",
      "path": "src/lib.rs",
      "line": 999,
      "side": "RIGHT",
      "summary": "Off-diff finding",
      "body": "line 1\nline 2\nline 3"
    }},
    {{
      "id": "f_mid",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 3,
      "side": "RIGHT",
      "summary": "Mid-hunk finding",
      "body": "inline comment between diff rows"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(patch)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));

        let area = Rect::new(0, 0, 110, 14);
        let mut warmup = Buffer::empty(area);
        pane.draw(&mut warmup, area, true, None);

        let PaneState::Loaded { ref viewer, .. } = pane.state else {
            panic!("expected loaded pane");
        };
        let FindingsState::Loaded(ref findings_state) = pane.findings else {
            panic!("expected loaded findings");
        };
        let (_, plan) = pane.cached_plan.as_ref().expect("display plan cached");
        assert_eq!(viewer.split().ribbons.len(), 2);
        assert_eq!(plan.boxes.len(), 2);

        let diff_area = Rect::new(0, 0, 110, 12);
        let columns = SplitColumns::of(diff_area);
        let mut non_empty_cells = 0usize;

        let empty_comments = CommentBuffer::new();
        let mut ribbon_cells_cache = None;
        for display_scroll in 0..plan.rows.len() {
            let mut buf = Buffer::empty(diff_area);
            draw_with_comment_boxes(
                &mut buf,
                diff_area,
                viewer,
                rev(1),
                Some(&findings_state.loaded),
                &empty_comments,
                &[],
                plan,
                display_scroll,
                None,
                true,
                &mut ribbon_cells_cache,
                SingleKeyShortcuts::Enabled,
            );

            for offset in 0..usize::from(diff_area.height) {
                let Some(&disp_row) = plan.rows.get(display_scroll + offset) else {
                    break;
                };
                let DisplayRow::Diff(row_index) = disp_row else {
                    continue;
                };
                if !matches!(viewer.split().rows.get(row_index), Some(SplitLine::Pair(_))) {
                    continue;
                }
                let expected = rasterize_cells(
                    &viewer.split().ribbons,
                    row_index,
                    1,
                    GUTTER_COLS,
                    RIBBON_CELL_PALETTE,
                );
                let y = diff_area.y + u16::try_from(offset).unwrap();
                for (col, expected_cell) in expected[0].iter().enumerate() {
                    if *expected_cell != RibbonCell::EMPTY {
                        non_empty_cells += 1;
                    }
                    let x = columns.gutter_x + u16::try_from(col).unwrap();
                    let rendered = &buf[(x, y)];
                    let mut utf8 = [0u8; 4];
                    assert_eq!(
                        rendered.symbol(),
                        expected_cell.glyph.encode_utf8(&mut utf8),
                        "glyph mismatch at scroll={display_scroll} row={row_index} col={col}"
                    );
                    assert_eq!(
                        rendered.fg,
                        expected_cell
                            .fg
                            .map_or(Color::Reset, |rgb| Color::Rgb(rgb.r, rgb.g, rgb.b)),
                        "fg mismatch at scroll={display_scroll} row={row_index} col={col}"
                    );
                    assert_eq!(
                        rendered.bg,
                        expected_cell
                            .bg
                            .map_or(Color::Reset, |rgb| Color::Rgb(rgb.r, rgb.g, rgb.b)),
                        "bg mismatch at scroll={display_scroll} row={row_index} col={col}"
                    );
                }
            }
        }
        assert!(
            non_empty_cells > 0,
            "expected non-empty ribbon cells to be verified"
        );

        let comment_scroll = plan
            .rows
            .iter()
            .position(|row| matches!(row, DisplayRow::CommentBox { .. }))
            .expect("plan contains comment box rows");
        let comment_only_area = Rect::new(0, 0, 110, 2);
        assert!(matches!(
            plan.rows[comment_scroll],
            DisplayRow::CommentBox { .. }
        ));
        assert!(matches!(
            plan.rows[comment_scroll + 1],
            DisplayRow::CommentBox { .. }
        ));
        let mut comment_only_buf = Buffer::empty(comment_only_area);
        draw_with_comment_boxes(
            &mut comment_only_buf,
            comment_only_area,
            viewer,
            rev(1),
            Some(&findings_state.loaded),
            &empty_comments,
            &[],
            plan,
            comment_scroll,
            None,
            true,
            &mut ribbon_cells_cache,
            SingleKeyShortcuts::Enabled,
        );
        let comment_screen = buffer_text(&comment_only_buf, comment_only_area);
        assert!(
            comment_screen.contains("╭─") && comment_screen.contains("f_off"),
            "comment-box-only viewport still draws the box:\n{comment_screen}"
        );
    }

    #[test]
    fn word_level_diff_emphasis_underlines_tokens_without_bold_or_column_shift() {
        let area = Rect::new(0, 0, 20, 1);
        let mut buffer = Buffer::empty(area);
        let text = "let foo = bar;";
        let emphasis = [ByteSpan { start: 4, end: 7 }];
        let mut viewer = Viewer::new(Arc::new(Patch::parse(b"")), String::new(), String::new());
        viewer.start_search();
        for ch in "bar".chars() {
            viewer.search_push(ch, 1);
        }
        let search = viewer.active_search_matcher();
        draw_styled_code(
            &mut buffer,
            area,
            text,
            &[],
            &emphasis,
            ADD_BG,
            Some(ADD_EMPH_BG),
            search.as_ref(),
        );

        let rendered: String = (0..text.len())
            .map(|col| buffer[(u16::try_from(col).unwrap(), 0)].symbol())
            .collect();
        assert_eq!(rendered, text);

        for col in 0u16..14 {
            let cell = &buffer[(col, 0)];
            if (4..7).contains(&col) {
                assert!(cell.modifier.contains(Modifier::UNDERLINED), "col={col}");
                assert!(!cell.modifier.contains(Modifier::BOLD), "col={col}");
                assert_eq!(cell.bg, ADD_EMPH_BG, "col={col}");
            } else if (10..13).contains(&col) {
                assert!(cell.modifier.contains(Modifier::BOLD), "col={col}");
                assert!(!cell.modifier.contains(Modifier::UNDERLINED), "col={col}");
                assert_eq!(cell.bg, SEARCH_BG, "col={col}");
            } else {
                assert!(!cell.modifier.contains(Modifier::UNDERLINED), "col={col}");
                assert!(!cell.modifier.contains(Modifier::BOLD), "col={col}");
            }
        }

        moonlight::Look::Colourless.recolour(&mut buffer);
        for col in 4u16..7 {
            assert!(
                buffer[(col, 0)].modifier.contains(Modifier::UNDERLINED),
                "underline survives Colourless mode at col={col}"
            );
        }
    }

    #[test]
    fn local_inline_comments_author_render_edit_delete_and_send_batch() {
        let raw = b"diff --git a/src/lib.rs b/src/lib.rs\n\
--- a/src/lib.rs\n\
+++ b/src/lib.rs\n\
@@ -1,3 +1,4 @@\n\
 fn demo() {\n\
-    old_call();\n\
+    new_call();\n\
+    second_call();\n\
 }\n";
        let read = lune_protocol::diff::ReadDiff::new(
            Said::new("main".to_owned()).unwrap(),
            Said::new("feat".to_owned()).unwrap(),
            raw.to_vec(),
            false,
            Vec::new(),
        )
        .unwrap();
        let mut pane = ReviewPane::loading();
        let _ = pane.loaded(
            Ok(Arc::new(LoadedDiff::of_diff(&read))),
            NonZeroU64::new(1).unwrap(),
        );
        let area = Rect::new(0, 0, 110, 22);
        let mut buf = Buffer::empty(area);
        let _ = pane.draw(&mut buf, area, true, None);

        let press = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);
        let shift = |code: KeyCode| KeyEvent::new(code, KeyModifiers::SHIFT);
        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);

        assert!(matches!(
            pane.key(&shift(KeyCode::Char('S'))),
            ReviewAction::Notice(_)
        ));

        pane.key(&press(KeyCode::Char('j')));
        pane.key(&press(KeyCode::Char('j')));
        pane.key(&press(KeyCode::Char('j')));
        pane.key(&press(KeyCode::Char('c')));
        assert!(pane.is_capturing_keys());
        assert!(pane.paste("Handle error path here"));
        pane.key(&ctrl_s);
        assert!(!pane.is_capturing_keys());
        assert_eq!(pane.local_comments().len(), 1);

        let mut buf = Buffer::empty(area);
        let _ = pane.draw(&mut buf, area, true, None);
        let screen = buffer_text(&buf, area);
        assert!(screen.contains("╭─"), "expected rounded box:\n{screen}");
        assert!(
            screen.contains("[note] C1"),
            "expected [note] C1 badge:\n{screen}"
        );
        assert!(
            screen.contains("Handle error path here"),
            "expected comment body:\n{screen}"
        );

        pane.key(&press(KeyCode::Char('i')));
        assert!(pane.is_capturing_keys());
        assert!(pane.paste(" please"));
        pane.key(&ctrl_s);
        assert_eq!(
            pane.local_comments().comments()[0].body(),
            "Handle error path here please"
        );

        let action = pane.key(&shift(KeyCode::Char('S')));
        let ReviewAction::SendComments(batch) = action else {
            panic!("expected ReviewAction::SendComments, got {action:?}");
        };
        assert_eq!(batch.snapshot().len(), 1);
        assert!(batch.prompt().contains("src/lib.rs"));
        assert!(batch.prompt().contains("Handle error path here please"));

        assert_eq!(
            pane.key(&press(KeyCode::Char('d'))),
            ReviewAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert!(pane.local_comments().is_empty());
        assert_eq!(
            pane.key(&press(KeyCode::Char('u'))),
            ReviewAction::Info(COMMENT_RESTORED_NOTICE)
        );
        assert_eq!(pane.local_comments().len(), 1);
        assert_eq!(
            pane.key(&press(KeyCode::Backspace)),
            ReviewAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert!(pane.local_comments().is_empty());
        assert_eq!(
            pane.key(&press(KeyCode::Char('u'))),
            ReviewAction::Info(COMMENT_RESTORED_NOTICE)
        );
        assert_eq!(
            pane.key(&press(KeyCode::Delete)),
            ReviewAction::Info(COMMENT_DELETED_NOTICE)
        );
        assert!(pane.local_comments().is_empty());
    }

    #[test]
    fn anchors_findings_and_local_comments_across_split_and_unified_layouts() {
        use lune_diff::viewer::{CommentAnchor, ExcerptText, LineRange};

        let raw = b"\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,4 @@
 fn demo() {
-    old_call();
+    new_call();
+    second_call();
 }
diff --git a/old/name.rs b/new/name.rs
similarity index 80%
rename from old/name.rs
rename to new/name.rs
--- a/old/name.rs
+++ b/new/name.rs
@@ -1,2 +1,2 @@
-let before = 1;
+let after = 2;
 let same = 3;
";
        let patch = Arc::new(Patch::parse(raw));
        let mut viewer = Viewer::new(patch, "main".to_owned(), "feat".to_owned());

        let sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let report_json = format!(
            r#"{{
  "head_sha": "{sha}",
  "summary": "Anchor test",
  "findings": [
    {{
      "id": "f_range_in",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "start_line": 11,
      "line": 12,
      "side": "RIGHT",
      "summary": "Range in diff",
      "body": "detail"
    }},
    {{
      "id": "f_range_partial",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "start_line": 1,
      "line": 12,
      "side": "RIGHT",
      "summary": "Start line off diff",
      "body": "detail"
    }},
    {{
      "id": "f_context_left",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 10,
      "side": "LEFT",
      "summary": "Context line left",
      "body": "detail"
    }},
    {{
      "id": "f_rename_left",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "old/name.rs",
      "line": 1,
      "side": "LEFT",
      "summary": "Renamed left side",
      "body": "detail"
    }},
    {{
      "id": "f_rename_right_old_path",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "old/name.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "Right side does not use old path",
      "body": "detail"
    }},
    {{
      "id": "f_off_diff_in_file",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 999,
      "side": "RIGHT",
      "summary": "Off diff in known file",
      "body": "detail"
    }},
    {{
      "id": "f_unattached",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/missing.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "Unknown file",
      "body": "detail"
    }}
  ]
}}"#
        );
        let report = ReviewReport::parse(&report_json).unwrap();

        let make_comment = |buf: &mut CommentBuffer, path: &str, start: u32, end: u32, side| {
            let anchor = CommentAnchor::new(
                FilePath::parse(path).unwrap(),
                LineRange::new(start, end).unwrap(),
                side,
                ExcerptText::new("snippet".to_owned()).unwrap(),
            );
            buf.add(anchor, "note").unwrap();
        };
        let mut comments = CommentBuffer::new();
        make_comment(&mut comments, "src/lib.rs", 1, 12, CommentSide::Right);
        make_comment(&mut comments, "src/lib.rs", 10, 10, CommentSide::Left);
        make_comment(&mut comments, "old/name.rs", 1, 1, CommentSide::Left);
        make_comment(&mut comments, "old/name.rs", 1, 1, CommentSide::Right);
        make_comment(&mut comments, "src/lib.rs", 999, 999, CommentSide::Right);
        make_comment(&mut comments, "src/missing.rs", 1, 1, CommentSide::Right);

        assert_eq!(viewer.active_layout(), ActiveLayout::Split);
        let split_lib_header = viewer
            .split()
            .rows
            .iter()
            .position(|row| matches!(row, SplitLine::FileHeader { file: 0 }))
            .unwrap();
        let split_lib_context_10 = viewer
            .split()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    SplitLine::Pair(pair)
                        if pair.left().is_some_and(|l| l.file_index() == 0 && l.line_number() == Some(10))
                )
            })
            .unwrap();
        let split_lib_right_12 = viewer
            .split()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    SplitLine::Pair(pair)
                        if pair.right().is_some_and(|r| r.file_index() == 0 && r.line_number() == Some(12))
                )
            })
            .unwrap();
        let split_rename_left_1 = viewer
            .split()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    SplitLine::Pair(pair)
                        if pair.left().is_some_and(|l| l.file_index() == 1 && l.line_number() == Some(1))
                )
            })
            .unwrap();

        assert_eq!(
            anchor_findings(&viewer, report.findings()),
            vec![
                FindingAnchor::InDiff {
                    diff_row: split_lib_right_12,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: split_lib_right_12,
                    start_in_diff: false,
                },
                FindingAnchor::InDiff {
                    diff_row: split_lib_context_10,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: split_rename_left_1,
                    start_in_diff: true,
                },
                FindingAnchor::OffDiffUnattached,
                FindingAnchor::OffDiffInFile {
                    diff_row: split_lib_header,
                },
                FindingAnchor::OffDiffUnattached,
            ]
        );
        assert_eq!(
            anchor_local_comments(&viewer, comments.comments()),
            vec![
                FindingAnchor::InDiff {
                    diff_row: split_lib_right_12,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: split_lib_context_10,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: split_rename_left_1,
                    start_in_diff: true,
                },
                FindingAnchor::OffDiffUnattached,
                FindingAnchor::OffDiffInFile {
                    diff_row: split_lib_header,
                },
                FindingAnchor::OffDiffUnattached,
            ]
        );

        viewer.toggle_layout(120);
        assert_eq!(viewer.active_layout(), ActiveLayout::Unified);
        let unified_lib_header = viewer
            .unified()
            .rows
            .iter()
            .position(|row| matches!(row, UnifiedRow::FileHeader { file: 0 }))
            .unwrap();
        let unified_lib_context_10 = viewer
            .unified()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    UnifiedRow::Context { old_line: 10, at, .. } if at.file() == 0
                )
            })
            .unwrap();
        let unified_lib_right_12 = viewer
            .unified()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    UnifiedRow::Added { new_line: 12, at } if at.file() == 0
                )
            })
            .unwrap();
        let unified_rename_left_1 = viewer
            .unified()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    UnifiedRow::Deleted { old_line: 1, at } if at.file() == 1
                )
            })
            .unwrap();

        assert_eq!(
            anchor_findings(&viewer, report.findings()),
            vec![
                FindingAnchor::InDiff {
                    diff_row: unified_lib_right_12,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: unified_lib_right_12,
                    start_in_diff: false,
                },
                FindingAnchor::InDiff {
                    diff_row: unified_lib_context_10,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: unified_rename_left_1,
                    start_in_diff: true,
                },
                FindingAnchor::OffDiffUnattached,
                FindingAnchor::OffDiffInFile {
                    diff_row: unified_lib_header,
                },
                FindingAnchor::OffDiffUnattached,
            ]
        );
        assert_eq!(
            anchor_local_comments(&viewer, comments.comments()),
            vec![
                FindingAnchor::InDiff {
                    diff_row: unified_lib_right_12,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: unified_lib_context_10,
                    start_in_diff: true,
                },
                FindingAnchor::InDiff {
                    diff_row: unified_rename_left_1,
                    start_in_diff: true,
                },
                FindingAnchor::OffDiffUnattached,
                FindingAnchor::OffDiffInFile {
                    diff_row: unified_lib_header,
                },
                FindingAnchor::OffDiffUnattached,
            ]
        );
    }

    #[test]
    fn resizing_reuses_cached_anchors_and_produces_identical_display_plans() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{
  "head_sha": "{sha}",
  "summary": "Resize cache check",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 2,
      "side": "RIGHT",
      "summary": "Check x",
      "body": "should this value be extracted into a named constant for clarity across callers?"
    }},
    {{
      "id": "f2",
      "tag": "comment",
      "skill": "illegal-states",
      "path": "src/lib.rs",
      "line": 99,
      "side": "RIGHT",
      "summary": "Off-diff check",
      "body": "off-diff note that wraps differently at narrower widths"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));

        let mut comments = CommentBuffer::new();
        let anchor = lune_diff::viewer::CommentAnchor::new(
            FilePath::parse("src/lib.rs").unwrap(),
            lune_diff::viewer::LineRange::single(2),
            CommentSide::Right,
            lune_diff::viewer::ExcerptText::new("let x = 2;".to_owned()).unwrap(),
        );
        comments
            .add(
                anchor,
                "local comment body that wraps differently across terminal widths",
            )
            .unwrap();
        pane.set_local_comments(comments);

        let initial_area = Rect::new(0, 0, 110, 24);
        let mut buf = Buffer::empty(initial_area);
        pane.draw(&mut buf, initial_area, true, None);

        {
            let PaneState::Loaded { ref viewer, .. } = pane.state else {
                panic!("expected loaded pane");
            };
            let FindingsState::Loaded(ref state) = pane.findings else {
                panic!("expected loaded findings");
            };
            assert!(matches!(
                pane.current_anchors(viewer, &state.loaded),
                Cow::Borrowed(_)
            ));
            assert!(matches!(
                pane.current_local_anchors(viewer),
                Cow::Borrowed(_)
            ));
        }

        for width in [96u16, 110, 132] {
            let area = Rect::new(0, 0, width, 24);
            let mut b = Buffer::empty(area);
            pane.draw(&mut b, area, true, None);
            let PaneState::Loaded { ref viewer, .. } = pane.state else {
                panic!("expected loaded pane");
            };
            let FindingsState::Loaded(ref state) = pane.findings else {
                panic!("expected loaded findings");
            };
            let (key, plan) = pane.cached_plan.as_ref().expect("display plan cached");
            let fresh_finding_anchors = anchor_findings(viewer, state.loaded.report.findings());
            let fresh_comment_anchors =
                anchor_local_comments(viewer, pane.local_comments.comments());
            let expected = build_display_plan(
                viewer,
                Some(&state.loaded),
                &pane.local_comments,
                &fresh_finding_anchors,
                &fresh_comment_anchors,
                key.diff_width,
            );
            assert_eq!(plan.rows, expected.rows);
            assert_eq!(plan.diff_to_display, expected.diff_to_display);
            assert_eq!(plan.finding_box_span, expected.finding_box_span);
            assert_eq!(plan.boxes.len(), expected.boxes.len());
            for (actual_box, expected_box) in plan.boxes.iter().zip(&expected.boxes) {
                assert_eq!(actual_box.content, expected_box.content);
                assert_eq!(actual_box.out_of_diff, expected_box.out_of_diff);
                assert_eq!(actual_box.body_lines, expected_box.body_lines);
            }
        }

        pane.cached_finding_anchors.as_mut().unwrap().1[0] = FindingAnchor::OffDiffUnattached;
        pane.cached_comment_anchors.as_mut().unwrap().1[0] = FindingAnchor::OffDiffUnattached;

        for width in [96u16, 120, 140] {
            let area = Rect::new(0, 0, width, 24);
            let mut b = Buffer::empty(area);
            pane.draw(&mut b, area, true, None);
            assert_eq!(
                pane.cached_finding_anchors.as_ref().unwrap().1[0],
                FindingAnchor::OffDiffUnattached
            );
            assert_eq!(
                pane.cached_comment_anchors.as_ref().unwrap().1[0],
                FindingAnchor::OffDiffUnattached
            );
        }

        let narrow_area = Rect::new(0, 0, 50, 24);
        let mut narrow_buf = Buffer::empty(narrow_area);
        pane.draw(&mut narrow_buf, narrow_area, true, None);
        assert_eq!(
            pane.cached_finding_anchors
                .as_ref()
                .unwrap()
                .0
                .active_layout,
            ActiveLayout::Unified
        );
        assert_eq!(
            pane.cached_comment_anchors
                .as_ref()
                .unwrap()
                .0
                .active_layout,
            ActiveLayout::Unified
        );
        assert!(matches!(
            pane.cached_finding_anchors.as_ref().unwrap().1[0],
            FindingAnchor::InDiff { .. }
        ));
        assert!(matches!(
            pane.cached_comment_anchors.as_ref().unwrap().1[0],
            FindingAnchor::InDiff { .. }
        ));
    }

    #[test]
    fn local_comment_edits_preserve_finding_anchors_and_ribbon_caches() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"b".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{
  "head_sha": "{sha}",
  "summary": "Local comment invalidation check",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 2,
      "side": "RIGHT",
      "summary": "Check x",
      "body": "existing finding body"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));

        let mut comments = CommentBuffer::new();
        let anchor_a = lune_diff::viewer::CommentAnchor::new(
            FilePath::parse("src/lib.rs").unwrap(),
            lune_diff::viewer::LineRange::single(2),
            CommentSide::Right,
            lune_diff::viewer::ExcerptText::new("let x = 2;".to_owned()).unwrap(),
        );
        comments.add(anchor_a, "first local comment").unwrap();
        pane.set_local_comments(comments.clone());

        let area = Rect::new(0, 0, 110, 24);
        let mut buf = Buffer::empty(area);
        pane.draw(&mut buf, area, true, None);

        let dummy_kitty_key = RibbonCacheKey {
            rect: RibbonRect::from_rect(Rect::new(0, 0, 3, 10)).unwrap(),
            scroll: 0,
            revision: rev(1),
            canvas: canvas_of(ColorScheme::Dark),
        };
        pane.cached_ribbon = Some((dummy_kitty_key, None));

        let initial_findings_rev = pane.findings_revision;
        pane.cached_finding_anchors.as_mut().unwrap().1[0] = FindingAnchor::OffDiffUnattached;
        let sentinel_cell = RibbonCell {
            glyph: 'Z',
            fg: None,
            bg: None,
        };
        pane.cached_ribbon_cells.as_mut().unwrap().1.rows[0][0] = sentinel_cell;

        let anchor_b = lune_diff::viewer::CommentAnchor::new(
            FilePath::parse("src/lib.rs").unwrap(),
            lune_diff::viewer::LineRange::single(2),
            CommentSide::Right,
            lune_diff::viewer::ExcerptText::new("let x = 2;".to_owned()).unwrap(),
        );
        comments.add(anchor_b, "second local comment").unwrap();
        pane.set_local_comments(comments.clone());
        let mut buf2 = Buffer::empty(area);
        pane.draw(&mut buf2, area, true, None);

        assert_eq!(pane.findings_revision, initial_findings_rev);
        assert_eq!(
            pane.cached_finding_anchors.as_ref().unwrap().1[0],
            FindingAnchor::OffDiffUnattached
        );
        assert_eq!(pane.cached_comment_anchors.as_ref().unwrap().1.len(), 2);
        assert!(pane.cached_ribbon.is_some());
        assert_eq!(
            pane.cached_ribbon_cells.as_ref().unwrap().1.rows[0][0],
            sentinel_cell
        );

        let first_id = comments.comments()[0].id();
        comments.edit(first_id, "updated local comment").unwrap();
        pane.set_local_comments(comments.clone());
        let mut buf3 = Buffer::empty(area);
        pane.draw(&mut buf3, area, true, None);

        assert_eq!(pane.findings_revision, initial_findings_rev);
        assert_eq!(
            pane.cached_finding_anchors.as_ref().unwrap().1[0],
            FindingAnchor::OffDiffUnattached
        );
        assert!(pane.cached_ribbon.is_some());
        assert_eq!(
            pane.cached_ribbon_cells.as_ref().unwrap().1.rows[0][0],
            sentinel_cell
        );

        let comment_row = pane.cached_comment_anchors.as_ref().unwrap().1[0]
            .diff_row()
            .unwrap();
        if let PaneState::Loaded { viewer, .. } = &mut pane.state {
            viewer.jump_to_row(comment_row, 20);
        }
        pane.key(&KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        let mut buf4 = Buffer::empty(area);
        pane.draw(&mut buf4, area, true, None);

        assert_eq!(pane.findings_revision, initial_findings_rev);
        assert_eq!(
            pane.cached_finding_anchors.as_ref().unwrap().1[0],
            FindingAnchor::OffDiffUnattached
        );
        assert_eq!(pane.cached_comment_anchors.as_ref().unwrap().1.len(), 1);
        assert!(pane.cached_ribbon.is_some());
        assert_eq!(
            pane.cached_ribbon_cells.as_ref().unwrap().1.rows[0][0],
            sentinel_cell
        );
    }

    #[test]
    fn split_redraw_reuses_cached_ribbon_batch_for_unchanged_viewport_span() {
        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,6 +1,8 @@
 fn alpha() {
-    let a = 1;
+    let a = 10;
+    let b = 20;
+    let c = 30;
 }
 fn beta() {
     let keep = true;
@@ -10,5 +12,4 @@
 fn gamma() {
-    let gone = 1;
-    let also_gone = 2;
+    let replaced = 3;
 }
";
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"e".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{
  "head_sha": "{sha}",
  "summary": "Ribbon cache check",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 3,
      "side": "RIGHT",
      "summary": "Inline box",
      "body": "inline comment"
    }}
  ]
}}"#
        );
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(patch)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));

        let area = Rect::new(0, 0, 110, 14);
        let mut buf1 = Buffer::empty(area);
        pane.draw(&mut buf1, area, true, None);

        let (key1, batch1) = pane
            .cached_ribbon_cells
            .as_ref()
            .expect("ribbon cells cached for split comment-box view");
        assert_eq!(key1.diff_revision, rev(1));
        let first_pair_offset = {
            let PaneState::Loaded { ref viewer, .. } = pane.state else {
                panic!("expected loaded pane");
            };
            (0..batch1.rows.len())
                .find(|&offset| {
                    matches!(
                        viewer.split().rows.get(batch1.first_row + offset),
                        Some(SplitLine::Pair(_))
                    )
                })
                .expect("visible span contains a split pair row")
        };
        let target_diff_row = batch1.first_row + first_pair_offset;

        pane.cached_ribbon_cells.as_mut().unwrap().1.rows[first_pair_offset][0] = RibbonCell {
            glyph: 'X',
            fg: None,
            bg: None,
        };

        let mut buf2 = Buffer::empty(area);
        pane.draw(&mut buf2, area, true, None);
        assert_eq!(
            pane.cached_ribbon_cells.as_ref().unwrap().1.rows[first_pair_offset][0].glyph,
            'X'
        );
        let (_, diff_area) = pane.split_areas(area);
        let columns = SplitColumns::of(diff_area);
        let disp_offset = pane
            .cached_plan
            .as_ref()
            .unwrap()
            .1
            .rows
            .iter()
            .skip(pane.display_scroll)
            .position(|row| *row == DisplayRow::Diff(target_diff_row))
            .unwrap();
        let y = diff_area.y + u16::try_from(disp_offset).unwrap();
        assert_eq!(buf2[(columns.gutter_x, y)].symbol(), "X");

        pane.display_scroll = pane.display_scroll.saturating_add(4);
        let mut buf3 = Buffer::empty(area);
        pane.draw(&mut buf3, area, true, None);
        assert_ne!(pane.cached_ribbon_cells.as_ref().unwrap().0.first_row, 0);

        assert!(pane.loaded(Ok(loaded_diff(patch)), rev(2)));
        assert!(pane.cached_ribbon_cells.is_none());
        let mut buf4 = Buffer::empty(area);
        pane.draw(&mut buf4, area, true, None);
        assert_eq!(
            pane.cached_ribbon_cells.as_ref().unwrap().0.diff_revision,
            rev(2)
        );

        let mut plain_pane = ReviewPane::loading();
        assert!(plain_pane.loaded(Ok(loaded_diff(patch)), rev(1)));
        let mut plain_buf1 = Buffer::empty(area);
        assert!(
            plain_pane
                .draw(&mut plain_buf1, area, true, None)
                .0
                .is_none()
        );
        let plain_pair_offset = {
            let PaneState::Loaded { ref viewer, .. } = plain_pane.state else {
                panic!("expected loaded pane");
            };
            let (_, batch) = plain_pane
                .cached_ribbon_cells
                .as_ref()
                .expect("ribbon cells cached for non-Kitty draw_split");
            (0..batch.rows.len())
                .find(|&offset| {
                    matches!(
                        viewer.split().rows.get(batch.first_row + offset),
                        Some(SplitLine::Pair(_))
                    )
                })
                .expect("visible span contains a split pair row")
        };
        plain_pane.cached_ribbon_cells.as_mut().unwrap().1.rows[plain_pair_offset][0] =
            RibbonCell {
                glyph: 'Y',
                fg: None,
                bg: None,
            };
        let mut plain_buf2 = Buffer::empty(area);
        assert!(
            plain_pane
                .draw(&mut plain_buf2, area, true, None)
                .0
                .is_none()
        );
        assert_eq!(
            plain_pane.cached_ribbon_cells.as_ref().unwrap().1.rows[plain_pair_offset][0].glyph,
            'Y'
        );
        let (_, plain_diff_area) = plain_pane.split_areas(area);
        let plain_columns = SplitColumns::of(plain_diff_area);
        let plain_y = plain_diff_area.y + u16::try_from(plain_pair_offset).unwrap();
        assert_eq!(plain_buf2[(plain_columns.gutter_x, plain_y)].symbol(), "Y");
    }

    #[test]
    fn diff_rows_render_gutter_markers_in_unified_and_split_modes_under_colourless() {
        let patch = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,3 +1,3 @@\n",
            " fn demo() {\n",
            "-    old();\n",
            "+    new();\n",
            " }\n",
        );
        let viewer = Viewer::new(
            loaded_diff(patch).patch.clone(),
            "base".to_owned(),
            "head".to_owned(),
        );

        let deleted_idx = viewer
            .unified()
            .rows
            .iter()
            .position(|row| matches!(row, UnifiedRow::Deleted { .. }))
            .expect("deleted unified row");
        let added_idx = viewer
            .unified()
            .rows
            .iter()
            .position(|row| matches!(row, UnifiedRow::Added { .. }))
            .expect("added unified row");
        let context_idx = viewer
            .unified()
            .rows
            .iter()
            .position(|row| matches!(row, UnifiedRow::Context { .. }))
            .expect("context unified row");

        let wide = Rect::new(0, 0, 60, 4);
        let mut unified_buf = Buffer::empty(wide);
        draw_unified_single_row(
            &mut unified_buf,
            wide,
            0,
            &viewer,
            deleted_idx,
            true,
            false,
            None,
        );
        draw_unified_single_row(
            &mut unified_buf,
            wide,
            1,
            &viewer,
            added_idx,
            true,
            false,
            None,
        );
        draw_unified_single_row(
            &mut unified_buf,
            wide,
            2,
            &viewer,
            context_idx,
            false,
            true,
            None,
        );
        draw_unified_single_row(
            &mut unified_buf,
            wide,
            3,
            &viewer,
            context_idx,
            true,
            true,
            None,
        );

        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 0)].symbol(), "▸");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 0)].bg, DEL_BG);
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 1)].symbol(), "▸");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 1)].bg, ADD_BG);
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 2)].symbol(), "│");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 2)].bg, SELECT_BG);
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 3)].symbol(), "◆");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 3)].bg, SELECT_BG);

        moonlight::Look::Colourless.recolour(&mut unified_buf);
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 0)].symbol(), "▸");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 1)].symbol(), "▸");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 2)].symbol(), "│");
        assert_eq!(unified_buf[(LINE_NUMBER_COLS, 3)].symbol(), "◆");
        assert!(
            unified_buf[(LINE_NUMBER_COLS, 2)]
                .modifier
                .contains(Modifier::REVERSED)
        );

        let narrow = Rect::new(0, 0, 9, 1);
        let mut narrow_buf = Buffer::empty(narrow);
        draw_unified_single_row(
            &mut narrow_buf,
            narrow,
            0,
            &viewer,
            deleted_idx,
            true,
            false,
            None,
        );
        assert_eq!(narrow_buf[(LINE_NUMBER_COLS, 0)].symbol(), "▸");

        let split_area = Rect::new(0, 0, 80, 3);
        let columns = SplitColumns::of(split_area);
        let pair_idx = viewer
            .split()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    SplitLine::Pair(pair)
                        if matches!(pair.left(), Some(LeftRow::Deleted { .. }))
                            && matches!(pair.right(), Some(RightRow::Added { .. }))
                )
            })
            .expect("split deleted/added pair row");
        let mut split_buf = Buffer::empty(split_area);
        draw_split_single_row(
            &mut split_buf,
            split_area,
            columns,
            0,
            &viewer,
            pair_idx,
            true,
            false,
            None,
            None,
        );
        draw_split_single_row(
            &mut split_buf,
            split_area,
            columns,
            1,
            &viewer,
            pair_idx,
            false,
            true,
            None,
            None,
        );
        draw_split_single_row(
            &mut split_buf,
            split_area,
            columns,
            2,
            &viewer,
            pair_idx,
            true,
            true,
            None,
            None,
        );
        assert_eq!(split_buf[(columns.old_mark_x, 0)].symbol(), "▸");
        assert_eq!(split_buf[(columns.new_mark_x, 0)].symbol(), "▸");
        assert_eq!(split_buf[(columns.old_mark_x, 0)].bg, DEL_BG);
        assert_eq!(split_buf[(columns.new_mark_x, 0)].bg, ADD_BG);
        assert_eq!(split_buf[(columns.old_mark_x, 1)].symbol(), "│");
        assert_eq!(split_buf[(columns.new_mark_x, 1)].symbol(), "│");
        assert_eq!(split_buf[(columns.old_mark_x, 2)].symbol(), "◆");
        assert_eq!(split_buf[(columns.new_mark_x, 2)].symbol(), "◆");

        moonlight::Look::Colourless.recolour(&mut split_buf);
        assert_eq!(split_buf[(columns.old_mark_x, 0)].symbol(), "▸");
        assert_eq!(split_buf[(columns.old_mark_x, 1)].symbol(), "│");
        assert_eq!(split_buf[(columns.old_mark_x, 2)].symbol(), "◆");

        let tight_split = Rect::new(0, 0, SPLIT_HARD_MIN_WIDTH, 1);
        let tight_cols = SplitColumns::of(tight_split);
        let mut tight_buf = Buffer::empty(tight_split);
        draw_split_single_row(
            &mut tight_buf,
            tight_split,
            tight_cols,
            0,
            &viewer,
            pair_idx,
            true,
            false,
            None,
            None,
        );
        assert_eq!(tight_buf[(tight_cols.old_mark_x, 0)].symbol(), "▸");
        assert_eq!(tight_buf[(tight_cols.new_mark_x, 0)].symbol(), "▸");
    }

    #[test]
    fn marked_rows_keep_every_digit_of_a_five_digit_line_number() {
        let patch = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -12345,1 +23456,1 @@\n",
            " fn demo() {}\n",
        );
        let viewer = Viewer::new(
            loaded_diff(patch).patch.clone(),
            "base".to_owned(),
            "head".to_owned(),
        );
        let unified_row = viewer
            .unified()
            .rows
            .iter()
            .position(|row| matches!(row, UnifiedRow::Context { .. }))
            .expect("context unified row");
        let split_row = viewer
            .split()
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    SplitLine::Pair(pair) if matches!(pair.left(), Some(LeftRow::Context { .. }))
                )
            })
            .expect("context split row");
        let area = Rect::new(0, 0, 60, 1);
        let columns = SplitColumns::of(area);
        let text = |buffer: &Buffer, from: u16, to: u16| -> String {
            (from..to).map(|x| buffer[(x, 0)].symbol()).collect()
        };
        for (is_cursor, is_selected, mark) in [
            (false, false, " "),
            (true, false, "▸"),
            (false, true, "│"),
            (true, true, "◆"),
        ] {
            let mut unified = Buffer::empty(area);
            draw_unified_single_row(
                &mut unified,
                area,
                0,
                &viewer,
                unified_row,
                is_cursor,
                is_selected,
                None,
            );
            assert_eq!(text(&unified, 0, 11), format!("12345{mark}23456"));

            let mut split = Buffer::empty(area);
            draw_split_single_row(
                &mut split,
                area,
                columns,
                0,
                &viewer,
                split_row,
                is_cursor,
                is_selected,
                None,
                None,
            );
            assert_eq!(
                text(&split, columns.old_number_x, columns.gutter_x),
                format!("12345{mark}")
            );
            assert_eq!(
                text(&split, columns.new_mark_x, columns.right_x),
                format!("{mark}23456")
            );
        }
    }

    #[test]
    fn unified_and_split_diffs_maintain_readable_contrast_across_themes() {
        let patch = "\
diff --git a/src/sample.rs b/src/sample.rs
--- a/src/sample.rs
+++ b/src/sample.rs
@@ -1,4 +1,4 @@
 pub fn keep_context(input: String) -> Option<usize> { let s = \"日本語日本語日本語日本語日本語日本語\"; Some(input.len() + s.len()) }
-    let old_val: u32 = 1; // old comment 日本語日本語日本語日本語日本語日本語
+    pub const NEW_VAL: String = String::new(); // new comment 日本語日本語日本語日本語日本語日本語
 }
";
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(patch)), rev(1)));

        let split_area = Rect::new(0, 0, 110, 12);
        let mut split_buf = Buffer::empty(split_area);
        pane.draw(&mut split_buf, split_area, true, None);
        for key in [
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('v'),
            KeyCode::Char('j'),
        ] {
            pane.key(&KeyEvent::from(key));
        }
        let mut split_selected = Buffer::empty(split_area);
        pane.draw(&mut split_selected, split_area, true, None);
        assert!(
            split_selected
                .content()
                .iter()
                .any(|cell| cell.symbol() == "…"),
            "split diff should render overflow ellipsis"
        );
        assert!(
            split_selected
                .content()
                .iter()
                .any(|cell| cell.bg == moonlight::SELECTED),
            "split diff should render selected rows"
        );
        assert!(
            split_selected
                .content()
                .iter()
                .any(|cell| cell.bg == ADD_EMPH_BG),
            "split diff should render added emphasis spans"
        );
        assert!(
            split_selected
                .content()
                .iter()
                .any(|cell| cell.bg == DEL_EMPH_BG),
            "split diff should render deleted emphasis spans"
        );
        moonlight::assert_buffer_contrast(&split_buf, "review split diff");
        moonlight::assert_buffer_contrast(&split_selected, "review split diff selected");

        pane.key(&KeyEvent::from(KeyCode::Esc));
        for ch in "/comment".chars() {
            pane.key(&KeyEvent::from(KeyCode::Char(ch)));
        }
        let mut split_search = Buffer::empty(split_area);
        pane.draw(&mut split_search, split_area, true, None);
        assert!(
            split_search
                .content()
                .iter()
                .any(|cell| cell.bg == SEARCH_BG),
            "split diff should render search highlight"
        );
        moonlight::assert_buffer_contrast(&split_search, "review split diff search");
        pane.key(&KeyEvent::from(KeyCode::Esc));

        let unified_area = Rect::new(0, 0, 56, 12);
        let mut unified_buf = Buffer::empty(unified_area);
        pane.draw(&mut unified_buf, unified_area, true, None);
        moonlight::assert_buffer_contrast(&unified_buf, "review unified diff");

        for key in [KeyCode::Char('v'), KeyCode::Char('j'), KeyCode::Char('j')] {
            pane.key(&KeyEvent::from(key));
        }
        let mut unified_selected = Buffer::empty(unified_area);
        pane.draw(&mut unified_selected, unified_area, true, None);
        assert!(
            unified_selected
                .content()
                .iter()
                .any(|cell| cell.symbol() == "…"),
            "unified diff should render overflow ellipsis"
        );
        assert!(
            unified_selected
                .content()
                .iter()
                .any(|cell| cell.bg == moonlight::SELECTED),
            "unified diff should render selected rows"
        );
        moonlight::assert_buffer_contrast(&unified_selected, "review unified diff selected");
    }

    #[test]
    fn active_file_tree_rows_maintain_readable_contrast_across_themes() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));

        let area = Rect::new(0, 0, 110, 12);
        pane.draw(&mut Buffer::empty(area), area, true, None);
        pane.key(&KeyEvent::from(KeyCode::Tab));

        let mut dir_buf = Buffer::empty(area);
        pane.draw(&mut dir_buf, area, true, None);
        assert!(
            dir_buf.content().iter().any(|cell| cell.symbol() == "▾"
                && cell.bg == moonlight::SELECTION_FOCUSED
                && cell.fg == moonlight::TEXT),
            "active directory chevron should promote to TEXT on SELECTION_FOCUSED"
        );
        moonlight::assert_buffer_contrast(&dir_buf, "review active dir tree row");

        pane.key(&KeyEvent::from(KeyCode::Enter));
        let mut folded_buf = Buffer::empty(area);
        pane.draw(&mut folded_buf, area, true, None);
        assert!(
            folded_buf.content().iter().any(|cell| cell.symbol() == "▸"
                && cell.bg == moonlight::SELECTION_FOCUSED
                && cell.fg == moonlight::TEXT),
            "active folded directory chevron should promote to TEXT on SELECTION_FOCUSED"
        );
        moonlight::assert_buffer_contrast(&folded_buf, "review active folded dir tree row");

        pane.key(&KeyEvent::from(KeyCode::Enter));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('m')));
        let mut viewed_buf = Buffer::empty(area);
        pane.draw(&mut viewed_buf, area, true, None);
        assert!(
            viewed_buf
                .content()
                .iter()
                .any(|cell| cell.symbol() == "✓" && cell.bg == moonlight::SELECTION_FOCUSED),
            "active viewed file should show check badge on SELECTION_FOCUSED"
        );
        assert!(
            viewed_buf.content().iter().any(|cell| cell.symbol() == "l"
                && cell.bg == moonlight::SELECTION_FOCUSED
                && cell.fg == moonlight::TEXT),
            "active viewed filename should promote to TEXT on SELECTION_FOCUSED"
        );
        moonlight::assert_buffer_contrast(&viewed_buf, "review active viewed file tree row");
    }

    #[test]
    fn review_pane_respects_single_key_shortcuts_modes_and_preserves_search_and_editor() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        let area = Rect::new(0, 0, 110, 12);
        pane.draw(&mut Buffer::empty(area), area, true, None);

        for ch in [
            'r', 'C', 'F', ')', '(', 'i', 'd', 'u', 'x', 'a', 'c', 'S', 'j', 'k', 'g', 'G', 'f',
            'm', ']', '[', '}', '{', 's', 'v', '/', 'n', 'N', 'e', '?',
        ] {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            let ev = KeyEvent::new(KeyCode::Char(ch), mods);
            assert_eq!(
                pane.key_with_capacity(&ev, true, SingleKeyShortcuts::Disabled),
                ReviewAction::None,
                "bare/shifted {ch} suppressed in Disabled mode"
            );
            assert_eq!(
                pane.key_with_capacity(&ev, true, SingleKeyShortcuts::Alt),
                ReviewAction::None,
                "bare/shifted {ch} suppressed in Alt mode"
            );
        }
        assert!(!pane.is_capturing_keys());
        assert!(!pane.is_searching());

        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('R'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::Reload
        );
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('F'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::OpenFindings { selected: None }
        );

        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::None
        );
        assert!(pane.is_searching(), "Alt+/ starts search");
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Char('r')),
                true,
                SingleKeyShortcuts::Disabled
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Esc),
                true,
                SingleKeyShortcuts::Disabled
            ),
            ReviewAction::None
        );
        assert!(!pane.is_searching());

        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Down),
                true,
                SingleKeyShortcuts::Disabled
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Down),
                true,
                SingleKeyShortcuts::Disabled
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::None
        );
        assert!(pane.is_capturing_keys(), "Alt+c opens local comment editor");
        for ch in ['o', 'k'] {
            assert_eq!(
                pane.key_with_capacity(
                    &KeyEvent::from(KeyCode::Char(ch)),
                    true,
                    SingleKeyShortcuts::Disabled
                ),
                ReviewAction::None
            );
        }
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                true,
                SingleKeyShortcuts::Disabled
            ),
            ReviewAction::None
        );
        assert!(!pane.is_capturing_keys());
        assert_eq!(pane.local_comments().len(), 1);
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Delete),
                true,
                SingleKeyShortcuts::Disabled
            ),
            ReviewAction::Info("comment deleted")
        );
        assert!(pane.local_comments().is_empty());
        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT),
                true,
                SingleKeyShortcuts::Alt
            ),
            ReviewAction::Info(COMMENT_RESTORED_NOTICE)
        );
        assert_eq!(pane.local_comments().len(), 1);
    }

    #[test]
    fn rounded_comment_box_skips_rendering_below_minimum_width() {
        let rendered = RenderedBox {
            content: BoxContent::Finding(0),
            out_of_diff: false,
            body_lines: vec!["hello".to_owned()],
        };
        let style = CommentBoxStyle {
            inactive_border_fg: moonlight::BLUE,
            active_hint: " hint ",
            body_fg: moonlight::TEXT,
        };
        for width in 0..6 {
            let area = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(area);
            for line_index in 0..rendered.height() {
                draw_rounded_comment_box_line(
                    &mut buf,
                    area,
                    &rendered,
                    line_index,
                    true,
                    style,
                    || panic!("header closure must not run when width < 6"),
                );
            }
            assert!(
                buf.content()
                    .iter()
                    .all(|cell| cell.symbol() == " " && cell.bg == Color::Reset),
                "width {width} should leave buffer untouched"
            );
        }
    }

    #[test]
    fn rounded_comment_box_omits_horizontal_inset_at_widths_six_and_seven() {
        let rendered = RenderedBox {
            content: BoxContent::LocalComment(0),
            out_of_diff: true,
            body_lines: vec!["abcdef".to_owned()],
        };
        let style = CommentBoxStyle {
            inactive_border_fg: moonlight::CYAN,
            active_hint: " i edit ",
            body_fg: moonlight::MUTE,
        };

        for width in [6_u16, 7_u16] {
            let area = Rect::new(0, 0, width, 3);
            let mut buf = Buffer::empty(area);
            for line_index in 0..rendered.height() {
                draw_rounded_comment_box_line(
                    &mut buf,
                    Rect::new(0, u16::try_from(line_index).unwrap(), width, 1),
                    &rendered,
                    line_index,
                    false,
                    style,
                    || {
                        assert_eq!(line_index, 0);
                        CommentBoxHeader {
                            title: " title".to_owned(),
                            badges: Vec::new(),
                        }
                    },
                );
            }

            assert_eq!(buf[(0, 0)].symbol(), "╭");
            assert_eq!(buf[(width - 1, 0)].symbol(), "╮");
            assert_eq!(buf[(0, 0)].fg, moonlight::YELLOW);
            assert_eq!(buf[(0, 0)].bg, moonlight::SURFACE);

            assert_eq!(buf[(0, 1)].symbol(), "│");
            assert_eq!(buf[(width - 1, 1)].symbol(), "│");
            assert_eq!(buf[(2, 1)].fg, moonlight::MUTE);
            assert_eq!(buf[(2, 1)].bg, moonlight::SURFACE);

            assert_eq!(buf[(0, 2)].symbol(), "╰");
            assert_eq!(buf[(width - 1, 2)].symbol(), "╯");
            assert_eq!(buf[(width - 1, 2)].fg, moonlight::YELLOW);
        }

        let area = Rect::new(0, 0, 8, 3);
        let mut buf = Buffer::empty(area);
        for line_index in 0..rendered.height() {
            draw_rounded_comment_box_line(
                &mut buf,
                Rect::new(0, u16::try_from(line_index).unwrap(), 8, 1),
                &rendered,
                line_index,
                true,
                style,
                || {
                    assert_eq!(line_index, 0);
                    CommentBoxHeader {
                        title: " title".to_owned(),
                        badges: Vec::new(),
                    }
                },
            );
        }
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(0, 0)].bg, Color::Reset);
        assert_eq!(buf[(1, 0)].symbol(), "╭");
        assert_eq!(buf[(1, 0)].fg, ACCENT);
        assert!(buf[(1, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(6, 0)].symbol(), "╮");
        assert_eq!(buf[(7, 0)].symbol(), " ");
        assert_eq!(buf[(7, 0)].bg, Color::Reset);
    }

    #[test]
    fn rounded_comment_box_bottom_hint_falls_back_when_inner_width_is_too_narrow() {
        let rendered = RenderedBox {
            content: BoxContent::Finding(0),
            out_of_diff: false,
            body_lines: vec!["body".to_owned()],
        };
        let hint = " i edit · t tag · x skip ";
        let style = CommentBoxStyle {
            inactive_border_fg: moonlight::BLUE,
            active_hint: hint,
            body_fg: moonlight::TEXT,
        };
        let last_line = rendered.height() - 1;
        let min_inner_for_hint = hint.width() + 2;
        let min_row_width_for_hint = u16::try_from(min_inner_for_hint + 4).unwrap();

        let narrow_area = Rect::new(0, 0, min_row_width_for_hint - 1, 1);
        let mut narrow_buf = Buffer::empty(narrow_area);
        draw_rounded_comment_box_line(
            &mut narrow_buf,
            narrow_area,
            &rendered,
            last_line,
            true,
            style,
            || panic!("header closure must not run on bottom border"),
        );
        let narrow_text = buffer_text(&narrow_buf, narrow_area);
        assert!(
            !narrow_text.contains(hint),
            "expected plain bottom border fallback:\n{narrow_text}"
        );
        assert_eq!(
            narrow_text.trim(),
            format!("╰{}╯", "─".repeat(min_inner_for_hint - 1))
        );

        let exact_area = Rect::new(0, 0, min_row_width_for_hint, 1);
        let mut exact_buf = Buffer::empty(exact_area);
        draw_rounded_comment_box_line(
            &mut exact_buf,
            exact_area,
            &rendered,
            last_line,
            true,
            style,
            || panic!("header closure must not run on bottom border"),
        );
        let exact_text = buffer_text(&exact_buf, exact_area);
        assert!(
            exact_text.contains(hint),
            "expected bottom hint at exact minimum width:\n{exact_text}"
        );
        assert_eq!(exact_text.trim(), format!("╰─{hint}─╯"));
        assert_eq!(exact_buf[(3, 0)].fg, moonlight::MUTE);
        assert_eq!(exact_buf[(3, 0)].bg, moonlight::SURFACE);
    }

    #[test]
    fn disabled_mode_menu_commands_drive_stranded_review_diff_workflows() {
        let mut pane = ReviewPane::loading();
        assert_eq!(pane.diff_context().focus, ReviewDiffFocus::Unloaded);
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::Reload,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::Reload
        );

        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        let area = Rect::new(0, 0, 140, 24);
        pane.draw(&mut Buffer::empty(area), area, true, None);
        let ctx = pane.diff_context();
        assert!(ctx.fits(ReviewDiffCommand::NextHunk));
        assert!(!ctx.fits(ReviewDiffCommand::NextMatch));
        assert!(!ctx.fits(ReviewDiffCommand::SendComments));

        assert_eq!(
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Char('r')),
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );

        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::ToggleLayout,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::ToggleFileTree,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::MarkFileViewed,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::NextFile,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::PrevFile,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::NextHunk,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::PrevHunk,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );

        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::Search,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert!(pane.is_capturing_keys());
        for ch in "let".chars() {
            let _ = pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Char(ch)),
                true,
                SingleKeyShortcuts::Disabled,
            );
        }
        let _ = pane.key_with_capacity(
            &KeyEvent::from(KeyCode::Enter),
            true,
            SingleKeyShortcuts::Disabled,
        );
        assert!(pane.diff_context().fits(ReviewDiffCommand::NextMatch));
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::NextMatch,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::PrevMatch,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );

        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::ToggleSelect,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        let selecting = pane.diff_context();
        assert!(selecting.fits(ReviewDiffCommand::AddComment));
        assert!(!selecting.fits(ReviewDiffCommand::EditComment));
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::AddComment,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        assert!(pane.is_capturing_keys());
        for ch in "nit".chars() {
            let _ = pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Char(ch)),
                true,
                SingleKeyShortcuts::Disabled,
            );
        }
        let _ = pane.key_with_capacity(
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            true,
            SingleKeyShortcuts::Disabled,
        );
        let with_comment = pane.diff_context();
        assert!(with_comment.fits(ReviewDiffCommand::SendComments));
        assert!(with_comment.fits(ReviewDiffCommand::EditComment));

        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::EditComment,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        let _ = pane.key_with_capacity(
            &KeyEvent::from(KeyCode::Esc),
            true,
            SingleKeyShortcuts::Disabled,
        );
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::BrowseComments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        let _ = pane.key_with_capacity(
            &KeyEvent::from(KeyCode::Esc),
            true,
            SingleKeyShortcuts::Disabled,
        );
        assert!(matches!(
            pane.run_diff_command(
                ReviewDiffCommand::SendComments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::SendComments(_)
        ));
        assert_eq!(
            pane.run_diff_command(
                ReviewDiffCommand::BrowseComments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None
        );
        let _ = pane.key_with_capacity(
            &KeyEvent::from(KeyCode::Delete),
            true,
            SingleKeyShortcuts::Disabled,
        );
        let _ = pane.key_with_capacity(
            &KeyEvent::from(KeyCode::Esc),
            true,
            SingleKeyShortcuts::Disabled,
        );
        assert!(
            pane.diff_context()
                .fits(ReviewDiffCommand::UndoDeleteComment)
        );
        assert!(matches!(
            pane.run_diff_command(
                ReviewDiffCommand::UndoDeleteComment,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::None | ReviewAction::Info(_)
        ));
        assert!(pane.diff_context().has_comments);

        assert!(matches!(
            pane.run_diff_command(
                ReviewDiffCommand::ExplainSelection,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::Explain(_)
        ));
        assert!(matches!(
            pane.run_diff_command(
                ReviewDiffCommand::AskSelection,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            ReviewAction::Ask(_)
        ));
    }

    #[test]
    fn split_diff_ribbon_cells_recolour_in_light_high_contrast_and_colourless() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));

        let area = Rect::new(0, 0, 110, 10);
        let mut dark_buf = Buffer::empty(area);
        let (overlay, _) = pane.draw(&mut dark_buf, area, true, None);
        assert!(overlay.is_none());

        let ribbon_positions: Vec<(u16, u16)> = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| matches!(dark_buf[(x, y)].symbol(), "▀" | "▄" | "█"))
            .collect();
        assert!(
            !ribbon_positions.is_empty(),
            "expected split diff ribbon glyphs in cell fallback"
        );

        let dark_palette = RIBBON_CELL_PALETTE;
        let dark_red = Color::Rgb(
            dark_palette.red_fill.r,
            dark_palette.red_fill.g,
            dark_palette.red_fill.b,
        );
        let dark_green = Color::Rgb(
            dark_palette.green_fill.r,
            dark_palette.green_fill.g,
            dark_palette.green_fill.b,
        );
        for &(x, y) in &ribbon_positions {
            let cell = &dark_buf[(x, y)];
            assert!(
                cell.fg == dark_red || cell.fg == dark_green,
                "dark ribbon cell fg {:?} must be a moonlight token",
                cell.fg
            );
            assert!(
                cell.bg == Color::Reset || cell.bg == dark_red || cell.bg == dark_green,
                "dark ribbon cell bg {:?} must be reset or a moonlight token",
                cell.bg
            );
        }

        for (scheme, contrast) in [
            (ColorScheme::Light, Contrast::Standard),
            (ColorScheme::Dark, Contrast::High),
            (ColorScheme::Light, Contrast::High),
        ] {
            let look = moonlight::Look::Moonlight(scheme, contrast);
            let expected = moonlight::ribbon_palette(scheme, contrast);
            let expected_red = Color::Rgb(
                expected.red_fill.r,
                expected.red_fill.g,
                expected.red_fill.b,
            );
            let expected_green = Color::Rgb(
                expected.green_fill.r,
                expected.green_fill.g,
                expected.green_fill.b,
            );
            let mut themed = dark_buf.clone();
            look.recolour(&mut themed);
            for &(x, y) in &ribbon_positions {
                let cell = &themed[(x, y)];
                assert!(
                    cell.fg == expected_red || cell.fg == expected_green,
                    "{look:?} ribbon cell fg {:?} must match themed moonlight token",
                    cell.fg
                );
                assert!(
                    cell.bg == Color::Reset || cell.bg == expected_red || cell.bg == expected_green,
                    "{look:?} ribbon cell bg {:?} must match themed moonlight token",
                    cell.bg
                );
            }
        }

        let mut colourless = dark_buf.clone();
        moonlight::Look::Colourless.recolour(&mut colourless);
        for &(x, y) in &ribbon_positions {
            let cell = &colourless[(x, y)];
            assert_eq!(cell.fg, Color::Reset);
            assert_eq!(cell.bg, Color::Reset);
        }
    }

    #[test]
    fn split_diff_kitty_ribbon_is_redrawn_when_the_palette_changes() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        let area = Rect::new(0, 0, 110, 10);
        let mut overlay_of = |scheme| {
            let mut buffer = Buffer::empty(area);
            pane.draw(&mut buffer, area, true, Some(kitty_of(scheme)))
                .0
                .expect("split review emits kitty ribbon overlay")
        };

        let dark = overlay_of(ColorScheme::Dark);
        let light = overlay_of(ColorScheme::Light);
        assert_ne!(dark.key, light.key);
        assert_ne!(dark.image.rgba(), light.image.rgba());

        let light_again = overlay_of(ColorScheme::Light);
        assert_eq!(light.key, light_again.key);
        assert!(Arc::ptr_eq(&light.image, &light_again.image));
    }

    #[test]
    fn shared_navigation_and_toggles_preserve_diff_and_tree_focus_behavior() {
        use std::fmt::Write;

        fn viewer(pane: &ReviewPane) -> &Viewer {
            let PaneState::Loaded { viewer, .. } = &pane.state else {
                panic!("review pane should be loaded");
            };
            viewer
        }
        fn selected_finding(pane: &ReviewPane) -> Option<&str> {
            let FindingsState::Loaded(state) = &pane.findings else {
                return None;
            };
            state.selected_finding.as_ref().map(FindingId::as_str)
        }

        let mut patch = String::new();
        for idx in 0..8 {
            let _ = writeln!(patch, "diff --git a/src/f{idx}.rs b/src/f{idx}.rs");
            let _ = writeln!(patch, "--- a/src/f{idx}.rs");
            let _ = writeln!(patch, "+++ b/src/f{idx}.rs");
            let _ = writeln!(patch, "@@ -1,3 +1,3 @@");
            let _ = writeln!(patch, " fn f{idx}() {{");
            let _ = writeln!(patch, "-    let old = {idx};");
            let _ = writeln!(patch, "+    let new = {idx};");
            let _ = writeln!(patch, " }}");
        }
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"b".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{"head_sha":"{sha}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/f0.rs","line":2,"side":"RIGHT","summary":"Check f0","body":"details"}}]}}"#
        );
        std::fs::write(dir.path().join("findings.md"), "# Review Findings\n").unwrap();
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(&patch)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        let area = Rect::new(0, 0, 120, 8);
        pane.draw(&mut Buffer::empty(area), area, true, None);

        assert!(!viewer(&pane).is_tree_focused());
        assert!(viewer(&pane).is_sidebar_open());

        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        assert_eq!(selected_finding(&pane), Some("f1"));
        let finding_row = viewer(&pane).cursor();

        pane.key(&KeyEvent::from(KeyCode::Down));
        assert_eq!(viewer(&pane).cursor(), finding_row + 1);
        assert_eq!(selected_finding(&pane), None);
        pane.key(&KeyEvent::from(KeyCode::Up));
        assert_eq!(viewer(&pane).cursor(), finding_row);
        assert_eq!(selected_finding(&pane), Some("f1"));

        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(viewer(&pane).cursor(), finding_row + 1);
        pane.key(&KeyEvent::from(KeyCode::Char('k')));
        assert_eq!(viewer(&pane).cursor(), finding_row);
        pane.key(&KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        let after_half_down = viewer(&pane).cursor();
        assert!(after_half_down > finding_row);
        pane.key(&KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(viewer(&pane).cursor(), finding_row);
        pane.key(&KeyEvent::from(KeyCode::PageDown));
        let after_page_down = viewer(&pane).cursor();
        assert!(after_page_down > after_half_down);
        pane.key(&KeyEvent::from(KeyCode::PageUp));
        assert_eq!(viewer(&pane).cursor(), finding_row);
        pane.key(&KeyEvent::from(KeyCode::End));
        let bottom_row = viewer(&pane).cursor();
        assert!(bottom_row > after_page_down);
        pane.key(&KeyEvent::from(KeyCode::Home));
        assert_eq!(viewer(&pane).cursor(), 0);
        pane.key(&KeyEvent::from(KeyCode::Char('G')));
        assert_eq!(viewer(&pane).cursor(), bottom_row);
        pane.key(&KeyEvent::from(KeyCode::Char('g')));
        assert_eq!(viewer(&pane).cursor(), 0);

        pane.key(&KeyEvent::from(KeyCode::Char('m')));
        assert_eq!(viewer(&pane).viewed_count(), 1);
        pane.key(&KeyEvent::from(KeyCode::Char('m')));
        assert_eq!(viewer(&pane).viewed_count(), 0);

        pane.key(&KeyEvent::from(KeyCode::Char('f')));
        assert!(!viewer(&pane).is_sidebar_open());
        pane.key(&KeyEvent::from(KeyCode::Char('f')));
        assert!(viewer(&pane).is_sidebar_open());

        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        assert_eq!(selected_finding(&pane), Some("f1"));
        pane.key(&KeyEvent::from(KeyCode::Esc));
        assert_eq!(selected_finding(&pane), None);
        assert_eq!(viewer(&pane).cursor(), finding_row);

        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert!(viewer(&pane).is_tree_focused());

        let initial_tree = viewer(&pane).tree_cursor();
        pane.key(&KeyEvent::from(KeyCode::Down));
        assert_eq!(viewer(&pane).tree_cursor(), initial_tree + 1);
        pane.key(&KeyEvent::from(KeyCode::Up));
        assert_eq!(viewer(&pane).tree_cursor(), initial_tree);
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(viewer(&pane).tree_cursor(), initial_tree + 1);
        pane.key(&KeyEvent::from(KeyCode::Char('k')));
        assert_eq!(viewer(&pane).tree_cursor(), initial_tree);
        pane.key(&KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        let tree_after_half = viewer(&pane).tree_cursor();
        assert!(tree_after_half > initial_tree);
        pane.key(&KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(viewer(&pane).tree_cursor(), initial_tree);
        pane.key(&KeyEvent::from(KeyCode::PageDown));
        let tree_after_page = viewer(&pane).tree_cursor();
        assert!(tree_after_page > tree_after_half);
        pane.key(&KeyEvent::from(KeyCode::PageUp));
        assert_eq!(viewer(&pane).tree_cursor(), initial_tree);
        pane.key(&KeyEvent::from(KeyCode::End));
        let tree_bottom = viewer(&pane).tree_cursor();
        assert!(tree_bottom > initial_tree);
        pane.key(&KeyEvent::from(KeyCode::Home));
        assert_eq!(viewer(&pane).tree_cursor(), 0);
        pane.key(&KeyEvent::from(KeyCode::Char('G')));
        assert_eq!(viewer(&pane).tree_cursor(), tree_bottom);
        pane.key(&KeyEvent::from(KeyCode::Char('g')));
        assert_eq!(viewer(&pane).tree_cursor(), 0);

        assert_eq!(viewer(&pane).cursor(), finding_row);
        assert_eq!(selected_finding(&pane), None);

        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('m')));
        assert_eq!(viewer(&pane).viewed_count(), 1);
        pane.key(&KeyEvent::from(KeyCode::Char('m')));
        assert_eq!(viewer(&pane).viewed_count(), 0);

        pane.key(&KeyEvent::from(KeyCode::Tab));
        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        assert_eq!(selected_finding(&pane), Some("f1"));
        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert!(viewer(&pane).is_tree_focused());
        pane.key(&KeyEvent::from(KeyCode::End));
        pane.key(&KeyEvent::from(KeyCode::Enter));
        assert!(!viewer(&pane).is_tree_focused());
        assert!(viewer(&pane).cursor() > finding_row);
        assert_eq!(selected_finding(&pane), None);

        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert!(viewer(&pane).is_tree_focused());
        pane.key(&KeyEvent::from(KeyCode::Esc));
        assert!(!viewer(&pane).is_tree_focused());

        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert!(viewer(&pane).is_tree_focused());
        pane.key(&KeyEvent::from(KeyCode::Char('f')));
        assert!(!viewer(&pane).is_sidebar_open());
        assert!(!viewer(&pane).is_tree_focused());
        pane.key(&KeyEvent::from(KeyCode::Char('f')));
        assert!(viewer(&pane).is_sidebar_open());

        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert!(viewer(&pane).is_tree_focused());
        pane.key(&KeyEvent::from(KeyCode::Tab));
        assert!(!viewer(&pane).is_tree_focused());
    }

    fn row_string(buffer: &Buffer, area: Rect, y: u16) -> String {
        (area.left()..area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn disabled_footer_only_offers_tab_when_the_tree_can_take_focus() {
        for (patch, width, tab) in [
            (SAMPLE, 80, true),
            (SAMPLE, SIDEBAR_PANE_COLS_MIN - 1, false),
            ("", 80, false),
        ] {
            let mut pane = ReviewPane::loading();
            assert!(pane.loaded(Ok(loaded_diff(patch)), rev(1)));
            let area = Rect::new(2, 3, width, 6);
            let mut buffer = Buffer::empty(area);
            pane.draw_with_shortcuts(&mut buffer, area, true, None, SingleKeyShortcuts::Disabled);
            let footer = row_string(&buffer, area, area.bottom() - 1);
            assert!(footer.contains("Space menu"), "{footer:?}");
            assert_eq!(footer.contains("Tab"), tab, "{footer:?}");
            pane.key_with_capacity(
                &KeyEvent::from(KeyCode::Tab),
                true,
                SingleKeyShortcuts::Disabled,
            );
            let PaneState::Loaded { viewer, .. } = &pane.state else {
                panic!("loaded pane");
            };
            assert_eq!(viewer.is_tree_focused(), tab);
        }
    }

    #[test]
    fn narrow_footers_keep_whole_hints_and_one_column_errors_use_the_body() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Err("fatal".to_owned()), rev(1)));
        for width in 1..=11 {
            let area = Rect::new(2, 3, width, 3);
            let mut buffer = Buffer::empty(area);
            pane.draw_with_shortcuts(&mut buffer, area, true, None, SingleKeyShortcuts::Disabled);
            let footer = row_string(&buffer, area, 5);
            assert!(
                matches!(footer.trim(), "…" | "Space" | "Space menu"),
                "{footer:?}"
            );
            if width == 1 {
                assert_eq!(row_string(&buffer, area, 4), "f");
            }
        }
    }

    #[test]
    fn review_footer_fits_every_mode_and_shortcut_setting_without_clipping_or_blanking() {
        let normal = |context| HintMode::Normal {
            context,
            can_show_tree: true,
        };
        let modes = [
            HintMode::Loading,
            HintMode::Failed,
            HintMode::Tree,
            HintMode::Visual,
            normal(ReviewFindingsContext::None),
            normal(ReviewFindingsContext::SummaryOnly),
            normal(ReviewFindingsContext::Findings),
            normal(ReviewFindingsContext::OnFinding),
        ];
        for width in [80u16, 120, 200] {
            let area = Rect::new(0, 0, width, 1);
            for shortcuts in [
                SingleKeyShortcuts::Enabled,
                SingleKeyShortcuts::Alt,
                SingleKeyShortcuts::Disabled,
            ] {
                for mode in modes {
                    let mut buffer = Buffer::empty(area);
                    let cursor = draw_hints(&mut buffer, area, mode, shortcuts);
                    assert!(cursor.is_none());
                    let rendered = row_string(&buffer, area, 0);
                    let trimmed = rendered.trim_end();
                    assert!(
                        !trimmed.trim().is_empty(),
                        "footer blank at width={width} shortcuts={shortcuts:?}"
                    );
                    let expected_end = match mode {
                        HintMode::Tree => "Esc back",
                        HintMode::Visual => "Esc clear",
                        HintMode::Normal { .. } if shortcuts == SingleKeyShortcuts::Disabled => {
                            "Tab pane"
                        }
                        _ if shortcuts == SingleKeyShortcuts::Disabled => "Space menu",
                        _ => "close",
                    };
                    assert!(
                        trimmed.ends_with(expected_end),
                        "{width} {shortcuts:?}: {trimmed:?}"
                    );
                    assert!(sweep::cells(trimmed) <= usize::from(width));
                }
            }
        }

        for (width, shortcuts, expected_close) in [
            (80u16, SingleKeyShortcuts::Enabled, "dd close"),
            (120, SingleKeyShortcuts::Enabled, "dd close"),
            (200, SingleKeyShortcuts::Alt, "Alt d d close"),
        ] {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw_hints(
                &mut buffer,
                area,
                normal(ReviewFindingsContext::None),
                shortcuts,
            );
            let rendered = row_string(&buffer, area, 0);
            assert!(
                rendered.contains(expected_close),
                "expected {expected_close:?} at width={width} shortcuts={shortcuts:?}, got: {rendered:?}"
            );
        }

        for mode in [
            HintMode::Loading,
            HintMode::Failed,
            normal(ReviewFindingsContext::OnFinding),
            normal(ReviewFindingsContext::Findings),
            normal(ReviewFindingsContext::SummaryOnly),
        ] {
            let area = Rect::new(0, 0, 80, 1);
            let mut buffer = Buffer::empty(area);
            draw_hints(&mut buffer, area, mode, SingleKeyShortcuts::Disabled);
            let rendered = row_string(&buffer, area, 0);
            assert!(
                rendered.contains("Space menu"),
                "expected Space menu fallback in Disabled mode, got: {rendered:?}"
            );
        }
    }

    #[test]
    fn review_header_pins_warnings_and_adapts_note_shortcuts() {
        let diff = Arc::new(
            LoadedDiff::of_wire(ReadDiffResponse {
                base: "main".to_owned(),
                head: "feat/review-pane-layout".to_owned(),
                head_oid: None,
                patch: SAMPLE.as_bytes().to_vec(),
                truncated: true,
                untracked: Vec::new(),
            })
            .unwrap(),
        );
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"c".repeat(40)).unwrap();
        let review_json = format!(
            r#"{{"head_sha":"{sha}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check","body":"details"}}]}}"#
        );
        std::fs::write(dir.path().join("findings.md"), "# Findings\n").unwrap();
        std::fs::write(dir.path().join("review.json"), review_json).unwrap();
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(Arc::clone(&diff)), rev(1)));
        assert!(sync_findings_from_disk(&mut pane, dir.path(), &sha, false));
        let PaneState::Loaded { viewer, .. } = &pane.state else {
            panic!("pane should be loaded");
        };

        let stale = DiffFailure::new("worktree changed");
        for width in [80u16, 120, 200] {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw_header(
                &mut buffer,
                area,
                viewer,
                Some(&stale),
                &pane.findings,
                2,
                SingleKeyShortcuts::Enabled,
            );
            let rendered = row_string(&buffer, area, 0);
            assert!(
                rendered.contains("[truncated]"),
                "header lost [truncated] at {width}: {rendered:?}"
            );
            assert!(
                rendered.contains("stale: worktree changed"),
                "header lost stale warning at {width}: {rendered:?}"
            );
        }

        let long_branch = Viewer::new(
            Arc::clone(&diff.patch),
            "main".to_owned(),
            "feature/".repeat(24),
        );
        for width in [80, 120] {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw_header(
                &mut buffer,
                area,
                &long_branch,
                None,
                &pane.findings,
                2,
                SingleKeyShortcuts::Enabled,
            );
            let header = row_string(&buffer, area, 0);
            assert!(header.contains("2 notes"), "{header}");
            assert!(header.contains("findings 1/1"), "{header}");
            assert!(header.contains('…'), "{header}");
            assert!(header.contains("[truncated]"), "{header}");
        }

        let bad_dir = tempfile::tempdir().unwrap();
        std::fs::write(bad_dir.path().join("review.json"), "{invalid").unwrap();
        let mut bad_pane = ReviewPane::loading();
        assert!(bad_pane.loaded(Ok(Arc::clone(&diff)), rev(1)));
        assert!(sync_findings_from_disk(
            &mut bad_pane,
            bad_dir.path(),
            &sha,
            false
        ));
        assert!(matches!(bad_pane.findings, FindingsState::Failed { .. }));
        for width in [80u16, 120] {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw_header(
                &mut buffer,
                area,
                viewer,
                Some(&stale),
                &bad_pane.findings,
                2,
                SingleKeyShortcuts::Enabled,
            );
            let rendered = row_string(&buffer, area, 0);
            assert!(
                rendered.contains("invalid review.json"),
                "header lost invalid review.json at {width}: {rendered:?}"
            );
            assert!(
                rendered.contains("[truncated]"),
                "header lost [truncated] at {width}: {rendered:?}"
            );
            assert!(
                rendered.contains("stale: worktree changed"),
                "header lost stale at {width}: {rendered:?}"
            );
        }

        let wide = Rect::new(0, 0, 200, 1);
        for (shortcuts, expected, forbidden) in [
            (
                SingleKeyShortcuts::Enabled,
                Some("(C list · S send)"),
                Some("Alt C"),
            ),
            (
                SingleKeyShortcuts::Alt,
                Some("(Alt C list · Alt S send)"),
                Some("(C list"),
            ),
            (SingleKeyShortcuts::Disabled, None, Some("C list")),
        ] {
            let mut buffer = Buffer::empty(wide);
            draw_header(
                &mut buffer,
                wide,
                viewer,
                Some(&stale),
                &pane.findings,
                2,
                shortcuts,
            );
            let rendered = row_string(&buffer, wide, 0);
            assert!(
                rendered.contains("2 notes"),
                "missing notes count: {rendered:?}"
            );
            if let Some(needle) = expected {
                assert!(
                    rendered.contains(needle),
                    "expected {needle:?} for {shortcuts:?}: {rendered:?}"
                );
            }
            if let Some(needle) = forbidden {
                assert!(
                    !rendered.contains(needle),
                    "unexpected {needle:?} for {shortcuts:?}: {rendered:?}"
                );
            }
        }
    }

    #[test]
    fn review_search_footer_tail_scrolls_long_query_and_keeps_cursor_and_hints() {
        let query =
            "validate_request_headers_and_signature_before_dispatching_upstream_worker_pool";
        assert_eq!(query.len(), 78);
        let long_query = format!("{query}x");
        assert_eq!(long_query.len(), 79);

        let mut patch = String::from(
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,4 +1,4 @@\n",
        );
        for idx in 0..4 {
            writeln!(patch, "+fn f{idx}() {{ {long_query}(); }}").unwrap();
        }
        let mut viewer = Viewer::new(
            Arc::new(Patch::parse(patch.as_bytes())),
            "main".to_owned(),
            "feat".to_owned(),
        );
        viewer.start_search();
        for ch in long_query.chars() {
            viewer.search_push(ch, 20);
        }
        let ViewerFocus::SearchEditing { found, .. } = viewer.focus() else {
            panic!("viewer should be in search editing");
        };
        let found = found.as_ref();
        assert_eq!(found.map(|matches| matches.count().get()), Some(4));

        let area_80 = Rect::new(0, 0, 80, 1);
        let mut buffer = Buffer::empty(area_80);
        let editing_cursor = draw_search_hint(
            &mut buffer,
            area_80,
            moonlight::SURFACE,
            &long_query,
            true,
            found,
            SingleKeyShortcuts::Enabled,
        );
        let rendered_editing = row_string(&buffer, area_80, 0);
        assert!(
            rendered_editing.contains(" /…"),
            "expected leading ellipsis: {rendered_editing:?}"
        );
        assert!(
            rendered_editing.contains("(1/4)"),
            "expected match count: {rendered_editing:?}"
        );
        assert!(
            rendered_editing.contains("Enter find · Esc cancel"),
            "expected editing hints: {rendered_editing:?}"
        );
        let placement = editing_cursor.expect("editing cursor must stay inside 80-col area");
        assert!(area_80.contains(placement.position));

        let mut buffer_committed = Buffer::empty(area_80);
        let committed_cursor = draw_search_hint(
            &mut buffer_committed,
            area_80,
            moonlight::SURFACE,
            &long_query,
            false,
            found,
            SingleKeyShortcuts::Enabled,
        );
        assert!(committed_cursor.is_none());
        let rendered_committed = row_string(&buffer_committed, area_80, 0);
        assert!(
            rendered_committed.contains(" /…"),
            "expected leading ellipsis: {rendered_committed:?}"
        );
        assert!(
            rendered_committed.contains("(1/4)"),
            "expected match count: {rendered_committed:?}"
        );
        assert!(
            rendered_committed.contains("n/N match · Esc clear"),
            "expected committed hints: {rendered_committed:?}"
        );

        let mut buffer_empty = Buffer::empty(area_80);
        assert!(
            draw_search_hint(
                &mut buffer_empty,
                area_80,
                moonlight::SURFACE,
                &long_query,
                false,
                None,
                SingleKeyShortcuts::Enabled,
            )
            .is_none()
        );
        let rendered_empty = row_string(&buffer_empty, area_80, 0);
        assert!(rendered_empty.contains("(0 matches)"));
        assert!(rendered_empty.contains("Esc clear"));

        let area_120 = Rect::new(0, 0, 120, 1);
        let mut buffer_120 = Buffer::empty(area_120);
        let cursor_120 = draw_search_hint(
            &mut buffer_120,
            area_120,
            moonlight::SURFACE,
            &long_query,
            true,
            found,
            SingleKeyShortcuts::Enabled,
        );
        let rendered_120 = row_string(&buffer_120, area_120, 0);
        assert!(rendered_120.contains(&long_query));
        assert!(rendered_120.contains("(1/4)"));
        assert!(rendered_120.contains("Enter find · Esc cancel"));
        assert!(area_120.contains(cursor_120.expect("cursor inside 120-col area").position));

        for narrow in [3u16, 10, 20, 35] {
            let area = Rect::new(0, 0, narrow, 1);
            let mut narrow_buf = Buffer::empty(area);
            let cursor = draw_search_hint(
                &mut narrow_buf,
                area,
                moonlight::SURFACE,
                &long_query,
                true,
                found,
                SingleKeyShortcuts::Enabled,
            );
            let placement = cursor.expect("editing cursor must stay inside area for width >= 3");
            assert!(area.contains(placement.position));
        }
    }

    #[test]
    fn search_cursor_follows_the_visible_graphemes_in_an_offset_pane() {
        let query = format!("{}界e\u{301}", "a".repeat(40));
        let area = Rect::new(7, 2, 10, 1);
        let mut buffer = Buffer::empty(area);
        let cursor = draw_hints(
            &mut buffer,
            area,
            HintMode::SearchEditing {
                query: &query,
                found: None,
            },
            SingleKeyShortcuts::Alt,
        )
        .expect("editing shows a cursor");
        assert_eq!(cursor.position, Position::new(area.right() - 1, area.y));
        assert_eq!(buffer[cursor.position].symbol(), " ");
        assert_eq!(buffer[(area.x + 2, area.y)].symbol(), "…");
        assert_eq!(buffer[(area.right() - 4, area.y)].symbol(), "界");
        assert_eq!(buffer[(area.right() - 2, area.y)].symbol(), "e\u{301}");
    }

    #[test]
    fn diff_failure_bounds_diagnostics_before_wrapping_or_showing_a_stale_header() {
        let mut pane = ReviewPane::loading();
        let oversized = "界".repeat(DiffFailure::BYTES_MAX);
        assert!(pane.loaded(Err(oversized.clone()), rev(1)));
        let PaneState::Failed { why, .. } = &pane.state else {
            panic!("first load failed");
        };
        assert!(why.0.len() <= DiffFailure::BYTES_MAX);
        assert!(why.0.ends_with("界…"));
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(2)));
        assert!(pane.loaded(Err(oversized), rev(3)));
        let PaneState::Loaded {
            stale: Some(why), ..
        } = &pane.state
        else {
            panic!("failed reload keeps the last diff");
        };
        assert!(why.0.len() <= DiffFailure::BYTES_MAX);
        assert!(why.0.ends_with("界…"));
        assert_eq!(DiffFailure::new(" \n\t\x1b").0, "Could not read changes");
    }

    #[test]
    fn review_failed_state_wraps_error_across_diff_area_rows() {
        let error = "read diff failed: fatal: bad revision 'origin/main...feat/review-pane-layout' (exit status 128)";
        assert!(error.len() >= 90);
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Err(error.to_owned()), rev(1)));

        let area = Rect::new(0, 0, 80, 10);
        let mut buffer = Buffer::empty(area);
        pane.draw_with_shortcuts(&mut buffer, area, true, None, SingleKeyShortcuts::Enabled);
        let body_rows: Vec<String> = (1..9).map(|y| row_string(&buffer, area, y)).collect();
        assert!(
            body_rows[1].contains("read diff failed: fatal: bad revision"),
            "first wrapped line missing: {body_rows:?}"
        );
        assert!(
            body_rows[2].contains("(exit status 128)"),
            "second wrapped line missing: {body_rows:?}"
        );
        assert_eq!(
            buffer.cell((1, 2)).map(|cell| cell.fg),
            Some(moonlight::RED)
        );
        assert_eq!(
            buffer.cell((1, 3)).map(|cell| cell.fg),
            Some(moonlight::RED)
        );

        let short = Rect::new(0, 0, 80, 4);
        let mut short_buf = Buffer::empty(short);
        pane.draw_with_shortcuts(
            &mut short_buf,
            short,
            true,
            None,
            SingleKeyShortcuts::Enabled,
        );
        assert!(row_string(&short_buf, short, 1).contains("read diff failed"));
        assert!(row_string(&short_buf, short, 2).contains("(exit status 128)"));
        let footer = row_string(&short_buf, short, 3);
        assert!(
            footer.contains("r reload"),
            "wrapped error must not overflow into footer: {footer:?}"
        );
    }
}

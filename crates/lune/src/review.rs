use std::collections::HashMap;
use std::fmt::Write as _;
use std::io;
use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_diff::highlight::{SyntaxRole, TokenSpan};
use lune_diff::layout::{LeftRow, RightRow, SplitLine, UnifiedRow};
use lune_diff::patch::{FilePath, PATCH_BYTES_MAX, Patch};
use lune_diff::ribbon::{
    GUTTER_COLS, Rgb, RibbonCell, RibbonImage, RibbonPalette, rasterize_cells, rasterize_rgba,
};
use lune_diff::tree::TreeNode;
use lune_diff::viewer::{
    ActiveLayout, LINE_NUMBER_COLS, SPLIT_HARD_MIN_WIDTH, SearchMatches, SelectionExcerpt, Viewer,
    ViewerFocus, find_case_insensitive_range,
};
use lune_diff::words::ByteSpan;
use lune_domain::flows::GitOid;
use lune_domain::reviews::{
    DiffSide, FINDINGS_MAX, FindingDisposition, FindingId, FindingTag, NonCommentTag,
    REVIEW_JSON_FILE, ReviewFinding, ReviewReport,
};
use lune_protocol::diff::ReadDiff;
use lune_protocol::said::Said;
use luned::api::ReadDiffResponse;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::moonlight;
use crate::review_findings::{
    DraftEditor, DraftPurpose, EditorOutcome, FindingsListState, ListOutcome, LoadOutcome,
    LoadedFindings, MutationOutcome, TagOutcome, TagPickerState, load_review_dir, sanitize_display,
    tag_color, wrap_box_text,
};
use crate::sidebar::{self, ACCENT};

pub const TAB: &str = "review";

pub const KITTY_BASE_ID: NonZeroU32 = NonZeroU32::new(4700).expect("kitty base id is non-zero");

const SIDEBAR_WIDTH_COLS: u16 = 28;
const SIDEBAR_PANE_COLS_MIN: u16 = 74;
const KITTY_CHUNK_BYTES: usize = 4096;

const _: () = assert!(PATCH_BYTES_MAX == lune_protocol::PATCH_BYTES_MAX);
const _: () = assert!(SIDEBAR_WIDTH_COLS < SIDEBAR_PANE_COLS_MIN);
const _: () = assert!(KITTY_CHUNK_BYTES > 0);
const _: () = assert!(KITTY_CHUNK_BYTES.is_multiple_of(4));

const DEL_BG: Color = Color::Rgb(0x36, 0x22, 0x30);
const DEL_EMPH_BG: Color = Color::Rgb(0x5c, 0x2e, 0x42);
const ADD_BG: Color = Color::Rgb(0x21, 0x33, 0x2e);
const ADD_EMPH_BG: Color = Color::Rgb(0x31, 0x57, 0x46);
const CURSOR_BG: Color = Color::Rgb(0x2b, 0x29, 0x40);
const SELECT_BG: Color = Color::Rgb(0x3d, 0x35, 0x5c);
const SEARCH_BG: Color = Color::Rgb(0x59, 0x4b, 0x28);

const RIBBON_PALETTE: RibbonPalette = RibbonPalette {
    red_fill: Rgb::new(0x4f, 0x29, 0x39),
    green_fill: Rgb::new(0x28, 0x4a, 0x3d),
    red_edge: Rgb::new(0x8c, 0x48, 0x60),
    green_edge: Rgb::new(0x4c, 0x85, 0x6c),
    fill_alpha: 225,
};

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
    FindingsList,
    NextFinding,
    PrevFinding,
    EditDraft,
    ChangeTag,
    ToggleSkip,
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
    Notice(String),
}

enum SaveResult {
    Saved,
    Conflict,
    Failed(String),
}

impl SaveResult {
    fn into_action(self) -> ReviewAction {
        match self {
            SaveResult::Saved => ReviewAction::None,
            SaveResult::Conflict => ReviewAction::Notice(
                "review.json changed on disk; reloaded latest findings".to_owned(),
            ),
            SaveResult::Failed(why) => ReviewAction::Notice(format!("review save failed: {why}")),
        }
    }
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
pub struct KittyTarget {
    pub cell_px: (NonZeroU16, NonZeroU16),
    pub image_id: NonZeroU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RibbonCacheKey {
    pub rect: RibbonRect,
    pub scroll: usize,
    pub revision: NonZeroU64,
    pub cell_px: (NonZeroU16, NonZeroU16),
}

#[derive(Clone, Debug)]
pub struct RibbonOverlay {
    pub image_id: NonZeroU32,
    pub rect: RibbonRect,
    pub key: RibbonCacheKey,
    pub image: Arc<RibbonImage>,
}

#[derive(Debug)]
enum PaneState {
    Loading,
    Failed {
        why: String,
        revision: NonZeroU64,
    },
    Loaded {
        viewer: Box<Viewer>,
        revision: NonZeroU64,
        stale: Option<String>,
    },
}

#[derive(Debug)]
struct LoadedFindingsState {
    loaded: LoadedFindings,
    selected_finding: Option<FindingId>,
    modal: Option<FindingsModal>,
}

#[derive(Debug)]
enum FindingsState {
    Unloaded,
    Absent {
        dir: PathBuf,
        head_oid: GitOid,
    },
    Loaded(Box<LoadedFindingsState>),
    Failed {
        dir: PathBuf,
        head_oid: GitOid,
        error: String,
    },
}

#[derive(Debug)]
enum FindingsModal {
    List(FindingsListState),
    Edit(DraftEditor),
    Tag(TagPickerState),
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

#[derive(Clone, Debug)]
struct RenderedBox {
    finding_index: usize,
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
struct DisplayCacheKey {
    diff_revision: NonZeroU64,
    active_layout: ActiveLayout,
    diff_width: u16,
    findings_revision: u64,
}

#[derive(Clone, Debug, Default)]
struct DisplayPlan {
    anchors: Vec<FindingAnchor>,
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
    display_scroll: usize,
    last_area: Rect,
    tree_scroll: usize,
    cached_plan: Option<(DisplayCacheKey, DisplayPlan)>,
    cached_ribbon: Option<(RibbonCacheKey, Option<Arc<RibbonImage>>)>,
}

impl ReviewPane {
    #[must_use]
    pub fn loading() -> ReviewPane {
        ReviewPane {
            state: PaneState::Loading,
            head_oid: None,
            findings: FindingsState::Unloaded,
            findings_revision: 0,
            display_scroll: 0,
            last_area: Rect::default(),
            tree_scroll: 0,
            cached_plan: None,
            cached_ribbon: None,
        }
    }

    fn invalidate_plan(&mut self) {
        self.findings_revision = self.findings_revision.wrapping_add(1);
        self.cached_plan = None;
        self.cached_ribbon = None;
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
        match response {
            Ok(diff) => {
                self.cached_ribbon = None;
                self.cached_plan = None;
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
    pub fn findings_revision(&self) -> u64 {
        self.findings_revision
    }

    #[must_use]
    pub fn findings_target(&self) -> Option<(&Path, &GitOid)> {
        match &self.findings {
            FindingsState::Loaded(state) => {
                Some((state.loaded.dir.as_path(), state.loaded.report.head_sha()))
            }
            FindingsState::Absent { dir, head_oid }
            | FindingsState::Failed { dir, head_oid, .. } => Some((dir.as_path(), head_oid)),
            FindingsState::Unloaded => None,
        }
    }

    #[must_use]
    pub fn sync_findings(&mut self, dir: &Path, expected_head: &GitOid, force: bool) -> bool {
        if let FindingsState::Loaded(state) = &self.findings
            && matches!(state.modal, Some(FindingsModal::Edit(_)))
            && state.loaded.dir == dir
            && state.loaded.report.head_sha() == expected_head
        {
            return false;
        }
        if !force {
            match &self.findings {
                FindingsState::Loaded(state)
                    if state.loaded.dir == dir
                        && state.loaded.report.head_sha() == expected_head =>
                {
                    return false;
                }
                FindingsState::Failed {
                    dir: cached_dir,
                    head_oid,
                    ..
                } if cached_dir == dir && head_oid == expected_head => {
                    return false;
                }
                FindingsState::Absent {
                    dir: cached_dir,
                    head_oid,
                } if cached_dir == dir
                    && head_oid == expected_head
                    && !dir.join(REVIEW_JSON_FILE).exists() =>
                {
                    return false;
                }
                FindingsState::Unloaded
                | FindingsState::Absent { .. }
                | FindingsState::Loaded(_)
                | FindingsState::Failed { .. } => {}
            }
        }
        let outcome = load_review_dir(dir, expected_head);
        self.apply_findings_outcome(dir.to_owned(), expected_head.clone(), outcome)
    }

    #[must_use]
    pub fn clear_findings(&mut self) -> bool {
        if matches!(self.findings, FindingsState::Unloaded) {
            return false;
        }
        self.findings = FindingsState::Unloaded;
        self.display_scroll = 0;
        self.invalidate_plan();
        true
    }

    fn apply_findings_outcome(
        &mut self,
        dir: PathBuf,
        head_oid: GitOid,
        outcome: LoadOutcome,
    ) -> bool {
        let prev = std::mem::replace(&mut self.findings, FindingsState::Unloaded);
        match outcome {
            LoadOutcome::Absent => {
                let had = !matches!(prev, FindingsState::Unloaded | FindingsState::Absent { .. });
                self.findings = FindingsState::Absent { dir, head_oid };
                self.display_scroll = 0;
                if had {
                    self.invalidate_plan();
                }
                had
            }
            LoadOutcome::Failed { error } => {
                self.findings = FindingsState::Failed {
                    dir,
                    head_oid,
                    error,
                };
                self.invalidate_plan();
                true
            }
            LoadOutcome::Loaded(loaded) => {
                let (prev_selected, prev_modal) = match prev {
                    FindingsState::Loaded(state) => (state.selected_finding, state.modal),
                    FindingsState::Unloaded
                    | FindingsState::Absent { .. }
                    | FindingsState::Failed { .. } => (None, None),
                };
                let selected_finding = prev_selected.filter(|id| loaded.finding(id).is_some());
                let modal_stale = match &prev_modal {
                    Some(FindingsModal::Edit(editor)) => {
                        loaded.finding(&editor.finding_id).is_none_or(|finding| {
                            finding.tag() != editor.purpose.source_tag() || finding.is_posted()
                        })
                    }
                    Some(FindingsModal::Tag(picker)) => {
                        loaded.finding(&picker.finding_id).is_none_or(|finding| {
                            finding.tag() != picker.current_tag || finding.is_posted()
                        })
                    }
                    Some(FindingsModal::List(_)) | None => false,
                };
                let modal = if modal_stale { None } else { prev_modal };
                self.findings = FindingsState::Loaded(Box::new(LoadedFindingsState {
                    loaded: *loaded,
                    selected_finding,
                    modal,
                }));
                self.invalidate_plan();
                true
            }
        }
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
        matches!(
            &self.findings,
            FindingsState::Loaded(state) if state.modal.is_some()
        )
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        self.is_searching() || self.has_modal()
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if let FindingsState::Loaded(state) = &mut self.findings
            && let Some(FindingsModal::Edit(editor)) = &mut state.modal
        {
            return editor.paste(text);
        }
        false
    }

    pub fn run_command(&mut self, command: ReviewCommand) -> ReviewAction {
        let (_, body, _) = if self.last_area.is_empty() {
            (Rect::default(), Rect::default(), false)
        } else {
            self.sync_geometry(self.last_area)
        };
        match command {
            ReviewCommand::FindingsList => {
                self.open_findings_list();
                ReviewAction::None
            }
            ReviewCommand::NextFinding => {
                self.step_finding(StepDirection::Next, body);
                ReviewAction::None
            }
            ReviewCommand::PrevFinding => {
                self.step_finding(StepDirection::Prev, body);
                ReviewAction::None
            }
            ReviewCommand::EditDraft => self.open_edit_for_current(false),
            ReviewCommand::ChangeTag => self.open_tag_picker_for_current(false),
            ReviewCommand::ToggleSkip => self.toggle_skip_for_current(),
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> ReviewAction {
        if key.kind == KeyEventKind::Release {
            return ReviewAction::None;
        }
        let (_, body, can_show_tree) = if self.last_area.is_empty() {
            (Rect::default(), Rect::default(), false)
        } else {
            self.sync_geometry(self.last_area)
        };
        if self.has_modal() {
            return self.modal_key(key, body);
        }
        if self.is_searching() {
            return self.search_key(key, body);
        }
        let bare = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if bare && key.code == KeyCode::Char('r') {
            return ReviewAction::Reload;
        }
        let viewport = usize::from(body.height).max(1);
        let half_page = viewport.div_ceil(2);
        let last_area = self.last_area;

        let in_diff = matches!(
            &self.state,
            PaneState::Loaded { viewer, .. } if !viewer.is_tree_focused() && !viewer.is_selecting()
        );
        if in_diff {
            match key.code {
                KeyCode::Char('F') if shift || bare => {
                    if matches!(self.findings, FindingsState::Loaded(_)) {
                        self.open_findings_list();
                    }
                    return ReviewAction::None;
                }
                KeyCode::Char(')') if shift || bare => {
                    self.step_finding(StepDirection::Next, body);
                    return ReviewAction::None;
                }
                KeyCode::Char('(') if shift || bare => {
                    self.step_finding(StepDirection::Prev, body);
                    return ReviewAction::None;
                }
                KeyCode::Char('i') if bare => {
                    return self.open_edit_for_current(false);
                }
                KeyCode::Char('t') if bare => {
                    return self.open_tag_picker_for_current(false);
                }
                KeyCode::Char('x') if bare => {
                    return self.toggle_skip_for_current();
                }
                _ => {}
            }
        }

        let PaneState::Loaded { viewer, .. } = &mut self.state else {
            return ReviewAction::None;
        };
        let mut geometry_changed = false;
        let mut cursor_moved = false;
        match viewer.focus() {
            ViewerFocus::Tree => match key.code {
                KeyCode::Char('j') | KeyCode::Down if bare => viewer.move_down(1, viewport),
                KeyCode::Char('k') | KeyCode::Up if bare => viewer.move_up(1, viewport),
                KeyCode::Char('d') if ctrl => viewer.move_down(half_page, viewport),
                KeyCode::Char('u') if ctrl => viewer.move_up(half_page, viewport),
                KeyCode::PageDown if bare => viewer.move_down(viewport, viewport),
                KeyCode::PageUp if bare => viewer.move_up(viewport, viewport),
                KeyCode::Char('g') | KeyCode::Home if bare => viewer.top(viewport),
                KeyCode::Char('G') if shift || bare => viewer.bottom(viewport),
                KeyCode::End if bare => viewer.bottom(viewport),
                KeyCode::Char('f') if bare => {
                    viewer.toggle_sidebar();
                    geometry_changed = true;
                }
                KeyCode::Tab if bare => {
                    viewer.toggle_focus(can_show_tree);
                    geometry_changed = true;
                }
                KeyCode::Char('m') if bare => viewer.toggle_viewed(),
                KeyCode::Enter if bare => {
                    viewer.activate_tree_entry(viewport);
                    cursor_moved = true;
                }
                KeyCode::Esc if bare => viewer.unfocus_sidebar(),
                _ => {}
            },
            ViewerFocus::Diff { .. } => match key.code {
                KeyCode::Char('j') | KeyCode::Down if bare => {
                    viewer.move_down(1, viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('k') | KeyCode::Up if bare => {
                    viewer.move_up(1, viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('d') if ctrl => {
                    viewer.move_down(half_page, viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('u') if ctrl => {
                    viewer.move_up(half_page, viewport);
                    cursor_moved = true;
                }
                KeyCode::PageDown if bare => {
                    viewer.move_down(viewport, viewport);
                    cursor_moved = true;
                }
                KeyCode::PageUp if bare => {
                    viewer.move_up(viewport, viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('g') | KeyCode::Home if bare => {
                    viewer.top(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('G') if shift || bare => {
                    viewer.bottom(viewport);
                    cursor_moved = true;
                }
                KeyCode::End if bare => {
                    viewer.bottom(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char(']') if bare => {
                    viewer.next_hunk(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('[') if bare => {
                    viewer.prev_hunk(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('}') if shift || bare => {
                    viewer.next_file(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('{') if shift || bare => {
                    viewer.prev_file(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('s') if bare => {
                    viewer.toggle_layout(body.width);
                    cursor_moved = true;
                }
                KeyCode::Char('f') if bare => {
                    viewer.toggle_sidebar();
                    geometry_changed = true;
                }
                KeyCode::Tab if bare => {
                    viewer.toggle_focus(can_show_tree);
                    geometry_changed = true;
                }
                KeyCode::Char('m') if bare => viewer.toggle_viewed(),
                KeyCode::Char('v') if bare => viewer.toggle_select(),
                KeyCode::Char('/') if bare => viewer.start_search(),
                KeyCode::Char('n') if bare => {
                    viewer.search_next(viewport);
                    cursor_moved = true;
                }
                KeyCode::Char('N') if shift || bare => {
                    viewer.search_prev(viewport);
                    cursor_moved = true;
                }
                KeyCode::Esc if bare => {
                    if viewer.is_selecting() {
                        viewer.clear_select();
                    } else if viewer.committed_search().is_some() {
                        viewer.search_cancel();
                    } else if let FindingsState::Loaded(state) = &mut self.findings {
                        state.selected_finding = None;
                    }
                }
                KeyCode::Char('e') if bare => {
                    if let Some(excerpt) = viewer.selected_excerpt() {
                        return ReviewAction::Explain(excerpt);
                    }
                }
                KeyCode::Char('?') if shift || bare => {
                    if let Some(excerpt) = viewer.selected_excerpt() {
                        return ReviewAction::Ask(excerpt);
                    }
                }
                _ => {}
            },
            ViewerFocus::SearchEditing { .. } => {
                unreachable!("search editing is handled before mode dispatch")
            }
        }
        if geometry_changed && !last_area.is_empty() {
            let (_, diff_area, _) = self.sync_geometry(last_area);
            self.keep_display_visible(diff_area, None);
        }
        if cursor_moved {
            self.sync_selection_from_cursor(body);
        }
        ReviewAction::None
    }

    fn modal_key(&mut self, key: &KeyEvent, body: Rect) -> ReviewAction {
        let modal = {
            let FindingsState::Loaded(state) = &mut self.findings else {
                return ReviewAction::None;
            };
            let Some(modal) = state.modal.take() else {
                return ReviewAction::None;
            };
            modal
        };
        match modal {
            FindingsModal::List(mut list) => {
                let outcome = match &self.findings {
                    FindingsState::Loaded(state) => list.key(key, &state.loaded.report),
                    FindingsState::Unloaded
                    | FindingsState::Absent { .. }
                    | FindingsState::Failed { .. } => ListOutcome::Close,
                };
                match outcome {
                    ListOutcome::Continue => {
                        if let FindingsState::Loaded(state) = &mut self.findings {
                            state.modal = Some(FindingsModal::List(list));
                        }
                        ReviewAction::None
                    }
                    ListOutcome::Close => ReviewAction::None,
                    ListOutcome::Jump(idx) => {
                        self.jump_to_finding_index(idx, body);
                        ReviewAction::None
                    }
                    ListOutcome::Edit(idx) => {
                        self.select_finding_index(idx);
                        let action = self.open_edit_for_current(true);
                        if action != ReviewAction::None
                            && let FindingsState::Loaded(state) = &mut self.findings
                        {
                            state.modal = Some(FindingsModal::List(list));
                        }
                        action
                    }
                    ListOutcome::Tag(idx) => {
                        self.select_finding_index(idx);
                        let action = self.open_tag_picker_for_current(true);
                        if action != ReviewAction::None
                            && let FindingsState::Loaded(state) = &mut self.findings
                        {
                            state.modal = Some(FindingsModal::List(list));
                        }
                        action
                    }
                    ListOutcome::ToggleSkip(idx) => {
                        self.select_finding_index(idx);
                        let action = self.toggle_skip_for_current();
                        if action == ReviewAction::None {
                            if let FindingsState::Loaded(state) = &mut self.findings {
                                state.modal = Some(FindingsModal::List(list));
                            }
                        } else {
                            self.open_findings_list();
                        }
                        action
                    }
                }
            }
            FindingsModal::Tag(mut picker) => match picker.key(key) {
                TagOutcome::Continue => {
                    if let FindingsState::Loaded(state) = &mut self.findings {
                        state.modal = Some(FindingsModal::Tag(picker));
                    }
                    ReviewAction::None
                }
                TagOutcome::Cancel => {
                    if picker.return_to_list {
                        self.open_findings_list();
                    }
                    ReviewAction::None
                }
                TagOutcome::Pick(new_tag) => {
                    let finding_id = picker.finding_id.clone();
                    let return_to_list = picker.return_to_list;
                    if new_tag == picker.current_tag {
                        if return_to_list {
                            self.open_findings_list();
                        }
                        return ReviewAction::None;
                    }
                    if new_tag == FindingTag::Comment {
                        if let Some(from) = NonCommentTag::of(picker.current_tag)
                            && let FindingsState::Loaded(state) = &mut self.findings
                            && let Some(finding) = state.loaded.finding(&finding_id)
                        {
                            state.modal = Some(FindingsModal::Edit(
                                DraftEditor::promote_to_comment(finding, from, return_to_list),
                            ));
                        }
                        return ReviewAction::None;
                    }
                    let action = self
                        .apply_tag_change(&finding_id, new_tag, None)
                        .into_action();
                    if return_to_list {
                        self.open_findings_list();
                    }
                    action
                }
            },
            FindingsModal::Edit(mut editor) => match editor.key(key) {
                EditorOutcome::Continue => {
                    if let FindingsState::Loaded(state) = &mut self.findings {
                        state.modal = Some(FindingsModal::Edit(editor));
                    }
                    ReviewAction::None
                }
                EditorOutcome::Cancel => {
                    if editor.return_to_list {
                        self.open_findings_list();
                    }
                    ReviewAction::None
                }
                EditorOutcome::Save(draft) => {
                    let finding_id = editor.finding_id.clone();
                    let purpose = editor.purpose;
                    let return_to_list = editor.return_to_list;
                    let result = match purpose {
                        DraftPurpose::Edit(_) => self.apply_draft_edit(&finding_id, draft),
                        DraftPurpose::PromoteToComment { .. } => {
                            self.apply_tag_change(&finding_id, FindingTag::Comment, Some(draft))
                        }
                    };
                    match result {
                        SaveResult::Saved => {
                            if return_to_list {
                                self.open_findings_list();
                            }
                            ReviewAction::None
                        }
                        SaveResult::Conflict => {
                            editor.error = Some(
                                "review.json changed on disk and was reloaded; press Ctrl+S again to apply your draft"
                                    .to_owned(),
                            );
                            if let FindingsState::Loaded(state) = &mut self.findings {
                                state.modal = Some(FindingsModal::Edit(editor));
                            }
                            ReviewAction::Notice(
                                "review.json changed on disk; reloaded latest findings".to_owned(),
                            )
                        }
                        SaveResult::Failed(why) => {
                            editor.error = Some(format!("save failed: {why}"));
                            if let FindingsState::Loaded(state) = &mut self.findings {
                                state.modal = Some(FindingsModal::Edit(editor));
                            }
                            ReviewAction::Notice(format!("review save failed: {why}"))
                        }
                    }
                }
            },
        }
    }

    fn mutate_loaded_findings(
        &mut self,
        mutate: impl FnOnce(&mut ReviewReport) -> Result<(), String>,
        keep_visible: bool,
    ) -> SaveResult {
        let outcome = {
            let FindingsState::Loaded(state) = &mut self.findings else {
                return SaveResult::Saved;
            };
            state.loaded.mutate_and_save(mutate)
        };
        match outcome {
            Ok(MutationOutcome::Saved) => {
                self.invalidate_plan();
                if keep_visible && !self.last_area.is_empty() {
                    let (_, diff_area, _) = self.sync_geometry(self.last_area);
                    self.keep_display_visible(diff_area, None);
                }
                SaveResult::Saved
            }
            Ok(MutationOutcome::Conflict) => {
                if let FindingsState::Loaded(state) = &mut self.findings {
                    if state
                        .selected_finding
                        .as_ref()
                        .is_some_and(|id| state.loaded.finding(id).is_none())
                    {
                        state.selected_finding = None;
                    }
                    state.modal = None;
                }
                self.invalidate_plan();
                if keep_visible && !self.last_area.is_empty() {
                    let (_, diff_area, _) = self.sync_geometry(self.last_area);
                    self.keep_display_visible(diff_area, None);
                }
                SaveResult::Conflict
            }
            Err(why) => SaveResult::Failed(why),
        }
    }

    fn apply_draft_edit(&mut self, id: &FindingId, draft: String) -> SaveResult {
        let id = id.clone();
        self.mutate_loaded_findings(move |report| report.edit_finding_draft(&id, &draft), true)
    }

    fn apply_tag_change(
        &mut self,
        id: &FindingId,
        new_tag: FindingTag,
        draft: Option<String>,
    ) -> SaveResult {
        let id = id.clone();
        self.mutate_loaded_findings(
            move |report| report.set_finding_tag(&id, new_tag, draft.as_deref()),
            true,
        )
    }

    fn toggle_skip_for_current(&mut self) -> ReviewAction {
        let Some(id) = self.current_finding_id() else {
            return ReviewAction::None;
        };
        if let FindingsState::Loaded(state) = &mut self.findings {
            state.selected_finding = Some(id.clone());
        }
        self.mutate_loaded_findings(
            move |report| report.toggle_finding_skipped(&id).map(|_| ()),
            false,
        )
        .into_action()
    }

    fn open_findings_list(&mut self) {
        let FindingsState::Loaded(state) = &mut self.findings else {
            return;
        };
        let list = FindingsListState::open(&state.loaded.report, state.selected_finding.as_ref());
        state.modal = Some(FindingsModal::List(list));
    }

    fn open_edit_for_current(&mut self, return_to_list: bool) -> ReviewAction {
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
            return ReviewAction::Notice("review: posted findings cannot be edited".to_owned());
        }
        state.modal = Some(FindingsModal::Edit(DraftEditor::edit(
            finding,
            return_to_list,
        )));
        ReviewAction::None
    }

    fn open_tag_picker_for_current(&mut self, return_to_list: bool) -> ReviewAction {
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
            return ReviewAction::Notice("review: posted findings cannot change tag".to_owned());
        }
        state.modal = Some(FindingsModal::Tag(TagPickerState::open(
            finding,
            return_to_list,
        )));
        ReviewAction::None
    }

    fn select_finding_index(&mut self, index: usize) {
        if let FindingsState::Loaded(state) = &mut self.findings
            && let Some(finding) = state.loaded.report.findings().get(index)
        {
            state.selected_finding = Some(finding.id().clone());
        }
    }

    fn ensure_display_plan(&mut self, diff_width: u16) -> Option<&DisplayPlan> {
        let (
            PaneState::Loaded {
                viewer, revision, ..
            },
            FindingsState::Loaded(state),
        ) = (&self.state, &self.findings)
        else {
            return None;
        };
        let key = DisplayCacheKey {
            diff_revision: *revision,
            active_layout: viewer.active_layout(),
            diff_width,
            findings_revision: self.findings_revision,
        };
        let hit = self
            .cached_plan
            .as_ref()
            .is_some_and(|(cached_key, _)| *cached_key == key);
        if !hit {
            let plan = build_display_plan(viewer, &state.loaded, diff_width);
            self.cached_plan = Some((key, plan));
        }
        self.cached_plan.as_ref().map(|(_, plan)| plan)
    }

    fn current_anchors(&self, viewer: &Viewer, loaded: &LoadedFindings) -> Vec<FindingAnchor> {
        if let PaneState::Loaded { revision, .. } = &self.state
            && let Some((key, plan)) = &self.cached_plan
            && key.diff_revision == *revision
            && key.active_layout == viewer.active_layout()
            && key.findings_revision == self.findings_revision
        {
            return plan.anchors.clone();
        }
        anchor_findings(viewer, loaded.report.findings())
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
                && state.loaded.report.findings()[idx].tag() == FindingTag::Comment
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
                                && state.loaded.report.findings()[*idx].tag() == FindingTag::Comment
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
        if !matches!(self.findings, FindingsState::Loaded(_)) {
            self.display_scroll = viewer_scroll;
            return;
        }
        let viewport = usize::from(body.height).max(1);
        let Some(plan) = self.ensure_display_plan(body.width) else {
            self.display_scroll = viewer_scroll;
            return;
        };
        if plan.boxes.is_empty() {
            self.display_scroll = viewer_scroll;
            return;
        }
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
            (disp, disp)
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
                                Some(Err(plan.boxes[box_index].finding_index))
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

    fn findings_error_text(&self) -> Option<&str> {
        match &self.findings {
            FindingsState::Failed { error, .. } => Some(error.as_str()),
            FindingsState::Unloaded | FindingsState::Absent { .. } | FindingsState::Loaded(_) => {
                None
            }
        }
    }

    fn selected_non_comment_finding(&self) -> Option<(usize, &ReviewFinding)> {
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
        (finding.tag() != FindingTag::Comment).then_some((idx, finding))
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        kitty: Option<KittyTarget>,
    ) -> Option<RibbonOverlay> {
        self.last_area = area;
        if area.is_empty() {
            return None;
        }
        let header = Rect::new(area.x, area.y, area.width, 1);
        let footer_y = area.bottom().saturating_sub(1);
        let has_footer = area.height >= 2;
        let footer = if has_footer {
            Rect::new(area.x, footer_y, area.width, 1)
        } else {
            Rect::default()
        };
        let has_error_banner = self.findings_error_text().is_some() && area.height >= 3;
        let has_selected_strip = self.selected_non_comment_finding().is_some() && area.height >= 4;
        let (tree_area, diff_area, _) = self.sync_geometry(area);
        let width_changed = self
            .cached_plan
            .as_ref()
            .is_some_and(|(key, _)| key.diff_width != diff_area.width);
        let _ = self.ensure_display_plan(diff_area.width);
        if width_changed {
            self.keep_display_visible(diff_area, None);
        }

        if has_error_banner && let Some(error) = self.findings_error_text() {
            let banner_area = Rect::new(area.x, area.y + 1, area.width, 1);
            draw_banner(
                buffer,
                banner_area,
                &format!(" review.json error: {error}"),
                moonlight::RED,
            );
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
                if !diff_area.is_empty() {
                    let message = format!(" {why}");
                    buffer.set_stringn(
                        diff_area.x,
                        diff_area.y + 1.min(diff_area.height.saturating_sub(1)),
                        &message,
                        usize::from(diff_area.width),
                        Style::new().fg(moonlight::RED),
                    );
                }
                None
            }
            PaneState::Loaded {
                viewer,
                revision,
                stale,
            } => {
                let viewport = usize::from(diff_area.height).max(1);
                viewer.keep_visible(viewport);
                draw_header(buffer, header, viewer, stale.as_deref(), &self.findings);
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
                        let separator_style = Style::new().fg(moonlight::LIFTED);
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
                } else if has_boxes
                    && let (Some(plan), FindingsState::Loaded(state)) =
                        (cached_plan, &self.findings)
                {
                    let scroll_max = plan.rows.len().saturating_sub(viewport);
                    self.display_scroll = self.display_scroll.min(scroll_max);
                    draw_with_comment_boxes(
                        buffer,
                        diff_area,
                        viewer,
                        &state.loaded,
                        plan,
                        self.display_scroll,
                        state.selected_finding.as_ref(),
                        focused,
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
                        ),
                        ActiveLayout::Unified => {
                            draw_unified(buffer, diff_area, viewer, focused);
                            None
                        }
                    }
                }
            }
        };

        if has_selected_strip && let Some((idx, finding)) = self.selected_non_comment_finding() {
            let off_diff = self
                .cached_plan
                .as_ref()
                .and_then(|(_, plan)| plan.anchors.get(idx))
                .is_some_and(|anchor| anchor.is_out_of_diff());
            let strip_area = Rect::new(area.x, footer_y.saturating_sub(1), area.width, 1);
            draw_selected_finding_strip(buffer, strip_area, finding, off_diff);
        }

        if has_footer {
            let findings_context = self.findings_context();
            draw_hints(buffer, footer, HintMode::of(&self.state, findings_context));
        }

        if let FindingsState::Loaded(state) = &mut self.findings
            && let Some(modal) = &mut state.modal
        {
            match modal {
                FindingsModal::List(list) => {
                    let count = state.loaded.report.findings().len();
                    let out_of_diff: Vec<bool> = match &self.cached_plan {
                        Some((_, plan)) if plan.anchors.len() == count => {
                            plan.anchors.iter().map(|a| a.is_out_of_diff()).collect()
                        }
                        _ => vec![false; count],
                    };
                    list.draw(buffer, area, &state.loaded, &out_of_diff);
                }
                FindingsModal::Edit(editor) => {
                    editor.draw(buffer, area);
                }
                FindingsModal::Tag(picker) => {
                    picker.draw(buffer, area);
                }
            }
        }

        overlay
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
        let top_chrome: u16 = if self.findings_error_text().is_some() && area.height >= 3 {
            2
        } else {
            1
        };
        let bottom_chrome: u16 =
            if self.selected_non_comment_finding().is_some() && area.height >= 4 {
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

fn anchor_findings(viewer: &Viewer, findings: &[ReviewFinding]) -> Vec<FindingAnchor> {
    assert!(findings.len() <= FINDINGS_MAX);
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

    let mut finding_file: Vec<Option<usize>> = Vec::with_capacity(findings.len());
    let mut by_file: Vec<Vec<usize>> = vec![Vec::new(); file_count];
    let mut line_rows: Vec<Option<usize>> = vec![None; findings.len()];
    let mut start_present: Vec<bool> = Vec::with_capacity(findings.len());
    let mut file_headers: Vec<Option<usize>> = vec![None; file_count];

    for (idx, finding) in findings.iter().enumerate() {
        start_present.push(finding.start_line().is_none());
        let file_index = path_to_file
            .get(finding.path().as_str())
            .copied()
            .or_else(|| {
                (finding.side() == DiffSide::Left)
                    .then(|| old_path_to_file.get(finding.path().as_str()).copied())
                    .flatten()
            });
        finding_file.push(file_index);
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
                        {
                            let file_index = right.file_index();
                            if let Some(indices) = by_file.get(file_index) {
                                for &idx in indices {
                                    let finding = &findings[idx];
                                    if finding.side() == DiffSide::Right {
                                        if line_num == finding.line().get() {
                                            line_rows[idx].get_or_insert(row_idx);
                                        }
                                        if finding.start_line().map(NonZeroU32::get)
                                            == Some(line_num)
                                        {
                                            start_present[idx] = true;
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(left) = pair.left()
                            && let Some(line_num) = left.line_number()
                        {
                            let file_index = left.file_index();
                            if let Some(indices) = by_file.get(file_index) {
                                for &idx in indices {
                                    let finding = &findings[idx];
                                    if finding.side() == DiffSide::Left {
                                        if line_num == finding.line().get() {
                                            line_rows[idx].get_or_insert(row_idx);
                                        }
                                        if finding.start_line().map(NonZeroU32::get)
                                            == Some(line_num)
                                        {
                                            start_present[idx] = true;
                                        }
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
                                let finding = &findings[idx];
                                if finding.side() == DiffSide::Right {
                                    if *new_line == finding.line().get() {
                                        line_rows[idx].get_or_insert(row_idx);
                                    }
                                    if finding.start_line().map(NonZeroU32::get) == Some(*new_line)
                                    {
                                        start_present[idx] = true;
                                    }
                                }
                            }
                        }
                    }
                    UnifiedRow::Deleted { old_line, at } => {
                        if let Some(indices) = by_file.get(at.file()) {
                            for &idx in indices {
                                let finding = &findings[idx];
                                if finding.side() == DiffSide::Left {
                                    if *old_line == finding.line().get() {
                                        line_rows[idx].get_or_insert(row_idx);
                                    }
                                    if finding.start_line().map(NonZeroU32::get) == Some(*old_line)
                                    {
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
                                let finding = &findings[idx];
                                let line_num = match finding.side() {
                                    DiffSide::Right => *new_line,
                                    DiffSide::Left => *old_line,
                                };
                                if line_num == finding.line().get() {
                                    line_rows[idx].get_or_insert(row_idx);
                                }
                                if finding.start_line().map(NonZeroU32::get) == Some(line_num) {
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

    let mut out = Vec::with_capacity(findings.len());
    for idx in 0..findings.len() {
        let anchor = match finding_file[idx] {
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
    assert_eq!(out.len(), findings.len());
    out
}

fn build_display_plan(viewer: &Viewer, loaded: &LoadedFindings, diff_width: u16) -> DisplayPlan {
    let anchors = anchor_findings(viewer, loaded.report.findings());
    assert_eq!(anchors.len(), loaded.report.findings().len());
    let inner_cols = comment_box_text_cols(diff_width);
    let mut boxes = Vec::new();
    let mut unattached = Vec::new();
    let mut by_diff_row: Vec<Vec<usize>> = vec![Vec::new(); viewer.row_count()];

    for (idx, finding) in loaded.report.findings().iter().enumerate() {
        let FindingDisposition::Comment { draft, .. } = finding.disposition() else {
            continue;
        };
        let body_lines = wrap_box_text(draft.as_str(), inner_cols);
        let box_index = boxes.len();
        boxes.push(RenderedBox {
            finding_index: idx,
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

    let mut rows = Vec::with_capacity(viewer.row_count() + boxes.len() * 4);
    let mut diff_to_display = vec![0usize; viewer.row_count()];
    let mut finding_box_span = vec![None; loaded.report.findings().len()];

    for box_index in unattached {
        let start = rows.len();
        let height = boxes[box_index].height();
        for line_index in 0..height {
            rows.push(DisplayRow::CommentBox {
                box_index,
                line_index,
            });
        }
        finding_box_span[boxes[box_index].finding_index] = Some((start, rows.len()));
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
            finding_box_span[boxes[box_index].finding_index] = Some((start, rows.len()));
        }
    }

    assert_eq!(diff_to_display.len(), viewer.row_count());
    assert_eq!(finding_box_span.len(), loaded.report.findings().len());
    assert!(rows.len() >= viewer.row_count());
    DisplayPlan {
        anchors,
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

fn draw_header(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    stale: Option<&str>,
    findings: &FindingsState,
) {
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let mut spans = vec![
        Span::styled(
            " review",
            Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" · {} → {}", viewer.base(), viewer.head()),
            Style::new().fg(moonlight::TEXT).bg(bg),
        ),
    ];
    if viewer.patch().added > 0 || viewer.patch().deleted > 0 {
        spans.push(Span::styled("  ", Style::new().bg(bg)));
        spans.push(Span::styled(
            format!("+{}", viewer.patch().added),
            Style::new()
                .fg(moonlight::GREEN)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" ", Style::new().bg(bg)));
        spans.push(Span::styled(
            format!("-{}", viewer.patch().deleted),
            Style::new()
                .fg(moonlight::RED)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let files = viewer.patch().files.len();
    let seen = viewer.viewed_count();
    let mode = match viewer.active_layout() {
        ActiveLayout::Split => "split",
        ActiveLayout::Unified => "unified",
    };
    spans.push(Span::styled(
        format!("  · {files} files · {seen}/{files} ✓ · [{mode}]"),
        Style::new().fg(moonlight::MUTE).bg(bg),
    ));
    match findings {
        FindingsState::Loaded(findings_state) => {
            let counts = findings_state.loaded.counts();
            spans.push(Span::styled(
                format!(
                    " · findings {}c/{}f/{}d",
                    counts.comments, counts.follow_ups, counts.drops
                ),
                Style::new().fg(ACCENT).bg(bg).add_modifier(Modifier::BOLD),
            ));
        }
        FindingsState::Failed { .. } => {
            spans.push(Span::styled(
                " · invalid review.json",
                Style::new()
                    .fg(moonlight::RED)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        FindingsState::Unloaded | FindingsState::Absent { .. } => {}
    }
    if viewer.patch().truncated {
        spans.push(Span::styled(
            " [truncated]",
            Style::new().fg(moonlight::YELLOW).bg(bg),
        ));
    }
    if let Some(why) = stale {
        spans.push(Span::styled(
            format!(" · stale: {why}"),
            Style::new().fg(moonlight::RED).bg(bg),
        ));
    }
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
    let mut spans = vec![
        Span::styled(
            format!(" [{}]", finding.tag().as_str()),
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
    if finding.is_skipped() {
        spans.push(Span::styled(
            " [skipped]",
            Style::new().fg(moonlight::MUTE).bg(bg),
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
    SearchCommitted {
        query: &'a str,
        found: Option<&'a SearchMatches>,
    },
    Normal(ReviewFindingsContext),
}

impl<'a> HintMode<'a> {
    fn of(state: &'a PaneState, findings_context: ReviewFindingsContext) -> HintMode<'a> {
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
                    Some(committed) => HintMode::SearchCommitted {
                        query: committed.query(),
                        found: committed.found(),
                    },
                    None => HintMode::Normal(findings_context),
                },
            },
        }
    }
}

fn draw_hints(buffer: &mut Buffer, area: Rect, mode: HintMode<'_>) {
    assert_eq!(area.height, 1, "review hints bar occupies one row");
    let bg = moonlight::SURFACE;
    fill_row(buffer, area, Style::new().bg(bg));
    let (text, fg) = match mode {
        HintMode::SearchEditing { query, found } => {
            draw_search_hint(buffer, area, bg, query, "_", found);
            return;
        }
        HintMode::SearchCommitted { query, found } => {
            draw_search_hint(buffer, area, bg, query, "", found);
            return;
        }
        HintMode::Loading | HintMode::Failed => (" r reload · dd close", moonlight::MUTE),
        HintMode::Tree => (
            " FILES · j/k move · Enter open/fold · m viewed · Tab diff · Esc back",
            ACCENT,
        ),
        HintMode::Visual => (
            " VISUAL · j/k extend · e explain · ? ask · Esc clear",
            moonlight::MAUVE,
        ),
        HintMode::Normal(ReviewFindingsContext::OnFinding) => (
            " )/( finding · F list · i edit · t tag · x skip · ]/[ hunk · }/{ file · e explain · ? ask · dd close",
            moonlight::MUTE,
        ),
        HintMode::Normal(ReviewFindingsContext::Findings) => (
            " )/( finding · F findings · j/k move · ]/[ hunk · }/{ file · v select · e explain · ? ask · s split · dd close",
            moonlight::MUTE,
        ),
        HintMode::Normal(ReviewFindingsContext::SummaryOnly) => (
            " F summary · j/k move · ]/[ hunk · }/{ file · v select · e explain · ? ask · s split · f files · m viewed · dd close",
            moonlight::MUTE,
        ),
        HintMode::Normal(ReviewFindingsContext::None) => (
            " j/k move · ]/[ hunk · }/{ file · v select · e explain · ? ask · s split · f files · m viewed · / search · dd close",
            moonlight::MUTE,
        ),
    };
    assert!(!text.is_empty(), "review hints text is non-empty");
    buffer.set_stringn(
        area.x,
        area.y,
        text,
        usize::from(area.width),
        Style::new().fg(fg).bg(bg),
    );
}

fn draw_search_hint(
    buffer: &mut Buffer,
    area: Rect,
    bg: Color,
    query: &str,
    cursor: &str,
    found: Option<&SearchMatches>,
) {
    let count = match found {
        None => "0 matches".to_owned(),
        Some(matches) => format!("{}/{}", matches.current_index() + 1, matches.count()),
    };
    let line = Line::from(vec![
        Span::styled(
            " /",
            Style::new()
                .fg(moonlight::YELLOW)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{query}{cursor}"),
            Style::new().fg(moonlight::TEXT).bg(bg),
        ),
        Span::styled(
            format!("  ({count})"),
            Style::new().fg(moonlight::MUTE).bg(bg),
        ),
    ]);
    buffer.set_line(area.x, area.y, &line, area.width);
}

fn draw_tree(buffer: &mut Buffer, area: Rect, viewer: &Viewer, scroll: usize, focused: bool) {
    let width = usize::from(area.width);
    let tree_focused = focused && viewer.is_tree_focused();
    for (offset, y) in (area.top()..area.bottom()).enumerate() {
        let index = scroll.saturating_add(offset);
        let Some(entry) = viewer.tree().entries.get(index) else {
            break;
        };
        let active = index == viewer.tree_cursor();
        let bg = if active && tree_focused {
            moonlight::LIFTED
        } else if active {
            moonlight::SURFACE
        } else {
            Color::Reset
        };
        if bg != Color::Reset {
            fill_row(
                buffer,
                Rect::new(area.x, y, area.width, 1),
                Style::new().bg(bg),
            );
        }
        let indent = " ".repeat((entry.depth * 2).min(width / 2));
        match &entry.node {
            TreeNode::Dir {
                name,
                path,
                added,
                deleted,
            } => {
                let stats = format!(" +{added} -{deleted}");
                let chevron = if viewer.is_folded(path) { "▸" } else { "▾" };
                let lead = format!(" {indent}{chevron} ");
                let room = width.saturating_sub(lead.width() + stats.width() + 1);
                let shown = sidebar::cut(name, room);
                let pad = width.saturating_sub(lead.width() + shown.width() + stats.width());
                let line = Line::from(vec![
                    Span::styled(lead, Style::new().fg(moonlight::MUTE).bg(bg)),
                    Span::styled(shown, Style::new().fg(moonlight::BLUE).bg(bg)),
                    Span::styled(" ".repeat(pad), Style::new().bg(bg)),
                    Span::styled(
                        format!(" +{added}"),
                        Style::new().fg(moonlight::GREEN).bg(bg),
                    ),
                    Span::styled(
                        format!(" -{deleted}"),
                        Style::new().fg(moonlight::RED).bg(bg),
                    ),
                ]);
                buffer.set_line(area.x, y, &line, area.width);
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
                let lead = format!(" {indent}{badge} ");
                let room = width.saturating_sub(lead.width() + stats.width() + 1);
                let shown = sidebar::cut(name, room);
                let pad = width.saturating_sub(lead.width() + shown.width() + stats.width());
                let name_fg = if seen {
                    moonlight::MUTE
                } else {
                    moonlight::TEXT
                };
                let line = Line::from(vec![
                    Span::styled(lead, Style::new().fg(badge_color).bg(bg)),
                    Span::styled(shown, Style::new().fg(name_fg).bg(bg)),
                    Span::styled(" ".repeat(pad), Style::new().bg(bg)),
                    Span::styled(
                        format!(" +{added}"),
                        Style::new().fg(moonlight::GREEN).bg(bg),
                    ),
                    Span::styled(
                        format!(" -{deleted}"),
                        Style::new().fg(moonlight::RED).bg(bg),
                    ),
                ]);
                buffer.set_line(area.x, y, &line, area.width);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SplitColumns {
    left_x: u16,
    left_width: u16,
    old_number_x: u16,
    gutter_x: u16,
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
        let gutter_x = old_number_x + LINE_NUMBER_COLS + 1;
        let new_number_x = gutter_x + GUTTER_COLS + 1;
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
            gutter_x,
            new_number_x,
            right_x,
            right_width,
        }
    }
}

fn draw_with_comment_boxes(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    loaded: &LoadedFindings,
    plan: &DisplayPlan,
    display_scroll: usize,
    selected_finding: Option<&FindingId>,
    focused: bool,
) {
    if area.is_empty() {
        return;
    }
    let visible_rows = usize::from(area.height);
    let selection = viewer.selection_range();
    let search_query = viewer.active_search_query();
    let split_columns = match viewer.active_layout() {
        ActiveLayout::Split if area.width >= SPLIT_HARD_MIN_WIDTH => Some(SplitColumns::of(area)),
        ActiveLayout::Split | ActiveLayout::Unified => None,
    };

    for offset in 0..visible_rows {
        let disp_index = display_scroll.saturating_add(offset);
        let Some(&disp_row) = plan.rows.get(disp_index) else {
            break;
        };
        let y_offset = u16::try_from(offset).expect("visible row offset fits u16");
        let y = area.y + y_offset;
        match disp_row {
            DisplayRow::Diff(row_index) => {
                let is_cursor =
                    focused && !viewer.is_tree_focused() && row_index == viewer.cursor();
                let is_selected = selection
                    .as_ref()
                    .is_some_and(|range| range.contains(&row_index));
                match viewer.active_layout() {
                    ActiveLayout::Split => {
                        if let Some(columns) = split_columns {
                            let grid = rasterize_cells(
                                &viewer.split().ribbons,
                                row_index,
                                1,
                                GUTTER_COLS,
                                RIBBON_PALETTE,
                            );
                            draw_split_single_row(
                                buffer,
                                area,
                                columns,
                                y,
                                viewer,
                                row_index,
                                is_cursor,
                                is_selected,
                                search_query,
                                grid.first().map(Vec::as_slice),
                            );
                        }
                    }
                    ActiveLayout::Unified => draw_unified_single_row(
                        buffer,
                        area,
                        y,
                        viewer,
                        row_index,
                        is_cursor,
                        is_selected,
                        search_query,
                    ),
                }
            }
            DisplayRow::CommentBox {
                box_index,
                line_index,
            } => {
                assert!(box_index < plan.boxes.len());
                let rendered = &plan.boxes[box_index];
                assert!(rendered.finding_index < loaded.report.findings().len());
                let finding = &loaded.report.findings()[rendered.finding_index];
                let is_selected = selected_finding.is_some_and(|id| id == finding.id());
                draw_comment_box_line(
                    buffer,
                    Rect::new(area.x, y, area.width, 1),
                    finding,
                    rendered,
                    line_index,
                    is_selected && focused,
                );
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
    search_query: Option<&str>,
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
                is_cursor,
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
            if let Some(left) = pair.left() {
                draw_left_row(
                    buffer,
                    Rect::new(columns.left_x, y, columns.left_width, 1),
                    columns.old_number_x,
                    left,
                    viewer,
                    is_cursor,
                    is_selected,
                    search_query,
                );
            }
            if let Some(right) = pair.right() {
                draw_right_row(
                    buffer,
                    Rect::new(columns.right_x, y, columns.right_width, 1),
                    columns.new_number_x,
                    right,
                    viewer,
                    is_cursor,
                    is_selected,
                    search_query,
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
    search_query: Option<&str>,
) {
    let Some(row) = viewer.unified().rows.get(row_index) else {
        return;
    };
    let prefix_width = LINE_NUMBER_COLS + 1 + LINE_NUMBER_COLS + 3;
    let (old_text, new_text, marker, marker_fg, base_bg, emphasis_bg, text, syntax, emphasis) =
        match row {
            UnifiedRow::FileHeader { file } => {
                draw_file_banner(
                    buffer,
                    Rect::new(area.x, y, area.width, 1),
                    viewer,
                    *file,
                    is_cursor,
                );
                return;
            }
            UnifiedRow::HunkHeader { text, .. } => {
                let bg = if is_cursor {
                    moonlight::LIFTED
                } else {
                    moonlight::SURFACE
                };
                fill_row(
                    buffer,
                    Rect::new(area.x, y, area.width, 1),
                    Style::new().bg(bg),
                );
                let shown = sidebar::cut(&format!(" {text}"), usize::from(area.width));
                buffer.set_stringn(
                    area.x,
                    y,
                    &shown,
                    usize::from(area.width),
                    Style::new().fg(moonlight::CYAN).bg(bg),
                );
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
                let line = at.get(viewer.patch());
                (
                    format_line_number(*old_line),
                    format_line_number(*new_line),
                    " ",
                    moonlight::MUTE,
                    row_bg(Color::Reset, is_cursor, is_selected),
                    None,
                    line.text.as_str(),
                    line.syntax.as_slice(),
                    &[][..],
                )
            }
            UnifiedRow::Deleted { old_line, at } => {
                let line = at.get(viewer.patch());
                (
                    format_line_number(*old_line),
                    blank_line_number(),
                    "-",
                    moonlight::RED,
                    row_bg(DEL_BG, is_cursor, is_selected),
                    Some(DEL_EMPH_BG),
                    line.text.as_str(),
                    line.syntax.as_slice(),
                    line.emphasis.as_slice(),
                )
            }
            UnifiedRow::Added { new_line, at } => {
                let line = at.get(viewer.patch());
                (
                    blank_line_number(),
                    format_line_number(*new_line),
                    "+",
                    moonlight::GREEN,
                    row_bg(ADD_BG, is_cursor, is_selected),
                    Some(ADD_EMPH_BG),
                    line.text.as_str(),
                    line.syntax.as_slice(),
                    line.emphasis.as_slice(),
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
    let gutter = Line::from(vec![
        Span::styled(old_text, Style::new().fg(moonlight::MUTE).bg(base_bg)),
        Span::styled(" ", Style::new().bg(base_bg)),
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
    ]);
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
        search_query,
    );
}

fn draw_comment_box_line(
    buffer: &mut Buffer,
    row_area: Rect,
    finding: &ReviewFinding,
    rendered: &RenderedBox,
    line_index: usize,
    active: bool,
) {
    assert_eq!(finding.tag(), FindingTag::Comment);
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
    } else if finding.is_skipped() {
        moonlight::MUTE
    } else {
        moonlight::BLUE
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
        let mut title = format!(" {} · {}", finding.id(), finding.location_label());
        if finding.side() == DiffSide::Left {
            title.push_str(" [LEFT]");
        }
        write!(title, " · {}", finding.skill()).expect("writing to String is infallible");
        let mut badges: Vec<(&str, Color)> = Vec::new();
        if rendered.out_of_diff {
            badges.push((" ⚠ line not in diff", moonlight::YELLOW));
        }
        if finding.is_edited() {
            badges.push((" [edited]", moonlight::CYAN));
        }
        if finding.is_skipped() {
            badges.push((" [skipped]", moonlight::MUTE));
        }
        if finding.is_posted() {
            badges.push((" [posted]", moonlight::GREEN));
        }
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
        let line = Line::from(spans);
        buffer.set_line(box_x, row_area.y, &line, box_w);
    } else if line_index == last_line {
        let hint = if active {
            " i edit · t tag · x skip "
        } else {
            ""
        };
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
        let text_fg = if finding.is_skipped() {
            moonlight::MUTE
        } else {
            moonlight::TEXT
        };
        let line = Line::from(vec![
            Span::styled("│ ", border_style),
            Span::styled(shown, Style::new().fg(text_fg).bg(bg)),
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
) -> Option<RibbonOverlay> {
    if area.is_empty() {
        return None;
    }
    let columns = SplitColumns::of(area);
    let visible_rows = usize::from(area.height);
    let selection = viewer.selection_range();
    let search_query = viewer.active_search_query();
    let fallback_cells = if kitty.is_some() {
        None
    } else {
        Some(rasterize_cells(
            &viewer.split().ribbons,
            viewer.scroll(),
            visible_rows,
            GUTTER_COLS,
            RIBBON_PALETTE,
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
        let ribbon_cells = fallback_cells
            .as_ref()
            .and_then(|grid| grid.get(offset))
            .map(Vec::as_slice);
        draw_split_single_row(
            buffer,
            area,
            columns,
            y,
            viewer,
            row_index,
            is_cursor,
            is_selected,
            search_query,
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
        cell_px: kitty.cell_px,
    };
    let image = match cached_ribbon {
        Some((cached_key, cached_image)) if *cached_key == key => cached_image.clone(),
        _ => {
            let built = rasterize_rgba(
                &viewer.split().ribbons,
                viewer.scroll(),
                visible_rows,
                GUTTER_COLS,
                kitty.cell_px,
                RIBBON_PALETTE,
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
    base_bg: Color,
    number_fg: Color,
    line_number: Option<u32>,
    is_cursor: bool,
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
        let mut style = Style::new().fg(number_fg).bg(base_bg);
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

fn draw_left_row(
    buffer: &mut Buffer,
    code_rect: Rect,
    number_x: u16,
    row: &LeftRow,
    viewer: &Viewer,
    is_cursor: bool,
    is_selected: bool,
    search_query: Option<&str>,
) {
    match row {
        LeftRow::Deleted { line, at } => {
            let base_bg = row_bg(DEL_BG, is_cursor, is_selected);
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                base_bg,
                moonlight::RED,
                Some(*line),
                is_cursor,
            );
            let entry = at.get(viewer.patch());
            draw_styled_code(
                buffer,
                code_rect,
                &entry.text,
                &entry.syntax,
                &entry.emphasis,
                base_bg,
                Some(DEL_EMPH_BG),
                search_query,
            );
        }
        LeftRow::Context { line, at } => {
            let base_bg = row_bg(Color::Reset, is_cursor, is_selected);
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                base_bg,
                moonlight::MUTE,
                Some(*line),
                is_cursor,
            );
            let entry = at.get(viewer.patch());
            draw_styled_code(
                buffer,
                code_rect,
                &entry.text,
                &entry.syntax,
                &[],
                base_bg,
                None,
                search_query,
            );
        }
        LeftRow::HunkHeader { text, .. } => {
            let base_bg = moonlight::SURFACE;
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                base_bg,
                moonlight::CYAN,
                None,
                is_cursor,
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

fn draw_right_row(
    buffer: &mut Buffer,
    code_rect: Rect,
    number_x: u16,
    row: &RightRow,
    viewer: &Viewer,
    is_cursor: bool,
    is_selected: bool,
    search_query: Option<&str>,
) {
    match row {
        RightRow::Added { line, at } => {
            let base_bg = row_bg(ADD_BG, is_cursor, is_selected);
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                base_bg,
                moonlight::GREEN,
                Some(*line),
                is_cursor,
            );
            let entry = at.get(viewer.patch());
            draw_styled_code(
                buffer,
                code_rect,
                &entry.text,
                &entry.syntax,
                &entry.emphasis,
                base_bg,
                Some(ADD_EMPH_BG),
                search_query,
            );
        }
        RightRow::Context { line, at } => {
            let base_bg = row_bg(Color::Reset, is_cursor, is_selected);
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                base_bg,
                moonlight::MUTE,
                Some(*line),
                is_cursor,
            );
            let entry = at.get(viewer.patch());
            draw_styled_code(
                buffer,
                code_rect,
                &entry.text,
                &entry.syntax,
                &[],
                base_bg,
                None,
                search_query,
            );
        }
        RightRow::HunkHeader { text, .. } => {
            let base_bg = moonlight::SURFACE;
            draw_line_number_and_bg(
                buffer,
                code_rect,
                number_x,
                base_bg,
                moonlight::CYAN,
                None,
                is_cursor,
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
    let search_query = viewer.active_search_query();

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
            search_query,
        );
    }
}

fn draw_file_banner(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &Viewer,
    file_index: usize,
    is_cursor: bool,
) {
    assert!(
        file_index < viewer.patch().files.len(),
        "banner file index in bounds"
    );
    let file = &viewer.patch().files[file_index];
    let bg = if is_cursor {
        moonlight::LIFTED
    } else {
        moonlight::SURFACE
    };
    fill_row(buffer, area, Style::new().bg(bg));
    let seen = viewer.is_viewed(file_index);
    let badge = if seen { "✓" } else { file.status().badge() };
    let badge_color = if seen {
        moonlight::GREEN
    } else {
        moonlight::YELLOW
    };
    let line = Line::from(vec![
        Span::styled(
            format!(" {badge} "),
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
    ]);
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
    search_query: Option<&str>,
) {
    if rect.is_empty() || text.is_empty() {
        return;
    }
    let search_range = search_query.and_then(|needle| find_case_insensitive_range(text, needle));
    let max_cols = usize::from(rect.width);
    let mut column = 0usize;
    let mut syntax_index = 0usize;
    let mut emphasis_index = 0usize;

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
                    Style::new().fg(moonlight::MUTE).bg(base_bg),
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
        let fg = role_color(role);
        let mut style = Style::new().fg(fg).bg(bg);
        if in_search {
            style = style.fg(moonlight::YELLOW).add_modifier(Modifier::BOLD);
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

    fn kitty() -> KittyTarget {
        KittyTarget {
            cell_px: (NonZeroU16::new(8).unwrap(), NonZeroU16::new(16).unwrap()),
            image_id: KITTY_BASE_ID,
        }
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
    fn draws_split_view_with_unicode_fallback_and_kitty_overlay() {
        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert_eq!(pane.tab_label(), "review +1 -1");

        let area = Rect::new(0, 0, 110, 10);
        let mut buf = Buffer::empty(area);
        let none = pane.draw(&mut buf, area, true, None);
        assert!(none.is_none());
        let header: String = (0..area.width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(header.contains("main → feat"), "{header}");
        assert!(header.contains("+1 -1"), "{header}");

        let mut buf_kitty = Buffer::empty(area);
        let overlay = pane.draw(&mut buf_kitty, area, true, Some(kitty()));
        let overlay = overlay.expect("split review emits kitty ribbon overlay");
        assert_eq!(overlay.rect.width.get(), GUTTER_COLS);
        let mut wire = Vec::new();
        emit_kitty_ribbon(&mut wire, &overlay).unwrap();
        let wire = String::from_utf8(wire).unwrap();
        assert!(wire.contains("\x1b_Ga=T,f=32,"));
        assert!(wire.contains(",q=2,C=1,"));

        let second = pane
            .draw(&mut buf_kitty, area, true, Some(kitty()))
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
        assert!(pane.sync_findings(dir.path(), &sha, false));
        let area = Rect::new(0, 0, 110, 24);
        pane.draw(&mut Buffer::empty(area), area, true, None);

        pane.key(&KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
        pane.key(&KeyEvent::from(KeyCode::Enter));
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
        assert!(!saved.findings()[0].is_skipped());
    }

    #[test]
    fn renders_comment_boxes_marks_off_diff_and_persists_edits_retags_and_skips() {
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
        assert!(pane.sync_findings(dir.path(), &sha, false));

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
            screen.contains("findings 2c/1f/1d"),
            "header counts findings:\n{screen}"
        );

        pane.key(&KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
        assert!(pane.is_capturing_keys());
        let mut list_buf = Buffer::empty(area);
        pane.draw(&mut list_buf, area, true, None);
        let list_screen = buffer_text(&list_buf, area);
        assert!(
            list_screen.contains("Updates `x` in `src/lib.rs` to 2."),
            "findings list shows PR summary from findings.md:\n{list_screen}"
        );
        assert!(list_screen.contains("comment (2)"), "{list_screen}");
        assert!(list_screen.contains("follow-up (1)"), "{list_screen}");
        assert!(list_screen.contains("drop (1)"), "{list_screen}");

        pane.key(&KeyEvent::from(KeyCode::Enter));
        assert!(!pane.is_capturing_keys());
        assert_eq!(
            pane.current_finding_id().as_ref().map(FindingId::as_str),
            Some("f1")
        );

        pane.key(&KeyEvent::from(KeyCode::Char('i')));
        assert!(pane.is_capturing_keys());
        pane.key(&KeyEvent::from(KeyCode::Enter));
        assert!(pane.paste("second line of draft"));
        let edit_action = pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(edit_action, ReviewAction::None);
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

        assert_eq!(
            pane.key(&KeyEvent::from(KeyCode::Char('x'))),
            ReviewAction::None
        );
        let after_skip = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(dir.path().join("review.json")).unwrap(),
        )
        .unwrap();
        let f1_skipped = after_skip
            .findings()
            .iter()
            .find(|f| f.id().as_str() == "f1")
            .unwrap();
        assert!(f1_skipped.is_skipped());

        pane.key(&KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Char('j')));
        pane.key(&KeyEvent::from(KeyCode::Enter));
        assert_eq!(
            pane.current_finding_id().as_ref().map(FindingId::as_str),
            Some("f4")
        );

        pane.key(&KeyEvent::from(KeyCode::Char('t')));
        pane.key(&KeyEvent::from(KeyCode::Char('c')));
        assert!(matches!(
            pane.findings,
            FindingsState::Loaded(ref state) if matches!(state.modal, Some(FindingsModal::Edit(_)))
        ));
        pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(matches!(
            pane.findings,
            FindingsState::Loaded(ref state) if matches!(state.modal, Some(FindingsModal::Edit(_)))
        ));
        assert!(pane.paste("actually worth asking about?"));
        pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(!pane.is_capturing_keys());

        let after_retag = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(dir.path().join("review.json")).unwrap(),
        )
        .unwrap();
        let f4 = after_retag
            .findings()
            .iter()
            .find(|f| f.id().as_str() == "f4")
            .unwrap();
        assert_eq!(f4.tag(), FindingTag::Comment);
        assert_eq!(f4.body_str(), Some("actually worth asking about?"));
        assert!(f4.is_edited());
        let md_after_retag = std::fs::read_to_string(dir.path().join("findings.md")).unwrap();
        assert!(md_after_retag.contains("actually worth asking about?"));

        pane.key(&KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
        pane.key(&KeyEvent::from(KeyCode::Char('g')));
        pane.key(&KeyEvent::from(KeyCode::Enter));
        assert_eq!(
            pane.current_finding_id().as_ref().map(FindingId::as_str),
            Some("f1")
        );
        pane.key(&KeyEvent::from(KeyCode::Char('t')));
        pane.key(&KeyEvent::from(KeyCode::Char('f')));
        let after_demote = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(dir.path().join("review.json")).unwrap(),
        )
        .unwrap();
        let f1_demoted = after_demote
            .findings()
            .iter()
            .find(|f| f.id().as_str() == "f1")
            .unwrap();
        assert_eq!(f1_demoted.tag(), FindingTag::FollowUp);
    }

    #[test]
    fn absent_dir_auto_loads_when_review_json_appears_and_handles_summary_only_and_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let sha = GitOid::parse(&"c".repeat(40)).unwrap();

        let mut pane = ReviewPane::loading();
        assert!(pane.loaded(Ok(loaded_diff(SAMPLE)), rev(1)));
        assert!(!pane.sync_findings(dir.path(), &sha, false));
        assert_eq!(pane.findings_context(), ReviewFindingsContext::None);

        let summary_only =
            format!(r#"{{"head_sha": "{sha}", "summary": "Clean PR", "findings": []}}"#);
        std::fs::write(dir.path().join("review.json"), summary_only).unwrap();
        assert!(pane.sync_findings(dir.path(), &sha, false));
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
        assert!(pane.sync_findings(dir.path(), &sha, true));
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
        let notice = pane.key(&KeyEvent::from(KeyCode::Char('x')));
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
        assert!(pane.sync_findings(dir.path(), &sha, false));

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
            ReviewAction::None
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
        assert!(pane.sync_findings(dir.path(), &sha, true));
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
        assert!(pane.sync_findings(dir.path(), &sha, false));
        pane.key(&KeyEvent::from(KeyCode::Char(')')));
        pane.key(&KeyEvent::from(KeyCode::Char('i')));
        assert!(pane.paste(" plus my careful edit"));

        std::fs::write(dir.path().join("review.json"), make_json(2, "external")).unwrap();
        assert!(
            !pane.sync_findings(dir.path(), &sha, true),
            "forced background sync must not drop an active draft editor"
        );

        let conflict = pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(matches!(conflict, ReviewAction::Notice(ref msg) if msg.contains("reloaded")));
        assert!(
            pane.has_modal(),
            "draft editor must stay open after conflict so typed text is not lost"
        );

        let retry = pane.key(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(retry, ReviewAction::None);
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
}

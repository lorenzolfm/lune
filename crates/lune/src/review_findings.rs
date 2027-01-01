use std::borrow::Cow;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_diff::viewer::{
    CommentAnchor, CommentBuffer, InlineComment, LOCAL_COMMENT_BODY_BYTES_MAX, LOCAL_COMMENTS_MAX,
};
use lune_domain::flows::GitOid;
use lune_domain::reviews::{
    DraftAck, DraftAckKind, FINDING_BODY_BYTES_MAX, FINDINGS_MAX, FindingId, FindingState,
    FindingTag, ReviewFinding, ReviewMode, ReviewReport, ReviewStage, ThreadReply, ThreadStatus,
};
use lune_protocol::github::GitHubPullPage;
use luned::Destination;
use luned::flows::review_store::{
    self, LoadReviewOutcome, SavedReview, SavedReviewCounts, UpdateOutcome,
};
use luned::keys::SingleKeyShortcuts;
pub use luned::review_findings::{ReviewMutationOp, SavedReviewSummary};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget as _;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::actions::Action;
use crate::brief::{self, BoxRoom};
use crate::cursor::Field;
use crate::machines::Machine;
use crate::menu::{self, DiscardGuard, DiscardOutcome, Hint, PaneKey};
use crate::moonlight;
use crate::reach::{self, Luned, RemoteReviewError};
use crate::sidebar::{self, ACCENT};

pub const TAB: &str = "findings";

const PASTE_SCAN_BYTES_MAX: usize = FINDING_BODY_BYTES_MAX * 2;
const MODAL_SUMMARY_LINES_MAX: usize = 3;

const _: () = assert!(PASTE_SCAN_BYTES_MAX >= FINDING_BODY_BYTES_MAX);
const _: () = assert!(MODAL_SUMMARY_LINES_MAX > 0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindingCounts {
    pub primary: usize,
    pub follow_ups: usize,
    pub drops: usize,
    pub picked: usize,
    pub fixed: usize,
    pub posted: usize,
    pub filed: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReviewSource {
    Local(PathBuf),
    Remote {
        on: Destination,
        pr: Box<GitHubPullPage>,
    },
}

impl ReviewSource {
    #[must_use]
    pub fn remote(on: Destination, pr: GitHubPullPage) -> ReviewSource {
        ReviewSource::Remote {
            on,
            pr: Box::new(pr),
        }
    }

    #[must_use]
    pub fn machine(&self) -> Machine {
        match self {
            ReviewSource::Local(_) => Machine::Local,
            ReviewSource::Remote { on, .. } => Machine::Remote(on.clone()),
        }
    }

    #[must_use]
    pub fn is_remote(&self) -> bool {
        matches!(self, ReviewSource::Remote { .. })
    }

    #[must_use]
    pub fn remote_pr(&self) -> Option<&GitHubPullPage> {
        match self {
            ReviewSource::Local(_) => None,
            ReviewSource::Remote { pr, .. } => Some(pr),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewMutationErrorKind {
    ReviewSave,
    FindingPick,
    ReplyPick,
    AckKind,
}

impl ReviewMutationErrorKind {
    #[must_use]
    pub fn format_notice(self, why: &str) -> String {
        match self {
            ReviewMutationErrorKind::ReviewSave => format!("review save failed: {why}"),
            ReviewMutationErrorKind::FindingPick => format!("could not update pick: {why}"),
            ReviewMutationErrorKind::ReplyPick => format!("could not update reply pick: {why}"),
            ReviewMutationErrorKind::AckKind => format!("could not update ACK kind: {why}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewMutationOrigin {
    FindingsPane,
    ReviewPane,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewMutation {
    pub origin: ReviewMutationOrigin,
    pub source: ReviewSource,
    pub head_sha: GitOid,
    pub expected_revision: u64,
    pub op: ReviewMutationOp,
    pub error_kind: ReviewMutationErrorKind,
    pub recovery_editor: Option<Box<DraftEditor>>,
    pub keep_visible: bool,
}

pub fn execute_review_mutation(
    mutation: &ReviewMutation,
    luned: Option<&Path>,
) -> Result<UpdateOutcome, String> {
    match &mutation.source {
        ReviewSource::Local(dir) => review_store::update_review_dir(
            dir,
            &mutation.head_sha,
            mutation.expected_revision,
            |report| mutation.op.apply(report),
        ),
        ReviewSource::Remote { on, pr } => {
            let folder = luned.ok_or_else(|| format!("could not reach {on}"))?;
            let machine = Machine::Remote(on.clone());
            let mut client = Luned::at_remote_review(folder, &machine, reach::ANSWER)
                .map_err(|error| error.format_notice(on.as_str()))?;
            client
                .update_review_findings(
                    pr,
                    &mutation.head_sha,
                    mutation.expected_revision,
                    &mutation.op,
                )
                .map_err(|error| error.format_notice(on.as_str()))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFindings {
    pub source: ReviewSource,
    pub report: ReviewReport,
    pub pr_summary: Option<String>,
}

impl LoadedFindings {
    #[must_use]
    pub fn finding(&self, id: &FindingId) -> Option<&ReviewFinding> {
        self.report.finding(id)
    }

    #[must_use]
    pub fn counts(&self) -> FindingCounts {
        assert!(self.report.findings().len() <= FINDINGS_MAX);
        let mut counts = FindingCounts::default();
        for finding in self.report.findings() {
            match finding.tag() {
                FindingTag::Comment | FindingTag::Fix => counts.primary += 1,
                FindingTag::FollowUp => counts.follow_ups += 1,
                FindingTag::Drop => counts.drops += 1,
            }
            if finding.is_picked() {
                counts.picked += 1;
            }
            if finding.is_fixed() {
                counts.fixed += 1;
            }
            if finding.is_posted() {
                counts.posted += 1;
            }
            if finding.is_filed() {
                counts.filed += 1;
            }
        }
        assert_eq!(
            counts.primary + counts.follow_ups + counts.drops,
            self.report.findings().len()
        );
        counts
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    Absent,
    Loaded(Box<LoadedFindings>),
    Failed { error: String },
}

impl LoadOutcome {
    #[must_use]
    pub fn is_failed(&self) -> bool {
        matches!(self, LoadOutcome::Failed { .. })
    }
}

#[must_use]
pub fn load_review_dir(dir: &Path, expected_head: &GitOid) -> LoadOutcome {
    match review_store::load_review_dir(dir, expected_head) {
        LoadReviewOutcome::Absent => LoadOutcome::Absent,
        LoadReviewOutcome::Loaded { report, pr_summary } => {
            LoadOutcome::Loaded(Box::new(LoadedFindings {
                source: ReviewSource::Local(dir.to_owned()),
                report: *report,
                pr_summary,
            }))
        }
        LoadReviewOutcome::Failed(error) => LoadOutcome::Failed { error },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorOutcome {
    Continue,
    Cancel,
    Save(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftPurpose {
    Edit { requires_non_empty: bool },
    PickWithDraft,
}

impl DraftPurpose {
    #[must_use]
    pub const fn requires_non_empty(self) -> bool {
        match self {
            DraftPurpose::Edit { requires_non_empty } => requires_non_empty,
            DraftPurpose::PickWithDraft => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalDraft {
    Create(CommentAnchor),
    Edit(InlineComment),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftTarget {
    Finding(FindingId),
    Reply(FindingId),
    DraftAck(DraftAckKind),
    LocalComment(Box<LocalDraft>),
}

impl DraftTarget {
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            DraftTarget::Finding(id) | DraftTarget::Reply(id) => id.as_str().to_owned(),
            DraftTarget::DraftAck(kind) => kind.tag().to_owned(),
            DraftTarget::LocalComment(draft) => match draft.as_ref() {
                LocalDraft::Create(_) => "note".to_owned(),
                LocalDraft::Edit(comment) => comment.id().to_string(),
            },
        }
    }

    #[must_use]
    const fn max_bytes(&self) -> usize {
        match self {
            DraftTarget::Finding(_) | DraftTarget::Reply(_) | DraftTarget::DraftAck(_) => {
                FINDING_BODY_BYTES_MAX
            }
            DraftTarget::LocalComment(_) => LOCAL_COMMENT_BODY_BYTES_MAX,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftEditor {
    pub target: DraftTarget,
    pub location: String,
    pub summary: String,
    pub purpose: DraftPurpose,
    initial_text: String,
    text: Field<String>,
    scroll: usize,
    discard: DiscardGuard,
    pub error: Option<String>,
}

fn is_allowed_draft_char(ch: char) -> bool {
    !ch.is_control() || ch == '\n' || ch == '\t'
}

pub(crate) fn sanitize_draft_input(
    raw: &str,
    bytes_budget: usize,
    scan_bytes_max: usize,
) -> (String, bool) {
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

const PICK_FIRST: [(char, &str); 1] = [('x', "on findings to pick them first")];
pub const COMMENT_DELETED_NOTICE: &str = "comment deleted — press u to undo";
pub const COMMENT_RESTORED_NOTICE: &str = "comment restored";
pub const WORKTREE_COMMENTS_LIMIT_NOTICE: &str =
    "Worktree limit reached. Send or delete notes in another worktree first.";

#[must_use]
pub const fn comment_deleted_notice(shortcuts: SingleKeyShortcuts) -> &'static str {
    match shortcuts {
        SingleKeyShortcuts::Enabled => COMMENT_DELETED_NOTICE,
        SingleKeyShortcuts::Alt => "comment deleted — press Alt z to undo",
        SingleKeyShortcuts::Disabled => "comment deleted",
    }
}

#[must_use]
pub fn comment_buffer_full_notice(shortcuts: SingleKeyShortcuts) -> String {
    let presses = menu::press_hint(&[('S', "to send"), ('d', "to delete")], shortcuts);
    format!("comment buffer reached {LOCAL_COMMENTS_MAX} comment limit{presses}")
}

#[must_use]
pub fn no_findings_picked_notice(shortcuts: SingleKeyShortcuts) -> String {
    let presses = menu::press_hint(&PICK_FIRST, shortcuts);
    format!("No findings picked{presses}")
}

#[must_use]
pub fn nothing_picked_notice(shortcuts: SingleKeyShortcuts) -> String {
    let presses = menu::press_hint(&PICK_FIRST, shortcuts);
    format!("No findings or replies picked{presses}")
}

#[derive(Debug)]
pub enum CommentDialog {
    Browse {
        snapshot: CommentBuffer,
        cursor: usize,
    },
    Draft(Box<DraftEditor>),
}

pub enum CommentOutcome {
    Continue,
    Cancel,
    Changed,
    Deleted,
    Restored,
    Notice(String),
}

impl CommentDialog {
    pub fn browse(comments: &CommentBuffer) -> Option<Self> {
        (!comments.is_empty()).then(|| Self::Browse {
            snapshot: comments.clone(),
            cursor: 0,
        })
    }

    pub fn draft(draft: LocalDraft) -> Self {
        Self::Draft(Box::new(DraftEditor::local_comment(draft)))
    }

    pub fn paste(&mut self, text: &str) -> bool {
        match self {
            Self::Browse { .. } => false,
            Self::Draft(editor) => editor.paste(text),
        }
    }

    pub fn key(
        &mut self,
        key: &KeyEvent,
        comments: &mut CommentBuffer,
        has_capacity: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> CommentOutcome {
        match self {
            Self::Draft(editor) => editor.local_key(key, comments, has_capacity),
            Self::Browse { snapshot, cursor } => {
                if !comments.same_snapshot(snapshot) {
                    return CommentOutcome::Cancel;
                }
                assert!(*cursor < snapshot.len());
                let selected = &snapshot.comments()[*cursor];
                match PaneKey::of(key, shortcuts) {
                    PaneKey::Bare(KeyCode::Esc) | PaneKey::Shortcut('q') => {
                        return CommentOutcome::Cancel;
                    }
                    PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => {
                        *cursor = (*cursor + 1).min(snapshot.len() - 1);
                    }
                    PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => {
                        *cursor = cursor.saturating_sub(1);
                    }
                    PaneKey::Bare(KeyCode::Enter) | PaneKey::Shortcut('i') => {
                        *self = Self::draft(LocalDraft::Edit(selected.clone()));
                    }
                    PaneKey::Shortcut('d')
                    | PaneKey::Bare(KeyCode::Delete | KeyCode::Backspace)
                        if key.kind == KeyEventKind::Press =>
                    {
                        let removed = comments.delete(selected.id());
                        assert!(removed);
                        return CommentOutcome::Deleted;
                    }
                    PaneKey::Shortcut('u') | PaneKey::Ctrl('u')
                        if key.kind == KeyEventKind::Press =>
                    {
                        match comments.undo_delete() {
                            Ok(Some(id)) => {
                                *snapshot = comments.clone();
                                *cursor = snapshot
                                    .comments()
                                    .iter()
                                    .position(|comment| comment.id() == id)
                                    .expect("a restored comment is in the buffer");
                                return CommentOutcome::Restored;
                            }
                            Ok(None) => {}
                            Err(err) => return CommentOutcome::Notice(err.to_string()),
                        }
                    }
                    _ => {}
                }
                CommentOutcome::Continue
            }
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<crate::cursor::CursorPlacement> {
        match self {
            Self::Draft(editor) => editor.draw(buffer, area),
            Self::Browse { snapshot, cursor } => {
                let room = BoxRoom::of(area)?;
                assert!(*cursor < snapshot.len());
                let count = room.room().saturating_sub(1).max(1);
                let start = (*cursor + 1).saturating_sub(count);
                let mut lines = Vec::new();
                for (index, note) in snapshot
                    .comments()
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(count)
                {
                    let active = index == *cursor;
                    let state = moonlight::SelectionState::focused_if(active);
                    let label = format!("{} · {}", note.anchor().location_label(), note.body());
                    let label = Span::styled(
                        sidebar::cut(
                            &sanitize_display(&label),
                            room.inner().saturating_sub(moonlight::SELECTION_GUTTER),
                        ),
                        Style::new().fg(if active { ACCENT } else { moonlight::TEXT }),
                    );
                    lines.push(moonlight::selection_line(
                        Line::from(label),
                        state,
                        state.box_ground(),
                    ));
                }
                let delete_hint = menu::pane_hint('d', shortcuts).unwrap_or(Hint::Delete);
                let undo_hint = menu::pane_hint('u', shortcuts).unwrap_or(Hint::Ctrl('u'));
                let with_undo = [
                    (Hint::Enter, "Edit"),
                    (delete_hint, "Delete"),
                    (undo_hint, "Undo"),
                    (Hint::Esc, "Cancel"),
                ];
                let without_undo = [
                    (Hint::Enter, "Edit"),
                    (delete_hint, "Delete"),
                    (Hint::Esc, "Cancel"),
                ];
                let hints: &[(Hint, &str)] = if snapshot.can_undo() {
                    &with_undo
                } else {
                    &without_undo
                };
                lines.push(menu::keys_line(room.inner(), hints));
                let box_area = room.draw(
                    buffer,
                    "Pending comments",
                    &format!("{}/{}", *cursor + 1, snapshot.len()),
                    &lines,
                );
                let content_area = crate::cursor::box_content(box_area);
                crate::cursor::navigation_at(buffer, content_area, *cursor - start)
            }
        }
    }
}

impl DraftEditor {
    #[must_use]
    pub fn edit(finding: &ReviewFinding, mode: ReviewMode) -> DraftEditor {
        let requires_non_empty = finding.tag() == FindingTag::Comment
            || (mode == ReviewMode::OthersPr && finding.is_picked());
        DraftEditor::build(finding, DraftPurpose::Edit { requires_non_empty })
    }

    #[must_use]
    pub fn pick_with_draft(finding: &ReviewFinding) -> DraftEditor {
        DraftEditor::build(finding, DraftPurpose::PickWithDraft)
    }

    #[must_use]
    pub fn finding_id(&self) -> Option<&FindingId> {
        match &self.target {
            DraftTarget::Finding(id) => Some(id),
            DraftTarget::Reply(_) | DraftTarget::DraftAck(_) | DraftTarget::LocalComment(_) => None,
        }
    }

    #[must_use]
    fn local_comment(draft: LocalDraft) -> DraftEditor {
        let (anchor, body) = match &draft {
            LocalDraft::Create(anchor) => (anchor, ""),
            LocalDraft::Edit(comment) => (comment.anchor(), comment.body()),
        };
        let snippet = anchor.snippet().as_str();
        let first = snippet
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or(snippet);
        let (text, truncated) = sanitize_draft_input(
            body,
            LOCAL_COMMENT_BODY_BYTES_MAX,
            LOCAL_COMMENT_BODY_BYTES_MAX,
        );
        assert!(!truncated);
        assert!(text.len() <= LOCAL_COMMENT_BODY_BYTES_MAX);
        DraftEditor {
            location: sanitize_display(&anchor.location_label()),
            summary: sidebar::cut(&sanitize_display(first.trim()), 96),
            target: DraftTarget::LocalComment(Box::new(draft)),
            purpose: DraftPurpose::Edit {
                requires_non_empty: true,
            },
            initial_text: text.clone(),
            text: Field::new(text),
            scroll: 0,
            discard: DiscardGuard::new(),
            error: None,
        }
    }

    fn local_key(
        &mut self,
        key: &KeyEvent,
        comments: &mut CommentBuffer,
        has_capacity: bool,
    ) -> CommentOutcome {
        let body = match self.key(key) {
            EditorOutcome::Continue => return CommentOutcome::Continue,
            EditorOutcome::Cancel => return CommentOutcome::Cancel,
            EditorOutcome::Save(body) => body,
        };
        if !has_capacity {
            self.error = Some(WORKTREE_COMMENTS_LIMIT_NOTICE.to_owned());
            return CommentOutcome::Continue;
        }
        let DraftTarget::LocalComment(draft) = &self.target else {
            unreachable!("local editor always targets a local comment");
        };
        let result = match draft.as_ref() {
            LocalDraft::Create(anchor) => comments.add(anchor.clone(), &body).map(|_| ()),
            LocalDraft::Edit(original) if comments.get(original.id()) == Some(original) => {
                comments.edit(original.id(), &body)
            }
            LocalDraft::Edit(original) => {
                comments.add(original.anchor().clone(), &body).map(|_| ())
            }
        };
        match result {
            Ok(()) => CommentOutcome::Changed,
            Err(error) => {
                self.error = Some(error.to_string());
                CommentOutcome::Continue
            }
        }
    }

    #[must_use]
    pub fn edit_reply(reply: &ThreadReply) -> DraftEditor {
        let raw = reply.body_str().unwrap_or("");
        let (text, _) = sanitize_draft_input(raw, FINDING_BODY_BYTES_MAX, FINDING_BODY_BYTES_MAX);
        DraftEditor {
            target: DraftTarget::Reply(reply.id().clone()),
            location: reply.location_label(),
            summary: reply.reason().as_str().to_owned(),
            purpose: DraftPurpose::Edit {
                requires_non_empty: false,
            },
            initial_text: text.clone(),
            text: Field::new(text),
            scroll: 0,
            discard: DiscardGuard::new(),
            error: None,
        }
    }

    #[must_use]
    pub fn pick_reply_with_draft(reply: &ThreadReply) -> DraftEditor {
        let raw = reply.body_str().unwrap_or("");
        let (text, _) = sanitize_draft_input(raw, FINDING_BODY_BYTES_MAX, FINDING_BODY_BYTES_MAX);
        DraftEditor {
            target: DraftTarget::Reply(reply.id().clone()),
            location: reply.location_label(),
            summary: reply.reason().as_str().to_owned(),
            purpose: DraftPurpose::PickWithDraft,
            initial_text: text.clone(),
            text: Field::new(text),
            scroll: 0,
            discard: DiscardGuard::new(),
            error: None,
        }
    }

    #[must_use]
    pub fn edit_draft_ack(head: &GitOid, ack: &DraftAck) -> DraftEditor {
        let raw = ack.note_str().unwrap_or("");
        let (text, _) = sanitize_draft_input(raw, FINDING_BODY_BYTES_MAX, FINDING_BODY_BYTES_MAX);
        DraftEditor {
            target: DraftTarget::DraftAck(ack.kind()),
            location: ack.ack_line(head),
            summary: "Optional note included above the ACK line".to_owned(),
            purpose: DraftPurpose::Edit {
                requires_non_empty: false,
            },
            initial_text: text.clone(),
            text: Field::new(text),
            scroll: 0,
            discard: DiscardGuard::new(),
            error: None,
        }
    }

    fn build(finding: &ReviewFinding, purpose: DraftPurpose) -> DraftEditor {
        let raw = finding.body_str().unwrap_or("");
        let (text, _) = sanitize_draft_input(raw, FINDING_BODY_BYTES_MAX, FINDING_BODY_BYTES_MAX);
        assert!(text.len() <= FINDING_BODY_BYTES_MAX);
        DraftEditor {
            target: DraftTarget::Finding(finding.id().clone()),
            location: finding.location_label(),
            summary: finding.summary().as_str().to_owned(),
            purpose,
            initial_text: text.clone(),
            text: Field::new(text),
            scroll: 0,
            discard: DiscardGuard::new(),
            error: None,
        }
    }

    #[must_use]
    fn is_dirty(&self) -> bool {
        self.text.as_str() != self.initial_text
    }

    pub fn paste(&mut self, pasted: &str) -> bool {
        let disarmed = self.discard.disarm();
        let max_bytes = self.target.max_bytes();
        let remaining_budget = max_bytes.saturating_sub(self.text.as_str().len());
        let (insert, truncated) =
            sanitize_draft_input(pasted, remaining_budget, PASTE_SCAN_BYTES_MAX);
        let changed = self.text.insert_str(&insert);
        if changed {
            self.error = None;
        }
        if truncated {
            self.error = Some(format!("paste truncated at {max_bytes} byte limit"));
        }
        assert!(self.text.as_str().len() <= max_bytes);
        changed || disarmed
    }

    fn edit_text(&mut self, edit: fn(&mut Field<String>) -> bool) {
        if edit(&mut self.text) {
            self.error = None;
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> EditorOutcome {
        if key.kind == KeyEventKind::Release {
            return EditorOutcome::Continue;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let alt = key.modifiers == KeyModifiers::ALT;
        let bare = key.modifiers.is_empty();
        let shift_or_bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();

        if bare && key.code == KeyCode::Esc {
            return match self.discard.on_esc(key.kind, self.is_dirty()) {
                DiscardOutcome::Close => EditorOutcome::Cancel,
                DiscardOutcome::Ignore | DiscardOutcome::Armed => EditorOutcome::Continue,
            };
        }
        self.discard.on_non_esc(key.kind);

        match key.code {
            KeyCode::Char('s') if ctrl => return self.try_save(),
            KeyCode::Enter if ctrl || alt => return self.try_save(),
            KeyCode::Enter if shift_or_bare => {
                self.insert_char('\n');
            }
            KeyCode::Tab if bare => {
                self.insert_char(' ');
                self.insert_char(' ');
            }
            KeyCode::Backspace if bare || ctrl => self.edit_text(Field::backspace),
            KeyCode::Delete if bare => self.edit_text(Field::delete),
            KeyCode::Left if bare => self.text.move_left(),
            KeyCode::Right if bare => self.text.move_right(),
            KeyCode::Up if bare => self.text.move_up(),
            KeyCode::Down if bare => self.text.move_down(),
            KeyCode::Home if bare => self.text.move_home(),
            KeyCode::End if bare => self.text.move_end(),
            KeyCode::Char('a') if ctrl => self.text.move_home(),
            KeyCode::Char('e') if ctrl => self.text.move_end(),
            KeyCode::Char('u') if ctrl => self.edit_text(Field::delete_to_line_start),
            KeyCode::Char('w') if ctrl => self.edit_text(Field::delete_prev_word),
            KeyCode::Char(ch) if shift_or_bare && !ch.is_control() => {
                self.insert_char(ch);
            }
            _ => {}
        }
        EditorOutcome::Continue
    }

    fn try_save(&mut self) -> EditorOutcome {
        assert!(
            !self.discard.is_armed(),
            "saving runs only after discard confirmation is disarmed"
        );
        let max_bytes = self.target.max_bytes();
        let text = self.text.as_str();
        if self.purpose.requires_non_empty() && text.trim().is_empty() {
            let message = match self.target {
                DraftTarget::LocalComment(_) => "comment text cannot be empty",
                DraftTarget::Finding(_) | DraftTarget::Reply(_) | DraftTarget::DraftAck(_) => {
                    "comment finding requires a non-empty draft"
                }
            };
            self.error = Some(message.to_owned());
            return EditorOutcome::Continue;
        }
        if text.len() > max_bytes {
            self.error = Some(format!("draft exceeds {max_bytes} bytes"));
            return EditorOutcome::Continue;
        }
        if text.as_bytes().contains(&0) {
            self.error = Some("draft must not contain NUL bytes".to_owned());
            return EditorOutcome::Continue;
        }
        EditorOutcome::Save(text.to_owned())
    }

    fn insert_char(&mut self, ch: char) {
        let max_bytes = self.target.max_bytes();
        if self.text.as_str().len().saturating_add(ch.len_utf8()) > max_bytes {
            self.error = Some(format!("draft reached {max_bytes} byte limit"));
            return;
        }
        self.text.insert_char(ch);
        self.error = None;
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
    ) -> Option<crate::cursor::CursorPlacement> {
        let box_room = BoxRoom::of(area)?;
        let inner = box_room.inner();
        let room = box_room.room();
        if inner < 4 || room < 5 {
            return None;
        }
        let dim = Style::new().fg(moonlight::MUTE);
        let title = match (&self.target, self.purpose) {
            (DraftTarget::LocalComment(draft), _) => match draft.as_ref() {
                LocalDraft::Create(_) => "Add inline comment",
                LocalDraft::Edit(_) => "Edit inline comment",
            },
            (_, DraftPurpose::Edit { .. }) => "Edit note / draft",
            (_, DraftPurpose::PickWithDraft) => "Draft comment to pick",
        };
        let label = self.target.label();
        let right = format!("{label} · {}", self.location);

        let mut header = Vec::new();
        if matches!(self.purpose, DraftPurpose::PickWithDraft) {
            header.extend(brief::paragraphs(
                &format!("Write the inline comment for {label} before picking it:"),
                inner,
                Style::new().fg(moonlight::YELLOW),
            ));
        }
        let mut summary_lines = brief::paragraphs(&self.summary, inner, dim);
        if summary_lines.len() > MODAL_SUMMARY_LINES_MAX {
            summary_lines.truncate(MODAL_SUMMARY_LINES_MAX);
            summary_lines[MODAL_SUMMARY_LINES_MAX - 1] = Line::styled("…", dim);
        }
        header.extend(summary_lines);
        header.push(Line::default());

        let mut footer = Vec::new();
        if let Some(error) = &self.error {
            let mut err_lines = brief::paragraphs(error, inner, Style::new().fg(moonlight::RED));
            if err_lines.len() > 2 {
                err_lines.truncate(2);
            }
            footer.extend(err_lines);
        }
        footer.push(Line::default());
        let hints: &[(Hint, &str)] = if self.discard.is_armed() {
            &[DiscardGuard::HINT]
        } else {
            &[
                (Hint::Ctrl('s'), "Save"),
                (Hint::Enter, "Newline"),
                (Hint::Esc, "Cancel"),
            ]
        };
        footer.push(menu::keys_line(inner, hints));

        let chrome = header.len().saturating_add(footer.len());
        if chrome >= room {
            let keep_header = room.saturating_sub(footer.len().saturating_add(1));
            header.truncate(keep_header);
        }
        let editor_width = inner.saturating_sub(2).max(1);
        let (visual_lines, cursor_row, cursor_col) =
            wrap_editable_lines(self.text.as_str(), self.text.cursor(), editor_width);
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

        let header_len = header.len();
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
        let box_area = box_room.draw(buffer, title, &right, &lines);
        let content_area = crate::cursor::box_content(box_area);
        let screen_row = header_len + cursor_row.saturating_sub(self.scroll);
        crate::cursor::CursorPlacement::text_input_at(content_area, screen_row, cursor_col)
    }
}

pub(crate) fn wrap_editable_lines(
    text: &str,
    cursor: usize,
    width: usize,
) -> (Vec<Line<'static>>, usize, u16) {
    assert!(text.is_char_boundary(cursor));
    assert!(width > 0);

    let text_style = Style::new().fg(moonlight::TEXT);
    let cursor_style = Style::new()
        .fg(moonlight::INK)
        .bg(ACCENT)
        .add_modifier(Modifier::BOLD);

    let mut out = Vec::new();
    let mut cursor_row = 0usize;
    let mut cursor_col = 1u16;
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
                cursor_col = u16::try_from(1 + before.width()).unwrap_or(u16::MAX);
                if !before.is_empty() {
                    spans.push(Span::styled(before, text_style));
                }
                if rel < slice.len() {
                    let glyph = slice[rel..]
                        .graphemes(true)
                        .next()
                        .expect("cursor inside slice");
                    spans.push(Span::styled(sanitize_display(glyph), cursor_style));
                    let after = sanitize_display(&slice[rel + glyph.len()..]);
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
    (out, cursor_row, cursor_col)
}

pub(crate) fn sanitize_display(text: &str) -> String {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingsUnavailableReason {
    Loading,
    NoReviewYet,
    PrUnknown,
    HeadMoved {
        reviewed_head: GitOid,
        diff_head: GitOid,
    },
    Unreachable {
        machine: String,
    },
    DaemonTooOld {
        machine: String,
    },
    Failed(String),
}

impl FindingsUnavailableReason {
    #[must_use]
    pub fn from_remote_error(machine: &str, error: RemoteReviewError) -> FindingsUnavailableReason {
        match error {
            RemoteReviewError::Unreachable(_) => FindingsUnavailableReason::Unreachable {
                machine: machine.to_owned(),
            },
            RemoteReviewError::DaemonTooOld => FindingsUnavailableReason::DaemonTooOld {
                machine: machine.to_owned(),
            },
            RemoteReviewError::Failed(why) => FindingsUnavailableReason::Failed(why),
        }
    }

    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            FindingsUnavailableReason::Unreachable { .. }
            | FindingsUnavailableReason::DaemonTooOld { .. }
            | FindingsUnavailableReason::Failed(_) => true,
            FindingsUnavailableReason::Loading
            | FindingsUnavailableReason::NoReviewYet
            | FindingsUnavailableReason::PrUnknown
            | FindingsUnavailableReason::HeadMoved { .. } => false,
        }
    }

    #[must_use]
    pub fn diff_banner(&self) -> Option<String> {
        match self {
            FindingsUnavailableReason::Loading => Some("Loading review findings…".to_owned()),
            FindingsUnavailableReason::NoReviewYet => None,
            FindingsUnavailableReason::PrUnknown => Some(
                "PR unknown for this branch — wait for GitHub sync or press Space r h for past reviews"
                    .to_owned(),
            ),
            FindingsUnavailableReason::HeadMoved {
                reviewed_head,
                diff_head,
            } => Some(format!(
                "Diff HEAD {} moved past reviewed {}",
                short_sha(diff_head),
                short_sha(reviewed_head),
            )),
            FindingsUnavailableReason::Unreachable { machine } => Some(format!(
                "Could not reach {} to load review findings",
                sanitize_display(machine)
            )),
            FindingsUnavailableReason::DaemonTooOld { machine } => Some(format!(
                "Update Lune on {} to view review findings",
                sanitize_display(machine)
            )),
            FindingsUnavailableReason::Failed(error) => {
                Some(format!("Could not load review findings: {}", sanitize_display(error)))
            }
        }
    }

    #[must_use]
    pub fn pane_lines(&self, shortcuts: SingleKeyShortcuts) -> (&'static str, String) {
        match self {
            FindingsUnavailableReason::Loading => (
                "Loading review findings…",
                "Fetching review findings in the background.".to_owned(),
            ),
            FindingsUnavailableReason::NoReviewYet => (
                "No review findings yet",
                "Run Space r l to review a pull request, or Space r h to open a past review."
                    .to_owned(),
            ),
            FindingsUnavailableReason::PrUnknown => (
                "Pull request not linked yet",
                "lune does not know the PR for this worktree yet. Wait for GitHub to sync, or \
                 press Space r h to open a past review."
                    .to_owned(),
            ),
            FindingsUnavailableReason::HeadMoved {
                reviewed_head,
                diff_head,
            } => (
                "Worktree HEAD moved past reviewed commit",
                format!(
                    "Reviewed {}, current HEAD is {}. Press Space r h to open past reviews.",
                    short_sha(reviewed_head),
                    short_sha(diff_head)
                ),
            ),
            FindingsUnavailableReason::Unreachable { machine } => {
                let retry = reload_key_label(shortcuts);
                (
                    "Remote machine unreachable",
                    format!(
                        "Could not reach {} to load review findings. Press {retry} to retry once \
                         the machine is back online.",
                        sanitize_display(machine)
                    ),
                )
            }
            FindingsUnavailableReason::DaemonTooOld { machine } => {
                let retry = reload_key_label(shortcuts);
                (
                    "Remote Lune is too old to serve findings",
                    format!(
                        "{} is running an older version of Lune that does not support reading \
                         review findings. Update Lune on that machine, then press {retry} to \
                         retry.",
                        sanitize_display(machine)
                    ),
                )
            }
            FindingsUnavailableReason::Failed(error) => {
                let retry = reload_key_label(shortcuts);
                (
                    "Could not load review findings",
                    format!(
                        "{}. Press {retry} to retry, or Space r h to open another saved review.",
                        sanitize_display(error)
                    ),
                )
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingsSyncTarget {
    Available {
        pr: GitHubPullPage,
        source: ReviewSource,
        head_sha: GitOid,
        worktree_head: Option<GitOid>,
    },
    Unavailable(FindingsUnavailableReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingsAction {
    None,
    Redraw,
    Reload,
    Mutate(Box<ReviewMutation>),
    Notice(String),
    JumpToDiff {
        finding_id: FindingId,
        pr: GitHubPullPage,
        head_sha: GitOid,
    },
    StartFix {
        pr: GitHubPullPage,
        reviewed_head: GitOid,
        finding_ids: Vec<FindingId>,
    },
    PostComments {
        pr: GitHubPullPage,
    },
    AckPull {
        pr: GitHubPullPage,
    },
    FileFollowUp {
        pr: GitHubPullPage,
        source: ReviewSource,
        head_sha: GitOid,
        finding: Box<ReviewFinding>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectableItem {
    DraftAck,
    ThreadReply(usize),
    Finding(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectedKey {
    DraftAck,
    ThreadReply(FindingId),
    Finding(FindingId),
}

fn selectable_items_len(report: &ReviewReport) -> usize {
    usize::from(report.draft_ack().is_some())
        + report.thread_replies().len()
        + report.findings().len()
}

fn selectable_items(report: &ReviewReport) -> Vec<SelectableItem> {
    let expected = selectable_items_len(report);
    let mut items = Vec::with_capacity(expected);
    if report.draft_ack().is_some() {
        items.push(SelectableItem::DraftAck);
    }
    for idx in 0..report.thread_replies().len() {
        items.push(SelectableItem::ThreadReply(idx));
    }
    for idx in grouped_finding_indices(report) {
        items.push(SelectableItem::Finding(idx));
    }
    assert_eq!(items.len(), expected);
    items
}

#[derive(Clone, Debug)]
struct LoadedFindingsView {
    pr: GitHubPullPage,
    loaded: LoadedFindings,
    worktree_head: Option<GitOid>,
    pinned_past_review: bool,
    cursor: usize,
    scroll: usize,
    follow_cursor: bool,
    editor: Option<DraftEditor>,
}

#[derive(Clone, Copy)]
enum MutationMode {
    Toggle,
    Edit,
}

impl MutationMode {
    const fn posted_suffix(self) -> &'static str {
        match self {
            MutationMode::Toggle => "to GitHub",
            MutationMode::Edit => "and cannot be edited",
        }
    }

    const fn edit_suffix(self) -> &'static str {
        match self {
            MutationMode::Toggle => "",
            MutationMode::Edit => " and cannot be edited",
        }
    }
}

fn draft_ack_lock_notice(ack: &DraftAck, mode: MutationMode) -> Option<String> {
    ack.is_posted()
        .then(|| format!("drafted ACK is already posted {}", mode.posted_suffix()))
}

fn thread_reply_lock_notice(reply: &ThreadReply, mode: MutationMode) -> Option<String> {
    reply.is_posted().then(|| {
        format!(
            "reply {} is already posted {}",
            reply.id(),
            mode.posted_suffix()
        )
    })
}

fn finding_lock_notice(finding: &ReviewFinding, mode: MutationMode) -> Option<String> {
    match finding.state() {
        FindingState::Posted { .. } => Some(format!(
            "finding {} is already posted {}",
            finding.id(),
            mode.posted_suffix()
        )),
        FindingState::Fixed { .. } => Some(format!(
            "finding {} is already fixed{}",
            finding.id(),
            mode.edit_suffix()
        )),
        FindingState::Filed { url } => Some(format!(
            "finding {} is already filed as {}{}",
            finding.id(),
            url.issue_number(),
            mode.edit_suffix()
        )),
        FindingState::Pending { .. } | FindingState::NotFixed { .. } => None,
    }
}

impl LoadedFindingsView {
    fn clamp_cursor(&mut self) {
        let total = selectable_items_len(&self.loaded.report);
        self.cursor = self.cursor.min(total.saturating_sub(1));
    }

    fn replace_loaded(&mut self, loaded: LoadedFindings) {
        self.loaded = loaded;
        self.clamp_cursor();
    }

    fn replace_report(&mut self, report: ReviewReport, pr_summary: Option<String>) {
        self.loaded.report = report;
        self.loaded.pr_summary = pr_summary;
        self.clamp_cursor();
    }

    fn build_mutation(
        &self,
        op: ReviewMutationOp,
        recovery_editor: Option<Box<DraftEditor>>,
    ) -> FindingsAction {
        let error_kind = match &op {
            ReviewMutationOp::EditFindingDraft { .. }
            | ReviewMutationOp::PickFindingWithDraft { .. }
            | ReviewMutationOp::EditReplyDraft { .. }
            | ReviewMutationOp::PickReplyWithDraft { .. }
            | ReviewMutationOp::EditDraftAck { .. } => ReviewMutationErrorKind::ReviewSave,
            ReviewMutationOp::ToggleFindingPicked { .. } => ReviewMutationErrorKind::FindingPick,
            ReviewMutationOp::ToggleReplyPicked { .. } => ReviewMutationErrorKind::ReplyPick,
            ReviewMutationOp::ToggleDraftAckKind => ReviewMutationErrorKind::AckKind,
        };
        FindingsAction::Mutate(Box::new(ReviewMutation {
            origin: ReviewMutationOrigin::FindingsPane,
            source: self.loaded.source.clone(),
            head_sha: self.loaded.report.head_sha().clone(),
            expected_revision: self.loaded.report.revision(),
            op,
            error_kind,
            recovery_editor,
            keep_visible: false,
        }))
    }

    fn toggle_draft_ack(&self) -> FindingsAction {
        let Some(ack) = self.loaded.report.draft_ack() else {
            return FindingsAction::None;
        };
        if let Some(notice) = draft_ack_lock_notice(ack, MutationMode::Toggle) {
            return FindingsAction::Notice(notice);
        }
        self.build_mutation(ReviewMutationOp::ToggleDraftAckKind, None)
    }
}

#[derive(Clone, Debug)]
enum FindingsPaneState {
    Unavailable(FindingsUnavailableReason),
    Loaded(Box<LoadedFindingsView>),
}

#[derive(Clone, Debug)]
pub struct FindingsPane {
    state: FindingsPaneState,
}

impl Default for FindingsPane {
    fn default() -> FindingsPane {
        FindingsPane::empty()
    }
}

impl FindingsPane {
    #[must_use]
    pub fn empty() -> FindingsPane {
        FindingsPane {
            state: FindingsPaneState::Unavailable(FindingsUnavailableReason::NoReviewYet),
        }
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        matches!(
            &self.state,
            FindingsPaneState::Loaded(view) if view.editor.is_some()
        )
    }

    #[must_use]
    pub fn tab_label(&self) -> String {
        match &self.state {
            FindingsPaneState::Loaded(view) => {
                let picked = view.loaded.report.picked_count()
                    + view.loaded.report.postable_replies().count();
                if picked > 0 {
                    format!("{TAB} ({picked})")
                } else if view
                    .loaded
                    .report
                    .draft_ack()
                    .is_some_and(|a| !a.is_posted())
                {
                    format!("{TAB} (ACK)")
                } else {
                    TAB.to_owned()
                }
            }
            FindingsPaneState::Unavailable(_) => TAB.to_owned(),
        }
    }

    #[must_use]
    pub fn status_title(&self) -> String {
        match &self.state {
            FindingsPaneState::Loaded(view) => {
                let counts = view.loaded.counts();
                let short = short_sha(view.loaded.report.head_sha());
                format!(
                    "{}{} · {short} · {} picked",
                    view.pr.repository(),
                    view.pr.number(),
                    counts.picked
                )
            }
            FindingsPaneState::Unavailable(_) => TAB.to_owned(),
        }
    }

    #[must_use]
    pub fn pinned_refresh_source(
        &self,
        force: bool,
    ) -> Option<(GitHubPullPage, ReviewSource, GitOid)> {
        if let FindingsPaneState::Loaded(view) = &self.state
            && view.pinned_past_review
            && force
            && view.editor.is_none()
        {
            Some((
                view.pr.clone(),
                view.loaded.source.clone(),
                view.loaded.report.head_sha().clone(),
            ))
        } else {
            None
        }
    }

    #[must_use]
    pub fn is_pinned(&self) -> bool {
        matches!(
            &self.state,
            FindingsPaneState::Loaded(view) if view.pinned_past_review
        )
    }

    #[must_use]
    pub fn needs_sync(
        &self,
        pr: &GitHubPullPage,
        exact_source: Option<&ReviewSource>,
        diff_head: Option<&GitOid>,
        force: bool,
    ) -> bool {
        match &self.state {
            FindingsPaneState::Loaded(view) if view.pinned_past_review => {
                force && view.editor.is_none()
            }
            FindingsPaneState::Loaded(view) => {
                if view.editor.is_some() {
                    return false;
                }
                if force {
                    return true;
                }
                if view.pr != *pr {
                    return true;
                }
                match (exact_source, diff_head) {
                    (Some(source), Some(head)) => {
                        view.loaded.source != *source || view.loaded.report.head_sha() != head
                    }
                    _ => false,
                }
            }
            FindingsPaneState::Unavailable(_) => true,
        }
    }

    pub fn update_worktree_head(&mut self, worktree_head: Option<GitOid>) -> bool {
        if let FindingsPaneState::Loaded(view) = &mut self.state
            && view.worktree_head != worktree_head
        {
            view.worktree_head = worktree_head;
            return true;
        }
        false
    }

    fn replace_unavailable(&mut self, reason: FindingsUnavailableReason) -> bool {
        let changed = !matches!(
            &self.state,
            FindingsPaneState::Unavailable(current) if *current == reason
        );
        self.state = FindingsPaneState::Unavailable(reason);
        changed
    }

    pub fn set_unavailable(&mut self, reason: FindingsUnavailableReason) -> bool {
        if let FindingsPaneState::Loaded(view) = &self.state
            && (view.pinned_past_review || view.editor.is_some())
        {
            return false;
        }
        self.replace_unavailable(reason)
    }

    pub fn set_loading_if_unloaded(&mut self) -> bool {
        if matches!(&self.state, FindingsPaneState::Loaded(_)) {
            return false;
        }
        self.set_unavailable(FindingsUnavailableReason::Loading)
    }

    pub fn set_loading_for_pin(&mut self) -> bool {
        self.replace_unavailable(FindingsUnavailableReason::Loading)
    }

    pub fn apply_pinned(
        &mut self,
        pr: GitHubPullPage,
        worktree_head: Option<GitOid>,
        outcome: LoadOutcome,
    ) -> bool {
        match outcome {
            LoadOutcome::Loaded(loaded) => {
                self.state = FindingsPaneState::Loaded(Box::new(LoadedFindingsView {
                    pr,
                    loaded: *loaded,
                    worktree_head,
                    pinned_past_review: true,
                    cursor: 0,
                    scroll: 0,
                    follow_cursor: true,
                    editor: None,
                }));
                true
            }
            LoadOutcome::Absent => {
                self.state = FindingsPaneState::Unavailable(FindingsUnavailableReason::NoReviewYet);
                true
            }
            LoadOutcome::Failed { error } => {
                self.state =
                    FindingsPaneState::Unavailable(FindingsUnavailableReason::Failed(error));
                true
            }
        }
    }

    pub fn apply_pinned_unavailable(&mut self, reason: FindingsUnavailableReason) -> bool {
        self.replace_unavailable(reason)
    }

    pub fn apply_pinned_refresh(
        &mut self,
        source: &ReviewSource,
        head_sha: &GitOid,
        worktree_head: Option<GitOid>,
        outcome: LoadOutcome,
    ) -> bool {
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            return false;
        };
        if !view.pinned_past_review
            || view.loaded.source != *source
            || view.loaded.report.head_sha() != head_sha
            || view.editor.is_some()
        {
            return false;
        }
        let mut dirty = false;
        if view.worktree_head != worktree_head {
            view.worktree_head = worktree_head;
            dirty = true;
        }
        if let LoadOutcome::Loaded(fresh) = outcome
            && *fresh != view.loaded
        {
            view.replace_loaded(*fresh);
            dirty = true;
        }
        dirty
    }

    pub fn apply_sync(
        &mut self,
        target: FindingsSyncTarget,
        outcome: Option<LoadOutcome>,
        force: bool,
    ) -> bool {
        if let FindingsPaneState::Loaded(view) = &mut self.state
            && view.pinned_past_review
        {
            if let FindingsSyncTarget::Available { worktree_head, .. } = &target
                && view.worktree_head != *worktree_head
            {
                view.worktree_head.clone_from(worktree_head);
                return true;
            }
            if !force || view.editor.is_some() {
                return false;
            }
            if let Some(LoadOutcome::Loaded(fresh)) = outcome
                && fresh.source == view.loaded.source
                && fresh.report.head_sha() == view.loaded.report.head_sha()
                && *fresh != view.loaded
            {
                view.replace_loaded(*fresh);
                return true;
            }
            return false;
        }
        if self.is_capturing_keys() {
            return false;
        }
        match target {
            FindingsSyncTarget::Unavailable(reason) => self.set_unavailable(reason),
            FindingsSyncTarget::Available {
                pr,
                source,
                head_sha,
                worktree_head,
            } => {
                let same_source = matches!(
                    &self.state,
                    FindingsPaneState::Loaded(view)
                        if view.pr == pr
                            && view.loaded.source == source
                            && *view.loaded.report.head_sha() == head_sha
                );
                if same_source
                    && !force
                    && let FindingsPaneState::Loaded(view) = &mut self.state
                {
                    if view.worktree_head != worktree_head {
                        view.worktree_head = worktree_head;
                        return true;
                    }
                    return false;
                }
                let Some(outcome) = outcome else {
                    return false;
                };
                let (previous_selected, previous_scroll, previous_follow) = match &self.state {
                    FindingsPaneState::Loaded(view) if same_source => {
                        (selected_item_key(view), view.scroll, view.follow_cursor)
                    }
                    FindingsPaneState::Loaded(view) => (selected_item_key(view), 0, true),
                    FindingsPaneState::Unavailable(_) => (None, 0, true),
                };
                match outcome {
                    LoadOutcome::Loaded(loaded) => {
                        let cursor = previous_selected
                            .as_ref()
                            .and_then(|key| {
                                selectable_items(&loaded.report).into_iter().position(
                                    |item| match (key, item) {
                                        (SelectedKey::DraftAck, SelectableItem::DraftAck) => true,
                                        (
                                            SelectedKey::ThreadReply(id),
                                            SelectableItem::ThreadReply(idx),
                                        ) => loaded.report.thread_replies()[idx].id() == id,
                                        (
                                            SelectedKey::Finding(id),
                                            SelectableItem::Finding(idx),
                                        ) => loaded.report.findings()[idx].id() == id,
                                        _ => false,
                                    },
                                )
                            })
                            .unwrap_or(0);
                        let changed = match &self.state {
                            FindingsPaneState::Loaded(view) => {
                                view.pr != pr
                                    || view.loaded != *loaded
                                    || view.worktree_head != worktree_head
                            }
                            FindingsPaneState::Unavailable(_) => true,
                        };
                        self.state = FindingsPaneState::Loaded(Box::new(LoadedFindingsView {
                            pr,
                            loaded: *loaded,
                            worktree_head,
                            pinned_past_review: false,
                            cursor,
                            scroll: previous_scroll,
                            follow_cursor: previous_follow,
                            editor: None,
                        }));
                        changed
                    }
                    LoadOutcome::Absent => {
                        self.replace_unavailable(FindingsUnavailableReason::NoReviewYet)
                    }
                    LoadOutcome::Failed { error } => {
                        self.replace_unavailable(FindingsUnavailableReason::Failed(error))
                    }
                }
            }
        }
    }

    pub fn apply_mutation_result(
        &mut self,
        mutation: &ReviewMutation,
        outcome: Result<UpdateOutcome, String>,
    ) -> (bool, Option<String>) {
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            return (false, None);
        };
        if view.loaded.source != mutation.source
            || *view.loaded.report.head_sha() != mutation.head_sha
        {
            return (false, None);
        }
        match outcome {
            Ok(UpdateOutcome::Saved { report, pr_summary }) => {
                view.replace_report(report, pr_summary);
                (true, None)
            }
            Ok(UpdateOutcome::Conflict {
                latest_report,
                latest_summary,
            }) => {
                view.replace_report(latest_report, latest_summary);
                let (editor_msg, notice_msg) = if mutation.source.is_remote() {
                    (
                        "review findings changed on the remote machine and were reloaded; press Ctrl+S again to apply",
                        "review findings changed on the remote machine; reloaded latest findings",
                    )
                } else {
                    (
                        "review.json changed on disk and was reloaded; press Ctrl+S again to apply",
                        "review.json changed on disk; reloaded latest findings",
                    )
                };
                if let Some(mut editor) = mutation.recovery_editor.clone()
                    && view.editor.is_none()
                {
                    editor.error = Some(editor_msg.to_owned());
                    view.editor = Some(*editor);
                }
                (true, Some(notice_msg.to_owned()))
            }
            Err(why) => {
                if let Some(mut editor) = mutation.recovery_editor.clone()
                    && view.editor.is_none()
                {
                    editor.error = Some(format!("save failed: {why}"));
                    view.editor = Some(*editor);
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
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            return false;
        };
        if view.loaded.source != *source || view.loaded.report.head_sha() != report.head_sha() {
            return false;
        }
        if view.loaded.report == *report && view.loaded.pr_summary.as_ref() == pr_summary {
            return false;
        }
        view.replace_report(report.clone(), pr_summary.cloned());
        true
    }

    pub fn select_finding(&mut self, id: &FindingId) -> bool {
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            return false;
        };
        let items = selectable_items(&view.loaded.report);
        let Some(pos) = items.iter().position(|item| match item {
            SelectableItem::Finding(idx) => view.loaded.report.findings()[*idx].id() == id,
            SelectableItem::DraftAck | SelectableItem::ThreadReply(_) => false,
        }) else {
            return false;
        };
        if view.cursor == pos {
            return false;
        }
        view.cursor = pos;
        view.follow_cursor = true;
        true
    }

    pub fn paste(&mut self, pasted: &str) -> bool {
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            return false;
        };
        let Some(editor) = view.editor.as_mut() else {
            return false;
        };
        editor.paste(pasted)
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> FindingsAction {
        if key.kind == KeyEventKind::Release {
            return FindingsAction::None;
        }
        let pane_key = PaneKey::of(key, shortcuts);
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            if pane_key == PaneKey::Shortcut('r') {
                return FindingsAction::Reload;
            }
            return FindingsAction::None;
        };
        if let Some(mut editor) = view.editor.take() {
            match editor.key(key) {
                EditorOutcome::Continue => {
                    view.editor = Some(editor);
                    return FindingsAction::Redraw;
                }
                EditorOutcome::Cancel => {
                    return FindingsAction::Redraw;
                }
                EditorOutcome::Save(draft) => {
                    let target = editor.target.clone();
                    let purpose = editor.purpose;
                    let op = match (target, purpose) {
                        (DraftTarget::Finding(id), DraftPurpose::Edit { .. }) => {
                            ReviewMutationOp::EditFindingDraft { id, draft }
                        }
                        (DraftTarget::Finding(id), DraftPurpose::PickWithDraft) => {
                            ReviewMutationOp::PickFindingWithDraft { id, draft }
                        }
                        (DraftTarget::Reply(id), DraftPurpose::Edit { .. }) => {
                            ReviewMutationOp::EditReplyDraft { id, draft }
                        }
                        (DraftTarget::Reply(id), DraftPurpose::PickWithDraft) => {
                            ReviewMutationOp::PickReplyWithDraft { id, draft }
                        }
                        (DraftTarget::DraftAck(kind), _) => {
                            ReviewMutationOp::EditDraftAck { kind, note: draft }
                        }
                        (DraftTarget::LocalComment(_), _) => {
                            return FindingsAction::Redraw;
                        }
                    };
                    return view.build_mutation(op, Some(Box::new(editor)));
                }
            }
        }

        self.browse_key(pane_key, shortcuts)
    }

    fn browse_key(&mut self, pane_key: PaneKey, shortcuts: SingleKeyShortcuts) -> FindingsAction {
        if pane_key == PaneKey::Shortcut('r') {
            return FindingsAction::Reload;
        }
        let FindingsPaneState::Loaded(view) = &mut self.state else {
            return FindingsAction::None;
        };
        assert!(view.editor.is_none(), "an open editor takes every key");
        let items = selectable_items(&view.loaded.report);
        let len = items.len();
        if len > 0 {
            view.cursor = view.cursor.min(len - 1);
        } else {
            view.cursor = 0;
        }

        match pane_key {
            PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => {
                if len > 0 {
                    view.cursor = (view.cursor + 1).min(len - 1);
                    view.follow_cursor = true;
                } else {
                    view.scroll = view.scroll.saturating_add(1);
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => {
                if view.cursor > 0 {
                    view.cursor -= 1;
                    view.follow_cursor = true;
                } else {
                    view.scroll = view.scroll.saturating_sub(1);
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Ctrl('d') => {
                if len > 0 {
                    view.cursor = view.cursor.saturating_add(5).min(len - 1);
                    view.follow_cursor = true;
                } else {
                    view.scroll = view.scroll.saturating_add(5);
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Ctrl('u') => {
                if view.cursor > 0 {
                    view.cursor = view.cursor.saturating_sub(5);
                    view.follow_cursor = true;
                } else {
                    view.scroll = view.scroll.saturating_sub(5);
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Bare(KeyCode::PageDown) => {
                if len > 0 {
                    view.cursor = view.cursor.saturating_add(10).min(len - 1);
                    view.follow_cursor = true;
                } else {
                    view.scroll = view.scroll.saturating_add(10);
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Bare(KeyCode::PageUp) => {
                if view.cursor > 0 {
                    view.cursor = view.cursor.saturating_sub(10);
                    view.follow_cursor = true;
                } else {
                    view.scroll = view.scroll.saturating_sub(10);
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Bare(KeyCode::Home) | PaneKey::Shortcut('g') => {
                view.cursor = 0;
                view.scroll = 0;
                view.follow_cursor = false;
                FindingsAction::Redraw
            }
            PaneKey::Bare(KeyCode::End) | PaneKey::Shortcut('G') => {
                if len > 0 {
                    view.cursor = len - 1;
                    view.follow_cursor = true;
                } else {
                    view.scroll = usize::MAX;
                    view.follow_cursor = false;
                }
                FindingsAction::Redraw
            }
            PaneKey::Shortcut('x') => match items.get(view.cursor) {
                None => FindingsAction::None,
                Some(SelectableItem::DraftAck) => view.toggle_draft_ack(),
                Some(SelectableItem::ThreadReply(idx)) => {
                    let reply = &view.loaded.report.thread_replies()[*idx];
                    if let Some(notice) = thread_reply_lock_notice(reply, MutationMode::Toggle) {
                        return FindingsAction::Notice(notice);
                    }
                    if reply.body().is_none() {
                        view.editor = Some(DraftEditor::pick_reply_with_draft(reply));
                        return FindingsAction::Redraw;
                    }
                    let id = reply.id().clone();
                    view.build_mutation(ReviewMutationOp::ToggleReplyPicked { id }, None)
                }
                Some(SelectableItem::Finding(idx)) => {
                    let mode = view.loaded.report.mode();
                    let finding = &view.loaded.report.findings()[*idx];
                    if let Some(notice) = finding_lock_notice(finding, MutationMode::Toggle) {
                        return FindingsAction::Notice(notice);
                    }
                    if finding.needs_draft_to_pick(mode) {
                        view.editor = Some(DraftEditor::pick_with_draft(finding));
                        return FindingsAction::Redraw;
                    }
                    let id = finding.id().clone();
                    view.build_mutation(ReviewMutationOp::ToggleFindingPicked { id }, None)
                }
            },
            PaneKey::Shortcut('t') => {
                if matches!(items.get(view.cursor), Some(SelectableItem::DraftAck)) {
                    view.toggle_draft_ack()
                } else {
                    FindingsAction::None
                }
            }
            PaneKey::Shortcut('e' | 'i') => match items.get(view.cursor) {
                None => FindingsAction::None,
                Some(SelectableItem::DraftAck) => {
                    let Some(ack) = view.loaded.report.draft_ack() else {
                        return FindingsAction::None;
                    };
                    if let Some(notice) = draft_ack_lock_notice(ack, MutationMode::Edit) {
                        return FindingsAction::Notice(notice);
                    }
                    view.editor = Some(DraftEditor::edit_draft_ack(
                        view.loaded.report.head_sha(),
                        ack,
                    ));
                    FindingsAction::Redraw
                }
                Some(SelectableItem::ThreadReply(idx)) => {
                    let reply = &view.loaded.report.thread_replies()[*idx];
                    if let Some(notice) = thread_reply_lock_notice(reply, MutationMode::Edit) {
                        return FindingsAction::Notice(notice);
                    }
                    view.editor = Some(DraftEditor::edit_reply(reply));
                    FindingsAction::Redraw
                }
                Some(SelectableItem::Finding(idx)) => {
                    let mode = view.loaded.report.mode();
                    let finding = &view.loaded.report.findings()[*idx];
                    if let Some(notice) = finding_lock_notice(finding, MutationMode::Edit) {
                        return FindingsAction::Notice(notice);
                    }
                    view.editor = Some(DraftEditor::edit(finding, mode));
                    FindingsAction::Redraw
                }
            },
            PaneKey::Bare(KeyCode::Enter) => match items.get(view.cursor) {
                Some(SelectableItem::Finding(idx)) => {
                    let finding_id = view.loaded.report.findings()[*idx].id().clone();
                    FindingsAction::JumpToDiff {
                        finding_id,
                        pr: view.pr.clone(),
                        head_sha: view.loaded.report.head_sha().clone(),
                    }
                }
                Some(SelectableItem::DraftAck) => {
                    if view
                        .loaded
                        .report
                        .draft_ack()
                        .is_some_and(|a| !a.is_posted())
                    {
                        FindingsAction::AckPull {
                            pr: view.pr.clone(),
                        }
                    } else {
                        FindingsAction::None
                    }
                }
                Some(SelectableItem::ThreadReply(_)) | None => FindingsAction::None,
            },
            PaneKey::Shortcut('a') => {
                let picked_ids: Vec<FindingId> = view
                    .loaded
                    .report
                    .picked_findings()
                    .map(|finding| finding.id().clone())
                    .collect();
                if view.loaded.report.mode().is_own_pr() {
                    if picked_ids.is_empty() {
                        return FindingsAction::Notice(no_findings_picked_notice(shortcuts));
                    }
                    return FindingsAction::StartFix {
                        pr: view.pr.clone(),
                        reviewed_head: view.loaded.report.head_sha().clone(),
                        finding_ids: picked_ids,
                    };
                }
                let picked_replies = view.loaded.report.postable_replies().count();
                if !picked_ids.is_empty() || picked_replies > 0 {
                    FindingsAction::PostComments {
                        pr: view.pr.clone(),
                    }
                } else if view
                    .loaded
                    .report
                    .draft_ack()
                    .is_some_and(|a| !a.is_posted())
                {
                    FindingsAction::AckPull {
                        pr: view.pr.clone(),
                    }
                } else {
                    FindingsAction::Notice(nothing_picked_notice(shortcuts))
                }
            }
            PaneKey::Shortcut('f') => match items.get(view.cursor) {
                Some(SelectableItem::Finding(idx)) => {
                    let finding_id = view.loaded.report.findings()[*idx].id().clone();
                    let finding = match view.loaded.report.check_finding_fileable(&finding_id) {
                        Ok(finding) => finding.clone(),
                        Err(blocked) => {
                            return FindingsAction::Notice(blocked.message(&finding_id));
                        }
                    };
                    FindingsAction::FileFollowUp {
                        pr: view.pr.clone(),
                        source: view.loaded.source.clone(),
                        head_sha: view.loaded.report.head_sha().clone(),
                        finding: Box::new(finding),
                    }
                }
                Some(SelectableItem::DraftAck | SelectableItem::ThreadReply(_)) | None => {
                    FindingsAction::Notice(
                        "Select a follow-up finding to file as a GitHub issue".to_owned(),
                    )
                }
            },
            _ => FindingsAction::None,
        }
    }

    #[must_use]
    pub fn findings_context(&self) -> crate::review::ReviewFindingsContext {
        match &self.state {
            FindingsPaneState::Unavailable(_) => crate::review::ReviewFindingsContext::None,
            FindingsPaneState::Loaded(view) => {
                if selectable_items(&view.loaded.report).is_empty() {
                    crate::review::ReviewFindingsContext::SummaryOnly
                } else {
                    crate::review::ReviewFindingsContext::OnFinding
                }
            }
        }
    }

    #[must_use]
    pub fn run_command(
        &mut self,
        command: crate::review::ReviewCommand,
        shortcuts: SingleKeyShortcuts,
    ) -> FindingsAction {
        if self.is_capturing_keys() {
            return FindingsAction::None;
        }
        let shortcut = match command {
            crate::review::ReviewCommand::NextFinding => 'j',
            crate::review::ReviewCommand::PrevFinding => 'k',
            crate::review::ReviewCommand::EditDraft => 'e',
            crate::review::ReviewCommand::TogglePick => 'x',
            crate::review::ReviewCommand::ActOnPicked => 'a',
            crate::review::ReviewCommand::FileFollowUp => 'f',
            crate::review::ReviewCommand::ReloadFindings => 'r',
        };
        self.browse_key(PaneKey::Shortcut(shortcut), shortcuts)
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<crate::cursor::CursorPlacement> {
        if area.is_empty() {
            return None;
        }
        let base_style = Style::new().bg(moonlight::INK).fg(moonlight::TEXT);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.set_symbol(" ");
                    cell.set_style(base_style);
                }
            }
        }
        match &mut self.state {
            FindingsPaneState::Unavailable(reason) => {
                draw_unavailable_pane(buffer, area, reason, shortcuts);
                crate::cursor::navigation_on_row(buffer, area, area.y)
            }
            FindingsPaneState::Loaded(view) => {
                let selected_y = draw_loaded_pane(buffer, area, view, shortcuts);
                if let Some(editor) = view.editor.as_mut() {
                    return editor.draw(buffer, area);
                }
                crate::cursor::navigation_on_row(buffer, area, selected_y.unwrap_or(area.y))
            }
        }
    }
}

fn selected_item_key(view: &LoadedFindingsView) -> Option<SelectedKey> {
    let items = selectable_items(&view.loaded.report);
    match items.get(view.cursor)? {
        SelectableItem::DraftAck => Some(SelectedKey::DraftAck),
        SelectableItem::ThreadReply(idx) => Some(SelectedKey::ThreadReply(
            view.loaded.report.thread_replies()[*idx].id().clone(),
        )),
        SelectableItem::Finding(idx) => Some(SelectedKey::Finding(
            view.loaded.report.findings()[*idx].id().clone(),
        )),
    }
}

fn reload_key_label(shortcuts: SingleKeyShortcuts) -> String {
    menu::pane_key_label('r', shortcuts)
        .unwrap_or_else(|| menu::space_keys(Action::ReviewReloadFindings))
}

fn draw_unavailable_pane(
    buffer: &mut Buffer,
    area: Rect,
    reason: &FindingsUnavailableReason,
    shortcuts: SingleKeyShortcuts,
) {
    let (title, detail) = reason.pane_lines(shortcuts);
    let width = usize::from(area.width).saturating_sub(4).max(1);
    let mut lines = vec![
        Line::default(),
        Line::styled(
            format!("  {title}"),
            Style::new()
                .fg(moonlight::TEXT)
                .bg(moonlight::INK)
                .add_modifier(Modifier::BOLD),
        ),
        Line::default(),
    ];
    for line in brief::paragraphs(
        &detail,
        width,
        Style::new().fg(moonlight::MUTE).bg(moonlight::INK),
    ) {
        let mut spans = vec![Span::styled("  ", Style::new().bg(moonlight::INK))];
        spans.extend(line.spans);
        lines.push(Line::from(spans));
    }
    let line_count = lines.len();
    for (row_idx, line) in lines.into_iter().enumerate() {
        let Ok(offset) = u16::try_from(row_idx) else {
            break;
        };
        if offset >= area.height {
            break;
        }
        line.render(Rect::new(area.x, area.y + offset, area.width, 1), buffer);
    }
    if reason.is_retryable()
        && line_count < usize::from(area.height)
        && let Some(hint) = menu::pane_hint('r', shortcuts)
    {
        let footer = menu::keys_line(usize::from(area.width), &[(hint, "Retry")]);
        let footer_y = area.bottom().saturating_sub(1);
        footer.render(Rect::new(area.x, footer_y, area.width, 1), buffer);
    }
}

fn draw_loaded_pane(
    buffer: &mut Buffer,
    area: Rect,
    view: &mut LoadedFindingsView,
    shortcuts: SingleKeyShortcuts,
) -> Option<u16> {
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    if width < 8 || height < 4 {
        return None;
    }
    let inner = width.saturating_sub(2);
    let counts = view.loaded.counts();
    let mode = view.loaded.report.mode();
    let head = view.loaded.report.head_sha();
    let short_reviewed = short_sha(head);
    let mode_badge = if mode.is_own_pr() {
        "own PR"
    } else {
        "PR review"
    };
    let pr_text = format!(" {}{} ", view.pr.repository(), view.pr.number());
    let meta_text = format!("· {short_reviewed} · {mode_badge} ");
    let filed_segment = if counts.filed > 0 {
        format!(" · {} filed", counts.filed)
    } else {
        String::new()
    };
    let right_summary = if mode.is_own_pr() {
        format!(
            "{} picked · {} fixed{filed_segment} · {} total ",
            counts.picked,
            counts.fixed,
            view.loaded.report.findings().len()
        )
    } else {
        format!(
            "{} picked · {} posted{filed_segment} · {} total ",
            counts.picked,
            counts.posted,
            view.loaded.report.findings().len()
        )
    };
    let pr_style = Style::new()
        .fg(ACCENT)
        .bg(moonlight::LIFTED)
        .add_modifier(Modifier::BOLD);
    let meta_style = moonlight::on(moonlight::MUTE, moonlight::LIFTED);
    let right_width = right_summary.width();
    let left_budget = width.saturating_sub(right_width.saturating_add(1));
    let mut header_spans = Vec::new();
    let mut left_width = 0usize;
    if left_budget > 0 {
        let pr_shown = sidebar::cut(&pr_text, left_budget);
        left_width += pr_shown.width();
        header_spans.push(Span::styled(pr_shown, pr_style));
        let meta_budget = left_budget.saturating_sub(left_width);
        if meta_budget > 0 {
            let meta_shown = sidebar::cut(&meta_text, meta_budget);
            left_width += meta_shown.width();
            header_spans.push(Span::styled(meta_shown, meta_style));
        }
    }
    assert!(left_width <= left_budget);
    let pad = width.saturating_sub(left_width.saturating_add(right_width));
    if pad > 0 {
        header_spans.push(Span::styled(
            " ".repeat(pad),
            Style::new().bg(moonlight::LIFTED),
        ));
    }
    header_spans.push(Span::styled(
        right_summary,
        Style::new()
            .fg(moonlight::TEXT)
            .bg(moonlight::LIFTED)
            .add_modifier(Modifier::BOLD),
    ));
    Line::from(header_spans).render(Rect::new(area.x, area.y, area.width, 1), buffer);

    let mut top_y = area.y + 1;
    let mut extra_header_rows = 0usize;
    if let Some(live_head) = &view.worktree_head
        && live_head != head
        && height > 5
    {
        let banner = format!(
            " Reviewed {} (worktree HEAD is now {})",
            short_reviewed,
            short_sha(live_head)
        );
        Line::styled(
            sidebar::cut(&banner, width),
            Style::new().fg(moonlight::YELLOW).bg(moonlight::INK),
        )
        .render(Rect::new(area.x, top_y, area.width, 1), buffer);
        top_y += 1;
        extra_header_rows += 1;
    }

    let mut rows: Vec<Line<'static>> = Vec::new();
    let summary_text = view
        .loaded
        .pr_summary
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .or_else(|| view.loaded.report.summary_str())
        .unwrap_or("No PR summary.");
    for line in brief::paragraphs(summary_text, inner, Style::new().fg(moonlight::TEXT)) {
        let mut spans = vec![Span::raw(" ")];
        spans.extend(line.spans);
        rows.push(Line::from(spans));
    }
    rows.push(Line::default());

    let items = selectable_items(&view.loaded.report);
    let total = items.len();
    if total == 0 {
        view.cursor = 0;
        rows.push(Line::styled(
            "  No findings in this review.",
            Style::new().fg(moonlight::MUTE),
        ));
    } else {
        view.cursor = view.cursor.min(total - 1);
    }

    let mut selected_start_row = 0usize;
    let mut selected_end_row = 0usize;
    let mut flat_pos = 0usize;

    if let Some(ack) = view.loaded.report.draft_ack() {
        let active = flat_pos == view.cursor;
        rows.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "Draft ACK",
                Style::new()
                    .fg(moonlight::GREEN)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        if active {
            selected_start_row = rows.len();
        }
        rows.push(format_draft_ack_row(head, ack, active, width, shortcuts));
        if let Some(note) = ack.note_str() {
            let bg = row_bg(active);
            let body_fg = if ack.is_posted() {
                moonlight::MUTE
            } else {
                moonlight::TEXT
            };
            push_wrapped_body_rows(&mut rows, note, width, 4, bg, moonlight::on(body_fg, bg));
        }
        if active {
            selected_end_row = rows.len().saturating_sub(1);
        }
        flat_pos += 1;
        rows.push(Line::default());
    }

    if !view.loaded.report.thread_replies().is_empty() {
        let replies = view.loaded.report.thread_replies();
        rows.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!("Thread Replies ({})", replies.len()),
                Style::new()
                    .fg(moonlight::CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        for reply in replies {
            let active = flat_pos == view.cursor;
            if active {
                selected_start_row = rows.len();
            }
            rows.push(format_thread_reply_row(reply, active, width));
            if let Some(body) = reply.body_str() {
                let bg = row_bg(active);
                let body_fg = if reply.is_posted() {
                    moonlight::MUTE
                } else {
                    moonlight::TEXT
                };
                push_wrapped_body_rows(&mut rows, body, width, 4, bg, moonlight::on(body_fg, bg));
            }
            if active {
                selected_end_row = rows.len().saturating_sub(1);
            }
            flat_pos += 1;
        }
        rows.push(Line::default());
    }
    for tag in FindingTag::ordered_for(mode) {
        let indices: Vec<usize> = view
            .loaded
            .report
            .findings()
            .iter()
            .enumerate()
            .filter_map(|(idx, finding)| (finding.tag() == tag).then_some(idx))
            .collect();
        let is_alt_primary = (mode == ReviewMode::OwnPr && tag == FindingTag::Comment)
            || (mode == ReviewMode::OthersPr && tag == FindingTag::Fix);
        if is_alt_primary && indices.is_empty() {
            continue;
        }
        rows.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!("{} ({})", tag.section_heading(), indices.len()),
                Style::new().fg(tag_color(tag)).add_modifier(Modifier::BOLD),
            ),
        ]));
        if indices.is_empty() {
            rows.push(Line::styled("   (none)", Style::new().fg(moonlight::MUTE)));
        } else {
            for idx in indices {
                let finding = &view.loaded.report.findings()[idx];
                let active = flat_pos == view.cursor;
                if active {
                    selected_start_row = rows.len();
                }
                rows.push(format_finding_header_row(finding, active, width));
                if let Some(body) = finding.body_str() {
                    let bg = row_bg(active);
                    let body_fg = if finding.is_terminal() {
                        moonlight::MUTE
                    } else {
                        moonlight::TEXT
                    };
                    push_wrapped_body_rows(
                        &mut rows,
                        body,
                        width,
                        4,
                        bg,
                        moonlight::on(body_fg, bg),
                    );
                }
                if let Some(url) = finding.issue_url() {
                    let bg = row_bg(active);
                    push_wrapped_body_rows(
                        &mut rows,
                        &format!("Issue: {}", url.url()),
                        width,
                        2,
                        bg,
                        Style::new().fg(moonlight::GREEN).bg(bg),
                    );
                }
                if active {
                    selected_end_row = rows.len().saturating_sub(1);
                }
                flat_pos += 1;
            }
        }
        rows.push(Line::default());
    }
    assert_eq!(flat_pos, total);

    let footer_height = 1usize;
    let body_room = height
        .saturating_sub(1 + extra_header_rows + footer_height)
        .max(1);
    if view.follow_cursor && total > 0 {
        if view.cursor == 0 && selected_start_row < body_room {
            view.scroll = 0;
        } else if selected_start_row < view.scroll {
            view.scroll = selected_start_row;
        } else if selected_end_row >= view.scroll + body_room {
            view.scroll = selected_end_row + 1 - body_room;
        }
    }
    let max_scroll = rows.len().saturating_sub(body_room);
    view.scroll = view.scroll.min(max_scroll);
    let page = view.scroll..view.scroll + body_room;
    let selected_row = selected_start_row.max(page.start);
    let selected_y =
        (total > 0 && selected_row <= selected_end_row && page.contains(&selected_row))
            .then(|| u16::try_from(selected_row - page.start).ok())
            .flatten()
            .map(|offset| top_y + offset);

    for (offset, line) in rows
        .into_iter()
        .skip(view.scroll)
        .take(body_room)
        .enumerate()
    {
        let Ok(row_y) = u16::try_from(offset) else {
            break;
        };
        line.render(Rect::new(area.x, top_y + row_y, area.width, 1), buffer);
    }

    let footer = loaded_footer(
        &view.loaded.report,
        items.get(view.cursor),
        counts.picked,
        shortcuts,
        width,
    );
    let footer_y = area.bottom().saturating_sub(1);
    footer.render(Rect::new(area.x, footer_y, area.width, 1), buffer);
    selected_y
}

fn loaded_footer(
    report: &ReviewReport,
    selected: Option<&SelectableItem>,
    picked_findings: usize,
    shortcuts: SingleKeyShortcuts,
    width: usize,
) -> Line<'static> {
    assert!(picked_findings <= report.findings().len());
    assert_eq!(selected.is_none(), selectable_items_len(report) == 0);
    let Some(selected) = selected else {
        return Line::default();
    };
    let pending = report.pending_post();
    let draft_ack = report.draft_ack().filter(|ack| !ack.is_posted());
    let total_picked = picked_findings + report.postable_replies().count();
    let action = match (report.mode(), total_picked) {
        (_, 0) if draft_ack.is_some() && !matches!(selected, SelectableItem::DraftAck) => {
            Some("ACK PR".to_owned())
        }
        (_, 0) => None,
        (ReviewMode::OwnPr, count) => Some(format!("Fix {count} picked")),
        (ReviewMode::OthersPr, count) if pending.is_none() => Some(format!("Post {count} picked")),
        (ReviewMode::OthersPr, _) => None,
    };
    let (toggle, enter, fileable) = match selected {
        SelectableItem::DraftAck => (
            draft_ack.map(|_| "Toggle ACK"),
            draft_ack.map(|_| "ACK PR"),
            false,
        ),
        SelectableItem::ThreadReply(index) => {
            let reply = &report.thread_replies()[*index];
            let locked = pending.is_some_and(|post| post.reply_ids().contains(reply.id()));
            let editable = !reply.is_posted() && !locked;
            (editable.then_some("Pick"), None, false)
        }
        SelectableItem::Finding(index) => {
            let finding = &report.findings()[*index];
            let locked = pending.is_some_and(|post| post.finding_ids().contains(finding.id()));
            let editable = !finding.is_terminal() && !locked;
            let fileable = editable && finding.tag() == FindingTag::FollowUp;
            (editable.then_some("Pick"), Some("Diff"), fileable)
        }
    };
    let shortcut = |plain| menu::pane_hint(plain, shortcuts);
    let hints: Vec<_> = [
        (shortcut('x'), toggle),
        (shortcut('e'), toggle.map(|_| "Edit")),
        (Some(Hint::Enter), enter),
        (shortcut('a'), action.as_deref()),
        (shortcut('f'), fileable.then_some("File issue")),
    ]
    .into_iter()
    .filter_map(|(hint, label)| hint.zip(label))
    .collect();
    menu::keys_line(width, &hints)
}

#[must_use]
pub fn grouped_finding_indices(report: &ReviewReport) -> Vec<usize> {
    assert!(report.findings().len() <= FINDINGS_MAX);
    let mut out = Vec::with_capacity(report.findings().len());
    for tag in FindingTag::ordered_for(report.mode()) {
        for (idx, finding) in report.findings().iter().enumerate() {
            if finding.tag() == tag {
                out.push(idx);
            }
        }
    }
    assert_eq!(out.len(), report.findings().len());
    out
}

fn format_draft_ack_row(
    head: &GitOid,
    ack: &DraftAck,
    active: bool,
    width: usize,
    shortcuts: SingleKeyShortcuts,
) -> Line<'static> {
    let state = moonlight::SelectionState::focused_if(active);
    let bg = row_bg(active);
    let (badge, badge_color) = if ack.is_posted() {
        ("[✓]", moonlight::GREEN)
    } else {
        ("[★]", moonlight::GREEN)
    };
    let line = format!(" {} {}", ack.kind().tag(), short_sha(head));
    let mut status_badges = Vec::new();
    if ack.is_posted() {
        status_badges.push((Cow::Borrowed(" [posted]"), moonlight::GREEN));
    } else if active {
        let presses = menu::press_hint(&[('t', "to toggle utACK")], shortcuts);
        status_badges.push((Cow::Owned(format!(" [ready{presses}]")), moonlight::GREEN));
    } else {
        status_badges.push((Cow::Borrowed(" [ready]"), moonlight::GREEN));
    }
    if ack.is_edited() {
        status_badges.push((Cow::Borrowed(" [edited]"), moonlight::CYAN));
    }
    let mut spans = vec![
        Span::styled(
            badge,
            Style::new()
                .fg(badge_color)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            sidebar::cut(
                &line,
                width.saturating_sub(moonlight::SELECTION_GUTTER + badge.width()),
            ),
            Style::new()
                .fg(if active { ACCENT } else { moonlight::TEXT })
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    for (text, color) in status_badges {
        spans.push(Span::styled(text, Style::new().fg(color).bg(bg)));
    }
    moonlight::selection_line(Line::from(spans), state, bg)
}

const fn row_bg(active: bool) -> Color {
    if active {
        moonlight::SELECTION_FOCUSED
    } else {
        moonlight::INK
    }
}

fn push_wrapped_body_rows(
    rows: &mut Vec<Line<'static>>,
    text: &str,
    width: usize,
    max_lines: usize,
    bg: Color,
    text_style: Style,
) {
    let wrap_width = width.saturating_sub(9).max(1);
    for wrapped in wrap_box_text(text, wrap_width).into_iter().take(max_lines) {
        rows.push(Line::from(vec![
            Span::styled("         ", Style::new().bg(bg)),
            Span::styled(wrapped, text_style),
        ]));
    }
}

struct SelectableHeaderRow<'a> {
    loc: String,
    skill_badge: Option<String>,
    outcome_badges: Vec<(Cow<'static, str>, Color)>,
    trailing: &'a str,
    done: bool,
    picked: bool,
    active: bool,
    width: usize,
}

fn format_selectable_header_row(row: SelectableHeaderRow<'_>) -> Line<'static> {
    let bg = row_bg(row.active);
    let state = moonlight::SelectionState::focused_if(row.active);
    let (checkbox, check_color) = if row.done {
        ("[✓]", moonlight::GREEN)
    } else if row.picked {
        ("[x]", ACCENT)
    } else {
        ("[ ]", moonlight::MUTE)
    };
    let badge_width: usize = row
        .outcome_badges
        .iter()
        .map(|(text, _)| text.width())
        .sum();
    let fixed_width =
        moonlight::SELECTION_GUTTER + checkbox.width() + row.loc.width() + badge_width;
    let skill_badge = match row.skill_badge {
        Some(raw_skill) => {
            let skill_room = row.width.saturating_sub(fixed_width);
            let skill_cap = (row.width / 3).max(16).min(skill_room);
            if raw_skill.width() > skill_cap && skill_cap >= 4 {
                sidebar::cut(&raw_skill, skill_cap)
            } else if raw_skill.width() <= skill_room {
                raw_skill
            } else {
                String::new()
            }
        }
        None => String::new(),
    };
    let prefix_width = fixed_width + skill_badge.width() + 2;
    let trailing_room = row.width.saturating_sub(prefix_width);
    let trailing = if trailing_room > 0 {
        format!("  {}", sidebar::cut(row.trailing.trim(), trailing_room))
    } else {
        String::new()
    };
    let text_fg = if row.done || !row.picked {
        moonlight::MUTE
    } else {
        moonlight::TEXT
    };
    let mut spans = vec![
        Span::styled(
            checkbox,
            moonlight::on(check_color, bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            row.loc,
            moonlight::on(if row.active { ACCENT } else { moonlight::BLUE }, bg).add_modifier(
                if row.active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                },
            ),
        ),
    ];
    if !skill_badge.is_empty() {
        spans.push(Span::styled(
            skill_badge,
            moonlight::on(moonlight::MUTE, bg),
        ));
    }
    for (badge, color) in row.outcome_badges {
        spans.push(Span::styled(badge, moonlight::on(color, bg)));
    }
    if !trailing.is_empty() {
        spans.push(Span::styled(trailing, moonlight::on(text_fg, bg)));
    }
    moonlight::selection_line(Line::from(spans), state, bg)
}

fn format_thread_reply_row(reply: &ThreadReply, active: bool, width: usize) -> Line<'static> {
    let (status_label, status_color) = match reply.status() {
        ThreadStatus::Addressed => (" [addressed]", moonlight::GREEN),
        ThreadStatus::Answered => (" [answered]", moonlight::CYAN),
        ThreadStatus::Ignored => (" [ignored]", moonlight::YELLOW),
        ThreadStatus::Open => (" [open]", moonlight::MUTE),
    };
    let mut outcome_badges = vec![(Cow::Borrowed(status_label), status_color)];
    if reply.is_posted() {
        outcome_badges.push((Cow::Borrowed(" [posted]"), moonlight::GREEN));
    }
    if reply.is_edited() {
        outcome_badges.push((Cow::Borrowed(" [edited]"), moonlight::CYAN));
    }
    format_selectable_header_row(SelectableHeaderRow {
        loc: format!(" {}  {}", reply.id(), reply.location_label()),
        skill_badge: None,
        outcome_badges,
        trailing: reply.reason().as_str(),
        done: reply.is_posted(),
        picked: reply.is_picked(),
        active,
        width,
    })
}

fn format_finding_header_row(finding: &ReviewFinding, active: bool, width: usize) -> Line<'static> {
    let mut outcome_badges = Vec::new();
    if let Some(sha) = finding.fixed_sha() {
        outcome_badges.push((
            Cow::Owned(format!(" [fixed in {}]", short_sha(sha))),
            moonlight::GREEN,
        ));
    }
    if let Some(reason) = finding.not_fixed_reason() {
        outcome_badges.push((
            Cow::Owned(format!(
                " [not fixed: {}]",
                sidebar::cut(reason.as_str(), 32)
            )),
            moonlight::YELLOW,
        ));
    }
    if finding.is_posted() {
        outcome_badges.push((Cow::Borrowed(" [posted]"), moonlight::GREEN));
    }
    if let Some(url) = finding.issue_url() {
        outcome_badges.push((
            Cow::Owned(format!(" [filed: {}]", url.issue_number())),
            moonlight::GREEN,
        ));
    }
    if finding.is_edited() {
        outcome_badges.push((Cow::Borrowed(" [edited]"), moonlight::CYAN));
    }
    format_selectable_header_row(SelectableHeaderRow {
        loc: format!(" {}  {}", finding.id(), finding.location_label()),
        skill_badge: Some(format!(" ({})", finding.skill())),
        outcome_badges,
        trailing: finding.summary().as_str(),
        done: finding.is_terminal(),
        picked: finding.is_picked(),
        active,
        width,
    })
}

#[must_use]
pub fn short_sha(oid: &GitOid) -> &str {
    let raw = oid.as_str();
    assert!(raw.is_ascii());
    &raw[..raw.len().min(7)]
}

#[must_use]
pub const fn tag_color(tag: FindingTag) -> Color {
    match tag {
        FindingTag::Comment | FindingTag::Fix => moonlight::GREEN,
        FindingTag::FollowUp => moonlight::YELLOW,
        FindingTag::Drop => moonlight::MUTE,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastReview {
    pub source: ReviewSource,
    pub pr: GitHubPullPage,
    pub head_sha: GitOid,
    pub mode: ReviewMode,
    pub summary: Option<String>,
    pub modified: SystemTime,
    pub counts: SavedReviewCounts,
    pub stage: ReviewStage,
}

impl PastReview {
    #[must_use]
    pub fn from_local(saved: SavedReview) -> PastReview {
        PastReview {
            source: ReviewSource::Local(saved.dir),
            pr: saved.pr,
            head_sha: saved.head_sha,
            mode: saved.mode,
            summary: saved.summary,
            modified: saved.modified,
            counts: saved.counts,
            stage: saved.stage,
        }
    }

    #[must_use]
    pub fn from_remote(on: Destination, saved: SavedReviewSummary) -> PastReview {
        PastReview {
            source: ReviewSource::remote(on, saved.pr.clone()),
            pr: saved.pr,
            head_sha: saved.head_sha,
            mode: saved.mode,
            summary: saved.summary,
            modified: saved.modified,
            counts: saved.counts,
            stage: saved.stage,
        }
    }

    #[must_use]
    pub fn machine(&self) -> Machine {
        self.source.machine()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PastReviewsOutcome {
    Continue,
    Close,
    Open(Box<PastReview>),
}

#[derive(Clone, Debug)]
pub struct PastReviewsPicker {
    token: Option<NonZeroU64>,
    current_pr: Option<GitHubPullPage>,
    loading: bool,
    reviews: Vec<PastReview>,
    cursor: usize,
    scroll: usize,
}

impl PastReviewsPicker {
    #[must_use]
    pub fn loading(token: NonZeroU64, current_pr: Option<GitHubPullPage>) -> Self {
        PastReviewsPicker {
            token: Some(token),
            current_pr,
            loading: true,
            reviews: Vec::new(),
            cursor: 0,
            scroll: 0,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn open(mut reviews: Vec<PastReview>, current_pr: Option<&GitHubPullPage>) -> Self {
        if let Some(pr) = current_pr {
            reviews.sort_by_key(|review| review.pr != *pr);
        }
        PastReviewsPicker {
            token: None,
            current_pr: current_pr.cloned(),
            loading: false,
            reviews,
            cursor: 0,
            scroll: 0,
        }
    }

    #[must_use]
    pub fn token(&self) -> Option<NonZeroU64> {
        self.token
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn loaded(&mut self, mut reviews: Vec<PastReview>) {
        if let Some(pr) = &self.current_pr {
            reviews.sort_by_key(|review| review.pr != *pr);
        }
        self.reviews = reviews;
        self.loading = false;
        self.cursor = 0;
        self.scroll = 0;
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> PastReviewsOutcome {
        let pane_key = PaneKey::of(key, shortcuts);
        if self.loading {
            return match pane_key {
                PaneKey::Bare(KeyCode::Esc) | PaneKey::Shortcut('q') => PastReviewsOutcome::Close,
                _ => PastReviewsOutcome::Continue,
            };
        }
        let len = self.reviews.len();
        if len > 0 {
            self.cursor = self.cursor.min(len - 1);
        } else {
            self.cursor = 0;
        }
        match pane_key {
            PaneKey::Bare(KeyCode::Esc) | PaneKey::Shortcut('q') => PastReviewsOutcome::Close,
            PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => {
                if len > 0 {
                    self.cursor = (self.cursor + 1).min(len - 1);
                }
                PastReviewsOutcome::Continue
            }
            PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => {
                self.cursor = self.cursor.saturating_sub(1);
                PastReviewsOutcome::Continue
            }
            PaneKey::Shortcut('g') | PaneKey::Bare(KeyCode::Home) => {
                self.cursor = 0;
                PastReviewsOutcome::Continue
            }
            PaneKey::Shortcut('G') | PaneKey::Bare(KeyCode::End) => {
                if len > 0 {
                    self.cursor = len - 1;
                }
                PastReviewsOutcome::Continue
            }
            PaneKey::Bare(KeyCode::Enter) => self
                .reviews
                .get(self.cursor)
                .cloned()
                .map_or(PastReviewsOutcome::Close, |saved| {
                    PastReviewsOutcome::Open(Box::new(saved))
                }),
            _ => PastReviewsOutcome::Continue,
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
    ) -> Option<crate::cursor::CursorPlacement> {
        let box_room = BoxRoom::of(area)?;
        let inner = box_room.inner();
        let room = box_room.room();
        if inner < 10 || room < 5 {
            return None;
        }
        let footer_hints: &[(Hint, &str)] = if self.loading || self.reviews.is_empty() {
            &[(Hint::Esc, "Close")]
        } else {
            &[(Hint::Enter, "Open"), (Hint::Esc, "Close")]
        };
        let footer = [Line::default(), menu::keys_line(inner, footer_hints)];
        let body_room = room - footer.len();
        let mut lines: Vec<Line<'static>> = Vec::new();
        if self.loading {
            lines.push(Line::styled(
                " Loading saved reviews…",
                Style::new().fg(moonlight::MUTE),
            ));
        } else if self.reviews.is_empty() {
            let columns = inner - 2;
            let mut message = wrap_box_text(
                "No saved reviews found yet. Run Space r l on a PR link to start one.",
                columns,
            );
            if message.len() > body_room {
                message = wrap_box_text("No saved reviews.", columns);
            }
            for wrapped in message {
                lines.push(Line::styled(
                    format!(" {wrapped}"),
                    Style::new().fg(moonlight::MUTE),
                ));
            }
        } else {
            self.cursor = self.cursor.min(self.reviews.len() - 1);
            if self.cursor < self.scroll {
                self.scroll = self.cursor;
            } else if self.cursor >= self.scroll + body_room {
                self.scroll = self.cursor + 1 - body_room;
            }
            let max_scroll = self.reviews.len().saturating_sub(body_room);
            self.scroll = self.scroll.min(max_scroll);
            for (idx, review) in self
                .reviews
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(body_room)
            {
                let active = idx == self.cursor;
                let selection = moonlight::SelectionState::focused_if(active);
                let pr_label = format!("{}{}", review.pr.repository(), review.pr.number());
                let sha = short_sha(&review.head_sha);
                let mode_tag = if review.mode.is_own_pr() { "own" } else { "pr" };
                let filed_stat = if review.counts.filed > 0 {
                    format!("/{}filed", review.counts.filed)
                } else {
                    String::new()
                };
                let stats = if review.mode.is_own_pr() {
                    format!(
                        "{}p/{}fix{filed_stat}/{}t",
                        review.counts.picked, review.counts.fixed, review.counts.total
                    )
                } else {
                    format!(
                        "{}p/{}post{filed_stat}/{}t",
                        review.counts.picked, review.counts.posted, review.counts.total
                    )
                };
                let head_part = format!("{pr_label} · {sha} · {mode_tag} · {stats}");
                let used = moonlight::SELECTION_GUTTER + head_part.width() + 2;
                let summary_room = inner.saturating_sub(used);
                let summary = review
                    .summary
                    .as_deref()
                    .and_then(|text| text.lines().next())
                    .map(sanitize_display)
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty())
                    .filter(|_| summary_room > 2)
                    .map(|text| format!("  {}", sidebar::cut(&text, summary_room)))
                    .unwrap_or_default();
                let mut spans = vec![Span::styled(
                    head_part,
                    Style::new()
                        .fg(if active { ACCENT } else { moonlight::BLUE })
                        .add_modifier(if active {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                )];
                if !summary.is_empty() {
                    spans.push(Span::styled(summary, Style::new().fg(moonlight::MUTE)));
                }
                lines.push(moonlight::selection_line(
                    Line::from(spans),
                    selection,
                    selection.box_ground(),
                ));
            }
        }
        assert!(lines.len() <= body_room);
        lines.extend(footer);
        let right = format!("{} saved", self.reviews.len());
        let box_area = box_room.draw(buffer, "Past reviews", &right, &lines);
        let content_area = crate::cursor::box_content(box_area);
        let active_row = if self.loading || self.reviews.is_empty() {
            0
        } else {
            self.cursor.saturating_sub(self.scroll)
        };
        crate::cursor::navigation_at(buffer, content_area, active_row)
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
        let cleaned_trimmed = cleaned.trim_end_matches(' ');
        if cleaned_trimmed.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_cols = 0usize;
        let line_start_len = out.len();
        for word in cleaned_trimmed.split_inclusive(' ') {
            let trimmed_word = word.trim_end_matches(' ');
            let trimmed_width = trimmed_word.width();
            let word_width = word.width();
            if trimmed_word.is_empty() {
                if current_cols > 0 && current_cols + word_width <= cols_max {
                    current.push_str(word);
                    current_cols += word_width;
                }
                continue;
            }
            if current_cols > 0 && current_cols + trimmed_width > cols_max {
                out.push(current.trim_end().to_owned());
                current.clear();
                current_cols = 0;
            }
            if current_cols + word_width <= cols_max {
                current.push_str(word);
                current_cols += word_width;
            } else if current_cols + trimmed_width <= cols_max {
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
        let remainder = current.trim_end();
        if !remainder.is_empty() || out.len() == line_start_len {
            out.push(remainder.to_owned());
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

    use lune_domain::reviews::{
        DiffSide, FINDINGS_FILE, FindingBody, FindingSkill, FindingSummary, LineRange, ReviewPath,
    };

    use super::*;

    fn sample_finding(body: &str) -> ReviewFinding {
        ReviewFinding::new(
            FindingId::parse("f1").unwrap(),
            FindingTag::Comment,
            FindingSkill::parse("thermo-nuclear-review").unwrap(),
            ReviewPath::parse("src/lib.rs").unwrap(),
            LineRange::single(NonZeroU32::new(10).unwrap()),
            DiffSide::Right,
            FindingSummary::parse("check bounds").unwrap(),
            Some(FindingBody::parse(body).unwrap()),
            false,
            FindingState::Pending { picked: true },
        )
        .unwrap()
    }

    #[test]
    fn wrap_box_text_does_not_emit_blank_line_for_exact_width_words() {
        assert_eq!(wrap_box_text("hello world", 5), vec!["hello", "world"]);
        assert_eq!(wrap_box_text("hello world", 6), vec!["hello", "world"]);
        assert_eq!(wrap_box_text("hello  ", 5), vec!["hello"]);
        assert_eq!(wrap_box_text("hello     world", 5), vec!["hello", "world"]);
        assert_eq!(wrap_box_text("abcdefg", 3), vec!["abc", "def", "g"]);
        assert_eq!(wrap_box_text("", 10), vec![""]);
        assert_eq!(wrap_box_text("abc", 0), Vec::<String>::new());
    }

    #[test]
    fn draft_editor_paste_bounds_large_control_input_and_sanitizes_cursor_glyph() {
        let finding = sample_finding("start");
        let mut editor = DraftEditor::edit(&finding, ReviewMode::OthersPr);
        assert!(editor.paste(" hi\x1bthere\r\nnext"));
        assert_eq!(editor.text.as_str(), "start hithere\nnext");

        let (lines, row, _) = wrap_editable_lines("a\x1bb", 1, 20);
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
        let report = ReviewReport::new(head.clone(), None, vec![sample_finding("draft")]).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Original summary.")).unwrap();

        std::fs::write(dir.path().join(FINDINGS_FILE), [0xff, 0xfe, 0xfd]).unwrap();
        assert!(matches!(
            load_review_dir(dir.path(), &head),
            LoadOutcome::Failed { .. }
        ));
    }

    #[test]
    fn finding_header_row_caps_long_multi_skill_label_so_badges_and_summary_stay_visible() {
        let finding = ReviewFinding::new(
            FindingId::parse("f1").unwrap(),
            FindingTag::Comment,
            FindingSkill::parse(
                "make-illegal-states-unrepresentable, thermo-nuclear-review, tigerstyle",
            )
            .unwrap(),
            ReviewPath::parse("src/lib.rs").unwrap(),
            LineRange::single(NonZeroU32::new(10).unwrap()),
            DiffSide::Right,
            FindingSummary::parse("check bounds").unwrap(),
            Some(FindingBody::parse("draft").unwrap()),
            true,
            FindingState::Pending { picked: true },
        )
        .unwrap();
        let line = format_finding_header_row(&finding, false, 100);
        let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(rendered.width() <= 100, "row overflowed width: {rendered}");
        assert!(rendered.contains("[edited]"), "{rendered}");
        assert!(rendered.contains("check bounds"), "{rendered}");
    }

    #[test]
    fn finding_header_row_omits_skill_and_summary_on_narrow_width() {
        let finding = sample_finding("draft");
        let line = format_finding_header_row(&finding, false, 20);
        let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!rendered.contains("thermo-nuclear-review"), "{rendered}");
        assert!(!rendered.contains("check bounds"), "{rendered}");
    }

    #[test]
    fn thread_reply_row_truncates_reason_and_renders_checkbox_states() {
        let head = GitOid::parse(&"c".repeat(40)).unwrap();
        let raw = format!(
            r#"{{
                "head_sha": "{head}",
                "next_step": "reply",
                "findings": [],
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/lib.rs","line":10,"status":"addressed","reason":"a very long explanation that must be truncated to fit within the pane width","body":"thanks","picked":true,"edited":true}},
                    {{"id":"r2","comment_id":102,"path":"src/lib.rs","line":20,"status":"open","reason":"still waiting on clarification","body":"please confirm","picked":false}},
                    {{"id":"r3","comment_id":103,"path":"src/lib.rs","line":30,"status":"answered","reason":"explained in commit","body":"done","posted_url":"https://github.com/acme/widget/pull/42#discussion_r103"}}
                ]
            }}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        let replies = report.thread_replies();

        let picked_line = format_thread_reply_row(&replies[0], false, 60);
        let picked_rendered: String = picked_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            picked_rendered.width() <= 60,
            "row overflowed width: {picked_rendered}"
        );
        assert!(picked_rendered.contains("[x]"), "{picked_rendered}");
        assert!(picked_rendered.contains("[addressed]"), "{picked_rendered}");
        assert!(picked_rendered.contains("[edited]"), "{picked_rendered}");
        assert!(
            !picked_rendered.contains("within the pane width"),
            "{picked_rendered}"
        );
        assert_eq!(
            picked_line.spans.last().unwrap().style,
            moonlight::on(moonlight::TEXT, moonlight::INK)
        );

        let narrow_line = format_thread_reply_row(&replies[0], false, 20);
        let narrow_rendered: String = narrow_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            !narrow_rendered.contains("a very long"),
            "{narrow_rendered}"
        );

        let unpicked_line = format_thread_reply_row(&replies[1], false, 100);
        let unpicked_rendered: String = unpicked_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(unpicked_rendered.contains("[ ]"), "{unpicked_rendered}");
        assert!(unpicked_rendered.contains("[open]"), "{unpicked_rendered}");
        assert_eq!(
            unpicked_line.spans.last().unwrap().style,
            moonlight::on(moonlight::MUTE, moonlight::INK)
        );

        let posted_line = format_thread_reply_row(&replies[2], true, 100);
        let posted_rendered: String = posted_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(posted_rendered.starts_with("▸ [✓]"), "{posted_rendered}");
        assert!(posted_rendered.contains("[answered]"), "{posted_rendered}");
        assert!(posted_rendered.contains("[posted]"), "{posted_rendered}");
        assert_eq!(
            posted_line.spans.last().unwrap().style,
            moonlight::on(moonlight::MUTE, moonlight::SELECTION_FOCUSED)
        );
    }

    #[test]
    fn wrapped_body_rows_caps_lines_indents_nine_spaces_and_preserves_style() {
        let mut body_rows = Vec::new();
        let body_style = moonlight::on(moonlight::TEXT, moonlight::INK);
        push_wrapped_body_rows(
            &mut body_rows,
            "line1\nline2\nline3\nline4\nline5\nline6",
            40,
            4,
            moonlight::INK,
            body_style,
        );
        assert_eq!(body_rows.len(), 4);
        for (idx, line) in body_rows.iter().enumerate() {
            assert_eq!(line.spans.len(), 2);
            assert_eq!(line.spans[0].content.as_ref(), "         ");
            assert_eq!(line.spans[0].style, Style::new().bg(moonlight::INK));
            assert_eq!(line.spans[1].content.as_ref(), format!("line{}", idx + 1));
            assert_eq!(line.spans[1].style, body_style);
        }

        let mut url_rows = Vec::new();
        let url_style = Style::new().fg(moonlight::GREEN).bg(moonlight::LIFTED);
        push_wrapped_body_rows(
            &mut url_rows,
            "Issue: https://github.com/acme/widget/issues/1234567890",
            25,
            2,
            moonlight::LIFTED,
            url_style,
        );
        assert_eq!(url_rows.len(), 2);
        for line in &url_rows {
            assert_eq!(line.spans.len(), 2);
            assert_eq!(line.spans[0].content.as_ref(), "         ");
            assert_eq!(line.spans[0].style, Style::new().bg(moonlight::LIFTED));
            assert_eq!(line.spans[1].style, url_style);
        }

        let mut narrow_rows = Vec::new();
        push_wrapped_body_rows(&mut narrow_rows, "abcd", 5, 4, moonlight::INK, body_style);
        assert_eq!(narrow_rows.len(), 4);
        assert_eq!(narrow_rows[0].spans[1].content.as_ref(), "a");
    }

    fn sync_from_disk(pane: &mut FindingsPane, target: FindingsSyncTarget, force: bool) -> bool {
        let outcome = match &target {
            FindingsSyncTarget::Available {
                source: ReviewSource::Local(dir),
                head_sha,
                ..
            } => Some(load_review_dir(dir, head_sha)),
            FindingsSyncTarget::Available {
                source: ReviewSource::Remote { .. },
                ..
            }
            | FindingsSyncTarget::Unavailable(_) => None,
        };
        pane.apply_sync(target, outcome, force)
    }

    fn key_and_apply_mutation(pane: &mut FindingsPane, key: &KeyEvent) -> FindingsAction {
        let action = pane.key(key, SingleKeyShortcuts::Enabled);
        if let FindingsAction::Mutate(ref mutation) = action {
            let outcome = execute_review_mutation(mutation, None);
            let (_, notice) = pane.apply_mutation_result(mutation, outcome);
            if let Some(msg) = notice {
                return FindingsAction::Notice(msg);
            }
        }
        action
    }

    #[test]
    fn findings_pane_own_pr_toggles_picks_renders_outcomes_and_emits_start_fix() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let fixed_sha = GitOid::parse(&"f".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds retry backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl","picked":true}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/lib.rs","line":9,"side":"RIGHT","summary":"tighten type","body":"use NonZeroU32","picked":false}},
                {{"id":"f3","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":12,"side":"RIGHT","summary":"already fixed","body":"done","fixed_sha":"{fixed_sha}"}},
                {{"id":"f4","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":16,"side":"RIGHT","summary":"retry me","body":"check zero","not_fixed_reason":"blocked on test","picked":false}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Adds retry backoff")).unwrap();

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: Some(head.clone()),
            },
            false,
        ));
        assert_eq!(
            pane.findings_context(),
            crate::review::ReviewFindingsContext::OnFinding
        );

        let area = Rect::new(0, 0, 100, 24);
        let mut buf = Buffer::empty(area);
        pane.draw(&mut buf, area, SingleKeyShortcuts::Enabled);
        let screen: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("own PR"), "{screen}");
        assert!(screen.contains("Fix 1 picked"), "{screen}");
        assert!(screen.contains("fixed in fffffff"), "{screen}");
        assert!(screen.contains("not fixed: blocked on test"), "{screen}");

        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('j')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('j')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert!(matches!(
            key_and_apply_mutation(&mut pane, &KeyEvent::from(KeyCode::Char('x'))),
            FindingsAction::Mutate(_)
        ));

        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('j')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert!(matches!(
            key_and_apply_mutation(&mut pane, &KeyEvent::from(KeyCode::Char('x'))),
            FindingsAction::Mutate(_)
        ));

        let act = pane.key(
            &KeyEvent::from(KeyCode::Char('a')),
            SingleKeyShortcuts::Enabled,
        );
        match act {
            FindingsAction::StartFix {
                pr: act_pr,
                reviewed_head,
                finding_ids,
            } => {
                assert_eq!(act_pr, pr);
                assert_eq!(reviewed_head, head);
                assert_eq!(finding_ids.len(), 3);
            }
            other => panic!("expected StartFix, got {other:?}"),
        }

        let jump = pane.key(&KeyEvent::from(KeyCode::Enter), SingleKeyShortcuts::Enabled);
        assert!(matches!(jump, FindingsAction::JumpToDiff { .. }));
    }

    #[test]
    fn hardware_cursor_follows_the_selected_finding() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds retry backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
                {{"id":"f2","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":9,"side":"RIGHT","summary":"tighten type","body":"use NonZeroU32"}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Adds retry backoff")).unwrap();
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr,
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: Some(head),
            },
            false,
        ));
        for (width, height) in [(100, 24), (100, 6)] {
            let area = Rect::new(0, 0, width, height);
            pane.key(
                &KeyEvent::from(KeyCode::Char('g')),
                SingleKeyShortcuts::Enabled,
            );
            for expected in ["cap shift", "tighten type"] {
                let mut buffer = Buffer::empty(area);
                let cursor = pane
                    .draw(&mut buffer, area, SingleKeyShortcuts::Enabled)
                    .expect("a finding is selected");
                let y = cursor.position.y;
                let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                assert!(row.contains(expected), "{expected}: {row}");
                pane.key(
                    &KeyEvent::from(KeyCode::Char('j')),
                    SingleKeyShortcuts::Enabled,
                );
            }
        }
    }

    #[test]
    fn findings_pane_others_pr_opens_draft_editor_for_undrafted_pick_and_emits_post() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"b".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"others-pr","summary":"Summary","findings":[
                {{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"please use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/lib.rs","line":9,"side":"RIGHT","summary":"tighten type","body":"consider NonZeroU32"}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head,
                worktree_head: None,
            },
            false,
        ));
        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('j')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('x')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert!(
            pane.is_capturing_keys(),
            "picking an undrafted follow-up on others' PR opens draft editor"
        );
        assert!(matches!(
            key_and_apply_mutation(
                &mut pane,
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
            ),
            FindingsAction::Mutate(_)
        ));
        assert!(!pane.is_capturing_keys());

        let act = pane.key(
            &KeyEvent::from(KeyCode::Char('a')),
            SingleKeyShortcuts::Enabled,
        );
        assert_eq!(act, FindingsAction::PostComments { pr });
    }

    #[test]
    fn past_reviews_picker_sorts_current_pr_first_and_picks_entry() {
        let pr_current = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let pr_other = GitHubPullPage::parse("https://github.com/acme/widget/pull/99").unwrap();
        let sha_a = GitOid::parse(&"1".repeat(40)).unwrap();
        let sha_b = GitOid::parse(&"2".repeat(40)).unwrap();

        let saved_other = PastReview::from_local(review_store::SavedReview {
            pr: pr_other.clone(),
            head_sha: sha_a,
            dir: PathBuf::from("/tmp/other"),
            mode: ReviewMode::OthersPr,
            summary: Some("Other PR".to_owned()),
            modified: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(200),
            counts: review_store::SavedReviewCounts {
                total: 2,
                picked: 1,
                fixed: 0,
                posted: 0,
                filed: 0,
            },
            stage: lune_domain::reviews::ReviewStage::Findings,
        });
        let saved_current = PastReview::from_local(review_store::SavedReview {
            pr: pr_current.clone(),
            head_sha: sha_b,
            dir: PathBuf::from("/tmp/current"),
            mode: ReviewMode::OwnPr,
            summary: Some("Current PR".to_owned()),
            modified: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100),
            counts: review_store::SavedReviewCounts {
                total: 3,
                picked: 2,
                fixed: 1,
                posted: 0,
                filed: 0,
            },
            stage: lune_domain::reviews::ReviewStage::Findings,
        });
        let mut picker =
            PastReviewsPicker::open(vec![saved_other, saved_current.clone()], Some(&pr_current));
        let outcome = picker.key(
            &KeyEvent::from(KeyCode::Enter),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(outcome, PastReviewsOutcome::Open(Box::new(saved_current)));
    }

    #[test]
    fn findings_pane_sync_preserves_open_editor_and_hints_use_space_r_h() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"original"}}]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, None).unwrap();

        let target = FindingsSyncTarget::Available {
            pr: pr.clone(),
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head.clone()),
        };
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, target.clone(), false));
        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('e')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert!(pane.is_capturing_keys());
        assert!(
            !sync_from_disk(&mut pane, target, true),
            "forced sync must not discard an active draft editor"
        );
        assert!(pane.is_capturing_keys());

        for reason in [
            FindingsUnavailableReason::Loading,
            FindingsUnavailableReason::NoReviewYet,
            FindingsUnavailableReason::PrUnknown,
            FindingsUnavailableReason::HeadMoved {
                reviewed_head: head.clone(),
                diff_head: GitOid::parse(&"b".repeat(40)).unwrap(),
            },
            FindingsUnavailableReason::Unreachable {
                machine: "box".to_owned(),
            },
            FindingsUnavailableReason::DaemonTooOld {
                machine: "box".to_owned(),
            },
            FindingsUnavailableReason::Failed("boom".to_owned()),
        ] {
            let (title, body) = reason.pane_lines(SingleKeyShortcuts::Enabled);
            assert_eq!(lune_protocol::copy::has_banned_term(title), None, "{title}");
            assert_eq!(lune_protocol::copy::has_banned_term(&body), None, "{body}");
            assert!(!body.contains("Open the PR on the machine"), "{body}");
            assert!(!body.contains("Space r p"), "{body}");
            assert!(!body.contains("Space r r"), "{body}");
            if let Some(banner) = reason.diff_banner() {
                assert_eq!(
                    lune_protocol::copy::has_banned_term(&banner),
                    None,
                    "{banner}"
                );
                assert!(!banner.contains("Space r p"), "{banner}");
                assert!(!banner.contains("Space r r"), "{banner}");
            }
        }
        for reason in [
            FindingsUnavailableReason::NoReviewYet,
            FindingsUnavailableReason::PrUnknown,
            FindingsUnavailableReason::HeadMoved {
                reviewed_head: head.clone(),
                diff_head: GitOid::parse(&"b".repeat(40)).unwrap(),
            },
            FindingsUnavailableReason::Failed("boom".to_owned()),
        ] {
            let (_, body) = reason.pane_lines(SingleKeyShortcuts::Enabled);
            assert!(body.contains("Space r h"), "{body}");
        }

        let mut picker = PastReviewsPicker::open(
            vec![PastReview::from_local(review_store::SavedReview {
                pr,
                head_sha: head,
                dir: dir.path().to_path_buf(),
                mode: ReviewMode::OwnPr,
                summary: Some("clean \x1b[31mred\x1b[0m text".to_owned()),
                modified: std::time::SystemTime::UNIX_EPOCH,
                counts: review_store::SavedReviewCounts {
                    total: 2,
                    picked: 1,
                    fixed: 0,
                    posted: 0,
                    filed: 1,
                },
                stage: lune_domain::reviews::ReviewStage::Findings,
            })],
            None,
        );
        let area = Rect::new(0, 0, 100, 12);
        let mut buf = Buffer::empty(area);
        picker.draw(&mut buf, area);
        let picker_text = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(picker_text.contains("1p/0fix/1filed/2t"), "{picker_text}");
        let screen: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !screen.contains('\x1b'),
            "escape sequence leaked:\n{screen}"
        );
    }

    #[test]
    fn findings_pane_renders_edits_and_acts_on_thread_replies_and_draft_ack() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/cashubtc/cdk/pull/2736").unwrap();
        let head = GitOid::parse(&"b".repeat(40)).unwrap();
        let raw = format!(
            r#"{{
                "head_sha": "{head}",
                "next_step": "reply",
                "findings": [],
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/a.rs","line":10,"status":"addressed","reason":"fixed","body":"ty"}},
                    {{"id":"r2","comment_id":102,"path":"src/b.rs","line":20,"status":"open","reason":"missing check","body":"still missing?"}}
                ]
            }}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, None).unwrap();

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: Some(head.clone()),
            },
            false,
        ));
        assert_eq!(pane.tab_label(), "findings (2)");
        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('a')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::PostComments { pr: pr.clone() }
        );
        assert!(matches!(
            key_and_apply_mutation(&mut pane, &KeyEvent::from(KeyCode::Char('x'))),
            FindingsAction::Mutate(_)
        ));
        assert_eq!(pane.tab_label(), "findings (1)");

        let ack_dir = tempfile::tempdir().unwrap();
        let ack_report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{head}","next_step":"ack","findings":[],"draft_ack":{{"kind":"ack","note":"tested locally"}}}}"#
        ))
        .unwrap();
        review_store::save_review_dir(ack_dir.path(), &ack_report, None).unwrap();

        let mut ack_pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut ack_pane,
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(ack_dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: Some(head),
            },
            false,
        ));
        assert_eq!(ack_pane.tab_label(), "findings (ACK)");
        assert!(matches!(
            key_and_apply_mutation(&mut ack_pane, &KeyEvent::from(KeyCode::Char('t'))),
            FindingsAction::Mutate(_)
        ));
        assert_eq!(
            ack_pane.key(
                &KeyEvent::from(KeyCode::Char('a')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::AckPull { pr }
        );
    }

    #[test]
    fn findings_pane_files_followup_shows_filed_url_and_blocks_duplicate_or_wrong_tag() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"d".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Summary","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":9,"side":"RIGHT","summary":"add jitter","body":"use bounded jitter"}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let target = FindingsSyncTarget::Available {
            pr: pr.clone(),
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head.clone()),
        };
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, target.clone(), false));

        let draw_text = |pane: &mut FindingsPane| {
            let area = Rect::new(0, 0, 110, 24);
            let mut buf = Buffer::empty(area);
            pane.draw(&mut buf, area, SingleKeyShortcuts::Enabled);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let before = draw_text(&mut pane);
        assert!(!before.contains("File issue"), "{before}");

        let wrong_tag = pane.key(
            &KeyEvent::from(KeyCode::Char('f')),
            SingleKeyShortcuts::Enabled,
        );
        assert!(
            matches!(wrong_tag, FindingsAction::Notice(ref msg) if msg.contains("follow-up")),
            "pressing f on a fix finding should explain why: {wrong_tag:?}"
        );

        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('j')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        let on_followup = draw_text(&mut pane);
        assert!(on_followup.contains("File issue"), "{on_followup}");
        let action = pane.key(
            &KeyEvent::from(KeyCode::Char('f')),
            SingleKeyShortcuts::Enabled,
        );
        match action {
            FindingsAction::FileFollowUp {
                pr: act_pr,
                source,
                head_sha,
                finding,
            } => {
                assert_eq!(act_pr, pr);
                assert_eq!(source, ReviewSource::Local(dir.path().to_path_buf()));
                assert_eq!(head_sha, head);
                assert_eq!(finding.id().as_str(), "f2");
            }
            other => panic!("expected FileFollowUp, got {other:?}"),
        }

        let f2 = FindingId::parse("f2").unwrap();
        let issue_url =
            lune_domain::reviews::IssueLink::parse("https://github.com/acme/widget/issues/360")
                .unwrap();
        review_store::record_finding_issue(dir.path(), &head, &f2, issue_url).unwrap();
        assert!(sync_from_disk(&mut pane, target, true));

        let after = draw_text(&mut pane);
        assert!(after.contains("[filed: #360]"), "{after}");
        assert!(
            after.contains("Issue: https://github.com/acme/widget/issues/360"),
            "{after}"
        );
        assert!(after.contains("1 filed"), "{after}");

        let duplicate = pane.key(
            &KeyEvent::from(KeyCode::Char('f')),
            SingleKeyShortcuts::Enabled,
        );
        assert!(
            matches!(duplicate, FindingsAction::Notice(ref msg) if msg.contains("already filed") && msg.contains("#360")),
            "pressing f on an already-filed finding must refuse: {duplicate:?}"
        );
        let pick_filed = pane.key(
            &KeyEvent::from(KeyCode::Char('x')),
            SingleKeyShortcuts::Enabled,
        );
        assert!(
            matches!(pick_filed, FindingsAction::Notice(ref msg) if msg.contains("already filed")),
            "{pick_filed:?}"
        );
        let edit_filed = pane.key(
            &KeyEvent::from(KeyCode::Char('e')),
            SingleKeyShortcuts::Enabled,
        );
        assert!(
            matches!(edit_filed, FindingsAction::Notice(ref msg) if msg.contains("already filed")),
            "{edit_filed:?}"
        );
    }

    #[test]
    fn loaded_findings_pane_keeps_readable_contrast_in_every_theme() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").expect("pr");
        let head = GitOid::parse(&"e".repeat(40)).expect("oid");
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Summary","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).expect("report");
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).expect("save");
        let target = FindingsSyncTarget::Available {
            pr,
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head),
        };
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, target, false));
        let area = Rect::new(0, 0, 110, 24);
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, SingleKeyShortcuts::Enabled);
        moonlight::assert_buffer_contrast(&buffer, "review_findings loaded pane");
        moonlight::Look::Colourless.recolour(&mut buffer);
        for text in ["cap shift", "use checked_shl"] {
            let row = (0..area.height)
                .find(|y| {
                    let line: String = (0..area.width).map(|x| buffer[(x, *y)].symbol()).collect();
                    line.contains(text)
                })
                .expect(text);
            assert!(
                buffer[(0, row)].modifier.contains(Modifier::REVERSED),
                "{text} is on the selected finding"
            );
        }
    }

    #[test]
    fn comment_dialog_browse_supports_delete_keys_undo_and_omits_raw_note_ids() {
        use lune_diff::patch::FilePath;
        use lune_diff::viewer::{CommentSide, ExcerptText, LineRange};

        let mut comments = CommentBuffer::new();
        for (line, body) in [(10, "first note"), (20, "second note"), (30, "third note")] {
            let anchor = CommentAnchor::new(
                FilePath::parse("src/lib.rs").unwrap(),
                LineRange::single(line),
                CommentSide::Right,
                ExcerptText::new(format!("let x = {line};")).unwrap(),
            );
            comments.add(anchor, body).unwrap();
        }

        let mut dialog = CommentDialog::browse(&comments).unwrap();
        let area = Rect::new(0, 0, 80, 12);
        let mut buffer = Buffer::empty(area);
        dialog.draw(&mut buffer, area, luned::keys::SingleKeyShortcuts::Enabled);
        let screen: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("src/lib.rs:10 · first note"), "{screen}");
        assert!(
            !screen.contains("C1"),
            "raw note id must not appear:\n{screen}"
        );
        assert!(
            !screen.contains("C2"),
            "raw note id must not appear:\n{screen}"
        );

        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Char('d')),
                &mut comments,
                true,
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            CommentOutcome::Deleted
        ));
        assert_eq!(comments.len(), 2);

        let mut dialog = CommentDialog::browse(&comments).unwrap();
        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Backspace),
                &mut comments,
                true,
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            CommentOutcome::Deleted
        ));
        assert_eq!(comments.len(), 1);

        let mut dialog = CommentDialog::browse(&comments).unwrap();
        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Char('u')),
                &mut comments,
                true,
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            CommentOutcome::Restored
        ));
        assert_eq!(comments.len(), 2);
        assert!(
            matches!(dialog, CommentDialog::Browse { cursor: 0, .. }),
            "the cursor lands on the restored comment"
        );
        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Delete),
                &mut comments,
                true,
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            CommentOutcome::Deleted
        ));
        assert_eq!(comments.len(), 1);
    }

    #[test]
    fn findings_pane_respects_single_key_shortcuts_modes_and_preserves_editor_typing() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds retry backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl","picked":true}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/lib.rs","line":9,"side":"RIGHT","summary":"tighten type","body":"use NonZeroU32","picked":false}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Adds retry backoff")).unwrap();

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr,
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: Some(head),
            },
            false,
        ));

        for ch in ['j', 'k', 'g', 'G', 'x', 't', 'e', 'i', 'a', 'f'] {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            let ev = KeyEvent::new(KeyCode::Char(ch), mods);
            assert!(
                matches!(
                    pane.key(&ev, SingleKeyShortcuts::Disabled),
                    FindingsAction::None
                ),
                "bare/shifted {ch} suppressed in Disabled mode"
            );
            assert!(
                matches!(pane.key(&ev, SingleKeyShortcuts::Alt), FindingsAction::None),
                "bare/shifted {ch} suppressed in Alt mode"
            );
        }

        assert!(matches!(
            pane.key(&KeyEvent::from(KeyCode::Down), SingleKeyShortcuts::Disabled),
            FindingsAction::Redraw
        ));
        assert!(matches!(
            pane.key(
                &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt
            ),
            FindingsAction::FileFollowUp { .. }
        ));
        assert!(matches!(
            pane.key(
                &KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt
            ),
            FindingsAction::Redraw
        ));
        assert!(pane.is_capturing_keys(), "Alt+e opens draft editor");
        assert!(matches!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('a')),
                SingleKeyShortcuts::Disabled
            ),
            FindingsAction::Redraw
        ));
        assert!(matches!(
            pane.key(&KeyEvent::from(KeyCode::Esc), SingleKeyShortcuts::Disabled),
            FindingsAction::Redraw
        ));
        assert!(pane.is_capturing_keys());
        assert!(matches!(
            pane.key(&KeyEvent::from(KeyCode::Esc), SingleKeyShortcuts::Disabled),
            FindingsAction::Redraw
        ));
        assert!(!pane.is_capturing_keys());
        assert!(matches!(
            pane.key(
                &KeyEvent::from(KeyCode::Enter),
                SingleKeyShortcuts::Disabled
            ),
            FindingsAction::JumpToDiff { .. }
        ));
        assert!(matches!(
            pane.key(
                &KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt
            ),
            FindingsAction::StartFix { .. }
        ));
    }

    #[test]
    fn set_unavailable_preserves_open_draft_editor() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Summary","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl","picked":true}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr,
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head,
                worktree_head: None,
            },
            false,
        ));
        pane.key(
            &KeyEvent::from(KeyCode::Char('e')),
            SingleKeyShortcuts::Enabled,
        );
        assert!(pane.is_capturing_keys());
        assert!(pane.paste(" unsaved draft"));

        assert!(
            !pane.set_unavailable(FindingsUnavailableReason::Unreachable {
                machine: "far".to_owned(),
            }),
            "transient disconnect must not overwrite an active draft editor"
        );
        assert!(pane.is_capturing_keys());
    }

    #[test]
    fn a_sync_that_answers_late_keeps_an_open_draft() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let save = |name: &str, head: &GitOid| {
            let raw = format!(
                r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Summary","findings":[
                    {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}}
                ]}}"#
            );
            let review = dir.path().join(name);
            let report = ReviewReport::parse(&raw).unwrap();
            review_store::save_review_dir(&review, &report, Some("Summary")).unwrap();
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(review),
                head_sha: head.clone(),
                worktree_head: None,
            }
        };
        let reviewed = save("reviewed", &GitOid::parse(&"a".repeat(40)).unwrap());
        let newer = save("newer", &GitOid::parse(&"b".repeat(40)).unwrap());

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, reviewed, false));
        let _ = pane.key(
            &KeyEvent::from(KeyCode::Char('e')),
            SingleKeyShortcuts::Enabled,
        );
        assert!(pane.paste(" unsaved draft"));

        let unreachable = FindingsUnavailableReason::Unreachable {
            machine: "far".to_owned(),
        };
        assert!(!pane.apply_sync(FindingsSyncTarget::Unavailable(unreachable), None, true));
        assert!(pane.is_capturing_keys(), "an unreachable machine");

        let failed = LoadOutcome::Failed {
            error: "boom".to_owned(),
        };
        assert!(!pane.apply_sync(newer.clone(), Some(failed), true));
        assert!(pane.is_capturing_keys(), "a review that cannot be read");

        assert!(!sync_from_disk(&mut pane, newer, true));
        assert!(pane.is_capturing_keys(), "a newer review");
    }

    #[test]
    fn findings_pane_reload_shortcut_and_command_work_across_states_and_respect_editor() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Summary","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}}
            ]}}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let bare_r = KeyEvent::from(KeyCode::Char('r'));
        let alt_r = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::ALT);

        for reason in [
            FindingsUnavailableReason::Unreachable {
                machine: "far".to_owned(),
            },
            FindingsUnavailableReason::Failed("boom".to_owned()),
            FindingsUnavailableReason::DaemonTooOld {
                machine: "far".to_owned(),
            },
        ] {
            let mut pane = FindingsPane::empty();
            let _ = pane.set_unavailable(reason);
            assert_eq!(
                pane.key(&bare_r, SingleKeyShortcuts::Enabled),
                FindingsAction::Reload
            );
            assert_eq!(
                pane.key(&alt_r, SingleKeyShortcuts::Alt),
                FindingsAction::Reload
            );
            assert_eq!(
                pane.key(&bare_r, SingleKeyShortcuts::Alt),
                FindingsAction::None
            );
            assert_eq!(
                pane.key(&bare_r, SingleKeyShortcuts::Disabled),
                FindingsAction::None
            );
            assert_eq!(
                pane.run_command(
                    crate::review::ReviewCommand::ReloadFindings,
                    SingleKeyShortcuts::Disabled
                ),
                FindingsAction::Reload
            );
        }

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr,
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head,
                worktree_head: None,
            },
            false,
        ));
        assert_eq!(
            pane.key(&bare_r, SingleKeyShortcuts::Enabled),
            FindingsAction::Reload
        );
        assert_eq!(
            pane.key(&alt_r, SingleKeyShortcuts::Alt),
            FindingsAction::Reload
        );
        assert_eq!(
            pane.key(&bare_r, SingleKeyShortcuts::Disabled),
            FindingsAction::None
        );
        assert_eq!(
            pane.run_command(
                crate::review::ReviewCommand::ReloadFindings,
                SingleKeyShortcuts::Disabled
            ),
            FindingsAction::Reload
        );

        assert_eq!(
            pane.key(
                &KeyEvent::from(KeyCode::Char('e')),
                SingleKeyShortcuts::Enabled
            ),
            FindingsAction::Redraw
        );
        assert!(pane.is_capturing_keys());
        assert_eq!(
            pane.key(&bare_r, SingleKeyShortcuts::Enabled),
            FindingsAction::Redraw
        );
        assert_eq!(
            pane.key(&alt_r, SingleKeyShortcuts::Alt),
            FindingsAction::Redraw
        );
        assert_eq!(
            pane.run_command(
                crate::review::ReviewCommand::ReloadFindings,
                SingleKeyShortcuts::Disabled
            ),
            FindingsAction::None
        );
    }

    #[test]
    fn draw_unavailable_pane_renders_retry_hints_respecting_single_key_shortcuts() {
        let area = Rect::new(0, 0, 100, 10);
        let render_text = |pane: &mut FindingsPane, shortcuts: SingleKeyShortcuts| -> String {
            let mut buf = Buffer::empty(area);
            let _ = pane.draw(&mut buf, area, shortcuts);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        for reason in [
            FindingsUnavailableReason::Unreachable {
                machine: "far".to_owned(),
            },
            FindingsUnavailableReason::Failed("boom".to_owned()),
            FindingsUnavailableReason::DaemonTooOld {
                machine: "far".to_owned(),
            },
        ] {
            let mut pane = FindingsPane::empty();
            let _ = pane.set_unavailable(reason);

            let enabled_text = render_text(&mut pane, SingleKeyShortcuts::Enabled);
            assert!(
                enabled_text.to_lowercase().contains("press r to retry"),
                "Enabled mode must show r retry hint:\n{enabled_text}"
            );
            assert!(
                enabled_text.contains("Retry"),
                "Enabled mode must render footer retry hint:\n{enabled_text}"
            );

            let alt_text = render_text(&mut pane, SingleKeyShortcuts::Alt);
            assert!(
                alt_text.to_lowercase().contains("press alt r to retry"),
                "Alt mode must show Alt R retry hint:\n{alt_text}"
            );

            let disabled_text = render_text(&mut pane, SingleKeyShortcuts::Disabled);
            assert!(
                disabled_text
                    .to_lowercase()
                    .contains("press space r r to retry"),
                "Disabled mode must direct users to Space r r:\n{disabled_text}"
            );
            assert!(
                !disabled_text.to_lowercase().contains("press r to retry"),
                "Disabled mode must omit bare r hint:\n{disabled_text}"
            );
            assert!(
                !disabled_text.contains("<r>"),
                "Disabled mode must omit bare r footer hint:\n{disabled_text}"
            );
        }
    }

    #[test]
    fn comment_dialog_and_past_reviews_picker_respect_single_key_shortcuts() {
        use lune_diff::patch::FilePath;
        use lune_diff::viewer::{CommentSide, ExcerptText, LineRange};

        let mut comments = CommentBuffer::new();
        for (line, body) in [(10, "first"), (20, "second")] {
            let anchor = CommentAnchor::new(
                FilePath::parse("src/lib.rs").unwrap(),
                LineRange::single(line),
                CommentSide::Right,
                ExcerptText::new(format!("let x = {line};")).unwrap(),
            );
            comments.add(anchor, body).unwrap();
        }

        let mut dialog = CommentDialog::browse(&comments).unwrap();
        for ch in ['q', 'j', 'k', 'i', 'd', 'u'] {
            assert!(
                matches!(
                    dialog.key(
                        &KeyEvent::from(KeyCode::Char(ch)),
                        &mut comments,
                        true,
                        SingleKeyShortcuts::Disabled,
                    ),
                    CommentOutcome::Continue
                ),
                "bare {ch} ignored in Disabled mode"
            );
        }
        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Delete),
                &mut comments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            CommentOutcome::Deleted
        ));
        assert_eq!(comments.len(), 1);
        dialog = CommentDialog::browse(&comments).unwrap();

        let area = Rect::new(0, 0, 80, 14);
        let mut buf = Buffer::empty(area);
        let _ = dialog.draw(&mut buf, area, SingleKeyShortcuts::Disabled);
        let disabled_text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(disabled_text.contains("<Del>"), "{disabled_text}");
        assert!(disabled_text.contains("<Ctrl u>"), "{disabled_text}");

        assert!(matches!(
            dialog.key(
                &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                &mut comments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            CommentOutcome::Restored
        ));
        assert_eq!(comments.len(), 2);

        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Enter),
                &mut comments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            CommentOutcome::Continue
        ));
        assert!(matches!(
            dialog.key(
                &KeyEvent::from(KeyCode::Char('q')),
                &mut comments,
                true,
                SingleKeyShortcuts::Disabled,
            ),
            CommentOutcome::Continue
        ));

        let mut picker = PastReviewsPicker::loading(NonZeroU64::new(1).unwrap(), None);
        for ch in ['q', 'j', 'k', 'g', 'G'] {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            assert!(matches!(
                picker.key(
                    &KeyEvent::new(KeyCode::Char(ch), mods),
                    SingleKeyShortcuts::Disabled
                ),
                PastReviewsOutcome::Continue
            ));
        }
        assert!(matches!(
            picker.key(
                &KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT),
                SingleKeyShortcuts::Alt,
            ),
            PastReviewsOutcome::Close
        ));
        assert!(matches!(
            picker.key(&KeyEvent::from(KeyCode::Esc), SingleKeyShortcuts::Disabled),
            PastReviewsOutcome::Close
        ));
    }

    #[test]
    fn mutability_guards_emit_exact_notices_for_toggle_and_edit() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let fixed_sha = GitOid::parse(&"f".repeat(40)).unwrap();
        let raw = format!(
            r#"{{
                "head_sha": "{head}",
                "mode": "others-pr",
                "summary": "Summary",
                "draft_ack": {{
                    "kind": "ack",
                    "note": "looks good",
                    "posted_url": "https://github.com/acme/widget/pull/42#pullrequestreview-1"
                }},
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/lib.rs","line":10,"status":"addressed","reason":"fixed","body":"ty","posted_url":"https://github.com/acme/widget/pull/42#discussion_r101"}}
                ],
                "findings": [
                    {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"posted","body":"body","posted_url":"https://github.com/acme/widget/pull/42#discussion_r201"}}
                ]
            }}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut pane,
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: None,
            },
            false,
        ));

        let key_x = KeyEvent::from(KeyCode::Char('x'));
        let key_t = KeyEvent::from(KeyCode::Char('t'));
        let key_e = KeyEvent::from(KeyCode::Char('e'));
        let key_i = KeyEvent::from(KeyCode::Char('i'));
        let key_j = KeyEvent::from(KeyCode::Char('j'));

        assert_eq!(
            pane.key(&key_x, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("drafted ACK is already posted to GitHub".to_owned())
        );
        assert_eq!(
            pane.key(&key_t, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("drafted ACK is already posted to GitHub".to_owned())
        );
        assert_eq!(
            pane.key(&key_e, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("drafted ACK is already posted and cannot be edited".to_owned())
        );
        assert_eq!(
            pane.key(&key_i, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("drafted ACK is already posted and cannot be edited".to_owned())
        );

        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        assert_eq!(
            pane.key(&key_x, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("reply r1 is already posted to GitHub".to_owned())
        );
        assert_eq!(
            pane.key(&key_t, SingleKeyShortcuts::Enabled),
            FindingsAction::None
        );
        assert_eq!(
            pane.key(&key_e, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("reply r1 is already posted and cannot be edited".to_owned())
        );

        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        assert_eq!(
            pane.key(&key_x, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("finding f1 is already posted to GitHub".to_owned())
        );
        assert_eq!(
            pane.key(&key_e, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("finding f1 is already posted and cannot be edited".to_owned())
        );

        let own_dir = tempfile::tempdir().unwrap();
        let own_raw = format!(
            r#"{{
                "head_sha": "{head}",
                "mode": "own-pr",
                "summary": "Summary",
                "findings": [
                    {{"id":"f2","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":8,"side":"RIGHT","summary":"fixed","body":"body","fixed_sha":"{fixed_sha}"}},
                    {{"id":"f3","tag":"follow-up","skill":"thermo-nuclear","path":"src/lib.rs","line":12,"side":"RIGHT","summary":"filed","body":"body","issue_url":"https://github.com/acme/widget/issues/360"}}
                ]
            }}"#
        );
        let own_report = ReviewReport::parse(&own_raw).unwrap();
        review_store::save_review_dir(own_dir.path(), &own_report, Some("Summary")).unwrap();

        let mut own_pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut own_pane,
            FindingsSyncTarget::Available {
                pr: pr.clone(),
                source: ReviewSource::Local(own_dir.path().to_path_buf()),
                head_sha: head.clone(),
                worktree_head: None,
            },
            false,
        ));
        assert_eq!(
            own_pane.key(&key_x, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("finding f2 is already fixed".to_owned())
        );
        assert_eq!(
            own_pane.key(&key_e, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("finding f2 is already fixed and cannot be edited".to_owned())
        );

        let _ = own_pane.key(&key_j, SingleKeyShortcuts::Enabled);
        assert_eq!(
            own_pane.key(&key_x, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice("finding f3 is already filed as #360".to_owned())
        );
        assert_eq!(
            own_pane.key(&key_e, SingleKeyShortcuts::Enabled),
            FindingsAction::Notice(
                "finding f3 is already filed as #360 and cannot be edited".to_owned()
            )
        );

        let unposted_dir = tempfile::tempdir().unwrap();
        let unposted_report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{head}","next_step":"ack","findings":[],"draft_ack":{{"kind":"ack","note":"tested"}}}}"#
        ))
        .unwrap();
        review_store::save_review_dir(unposted_dir.path(), &unposted_report, None).unwrap();

        let mut unposted_pane = FindingsPane::empty();
        assert!(sync_from_disk(
            &mut unposted_pane,
            FindingsSyncTarget::Available {
                pr,
                source: ReviewSource::Local(unposted_dir.path().to_path_buf()),
                head_sha: head,
                worktree_head: None,
            },
            false,
        ));
        assert!(matches!(
            unposted_pane.key(&key_x, SingleKeyShortcuts::Enabled),
            FindingsAction::Mutate(m) if matches!(m.op, ReviewMutationOp::ToggleDraftAckKind)
                && m.error_kind == ReviewMutationErrorKind::AckKind
                && m.recovery_editor.is_none()
        ));
        assert!(matches!(
            unposted_pane.key(&key_t, SingleKeyShortcuts::Enabled),
            FindingsAction::Mutate(m) if matches!(m.op, ReviewMutationOp::ToggleDraftAckKind)
                && m.error_kind == ReviewMutationErrorKind::AckKind
                && m.recovery_editor.is_none()
        ));
    }

    #[test]
    fn unavailable_transitions_report_changes_and_preserve_apply_pinned_semantics() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let source = ReviewSource::Local(PathBuf::from("/tmp/nonexistent-review"));

        let mut pane = FindingsPane::empty();
        assert!(!pane.set_unavailable(FindingsUnavailableReason::NoReviewYet));
        assert!(pane.set_unavailable(FindingsUnavailableReason::Loading));
        assert!(!pane.set_unavailable(FindingsUnavailableReason::Loading));

        assert!(!pane.set_loading_for_pin());
        assert!(pane.apply_pinned_unavailable(FindingsUnavailableReason::Failed("err".to_owned())));
        assert!(
            !pane.apply_pinned_unavailable(FindingsUnavailableReason::Failed("err".to_owned()))
        );
        assert!(pane.set_loading_for_pin());

        let target = FindingsSyncTarget::Available {
            pr: pr.clone(),
            source: source.clone(),
            head_sha: head.clone(),
            worktree_head: None,
        };
        assert!(pane.apply_sync(target.clone(), Some(LoadOutcome::Absent), false));
        assert!(!pane.apply_sync(target.clone(), Some(LoadOutcome::Absent), false));
        assert!(pane.apply_sync(
            target.clone(),
            Some(LoadOutcome::Failed {
                error: "boom".to_owned(),
            }),
            false,
        ));
        assert!(!pane.apply_sync(
            target,
            Some(LoadOutcome::Failed {
                error: "boom".to_owned(),
            }),
            false,
        ));

        assert!(pane.apply_pinned(
            pr.clone(),
            None,
            LoadOutcome::Failed {
                error: "boom".to_owned(),
            },
        ));
        assert!(pane.apply_pinned(pr.clone(), None, LoadOutcome::Absent));
        assert!(pane.apply_pinned(pr.clone(), None, LoadOutcome::Absent));

        let report =
            ReviewReport::parse(&format!(r#"{{"head_sha":"{head}","findings":[]}}"#)).unwrap();
        let loaded = LoadedFindings {
            source,
            report,
            pr_summary: None,
        };
        assert!(pane.apply_pinned(pr, None, LoadOutcome::Loaded(Box::new(loaded))));
        assert!(!pane.set_unavailable(FindingsUnavailableReason::NoReviewYet));
        assert!(pane.set_loading_for_pin());
    }

    #[test]
    fn cursor_clamps_across_refresh_sync_mutation_and_external_update() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"c".repeat(40)).unwrap();
        let source = ReviewSource::Local(PathBuf::from("/tmp/cursor-clamp-review"));
        let make_report = |count: usize| {
            let findings: Vec<String> = (1..=count)
                .map(|i| {
                    format!(
                        r#"{{"id":"f{i}","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":{i},"side":"RIGHT","summary":"s{i}","body":"b{i}"}}"#
                    )
                })
                .collect();
            ReviewReport::parse(&format!(
                r#"{{"head_sha":"{head}","mode":"own-pr","findings":[{}]}}"#,
                findings.join(",")
            ))
            .unwrap()
        };
        let make_loaded = |count: usize| LoadedFindings {
            source: source.clone(),
            report: make_report(count),
            pr_summary: None,
        };
        let cursor_of = |pane: &FindingsPane| match &pane.state {
            FindingsPaneState::Loaded(view) => view.cursor,
            FindingsPaneState::Unavailable(_) => panic!("expected loaded pane"),
        };

        let mut pane = FindingsPane::empty();
        assert!(pane.apply_pinned(
            pr.clone(),
            None,
            LoadOutcome::Loaded(Box::new(make_loaded(3))),
        ));
        let key_j = KeyEvent::from(KeyCode::Char('j'));
        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        assert_eq!(cursor_of(&pane), 2);

        assert!(pane.apply_pinned_refresh(
            &source,
            &head,
            None,
            LoadOutcome::Loaded(Box::new(make_loaded(2))),
        ));
        assert_eq!(cursor_of(&pane), 1);

        assert!(pane.apply_sync(
            FindingsSyncTarget::Available {
                pr,
                source: source.clone(),
                head_sha: head.clone(),
                worktree_head: None,
            },
            Some(LoadOutcome::Loaded(Box::new(make_loaded(1)))),
            true,
        ));
        assert_eq!(cursor_of(&pane), 0);

        assert!(pane.apply_external_update(&source, &make_report(3), None));
        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        assert_eq!(cursor_of(&pane), 2);

        let mutation = ReviewMutation {
            origin: ReviewMutationOrigin::FindingsPane,
            source: source.clone(),
            head_sha: head.clone(),
            expected_revision: 0,
            op: ReviewMutationOp::ToggleDraftAckKind,
            error_kind: ReviewMutationErrorKind::AckKind,
            recovery_editor: None,
            keep_visible: false,
        };
        assert_eq!(
            pane.apply_mutation_result(
                &mutation,
                Ok(UpdateOutcome::Saved {
                    report: make_report(2),
                    pr_summary: None,
                }),
            ),
            (true, None)
        );
        assert_eq!(cursor_of(&pane), 1);

        let (changed, notice) = pane.apply_mutation_result(
            &mutation,
            Ok(UpdateOutcome::Conflict {
                latest_report: make_report(0),
                latest_summary: None,
            }),
        );
        assert!(changed);
        assert!(notice.is_some());
        assert_eq!(cursor_of(&pane), 0);

        assert!(pane.apply_external_update(&source, &make_report(2), None));
        let _ = pane.key(&key_j, SingleKeyShortcuts::Enabled);
        assert_eq!(cursor_of(&pane), 1);
        assert!(pane.apply_external_update(&source, &make_report(0), None));
        assert_eq!(cursor_of(&pane), 0);
    }

    #[test]
    fn draft_editor_esc_guard_ignores_repeats_closes_unmodified_and_confirms_modified() {
        let render = |editor: &mut DraftEditor| {
            let area = Rect::new(0, 0, 72, 16);
            let mut buffer = Buffer::empty(area);
            let _ = editor.draw(&mut buffer, area);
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
        let release_esc =
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Release);
        let press_esc = KeyEvent::from(KeyCode::Esc);

        let finding = sample_finding("existing body");
        let mut unmodified = DraftEditor::edit(&finding, ReviewMode::OthersPr);
        assert_eq!(unmodified.key(&repeat_esc), EditorOutcome::Continue);
        assert_eq!(unmodified.key(&release_esc), EditorOutcome::Continue);
        assert_eq!(unmodified.key(&press_esc), EditorOutcome::Cancel);

        let mut modified = DraftEditor::edit(&finding, ReviewMode::OthersPr);
        assert_eq!(
            modified.key(&KeyEvent::from(KeyCode::Char('!'))),
            EditorOutcome::Continue
        );
        assert_eq!(modified.key(&repeat_esc), EditorOutcome::Continue);
        assert!(!render(&mut modified).contains("Press again to discard"));

        assert_eq!(modified.key(&press_esc), EditorOutcome::Continue);
        assert!(render(&mut modified).contains("Press again to discard"));
        assert_eq!(modified.key(&repeat_esc), EditorOutcome::Continue);
        assert!(render(&mut modified).contains("Press again to discard"));

        assert_eq!(
            modified.key(&KeyEvent::from(KeyCode::Char('?'))),
            EditorOutcome::Continue
        );
        assert!(!render(&mut modified).contains("Press again to discard"));

        assert_eq!(modified.key(&press_esc), EditorOutcome::Continue);
        assert!(render(&mut modified).contains("Press again to discard"));
        assert!(modified.paste("\x07"));
        assert!(!render(&mut modified).contains("Press again to discard"));
        assert!(!modified.paste("\x07"));

        assert_eq!(modified.key(&press_esc), EditorOutcome::Continue);
        assert!(render(&mut modified).contains("Press again to discard"));
        let repeat_backspace =
            KeyEvent::new_with_kind(KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(modified.key(&repeat_backspace), EditorOutcome::Continue);
        assert!(!render(&mut modified).contains("Press again to discard"));

        assert_eq!(modified.key(&press_esc), EditorOutcome::Continue);
        assert!(render(&mut modified).contains("Press again to discard"));
        assert!(modified.paste(" more"));
        assert!(!render(&mut modified).contains("Press again to discard"));

        assert_eq!(modified.key(&press_esc), EditorOutcome::Continue);
        assert!(render(&mut modified).contains("Press again to discard"));
        assert_eq!(modified.key(&press_esc), EditorOutcome::Cancel);
    }

    #[test]
    fn loaded_pane_pins_header_counts_at_80_120_and_200_columns() {
        let dir = tempfile::tempdir().unwrap();
        let pr =
            GitHubPullPage::parse("https://github.com/acme-org/payments-api/pull/1876").unwrap();
        let head = GitOid::parse("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678").unwrap();
        let mut findings = Vec::new();
        for idx in 1..=3 {
            findings.push(format!(
                r#"{{"id":"p{idx}","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":{idx},"side":"RIGHT","summary":"picked {idx}","body":"draft {idx}","picked":true}}"#
            ));
        }
        for idx in 1..=2 {
            findings.push(format!(
                r#"{{"id":"s{idx}","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":{idx},"side":"RIGHT","summary":"posted {idx}","body":"done {idx}","posted_url":"https://github.com/acme-org/payments-api/pull/1876#discussion_r{idx}"}}"#
            ));
        }
        findings.push(
            r#"{"id":"fl1","tag":"follow-up","skill":"illegal-states","path":"src/lib.rs","line":10,"side":"RIGHT","summary":"filed","body":"later","issue_url":"https://github.com/acme-org/payments-api/issues/99"}"#.to_owned(),
        );
        for idx in 1..=6 {
            findings.push(format!(
                r#"{{"id":"d{idx}","tag":"drop","skill":"thermo-nuclear","path":"src/lib.rs","line":{idx},"side":"RIGHT","summary":"drop {idx}","body":"note {idx}"}}"#
            ));
        }
        let raw = format!(
            r#"{{"head_sha":"{head}","mode":"others-pr","summary":"Summary","findings":[{}]}}"#,
            findings.join(",")
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let target = FindingsSyncTarget::Available {
            pr,
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head),
        };
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, target, false));

        let expected_counts = "3 picked · 2 posted · 1 filed · 12 total ";
        let counts_width = u16::try_from(expected_counts.width()).unwrap();
        for width in [
            counts_width,
            counts_width + 1,
            counts_width + 2,
            80,
            120,
            200,
        ] {
            let area = Rect::new(0, 0, width, 20);
            let mut buf = Buffer::empty(area);
            pane.draw(&mut buf, area, SingleKeyShortcuts::Enabled);
            let header: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
            assert!(
                header.ends_with(expected_counts),
                "width {width} clipped right-hand counts: {header:?}"
            );
            if width <= counts_width + 2 {
                let prefix = header.strip_suffix(expected_counts).unwrap();
                assert_eq!(prefix, ["", " ", "… "][usize::from(width - counts_width)]);
                continue;
            }
            assert!(
                header.contains("acme-org/payments-api!1876"),
                "width {width} lost PR label: {header:?}"
            );
            if width == 80 {
                assert!(
                    header.contains('…'),
                    "width 80 should truncate left metadata: {header:?}"
                );
            } else {
                assert!(
                    header.contains("· a1b2c3d · PR review "),
                    "width {width} should keep full left metadata: {header:?}"
                );
            }
        }
    }

    fn render_footer(pane: &mut FindingsPane, shortcuts: SingleKeyShortcuts) -> String {
        let area = Rect::new(0, 0, 120, 20);
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, shortcuts);
        let footer_y = area.bottom() - 1;
        (0..area.width)
            .map(|x| buffer[(x, footer_y)].symbol())
            .collect()
    }

    #[test]
    fn footer_respects_pending_post_locks_and_distinguishes_reply_ids() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let mut report = ReviewReport::parse(&format!(
            r#"{{
                "head_sha":"{head}",
                "thread_replies":[
                    {{"id":"r1","comment_id":101,"path":"a.rs","line":10,"status":"addressed","reason":"fixed","body":"thanks"}}
                ],
                "findings":[
                    {{"id":"f1","tag":"follow-up","skill":"test","path":"a.rs","line":4,"side":"RIGHT","summary":"later","body":"draft","picked":true}},
                    {{"id":"r1","tag":"follow-up","skill":"test","path":"a.rs","line":5,"side":"RIGHT","summary":"other","body":"draft"}}
                ]
            }}"#
        )).unwrap();
        let pending = FindingId::parse("f1").unwrap();
        report
            .begin_post_items(vec![pending.clone()], vec![FindingId::parse("r1").unwrap()])
            .unwrap();
        review_store::save_review_dir(dir.path(), &report, None).unwrap();
        let target = FindingsSyncTarget::Available {
            pr,
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head),
        };
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, target.clone(), false));
        let shortcuts = SingleKeyShortcuts::Enabled;
        let reply = render_footer(&mut pane, shortcuts);
        assert!(reply.trim().is_empty(), "{reply}");
        assert!(pane.select_finding(&pending));
        let locked = render_footer(&mut pane, shortcuts);
        assert_eq!(locked.trim(), "<ENTER> - Diff");
        assert!(matches!(
            pane.key(&KeyEvent::from(KeyCode::Char('f')), shortcuts),
            FindingsAction::Notice(_)
        ));
        assert!(pane.select_finding(&FindingId::parse("r1").unwrap()));
        let other = render_footer(&mut pane, shortcuts);
        assert!(other.contains("Pick"), "{other}");
        assert!(other.contains("Edit"), "{other}");
        assert!(other.contains("File issue"), "{other}");
        assert!(!other.contains("Post"), "{other}");

        report.clear_pending_post();
        review_store::save_review_dir(dir.path(), &report, None).unwrap();
        assert!(sync_from_disk(&mut pane, target, true));
        assert!(pane.select_finding(&pending));
        let unlocked = render_footer(&mut pane, SingleKeyShortcuts::Alt);
        assert!(unlocked.contains("<Alt f> - File issue"), "{unlocked}");
        assert!(unlocked.contains("<Alt a> - Post 2 picked"), "{unlocked}");
    }

    #[test]
    fn footer_omits_empty_batches_and_keeps_the_ack_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let shortcuts = SingleKeyShortcuts::Enabled;
        for (mode, ack) in [("own-pr", false), ("others-pr", false), ("others-pr", true)] {
            let draft = if ack {
                r#""draft_ack":{"kind":"ack"},"#
            } else {
                ""
            };
            let report = ReviewReport::parse(&format!(
                r#"{{"head_sha":"{head}","mode":"{mode}",{draft}"findings":[
                    {{"id":"f1","tag":"follow-up","skill":"test","path":"a.rs","line":4,"side":"RIGHT","summary":"later"}}
                ]}}"#
            )).unwrap();
            review_store::save_review_dir(dir.path(), &report, None).unwrap();
            let mut pane = FindingsPane::empty();
            assert!(sync_from_disk(
                &mut pane,
                FindingsSyncTarget::Available {
                    pr: pr.clone(),
                    source: ReviewSource::Local(dir.path().to_path_buf()),
                    head_sha: head.clone(),
                    worktree_head: Some(head.clone()),
                },
                false
            ));
            assert_eq!(pane.select_finding(&FindingId::parse("f1").unwrap()), ack);
            let footer = render_footer(&mut pane, shortcuts);
            assert!(footer.contains("Diff"), "{footer}");
            assert_eq!(footer.contains("<a>"), ack, "{footer}");
            let action = pane.key(&KeyEvent::from(KeyCode::Char('a')), shortcuts);
            if ack {
                assert!(footer.contains("ACK PR"), "{footer}");
                assert_eq!(action, FindingsAction::AckPull { pr: pr.clone() });
            } else {
                assert!(matches!(action, FindingsAction::Notice(_)));
            }
        }
    }

    #[test]
    fn loaded_pane_footer_hints_match_selected_item_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let raw = format!(
            r#"{{
                "head_sha": "{head}",
                "mode": "others-pr",
                "summary": "Summary",
                "draft_ack": {{ "kind": "ack", "note": "looks good" }},
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/lib.rs","line":10,"status":"addressed","reason":"fixed","body":"ty"}},
                    {{"id":"r2","comment_id":102,"path":"src/lib.rs","line":12,"status":"addressed","reason":"fixed","body":"done","posted_url":"https://github.com/acme/widget/pull/42#discussion_r102"}}
                ],
                "findings": [
                    {{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"check","body":"body","picked":true}},
                    {{"id":"f2","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":5,"side":"RIGHT","summary":"posted","body":"body","posted_url":"https://github.com/acme/widget/pull/42#discussion_r201"}},
                    {{"id":"f3","tag":"follow-up","skill":"illegal-states","path":"src/lib.rs","line":6,"side":"RIGHT","summary":"later","body":"body"}},
                    {{"id":"f4","tag":"follow-up","skill":"illegal-states","path":"src/lib.rs","line":7,"side":"RIGHT","summary":"filed","body":"body","issue_url":"https://github.com/acme/widget/issues/7"}}
                ]
            }}"#
        );
        let report = ReviewReport::parse(&raw).unwrap();
        review_store::save_review_dir(dir.path(), &report, Some("Summary")).unwrap();

        let target = FindingsSyncTarget::Available {
            pr: pr.clone(),
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head),
        };
        let mut pane = FindingsPane::empty();
        assert!(sync_from_disk(&mut pane, target, false));

        let area = Rect::new(0, 0, 120, 20);
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, SingleKeyShortcuts::Enabled);
        for y in 0..area.height {
            let line: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
            assert!(!line.contains("press a to ACK"), "{line}");
        }
        let enabled = SingleKeyShortcuts::Enabled;
        assert_eq!(
            render_footer(&mut pane, enabled).trim(),
            "<x> - Toggle ACK, <e> - Edit, <ENTER> - ACK PR, <a> - Post 2 picked"
        );
        assert_eq!(
            render_footer(&mut pane, SingleKeyShortcuts::Disabled).trim(),
            "<ENTER> - ACK PR"
        );
        assert_eq!(
            pane.key(&KeyEvent::from(KeyCode::Enter), enabled),
            FindingsAction::AckPull { pr: pr.clone() }
        );
        assert_eq!(
            pane.key(&KeyEvent::from(KeyCode::Char('a')), enabled),
            FindingsAction::PostComments { pr }
        );

        for (row, expected) in [
            ("reply", "<x> - Pick, <e> - Edit, <a> - Post 2 picked"),
            ("posted reply", "<a> - Post 2 picked"),
            (
                "comment",
                "<x> - Pick, <e> - Edit, <ENTER> - Diff, <a> - Post 2 picked",
            ),
            ("posted comment", "<ENTER> - Diff, <a> - Post 2 picked"),
            (
                "follow-up",
                "<x> - Pick, <e> - Edit, <ENTER> - Diff, <a> - Post 2 picked, <f> - File issue",
            ),
            ("filed follow-up", "<ENTER> - Diff, <a> - Post 2 picked"),
        ] {
            assert_eq!(
                pane.key(&KeyEvent::from(KeyCode::Char('j')), enabled),
                FindingsAction::Redraw
            );
            assert_eq!(render_footer(&mut pane, enabled).trim(), expected, "{row}");
        }
    }

    #[test]
    fn footer_without_findings_only_offers_an_unposted_ack() {
        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let target = FindingsSyncTarget::Available {
            pr,
            source: ReviewSource::Local(dir.path().to_path_buf()),
            head_sha: head.clone(),
            worktree_head: Some(head.clone()),
        };
        let mut pane = FindingsPane::empty();
        for (draft, expected) in [
            (
                r#"{"kind":"ack","note":"looks good"}"#,
                "<x> - Toggle ACK, <e> - Edit, <ENTER> - ACK PR",
            ),
            (
                r#"{"kind":"ack","posted_url":"https://github.com/acme/widget/pull/42#pullrequestreview-1"}"#,
                "",
            ),
            ("null", ""),
        ] {
            let report = ReviewReport::parse(&format!(
                r#"{{"head_sha":"{head}","mode":"others-pr","draft_ack":{draft},"summary":"All clean.","findings":[]}}"#
            )).unwrap();
            review_store::save_review_dir(dir.path(), &report, None).unwrap();
            assert!(sync_from_disk(&mut pane, target.clone(), true));
            assert_eq!(
                render_footer(&mut pane, SingleKeyShortcuts::Enabled).trim(),
                expected,
                "{draft}"
            );
        }
    }

    #[test]
    fn empty_past_reviews_keeps_close_visible_in_a_short_box() {
        let mut picker = PastReviewsPicker::open(Vec::new(), None);
        for width in 12..=40 {
            let area = Rect::new(0, 0, width, 7);
            let mut buffer = Buffer::empty(area);
            picker.draw(&mut buffer, area);
            let text: String = buffer
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect();
            assert!(text.contains("<ESC>"), "{buffer:?}");
            if width >= 14 {
                assert!(text.contains("Close"), "{buffer:?}");
            }
            assert!(!text.contains("Open"), "{buffer:?}");
        }
    }

    #[test]
    fn past_reviews_picker_footers_and_empty_copy_at_80_120_and_200_columns() {
        let render_picker = |picker: &mut PastReviewsPicker, width: u16| -> String {
            let area = Rect::new(0, 0, width, 16);
            let mut buf = Buffer::empty(area);
            picker.draw(&mut buf, area);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let dir = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"c".repeat(40)).unwrap();
        let saved = PastReview::from_local(review_store::SavedReview {
            pr,
            head_sha: head,
            dir: dir.path().to_path_buf(),
            mode: ReviewMode::OthersPr,
            summary: Some("Looks solid".to_owned()),
            modified: std::time::SystemTime::UNIX_EPOCH,
            counts: review_store::SavedReviewCounts {
                total: 1,
                picked: 1,
                fixed: 0,
                posted: 0,
                filed: 0,
            },
            stage: lune_domain::reviews::ReviewStage::Findings,
        });

        for width in [80u16, 120, 200] {
            let mut loading = PastReviewsPicker::loading(NonZeroU64::new(1).unwrap(), None);
            let loading_screen = render_picker(&mut loading, width);
            assert!(
                !loading_screen.contains("Open"),
                "width {width} loading picker must omit Enter Open:\n{loading_screen}"
            );
            assert!(
                loading_screen.contains("Close"),
                "width {width} loading picker must keep Esc Close:\n{loading_screen}"
            );

            let mut empty = PastReviewsPicker::open(Vec::new(), None);
            let empty_screen = render_picker(&mut empty, width);
            assert!(
                !empty_screen.contains("Open"),
                "width {width} empty picker must omit Enter Open:\n{empty_screen}"
            );
            assert!(
                empty_screen.contains("Close"),
                "width {width} empty picker must keep Esc Close:\n{empty_screen}"
            );
            let normalized: String = empty_screen
                .lines()
                .map(|line| {
                    line.trim_matches(|ch| {
                        ch == ' ' || ch == '│' || ch == '╭' || ch == '╮' || ch == '╰' || ch == '╯'
                    })
                })
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                normalized.contains(
                    "No saved reviews found yet. Run Space r l on a PR link to start one."
                ),
                "width {width} empty copy was truncated:\n{empty_screen}"
            );

            let mut populated = PastReviewsPicker::open(vec![saved.clone()], None);
            let populated_screen = render_picker(&mut populated, width);
            assert!(
                populated_screen.contains("Open"),
                "width {width} populated picker must show Enter Open:\n{populated_screen}"
            );
            assert!(
                populated_screen.contains("Close"),
                "width {width} populated picker must show Esc Close:\n{populated_screen}"
            );
        }
    }
}

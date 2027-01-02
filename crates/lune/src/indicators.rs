use std::cmp::Ordering;

use lune_domain::flows::{FlowBadgeKind, FlowStatus};
use lune_protocol::github::{IssueNumber, IssueState, PullNumber, PullRequest, State, Verdict};
use lune_protocol::moonlight::Hue;
use luned::forwards::ForwardHealth;
use luned::journal::Kind as JournalKind;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::icons;
use crate::moonlight;
use crate::sections::{OvernightOrderState, ReviewGroup};
use crate::sidebar::{Mark, SpinnerFrame};

pub const LINEAR_ISSUE_COLOUR: Color = moonlight::BLUE;
const STALE_SUFFIX: &str = "~";

pub const WAITING_GLYPH: &str = "◈";
pub const DONE_GLYPH: &str = "✓";
pub const FAILED_GLYPH: &str = "✗";
pub const IDLE_GLYPH: &str = "●";
pub const ENDED_GLYPH: &str = "○";
pub const SHELL_GLYPH: &str = "$";
pub const SLEEPING_GLYPH: &str = "☾";
pub const UNREPORTED_GLYPH: &str = "?";

pub const FLOW_QUEUED_GLYPH: &str = "◦";
pub const FLOW_RUNNING_GLYPH: &str = "▸";
pub const FLOW_PAUSED_GLYPH: &str = "⏸";
pub const FLOW_CONFIRM_MERGE_GLYPH: &str = "⇡";

pub const STEP_COMPLETED_GLYPH: &str = "■";
pub const STEP_PENDING_GLYPH: &str = "□";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SemanticStatus {
    Waiting,
    NeedsYou,
    Held,
    OpenPullRequest,
    OpenIssue,
    Completed,
    MergedPullRequest,
    ClosedIssue,
    ClosedPullRequest,
    Failed,
    DraftPullRequest,
    Queued,
    Hidden,
    Neutral,
    Starting,
    ReadyToPost,
}

impl SemanticStatus {
    #[cfg(test)]
    pub const ALL: [Self; 16] = [
        Self::Waiting,
        Self::NeedsYou,
        Self::Held,
        Self::OpenPullRequest,
        Self::OpenIssue,
        Self::Completed,
        Self::MergedPullRequest,
        Self::ClosedIssue,
        Self::ClosedPullRequest,
        Self::Failed,
        Self::DraftPullRequest,
        Self::Queued,
        Self::Hidden,
        Self::Neutral,
        Self::Starting,
        Self::ReadyToPost,
    ];

    #[must_use]
    pub const fn hue(self) -> Hue {
        match self {
            Self::Waiting | Self::NeedsYou | Self::Held => Hue::Yellow,
            Self::OpenPullRequest | Self::OpenIssue | Self::Completed => Hue::Green,
            Self::MergedPullRequest | Self::ClosedIssue => Hue::Mauve,
            Self::ClosedPullRequest | Self::Failed => Hue::Red,
            Self::DraftPullRequest | Self::Queued | Self::Hidden | Self::Neutral => Hue::Mute,
            Self::Starting | Self::ReadyToPost => Hue::Accent,
        }
    }

    #[must_use]
    pub const fn colour(self) -> Color {
        moonlight::hue(self.hue())
    }

    #[must_use]
    pub const fn style(self) -> Style {
        Style::new().fg(self.colour())
    }

    #[must_use]
    pub const fn bold_style(self) -> Style {
        Style::new().fg(self.colour()).add_modifier(Modifier::BOLD)
    }
}

const fn glyph_is_valid(glyph: &str) -> bool {
    let bytes = glyph.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte <= b' ' || byte == 0x7f {
            return false;
        }
        if index + 2 < bytes.len()
            && bytes[index] == 0xef
            && bytes[index + 1] == 0xb8
            && (bytes[index + 2] == 0x8e || bytes[index + 2] == 0x8f)
        {
            return false;
        }
        index += 1;
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusToken {
    glyph: &'static str,
    status: SemanticStatus,
    bold: bool,
}

impl StatusToken {
    #[must_use]
    const fn new(glyph: &'static str, status: SemanticStatus, bold: bool) -> Self {
        assert!(glyph_is_valid(glyph));
        Self {
            glyph,
            status,
            bold,
        }
    }

    #[must_use]
    pub const fn glyph(self) -> &'static str {
        self.glyph
    }

    #[must_use]
    pub const fn hue(self) -> Hue {
        self.status.hue()
    }

    #[must_use]
    pub const fn style(self) -> Style {
        if self.bold {
            self.status.bold_style()
        } else {
            self.status.style()
        }
    }

    #[must_use]
    pub fn glyph_span(self) -> Span<'static> {
        Span::styled(format!("{} ", self.glyph), self.style())
    }
}

#[must_use]
pub const fn overnight_order_token(state: &OvernightOrderState) -> StatusToken {
    match state {
        OvernightOrderState::Queued => {
            StatusToken::new(FLOW_QUEUED_GLYPH, SemanticStatus::Queued, false)
        }
        OvernightOrderState::Held(_) => {
            StatusToken::new(FLOW_PAUSED_GLYPH, SemanticStatus::Held, false)
        }
        OvernightOrderState::Starting => {
            StatusToken::new(IDLE_GLYPH, SemanticStatus::Starting, true)
        }
        OvernightOrderState::Left(_) => {
            StatusToken::new(FLOW_PAUSED_GLYPH, SemanticStatus::NeedsYou, true)
        }
    }
}

#[must_use]
pub const fn review_group_token(group: ReviewGroup) -> StatusToken {
    match group {
        ReviewGroup::NeedsPass => StatusToken::new(WAITING_GLYPH, SemanticStatus::Waiting, true),
        ReviewGroup::Findings => StatusToken::new(IDLE_GLYPH, SemanticStatus::NeedsYou, true),
        ReviewGroup::ReadyToPost => {
            StatusToken::new(FLOW_CONFIRM_MERGE_GLYPH, SemanticStatus::ReadyToPost, true)
        }
        ReviewGroup::Posted | ReviewGroup::Acked => {
            StatusToken::new(DONE_GLYPH, SemanticStatus::Completed, false)
        }
        ReviewGroup::Hidden => StatusToken::new(ENDED_GLYPH, SemanticStatus::Hidden, false),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JournalEventTone {
    Status(SemanticStatus),
    Activity,
    Note,
}

impl JournalEventTone {
    #[must_use]
    pub const fn hue(self) -> Hue {
        match self {
            Self::Status(status) => status.hue(),
            Self::Activity => Hue::Blue,
            Self::Note => Hue::Cyan,
        }
    }

    #[must_use]
    pub const fn colour(self) -> Color {
        moonlight::hue(self.hue())
    }

    #[must_use]
    pub const fn style(self) -> Style {
        Style::new().fg(self.colour())
    }

    #[must_use]
    pub const fn bold_style(self) -> Style {
        Style::new().fg(self.colour()).add_modifier(Modifier::BOLD)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalEventToken {
    icon: &'static str,
    tone: JournalEventTone,
    bold: bool,
    preview: SemanticStatus,
}

impl JournalEventToken {
    #[must_use]
    const fn highlighted(icon: &'static str, status: SemanticStatus, bold: bool) -> Self {
        assert!(glyph_is_valid(icon));
        Self {
            icon,
            tone: JournalEventTone::Status(status),
            bold,
            preview: status,
        }
    }

    #[must_use]
    const fn quiet_status(icon: &'static str, status: SemanticStatus) -> Self {
        assert!(glyph_is_valid(icon));
        Self {
            icon,
            tone: JournalEventTone::Status(status),
            bold: false,
            preview: SemanticStatus::Neutral,
        }
    }

    #[must_use]
    const fn activity(icon: &'static str) -> Self {
        assert!(glyph_is_valid(icon));
        Self {
            icon,
            tone: JournalEventTone::Activity,
            bold: false,
            preview: SemanticStatus::Neutral,
        }
    }

    #[must_use]
    const fn note(icon: &'static str) -> Self {
        assert!(glyph_is_valid(icon));
        Self {
            icon,
            tone: JournalEventTone::Note,
            bold: false,
            preview: SemanticStatus::Neutral,
        }
    }

    #[must_use]
    pub const fn style(self) -> Style {
        if self.bold {
            self.tone.bold_style()
        } else {
            self.tone.style()
        }
    }

    #[must_use]
    pub const fn preview_style(self) -> Style {
        self.preview.style()
    }

    #[must_use]
    pub fn glyph_span(self) -> Span<'static> {
        Span::styled(format!("{} ", self.icon), self.style())
    }
}

#[must_use]
pub const fn journal_event_token(kind: JournalKind) -> JournalEventToken {
    match kind {
        JournalKind::AgentWaiting => {
            JournalEventToken::highlighted(icons::INBOX, SemanticStatus::Waiting, true)
        }
        JournalKind::NeedsYou => {
            JournalEventToken::highlighted(icons::INBOX, SemanticStatus::NeedsYou, true)
        }
        JournalKind::FlowPaused => {
            JournalEventToken::highlighted(icons::FLOW, SemanticStatus::Held, false)
        }
        JournalKind::FlowLanded | JournalKind::FlowDone => {
            JournalEventToken::highlighted(icons::FLOW, SemanticStatus::Completed, false)
        }
        JournalKind::ChecksPassing => {
            JournalEventToken::highlighted(icons::PULL_REQUEST, SemanticStatus::Completed, false)
        }
        JournalKind::PrMerged => JournalEventToken::highlighted(
            icons::PULL_REQUEST,
            SemanticStatus::MergedPullRequest,
            false,
        ),
        JournalKind::PrClosed => JournalEventToken::highlighted(
            icons::PULL_REQUEST,
            SemanticStatus::ClosedPullRequest,
            false,
        ),
        JournalKind::ChecksFailing => {
            JournalEventToken::highlighted(icons::PULL_REQUEST, SemanticStatus::Failed, false)
        }
        JournalKind::FlowAborted | JournalKind::FlowNotStarted => {
            JournalEventToken::highlighted(icons::FLOW, SemanticStatus::Failed, false)
        }
        JournalKind::AgentEnded | JournalKind::AgentStoppedWaiting | JournalKind::NeedsYouDone => {
            JournalEventToken::quiet_status(icons::INBOX, SemanticStatus::Completed)
        }
        JournalKind::PrOpened | JournalKind::PrCommented | JournalKind::PrReviewed => {
            JournalEventToken::quiet_status(icons::PULL_REQUEST, SemanticStatus::OpenPullRequest)
        }
        JournalKind::IssueFiled => {
            JournalEventToken::quiet_status(icons::PULL_REQUEST, SemanticStatus::OpenIssue)
        }
        JournalKind::RestartResumed => {
            JournalEventToken::quiet_status(icons::WORKTREE, SemanticStatus::Neutral)
        }
        JournalKind::TalkQueue => {
            JournalEventToken::quiet_status(icons::WORKTREE, SemanticStatus::Queued)
        }
        JournalKind::OrchestratorNote | JournalKind::OrchestratorEnded => {
            JournalEventToken::note(icons::ORCHESTRATOR)
        }
        JournalKind::ReviewPosted | JournalKind::AckPosted => {
            JournalEventToken::note(icons::REVIEW)
        }
        JournalKind::FlowStarted
        | JournalKind::StepStarted
        | JournalKind::FlowResumed
        | JournalKind::FlowRetried
        | JournalKind::FlowSwitched
        | JournalKind::FlowTakenOver
        | JournalKind::StepReported
        | JournalKind::AutomationCreated
        | JournalKind::AutomationUpdated
        | JournalKind::AutomationRemoved
        | JournalKind::AutomationRunStarted
        | JournalKind::AutomationRunFinished => JournalEventToken::activity(icons::FLOW),
    }
}

const _: () = {
    let glyphs = [
        WAITING_GLYPH,
        DONE_GLYPH,
        FAILED_GLYPH,
        IDLE_GLYPH,
        ENDED_GLYPH,
        SHELL_GLYPH,
        SLEEPING_GLYPH,
        UNREPORTED_GLYPH,
        FLOW_QUEUED_GLYPH,
        FLOW_RUNNING_GLYPH,
        FLOW_PAUSED_GLYPH,
        FLOW_CONFIRM_MERGE_GLYPH,
        STEP_COMPLETED_GLYPH,
        STEP_PENDING_GLYPH,
    ];
    let mut index = 0;
    while index < glyphs.len() {
        assert!(glyph_is_valid(glyphs[index]));
        index += 1;
    }

    let groups = [
        ReviewGroup::NeedsPass,
        ReviewGroup::Findings,
        ReviewGroup::ReadyToPost,
        ReviewGroup::Posted,
        ReviewGroup::Acked,
        ReviewGroup::Hidden,
    ];
    let mut group_index = 0;
    while group_index < groups.len() {
        let _ = review_group_token(groups[group_index]);
        group_index += 1;
    }

    let mut kind_index = 0;
    while kind_index < JournalKind::ALL.len() {
        let _ = journal_event_token(JournalKind::ALL[kind_index]);
        kind_index += 1;
    }
};

#[must_use]
pub fn agent_mark_glyph(mark: &Mark, spinner_frame: SpinnerFrame) -> String {
    match mark {
        Mark::Waiting => WAITING_GLYPH.to_owned(),
        Mark::Idle => IDLE_GLYPH.to_owned(),
        Mark::Finished | Mark::Passed => DONE_GLYPH.to_owned(),
        Mark::Busy => spinner_frame.glyph().to_owned(),
        Mark::Error | Mark::Failed => FAILED_GLYPH.to_owned(),
        Mark::Shell | Mark::Ran => SHELL_GLYPH.to_owned(),
        Mark::Sleeping => SLEEPING_GLYPH.to_owned(),
        Mark::Ended => ENDED_GLYPH.to_owned(),
        Mark::Other(letter) => letter.to_string(),
        Mark::Unreported => UNREPORTED_GLYPH.to_owned(),
    }
}

#[must_use]
pub const fn flow_status_glyph(kind: FlowBadgeKind) -> (&'static str, bool) {
    match kind {
        FlowBadgeKind::Queued => (FLOW_QUEUED_GLYPH, false),
        FlowBadgeKind::Running => (FLOW_RUNNING_GLYPH, false),
        FlowBadgeKind::WaitingInteractive => (WAITING_GLYPH, false),
        FlowBadgeKind::Held | FlowBadgeKind::Paused => (FLOW_PAUSED_GLYPH, true),
        FlowBadgeKind::ConfirmMerge => (FLOW_CONFIRM_MERGE_GLYPH, true),
        FlowBadgeKind::Merged => (DONE_GLYPH, false),
        FlowBadgeKind::PrOpen | FlowBadgeKind::Reviewed => (DONE_GLYPH, true),
    }
}

#[must_use]
pub fn live_flow_glyph(kind: FlowBadgeKind, spinner_frame: SpinnerFrame) -> (String, bool) {
    match kind {
        FlowBadgeKind::Running => (spinner_frame.glyph().to_owned(), false),
        other => {
            let (glyph, bold) = flow_status_glyph(other);
            (glyph.to_owned(), bold)
        }
    }
}

#[must_use]
pub const fn step_stage_glyph(ordering: Ordering, status: FlowStatus) -> &'static str {
    match ordering {
        Ordering::Less => STEP_COMPLETED_GLYPH,
        Ordering::Equal => flow_status_glyph(status.kind()).0,
        Ordering::Greater => STEP_PENDING_GLYPH,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullChecks {
    pub verdict: Option<Verdict>,
    pub conflicting: bool,
    pub stale: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestState {
    Open(PullChecks),
    Draft(PullChecks),
    Merged,
    Closed,
}

impl PullRequestState {
    pub fn of(pull: &PullRequest) -> Self {
        match pull.state {
            State::Open { draft, .. } => {
                let checks = PullChecks {
                    verdict: pull.verdict(),
                    conflicting: pull.has_conflicts(),
                    stale: pull.stale,
                };
                if draft {
                    Self::Draft(checks)
                } else {
                    Self::Open(checks)
                }
            }
            State::Merged => Self::Merged,
            State::Closed => Self::Closed,
        }
    }

    pub fn badge(self, number: PullNumber) -> impl Iterator<Item = Span<'static>> {
        let (status, marker) = match self {
            Self::Open(_) => (SemanticStatus::OpenPullRequest, None),
            Self::Draft(_) => (SemanticStatus::DraftPullRequest, Some("◌")),
            Self::Merged => (SemanticStatus::MergedPullRequest, Some("✓")),
            Self::Closed => (SemanticStatus::ClosedPullRequest, Some("×")),
        };
        let style = status.style();
        std::iter::once(Span::styled(icons::PULL_REQUEST, style))
            .chain(marker.map(|mark| Span::styled(mark, style)))
            .chain(std::iter::once(Span::styled(
                number.get().to_string(),
                Style::new().fg(moonlight::MUTE),
            )))
    }

    pub fn marks(self) -> impl Iterator<Item = Span<'static>> {
        let (verdict, conflict) = match self {
            Self::Open(checks) | Self::Draft(checks) => (
                checks
                    .verdict
                    .map(|verdict| verdict_mark(verdict, checks.stale)),
                checks.conflicting.then(|| conflict_mark(checks.stale)),
            ),
            Self::Merged | Self::Closed => (None, None),
        };
        verdict.into_iter().chain(conflict)
    }
}

#[must_use]
pub fn github_issue_span(number: IssueNumber, state: IssueState) -> Span<'static> {
    let (status, marker) = match state {
        IssueState::Open => (SemanticStatus::OpenIssue, ""),
        IssueState::Closed => (SemanticStatus::ClosedIssue, "✓"),
    };
    Span::styled(format!("{number}{marker}"), status.style())
}

#[must_use]
pub fn linear_issue_span(key: impl Into<String>) -> Span<'static> {
    Span::styled(key.into(), Style::new().fg(LINEAR_ISSUE_COLOUR))
}

#[must_use]
pub fn update_badge_span(count: usize, incompatible: bool) -> Span<'static> {
    let (glyph, colour) = if incompatible {
        ("✕", moonlight::RED)
    } else {
        ("⇡", moonlight::YELLOW)
    };
    Span::styled(
        format!("{glyph} update {count}"),
        Style::new().fg(colour).add_modifier(Modifier::BOLD),
    )
}

#[must_use]
pub const fn forward_health_glyph(health: &ForwardHealth) -> &'static str {
    match health {
        ForwardHealth::Healthy => "⇄",
        ForwardHealth::Disconnected(_) => "⚠",
        ForwardHealth::Error(_) => "✕",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentFocusCue {
    pub bar: &'static str,
    pub header_prefix: &'static str,
    pub header_bold: bool,
}

#[must_use]
pub const fn comment_focus_cue(active: bool) -> CommentFocusCue {
    if active {
        CommentFocusCue {
            bar: "┃",
            header_prefix: "▸ ",
            header_bold: true,
        }
    } else {
        CommentFocusCue {
            bar: "▎",
            header_prefix: "",
            header_bold: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRowMark {
    None,
    Cursor,
    Selected,
    CursorSelected,
}

impl DiffRowMark {
    #[must_use]
    pub const fn of(is_cursor: bool, is_selected: bool) -> Self {
        match (is_cursor, is_selected) {
            (true, true) => Self::CursorSelected,
            (true, false) => Self::Cursor,
            (false, true) => Self::Selected,
            (false, false) => Self::None,
        }
    }

    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::None => " ",
            Self::Cursor => "▸",
            Self::Selected => "│",
            Self::CursorSelected => "◆",
        }
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[must_use]
const fn stale_style() -> Style {
    Style::new()
        .fg(moonlight::MUTE)
        .add_modifier(Modifier::ITALIC)
}

#[must_use]
fn verdict_mark(verdict: Verdict, stale: bool) -> Span<'static> {
    let (shape, colour) = match verdict {
        Verdict::Failing => ("✗", moonlight::RED),
        Verdict::Pending => ("●", moonlight::BLUE),
        Verdict::Passing => ("✓", moonlight::GREEN),
    };
    if stale {
        return Span::styled(format!("{shape}{STALE_SUFFIX}"), stale_style());
    }
    Span::styled(shape, Style::new().fg(colour))
}

#[must_use]
fn conflict_mark(stale: bool) -> Span<'static> {
    if stale {
        return Span::styled(format!("≠{STALE_SUFFIX}"), stale_style());
    }
    Span::styled("≠", Style::new().fg(moonlight::RED))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_request_states_emit_distinct_non_color_markers() {
        let number = PullNumber::of(42).expect("valid pull number");
        let text = |state: PullRequestState| -> String {
            state
                .badge(number)
                .chain(state.marks())
                .map(|span| span.content.into_owned())
                .collect()
        };
        let checks = PullChecks {
            verdict: None,
            conflicting: false,
            stale: false,
        };
        let passing = PullChecks {
            verdict: Some(Verdict::Passing),
            ..checks
        };
        let icon = icons::PULL_REQUEST;
        assert_eq!(text(PullRequestState::Open(checks)), format!("{icon}42"));
        assert_eq!(text(PullRequestState::Draft(checks)), format!("{icon}◌42"));
        assert_eq!(text(PullRequestState::Merged), format!("{icon}✓42"));
        assert_eq!(text(PullRequestState::Closed), format!("{icon}×42"));
        assert_eq!(text(PullRequestState::Open(passing)), format!("{icon}42✓"));
        assert_eq!(
            text(PullRequestState::Draft(passing)),
            format!("{icon}◌42✓")
        );
    }

    #[test]
    fn github_issue_states_emit_distinct_non_color_markers() {
        let number = IssueNumber::of(99).expect("valid issue number");
        let open = github_issue_span(number, IssueState::Open);
        let closed = github_issue_span(number, IssueState::Closed);

        assert_eq!(open.content.as_ref(), "#99");
        assert_eq!(open.style.fg, Some(moonlight::GREEN));
        assert_eq!(closed.content.as_ref(), "#99✓");
        assert_eq!(closed.style.fg, Some(moonlight::MAUVE));
    }

    #[test]
    fn verdict_and_conflict_marks_distinguish_kind_and_staleness_without_color() {
        let passing = verdict_mark(Verdict::Passing, false);
        let failing = verdict_mark(Verdict::Failing, false);
        let pending = verdict_mark(Verdict::Pending, false);
        assert_eq!(passing.content.as_ref(), "✓");
        assert_eq!(passing.style.fg, Some(moonlight::GREEN));
        assert_eq!(failing.content.as_ref(), "✗");
        assert_eq!(failing.style.fg, Some(moonlight::RED));
        assert_eq!(pending.content.as_ref(), "●");
        assert_eq!(pending.style.fg, Some(moonlight::BLUE));

        let stale_passing = verdict_mark(Verdict::Passing, true);
        let stale_failing = verdict_mark(Verdict::Failing, true);
        let stale_pending = verdict_mark(Verdict::Pending, true);
        assert_eq!(stale_passing.content.as_ref(), "✓~");
        assert_eq!(stale_failing.content.as_ref(), "✗~");
        assert_eq!(stale_pending.content.as_ref(), "●~");
        for stale in [&stale_passing, &stale_failing, &stale_pending] {
            assert_eq!(stale.style.fg, Some(moonlight::MUTE));
            assert!(!stale.style.add_modifier.contains(Modifier::DIM));
            assert!(stale.style.add_modifier.contains(Modifier::ITALIC));
        }

        let live_conflict = conflict_mark(false);
        assert_eq!(live_conflict.content.as_ref(), "≠");
        assert_eq!(live_conflict.style.fg, Some(moonlight::RED));

        let stale_conflict = conflict_mark(true);
        assert_eq!(stale_conflict.content.as_ref(), "≠~");
        assert_eq!(stale_conflict.style.fg, Some(moonlight::MUTE));
        assert!(!stale_conflict.style.add_modifier.contains(Modifier::DIM));
        assert!(stale_conflict.style.add_modifier.contains(Modifier::ITALIC));

        let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 12, 1));
        let line = ratatui::text::Line::from(vec![
            stale_passing,
            stale_failing,
            stale_pending,
            stale_conflict,
        ]);
        buffer.set_line(0, 0, &line, 12);
        moonlight::assert_buffer_contrast(&buffer, "stale verdict and conflict marks");
    }

    #[test]
    fn update_badge_distinguishes_compatible_and_incompatible_without_color() {
        use unicode_width::UnicodeWidthStr;

        let compatible = update_badge_span(2, false);
        let incompatible = update_badge_span(2, true);

        assert_eq!(compatible.content.as_ref(), "⇡ update 2");
        assert_eq!(compatible.style.fg, Some(moonlight::YELLOW));
        assert!(compatible.style.add_modifier.contains(Modifier::BOLD));

        assert_eq!(incompatible.content.as_ref(), "✕ update 2");
        assert_eq!(incompatible.style.fg, Some(moonlight::RED));
        assert!(incompatible.style.add_modifier.contains(Modifier::BOLD));

        assert_ne!(compatible.content, incompatible.content);
        assert_eq!(compatible.content.width(), incompatible.content.width());
    }

    #[test]
    fn forward_health_glyphs_are_distinct_single_width_without_variation_selectors() {
        use unicode_width::UnicodeWidthStr;

        let healthy = forward_health_glyph(&ForwardHealth::Healthy);
        let disconnected = forward_health_glyph(&ForwardHealth::Disconnected(None));
        let error = forward_health_glyph(&ForwardHealth::Error(None));

        assert_eq!(healthy, "⇄");
        assert_eq!(disconnected, "⚠");
        assert_eq!(error, "✕");
        assert_ne!(healthy, disconnected);
        assert_ne!(healthy, error);
        assert_ne!(disconnected, error);

        for glyph in [healthy, disconnected, error] {
            assert_eq!(glyph.width(), 1, "{glyph:?} must be single-width");
            assert!(!glyph.contains('\u{fe0f}'));
            assert!(!glyph.contains('\u{fe0e}'));
        }
    }

    #[test]
    fn comment_focus_and_diff_row_marks_emit_distinct_single_width_cues() {
        use unicode_width::UnicodeWidthStr;

        let active = comment_focus_cue(true);
        let inactive = comment_focus_cue(false);
        assert_eq!(active.bar, "┃");
        assert_eq!(active.header_prefix, "▸ ");
        assert!(active.header_bold);
        assert_eq!(inactive.bar, "▎");
        assert_eq!(inactive.header_prefix, "");
        assert!(!inactive.header_bold);
        assert_eq!(active.bar.width(), 1);
        assert_eq!(inactive.bar.width(), 1);

        let marks = [
            (DiffRowMark::of(false, false), " ", false),
            (DiffRowMark::of(true, false), "▸", true),
            (DiffRowMark::of(false, true), "│", true),
            (DiffRowMark::of(true, true), "◆", true),
        ];
        for (mark, expected, is_active) in marks {
            assert_eq!(mark.glyph(), expected);
            assert_eq!(mark.is_active(), is_active);
            assert_eq!(mark.glyph().width(), 1);
            assert!(!mark.glyph().contains('\u{fe0f}'));
        }
    }

    #[test]
    fn agent_status_glyphs_are_distinct_single_width_without_variation_selectors() {
        use std::collections::HashSet;
        use unicode_width::UnicodeWidthStr;

        let states = [
            (Mark::Waiting, WAITING_GLYPH),
            (Mark::Idle, IDLE_GLYPH),
            (Mark::Finished, DONE_GLYPH),
            (Mark::Passed, DONE_GLYPH),
            (Mark::Error, FAILED_GLYPH),
            (Mark::Failed, FAILED_GLYPH),
            (Mark::Ended, ENDED_GLYPH),
            (Mark::Busy, SpinnerFrame::REST.glyph()),
            (Mark::Shell, SHELL_GLYPH),
            (Mark::Ran, SHELL_GLYPH),
            (Mark::Sleeping, SLEEPING_GLYPH),
            (Mark::Unreported, UNREPORTED_GLYPH),
        ];
        for (mark, expected) in &states {
            let glyph = agent_mark_glyph(mark, SpinnerFrame::REST);
            assert_eq!(glyph, *expected, "{mark:?}");
            assert_eq!(
                glyph.width(),
                1,
                "{mark:?} -> {glyph:?} must be single-width"
            );
            assert!(!glyph.contains('\u{fe0f}'), "{mark:?}");
            assert!(!glyph.contains('\u{fe0e}'), "{mark:?}");
        }

        let core_distinct: HashSet<String> = [
            Mark::Waiting,
            Mark::Idle,
            Mark::Finished,
            Mark::Error,
            Mark::Ended,
            Mark::Busy,
            Mark::Shell,
            Mark::Sleeping,
            Mark::Unreported,
        ]
        .iter()
        .map(|mark| agent_mark_glyph(mark, SpinnerFrame::REST))
        .collect();
        assert_eq!(core_distinct.len(), 9);
    }

    #[test]
    fn flow_and_step_stage_glyphs_are_distinct_single_width_without_variation_selectors() {
        use lune_domain::flows::PauseReason;
        use std::collections::HashSet;
        use unicode_width::UnicodeWidthStr;

        let flow_kinds = [
            (FlowBadgeKind::Queued, FLOW_QUEUED_GLYPH, false),
            (FlowBadgeKind::Running, FLOW_RUNNING_GLYPH, false),
            (FlowBadgeKind::WaitingInteractive, WAITING_GLYPH, false),
            (FlowBadgeKind::Held, FLOW_PAUSED_GLYPH, true),
            (FlowBadgeKind::Paused, FLOW_PAUSED_GLYPH, true),
            (FlowBadgeKind::ConfirmMerge, FLOW_CONFIRM_MERGE_GLYPH, true),
            (FlowBadgeKind::Merged, DONE_GLYPH, false),
            (FlowBadgeKind::PrOpen, DONE_GLYPH, true),
            (FlowBadgeKind::Reviewed, DONE_GLYPH, true),
        ];
        for (kind, expected, expected_bold) in flow_kinds {
            let (glyph, bold) = flow_status_glyph(kind);
            assert_eq!(glyph, expected, "{kind:?}");
            assert_eq!(bold, expected_bold, "{kind:?}");
            assert_eq!(
                glyph.width(),
                1,
                "{kind:?} -> {glyph:?} must be single-width"
            );
            assert!(!glyph.contains('\u{fe0f}'), "{kind:?}");
            assert!(!glyph.contains('\u{fe0e}'), "{kind:?}");

            let (live_glyph, live_bold) = live_flow_glyph(kind, SpinnerFrame::F3);
            assert_eq!(live_bold, bold, "{kind:?}");
            assert_eq!(live_glyph.width(), 1, "{kind:?}");
            assert!(!live_glyph.contains('\u{fe0f}'), "{kind:?}");
            assert!(!live_glyph.contains('\u{fe0e}'), "{kind:?}");
        }

        let paused = FlowStatus::Paused {
            reason: PauseReason::UserPaused,
            taken_over: false,
            notice_dismissed: false,
        };
        let stage_glyphs = [
            step_stage_glyph(Ordering::Less, FlowStatus::Running),
            step_stage_glyph(Ordering::Equal, FlowStatus::Running),
            step_stage_glyph(Ordering::Equal, FlowStatus::Merged),
            step_stage_glyph(Ordering::Equal, FlowStatus::Queued),
            step_stage_glyph(Ordering::Equal, paused),
            step_stage_glyph(Ordering::Equal, FlowStatus::WaitingInteractive),
            step_stage_glyph(Ordering::Equal, FlowStatus::ConfirmMerge),
            step_stage_glyph(Ordering::Greater, FlowStatus::Running),
        ];
        let unique: HashSet<&str> = stage_glyphs.into_iter().collect();
        assert_eq!(unique.len(), stage_glyphs.len(), "{stage_glyphs:?}");
        for glyph in stage_glyphs {
            assert_eq!(glyph.width(), 1, "{glyph:?} must be single-width");
            assert!(!glyph.contains('\u{fe0f}'));
            assert!(!glyph.contains('\u{fe0e}'));
        }
    }

    #[test]
    fn semantic_status_tokens_assign_one_hue_per_meaning_and_recolour_cleanly() {
        use lune_protocol::moonlight::{ColorScheme, Contrast};
        use unicode_width::UnicodeWidthStr;

        assert_eq!(SemanticStatus::Waiting.colour(), moonlight::YELLOW);
        assert_eq!(SemanticStatus::NeedsYou.colour(), moonlight::YELLOW);
        assert_eq!(SemanticStatus::Held.colour(), moonlight::YELLOW);
        assert_eq!(SemanticStatus::OpenPullRequest.colour(), moonlight::GREEN);
        assert_eq!(SemanticStatus::OpenIssue.colour(), moonlight::GREEN);
        assert_eq!(SemanticStatus::Completed.colour(), moonlight::GREEN);
        assert_eq!(SemanticStatus::MergedPullRequest.colour(), moonlight::MAUVE);
        assert_eq!(SemanticStatus::ClosedIssue.colour(), moonlight::MAUVE);
        assert_eq!(SemanticStatus::ClosedPullRequest.colour(), moonlight::RED);
        assert_eq!(SemanticStatus::Failed.colour(), moonlight::RED);
        assert_eq!(SemanticStatus::DraftPullRequest.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Queued.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Hidden.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Neutral.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Starting.colour(), moonlight::ACCENT);
        assert_eq!(SemanticStatus::ReadyToPost.colour(), moonlight::ACCENT);

        for status in SemanticStatus::ALL {
            assert!(!status.style().add_modifier.contains(Modifier::BOLD));
            assert!(status.bold_style().add_modifier.contains(Modifier::BOLD));
            assert_eq!(status.style().fg, Some(status.colour()));
            assert_eq!(status.bold_style().fg, Some(status.colour()));
        }

        let order_cases = [
            (
                OvernightOrderState::Queued,
                FLOW_QUEUED_GLYPH,
                SemanticStatus::Queued,
                false,
            ),
            (
                OvernightOrderState::Held("frozen".to_owned()),
                FLOW_PAUSED_GLYPH,
                SemanticStatus::Held,
                false,
            ),
            (
                OvernightOrderState::Starting,
                IDLE_GLYPH,
                SemanticStatus::Starting,
                true,
            ),
            (
                OvernightOrderState::Left("stopped".to_owned()),
                FLOW_PAUSED_GLYPH,
                SemanticStatus::NeedsYou,
                true,
            ),
        ];
        let mut spans = Vec::new();
        for (state, expected_glyph, expected_status, expected_bold) in order_cases {
            let token = overnight_order_token(&state);
            assert_eq!(token.glyph(), expected_glyph);
            assert_eq!(token.status, expected_status);
            assert_eq!(token.bold, expected_bold);
            assert_eq!(token.glyph().width(), 1);
            assert!(!token.glyph().contains('\u{fe0f}'));
            assert!(!token.glyph().contains('\u{fe0e}'));
            spans.push(token.glyph_span());
        }

        let review_cases = [
            (
                ReviewGroup::NeedsPass,
                WAITING_GLYPH,
                SemanticStatus::Waiting,
                true,
            ),
            (
                ReviewGroup::Findings,
                IDLE_GLYPH,
                SemanticStatus::NeedsYou,
                true,
            ),
            (
                ReviewGroup::ReadyToPost,
                FLOW_CONFIRM_MERGE_GLYPH,
                SemanticStatus::ReadyToPost,
                true,
            ),
            (
                ReviewGroup::Posted,
                DONE_GLYPH,
                SemanticStatus::Completed,
                false,
            ),
            (
                ReviewGroup::Acked,
                DONE_GLYPH,
                SemanticStatus::Completed,
                false,
            ),
            (
                ReviewGroup::Hidden,
                ENDED_GLYPH,
                SemanticStatus::Hidden,
                false,
            ),
        ];
        for (group, expected_glyph, expected_status, expected_bold) in review_cases {
            let token = review_group_token(group);
            assert_eq!(token.glyph(), expected_glyph);
            assert_eq!(token.status, expected_status);
            assert_eq!(token.bold, expected_bold);
            assert_eq!(token.glyph().width(), 1);
            assert!(!token.glyph().contains('\u{fe0f}'));
            assert!(!token.glyph().contains('\u{fe0e}'));
            spans.push(token.glyph_span());
        }
        assert_eq!(
            review_group_token(ReviewGroup::Acked),
            review_group_token(ReviewGroup::Posted)
        );

        assert_eq!(
            journal_event_token(JournalKind::PrOpened).tone,
            JournalEventTone::Status(SemanticStatus::OpenPullRequest)
        );
        assert_eq!(
            journal_event_token(JournalKind::IssueFiled).tone,
            JournalEventTone::Status(SemanticStatus::OpenIssue)
        );
        assert_eq!(
            journal_event_token(JournalKind::PrMerged).tone,
            JournalEventTone::Status(SemanticStatus::MergedPullRequest)
        );
        assert_eq!(
            journal_event_token(JournalKind::PrClosed).tone,
            JournalEventTone::Status(SemanticStatus::ClosedPullRequest)
        );
        assert_eq!(
            journal_event_token(JournalKind::ChecksFailing).tone,
            JournalEventTone::Status(SemanticStatus::Failed)
        );
        assert_eq!(
            journal_event_token(JournalKind::FlowAborted).tone,
            JournalEventTone::Status(SemanticStatus::Failed)
        );
        assert_eq!(
            journal_event_token(JournalKind::RestartResumed).tone,
            JournalEventTone::Status(SemanticStatus::Neutral)
        );
        assert_eq!(
            journal_event_token(JournalKind::TalkQueue).tone,
            JournalEventTone::Status(SemanticStatus::Queued)
        );
        assert_eq!(
            journal_event_token(JournalKind::OrchestratorNote).tone,
            JournalEventTone::Note
        );
        assert_eq!(
            journal_event_token(JournalKind::FlowStarted).tone,
            JournalEventTone::Activity
        );

        for kind in JournalKind::ALL {
            let token = journal_event_token(kind);
            assert_eq!(token.icon.width(), icons::WIDTH, "{kind:?}");
            assert!(!token.icon.contains('\u{fe0f}'), "{kind:?}");
            assert!(!token.icon.contains('\u{fe0e}'), "{kind:?}");
            spans.push(token.glyph_span());
        }

        for status in SemanticStatus::ALL {
            spans.push(Span::styled("● ", status.style()));
        }

        let width = u16::try_from(spans.len() * 2).unwrap();
        let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, width, 1));
        buffer.set_line(0, 0, &ratatui::text::Line::from(spans), width);
        moonlight::assert_buffer_contrast(&buffer, "semantic status and journal tokens");

        let mut light = buffer.clone();
        moonlight::Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut light);
        for x in 0..width {
            let dark_fg = buffer.cell((x, 0)).unwrap().fg;
            let light_fg = light.cell((x, 0)).unwrap().fg;
            assert_ne!(light_fg, dark_fg, "light theme recolours col {x}");
        }

        let mut colourless = buffer;
        moonlight::Look::Colourless.recolour(&mut colourless);
        for x in 0..width {
            assert_eq!(
                colourless.cell((x, 0)).unwrap().fg,
                Color::Reset,
                "colourless resets col {x}"
            );
        }
    }
}

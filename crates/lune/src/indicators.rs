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
    Completed,
    MergedPullRequest,
    ClosedPullRequest,
    DraftPullRequest,
    Queued,
    Hidden,
    Starting,
    ReadyToPost,
}

impl SemanticStatus {
    #[must_use]
    pub const fn hue(self) -> Hue {
        match self {
            Self::Waiting | Self::NeedsYou | Self::Held => Hue::Yellow,
            Self::OpenPullRequest | Self::Completed => Hue::Green,
            Self::MergedPullRequest => Hue::Mauve,
            Self::ClosedPullRequest => Hue::Red,
            Self::DraftPullRequest | Self::Queued | Self::Hidden => Hue::Mute,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusToken {
    pub glyph: &'static str,
    pub status: SemanticStatus,
    pub bold: bool,
}

impl StatusToken {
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
        OvernightOrderState::Queued => StatusToken {
            glyph: FLOW_QUEUED_GLYPH,
            status: SemanticStatus::Queued,
            bold: false,
        },
        OvernightOrderState::Held(_) => StatusToken {
            glyph: FLOW_PAUSED_GLYPH,
            status: SemanticStatus::Held,
            bold: false,
        },
        OvernightOrderState::Starting => StatusToken {
            glyph: IDLE_GLYPH,
            status: SemanticStatus::Starting,
            bold: true,
        },
        OvernightOrderState::Left(_) => StatusToken {
            glyph: FLOW_PAUSED_GLYPH,
            status: SemanticStatus::NeedsYou,
            bold: true,
        },
    }
}

#[must_use]
pub const fn review_group_token(group: ReviewGroup) -> StatusToken {
    match group {
        ReviewGroup::NeedsPass => StatusToken {
            glyph: WAITING_GLYPH,
            status: SemanticStatus::Waiting,
            bold: true,
        },
        ReviewGroup::Findings => StatusToken {
            glyph: IDLE_GLYPH,
            status: SemanticStatus::NeedsYou,
            bold: true,
        },
        ReviewGroup::ReadyToPost => StatusToken {
            glyph: FLOW_CONFIRM_MERGE_GLYPH,
            status: SemanticStatus::ReadyToPost,
            bold: true,
        },
        ReviewGroup::Posted | ReviewGroup::Acked => StatusToken {
            glyph: DONE_GLYPH,
            status: SemanticStatus::Completed,
            bold: false,
        },
        ReviewGroup::Hidden => StatusToken {
            glyph: ENDED_GLYPH,
            status: SemanticStatus::Hidden,
            bold: false,
        },
    }
}

#[must_use]
pub const fn journal_event_status(kind: JournalKind) -> Option<SemanticStatus> {
    match kind {
        JournalKind::AgentWaiting | JournalKind::NeedsYou | JournalKind::FlowPaused => {
            Some(SemanticStatus::Waiting)
        }
        JournalKind::AgentEnded
        | JournalKind::AgentStoppedWaiting
        | JournalKind::NeedsYouDone
        | JournalKind::FlowLanded
        | JournalKind::FlowDone
        | JournalKind::ChecksPassing => Some(SemanticStatus::Completed),
        JournalKind::PrOpened | JournalKind::IssueFiled => Some(SemanticStatus::OpenPullRequest),
        JournalKind::PrMerged => Some(SemanticStatus::MergedPullRequest),
        JournalKind::PrClosed
        | JournalKind::ChecksFailing
        | JournalKind::FlowAborted
        | JournalKind::FlowNotStarted => Some(SemanticStatus::ClosedPullRequest),
        JournalKind::RestartResumed | JournalKind::TalkQueue => Some(SemanticStatus::Queued),
        JournalKind::OrchestratorNote
        | JournalKind::OrchestratorEnded
        | JournalKind::FlowStarted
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
        | JournalKind::AutomationRunFinished
        | JournalKind::ReviewPosted
        | JournalKind::AckPosted => None,
    }
}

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
        IssueState::Open => (SemanticStatus::OpenPullRequest, ""),
        IssueState::Closed => (SemanticStatus::MergedPullRequest, "✓"),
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

        assert_eq!(SemanticStatus::Waiting.colour(), moonlight::YELLOW);
        assert_eq!(SemanticStatus::NeedsYou.colour(), moonlight::YELLOW);
        assert_eq!(SemanticStatus::Held.colour(), moonlight::YELLOW);
        assert_eq!(SemanticStatus::OpenPullRequest.colour(), moonlight::GREEN);
        assert_eq!(SemanticStatus::Completed.colour(), moonlight::GREEN);
        assert_eq!(SemanticStatus::MergedPullRequest.colour(), moonlight::MAUVE);
        assert_eq!(SemanticStatus::ClosedPullRequest.colour(), moonlight::RED);
        assert_eq!(SemanticStatus::DraftPullRequest.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Queued.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Hidden.colour(), moonlight::MUTE);
        assert_eq!(SemanticStatus::Starting.colour(), moonlight::ACCENT);
        assert_eq!(SemanticStatus::ReadyToPost.colour(), moonlight::ACCENT);

        let left = overnight_order_token(&OvernightOrderState::Left("stopped".to_owned()));
        assert_eq!(left.glyph, FLOW_PAUSED_GLYPH);
        assert_eq!(left.status.colour(), moonlight::YELLOW);
        assert!(left.bold);

        let starting = overnight_order_token(&OvernightOrderState::Starting);
        assert_eq!(starting.glyph, IDLE_GLYPH);
        assert_eq!(starting.status.colour(), moonlight::ACCENT);
        assert!(starting.bold);

        let queued = overnight_order_token(&OvernightOrderState::Queued);
        assert_eq!(queued.glyph, FLOW_QUEUED_GLYPH);
        assert_eq!(queued.status.colour(), moonlight::MUTE);
        assert!(!queued.bold);

        let held = overnight_order_token(&OvernightOrderState::Held("frozen".to_owned()));
        assert_eq!(held.glyph, FLOW_PAUSED_GLYPH);
        assert_eq!(held.status.colour(), moonlight::YELLOW);
        assert!(!held.bold);

        let needs_pass = review_group_token(ReviewGroup::NeedsPass);
        assert_eq!(needs_pass.glyph, WAITING_GLYPH);
        assert_eq!(needs_pass.status.colour(), moonlight::YELLOW);
        assert!(needs_pass.bold);

        let posted = review_group_token(ReviewGroup::Posted);
        let acked = review_group_token(ReviewGroup::Acked);
        assert_eq!(posted.glyph, DONE_GLYPH);
        assert_eq!(posted.status.colour(), moonlight::GREEN);
        assert_eq!(acked, posted);

        assert_eq!(
            journal_event_status(JournalKind::PrOpened),
            Some(SemanticStatus::OpenPullRequest)
        );
        assert_eq!(
            journal_event_status(JournalKind::PrMerged),
            Some(SemanticStatus::MergedPullRequest)
        );

        let spans = vec![
            left.glyph_span(),
            starting.glyph_span(),
            queued.glyph_span(),
            held.glyph_span(),
            needs_pass.glyph_span(),
            acked.glyph_span(),
        ];
        let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 20, 1));
        buffer.set_line(0, 0, &ratatui::text::Line::from(spans), 20);

        let mut light = buffer.clone();
        moonlight::Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut light);
        for x in 0..12 {
            let dark_fg = buffer.cell((x, 0)).unwrap().fg;
            let light_fg = light.cell((x, 0)).unwrap().fg;
            assert_ne!(light_fg, dark_fg, "light theme recolours col {x}");
        }

        let mut colourless = buffer;
        moonlight::Look::Colourless.recolour(&mut colourless);
        for x in 0..12 {
            assert_eq!(
                colourless.cell((x, 0)).unwrap().fg,
                Color::Reset,
                "colourless resets col {x}"
            );
        }
    }
}

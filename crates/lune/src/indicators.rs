use lune_protocol::github::{IssueNumber, IssueState, PullNumber, PullRequest, State, Verdict};
use luned::forwards::ForwardHealth;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::icons;
use crate::moonlight;

pub const LINEAR_ISSUE_COLOUR: Color = moonlight::BLUE;
const STALE_SUFFIX: &str = "~";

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
        let (colour, marker) = match self {
            Self::Open(_) => (moonlight::GREEN, None),
            Self::Draft(_) => (moonlight::MUTE, Some("◌")),
            Self::Merged => (moonlight::MAUVE, Some("✓")),
            Self::Closed => (moonlight::RED, Some("×")),
        };
        let style = Style::new().fg(colour);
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
    let (colour, marker) = match state {
        IssueState::Open => (moonlight::GREEN, ""),
        IssueState::Closed => (moonlight::MAUVE, "✓"),
    };
    Span::styled(format!("{number}{marker}"), Style::new().fg(colour))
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
        .add_modifier(Modifier::DIM)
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
            assert!(stale.style.add_modifier.contains(Modifier::DIM));
            assert!(stale.style.add_modifier.contains(Modifier::ITALIC));
        }

        let live_conflict = conflict_mark(false);
        assert_eq!(live_conflict.content.as_ref(), "≠");
        assert_eq!(live_conflict.style.fg, Some(moonlight::RED));

        let stale_conflict = conflict_mark(true);
        assert_eq!(stale_conflict.content.as_ref(), "≠~");
        assert_eq!(stale_conflict.style.fg, Some(moonlight::MUTE));
        assert!(stale_conflict.style.add_modifier.contains(Modifier::DIM));
        assert!(stale_conflict.style.add_modifier.contains(Modifier::ITALIC));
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
}

use lune_protocol::github::{IssueNumber, IssueState, PullNumber, Verdict};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::icons;
use crate::moonlight;

pub const LINEAR_ISSUE_COLOUR: Color = moonlight::BLUE;
const STALE_SUFFIX: &str = "~";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestState {
    Open,
    Draft,
    Merged,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "closed pull requests are filtered before display but modeled in the shared state enum"
        )
    )]
    Closed,
}

impl PullRequestState {
    #[must_use]
    pub const fn colour(self) -> Color {
        match self {
            PullRequestState::Open => moonlight::GREEN,
            PullRequestState::Draft => moonlight::MUTE,
            PullRequestState::Merged => moonlight::MAUVE,
            PullRequestState::Closed => moonlight::RED,
        }
    }

    #[must_use]
    pub const fn marker(self) -> &'static str {
        match self {
            PullRequestState::Open => "",
            PullRequestState::Draft => "◌",
            PullRequestState::Merged => "✓",
            PullRequestState::Closed => "×",
        }
    }
}

#[must_use]
pub fn pull_request_spans(number: PullNumber, state: PullRequestState) -> Vec<Span<'static>> {
    let colour = state.colour();
    let marker = state.marker();
    let mut spans = Vec::with_capacity(if marker.is_empty() { 2 } else { 3 });
    spans.push(Span::styled(icons::PULL_REQUEST, Style::new().fg(colour)));
    spans.push(Span::styled(
        number.get().to_string(),
        Style::new().fg(moonlight::MUTE),
    ));
    if !marker.is_empty() {
        spans.push(Span::styled(marker, Style::new().fg(colour)));
    }
    spans
}

#[must_use]
pub const fn issue_colour(state: IssueState) -> Color {
    match state {
        IssueState::Open => moonlight::GREEN,
        IssueState::Closed => moonlight::MAUVE,
    }
}

#[must_use]
pub const fn issue_marker(state: IssueState) -> &'static str {
    match state {
        IssueState::Open => "",
        IssueState::Closed => "✓",
    }
}

#[must_use]
pub fn github_issue_span(number: IssueNumber, state: IssueState) -> Span<'static> {
    let marker = issue_marker(state);
    Span::styled(
        format!("{number}{marker}"),
        Style::new().fg(issue_colour(state)),
    )
}

#[must_use]
pub fn linear_issue_span(key: impl Into<String>) -> Span<'static> {
    Span::styled(key.into(), Style::new().fg(LINEAR_ISSUE_COLOUR))
}

#[must_use]
pub const fn stale_style() -> Style {
    Style::new()
        .fg(moonlight::MUTE)
        .add_modifier(Modifier::DIM)
        .add_modifier(Modifier::ITALIC)
}

#[must_use]
pub fn verdict_mark(verdict: Verdict, stale: bool) -> Span<'static> {
    let shape = match verdict {
        Verdict::Failing => "✗",
        Verdict::Pending => "●",
        Verdict::Passing => "✓",
    };
    if stale {
        return Span::styled(format!("{shape}{STALE_SUFFIX}"), stale_style());
    }
    let colour = match verdict {
        Verdict::Failing => moonlight::RED,
        Verdict::Pending => moonlight::BLUE,
        Verdict::Passing => moonlight::GREEN,
    };
    Span::styled(shape, Style::new().fg(colour))
}

#[must_use]
pub fn conflict_mark(stale: bool) -> Span<'static> {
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
            pull_request_spans(number, state)
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect()
        };
        let open = text(PullRequestState::Open);
        let draft = text(PullRequestState::Draft);
        let merged = text(PullRequestState::Merged);
        let closed = text(PullRequestState::Closed);

        assert_eq!(open, format!("{}42", icons::PULL_REQUEST));
        assert_eq!(draft, format!("{}42◌", icons::PULL_REQUEST));
        assert_eq!(merged, format!("{}42✓", icons::PULL_REQUEST));
        assert_eq!(closed, format!("{}42×", icons::PULL_REQUEST));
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
}

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::ops::Range;
use std::time::SystemTime;

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::github::{IssuePage, PullPage};
use lune_protocol::program_status::Message;
use lune_protocol::v1 as api;
use luned::journal::Kind;
use luned::keys::SingleKeyShortcuts;
use luned::links::PageLink;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::agents;
use crate::dashboard::NeedTarget;
use crate::icons;
use crate::indicators;
use crate::machines::Machine;
use crate::moonlight;
use crate::sections::{self, DETAIL_INDENT, DONE_FOR, DOT, ENTRIES_MAX, Entry, Piece};
use crate::sidebar::{self, Place};
use crate::sweep::cells;

pub const RESOLVE_NEED: char = 'x';
pub const REFRESH: char = 'r';
pub const TOGGLE_ACTIVITY: char = 't';
pub const CYCLE_FILTER: char = 'c';
pub const ENDED_MAX: usize = 256;
pub const NO_INBOX: &str = "inbox clear";
pub const NO_ACTIVITY: &str = "no recent activity";
pub const NO_FILTERED_INBOX: &str = "no inbox items in filtered project";
pub const NO_FILTERED_ACTIVITY: &str = "no activity in filtered project";

const AGE_BUDGET: usize = 4;
const MIN_ACTIVITY_PREVIEW_CELLS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownKind(String);

impl UnknownKind {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let clean = sanitize_line(raw);
        (!clean.is_empty()).then_some(Self(clean))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    Known(Kind),
    Unknown(UnknownKind),
    Unspecified,
}

impl EventKind {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let clean = sanitize_line(raw);
        if clean.is_empty() {
            return EventKind::Unspecified;
        }
        match clean.parse::<Kind>() {
            Ok(kind) => EventKind::Known(kind),
            Err(_) => EventKind::Unknown(UnknownKind(clean)),
        }
    }

    #[must_use]
    pub const fn is_agent_ended(&self) -> bool {
        matches!(self, EventKind::Known(Kind::AgentEnded))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            EventKind::Known(kind) => kind.name(),
            EventKind::Unknown(kind) => kind.as_str(),
            EventKind::Unspecified => "",
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            EventKind::Known(kind) => kind.name().replace('_', " "),
            EventKind::Unknown(kind) => kind.as_str().replace('_', " "),
            EventKind::Unspecified => "event".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InboxMode {
    #[default]
    Inbox,
    Activity(ActivityFilter),
}

impl InboxMode {
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            InboxMode::Inbox => InboxMode::Activity(ActivityFilter::All),
            InboxMode::Activity(_) => InboxMode::Inbox,
        }
    }

    #[must_use]
    pub const fn cycle_filter(self) -> Option<Self> {
        match self {
            InboxMode::Inbox => None,
            InboxMode::Activity(filter) => Some(InboxMode::Activity(filter.next())),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActivityFilter {
    #[default]
    All,
    Agents,
    Flows,
    PullRequests,
    Reviews,
}

impl ActivityFilter {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            ActivityFilter::All => ActivityFilter::Agents,
            ActivityFilter::Agents => ActivityFilter::Flows,
            ActivityFilter::Flows => ActivityFilter::PullRequests,
            ActivityFilter::PullRequests => ActivityFilter::Reviews,
            ActivityFilter::Reviews => ActivityFilter::All,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ActivityFilter::All => "All",
            ActivityFilter::Agents => "Agents",
            ActivityFilter::Flows => "Flows",
            ActivityFilter::PullRequests => "PRs",
            ActivityFilter::Reviews => "Reviews",
        }
    }

    #[must_use]
    pub const fn matches(self, kind: &EventKind) -> bool {
        match self {
            ActivityFilter::All => true,
            ActivityFilter::Agents
            | ActivityFilter::Flows
            | ActivityFilter::PullRequests
            | ActivityFilter::Reviews => match ActivityBucket::of(kind) {
                ActivityBucket::Agents => matches!(self, ActivityFilter::Agents),
                ActivityBucket::Flows => matches!(self, ActivityFilter::Flows),
                ActivityBucket::PullRequests => matches!(self, ActivityFilter::PullRequests),
                ActivityBucket::Reviews => matches!(self, ActivityFilter::Reviews),
                ActivityBucket::Other => false,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityBucket {
    Agents,
    Flows,
    PullRequests,
    Reviews,
    Other,
}

impl ActivityBucket {
    const fn of(kind: &EventKind) -> Self {
        match kind {
            EventKind::Known(known) => match known {
                Kind::AgentWaiting
                | Kind::AgentStoppedWaiting
                | Kind::AgentEnded
                | Kind::OrchestratorNote
                | Kind::OrchestratorEnded => ActivityBucket::Agents,
                Kind::FlowStarted
                | Kind::FlowNotStarted
                | Kind::StepStarted
                | Kind::FlowPaused
                | Kind::FlowResumed
                | Kind::FlowRetried
                | Kind::FlowSwitched
                | Kind::FlowTakenOver
                | Kind::FlowAborted
                | Kind::FlowLanded
                | Kind::FlowDone
                | Kind::StepReported
                | Kind::AutomationCreated
                | Kind::AutomationUpdated
                | Kind::AutomationRemoved
                | Kind::AutomationRunStarted
                | Kind::AutomationRunFinished => ActivityBucket::Flows,
                Kind::PrOpened
                | Kind::ChecksFailing
                | Kind::ChecksPassing
                | Kind::PrMerged
                | Kind::PrClosed
                | Kind::PrCommented
                | Kind::PrReviewed
                | Kind::IssueFiled => ActivityBucket::PullRequests,
                Kind::ReviewPosted | Kind::AckPosted => ActivityBucket::Reviews,
                Kind::NeedsYou | Kind::NeedsYouDone | Kind::RestartResumed | Kind::TalkQueue => {
                    ActivityBucket::Other
                }
            },
            EventKind::Unknown(_) | EventKind::Unspecified => ActivityBucket::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedEvent {
    pub at: SystemTime,
    pub kind: EventKind,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub agent: Option<String>,
    pub preview: String,
    pub link: Option<PageLink>,
}

#[must_use]
pub fn ended_of_api(response: &api::JournalResponse, wall: SystemTime) -> Vec<EndedEvent> {
    let cutoff = wall.checked_sub(DONE_FOR);
    let mut parsed: Vec<EndedEvent> = response
        .events
        .iter()
        .filter_map(|event| {
            let at = event.at.and_then(|at| SystemTime::try_from(at).ok())?;
            if let Some(cutoff) = cutoff
                && at < cutoff
            {
                return None;
            }
            let kind = EventKind::parse(&event.kind);
            let preview = event_preview(&kind, event);
            let link = event_link(event);
            Some(EndedEvent {
                at,
                kind,
                project: clean_opt(event.project.as_deref()),
                worktree: clean_opt(event.worktree.as_deref()),
                agent: clean_opt(event.agent.as_deref()),
                preview,
                link,
            })
        })
        .collect();
    parsed.sort_by_key(|event| Reverse(event.at));

    let mut kept = Vec::with_capacity(parsed.len().min(ENTRIES_MAX));
    let mut all_kept = 0usize;
    let mut ended_kept = 0usize;
    let mut agents_kept = 0usize;
    let mut flows_kept = 0usize;
    let mut prs_kept = 0usize;
    let mut reviews_kept = 0usize;
    for event in parsed {
        let bucket = ActivityBucket::of(&event.kind);
        let bucket_needs_more = match bucket {
            ActivityBucket::Agents => agents_kept < ENDED_MAX,
            ActivityBucket::Flows => flows_kept < ENDED_MAX,
            ActivityBucket::PullRequests => prs_kept < ENDED_MAX,
            ActivityBucket::Reviews => reviews_kept < ENDED_MAX,
            ActivityBucket::Other => false,
        };
        let ended_needs_more = event.kind.is_agent_ended() && ended_kept < ENDED_MAX;
        let all_needs_more = all_kept < ENTRIES_MAX;
        if !all_needs_more && !bucket_needs_more && !ended_needs_more {
            continue;
        }
        if all_needs_more {
            all_kept += 1;
        }
        if event.kind.is_agent_ended() {
            ended_kept = ended_kept.saturating_add(1);
        }
        match bucket {
            ActivityBucket::Agents => agents_kept = agents_kept.saturating_add(1),
            ActivityBucket::Flows => flows_kept = flows_kept.saturating_add(1),
            ActivityBucket::PullRequests => prs_kept = prs_kept.saturating_add(1),
            ActivityBucket::Reviews => reviews_kept = reviews_kept.saturating_add(1),
            ActivityBucket::Other => {}
        }
        kept.push(event);
    }
    assert!(
        kept.len() <= ENTRIES_MAX + 5 * ENDED_MAX,
        "retained journal events stay bounded"
    );
    kept
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(sanitize_line).filter(|s| !s.is_empty())
}

fn compact_pr(raw: &str) -> String {
    PullPage::parse(raw).map_or_else(|_| raw.to_owned(), |page| page.number().to_string())
}

fn compact_issue(raw: &str) -> String {
    IssuePage::parse(raw).map_or_else(|_| raw.to_owned(), |page| page.label())
}

fn event_link(event: &api::JournalEvent) -> Option<PageLink> {
    clean_opt(event.pr.as_deref())
        .and_then(|raw| PullPage::parse(&raw).ok())
        .and_then(|page| PageLink::of_pull(&page))
        .or_else(|| {
            clean_opt(event.issue.as_deref())
                .and_then(|raw| IssuePage::parse(&raw).ok())
                .and_then(|page| PageLink::of_issue(&page))
        })
}

fn event_preview(kind: &EventKind, event: &api::JournalEvent) -> String {
    let flow = clean_opt(event.flow.as_deref());
    let step = clean_opt(event.step.as_deref());
    let pr = clean_opt(event.pr.as_deref()).map(|raw| compact_pr(&raw));
    let issue = clean_opt(event.issue.as_deref()).map(|raw| compact_issue(&raw));
    let title = clean_opt(event.title.as_deref());
    let need = clean_opt(event.need.as_deref());
    let reason = clean_opt(event.reason.as_deref());
    let detail = clean_opt(event.detail.as_deref());
    let action = clean_opt(event.action.as_deref());

    let mut named = Vec::new();
    for (prefix, field) in [
        ("flow ", flow.as_deref()),
        ("step ", step.as_deref()),
        ("", pr.as_deref()),
        ("", title.as_deref()),
        ("", issue.as_deref()),
        ("need ", need.as_deref()),
    ] {
        if let Some(field) = field {
            named.push(format!("{prefix}{field}"));
        }
    }
    let told = match (reason, detail) {
        (Some(reason), Some(detail)) => Some(format!("{reason}: {detail}")),
        (Some(told), None) | (None, Some(told)) => Some(told),
        (None, None) => None,
    };

    let mut parts = Vec::new();
    if !named.is_empty() {
        parts.push(named.join(" "));
    }
    if let Some(told) = told {
        parts.push(told);
    }
    if let Some(action) = action {
        parts.push(format!("do: {action}"));
    }
    if !parts.is_empty() {
        return parts.join(" — ");
    }
    if kind.is_agent_ended() {
        "ended".to_owned()
    } else {
        kind.label()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InboxGroup {
    NeedsYou,
    Waiting,
    Finished,
    Activity,
}

impl InboxGroup {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            InboxGroup::NeedsYou => "Needs you",
            InboxGroup::Waiting => "Waiting",
            InboxGroup::Finished => "Finished",
            InboxGroup::Activity => "Activity",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitingSeverity {
    Blocked,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AgentIdentity {
    pub terminal: Option<TerminalKey>,
    pub pid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboxKey {
    Need {
        on: Machine,
        id: NonZeroU32,
    },
    Waiting {
        on: Machine,
        identity: AgentIdentity,
        ordinal: usize,
    },
    FinishedView {
        on: Machine,
        identity: AgentIdentity,
        ordinal: usize,
    },
    FinishedEnded {
        on: Machine,
        at: SystemTime,
        ordinal: usize,
    },
    Activity {
        on: Machine,
        at: SystemTime,
        ordinal: usize,
    },
}

#[derive(Clone, Debug)]
enum InboxKind {
    Need {
        id: NonZeroU32,
        since: Option<SystemTime>,
    },
    Waiting {
        identity: AgentIdentity,
        ordinal: usize,
        worktree: Option<String>,
        agent: String,
        harness: Option<Harness>,
        severity: WaitingSeverity,
        since: Option<SystemTime>,
    },
    FinishedView {
        identity: AgentIdentity,
        ordinal: usize,
        worktree: Option<String>,
        agent: String,
        harness: Option<Harness>,
        since: Option<SystemTime>,
    },
    FinishedEnded {
        at: SystemTime,
        ordinal: usize,
        worktree: Option<String>,
        agent: Option<String>,
        link: Option<PageLink>,
    },
    Activity {
        at: SystemTime,
        ordinal: usize,
        kind: EventKind,
        worktree: Option<String>,
        agent: Option<String>,
        link: Option<PageLink>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenTarget<'a> {
    Place(&'a Place),
    Link(&'a PageLink),
}

#[derive(Clone, Debug)]
pub struct InboxEntry {
    on: Machine,
    machine: Option<String>,
    project: String,
    preview: String,
    place: Option<Place>,
    kind: InboxKind,
}

impl InboxEntry {
    #[must_use]
    pub const fn counts_in_badge(&self) -> bool {
        matches!(
            self.kind,
            InboxKind::Need { .. } | InboxKind::Waiting { .. }
        )
    }

    #[must_use]
    pub fn need_target(&self) -> Option<NeedTarget> {
        match self.kind {
            InboxKind::Need { id, .. } => Some(NeedTarget {
                on: self.on.clone(),
                id,
            }),
            InboxKind::Waiting { .. }
            | InboxKind::FinishedView { .. }
            | InboxKind::FinishedEnded { .. }
            | InboxKind::Activity { .. } => None,
        }
    }

    #[must_use]
    pub fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    #[must_use]
    pub fn link(&self) -> Option<&PageLink> {
        match &self.kind {
            InboxKind::FinishedEnded { link, .. } | InboxKind::Activity { link, .. } => {
                link.as_ref()
            }
            InboxKind::Need { .. } | InboxKind::Waiting { .. } | InboxKind::FinishedView { .. } => {
                None
            }
        }
    }

    #[must_use]
    pub fn open_target(&self) -> Option<OpenTarget<'_>> {
        if let Some(place) = self.place.as_ref() {
            Some(OpenTarget::Place(place))
        } else {
            self.link().map(OpenTarget::Link)
        }
    }

    #[must_use]
    pub fn on(&self) -> &Machine {
        &self.on
    }

    #[must_use]
    pub const fn inbox_group(&self) -> InboxGroup {
        match self.kind {
            InboxKind::Need { .. } => InboxGroup::NeedsYou,
            InboxKind::Waiting { .. } => InboxGroup::Waiting,
            InboxKind::FinishedView { .. } | InboxKind::FinishedEnded { .. } => {
                InboxGroup::Finished
            }
            InboxKind::Activity { .. } => InboxGroup::Activity,
        }
    }

    #[must_use]
    pub fn since(&self) -> Option<SystemTime> {
        match self.kind {
            InboxKind::Need { since, .. }
            | InboxKind::Waiting { since, .. }
            | InboxKind::FinishedView { since, .. } => since,
            InboxKind::FinishedEnded { at, .. } | InboxKind::Activity { at, .. } => Some(at),
        }
    }

    fn worktree(&self) -> Option<&str> {
        match &self.kind {
            InboxKind::Need { .. } => None,
            InboxKind::Waiting { worktree, .. }
            | InboxKind::FinishedView { worktree, .. }
            | InboxKind::FinishedEnded { worktree, .. }
            | InboxKind::Activity { worktree, .. } => worktree.as_deref(),
        }
    }

    fn agent(&self) -> Option<&str> {
        match &self.kind {
            InboxKind::Need { .. } => None,
            InboxKind::Waiting { agent, .. } | InboxKind::FinishedView { agent, .. } => {
                Some(agent.as_str())
            }
            InboxKind::FinishedEnded { agent, .. } | InboxKind::Activity { agent, .. } => {
                agent.as_deref()
            }
        }
    }

    fn activity_kind(&self) -> Option<&EventKind> {
        match &self.kind {
            InboxKind::Activity { kind, .. } => Some(kind),
            InboxKind::Need { .. }
            | InboxKind::Waiting { .. }
            | InboxKind::FinishedView { .. }
            | InboxKind::FinishedEnded { .. } => None,
        }
    }

    fn title_text(&self) -> String {
        let mut base = match self.worktree() {
            Some(worktree) if !worktree.is_empty() && worktree != self.project => {
                format!("{}/{worktree}", self.project)
            }
            _ => self.project.clone(),
        };
        if let Some(machine) = &self.machine {
            base.push_str(DOT);
            base.push_str(machine);
        }
        base
    }

    fn glyph(&self) -> Span<'static> {
        match &self.kind {
            InboxKind::Need { .. } => Span::styled(
                format!("{} ", icons::INBOX),
                Style::new()
                    .fg(moonlight::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
            InboxKind::Waiting {
                harness, severity, ..
            } => {
                let color = match severity {
                    WaitingSeverity::Error => moonlight::RED,
                    WaitingSeverity::Blocked => moonlight::YELLOW,
                };
                let icon = harness.map_or(icons::INBOX, icons::harness);
                Span::styled(
                    format!("{icon} "),
                    Style::new().fg(color).add_modifier(Modifier::BOLD),
                )
            }
            InboxKind::FinishedView { harness, .. } => {
                let icon = harness.map_or(icons::INBOX, icons::harness);
                Span::styled(format!("{icon} "), Style::new().fg(moonlight::GREEN))
            }
            InboxKind::FinishedEnded { .. } => Span::styled(
                format!("{} ", icons::INBOX),
                Style::new().fg(moonlight::GREEN),
            ),
            InboxKind::Activity { kind, .. } => activity_glyph(kind),
        }
    }

    fn display_preview(&self, room: usize) -> String {
        assert!(room > 0, "the preview needs at least one cell");
        match self.kind {
            InboxKind::Waiting {
                severity: WaitingSeverity::Error,
                ..
            } => {
                let error = "Error";
                let preview = if self
                    .preview
                    .get(..error.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(error))
                {
                    Cow::Borrowed(self.preview.as_str())
                } else {
                    Cow::Owned(format!("{error}: {}", self.preview))
                };
                if room <= cells(error) && cells(&preview) > room {
                    return if room == 1 {
                        indicators::FAILED_GLYPH.to_owned()
                    } else {
                        format!("{}…", indicators::FAILED_GLYPH)
                    };
                }
                sidebar::cut(&preview, room)
            }
            InboxKind::Need { .. }
            | InboxKind::Waiting {
                severity: WaitingSeverity::Blocked,
                ..
            }
            | InboxKind::FinishedView { .. }
            | InboxKind::FinishedEnded { .. }
            | InboxKind::Activity { .. } => sidebar::cut(&self.preview, room),
        }
    }

    fn preview_style(&self) -> Style {
        match &self.kind {
            InboxKind::Waiting {
                severity: WaitingSeverity::Error,
                ..
            } => Style::new().fg(moonlight::RED),
            InboxKind::Need { .. }
            | InboxKind::Waiting {
                severity: WaitingSeverity::Blocked,
                ..
            } => Style::new().fg(moonlight::YELLOW),
            InboxKind::FinishedView { .. } | InboxKind::FinishedEnded { .. } => {
                Style::new().fg(moonlight::MUTE)
            }
            InboxKind::Activity { kind, .. } => activity_preview_style(kind),
        }
    }
}

fn activity_glyph(kind: &EventKind) -> Span<'static> {
    match kind {
        EventKind::Known(known) => indicators::journal_event_token(*known).glyph_span(),
        EventKind::Unknown(_) | EventKind::Unspecified => Span::styled(
            format!("{} ", icons::WORKTREE),
            indicators::SemanticStatus::Neutral.style(),
        ),
    }
}

fn activity_preview_style(kind: &EventKind) -> Style {
    match kind {
        EventKind::Known(known) => indicators::journal_event_token(*known).preview_style(),
        EventKind::Unknown(_) | EventKind::Unspecified => {
            indicators::SemanticStatus::Neutral.style()
        }
    }
}

impl Entry for InboxEntry {
    type Key = InboxKey;
    type Group = InboxGroup;

    fn key(&self) -> InboxKey {
        match &self.kind {
            InboxKind::Need { id, .. } => InboxKey::Need {
                on: self.on.clone(),
                id: *id,
            },
            InboxKind::Waiting {
                identity, ordinal, ..
            } => InboxKey::Waiting {
                on: self.on.clone(),
                identity: identity.clone(),
                ordinal: *ordinal,
            },
            InboxKind::FinishedView {
                identity, ordinal, ..
            } => InboxKey::FinishedView {
                on: self.on.clone(),
                identity: identity.clone(),
                ordinal: *ordinal,
            },
            InboxKind::FinishedEnded { at, ordinal, .. } => InboxKey::FinishedEnded {
                on: self.on.clone(),
                at: *at,
                ordinal: *ordinal,
            },
            InboxKind::Activity { at, ordinal, .. } => InboxKey::Activity {
                on: self.on.clone(),
                at: *at,
                ordinal: *ordinal,
            },
        }
    }

    fn group(&self) -> InboxGroup {
        self.inbox_group()
    }

    fn heading(group: &InboxGroup) -> Option<String> {
        match group {
            InboxGroup::Activity => None,
            InboxGroup::NeedsYou | InboxGroup::Waiting | InboxGroup::Finished => {
                Some(group.name().to_owned())
            }
        }
    }

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>> {
        let glyph = self.glyph();
        let title = self.title_text();
        let title_style = match self.inbox_group() {
            InboxGroup::NeedsYou | InboxGroup::Waiting => Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
            InboxGroup::Finished | InboxGroup::Activity => Style::new().fg(moonlight::TEXT),
        };
        let mut lines = sections::named_lines(&glyph, &title, title_style, width);
        let mute = Style::new().fg(moonlight::MUTE);
        let indent = Line::raw(" ".repeat(DETAIL_INDENT));
        let available = width.saturating_sub(DETAIL_INDENT);
        let since = self.since();
        let dot_cells = cells(DOT);
        let age_reserve = if since.is_some() && available > dot_cells + AGE_BUDGET {
            dot_cells + AGE_BUDGET
        } else {
            0
        };
        let mut detail_pieces = Vec::new();
        let content_room = available.saturating_sub(age_reserve);
        let agent_reserve = self
            .agent()
            .filter(|agent| !agent.is_empty())
            .and_then(|agent| {
                let reserve = cells(agent) + dot_cells;
                (content_room > reserve).then_some((agent, reserve))
            });
        let after_agent = agent_reserve.map_or(content_room, |(_, reserve)| content_room - reserve);
        let label_reserve = self
            .activity_kind()
            .map(EventKind::label)
            .filter(|label| label != &self.preview)
            .and_then(|label| {
                let reserve = cells(&label) + dot_cells;
                (after_agent >= reserve + MIN_ACTIVITY_PREVIEW_CELLS).then_some((label, reserve))
            });
        let preview_room = label_reserve
            .as_ref()
            .map_or(after_agent, |(_, reserve)| after_agent - *reserve)
            .max(1);
        let preview = self.display_preview(preview_room);
        if let Some((label, _)) = label_reserve {
            detail_pieces.push(Piece::shed(label, mute));
        }
        if let Some((agent, _)) = agent_reserve {
            detail_pieces.push(Piece::kept(agent.to_owned(), mute));
        }
        detail_pieces.push(Piece::kept(preview, self.preview_style()));
        if let Some(since) = since {
            detail_pieces.push(Piece::shed(sidebar::age(since, wall), mute));
        }
        lines.extend(sections::pieced(detail_pieces, DOT, indent, width));
        lines
    }

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
        let since = self.since()?;
        (lines.len() > 1).then(|| (lines.end - 1, since))
    }
}

pub struct NeedInput<'a> {
    pub on: Machine,
    pub machine: Option<String>,
    pub id: NonZeroU32,
    pub need: &'a api::Need,
    pub place: Option<Place>,
}

pub struct AgentInput<'a> {
    pub on: Machine,
    pub machine: Option<String>,
    pub agent: &'a api::Agent,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub place: Option<Place>,
}

pub struct EndedInput<'a> {
    pub on: Machine,
    pub machine: Option<String>,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub event: &'a EndedEvent,
    pub place: Option<Place>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentEntryKind {
    Waiting(WaitingSeverity),
    Finished,
}

#[derive(Default)]
struct AgentEntries {
    waiting: Vec<InboxEntry>,
    waiting_ordinals: HashMap<(Machine, AgentIdentity), usize>,
    finished: Vec<InboxEntry>,
    finished_ordinals: HashMap<(Machine, AgentIdentity), usize>,
}

impl AgentEntries {
    fn push(
        &mut self,
        input: AgentInput<'_>,
        since: Option<SystemTime>,
        kind: AgentEntryKind,
        message: Option<&Message>,
        fallback: impl FnOnce() -> String,
    ) {
        let harness = agents::of(input.agent);
        let agent = agent_label(input.agent, harness);
        let identity = AgentIdentity {
            terminal: input
                .agent
                .terminal
                .as_ref()
                .and_then(|raw| TerminalKey::of(raw).ok()),
            pid: input.agent.pid,
        };
        let project = input
            .project
            .filter(|project| !project.is_empty())
            .unwrap_or_else(|| "unplaced".to_owned());
        let preview = message
            .map(|message| sanitize_line(message.as_str()))
            .filter(|preview| !preview.is_empty())
            .unwrap_or_else(fallback);
        assert!(!project.is_empty(), "agent inbox entry has a project");
        assert!(!preview.is_empty(), "agent inbox entry has a preview");

        let (entries, entry_kind) = match kind {
            AgentEntryKind::Waiting(severity) => {
                let ordinal = Self::next_ordinal(&mut self.waiting_ordinals, &input.on, &identity);
                (
                    &mut self.waiting,
                    InboxKind::Waiting {
                        identity,
                        ordinal,
                        worktree: input.worktree,
                        agent,
                        harness,
                        severity,
                        since,
                    },
                )
            }
            AgentEntryKind::Finished => {
                let ordinal = Self::next_ordinal(&mut self.finished_ordinals, &input.on, &identity);
                (
                    &mut self.finished,
                    InboxKind::FinishedView {
                        identity,
                        ordinal,
                        worktree: input.worktree,
                        agent,
                        harness,
                        since,
                    },
                )
            }
        };
        entries.push(InboxEntry {
            on: input.on,
            machine: input.machine,
            project,
            preview,
            place: input.place,
            kind: entry_kind,
        });
    }

    fn next_ordinal(
        ordinals: &mut HashMap<(Machine, AgentIdentity), usize>,
        on: &Machine,
        identity: &AgentIdentity,
    ) -> usize {
        let slot = ordinals.entry((on.clone(), identity.clone())).or_insert(0);
        let ordinal = *slot;
        assert!(
            ordinal < usize::MAX,
            "agent ordinal count stays within usize"
        );
        *slot = ordinal + 1;
        ordinal
    }
}

#[must_use]
pub fn assemble(
    needs: Vec<NeedInput<'_>>,
    agents_in: Vec<AgentInput<'_>>,
    ended: Vec<EndedInput<'_>>,
    wall: SystemTime,
) -> Vec<InboxEntry> {
    let mut need_entries: Vec<InboxEntry> = needs
        .into_iter()
        .map(|input| {
            let project = sanitize_line(&input.need.project);
            let project = if project.is_empty() {
                "main".to_owned()
            } else {
                project
            };
            let what = sanitize_line(&input.need.what);
            let action = sanitize_line(&input.need.action);
            let preview = match (what.is_empty(), action.is_empty()) {
                (false, false) => format!("{what} — {action}"),
                (false, true) => what,
                (true, false) => action,
                (true, true) => "needs your attention".to_owned(),
            };
            let since = input
                .need
                .since
                .and_then(|since| SystemTime::try_from(since).ok());
            InboxEntry {
                on: input.on,
                machine: input.machine,
                project,
                preview,
                place: input.place,
                kind: InboxKind::Need {
                    id: input.id,
                    since,
                },
            }
        })
        .collect();
    need_entries.sort_by_key(|entry| Reverse(entry.since()));

    let cutoff = wall.checked_sub(DONE_FOR);
    let mut agent_entries = AgentEntries::default();

    for input in agents_in {
        let status = AgentStatus::of_api(input.agent);
        let since = input
            .agent
            .status_since
            .and_then(|at| SystemTime::try_from(at).ok());

        match status {
            AgentStatus::Blocked { reason, message } => {
                agent_entries.push(
                    input,
                    since,
                    AgentEntryKind::Waiting(WaitingSeverity::Blocked),
                    message.as_ref(),
                    || blocked_phrase(&reason),
                );
            }
            AgentStatus::Error { message } => {
                agent_entries.push(
                    input,
                    since,
                    AgentEntryKind::Waiting(WaitingSeverity::Error),
                    message.as_ref(),
                    || "errored".to_owned(),
                );
            }
            AgentStatus::Done { message } => {
                if let (Some(cutoff), Some(at)) = (cutoff, since)
                    && at < cutoff
                {
                    continue;
                }
                agent_entries.push(
                    input,
                    since,
                    AgentEntryKind::Finished,
                    message.as_ref(),
                    || "done".to_owned(),
                );
            }
            AgentStatus::Working
            | AgentStatus::Idle
            | AgentStatus::Stopped
            | AgentStatus::Shell
            | AgentStatus::Other(_)
            | AgentStatus::Unreported => {}
        }
    }

    let AgentEntries {
        waiting: mut waiting_entries,
        finished: mut finished_entries,
        ..
    } = agent_entries;
    let mut ended_ordinals: HashMap<(Machine, SystemTime), usize> = HashMap::new();

    for input in ended {
        if !input.event.kind.is_agent_ended() {
            continue;
        }
        if let Some(cutoff) = cutoff
            && input.event.at < cutoff
        {
            continue;
        }
        let slot = ended_ordinals
            .entry((input.on.clone(), input.event.at))
            .or_insert(0);
        let ordinal = *slot;
        *slot += 1;
        let project = input
            .project
            .or_else(|| input.event.project.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "agent".to_owned());
        let worktree = input
            .worktree
            .or_else(|| input.event.worktree.clone())
            .filter(|s| !s.is_empty());
        finished_entries.push(InboxEntry {
            on: input.on,
            machine: input.machine,
            project,
            preview: input.event.preview.clone(),
            place: input.place,
            kind: InboxKind::FinishedEnded {
                at: input.event.at,
                ordinal,
                worktree,
                agent: input.event.agent.clone(),
                link: input.event.link.clone(),
            },
        });
    }

    waiting_entries.sort_by_key(|entry| Reverse(entry.since()));
    finished_entries.sort_by_key(|entry| Reverse(entry.since()));

    let mut entries = Vec::with_capacity(
        (need_entries.len() + waiting_entries.len() + finished_entries.len()).min(ENTRIES_MAX),
    );
    for entry in need_entries
        .into_iter()
        .chain(waiting_entries)
        .chain(finished_entries)
    {
        if entries.len() >= ENTRIES_MAX {
            break;
        }
        entries.push(entry);
    }
    assert!(
        entries.len() <= ENTRIES_MAX,
        "assembled inbox entries stay bounded"
    );
    entries
}

#[must_use]
pub fn badge_count(needs: &[NeedInput<'_>], agents_in: &[AgentInput<'_>]) -> usize {
    let waiting = agents_in
        .iter()
        .filter(|input| {
            matches!(
                AgentStatus::of_api(input.agent),
                AgentStatus::Blocked { .. } | AgentStatus::Error { .. }
            )
        })
        .count();
    (needs.len() + waiting).min(ENTRIES_MAX)
}

#[must_use]
pub fn assemble_activity(
    events: Vec<EndedInput<'_>>,
    filter: ActivityFilter,
    wall: SystemTime,
) -> Vec<InboxEntry> {
    let cutoff = wall.checked_sub(DONE_FOR);
    let mut ordinals: HashMap<(Machine, SystemTime), usize> = HashMap::new();
    let mut entries = Vec::new();
    for input in events {
        if let Some(cutoff) = cutoff
            && input.event.at < cutoff
        {
            continue;
        }
        if !filter.matches(&input.event.kind) {
            continue;
        }
        let slot = ordinals
            .entry((input.on.clone(), input.event.at))
            .or_insert(0);
        let ordinal = *slot;
        *slot += 1;
        let project = input
            .project
            .or_else(|| input.event.project.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| input.event.kind.label());
        let worktree = input
            .worktree
            .or_else(|| input.event.worktree.clone())
            .filter(|s| !s.is_empty());
        entries.push(InboxEntry {
            on: input.on,
            machine: input.machine,
            project,
            preview: input.event.preview.clone(),
            place: input.place,
            kind: InboxKind::Activity {
                at: input.event.at,
                ordinal,
                kind: input.event.kind.clone(),
                worktree,
                agent: input.event.agent.clone(),
                link: input.event.link.clone(),
            },
        });
    }
    entries.sort_by_key(|entry| Reverse(entry.since()));
    entries.truncate(ENTRIES_MAX);
    entries
}

#[must_use]
fn shortcut_key(
    plain: char,
    action: crate::actions::Action,
    shortcuts: SingleKeyShortcuts,
) -> String {
    let label = match shortcuts {
        SingleKeyShortcuts::Enabled | SingleKeyShortcuts::Alt => {
            crate::menu::single_key_label(crate::menu::Label::char(plain), shortcuts)
        }
        SingleKeyShortcuts::Disabled => crate::menu::space_keys(action),
    };
    assert_ne!(label, "", "shortcut key hint is never empty");
    label
}

#[must_use]
pub fn empty_message(
    mode: InboxMode,
    filtered: bool,
    shortcuts: SingleKeyShortcuts,
) -> Cow<'static, str> {
    match mode {
        InboxMode::Inbox => Cow::Borrowed(if filtered {
            NO_FILTERED_INBOX
        } else {
            NO_INBOX
        }),
        InboxMode::Activity(ActivityFilter::All) => Cow::Borrowed(if filtered {
            NO_FILTERED_ACTIVITY
        } else {
            NO_ACTIVITY
        }),
        InboxMode::Activity(filter) => {
            let cycle = shortcut_key(
                CYCLE_FILTER,
                crate::actions::Action::InboxCycleActivityFilter,
                shortcuts,
            );
            if filtered {
                Cow::Owned(format!(
                    "no {} activity in filtered project · press {cycle} to switch filter",
                    filter.name()
                ))
            } else {
                Cow::Owned(format!(
                    "no {} activity · press {cycle} to switch filter",
                    filter.name()
                ))
            }
        }
    }
}

#[must_use]
pub fn activity_headers(
    filter: ActivityFilter,
    shortcuts: SingleKeyShortcuts,
    offline: &[String],
    journal_errors: &[(String, String)],
) -> Vec<String> {
    let cycle = shortcut_key(
        CYCLE_FILTER,
        crate::actions::Action::InboxCycleActivityFilter,
        shortcuts,
    );
    let toggle = shortcut_key(
        TOGGLE_ACTIVITY,
        crate::actions::Action::InboxToggleActivity,
        shortcuts,
    );
    let mut lines = vec![format!(
        "Activity · {} · {cycle} filter · {toggle} inbox",
        filter.name()
    )];
    lines.extend(offline_headers(offline, journal_errors));
    lines
}

#[must_use]
pub fn offline_headers(offline: &[String], journal_errors: &[(String, String)]) -> Vec<String> {
    let mut lines = Vec::new();
    if !offline.is_empty() {
        lines.push(format!("offline: {}", offline.join(", ")));
    }
    for (machine, why) in journal_errors {
        let clean = sanitize_line(why);
        if clean.is_empty() {
            lines.push(format!("{machine}: journal unavailable"));
        } else {
            lines.push(format!("{machine}: {clean}"));
        }
    }
    lines
}

fn blocked_phrase(reason: &BlockedReason) -> String {
    match reason {
        BlockedReason::Permission => "asks permission".to_owned(),
        BlockedReason::Question => "asks a question".to_owned(),
        BlockedReason::Auth => "needs sign-in".to_owned(),
        BlockedReason::Dialog => "dialog open".to_owned(),
        BlockedReason::Other(word) => {
            let clean = sanitize_line(word.as_str());
            if clean.is_empty() {
                "waits for input".to_owned()
            } else {
                clean
            }
        }
        BlockedReason::Unspecified => "waits for input".to_owned(),
    }
}

fn agent_label(agent: &api::Agent, harness: Option<Harness>) -> String {
    let named = agent.name.as_ref();
    let given = named.and_then(|name| name.given());
    let auto = named.and_then(|name| name.auto());
    let topic = agent.live_topic();
    let program = harness
        .map(Harness::program)
        .or_else(|| agent.custom_harness_name())
        .unwrap_or("agent");
    let raw = given.or(topic).or(auto).unwrap_or(program);
    let clean = sanitize_line(raw);
    if clean.is_empty() {
        program.to_owned()
    } else {
        clean
    }
}

fn sanitize_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = true;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lune_protocol::said::Said;
    use lune_protocol::v1 as api;
    use prost_types::Timestamp;

    use super::*;
    use crate::sections::Sheet;

    fn ts(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn proto_ts(secs: u64) -> Timestamp {
        Timestamp::from(ts(secs))
    }

    fn make_need(id: u32, project: &str, what: &str, action: &str, secs: u64) -> api::Need {
        api::Need {
            id,
            project: project.to_owned(),
            what: what.to_owned(),
            action: action.to_owned(),
            since: Some(proto_ts(secs)),
        }
    }

    fn make_agent(pid: u32, status: &AgentStatus, secs: u64) -> api::Agent {
        api::Agent {
            pid,
            reported_status: status.to_api(),
            status_since: Some(proto_ts(secs)),
            ..api::Agent::default()
        }
    }

    #[test]
    fn assemble_groups_needs_waiting_and_finished_newest_first() {
        let wall = ts(10_000);
        let old_need = make_need(1, "lune", "old need", "run cmd", 9_000);
        let new_need = make_need(2, "elo", "new need", "approve", 9_800);

        let blocked = make_agent(
            10,
            &AgentStatus::Blocked {
                reason: BlockedReason::Question,
                message: None,
            },
            9_500,
        );
        let errored = make_agent(
            11,
            &AgentStatus::Error {
                message: Message::parse("message", "rate limited").ok(),
            },
            9_900,
        );
        let working = make_agent(12, &AgentStatus::Working, 9_950);
        let done = make_agent(
            13,
            &AgentStatus::Done {
                message: Some(Message::parse("message", "Finished wiring with tests").unwrap()),
            },
            9_700,
        );

        let ended = EndedEvent {
            at: ts(9_850),
            kind: EventKind::Known(Kind::AgentEnded),
            project: Some("lune".to_owned()),
            worktree: Some("feat-inbox".to_owned()),
            agent: Some("codex".to_owned()),
            preview: "All checks green".to_owned(),
            link: None,
        };

        let entries = assemble(
            vec![
                NeedInput {
                    on: Machine::Local,
                    machine: None,
                    id: NonZeroU32::new(1).unwrap(),
                    need: &old_need,
                    place: None,
                },
                NeedInput {
                    on: Machine::Local,
                    machine: None,
                    id: NonZeroU32::new(2).unwrap(),
                    need: &new_need,
                    place: None,
                },
            ],
            vec![
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &blocked,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-1".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &errored,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-2".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &working,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-3".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &done,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-4".to_owned()),
                    place: None,
                },
            ],
            vec![EndedInput {
                on: Machine::Local,
                machine: None,
                project: None,
                worktree: None,
                event: &ended,
                place: None,
            }],
            wall,
        );

        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].inbox_group(), InboxGroup::NeedsYou);
        assert_eq!(entries[0].project, "elo");
        assert_eq!(entries[1].inbox_group(), InboxGroup::NeedsYou);
        assert_eq!(entries[1].project, "lune");

        assert_eq!(entries[2].inbox_group(), InboxGroup::Waiting);
        assert_eq!(entries[2].worktree(), Some("wt-2"));
        assert!(matches!(
            entries[2].kind,
            InboxKind::Waiting {
                severity: WaitingSeverity::Error,
                ..
            }
        ));
        assert_eq!(entries[2].preview, "rate limited");

        assert_eq!(entries[3].inbox_group(), InboxGroup::Waiting);
        assert_eq!(entries[3].worktree(), Some("wt-1"));
        assert_eq!(entries[3].preview, "asks a question");

        assert_eq!(entries[4].inbox_group(), InboxGroup::Finished);
        assert_eq!(entries[4].worktree(), Some("feat-inbox"));
        assert_eq!(entries[4].preview, "All checks green");

        assert_eq!(entries[5].inbox_group(), InboxGroup::Finished);
        assert_eq!(entries[5].worktree(), Some("wt-4"));
        assert_eq!(entries[5].preview, "Finished wiring with tests");

        let badge = entries.iter().filter(|it| it.counts_in_badge()).count();
        assert_eq!(badge, 4);
    }

    #[test]
    fn ended_of_api_bounds_to_24_hours_and_sorts_newest_first() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 500);
        let response = api::JournalResponse {
            events: vec![
                api::JournalEvent {
                    at: Some(proto_ts(100)),
                    kind: Kind::AgentEnded.name().to_owned(),
                    project: Some("old".to_owned()),
                    detail: Some("too old".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 100)),
                    kind: "agent_waiting".to_owned(),
                    project: Some("ignored".to_owned()),
                    detail: Some("wrong kind".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 200)),
                    kind: Kind::AgentEnded.name().to_owned(),
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-a".to_owned()),
                    detail: Some("first reply".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 400)),
                    kind: Kind::AgentEnded.name().to_owned(),
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-b".to_owned()),
                    reason: Some("completed\nturn".to_owned()),
                    ..api::JournalEvent::default()
                },
            ],
            cut: false,
            unread: 0,
        };

        let ended = ended_of_api(&response, wall);
        assert_eq!(ended.len(), 3);
        assert_eq!(ended[0].kind, EventKind::Known(Kind::AgentEnded));
        assert_eq!(ended[0].worktree.as_deref(), Some("wt-b"));
        assert_eq!(ended[0].preview, "completed turn");
        assert_eq!(ended[1].kind, EventKind::Known(Kind::AgentEnded));
        assert_eq!(ended[1].worktree.as_deref(), Some("wt-a"));
        assert_eq!(ended[1].preview, "first reply");
        assert_eq!(ended[2].kind, EventKind::Known(Kind::AgentWaiting));
        assert_eq!(ended[2].preview, "wrong kind");

        let finished = assemble(
            Vec::new(),
            Vec::new(),
            ended
                .iter()
                .map(|event| EndedInput {
                    on: Machine::Local,
                    machine: None,
                    project: None,
                    worktree: None,
                    event,
                    place: None,
                })
                .collect(),
            wall,
        );
        assert_eq!(finished.len(), 2);
        assert_eq!(finished[0].worktree(), Some("wt-b"));
        assert_eq!(finished[1].worktree(), Some("wt-a"));
    }

    #[test]
    fn offline_headers_note_unreachable_machines_and_journal_errors() {
        assert_eq!(offline_headers(&[], &[]), Vec::<String>::new());
        let headers = offline_headers(
            &["devbox".to_owned(), "staging".to_owned()],
            &[("build".to_owned(), "timed out".to_owned())],
        );
        assert_eq!(
            headers,
            vec![
                "offline: devbox, staging".to_owned(),
                "build: timed out".to_owned(),
            ]
        );
    }

    #[test]
    fn inbox_entry_lines_fit_narrow_and_wide_widths_with_age() {
        let wall = ts(10_000);
        let done = make_agent(
            20,
            &AgentStatus::Done {
                message: Message::parse("message", "Implemented the inbox sidebar section cleanly")
                    .ok(),
            },
            9_700,
        );
        let entries = assemble(
            Vec::new(),
            vec![AgentInput {
                on: Machine::Local,
                machine: Some("devbox".to_owned()),
                agent: &done,
                project: Some("lune".to_owned()),
                worktree: Some("inbox-tab".to_owned()),
                place: None,
            }],
            Vec::new(),
            wall,
        );
        let entry = &entries[0];
        for width in [16, 28, 48, 80] {
            let lines = entry.lines(width, wall);
            assert!(lines.len() >= 2, "width={width}");
            for line in &lines {
                let text = line.to_string();
                assert!(
                    cells(&text) <= width,
                    "width={width} overflowed: {text:?} ({} cells)",
                    cells(&text)
                );
            }
            assert_eq!(
                entry.age_at(0..lines.len()),
                Some((lines.len() - 1, ts(9_700)))
            );
        }
    }

    #[test]
    fn sheet_render_keeps_constant_height_as_age_grows_across_widths() {
        let since = ts(1_700_000_000);
        let blocked = make_agent(
            30,
            &AgentStatus::Blocked {
                reason: BlockedReason::Other(Said::new("waiting on deploy".to_owned()).unwrap()),
                message: None,
            },
            1_700_000_000,
        );
        let entries = assemble(
            Vec::new(),
            vec![AgentInput {
                on: Machine::Local,
                machine: None,
                agent: &blocked,
                project: Some("lune".to_owned()),
                worktree: Some("inbox".to_owned()),
                place: None,
            }],
            Vec::new(),
            since,
        );
        let walls = [
            SystemTime::UNIX_EPOCH,
            since,
            since + Duration::from_secs(9),
            since + Duration::from_secs(600),
            since + Duration::from_hours(23),
            since + Duration::from_hours(24 * 100),
        ];
        for width in 0..=80 {
            let mut sheet = Sheet::default();
            sheet.set(entries.clone());
            sheet.reveal(width, 10, true);
            for wall in walls {
                let viewport = sheet.render_viewport(width, 10, wall, "inbox clear");
                assert!(!viewport.lines.is_empty(), "width={width}");
            }
        }
    }

    #[test]
    fn inbox_keys_preserve_sheet_selection_when_other_entries_churn() {
        let wall = ts(10_000);
        let first = make_agent(
            101,
            &AgentStatus::Blocked {
                reason: BlockedReason::Question,
                message: None,
            },
            9_900,
        );
        let second = make_agent(
            102,
            &AgentStatus::Blocked {
                reason: BlockedReason::Permission,
                message: None,
            },
            9_800,
        );
        let added = make_agent(
            103,
            &AgentStatus::Blocked {
                reason: BlockedReason::Auth,
                message: None,
            },
            9_950,
        );

        let mut sheet = Sheet::default();
        sheet.set(assemble(
            Vec::new(),
            vec![
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &first,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-1".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &second,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-2".to_owned()),
                    place: None,
                },
            ],
            Vec::new(),
            wall,
        ));
        sheet.light(1);
        assert_eq!(sheet.lit().and_then(InboxEntry::worktree), Some("wt-2"));

        sheet.set(assemble(
            Vec::new(),
            vec![
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &added,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-0".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &first,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-1".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &second,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-2".to_owned()),
                    place: None,
                },
            ],
            Vec::new(),
            wall,
        ));
        assert_eq!(sheet.lit().and_then(InboxEntry::worktree), Some("wt-2"));
    }

    #[test]
    fn blocked_preview_falls_back_when_other_reason_strips_to_empty() {
        let control_only = BlockedReason::Other(Said::new("\x07".to_owned()).unwrap());
        assert_eq!(blocked_phrase(&control_only), "waits for input");
    }

    #[test]
    fn ended_of_api_parses_multi_kind_fields_and_cli_preview_precedence() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 1_000);
        let response = api::JournalResponse {
            events: vec![
                api::JournalEvent {
                    at: Some(proto_ts(day + 200)),
                    kind: "pr_opened".to_owned(),
                    project: Some("lune".to_owned()),
                    worktree: Some("feat-activity".to_owned()),
                    pr: Some("#1706".to_owned()),
                    title: Some("Add activity feed".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 300)),
                    kind: "step_started".to_owned(),
                    project: Some("lune".to_owned()),
                    flow: Some("ship".to_owned()),
                    step: Some("verify".to_owned()),
                    reason: Some("ci".to_owned()),
                    detail: Some("running\ttests".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 400)),
                    kind: "needs_you".to_owned(),
                    project: Some("lune".to_owned()),
                    need: Some("approve".to_owned()),
                    action: Some("merge PR".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 500)),
                    kind: "future_custom_event".to_owned(),
                    project: Some("lune".to_owned()),
                    issue: Some("#330".to_owned()),
                    ..api::JournalEvent::default()
                },
            ],
            cut: false,
            unread: 0,
        };

        let events = ended_of_api(&response, wall);
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].kind.as_str(), "future_custom_event");
        assert_eq!(events[0].preview, "#330");

        assert_eq!(events[1].kind, EventKind::Known(Kind::NeedsYou));
        assert_eq!(events[1].preview, "need approve — do: merge PR");

        assert_eq!(events[2].kind, EventKind::Known(Kind::StepStarted));
        assert_eq!(
            events[2].preview,
            "flow ship step verify — ci: running tests"
        );

        assert_eq!(events[3].kind, EventKind::Known(Kind::PrOpened));
        assert_eq!(events[3].preview, "#1706 Add activity feed");
    }

    #[test]
    fn ended_of_api_compacts_github_urls_and_keeps_activity_label_on_narrow_width() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 1_000);
        let response = api::JournalResponse {
            events: vec![
                api::JournalEvent {
                    at: Some(proto_ts(day + 900)),
                    kind: "checks_failing".to_owned(),
                    project: Some("lune".to_owned()),
                    worktree: Some("feat-inbox".to_owned()),
                    pr: Some("https://github.com/lorenzolfm/lune/pull/1745".to_owned()),
                    detail: Some("on feat-inbox".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 800)),
                    kind: "issue_filed".to_owned(),
                    project: Some("lune".to_owned()),
                    issue: Some("https://github.com/lorenzolfm/lune/issues/330".to_owned()),
                    detail: Some("activity feed".to_owned()),
                    ..api::JournalEvent::default()
                },
            ],
            cut: false,
            unread: 0,
        };

        let events = ended_of_api(&response, wall);
        assert_eq!(events[0].preview, "!1745 — on feat-inbox");
        assert_eq!(events[1].preview, "#330 — activity feed");

        let entries = assemble_activity(
            events
                .iter()
                .map(|event| EndedInput {
                    on: Machine::Local,
                    machine: None,
                    project: None,
                    worktree: None,
                    event,
                    place: None,
                })
                .collect(),
            ActivityFilter::All,
            wall,
        );
        let rendered = entries[0]
            .lines(36, wall)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("checks failing"), "{rendered}");
        assert!(rendered.contains("!1745"), "{rendered}");
    }

    #[test]
    fn ended_of_api_preserves_agent_ended_and_rare_categories_under_heavy_noise() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 5_000);
        let mut events = Vec::new();
        events.push(api::JournalEvent {
            at: Some(proto_ts(day + 100)),
            kind: Kind::AgentEnded.name().to_owned(),
            project: Some("lune".to_owned()),
            worktree: Some("wt-ended".to_owned()),
            detail: Some("finished early".to_owned()),
            ..api::JournalEvent::default()
        });
        events.push(api::JournalEvent {
            at: Some(proto_ts(day + 110)),
            kind: Kind::ReviewPosted.name().to_owned(),
            project: Some("lune".to_owned()),
            pr: Some("https://github.com/lorenzolfm/lune/pull/99".to_owned()),
            detail: Some("LGTM".to_owned()),
            ..api::JournalEvent::default()
        });
        for i in 0..(ENTRIES_MAX + 50) {
            events.push(api::JournalEvent {
                at: Some(proto_ts(day + 200 + i as u64)),
                kind: Kind::StepStarted.name().to_owned(),
                project: Some("lune".to_owned()),
                flow: Some("ship".to_owned()),
                step: Some(format!("step-{i}")),
                ..api::JournalEvent::default()
            });
        }
        let response = api::JournalResponse {
            events,
            cut: false,
            unread: 0,
        };

        let parsed = ended_of_api(&response, wall);
        let inputs = || {
            parsed
                .iter()
                .map(|event| EndedInput {
                    on: Machine::Local,
                    machine: None,
                    project: None,
                    worktree: None,
                    event,
                    place: None,
                })
                .collect::<Vec<_>>()
        };

        let inbox_entries = assemble(Vec::new(), Vec::new(), inputs(), wall);
        assert_eq!(inbox_entries.len(), 1);
        assert_eq!(inbox_entries[0].worktree(), Some("wt-ended"));
        assert_eq!(inbox_entries[0].preview, "finished early");

        let reviews = assemble_activity(inputs(), ActivityFilter::Reviews, wall);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].preview, "!99 — LGTM");

        let all = assemble_activity(inputs(), ActivityFilter::All, wall);
        assert_eq!(all.len(), ENTRIES_MAX);
    }

    #[test]
    fn activity_filter_cycles_and_routes_known_and_unknown_kinds() {
        assert_eq!(ActivityFilter::All.next(), ActivityFilter::Agents);
        assert_eq!(ActivityFilter::Agents.next(), ActivityFilter::Flows);
        assert_eq!(ActivityFilter::Flows.next(), ActivityFilter::PullRequests);
        assert_eq!(ActivityFilter::PullRequests.next(), ActivityFilter::Reviews);
        assert_eq!(ActivityFilter::Reviews.next(), ActivityFilter::All);

        assert!(ActivityFilter::Agents.matches(&EventKind::Known(Kind::AgentEnded)));
        assert!(ActivityFilter::Agents.matches(&EventKind::Known(Kind::AgentWaiting)));
        assert!(ActivityFilter::Agents.matches(&EventKind::Known(Kind::OrchestratorNote)));
        assert!(!ActivityFilter::Agents.matches(&EventKind::Known(Kind::PrOpened)));

        assert!(ActivityFilter::Flows.matches(&EventKind::Known(Kind::FlowStarted)));
        assert!(ActivityFilter::Flows.matches(&EventKind::Known(Kind::StepReported)));
        assert!(ActivityFilter::Flows.matches(&EventKind::Known(Kind::AutomationRunFinished)));
        assert!(!ActivityFilter::Flows.matches(&EventKind::Known(Kind::ReviewPosted)));

        assert!(ActivityFilter::PullRequests.matches(&EventKind::Known(Kind::PrOpened)));
        assert!(ActivityFilter::PullRequests.matches(&EventKind::Known(Kind::ChecksFailing)));
        assert!(ActivityFilter::PullRequests.matches(&EventKind::Known(Kind::PrMerged)));
        assert!(!ActivityFilter::PullRequests.matches(&EventKind::Known(Kind::AgentEnded)));

        assert!(ActivityFilter::Reviews.matches(&EventKind::Known(Kind::ReviewPosted)));
        assert!(ActivityFilter::Reviews.matches(&EventKind::Known(Kind::AckPosted)));
        assert!(!ActivityFilter::Reviews.matches(&EventKind::Known(Kind::PrOpened)));

        let unknown = EventKind::parse("brand_new_future_kind");
        for other in [
            EventKind::Known(Kind::NeedsYou),
            EventKind::Known(Kind::NeedsYouDone),
            EventKind::Known(Kind::RestartResumed),
            EventKind::Known(Kind::TalkQueue),
            unknown,
            EventKind::Unspecified,
        ] {
            assert!(ActivityFilter::All.matches(&other), "{other:?}");
            assert!(!ActivityFilter::Agents.matches(&other), "{other:?}");
            assert!(!ActivityFilter::Flows.matches(&other), "{other:?}");
            assert!(!ActivityFilter::PullRequests.matches(&other), "{other:?}");
            assert!(!ActivityFilter::Reviews.matches(&other), "{other:?}");
        }
        assert_eq!(EventKind::parse("   "), EventKind::Unspecified);
        assert_eq!(EventKind::Unspecified.label(), "event");

        let specific_filters = [
            ActivityFilter::Agents,
            ActivityFilter::Flows,
            ActivityFilter::PullRequests,
            ActivityFilter::Reviews,
        ];
        for known in Kind::ALL {
            let kind = EventKind::Known(known);
            assert!(ActivityFilter::All.matches(&kind), "{known:?}");
            let matched = specific_filters
                .into_iter()
                .filter(|filter| filter.matches(&kind))
                .count();
            let expected = match ActivityBucket::of(&kind) {
                ActivityBucket::Agents
                | ActivityBucket::Flows
                | ActivityBucket::PullRequests
                | ActivityBucket::Reviews => 1,
                ActivityBucket::Other => 0,
            };
            assert_eq!(matched, expected, "{known:?}");
        }
    }

    #[test]
    fn assemble_agent_fallbacks_ordinals_and_done_cutoff() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 1_000);
        let blocked = make_agent(
            77,
            &AgentStatus::Blocked {
                reason: BlockedReason::Permission,
                message: None,
            },
            day + 900,
        );
        let errored = make_agent(77, &AgentStatus::Error { message: None }, day + 800);
        let done_recent = make_agent(77, &AgentStatus::Done { message: None }, day + 700);
        let done_second = make_agent(77, &AgentStatus::Done { message: None }, day + 600);
        let done_expired = make_agent(77, &AgentStatus::Done { message: None }, 100);

        let entries = assemble(
            Vec::new(),
            vec![
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &blocked,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-blocked".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &errored,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-error".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &done_expired,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-expired".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &done_recent,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-done-0".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &done_second,
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-done-1".to_owned()),
                    place: None,
                },
            ],
            Vec::new(),
            wall,
        );

        assert_eq!(entries.len(), 4);

        assert_eq!(entries[0].worktree(), Some("wt-blocked"));
        assert_eq!(entries[0].preview, "asks permission");
        assert!(matches!(
            entries[0].kind,
            InboxKind::Waiting {
                ordinal: 0,
                severity: WaitingSeverity::Blocked,
                ..
            }
        ));

        assert_eq!(entries[1].worktree(), Some("wt-error"));
        assert_eq!(entries[1].preview, "errored");
        assert!(matches!(
            entries[1].kind,
            InboxKind::Waiting {
                ordinal: 1,
                severity: WaitingSeverity::Error,
                ..
            }
        ));

        assert_eq!(entries[2].worktree(), Some("wt-done-0"));
        assert_eq!(entries[2].preview, "done");
        assert!(matches!(
            entries[2].kind,
            InboxKind::FinishedView { ordinal: 0, .. }
        ));

        assert_eq!(entries[3].worktree(), Some("wt-done-1"));
        assert_eq!(entries[3].preview, "done");
        assert!(matches!(
            entries[3].kind,
            InboxKind::FinishedView { ordinal: 1, .. }
        ));
    }

    #[test]
    fn assemble_activity_sorts_newest_first_filters_categories_and_fits_widths() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 1_000);
        let events = [
            EndedEvent {
                at: ts(100),
                kind: EventKind::Known(Kind::PrOpened),
                project: Some("old".to_owned()),
                worktree: None,
                agent: None,
                preview: "expired".to_owned(),
                link: None,
            },
            EndedEvent {
                at: ts(day + 200),
                kind: EventKind::Known(Kind::FlowStarted),
                project: Some("lune".to_owned()),
                worktree: Some("wt-flow".to_owned()),
                agent: None,
                preview: "flow ship".to_owned(),
                link: None,
            },
            EndedEvent {
                at: ts(day + 400),
                kind: EventKind::Known(Kind::ChecksFailing),
                project: Some("lune".to_owned()),
                worktree: Some("wt-pr".to_owned()),
                agent: None,
                preview: "#42 — clippy failed".to_owned(),
                link: None,
            },
            EndedEvent {
                at: ts(day + 600),
                kind: EventKind::Known(Kind::ReviewPosted),
                project: Some("lune".to_owned()),
                worktree: Some("wt-rev".to_owned()),
                agent: None,
                preview: "#42 — LGTM".to_owned(),
                link: None,
            },
            EndedEvent {
                at: ts(day + 800),
                kind: EventKind::parse("future_unknown_kind"),
                project: Some("lune".to_owned()),
                worktree: None,
                agent: None,
                preview: "future unknown kind".to_owned(),
                link: None,
            },
        ];

        let inputs = || {
            events
                .iter()
                .map(|event| EndedInput {
                    on: Machine::Local,
                    machine: None,
                    project: None,
                    worktree: None,
                    event,
                    place: None,
                })
                .collect::<Vec<_>>()
        };

        let all = assemble_activity(inputs(), ActivityFilter::All, wall);
        assert_eq!(all.len(), 4);
        assert_eq!(
            all[0].activity_kind().map(EventKind::as_str),
            Some("future_unknown_kind")
        );
        assert_eq!(
            all[1].activity_kind(),
            Some(&EventKind::Known(Kind::ReviewPosted))
        );
        assert_eq!(
            all[2].activity_kind(),
            Some(&EventKind::Known(Kind::ChecksFailing))
        );
        assert_eq!(
            all[3].activity_kind(),
            Some(&EventKind::Known(Kind::FlowStarted))
        );
        assert!(all.iter().all(|entry| !entry.counts_in_badge()));
        assert!(all.iter().all(|entry| entry.need_target().is_none()));
        assert_eq!(InboxEntry::heading(&InboxGroup::Activity), None);

        let prs = assemble_activity(inputs(), ActivityFilter::PullRequests, wall);
        assert_eq!(prs.len(), 1);
        assert_eq!(
            prs[0].activity_kind(),
            Some(&EventKind::Known(Kind::ChecksFailing))
        );

        let reviews = assemble_activity(inputs(), ActivityFilter::Reviews, wall);
        assert_eq!(reviews.len(), 1);
        assert_eq!(
            reviews[0].activity_kind(),
            Some(&EventKind::Known(Kind::ReviewPosted))
        );

        let flows = assemble_activity(inputs(), ActivityFilter::Flows, wall);
        assert_eq!(flows.len(), 1);
        assert_eq!(
            flows[0].activity_kind(),
            Some(&EventKind::Known(Kind::FlowStarted))
        );

        for entry in &all {
            for width in [16, 28, 48, 80] {
                let lines = entry.lines(width, wall);
                assert!(lines.len() >= 2, "width={width}");
                for line in &lines {
                    let text = line.to_string();
                    assert!(
                        cells(&text) <= width,
                        "width={width} overflowed: {text:?} ({} cells)",
                        cells(&text)
                    );
                }
            }
        }
    }

    #[test]
    fn error_rows_render_non_color_prefix_without_duplicating_or_mutating_preview() {
        let wall = ts(10_000);
        let custom_error = make_agent(
            41,
            &AgentStatus::Error {
                message: Message::parse("message", "rate limited").ok(),
            },
            9_900,
        );
        let custom_blocked = make_agent(
            42,
            &AgentStatus::Blocked {
                reason: BlockedReason::Other(Said::new("rate limited".to_owned()).unwrap()),
                message: Message::parse("message", "rate limited").ok(),
            },
            9_900,
        );
        let prefixed_error = make_agent(
            43,
            &AgentStatus::Error {
                message: Message::parse("message", "ERROR: timeout").ok(),
            },
            9_800,
        );
        let default_error = make_agent(44, &AgentStatus::Error { message: None }, 9_700);
        let entries = assemble(
            Vec::new(),
            vec![
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &custom_error,
                    project: Some("lune".to_owned()),
                    worktree: Some("err".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &custom_blocked,
                    project: Some("lune".to_owned()),
                    worktree: Some("blk".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &prefixed_error,
                    project: Some("lune".to_owned()),
                    worktree: Some("pre".to_owned()),
                    place: None,
                },
                AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &default_error,
                    project: Some("lune".to_owned()),
                    worktree: Some("def".to_owned()),
                    place: None,
                },
            ],
            Vec::new(),
            wall,
        );
        let by_wt = |wt: &str| {
            entries
                .iter()
                .find(|entry| entry.worktree() == Some(wt))
                .unwrap()
        };
        let err_entry = by_wt("err");
        let blk_entry = by_wt("blk");
        let pre_entry = by_wt("pre");
        let def_entry = by_wt("def");

        assert_eq!(err_entry.preview, "rate limited");
        assert_eq!(blk_entry.preview, "rate limited");

        let plain = |entry: &InboxEntry, width: usize| {
            entry
                .lines(width, wall)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };

        let err_wide = plain(err_entry, 60);
        let blk_wide = plain(blk_entry, 60);
        assert!(err_wide.contains("Error: rate limited"), "{err_wide}");
        assert!(!blk_wide.contains("Error:"), "{blk_wide}");
        assert!(blk_wide.contains("rate limited"), "{blk_wide}");

        let err_narrow = plain(err_entry, 16);
        assert!(err_narrow.contains("Error"), "{err_narrow}");
        for line in err_entry.lines(16, wall) {
            let text = line.to_string();
            assert!(cells(&text) <= 16, "overflowed narrow width: {text:?}");
        }
        for width in 20..=24 {
            let cue = if width == 20 { "✗" } else { "✗…" };
            for entry in [err_entry, pre_entry, def_entry] {
                let lines = entry.lines(width, wall);
                let detail = lines.last().unwrap().to_string();
                assert!(detail.contains(&format!("claude · {cue} · ")), "{detail}");
                assert!(cells(&detail) <= width, "{detail}");
            }
            assert!(!plain(blk_entry, width).contains('✗'));
        }
        assert!(plain(err_entry, 25).contains("claude · Error…"));
        let err_compact = plain(err_entry, 26);
        assert!(err_compact.contains("claude"), "{err_compact}");
        assert!(err_compact.contains("Error:"), "{err_compact}");
        for line in err_entry.lines(26, wall) {
            let text = line.to_string();
            assert!(cells(&text) <= 26, "overflowed compact width: {text:?}");
        }

        let pre_wide = plain(pre_entry, 60);
        assert!(pre_wide.contains("ERROR: timeout"), "{pre_wide}");
        assert!(!pre_wide.contains("Error: ERROR:"), "{pre_wide}");

        let def_wide = plain(def_entry, 60);
        assert!(def_wide.contains("errored"), "{def_wide}");
        assert!(!def_wide.contains("Error: errored"), "{def_wide}");
    }

    #[test]
    fn ended_of_api_retains_page_links_for_pull_github_issue_and_linear_issue() {
        let wall = ts(10_000);
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let gh_issue_url = "https://github.com/lorenzolfm/lune/issues/77";
        let linear_url = "https://linear.app/lune/issue/ENG-123";
        let response = api::JournalResponse {
            events: vec![
                api::JournalEvent {
                    at: Some(proto_ts(9_900)),
                    kind: "pr_merged".to_owned(),
                    project: Some("lune".to_owned()),
                    pr: Some(pr_url.to_owned()),
                    title: Some("Ship hints".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(9_800)),
                    kind: "issue_filed".to_owned(),
                    project: Some("lune".to_owned()),
                    issue: Some(gh_issue_url.to_owned()),
                    title: Some("Track empty state".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(9_700)),
                    kind: "issue_filed".to_owned(),
                    project: Some("lune".to_owned()),
                    pr: Some("not-a-url".to_owned()),
                    issue: Some(linear_url.to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(9_600)),
                    kind: "flow_started".to_owned(),
                    project: Some("lune".to_owned()),
                    pr: Some("invalid".to_owned()),
                    issue: Some("also-invalid".to_owned()),
                    flow: Some("ship".to_owned()),
                    ..api::JournalEvent::default()
                },
            ],
            ..api::JournalResponse::default()
        };

        let events = ended_of_api(&response, wall);
        assert_eq!(events.len(), 4);
        assert_eq!(
            events[0].link.as_ref().map(PageLink::url).as_deref(),
            Some(pr_url)
        );
        assert_eq!(
            events[1].link.as_ref().map(PageLink::url).as_deref(),
            Some(gh_issue_url)
        );
        assert_eq!(
            events[2].link.as_ref().map(PageLink::url).as_deref(),
            Some(linear_url)
        );
        assert_eq!(events[3].link, None);

        let entries = assemble_activity(
            events
                .iter()
                .map(|event| EndedInput {
                    on: Machine::Local,
                    machine: None,
                    project: None,
                    worktree: None,
                    event,
                    place: None,
                })
                .collect(),
            ActivityFilter::All,
            wall,
        );
        assert_eq!(entries.len(), 4);
        assert_eq!(
            entries[0].open_target(),
            events[0].link.as_ref().map(OpenTarget::Link)
        );
        assert_eq!(
            entries[1].open_target(),
            events[1].link.as_ref().map(OpenTarget::Link)
        );
        assert_eq!(
            entries[2].open_target(),
            events[2].link.as_ref().map(OpenTarget::Link)
        );
        assert_eq!(entries[3].open_target(), None);
        assert_eq!(
            entries[0].link().map(PageLink::url).as_deref(),
            Some(pr_url)
        );
        assert_eq!(
            entries[1].link().map(PageLink::url).as_deref(),
            Some(gh_issue_url)
        );
        assert_eq!(
            entries[2].link().map(PageLink::url).as_deref(),
            Some(linear_url)
        );
        assert_eq!(entries[3].link(), None);
    }

    #[test]
    fn activity_headers_include_shortcut_aware_filter_and_inbox_hints() {
        let enabled = activity_headers(
            ActivityFilter::PullRequests,
            SingleKeyShortcuts::Enabled,
            &["box".to_owned()],
            &[],
        );
        assert_eq!(
            enabled,
            vec![
                "Activity · PRs · c filter · t inbox".to_owned(),
                "offline: box".to_owned(),
            ]
        );

        let alt = activity_headers(
            ActivityFilter::Reviews,
            SingleKeyShortcuts::Alt,
            &[],
            &[("local".to_owned(), "boom".to_owned())],
        );
        assert_eq!(
            alt,
            vec![
                "Activity · Reviews · Alt c filter · Alt t inbox".to_owned(),
                "local: boom".to_owned(),
            ]
        );

        let disabled =
            activity_headers(ActivityFilter::All, SingleKeyShortcuts::Disabled, &[], &[]);
        let cycle = crate::menu::space_keys(crate::actions::Action::InboxCycleActivityFilter);
        let toggle = crate::menu::space_keys(crate::actions::Action::InboxToggleActivity);
        assert_eq!(
            disabled,
            vec![format!("Activity · All · {cycle} filter · {toggle} inbox")]
        );
        assert_eq!(
            empty_message(InboxMode::Inbox, false, SingleKeyShortcuts::Enabled),
            NO_INBOX
        );
        assert_eq!(
            empty_message(InboxMode::Inbox, true, SingleKeyShortcuts::Enabled),
            NO_FILTERED_INBOX
        );
        assert_eq!(
            empty_message(
                InboxMode::Activity(ActivityFilter::All),
                false,
                SingleKeyShortcuts::Enabled
            ),
            NO_ACTIVITY
        );
        assert_eq!(
            empty_message(
                InboxMode::Activity(ActivityFilter::All),
                true,
                SingleKeyShortcuts::Enabled
            ),
            NO_FILTERED_ACTIVITY
        );
        assert_eq!(
            empty_message(
                InboxMode::Activity(ActivityFilter::Flows),
                false,
                SingleKeyShortcuts::Disabled
            ),
            format!("no Flows activity · press {cycle} to switch filter")
        );
        assert_eq!(
            empty_message(
                InboxMode::Activity(ActivityFilter::Reviews),
                true,
                SingleKeyShortcuts::Alt
            ),
            "no Reviews activity in filtered project · press Alt c to switch filter"
        );
    }

    #[test]
    fn activity_pull_request_and_waiting_colours_match_indicators_and_recolour() {
        use lune_protocol::github::PullNumber;
        use lune_protocol::moonlight::{ColorScheme, Contrast};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Color;

        let number = PullNumber::of(18).unwrap();
        let open_badge: Vec<_> = indicators::PullRequestState::Open(indicators::PullChecks {
            verdict: None,
            conflicting: false,
            stale: false,
        })
        .badge(number)
        .collect();
        let merged_badge: Vec<_> = indicators::PullRequestState::Merged.badge(number).collect();

        let opened = activity_glyph(&EventKind::Known(Kind::PrOpened));
        let merged = activity_glyph(&EventKind::Known(Kind::PrMerged));
        let closed = activity_glyph(&EventKind::Known(Kind::PrClosed));
        let waiting = activity_glyph(&EventKind::Known(Kind::NeedsYou));

        assert_eq!(opened.style.fg, Some(moonlight::GREEN));
        assert_eq!(opened.style.fg, open_badge[0].style.fg);
        assert_eq!(merged.style.fg, Some(moonlight::MAUVE));
        assert_eq!(merged.style.fg, merged_badge[0].style.fg);
        assert_eq!(closed.style.fg, Some(moonlight::RED));
        assert_eq!(waiting.style.fg, Some(moonlight::YELLOW));
        assert!(waiting.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(
            activity_preview_style(&EventKind::Known(Kind::PrMerged)).fg,
            Some(moonlight::MAUVE)
        );

        let mut spans = vec![opened, merged, closed, waiting];
        for kind in Kind::ALL {
            let event_kind = EventKind::Known(kind);
            spans.push(activity_glyph(&event_kind));
            spans.push(Span::styled("x", activity_preview_style(&event_kind)));
        }
        let unknown = EventKind::parse("future_event");
        assert!(matches!(unknown, EventKind::Unknown(_)));
        for edge in [unknown, EventKind::Unspecified] {
            let glyph = activity_glyph(&edge);
            assert_eq!(glyph.style.fg, Some(moonlight::MUTE));
            assert_eq!(activity_preview_style(&edge).fg, Some(moonlight::MUTE));
            spans.push(glyph);
        }

        let width: usize = spans.iter().map(Span::width).sum();
        let width = u16::try_from(width).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, 1));
        let line = Line::from(spans);
        buffer.set_line(0, 0, &line, width);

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
            let cell = colourless.cell((x, 0)).unwrap();
            assert_eq!(cell.fg, Color::Reset, "colourless resets col {x} fg");
            assert_eq!(cell.bg, Color::Reset, "colourless resets col {x} bg");
        }
    }

    #[test]
    fn inbox_entry_lines_reserve_agent_name_across_sidebar_widths() {
        let wall = ts(10_000);
        let since_secs = 9_880;
        let long_preview = "Need approval to run cargo test across all crates";
        let previews = [
            "Need approval now!",
            "Need approval to run tests",
            long_preview,
        ];
        let widths = [30, 40, 54];

        for text in previews {
            let agent = make_agent(
                51,
                &AgentStatus::Blocked {
                    reason: BlockedReason::Permission,
                    message: Some(Message::parse("message", text).unwrap()),
                },
                since_secs,
            );
            let entries = assemble(
                Vec::new(),
                vec![AgentInput {
                    on: Machine::Local,
                    machine: None,
                    agent: &agent,
                    project: Some("feat".to_owned()),
                    worktree: Some("auth".to_owned()),
                    place: None,
                }],
                Vec::new(),
                wall,
            );
            let entry = &entries[0];

            for width in widths {
                let lines = entry.lines(width, wall);
                assert_eq!(lines.len(), 2, "text={text:?} width={width}");
                for line in &lines {
                    let rendered = line.to_string();
                    assert!(
                        cells(&rendered) <= width,
                        "text={text:?} width={width} overflowed: {rendered:?}"
                    );
                }
                let detail = lines[1].to_string();
                assert!(
                    detail.contains("claude"),
                    "text={text:?} width={width} hid agent: {detail:?}"
                );
                assert!(
                    detail.contains("2m"),
                    "text={text:?} width={width} hid age: {detail:?}"
                );
                let after_agent = width
                    - DETAIL_INDENT
                    - (cells(DOT) + AGE_BUDGET)
                    - (cells("claude") + cells(DOT));
                if cells(text) > after_agent {
                    assert!(
                        detail.contains('…'),
                        "text={text:?} width={width} did not truncate preview: {detail:?}"
                    );
                }
            }

            if text == long_preview {
                assert_eq!(
                    entry.lines(30, wall)[1].to_string(),
                    "   claude · Need appro… · 2m"
                );
                assert_eq!(
                    entry.lines(40, wall)[1].to_string(),
                    "   claude · Need approval to run… · 2m"
                );
                assert_eq!(
                    entry.lines(54, wall)[1].to_string(),
                    "   claude · Need approval to run cargo test ac… · 2m"
                );
            }
        }
    }

    #[test]
    fn inbox_entry_lines_shed_activity_label_before_agent_and_handle_narrow_fallbacks() {
        let wall = ts(10_000);
        let since = ts(9_880);
        let activity_event = EndedEvent {
            at: since,
            kind: EventKind::Known(Kind::AgentEnded),
            project: Some("feat".to_owned()),
            worktree: Some("auth".to_owned()),
            agent: Some("claude".to_owned()),
            preview: "Finished refactoring authentication middleware across workspace".to_owned(),
            link: None,
        };
        let activity_entries = assemble_activity(
            vec![EndedInput {
                on: Machine::Local,
                machine: None,
                project: None,
                worktree: None,
                event: &activity_event,
                place: None,
            }],
            ActivityFilter::All,
            wall,
        );
        let activity = &activity_entries[0];

        let wide_detail = activity.lines(54, wall)[1].to_string();
        assert!(cells(&wide_detail) <= 54, "{wide_detail:?}");
        assert!(wide_detail.contains("agent ended"), "{wide_detail:?}");
        assert!(wide_detail.contains("claude"), "{wide_detail:?}");
        assert!(wide_detail.contains('…'), "{wide_detail:?}");

        let narrow_detail = activity.lines(30, wall)[1].to_string();
        assert!(cells(&narrow_detail) <= 30, "{narrow_detail:?}");
        assert!(!narrow_detail.contains("agent ended"), "{narrow_detail:?}");
        assert!(narrow_detail.contains("claude"), "{narrow_detail:?}");
        assert!(narrow_detail.contains('…'), "{narrow_detail:?}");

        let duplicate_event = EndedEvent {
            at: since,
            kind: EventKind::Known(Kind::AgentEnded),
            project: Some("feat".to_owned()),
            worktree: Some("auth".to_owned()),
            agent: Some("claude".to_owned()),
            preview: "agent ended".to_owned(),
            link: None,
        };
        let duplicate_entries = assemble_activity(
            vec![EndedInput {
                on: Machine::Local,
                machine: None,
                project: None,
                worktree: None,
                event: &duplicate_event,
                place: None,
            }],
            ActivityFilter::All,
            wall,
        );
        let duplicate_detail = duplicate_entries[0].lines(54, wall)[1].to_string();
        assert_eq!(
            duplicate_detail.matches("agent ended").count(),
            1,
            "{duplicate_detail:?}"
        );
        assert!(duplicate_detail.contains("claude"), "{duplicate_detail:?}");

        let no_agent_need = make_need(
            9,
            "lune",
            "Approve deploy",
            "Need approval to run cargo test across all crates",
            9_880,
        );
        let need_entries = assemble(
            vec![NeedInput {
                on: Machine::Local,
                machine: None,
                id: NonZeroU32::new(9).unwrap(),
                need: &no_agent_need,
                place: None,
            }],
            Vec::new(),
            Vec::new(),
            wall,
        );
        let need_detail = need_entries[0].lines(30, wall)[1].to_string();
        assert_eq!(need_detail, "   Approve deploy — Ne… · 2m");

        let exact_fit_detail = activity.lines(20, wall)[1].to_string();
        assert!(cells(&exact_fit_detail) <= 20, "{exact_fit_detail:?}");
        assert!(exact_fit_detail.contains("claude"), "{exact_fit_detail:?}");

        let fallback_detail = activity.lines(19, wall)[1].to_string();
        assert!(cells(&fallback_detail) <= 19, "{fallback_detail:?}");
        assert!(!fallback_detail.contains("claude"), "{fallback_detail:?}");
        assert!(fallback_detail.contains("Finished"), "{fallback_detail:?}");

        for width in [0, 1, 3, 4, 8, 10, 12, 16] {
            let lines = activity.lines(width, wall);
            assert!(lines.len() >= 2, "width={width}");
            if width > DETAIL_INDENT {
                for line in &lines {
                    let text = line.to_string();
                    assert!(
                        cells(&text) <= width,
                        "width={width} overflowed: {text:?} ({} cells)",
                        cells(&text)
                    );
                }
            }
        }
    }
}

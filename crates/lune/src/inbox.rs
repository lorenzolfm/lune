use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::ops::Range;
use std::time::SystemTime;

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::v1 as api;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::agents;
use crate::dashboard::NeedTarget;
use crate::icons;
use crate::machines::Machine;
use crate::moonlight;
use crate::sections::{self, DETAIL_INDENT, DONE_FOR, DOT, ENTRIES_MAX, Entry, Piece};
use crate::sidebar::{self, Place};
use crate::sweep::cells;

pub const ENDED_KIND: &str = "agent_ended";
pub const RESOLVE_NEED: char = 'x';
pub const REFRESH: char = 'r';
pub const TOGGLE_ACTIVITY: char = 't';
pub const CYCLE_FILTER: char = 'c';
pub const ENDED_MAX: usize = 256;

const AGE_BUDGET: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InboxMode {
    #[default]
    Inbox,
    Activity,
}

impl InboxMode {
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            InboxMode::Inbox => InboxMode::Activity,
            InboxMode::Activity => InboxMode::Inbox,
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
    pub fn matches(self, kind: &str) -> bool {
        match self {
            ActivityFilter::All => true,
            ActivityFilter::Agents => matches!(
                kind,
                "agent_waiting"
                    | "agent_stopped_waiting"
                    | "agent_ended"
                    | "orchestrator_note"
                    | "orchestrator_ended"
            ),
            ActivityFilter::Flows => matches!(
                kind,
                "flow_started"
                    | "flow_not_started"
                    | "step_started"
                    | "flow_paused"
                    | "flow_resumed"
                    | "flow_retried"
                    | "flow_switched"
                    | "flow_taken_over"
                    | "flow_aborted"
                    | "flow_landed"
                    | "flow_done"
                    | "step_reported"
                    | "automation_created"
                    | "automation_updated"
                    | "automation_removed"
                    | "automation_run_started"
                    | "automation_run_finished"
            ),
            ActivityFilter::PullRequests => matches!(
                kind,
                "pr_opened"
                    | "checks_failing"
                    | "checks_passing"
                    | "pr_merged"
                    | "pr_closed"
                    | "issue_filed"
            ),
            ActivityFilter::Reviews => matches!(kind, "review_posted" | "ack_posted"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedEvent {
    pub at: SystemTime,
    pub kind: String,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub flow: Option<String>,
    pub step: Option<String>,
    pub agent: Option<String>,
    pub pr: Option<String>,
    pub issue: Option<String>,
    pub preview: String,
}

#[must_use]
pub fn ended_of_api(response: &api::JournalResponse, wall: SystemTime) -> Vec<EndedEvent> {
    let cutoff = wall.checked_sub(DONE_FOR);
    let mut ended: Vec<EndedEvent> = response
        .events
        .iter()
        .filter_map(|event| {
            let at = event.at.and_then(|at| SystemTime::try_from(at).ok())?;
            if let Some(cutoff) = cutoff
                && at < cutoff
            {
                return None;
            }
            let kind = sanitize_line(&event.kind);
            let flow = clean_opt(event.flow.as_deref());
            let step = clean_opt(event.step.as_deref());
            let pr = clean_opt(event.pr.as_deref());
            let issue = clean_opt(event.issue.as_deref());
            let preview = event_preview(
                &kind,
                flow.as_deref(),
                step.as_deref(),
                pr.as_deref(),
                issue.as_deref(),
                event,
            );
            Some(EndedEvent {
                at,
                kind,
                project: clean_opt(event.project.as_deref()),
                worktree: clean_opt(event.worktree.as_deref()),
                flow,
                step,
                agent: clean_opt(event.agent.as_deref()),
                pr,
                issue,
                preview,
            })
        })
        .collect();
    ended.sort_by_key(|event| Reverse(event.at));
    ended.truncate(ENDED_MAX);
    ended
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(sanitize_line).filter(|s| !s.is_empty())
}

fn event_preview(
    kind: &str,
    flow: Option<&str>,
    step: Option<&str>,
    pr: Option<&str>,
    issue: Option<&str>,
    event: &api::JournalEvent,
) -> String {
    let title = clean_opt(event.title.as_deref());
    let need = clean_opt(event.need.as_deref());
    let reason = clean_opt(event.reason.as_deref());
    let detail = clean_opt(event.detail.as_deref());
    let action = clean_opt(event.action.as_deref());

    let mut named = Vec::new();
    for (prefix, field) in [
        ("flow ", flow),
        ("step ", step),
        ("", pr),
        ("", title.as_deref()),
        ("", issue),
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
    if kind == ENDED_KIND {
        "ended".to_owned()
    } else {
        kind_label(kind)
    }
}

fn kind_label(kind: &str) -> String {
    let label = kind.replace('_', " ");
    if label.is_empty() {
        "event".to_owned()
    } else {
        label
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
    },
    Activity {
        at: SystemTime,
        ordinal: usize,
        kind: String,
        worktree: Option<String>,
        agent: Option<String>,
    },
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

    fn activity_kind(&self) -> Option<&str> {
        match &self.kind {
            InboxKind::Activity { kind, .. } => Some(kind.as_str()),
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

    fn display_preview(&self) -> Cow<'_, str> {
        match self.kind {
            InboxKind::Waiting {
                severity: WaitingSeverity::Error,
                ..
            } => {
                if self
                    .preview
                    .get(..5)
                    .is_some_and(|head| head.eq_ignore_ascii_case("error"))
                {
                    Cow::Borrowed(self.preview.as_str())
                } else {
                    Cow::Owned(format!("Error: {}", self.preview))
                }
            }
            InboxKind::Need { .. }
            | InboxKind::Waiting {
                severity: WaitingSeverity::Blocked,
                ..
            }
            | InboxKind::FinishedView { .. }
            | InboxKind::FinishedEnded { .. }
            | InboxKind::Activity { .. } => Cow::Borrowed(self.preview.as_str()),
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

fn activity_glyph(kind: &str) -> Span<'static> {
    match kind {
        "agent_waiting" | "needs_you" => Span::styled(
            format!("{} ", icons::INBOX),
            Style::new()
                .fg(moonlight::YELLOW)
                .add_modifier(Modifier::BOLD),
        ),
        "agent_ended" | "agent_stopped_waiting" | "needs_you_done" => Span::styled(
            format!("{} ", icons::INBOX),
            Style::new().fg(moonlight::GREEN),
        ),
        "orchestrator_note" | "orchestrator_ended" => Span::styled(
            format!("{} ", icons::ORCHESTRATOR),
            Style::new().fg(moonlight::CYAN),
        ),
        "flow_aborted" | "flow_not_started" => {
            Span::styled(format!("{} ", icons::FLOW), Style::new().fg(moonlight::RED))
        }
        "flow_paused" => Span::styled(
            format!("{} ", icons::FLOW),
            Style::new().fg(moonlight::YELLOW),
        ),
        "flow_landed" | "flow_done" => Span::styled(
            format!("{} ", icons::FLOW),
            Style::new().fg(moonlight::GREEN),
        ),
        "flow_started"
        | "step_started"
        | "flow_resumed"
        | "flow_retried"
        | "flow_switched"
        | "flow_taken_over"
        | "step_reported"
        | "automation_created"
        | "automation_updated"
        | "automation_removed"
        | "automation_run_started"
        | "automation_run_finished" => Span::styled(
            format!("{} ", icons::FLOW),
            Style::new().fg(moonlight::BLUE),
        ),
        "checks_failing" | "pr_closed" => Span::styled(
            format!("{} ", icons::PULL_REQUEST),
            Style::new().fg(moonlight::RED),
        ),
        "checks_passing" | "pr_merged" => Span::styled(
            format!("{} ", icons::PULL_REQUEST),
            Style::new().fg(moonlight::GREEN),
        ),
        "pr_opened" | "issue_filed" => Span::styled(
            format!("{} ", icons::PULL_REQUEST),
            Style::new().fg(moonlight::MAUVE),
        ),
        "review_posted" | "ack_posted" => Span::styled(
            format!("{} ", icons::REVIEW),
            Style::new().fg(moonlight::CYAN),
        ),
        _ => Span::styled(
            format!("{} ", icons::WORKTREE),
            Style::new().fg(moonlight::MUTE),
        ),
    }
}

fn activity_preview_style(kind: &str) -> Style {
    match kind {
        "checks_failing" | "flow_aborted" | "flow_not_started" | "pr_closed" => {
            Style::new().fg(moonlight::RED)
        }
        "agent_waiting" | "flow_paused" | "needs_you" => Style::new().fg(moonlight::YELLOW),
        "checks_passing" | "pr_merged" | "flow_landed" | "flow_done" => {
            Style::new().fg(moonlight::GREEN)
        }
        _ => Style::new().fg(moonlight::MUTE),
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
        let preview_room = available.saturating_sub(age_reserve).max(1);
        let display_preview = self.display_preview();
        let preview = sidebar::cut(&display_preview, preview_room);
        let mut detail_pieces = Vec::new();
        let mut used = cells(&preview) + age_reserve;
        if let Some(kind) = self.activity_kind() {
            let label = kind_label(kind);
            if label != self.preview {
                let needed = cells(&label) + dot_cells + used;
                if needed <= available {
                    used = needed;
                    detail_pieces.push(Piece::shed(label, mute));
                }
            }
        }
        if let Some(agent) = self.agent().filter(|agent| !agent.is_empty()) {
            let needed = cells(agent) + dot_cells + used;
            if needed <= available {
                detail_pieces.push(Piece::shed(agent.to_owned(), mute));
            }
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

    let mut waiting_entries = Vec::new();
    let mut finished_entries = Vec::new();
    let cutoff = wall.checked_sub(DONE_FOR);
    let mut waiting_ordinals: HashMap<(Machine, AgentIdentity), usize> = HashMap::new();
    let mut finished_view_ordinals: HashMap<(Machine, AgentIdentity), usize> = HashMap::new();
    let mut ended_ordinals: HashMap<(Machine, SystemTime), usize> = HashMap::new();

    for input in agents_in {
        let status = AgentStatus::of_api(input.agent);
        let since = input
            .agent
            .status_since
            .and_then(|at| SystemTime::try_from(at).ok());
        let harness = agents::of(input.agent);
        let agent_name = agent_label(input.agent, harness);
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
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unplaced".to_owned());

        match status {
            AgentStatus::Blocked { reason, message } => {
                let slot = waiting_ordinals
                    .entry((input.on.clone(), identity.clone()))
                    .or_insert(0);
                let ordinal = *slot;
                *slot += 1;
                let preview = message
                    .as_ref()
                    .map(|m| sanitize_line(m.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| blocked_phrase(&reason));
                waiting_entries.push(InboxEntry {
                    on: input.on,
                    machine: input.machine,
                    project,
                    preview,
                    place: input.place,
                    kind: InboxKind::Waiting {
                        identity,
                        ordinal,
                        worktree: input.worktree,
                        agent: agent_name,
                        harness,
                        severity: WaitingSeverity::Blocked,
                        since,
                    },
                });
            }
            AgentStatus::Error { message } => {
                let slot = waiting_ordinals
                    .entry((input.on.clone(), identity.clone()))
                    .or_insert(0);
                let ordinal = *slot;
                *slot += 1;
                let preview = message
                    .as_ref()
                    .map(|m| sanitize_line(m.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "errored".to_owned());
                waiting_entries.push(InboxEntry {
                    on: input.on,
                    machine: input.machine,
                    project,
                    preview,
                    place: input.place,
                    kind: InboxKind::Waiting {
                        identity,
                        ordinal,
                        worktree: input.worktree,
                        agent: agent_name,
                        harness,
                        severity: WaitingSeverity::Error,
                        since,
                    },
                });
            }
            AgentStatus::Done { message } => {
                if let (Some(cutoff), Some(at)) = (cutoff, since)
                    && at < cutoff
                {
                    continue;
                }
                let slot = finished_view_ordinals
                    .entry((input.on.clone(), identity.clone()))
                    .or_insert(0);
                let ordinal = *slot;
                *slot += 1;
                let preview = message
                    .as_ref()
                    .map(|m| sanitize_line(m.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "done".to_owned());
                finished_entries.push(InboxEntry {
                    on: input.on,
                    machine: input.machine,
                    project,
                    preview,
                    place: input.place,
                    kind: InboxKind::FinishedView {
                        identity,
                        ordinal,
                        worktree: input.worktree,
                        agent: agent_name,
                        harness,
                        since,
                    },
                });
            }
            AgentStatus::Working
            | AgentStatus::Idle
            | AgentStatus::Stopped
            | AgentStatus::Shell
            | AgentStatus::Other(_)
            | AgentStatus::Unreported => {}
        }
    }

    for input in ended {
        if input.event.kind != ENDED_KIND {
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
            .unwrap_or_else(|| kind_label(&input.event.kind));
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
            },
        });
    }
    entries.sort_by_key(|entry| Reverse(entry.since()));
    entries.truncate(ENTRIES_MAX);
    entries
}

#[must_use]
pub fn activity_headers(
    filter: ActivityFilter,
    offline: &[String],
    journal_errors: &[(String, String)],
) -> Vec<String> {
    let mut lines = vec![format!("Activity · {}", filter.name())];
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

    use lune_protocol::program_status::Message;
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
            kind: ENDED_KIND.to_owned(),
            project: Some("lune".to_owned()),
            worktree: Some("feat-inbox".to_owned()),
            flow: None,
            step: None,
            agent: Some("codex".to_owned()),
            pr: None,
            issue: None,
            preview: "All checks green".to_owned(),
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
                    kind: ENDED_KIND.to_owned(),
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
                    kind: ENDED_KIND.to_owned(),
                    project: Some("lune".to_owned()),
                    worktree: Some("wt-a".to_owned()),
                    detail: Some("first reply".to_owned()),
                    ..api::JournalEvent::default()
                },
                api::JournalEvent {
                    at: Some(proto_ts(day + 400)),
                    kind: ENDED_KIND.to_owned(),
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
        assert_eq!(ended[0].kind, ENDED_KIND);
        assert_eq!(ended[0].worktree.as_deref(), Some("wt-b"));
        assert_eq!(ended[0].preview, "completed turn");
        assert_eq!(ended[1].kind, ENDED_KIND);
        assert_eq!(ended[1].worktree.as_deref(), Some("wt-a"));
        assert_eq!(ended[1].preview, "first reply");
        assert_eq!(ended[2].kind, "agent_waiting");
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
        assert_eq!(events[0].kind, "future_custom_event");
        assert_eq!(events[0].issue.as_deref(), Some("#330"));
        assert_eq!(events[0].preview, "#330");

        assert_eq!(events[1].kind, "needs_you");
        assert_eq!(events[1].preview, "need approve — do: merge PR");

        assert_eq!(events[2].kind, "step_started");
        assert_eq!(events[2].flow.as_deref(), Some("ship"));
        assert_eq!(events[2].step.as_deref(), Some("verify"));
        assert_eq!(
            events[2].preview,
            "flow ship step verify — ci: running tests"
        );

        assert_eq!(events[3].kind, "pr_opened");
        assert_eq!(events[3].pr.as_deref(), Some("#1706"));
        assert_eq!(events[3].preview, "#1706 Add activity feed");
    }

    #[test]
    fn activity_filter_cycles_and_routes_known_and_unknown_kinds() {
        assert_eq!(ActivityFilter::All.next(), ActivityFilter::Agents);
        assert_eq!(ActivityFilter::Agents.next(), ActivityFilter::Flows);
        assert_eq!(ActivityFilter::Flows.next(), ActivityFilter::PullRequests);
        assert_eq!(ActivityFilter::PullRequests.next(), ActivityFilter::Reviews);
        assert_eq!(ActivityFilter::Reviews.next(), ActivityFilter::All);

        assert!(ActivityFilter::Agents.matches("agent_ended"));
        assert!(ActivityFilter::Agents.matches("agent_waiting"));
        assert!(ActivityFilter::Agents.matches("orchestrator_note"));
        assert!(!ActivityFilter::Agents.matches("pr_opened"));

        assert!(ActivityFilter::Flows.matches("flow_started"));
        assert!(ActivityFilter::Flows.matches("step_reported"));
        assert!(ActivityFilter::Flows.matches("automation_run_finished"));
        assert!(!ActivityFilter::Flows.matches("review_posted"));

        assert!(ActivityFilter::PullRequests.matches("pr_opened"));
        assert!(ActivityFilter::PullRequests.matches("checks_failing"));
        assert!(ActivityFilter::PullRequests.matches("pr_merged"));
        assert!(!ActivityFilter::PullRequests.matches("agent_ended"));

        assert!(ActivityFilter::Reviews.matches("review_posted"));
        assert!(ActivityFilter::Reviews.matches("ack_posted"));
        assert!(!ActivityFilter::Reviews.matches("pr_opened"));

        assert!(ActivityFilter::All.matches("brand_new_future_kind"));
        assert!(!ActivityFilter::Agents.matches("brand_new_future_kind"));
        assert!(!ActivityFilter::Flows.matches("brand_new_future_kind"));
        assert!(!ActivityFilter::PullRequests.matches("brand_new_future_kind"));
        assert!(!ActivityFilter::Reviews.matches("brand_new_future_kind"));
    }

    #[test]
    fn assemble_activity_sorts_newest_first_filters_categories_and_fits_widths() {
        let day = DONE_FOR.as_secs();
        let wall = ts(day + 1_000);
        let events = [
            EndedEvent {
                at: ts(100),
                kind: "pr_opened".to_owned(),
                project: Some("old".to_owned()),
                worktree: None,
                flow: None,
                step: None,
                agent: None,
                pr: Some("#1".to_owned()),
                issue: None,
                preview: "expired".to_owned(),
            },
            EndedEvent {
                at: ts(day + 200),
                kind: "flow_started".to_owned(),
                project: Some("lune".to_owned()),
                worktree: Some("wt-flow".to_owned()),
                flow: Some("ship".to_owned()),
                step: None,
                agent: None,
                pr: None,
                issue: None,
                preview: "flow ship".to_owned(),
            },
            EndedEvent {
                at: ts(day + 400),
                kind: "checks_failing".to_owned(),
                project: Some("lune".to_owned()),
                worktree: Some("wt-pr".to_owned()),
                flow: None,
                step: None,
                agent: None,
                pr: Some("#42".to_owned()),
                issue: None,
                preview: "#42 — clippy failed".to_owned(),
            },
            EndedEvent {
                at: ts(day + 600),
                kind: "review_posted".to_owned(),
                project: Some("lune".to_owned()),
                worktree: Some("wt-rev".to_owned()),
                flow: None,
                step: None,
                agent: None,
                pr: Some("#42".to_owned()),
                issue: None,
                preview: "#42 — LGTM".to_owned(),
            },
            EndedEvent {
                at: ts(day + 800),
                kind: "future_unknown_kind".to_owned(),
                project: Some("lune".to_owned()),
                worktree: None,
                flow: None,
                step: None,
                agent: None,
                pr: None,
                issue: None,
                preview: "future unknown kind".to_owned(),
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
        assert_eq!(all[0].activity_kind(), Some("future_unknown_kind"));
        assert_eq!(all[1].activity_kind(), Some("review_posted"));
        assert_eq!(all[2].activity_kind(), Some("checks_failing"));
        assert_eq!(all[3].activity_kind(), Some("flow_started"));
        assert!(all.iter().all(|entry| !entry.counts_in_badge()));
        assert!(all.iter().all(|entry| entry.need_target().is_none()));
        assert_eq!(InboxEntry::heading(&InboxGroup::Activity), None);

        let prs = assemble_activity(inputs(), ActivityFilter::PullRequests, wall);
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].activity_kind(), Some("checks_failing"));

        let reviews = assemble_activity(inputs(), ActivityFilter::Reviews, wall);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].activity_kind(), Some("review_posted"));

        let flows = assemble_activity(inputs(), ActivityFilter::Flows, wall);
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].activity_kind(), Some("flow_started"));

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
        let err_compact = plain(err_entry, 22);
        assert!(err_compact.contains("Error:"), "{err_compact}");
        for line in err_entry.lines(22, wall) {
            let text = line.to_string();
            assert!(cells(&text) <= 22, "overflowed compact width: {text:?}");
        }

        let pre_wide = plain(pre_entry, 60);
        assert!(pre_wide.contains("ERROR: timeout"), "{pre_wide}");
        assert!(!pre_wide.contains("Error: ERROR:"), "{pre_wide}");

        let def_wide = plain(def_entry, 60);
        assert!(def_wide.contains("errored"), "{def_wide}");
        assert!(!def_wide.contains("Error: errored"), "{def_wide}");
    }
}

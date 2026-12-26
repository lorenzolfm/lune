use std::cmp::Reverse;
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

pub const ENDED_KIND: &str = "agent_ended";
pub const RESOLVE_NEED: char = 'x';
pub const REFRESH: char = 'r';
pub const ENDED_MAX: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedEvent {
    pub at: SystemTime,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub agent: Option<String>,
    pub preview: String,
}

#[must_use]
pub fn ended_of_api(response: &api::JournalResponse, wall: SystemTime) -> Vec<EndedEvent> {
    let cutoff = wall.checked_sub(DONE_FOR);
    let mut ended: Vec<EndedEvent> = response
        .events
        .iter()
        .filter(|event| event.kind == ENDED_KIND)
        .filter_map(|event| {
            let at = event.at.and_then(|at| SystemTime::try_from(at).ok())?;
            if let Some(cutoff) = cutoff
                && at < cutoff
            {
                return None;
            }
            let preview = ended_preview(event);
            Some(EndedEvent {
                at,
                project: event
                    .project
                    .as_deref()
                    .map(sanitize_line)
                    .filter(|s| !s.is_empty()),
                worktree: event
                    .worktree
                    .as_deref()
                    .map(sanitize_line)
                    .filter(|s| !s.is_empty()),
                agent: event
                    .agent
                    .as_deref()
                    .map(sanitize_line)
                    .filter(|s| !s.is_empty()),
                preview,
            })
        })
        .collect();
    ended.sort_by_key(|event| Reverse(event.at));
    ended.truncate(ENDED_MAX);
    ended
}

fn ended_preview(event: &api::JournalEvent) -> String {
    for text in [
        event.detail.as_deref(),
        event.reason.as_deref(),
        event.title.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let clean = sanitize_line(text);
        if !clean.is_empty() {
            return clean;
        }
    }
    "ended".to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InboxGroup {
    NeedsYou,
    Waiting,
    Finished,
}

impl InboxGroup {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            InboxGroup::NeedsYou => "Needs you",
            InboxGroup::Waiting => "Waiting",
            InboxGroup::Finished => "Finished",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboxKey {
    Need {
        on: Machine,
        id: NonZeroU32,
    },
    Waiting {
        on: Machine,
        key: Option<TerminalKey>,
        seq: usize,
    },
    FinishedView {
        on: Machine,
        key: Option<TerminalKey>,
        seq: usize,
    },
    FinishedEnded {
        on: Machine,
        at: SystemTime,
        seq: usize,
    },
}

#[derive(Clone, Debug)]
pub struct InboxEntry {
    pub on: Machine,
    pub machine: Option<String>,
    pub group: InboxGroup,
    pub key: InboxKey,
    pub project: String,
    pub worktree: Option<String>,
    pub agent: Option<String>,
    pub harness: Option<Harness>,
    pub preview: String,
    pub since: Option<SystemTime>,
    pub place: Option<Place>,
    pub need_id: Option<NonZeroU32>,
    pub is_error: bool,
}

impl InboxEntry {
    #[must_use]
    pub const fn counts_in_badge(&self) -> bool {
        matches!(self.group, InboxGroup::NeedsYou | InboxGroup::Waiting)
    }

    #[must_use]
    pub fn need_target(&self) -> Option<NeedTarget> {
        let id = self.need_id?;
        Some(NeedTarget {
            on: self.on.clone(),
            id,
        })
    }

    #[must_use]
    pub fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    #[must_use]
    pub fn on(&self) -> &Machine {
        &self.on
    }

    fn title_text(&self) -> String {
        let mut base = match &self.worktree {
            Some(worktree) if !worktree.is_empty() && worktree != &self.project => {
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
        match self.group {
            InboxGroup::NeedsYou => Span::styled(
                format!("{} ", icons::INBOX),
                Style::new()
                    .fg(moonlight::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
            InboxGroup::Waiting => {
                let color = if self.is_error {
                    moonlight::RED
                } else {
                    moonlight::YELLOW
                };
                let icon = self.harness.map_or(icons::INBOX, icons::harness);
                Span::styled(
                    format!("{icon} "),
                    Style::new().fg(color).add_modifier(Modifier::BOLD),
                )
            }
            InboxGroup::Finished => {
                let icon = self.harness.map_or(icons::INBOX, icons::harness);
                Span::styled(format!("{icon} "), Style::new().fg(moonlight::GREEN))
            }
        }
    }

    fn preview_style(&self) -> Style {
        match self.group {
            InboxGroup::Waiting if self.is_error => Style::new().fg(moonlight::RED),
            InboxGroup::NeedsYou | InboxGroup::Waiting => Style::new().fg(moonlight::YELLOW),
            InboxGroup::Finished => Style::new().fg(moonlight::MUTE),
        }
    }
}

impl Entry for InboxEntry {
    type Key = InboxKey;
    type Group = InboxGroup;

    fn key(&self) -> InboxKey {
        self.key.clone()
    }

    fn group(&self) -> InboxGroup {
        self.group
    }

    fn heading(group: &InboxGroup) -> Option<String> {
        Some(group.name().to_owned())
    }

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>> {
        let glyph = self.glyph();
        let title = self.title_text();
        let title_style = match self.group {
            InboxGroup::NeedsYou | InboxGroup::Waiting => Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
            InboxGroup::Finished => Style::new().fg(moonlight::TEXT),
        };
        let mut lines = sections::named_lines(&glyph, &title, title_style, width);
        let mute = Style::new().fg(moonlight::MUTE);
        let indent = Line::raw(" ".repeat(DETAIL_INDENT));
        let mut detail_pieces = Vec::new();
        if let Some(agent) = &self.agent
            && !agent.is_empty()
        {
            detail_pieces.push(Piece::shed(agent.clone(), mute));
        }
        let preview_room = width.saturating_sub(DETAIL_INDENT).max(1);
        let preview = sidebar::cut(&self.preview, preview_room);
        detail_pieces.push(Piece::kept(preview, self.preview_style()));
        if let Some(since) = self.since {
            detail_pieces.push(Piece::kept(sidebar::age(since, wall), mute));
        }
        lines.extend(sections::pieced(detail_pieces, DOT, indent, width));
        lines
    }

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
        let since = self.since?;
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
                key: InboxKey::Need {
                    on: input.on.clone(),
                    id: input.id,
                },
                on: input.on,
                machine: input.machine,
                group: InboxGroup::NeedsYou,
                project,
                worktree: None,
                agent: None,
                harness: None,
                preview,
                since,
                place: input.place,
                need_id: Some(input.id),
                is_error: false,
            }
        })
        .collect();
    need_entries.sort_by_key(|entry| Reverse(entry.since));

    let mut waiting_entries = Vec::new();
    let mut finished_entries = Vec::new();
    let cutoff = wall.checked_sub(DONE_FOR);

    for (seq, input) in agents_in.into_iter().enumerate() {
        let status = AgentStatus::of_api(input.agent);
        let since = input
            .agent
            .status_since
            .and_then(|at| SystemTime::try_from(at).ok());
        let harness = agents::of(input.agent);
        let agent_name = agent_label(input.agent, harness);
        let key = input
            .agent
            .terminal
            .as_ref()
            .and_then(|raw| TerminalKey::of(raw).ok());
        let project = input
            .project
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unplaced".to_owned());

        match status {
            AgentStatus::Blocked { reason, .. } => {
                waiting_entries.push(InboxEntry {
                    key: InboxKey::Waiting {
                        on: input.on.clone(),
                        key,
                        seq,
                    },
                    on: input.on,
                    machine: input.machine,
                    group: InboxGroup::Waiting,
                    project,
                    worktree: input.worktree,
                    agent: Some(agent_name),
                    harness,
                    preview: blocked_phrase(&reason),
                    since,
                    place: input.place,
                    need_id: None,
                    is_error: false,
                });
            }
            AgentStatus::Error { message } => {
                let preview = message
                    .as_ref()
                    .map(|m| sanitize_line(m.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "errored".to_owned());
                waiting_entries.push(InboxEntry {
                    key: InboxKey::Waiting {
                        on: input.on.clone(),
                        key,
                        seq,
                    },
                    on: input.on,
                    machine: input.machine,
                    group: InboxGroup::Waiting,
                    project,
                    worktree: input.worktree,
                    agent: Some(agent_name),
                    harness,
                    preview,
                    since,
                    place: input.place,
                    need_id: None,
                    is_error: true,
                });
            }
            AgentStatus::Done { message } => {
                if let (Some(cutoff), Some(at)) = (cutoff, since)
                    && at < cutoff
                {
                    continue;
                }
                let preview = message
                    .as_ref()
                    .map(|m| sanitize_line(m.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "done".to_owned());
                finished_entries.push(InboxEntry {
                    key: InboxKey::FinishedView {
                        on: input.on.clone(),
                        key,
                        seq,
                    },
                    on: input.on,
                    machine: input.machine,
                    group: InboxGroup::Finished,
                    project,
                    worktree: input.worktree,
                    agent: Some(agent_name),
                    harness,
                    preview,
                    since,
                    place: input.place,
                    need_id: None,
                    is_error: false,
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

    for (seq, input) in ended.into_iter().enumerate() {
        if let Some(cutoff) = cutoff
            && input.event.at < cutoff
        {
            continue;
        }
        let project = input
            .event
            .project
            .clone()
            .unwrap_or_else(|| "agent".to_owned());
        finished_entries.push(InboxEntry {
            key: InboxKey::FinishedEnded {
                on: input.on.clone(),
                at: input.event.at,
                seq,
            },
            on: input.on,
            machine: input.machine,
            group: InboxGroup::Finished,
            project,
            worktree: input.event.worktree.clone(),
            agent: input.event.agent.clone(),
            harness: None,
            preview: input.event.preview.clone(),
            since: Some(input.event.at),
            place: input.place,
            need_id: None,
            is_error: false,
        });
    }

    waiting_entries.sort_by_key(|entry| Reverse(entry.since));
    finished_entries.sort_by_key(|entry| Reverse(entry.since));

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
        BlockedReason::Other(word) => sanitize_line(word.as_str()),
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
    use lune_protocol::v1 as api;
    use prost_types::Timestamp;

    use super::*;
    use crate::sweep::cells;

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

    fn make_agent(status: &AgentStatus, secs: u64) -> api::Agent {
        api::Agent {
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
            &AgentStatus::Blocked {
                reason: BlockedReason::Question,
                message: None,
            },
            9_500,
        );
        let errored = make_agent(
            &AgentStatus::Error {
                message: Message::parse("message", "rate limited").ok(),
            },
            9_900,
        );
        let working = make_agent(&AgentStatus::Working, 9_950);
        let done = make_agent(
            &AgentStatus::Done {
                message: Some(Message::parse("message", "Finished wiring with tests").unwrap()),
            },
            9_700,
        );

        let ended = EndedEvent {
            at: ts(9_850),
            project: Some("lune".to_owned()),
            worktree: Some("feat-inbox".to_owned()),
            agent: Some("codex".to_owned()),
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
                event: &ended,
                place: None,
            }],
            wall,
        );

        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].group, InboxGroup::NeedsYou);
        assert_eq!(entries[0].project, "elo");
        assert_eq!(entries[1].group, InboxGroup::NeedsYou);
        assert_eq!(entries[1].project, "lune");

        assert_eq!(entries[2].group, InboxGroup::Waiting);
        assert_eq!(entries[2].worktree.as_deref(), Some("wt-2"));
        assert!(entries[2].is_error);
        assert_eq!(entries[2].preview, "rate limited");

        assert_eq!(entries[3].group, InboxGroup::Waiting);
        assert_eq!(entries[3].worktree.as_deref(), Some("wt-1"));
        assert_eq!(entries[3].preview, "asks a question");

        assert_eq!(entries[4].group, InboxGroup::Finished);
        assert_eq!(entries[4].worktree.as_deref(), Some("feat-inbox"));
        assert_eq!(entries[4].preview, "All checks green");

        assert_eq!(entries[5].group, InboxGroup::Finished);
        assert_eq!(entries[5].worktree.as_deref(), Some("wt-4"));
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
        assert_eq!(ended.len(), 2);
        assert_eq!(ended[0].worktree.as_deref(), Some("wt-b"));
        assert_eq!(ended[0].preview, "completed turn");
        assert_eq!(ended[1].worktree.as_deref(), Some("wt-a"));
        assert_eq!(ended[1].preview, "first reply");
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
}

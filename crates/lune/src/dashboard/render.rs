use std::borrow::Cow;
use std::num::NonZeroU32;
use std::time::SystemTime;

use lune_domain::agent::{FlowHarness, Harness};
use lune_protocol::telemetry::UsedPermille;
use luned::api::{AutomationRunStatus, AutomationSessionMode};
use luned::keys::SingleKeyShortcuts;
use luned::log;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::review_findings::sanitize_display;
use crate::statusbar;
use crate::{icons, indicators, menu, moonlight, sidebar};

use super::model::{
    ActiveAgentState, AgentItem, AutomationDetail, AutomationItem, AutomationTarget, BoardView,
    FlowItem, GitHubBudgetView, GitHubQuotaView, Jump, MachineItem, NeedTarget, NeedsItem,
    NeedsKind, PullItem, QuietFlowStatus, Reach, SummaryCounts, UsageView,
};
use super::plots::{
    Seg, format_age, meter, meter_colour, mute, pace_of, quota_meter, rule, spark_3m, spend_bar,
    step_tracker, text,
};
use super::{AutomationOverlay, OverlayState, Section};

pub const WIDE_MIN_WIDTH: u16 = 100;
pub const WIDE_MIN_HEIGHT: u16 = 30;
const WIDE_LEFT_MIN: usize = 58;
const WIDE_RIGHT_MIN: usize = 38;
const NAME_CELLS_MIN: usize = 24;
const CONTEXT_METER_CELLS: usize = 8;
const QUOTA_METER_WIDE: usize = 16;
const QUOTA_METER_NARROW: usize = 9;
const SPEND_BAR_CELLS: usize = 16;
const MACHINE_METER_CELLS: usize = 10;
const MACHINE_SPARK_CELLS: usize = 15;
const WHEEL_ROWS: usize = 3;
const GITHUB_LABEL: &str = "GitHub";
const GITHUB_COMPACT_ENTRIES_MAX: usize = 3;

const _: () = assert!((WIDE_MIN_WIDTH as usize) >= WIDE_LEFT_MIN + WIDE_RIGHT_MIN);
const _: () = assert!(WIDE_MIN_HEIGHT >= 2 + 3 + 6 + 3);
const _: () = assert!(CONTEXT_METER_CELLS > 0);
const _: () = assert!(QUOTA_METER_WIDE >= QUOTA_METER_NARROW);
const _: () = assert!(QUOTA_METER_NARROW > 0);
const _: () = assert!(SPEND_BAR_CELLS > 0);
const _: () = assert!(MACHINE_METER_CELLS > 0);
const _: () = assert!(MACHINE_SPARK_CELLS > 0);
const _: () = assert!(WHEEL_ROWS > 0);
const _: () = assert!(GITHUB_LABEL.len() == 6);
const _: () = assert!(GITHUB_COMPACT_ENTRIES_MAX == 3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayoutMode {
    Wide,
    Narrow,
}

#[must_use]
pub(super) const fn layout_mode(area: Rect) -> LayoutMode {
    if area.width >= WIDE_MIN_WIDTH && area.height >= WIDE_MIN_HEIGHT {
        LayoutMode::Wide
    } else {
        LayoutMode::Narrow
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RowKind {
    Decorative,
    Passive,
    Jump(Jump),
    Need { id: NonZeroU32, jump: Jump },
    Automation(AutomationTarget),
    Unfold(Section),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EnterHint {
    Open,
    Details,
    Expand,
}

impl EnterHint {
    #[must_use]
    const fn label(self) -> &'static str {
        match self {
            EnterHint::Open => " open",
            EnterHint::Details => " details",
            EnterHint::Expand => " expand",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Offered {
    Need(NeedTarget),
    Automation(AutomationTarget),
}

impl Offered {
    #[must_use]
    const fn enter_hint(&self) -> EnterHint {
        match self {
            Offered::Need(_) => EnterHint::Open,
            Offered::Automation(_) => EnterHint::Details,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum DrawnSelection {
    #[default]
    None,
    EnterOnly(EnterHint),
    Offered(Offered),
}

impl DrawnSelection {
    #[must_use]
    const fn enter_only(hint: Option<EnterHint>) -> DrawnSelection {
        match hint {
            Some(hint) => DrawnSelection::EnterOnly(hint),
            None => DrawnSelection::None,
        }
    }

    #[must_use]
    const fn enter_hint(&self) -> Option<EnterHint> {
        match self {
            DrawnSelection::None => None,
            DrawnSelection::EnterOnly(hint) => Some(*hint),
            DrawnSelection::Offered(offered) => Some(offered.enter_hint()),
        }
    }

    #[must_use]
    pub(super) fn into_offered(self) -> Option<Offered> {
        match self {
            DrawnSelection::Offered(offered) => Some(offered),
            DrawnSelection::None | DrawnSelection::EnterOnly(_) => None,
        }
    }
}

impl RowKind {
    #[must_use]
    pub(super) const fn is_selectable(&self) -> bool {
        !matches!(self, RowKind::Decorative)
    }

    #[must_use]
    pub(super) fn offered(&self) -> Option<Offered> {
        match self {
            RowKind::Need { id, jump } => {
                let on = match jump {
                    Jump::View { on, .. } | Jump::Worktree { on, .. } | Jump::Machine(on) => on,
                };
                Some(Offered::Need(NeedTarget {
                    on: on.clone(),
                    id: *id,
                }))
            }
            RowKind::Automation(target) => Some(Offered::Automation(target.clone())),
            RowKind::Decorative | RowKind::Passive | RowKind::Jump(_) | RowKind::Unfold(_) => None,
        }
    }

    #[must_use]
    pub(super) const fn enter_hint(&self) -> Option<EnterHint> {
        match self {
            RowKind::Jump(_) | RowKind::Need { .. } => Some(EnterHint::Open),
            RowKind::Automation(_) => Some(EnterHint::Details),
            RowKind::Unfold(_) => Some(EnterHint::Expand),
            RowKind::Decorative | RowKind::Passive => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct RenderedRow {
    pub segs: Vec<Seg>,
    harness: Option<Harness>,
    pub kind: RowKind,
}

impl RenderedRow {
    fn decorative(segs: Vec<Seg>) -> RenderedRow {
        RenderedRow {
            segs,
            harness: None,
            kind: RowKind::Decorative,
        }
    }

    fn passive(segs: Vec<Seg>) -> RenderedRow {
        RenderedRow {
            segs,
            harness: None,
            kind: RowKind::Passive,
        }
    }

    fn jumpable(segs: Vec<Seg>, jump: Option<Jump>) -> RenderedRow {
        let kind = jump.map_or(RowKind::Passive, RowKind::Jump);
        RenderedRow {
            segs,
            kind,
            harness: None,
        }
    }

    fn unfold(segs: Vec<Seg>, section: Section) -> RenderedRow {
        RenderedRow {
            segs,
            harness: None,
            kind: RowKind::Unfold(section),
        }
    }

    fn automation(segs: Vec<Seg>, target: AutomationTarget) -> RenderedRow {
        RenderedRow {
            segs,
            harness: None,
            kind: RowKind::Automation(target),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum SectionBody {
    Rows(Vec<RenderedRow>),
    Collapsed(Line<'static>),
}

#[derive(Clone, Debug)]
pub(super) struct SectionPlan {
    pub body: SectionBody,
    pub viewport_rows: usize,
}

impl SectionPlan {
    fn rows_plan(rows: Vec<RenderedRow>, viewport_rows: usize) -> SectionPlan {
        SectionPlan {
            body: SectionBody::Rows(rows),
            viewport_rows,
        }
    }

    fn collapsed(summary: Line<'static>, viewport_rows: usize) -> SectionPlan {
        SectionPlan {
            body: SectionBody::Collapsed(summary),
            viewport_rows,
        }
    }

    #[must_use]
    pub(super) fn rows(&self) -> &[RenderedRow] {
        match &self.body {
            SectionBody::Rows(rows) => rows,
            SectionBody::Collapsed(_) => &[],
        }
    }

    #[must_use]
    pub(super) fn collapsed_summary(&self) -> Option<&Line<'static>> {
        match &self.body {
            SectionBody::Rows(_) => None,
            SectionBody::Collapsed(summary) => Some(summary),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Notch {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scroll {
    Follows(usize),
    Held(usize),
}

impl Default for Scroll {
    fn default() -> Scroll {
        Scroll::Follows(0)
    }
}

impl Scroll {
    #[must_use]
    pub(super) const fn top(self) -> usize {
        match self {
            Scroll::Follows(top) | Scroll::Held(top) => top,
        }
    }

    #[must_use]
    pub(super) const fn is_held(self) -> bool {
        matches!(self, Scroll::Held(_))
    }

    #[must_use]
    pub(super) const fn follows(self) -> Scroll {
        Scroll::Follows(self.top())
    }

    #[must_use]
    pub(super) fn wheeled(self, notch: Notch, most: usize) -> Scroll {
        let top = self.top().min(most);
        let wheeled = match notch {
            Notch::Up => top.saturating_sub(WHEEL_ROWS),
            Notch::Down => top.saturating_add(WHEEL_ROWS).min(most),
        };
        assert!(wheeled <= most);
        if wheeled == self.top() {
            return self;
        }
        Scroll::Held(wheeled)
    }

    #[must_use]
    fn cursor_seen(self, cursor: usize, viewport: usize, len: usize) -> Scroll {
        assert!(viewport > 0);
        let most = len.saturating_sub(viewport);
        match self {
            Scroll::Held(top) => Scroll::Held(top.min(most)),
            Scroll::Follows(top) => {
                let top = if cursor < top {
                    cursor
                } else if cursor >= top + viewport {
                    cursor + 1 - viewport
                } else {
                    top
                };
                let top = top.min(most);
                assert!(top <= cursor);
                assert!(cursor < top + viewport);
                Scroll::Follows(top)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct FramePlan {
    pub mode: LayoutMode,
    pub boxes: [Rect; 6],
    pub sections: [SectionPlan; 6],
    pub body_height: usize,
    pub summary: SummaryCounts,
    pub titles: [(&'static str, String); 6],
}

impl FramePlan {
    #[must_use]
    pub(super) fn narrow_lines(&self) -> usize {
        self.sections.iter().map(|plan| 1 + plan.rows().len()).sum()
    }
}

#[must_use]
pub(super) fn plan_frame(
    view: &BoardView<'_>,
    area: Rect,
    focused: Section,
    unfolded: [bool; 6],
) -> FramePlan {
    let mode = layout_mode(area);
    let body_height = usize::from(area.height.saturating_sub(2));
    match mode {
        LayoutMode::Wide => plan_wide(view, area, unfolded, body_height),
        LayoutMode::Narrow => plan_narrow(view, area, focused, unfolded, body_height),
    }
}

#[must_use]
pub(super) fn plan_unbounded(view: &BoardView<'_>) -> [SectionPlan; 6] {
    [
        SectionPlan::rows_plan(build_needs_rows(view, 120, None, true), 10),
        SectionPlan::rows_plan(build_flow_rows(view, 120, None), 10),
        SectionPlan::rows_plan(build_agent_rows(view, 120, None), 10),
        SectionPlan::rows_plan(build_pull_rows(view, 120, None, true), 10),
        SectionPlan::rows_plan(build_usage_full_rows(&view.usage, view.wall, 60), 10),
        SectionPlan::rows_plan(build_machine_rows(view, 120, None), 10),
    ]
}

fn plan_wide(
    view: &BoardView<'_>,
    area: Rect,
    unfolded: [bool; 6],
    body_height: usize,
) -> FramePlan {
    let boxes = wide_boxes(view, area);
    let cap_of = |section: Section| {
        let inner_h = usize::from(boxes[section.index()].height.saturating_sub(2));
        if unfolded[section.index()] {
            None
        } else {
            Some(inner_h)
        }
    };
    let inner_w = |section: Section| usize::from(boxes[section.index()].width.saturating_sub(2));
    let inner_h = |section: Section| usize::from(boxes[section.index()].height.saturating_sub(2));

    let sections = [
        SectionPlan::rows_plan(
            build_needs_rows(
                view,
                inner_w(Section::NeedsYou),
                cap_of(Section::NeedsYou),
                true,
            ),
            inner_h(Section::NeedsYou),
        ),
        SectionPlan::rows_plan(
            build_flow_rows(view, inner_w(Section::Flows), cap_of(Section::Flows)),
            inner_h(Section::Flows),
        ),
        SectionPlan::rows_plan(
            build_agent_rows(view, inner_w(Section::Agents), cap_of(Section::Agents)),
            inner_h(Section::Agents),
        ),
        SectionPlan::rows_plan(
            build_pull_rows(
                view,
                inner_w(Section::PullRequests),
                cap_of(Section::PullRequests),
                true,
            ),
            inner_h(Section::PullRequests),
        ),
        SectionPlan::rows_plan(
            build_usage_full_rows(&view.usage, view.wall, inner_w(Section::Usage)),
            inner_h(Section::Usage),
        ),
        SectionPlan::rows_plan(
            build_machine_rows(view, inner_w(Section::Machines), cap_of(Section::Machines)),
            inner_h(Section::Machines),
        ),
    ];

    FramePlan {
        mode: LayoutMode::Wide,
        boxes,
        sections,
        body_height,
        summary: view.summary.clone(),
        titles: Section::ALL.map(|section| section_title(view, section)),
    }
}

fn wide_boxes(view: &BoardView<'_>, area: Rect) -> [Rect; 6] {
    assert!(area.width >= WIDE_MIN_WIDTH);
    assert!(area.height >= WIDE_MIN_HEIGHT);

    let body_y = area.y + 1;
    let body_h = usize::from(area.height - 2);
    let width = usize::from(area.width);

    let needs_want = view.needs.len().max(1).saturating_add(2);
    let machines_want = view.machines.len().max(1).saturating_add(2);
    let automations_rows = if view.automations.is_empty() {
        0
    } else {
        view.automations.len().saturating_add(1)
    };
    let flows_want = (view.flows.len() + automations_rows)
        .max(1)
        .saturating_add(2);
    let pulls_want = view.pulls.len().max(1).saturating_add(2);

    let machines_h = machines_want.min((body_h / 3).max(3)).max(3);
    let needs_max = body_h.saturating_sub(machines_h + 6).max(3);
    let needs_h = needs_want.min(needs_max).max(3);
    let middle_h = body_h.saturating_sub(needs_h + machines_h);

    let left_w = (width * 7 / 12)
        .max(WIDE_LEFT_MIN)
        .min(width.saturating_sub(WIDE_RIGHT_MIN));
    let right_w = width - left_w;

    let flows_h = flows_want.min(middle_h.saturating_sub(3).max(3)).max(3);
    let agents_h = middle_h - flows_h;
    let pulls_h = pulls_want.min(middle_h.saturating_sub(3).max(3)).max(3);
    let usage_h = middle_h - pulls_h;

    assert_eq!(needs_h + middle_h + machines_h, body_h);
    assert!(flows_h >= 3 && agents_h >= 3);
    assert!(pulls_h >= 3 && usage_h >= 3);
    assert!(left_w >= WIDE_LEFT_MIN && right_w >= WIDE_RIGHT_MIN);

    let to_u16 = |value: usize| u16::try_from(value).expect("layout dimension fits in u16");
    let middle_y = body_y + to_u16(needs_h);
    let machines_y = middle_y + to_u16(middle_h);

    let boxes = [
        Rect::new(area.x, body_y, area.width, to_u16(needs_h)),
        Rect::new(area.x, middle_y, to_u16(left_w), to_u16(flows_h)),
        Rect::new(
            area.x,
            middle_y + to_u16(flows_h),
            to_u16(left_w),
            to_u16(agents_h),
        ),
        Rect::new(
            area.x + to_u16(left_w),
            middle_y,
            to_u16(right_w),
            to_u16(pulls_h),
        ),
        Rect::new(
            area.x + to_u16(left_w),
            middle_y + to_u16(pulls_h),
            to_u16(right_w),
            to_u16(usage_h),
        ),
        Rect::new(area.x, machines_y, area.width, to_u16(machines_h)),
    ];
    for rect in boxes {
        assert!(rect.width >= 3 && rect.height >= 3);
        assert!(rect.right() <= area.right());
        assert!(rect.bottom() <= area.bottom());
    }
    boxes
}

fn plan_narrow(
    view: &BoardView<'_>,
    area: Rect,
    focused: Section,
    unfolded: [bool; 6],
    body_height: usize,
) -> FramePlan {
    let width = usize::from(area.width);
    let compact_usage = build_usage_compact_rows(&view.usage, view.wall, width);
    let caps = narrow_caps(view, body_height, compact_usage.len());

    let sections = Section::ALL.map(|section| {
        let idx = section.index();
        let cap = caps[idx];
        let force_full = unfolded[idx]
            || (section == focused
                && (matches!(section, Section::Usage | Section::Machines) || cap == 0));

        if force_full {
            let rows = match section {
                Section::NeedsYou => build_needs_rows(view, width, None, false),
                Section::Flows => build_flow_rows(view, width, None),
                Section::Agents => build_agent_rows(view, width, None),
                Section::PullRequests => build_pull_rows(view, width, None, false),
                Section::Usage => build_usage_full_rows(&view.usage, view.wall, width),
                Section::Machines => build_machine_rows(view, width, None),
            };
            SectionPlan::rows_plan(rows, body_height)
        } else if cap == 0 {
            SectionPlan::collapsed(collapsed_summary(view, section), body_height)
        } else {
            let rows = match section {
                Section::NeedsYou => build_needs_rows(view, width, Some(cap), false),
                Section::Flows => build_flow_rows(view, width, Some(cap)),
                Section::Agents => build_agent_rows(view, width, Some(cap)),
                Section::PullRequests => build_pull_rows(view, width, Some(cap), false),
                Section::Usage => {
                    let mut rows = compact_usage.clone();
                    rows.truncate(cap);
                    rows
                }
                Section::Machines => build_machine_rows(view, width, Some(cap)),
            };
            SectionPlan::rows_plan(rows, body_height)
        }
    });

    FramePlan {
        mode: LayoutMode::Narrow,
        boxes: [Rect::default(); 6],
        sections,
        body_height,
        summary: view.summary.clone(),
        titles: Section::ALL.map(|section| section_title(view, section)),
    }
}

fn narrow_caps(view: &BoardView<'_>, body_height: usize, usage_compact_len: usize) -> [usize; 6] {
    let mut caps = [0usize; 6];
    let mut budget = body_height.saturating_sub(Section::ALL.len());

    let needs_want = view.needs.len().max(1);
    let needs_cap = needs_want.min((body_height / 2).max(1)).min(budget);
    caps[Section::NeedsYou.index()] = needs_cap;
    budget = budget.saturating_sub(needs_cap);

    let automations_rows = if view.automations.is_empty() {
        0
    } else {
        view.automations.len().saturating_add(1)
    };
    let flows_count = view.flows.len() + automations_rows;
    let flows_raw = flows_count.max(1);
    let agents_raw = view.agents.len().max(1);
    let pulls_raw = view.pulls.len().max(1);
    let usage_want = usage_compact_len.max(1);
    let machines_raw = view.machines.len().max(1);

    if flows_raw + agents_raw + pulls_raw + usage_want + machines_raw <= budget {
        caps[Section::Flows.index()] = flows_raw;
        caps[Section::Agents.index()] = agents_raw;
        caps[Section::PullRequests.index()] = pulls_raw;
        caps[Section::Usage.index()] = usage_want;
        caps[Section::Machines.index()] = machines_raw;
        assert!(caps.iter().sum::<usize>() <= body_height.saturating_sub(Section::ALL.len()));
        return caps;
    }

    let working = view
        .agents
        .iter()
        .filter(|item| item.state == ActiveAgentState::Working)
        .count();
    let quiet = view.agents.len().saturating_sub(working);
    let agents_want = if working > 0 && quiet > 0 {
        working + 1
    } else {
        agents_raw
    };

    let take = |want: usize, multi: bool, left: &mut usize| -> usize {
        if *left == 0 {
            return 0;
        }
        if multi && want > 1 && *left == 1 {
            return 0;
        }
        let got = want.min(*left);
        *left -= got;
        got
    };

    caps[Section::Flows.index()] = take(flows_raw, flows_count > 1, &mut budget);
    caps[Section::Agents.index()] = take(agents_want, view.agents.len() > 1, &mut budget);

    let pulls_cap =
        if view.pulls.len() > 2 && budget >= usage_want + 2 && pulls_raw + usage_want > budget {
            let got = (budget - usage_want).min(pulls_raw);
            budget -= got;
            got
        } else {
            take(pulls_raw, view.pulls.len() > 1, &mut budget)
        };
    caps[Section::PullRequests.index()] = pulls_cap;
    caps[Section::Usage.index()] = take(usage_want, false, &mut budget);
    caps[Section::Machines.index()] = take(machines_raw, view.machines.len() > 1, &mut budget);

    assert!(caps.iter().sum::<usize>() <= body_height.saturating_sub(Section::ALL.len()));
    caps
}

fn collapsed_summary(view: &BoardView<'_>, section: Section) -> Line<'static> {
    let summary = match section {
        Section::NeedsYou => {
            if view.needs.is_empty() {
                "Nothing needs you".to_owned()
            } else {
                format!("{} waiting", view.needs.len())
            }
        }
        Section::Flows if view.flows.is_empty() && view.automations.is_empty() => {
            "no flows".to_owned()
        }
        Section::Flows if view.flows.is_empty() => {
            let word = plural(view.automations.len(), "automation", "automations");
            format!("{} scheduled {word}", view.automations.len())
        }
        Section::Flows => {
            let mut line = Line::default();
            for (at, item) in view.flows.iter().take(3).enumerate() {
                line.push_span(" ");
                let separator = match item.flow.harness {
                    Some(harness) => Span::styled(icons::harness(harness), text()),
                    None => Span::styled(if at == 0 { " " } else { "·" }, mute()),
                };
                line.push_span(separator);
                line.extend(sidebar::harness_next_spans(item.flow.harness_next));
                line.push_span(Span::styled(
                    format!(
                        " {} {}",
                        name_clipped(&item.flow.name, NAME_CELLS_MIN),
                        item.flow.step
                    ),
                    mute(),
                ));
            }
            return line;
        }
        Section::Agents => {
            if view.agents.is_empty() {
                "no agents".to_owned()
            } else {
                format!("{} agents", view.agents.len())
            }
        }
        Section::PullRequests => {
            if view.pulls.is_empty() {
                "no open pull requests".to_owned()
            } else {
                view.pulls
                    .iter()
                    .take(3)
                    .map(|item| item.pull.number.clone())
                    .collect::<Vec<_>>()
                    .join(" · ")
            }
        }
        Section::Usage => {
            let mut parts: Vec<String> = view
                .summary
                .header_windows
                .iter()
                .map(|(harness, window)| {
                    format!(
                        "{} {} {}",
                        harness.program(),
                        window.label.as_str(),
                        statusbar::format_percent(window.used_permille, false)
                    )
                })
                .collect();
            if view.usage.total_spend.reported > 0 {
                parts.push(statusbar::format_cost(view.usage.total_spend.micro_usd));
            }
            if let Some(github) = &view.usage.github_budget
                && let Some(graphql) = github.graphql
            {
                parts.push(format!("gh {}/{}", graphql.remaining, graphql.limit));
            }
            if parts.is_empty() {
                "no usage or spend".to_owned()
            } else {
                parts.join(" · ")
            }
        }
        Section::Machines => {
            if view.machines.is_empty() {
                "no machines".to_owned()
            } else {
                view.machines
                    .iter()
                    .map(|item| match &item.machine.reach {
                        Reach::Here | Reach::Reached => match item.gauges.used {
                            Some(used) => format!(
                                "{} {}",
                                item.machine.name,
                                statusbar::format_percent(used.cpu, false)
                            ),
                            None => item.machine.name.clone(),
                        },
                        Reach::Reaching => format!("{} reaching", item.machine.name),
                        Reach::Unreached(_) => format!("{} down", item.machine.name),
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            }
        }
    };
    Span::styled(format!("   {summary}"), mute()).into()
}

#[derive(Default)]
pub(super) struct DrawnFrame {
    pub(super) selection: DrawnSelection,
    pub(super) focused_row: Option<Rect>,
}

pub(super) fn draw_frame(
    plan: &FramePlan,
    focused: Section,
    rows: &mut [usize; 6],
    box_scroll: &mut [Scroll; 6],
    narrow_scroll: &mut Scroll,
    buffer: &mut Buffer,
    area: Rect,
    pane_focused: bool,
    shortcuts: SingleKeyShortcuts,
) -> DrawnFrame {
    if area.is_empty() {
        return DrawnFrame::default();
    }
    assert_eq!(plan.mode, layout_mode(area));
    assert_eq!(plan.body_height, usize::from(area.height.saturating_sub(2)));
    if plan.mode == LayoutMode::Wide {
        for rect in plan.boxes {
            assert!(rect.x >= area.x);
            assert!(rect.y >= area.y);
            assert!(rect.right() <= area.right());
            assert!(rect.bottom() <= area.bottom());
        }
    }
    draw_header(&plan.summary, buffer, area);
    if area.height == 1 {
        return DrawnFrame::default();
    }
    if area.height == 2 {
        draw_footer(buffer, area, &DrawnSelection::None, shortcuts);
        return DrawnFrame::default();
    }

    let drawn = match plan.mode {
        LayoutMode::Wide => draw_wide(plan, focused, rows, box_scroll, buffer, pane_focused),
        LayoutMode::Narrow => draw_narrow(
            plan,
            focused,
            rows,
            narrow_scroll,
            buffer,
            area,
            pane_focused,
        ),
    };
    draw_footer(buffer, area, &drawn.selection, shortcuts);
    drawn
}

fn draw_header(summary: &SummaryCounts, buffer: &mut Buffer, area: Rect) {
    let width = usize::from(area.width);
    let wide = width >= 96;

    let flows_word = plural(summary.running_flows, "flow", "flows");
    let prs_word = plural(summary.open_pulls, "PR", "PRs");
    let mut left_parts = vec![
        format!("{} need you", summary.needs_you),
        format!("{} working", summary.working_agents),
        if wide {
            format!("{} {flows_word} running", summary.running_flows)
        } else {
            format!("{} {flows_word}", summary.running_flows)
        },
        if wide {
            format!("{} {prs_word} open", summary.open_pulls)
        } else {
            format!("{} {prs_word}", summary.open_pulls)
        },
    ];
    if summary.machines_down > 0 {
        if wide {
            left_parts.push(format!(
                "{} of {} machines down",
                summary.machines_down, summary.machines_total
            ));
        } else {
            let machine_word = plural(summary.machines_down, "machine", "machines");
            left_parts.push(format!("{} {machine_word} down", summary.machines_down));
        }
    }

    let left_text = left_parts.join(" · ");
    let mut spans = vec![
        Span::raw(" "),
        Span::styled("lune", text().add_modifier(Modifier::BOLD)),
        Span::raw("   "),
        Span::styled(left_text.clone(), text()),
    ];
    let left_width = 1 + 4 + 3 + left_text.width();

    if !summary.header_windows.is_empty() {
        let right_text = summary
            .header_windows
            .iter()
            .map(|(harness, window)| {
                format!(
                    "{} {} {}",
                    harness.program(),
                    window.label.as_str(),
                    statusbar::format_percent(window.used_permille, false)
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let right_width = right_text.width();
        if left_width + 2 + right_width < width {
            let pad = width - left_width - right_width - 1;
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(right_text, mute()));
        }
    }

    let line = Line::from(spans);
    buffer.set_line(area.x, area.y, &line, area.width);
}

#[derive(Clone, Copy)]
enum FooterTier {
    Full,
    Compact,
    NoMove,
    ActionsOnly,
}

impl FooterTier {
    const ALL: [Self; 4] = [Self::Full, Self::Compact, Self::NoMove, Self::ActionsOnly];

    #[must_use]
    const fn is_full(self) -> bool {
        matches!(self, Self::Full)
    }

    #[must_use]
    const fn show_tab(self) -> bool {
        match self {
            Self::Full | Self::Compact | Self::NoMove => true,
            Self::ActionsOnly => false,
        }
    }

    #[must_use]
    const fn show_move(self) -> bool {
        match self {
            Self::Full | Self::Compact => true,
            Self::NoMove | Self::ActionsOnly => false,
        }
    }
}

const FOOTER_ITEMS_MAX: usize = 8;

const _: () = assert!(!FooterTier::ALL.is_empty());
const _: () = assert!(FOOTER_ITEMS_MAX > 0);

enum OfferedKeys {
    None,
    Need {
        resolve: String,
    },
    Automation {
        pause: String,
        pause_desc: &'static str,
        run: String,
    },
}

impl OfferedKeys {
    #[must_use]
    fn of(selection: &DrawnSelection, shortcuts: SingleKeyShortcuts) -> OfferedKeys {
        match selection {
            DrawnSelection::None | DrawnSelection::EnterOnly(_) => OfferedKeys::None,
            DrawnSelection::Offered(Offered::Need(_)) => OfferedKeys::Need {
                resolve: menu::pane_keys("r", shortcuts).unwrap_or_else(|| {
                    menu::space_keys(crate::actions::Action::DashboardResolveNeed)
                }),
            },
            DrawnSelection::Offered(Offered::Automation(target)) => OfferedKeys::Automation {
                pause: menu::pane_keys("p", shortcuts).unwrap_or_else(|| {
                    menu::space_keys(crate::actions::Action::DashboardToggleAutomationPause)
                }),
                pause_desc: if target.paused { " resume" } else { " pause" },
                run: menu::pane_keys("x", shortcuts).unwrap_or_else(|| {
                    menu::space_keys(crate::actions::Action::DashboardRunAutomationNow)
                }),
            },
        }
    }
}

fn draw_footer(
    buffer: &mut Buffer,
    area: Rect,
    selection: &DrawnSelection,
    shortcuts: SingleKeyShortcuts,
) {
    assert!(!area.is_empty());
    let offered_keys = OfferedKeys::of(selection, shortcuts);
    let enter_hint = selection.enter_hint();
    let width_max = usize::from(area.width);
    let mut chosen = Line::default();
    for tier in FooterTier::ALL {
        let mut items = Vec::with_capacity(FOOTER_ITEMS_MAX);
        if tier.show_tab() {
            items.push((
                FooterKeys::Pane("Tab"),
                if tier.is_full() {
                    " next section"
                } else {
                    " section"
                },
            ));
        }
        if tier.is_full() {
            items.push((FooterKeys::Pane("Shift-Tab"), " back"));
        }
        if tier.show_move() {
            items.push((FooterKeys::Pane("j/k"), " move"));
        }
        if let Some(hint) = enter_hint {
            items.push((FooterKeys::Pane("Enter"), hint.label()));
        }
        match &offered_keys {
            OfferedKeys::None => {}
            OfferedKeys::Need { resolve } => {
                items.push((FooterKeys::Fixed(resolve), " resolve"));
            }
            OfferedKeys::Automation {
                pause,
                pause_desc,
                run,
            } => {
                items.push((FooterKeys::Fixed(pause), *pause_desc));
                items.push((FooterKeys::Fixed(run), " run"));
            }
        }
        if tier.is_full() {
            items.push((FooterKeys::Pane("g/G"), " first/last"));
        }
        items.push((FooterKeys::Pane("?"), " keys"));
        assert!(items.len() <= FOOTER_ITEMS_MAX);

        let line = footer_hints_line(items, shortcuts);
        if line.spans.is_empty() && !chosen.spans.is_empty() {
            continue;
        }
        let fits = line.width() <= width_max;
        chosen = line;
        if fits {
            break;
        }
    }
    write_footer_line(buffer, area, &chosen);
}

#[derive(Clone, Copy)]
enum FooterKeys<'a> {
    Pane(&'static str),
    Fixed(&'a str),
}

#[must_use]
fn footer_hints_line<'a>(
    items: impl IntoIterator<Item = (FooterKeys<'a>, &'static str)>,
    shortcuts: SingleKeyShortcuts,
) -> Line<'a> {
    let mut spans = Vec::new();
    for (keys, desc) in items {
        assert_ne!(desc, "");
        let keys = match keys {
            FooterKeys::Pane(raw) => {
                assert_ne!(raw, "");
                let Some(resolved) = menu::pane_keys(raw, shortcuts) else {
                    continue;
                };
                Cow::Owned(resolved)
            }
            FooterKeys::Fixed(fixed) => Cow::Borrowed(fixed),
        };
        assert_ne!(keys.as_ref(), "");
        if spans.is_empty() {
            spans.push(Span::raw(" "));
        } else {
            spans.push(Span::styled(" · ", mute()));
        }
        spans.push(Span::styled(keys, text()));
        spans.push(Span::styled(desc, mute()));
    }
    let line = Line::from(spans);
    if !line.spans.is_empty() {
        assert!(line.width() > 1);
    }
    line
}

fn write_footer_line(buffer: &mut Buffer, area: Rect, line: &Line<'_>) {
    assert!(!area.is_empty());
    let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    blank(buffer, row);
    buffer.set_line(row.x, row.y, line, row.width);
}

fn draw_key_hints(
    buffer: &mut Buffer,
    area: Rect,
    items: &[(&'static str, &'static str, bool)],
    shortcuts: SingleKeyShortcuts,
) {
    let line = footer_hints_line(
        items
            .iter()
            .filter_map(|&(keys, desc, show)| show.then_some((FooterKeys::Pane(keys), desc))),
        shortcuts,
    );
    write_footer_line(buffer, area, &line);
}

fn blank(buffer: &mut Buffer, rect: Rect) {
    for at in rect.positions() {
        buffer[at].reset();
    }
}

fn draw_wide(
    plan: &FramePlan,
    focused: Section,
    rows: &mut [usize; 6],
    box_scroll: &mut [Scroll; 6],
    buffer: &mut Buffer,
    pane_focused: bool,
) -> DrawnFrame {
    let mut drawn = DrawnFrame::default();
    for section in Section::ALL {
        let idx = section.index();
        let rect = plan.boxes[idx];
        if rect.width < 3 || rect.height < 3 {
            continue;
        }
        let is_focused = pane_focused && section == focused;
        let border = if is_focused {
            Style::new().fg(moonlight::ACCENT)
        } else {
            rule()
        };
        let (title, count) = &plan.titles[idx];
        draw_box_border(buffer, rect, title, count, border);

        let inner_w = rect.width.saturating_sub(2);
        let inner_h = usize::from(rect.height.saturating_sub(2));
        if section == focused {
            drawn.focused_row = Some(Rect::new(rect.x + 1, rect.y, inner_w, 1));
        }
        let section_rows = plan.sections[idx].rows();
        if section_rows.is_empty() {
            continue;
        }
        let max_row = section_rows.len().saturating_sub(1);
        rows[idx] = rows[idx].min(max_row);
        let selected = rows[idx];
        if pane_focused && section == focused {
            drawn.selection = DrawnSelection::enter_only(section_rows[selected].kind.enter_hint());
        }

        box_scroll[idx] = box_scroll[idx].cursor_seen(selected, inner_h, section_rows.len());
        let top = box_scroll[idx].top();

        for (offset, row) in section_rows.iter().enumerate().skip(top).take(inner_h) {
            let y =
                rect.y + 1 + u16::try_from(offset - top).expect("visible row offset fits in u16");
            if section == focused && offset == selected {
                drawn.focused_row = Some(Rect::new(rect.x + 1, y, inner_w, 1));
            }
            let active = section == focused && offset == selected && row.kind.is_selectable();
            if active
                && pane_focused
                && let Some(offered) = row.kind.offered()
            {
                assert_eq!(row.kind.enter_hint(), Some(offered.enter_hint()));
                drawn.selection = DrawnSelection::Offered(offered);
            }
            draw_content_row(buffer, rect.x + 1, y, inner_w, row, active, pane_focused);
        }
    }
    drawn
}

fn draw_box_border(buffer: &mut Buffer, rect: Rect, title: &str, count: &str, border: Style) {
    assert!(rect.width >= 3);
    assert!(rect.height >= 3);
    let inner = usize::from(rect.width - 2);
    let mut top_spans = vec![
        Span::styled("┌", border),
        Span::styled(" ", border),
        Span::styled(title.to_owned(), text().add_modifier(Modifier::BOLD)),
    ];
    let mut used = 1 + title.width();
    if !count.is_empty() {
        top_spans.push(Span::styled(format!(" {count}"), mute()));
        used += 1 + count.width();
    }
    if used < inner {
        top_spans.push(Span::styled(" ", border));
        used += 1;
    }
    let dashes = inner.saturating_sub(used);
    if dashes > 0 {
        top_spans.push(Span::styled("─".repeat(dashes), border));
    }
    buffer.set_line(
        rect.x,
        rect.y,
        &Line::from(top_spans),
        rect.width.saturating_sub(1),
    );
    buffer[(rect.x + rect.width - 1, rect.y)]
        .set_symbol("┐")
        .set_style(border);

    let bottom_y = rect.y + rect.height - 1;
    for y in (rect.y + 1)..bottom_y {
        buffer[(rect.x, y)].set_symbol("│").set_style(border);
        buffer[(rect.x + rect.width - 1, y)]
            .set_symbol("│")
            .set_style(border);
    }

    let bottom = Line::from(vec![
        Span::styled("└", border),
        Span::styled("─".repeat(inner), border),
        Span::styled("┘", border),
    ]);
    buffer.set_line(rect.x, bottom_y, &bottom, rect.width);
}

enum NarrowLine<'a> {
    Heading {
        section: Section,
        summary: Option<&'a Line<'static>>,
    },
    Row {
        row: &'a RenderedRow,
        active: bool,
    },
}

fn draw_narrow(
    plan: &FramePlan,
    focused: Section,
    rows: &mut [usize; 6],
    narrow_scroll: &mut Scroll,
    buffer: &mut Buffer,
    area: Rect,
    pane_focused: bool,
) -> DrawnFrame {
    let mut drawn = DrawnFrame::default();
    let body_y = area.y + 1;
    let body_h = plan.body_height;
    assert!(body_h > 0, "draw_narrow requires a non-empty body");
    let mut lines: Vec<NarrowLine<'_>> = Vec::new();
    let mut focused_heading = 0usize;
    let mut focused_cursor = 0usize;

    for section in Section::ALL {
        let idx = section.index();
        let heading_at = lines.len();
        if section == focused {
            focused_heading = heading_at;
            focused_cursor = heading_at;
        }
        lines.push(NarrowLine::Heading {
            section,
            summary: plan.sections[idx].collapsed_summary(),
        });

        let section_rows = plan.sections[idx].rows();
        if section_rows.is_empty() {
            continue;
        }
        let max_row = section_rows.len().saturating_sub(1);
        rows[idx] = rows[idx].min(max_row);
        let selected = rows[idx];
        if pane_focused && section == focused {
            drawn.selection = DrawnSelection::enter_only(section_rows[selected].kind.enter_hint());
        }

        for (offset, row) in section_rows.iter().enumerate() {
            let active = section == focused && offset == selected && row.kind.is_selectable();
            if section == focused && offset == selected {
                focused_cursor = lines.len();
            }
            lines.push(NarrowLine::Row { row, active });
        }
    }

    assert_eq!(lines.len(), plan.narrow_lines());
    assert!(focused_heading <= focused_cursor);
    *narrow_scroll = narrow_scroll.cursor_seen(focused_cursor, body_h, lines.len());
    if let Scroll::Follows(top) = *narrow_scroll
        && focused_heading < top
        && focused_cursor - focused_heading < body_h
    {
        *narrow_scroll = Scroll::Follows(focused_heading);
    }
    let top = narrow_scroll.top();

    for (offset, line) in lines.iter().skip(top).take(body_h).enumerate() {
        let y = body_y + u16::try_from(offset).expect("narrow row offset fits in u16");
        if top + offset == focused_cursor {
            drawn.focused_row = Some(Rect::new(area.x, y, area.width, 1));
        }
        match line {
            NarrowLine::Heading { section, summary } => {
                let is_focused = pane_focused && *section == focused;
                let rule_style = if is_focused {
                    Style::new().fg(moonlight::ACCENT)
                } else {
                    rule()
                };
                let (title, count) = &plan.titles[section.index()];
                draw_heading_rule(
                    buffer, area.x, y, area.width, title, count, *summary, rule_style,
                );
            }
            NarrowLine::Row { row, active } => {
                if *active
                    && pane_focused
                    && let Some(offered) = row.kind.offered()
                {
                    assert_eq!(row.kind.enter_hint(), Some(offered.enter_hint()));
                    drawn.selection = DrawnSelection::Offered(offered);
                }
                draw_content_row(buffer, area.x, y, area.width, row, *active, pane_focused);
            }
        }
    }
    drawn
}

fn draw_heading_rule(
    buffer: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    title: &str,
    count: &str,
    summary: Option<&Line<'static>>,
    rule_style: Style,
) {
    let total_w = usize::from(width);
    let mut spans = vec![
        Span::styled("── ", rule_style),
        Span::styled(title.to_owned(), text().add_modifier(Modifier::BOLD)),
    ];
    let mut used = 3 + title.width();
    if !count.is_empty() {
        spans.push(Span::styled(format!(" {count}"), mute()));
        used += 1 + count.width();
    }
    if let Some(summary) = summary {
        spans.extend(summary.spans.iter().cloned());
        used += summary.width();
    }
    if used < total_w {
        spans.push(Span::styled(" ", rule_style));
        used += 1;
    }
    let dashes = total_w.saturating_sub(used);
    if dashes > 0 {
        spans.push(Span::styled("─".repeat(dashes), rule_style));
    }
    buffer.set_line(x, y, &Line::from(spans), width);
}

fn draw_content_row(
    buffer: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    row: &RenderedRow,
    active: bool,
    pane_focused: bool,
) {
    let mut spans = Vec::with_capacity(row.segs.len() + 2);
    let cursor = if active {
        let style = if pane_focused {
            text().add_modifier(Modifier::BOLD)
        } else {
            mute()
        };
        Span::styled("▸", style)
    } else {
        Span::raw(" ")
    };
    if let Some(harness) = row.harness {
        spans.extend([Span::styled(icons::harness(harness), text()), cursor]);
    } else {
        spans.extend([cursor, Span::raw(" ")]);
    }
    for seg in &row.segs {
        spans.push(Span::styled(seg.text.clone(), seg.style));
    }
    let mut line = Line::from(spans);
    if active && pane_focused {
        let surface = Style::new().bg(moonlight::SURFACE);
        line = line.style(surface);
        buffer.set_style(Rect::new(x, y, width, 1), surface);
    }
    buffer.set_line(x, y, &line, width);
}

#[must_use]
fn section_title(view: &BoardView<'_>, section: Section) -> (&'static str, String) {
    match section {
        Section::NeedsYou => ("Needs you", view.needs.len().to_string()),
        Section::Flows => ("Flows", flows_heading_count(&view.flows, &view.automations)),
        Section::Agents => ("Agents", agents_heading_count(&view.agents)),
        Section::PullRequests => ("Pull requests", view.pulls.len().to_string()),
        Section::Usage => ("Usage", String::new()),
        Section::Machines => ("Machines", machines_heading_count(view)),
    }
}

fn flows_heading_count(flows: &[FlowItem<'_>], automations: &[AutomationItem<'_>]) -> String {
    if flows.is_empty() && automations.is_empty() {
        return "0".to_owned();
    }
    let mut running = 0usize;
    let mut waiting = 0usize;
    let mut queued = 0usize;
    let mut held = 0usize;
    let mut paused = 0usize;
    let mut done = 0usize;
    for item in flows {
        match item.status {
            QuietFlowStatus::Running => running += 1,
            QuietFlowStatus::Waiting => waiting += 1,
            QuietFlowStatus::Queued => queued += 1,
            QuietFlowStatus::Held => held += 1,
            QuietFlowStatus::Paused => paused += 1,
            QuietFlowStatus::Done => done += 1,
        }
    }
    assert_eq!(
        running + waiting + queued + held + paused + done,
        flows.len()
    );
    let mut parts = Vec::new();
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting"));
    }
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    if held > 0 {
        parts.push(format!("{held} held"));
    }
    if paused > 0 {
        parts.push(format!("{paused} paused"));
    }
    if done > 0 {
        parts.push(format!("{done} done"));
    }
    if !automations.is_empty() {
        parts.push(format!("{} scheduled", automations.len()));
    }
    parts.join(" · ")
}

fn agents_heading_count(agents: &[AgentItem<'_>]) -> String {
    if agents.is_empty() {
        return "0".to_owned();
    }
    let mut working = 0usize;
    let mut idle = 0usize;
    let mut done = 0usize;
    let mut stopped = 0usize;
    let mut other = 0usize;
    for item in agents {
        match item.state {
            ActiveAgentState::Working => working += 1,
            ActiveAgentState::Idle => idle += 1,
            ActiveAgentState::Done => done += 1,
            ActiveAgentState::Stopped => stopped += 1,
            ActiveAgentState::Other => other += 1,
        }
    }
    let mut parts = Vec::new();
    if working > 0 {
        parts.push(format!("{working} working"));
    }
    if idle > 0 {
        parts.push(format!("{idle} idle"));
    }
    if done > 0 {
        parts.push(format!("{done} done"));
    }
    if stopped > 0 {
        parts.push(format!("{stopped} stopped"));
    }
    if other > 0 {
        parts.push(format!("{other} unknown"));
    }
    parts.join(" · ")
}

fn machines_heading_count(view: &BoardView<'_>) -> String {
    let mut parts = vec![view.summary.machines_total.to_string()];
    if view.summary.machines_down > 0 {
        parts.push(format!("{} down", view.summary.machines_down));
    }
    if view.summary.machines_reaching > 0 {
        parts.push(format!("{} reaching", view.summary.machines_reaching));
    }
    parts.join(" · ")
}

fn build_needs_rows(
    view: &BoardView<'_>,
    width: usize,
    cap: Option<usize>,
    wide: bool,
) -> Vec<RenderedRow> {
    if view.needs.is_empty() {
        return vec![RenderedRow::decorative(vec![
            Seg::new("✓", Style::new().fg(moonlight::GREEN)),
            Seg::new(" Nothing needs you", mute()),
        ])];
    }
    let (shown, hidden) = split_cap(view.needs.len(), cap);
    let slice = &view.needs[..shown];

    let inner = width.saturating_sub(2);
    let kind_w = slice
        .iter()
        .map(|item| item.kind.label().width())
        .max()
        .unwrap_or(0);
    let name_w = slice
        .iter()
        .map(|item| item.name.width())
        .max()
        .unwrap_or(0);
    let place_w = slice
        .iter()
        .map(|item| item.place.width())
        .max()
        .unwrap_or(0);
    let machine_w = if view.many_machines {
        slice
            .iter()
            .map(|item| item.machine.width())
            .max()
            .unwrap_or(0)
    } else {
        0
    };
    let waited_strs: Vec<String> = slice
        .iter()
        .map(|item| match item.since {
            Some(since) => {
                let age = format_age(since, view.wall);
                if wide { format!("waited {age}") } else { age }
            }
            None => String::new(),
        })
        .collect();
    let waited_w = waited_strs.iter().map(|s| s.width()).max().unwrap_or(0);
    let why_w_wide = slice
        .iter()
        .map(|item| item.why_wide.width())
        .max()
        .unwrap_or(0);
    let why_w_narrow = slice
        .iter()
        .map(|item| item.why_narrow.width())
        .max()
        .unwrap_or(0);

    let switch_w = slice
        .iter()
        .map(|item| match item.kind {
            NeedsKind::Flow(flow) => switch_cell(flow.harness_next).width(),
            _ => 0,
        })
        .max()
        .unwrap_or(0);

    let full_need = |show_machine: bool, show_kind: bool, why_w: usize| {
        let mut total = if show_kind {
            1 + 2 + kind_w + 2 + name_w
        } else {
            1 + 1 + name_w
        };
        if place_w > 0 {
            total += 2 + place_w;
        }
        total += 2 + why_w;
        if waited_w > 0 {
            total += 2 + waited_w;
        }
        if show_machine && machine_w > 0 {
            total += 2 + machine_w;
        }
        total + switch_w
    };

    let (show_machine, show_kind, use_wide_why) = if wide {
        if full_need(view.many_machines, true, why_w_wide) <= inner {
            (view.many_machines, true, true)
        } else if full_need(false, true, why_w_wide) <= inner {
            (false, true, true)
        } else if full_need(false, true, why_w_narrow) <= inner {
            (false, true, false)
        } else {
            (false, false, false)
        }
    } else {
        (false, false, false)
    };

    let why_col_w = if use_wide_why {
        why_w_wide
    } else {
        why_w_narrow
    };

    let past_name = full_need(show_machine, show_kind, why_col_w) - name_w;
    let name_w = name_width(name_w, past_name, inner);
    let mut out = Vec::with_capacity(shown + usize::from(hidden > 0));
    for (item, waited) in slice.iter().zip(waited_strs) {
        out.push(format_needs_row(
            item,
            &waited,
            kind_w,
            name_w,
            place_w,
            why_col_w,
            waited_w,
            show_machine,
            show_kind,
            use_wide_why,
        ));
    }
    if hidden > 0 {
        out.push(fold_row(Section::NeedsYou, format!("+ {hidden} more")));
    }
    out
}

fn format_needs_row(
    item: &NeedsItem<'_>,
    waited: &str,
    kind_w: usize,
    name_w: usize,
    place_w: usize,
    why_w: usize,
    waited_w: usize,
    show_machine: bool,
    show_kind: bool,
    use_wide_why: bool,
) -> RenderedRow {
    let (glyph, glyph_colour) = if item.kind.is_failed() {
        ("✗", moonlight::RED)
    } else {
        ("!", moonlight::YELLOW)
    };
    let mut segs = vec![Seg::new(glyph, Style::new().fg(glyph_colour))];
    if let NeedsKind::Asked(_) = item.kind
        && !show_machine
        && !item.machine.is_empty()
    {
        segs.push(Seg::new(format!(" {}", item.machine), mute()));
    }
    if show_kind {
        segs.push(Seg::new(
            format!("  {}", pad_right(item.kind.label(), kind_w)),
            mute(),
        ));
        segs.push(Seg::new(
            format!("  {}", name_cell(item.name, name_w)),
            text().add_modifier(Modifier::BOLD),
        ));
    } else {
        segs.push(Seg::new(
            format!(" {}", name_cell(item.name, name_w)),
            text().add_modifier(Modifier::BOLD),
        ));
    }
    if place_w > 0 {
        segs.push(Seg::new(
            format!("  {}", pad_right(&item.place, place_w)),
            text(),
        ));
    }
    let why = if use_wide_why {
        &item.why_wide
    } else {
        &item.why_narrow
    };
    if waited_w > 0 || show_machine {
        segs.push(Seg::new(format!("  {}", pad_right(why, why_w)), mute()));
    } else {
        segs.push(Seg::new(format!("  {why}"), mute()));
    }
    if waited_w > 0 {
        if show_machine {
            segs.push(Seg::new(
                format!("  {}", pad_right(waited, waited_w)),
                mute(),
            ));
        } else {
            segs.push(Seg::new(
                format!("  {}", pad_left(waited, waited_w)),
                mute(),
            ));
        }
    }
    if show_machine {
        segs.push(Seg::new(format!("  {}", item.machine), mute()));
    }
    if let NeedsKind::Asked(ask) = item.kind {
        return RenderedRow {
            segs,
            harness: None,
            kind: RowKind::Need {
                id: ask.id,
                jump: ask.jump.clone(),
            },
        };
    }
    let NeedsKind::Flow(flow) = item.kind else {
        return RenderedRow::jumpable(segs, item.kind.jump().cloned());
    };
    segs.push(Seg::new(switch_cell(flow.harness_next), mute()));
    let mut row = RenderedRow::jumpable(segs, item.kind.jump().cloned());
    row.harness = flow.harness;
    row
}

fn switch_cell(next: Option<FlowHarness>) -> String {
    next.map_or_else(String::new, |next| format!("  → {}", next.program()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FlowShed {
    Nothing,
    Machine,
    StatusToo,
    TrackerToo,
    AgeToo,
}

impl FlowShed {
    fn fitting(widest_name: usize, inner: usize, past_name: impl Fn(FlowShed) -> usize) -> Self {
        if widest_name + past_name(FlowShed::Nothing) <= inner {
            return FlowShed::Nothing;
        }
        let name = widest_name.min(NAME_CELLS_MIN);
        [FlowShed::Machine, FlowShed::StatusToo, FlowShed::TrackerToo]
            .into_iter()
            .find(|shed| name + past_name(*shed) <= inner)
            .unwrap_or(FlowShed::AgeToo)
    }
}

fn build_flow_rows(view: &BoardView<'_>, width: usize, cap: Option<usize>) -> Vec<RenderedRow> {
    if view.flows.is_empty() && view.automations.is_empty() {
        return vec![RenderedRow::decorative(vec![Seg::new("no flows", mute())])];
    }
    if cap == Some(0) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if !view.flows.is_empty() {
        let flows_cap = if view.automations.is_empty() {
            cap
        } else {
            cap.map(|limit| {
                if limit >= 3 {
                    limit.saturating_sub(2)
                } else {
                    limit
                }
            })
        };
        let (shown, hidden) = split_cap(view.flows.len(), flows_cap);
        let slice = &view.flows[..shown];
        let inner = width.saturating_sub(2);

        let name_w = slice
            .iter()
            .map(|item| item.flow.name.width())
            .max()
            .unwrap_or(0);
        let place_w = slice
            .iter()
            .map(|item| item.flow.placed().width())
            .max()
            .unwrap_or(0);
        let tracker_w = slice
            .iter()
            .map(|item| {
                usize::try_from(item.flow.step.total()).expect("flow stage count fits in usize")
            })
            .max()
            .unwrap_or(0);
        let step_stage: Vec<String> = slice
            .iter()
            .map(|item| format!("{} {}", item.flow.step, item.flow.stage))
            .collect();
        let stage_w = step_stage.iter().map(|s| s.width()).max().unwrap_or(0);
        let ages: Vec<String> = slice
            .iter()
            .map(|item| {
                item.flow
                    .since
                    .map_or_else(String::new, |since| format_age(since, view.wall))
            })
            .collect();
        let age_w = ages.iter().map(|s| s.width()).max().unwrap_or(0);
        let machine_w = if view.many_machines {
            slice
                .iter()
                .map(|item| item.machine.width())
                .max()
                .unwrap_or(0)
        } else {
            0
        };

        let switch_w = slice
            .iter()
            .map(|item| switch_cell(item.flow.harness_next).width())
            .max()
            .unwrap_or(0);

        let status_w = slice
            .iter()
            .filter_map(|item| item.status.word())
            .map(|word| 2 + word.width())
            .max()
            .unwrap_or(0);
        let past_name = |shed: FlowShed| {
            let columns = [
                (machine_w, shed < FlowShed::Machine),
                (tracker_w, shed < FlowShed::TrackerToo),
                (age_w, shed < FlowShed::AgeToo),
            ];
            let kept = columns.iter().filter(|(cells, kept)| *kept && *cells > 0);
            let kept: usize = kept.map(|(cells, _)| 2 + cells).sum();
            let status = if shed < FlowShed::StatusToo {
                status_w
            } else {
                0
            };
            2 + place_w + 2 + stage_w + kept + status + switch_w
        };
        let shed = FlowShed::fitting(name_w, inner, past_name);
        let name_w = name_width(name_w, past_name(shed), inner);

        for ((item, stage), age) in slice.iter().zip(step_stage).zip(ages) {
            let mut segs = vec![
                Seg::new(
                    name_cell(&item.flow.name, name_w),
                    text().add_modifier(Modifier::BOLD),
                ),
                Seg::new(
                    format!("  {}", pad_right(&item.flow.placed(), place_w)),
                    text(),
                ),
            ];
            if shed < FlowShed::TrackerToo {
                segs.push(Seg::new("  ", mute()));
                segs.extend(step_tracker(item.flow.step, item.flow.status));
                let stages = item.flow.step.total();
                let stages = usize::try_from(stages).expect("flow stage count fits in usize");
                let tracker_pad = tracker_w.saturating_sub(stages);
                if tracker_pad > 0 {
                    segs.push(Seg::new(" ".repeat(tracker_pad), mute()));
                }
            }
            segs.push(Seg::new(
                format!("  {}", pad_right(&stage, stage_w)),
                text(),
            ));
            if shed < FlowShed::AgeToo && age_w > 0 {
                segs.push(Seg::new(format!("  {}", pad_left(&age, age_w)), mute()));
            }
            if shed < FlowShed::Machine && machine_w > 0 {
                segs.push(Seg::new(format!("  {}", item.machine), mute()));
            }
            segs.push(Seg::new(switch_cell(item.flow.harness_next), mute()));
            let inline = match item.status {
                QuietFlowStatus::Queued => Some((
                    indicators::SemanticStatus::Queued.style(),
                    item.flow
                        .detail
                        .as_deref()
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                        .map(str::to_owned),
                )),
                QuietFlowStatus::Held => Some((
                    indicators::SemanticStatus::Held.style(),
                    item.flow
                        .detail
                        .as_deref()
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                        .map(str::to_owned),
                )),
                QuietFlowStatus::Waiting => Some((
                    mute(),
                    crate::local_time::flow_reset_detail(
                        item.flow.status,
                        item.flow.limit_resets_at,
                        item.flow.detail.as_deref(),
                        view.wall,
                    )
                    .map(|text| match text.strip_prefix("waiting for ") {
                        Some(rest) => rest.to_owned(),
                        None => text,
                    }),
                )),
                QuietFlowStatus::Running | QuietFlowStatus::Paused | QuietFlowStatus::Done => None,
            };
            if let Some(label) = item.status.word()
                && let Some((style, detail)) = inline
            {
                const DETAIL_SEP_CELLS: usize = 3;
                let used: usize = segs.iter().map(|seg| seg.text.width()).sum();
                let avail = inner.saturating_sub(used).saturating_sub(2);
                if avail >= label.len() {
                    segs.push(Seg::new(format!("  {label}"), style));
                    let rest = avail - label.len();
                    let said = [detail.as_deref(), item.flow.pending_hold.as_deref()];
                    let said: Vec<&str> = said.into_iter().flatten().collect();
                    if rest > DETAIL_SEP_CELLS {
                        let clipped = clip_width(&said.join(" · "), rest - DETAIL_SEP_CELLS);
                        let clipped = clipped.trim_end();
                        if !clipped.is_empty() {
                            segs.push(Seg::new(format!(" · {clipped}"), mute()));
                        }
                    }
                }
            } else if let Some(hold) = item.flow.pending_hold.as_deref() {
                let used: usize = segs.iter().map(|seg| seg.text.width()).sum();
                let avail = inner.saturating_sub(used).saturating_sub(2);
                let clipped = clip_width(hold, avail);
                let clipped = clipped.trim_end();
                if !clipped.is_empty() {
                    segs.push(Seg::new(format!("  {clipped}"), mute()));
                }
            }
            let mut row = RenderedRow::jumpable(segs, Some(item.flow.jump.clone()));
            row.harness = item.flow.harness;
            out.push(row);
        }
        if hidden > 0 {
            out.push(fold_row(Section::Flows, format!("+ {hidden} more")));
        }
    }
    if !view.automations.is_empty() {
        let remaining = cap.map(|limit| limit.saturating_sub(out.len()));
        if remaining == Some(1) {
            out.push(fold_row(
                Section::Flows,
                format!("+ {} automations", view.automations.len()),
            ));
        } else if remaining.is_none_or(|rem| rem >= 2) {
            out.push(RenderedRow::decorative(vec![Seg::new(
                "Automations",
                mute().add_modifier(Modifier::BOLD),
            )]));
            let auto_cap = remaining.map(|rem| rem - 1);
            let (shown, hidden) = split_cap(view.automations.len(), auto_cap);
            let slice = &view.automations[..shown];
            let name_w = slice
                .iter()
                .map(|item| item.automation.name.width())
                .max()
                .unwrap_or(0);
            for item in slice {
                let job = item.automation;
                let mut segs = vec![Seg::new(
                    pad_right(&job.name, name_w),
                    text().add_modifier(Modifier::BOLD),
                )];
                if job.paused {
                    segs.push(Seg::new("  paused", mute()));
                } else if let Some(next_run) = job.next_run_at {
                    segs.push(Seg::new(
                        format!("  next {}", format_next_run(next_run, view.wall)),
                        text(),
                    ));
                } else {
                    segs.push(Seg::new(format!("  {}", job.schedule_label), mute()));
                }
                let outcomes = if job.recent_statuses.is_empty() {
                    vec![job.last_run_status]
                } else {
                    job.recent_statuses.clone()
                };
                let visible_outcomes: Vec<AutomationRunStatus> = outcomes
                    .into_iter()
                    .filter(|&status| status != AutomationRunStatus::Unspecified)
                    .take(4)
                    .collect();
                if visible_outcomes.is_empty() {
                    segs.push(Seg::new("  never", mute()));
                } else {
                    segs.push(Seg::new("  ", mute()));
                    for (idx, status) in visible_outcomes.iter().enumerate() {
                        if idx > 0 {
                            segs.push(Seg::new(" ", mute()));
                        }
                        let (label, style) = automation_status_badge(*status);
                        segs.push(Seg::new(label, style));
                    }
                }
                if view.many_machines {
                    segs.push(Seg::new(format!("  {}", item.machine), mute()));
                }
                out.push(RenderedRow::automation(
                    segs,
                    AutomationTarget {
                        on: item.on.clone(),
                        id: job.id.clone(),
                        name: job.name.clone(),
                        paused: job.paused,
                    },
                ));
            }
            if hidden > 0 {
                out.push(fold_row(Section::Flows, format!("+ {hidden} more")));
            }
        }
    }
    if let Some(limit) = cap {
        assert!(out.len() <= limit);
    }
    out
}

fn format_next_run(next_run: SystemTime, wall: SystemTime) -> String {
    match next_run.duration_since(wall) {
        Ok(until) => {
            let secs = until.as_secs();
            if secs < 60 {
                format!("in {secs}s")
            } else if secs < 3600 {
                format!("in {}m", secs / 60)
            } else if secs < 86_400 {
                format!("in {}h{}m", secs / 3600, (secs % 3600) / 60)
            } else {
                format!("in {}d", secs / 86_400)
            }
        }
        Err(_) => "due".to_owned(),
    }
}

fn automation_status_badge(status: AutomationRunStatus) -> (&'static str, Style) {
    match status {
        AutomationRunStatus::Running => ("run", Style::new().fg(moonlight::CYAN)),
        AutomationRunStatus::Succeeded => ("ok", Style::new().fg(moonlight::GREEN)),
        AutomationRunStatus::Failed => ("fail", Style::new().fg(moonlight::RED)),
        AutomationRunStatus::SkippedPrecheck => ("skip", Style::new().fg(moonlight::YELLOW)),
        AutomationRunStatus::SkippedMissed => ("missed", Style::new().fg(moonlight::YELLOW)),
        AutomationRunStatus::Quiet => ("quiet", mute()),
        AutomationRunStatus::Unspecified => ("never", mute()),
    }
}

fn build_agent_rows(view: &BoardView<'_>, width: usize, cap: Option<usize>) -> Vec<RenderedRow> {
    if view.agents.is_empty() {
        return vec![RenderedRow::decorative(vec![Seg::new("no agents", mute())])];
    }
    let (shown, fold_label) = split_agents_cap(&view.agents, cap);
    let slice = &view.agents[..shown];
    let inner = width.saturating_sub(2);

    let name_w = slice
        .iter()
        .map(|item| item.agent.name.width())
        .max()
        .unwrap_or(0);
    let place_w = slice
        .iter()
        .map(|item| {
            item.agent
                .spot
                .as_ref()
                .map_or(0, |spot| spot.place.named().width())
        })
        .max()
        .unwrap_or(0);
    let state_w = slice
        .iter()
        .map(|item| item.state.word().width())
        .max()
        .unwrap_or(0);
    let ages: Vec<String> = slice
        .iter()
        .map(|item| {
            item.agent
                .since
                .map_or_else(String::new, |since| format_age(since, view.wall))
        })
        .collect();
    let age_w = ages.iter().map(|s| s.width()).max().unwrap_or(0);
    let has_context = slice.iter().any(|item| item.agent.context.is_some());
    let machine_w = if view.many_machines {
        slice
            .iter()
            .map(|item| item.machine.width())
            .max()
            .unwrap_or(0)
    } else {
        0
    };

    let base_w = 2
        + name_w
        + if place_w > 0 { 2 + place_w } else { 0 }
        + 2
        + state_w
        + if age_w > 0 { 2 + age_w } else { 0 };
    let meter_block_w = if has_context {
        2 + (CONTEXT_METER_CELLS + 2) + 1 + 4
    } else {
        0
    };
    let pct_only_w = if has_context { 2 + 4 } else { 0 };
    let show_meter = has_context && base_w + meter_block_w <= inner;
    let show_machine = view.many_machines
        && machine_w > 0
        && base_w
            + if show_meter {
                meter_block_w
            } else {
                pct_only_w
            }
            + 2
            + machine_w
            <= inner;

    let mut out = Vec::with_capacity(shown + usize::from(fold_label.is_some()));
    for (item, age) in slice.iter().zip(ages) {
        let (dot, dot_colour) = agent_dot(item.state);
        let mut segs = vec![
            Seg::new(dot, Style::new().fg(dot_colour)),
            Seg::new(
                format!(" {}", pad_right(&item.agent.name, name_w)),
                text().add_modifier(Modifier::BOLD),
            ),
        ];
        if place_w > 0 {
            let place = item
                .agent
                .spot
                .as_ref()
                .map_or_else(String::new, |spot| spot.place.named());
            segs.push(Seg::new(
                format!("  {}", pad_right(&place, place_w)),
                text(),
            ));
        }
        segs.push(Seg::new(
            format!("  {}", pad_right(item.state.word(), state_w)),
            mute(),
        ));
        if age_w > 0 {
            segs.push(Seg::new(format!("  {}", pad_left(&age, age_w)), mute()));
        }
        if let Some(ctx) = item.agent.context {
            let pct = statusbar::format_percent(ctx, false);
            if show_meter {
                segs.push(Seg::new("  ", mute()));
                segs.extend(meter(ctx, CONTEXT_METER_CELLS));
                segs.push(Seg::new(format!(" {}", pad_left(&pct, 4)), text()));
            } else {
                segs.push(Seg::new(format!("  {}", pad_left(&pct, 4)), text()));
            }
        } else if show_machine && has_context {
            let pad = if show_meter {
                meter_block_w
            } else {
                pct_only_w
            };
            segs.push(Seg::new(" ".repeat(pad), mute()));
        }
        if show_machine {
            segs.push(Seg::new(format!("  {}", item.machine), mute()));
        }
        let jump = item.agent.spot.as_ref().map(|spot| spot.jump.clone());
        out.push(RenderedRow::jumpable(segs, jump));
    }
    if let Some(label) = fold_label {
        out.push(fold_row(Section::Agents, label));
    }
    out
}

fn split_agents_cap(agents: &[AgentItem<'_>], cap: Option<usize>) -> (usize, Option<String>) {
    let Some(limit) = cap else {
        return (agents.len(), None);
    };
    if agents.len() <= limit {
        return (agents.len(), None);
    }
    let tail_word = |tail: &[AgentItem<'_>]| {
        if tail.iter().all(|item| item.state == ActiveAgentState::Idle) {
            "idle"
        } else {
            "more"
        }
    };
    if limit <= 1 {
        let word = tail_word(agents);
        return (0, Some(format!("+ {} {word}", agents.len())));
    }
    let working = agents
        .iter()
        .filter(|item| item.state == ActiveAgentState::Working)
        .count();
    assert!(
        agents[..working]
            .iter()
            .all(|item| item.state == ActiveAgentState::Working),
        "working agents sort ahead of quiet agents"
    );
    let quiet = agents.len() - working;
    let shown = if working > 0 && quiet > 0 && working < limit {
        working
    } else {
        limit - 1
    };
    let hidden = agents.len() - shown;
    assert!(shown < limit);
    assert_eq!(shown + hidden, agents.len());
    let word = tail_word(&agents[shown..]);
    (shown, Some(format!("+ {hidden} {word}")))
}

const fn agent_dot(state: ActiveAgentState) -> (&'static str, Color) {
    match state {
        ActiveAgentState::Working => ("●", moonlight::BLUE),
        ActiveAgentState::Done => ("●", moonlight::GREEN),
        ActiveAgentState::Idle | ActiveAgentState::Stopped | ActiveAgentState::Other => {
            ("○", moonlight::MUTE)
        }
    }
}

fn build_pull_rows(
    view: &BoardView<'_>,
    width: usize,
    cap: Option<usize>,
    wide: bool,
) -> Vec<RenderedRow> {
    if view.pulls.is_empty() {
        return vec![RenderedRow::decorative(vec![Seg::new(
            "no open pull requests",
            mute(),
        )])];
    }
    let (shown, hidden) = split_cap(view.pulls.len(), cap);
    let slice = &view.pulls[..shown];
    let inner = width.saturating_sub(2);

    let num_w = slice
        .iter()
        .map(|item| item.pull.number.width())
        .max()
        .unwrap_or(0);
    let place_w = slice
        .iter()
        .map(|item| {
            item.pull
                .spot
                .as_ref()
                .map_or(0, |spot| spot.place.named().width())
        })
        .max()
        .unwrap_or(0);

    let summaries: Vec<String> = slice.iter().map(|item| pull_summary(item, wide)).collect();
    let summary_w = summaries.iter().map(|s| s.width()).max().unwrap_or(0);
    let machine_w = if view.many_machines {
        slice
            .iter()
            .map(|item| item.machine.width())
            .max()
            .unwrap_or(0)
    } else {
        0
    };
    let show_machine = view.many_machines
        && machine_w > 0
        && 2 + num_w + if place_w > 0 { 2 + place_w } else { 0 } + 2 + summary_w + 2 + machine_w
            <= inner;

    let mut out = Vec::with_capacity(shown + usize::from(hidden > 0));
    for (item, summary) in slice.iter().zip(summaries) {
        let (glyph, glyph_colour) = pull_glyph(item);
        let mut segs = vec![
            Seg::new(glyph, Style::new().fg(glyph_colour)),
            Seg::new(
                format!(" {}", pad_right(&item.pull.number, num_w)),
                text().add_modifier(Modifier::BOLD),
            ),
        ];
        if place_w > 0 {
            let place = item
                .pull
                .spot
                .as_ref()
                .map_or_else(String::new, |spot| spot.place.named());
            segs.push(Seg::new(
                format!("  {}", pad_right(&place, place_w)),
                text(),
            ));
        }
        let summary_style = if item.pull.draft || item.pull.checks.total() == 0 {
            mute()
        } else {
            text()
        };
        if show_machine {
            segs.push(Seg::new(
                format!("  {}", pad_right(&summary, summary_w)),
                summary_style,
            ));
            segs.push(Seg::new(format!("  {}", item.machine), mute()));
        } else {
            segs.push(Seg::new(format!("  {summary}"), summary_style));
        }
        let jump = item.pull.spot.as_ref().map(|spot| spot.jump.clone());
        out.push(RenderedRow::jumpable(segs, jump));
    }
    if hidden > 0 {
        out.push(fold_row(Section::PullRequests, format!("+ {hidden} more")));
    }
    out
}

const fn pull_glyph(item: &PullItem<'_>) -> (&'static str, Color) {
    if item.pull.draft {
        ("·", moonlight::MUTE)
    } else if item.pull.checks.pending > 0 {
        ("◌", moonlight::BLUE)
    } else if item.pull.checks.passed > 0 {
        ("✓", moonlight::GREEN)
    } else {
        ("·", moonlight::MUTE)
    }
}

fn pull_summary(item: &PullItem<'_>, wide: bool) -> String {
    if item.pull.draft {
        return "draft".to_owned();
    }
    let total = item.pull.checks.total();
    if total == 0 {
        return "no checks".to_owned();
    }
    if item.pull.checks.pending > 0 {
        if wide {
            format!(
                "{}/{total} · {} pending",
                item.pull.checks.passed, item.pull.checks.pending
            )
        } else {
            format!(
                "{}/{total} passed · {} pending",
                item.pull.checks.passed, item.pull.checks.pending
            )
        }
    } else {
        format!("{}/{total} passed", item.pull.checks.passed)
    }
}

fn build_usage_full_rows(usage: &UsageView, wall: SystemTime, width: usize) -> Vec<RenderedRow> {
    if !usage.has_agents && usage.quotas.is_empty() && usage.github_budget.is_none() {
        return vec![RenderedRow::decorative(vec![Seg::new(
            "no usage or spend",
            mute(),
        )])];
    }

    let inner = width.saturating_sub(2);
    let meter_cells = if inner >= 44 {
        QUOTA_METER_WIDE
    } else {
        QUOTA_METER_NARROW
    };
    let mut rows = Vec::new();

    let harness_w = usage
        .quotas
        .iter()
        .map(|quota| quota.harness.program().width())
        .max()
        .unwrap_or(GITHUB_LABEL.width())
        .max(GITHUB_LABEL.width());
    assert!(harness_w >= GITHUB_LABEL.width());
    let label_w = usage
        .quotas
        .iter()
        .flat_map(|quota| &quota.windows)
        .map(|window| window.label.as_str().width())
        .max()
        .unwrap_or(3)
        .max(3);

    for quota in &usage.quotas {
        for (idx, window) in quota.windows.iter().enumerate() {
            let harness_label = if idx == 0 {
                quota.harness.program()
            } else {
                ""
            };
            let pace = pace_of(window.label.as_str(), window.resets_at, wall);
            let pct = statusbar::format_percent(window.used_permille, false);
            let countdown = window
                .resets_at
                .and_then(|resets_at| statusbar::format_countdown(resets_at, wall))
                .map(|(text, _)| text);
            let mut segs = vec![
                Seg::new(
                    pad_right(harness_label, harness_w),
                    text().add_modifier(Modifier::BOLD),
                ),
                Seg::new(
                    format!("  {} ", pad_right(window.label.as_str(), label_w)),
                    mute(),
                ),
            ];
            segs.extend(quota_meter(window.used_permille, pace, meter_cells));
            segs.push(Seg::new(format!(" {}", pad_left(&pct, 4)), text()));
            if let Some(countdown) = countdown {
                segs.push(Seg::new(format!("  {countdown}"), mute()));
            }
            rows.push(RenderedRow::passive(segs));
        }
    }

    if usage.has_agents {
        if !rows.is_empty() {
            rows.push(RenderedRow::decorative(Vec::new()));
        }
        let spend_title = "Spend, running sessions";
        let total_str = if usage.total_spend.reported > 0 {
            statusbar::format_cost(usage.total_spend.micro_usd)
        } else {
            "not reported".to_owned()
        };
        let target_w = inner.min(44);
        let gap = target_w
            .saturating_sub(spend_title.width() + total_str.width())
            .max(2);
        rows.push(RenderedRow::passive(vec![
            Seg::new(spend_title, text().add_modifier(Modifier::BOLD)),
            Seg::new(" ".repeat(gap), mute()),
            Seg::new(
                total_str,
                if usage.total_spend.reported > 0 {
                    text().add_modifier(Modifier::BOLD)
                } else {
                    mute()
                },
            ),
        ]));

        let max_cost = usage
            .project_spend
            .iter()
            .map(|item| item.micro_usd)
            .max()
            .unwrap_or(0);
        let proj_w = usage
            .project_spend
            .iter()
            .map(|item| item.label.as_str().width())
            .max()
            .unwrap_or(0)
            .max(7);
        let bar_cells = SPEND_BAR_CELLS.min(inner.saturating_sub(proj_w + 14).max(6));
        for item in &usage.project_spend {
            let cost = statusbar::format_cost(item.micro_usd);
            let mut segs = vec![Seg::new(
                format!("{}  ", pad_right(item.label.as_str(), proj_w)),
                text(),
            )];
            segs.extend(spend_bar(item.micro_usd, max_cost, bar_cells));
            segs.push(Seg::new(format!("  {}", pad_left(&cost, 7)), text()));
            rows.push(RenderedRow::passive(segs));
        }

        if usage.total_spend.unreported > 0 {
            let word = if usage.total_spend.unreported == 1 {
                "1 session does not report cost".to_owned()
            } else {
                format!(
                    "{} sessions do not report cost",
                    usage.total_spend.unreported
                )
            };
            rows.push(RenderedRow::passive(vec![Seg::new(word, mute())]));
        }
    }

    if let Some(github) = &usage.github_budget {
        let status = github_status_seg(github, wall);
        let has_quotas = github.graphql.is_some() || github.rest.is_some();
        if status.is_some() || has_quotas {
            if !rows.is_empty() {
                rows.push(RenderedRow::decorative(Vec::new()));
            }
            let mut head = vec![Seg::new(GITHUB_LABEL, text().add_modifier(Modifier::BOLD))];
            if let Some(status_seg) = status {
                head.push(Seg::new("  ", mute()));
                head.push(status_seg);
            }
            rows.push(RenderedRow::passive(head));
            for (label, quota) in [("graphql", github.graphql), ("rest", github.rest)] {
                let Some(quota) = quota else {
                    continue;
                };
                let countdown =
                    statusbar::format_countdown(quota.resets_at, wall).map(|(text, _)| text);
                let mut segs = vec![Seg::new(format!("{}  ", pad_right(label, 7)), mute())];
                segs.extend(quota_meter(quota.used_permille(), None, meter_cells));
                segs.push(Seg::new(
                    format!(" {}/{}", quota.remaining, quota.limit),
                    text(),
                ));
                if let Some(countdown) = countdown {
                    segs.push(Seg::new(format!("  {countdown}"), mute()));
                }
                rows.push(RenderedRow::passive(segs));
            }
        }
    }

    if rows.is_empty() {
        vec![RenderedRow::decorative(vec![Seg::new(
            "no usage or spend",
            mute(),
        )])]
    } else {
        rows
    }
}

fn build_usage_compact_rows(usage: &UsageView, wall: SystemTime, width: usize) -> Vec<RenderedRow> {
    if !usage.has_agents && usage.quotas.is_empty() && usage.github_budget.is_none() {
        return vec![RenderedRow::decorative(vec![Seg::new(
            "no usage or spend",
            mute(),
        )])];
    }
    let inner = width.saturating_sub(2);
    let mut rows = Vec::new();
    let harness_w = usage
        .quotas
        .iter()
        .map(|quota| quota.harness.program().width())
        .max()
        .unwrap_or(GITHUB_LABEL.width())
        .max(GITHUB_LABEL.width());
    assert!(harness_w >= GITHUB_LABEL.width());

    for quota in &usage.quotas {
        let mut segs = vec![Seg::new(
            pad_right(quota.harness.program(), harness_w),
            text().add_modifier(Modifier::BOLD),
        )];
        let mut line_w = harness_w;
        for (idx, window) in quota.windows.iter().enumerate() {
            let pace = pace_of(window.label.as_str(), window.resets_at, wall);
            let pct = statusbar::format_percent(window.used_permille, false);
            let countdown = window
                .resets_at
                .and_then(|resets_at| statusbar::format_countdown(resets_at, wall))
                .map(|(text, _)| text);
            let mut body = vec![Seg::new(format!("{} ", window.label.as_str()), mute())];
            body.extend(quota_meter(window.used_permille, pace, QUOTA_METER_NARROW));
            body.push(Seg::new(format!(" {pct}"), text()));
            if let Some(countdown) = countdown {
                body.push(Seg::new(format!(" {countdown}"), mute()));
            }
            let body_w: usize = body.iter().map(|seg| seg.text.width()).sum();
            let inline_sep = if idx == 0 { " " } else { "   " };
            let sep = if idx > 0 && line_w + inline_sep.len() + body_w > inner {
                rows.push(RenderedRow::passive(segs));
                segs = vec![Seg::new(" ".repeat(harness_w), mute())];
                line_w = harness_w;
                " "
            } else {
                inline_sep
            };
            segs.push(Seg::new(sep, mute()));
            segs.extend(body);
            line_w += sep.len() + body_w;
        }
        rows.push(RenderedRow::passive(segs));
    }

    if usage.total_spend.reported > 0 {
        let spend_label = format!(
            "spend now {}",
            statusbar::format_cost(usage.total_spend.micro_usd)
        );
        let fitted_last = rows.last_mut().is_some_and(|last| {
            let cur_w: usize = last.segs.iter().map(|seg| seg.text.width()).sum();
            if cur_w + 3 + spend_label.width() <= inner {
                last.segs.push(Seg::new("   spend now ", mute()));
                last.segs.push(Seg::new(
                    statusbar::format_cost(usage.total_spend.micro_usd),
                    text(),
                ));
                true
            } else {
                false
            }
        });
        if !fitted_last {
            rows.push(RenderedRow::passive(vec![
                Seg::new("spend now ", mute()),
                Seg::new(statusbar::format_cost(usage.total_spend.micro_usd), text()),
            ]));
        }
    } else if rows.is_empty() && usage.total_spend.unreported > 0 {
        let word = if usage.total_spend.unreported == 1 {
            "1 session does not report cost".to_owned()
        } else {
            format!(
                "{} sessions do not report cost",
                usage.total_spend.unreported
            )
        };
        rows.push(RenderedRow::passive(vec![Seg::new(word, mute())]));
    }

    if let Some(github) = &usage.github_budget {
        rows.extend(build_usage_compact_github_rows(
            github, wall, harness_w, inner,
        ));
    }

    let rows = if rows.is_empty() {
        vec![RenderedRow::decorative(vec![Seg::new(
            "no usage or spend",
            mute(),
        )])]
    } else {
        rows
    };
    assert_ne!(rows.len(), 0);
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactQuotaStyle {
    Metered,
    Plain,
}

fn github_status_seg(github: &GitHubBudgetView, wall: SystemTime) -> Option<Seg> {
    if let Some((countdown, _)) = github
        .backoff_until
        .and_then(|until| statusbar::format_countdown(until, wall))
    {
        assert_ne!(countdown, "");
        return Some(Seg::new(
            format!("waiting for GitHub ({countdown})"),
            Style::new().fg(moonlight::YELLOW),
        ));
    }
    if github.rate_limit_hits > 0 {
        let word = if github.rate_limit_hits == 1 {
            "limit hit"
        } else {
            "limit hits"
        };
        return Some(Seg::new(
            format!("{} {word}", github.rate_limit_hits),
            mute(),
        ));
    }
    None
}

fn github_compact_quota_segs(
    label: &str,
    quota: GitHubQuotaView,
    wall: SystemTime,
    style: CompactQuotaStyle,
) -> Vec<Seg> {
    assert_ne!(label, "");
    assert!(quota.limit > 0);
    assert!(quota.remaining <= quota.limit);
    let countdown = statusbar::format_countdown(quota.resets_at, wall).map(|(text, _)| text);
    let mut segs = vec![Seg::new(format!("{label} "), mute())];
    match style {
        CompactQuotaStyle::Metered => {
            segs.extend(quota_meter(quota.used_permille(), None, QUOTA_METER_NARROW));
            segs.push(Seg::new(
                format!(" {}/{}", quota.remaining, quota.limit),
                text(),
            ));
        }
        CompactQuotaStyle::Plain => {
            segs.push(Seg::new(
                format!("{}/{}", quota.remaining, quota.limit),
                text(),
            ));
        }
    }
    if let Some(countdown) = countdown {
        segs.push(Seg::new(format!(" {countdown}"), mute()));
    }
    assert!(segs.len() >= 2);
    segs
}

fn build_usage_compact_github_rows(
    github: &GitHubBudgetView,
    wall: SystemTime,
    harness_w: usize,
    inner: usize,
) -> Vec<RenderedRow> {
    assert!(harness_w >= GITHUB_LABEL.width());
    let status = github_status_seg(github, wall);
    let quotas: Vec<(&str, GitHubQuotaView)> = [("graphql", github.graphql), ("rest", github.rest)]
        .into_iter()
        .filter_map(|(label, quota)| quota.map(|value| (label, value)))
        .collect();

    let entries = match (status, quotas.is_empty()) {
        (None, true) => return Vec::new(),
        (Some(status_seg), true) => vec![vec![status_seg]],
        (status, false) => {
            let mut metered_entries: Vec<Vec<Seg>> = Vec::with_capacity(quotas.len() + 1);
            if let Some(status_seg) = &status {
                metered_entries.push(vec![status_seg.clone()]);
            }
            for (label, quota) in &quotas {
                metered_entries.push(github_compact_quota_segs(
                    label,
                    *quota,
                    wall,
                    CompactQuotaStyle::Metered,
                ));
            }
            let metered_total_w =
                metered_entries
                    .iter()
                    .enumerate()
                    .fold(harness_w, |acc, (idx, entry)| {
                        let sep_w = if idx == 0 { 1 } else { 3 };
                        let entry_w: usize = entry.iter().map(|seg| seg.text.width()).sum();
                        acc + sep_w + entry_w
                    });
            if metered_total_w <= inner {
                metered_entries
            } else {
                let mut plain_entries: Vec<Vec<Seg>> = Vec::with_capacity(quotas.len() + 1);
                if let Some(status_seg) = status {
                    plain_entries.push(vec![status_seg]);
                }
                for (label, quota) in quotas {
                    plain_entries.push(github_compact_quota_segs(
                        label,
                        quota,
                        wall,
                        CompactQuotaStyle::Plain,
                    ));
                }
                plain_entries
            }
        }
    };
    assert_ne!(entries.len(), 0);
    assert!(entries.len() <= GITHUB_COMPACT_ENTRIES_MAX);

    let mut rows = Vec::with_capacity(entries.len());
    let mut segs = vec![Seg::new(
        pad_right(GITHUB_LABEL, harness_w),
        text().add_modifier(Modifier::BOLD),
    )];
    let mut line_w = harness_w;
    for (idx, body) in entries.into_iter().enumerate() {
        let body_w: usize = body.iter().map(|seg| seg.text.width()).sum();
        let inline_sep = if idx == 0 { " " } else { "   " };
        let sep = if idx > 0 && line_w + inline_sep.len() + body_w > inner {
            rows.push(RenderedRow::passive(segs));
            segs = vec![Seg::new(" ".repeat(harness_w), mute())];
            line_w = harness_w;
            " "
        } else {
            inline_sep
        };
        segs.push(Seg::new(sep, mute()));
        segs.extend(body);
        line_w += sep.len() + body_w;
    }
    rows.push(RenderedRow::passive(segs));
    assert_ne!(rows.len(), 0);
    assert!(rows.len() <= GITHUB_COMPACT_ENTRIES_MAX);
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MachineLayout {
    Full,
    Meters,
    Numbers,
    Compact,
}

fn build_machine_rows(view: &BoardView<'_>, width: usize, cap: Option<usize>) -> Vec<RenderedRow> {
    if view.machines.is_empty() {
        return vec![RenderedRow::decorative(vec![Seg::new(
            "no machines",
            mute(),
        )])];
    }
    let (shown, hidden) = split_cap(view.machines.len(), cap);
    let slice = &view.machines[..shown];
    let inner = width.saturating_sub(2);
    let name_w = slice
        .iter()
        .map(|item| item.machine.name.width())
        .max()
        .unwrap_or(0);

    let full_row_w = 2
        + name_w
        + 3
        + 4
        + (MACHINE_METER_CELLS + 2)
        + 5
        + 2
        + MACHINE_SPARK_CELLS
        + 3
        + 3
        + 4
        + (MACHINE_METER_CELLS + 2)
        + 5
        + 3
        + 9
        + 3
        + 9;
    let meters_no_spark_w = full_row_w - (2 + MACHINE_SPARK_CELLS + 3);
    let numbers_w = 2 + name_w + 11 + 11 + 12 + 12;
    let layout = if full_row_w <= inner {
        MachineLayout::Full
    } else if meters_no_spark_w <= inner {
        MachineLayout::Meters
    } else if numbers_w <= inner {
        MachineLayout::Numbers
    } else {
        MachineLayout::Compact
    };

    let mut out = Vec::with_capacity(shown + usize::from(hidden > 0));
    for item in slice {
        out.push(format_machine_row(item, name_w, layout));
    }
    if hidden > 0 {
        out.push(fold_row(Section::Machines, format!("+ {hidden} more")));
    }
    out
}

fn format_machine_row(item: &MachineItem<'_>, name_w: usize, layout: MachineLayout) -> RenderedRow {
    let (glyph, glyph_colour) = match &item.machine.reach {
        Reach::Here | Reach::Reached => ("●", moonlight::GREEN),
        Reach::Reaching => ("◌", moonlight::YELLOW),
        Reach::Unreached(_) => ("✗", moonlight::RED),
    };
    let mut segs = vec![
        Seg::new(glyph, Style::new().fg(glyph_colour)),
        Seg::new(
            format!(" {}", pad_right(&item.machine.name, name_w)),
            text().add_modifier(Modifier::BOLD),
        ),
    ];
    let gap = if layout == MachineLayout::Compact {
        " "
    } else {
        "   "
    };
    match &item.machine.reach {
        Reach::Here | Reach::Reached => {
            if let Some(used) = item.gauges.used {
                append_machine_gauges(&mut segs, item, used, layout);
            } else {
                segs.push(Seg::new(format!("{gap}hardware not read yet"), mute()));
            }
            let agents_word = plural(item.agent_count, "agent", "agents");
            segs.push(Seg::new(
                format!("{gap}{} {agents_word}", item.agent_count),
                mute(),
            ));
        }
        Reach::Reaching => {
            segs.push(Seg::new(format!("{gap}reaching"), mute()));
        }
        Reach::Unreached(why) => {
            segs.push(Seg::new(format!("{gap}unreached: {why}"), mute()));
        }
    }
    RenderedRow::jumpable(segs, item.jump.clone())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GaugeDisplay {
    Meter,
    PaddedNumber,
    CompactNumber,
}

fn append_machine_gauge(
    segs: &mut Vec<Seg>,
    label: &str,
    used: UsedPermille,
    display: GaugeDisplay,
) {
    assert_ne!(label, "");
    let pct = statusbar::format_percent(used, false);
    assert!(pct.width() <= 4);
    let start = segs.len();
    match display {
        GaugeDisplay::Meter => {
            segs.push(Seg::new(format!("   {label} "), mute()));
            segs.extend(meter(used, MACHINE_METER_CELLS));
            segs.push(Seg::new(format!(" {}", pad_left(&pct, 4)), text()));
        }
        GaugeDisplay::PaddedNumber => {
            segs.push(Seg::new(
                format!("   {label} "),
                Style::new().fg(meter_colour(used)),
            ));
            segs.push(Seg::new(pad_left(&pct, 4), text()));
        }
        GaugeDisplay::CompactNumber => {
            segs.push(Seg::new(
                format!(" {label} "),
                Style::new().fg(meter_colour(used)),
            ));
            segs.push(Seg::new(pct, text()));
        }
    }
    assert!(segs.len() > start);
}

fn append_machine_gauges(
    segs: &mut Vec<Seg>,
    item: &MachineItem<'_>,
    used: luned::hardware::Use,
    layout: MachineLayout,
) {
    let (cpu_memory_display, disk_display) = match layout {
        MachineLayout::Full | MachineLayout::Meters => {
            (GaugeDisplay::Meter, GaugeDisplay::PaddedNumber)
        }
        MachineLayout::Numbers => (GaugeDisplay::PaddedNumber, GaugeDisplay::PaddedNumber),
        MachineLayout::Compact => (GaugeDisplay::CompactNumber, GaugeDisplay::CompactNumber),
    };
    append_machine_gauge(segs, "cpu", used.cpu, cpu_memory_display);
    if layout == MachineLayout::Full && item.gauges.samples.len() >= 2 {
        let cpu_samples: Vec<_> = item
            .gauges
            .samples
            .iter()
            .map(|sample| sample.cpu)
            .collect();
        let line = spark_3m(&cpu_samples, MACHINE_SPARK_CELLS);
        segs.push(Seg::new(
            format!("  {} 3m", pad_left(&line, MACHINE_SPARK_CELLS)),
            mute(),
        ));
    }
    append_machine_gauge(segs, "mem", used.memory, cpu_memory_display);
    if let Some(disk) = used.disk {
        append_machine_gauge(segs, "disk", disk, disk_display);
    }
}

fn split_cap(len: usize, cap: Option<usize>) -> (usize, usize) {
    let Some(limit) = cap else {
        return (len, 0);
    };
    if len <= limit {
        return (len, 0);
    }
    if limit <= 1 {
        return (0, len);
    }
    let shown = limit - 1;
    let hidden = len - shown;
    assert_eq!(shown + hidden, len);
    (shown, hidden)
}

fn fold_row(section: Section, label: String) -> RenderedRow {
    RenderedRow::unfold(vec![Seg::new(label, mute())], section)
}

fn name_width(widest: usize, past_name: usize, inner: usize) -> usize {
    widest.min(inner.saturating_sub(past_name).max(NAME_CELLS_MIN))
}

fn name_clipped(name: &str, width: usize) -> String {
    if name.width() <= width {
        return name.to_owned();
    }
    let kept = clip_width(name, width.saturating_sub(1));
    let clipped = format!("{}…", kept.trim_end());
    assert!(clipped.width() <= width.max(1));
    clipped
}

fn name_cell(name: &str, width: usize) -> String {
    pad_right(&name_clipped(name, width), width)
}

fn pad_right(value: &str, width: usize) -> String {
    let pad = width.saturating_sub(value.width());
    if pad == 0 {
        value.to_owned()
    } else {
        format!("{value}{}", " ".repeat(pad))
    }
}

fn pad_left(value: &str, width: usize) -> String {
    let pad = width.saturating_sub(value.width());
    if pad == 0 {
        value.to_owned()
    } else {
        format!("{}{value}", " ".repeat(pad))
    }
}

fn clip_width(text: &str, max_cells: usize) -> String {
    let mut out = String::new();
    let mut used: usize = 0;
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if used.saturating_add(width) > max_cells {
            break;
        }
        out.push_str(grapheme);
        used += width;
    }
    assert!(used <= max_cells);
    out
}

const fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

pub(super) fn draw_automation_overlay(
    overlay: &mut AutomationOverlay,
    buffer: &mut Buffer,
    area: Rect,
    shortcuts: SingleKeyShortcuts,
) -> Rect {
    draw_overlay_footer(buffer, area, &overlay.state, shortcuts);
    let body = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(2),
    );
    let rect = overlay_rect(body);
    if rect.width < 5 || rect.height < 3 {
        overlay.viewport_rows = 1;
        return area;
    }
    blank(buffer, rect);

    let inner_w = usize::from(rect.width - 4);
    let inner_h = usize::from(rect.height - 2);
    let target = &overlay.target;
    let (name, paused, lines) = match &overlay.state {
        OverlayState::Loading => (
            &target.name,
            target.paused,
            vec![Line::from(Span::styled(
                "Loading automation details…",
                mute(),
            ))],
        ),
        OverlayState::Failed(error) => {
            let mut lines = vec![Line::from(Span::styled(
                "Failed to load automation details:",
                Style::new().fg(moonlight::RED).add_modifier(Modifier::BOLD),
            ))];
            push_wrapped_text(&mut lines, error, inner_w, Style::new().fg(moonlight::RED));
            let retry_keys = menu::pane_keys("r/Enter", shortcuts)
                .expect("Enter retries in every shortcut mode");
            lines.push(Line::default());
            push_wrapped_text(
                &mut lines,
                &format!("Press {retry_keys} to retry, or Esc to close."),
                inner_w,
                mute(),
            );
            (&target.name, target.paused, lines)
        }
        OverlayState::Loaded(detail) => (
            &detail.name,
            detail.paused,
            build_overlay_lines(detail, inner_w),
        ),
    };

    let max_scroll = lines.len().saturating_sub(inner_h);
    overlay.scroll = overlay.scroll.min(max_scroll);
    overlay.viewport_rows = inner_h;

    let mut badge = if paused { "paused" } else { "active" }.to_owned();
    if let Some(destination) = target.on.destination() {
        badge = format!("{badge} · {destination}");
    }
    if max_scroll > 0 {
        let start = overlay.scroll + 1;
        let end = overlay.scroll + inner_h;
        badge = format!("{badge} · {start}-{end}/{}", lines.len());
    }

    draw_box_border(
        buffer,
        rect,
        &format!("Automation · {name}"),
        &badge,
        Style::new().fg(moonlight::ACCENT),
    );
    for (y, line) in (rect.y + 1..rect.bottom() - 1).zip(lines.iter().skip(overlay.scroll)) {
        buffer.set_line(rect.x + 2, y, line, rect.width - 4);
    }
    rect
}

fn overlay_rect(body: Rect) -> Rect {
    let pad_x = if body.width >= 20 { 2 } else { 0 };
    let pad_y = u16::from(body.height >= 10);
    Rect::new(
        body.x.saturating_add(pad_x),
        body.y.saturating_add(pad_y),
        body.width.saturating_sub(pad_x * 2),
        body.height.saturating_sub(pad_y * 2),
    )
}

fn build_overlay_lines(detail: &AutomationDetail, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    push_kv(&mut lines, "id", &detail.id, width);
    push_kv(
        &mut lines,
        "state",
        if detail.paused { "paused" } else { "active" },
        width,
    );
    push_kv(&mut lines, "project", &detail.project, width);
    push_kv(
        &mut lines,
        "schedule",
        &format!("{} ({})", detail.schedule_label, detail.timezone),
        width,
    );
    push_kv(
        &mut lines,
        "next run",
        &detail.next_run_at.map_or_else(|| "-".to_owned(), log::utc),
        width,
    );
    let (last_label, _) = automation_status_badge(detail.last_run_status);
    push_kv(
        &mut lines,
        "last run",
        &format!(
            "{} ({last_label})",
            detail
                .last_run_at
                .map_or_else(|| "never".to_owned(), log::utc)
        ),
        width,
    );
    let session_mode = match detail.session_mode {
        AutomationSessionMode::Reuse => "reuse",
        AutomationSessionMode::Fresh | AutomationSessionMode::Unspecified => "fresh",
    };
    push_kv(
        &mut lines,
        "session",
        &format!(
            "{session_mode} · grace {}m · quiet {}",
            detail.missed_run_grace_minutes, detail.quiet
        ),
        width,
    );
    if let Some(precheck) = &detail.precheck {
        push_kv(
            &mut lines,
            "precheck",
            &format!("{precheck} (timeout {}s)", detail.precheck_timeout_secs),
            width,
        );
    }

    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "Prompt",
        mute().add_modifier(Modifier::BOLD),
    )));
    push_wrapped_text(&mut lines, &detail.prompt, width, text());

    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        format!("Recent runs ({})", detail.recent_runs.len()),
        mute().add_modifier(Modifier::BOLD),
    )));
    if detail.recent_runs.is_empty() {
        lines.push(Line::from(Span::styled("No runs recorded yet.", mute())));
        return lines;
    }

    for (idx, run) in detail.recent_runs.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::default());
        }
        let started = run.started_at.map_or_else(|| "-".to_owned(), log::utc);
        let (badge, badge_style) = automation_status_badge(run.status);
        let mut header = vec![
            Span::styled(started, text().add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}  ", run.trigger), mute()),
            Span::styled(badge, badge_style.add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}", run.id), mute()),
        ];
        if let Some(code) = run.precheck_exit_code {
            header.push(Span::styled(format!("  precheck exit {code}"), mute()));
        }
        lines.push(Line::from(header));
        if let Some(finished) = run.finished_at {
            lines.push(Line::from(Span::styled(
                format!("finished: {}", log::utc(finished)),
                mute(),
            )));
        }
        if let Some(err) = run.error.as_deref().filter(|value| !value.is_empty()) {
            lines.push(Line::from(Span::styled(
                "error:",
                Style::new().fg(moonlight::RED).add_modifier(Modifier::BOLD),
            )));
            push_wrapped_text(&mut lines, err, width, Style::new().fg(moonlight::RED));
        }
        if let Some(summary) = run.summary.as_deref().filter(|value| !value.is_empty()) {
            lines.push(Line::from(Span::styled(
                "summary:",
                mute().add_modifier(Modifier::BOLD),
            )));
            push_wrapped_text(&mut lines, summary, width, text());
        }
    }
    lines
}

fn push_kv(lines: &mut Vec<Line<'static>>, label: &str, value: &str, width: usize) {
    let prefix = format!("{label}: ");
    let indent = " ".repeat(prefix.width());
    let avail = width.saturating_sub(prefix.width()).max(1);
    for (idx, part) in wrapped(value, avail).into_iter().enumerate() {
        let lead = if idx == 0 { &prefix } else { &indent };
        lines.push(Line::from(vec![
            Span::styled(lead.clone(), mute()),
            Span::styled(part, text()),
        ]));
    }
}

fn push_wrapped_text(lines: &mut Vec<Line<'static>>, body: &str, width: usize, style: Style) {
    let parts = wrapped(body, width).into_iter();
    lines.extend(parts.map(|part| Line::from(Span::styled(part, style))));
}

fn wrapped(body: &str, width: usize) -> Vec<String> {
    assert!(width > 0);
    body.split('\n')
        .map(|line| sanitize_display(line.strip_suffix('\r').unwrap_or(line)))
        .flat_map(|line| {
            let parts = textwrap::wrap(&line, width).into_iter();
            parts.map(Cow::into_owned).collect::<Vec<_>>()
        })
        .collect()
}

fn draw_overlay_footer(
    buffer: &mut Buffer,
    area: Rect,
    state: &OverlayState,
    shortcuts: SingleKeyShortcuts,
) {
    let wide = area.width >= 70;
    let failed = matches!(state, OverlayState::Failed(_));
    let items = [
        ("r/Enter", " retry", failed),
        ("j/k", " scroll", true),
        ("PgUp/PgDn", " page", wide),
        ("g/G", " top/bottom", wide),
        ("Esc", " close", true),
    ];
    draw_key_hints(buffer, area, &items, shortcuts);
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::*;
    use crate::dashboard::model::{AutomationTarget, NeedTarget};
    use crate::machines::Machine;

    fn render_footer_line(
        width: u16,
        selection: &DrawnSelection,
        shortcuts: SingleKeyShortcuts,
    ) -> String {
        let area = Rect::new(0, 0, width, 1);
        let mut buffer = Buffer::empty(area);
        draw_footer(&mut buffer, area, selection, shortcuts);
        (0..width)
            .map(|x| buffer[(x, 0)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn footer_omits_enter_on_passive_and_decorative_rows() {
        for kind in [RowKind::Passive, RowKind::Decorative] {
            assert_eq!(kind.enter_hint(), None);
            assert_eq!(kind.offered(), None);
            let selection = DrawnSelection::enter_only(kind.enter_hint());
            let line = render_footer_line(80, &selection, SingleKeyShortcuts::Enabled);
            assert!(!line.contains("Enter"), "unexpected Enter in: {line}");
            assert_eq!(
                line,
                " Tab next section · Shift-Tab back · j/k move · g/G first/last · ? keys"
            );
        }
    }

    #[test]
    fn footer_shows_enter_expand_on_unfold_rows() {
        let kind = RowKind::Unfold(Section::Agents);
        assert_eq!(kind.enter_hint(), Some(EnterHint::Expand));
        let selection = DrawnSelection::enter_only(kind.enter_hint());
        let line = render_footer_line(200, &selection, SingleKeyShortcuts::Enabled);
        assert_eq!(
            line,
            " Tab next section · Shift-Tab back · j/k move · Enter expand · g/G first/last · ? keys"
        );
    }

    #[test]
    fn footer_keeps_keys_hint_intact_on_need_rows_at_80_and_90_columns() {
        let selection = DrawnSelection::Offered(Offered::Need(NeedTarget {
            on: Machine::Local,
            id: NonZeroU32::new(1).unwrap(),
        }));
        for width in [80, 90] {
            let line = render_footer_line(width, &selection, SingleKeyShortcuts::Enabled);
            assert!(line.ends_with("? keys"), "clipped at {width} cols: {line}");
            assert!(
                line.contains("Enter open"),
                "missing Enter at {width}: {line}"
            );
            assert!(
                line.contains("resolve"),
                "missing resolve at {width}: {line}"
            );
            assert!(
                line.width() <= usize::from(width),
                "exceeded {width} cols: {line}"
            );
        }
    }

    #[test]
    fn footer_keeps_alt_keys_intact_on_automation_rows_at_120_and_200_columns() {
        let selection = DrawnSelection::Offered(Offered::Automation(AutomationTarget {
            on: Machine::Local,
            id: "auto-1".to_owned(),
            name: "nightly".to_owned(),
            paused: false,
        }));
        let at_120 = render_footer_line(120, &selection, SingleKeyShortcuts::Alt);
        assert!(at_120.ends_with("Alt ? keys"), "clipped at 120: {at_120}");
        assert!(
            at_120.contains("Tab section"),
            "expected compact at 120: {at_120}"
        );
        assert!(
            at_120.contains("Enter details"),
            "missing Enter at 120: {at_120}"
        );
        assert!(at_120.contains("pause"), "missing pause at 120: {at_120}");
        assert!(at_120.contains("run"), "missing run at 120: {at_120}");
        assert!(at_120.width() <= 120, "exceeded 120 cols: {at_120}");

        let at_200 = render_footer_line(200, &selection, SingleKeyShortcuts::Alt);
        assert!(at_200.ends_with("Alt ? keys"), "clipped at 200: {at_200}");
        assert!(
            at_200.contains("Tab next section · Shift-Tab back"),
            "expected full tier at 200: {at_200}"
        );
        assert!(
            at_200.contains("Alt g/G first/last"),
            "expected g/G at 200: {at_200}"
        );
        assert!(at_200.width() <= 200, "exceeded 200 cols: {at_200}");
    }

    #[test]
    fn footer_drops_navigation_before_clipping_actions_or_keys() {
        let selection = DrawnSelection::Offered(Offered::Automation(AutomationTarget {
            on: Machine::Local,
            id: "auto-1".to_owned(),
            name: "nightly".to_owned(),
            paused: true,
        }));
        let at_58 = render_footer_line(58, &selection, SingleKeyShortcuts::Enabled);
        assert!(at_58.ends_with("? keys"), "clipped at 58: {at_58}");
        assert!(
            !at_58.contains("j/k move"),
            "expected move dropped at 58: {at_58}"
        );
        assert!(
            at_58.contains("Tab section"),
            "expected Tab kept at 58: {at_58}"
        );

        let at_46 = render_footer_line(46, &selection, SingleKeyShortcuts::Enabled);
        assert!(at_46.ends_with("? keys"), "clipped at 46: {at_46}");
        assert!(
            !at_46.contains("Tab section"),
            "expected Tab dropped at 46: {at_46}"
        );
        assert!(at_46.contains("resume"), "missing resume at 46: {at_46}");
        assert!(at_46.contains("run"), "missing run at 46: {at_46}");
    }

    #[test]
    fn footer_measures_disabled_shortcut_space_chords() {
        let selection = DrawnSelection::Offered(Offered::Automation(AutomationTarget {
            on: Machine::Local,
            id: "auto-1".to_owned(),
            name: "nightly".to_owned(),
            paused: false,
        }));
        let line = render_footer_line(80, &selection, SingleKeyShortcuts::Disabled);
        assert!(line.contains("Enter details"), "missing Enter: {line}");
        assert!(line.contains("pause"), "missing pause: {line}");
        assert!(line.contains("run"), "missing run: {line}");
        assert!(line.width() <= 80, "exceeded 80 cols: {line}");
    }

    #[test]
    fn footer_does_not_blank_out_in_disabled_mode_when_narrow_and_passive() {
        let line = render_footer_line(10, &DrawnSelection::None, SingleKeyShortcuts::Disabled);
        assert!(line.contains("Tab"), "blanked out narrow footer: {line:?}");
    }
}

use std::time::SystemTime;

use lune_domain::flows::FlowStatus;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr as _;

use crate::moonlight;
use crate::statusbar;

use super::Section;
use super::model::{
    AgentItem, BoardView, FlowItem, Jump, MachineItem, NeedsItem, PullItem, Reach, State, UsageView,
};
use super::plots::{
    Seg, format_age, lifted, meter, mute, pace_of, quota_meter, spark_3m, spend_bar, step_tracker,
    text,
};

pub const WIDE_MIN_WIDTH: u16 = 100;
pub const WIDE_MIN_HEIGHT: u16 = 30;
const CONTEXT_METER_CELLS: usize = 8;
const QUOTA_METER_WIDE: usize = 16;
const QUOTA_METER_NARROW: usize = 9;
const SPEND_BAR_CELLS: usize = 16;
const MACHINE_METER_CELLS: usize = 10;
const MACHINE_SPARK_CELLS: usize = 15;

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
pub(super) enum RowAction {
    None,
    Jump(Jump),
    Unfold(Section),
}

#[derive(Clone, Debug)]
pub(super) struct RenderedRow {
    pub segs: Vec<Seg>,
    pub action: RowAction,
    pub selectable: bool,
}

impl RenderedRow {
    fn empty(segs: Vec<Seg>) -> RenderedRow {
        RenderedRow {
            segs,
            action: RowAction::None,
            selectable: false,
        }
    }

    fn item(segs: Vec<Seg>, action: RowAction) -> RenderedRow {
        RenderedRow {
            segs,
            action,
            selectable: true,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct SectionPlan {
    pub rows: Vec<RenderedRow>,
    pub collapsed_summary: Option<String>,
    pub viewport_rows: usize,
}

#[derive(Clone, Debug)]
pub(super) struct FramePlan {
    pub mode: LayoutMode,
    pub boxes: [Rect; 6],
    pub sections: [SectionPlan; 6],
    pub body_height: usize,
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
        SectionPlan {
            rows: build_needs_rows(view, 120, None, true),
            collapsed_summary: None,
            viewport_rows: 10,
        },
        SectionPlan {
            rows: build_flow_rows(view, 120, None),
            collapsed_summary: None,
            viewport_rows: 10,
        },
        SectionPlan {
            rows: build_agent_rows(view, 120, None),
            collapsed_summary: None,
            viewport_rows: 10,
        },
        SectionPlan {
            rows: build_pull_rows(view, 120, None, true),
            collapsed_summary: None,
            viewport_rows: 10,
        },
        SectionPlan {
            rows: build_usage_full_rows(&view.usage, view.wall, 60),
            collapsed_summary: None,
            viewport_rows: 10,
        },
        SectionPlan {
            rows: build_machine_rows(view, 120, None),
            collapsed_summary: None,
            viewport_rows: 10,
        },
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
        SectionPlan {
            rows: build_needs_rows(
                view,
                inner_w(Section::NeedsYou),
                cap_of(Section::NeedsYou),
                true,
            ),
            collapsed_summary: None,
            viewport_rows: inner_h(Section::NeedsYou),
        },
        SectionPlan {
            rows: build_flow_rows(view, inner_w(Section::Flows), cap_of(Section::Flows)),
            collapsed_summary: None,
            viewport_rows: inner_h(Section::Flows),
        },
        SectionPlan {
            rows: build_agent_rows(view, inner_w(Section::Agents), cap_of(Section::Agents)),
            collapsed_summary: None,
            viewport_rows: inner_h(Section::Agents),
        },
        SectionPlan {
            rows: build_pull_rows(
                view,
                inner_w(Section::PullRequests),
                cap_of(Section::PullRequests),
                true,
            ),
            collapsed_summary: None,
            viewport_rows: inner_h(Section::PullRequests),
        },
        SectionPlan {
            rows: build_usage_full_rows(&view.usage, view.wall, inner_w(Section::Usage)),
            collapsed_summary: None,
            viewport_rows: inner_h(Section::Usage),
        },
        SectionPlan {
            rows: build_machine_rows(view, inner_w(Section::Machines), cap_of(Section::Machines)),
            collapsed_summary: None,
            viewport_rows: inner_h(Section::Machines),
        },
    ];

    FramePlan {
        mode: LayoutMode::Wide,
        boxes,
        sections,
        body_height,
    }
}

fn wide_boxes(view: &BoardView<'_>, area: Rect) -> [Rect; 6] {
    let body_y = area.y + 1;
    let body_h = usize::from(area.height.saturating_sub(2));
    let width = usize::from(area.width);

    let needs_want = view.needs.len().max(1) + 2;
    let machines_want = view.machines.len().max(1) + 2;
    let flows_want = view.flows.len().max(1) + 2;
    let pulls_want = view.pulls.len().max(1) + 2;

    let machines_h = machines_want.min((body_h / 3).max(3)).max(3);
    let needs_max = body_h.saturating_sub(machines_h + 6).max(3);
    let needs_h = needs_want.min(needs_max).max(3);
    let middle_h = body_h.saturating_sub(needs_h + machines_h);

    let left_w = (width * 7 / 12).max(58).min(width.saturating_sub(38));
    let right_w = width.saturating_sub(left_w);

    let flows_h = flows_want.min(middle_h.saturating_sub(3).max(3)).max(3);
    let agents_h = middle_h.saturating_sub(flows_h);
    let pulls_h = pulls_want.min(middle_h.saturating_sub(3).max(3)).max(3);
    let usage_h = middle_h.saturating_sub(pulls_h);

    let to_u16 = |value: usize| u16::try_from(value).expect("layout dimension fits in u16");
    let middle_y = body_y + to_u16(needs_h);
    let machines_y = middle_y + to_u16(middle_h);

    [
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
    ]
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

    let mut sections = [
        SectionPlan {
            rows: Vec::new(),
            collapsed_summary: None,
            viewport_rows: body_height,
        },
        SectionPlan {
            rows: Vec::new(),
            collapsed_summary: None,
            viewport_rows: body_height,
        },
        SectionPlan {
            rows: Vec::new(),
            collapsed_summary: None,
            viewport_rows: body_height,
        },
        SectionPlan {
            rows: Vec::new(),
            collapsed_summary: None,
            viewport_rows: body_height,
        },
        SectionPlan {
            rows: Vec::new(),
            collapsed_summary: None,
            viewport_rows: body_height,
        },
        SectionPlan {
            rows: Vec::new(),
            collapsed_summary: None,
            viewport_rows: body_height,
        },
    ];

    for section in Section::ALL {
        let idx = section.index();
        let cap = caps[idx];
        let force_full = unfolded[idx]
            || (section == focused
                && (matches!(section, Section::Usage | Section::Machines) || cap == 0));

        if force_full {
            sections[idx].rows = match section {
                Section::NeedsYou => build_needs_rows(view, width, None, false),
                Section::Flows => build_flow_rows(view, width, None),
                Section::Agents => build_agent_rows(view, width, None),
                Section::PullRequests => build_pull_rows(view, width, None, false),
                Section::Usage => build_usage_full_rows(&view.usage, view.wall, width),
                Section::Machines => build_machine_rows(view, width, None),
            };
        } else if cap == 0 {
            sections[idx].collapsed_summary = Some(collapsed_summary(view, section));
        } else {
            sections[idx].rows = match section {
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
        }
    }

    FramePlan {
        mode: LayoutMode::Narrow,
        boxes: [Rect::default(); 6],
        sections,
        body_height,
    }
}

fn narrow_caps(view: &BoardView<'_>, body_height: usize, usage_compact_len: usize) -> [usize; 6] {
    let mut caps = [0usize; 6];
    let mut budget = body_height.saturating_sub(Section::ALL.len());

    let needs_want = view.needs.len().max(1);
    let needs_cap = needs_want.min((body_height / 2).max(1)).min(budget);
    caps[Section::NeedsYou.index()] = needs_cap;
    budget = budget.saturating_sub(needs_cap);

    let flows_raw = view.flows.len().max(1);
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
        return caps;
    }

    let working = view
        .agents
        .iter()
        .filter(|item| item.agent.state == State::Working)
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

    caps[Section::Flows.index()] = take(flows_raw, view.flows.len() > 1, &mut budget);
    caps[Section::Agents.index()] = take(agents_want, view.agents.len() > 1, &mut budget);

    let pulls_cap = if view.pulls.len() > 2
        && usage_want > 0
        && budget >= usage_want + 2
        && pulls_raw + usage_want > budget
    {
        let got = (budget - usage_want).min(pulls_raw);
        budget -= got;
        got
    } else {
        take(pulls_raw, view.pulls.len() > 1, &mut budget)
    };
    caps[Section::PullRequests.index()] = pulls_cap;
    caps[Section::Usage.index()] = take(usage_want, false, &mut budget);
    caps[Section::Machines.index()] = take(machines_raw, view.machines.len() > 1, &mut budget);

    caps
}

fn collapsed_summary(view: &BoardView<'_>, section: Section) -> String {
    match section {
        Section::NeedsYou => {
            if view.needs.is_empty() {
                "Nothing needs you".to_owned()
            } else {
                format!("{} waiting", view.needs.len())
            }
        }
        Section::Flows => {
            if view.flows.is_empty() {
                "no flows".to_owned()
            } else {
                view.flows
                    .iter()
                    .take(3)
                    .map(|item| format!("{} {}", item.flow.place.named(), item.flow.step))
                    .collect::<Vec<_>>()
                    .join(" · ")
            }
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
    }
}

pub(super) fn draw_frame(
    view: &BoardView<'_>,
    plan: &FramePlan,
    focused: Section,
    rows: &mut [usize; 6],
    box_scroll: &mut [usize; 6],
    narrow_scroll: &mut usize,
    buffer: &mut Buffer,
    area: Rect,
    pane_focused: bool,
) {
    if area.is_empty() {
        return;
    }
    draw_header(view, buffer, area);
    if area.height == 1 {
        return;
    }
    if area.height >= 2 {
        draw_footer(buffer, area);
    }
    if area.height <= 2 {
        return;
    }

    match plan.mode {
        LayoutMode::Wide => draw_wide(view, plan, focused, rows, box_scroll, buffer, pane_focused),
        LayoutMode::Narrow => draw_narrow(
            view,
            plan,
            focused,
            rows,
            narrow_scroll,
            buffer,
            area,
            pane_focused,
        ),
    }
}

fn draw_header(view: &BoardView<'_>, buffer: &mut Buffer, area: Rect) {
    let width = usize::from(area.width);
    let wide = width >= 96;
    let summary = &view.summary;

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

fn draw_footer(buffer: &mut Buffer, area: Rect) {
    let width = usize::from(area.width);
    let y = area.y + area.height - 1;
    let items: &[(&str, &str)] = if width >= 90 {
        &[
            ("Tab", " next section"),
            ("Shift-Tab", " back"),
            ("j/k", " move"),
            ("Enter", " open"),
            ("g/G", " first/last"),
            ("?", " keys"),
        ]
    } else {
        &[
            ("Tab", " section"),
            ("j/k", " move"),
            ("Enter", " open"),
            ("?", " keys"),
        ]
    };
    let mut spans = vec![Span::raw(" ")];
    for (idx, (key, desc)) in items.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(" · ", mute()));
        }
        spans.push(Span::styled(*key, text()));
        spans.push(Span::styled(*desc, mute()));
    }
    let line = Line::from(spans);
    buffer.set_line(area.x, y, &line, area.width);
}

fn draw_wide(
    view: &BoardView<'_>,
    plan: &FramePlan,
    focused: Section,
    rows: &mut [usize; 6],
    box_scroll: &mut [usize; 6],
    buffer: &mut Buffer,
    pane_focused: bool,
) {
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
            lifted()
        };
        let (title, count) = section_title(view, section);
        draw_box_border(buffer, rect, title, &count, border);

        let inner_w = rect.width.saturating_sub(2);
        let inner_h = usize::from(rect.height.saturating_sub(2));
        let section_rows = &plan.sections[idx].rows;
        if section_rows.is_empty() {
            continue;
        }
        let max_row = section_rows.len().saturating_sub(1);
        rows[idx] = rows[idx].min(max_row);
        let selected = rows[idx];

        let scroll = &mut box_scroll[idx];
        if selected < *scroll {
            *scroll = selected;
        } else if selected >= *scroll + inner_h {
            *scroll = selected + 1 - inner_h;
        }
        *scroll = (*scroll).min(section_rows.len().saturating_sub(inner_h));

        for (offset, row) in section_rows.iter().enumerate().skip(*scroll).take(inner_h) {
            let y = rect.y
                + 1
                + u16::try_from(offset - *scroll).expect("visible row offset fits in u16");
            let active = section == focused && offset == selected && row.selectable;
            draw_content_row(buffer, rect.x + 1, y, inner_w, row, active, pane_focused);
        }
    }
}

fn draw_box_border(buffer: &mut Buffer, rect: Rect, title: &str, count: &str, border: Style) {
    let inner = usize::from(rect.width.saturating_sub(2));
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
    top_spans.push(Span::styled("┐", border));
    buffer.set_line(rect.x, rect.y, &Line::from(top_spans), rect.width);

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
        summary: Option<&'a str>,
    },
    Row {
        row: &'a RenderedRow,
        active: bool,
    },
}

fn draw_narrow(
    view: &BoardView<'_>,
    plan: &FramePlan,
    focused: Section,
    rows: &mut [usize; 6],
    narrow_scroll: &mut usize,
    buffer: &mut Buffer,
    area: Rect,
    pane_focused: bool,
) {
    let body_y = area.y + 1;
    let body_h = plan.body_height;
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
            summary: plan.sections[idx].collapsed_summary.as_deref(),
        });

        let section_rows = &plan.sections[idx].rows;
        if section_rows.is_empty() {
            continue;
        }
        let max_row = section_rows.len().saturating_sub(1);
        rows[idx] = rows[idx].min(max_row);
        let selected = rows[idx];

        for (offset, row) in section_rows.iter().enumerate() {
            let active = section == focused && offset == selected && row.selectable;
            if section == focused && offset == selected {
                focused_cursor = lines.len();
            }
            lines.push(NarrowLine::Row { row, active });
        }
    }

    if focused_cursor < *narrow_scroll {
        *narrow_scroll = focused_heading.min(focused_cursor);
    } else if focused_cursor >= *narrow_scroll + body_h {
        *narrow_scroll = focused_cursor + 1 - body_h;
    }
    if focused_heading < *narrow_scroll && focused_cursor.saturating_sub(focused_heading) < body_h {
        *narrow_scroll = focused_heading;
    }
    *narrow_scroll = (*narrow_scroll).min(lines.len().saturating_sub(body_h));

    for (offset, line) in lines.iter().skip(*narrow_scroll).take(body_h).enumerate() {
        let y = body_y + u16::try_from(offset).expect("narrow row offset fits in u16");
        match line {
            NarrowLine::Heading { section, summary } => {
                let is_focused = pane_focused && *section == focused;
                let rule_style = if is_focused {
                    Style::new().fg(moonlight::ACCENT)
                } else {
                    lifted()
                };
                let (title, count) = section_title(view, *section);
                draw_heading_rule(
                    buffer, area.x, y, area.width, title, &count, *summary, rule_style,
                );
            }
            NarrowLine::Row { row, active } => {
                draw_content_row(buffer, area.x, y, area.width, row, *active, pane_focused);
            }
        }
    }
}

fn draw_heading_rule(
    buffer: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    title: &str,
    count: &str,
    summary: Option<&str>,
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
        spans.push(Span::styled(format!("   {summary}"), mute()));
        used += 3 + summary.width();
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
    let marker = if active {
        Span::styled(
            "▸ ",
            if pane_focused {
                text().add_modifier(Modifier::BOLD)
            } else {
                mute()
            },
        )
    } else {
        Span::raw("  ")
    };
    let mut spans = Vec::with_capacity(row.segs.len() + 1);
    spans.push(marker);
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
pub(super) fn section_title(view: &BoardView<'_>, section: Section) -> (&'static str, String) {
    match section {
        Section::NeedsYou => ("Needs you", view.needs.len().to_string()),
        Section::Flows => ("Flows", flows_heading_count(&view.flows)),
        Section::Agents => ("Agents", agents_heading_count(&view.agents)),
        Section::PullRequests => ("Pull requests", view.pulls.len().to_string()),
        Section::Usage => ("Usage", String::new()),
        Section::Machines => ("Machines", machines_heading_count(view)),
    }
}

fn flows_heading_count(flows: &[FlowItem<'_>]) -> String {
    if flows.is_empty() {
        return "0".to_owned();
    }
    let mut running = 0usize;
    let mut queued = 0usize;
    let mut paused = 0usize;
    let mut done = 0usize;
    for item in flows {
        match item.flow.status {
            FlowStatus::Running | FlowStatus::StoppingForTakeOver => running += 1,
            FlowStatus::Queued => queued += 1,
            FlowStatus::Paused { .. } => paused += 1,
            FlowStatus::Merged | FlowStatus::ReadyToMerge | FlowStatus::Reviewed => done += 1,
            FlowStatus::WaitingInteractive | FlowStatus::ConfirmMerge => {}
        }
    }
    let mut parts = Vec::new();
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    if paused > 0 {
        parts.push(format!("{paused} paused"));
    }
    if done > 0 {
        parts.push(format!("{done} done"));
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
        match item.agent.state {
            State::Working => working += 1,
            State::Idle => idle += 1,
            State::Done => done += 1,
            State::Stopped => stopped += 1,
            State::Other | State::Blocked | State::Error => other += 1,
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
        return vec![RenderedRow::empty(vec![
            Seg::new("✓", Style::new().fg(moonlight::GREEN)),
            Seg::new(" Nothing needs you", mute()),
        ])];
    }
    let (shown, hidden) = split_cap(view.needs.len(), cap);
    let slice = &view.needs[..shown];

    let inner = width.saturating_sub(2);
    let kind_w = slice
        .iter()
        .map(|item| item.kind.width())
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

    let full_need = |show_machine: bool, show_kind: bool, why_w: usize| {
        let mut total = 2 + name_w;
        if show_kind {
            total += kind_w + 2;
        }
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
        total
    };

    let (show_machine, show_kind, use_wide_why) =
        if wide && full_need(view.many_machines, true, why_w_wide) <= inner {
            (view.many_machines, true, true)
        } else if wide && full_need(false, true, why_w_wide) <= inner {
            (false, true, true)
        } else if full_need(false, true, why_w_narrow) <= inner && wide {
            (false, true, false)
        } else {
            (false, false, false)
        };

    let why_col_w = if use_wide_why {
        why_w_wide
    } else {
        why_w_narrow
    };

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
    let (glyph, glyph_colour) = if item.failed {
        ("✗", moonlight::RED)
    } else {
        ("!", moonlight::YELLOW)
    };
    let mut segs = vec![Seg::new(glyph, Style::new().fg(glyph_colour))];
    if show_kind {
        segs.push(Seg::new(format!("  {:<kind_w$}", item.kind), mute()));
        segs.push(Seg::new(
            format!("  {:<name_w$}", item.name),
            text().add_modifier(Modifier::BOLD),
        ));
    } else {
        segs.push(Seg::new(
            format!(" {:<name_w$}", item.name),
            text().add_modifier(Modifier::BOLD),
        ));
    }
    if place_w > 0 {
        segs.push(Seg::new(format!("  {:<place_w$}", item.place), text()));
    }
    let why = if use_wide_why {
        &item.why_wide
    } else {
        &item.why_narrow
    };
    if waited_w > 0 || show_machine {
        segs.push(Seg::new(format!("  {why:<why_w$}"), mute()));
    } else {
        segs.push(Seg::new(format!("  {why}"), mute()));
    }
    if waited_w > 0 {
        if show_machine {
            segs.push(Seg::new(format!("  {waited:<waited_w$}"), mute()));
        } else {
            segs.push(Seg::new(format!("  {waited:>waited_w$}"), mute()));
        }
    }
    if show_machine {
        segs.push(Seg::new(format!("  {}", item.machine), mute()));
    }
    let action = item.jump.clone().map_or(RowAction::None, RowAction::Jump);
    RenderedRow::item(segs, action)
}

fn build_flow_rows(view: &BoardView<'_>, width: usize, cap: Option<usize>) -> Vec<RenderedRow> {
    if view.flows.is_empty() {
        return vec![RenderedRow::empty(vec![Seg::new("no flows", mute())])];
    }
    let (shown, hidden) = split_cap(view.flows.len(), cap);
    let slice = &view.flows[..shown];
    let inner = width.saturating_sub(2);

    let name_w = slice
        .iter()
        .map(|item| item.flow.name.width())
        .max()
        .unwrap_or(0);
    let place_w = slice
        .iter()
        .map(|item| item.flow.place.named().width())
        .max()
        .unwrap_or(0);
    let tracker_w = slice
        .iter()
        .map(|item| usize::try_from(item.flow.step.total()).unwrap_or(0))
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

    let need_with_machine = name_w
        + 2
        + place_w
        + 2
        + tracker_w
        + 2
        + stage_w
        + if age_w > 0 { 2 + age_w } else { 0 }
        + if machine_w > 0 { 2 + machine_w } else { 0 };
    let show_machine = view.many_machines && need_with_machine <= inner;

    let mut out = Vec::with_capacity(shown + usize::from(hidden > 0));
    for ((item, stage), age) in slice.iter().zip(step_stage).zip(ages) {
        let mut segs = vec![
            Seg::new(
                format!("{:<name_w$}", item.flow.name),
                text().add_modifier(Modifier::BOLD),
            ),
            Seg::new(format!("  {:<place_w$}", item.flow.place.named()), text()),
            Seg::new("  ", mute()),
        ];
        segs.extend(step_tracker(item.flow.step, item.flow.status));
        let tracker_pad =
            tracker_w.saturating_sub(usize::try_from(item.flow.step.total()).unwrap_or(0));
        if tracker_pad > 0 {
            segs.push(Seg::new(" ".repeat(tracker_pad), mute()));
        }
        segs.push(Seg::new(format!("  {stage:<stage_w$}"), text()));
        if age_w > 0 {
            segs.push(Seg::new(format!("  {age:>age_w$}"), mute()));
        }
        if show_machine {
            segs.push(Seg::new(format!("  {}", item.machine), mute()));
        }
        out.push(RenderedRow::item(
            segs,
            RowAction::Jump(item.flow.jump.clone()),
        ));
    }
    if hidden > 0 {
        out.push(fold_row(Section::Flows, format!("+ {hidden} more")));
    }
    out
}

fn build_agent_rows(view: &BoardView<'_>, width: usize, cap: Option<usize>) -> Vec<RenderedRow> {
    if view.agents.is_empty() {
        return vec![RenderedRow::empty(vec![Seg::new("no agents", mute())])];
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
        .map(|item| item.agent.state.word().width())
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
        let (dot, dot_colour) = agent_dot(item.agent.state);
        let mut segs = vec![
            Seg::new(dot, Style::new().fg(dot_colour)),
            Seg::new(
                format!(" {:<name_w$}", item.agent.name),
                text().add_modifier(Modifier::BOLD),
            ),
        ];
        if place_w > 0 {
            let place = item
                .agent
                .spot
                .as_ref()
                .map_or_else(String::new, |spot| spot.place.named());
            segs.push(Seg::new(format!("  {place:<place_w$}"), text()));
        }
        segs.push(Seg::new(
            format!("  {:<state_w$}", item.agent.state.word()),
            mute(),
        ));
        if age_w > 0 {
            segs.push(Seg::new(format!("  {age:>age_w$}"), mute()));
        }
        if let Some(ctx) = item.agent.context {
            let pct = statusbar::format_percent(ctx, false);
            if show_meter {
                segs.push(Seg::new("  ", mute()));
                segs.extend(meter(ctx, CONTEXT_METER_CELLS));
                segs.push(Seg::new(format!(" {pct:>4}"), text()));
            } else {
                segs.push(Seg::new(format!("  {pct:>4}"), text()));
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
        let action = item
            .agent
            .spot
            .as_ref()
            .map_or(RowAction::None, |spot| RowAction::Jump(spot.jump.clone()));
        out.push(RenderedRow::item(segs, action));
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
    if limit <= 1 {
        return (0, Some(format!("+ {} more", agents.len())));
    }
    let working = agents
        .iter()
        .filter(|item| item.agent.state == State::Working)
        .count();
    let quiet = agents.len().saturating_sub(working);
    if working > 0 && quiet > 0 && working < limit {
        let all_idle = agents[working..]
            .iter()
            .all(|item| item.agent.state == State::Idle);
        let word = if all_idle { "idle" } else { "more" };
        return (working, Some(format!("+ {quiet} {word}")));
    }
    let shown = limit - 1;
    let hidden = agents.len() - shown;
    let all_idle = agents[shown..]
        .iter()
        .all(|item| item.agent.state == State::Idle);
    let word = if all_idle { "idle" } else { "more" };
    (shown, Some(format!("+ {hidden} {word}")))
}

const fn agent_dot(state: State) -> (&'static str, Color) {
    match state {
        State::Working => ("●", moonlight::BLUE),
        State::Done => ("●", moonlight::GREEN),
        State::Idle | State::Stopped | State::Other => ("○", moonlight::MUTE),
        State::Blocked => ("!", moonlight::YELLOW),
        State::Error => ("✗", moonlight::RED),
    }
}

fn build_pull_rows(
    view: &BoardView<'_>,
    width: usize,
    cap: Option<usize>,
    wide: bool,
) -> Vec<RenderedRow> {
    if view.pulls.is_empty() {
        return vec![RenderedRow::empty(vec![Seg::new(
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
                format!(" {:<num_w$}", item.pull.number),
                text().add_modifier(Modifier::BOLD),
            ),
        ];
        if place_w > 0 {
            let place = item
                .pull
                .spot
                .as_ref()
                .map_or_else(String::new, |spot| spot.place.named());
            segs.push(Seg::new(format!("  {place:<place_w$}"), text()));
        }
        let summary_style = if item.pull.draft || item.pull.checks.total() == 0 {
            mute()
        } else {
            text()
        };
        if show_machine {
            segs.push(Seg::new(format!("  {summary:<summary_w$}"), summary_style));
            segs.push(Seg::new(format!("  {}", item.machine), mute()));
        } else {
            segs.push(Seg::new(format!("  {summary}"), summary_style));
        }
        let action = item
            .pull
            .spot
            .as_ref()
            .map_or(RowAction::None, |spot| RowAction::Jump(spot.jump.clone()));
        out.push(RenderedRow::item(segs, action));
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
    if !usage.has_agents && usage.quotas.is_empty() {
        return vec![RenderedRow::empty(vec![Seg::new(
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
        .unwrap_or(6)
        .max(6);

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
                    format!("{harness_label:<harness_w$}"),
                    text().add_modifier(Modifier::BOLD),
                ),
                Seg::new(format!("  {:<3} ", window.label.as_str()), mute()),
            ];
            segs.extend(quota_meter(window.used_permille, pace, meter_cells));
            segs.push(Seg::new(format!(" {pct:>4}"), text()));
            if let Some(countdown) = countdown {
                segs.push(Seg::new(format!("  {countdown}"), mute()));
            }
            rows.push(RenderedRow::item(segs, RowAction::None));
        }
    }

    if usage.has_agents {
        if !rows.is_empty() {
            rows.push(RenderedRow::item(Vec::new(), RowAction::None));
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
        rows.push(RenderedRow::item(
            vec![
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
            ],
            RowAction::None,
        ));

        let max_cost = usage.project_spend.first().map_or(0, |item| item.micro_usd);
        let proj_w = usage
            .project_spend
            .iter()
            .map(|item| item.project.width())
            .max()
            .unwrap_or(0)
            .max(7);
        let bar_cells = SPEND_BAR_CELLS.min(inner.saturating_sub(proj_w + 14).max(6));
        for item in &usage.project_spend {
            let cost = statusbar::format_cost(item.micro_usd);
            let mut segs = vec![Seg::new(format!("{:<proj_w$}  ", item.project), text())];
            segs.extend(spend_bar(item.micro_usd, max_cost, bar_cells));
            segs.push(Seg::new(format!("  {cost:>7}"), text()));
            rows.push(RenderedRow::item(segs, RowAction::None));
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
            rows.push(RenderedRow::item(
                vec![Seg::new(word, mute())],
                RowAction::None,
            ));
        }
    }

    if rows.is_empty() {
        vec![RenderedRow::empty(vec![Seg::new(
            "no usage or spend",
            mute(),
        )])]
    } else {
        rows
    }
}

fn build_usage_compact_rows(usage: &UsageView, wall: SystemTime, width: usize) -> Vec<RenderedRow> {
    if !usage.has_agents && usage.quotas.is_empty() {
        return vec![RenderedRow::empty(vec![Seg::new(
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
        .unwrap_or(6)
        .max(6);

    for quota in &usage.quotas {
        let mut segs = vec![Seg::new(
            format!("{:<harness_w$}", quota.harness.program()),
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
            let sep = if idx == 0 { " " } else { "   " };
            let mut piece = vec![Seg::new(format!("{sep}{} ", window.label.as_str()), mute())];
            piece.extend(quota_meter(window.used_permille, pace, QUOTA_METER_NARROW));
            piece.push(Seg::new(format!(" {pct}"), text()));
            if let Some(countdown) = countdown {
                piece.push(Seg::new(format!(" {countdown}"), mute()));
            }
            let piece_w: usize = piece.iter().map(|seg| seg.text.width()).sum();
            if idx > 0 && line_w + piece_w > inner {
                rows.push(RenderedRow::item(segs, RowAction::None));
                segs = vec![Seg::new(" ".repeat(harness_w), mute())];
                line_w = harness_w;
            }
            segs.extend(piece);
            line_w += piece_w;
        }
        rows.push(RenderedRow::item(segs, RowAction::None));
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
            rows.push(RenderedRow::item(
                vec![
                    Seg::new("spend now ", mute()),
                    Seg::new(statusbar::format_cost(usage.total_spend.micro_usd), text()),
                ],
                RowAction::None,
            ));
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
        rows.push(RenderedRow::item(
            vec![Seg::new(word, mute())],
            RowAction::None,
        ));
    }

    if rows.is_empty() {
        vec![RenderedRow::empty(vec![Seg::new(
            "no usage or spend",
            mute(),
        )])]
    } else {
        rows
    }
}

fn build_machine_rows(view: &BoardView<'_>, width: usize, cap: Option<usize>) -> Vec<RenderedRow> {
    if view.machines.is_empty() {
        return vec![RenderedRow::empty(vec![Seg::new("no machines", mute())])];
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
    let show_meters = meters_no_spark_w <= inner;
    let show_spark = full_row_w <= inner;

    let mut out = Vec::with_capacity(shown + usize::from(hidden > 0));
    for item in slice {
        out.push(format_machine_row(item, name_w, show_meters, show_spark));
    }
    if hidden > 0 {
        out.push(fold_row(Section::Machines, format!("+ {hidden} more")));
    }
    out
}

fn format_machine_row(
    item: &MachineItem<'_>,
    name_w: usize,
    show_meters: bool,
    show_spark: bool,
) -> RenderedRow {
    let (glyph, glyph_colour) = match &item.machine.reach {
        Reach::Here | Reach::Reached => ("●", moonlight::GREEN),
        Reach::Reaching => ("◌", moonlight::YELLOW),
        Reach::Unreached(_) => ("✗", moonlight::RED),
    };
    let mut segs = vec![
        Seg::new(glyph, Style::new().fg(glyph_colour)),
        Seg::new(
            format!(" {:<name_w$}", item.machine.name),
            text().add_modifier(Modifier::BOLD),
        ),
    ];
    match &item.machine.reach {
        Reach::Here | Reach::Reached => {
            if let Some(used) = item.gauges.used {
                let cpu_pct = statusbar::format_percent(used.cpu, false);
                let mem_pct = statusbar::format_percent(used.memory, false);
                segs.push(Seg::new("   cpu ", mute()));
                if show_meters {
                    segs.extend(meter(used.cpu, MACHINE_METER_CELLS));
                    segs.push(Seg::new(format!(" {cpu_pct:>4}"), text()));
                } else {
                    segs.push(Seg::new(format!("{cpu_pct:>4}"), text()));
                }
                if show_spark && item.gauges.samples.len() >= 2 {
                    let cpu_samples: Vec<_> = item
                        .gauges
                        .samples
                        .iter()
                        .map(|sample| sample.cpu)
                        .collect();
                    let line = spark_3m(&cpu_samples, MACHINE_SPARK_CELLS);
                    segs.push(Seg::new(
                        format!("  {line:>MACHINE_SPARK_CELLS$} 3m"),
                        mute(),
                    ));
                }
                segs.push(Seg::new("   mem ", mute()));
                if show_meters {
                    segs.extend(meter(used.memory, MACHINE_METER_CELLS));
                    segs.push(Seg::new(format!(" {mem_pct:>4}"), text()));
                } else {
                    segs.push(Seg::new(format!("{mem_pct:>4}"), text()));
                }
                if let Some(disk) = used.disk {
                    let disk_pct = statusbar::format_percent(disk, false);
                    segs.push(Seg::new("   disk ", mute()));
                    segs.push(Seg::new(format!("{disk_pct:>4}"), text()));
                }
            } else {
                segs.push(Seg::new("   hardware not read yet", mute()));
            }
            let agents_word = plural(item.agent_count, "agent", "agents");
            segs.push(Seg::new(
                format!("   {} {agents_word}", item.agent_count),
                mute(),
            ));
        }
        Reach::Reaching => {
            segs.push(Seg::new("   reaching", mute()));
        }
        Reach::Unreached(why) => {
            segs.push(Seg::new(format!("   unreached: {why}"), mute()));
        }
    }
    let action = item.jump.clone().map_or(RowAction::None, RowAction::Jump);
    RenderedRow::item(segs, action)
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
    (shown, len - shown)
}

fn fold_row(section: Section, label: String) -> RenderedRow {
    RenderedRow::item(vec![Seg::new(label, mute())], RowAction::Unfold(section))
}

const fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

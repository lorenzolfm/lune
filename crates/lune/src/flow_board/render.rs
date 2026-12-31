use std::borrow::Cow;
use std::ops::Range;
use std::time::SystemTime;

use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use lune_domain::flows::LandingTurn;

use super::BoardTab;
use super::model::{At, Board, Card, Column};
use crate::actions::{Action, Domain};
use crate::agents;
use crate::flow_pick::Waits;
use crate::icons;
use crate::menu;
use crate::moonlight;
use crate::sections::{Relation, wrapped};
use crate::sidebar::{self, SpinnerFrame};
use crate::sweep::cells;

pub const GAP: u16 = 2;
pub const COMFORTABLE: u16 = 34;
pub const READABLE: u16 = 26;
const HINTS_WIDE: u16 = 60;
const WIDEST: u16 = 52;
pub const TEXT_AT: u16 = 3;
pub const TEXT_PAD: u16 = 1;
const TITLE_LINES_MAX: usize = 2;
const DOING_LINES_MAX: usize = 2;
const WAITS_LINES_MAX: usize = 2;
const REASON_LINES_MAX: usize = 3;
const ROOMY_ROWS: u16 = 16;
const FOOTER_ROWS_MIN: u16 = 8;
const SAID_LINES_MAX: usize = 3;
pub const DOT: &str = " · ";
pub const SOURCE_MARK: &str = "◆";

const _: () = assert!(READABLE > TEXT_AT + TEXT_PAD);
const _: () = assert!(COMFORTABLE >= READABLE && WIDEST >= COMFORTABLE);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub column: Column,
    pub x: u16,
    pub width: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fitted {
    pub shown: Vec<Shown>,
    pub before: Vec<Column>,
    pub after: Vec<Column>,
}

impl Fitted {
    #[must_use]
    pub fn hides(&self) -> bool {
        !self.before.is_empty() || !self.after.is_empty()
    }
}

fn heading_width(board: &Board, column: Column) -> u16 {
    let said = format!("{} {}", column.name(), board.lane(column).count());
    u16::try_from(cells(&said)).unwrap_or(u16::MAX)
}

fn laid(widths: impl IntoIterator<Item = (Column, u16)>) -> Vec<Shown> {
    let mut x = 0;
    let widths = widths.into_iter();
    widths
        .map(|(column, width)| {
            let shown = Shown { column, x, width };
            x += width + GAP;
            shown
        })
        .collect()
}

fn filling(columns: &[Column], width: u16) -> Vec<(Column, u16)> {
    let count = u16::try_from(columns.len()).expect("a few columns");
    assert!(count > 0, "a board shows a column at least");
    let room = width.saturating_sub(GAP * (count - 1));
    let (each, rest) = (room / count, room % count);
    (0..count)
        .zip(columns)
        .map(|(at, column)| (*column, each + u16::from(at < rest)))
        .collect()
}

#[must_use]
pub fn fitted(board: &Board, width: u16, selected: Option<Column>, first: usize) -> Fitted {
    let every = |shown| Fitted {
        shown,
        before: Vec::new(),
        after: Vec::new(),
    };
    let columns = u16::try_from(Column::ALL.len()).expect("a few columns");
    let gaps = GAP * (columns - 1);
    let equal = width.saturating_sub(gaps) / columns;
    if equal >= COMFORTABLE {
        return every(laid(filling(&Column::ALL, width)));
    }
    let is_filled = |column: &Column| board.lane(*column).count() > 0;
    let filled: Vec<Column> = Column::ALL.into_iter().filter(is_filled).collect();
    let empties: Vec<Column> = Column::ALL
        .into_iter()
        .filter(|it| !is_filled(it))
        .collect();
    if filled.is_empty() {
        return every(laid(Column::ALL.map(|column| (column, equal))));
    }
    let headings: u16 = empties.iter().map(|it| heading_width(board, *it)).sum();
    let room = width.saturating_sub(gaps).saturating_sub(headings);
    let cards = u16::try_from(filled.len()).expect("a few columns");
    let each = room / cards;
    if each >= READABLE {
        if empties.is_empty() {
            return every(laid(filling(&Column::ALL, width)));
        }
        let each = each.min(WIDEST);
        let left = room - each * cards;
        let padding = left / u16::try_from(empties.len()).expect("a few columns");
        return every(laid(Column::ALL.map(|column| {
            if is_filled(&column) {
                (column, each)
            } else {
                (column, heading_width(board, column) + padding)
            }
        })));
    }
    let fit = usize::from((width + GAP) / (READABLE + GAP)).clamp(1, filled.len());
    let at = selected.and_then(|it| filled.iter().position(|column| *column == it));
    let mut first = first.min(filled.len() - fit);
    if let Some(at) = at {
        first = first.clamp((at + 1).saturating_sub(fit), at);
    }
    Fitted {
        shown: laid(filling(&filled[first..first + fit], width)),
        before: filled[..first].to_vec(),
        after: filled[first + fit..].to_vec(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Lead,
    Gap(At),
    Label(At),
    Card { at: At, line: usize, lines: usize },
}

pub struct LaneRows {
    pub rows: Vec<Row>,
    lines: Vec<Line<'static>>,
}

impl LaneRows {
    #[must_use]
    pub fn of(board: &Board, column: Column, width: u16, spinner: SpinnerFrame) -> LaneRows {
        let mut rows = Vec::new();
        let mut lines = Vec::new();
        for (group, held) in board.lane(column).groups.iter().enumerate() {
            let first = At {
                column,
                group,
                index: 0,
            };
            if let Some(label) = &held.label {
                if group == 0 {
                    rows.push(Row::Lead);
                    lines.push(Line::default());
                }
                rows.push(Row::Label(first));
                lines.push(label_line(label, held.cards.len(), width));
            } else {
                rows.push(Row::Gap(first));
                lines.push(Line::default());
            }
            for (index, card) in held.cards.iter().enumerate() {
                let at = At {
                    column,
                    group,
                    index,
                };
                if index > 0 {
                    rows.push(Row::Gap(at));
                    lines.push(Line::default());
                }
                let drawn = card_lines(card, width, board.wall, spinner);
                let count = drawn.len();
                for (line, drawn) in drawn.into_iter().enumerate() {
                    rows.push(Row::Card {
                        at,
                        line,
                        lines: count,
                    });
                    lines.push(drawn);
                }
            }
            rows.push(Row::Gap(At {
                column,
                group,
                index: held.cards.len(),
            }));
            lines.push(Line::default());
        }
        assert_eq!(rows.len(), lines.len(), "each row has its line");
        LaneRows { rows, lines }
    }

    #[must_use]
    pub fn span_of(&self, at: At) -> Option<Range<usize>> {
        let holds = |row: &Row| matches!(row, Row::Card { at: held, .. } if *held == at);
        let start = self.rows.iter().position(holds)?;
        let count = self.rows[start..]
            .iter()
            .take_while(|row| holds(row))
            .count();
        Some(start..start + count)
    }

    #[must_use]
    pub fn starts_in(&self, at: At, rows: Range<usize>) -> bool {
        self.span_of(at)
            .is_some_and(|span| rows.contains(&span.start))
    }

    #[must_use]
    pub fn cards_in(&self, rows: Range<usize>) -> usize {
        let rows = rows.start.min(self.rows.len())..rows.end.min(self.rows.len());
        self.rows[rows]
            .iter()
            .filter(|row| matches!(row, Row::Card { line: 0, .. }))
            .count()
    }

    #[must_use]
    pub fn top_revealing(&self, at: At, top: usize, room: usize) -> usize {
        let Some(span) = self.span_of(at) else {
            return top;
        };
        let last = self.rows.len().saturating_sub(room);
        let leads = span.start.saturating_sub(2);
        let ends = span.end + 2;
        if ends > top + room {
            (ends - room).min(leads).min(last)
        } else if leads < top {
            leads
        } else {
            top.min(last)
        }
    }
}

pub fn label_line(label: &str, count: usize, width: u16) -> Line<'static> {
    let mute = Style::new().fg(moonlight::MUTE);
    let counted = format!(" {count}");
    let room = usize::from(width).saturating_sub(cells(&counted));
    Line::from(vec![
        Span::styled(sidebar::cut(label, room), mute.add_modifier(Modifier::BOLD)),
        Span::styled(counted, mute),
    ])
}

pub fn clipped(text: &str, room: usize, lines_max: usize) -> Vec<String> {
    assert!(lines_max > 0, "text takes a line at least");
    let mut lines = wrapped(text, room);
    if lines.len() > lines_max {
        let rest = lines.split_off(lines_max - 1).join(" ");
        lines.push(sidebar::cut(&rest, room.max(1)));
    }
    lines
}

fn title_lines(card: &Card, room: usize) -> Vec<Line<'static>> {
    let number = card.number.map(|number| format!("{number} "));
    let lead = number.as_deref().map_or(0, cells);
    let weight = if card.attention.stands_out() {
        Modifier::BOLD
    } else {
        Modifier::empty()
    };
    let text = Style::new().fg(moonlight::TEXT).add_modifier(weight);
    let numbered = Style::new()
        .fg(moonlight::hue(card.hue))
        .add_modifier(Modifier::BOLD);
    let title = clipped(&card.title, room.saturating_sub(lead), TITLE_LINES_MAX);
    title
        .into_iter()
        .enumerate()
        .map(|(at, part)| {
            let before = match &number {
                Some(number) if at == 0 => Span::styled(number.clone(), numbered),
                _ => Span::raw(" ".repeat(lead)),
            };
            Line::from(vec![before, Span::styled(part, text)])
        })
        .collect()
}

fn meta_lines(card: &Card, room: usize) -> Vec<Line<'static>> {
    let mute = Style::new().fg(moonlight::MUTE);
    let kept: Vec<&str> = [&card.project, &card.machine]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let kept = kept.join(DOT);
    let next = card.harness_next.map_or_else(String::new, |next| {
        format!(" → {}", icons::harness(next.harness()))
    });
    let harness = card.harness.map(|harness| {
        let icon = icons::harness(harness);
        [
            format!("{icon} {}{next}", agents::name(harness)),
            format!("{icon}{next}"),
        ]
    });
    let harness = harness.into_iter().flatten();
    let fits = |harness: &String| {
        let between = if kept.is_empty() { 0 } else { cells(DOT) };
        cells(&kept) + between + cells(harness) <= room
    };
    let said = match harness.into_iter().find(fits) {
        Some(harness) if kept.is_empty() => harness,
        Some(harness) => format!("{kept}{DOT}{harness}"),
        None => kept,
    };
    if said.is_empty() {
        return Vec::new();
    }
    let lines = clipped(&said, room, DOING_LINES_MAX).into_iter();
    lines.map(|part| Line::styled(part, mute)).collect()
}

fn doing_lines(
    card: &Card,
    room: usize,
    wall: SystemTime,
    spinner: SpinnerFrame,
) -> Vec<Line<'static>> {
    let Some(doing) = &card.doing else {
        return Vec::new();
    };
    let weight = if card.attention.stands_out() {
        Modifier::BOLD
    } else {
        Modifier::empty()
    };
    let hue = Style::new()
        .fg(moonlight::hue(card.hue))
        .add_modifier(weight);
    let glyph = if card.spins {
        spinner.glyph()
    } else {
        card.glyph
    };
    let lead = cells(glyph) + 1;
    let room = room.saturating_sub(lead);
    let parts = clipped(doing, room, DOING_LINES_MAX);
    let count = parts.len();
    let mut lines: Vec<Line<'static>> = parts
        .into_iter()
        .enumerate()
        .map(|(at, part)| {
            let before = if at == 0 {
                Span::styled(format!("{glyph} "), hue)
            } else {
                Span::raw(" ".repeat(lead))
            };
            Line::from(vec![before, Span::styled(part, hue)])
        })
        .collect();
    if let (Some(since), [only]) = (card.since, lines.as_mut_slice()) {
        let age = format!("{DOT}{}", sidebar::age(since, wall));
        if cells(doing) + cells(&age) <= room {
            only.push_span(Span::styled(age, Style::new().fg(moonlight::MUTE)));
        }
    }
    assert_eq!(lines.len(), count);
    lines
}

fn waits_lines(card: &Card, room: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if card.turn == Some(LandingTurn::Holds) {
        let green = Style::new()
            .fg(moonlight::GREEN)
            .add_modifier(Modifier::BOLD);
        lines.push(Line::styled(sidebar::cut(HOLDS_TURN, room), green));
    }
    let (hue, most) = if card.attention.stands_out() {
        (moonlight::YELLOW, REASON_LINES_MAX)
    } else {
        (moonlight::MUTE, WAITS_LINES_MAX)
    };
    for (at, waits) in card.waits.iter().enumerate() {
        let hue = if at == 0 { hue } else { moonlight::MUTE };
        let parts = clipped(waits, room, most).into_iter();
        lines.extend(parts.map(|part| Line::styled(part, Style::new().fg(hue))));
    }
    lines
}

const HOLDS_TURN: &str = "holds the landing turn";

fn card_lines(
    card: &Card,
    width: u16,
    wall: SystemTime,
    spinner: SpinnerFrame,
) -> Vec<Line<'static>> {
    let room = usize::from(width.saturating_sub(TEXT_AT + TEXT_PAD)).max(1);
    let mut lines = title_lines(card, room);
    lines.extend(meta_lines(card, room));
    lines.extend(doing_lines(card, room, wall, spinner));
    lines.extend(waits_lines(card, room));
    assert!(!lines.is_empty(), "a card has its title at least");
    lines
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub header: Rect,
    pub hidden: Option<Rect>,
    pub columns: Rect,
    pub footer: Option<Rect>,
}

impl Frame {
    #[must_use]
    pub fn footer_cap(height: u16) -> u16 {
        let reserved = if height >= ROOMY_ROWS { 4 } else { 2 };
        let max = height.saturating_sub(reserved);
        if height >= FOOTER_ROWS_MIN {
            max
        } else {
            max.min(height / 2)
        }
    }

    #[must_use]
    pub fn of(area: Rect, hides: bool, footer_rows: u16) -> Frame {
        let margin = u16::from(area.width >= READABLE + 2);
        let inner = Rect {
            x: area.x + margin,
            width: area.width - 2 * margin,
            ..area
        };
        let row = |y: u16| Rect {
            y: area.y + y,
            height: 1,
            ..inner
        };
        let roomy = area.height >= ROOMY_ROWS;
        let footer_rows = footer_rows.min(Frame::footer_cap(area.height));
        let footer = (footer_rows > 0).then(|| Rect {
            height: footer_rows,
            ..row(area.height - footer_rows)
        });
        let mut top = 1;
        if roomy {
            top += 1;
        }
        let hidden = (hides && top < area.height).then(|| row(top));
        if hidden.is_some() {
            top += 1 + u16::from(roomy);
        }
        let top = top.min(area.height);
        let below = footer_rows;
        Frame {
            header: row(0),
            hidden,
            columns: Rect {
                y: area.y + top,
                height: area.height - top - below.min(area.height - top),
                ..inner
            },
            footer,
        }
    }

    #[must_use]
    pub fn body_of(self, shown: Shown) -> Rect {
        let heading = 2.min(self.columns.height);
        Rect {
            x: self.columns.x + shown.x,
            y: self.columns.y + heading,
            width: shown.width.min(self.columns.width.saturating_sub(shown.x)),
            height: self.columns.height - heading,
        }
    }
}

pub fn put(buffer: &mut Buffer, area: Rect, line: &Line<'_>) {
    if !area.is_empty() {
        buffer.set_line(area.x, area.y, line, area.width);
    }
}

fn needs_said(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 needs you".to_owned()),
        count => Some(format!("{count} need you")),
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    match count {
        0 => format!("no {many}"),
        1 => format!("1 {one}"),
        count => format!("{count} {many}"),
    }
}

fn counts_said(board: &Board, tab: BoardTab) -> Vec<String> {
    match tab {
        BoardTab::Board => vec![counted(board.flows, "flow", "flows")],
        BoardTab::Dependencies => {
            let chart = &board.chart;
            let own = match chart.own.len() {
                0 => None,
                1 => Some("1 flow on its own".to_owned()),
                count => Some(format!("{count} flows on their own")),
            };
            let chains = counted(chart.chains.len(), "chain", "chains");
            [Some(chains), own].into_iter().flatten().collect()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeaderTabs {
    #[default]
    None,
    Toggle(Rect),
    Both {
        board: Rect,
        dependencies: Rect,
    },
}

impl HeaderTabs {
    #[must_use]
    pub fn translated(self, origin: Rect) -> HeaderTabs {
        let local = |at: Rect| Rect {
            x: at.x - origin.x,
            y: at.y - origin.y,
            ..at
        };
        match self {
            HeaderTabs::None => HeaderTabs::None,
            HeaderTabs::Toggle(shown) => HeaderTabs::Toggle(local(shown)),
            HeaderTabs::Both {
                board,
                dependencies,
            } => HeaderTabs::Both {
                board: local(board),
                dependencies: local(dependencies),
            },
        }
    }
}

pub fn draw_header(
    buffer: &mut Buffer,
    area: Rect,
    board: &Board,
    current: BoardTab,
) -> HeaderTabs {
    let mute = Style::new().fg(moonlight::MUTE);
    let bold = |hue: Color| Style::new().fg(hue).add_modifier(Modifier::BOLD);
    let named = match &board.project {
        Some(project) => Span::styled(project.clone(), bold(moonlight::TEXT)),
        None => Span::styled("all projects", mute),
    };
    let marked = |tab: BoardTab, name: &str| {
        if tab == current {
            Span::styled(format!("▸ {name}"), bold(moonlight::ACCENT))
        } else {
            Span::styled(format!("  {name}"), mute)
        }
    };
    let tabs = [
        marked(BoardTab::Board, BoardTab::Board.name()),
        Span::raw("  "),
        marked(BoardTab::Dependencies, BoardTab::Dependencies.name()),
    ];
    let compact = [
        marked(BoardTab::Board, BoardTab::Board.compact_name()),
        Span::raw(" "),
        marked(
            BoardTab::Dependencies,
            BoardTab::Dependencies.compact_name(),
        ),
    ];
    let lefts = [
        (
            Line::from([&tabs[..], &[Span::raw("    "), named]].concat()),
            Some(&tabs),
        ),
        (Line::from(tabs.to_vec()), Some(&tabs)),
        (Line::from(compact.to_vec()), Some(&compact)),
        (Line::from(marked(current, current.compact_name())), None),
    ];
    let counts = counts_said(board, current);
    let needs = needs_said(board.need_you);
    let needs = needs.map(|needs| Span::styled(needs, bold(moonlight::YELLOW)));
    let mut rights = Vec::new();
    for shown in (0..=counts.len()).rev() {
        let mut spans = Vec::new();
        for count in &counts[..shown] {
            spans.push(Span::styled(count.clone(), mute));
        }
        spans.extend(needs.clone());
        let spaced = spans.into_iter().enumerate().flat_map(|(at, span)| {
            let dot = (at > 0).then(|| Span::styled(DOT, mute));
            dot.into_iter().chain([span])
        });
        rights.push(Line::from(spaced.collect::<Vec<_>>()));
    }
    if needs.is_some() {
        rights.push(Line::default());
    }
    let room = usize::from(area.width);
    let pairs = lefts
        .iter()
        .flat_map(|left| rights.iter().map(move |right| (left, right)));
    let fits = |((left, _), right): &(&(Line<'_>, Option<&[Span<'_>; 3]>), &Line<'_>)| {
        let between = if right.width() > 0 { 2 } else { 0 };
        left.width() + between + right.width() <= room
    };
    let fallback = (&lefts[lefts.len() - 1], &rights[rights.len() - 1]);
    let ((left, shown_tabs), right) = pairs.clone().find(fits).unwrap_or(fallback);
    put(buffer, area, left);
    let width_of = |cells: usize| u16::try_from(cells).unwrap_or(u16::MAX).min(area.width);
    let width = width_of(right.width());
    let at = Rect {
        x: area.right() - width,
        width,
        ..area
    };
    put(buffer, at, right);
    let Some(shown_tabs) = shown_tabs else {
        let width = width_of(left.width());
        return HeaderTabs::Toggle(Rect { width, ..area });
    };
    let [first, gap, second] = shown_tabs.each_ref().map(|span| width_of(span.width()));
    let second_at = area
        .x
        .saturating_add(first)
        .saturating_add(gap)
        .min(area.right());
    HeaderTabs::Both {
        board: Rect {
            width: first,
            ..area
        },
        dependencies: Rect {
            x: second_at,
            width: second.min(area.right() - second_at),
            ..area
        },
    }
}

fn hidden_said(board: &Board, columns: &[Column], room: usize) -> String {
    let named: Vec<String> = columns
        .iter()
        .map(|column| format!("{} {}", column.name(), board.lane(*column).count()))
        .collect();
    let named = named.join(DOT);
    if cells(&named) <= room {
        return named;
    }
    let cards: usize = columns.iter().map(|it| board.lane(*it).count()).sum();
    sidebar::cut(&format!("{cards} more"), room)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub at: Rect,
    pub column: Column,
}

pub fn draw_hidden(buffer: &mut Buffer, area: Rect, board: &Board, fitted: &Fitted) -> Vec<Edge> {
    let style = Style::new().fg(moonlight::ACCENT);
    let both = !fitted.before.is_empty() && !fitted.after.is_empty();
    let half = usize::from(area.width) / if both { 2 } else { 1 };
    let room = half.saturating_sub(3);
    let width_of = |line: &Line<'_>| {
        let width = u16::try_from(line.width()).unwrap_or(u16::MAX);
        width.min(area.width)
    };
    let mut edges = Vec::new();
    if let Some(&column) = fitted.before.last() {
        let said = hidden_said(board, &fitted.before, room);
        let line = Line::styled(format!("‹ {said}"), style);
        let width = width_of(&line);
        let at = Rect { width, ..area };
        put(buffer, at, &line);
        edges.push(Edge { at, column });
    }
    if let Some(&column) = fitted.after.first() {
        let said = hidden_said(board, &fitted.after, room);
        let line = Line::styled(format!("{said} ›"), style);
        let width = width_of(&line);
        let x = area.right() - width;
        let at = Rect { x, width, ..area };
        put(buffer, at, &line);
        edges.push(Edge { at, column });
    }
    edges
}

pub fn draw_heading(buffer: &mut Buffer, area: Rect, board: &Board, column: Column, lit: bool) {
    let count = board.lane(column).count();
    let empty = count == 0;
    let named = match (empty, lit) {
        (true, _) => Style::new().fg(moonlight::MUTE),
        (false, true) => Style::new()
            .fg(moonlight::ACCENT)
            .add_modifier(Modifier::BOLD),
        (false, false) => Style::new()
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD),
    };
    let line = Line::from(vec![
        Span::styled(column.name(), named),
        Span::styled(format!(" {count}"), Style::new().fg(moonlight::MUTE)),
    ]);
    put(buffer, area, &line);
    if area.height < 2 {
        return;
    }
    let (rule, hue) = if lit {
        ("━", moonlight::ACCENT)
    } else {
        ("─", moonlight::RULE)
    };
    let rule = Line::styled(rule.repeat(usize::from(area.width)), Style::new().fg(hue));
    let under = Rect {
        y: area.y + 1,
        height: 1,
        ..area
    };
    put(buffer, under, &rule);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lit {
    No,
    Focused,
    Resting,
}

pub struct LaneLook<'a> {
    pub board: &'a Board,
    pub selected: Option<(At, &'a Card)>,
    pub lit: Lit,
    pub dragged: Option<At>,
    pub drop: Option<At>,
    pub source: Option<At>,
}

impl LaneLook<'_> {
    fn relation(&self, at: At) -> Option<Relation> {
        let (_, selected) = self.selected?;
        self.board.card(at)?.relation_to(selected)
    }

    fn lit(&self, at: At) -> Lit {
        match self.selected {
            Some((selected, _)) if selected == at => self.lit,
            _ => Lit::No,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoreBanners {
    above: Option<Rect>,
    below: Option<Rect>,
}

impl MoreBanners {
    #[must_use]
    pub fn translated(self, origin: Rect) -> MoreBanners {
        let local = |at: Rect| Rect {
            x: at.x - origin.x,
            y: at.y - origin.y,
            ..at
        };
        MoreBanners {
            above: self.above.map(local),
            below: self.below.map(local),
        }
    }

    #[must_use]
    pub fn scroll_step_at(self, at: Position, body_height: u16) -> Option<isize> {
        let step = usize::from(body_height.saturating_sub(2).max(1)).cast_signed();
        if self.above.is_some_and(|banner| banner.contains(at)) {
            Some(-step)
        } else if self.below.is_some_and(|banner| banner.contains(at)) {
            Some(step)
        } else {
            None
        }
    }
}

pub fn draw_lane(
    buffer: &mut Buffer,
    body: Rect,
    held: &LaneRows,
    top: usize,
    look: &LaneLook<'_>,
) -> MoreBanners {
    let room = usize::from(body.height);
    if body.is_empty() {
        return MoreBanners::default();
    }
    let shown = top..(top + room).min(held.rows.len());
    let dropped = Line::styled(
        "━".repeat(usize::from(body.width)),
        Style::new().fg(moonlight::ACCENT),
    );
    for (y, at) in (body.y..body.bottom()).zip(shown.clone()) {
        let row = Rect {
            y,
            height: 1,
            ..body
        };
        match held.rows[at] {
            Row::Lead => {}
            Row::Gap(gap) => {
                if look.drop == Some(gap) {
                    put(buffer, row, &dropped);
                }
            }
            Row::Label(first) => {
                let label = &held.lines[at];
                put(buffer, row, label);
                if look.drop == Some(first) {
                    let after = u16::try_from(label.width() + 1).unwrap_or(u16::MAX);
                    let after = after.min(row.width);
                    let beside = Rect {
                        x: row.x + after,
                        width: row.width - after,
                        ..row
                    };
                    put(buffer, beside, &dropped);
                }
            }
            Row::Card { at: card, line, .. } => {
                draw_card_row(buffer, row, &held.lines[at], card, line, look);
            }
        }
    }
    let above = if top > 0 {
        held.cards_in(0..top + 1)
    } else {
        0
    };
    let below = if shown.end < held.rows.len() {
        held.cards_in(shown.end - 1..held.rows.len())
    } else {
        0
    };
    draw_more(buffer, body, above, below)
}

pub fn draw_more(buffer: &mut Buffer, body: Rect, above: usize, below: usize) -> MoreBanners {
    if body.is_empty() {
        return MoreBanners::default();
    }
    let mut hinted = |y: u16, count: usize, mark: &str| {
        let said = format!("{mark} {count} more");
        let style = Style::new()
            .fg(moonlight::MUTE)
            .add_modifier(Modifier::BOLD);
        let line = Line::styled(sidebar::cut(&said, usize::from(body.width)), style);
        let row = Rect {
            y,
            height: 1,
            ..body
        };
        for x in row.left()..row.right() {
            buffer[(x, y)].reset();
        }
        put(buffer, row, &line);
        row
    };
    let top = (above > 0).then(|| hinted(body.y, above, "↑"));
    let bottom = (below > 0 && body.height > 1).then(|| hinted(body.bottom() - 1, below, "↓"));
    MoreBanners {
        above: top,
        below: bottom,
    }
}

fn draw_card_row(
    buffer: &mut Buffer,
    row: Rect,
    line: &Line<'static>,
    at: At,
    number: usize,
    look: &LaneLook<'_>,
) {
    let Some(card) = look.board.card(at) else {
        return;
    };
    let lit = look.lit(at);
    let relation = look.relation(at);
    let ground = match (lit, relation) {
        (Lit::Focused, _) => moonlight::RAISED,
        (Lit::Resting, _) | (Lit::No, Some(_)) => moonlight::LIFTED,
        (Lit::No, None) => moonlight::SURFACE,
    };
    for x in row.left()..row.right() {
        let cell = &mut buffer[(x, row.y)];
        cell.reset();
        cell.set_bg(ground);
    }
    let bar = if lit == Lit::No {
        moonlight::hue(card.hue)
    } else {
        moonlight::ACCENT
    };
    let mark = match (lit, relation) {
        _ if look.source == Some(at) => SOURCE_MARK,
        (Lit::Focused, _) => "▸",
        (Lit::Resting, _) => "▹",
        (Lit::No, Some(Relation::AwaitedBy)) => Relation::AWAITED_BY,
        (Lit::No, Some(Relation::WaitsOn)) => Relation::WAITS_ON,
        (Lit::No, None) => " ",
    };
    let mark = if number == 0 { mark } else { " " };
    let marked = Style::new()
        .fg(moonlight::ACCENT)
        .add_modifier(Modifier::BOLD);
    let mut spans = vec![
        Span::styled("▌", Style::new().fg(bar)),
        Span::styled(mark, marked),
        Span::raw(" "),
    ];
    spans.extend(line.spans.iter().cloned().map(|span| {
        let mut style = line.style.patch(span.style);
        if lit != Lit::No && number == 0 {
            style = style.add_modifier(Modifier::BOLD);
        }
        if look.dragged == Some(at) {
            style = style.fg(moonlight::MUTE);
        }
        Span::styled(span.content, style)
    }));
    let line = moonlight::line_on(Line::from(spans), ground);
    put(buffer, row, &line);
}

fn hint(keys: &str, does: &str) -> Line<'static> {
    let key = Style::new()
        .fg(moonlight::TEXT)
        .add_modifier(Modifier::BOLD);
    let mute = Style::new().fg(moonlight::MUTE);
    Line::from(vec![
        Span::styled(keys.to_owned(), key),
        Span::styled(format!(" {does}"), mute),
    ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Does {
    Reorders,
    Relates,
    Opens,
    OpensPull,
    Waits(Waits),
    EndsWait,
}

type Hint = (u8, Line<'static>);

struct Keys {
    shortcuts: SingleKeyShortcuts,
}

impl Keys {
    fn pane(&self, keys: &str) -> Option<Cow<'static, str>> {
        menu::pane_keys(keys, self.shortcuts).map(Cow::Owned)
    }

    fn either(&self, keys: &str, arrows: &'static str) -> Cow<'static, str> {
        self.pane(keys).unwrap_or(Cow::Borrowed(arrows))
    }
}

fn wait_hint(keys: &Keys, may: impl Fn(Waits) -> bool) -> Option<Line<'static>> {
    match (may(Waits::ToStart), may(Waits::ToLand)) {
        (true, true) => keys.pane("a/A").map(|both| hint(&both, "start/land after")),
        (true, false) => keys.pane("a").map(|key| hint(&key, "start after")),
        (false, true) => keys.pane("A").map(|key| hint(&key, "land after")),
        (false, false) => None,
    }
}

#[must_use]
pub fn hints(
    tab: BoardTab,
    card: &[Does],
    shortcuts: SingleKeyShortcuts,
    width: u16,
    rows_max: u16,
) -> Footer {
    let keys = Keys { shortcuts };
    let is_board = tab == BoardTab::Board;
    let does = |it: Does| card.contains(&it);
    let mut hints: Vec<Hint> = Vec::new();
    if does(Does::Relates) && is_board {
        let mute = Style::new().fg(moonlight::MUTE);
        let mark = Style::new()
            .fg(moonlight::ACCENT)
            .add_modifier(Modifier::BOLD);
        hints.push((
            7,
            Line::from(vec![
                Span::styled(Relation::AWAITED_BY, mark),
                Span::styled(" goes first  ", mute),
                Span::styled(Relation::WAITS_ON, mark),
                Span::styled(" waits on it", mute),
            ]),
        ));
    }
    let [across, along] = if is_board {
        ["column", "card"]
    } else {
        ["along a chain", "between branches"]
    };
    hints.push((8, hint(&keys.either("h/l", "←/→"), across)));
    hints.push((9, hint(&keys.either("j/k", "↓/↑"), along)));
    if does(Does::Reorders) && is_board {
        hints.push((0, hint(&keys.either("J/K", "Shift ↓/↑"), "reorder")));
    }
    if let Some(wait) = wait_hint(&keys, |waits| does(Does::Waits(waits))) {
        hints.push((3, wait));
    }
    if does(Does::EndsWait)
        && let Some(key) = keys.pane("x")
    {
        hints.push((6, hint(&key, "stop waiting")));
    }
    hints.push((4, hint("Tab", tab.other().called())));
    if does(Does::OpensPull) {
        hints.push((1, hint("Enter", "open PR")));
    } else if does(Does::Opens) {
        hints.push((1, hint("Enter", "open")));
    }
    hints.push((2, hint(&format!("Space {}", Domain::Ship.key()), "ship")));
    if let Some(keys) = keys.pane("?") {
        hints.push((5, hint(&keys, "keys")));
    }
    let want = if width < HINTS_WIDE { 2 } else { 1 };
    let lines_max = want.min(usize::from(rows_max));
    Footer {
        lead: Vec::new(),
        kept: shed(hints, width, lines_max),
        exit: None,
    }
}

fn shed(mut hints: Vec<Hint>, width: u16, lines_max: usize) -> Vec<Line<'static>> {
    if lines_max == 0 {
        return Vec::new();
    }
    loop {
        let lines = packed(&hints, usize::from(width));
        let least = (0..hints.len()).max_by_key(|at| hints[*at].0);
        let fits = lines.iter().all(|line| line.width() <= usize::from(width));
        match least {
            Some(least) if !fits || lines.len() > lines_max => hints.remove(least),
            Some(_) | None => return lines,
        };
    }
}

fn packed(hints: &[Hint], width: usize) -> Vec<Line<'static>> {
    let between = 3;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (_, hint) in hints {
        match lines.last_mut() {
            Some(line) if line.width() + between + hint.width() <= width => {
                line.push_span(Span::raw(" ".repeat(between)));
                line.spans.extend(hint.spans.iter().cloned());
            }
            Some(_) | None => lines.push(hint.clone()),
        }
    }
    lines
}

#[derive(Clone, Debug, Default)]
pub struct Footer {
    lead: Vec<Line<'static>>,
    kept: Vec<Line<'static>>,
    exit: Option<Line<'static>>,
}

impl Footer {
    #[must_use]
    pub fn rows(&self) -> u16 {
        let count = self.lead.len() + self.kept.len() + usize::from(self.exit.is_some());
        u16::try_from(count).expect("a few rows")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Sets,
    Waits,
    Refuses,
}

#[must_use]
pub fn pointing_lines(
    said: &str,
    tone: Tone,
    waits: &[Waits],
    shortcuts: SingleKeyShortcuts,
    width: u16,
    rows_max: u16,
) -> Footer {
    let budget = usize::from(rows_max);
    if budget == 0 {
        return Footer::default();
    }
    let style = match tone {
        Tone::Sets => Style::new()
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD),
        Tone::Waits => Style::new().fg(moonlight::TEXT),
        Tone::Refuses => Style::new().fg(moonlight::YELLOW),
    };
    let mark = Style::new()
        .fg(moonlight::ACCENT)
        .add_modifier(Modifier::BOLD);
    let room = usize::from(width).saturating_sub(2).max(1);
    let lead_max = SAID_LINES_MAX.min(budget.saturating_sub(1).max(1));
    let parts = clipped(said, room, lead_max).into_iter().enumerate();
    let lead: Vec<Line<'static>> = parts
        .map(|(at, part)| {
            let lead = if at == 0 { SOURCE_MARK } else { " " };
            Line::from(vec![
                Span::styled(format!("{lead} "), mark),
                Span::styled(part, style),
            ])
        })
        .collect();
    let keys = Keys { shortcuts };
    let mut hints = Vec::new();
    if tone == Tone::Sets {
        hints.push((1, hint("Enter", "set it")));
    }
    hints.push((0, hint("Esc", "cancel")));
    if let Some(wait) = wait_hint(&keys, |it| waits.contains(&it)) {
        hints.push((2, wait));
    }
    hints.push((3, hint("Tab", "board or chart")));
    let want = if width < HINTS_WIDE { 2 } else { 1 };
    let lines_max = want
        .min(budget.saturating_sub(lead.len()).max(1))
        .min(budget);
    Footer {
        lead,
        kept: shed(hints, width, lines_max),
        exit: None,
    }
}

#[must_use]
pub fn clearing_lines(
    title: &str,
    kept: &[(&str, String)],
    shortcuts: SingleKeyShortcuts,
    width: u16,
) -> Footer {
    let keys = Keys { shortcuts };
    let asked = Style::new()
        .fg(moonlight::TEXT)
        .add_modifier(Modifier::BOLD);
    let room = usize::from(width).max(1);
    let title = clipped(&format!("Which wait of {title} ends?"), room, 2);
    let lead: Vec<Line<'static>> = title
        .into_iter()
        .map(|part| Line::styled(part, asked))
        .collect();
    let kept = kept
        .iter()
        .map(|(key, does)| {
            let key = keys.pane(key).unwrap_or(Cow::Owned((*key).to_owned()));
            hint(&key, does)
        })
        .collect();
    Footer {
        lead,
        kept,
        exit: Some(hint("Esc", "keep both")),
    }
}

pub fn draw_footer(buffer: &mut Buffer, area: Rect, footer: &Footer) {
    let room = usize::from(area.height);
    let exit = usize::from(footer.exit.is_some()).min(room);
    let kept = footer.kept.len().min(room - exit);
    let lead = footer.lead.len().min(room - exit - kept);
    let lines = footer.lead[..lead]
        .iter()
        .chain(&footer.kept[..kept])
        .chain(footer.exit.iter().take(exit));
    for (y, line) in (area.top()..area.bottom()).zip(lines) {
        let row = Rect {
            y,
            height: 1,
            ..area
        };
        put(buffer, row, line);
    }
}

#[must_use]
pub fn nothing_waits(shortcuts: SingleKeyShortcuts) -> Vec<(String, Style)> {
    let text = Style::new()
        .fg(moonlight::TEXT)
        .add_modifier(Modifier::BOLD);
    let mute = Style::new().fg(moonlight::MUTE);
    let keys = Keys { shortcuts };
    let mut said = vec![
        ("No flow waits on another yet".to_owned(), text),
        (String::new(), mute),
    ];
    if let (Some(start), Some(land)) = (keys.pane("a"), keys.pane("A")) {
        said.push((
            format!(
                "{start} on a queued flow, then Enter on another: it starts once that one lands."
            ),
            mute,
        ));
        said.push((
            format!("{land} does the same for landing, also while the flow is building."),
            mute,
        ));
    }
    let start = menu::space_keys(Action::FlowStartAfter);
    let land = menu::space_keys(Action::FlowLandAfter);
    said.push((
        format!("{start} and {land} take a typed #N or a pull request link."),
        mute,
    ));
    said
}

pub fn draw_loading(buffer: &mut Buffer, area: Rect) {
    if area.is_empty() {
        return;
    }
    let said = "Loading flow board…";
    let mute = Style::new().fg(moonlight::MUTE);
    let y = area.y + area.height / 4;
    let width = u16::try_from(cells(said)).unwrap_or(u16::MAX);
    let pad = area.width.saturating_sub(width) / 2;
    let row = Rect {
        x: area.x + pad,
        y,
        width: area.width - pad,
        height: 1,
    };
    put(buffer, row, &Line::styled(said, mute));
}

pub fn draw_empty(buffer: &mut Buffer, area: Rect, board: &Board) {
    let text = Style::new()
        .fg(moonlight::TEXT)
        .add_modifier(Modifier::BOLD);
    let mute = Style::new().fg(moonlight::MUTE);
    let start = menu::space_keys(Action::FlowStartPrAuto);
    let link = menu::space_keys(Action::ShipFromLink);
    let named = match &board.project {
        Some(project) => format!("No flows in {project}"),
        None => "No flows yet".to_owned(),
    };
    let told = [
        (named, text),
        (String::new(), mute),
        (
            format!("{start} ships the pull request of the worktree you are in."),
            mute,
        ),
        (
            format!("{link} ships from an issue or a pull request link."),
            mute,
        ),
        (
            "lune start --ship '#42' ships an issue from a shell.".to_owned(),
            mute,
        ),
    ];
    let mut y = area.y + area.height / 4;
    for (said, style) in told {
        for part in wrapped(&said, usize::from(area.width).max(1)) {
            if y >= area.bottom() {
                return;
            }
            let row = Rect {
                y,
                height: 1,
                ..area
            };
            put(buffer, row, &Line::styled(part, style));
            y += 1;
        }
    }
}

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::Reveals;
use super::chart::{Held, NodeKey, Path};
use super::model::{At, Board, Card};
use super::render::{self, Lit, put};
use super::view::{self, Asked, Layouts, Placed, Spot, View};
use crate::cursor::{self, CursorPlacement};
use crate::moonlight;
use crate::sidebar::SpinnerFrame;

pub const PAGE_NODES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    Before,
    After,
    Up(usize),
    Down(usize),
    First,
    Last,
}

#[derive(Clone, Debug, Default)]
struct Laid {
    body: Rect,
    placed: Vec<Placed>,
    rows: usize,
    window: Range<usize>,
    layers: usize,
    hidden: [Option<Rect>; 2],
    more: [Option<Rect>; 2],
}

impl Laid {
    fn of(&self, key: &NodeKey) -> Option<usize> {
        self.placed.iter().position(|it| it.key == *key)
    }

    fn top_most(&self) -> usize {
        self.rows.saturating_sub(usize::from(self.body.height))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChartPane {
    selected: Option<NodeKey>,
    is_picked: bool,
    came_from: Option<NodeKey>,
    column: Option<usize>,
    top: usize,
    first: usize,
    reveals: Reveals,
    layouts: Layouts,
    laid: Laid,
}

impl PartialEq for ChartPane {
    fn eq(&self, other: &Self) -> bool {
        self.selected == other.selected && self.top == other.top && self.first == other.first
    }
}

impl Eq for ChartPane {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pressed {
    Nothing,
    Scrolled,
    On(NodeKey),
}

pub struct Look<'a> {
    pub lit: Lit,
    pub spinner: SpinnerFrame,
    pub source: Option<&'a NodeKey>,
    pub empty: Vec<(String, Style)>,
}

#[must_use]
pub fn spot_of(board: &Board, key: &NodeKey) -> Option<Spot> {
    if let Some(node) = board.chart.find(key) {
        return Some(Spot::Node(node));
    }
    let is_key = |at: &At| {
        let own = board.card(*at).and_then(NodeKey::of_card);
        own.as_ref() == Some(key)
    };
    board.chart.own.iter().position(is_key).map(Spot::Own)
}

fn key_of(board: &Board, spot: Spot) -> Option<NodeKey> {
    match spot {
        Spot::Node(node) => board.chart.nodes.get(node).map(|node| node.key.clone()),
        Spot::Own(own) => NodeKey::of_card(board.card(*board.chart.own.get(own)?)?),
    }
}

fn first_of(board: &Board) -> Option<NodeKey> {
    let first = board.chart.chains.first().map(|chain| {
        let first = chain
            .nodes
            .iter()
            .min_by_key(|at| board.chart.nodes[**at].layer);
        Spot::Node(*first.expect("a chain has a node"))
    });
    key_of(board, first.unwrap_or(Spot::Own(0)))
}

impl ChartPane {
    pub fn show(&mut self, board: &Board) {
        let was_shown = self.is_in_view();
        let Some(before) = self.selected.take() else {
            self.selected = first_of(board);
            self.reveals = Reveals::Card;
            return;
        };
        if spot_of(board, &before).is_some() {
            self.selected = Some(before);
            if was_shown {
                self.reveals = self.reveals.max(Reveals::CardThatLeft);
            }
            return;
        }
        self.selected = self.beside(board, &before).or_else(|| first_of(board));
        self.reveals = Reveals::Card;
    }

    fn beside(&self, board: &Board, gone: &NodeKey) -> Option<NodeKey> {
        let at = self.laid.of(gone)?;
        let mut near: Vec<usize> = (0..self.laid.placed.len()).collect();
        near.sort_by_key(|other| (other.abs_diff(at), *other));
        let mut keys = near.into_iter().map(|other| &self.laid.placed[other].key);
        keys.find(|key| spot_of(board, key).is_some()).cloned()
    }

    fn is_in_view(&self) -> bool {
        let selected = self.selected.as_ref();
        let placed = selected
            .and_then(|key| self.laid.of(key))
            .map(|at| &self.laid.placed[at]);
        placed.is_some_and(|it| {
            let shown = self.top..self.top + usize::from(self.laid.body.height);
            it.across.is_some() && shown.contains(&it.rows.start)
        })
    }

    #[must_use]
    pub const fn is_picked(&self) -> bool {
        self.is_picked
    }

    #[must_use]
    pub fn key(&self) -> Option<&NodeKey> {
        self.selected.as_ref()
    }

    #[must_use]
    pub fn spot(&self, board: &Board) -> Option<Spot> {
        spot_of(board, self.selected.as_ref()?)
    }

    #[must_use]
    pub fn held(&self, board: &Board) -> Option<Held> {
        Some(match self.spot(board)? {
            Spot::Node(node) => board.chart.nodes[node].held.clone(),
            Spot::Own(own) => Held::Card(board.chart.own[own]),
        })
    }

    #[must_use]
    pub fn card<'a>(&self, board: &'a Board) -> Option<(At, &'a Card)> {
        match self.held(board)? {
            Held::Card(at) => Some((at, board.card(at)?)),
            Held::Pull(_) | Held::Unlisted(_) => None,
        }
    }

    pub fn follow(&mut self, board: &Board, key: Option<NodeKey>) {
        let known = key.filter(|key| spot_of(board, key).is_some());
        self.is_picked = known.is_some();
        self.reveals = Reveals::Card;
        self.column = None;
        if known.is_some() {
            self.selected = known;
        }
    }

    pub fn select(&mut self, board: &Board, key: NodeKey) {
        self.column = None;
        self.came_from = None;
        self.pick(board, key);
    }

    fn pick(&mut self, board: &Board, key: NodeKey) -> bool {
        if spot_of(board, &key).is_none() {
            return false;
        }
        self.reveals = Reveals::Card;
        self.is_picked = true;
        let moved = self.selected.as_ref() != Some(&key);
        self.selected = Some(key);
        moved
    }

    pub fn go(&mut self, board: &Board, way: Go) -> bool {
        let Some(from) = self.selected.clone() else {
            return false;
        };
        let Some(at) = self.laid.of(&from) else {
            return false;
        };
        let to = match way {
            Go::Before | Go::After => self.along(board, at, way),
            Go::Up(count) => Some(self.steps(at, count, false)),
            Go::Down(count) => Some(self.steps(at, count, true)),
            Go::First => Some(0),
            Go::Last => self.laid.placed.len().checked_sub(1),
        };
        let Some(to) = to.filter(|to| *to != at) else {
            return false;
        };
        let key = self.laid.placed[to].key.clone();
        self.column = match way {
            Go::Up(_) | Go::Down(_) => self.column.or(Some(self.laid.placed[at].column)),
            Go::Before | Go::After | Go::First | Go::Last => None,
        };
        self.came_from = matches!(way, Go::Before | Go::After).then_some(from);
        self.pick(board, key)
    }

    fn along(&self, board: &Board, at: usize, way: Go) -> Option<usize> {
        let node = match spot_of(board, &self.laid.placed[at].key)? {
            Spot::Node(node) => node,
            Spot::Own(_) => return self.beside_own(at, way),
        };
        let chart = &board.chart;
        let next: Vec<usize> = if way == Go::Before {
            chart.awaited_by(node).map(|edge| edge.from).collect()
        } else {
            chart.waiting_on(node).map(|edge| edge.to).collect()
        };
        let next = next.into_iter().map(|node| &chart.nodes[node].key);
        let next: Vec<usize> = next.filter_map(|key| self.laid.of(key)).collect();
        let came_from = self.came_from.as_ref().and_then(|key| self.laid.of(key));
        if let Some(back) = came_from.filter(|back| next.contains(back)) {
            return Some(back);
        }
        let row = self.laid.placed[at].rows.start;
        next.into_iter().min_by_key(|to| {
            let to = self.laid.placed[*to].rows.start;
            (to.abs_diff(row), to)
        })
    }

    fn beside_own(&self, at: usize, way: Go) -> Option<usize> {
        let to = if way == Go::Before {
            at.checked_sub(1)?
        } else {
            at + 1
        };
        let to_group = self.laid.placed.get(to)?.group;
        (to_group == self.laid.placed[at].group).then_some(to)
    }

    fn steps(&self, at: usize, count: usize, is_down: bool) -> usize {
        let column = self.column.unwrap_or(self.laid.placed[at].column);
        let mut to = at;
        for _ in 0..count {
            let Some(next) = self.step(to, column, is_down) else {
                break;
            };
            to = next;
        }
        to
    }

    fn step(&self, at: usize, column: usize, is_down: bool) -> Option<usize> {
        let placed = &self.laid.placed;
        let own = &placed[at];
        let is_past = |it: &Placed| {
            if is_down {
                it.rows.start > own.rows.start
            } else {
                it.rows.start < own.rows.start
            }
        };
        let far = |it: &Placed| it.rows.start.abs_diff(own.rows.start);
        let within = (0..placed.len()).filter(|to| {
            let it = &placed[*to];
            it.group == own.group && it.column == own.column && is_past(it)
        });
        if let Some(next) = within.min_by_key(|to| far(&placed[*to])) {
            return Some(next);
        }
        let below = (0..placed.len()).filter(|to| {
            let it = &placed[*to];
            it.group == own.group && it.column < own.column && is_past(it)
        });
        let is_grid = |it: &Placed| matches!(it.spot, Spot::Own(_));
        if is_grid(own)
            && let Some(next) =
                below.min_by_key(|to| (far(&placed[*to]), own.column - placed[*to].column))
        {
            return Some(next);
        }
        let group = if is_down {
            placed
                .iter()
                .map(|it| it.group)
                .filter(|it| *it > own.group)
                .min()?
        } else {
            placed
                .iter()
                .map(|it| it.group)
                .filter(|it| *it < own.group)
                .max()?
        };
        let entered = (0..placed.len()).filter(|to| {
            let it = &placed[*to];
            it.group == group && it.column <= column
        });
        entered.min_by_key(|to| {
            let it = &placed[*to];
            let short = column - it.column;
            if is_grid(it) {
                (far(it), short)
            } else {
                (short, far(it))
            }
        })
    }

    pub fn scroll(&mut self, by: isize) -> bool {
        let scrolled = self.top.saturating_add_signed(by).min(self.laid.top_most());
        self.reveals = Reveals::Nothing;
        std::mem::replace(&mut self.top, scrolled) != scrolled
    }

    pub fn scroll_across(&mut self, by: isize) -> bool {
        let shown = self.laid.window.len();
        let most = self.laid.layers.saturating_sub(shown.max(1));
        let first = self.first.saturating_add_signed(by).min(most);
        self.reveals = Reveals::Nothing;
        std::mem::replace(&mut self.first, first) != first
    }

    pub fn press(&mut self, at: Position) -> Pressed {
        let shown = self.laid.window.len().cast_signed();
        for (hidden, by) in self.laid.hidden.into_iter().zip([1 - shown, shown - 1]) {
            if hidden.is_some_and(|hidden| hidden.contains(at)) {
                return if self.scroll_across(by) {
                    Pressed::Scrolled
                } else {
                    Pressed::Nothing
                };
            }
        }
        if !self.laid.body.contains(at) {
            return Pressed::Nothing;
        }
        let step = usize::from(self.laid.body.height.saturating_sub(2).max(1)).cast_signed();
        for (more, by) in self.laid.more.into_iter().zip([-step, step]) {
            if more.is_some_and(|more| more.contains(at)) {
                return if self.scroll(by) {
                    Pressed::Scrolled
                } else {
                    Pressed::Nothing
                };
            }
        }
        let row = self.top + usize::from(at.y - self.laid.body.y);
        let x = at.x - self.laid.body.x;
        let on = self.laid.placed.iter().find(|it| {
            let across = it.across.as_ref();
            it.rows.contains(&row) && across.is_some_and(|across| across.contains(&x))
        });
        on.map_or(Pressed::Nothing, |it| Pressed::On(it.key.clone()))
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        frame: render::Frame,
        board: &Board,
        look: &Look<'_>,
    ) -> Option<CursorPlacement> {
        let body = frame.columns;
        let selected = self.spot(board);
        let node = match selected {
            Some(Spot::Node(node)) => Some(node),
            Some(Spot::Own(_)) | None => None,
        };
        let path = node.map(|node| board.chart.path(node));
        let reveals = std::mem::take(&mut self.reveals);
        let layer = node.map(|node| board.chart.nodes[node].layer);
        let asked = Asked {
            board,
            width: body.width,
            spinner: look.spinner,
            path: path.as_ref(),
            revealed: layer.filter(|_| reveals != Reveals::Nothing),
            first: self.first,
        };
        let empty = view::told_lines(&look.empty, body.width);
        let view = View::of(&asked, &mut self.layouts, empty);
        self.first = view.window.start;
        let room = usize::from(body.height);
        self.top = self.top.min(view.rows.saturating_sub(room));
        let rows = self
            .selected
            .as_ref()
            .and_then(|key| view.placed.iter().find(|it| it.key == *key))
            .map(|it| it.rows.clone());
        if let Some(rows) = &rows {
            let shown = self.top..self.top + room;
            let is_revealed = match reveals {
                Reveals::Nothing => false,
                Reveals::CardThatLeft => !shown.contains(&rows.start),
                Reveals::Card => true,
            };
            if is_revealed {
                self.top = revealing(rows, self.top, room, view.rows);
            }
        }
        let more = draw_body(
            buffer,
            body,
            &view,
            self.top,
            &Drawn {
                board,
                look,
                selected,
                path: path.as_ref(),
            },
        );
        let local = |at: Rect| Rect {
            x: at.x - area.x,
            y: at.y - area.y,
            ..at
        };
        let hidden = frame
            .hidden
            .map(|row| draw_legend(buffer, row, board, view.hidden));
        let layers = board.chart.chains.iter().map(|chain| chain.layers).max();
        self.laid = Laid {
            body: local(body),
            rows: view.rows,
            window: view.window.clone(),
            layers: layers.unwrap_or(0),
            hidden: hidden.unwrap_or_default().map(|at| at.map(local)),
            more: more.map(|at| at.map(local)),
            placed: view.placed,
        };
        let row = rows?
            .start
            .checked_sub(self.top)
            .filter(|row| *row < room)?;
        let row = body.y + u16::try_from(row).expect("a row of the body");
        cursor::navigation_on_row(buffer, body, row)
    }
}

fn revealing(rows: &Range<usize>, top: usize, room: usize, all: usize) -> usize {
    let last = all.saturating_sub(room);
    let leads = rows.start.saturating_sub(2);
    let ends = rows.end + 2;
    if ends > top + room {
        (ends - room).min(leads).min(last)
    } else if leads < top {
        leads
    } else {
        top.min(last)
    }
}

struct Drawn<'a> {
    board: &'a Board,
    look: &'a Look<'a>,
    selected: Option<Spot>,
    path: Option<&'a Path>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shade {
    Selected(Lit),
    Lit,
    Plain,
    Dim,
}

impl Drawn<'_> {
    fn is_source(&self, placed: &Placed) -> bool {
        self.look.source == Some(&placed.key)
    }

    fn shade(&self, placed: &Placed) -> Shade {
        let spot = placed.spot;
        if self.selected == Some(spot) {
            return Shade::Selected(self.look.lit);
        }
        if self.is_source(placed) {
            return Shade::Lit;
        }
        match (self.path, spot) {
            (None, _) => Shade::Plain,
            (Some(path), Spot::Node(node)) if path.nodes.contains(&node) => Shade::Lit,
            (Some(_), _) => Shade::Dim,
        }
    }

    fn line_hue(&self, lit: bool) -> Color {
        if lit {
            moonlight::ACCENT
        } else if self.path.is_some() {
            moonlight::EDGE
        } else {
            moonlight::MUTE
        }
    }

    fn row(&self, placed: &Placed, line: &Line<'static>, number: usize) -> (Line<'static>, Color) {
        let shade = self.shade(placed);
        let is_node = matches!(placed.spot, Spot::Node(_));
        let ground = match shade {
            Shade::Selected(Lit::Focused) => moonlight::RAISED,
            Shade::Selected(_) | Shade::Lit => moonlight::LIFTED,
            Shade::Plain | Shade::Dim if is_node => moonlight::SURFACE,
            Shade::Plain | Shade::Dim => Color::Reset,
        };
        let accent = Style::new()
            .fg(moonlight::ACCENT)
            .add_modifier(Modifier::BOLD);
        let mark = match shade {
            _ if number > 0 => " ",
            _ if self.is_source(placed) => render::SOURCE_MARK,
            Shade::Selected(Lit::Focused) => "▸",
            Shade::Selected(_) => "▹",
            Shade::Lit | Shade::Plain | Shade::Dim => " ",
        };
        let mut spans = Vec::with_capacity(line.spans.len() + 3);
        if let Spot::Node(node) = placed.spot {
            let bar = match (
                shade,
                view::bar_of(self.board, &self.board.chart.nodes[node]),
            ) {
                (Shade::Selected(_), _) => moonlight::ACCENT,
                (_, stuck @ moonlight::YELLOW) => stuck,
                (Shade::Dim, _) => moonlight::EDGE,
                (_, bar) => bar,
            };
            spans.push(Span::styled("▌", Style::new().fg(bar)));
        }
        spans.push(Span::styled(mark, accent));
        spans.push(Span::raw(" "));
        spans.extend(line.spans.iter().cloned().map(|span| {
            let mut style = line.style.patch(span.style);
            let is_stuck = style.fg == Some(moonlight::YELLOW);
            if shade == Shade::Dim && !is_stuck {
                style = style.fg(moonlight::MUTE).remove_modifier(Modifier::BOLD);
            }
            if matches!(shade, Shade::Selected(_)) && number == 0 {
                style = style.add_modifier(Modifier::BOLD);
            }
            Span::styled(span.content, style)
        }));
        (Line::from(spans), ground)
    }
}

fn draw_body(
    buffer: &mut Buffer,
    body: Rect,
    view: &View,
    top: usize,
    drawn: &Drawn<'_>,
) -> [Option<Rect>; 2] {
    let shown = top..top + usize::from(body.height);
    let y_of = |row: usize| {
        let row = row.checked_sub(top).filter(|_| shown.contains(&row))?;
        Some(body.y + u16::try_from(row).expect("a row of the body"))
    };
    let across = |y: u16, columns: &Range<u16>| {
        let x = body.x + columns.start;
        Rect {
            x,
            y,
            width: columns.end.min(body.width).saturating_sub(columns.start),
            height: 1,
        }
    };
    let whole = 0..body.width;
    for (row, line) in &view.told {
        if let Some(y) = y_of(*row) {
            put(buffer, across(y, &whole), line);
        }
    }
    let (strokes, arrows) = view.lines(&drawn.board.chart, shown.clone());
    let mut mark = |row: usize, x: u16, glyph: &str, lit: bool| {
        if let Some(y) = y_of(row).filter(|_| x < body.width) {
            let cell = &mut buffer[(body.x + x, y)];
            cell.set_symbol(glyph);
            cell.set_fg(drawn.line_hue(lit));
        }
    };
    for (row, x, cell) in strokes.drawn() {
        mark(row, x, cell.glyph, cell.lit);
    }
    for arrow in arrows {
        mark(arrow.row, arrow.x, "▶", arrow.lit);
    }
    if let Some(y) = view.own_heading.and_then(y_of) {
        let count = drawn.board.chart.own.len();
        let line = render::label_line(OWN, count, body.width);
        put(buffer, across(y, &whole), &line);
    }
    for (placed, text) in view.placed.iter().zip(&view.texts) {
        let Some(columns) = &placed.across else {
            continue;
        };
        for (number, line) in text.iter().enumerate() {
            let Some(y) = y_of(placed.rows.start + number) else {
                continue;
            };
            let (line, ground) = drawn.row(placed, line, number);
            let row = across(y, columns);
            for x in row.left()..row.right() {
                let cell = &mut buffer[(x, y)];
                cell.reset();
                cell.set_bg(ground);
            }
            let line = if ground == Color::Reset {
                line
            } else {
                moonlight::line_on(line, ground)
            };
            put(buffer, row, &line);
        }
    }
    let count_in = |rows: Range<usize>| {
        let shown = view.placed.iter().filter(|it| it.across.is_some());
        shown.filter(|it| rows.contains(&it.rows.start)).count()
    };
    let above = if top > 0 { count_in(0..top + 1) } else { 0 };
    let below = if shown.end < view.rows {
        count_in(shown.end.saturating_sub(1).max(top)..view.rows)
    } else {
        0
    };
    render::draw_more(buffer, body, above, below)
}

pub const OWN: &str = "On their own";

fn draw_legend(
    buffer: &mut Buffer,
    row: Rect,
    board: &Board,
    hidden: [usize; 2],
) -> [Option<Rect>; 2] {
    if board.chart.nodes.is_empty() {
        return [None; 2];
    }
    let accent = Style::new().fg(moonlight::ACCENT);
    let [before, after] = hidden;
    let before = (before > 0).then(|| Line::styled(format!("‹ {before} before"), accent));
    let after = (after > 0).then(|| Line::styled(format!("{after} after ›"), accent));
    let mut right = row.right();
    let mut spots = [None; 2];
    for (at, line) in [(1, after), (0, before)] {
        let Some(line) = line else {
            continue;
        };
        let width = u16::try_from(line.width()).unwrap_or(u16::MAX);
        let Some(x) = right.checked_sub(width).filter(|x| *x >= row.x) else {
            continue;
        };
        let spot = Rect { x, width, ..row };
        put(buffer, spot, &line);
        spots[at] = Some(spot);
        right = x.saturating_sub(3);
    }
    let room = right.saturating_sub(row.x);
    if let Some(legend) = view::legend(room) {
        put(buffer, Rect { width: room, ..row }, &legend);
    }
    spots
}

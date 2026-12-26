use std::ops::Range;
use std::sync::Arc;

use lune_protocol::github::PullPage;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::chart::{Chart, Edge, Held, Node, NodeKey, Path};
use super::layout::{Layout, Leads, NODE_ROWS_MIN, Net, Plan, Wire};
use super::model::{At, Attention, Board, Card};
use super::render::{DOT, READABLE, TEXT_AT, TEXT_PAD, clipped};
use super::strokes::{Arms, Pen, Strokes, Weight};
use super::tree::{self, Branch, verb};
use crate::flow_pick::Waits;
use crate::moonlight;
use crate::sections::wrapped;
use crate::sidebar::{self, SpinnerFrame};
use crate::sweep::cells;

const NODE_WIDTHS: [u16; 3] = [40, 33, READABLE];
const GUTTER_MIN: u16 = 6;
const STUB: u16 = 3;
const LAYERS_SHOWN_MIN: u16 = 3;
const INDENT: u16 = 3;
const TREE_WIDEST: u16 = 60;
const TREE_NARROWEST: u16 = 20;
const OWN_WIDTH: u16 = 46;
const OWN_GAP: u16 = 2;
const OWN_LINES_MAX: usize = 2;
const TITLE_LINES_MAX: usize = 2;
const TITLE_LINES_NARROW: usize = 3;
const REASON_LINES_MAX: usize = 2;

const _: () = assert!(INDENT == STUB, "a branch and a cut line end alike");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Node(usize),
    Own(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub key: NodeKey,
    pub spot: Spot,
    pub group: usize,
    pub column: usize,
    pub rows: Range<usize>,
    pub across: Option<Range<u16>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrow {
    pub row: usize,
    pub x: u16,
    pub lit: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layouts {
    kept: Vec<(Plan, Arc<Layout>)>,
}

impl Layouts {
    fn of(&mut self, plan: Plan) -> Arc<Layout> {
        if let Some((_, layout)) = self.kept.iter().find(|(kept, _)| *kept == plan) {
            return Arc::clone(layout);
        }
        if self.kept.len() == NODE_WIDTHS.len() {
            self.kept.remove(0);
        }
        let layout = Arc::new(Layout::of(&plan));
        self.kept.push((plan, Arc::clone(&layout)));
        layout
    }
}

type Text = Vec<Line<'static>>;

struct Layered {
    node_width: u16,
    texts: Vec<Text>,
    layout: Arc<Layout>,
    gutters: Vec<u16>,
}

fn gutter_width(tracks: usize) -> u16 {
    let wide = u16::try_from(2 * tracks + 4).unwrap_or(u16::MAX);
    wide.max(GUTTER_MIN)
}

impl Layered {
    fn of(board: &Board, node_width: u16, wall: Writer, layouts: &mut Layouts) -> Layered {
        let chart = &board.chart;
        let texts: Vec<Text> = (0..chart.nodes.len())
            .map(|at| wall.node(board, at, node_width, &[]))
            .collect();
        let layout = layouts.of(Plan::of(chart, texts.iter().map(Vec::len).collect()));
        let gutters = layout.tracks.iter().map(|it| gutter_width(*it)).collect();
        Layered {
            node_width,
            texts,
            layout,
            gutters,
        }
    }

    fn width(&self) -> u16 {
        let gutters = self
            .gutters
            .iter()
            .fold(0_u16, |sum, it| sum.saturating_add(*it));
        let layers = u16::try_from(self.gutters.len() + 1).unwrap_or(u16::MAX);
        self.node_width
            .saturating_mul(layers)
            .saturating_add(gutters)
    }

    fn scrolls_in(&self, width: u16) -> bool {
        let widest = self.gutters.iter().max().copied().unwrap_or(GUTTER_MIN);
        let gutters = widest.saturating_mul(LAYERS_SHOWN_MIN - 1);
        let nodes = self.node_width * LAYERS_SHOWN_MIN;
        gutters.saturating_add(nodes + 2 * STUB) <= width
    }

    fn window(&self, first: usize, width: u16) -> Range<usize> {
        let layers = self.gutters.len() + 1;
        let mut taken = self.node_width + if first > 0 { STUB } else { 0 };
        let mut end = first + 1;
        while end < layers {
            let next = taken + self.gutters[end - 1] + self.node_width;
            let stub = if end + 1 < layers { STUB } else { 0 };
            if next + stub > width {
                break;
            }
            taken = next;
            end += 1;
        }
        first..end
    }

    fn revealing(&self, first: usize, layer: Option<usize>, width: u16) -> Range<usize> {
        let layers = self.gutters.len() + 1;
        let mut first = first.min(layers - 1);
        if let Some(layer) = layer {
            first = first.min(layer.saturating_sub(1));
            let last = (layer + 1).min(layers - 1);
            while self.window(first, width).end <= last && first < layer {
                first += 1;
            }
        }
        while first > 0 && self.window(first - 1, width).end == layers {
            first -= 1;
        }
        self.window(first, width)
    }
}

fn chosen(board: &Board, width: u16, writer: Writer, layouts: &mut Layouts) -> Option<Layered> {
    let layers = board.chart.chains.iter().map(|chain| chain.layers).max()?;
    let layers = u16::try_from(layers).unwrap_or(u16::MAX);
    for node_width in NODE_WIDTHS {
        let least = node_width.saturating_mul(layers);
        let least = least.saturating_add(GUTTER_MIN.saturating_mul(layers - 1));
        if least > width {
            continue;
        }
        let layered = Layered::of(board, node_width, writer, layouts);
        if layered.width() <= width {
            return Some(layered);
        }
    }
    let least = LAYERS_SHOWN_MIN * READABLE + (LAYERS_SHOWN_MIN - 1) * GUTTER_MIN + 2 * STUB;
    if least > width || layers <= LAYERS_SHOWN_MIN {
        return None;
    }
    let layered = Layered::of(board, READABLE, writer, layouts);
    layered.scrolls_in(width).then_some(layered)
}

pub struct Asked<'a> {
    pub board: &'a Board,
    pub width: u16,
    pub spinner: SpinnerFrame,
    pub path: Option<&'a Path>,
    pub revealed: Option<usize>,
    pub first: usize,
}

pub struct View {
    pub placed: Vec<Placed>,
    pub texts: Vec<Text>,
    pub rows: usize,
    pub own_heading: Option<usize>,
    pub told: Vec<(usize, Line<'static>)>,
    pub window: Range<usize>,
    pub hidden: [usize; 2],
    shape: Shape,
    lit: Path,
}

enum Shape {
    Bare,
    Layers { layered: Layered, xs: Vec<u16> },
    Tree(Vec<Trunk>),
}

struct Trunk {
    net: Net,
    x: u16,
    from: usize,
    ends: Vec<TrunkEnd>,
}

#[derive(Clone, Copy)]
struct TrunkEnd {
    row: usize,
    edge: Edge,
}

impl View {
    #[must_use]
    pub fn of(asked: &Asked<'_>, layouts: &mut Layouts, told: Vec<Line<'static>>) -> View {
        let board = asked.board;
        let writer = Writer {
            spinner: asked.spinner,
        };
        let mut view = View {
            placed: Vec::new(),
            texts: Vec::new(),
            rows: 0,
            own_heading: None,
            told: Vec::new(),
            window: 0..0,
            hidden: [0; 2],
            shape: Shape::Bare,
            lit: asked.path.cloned().unwrap_or_default(),
        };
        if board.chart.nodes.is_empty() {
            for line in told {
                view.told.push((view.rows, line));
                view.rows += 1;
            }
        } else if let Some(layered) = chosen(board, asked.width, writer, layouts) {
            view.lay_layers(asked, layered);
        } else {
            view.lay_tree(asked, writer);
        }
        view.lay_own(asked, writer);
        assert_eq!(
            view.placed.len(),
            view.texts.len(),
            "each node has its text"
        );
        view
    }

    fn lay_layers(&mut self, asked: &Asked<'_>, mut layered: Layered) {
        let chart = &asked.board.chart;
        self.window = layered.revealing(asked.first, asked.revealed, asked.width);
        let mut xs = Vec::with_capacity(self.window.len());
        let mut x = if self.window.start > 0 { STUB } else { 0 };
        for layer in self.window.clone() {
            xs.push(x);
            x += layered.node_width + layered.gutters.get(layer).copied().unwrap_or(0);
        }
        self.rows = layered.layout.rows;
        let mut texts: Vec<Option<Text>> = layered.texts.drain(..).map(Some).collect();
        for (group, chain) in chart.chains.iter().enumerate() {
            let mut nodes = chain.nodes.clone();
            nodes.sort_by_key(|at| (chart.nodes[*at].layer, layered.layout.tops[*at]));
            for at in nodes {
                let node = &chart.nodes[at];
                let text = texts[at].take().expect("a node is in one chain");
                let top = layered.layout.tops[at];
                let across = node.layer.checked_sub(self.window.start);
                let across = across.and_then(|it| xs.get(it));
                if across.is_none() {
                    self.hidden[usize::from(node.layer >= self.window.end)] += 1;
                }
                self.placed.push(Placed {
                    key: node.key.clone(),
                    spot: Spot::Node(at),
                    group,
                    column: node.layer,
                    rows: top..top + text.len(),
                    across: across.map(|x| *x..*x + layered.node_width),
                });
                self.texts.push(text);
            }
        }
        self.shape = Shape::Layers { layered, xs };
    }

    fn lay_tree(&mut self, asked: &Asked<'_>, writer: Writer) {
        let chart = &asked.board.chart;
        let deepest = usize::from(asked.width.saturating_sub(TREE_NARROWEST) / INDENT);
        let x_of = |depth: usize| {
            INDENT * u16::try_from(depth.min(deepest)).expect("a depth within the width")
        };
        let mut trunks = Vec::new();
        for (group, chain) in chart.chains.iter().enumerate() {
            if group > 0 {
                self.rows += 2;
            }
            let branches = tree::branches(chart, chain);
            let first = self.placed.len();
            for branch in &branches {
                if self.placed.len() > first {
                    self.rows += 1;
                }
                let x = x_of(branch.depth);
                let width = asked.width.saturating_sub(x).min(TREE_WIDEST);
                let undrawn = branch.under.filter(|_| branch.depth > deepest);
                let undrawn = undrawn.map(|it| ("", it.edge)).into_iter();
                let also = branch.also.iter().map(|edge| ("also ", *edge));
                let told: Vec<_> = undrawn.chain(also).collect();
                let text = writer.node(asked.board, branch.node, width, &told);
                self.placed.push(Placed {
                    key: chart.nodes[branch.node].key.clone(),
                    spot: Spot::Node(branch.node),
                    group,
                    column: 0,
                    rows: self.rows..self.rows + text.len(),
                    across: Some(x..x + width),
                });
                self.rows += text.len();
                self.texts.push(text);
            }
            trunks.extend(trunks_of(&branches, &self.placed[first..], deepest));
        }
        self.shape = Shape::Tree(trunks);
    }

    fn lay_own(&mut self, asked: &Asked<'_>, writer: Writer) {
        let board = asked.board;
        if board.chart.own.is_empty() {
            return;
        }
        if self.rows > 0 {
            self.rows += 1;
        }
        self.own_heading = Some(self.rows);
        self.rows += 1;
        let columns = ((asked.width + OWN_GAP) / (OWN_WIDTH + OWN_GAP)).max(1);
        let room = asked.width.saturating_sub(OWN_GAP * (columns - 1));
        let width = (room / columns).min(TREE_WIDEST);
        let group = board.chart.chains.len();
        let mut own = board.chart.own.iter().enumerate().peekable();
        while own.peek().is_some() {
            let mut most = 0;
            for column in 0..columns {
                let Some((index, at)) = own.next() else {
                    break;
                };
                let card = board.card(*at).expect("a listed flow has its card");
                let text = writer.own(card, width);
                let x = column * (width + OWN_GAP);
                most = most.max(text.len());
                self.placed.push(Placed {
                    key: NodeKey::of_card(card).expect("a listed flow has a key"),
                    spot: Spot::Own(index),
                    group,
                    column: usize::from(column),
                    rows: self.rows..self.rows + text.len(),
                    across: Some(x..x + width),
                });
                self.texts.push(text);
            }
            self.rows += most;
        }
    }

    #[must_use]
    pub fn lines(&self, chart: &Chart, rows: Range<usize>) -> (Strokes, Vec<Arrow>) {
        let mut drawing = Drawing {
            strokes: Strokes::within(rows.clone()),
            arrows: Vec::new(),
            rows,
        };
        match &self.shape {
            Shape::Bare => {}
            Shape::Layers { layered, xs } => {
                self.draw_layers(chart, layered, xs, &mut drawing);
            }
            Shape::Tree(trunks) => {
                for trunk in trunks {
                    self.draw_trunk(trunk, &mut drawing);
                }
            }
        }
        (drawing.strokes, drawing.arrows)
    }

    fn goes_on_lit(&self, chart: &Chart, net: Net, layer: usize) -> bool {
        let mut lit = self.lit.edges.iter();
        lit.any(|edge| {
            let of_net = edge.from == net.from && edge.waits == net.waits;
            of_net && chart.nodes[edge.to].layer > layer
        })
    }

    fn draw_layers(&self, chart: &Chart, layered: &Layered, xs: &[u16], drawing: &mut Drawing) {
        let x_of = |layer: usize| {
            let shown = layer.checked_sub(self.window.start)?;
            xs.get(shown).copied()
        };
        for pass in &layered.layout.passes {
            if let Some(x) = x_of(pass.layer) {
                let pen = Pen {
                    net: pass.net,
                    weight: Weight::of(pass.net.waits),
                    lit: self.goes_on_lit(chart, pass.net, pass.layer),
                };
                let columns = x..x + layered.node_width;
                drawing.strokes.across(pass.row, columns, pen);
            }
        }
        for wire in &layered.layout.wires {
            let after = wire.gutter + 1;
            let lit = |leads: Leads| match leads {
                Leads::Into(node) => self.lit.edges.contains(&Edge {
                    from: wire.net.from,
                    to: node,
                    waits: wire.net.waits,
                }),
                Leads::On => self.goes_on_lit(chart, wire.net, after),
            };
            let pen = |lit| Pen {
                net: wire.net,
                weight: Weight::of(wire.net.waits),
                lit,
            };
            match (x_of(wire.gutter), x_of(after)) {
                (None, None) => {}
                (Some(x), None) => {
                    let x = x + layered.node_width;
                    let lit = wire.ends.iter().any(|end| lit(end.leads));
                    drawing.strokes.across(wire.from_row, x..x + STUB, pen(lit));
                }
                (None, Some(x)) => {
                    for end in &wire.ends {
                        let lit = lit(end.leads);
                        drawing.lead(end.row, x - STUB..x, pen(lit), end.leads);
                    }
                }
                (Some(x), Some(into)) => {
                    let x = x + layered.node_width;
                    for end in &wire.ends {
                        let pen = pen(lit(end.leads));
                        drawing.wire(wire, end.row, x..into, pen, end.leads);
                    }
                }
            }
        }
    }

    fn draw_trunk(&self, trunk: &Trunk, drawing: &mut Drawing) {
        let solid = trunk
            .ends
            .iter()
            .filter(|end| end.edge.waits == Waits::ToStart);
        let last_solid = solid.map(|end| end.row).max();
        let weight_into = |row: usize| {
            if last_solid.is_some_and(|last| row <= last) {
                Weight::Solid
            } else {
                Weight::Dashed
            }
        };
        for end in &trunk.ends {
            let pen = Pen {
                net: trunk.net,
                weight: Weight::of(end.edge.waits),
                lit: self.lit.edges.contains(&end.edge),
            };
            for row in trunk.from..end.row {
                let arms = Arms {
                    up: weight_into(row),
                    down: weight_into(row + 1),
                    ..Arms::default()
                };
                drawing.strokes.add(row, trunk.x, pen, arms);
            }
            let arms = Arms {
                up: weight_into(end.row),
                right: pen.weight,
                ..Arms::default()
            };
            drawing.strokes.add(end.row, trunk.x, pen, arms);
            let columns = trunk.x + 1..trunk.x + INDENT;
            drawing.lead(end.row, columns, pen, Leads::Into(end.edge.to));
        }
    }
}

fn trunks_of(branches: &[Branch], placed: &[Placed], deepest: usize) -> Vec<Trunk> {
    let mut trunks: Vec<Option<Trunk>> = branches.iter().map(|_| None).collect();
    for (at, branch) in branches.iter().enumerate() {
        let Some(under) = branch.under.filter(|_| branch.depth <= deepest) else {
            continue;
        };
        let parent = &placed[under.branch];
        let trunk = trunks[under.branch].get_or_insert_with(|| Trunk {
            net: Net {
                from: under.edge.from,
                waits: Waits::ToStart,
            },
            x: parent.across.clone().expect("a tree hides no node").start,
            from: parent.rows.end,
            ends: Vec::new(),
        });
        trunk.ends.push(TrunkEnd {
            row: placed[at].rows.start,
            edge: under.edge,
        });
    }
    trunks.into_iter().flatten().collect()
}

struct Drawing {
    strokes: Strokes,
    arrows: Vec<Arrow>,
    rows: Range<usize>,
}

impl Drawing {
    fn lead(&mut self, row: usize, columns: Range<u16>, pen: Pen, leads: Leads) {
        match leads {
            Leads::On => self.strokes.across(row, columns, pen),
            Leads::Into(_) => {
                let head = columns.end - 1;
                self.strokes.across(row, columns.start..head, pen);
                if self.rows.contains(&row) {
                    self.arrows.push(Arrow {
                        row,
                        x: head,
                        lit: pen.lit,
                    });
                }
            }
        }
    }

    fn wire(&mut self, wire: &Wire, row: usize, columns: Range<u16>, pen: Pen, leads: Leads) {
        let Some(track) = wire.track else {
            assert_eq!(row, wire.from_row, "a straight line stays in its row");
            return self.lead(row, columns, pen, leads);
        };
        let track = u16::try_from(2 * track).expect("a gutter fits its lines");
        let turn = columns.start + 2 + track;
        assert!(turn + 1 < columns.end, "a line turns before its arrow");
        let from = wire.from_row;
        self.strokes.across(from, columns.start..turn, pen);
        let arm = |is_there: bool| if is_there { pen.weight } else { Weight::None };
        let leaves = Arms {
            left: pen.weight,
            up: arm(row < from),
            down: arm(row > from),
            right: arm(row == from),
        };
        self.strokes.add(from, turn, pen, leaves);
        if row != from {
            let enters = Arms {
                right: pen.weight,
                up: arm(row > from),
                down: arm(row < from),
                left: Weight::None,
            };
            self.strokes.add(row, turn, pen, enters);
            self.strokes
                .down(row.min(from) + 1..row.max(from), turn, pen);
        }
        self.lead(row, turn + 1..columns.end, pen, leads);
    }
}

#[derive(Clone, Copy)]
struct Writer {
    spinner: SpinnerFrame,
}

fn mute() -> Style {
    Style::new().fg(moonlight::MUTE)
}

fn stuck() -> Style {
    Style::new().fg(moonlight::YELLOW)
}

impl Writer {
    fn node(self, board: &Board, at: usize, width: u16, told: &[(&str, Edge)]) -> Text {
        let chart = &board.chart;
        let node = &chart.nodes[at];
        let room = usize::from(width.saturating_sub(TEXT_AT + TEXT_PAD)).max(1);
        let mut lines = match &node.held {
            Held::Card(place) => {
                let card = board.card(*place).expect("a drawn flow has its card");
                self.flow(board, node, *place, card, room)
            }
            Held::Pull(pull) => {
                let named = format!("{}{DOT}Pull request", pull.number());
                other(&named, &pull.repository().to_string(), "no flow here", room)
            }
            Held::Unlisted(target) => {
                let on = match &node.key {
                    NodeKey::Flow(on, _) | NodeKey::Named { on, .. } => on.destination(),
                    NodeKey::Pull(_) => None,
                };
                let on = on.map_or_else(String::new, |on| format!(" on {on}"));
                other(target, "not on this board", &format!("a flow{on}"), room)
            }
        };
        let label = |at: usize| chart.nodes[at].label.as_str();
        let told = told.iter().map(|(lead, edge)| {
            let said = format!("{lead}{} {}", verb(edge.waits), label(edge.from));
            (said, mute())
        });
        let circular = chart.circular.iter().filter(|edge| edge.to == at);
        let circular = circular.map(|edge| {
            let said = format!("{} {} in a circle", verb(edge.waits), label(edge.from));
            (said, stuck())
        });
        let held_up = node
            .held_up_by
            .map(|by| (format!("held up by {}", label(by)), stuck()));
        for (said, style) in told.chain(circular).chain(held_up) {
            let parts = clipped(&said, room, REASON_LINES_MAX).into_iter();
            lines.extend(parts.map(|part| Line::styled(part, style)));
        }
        while lines.len() < NODE_ROWS_MIN {
            lines.push(Line::default());
        }
        lines
    }

    fn flow(self, board: &Board, node: &Node, at: At, card: &Card, room: usize) -> Text {
        let hue = hue_of(card);
        let bold = |style: Style| style.add_modifier(Modifier::BOLD);
        let place = match card.number {
            Some(number) => format!("{} {number}", at.column.name()),
            None => at.column.name().to_owned(),
        };
        let label = card.ties.as_ref().and_then(|ties| ties.label.as_ref());
        let placed = if node.holds_up { stuck() } else { mute() };
        let heading = match label {
            Some(label) if cells(label) + cells(DOT) + cells(&place) <= room => Line::from(vec![
                Span::styled(label.clone(), bold(Style::new().fg(hue))),
                Span::styled(format!("{DOT}{place}"), placed),
            ]),
            Some(label) => Line::styled(sidebar::cut(label, room), bold(Style::new().fg(hue))),
            None => Line::styled(place, bold(placed)),
        };
        let mut title = Style::new().fg(moonlight::TEXT);
        if node.holds_up {
            title = bold(title);
        }
        let mut lines = vec![heading];
        let lines_max = if room < usize::from(READABLE - TEXT_AT - TEXT_PAD) {
            TITLE_LINES_NARROW
        } else {
            TITLE_LINES_MAX
        };
        let titled = clipped(&card.title, room, lines_max).into_iter();
        lines.extend(titled.map(|part| Line::styled(part, title)));
        lines.extend(self.meta(board, card, room));
        if node.holds_up {
            let why = card.waits.iter().take(1);
            let why = why.flat_map(|why| clipped(without_page(why), room, REASON_LINES_MAX));
            lines.extend(why.map(|part| Line::styled(part, stuck())));
        }
        lines
    }

    fn meta(self, board: &Board, card: &Card, room: usize) -> Text {
        let kept = [&card.project, &card.machine].into_iter().flatten();
        let kept: Vec<&str> = kept.map(String::as_str).collect();
        let kept = kept.join(DOT);
        let hue = Style::new().fg(hue_of(card));
        let glyph = if card.spins {
            self.spinner.glyph()
        } else {
            card.glyph
        };
        let doing = card.doing.as_ref().map(|doing| format!("{glyph} {doing}"));
        let age = card.since.filter(|_| doing.is_some());
        let age = age.map(|since| format!("{DOT}{}", sidebar::age(since, board.wall)));
        let age = age.unwrap_or_default();
        let Some(doing) = doing else {
            let parts = clipped(&kept, room, TITLE_LINES_MAX).into_iter();
            return parts.map(|part| Line::styled(part, mute())).collect();
        };
        let whole = cells(&kept) + cells(DOT) + cells(&doing) + cells(&age);
        if whole <= room && !kept.is_empty() {
            return vec![Line::from(vec![
                Span::styled(format!("{kept}{DOT}"), mute()),
                Span::styled(doing, hue),
                Span::styled(age, mute()),
            ])];
        }
        let parts = clipped(&kept, room, TITLE_LINES_MAX).into_iter();
        let mut lines: Text = parts
            .filter(|part| !part.is_empty())
            .map(|part| Line::styled(part, mute()))
            .collect();
        let parts = clipped(&doing, room, REASON_LINES_MAX);
        let is_one = parts.len() == 1;
        lines.extend(parts.into_iter().map(|part| Line::styled(part, hue)));
        if is_one && cells(&doing) + cells(&age) <= room {
            let last = lines.last_mut().expect("it says what it is doing");
            *last = Line::from(vec![Span::styled(doing, hue), Span::styled(age, mute())]);
        }
        lines
    }

    fn own(self, card: &Card, width: u16) -> Text {
        let glyph = if card.spins {
            self.spinner.glyph()
        } else {
            card.glyph
        };
        let hue = Style::new().fg(hue_of(card));
        let room = usize::from(width)
            .saturating_sub(2 + cells(glyph) + 1)
            .max(1);
        let mut text = Style::new().fg(moonlight::TEXT);
        if card.holds_up {
            text = text.add_modifier(Modifier::BOLD);
        }
        let project = card.project.as_deref().unwrap_or_default();
        let parts = clipped(&card.title, room, OWN_LINES_MAX);
        let count = parts.len();
        let mut lines: Text = parts
            .into_iter()
            .enumerate()
            .map(|(at, part)| {
                let lead = if at == 0 { glyph } else { " " };
                Line::from(vec![
                    Span::styled(format!("{lead} "), hue),
                    Span::styled(part, text),
                ])
            })
            .collect();
        let last = lines.last_mut().expect("a title has a line");
        let named = format!("{DOT}{project}");
        if last.width() + cells(&named) <= room + cells(glyph) + 1 {
            last.push_span(Span::styled(named, mute()));
        } else if count < OWN_LINES_MAX {
            let lead = " ".repeat(cells(glyph) + 1);
            let project = sidebar::cut(project, room);
            lines.push(Line::styled(format!("{lead}{project}"), mute()));
        }
        lines
    }
}

fn without_page(why: &str) -> &str {
    match why.rsplit_once(DOT) {
        Some((why, page)) if PullPage::parse(page).is_ok() => why,
        Some(_) | None => why,
    }
}

fn hue_of(card: &Card) -> ratatui::style::Color {
    if card.attention == Attention::NeedsYou && !card.holds_up {
        moonlight::MUTE
    } else {
        moonlight::hue(card.hue)
    }
}

fn other(named: &str, title: &str, meta: &str, room: usize) -> Text {
    let bold = mute().add_modifier(Modifier::BOLD);
    let text = Style::new().fg(moonlight::TEXT);
    let mut lines = vec![Line::styled(sidebar::cut(named, room), bold)];
    let titled = clipped(title, room, TITLE_LINES_MAX).into_iter();
    lines.extend(titled.map(|part| Line::styled(part, text)));
    lines.push(Line::styled(sidebar::cut(meta, room), mute()));
    lines
}

#[must_use]
pub fn bar_of(board: &Board, node: &Node) -> ratatui::style::Color {
    if node.holds_up || node.held_up_by.is_some() {
        return moonlight::YELLOW;
    }
    match &node.held {
        Held::Card(at) => board.card(*at).map_or(moonlight::MUTE, hue_of),
        Held::Pull(_) | Held::Unlisted(_) => moonlight::MUTE,
    }
}

#[must_use]
pub fn told_lines(said: &[(String, Style)], width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width).max(1);
    said.iter()
        .flat_map(|(said, style)| {
            let parts = wrapped(said, width).into_iter();
            parts.map(|part| Line::styled(part, *style))
        })
        .collect()
}

#[must_use]
pub fn legend(width: u16) -> Option<Line<'static>> {
    let drawn = |weight: Weight, count: usize| {
        let across = Arms {
            left: weight,
            right: weight,
            ..Arms::default()
        };
        format!("{}▶ ", across.glyph().repeat(count))
    };
    let [start, land] = [Waits::ToStart, Waits::ToLand].map(verb);
    let told = |count: usize, start: &str, apart: usize| {
        Line::styled(
            format!(
                "{}{start}{}{}{land}",
                drawn(Weight::Solid, count),
                " ".repeat(apart),
                drawn(Weight::Dashed, count),
            ),
            mute(),
        )
    };
    let shorter = start.split(' ').next().unwrap_or(start);
    let mut kinds = [told(2, start, 4), told(1, shorter, 2)].into_iter();
    kinds.find(|line| line.width() <= usize::from(width))
}

const _: () = assert!(READABLE >= TREE_NARROWEST && TREE_NARROWEST > TEXT_AT + TEXT_PAD);

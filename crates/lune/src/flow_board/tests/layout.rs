use std::collections::{BTreeMap, BTreeSet};

use super::super::chart::Edge;
use super::super::layout::{Layout, Leads, NODE_ROWS_MIN, Net, Plan};
use crate::flow_pick::Waits;

const HEIGHT: usize = 4;

fn start(from: usize, to: usize) -> Edge {
    Edge {
        from,
        to,
        waits: Waits::ToStart,
    }
}

fn land(from: usize, to: usize) -> Edge {
    Edge {
        waits: Waits::ToLand,
        ..start(from, to)
    }
}

fn plan(count: usize, edges: &[Edge]) -> Plan {
    let mut layers = vec![0; count];
    for _ in 0..count {
        for edge in edges {
            layers[edge.to] = layers[edge.to].max(layers[edge.from] + 1);
        }
    }
    for at in (0..count).filter(|at| edges.iter().all(|edge| edge.to != *at)) {
        let waiting = edges.iter().filter(|edge| edge.from == at);
        let nearest = waiting.map(|edge| layers[edge.to]).min();
        layers[at] = nearest.map_or(0, |nearest| nearest - 1);
    }
    let mut chain_of: Vec<usize> = (0..count).collect();
    for _ in 0..count {
        for edge in edges {
            let least = chain_of[edge.from].min(chain_of[edge.to]);
            chain_of[edge.from] = least;
            chain_of[edge.to] = least;
        }
    }
    let mut chains: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (at, chain) in chain_of.into_iter().enumerate() {
        chains.entry(chain).or_default().push(at);
    }
    let mut edges = edges.to_vec();
    edges.sort_unstable();
    edges.dedup();
    Plan {
        heights: (0..count).map(|at| HEIGHT + at % 3).collect(),
        layers,
        edges,
        chains: chains.into_values().collect(),
    }
}

#[derive(Default)]
struct Cell {
    across: BTreeSet<Net>,
    down: BTreeSet<Net>,
}

fn assert_sound(plan: &Plan, layout: &Layout) {
    let rows_of = |at: usize| layout.tops[at]..layout.tops[at] + plan.heights[at];
    let count = plan.heights.len();
    for at in 0..count {
        assert!(rows_of(at).end <= layout.rows, "node {at} is in the chart");
        for other in (0..at).filter(|other| plan.layers[*other] == plan.layers[at]) {
            let (own, other) = (rows_of(at), rows_of(other));
            let apart = own.end < other.start || other.end < own.start;
            assert!(
                apart,
                "a blank row between {own:?} and {other:?}: {layout:?}"
            );
        }
        for pass in &layout.passes {
            let through = pass.layer == plan.layers[at] && rows_of(at).contains(&pass.row);
            assert!(!through, "{pass:?} runs through node {at}: {layout:?}");
        }
    }
    let mut cells: BTreeMap<(usize, usize, usize), Cell> = BTreeMap::new();
    for wire in &layout.wires {
        let columns = 2 * layout.tracks[wire.gutter] + 1;
        let turns = wire.track.map(|track| 2 * track + 1);
        assert_eq!(turns.is_none(), wire.span().len() == 1, "{wire:?}");
        assert!(turns.is_none_or(|turns| turns < columns), "{wire:?}");
        let mut across = |row: usize, columns: std::ops::Range<usize>| {
            for x in columns {
                let cell = cells.entry((wire.gutter, row, x)).or_default();
                cell.across.insert(wire.net);
            }
        };
        across(wire.from_row, 0..turns.map_or(columns, |turns| turns + 1));
        for end in &wire.ends {
            across(end.row, turns.unwrap_or(0)..columns);
        }
        if let Some(turns) = turns {
            for row in wire.span() {
                let cell = cells.entry((wire.gutter, row, turns)).or_default();
                cell.down.insert(wire.net);
            }
        }
    }
    for (at, cell) in &cells {
        assert!(cell.across.len() <= 1, "{at:?} {:?}", cell.across);
        assert!(cell.down.len() <= 1, "{at:?} {:?}", cell.down);
    }
    let mut led = Vec::new();
    for net in plan.edges.iter().map(|edge| Net {
        from: edge.from,
        waits: edge.waits,
    }) {
        let first = plan.layers[net.from];
        let mut row = None;
        for gutter in first..layout.tracks.len() {
            let of_net = |it: &&super::super::layout::Wire| it.net == net && it.gutter == gutter;
            let Some(wire) = layout.wires.iter().find(of_net) else {
                break;
            };
            match row {
                None => assert!(rows_of(net.from).contains(&wire.from_row), "{wire:?}"),
                Some(row) => assert_eq!(row, wire.from_row, "{wire:?} goes on in its row"),
            }
            row = None;
            for end in &wire.ends {
                match end.leads {
                    Leads::Into(node) => {
                        assert_eq!(plan.layers[node], gutter + 1);
                        assert!(rows_of(node).contains(&end.row), "{wire:?} enters {node}");
                        led.push(Edge {
                            from: net.from,
                            to: node,
                            waits: net.waits,
                        });
                    }
                    Leads::On => {
                        let passes = |it: &&super::super::layout::Pass| {
                            it.net == net && it.layer == gutter + 1
                        };
                        let pass = layout.passes.iter().find(passes).expect("a pass");
                        assert_eq!(pass.row, end.row);
                        row = Some(end.row);
                    }
                }
            }
            if row.is_none() {
                break;
            }
        }
    }
    led.sort_unstable();
    led.dedup();
    assert_eq!(
        led, plan.edges,
        "each line leads from what goes first to what waits"
    );
}

fn laid(plan: &Plan) -> Layout {
    let layout = Layout::of(plan);
    assert_sound(plan, &layout);
    assert_eq!(
        layout,
        Layout::of(plan),
        "the same chart is laid the same way"
    );
    layout
}

#[test]
fn a_chain_is_a_straight_line() {
    let layout = laid(&plan(4, &[start(0, 1), land(1, 2), start(2, 3)]));
    assert_eq!(layout.tops, [0; 4]);
    assert_eq!(layout.tracks, [0; 3]);
    assert!(layout.wires.iter().all(|wire| wire.track.is_none()));
    assert_eq!(layout.passes, []);
}

#[test]
fn a_fan_out_shares_one_line_that_branches() {
    let layout = laid(&plan(4, &[start(0, 1), start(0, 2), start(0, 3)]));
    assert_eq!(layout.wires.len(), 1);
    assert_eq!(layout.wires[0].ends.len(), 3);
    assert_eq!(layout.tracks, [1]);
    assert_eq!(layout.tops[0], layout.tops[1], "the first one is beside it");
    assert!(layout.tops[1] < layout.tops[2] && layout.tops[2] < layout.tops[3]);
}

#[test]
fn a_fan_out_of_both_kinds_draws_a_line_of_each() {
    let layout = laid(&plan(3, &[start(0, 1), land(0, 2)]));
    let nets: BTreeSet<Net> = layout.wires.iter().map(|wire| wire.net).collect();
    assert_eq!(nets.len(), 2);
    let rows: BTreeSet<usize> = layout.wires.iter().map(|wire| wire.from_row).collect();
    assert_eq!(rows.len(), 2, "each kind leaves in a row of its own");
}

#[test]
fn a_flow_with_two_targets_has_a_line_into_each_of_two_rows() {
    let layout = laid(&plan(3, &[start(0, 2), land(1, 2)]));
    let into: BTreeSet<usize> = layout
        .wires
        .iter()
        .flat_map(|wire| &wire.ends)
        .map(|end| end.row)
        .collect();
    assert_eq!(into.len(), 2);
}

#[test]
fn a_flow_that_starts_and_lands_after_the_same_one_has_two_lines() {
    let layout = laid(&plan(2, &[start(0, 1), land(0, 1)]));
    assert_eq!(layout.wires.len(), 2);
    assert_eq!(layout.tops, [0, 0]);
    assert_eq!(layout.tracks, [0], "both are straight");
}

#[test]
fn a_line_that_skips_a_layer_passes_beside_the_node_in_it() {
    let layout = laid(&plan(3, &[start(0, 1), start(1, 2), land(0, 2)]));
    assert_eq!(layout.passes.len(), 1);
    assert_eq!(layout.passes[0].layer, 1);
}

#[test]
fn lines_cross_only_where_they_must() {
    let crossed = plan(4, &[start(0, 3), start(1, 2)]);
    let layout = laid(&crossed);
    assert_eq!(
        layout.tracks,
        [0],
        "two chains are drawn one below the other"
    );
    let joined = [
        start(0, 4),
        start(0, 5),
        start(1, 3),
        start(1, 6),
        land(2, 3),
        land(2, 4),
    ];
    let layout = laid(&plan(7, &joined));
    let mut crossings = 0;
    for (at, wire) in layout.wires.iter().enumerate() {
        for other in &layout.wires[at + 1..] {
            let (Some(own), Some(beside)) = (wire.track, other.track) else {
                continue;
            };
            let (left, right) = if own < beside {
                (wire, other)
            } else {
                (other, wire)
            };
            crossings += left.crossings_before(right);
        }
    }
    assert!(crossings <= 2, "{crossings} crossings in {layout:?}");
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, most: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(most).unwrap()).unwrap()
    }
}

fn thrown(dice: &mut Dice, count: usize) -> Vec<Edge> {
    let mut edges = Vec::new();
    for to in 1..count {
        for waits in [Waits::ToStart, Waits::ToLand] {
            if dice.below(5) < 3 {
                let from = to - 1 - dice.below(to.min(9));
                edges.push(Edge { from, to, waits });
            }
        }
    }
    edges
}

#[test]
fn no_line_runs_through_a_node_or_along_another_line() {
    let mut dice = Dice(1648);
    for count in 2..60 {
        for _ in 0..8 {
            let edges = thrown(&mut dice, count);
            laid(&plan(count, &edges));
        }
    }
}

#[test]
fn a_node_takes_the_two_lines_a_flow_can_have() {
    const { assert!(NODE_ROWS_MIN >= 3) };
}

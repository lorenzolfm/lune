use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::chart::{Chart, Edge};
use crate::flow_pick::Waits;

pub const NODE_ROWS_MIN: usize = 3;
const CHAIN_GAP: usize = 2;
const SWEEPS_MAX: usize = 12;
const SWAPS_MAX: usize = 32;
const CENTRE_SCALE: usize = 2520;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub heights: Vec<usize>,
    pub layers: Vec<usize>,
    pub edges: Vec<Edge>,
    pub chains: Vec<Vec<usize>>,
}

impl Plan {
    #[must_use]
    pub fn of(chart: &Chart, heights: Vec<usize>) -> Plan {
        assert_eq!(chart.nodes.len(), heights.len(), "each node has a height");
        assert!(heights.iter().all(|rows| *rows >= NODE_ROWS_MIN));
        Plan {
            heights,
            layers: chart.nodes.iter().map(|node| node.layer).collect(),
            edges: chart.edges.clone(),
            chains: chart.chains.iter().map(|it| it.nodes.clone()).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Net {
    pub from: usize,
    pub waits: Waits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leads {
    Into(usize),
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct End {
    pub row: usize,
    pub leads: Leads,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wire {
    pub net: Net,
    pub gutter: usize,
    pub from_row: usize,
    pub track: Option<usize>,
    pub ends: Vec<End>,
}

impl Wire {
    #[must_use]
    pub fn span(&self) -> Range<usize> {
        let rows = self.ends.iter().map(|end| end.row);
        let (first, last) = rows.fold((self.from_row, self.from_row), |(first, last), row| {
            (first.min(row), last.max(row))
        });
        first..last + 1
    }

    fn ends_in(&self, rows: &Range<usize>) -> usize {
        self.ends
            .iter()
            .filter(|end| rows.contains(&end.row))
            .count()
    }

    #[must_use]
    pub fn crossings_before(&self, other: &Wire) -> usize {
        usize::from(self.span().contains(&other.from_row)) + self.ends_in(&other.span())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    pub net: Net,
    pub layer: usize,
    pub row: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub tops: Vec<usize>,
    pub wires: Vec<Wire>,
    pub passes: Vec<Pass>,
    pub tracks: Vec<usize>,
    pub rows: usize,
}

impl Layout {
    #[must_use]
    pub fn of(plan: &Plan) -> Layout {
        let layers = plan.layers.iter().max().map_or(0, |last| last + 1);
        let mut layout = Layout {
            tops: vec![0; plan.heights.len()],
            tracks: vec![0; layers.saturating_sub(1)],
            ..Layout::default()
        };
        for (at, nodes) in plan.chains.iter().enumerate() {
            if at > 0 {
                layout.rows += CHAIN_GAP;
            }
            let first = layout.rows;
            layout.rows = Woven::of(plan, nodes).lay(first, &mut layout);
        }
        layout
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Thread {
    Node(usize),
    Pass(Net),
}

#[derive(Clone, Copy, Debug)]
struct Link {
    from: usize,
    to: usize,
    net: Net,
}

struct Woven {
    threads: Vec<Thread>,
    heights: Vec<usize>,
    order: Vec<Vec<usize>>,
    links: Vec<Vec<Link>>,
    exits: Vec<Vec<Net>>,
    entries: Vec<Vec<(Net, usize)>>,
    tops: Vec<usize>,
}

impl Woven {
    fn of(plan: &Plan, nodes: &[usize]) -> Woven {
        let layers = nodes.iter().map(|at| plan.layers[*at]).max();
        let layers = layers.map_or(0, |last| last + 1);
        let mut threads: Vec<Thread> = nodes.iter().map(|at| Thread::Node(*at)).collect();
        let mut heights: Vec<usize> = nodes.iter().map(|at| plan.heights[*at]).collect();
        let index: BTreeMap<usize, usize> = nodes
            .iter()
            .enumerate()
            .map(|(at, node)| (*node, at))
            .collect();
        let mut nets: BTreeMap<Net, BTreeSet<usize>> = BTreeMap::new();
        for edge in plan
            .edges
            .iter()
            .filter(|edge| index.contains_key(&edge.from))
        {
            let net = Net {
                from: edge.from,
                waits: edge.waits,
            };
            nets.entry(net).or_default().insert(edge.to);
        }
        let mut links: Vec<Vec<Link>> = vec![Vec::new(); layers.saturating_sub(1)];
        for (net, waiting) in &nets {
            let mut from = index[&net.from];
            let last = waiting.iter().map(|to| plan.layers[*to]).max();
            let last = last.expect("a net leads somewhere");
            let gutters = links.iter_mut().enumerate().take(last);
            for (gutter, links) in gutters.skip(plan.layers[net.from]) {
                let ends = waiting.iter().filter(|to| plan.layers[**to] == gutter + 1);
                let ends = ends.map(|to| Link {
                    from,
                    to: index[to],
                    net: *net,
                });
                links.extend(ends);
                if gutter + 1 < last {
                    let on = threads.len();
                    threads.push(Thread::Pass(*net));
                    heights.push(1);
                    links.push(Link {
                        from,
                        to: on,
                        net: *net,
                    });
                    from = on;
                }
            }
        }
        let count = threads.len();
        let mut woven = Woven {
            order: first_order(plan, nodes, &links, count),
            tops: vec![0; count],
            exits: vec![Vec::new(); count],
            entries: vec![Vec::new(); count],
            threads,
            heights,
            links,
        };
        woven.uncross();
        woven.ports();
        woven
    }

    fn places(&self) -> Vec<usize> {
        let mut places = vec![0; self.threads.len()];
        for layer in &self.order {
            for (place, thread) in layer.iter().enumerate() {
                places[*thread] = place;
            }
        }
        places
    }

    fn crossings(&self) -> usize {
        let places = self.places();
        let gutters = self.links.iter().map(|links| {
            let mut ends: Vec<(usize, usize)> = links
                .iter()
                .map(|link| (places[link.from], places[link.to]))
                .collect();
            ends.sort_unstable();
            inversions(&ends)
        });
        gutters.sum()
    }

    fn uncross(&mut self) {
        let mut fewest = self.crossings();
        let mut best = self.order.clone();
        for sweep in 0..SWEEPS_MAX {
            if fewest == 0 {
                break;
            }
            let layers = self.order.len();
            if sweep % 2 == 0 {
                for layer in 1..layers {
                    self.centre(layer, layer - 1, |link| (link.to, link.from));
                }
            } else {
                for layer in (0..layers - 1).rev() {
                    self.centre(layer, layer, |link| (link.from, link.to));
                }
            }
            let crossings = self.crossings();
            if crossings < fewest {
                fewest = crossings;
                best.clone_from(&self.order);
            }
        }
        self.order = best;
    }

    fn centre(&mut self, layer: usize, gutter: usize, ends: impl Fn(&Link) -> (usize, usize)) {
        let places = self.places();
        let mut sums: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
        for link in &self.links[gutter] {
            let (own, other) = ends(link);
            let (sum, count) = sums.entry(own).or_default();
            *sum += places[other];
            *count += 1;
        }
        self.order[layer].sort_by_key(|thread| match sums.get(thread) {
            Some((sum, count)) => sum * CENTRE_SCALE / count,
            None => places[*thread] * CENTRE_SCALE,
        });
    }

    fn ports(&mut self) {
        let places = self.places();
        for links in &self.links {
            let mut highest: BTreeMap<(usize, Net), usize> = BTreeMap::new();
            for link in links {
                let place = places[link.to];
                let kept = highest.entry((link.from, link.net)).or_insert(place);
                *kept = place.min(*kept);
            }
            let mut leaving: Vec<(usize, usize, Net)> = highest
                .into_iter()
                .map(|((from, net), place)| (from, place, net))
                .collect();
            leaving.sort_unstable();
            for (from, _, net) in leaving {
                self.exits[from].push(net);
            }
            for link in links {
                self.entries[link.to].push((link.net, link.from));
            }
        }
        for entries in &mut self.entries {
            entries.sort_by_key(|(net, from)| {
                let exit = self.exits[*from].iter().position(|it| it == net);
                (places[*from], exit)
            });
        }
    }

    fn port(&self, thread: usize, place: usize) -> usize {
        match self.threads[thread] {
            Thread::Node(_) => {
                assert!(place + 1 < NODE_ROWS_MIN, "a node has two ports at most");
                1 + place
            }
            Thread::Pass(_) => {
                assert_eq!(place, 0, "a line goes on in one row");
                0
            }
        }
    }

    fn exit_row(&self, thread: usize, net: Net) -> usize {
        let place = self.exits[thread].iter().position(|it| *it == net);
        let place = place.expect("a line leaves what it starts from");
        self.tops[thread] + self.port(thread, place)
    }

    fn entry_row(&self, thread: usize, net: Net) -> usize {
        let place = self.entries[thread].iter().position(|(it, _)| *it == net);
        let place = place.expect("a line enters what it leads to");
        self.tops[thread] + self.port(thread, place)
    }

    fn space(&self, above: usize, below: usize) -> usize {
        let is_pass = |thread: usize| matches!(self.threads[thread], Thread::Pass(_));
        usize::from(!(is_pass(above) && is_pass(below)))
    }

    fn wanted(&self, thread: usize) -> usize {
        let Some((net, from)) = self.entries[thread].first() else {
            return 0;
        };
        let row = self.exit_row(*from, *net);
        row.saturating_sub(self.port(thread, 0))
    }

    fn settle_down(&mut self, layer: usize, taken: &BTreeMap<usize, Net>) {
        let mut above: Option<usize> = None;
        for thread in self.order[layer].clone() {
            let floor = above.map_or(0, |above| {
                self.tops[above] + self.heights[above] + self.space(above, thread)
            });
            let mut top = self.tops[thread].max(floor).max(self.wanted(thread));
            let is_taken = |top: usize| {
                let mut entries = self.entries[thread].iter().enumerate();
                entries.any(|(place, (net, _))| {
                    let held = taken.get(&(top + self.port(thread, place)));
                    held.is_some_and(|held| held != net)
                })
            };
            while is_taken(top) {
                top += 1;
            }
            self.tops[thread] = top;
            above = Some(thread);
        }
    }

    fn settle_beside(&mut self, layer: usize) {
        let mut below: Option<usize> = None;
        for thread in self.order[layer].clone().into_iter().rev() {
            let wanted = self.exits[thread].first().and_then(|net| {
                let links = self.links[layer].iter();
                let ends = links.filter(|link| link.from == thread && link.net == *net);
                let highest = ends.map(|link| self.entry_row(link.to, *net)).min()?;
                Some(highest.saturating_sub(self.port(thread, 0)))
            });
            let room = below.map(|below| {
                let taken = self.heights[thread] + self.space(thread, below);
                self.tops[below].saturating_sub(taken)
            });
            if let Some(wanted) = wanted {
                let top = room.map_or(wanted, |room| wanted.min(room));
                self.tops[thread] = self.tops[thread].max(top);
            }
            below = Some(thread);
        }
    }

    fn taken_beside(&self, layer: usize) -> BTreeMap<usize, Net> {
        let Some(before) = layer.checked_sub(1) else {
            return BTreeMap::new();
        };
        let mut taken = BTreeMap::new();
        for thread in &self.order[before] {
            for net in &self.exits[*thread] {
                let other = taken.insert(self.exit_row(*thread, *net), *net);
                assert_eq!(other, None, "each line leaves in a row of its own");
            }
        }
        taken
    }

    fn settle(&mut self) {
        let layers = self.order.len();
        for layer in 0..layers {
            self.settle_down(layer, &BTreeMap::new());
        }
        for layer in (0..layers.saturating_sub(1)).rev() {
            self.settle_beside(layer);
        }
        for layer in 0..layers {
            let taken = self.taken_beside(layer);
            self.settle_down(layer, &taken);
        }
        let first = self.tops.iter().min().copied().unwrap_or(0);
        for top in &mut self.tops {
            *top -= first;
        }
    }

    fn wires(&self, gutter: usize) -> Vec<Wire> {
        let mut wires: BTreeMap<(usize, Net), Wire> = BTreeMap::new();
        for link in &self.links[gutter] {
            let wire = wires.entry((link.from, link.net)).or_insert_with(|| Wire {
                net: link.net,
                gutter,
                from_row: self.exit_row(link.from, link.net),
                track: None,
                ends: Vec::new(),
            });
            wire.ends.push(End {
                row: self.entry_row(link.to, link.net),
                leads: match self.threads[link.to] {
                    Thread::Node(node) => Leads::Into(node),
                    Thread::Pass(_) => Leads::On,
                },
            });
        }
        let mut wires: Vec<Wire> = wires.into_values().collect();
        wires.sort_by_key(|wire| wire.from_row);
        wires
    }

    fn lay(mut self, first: usize, layout: &mut Layout) -> usize {
        self.settle();
        for gutter in 0..self.links.len() {
            let (straight, mut bent): (Vec<Wire>, Vec<Wire>) = self
                .wires(gutter)
                .into_iter()
                .partition(|wire| wire.span().len() == 1);
            let tracks = give_tracks(&mut bent);
            layout.tracks[gutter] = layout.tracks[gutter].max(tracks);
            for mut wire in straight.into_iter().chain(bent) {
                wire.from_row += first;
                for end in &mut wire.ends {
                    end.row += first;
                }
                layout.wires.push(wire);
            }
        }
        let mut rows = 0;
        for (layer, threads) in self.order.iter().enumerate() {
            for &thread in threads {
                let top = self.tops[thread];
                rows = rows.max(top + self.heights[thread]);
                match self.threads[thread] {
                    Thread::Node(node) => layout.tops[node] = first + top,
                    Thread::Pass(net) => layout.passes.push(Pass {
                        net,
                        layer,
                        row: first + top,
                    }),
                }
            }
        }
        first + rows
    }
}

fn first_order(plan: &Plan, nodes: &[usize], links: &[Vec<Link>], count: usize) -> Vec<Vec<usize>> {
    let layers = links.len() + 1;
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut layer_of = vec![0; count];
    let mut is_first = vec![true; count];
    for (at, node) in nodes.iter().enumerate() {
        layer_of[at] = plan.layers[*node];
    }
    for (gutter, links) in links.iter().enumerate() {
        for link in links {
            after[link.from].push(link.to);
            layer_of[link.to] = gutter + 1;
            is_first[link.to] = false;
        }
    }
    let mut order: Vec<Vec<usize>> = vec![Vec::new(); layers];
    let mut is_placed = vec![false; count];
    let firsts = is_first.iter().take(nodes.len()).enumerate();
    for (start, _) in firsts.filter(|(_, is_first)| **is_first) {
        let mut left = vec![start];
        while let Some(thread) = left.pop() {
            if std::mem::replace(&mut is_placed[thread], true) {
                continue;
            }
            order[layer_of[thread]].push(thread);
            left.extend(after[thread].iter().rev().copied());
        }
    }
    let placed: usize = order.iter().map(Vec::len).sum();
    assert_eq!(placed, count, "each thread has its place in a layer");
    order
}

fn inversions(ends: &[(usize, usize)]) -> usize {
    let most = ends.iter().map(|(_, to)| *to).max().unwrap_or(0);
    let mut counts = vec![0_usize; most + 2];
    let mut crossed = 0;
    let mut start = 0;
    while start < ends.len() {
        let same = ends[start..].partition_point(|(from, _)| *from == ends[start].0);
        let own = &ends[start..start + same];
        for (_, to) in own {
            let mut at = to + 1;
            let mut below = 0;
            while at > 0 {
                below += counts[at];
                at &= at - 1;
            }
            crossed += start - below;
        }
        for (_, to) in own {
            let mut at = to + 1;
            while at < counts.len() {
                counts[at] += 1;
                at += at.isolate_lowest_one();
            }
        }
        start += same;
    }
    crossed
}

fn give_tracks(wires: &mut [Wire]) -> usize {
    for _ in 0..SWAPS_MAX {
        let mut swapped = false;
        for at in 1..wires.len() {
            let (above, below) = (&wires[at - 1], &wires[at]);
            if below.crossings_before(above) < above.crossings_before(below) {
                wires.swap(at - 1, at);
                swapped = true;
            }
        }
        if !swapped {
            break;
        }
    }
    let mut tracks = 0;
    for at in 0..wires.len() {
        let span = wires[at].span();
        let beside = wires[..at].iter().filter(|other| {
            let other = other.span();
            other.start < span.end && span.start < other.end
        });
        let track = beside.filter_map(|other| other.track).max();
        let track = track.map_or(0, |track| track + 1);
        wires[at].track = Some(track);
        tracks = tracks.max(track + 1);
    }
    tracks
}

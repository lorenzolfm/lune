use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use lune_domain::flows::DependencySummary;
use lune_domain::projects::WorktreeId;
use lune_protocol::github::PullPage;

use super::model::{At, Card, CardKey, Column, Lands, landed_key};
use crate::flow_pick::Waits;
use crate::machines::Machine;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NodeKey {
    Flow(Machine, WorktreeId),
    Pull(String),
    Named {
        on: Machine,
        project: String,
        target: String,
    },
}

impl NodeKey {
    #[must_use]
    pub fn of_card(card: &Card) -> Option<NodeKey> {
        match &card.key {
            CardKey::Flow(on, worktree) => Some(NodeKey::Flow(on.clone(), *worktree)),
            CardKey::Order(..) | CardKey::Landed(_) => None,
        }
    }

    #[must_use]
    pub fn of_pull(pull: &PullPage) -> NodeKey {
        NodeKey::Pull(landed_key(pull))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Held {
    Card(At),
    Pull(PullPage),
    Unlisted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub key: NodeKey,
    pub held: Held,
    pub label: String,
    pub layer: usize,
    pub holds_up: bool,
    pub held_up_by: Option<usize>,
}

impl Node {
    fn of(key: NodeKey, held: Held, label: String) -> Node {
        Node {
            key,
            held,
            label,
            layer: 0,
            holds_up: false,
            held_up_by: None,
        }
    }

    fn of_flow(key: NodeKey, at: At, card: &Card) -> Node {
        Node {
            holds_up: card.holds_up,
            ..Node::of(key, Held::Card(at), card.called().to_owned())
        }
    }

    fn of_pull(pull: &PullPage) -> Node {
        let held = Held::Pull(pull.clone());
        Node::of(NodeKey::of_pull(pull), held, pull.number().to_string())
    }

    fn unlisted(key: NodeKey, target: &str) -> Node {
        Node::of(key, Held::Unlisted(target.to_owned()), target.to_owned())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub waits: Waits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    pub nodes: Vec<usize>,
    pub layers: usize,
    pub holds_up: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chart {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub circular: Vec<Edge>,
    pub chains: Vec<Chain>,
    pub own: Vec<At>,
    into: Vec<Vec<Edge>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Path {
    pub nodes: BTreeSet<usize>,
    pub edges: BTreeSet<Edge>,
}

fn first_of(chain_of: &mut [usize], mut at: usize) -> usize {
    while chain_of[at] != at {
        chain_of[at] = chain_of[chain_of[at]];
        at = chain_of[at];
    }
    at
}

fn reached(from: usize, next: impl Fn(usize) -> Vec<usize>) -> BTreeSet<usize> {
    let mut seen = BTreeSet::from([from]);
    let mut left = vec![from];
    while let Some(at) = left.pop() {
        for to in next(at) {
            if seen.insert(to) {
                left.push(to);
            }
        }
    }
    seen
}

struct Resolved<'a> {
    cards: BTreeMap<NodeKey, (At, &'a Card)>,
    landed_by: BTreeMap<String, NodeKey>,
}

impl<'a> Resolved<'a> {
    fn of(places: &[(At, &'a Card)]) -> Resolved<'a> {
        let mut resolved = Resolved {
            cards: BTreeMap::new(),
            landed_by: BTreeMap::new(),
        };
        for (at, card) in places {
            let (Some(key), Some(ties)) = (NodeKey::of_card(card), &card.ties) else {
                continue;
            };
            for after in [&ties.start_after, &ties.land_after].into_iter().flatten() {
                if let (Some(worktree), Some(pull)) = (after.worktree, &after.pull) {
                    let awaited = NodeKey::Flow(card.on.clone(), worktree);
                    resolved.landed_by.insert(landed_key(pull), awaited);
                }
            }
            resolved.cards.insert(key, (*at, card));
        }
        for lands in [Lands::ByItself, Lands::ByHand] {
            for (key, (_, card)) in &resolved.cards {
                let ties = card.ties.as_ref();
                let ties = ties.filter(|ties| ties.land.lands() == Some(lands));
                if let Some(pull) = ties.and_then(|ties| ties.pull.as_ref()) {
                    let landed_by = resolved.landed_by.entry(landed_key(pull));
                    landed_by.or_insert_with(|| key.clone());
                }
            }
        }
        resolved
    }

    fn awaited(&self, card: &Card, after: &DependencySummary) -> Node {
        let flow = |key: NodeKey| match self.cards.get(&key) {
            Some((at, card)) => Node::of_flow(key, *at, card),
            None => Node::unlisted(key, &after.target),
        };
        if let Some(worktree) = after.worktree {
            return flow(NodeKey::Flow(card.on.clone(), worktree));
        }
        let Some(pull) = &after.pull else {
            let named = NodeKey::Named {
                on: card.on.clone(),
                project: card.project.clone().unwrap_or_default(),
                target: after.target.clone(),
            };
            return Node::unlisted(named, &after.target);
        };
        match self.landed_by.get(&landed_key(pull)) {
            Some(key) => flow(key.clone()),
            None => Node::of_pull(pull),
        }
    }
}

impl Chart {
    #[must_use]
    pub fn of(places: &[(At, &Card)]) -> Chart {
        let resolved = Resolved::of(places);
        let mut nodes: BTreeMap<NodeKey, Node> = BTreeMap::new();
        let mut waits_on: Vec<(NodeKey, NodeKey, Waits)> = Vec::new();
        for (key, (at, card)) in &resolved.cards {
            let Some(ties) = &card.ties else {
                continue;
            };
            for waits in [Waits::ToStart, Waits::ToLand] {
                let Some(after) = ties.after(waits) else {
                    continue;
                };
                let awaited = resolved.awaited(card, after);
                if awaited.key == *key {
                    continue;
                }
                waits_on.push((awaited.key.clone(), key.clone(), waits));
                nodes.insert(awaited.key.clone(), awaited);
                nodes.insert(key.clone(), Node::of_flow(key.clone(), *at, card));
            }
        }
        let nodes: Vec<Node> = nodes.into_values().collect();
        let index: BTreeMap<&NodeKey, usize> = nodes
            .iter()
            .enumerate()
            .map(|(at, node)| (&node.key, at))
            .collect();
        let mut edges: Vec<Edge> = waits_on
            .iter()
            .map(|(from, to, waits)| Edge {
                from: index[from],
                to: index[to],
                waits: *waits,
            })
            .collect();
        edges.sort_unstable();
        let own = places
            .iter()
            .filter(|(at, card)| {
                let key = NodeKey::of_card(card);
                at.column != Column::Done && key.is_some_and(|key| !index.contains_key(&key))
            })
            .map(|(at, _)| *at)
            .collect();
        let mut into = vec![Vec::new(); nodes.len()];
        for edge in &edges {
            into[edge.to].push(*edge);
        }
        let mut chart = Chart {
            nodes,
            edges,
            circular: Vec::new(),
            chains: Vec::new(),
            own,
            into,
        };
        let order = chart.layer();
        chart.hold_up(&order);
        chart.chain();
        chart
    }

    fn layer(&mut self) -> Vec<usize> {
        let count = self.nodes.len();
        let mut waits_for: Vec<usize> = self.into.iter().map(Vec::len).collect();
        let mut ready: BTreeSet<usize> = (0..count).filter(|at| waits_for[*at] == 0).collect();
        let mut left: BTreeSet<usize> = (0..count).filter(|at| waits_for[*at] > 0).collect();
        let mut order = Vec::with_capacity(count);
        let mut circular = BTreeSet::new();
        while order.len() < count {
            let at = ready.pop_first().unwrap_or_else(|| {
                let first = self.first_in_a_circle(&left);
                let unread = self.awaited_by(first).filter(|it| left.contains(&it.from));
                let cut = circular.len();
                circular.extend(unread.copied());
                assert!(circular.len() > cut, "a node in a circle waits in it");
                left.remove(&first);
                first
            });
            order.push(at);
            for place in self.waiting_places(at) {
                let edge = self.edges[place];
                if circular.contains(&edge) {
                    continue;
                }
                let after = self.nodes[at].layer + 1;
                self.nodes[edge.to].layer = self.nodes[edge.to].layer.max(after);
                waits_for[edge.to] -= 1;
                if waits_for[edge.to] == 0 && left.remove(&edge.to) {
                    ready.insert(edge.to);
                }
            }
        }
        self.edges.retain(|edge| !circular.contains(edge));
        for into in &mut self.into {
            into.retain(|edge| !circular.contains(edge));
        }
        self.draw_first_ones_near();
        self.circular = circular.into_iter().collect();
        for edge in &self.edges {
            let (from, to) = (self.nodes[edge.from].layer, self.nodes[edge.to].layer);
            assert!(from < to, "what goes first is left of what waits for it");
        }
        order
    }

    fn first_in_a_circle(&self, left: &BTreeSet<usize>) -> usize {
        let before = |at: usize| {
            let edges = self.awaited_by(at).map(|edge| edge.from);
            edges.filter(|from| left.contains(from)).collect()
        };
        let first = left.iter().copied();
        first
            .min_by_key(|at| reached(*at, before).len())
            .expect("a node is ready or left")
    }

    fn draw_first_ones_near(&mut self) {
        let mut nearest: Vec<Option<usize>> = vec![None; self.nodes.len()];
        for edge in &self.edges {
            let layer = self.nodes[edge.to].layer;
            let kept = nearest[edge.from].get_or_insert(layer);
            *kept = layer.min(*kept);
        }
        for edge in &self.edges {
            nearest[edge.to] = None;
        }
        for (node, nearest) in self.nodes.iter_mut().zip(nearest) {
            if let Some(nearest) = nearest {
                node.layer = nearest - 1;
            }
        }
    }

    fn hold_up(&mut self, order: &[usize]) {
        for &at in order {
            let held_up_by = self
                .awaited_by(at)
                .filter_map(|edge| {
                    let from = &self.nodes[edge.from];
                    let by = if from.holds_up {
                        Some(edge.from)
                    } else {
                        from.held_up_by
                    };
                    by.map(|by| (edge.waits, by))
                })
                .min();
            self.nodes[at].held_up_by = held_up_by.map(|(_, by)| by);
        }
    }

    fn chain(&mut self) {
        let mut chain_of: Vec<usize> = (0..self.nodes.len()).collect();
        for edge in self.edges.iter().chain(&self.circular) {
            let (from, to) = (
                first_of(&mut chain_of, edge.from),
                first_of(&mut chain_of, edge.to),
            );
            chain_of[from.max(to)] = from.min(to);
        }
        let mut chains: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for at in 0..self.nodes.len() {
            chains
                .entry(first_of(&mut chain_of, at))
                .or_default()
                .push(at);
        }
        self.chains = chains
            .into_values()
            .map(|nodes| {
                let last = nodes.iter().map(|at| self.nodes[*at].layer).max();
                Chain {
                    layers: last.map_or(0, |last| last + 1),
                    holds_up: nodes.iter().any(|at| self.nodes[*at].holds_up),
                    nodes,
                }
            })
            .collect();
        self.chains.sort_by_key(|chain| {
            let size = (Reverse(chain.layers), Reverse(chain.nodes.len()));
            (!chain.holds_up, size, chain.nodes[0])
        });
    }

    #[must_use]
    pub fn find(&self, key: &NodeKey) -> Option<usize> {
        self.nodes.iter().position(|node| node.key == *key)
    }

    fn before(&self, from: usize) -> BTreeSet<usize> {
        let circular = |at: usize| self.circular.iter().filter(move |edge| edge.to == at);
        reached(from, |at| {
            let edges = self.awaited_by(at).chain(circular(at));
            edges.map(|edge| edge.from).collect()
        })
    }

    fn after(&self, from: usize) -> BTreeSet<usize> {
        let circular = |at: usize| self.circular.iter().filter(move |edge| edge.from == at);
        reached(from, |at| {
            let edges = self.waiting_on(at).chain(circular(at));
            edges.map(|edge| edge.to).collect()
        })
    }

    #[must_use]
    pub fn path(&self, through: usize) -> Path {
        let (before, after) = (self.before(through), self.after(through));
        let edges = self.edges.iter().filter(|edge| {
            let within =
                |nodes: &BTreeSet<usize>| nodes.contains(&edge.from) && nodes.contains(&edge.to);
            within(&before) || within(&after)
        });
        Path {
            edges: edges.copied().collect(),
            nodes: before.union(&after).copied().collect(),
        }
    }

    #[must_use]
    pub fn waits_through(&self, waiter: &NodeKey, awaited: &NodeKey) -> bool {
        let (Some(waiter), Some(awaited)) = (self.find(waiter), self.find(awaited)) else {
            return false;
        };
        waiter != awaited && self.before(waiter).contains(&awaited)
    }

    pub fn awaited_by(&self, at: usize) -> impl Iterator<Item = &Edge> {
        self.into[at].iter()
    }

    fn waiting_places(&self, at: usize) -> Range<usize> {
        let first = self.edges.partition_point(|edge| edge.from < at);
        let count = self.edges[first..].partition_point(|edge| edge.from == at);
        first..first + count
    }

    pub fn waiting_on(&self, at: usize) -> impl Iterator<Item = &Edge> {
        self.edges[self.waiting_places(at)].iter()
    }
}

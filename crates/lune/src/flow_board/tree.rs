use super::chart::{Chain, Chart, Edge};
use crate::flow_pick::Waits;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Under {
    pub edge: Edge,
    pub branch: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub node: usize,
    pub depth: usize,
    pub under: Option<Under>,
    pub also: Vec<Edge>,
}

#[must_use]
pub fn branches(chart: &Chart, chain: &Chain) -> Vec<Branch> {
    let mut waits_for = vec![0_usize; chart.nodes.len()];
    for &node in &chain.nodes {
        waits_for[node] = chart.awaited_by(node).count();
    }
    let mut branches: Vec<Branch> = Vec::with_capacity(chain.nodes.len());
    let roots = chain.nodes.iter().rev().filter(|at| waits_for[**at] == 0);
    let mut left: Vec<(usize, Option<Under>)> = roots.map(|at| (*at, None)).collect();
    while let Some((node, under)) = left.pop() {
        let own = branches.len();
        let depth = under.map_or(0, |under| branches[under.branch].depth + 1);
        let is_other = |edge: &&Edge| under.is_none_or(|under| under.edge != **edge);
        branches.push(Branch {
            node,
            depth,
            under,
            also: chart.awaited_by(node).filter(is_other).copied().collect(),
        });
        let mut next = Vec::new();
        for edge in chart.waiting_on(node) {
            waits_for[edge.to] -= 1;
            if waits_for[edge.to] == 0 {
                let of_node = chart.awaited_by(edge.to).filter(|it| it.from == node);
                let first = of_node.min_by_key(|it| it.waits);
                next.push(*first.expect("the last one awaited is this node"));
            }
        }
        next.sort_by_key(|edge| (edge.waits, edge.to));
        let under = |edge| Under { edge, branch: own };
        left.extend(next.into_iter().rev().map(|it| (it.to, Some(under(it)))));
    }
    assert_eq!(
        branches.len(),
        chain.nodes.len(),
        "each node has one branch"
    );
    branches
}

#[must_use]
pub const fn verb(waits: Waits) -> &'static str {
    match waits {
        Waits::ToStart => "starts after",
        Waits::ToLand => "lands after",
    }
}

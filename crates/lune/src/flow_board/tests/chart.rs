use lune_domain::projects::WORKTREES_MAX;
use ratatui::style::{Color, Modifier};

use super::super::BoardTab;
use super::super::chart::{Chart, Held, Node};
use super::super::view::{Asked, Layouts, Spot, View};
use super::*;
use crate::flow_pick::Waits;

pub(super) fn after_flow(worktree: u64) -> Option<DependencySummary> {
    Some(DependencySummary {
        target: format!("#{worktree}"),
        worktree: Some(WorktreeId::of(worktree)?),
        pull: None,
    })
}

pub(super) fn after_pull(repository: &str, number: u64) -> DependencySummary {
    let pull = pull(repository, number);
    DependencySummary {
        target: format!("#{}", pull.number().get()),
        worktree: None,
        pull: Some(pull),
    }
}

fn reviewed(id: u64, title: &str) -> FlowEntry {
    entry(id, title, FlowStatus::Running, FlowStageKind::Review)
}

fn stuck(id: u64, title: &str) -> FlowEntry {
    FlowEntry {
        detail: Some(format!(
            "the working tree has changes nobody committed · {}",
            pull("acme/lune", id).url()
        )),
        verdict: "1/4 paused: dirty tree".to_owned(),
        ..entry(
            id,
            title,
            paused(PauseReason::DirtyTree),
            FlowStageKind::Implement,
        )
    }
}

pub(super) fn chained() -> Vec<FlowEntry> {
    vec![
        reviewed(1602, "Lead ship flow rows with what they do"),
        FlowEntry {
            start_after: after_flow(1602),
            ..queued(1603, "Order ship flows by priority", 1)
        },
        FlowEntry {
            start_after: after_flow(1603),
            ..queued(1647, "Draw ship flows as a board", 2)
        },
        FlowEntry {
            land_after: after_flow(1602),
            ..building(1611, "Cut the text agents don't use")
        },
        FlowEntry {
            project: "serialmint".to_owned(),
            ..building(1701, "Serve a read-only MCP server")
        },
        FlowEntry {
            project: "scaffold".to_owned(),
            ..queued(1702, "Say which hook refused a commit", 3)
        },
    ]
}

pub(super) fn chart_pane(board: Board) -> BoardPane {
    let mut pane = pane_of(board);
    pane.turn_to(BoardTab::Dependencies);
    drawn(&mut pane, 200, 60);
    press(&mut pane, KeyCode::Char('g'));
    pane
}

fn node<'a>(chart: &'a Chart, label: &str) -> &'a Node {
    let mut nodes = chart.nodes.iter();
    let found = nodes.find(|node| node.label == label);
    found.unwrap_or_else(|| panic!("{label} is not in {:?}", chart.nodes))
}

fn waiting(chart: &Chart) -> Vec<(String, String, Waits)> {
    let named = |at: usize| chart.nodes[at].label.clone();
    let edges = chart.edges.iter();
    edges
        .map(|edge| (named(edge.from), named(edge.to), edge.waits))
        .collect()
}

fn edge(from: &str, to: &str, waits: Waits) -> (String, String, Waits) {
    (from.to_owned(), to.to_owned(), waits)
}

#[test]
fn a_chain_reads_from_what_goes_first_to_what_waits_and_the_rest_stand_alone() {
    let shown = board(&chained());
    let chart = &shown.chart;
    assert_eq!(
        waiting(chart),
        [
            edge("#1602", "#1603", Waits::ToStart),
            edge("#1602", "#1611", Waits::ToLand),
            edge("#1603", "#1647", Waits::ToStart),
        ]
    );
    let layers = ["#1602", "#1603", "#1611", "#1647"].map(|it| node(chart, it).layer);
    assert_eq!(layers, [0, 1, 1, 2]);
    assert_eq!(chart.chains.len(), 1);
    assert_eq!(chart.chains[0].layers, 3);
    let own = chart.own.iter().map(|at| shown.card(*at).unwrap());
    let own: Vec<_> = own.map(|card| card.title.as_str()).collect();
    assert_eq!(
        own,
        [
            "Say which hook refused a commit",
            "Serve a read-only MCP server"
        ]
    );
}

#[test]
fn a_chain_with_a_flow_that_needs_you_comes_first_and_then_the_longest() {
    let mut flows = chained();
    flows.extend([
        building(10, "goes first in a short chain"),
        FlowEntry {
            land_after: after_flow(10),
            ..building(11, "waits in a short chain")
        },
        stuck(2000, "is stuck"),
        FlowEntry {
            start_after: after_flow(2000),
            ..queued(2001, "waits on the stuck one", 4)
        },
        FlowEntry {
            start_after: after_flow(2001),
            ..queued(2002, "waits further down", 5)
        },
    ]);
    let shown = board(&flows);
    let chart = &shown.chart;
    let firsts: Vec<_> = chart
        .chains
        .iter()
        .map(|chain| chart.nodes[chain.nodes[0]].label.as_str())
        .collect();
    assert_eq!(firsts, ["#2000", "#1602", "#10"]);
    assert!(node(chart, "#2000").holds_up);
    let by = |label: &str| {
        let by = node(chart, label).held_up_by;
        by.map(|by| chart.nodes[by].label.as_str())
    };
    assert_eq!(by("#2001"), Some("#2000"));
    assert_eq!(by("#2002"), Some("#2000"), "it holds up the whole chain");
    assert_eq!(by("#1603"), None);
}

#[test]
fn what_waits_on_nothing_stands_right_beside_what_waits_on_it() {
    let mut flows = chained();
    flows[2].land_after = after_flow(1701);
    flows[3].start_after = Some(after_pull("acme/widget", 12));
    let chart = &board(&flows).chart;
    let layers = ["#1602", "#1603", "#1701", "#1647", "!12", "#1611"];
    let layers = layers.map(|it| node(chart, it).layer);
    assert_eq!(layers, [0, 1, 1, 2, 0, 1]);
}

#[test]
fn a_flow_held_for_another_to_land_needs_nobody_and_holds_up_nothing() {
    let held = FlowStatus::Held {
        notice_dismissed: false,
    };
    let flows = [
        building(1, "goes first"),
        FlowEntry {
            land_after: after_flow(1),
            ..entry(2, "waits to land", held, FlowStageKind::Land)
        },
        FlowEntry {
            start_after: after_flow(2),
            ..queued(3, "starts last", 1)
        },
    ];
    let shown = board(&flows);
    assert!(shown.chart.nodes.iter().all(|node| !node.holds_up));
    assert!(shown.chart.nodes.iter().all(|it| it.held_up_by.is_none()));
    let by_hand = FlowEntry {
        land_after: None,
        land_hold: LandHoldEdit::HeldByHand,
        ..flows[1].clone()
    };
    let shown = board(&[by_hand, flows[2].clone()]);
    assert!(node(&shown.chart, "#2").holds_up, "this one waits for you");
}

#[test]
fn flows_on_two_machines_that_wait_on_one_pull_request_share_its_node() {
    let there = |flow: FlowEntry| FlowEntry {
        on: far("mac"),
        ..flow
    };
    let flows = [
        FlowEntry {
            start_after: Some(after_pull("acme/lune", 90)),
            ..queued(1, "here", 1)
        },
        there(FlowEntry {
            land_after: Some(after_pull("Acme/Lune", 90)),
            ..building(1, "there")
        }),
    ];
    let shown = board_with(&flows, &[], &[], true);
    let chart = &shown.chart;
    assert_eq!(chart.nodes.len(), 3);
    assert_eq!(chart.chains.len(), 1);
    let shared = node(chart, "!90");
    assert!(matches!(&shared.held, Held::Pull(pull) if pull.number().get().get() == 90));
    assert_eq!(shared.layer, 0);
    assert_eq!(chart.edges.len(), 2);
    assert!(
        chart
            .edges
            .iter()
            .all(|edge| chart.nodes[edge.from] == *shared)
    );

    let mut opened = flows.to_vec();
    opened.push(there(FlowEntry {
        pull_request: Some(pull("acme/lune", 90)),
        ..building(7, "opened it over there")
    }));
    let shown = board_with(&opened, &[], &[], true);
    let chart = &shown.chart;
    assert_eq!(chart.nodes.len(), 3, "its flow takes the place of the link");
    assert!(matches!(node(chart, "#7").held, Held::Card(_)));
}

#[test]
fn a_target_that_is_not_on_the_board_still_has_a_node() {
    let flows = [
        FlowEntry {
            start_after: after_flow(50),
            ..queued(1, "waits on another project", 1)
        },
        FlowEntry {
            land_after: Some(DependencySummary {
                target: "#51".to_owned(),
                worktree: None,
                pull: None,
            }),
            ..building(2, "luned there is older")
        },
    ];
    let shown = board(&flows);
    let unlisted = |label: &str| matches!(node(&shown.chart, label).held, Held::Unlisted(_));
    assert!(unlisted("#50") && unlisted("#51"));
    let mut pane = chart_pane(shown);
    let buffer = drawn(&mut pane, 120, 30);
    assert!(text(&buffer).contains("not on this board"));
}

#[test]
fn a_circle_between_machines_is_drawn_once_and_told() {
    let flows = [
        FlowEntry {
            pull_request: Some(pull("acme/lune", 1)),
            land_after: Some(after_pull("acme/lune", 2)),
            ..building(1, "here")
        },
        FlowEntry {
            on: far("mac"),
            pull_request: Some(pull("acme/lune", 2)),
            land_after: Some(after_pull("acme/lune", 1)),
            ..building(2, "there")
        },
    ];
    let shown = board_with(&flows, &[], &[], true);
    assert_eq!(
        (shown.chart.edges.len(), shown.chart.circular.len()),
        (1, 1)
    );
    let shown = text(&drawn(&mut chart_pane(shown), 120, 30));
    assert!(shown.contains("in a circle"), "{shown}");
}

#[test]
fn a_flow_behind_a_circle_is_not_told_to_be_in_it() {
    let far_one = FlowEntry {
        on: far("mac"),
        pull_request: Some(pull("acme/lune", 8)),
        land_after: Some(after_pull("acme/lune", 7)),
        ..building(8, "there in the circle")
    };
    let flows = [
        FlowEntry {
            start_after: after_flow(7),
            ..queued(3, "behind the circle", 1)
        },
        FlowEntry {
            pull_request: Some(pull("acme/lune", 7)),
            land_after: Some(after_pull("acme/lune", 8)),
            ..building(7, "here in the circle")
        },
        far_one,
    ];
    let shown = board_with(&flows, &[], &[], true);
    let chart = &shown.chart;
    let told: Vec<_> = chart
        .circular
        .iter()
        .map(|edge| chart.nodes[edge.to].label.as_str())
        .collect();
    assert_eq!(told, ["#7"], "one line of the circle is cut and told");
    assert_eq!(
        waiting(chart),
        [
            edge("#7", "#3", Waits::ToStart),
            edge("#7", "#8", Waits::ToLand),
        ]
    );
    assert_eq!(chart.chains.len(), 1);
}

fn shuffled(flows: &mut [FlowEntry], seed: usize) {
    let mut at = seed;
    for last in (1..flows.len()).rev() {
        at = (at * 7919 + 104_729) % 1_000_003;
        flows.swap(last, at % (last + 1));
    }
}

fn tangle(count: usize, seed: usize) -> Vec<FlowEntry> {
    let mut at = seed;
    let mut next = |most: usize| {
        at = (at * 7919 + 104_729) % 1_000_003;
        at % most
    };
    let mut flows = Vec::with_capacity(count);
    for id in 1..=count {
        let mut target = |chance: usize| {
            let back = 1 + next(6);
            (next(10) < chance && back < id).then(|| u64::try_from(id - back).unwrap())
        };
        let (start_after, land_after) = (target(5), target(3));
        let id = u64::try_from(id).unwrap();
        flows.push(FlowEntry {
            start_after: start_after.and_then(after_flow),
            land_after: land_after.and_then(after_flow),
            ..queued(id, &format!("flow {id}"), u32::try_from(id).unwrap())
        });
    }
    flows
}

fn view_of(board: &Board, width: u16) -> View {
    let asked = Asked {
        board,
        width,
        spinner: SpinnerFrame::REST,
        path: None,
        revealed: None,
        first: 0,
    };
    View::of(&asked, &mut Layouts::default(), Vec::new())
}

fn assert_no_line_runs_through_a_node(board: &Board, width: u16) {
    let view = view_of(board, width);
    let (strokes, arrows) = view.lines(&board.chart, 0..view.rows);
    let lines = strokes.drawn().map(|(row, x, _)| (row, x));
    let lines = lines.chain(arrows.iter().map(|arrow| (arrow.row, arrow.x)));
    let cells: BTreeSet<(usize, u16)> = lines.collect();
    for placed in &view.placed {
        let Some(across) = &placed.across else {
            continue;
        };
        assert!(across.end <= width, "{placed:?} fits in {width}");
        for row in placed.rows.clone() {
            let mut through = cells.range((row, across.start)..(row, across.end));
            assert_eq!(through.next(), None, "{width}: {placed:?}");
        }
    }
    let heads: BTreeSet<(usize, u16)> = arrows.iter().map(|it| (it.row, it.x + 1)).collect();
    for (row, x) in heads {
        let into = view.placed.iter().any(|placed| {
            let starts = placed.across.as_ref().is_some_and(|it| it.start == x);
            starts && placed.rows.contains(&row)
        });
        assert!(into, "{width}: the arrow at {row} {x} leads into a node");
    }
}

#[test]
fn no_line_runs_through_a_node_at_any_width() {
    for (seed, count) in [(1, 4), (2, 9), (3, 17), (4, 30), (5, 60)] {
        let shown = board(&tangle(count, seed));
        for width in [28, 40, 60, 78, 94, 118, 158, 238] {
            assert_no_line_runs_through_a_node(&shown, width);
        }
    }
}

#[test]
fn the_most_flows_a_machine_can_have_are_all_drawn() {
    let chain: Vec<FlowEntry> = (1..=u64::try_from(WORKTREES_MAX).unwrap())
        .map(|id| FlowEntry {
            start_after: after_flow(id - 1),
            ..queued(id, &format!("flow {id}"), u32::try_from(id).unwrap())
        })
        .collect();
    let fan: Vec<FlowEntry> = chain
        .iter()
        .map(|flow| FlowEntry {
            start_after: after_flow(1).filter(|_| flow.at.worktree != wt(1)),
            ..flow.clone()
        })
        .collect();
    for flows in [chain, fan, tangle(WORKTREES_MAX, 9)] {
        let shown = board(&flows);
        for width in [40, 200] {
            let view = view_of(&shown, width);
            assert_eq!(view.placed.len(), WORKTREES_MAX);
            assert_no_line_runs_through_a_node(&shown, width);
        }
    }
}

#[test]
fn a_refresh_leaves_every_node_in_its_place() {
    let mut flows = tangle(40, 12);
    let places = |flows: &[FlowEntry], width| view_of(&board(flows), width).placed;
    for width in [60, 120, 240] {
        let before = places(&flows, width);
        for seed in 1..6 {
            shuffled(&mut flows, seed);
            for flow in &mut flows {
                flow.since = flow.since.map(a_second_after);
            }
            let now = places(&flows, width);
            let nodes = |placed: &[super::super::view::Placed]| {
                let nodes = placed.iter().filter(|it| matches!(it.spot, Spot::Node(_)));
                nodes.cloned().collect::<Vec<_>>()
            };
            assert_eq!(nodes(&now), nodes(&before), "{width} {seed}");
        }
    }
}

#[test]
fn a_flow_that_opens_its_pull_request_stays_where_it_is() {
    let unnumbered = |id: u64, title: &str| FlowEntry {
        start_after: after_flow(1),
        label: None,
        ..building(id, title)
    };
    let mut flows = vec![building(1, "first")];
    flows.extend([unnumbered(2, "second"), unnumbered(3, "third")]);
    let places = |flows: &[FlowEntry]| {
        let placed = view_of(&board(flows), 200).placed.into_iter();
        placed.map(|it| (it.key, it.rows)).collect::<Vec<_>>()
    };
    let before = places(&flows);
    for (at, number) in [(2, 41), (1, 90)] {
        flows[at].label = FlowLabel::parse("label", &format!("!{number}")).ok();
        assert_eq!(places(&flows), before, "!{number}");
    }
}

fn fg_at(buffer: &Buffer, said: &str, offset: u16) -> Color {
    let spot = spot_of(buffer, said);
    buffer[(spot.x + offset, spot.y)].fg
}

#[test]
fn a_wide_chart_draws_both_kinds_of_line_from_left_to_right() {
    let mut pane = chart_pane(board(&chained()));
    let buffer = drawn(&mut pane, 140, 34);
    let shown = lines(&buffer);
    let header = &shown[0];
    assert!(
        header.contains("Board  ▸ Dependencies    all projects"),
        "{header}"
    );
    assert!(
        header.ends_with("1 chain · 2 flows on their own"),
        "{header}"
    );
    let all = shown.join("\n");
    for said in [
        "━━▶ starts after    ╌╌▶ lands after",
        "#1602 · Review",
        "#1603 · Up next 1",
        "#1611 · Building",
        "Lead ship flow rows with what they",
        "lune · ",
        "2/4 tigerstyle · 12m",
        "On their own 2",
        "Serve a read-only MCP server · serialmint",
        "Say which hook refused a commit",
        "h/l along a chain",
        "a/A start/land after",
        "Tab board",
        "Enter open",
        "Space s ship",
    ] {
        assert!(all.contains(said), "{said:?} is missing:\n{all}");
    }
    assert!(!all.contains('…'), "nothing is cut: {all}");
    let titled = spot_of(&buffer, "Order ship flows");
    let row = &shown[usize::from(titled.y)];
    assert!(row.contains("━━━▶▌  Order"), "a solid arrow: {row}");
    assert!(row.contains("━━━▶▌  Draw"), "a solid arrow: {row}");
    let row = &shown[usize::from(spot_of(&buffer, "Cut the text").y)];
    assert!(row.contains("└╌╌▶▌  Cut"), "a dashed arrow: {row}");
    let xs = ["#1602", "#1603", "#1647"].map(|it| spot_of(&buffer, it).x);
    assert!(xs[0] < xs[1] && xs[1] < xs[2], "{xs:?}");
    assert_eq!(xs[1], spot_of(&buffer, "#1611").x, "both wait on the first");
    moonlight::assert_buffer_contrast(&buffer, "wide chart");
}

#[test]
fn a_narrow_chart_is_an_indented_tree_with_the_same_two_lines() {
    for width in [72, 40] {
        let mut pane = chart_pane(board(&chained()));
        let buffer = drawn(&mut pane, width, 40);
        let shown = text(&buffer);
        assert!(
            shown.contains("┡━▶▌▸ #1603") || shown.contains("┡━▶▌  #1603"),
            "{shown}"
        );
        assert!(shown.contains("┗━▶▌  #1647"), "{shown}");
        assert!(shown.contains("└╌▶▌  #1611"), "{shown}");
        assert!(!shown.contains('…'), "no node is cut: {shown}");
        let xs = ["#1602", "#1603", "#1647"].map(|it| spot_of(&buffer, it).x);
        assert_eq!(xs.map(|x| x - xs[0]), [0, 3, 6]);
        moonlight::assert_buffer_contrast(&buffer, "narrow chart");
    }
}

#[test]
fn a_tree_tells_the_second_wait_of_a_flow_in_words() {
    let flows = [
        building(1, "first"),
        building(2, "second"),
        FlowEntry {
            start_after: after_flow(1),
            land_after: after_flow(2),
            ..queued(3, "waits on both", 1)
        },
        FlowEntry {
            start_after: after_flow(1),
            land_after: after_flow(1),
            ..queued(4, "waits twice on one", 2)
        },
    ];
    let shown = text(&drawn(&mut chart_pane(board(&flows)), 40, 60));
    assert!(
        shown.contains("└╌▶▌  #3"),
        "it is under the last one: {shown}"
    );
    assert!(shown.contains("also starts after #1"), "{shown}");
    assert!(shown.contains("also lands after #1"), "{shown}");
}

#[test]
fn a_tree_deeper_than_its_pane_keeps_readable_nodes_and_says_what_goes_first() {
    let flows: Vec<_> = (1..=12)
        .map(|id| FlowEntry {
            start_after: after_flow(id - 1),
            ..queued(id, "one of many", u32::try_from(id).unwrap())
        })
        .collect();
    let shown = text(&drawn(&mut chart_pane(board(&flows)), 40, 90));
    assert!(shown.contains("┗━▶▌  #7 · Up next 7"), "{shown}");
    assert!(shown.contains("#12 · Up next 12"), "{shown}");
    assert!(shown.contains("▌  starts after #11"), "{shown}");
    assert!(!shown.contains("also starts after"), "{shown}");
    assert!(
        !shown.contains("starts after #6"),
        "a drawn line says it: {shown}"
    );
}

#[test]
fn the_narrowest_chart_still_shows_three_levels_and_what_each_line_means() {
    let mut pane = chart_pane(board(&chained()));
    let shown = text(&drawn(&mut pane, 32, 60));
    assert!(shown.contains("━▶ starts  ╌▶ lands after"), "{shown}");
    assert!(shown.contains("┡━▶▌"), "{shown}");
    assert!(shown.contains("┗━▶▌  #1647"), "{shown}");
    assert!(shown.contains("a/A start/land after"), "{shown}");
    assert!(shown.contains("Enter open   Space s ship"), "{shown}");
    let shown = text(&drawn(&mut pane, 24, 60));
    assert!(!shown.contains("starts  "), "no half of a legend: {shown}");
}

#[test]
fn the_selected_node_lights_what_is_before_and_after_it_and_dims_the_rest() {
    let mut flows = chained();
    flows.push(FlowEntry {
        start_after: after_flow(1701),
        ..queued(1800, "in another chain", 4)
    });
    let mut pane = chart_pane(board(&flows));
    drawn(&mut pane, 140, 40);
    press(&mut pane, KeyCode::Char('l'));
    assert_eq!(selected(&pane), "Order ship flows by priority");
    let buffer = drawn(&mut pane, 140, 40);
    let order = spot_of(&buffer, "Order ship");
    let into = |said: &str| {
        let spot = spot_of(&buffer, said);
        buffer[(spot.x - 4, spot.y)].clone()
    };
    assert_eq!(into("Order ship").symbol(), "▶");
    assert_eq!(into("Order ship").fg, moonlight::ACCENT);
    assert_eq!(into("Draw ship").fg, moonlight::ACCENT);
    let dashed = into("Cut the text");
    assert_eq!((dashed.symbol(), dashed.fg), ("▶", moonlight::EDGE));
    let ground = |said: &str| buffer[spot_of(&buffer, said)].bg;
    assert_eq!(buffer[order].bg, moonlight::RAISED);
    assert_eq!(ground("Draw ship"), moonlight::LIFTED);
    assert_eq!(ground("Lead ship"), moonlight::LIFTED);
    assert_eq!(ground("Cut the text"), moonlight::SURFACE);
    assert_eq!(fg_at(&buffer, "Cut the text", 0), moonlight::MUTE);
    assert_eq!(fg_at(&buffer, "in another chain", 0), moonlight::MUTE);
    assert_eq!(fg_at(&buffer, "Draw ship", 0), moonlight::TEXT);

    press(&mut pane, KeyCode::Char('G'));
    let buffer = drawn(&mut pane, 140, 40);
    assert_eq!(selected(&pane), "Say which hook refused a commit");
    assert_eq!(
        fg_at(&buffer, "Cut the text", 0),
        moonlight::TEXT,
        "a flow on its own dims nothing"
    );
}

#[test]
fn a_flow_that_needs_you_stands_out_and_so_does_what_waits_on_it() {
    let flows = [
        stuck(1, "Rename a branch"),
        FlowEntry {
            start_after: after_flow(1),
            ..queued(2, "Say its new name", 1)
        },
        FlowEntry {
            land_after: after_flow(2),
            ..building(3, "Tell the others")
        },
        building(4, "goes first elsewhere"),
        FlowEntry {
            land_after: after_flow(4),
            ..building(5, "waits elsewhere")
        },
    ];
    let mut pane = chart_pane(board(&flows));
    for width in [140, 40] {
        let buffer = drawn(&mut pane, width, 50);
        let shown = text(&buffer);
        assert!(shown.contains("paused: dirty tree"), "{shown}");
        assert!(shown.contains("the working tree has"), "{shown}");
        assert!(!shown.contains("https"), "no node has a cut link: {shown}");
        assert_eq!(shown.matches("held up by #1").count(), 2, "{shown}");
        for said in ["Say its new name", "Tell the others"] {
            let spot = spot_of(&buffer, said);
            assert_eq!(buffer[(spot.x - 3, spot.y)].fg, moonlight::YELLOW, "{said}");
        }
        let calm = spot_of(&buffer, "waits elsewhere");
        assert_ne!(buffer[(calm.x - 3, calm.y)].fg, moonlight::YELLOW);
        moonlight::assert_buffer_contrast(&buffer, "stuck chart");
    }
}

#[test]
fn a_chart_with_no_dependency_says_which_key_adds_one_and_still_lists_the_flows() {
    let mut pane = chart_pane(board(&[building(1, "alone"), queued(2, "also alone", 1)]));
    let shown = text(&drawn(&mut pane, 100, 24));
    for said in [
        "No flow waits on another yet",
        "a on a queued flow, then Enter on another",
        "A does the same for landing",
        "no chains · 2 flows on their own",
        "On their own 2",
        "also alone",
    ] {
        assert!(shown.contains(said), "{said:?}: {shown}");
    }
    assert!(!shown.contains("━━▶"), "no line needs a legend: {shown}");
    let area = Rect::new(0, 0, 100, 24);
    let mut buffer = Buffer::empty(area);
    let _ = pane.draw(&mut buffer, area, true, SingleKeyShortcuts::Disabled);
    let shown = text(&buffer);
    assert!(!shown.contains("a on a queued flow"), "{shown}");
    assert!(shown.contains("Space s"), "{shown}");
    let shown = text(&drawn(&mut chart_pane(board(&[])), 100, 24));
    assert!(shown.contains("No flows yet"), "{shown}");
}

#[test]
fn a_chain_wider_than_its_pane_scrolls_both_ways_to_keep_the_selection_in_view() {
    let flows: Vec<_> = (1..=9)
        .map(|id| FlowEntry {
            start_after: after_flow(id - 1),
            ..queued(id, &format!("link {id}"), u32::try_from(id).unwrap())
        })
        .collect();
    let mut pane = chart_pane(board(&flows));
    let shown = text(&drawn(&mut pane, 120, 24));
    assert!(shown.contains("▸ #1 · Up next 1"), "{shown}");
    assert!(shown.contains("6 after ›"), "{shown}");
    for link in 2..=9 {
        press(&mut pane, KeyCode::Char('l'));
        let shown = text(&drawn(&mut pane, 120, 24));
        assert!(shown.contains(&format!("▸ #{link} · Up next")), "{shown}");
        assert!(shown.contains(&format!("#{} · ", link - 1)), "{shown}");
        if link < 9 {
            assert!(shown.contains(&format!("#{} · ", link + 1)), "{shown}");
        }
        moonlight::assert_buffer_contrast(&drawn(&mut pane, 120, 24), "scrolled chart");
    }
    assert_eq!(press(&mut pane, KeyCode::Char('l')), BoardAction::None);
    let buffer = drawn(&mut pane, 120, 24);
    assert!(text(&buffer).contains("‹ 6 before"), "{}", text(&buffer));
    let before = spot_of(&buffer, "‹ 6 before");
    mouse(&mut pane, DOWN, before, moment());
    let shown = text(&drawn(&mut pane, 120, 24));
    assert!(
        shown.contains("link 6"),
        "a click on the edge scrolls: {shown}"
    );
    assert_eq!(selected(&pane), "link 9", "it selects nothing");

    let wide: Vec<_> = (2..=20)
        .map(|id| FlowEntry {
            start_after: after_flow(1),
            ..queued(id, &format!("branch {id}"), u32::try_from(id).unwrap())
        })
        .chain([building(1, "root")])
        .collect();
    let mut pane = chart_pane(board(&wide));
    drawn(&mut pane, 120, 24);
    press(&mut pane, KeyCode::Char('l'));
    for branch in 3..=20 {
        press(&mut pane, KeyCode::Char('j'));
        let shown = text(&drawn(&mut pane, 120, 24));
        assert!(
            shown.contains(&format!("▸ #{branch} · ")),
            "{branch}: {shown}"
        );
    }
    assert!(text(&drawn(&mut pane, 120, 24)).contains("↑"));
}

#[test]
fn keys_go_along_a_chain_between_its_branches_and_into_the_list_below() {
    let mut pane = chart_pane(board(&chained()));
    drawn(&mut pane, 140, 34);
    let mut go = |code: KeyCode, wanted: &str| {
        press(&mut pane, code);
        drawn(&mut pane, 140, 34);
        assert_eq!(selected(&pane), wanted, "{code:?}");
    };
    let (lead, order) = (
        "Lead ship flow rows with what they do",
        "Order ship flows by priority",
    );
    let (draw, cut) = (
        "Draw ship flows as a board",
        "Cut the text agents don't use",
    );
    go(KeyCode::Char('l'), order);
    go(KeyCode::Char('l'), draw);
    go(KeyCode::Char('h'), order);
    go(KeyCode::Char('j'), cut);
    go(KeyCode::Char('h'), lead);
    go(KeyCode::Char('l'), cut);
    go(KeyCode::Char('k'), order);
    go(KeyCode::Char('h'), lead);
    go(KeyCode::Char('j'), "Say which hook refused a commit");
    go(KeyCode::Char('l'), "Serve a read-only MCP server");
    go(KeyCode::Char('h'), "Say which hook refused a commit");
    go(KeyCode::Char('k'), lead);
    go(KeyCode::Char('G'), "Serve a read-only MCP server");
    go(KeyCode::Char('g'), lead);
    go(KeyCode::Right, order);
    go(KeyCode::Down, cut);
    go(KeyCode::PageDown, "Serve a read-only MCP server");
    go(KeyCode::Home, lead);

    let mut tree = chart_pane(board(&chained()));
    drawn(&mut tree, 40, 60);
    for wanted in [order, draw, cut, "Say which hook refused a commit"] {
        press(&mut tree, KeyCode::Char('j'));
        assert_eq!(selected(&tree), wanted, "j goes down the tree");
    }
    for wanted in [cut, draw] {
        press(&mut tree, KeyCode::Char('k'));
        assert_eq!(selected(&tree), wanted);
    }
    for wanted in [order, lead] {
        press(&mut tree, KeyCode::Char('h'));
        assert_eq!(selected(&tree), wanted, "h goes to what it waits on");
    }
}

#[test]
fn enter_opens_the_worktree_of_a_node_and_the_page_of_a_pull_request() {
    let flows = [FlowEntry {
        land_after: Some(after_pull("acme/widget", 12)),
        ..building(1, "waits on a link")
    }];
    let mut pane = chart_pane(board(&flows));
    let shown = text(&drawn(&mut pane, 100, 24));
    assert!(shown.contains("!12 · Pull request"), "{shown}");
    assert!(shown.contains("acme/widget"), "{shown}");
    assert_eq!(pane.selected(), None, "a pull request has no card");
    let opened = press(&mut pane, KeyCode::Enter);
    let BoardAction::Open(Opens::Browse(link)) = opened else {
        panic!("Enter opens the pull request: {opened:?}");
    };
    assert_eq!(link.url(), "https://github.com/acme/widget/pull/12");
    press(&mut pane, KeyCode::Char('l'));
    let opened = press(&mut pane, KeyCode::Enter);
    assert!(
        matches!(&opened, BoardAction::Open(Opens::Go { place: Place::Worktree(at), .. }) if at.worktree == wt(1)),
        "{opened:?}"
    );
}

#[test]
fn a_click_selects_a_node_a_second_opens_it_and_the_wheel_scrolls() {
    let now = moment();
    let mut pane = chart_pane(board(&chained()));
    let buffer = drawn(&mut pane, 140, 34);
    let cut = spot_of(&buffer, "Cut the text");
    assert_eq!(mouse(&mut pane, DOWN, cut, now), BoardAction::Redraw);
    assert_eq!(selected(&pane), "Cut the text agents don't use");
    let soon = soon_after(now);
    let twice = mouse(&mut pane, DOWN, cut, soon);
    assert!(
        matches!(twice, BoardAction::Open(Opens::Go { .. })),
        "{twice:?}"
    );
    let own = spot_of(&buffer, "Serve a read-only");
    mouse(&mut pane, DOWN, own, now);
    assert_eq!(selected(&pane), "Serve a read-only MCP server");
    let blank = Position::new(139, 20);
    assert_eq!(mouse(&mut pane, DOWN, blank, now), BoardAction::None);

    let mut short = chart_pane(board(&chained()));
    let before = text(&drawn(&mut short, 40, 20));
    let over = Position::new(10, 10);
    let down = MouseEventKind::ScrollDown;
    assert_eq!(mouse(&mut short, down, over, now), BoardAction::Redraw);
    let after = text(&drawn(&mut short, 40, 20));
    assert_ne!(before, after);
    assert_eq!(selected(&short), "Lead ship flow rows with what they do");
    short.show(Arc::new(board(&chained())), SpinnerFrame::REST);
    assert_eq!(
        text(&drawn(&mut short, 40, 20)),
        after,
        "a refresh keeps it"
    );
    assert_eq!(
        mouse(&mut short, MouseEventKind::ScrollUp, over, now),
        BoardAction::Redraw
    );
    assert_eq!(text(&drawn(&mut short, 40, 20)), before);
}

#[test]
fn a_click_selects_the_node_that_was_drawn_there_though_the_flows_have_changed() {
    let mut pane = chart_pane(board(&chained()));
    let cut = spot_of(&drawn(&mut pane, 140, 34), "Cut the text");
    let mut changed = chained();
    changed.push(FlowEntry {
        land_after: after_flow(1602),
        ..building(1500, "sorted before the others")
    });
    pane.show(Arc::new(board(&changed)), SpinnerFrame::REST);
    mouse(&mut pane, DOWN, cut, moment());
    assert_eq!(selected(&pane), "Cut the text agents don't use");
}

#[test]
fn tab_and_a_click_on_the_header_switch_and_keep_the_selected_flow() {
    let now = moment();
    let mut pane = pane_of(board(&chained()));
    drawn(&mut pane, 200, 40);
    press(&mut pane, KeyCode::Char('j'));
    assert_eq!(selected(&pane), "Draw ship flows as a board");
    assert_eq!(press(&mut pane, KeyCode::Tab), BoardAction::Redraw);
    assert_eq!(selected(&pane), "Draw ship flows as a board");
    let buffer = drawn(&mut pane, 200, 40);
    assert!(text(&buffer).contains("▸ Dependencies"));
    press(&mut pane, KeyCode::Char('h'));
    let tab = spot_of(&buffer, "Board");
    assert_eq!(mouse(&mut pane, DOWN, tab, now), BoardAction::Redraw);
    assert_eq!(selected(&pane), "Order ship flows by priority");
    let buffer = drawn(&mut pane, 200, 40);
    assert!(text(&buffer).contains("▸ Board"));
    let tab = spot_of(&buffer, "Dependencies");
    mouse(&mut pane, DOWN, tab, now);
    assert_eq!(selected(&pane), "Order ship flows by priority");

    let landings = [(
        Machine::Local,
        landed(80, Some("landed today"), "/w/issue-80", HOUR),
    )];
    let mut pane = pane_of(board_with(&chained(), &[], &landings, false));
    drawn(&mut pane, 200, 40);
    for _ in 0..4 {
        press(&mut pane, KeyCode::Char('l'));
    }
    assert_eq!(selected(&pane), "landed today");
    press(&mut pane, KeyCode::Tab);
    assert_eq!(selected(&pane), "Lead ship flow rows with what they do");
    press(&mut pane, KeyCode::Tab);
    assert_eq!(selected(&pane), "landed today", "the chart did not have it");
}

#[test]
fn a_node_that_leaves_gives_the_selection_to_its_neighbour() {
    let mut pane = chart_pane(board(&chained()));
    drawn(&mut pane, 140, 34);
    press(&mut pane, KeyCode::Char('l'));
    let mut left = chained();
    left.remove(1);
    left[1].start_after = after_flow(1602);
    pane.show(Arc::new(board(&left)), SpinnerFrame::REST);
    assert_eq!(selected(&pane), "Lead ship flow rows with what they do");
    left.remove(1);
    left.remove(1);
    pane.show(Arc::new(board(&left)), SpinnerFrame::REST);
    assert_eq!(
        selected(&pane),
        "Lead ship flow rows with what they do",
        "it is followed out of the chain"
    );

    let mut pane = chart_pane(board(&chained()));
    drawn(&mut pane, 140, 34);
    press(&mut pane, KeyCode::Char('l'));
    let mut freed = chained();
    freed[1].start_after = None;
    freed[2].start_after = None;
    pane.show(Arc::new(board(&freed)), SpinnerFrame::REST);
    assert_eq!(
        selected(&pane),
        "Order ship flows by priority",
        "a flow that waits no more is followed into the list"
    );
}

#[test]
fn any_size_of_chart_draws_in_every_look() {
    let mut flows = tangle(14, 3);
    flows.push(stuck(99, "stuck"));
    flows[2].start_after = after_flow(99);
    flows[5].land_after = Some(after_pull("acme/widget", 5));
    let mut pane = chart_pane(board(&flows));
    for width in [0, 1, 2, 5, 12, 27, 28, 29, 60, 94, 120, 180, 260] {
        for height in [0, 1, 2, 3, 7, 8, 9, 15, 16, 60] {
            let buffer = drawn(&mut pane, width, height);
            assert_eq!(buffer.area, Rect::new(0, 0, width, height));
        }
    }
    for (width, height) in [(200, 40), (120, 24), (40, 20)] {
        for key in ['j', 'l', 'l', 'j', 'G'] {
            let buffer = drawn(&mut pane, width, height);
            moonlight::assert_buffer_contrast(&buffer, &format!("chart {width} {key}"));
            press(&mut pane, KeyCode::Char(key));
        }
    }
}

#[test]
fn a_chart_that_is_not_focused_rests_its_selection() {
    let mut pane = chart_pane(board(&chained()));
    let area = Rect::new(0, 0, 140, 34);
    let mut buffer = Buffer::empty(area);
    let _ = pane.draw(&mut buffer, area, false, SingleKeyShortcuts::Enabled);
    let shown = text(&buffer);
    assert!(shown.contains("▹ #1602"), "{shown}");
    let first = spot_of(&buffer, "#1602");
    assert_eq!(buffer[first].bg, moonlight::LIFTED);
    assert!(buffer[first].modifier.contains(Modifier::BOLD));
}

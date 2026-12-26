use lune_domain::flows::AskedDependency;

use super::super::{BoardTab, WaitAsks};
use super::chart::{after_flow, after_pull, chained, chart_pane};
use super::*;
use crate::flow_pick::Waits;

fn told(action: BoardAction) -> String {
    match action {
        BoardAction::Told(why) => why,
        other => panic!("{other:?} says nothing"),
    }
}

fn asked(action: BoardAction) -> WaitAsks {
    match action {
        BoardAction::Wait(asks) => *asks,
        other => panic!("{other:?} asks for nothing"),
    }
}

fn footer(pane: &mut BoardPane) -> String {
    let shown = lines(&drawn(pane, 200, 40));
    let last = shown
        .iter()
        .rposition(|line| line.contains('◆') || line.contains('?'));
    let from = last.unwrap_or(shown.len() - 1);
    let first = shown[..=from].iter().rposition(String::is_empty);
    shown[first.map_or(0, |at| at + 1)..].join("\n")
}

fn select(pane: &mut BoardPane, title: &str) {
    let buffer = drawn(pane, 200, 40);
    let spot = spot_of(&buffer, title);
    let long_ago = moment();
    mouse(pane, DOWN, spot, long_ago);
    mouse(pane, UP, spot, long_ago);
    assert!(selected(pane).starts_with(title), "{}", selected(pane));
}

fn both() -> [BoardPane; 2] {
    [pane_of(board(&chained())), chart_pane(board(&chained()))]
}

const HOOK: &str = "Say which hook refused";
const SERVE: &str = "Serve a read-only MCP";
const ORDER: &str = "Order ship flows";
const DRAW: &str = "Draw ship flows";
const CUT: &str = "Cut the text";
const LEAD: &str = "Lead ship flow";

#[test]
fn each_kind_of_wait_is_set_by_pointing_on_the_board_and_on_the_chart() {
    for mut pane in both() {
        select(&mut pane, HOOK);
        assert_eq!(press(&mut pane, KeyCode::Char('a')), BoardAction::Redraw);
        let shown = text(&drawn(&mut pane, 200, 40));
        assert!(shown.contains("move to the one that goes first"), "{shown}");
        select(&mut pane, SERVE);
        let shown = text(&drawn(&mut pane, 200, 40));
        let said = "Say which hook refused a commit starts after Serve a read-only MCP server";
        assert!(shown.contains(said), "{shown}");
        assert!(shown.contains("Enter set it"), "{shown}");
        assert!(shown.contains("◆"), "the first flow is marked: {shown}");
        let asks = asked(press(&mut pane, KeyCode::Enter));
        assert_eq!((asks.on, asks.change.worktree), (Machine::Local, wt(1702)));
        assert_eq!(asks.change.waits, Waits::ToStart);
        let after = asks.change.after.unwrap();
        assert_eq!(after.asked(), AskedDependency::Worktree(wt(1701)));
        assert_eq!(after.shown(), after_flow(1701).unwrap());
        assert!(
            selected(&pane).starts_with(HOOK),
            "the selection goes back to the flow that waits"
        );

        press(&mut pane, KeyCode::Char('A'));
        select(&mut pane, CUT);
        let shown = text(&drawn(&mut pane, 200, 40));
        let said = "Say which hook refused a commit lands after Cut the text agents don't use";
        assert!(shown.contains(said), "{shown}");
        let asks = asked(press(&mut pane, KeyCode::Enter));
        assert_eq!(asks.change.waits, Waits::ToLand);
        let after = asks.change.after.unwrap();
        assert_eq!(after.asked(), AskedDependency::Worktree(wt(1611)));
    }
}

#[test]
fn a_new_target_says_which_one_it_takes_the_place_of() {
    for mut pane in both() {
        select(&mut pane, DRAW);
        press(&mut pane, KeyCode::Char('a'));
        select(&mut pane, LEAD);
        let shown = text(&drawn(&mut pane, 200, 40));
        assert!(shown.contains("no longer after #1603"), "{shown}");
        let asks = asked(press(&mut pane, KeyCode::Enter));
        assert_eq!(asks.change.worktree, wt(1647));
    }
    let held = FlowEntry {
        land_hold: LandHoldEdit::HeldByHand,
        ..building(1, "held by hand")
    };
    let mut pane = pane_of(board(&[held, building(2, "the other")]));
    select(&mut pane, "held by hand");
    press(&mut pane, KeyCode::Char('A'));
    select(&mut pane, "the other");
    let shown = text(&drawn(&mut pane, 200, 40));
    assert!(shown.contains("no longer when you say so"), "{shown}");
}

#[test]
fn esc_points_no_more_and_goes_back_to_the_flow() {
    for mut pane in both() {
        select(&mut pane, HOOK);
        press(&mut pane, KeyCode::Char('a'));
        select(&mut pane, SERVE);
        assert_eq!(press(&mut pane, KeyCode::Esc), BoardAction::Redraw);
        assert!(selected(&pane).starts_with(HOOK));
        assert!(!text(&drawn(&mut pane, 200, 40)).contains('◆'));
        let opened = press(&mut pane, KeyCode::Enter);
        assert!(matches!(opened, BoardAction::Open(_)), "{opened:?}");
        assert_eq!(press(&mut pane, KeyCode::Esc), BoardAction::None);
    }
}

#[test]
fn the_flow_pointed_from_stays_lit_wherever_the_selection_goes() {
    let mut pane = chart_pane(board(&chained()));
    let ground = |pane: &mut BoardPane, said: &str| {
        let buffer = drawn(pane, 200, 40);
        buffer[spot_of(&buffer, said)].bg
    };
    select(&mut pane, SERVE);
    assert_eq!(ground(&mut pane, DRAW), moonlight::SURFACE);
    select(&mut pane, DRAW);
    press(&mut pane, KeyCode::Char('a'));
    select(&mut pane, SERVE);
    assert_eq!(ground(&mut pane, DRAW), moonlight::LIFTED);
    press(&mut pane, KeyCode::Esc);
    select(&mut pane, SERVE);
    assert_eq!(ground(&mut pane, DRAW), moonlight::SURFACE);
}

#[test]
fn keys_and_tab_reach_a_target_while_pointing() {
    let mut pane = pane_of(board(&chained()));
    select(&mut pane, HOOK);
    press(&mut pane, KeyCode::Char('A'));
    press(&mut pane, KeyCode::Tab);
    assert_eq!(pane.tab, BoardTab::Dependencies);
    let shown = text(&drawn(&mut pane, 200, 40));
    assert!(shown.contains("◆ ◦ Say which hook"), "{shown}");
    press(&mut pane, KeyCode::Char('g'));
    let asks = asked(press(&mut pane, KeyCode::Enter));
    let after = asks.change.after.unwrap();
    assert_eq!(after.asked(), AskedDependency::Worktree(wt(1602)));
    assert_eq!(press(&mut pane, KeyCode::Char('J')), {
        BoardAction::Told("the board orders its cards: Tab goes there".to_owned())
    });
}

#[test]
fn a_second_click_sets_the_wait_that_is_pointed_at() {
    let now = moment();
    for mut pane in both() {
        select(&mut pane, HOOK);
        press(&mut pane, KeyCode::Char('a'));
        let spot = spot_of(&drawn(&mut pane, 200, 40), SERVE);
        mouse(&mut pane, DOWN, spot, now);
        assert!(!pane.is_dragging(), "nothing is dragged while pointing");
        let soon = soon_after(now);
        let asks = asked(mouse(&mut pane, DOWN, spot, soon));
        assert_eq!(asks.change.worktree, wt(1702));
    }
}

#[test]
fn a_flow_that_can_t_wait_says_why() {
    let landing_now = FlowEntry {
        land_hold: LandHoldEdit::Fixed,
        ..landing(5, "lands now", "acme/lune", 1, LandingTurn::Holds)
    };
    let review = FlowEntry {
        land_hold: LandHoldEdit::NothingToLand,
        ..entry(6, "a review", FlowStatus::Running, FlowStageKind::Review)
    };
    let left_open = FlowEntry {
        land_hold: LandHoldEdit::Fixed,
        ..building(7, "left open")
    };
    let mut flows = chained();
    flows.extend([landing_now, review, left_open]);
    let orders = [order(&Machine::Local, 40, OvernightOrderState::Queued)];
    let landings = [(
        Machine::Local,
        landed(80, Some("landed today"), "/w/issue-80", HOUR),
    )];
    let shown = board_with(&flows, &orders, &landings, false);
    for (title, key, why) in [
        (CUT, 'a', "only a queued flow can start after another"),
        ("lands now", 'A', "landing already"),
        ("a review", 'A', "is a review"),
        ("left open", 'A', "leaves its pull request open"),
        ("acme/lune #40", 'a', "has no flow yet"),
        ("landed today", 'A', "has already landed"),
    ] {
        let mut pane = pane_of(shown.clone());
        select(&mut pane, title);
        let said = told(press(&mut pane, KeyCode::Char(key)));
        assert!(said.contains(why), "{title}: {said}");
    }
    for (title, why) in [
        ("a review", "is a review"),
        ("acme/lune #40", "has no flow yet"),
        ("landed today", "nothing to wait for"),
        (HOOK, "can't wait on itself"),
    ] {
        let mut pane = pane_of(shown.clone());
        select(&mut pane, HOOK);
        press(&mut pane, KeyCode::Char('a'));
        select(&mut pane, title);
        let said = told(press(&mut pane, KeyCode::Enter));
        assert!(said.contains(why), "{title}: {said}");
        assert!(
            text(&drawn(&mut pane, 200, 40)).contains('◆'),
            "it still points"
        );
    }
}

#[test]
fn a_flow_that_leaves_its_pull_request_open_is_awaited_by_that_pull_request() {
    let left_open = |pull_request| FlowEntry {
        land_hold: LandHoldEdit::Fixed,
        pull_request,
        ..building(7, "left open")
    };
    let finished = |pull_request| FlowEntry {
        pull_request,
        ..entry(7, "left open", FlowStatus::PrOpen, FlowStageKind::Review)
    };
    let link = pull("acme/lune", 9);
    for (without, with) in [
        (left_open(None), left_open(Some(link.clone()))),
        (finished(None), finished(Some(link.clone()))),
    ] {
        let here = queued(1, "a near one", 1);
        let mut pane = pane_of(board(&[here.clone(), without]));
        select(&mut pane, "a near one");
        press(&mut pane, KeyCode::Char('a'));
        select(&mut pane, "left open");
        let shown = text(&drawn(&mut pane, 200, 40));
        assert!(!shown.contains("Enter set it"), "{shown}");
        let said = told(press(&mut pane, KeyCode::Enter));
        assert!(said.contains("doesn't land by itself"), "{said}");

        pane.show(Arc::new(board(&[here, with])), SpinnerFrame::REST);
        let asks = asked(press(&mut pane, KeyCode::Enter));
        let request = asks.change.request();
        assert!(
            matches!(
                &request.hold,
                Some(luned::api::set_flow_hold_request::Hold::StartAfter(
                    luned::api::FlowTarget {
                        target: Some(luned::api::flow_target::Target::PrUrl(url)),
                    }
                )) if url == link.url()
            ),
            "{request:?}"
        );
    }
}

#[test]
fn a_flow_awaited_by_the_pull_request_it_left_open_is_still_its_own_node() {
    let flows = [
        FlowEntry {
            pull_request: Some(pull("acme/lune", 9)),
            ..entry(7, "left open", FlowStatus::PrOpen, FlowStageKind::Review)
        },
        FlowEntry {
            start_after: Some(after_pull("acme/lune", 9)),
            ..queued(1, "a near one", 1)
        },
    ];
    let shown = board(&flows);
    let labels: Vec<_> = shown.chart.nodes.iter().map(|it| &it.label).collect();
    assert_eq!(labels, ["#1", "#7"]);
}

#[test]
fn a_flow_that_stopped_while_landing_is_still_the_one_that_lands() {
    let stopped = [
        paused(PauseReason::ChecksTimedOut),
        FlowStatus::ConfirmMerge,
        FlowStatus::Running,
    ];
    for status in stopped {
        let landing = FlowEntry {
            land_hold: LandHoldEdit::Fixed,
            landing: false,
            pull_request: Some(pull("acme/lune", 9)),
            ..entry(7, "stopped landing", status, FlowStageKind::Land)
        };
        let mut pane = pane_of(board(&[queued(1, "a near one", 1), landing]));
        select(&mut pane, "stopped landing");
        let said = told(press(&mut pane, KeyCode::Char('A')));
        assert!(said.contains("is landing already"), "{status:?}: {said}");

        select(&mut pane, "a near one");
        press(&mut pane, KeyCode::Char('a'));
        select(&mut pane, "stopped landing");
        let after = asked(press(&mut pane, KeyCode::Enter)).change.after;
        let asked = after.unwrap().asked();
        assert_eq!(asked, AskedDependency::Worktree(wt(7)), "{status:?}");
    }
}

#[test]
fn a_pull_request_is_the_flow_that_lands_it_before_one_that_left_it_open() {
    let link = pull("acme/lune", 9);
    let left_open = FlowEntry {
        pull_request: Some(link.clone()),
        ..entry(7, "left open", FlowStatus::PrOpen, FlowStageKind::Review)
    };
    let lands = FlowEntry {
        on: Machine::Remote("box".parse().unwrap()),
        pull_request: Some(link),
        ..building(8, "lands it")
    };
    let waits = FlowEntry {
        start_after: Some(after_pull("acme/lune", 9)),
        ..queued(1, "a near one", 1)
    };
    let shown = board(&[left_open, lands, waits]);
    let labels: Vec<_> = shown.chart.nodes.iter().map(|it| &it.label).collect();
    assert_eq!(labels, ["#1", "#8"]);
}

#[test]
fn a_queued_review_is_not_offered_a_flow_to_start_after() {
    let review = FlowEntry {
        land_hold: LandHoldEdit::NothingToLand,
        ..queued(1, "a queued review", 1)
    };
    let mut pane = pane_of(board(&[review, building(2, "the other")]));
    select(&mut pane, "a queued review");
    let said = told(press(&mut pane, KeyCode::Char('a')));
    assert!(said.contains("only a ship flow"), "{said}");
}

#[test]
fn a_flow_whose_target_was_aborted_before_it_started_takes_a_new_one() {
    let not_started = FlowEntry {
        up_next: None,
        status: paused(PauseReason::StartAfterFailed),
        ..queued(1, "never started", 1)
    };
    let mut pane = pane_of(board(&[not_started, building(2, "the other")]));
    select(&mut pane, "never started");
    assert_eq!(press(&mut pane, KeyCode::Char('a')), BoardAction::Redraw);
    select(&mut pane, "the other");
    let asks = asked(press(&mut pane, KeyCode::Enter));
    assert_eq!(
        (asks.change.worktree, asks.change.waits),
        (wt(1), Waits::ToStart)
    );
}

#[test]
fn a_wait_that_ended_by_itself_is_not_cleared_again() {
    let mut flows = chained();
    flows[1].land_after = after_flow(1701);
    let mut pane = pane_of(board(&flows));
    select(&mut pane, ORDER);
    assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);
    flows[1].land_after = None;
    flows[1].land_hold = LandHoldEdit::HeldByHand;
    pane.show(Arc::new(board(&flows)), SpinnerFrame::REST);
    let said = told(press(&mut pane, KeyCode::Char('A')));
    assert!(
        said.contains("lands after no other flow"),
        "a hold set by hand stays: {said}"
    );
}

#[test]
fn a_circle_is_refused_before_anything_is_sent() {
    for mut pane in both() {
        for key in ['a', 'A'] {
            select(&mut pane, ORDER);
            press(&mut pane, KeyCode::Char(key));
            select(&mut pane, DRAW);
            let shown = text(&drawn(&mut pane, 200, 40));
            assert!(shown.contains("so neither would go first"), "{shown}");
            assert!(!shown.contains("Enter set it"), "{shown}");
            let said = told(press(&mut pane, KeyCode::Enter));
            assert!(
                said.contains("Draw ship flows as a board already waits on Order"),
                "{said}"
            );
            press(&mut pane, KeyCode::Esc);
        }
        select(&mut pane, HOOK);
        press(&mut pane, KeyCode::Char('A'));
        select(&mut pane, DRAW);
        asked(press(&mut pane, KeyCode::Enter));
    }
    let through_a_link = [
        FlowEntry {
            pull_request: Some(pull("acme/lune", 1)),
            ..building(1, "here")
        },
        FlowEntry {
            on: far("mac"),
            pull_request: Some(pull("acme/lune", 2)),
            land_after: Some(after_pull("acme/lune", 1)),
            ..building(2, "there")
        },
    ];
    let mut pane = chart_pane(board_with(&through_a_link, &[], &[], true));
    select(&mut pane, "here");
    press(&mut pane, KeyCode::Char('A'));
    select(&mut pane, "there");
    let said = told(press(&mut pane, KeyCode::Enter));
    assert!(said.contains("there already waits on here"), "{said}");
}

#[test]
fn a_flow_on_another_machine_is_named_by_its_pull_request() {
    let there = |pull_request| FlowEntry {
        on: far("mac"),
        pull_request,
        ..building(2, "the far one")
    };
    let here = queued(1, "a near one", 1);
    let shown = board_with(&[here.clone(), there(None)], &[], &[], true);
    let mut pane = pane_of(shown);
    select(&mut pane, "a near one");
    press(&mut pane, KeyCode::Char('a'));
    select(&mut pane, "the far one");
    let said = told(press(&mut pane, KeyCode::Enter));
    assert!(said.contains("on another machine"), "{said}");

    let link = pull("acme/lune", 9);
    let shown = board_with(&[here, there(Some(link.clone()))], &[], &[], true);
    pane.show(Arc::new(shown), SpinnerFrame::REST);
    let asks = asked(press(&mut pane, KeyCode::Enter));
    let after = asks.change.after.unwrap();
    assert_eq!(after.asked(), AskedDependency::Pr(link));
    assert_eq!(after.shown(), after_pull("acme/lune", 9));
}

#[test]
fn a_pull_request_without_a_flow_can_be_pointed_at() {
    let mut flows = chained();
    flows[4].land_after = Some(after_pull("acme/widget", 12));
    let mut pane = chart_pane(board(&flows));
    select(&mut pane, HOOK);
    press(&mut pane, KeyCode::Char('a'));
    let spot = spot_of(&drawn(&mut pane, 200, 40), "!12");
    mouse(&mut pane, DOWN, spot, moment());
    let shown = text(&drawn(&mut pane, 200, 40));
    assert!(shown.contains("starts after !12 in acme/widget"), "{shown}");
    let asks = asked(press(&mut pane, KeyCode::Enter));
    let after = asks.change.after.unwrap();
    assert_eq!(after.asked(), AskedDependency::Pr(pull("acme/widget", 12)));

    mouse(&mut pane, DOWN, spot, moment());
    for key in ['a', 'A', 'x'] {
        let said = told(press(&mut pane, KeyCode::Char(key)));
        assert!(said.contains("no flow runs for it here"), "{said}");
    }
}

#[test]
fn x_clears_the_one_wait_and_asks_which_of_two() {
    let two = || {
        let mut flows = chained();
        flows[1].land_after = after_flow(1701);
        flows
    };
    for mut pane in [pane_of(board(&two())), chart_pane(board(&two()))] {
        select(&mut pane, DRAW);
        let asks = asked(press(&mut pane, KeyCode::Char('x')));
        assert_eq!(
            (asks.change.waits, asks.change.after),
            (Waits::ToStart, None)
        );
        select(&mut pane, CUT);
        let asks = asked(press(&mut pane, KeyCode::Char('x')));
        assert_eq!(
            (asks.change.waits, asks.change.after),
            (Waits::ToLand, None)
        );
        select(&mut pane, HOOK);
        let said = told(press(&mut pane, KeyCode::Char('x')));
        assert!(said.contains("waits on no flow"), "{said}");

        for (key, waits) in [('a', Waits::ToStart), ('A', Waits::ToLand)] {
            select(&mut pane, ORDER);
            assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);
            let shown = footer(&mut pane);
            assert!(
                shown.contains("Which wait of Order ship flows by priority ends?"),
                "{shown}"
            );
            assert!(shown.contains("a starts after #1602"), "{shown}");
            assert!(shown.contains("A lands after #1701"), "{shown}");
            let asks = asked(press(&mut pane, KeyCode::Char(key)));
            assert_eq!((asks.change.worktree, asks.change.waits), (wt(1603), waits));
            assert_eq!(asks.change.after, None);
        }
        select(&mut pane, ORDER);
        press(&mut pane, KeyCode::Char('x'));
        assert_eq!(press(&mut pane, KeyCode::Esc), BoardAction::Redraw);
        assert!(!text(&drawn(&mut pane, 200, 40)).contains("Which wait"));
    }
}

#[test]
fn pointing_ends_when_the_flow_it_starts_from_leaves() {
    let mut pane = pane_of(board(&chained()));
    select(&mut pane, HOOK);
    press(&mut pane, KeyCode::Char('a'));
    select(&mut pane, SERVE);
    let left: Vec<_> = chained().into_iter().take(5).collect();
    pane.show(Arc::new(board(&left)), SpinnerFrame::REST);
    assert!(!text(&drawn(&mut pane, 200, 40)).contains('◆'));
}

#[test]
fn pointing_follows_the_single_key_shortcuts() {
    let pressed = |pane: &mut BoardPane, c, modifiers, mode| {
        pane.key(&KeyEvent::new(KeyCode::Char(c), modifiers), mode)
    };
    let mut pane = pane_of(board(&chained()));
    select(&mut pane, HOOK);
    let off = SingleKeyShortcuts::Disabled;
    for key in ['a', 'A', 'x'] {
        let action = pressed(&mut pane, key, KeyModifiers::NONE, off);
        assert_eq!(action, BoardAction::None, "{key}");
    }
    let alt = SingleKeyShortcuts::Alt;
    assert_eq!(
        pressed(&mut pane, 'a', KeyModifiers::NONE, alt),
        BoardAction::None
    );
    let action = pressed(&mut pane, 'a', KeyModifiers::ALT, alt);
    assert_eq!(action, BoardAction::Redraw);
    let area = Rect::new(0, 0, 200, 40);
    let mut buffer = Buffer::empty(area);
    let _ = pane.draw(&mut buffer, area, true, alt);
    assert!(text(&buffer).contains("Alt a"), "{}", text(&buffer));
}

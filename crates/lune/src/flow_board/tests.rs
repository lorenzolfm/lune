mod chart;
mod layout;
mod points;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use lune_domain::agent::Harness;
use lune_domain::flows::{
    DependencySummary, FlowLabel, FlowPlace, FlowStageKind, FlowStatus, FlowTitle, LandingPlace,
    LandingTurn, MoveTo, PauseReason,
};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::{GitHubIssuePage, PullPage};
use luned::api::JournalEvent;
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::model::{At, Column, Line};
use super::render::Frame;
use super::{Board, BoardAction, BoardPane, BoardTab, CardKey, LANDED_KIND, Landed, Opens, Source};
use crate::flow_moves::FlowMove;
use crate::machines::Machine;
use crate::moonlight;
use crate::sections::{
    FlowEntry, LandHoldEdit, OvernightOrderEntry, OvernightOrderState, Relation,
};
use crate::sidebar::{self, Place, SpinnerFrame, WorktreePlace};

const HOUR: u64 = 3600;

fn wall() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_hours(500_012)
}

fn before(secs: u64) -> SystemTime {
    wall() - Duration::from_secs(secs)
}

fn wt(id: u64) -> WorktreeId {
    WorktreeId::of(id).unwrap()
}

fn far(name: &str) -> Machine {
    Machine::Remote(name.parse().unwrap())
}

fn number(number: u32) -> NonZeroU32 {
    NonZeroU32::new(number).unwrap()
}

fn entry(id: u64, title: &str, status: FlowStatus, kind: FlowStageKind) -> FlowEntry {
    let at = WorktreePlace {
        project: sidebar::ProjectRow::new("lune", 1),
        worktree: wt(id),
    };
    let (step, stage) = match kind {
        FlowStageKind::Implement => ("1/4", "implement"),
        FlowStageKind::Review => ("2/4", "tigerstyle"),
        FlowStageKind::Land => ("4/4", "land"),
    };
    FlowEntry {
        harness: Some(Harness::ClaudeCode),
        harness_next: None,
        on: Machine::Local,
        machine: None,
        go: Place::Worktree(at.clone()),
        at,
        project: "lune".to_owned(),
        name: format!("issue-{id}"),
        title: Some(FlowTitle::folded(title).unwrap()),
        step: step.to_owned(),
        stage: stage.to_owned(),
        badge: format!("{step} {stage}"),
        detail: None,
        limit_resets_at: None,
        status,
        landing: kind == FlowStageKind::Land,
        since: Some(before(12 * 60)),
        up_next: None,
        order_of: None,
        start_after: None,
        land_after: None,
        waited_on_by: 0,
        folder: Dir::parse(&format!("/w/issue-{id}")).unwrap(),
        stage_kind: Some(kind),
        reviews: kind == FlowStageKind::Review,
        place: None,
        label: Some(FlowLabel::parse("label", &format!("#{id}")).unwrap()),
        land_hold: LandHoldEdit::Free,
        pull_request: None,
        verdict: format!("{step} {stage}"),
        notes: Vec::new(),
    }
}

fn building(id: u64, title: &str) -> FlowEntry {
    entry(id, title, FlowStatus::Running, FlowStageKind::Implement)
}

fn queued(id: u64, title: &str, place: u32) -> FlowEntry {
    FlowEntry {
        place: Some(FlowPlace::Start(number(place))),
        up_next: Some(number(place)),
        verdict: "queued".to_owned(),
        detail: Some("starts next in lune".to_owned()),
        ..entry(id, title, FlowStatus::Queued, FlowStageKind::Implement)
    }
}

fn landing(id: u64, title: &str, line: &str, place: u32, turn: LandingTurn) -> FlowEntry {
    FlowEntry {
        place: Some(FlowPlace::Landing(LandingPlace {
            line: line.to_owned(),
            number: number(place),
            turn,
        })),
        verdict: "4/4 CI".to_owned(),
        ..entry(id, title, FlowStatus::Running, FlowStageKind::Land)
    }
}

fn paused(reason: PauseReason) -> FlowStatus {
    FlowStatus::Paused {
        reason,
        taken_over: false,
        notice_dismissed: false,
    }
}

fn pull(repository: &str, number: u64) -> PullPage {
    PullPage::parse(&format!("https://github.com/{repository}/pull/{number}")).unwrap()
}

fn landed(number: u64, title: Option<&str>, folder: &str, secs_ago: u64) -> Landed {
    Landed {
        at: before(secs_ago),
        pr: pull("acme/lune", number),
        title: title.map(ToOwned::to_owned),
        project: Some("lune".to_owned()),
        folder: Some(folder.to_owned()),
    }
}

fn board_with(
    flows: &[FlowEntry],
    orders: &[OvernightOrderEntry],
    landings: &[(Machine, Landed)],
    many_machines: bool,
) -> Board {
    Board::of(&Source {
        flows: flows.iter().collect(),
        orders: orders.iter().collect(),
        landed: landings.iter().map(|(on, landed)| (on, landed)).collect(),
        project: None,
        this: "desk",
        many_machines,
        day_from: before(12 * HOUR),
        wall: wall(),
    })
}

fn board(flows: &[FlowEntry]) -> Board {
    board_with(flows, &[], &[], false)
}

fn titles(board: &Board, column: Column) -> Vec<&str> {
    let cards = board.lane(column).cards();
    cards.map(|card| card.title.as_str()).collect()
}

fn numbers(board: &Board, column: Column) -> Vec<Option<u32>> {
    let cards = board.lane(column).cards();
    cards.map(|card| card.number.map(NonZeroU32::get)).collect()
}

fn place(column: Column, group: usize, index: usize) -> At {
    At {
        column,
        group,
        index,
    }
}

fn pane_of(board: Board) -> BoardPane {
    let mut pane = BoardPane::default();
    pane.show(Arc::new(board), SpinnerFrame::REST);
    pane
}

fn drawn(pane: &mut BoardPane, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    let _ = pane.draw(&mut buffer, area, true, SingleKeyShortcuts::Enabled);
    buffer
}

fn lines(buffer: &Buffer) -> Vec<String> {
    let area = buffer.area;
    (area.top()..area.bottom())
        .map(|y| {
            let row = (area.left()..area.right()).map(|x| buffer[(x, y)].symbol());
            row.collect::<String>().trim_end().to_owned()
        })
        .collect()
}

fn text(buffer: &Buffer) -> String {
    lines(buffer).join("\n")
}

fn spot_of(buffer: &Buffer, said: &str) -> Position {
    let shown = lines(buffer);
    let y = shown.iter().position(|line| line.contains(said));
    let y = y.unwrap_or_else(|| panic!("{said:?} is not in\n{}", shown.join("\n")));
    let bytes = shown[y].find(said).unwrap();
    let x = shown[y][..bytes].chars().count();
    Position::new(u16::try_from(x).unwrap(), u16::try_from(y).unwrap())
}

fn press(pane: &mut BoardPane, code: KeyCode) -> BoardAction {
    let modifiers = match code {
        KeyCode::Char(c) if c.is_ascii_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::NONE,
    };
    pane.key(&KeyEvent::new(code, modifiers), SingleKeyShortcuts::Enabled)
}

fn moment() -> Instant {
    Instant::now()
}

fn soon_after(now: Instant) -> Instant {
    now + Duration::from_millis(100)
}

fn a_second_after(since: SystemTime) -> SystemTime {
    since + Duration::from_secs(1)
}

fn mouse(pane: &mut BoardPane, kind: MouseEventKind, at: Position, now: Instant) -> BoardAction {
    let event = MouseEvent {
        kind,
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    };
    pane.mouse(event, at, now)
}

const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

fn selected(pane: &BoardPane) -> &str {
    &pane.selected().expect("a card is selected").title
}

fn every_status() -> Vec<FlowStatus> {
    let mut statuses = vec![
        FlowStatus::Queued,
        FlowStatus::Running,
        FlowStatus::StoppingForTakeOver,
        FlowStatus::WaitingInteractive,
        FlowStatus::ConfirmMerge,
        FlowStatus::Merged,
        FlowStatus::PrOpen,
        FlowStatus::Reviewed,
    ];
    for notice_dismissed in [false, true] {
        statuses.push(FlowStatus::Held { notice_dismissed });
        for reason in PauseReason::ALL {
            for taken_over in [false, true] {
                statuses.push(FlowStatus::Paused {
                    reason,
                    taken_over,
                    notice_dismissed,
                });
            }
        }
    }
    statuses
}

#[test]
fn every_status_and_stage_kind_has_one_column_whatever_the_stage_is_called() {
    for (kind, column) in [
        (FlowStageKind::Implement, Column::Building),
        (FlowStageKind::Review, Column::Review),
        (FlowStageKind::Land, Column::Landing),
    ] {
        for label in ["implement", "review", "land", "polish it", "修复"] {
            for status in every_status() {
                let mut flow = entry(1, "a flow", status, kind);
                label.clone_into(&mut flow.stage);
                flow.reviews = !flow.reviews;
                let wanted = match status {
                    FlowStatus::Queued => Column::UpNext,
                    FlowStatus::Merged | FlowStatus::PrOpen | FlowStatus::Reviewed => Column::Done,
                    FlowStatus::Held { .. } | FlowStatus::ConfirmMerge => Column::Landing,
                    FlowStatus::Running
                    | FlowStatus::StoppingForTakeOver
                    | FlowStatus::WaitingInteractive
                    | FlowStatus::Paused { .. } => column,
                };
                assert_eq!(Column::of(&flow), wanted, "{label} {kind:?} {status:?}");
                let shown = board(std::slice::from_ref(&flow));
                let count: usize = Column::ALL.iter().map(|it| shown.lane(*it).count()).sum();
                assert_eq!(count, 1, "{label} {kind:?} {status:?} shows once");
            }
        }
    }
}

#[test]
fn a_luned_that_sends_no_kind_and_no_places_still_fills_the_columns() {
    let old = |flow: FlowEntry| FlowEntry {
        stage_kind: None,
        place: None,
        ..flow
    };
    let flows = [
        old(queued(1, "first", 1)),
        old(queued(2, "second", 2)),
        old(building(3, "builds")),
        old(entry(
            4,
            "is reviewed",
            FlowStatus::Running,
            FlowStageKind::Review,
        )),
        old(landing(5, "lands", "acme/lune", 1, LandingTurn::Holds)),
        old(FlowEntry {
            landing: false,
            ..entry(
                6,
                "failed to merge",
                paused(PauseReason::MergeFailed),
                FlowStageKind::Land,
            )
        }),
        old(entry(
            7,
            "asks to merge",
            FlowStatus::ConfirmMerge,
            FlowStageKind::Land,
        )),
    ];
    let shown = board(&flows);
    assert_eq!(titles(&shown, Column::UpNext), ["first", "second"]);
    assert_eq!(numbers(&shown, Column::UpNext), [Some(1), Some(2)]);
    assert_eq!(titles(&shown, Column::Building), ["builds"]);
    assert_eq!(titles(&shown, Column::Review), ["is reviewed"]);
    let lands = titles(&shown, Column::Landing);
    assert_eq!(BTreeSet::from_iter(lands).len(), 3);
    assert_eq!(numbers(&shown, Column::Landing), [None; 3]);
    let first = shown.places_in(Column::Landing).next().unwrap().0;
    let why = shown.step(first, 1).unwrap_err();
    assert!(why.contains("too old"), "{why}");
}

#[test]
fn up_next_keeps_the_order_and_a_paused_flow_keeps_its_place_there() {
    let held_up = FlowEntry {
        status: paused(PauseReason::UserPaused),
        up_next: None,
        ..queued(2, "paused in the queue", 2)
    };
    let third = FlowEntry {
        up_next: Some(number(2)),
        ..queued(3, "third", 3)
    };
    let shown = board(&[third, held_up, queued(1, "first", 1)]);
    assert_eq!(
        titles(&shown, Column::UpNext),
        ["first", "paused in the queue", "third"]
    );
    assert_eq!(numbers(&shown, Column::UpNext), [Some(1), None, Some(2)]);
    assert_eq!(shown.need_you, 1);
    assert_eq!(shown.lane(Column::Building).count(), 0);
}

#[test]
fn a_flow_that_needs_you_stays_in_its_column_and_moves_to_the_top_of_it() {
    let flows = [
        building(1, "builds"),
        entry(
            2,
            "asks you",
            paused(PauseReason::StepFailed),
            FlowStageKind::Implement,
        ),
        entry(3, "reviews", FlowStatus::Running, FlowStageKind::Review),
        entry(
            4,
            "waits for you",
            FlowStatus::WaitingInteractive,
            FlowStageKind::Review,
        ),
        landing(5, "lands", "acme/lune", 1, LandingTurn::Holds),
        FlowEntry {
            status: paused(PauseReason::MergeFailed),
            ..landing(6, "failed", "acme/lune", 2, LandingTurn::Waits)
        },
    ];
    let shown = board(&flows);
    assert_eq!(titles(&shown, Column::Building), ["asks you", "builds"]);
    assert_eq!(titles(&shown, Column::Review), ["waits for you", "reviews"]);
    assert_eq!(
        titles(&shown, Column::Landing),
        ["lands", "failed"],
        "the landing order is the priority, so a card keeps its place"
    );
    assert_eq!((shown.flows, shown.need_you), (6, 3));
}

#[test]
fn each_repository_numbers_its_own_landings_and_says_who_holds_the_turn() {
    let flows = [
        landing(1, "widget second", "acme/widget", 2, LandingTurn::Waits),
        landing(2, "lune first", "acme/lune", 1, LandingTurn::Holds),
        landing(3, "widget first", "acme/widget", 1, LandingTurn::Holds),
        landing(4, "lune third", "acme/lune", 3, LandingTurn::Waits),
        landing(5, "lune second", "acme/lune", 2, LandingTurn::WithHolder),
    ];
    let shown = board(&flows);
    let lane = shown.lane(Column::Landing);
    let labels: Vec<_> = lane.groups.iter().map(|it| it.label.as_deref()).collect();
    assert_eq!(labels, [Some("lune"), Some("widget")]);
    assert_eq!(
        numbers(&shown, Column::Landing),
        [Some(1), Some(2), Some(3), Some(1), Some(2)]
    );
    let holders = lane
        .cards()
        .filter(|it| it.turn == Some(LandingTurn::Holds));
    let holders: Vec<_> = holders.map(|card| card.title.as_str()).collect();
    assert_eq!(holders, ["lune first", "widget first"]);

    let one = board(&flows[3..]);
    assert_eq!(one.lane(Column::Landing).groups[0].label, None);
    let forks = board(&[
        landing(1, "one", "acme/lune", 1, LandingTurn::Holds),
        landing(2, "other", "corp/lune", 1, LandingTurn::Holds),
    ]);
    let lane = forks.lane(Column::Landing);
    let labels: Vec<_> = lane.groups.iter().map(|it| it.label.as_deref()).collect();
    assert_eq!(labels, [Some("acme/lune"), Some("corp/lune")]);
}

#[test]
fn done_today_shows_each_landed_pull_request_once_and_the_ones_without_a_worktree() {
    let merged = |id: u64, title: &str, secs| FlowEntry {
        since: Some(before(secs)),
        verdict: "merged".to_owned(),
        pull_request: Some(pull("Acme/Lune", id)),
        ..entry(id, title, FlowStatus::Merged, FlowStageKind::Land)
    };
    let flows = [
        merged(7, "still has its worktree", HOUR),
        FlowEntry {
            pull_request: None,
            ..merged(8, "lost its pull request", 2 * HOUR)
        },
        FlowEntry {
            verdict: "reviewed".to_owned(),
            since: Some(before(3 * HOUR)),
            ..entry(
                9,
                "only reviewed",
                FlowStatus::Reviewed,
                FlowStageKind::Review,
            )
        },
        merged(6, "yesterday", 20 * HOUR),
    ];
    let here = |landed| (Machine::Local, landed);
    let landings = [
        here(landed(
            7,
            Some("still has its worktree"),
            "/w/issue-7",
            HOUR,
        )),
        here(landed(
            8,
            Some("lost its pull request"),
            "/w/issue-8",
            2 * HOUR,
        )),
        here(landed(
            5,
            Some("its worktree is gone"),
            "/w/issue-5",
            90 * 60,
        )),
        here(landed(
            5,
            Some("its worktree is gone"),
            "/w/issue-5",
            80 * 60,
        )),
        here(landed(4, None, "/w/untitled", 5 * HOUR)),
        here(landed(3, Some("landed yesterday"), "/w/issue-3", 13 * HOUR)),
    ];
    let shown = board_with(&flows, &[], &landings, false);
    assert_eq!(
        titles(&shown, Column::Done),
        [
            "still has its worktree",
            "its worktree is gone",
            "lost its pull request",
            "only reviewed",
            "untitled"
        ]
    );
    let opens = |title: &str| {
        let mut cards = shown.lane(Column::Done).cards();
        let card = cards.find(|card| card.title == title).unwrap();
        match &card.opens {
            Opens::Browse(link) => link.url(),
            Opens::Go { .. } => "its worktree".to_owned(),
        }
    };
    for (title, number) in [
        ("still has its worktree", 7),
        ("its worktree is gone", 5),
        ("lost its pull request", 8),
        ("untitled", 4),
    ] {
        let url = opens(title).to_ascii_lowercase();
        assert!(url.ends_with(&format!("acme/lune/pull/{number}")), "{url}");
    }
    assert_eq!(opens("only reviewed"), "its worktree");
    assert_eq!(shown.flows, 0, "a finished flow is none of the flows");
}

#[test]
fn a_landing_is_read_from_its_journal_event_and_nothing_else_is() {
    let event = JournalEvent {
        at: Some(before(60).into()),
        kind: LANDED_KIND.to_owned(),
        pr: Some("https://github.com/acme/lune/pull/9".to_owned()),
        title: Some("Two\nlines".to_owned()),
        project: Some("lune".to_owned()),
        worktree: Some("/w/issue-9".to_owned()),
        ..JournalEvent::default()
    };
    let read = Landed::of_api(&event).unwrap();
    assert_eq!(read.title.as_deref(), Some("Two lines"));
    assert_eq!(
        (read.at, read.pr.number().get()),
        (before(60), NonZeroU32::new(9).unwrap())
    );
    let other = |change: fn(&mut JournalEvent)| {
        let mut other = event.clone();
        change(&mut other);
        Landed::of_api(&other)
    };
    assert_eq!(other(|it| "flow_paused".clone_into(&mut it.kind)), None);
    assert_eq!(other(|it| it.at = None), None);
    assert_eq!(other(|it| it.pr = None), None);
    assert_eq!(other(|it| it.pr = Some("no page".to_owned())), None);
    assert_eq!(other(|it| it.title = None).unwrap().title, None);
}

fn order(on: &Machine, issue: u64, state: OvernightOrderState) -> OvernightOrderEntry {
    OvernightOrderEntry {
        on: on.clone(),
        repo: "/w/lune".to_owned(),
        issue: GitHubIssuePage::parse(&format!("https://github.com/acme/lune/issues/{issue}"))
            .unwrap(),
        night: "tonight".to_owned(),
        state,
    }
}

#[test]
fn up_next_groups_each_machine_and_puts_the_overnight_queue_last_under_its_own_label() {
    let mac = far("mac");
    let there = FlowEntry {
        on: mac.clone(),
        order_of: Some("mac".to_owned()),
        ..queued(1, "there", 1)
    };
    let here = FlowEntry {
        order_of: Some("desk".to_owned()),
        ..queued(1, "here", 1)
    };
    let orders = [order(&Machine::Local, 40, OvernightOrderState::Queued)];
    let shown = board_with(&[there, here], &orders, &[], true);
    let groups = &shown.lane(Column::UpNext).groups;
    let labels: Vec<_> = groups.iter().map(|it| it.label.as_deref()).collect();
    assert_eq!(
        labels,
        [Some("desk"), Some("mac"), Some("Overnight on desk")]
    );
    assert!(matches!(groups[2].line, Line::Overnight(Machine::Local)));

    let from = place(Column::UpNext, 0, 0);
    let refused = |to| shown.drop_at(from, to).unwrap_err();
    assert!(refused(place(Column::UpNext, 1, 0)).contains("each machine"));
    assert!(refused(place(Column::UpNext, 2, 0)).contains("overnight"));
    let why = shown.step(place(Column::UpNext, 2, 0), -1).unwrap_err();
    assert!(why.contains("overnight"), "{why}");

    let alone = board_with(&[queued(1, "here", 1)], &orders, &[], false);
    let groups = &alone.lane(Column::UpNext).groups;
    let labels: Vec<_> = groups.iter().map(|it| it.label.as_deref()).collect();
    assert_eq!(labels, [None, Some("Overnight")]);
}

#[test]
fn a_move_goes_beside_its_neighbour_and_never_passes_the_holder() {
    let flows = [
        queued(1, "one", 1),
        queued(2, "two", 2),
        queued(3, "three", 3),
        landing(4, "holder", "acme/lune", 1, LandingTurn::Holds),
        landing(5, "rider", "acme/lune", 2, LandingTurn::WithHolder),
        landing(6, "waits", "acme/lune", 3, LandingTurn::Waits),
        landing(7, "last", "acme/lune", 4, LandingTurn::Waits),
        landing(8, "elsewhere", "acme/widget", 1, LandingTurn::Waits),
        building(9, "builds"),
    ];
    let shown = board(&flows);
    let moved = |worktree, to| {
        Some(super::Asks {
            on: Machine::Local,
            asked: FlowMove {
                worktree: wt(worktree),
                to,
            },
        })
    };
    let next = |index| place(Column::UpNext, 0, index);
    assert_eq!(shown.step(next(1), -1), Ok(moved(2, MoveTo::Before(wt(1)))));
    assert_eq!(shown.step(next(1), 1), Ok(moved(2, MoveTo::After(wt(3)))));
    assert_eq!(shown.step(next(0), -1), Ok(None));
    assert_eq!(shown.step(next(2), 1), Ok(None));
    assert_eq!(
        shown.drop_at(next(0), next(3)),
        Ok(moved(1, MoveTo::After(wt(3))))
    );
    assert_eq!(
        shown.drop_at(next(2), next(0)),
        Ok(moved(3, MoveTo::Before(wt(1))))
    );
    for still in [1, 2] {
        assert_eq!(shown.drop_at(next(1), next(still)), Ok(None));
    }

    let lands = |index| place(Column::Landing, 0, index);
    assert!(
        shown
            .step(lands(0), 1)
            .unwrap_err()
            .contains("holds the landing turn")
    );
    assert!(shown.step(lands(1), 1).unwrap_err().contains("together"));
    assert!(
        shown
            .step(lands(2), -1)
            .unwrap_err()
            .contains("never takes")
    );
    assert!(
        shown
            .drop_at(lands(3), lands(0))
            .unwrap_err()
            .contains("never takes")
    );
    assert_eq!(
        shown.drop_at(lands(3), lands(2)),
        Ok(moved(7, MoveTo::Before(wt(6))))
    );
    let elsewhere = place(Column::Landing, 1, 0);
    assert!(
        shown
            .drop_at(lands(3), elsewhere)
            .unwrap_err()
            .contains("each repository")
    );
    assert!(
        shown
            .drop_at(lands(3), next(0))
            .unwrap_err()
            .contains("changes column by itself")
    );
    let builds = place(Column::Building, 0, 0);
    assert!(
        shown
            .step(builds, 1)
            .unwrap_err()
            .contains("Up next and Landing")
    );
}

fn busy() -> Vec<FlowEntry> {
    let awaited = DependencySummary {
        target: "Say why a pane is dead".to_owned(),
        worktree: Some(wt(3)),
        pull: None,
    };
    vec![
        queued(1, "Copy sessions between two machines", 1),
        FlowEntry {
            start_after: Some(awaited),
            detail: Some("starts after Say why a pane is dead".to_owned()),
            harness: Some(Harness::Codex),
            project: "garimpo".to_owned(),
            ..queued(2, "Show the tray on the Mac", 2)
        },
        FlowEntry {
            waited_on_by: 1,
            ..building(3, "Say why a pane is dead")
        },
        FlowEntry {
            detail: Some("the working tree has changes nobody committed".to_owned()),
            verdict: "1/4 paused: dirty tree".to_owned(),
            ..entry(
                4,
                "Rename a branch from the menu",
                paused(PauseReason::DirtyTree),
                FlowStageKind::Implement,
            )
        },
        entry(
            5,
            "Keep the tab bar on narrow screens",
            FlowStatus::Running,
            FlowStageKind::Review,
        ),
        landing(
            6,
            "Read previews with the mux screen",
            "acme/lune",
            1,
            LandingTurn::Holds,
        ),
        landing(
            7,
            "Drop the old browser views",
            "acme/lune",
            2,
            LandingTurn::Waits,
        ),
    ]
}

fn busy_board() -> Board {
    let landings = [(
        Machine::Local,
        landed(80, Some("Copy rich text from the TUI"), "/w/issue-80", HOUR),
    )];
    board_with(&busy(), &[], &landings, false)
}

#[test]
fn a_wide_board_shows_every_column_side_by_side_with_whole_titles() {
    let mut pane = pane_of(busy_board());
    let buffer = drawn(&mut pane, 200, 40);
    let shown = lines(&buffer);
    assert!(
        shown[0].contains("▸ Board    Dependencies    all projects"),
        "{}",
        shown[0]
    );
    assert!(shown[0].ends_with("7 flows · 1 needs you"), "{}", shown[0]);
    let headings = &shown[2];
    for heading in [
        "Up next 2",
        "Building 2",
        "Review 1",
        "Landing 2",
        "Done today 1",
    ] {
        assert!(headings.contains(heading), "{heading}: {headings}");
    }
    let text = text(&buffer);
    for said in [
        "1 Copy sessions between two",
        "2 Show the tray on the Mac",
        "starts after Say why a pane is",
        "1 flow waits on this",
        "lune · ",
        "claude",
        "paused: dirty tree",
        "holds the landing turn",
        "!80 merged · 1h",
        "J/K reorder",
        "Enter open",
        "Space s ship",
        "? keys",
    ] {
        assert!(text.contains(said), "{said:?} is missing:\n{text}");
    }
    assert!(
        !text.contains('…'),
        "nothing is cut with this room:\n{text}"
    );
    moonlight::assert_buffer_contrast(&buffer, "wide board");
}

#[test]
fn a_medium_board_shrinks_empty_columns_to_their_heading_first() {
    let flows: Vec<_> = busy()
        .into_iter()
        .filter(|it| it.stage_kind == Some(FlowStageKind::Implement))
        .collect();
    let mut pane = pane_of(board(&flows));
    let buffer = drawn(&mut pane, 100, 30);
    let shown = lines(&buffer);
    for heading in [
        "Up next 2",
        "Building 2",
        "Review 0",
        "Landing 0",
        "Done today 0",
    ] {
        assert!(shown[2].contains(heading), "{heading}: {}", shown[2]);
    }
    assert!(!text(&buffer).contains('›'), "no column is hidden");
    let review = spot_of(&buffer, "Review 0").x;
    let landing = spot_of(&buffer, "Landing 0").x;
    assert!(landing - review < 20, "an empty column takes little room");
    moonlight::assert_buffer_contrast(&buffer, "medium board");
}

#[test]
fn a_narrow_board_scrolls_sideways_and_names_the_columns_it_hides() {
    let mut pane = pane_of(busy_board());
    let buffer = drawn(&mut pane, 80, 24);
    let shown = text(&buffer);
    assert!(shown.contains("Up next 2"), "{shown}");
    assert!(shown.contains("Landing 2 · Done today 1 ›"), "{shown}");
    assert!(!shown.contains('‹'), "{shown}");
    for _ in 0..4 {
        assert_eq!(press(&mut pane, KeyCode::Char('l')), BoardAction::Redraw);
    }
    assert_eq!(press(&mut pane, KeyCode::Char('l')), BoardAction::None);
    let buffer = drawn(&mut pane, 80, 24);
    let shown = text(&buffer);
    assert_eq!(selected(&pane), "Copy rich text from the TUI");
    assert!(shown.contains("‹ Up next 2 · Building 2"), "{shown}");
    assert!(shown.contains("Copy rich text"), "{shown}");
    assert!(!shown.contains('›'), "{shown}");

    let edge = spot_of(&buffer, "‹");
    assert_eq!(
        mouse(&mut pane, DOWN, edge, Instant::now()),
        BoardAction::Redraw
    );
    let buffer = drawn(&mut pane, 80, 24);
    assert!(
        text(&buffer).contains("Building 2"),
        "a click on the edge scrolls to it"
    );
    moonlight::assert_buffer_contrast(&buffer, "narrow board");

    let mut one = pane_of(busy_board());
    let buffer = drawn(&mut one, 40, 24);
    let shown = text(&buffer);
    assert!(shown.contains("1 Copy sessions between two"), "{shown}");
    assert!(!shown.contains("Say why a pane is dead\n▌"), "{shown}");
    assert!(shown.contains(" ›"), "{shown}");
    press(&mut one, KeyCode::Right);
    let shown = text(&drawn(&mut one, 40, 24));
    assert!(shown.contains("‹ Up next 2"), "{shown}");
    assert!(shown.contains("Rename a branch"), "{shown}");
    assert!(
        !shown.contains("Copy sessions"),
        "one column at a time: {shown}"
    );
}

#[test]
fn a_long_title_wraps_to_two_lines_and_the_harness_goes_before_the_text() {
    let flow = building(
        1,
        "Show ship flows as a kanban board you can reorder by hand",
    );
    let mut pane = pane_of(board(std::slice::from_ref(&flow)));
    let shown = text(&drawn(&mut pane, 200, 20));
    assert!(shown.contains("claude"), "{shown}");
    let long = FlowEntry {
        project: "a-project-with-a-long-name".to_owned(),
        ..building(1, &"word ".repeat(40))
    };
    let mut pane = pane_of(board(&[long]));
    let shown = lines(&drawn(&mut pane, 40, 24));
    let titled = shown.iter().filter(|line| line.contains("word"));
    assert_eq!(titled.count(), 2, "{shown:?}");
    let shown = shown.join("\n");
    assert!(shown.contains("a-project-with-a-long-name"), "{shown}");
    assert!(!shown.contains("claude"), "{shown}");
    assert!(shown.contains('…'), "{shown}");
}

#[test]
fn the_selected_card_marks_what_it_waits_for_and_what_waits_for_it() {
    let shown = busy_board();
    let card = |title: &str| {
        let mut cards = shown.places().map(|(_, card)| card);
        cards.find(|card| card.title == title).unwrap()
    };
    let (waits, awaited) = (
        card("Show the tray on the Mac"),
        card("Say why a pane is dead"),
    );
    assert_eq!(awaited.relation_to(waits), Some(Relation::AwaitedBy));
    assert_eq!(waits.relation_to(awaited), Some(Relation::WaitsOn));
    assert_eq!(waits.relation_to(waits), None);

    let mut pane = pane_of(busy_board());
    press(&mut pane, KeyCode::Char('j'));
    assert_eq!(selected(&pane), "Show the tray on the Mac");
    let buffer = drawn(&mut pane, 200, 40);
    let spot = spot_of(&buffer, "Say why a pane is dead\u{20}");
    let mark = &buffer[(spot.x - 2, spot.y)];
    assert_eq!(
        mark.symbol(),
        Relation::AWAITED_BY,
        "marked in another column"
    );
    assert!(text(&buffer).contains("goes first"));
}

#[test]
fn keys_move_between_cards_and_columns_and_arrows_do_with_shortcuts_off() {
    let mut pane = pane_of(busy_board());
    drawn(&mut pane, 200, 40);
    assert_eq!(selected(&pane), "Copy sessions between two machines");
    press(&mut pane, KeyCode::Char('k'));
    assert_eq!(selected(&pane), "Copy sessions between two machines");
    press(&mut pane, KeyCode::Char('l'));
    assert_eq!(selected(&pane), "Rename a branch from the menu");
    press(&mut pane, KeyCode::Char('G'));
    assert_eq!(selected(&pane), "Say why a pane is dead");
    press(&mut pane, KeyCode::Char('g'));
    assert_eq!(selected(&pane), "Rename a branch from the menu");

    let off = |pane: &mut BoardPane, code, modifiers| {
        pane.key(
            &KeyEvent::new(code, modifiers),
            SingleKeyShortcuts::Disabled,
        )
    };
    for key in ['h', 'l', 'j', 'k', 'J'] {
        let action = off(&mut pane, KeyCode::Char(key), KeyModifiers::NONE);
        assert_eq!(action, BoardAction::None, "{key}");
    }
    off(&mut pane, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(selected(&pane), "Copy sessions between two machines");
    off(&mut pane, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(selected(&pane), "Show the tray on the Mac");
    let moved = off(&mut pane, KeyCode::Up, KeyModifiers::SHIFT);
    assert!(matches!(moved, BoardAction::Move(asks) if asks.asked.to == MoveTo::Before(wt(1))));
    let area = Rect::new(0, 0, 200, 40);
    let mut buffer = Buffer::empty(area);
    let _ = pane.draw(&mut buffer, area, true, SingleKeyShortcuts::Disabled);
    let shown = text(&buffer);
    assert!(shown.contains("Shift ↓/↑ reorder"), "{shown}");
    assert!(shown.contains("←/→ column"), "{shown}");
    assert!(!shown.contains("J/K"), "{shown}");
}

#[test]
fn enter_goes_to_the_worktree_and_opens_the_pull_request_of_a_done_card() {
    let mut pane = pane_of(busy_board());
    drawn(&mut pane, 200, 40);
    let opened = press(&mut pane, KeyCode::Enter);
    let BoardAction::Open(Opens::Go { on, place }) = opened else {
        panic!("Enter goes to the worktree: {opened:?}");
    };
    assert_eq!(on, Machine::Local);
    assert!(matches!(place, Place::Worktree(at) if at.worktree == wt(1)));
    for _ in 0..4 {
        press(&mut pane, KeyCode::Char('l'));
    }
    let opened = press(&mut pane, KeyCode::Enter);
    let BoardAction::Open(Opens::Browse(link)) = opened else {
        panic!("Enter opens the pull request: {opened:?}");
    };
    assert_eq!(link.url(), "https://github.com/acme/lune/pull/80");
}

#[test]
fn a_shift_moves_the_card_and_a_card_without_an_order_says_so() {
    let mut pane = pane_of(busy_board());
    drawn(&mut pane, 200, 40);
    let BoardAction::Move(asks) = press(&mut pane, KeyCode::Char('J')) else {
        panic!("the card moves");
    };
    assert_eq!(
        (asks.asked.worktree, asks.asked.to),
        (wt(1), MoveTo::After(wt(2)))
    );
    assert_eq!(press(&mut pane, KeyCode::Char('K')), BoardAction::None);
    press(&mut pane, KeyCode::Char('l'));
    let told = press(&mut pane, KeyCode::Char('J'));
    assert!(matches!(told, BoardAction::Told(why) if why.contains("Up next and Landing")));
}

#[test]
fn a_drag_reorders_its_column_and_another_column_refuses_it() {
    let now = Instant::now();
    let mut pane = pane_of(busy_board());
    let buffer = drawn(&mut pane, 200, 40);
    let first = spot_of(&buffer, "1 Copy sessions");
    let second = spot_of(&buffer, "starts after Say why");
    assert_eq!(mouse(&mut pane, DOWN, first, now), BoardAction::Redraw);
    assert!(pane.is_dragging());
    assert_eq!(mouse(&mut pane, DRAG, second, now), BoardAction::Redraw);
    let buffer = drawn(&mut pane, 200, 40);
    let line = lines(&buffer)[usize::from(second.y) + 2].clone();
    assert!(
        line.contains("━━━"),
        "the place it goes to is shown: {line}"
    );
    let BoardAction::Move(asks) = mouse(&mut pane, UP, second, now) else {
        panic!("the drop moves the card");
    };
    assert_eq!(
        (asks.asked.worktree, asks.asked.to),
        (wt(1), MoveTo::After(wt(2)))
    );
    assert!(!pane.is_dragging());

    let buffer = drawn(&mut pane, 200, 40);
    let review = spot_of(&buffer, "Keep the tab bar");
    mouse(&mut pane, DOWN, first, now);
    mouse(&mut pane, DRAG, review, now);
    let shown = lines(&drawn(&mut pane, 200, 40));
    let ruled = shown.iter().filter(|line| line.contains('━'));
    assert_eq!(ruled.count(), 1, "only the heading: no place is offered");
    let told = mouse(&mut pane, UP, review, now);
    assert!(matches!(told, BoardAction::Told(why) if why.contains("changes column by itself")));

    mouse(&mut pane, DOWN, first, now);
    assert_eq!(
        mouse(&mut pane, UP, first, now),
        BoardAction::Redraw,
        "a click moves nothing"
    );
}

#[test]
fn a_click_selects_and_a_double_click_opens() {
    let now = Instant::now();
    let mut pane = pane_of(busy_board());
    let buffer = drawn(&mut pane, 200, 40);
    let review = spot_of(&buffer, "Keep the tab bar");
    mouse(&mut pane, DOWN, review, now);
    mouse(&mut pane, UP, review, now);
    assert_eq!(selected(&pane), "Keep the tab bar on narrow screens");
    let slow = now + Duration::from_secs(2);
    assert_eq!(mouse(&mut pane, DOWN, review, slow), BoardAction::Redraw);
    mouse(&mut pane, UP, review, slow);
    let soon = slow + Duration::from_millis(100);
    assert!(matches!(
        mouse(&mut pane, DOWN, review, soon),
        BoardAction::Open(Opens::Go { .. })
    ));
}

fn many_building(count: u64) -> Vec<FlowEntry> {
    let mut flows: Vec<_> = (1..=count)
        .map(|id| building(id, &format!("card {id:02}")))
        .collect();
    flows.push(entry(
        90,
        "in review",
        FlowStatus::Running,
        FlowStageKind::Review,
    ));
    flows
}

#[test]
fn the_wheel_scrolls_the_column_under_the_pointer_and_an_update_keeps_the_scroll() {
    let mut pane = pane_of(board(&many_building(12)));
    let buffer = drawn(&mut pane, 200, 30);
    assert!(text(&buffer).contains("more"), "{}", text(&buffer));
    let over = spot_of(&buffer, "card 02");
    let now = Instant::now();
    assert_eq!(
        mouse(&mut pane, MouseEventKind::ScrollDown, over, now),
        BoardAction::Redraw
    );
    mouse(&mut pane, MouseEventKind::ScrollDown, over, now);
    mouse(&mut pane, MouseEventKind::ScrollDown, over, now);
    let scrolled = lines(&drawn(&mut pane, 200, 30));
    let shown = scrolled.join("\n");
    assert!(!shown.contains("card 01"), "{shown}");
    assert!(
        shown.contains("in review"),
        "the other column stays: {shown}"
    );
    assert_eq!(selected(&pane), "card 01", "the wheel moves no selection");

    pane.show(Arc::new(board(&many_building(12))), SpinnerFrame::REST);
    assert_eq!(lines(&drawn(&mut pane, 200, 30)), scrolled);
    let beside = spot_of(&drawn(&mut pane, 200, 30), "in review");
    assert_eq!(
        mouse(&mut pane, MouseEventKind::ScrollDown, beside, now),
        BoardAction::None
    );
    press(&mut pane, KeyCode::Char('j'));
    let shown = text(&drawn(&mut pane, 200, 30));
    assert!(
        shown.contains("▸ card 02"),
        "a key reveals the card: {shown}"
    );
}

#[test]
fn the_selection_follows_its_flow_into_another_column_and_onto_its_landed_card() {
    let mut pane = pane_of(board(&many_building(12)));
    drawn(&mut pane, 80, 24);
    press(&mut pane, KeyCode::Char('G'));
    assert_eq!(selected(&pane), "card 12");
    drawn(&mut pane, 80, 24);
    let mut flows = many_building(11);
    let mut moved = building(12, "card 12");
    moved.stage_kind = Some(FlowStageKind::Land);
    flows.push(moved);
    pane.show(Arc::new(board(&flows)), SpinnerFrame::REST);
    assert_eq!(selected(&pane), "card 12");
    let shown = text(&drawn(&mut pane, 80, 24));
    assert!(shown.contains("▸ card 12"), "it stays in view: {shown}");

    let gone = many_building(11);
    pane.show(Arc::new(board(&gone)), SpinnerFrame::REST);
    assert_ne!(
        selected(&pane),
        "card 12",
        "another card is selected meanwhile"
    );
    let event = landed(12, Some("card 12, landed"), "/w/issue-12", 5);
    pane.show(
        Arc::new(board_with(&gone, &[], &[(Machine::Local, event)], false)),
        SpinnerFrame::REST,
    );
    assert_eq!(selected(&pane), "card 12, landed");
    assert!(matches!(pane.selected().unwrap().key, CardKey::Landed(_)));
}

#[test]
fn a_card_that_leaves_gives_the_selection_to_its_neighbour() {
    let mut pane = pane_of(board(&many_building(3)));
    drawn(&mut pane, 200, 40);
    press(&mut pane, KeyCode::Char('j'));
    assert_eq!(selected(&pane), "card 02");
    let mut left = many_building(3);
    left.remove(1);
    pane.show(Arc::new(board(&left)), SpinnerFrame::REST);
    assert_eq!(selected(&pane), "card 03");
    pane.show(Arc::new(board(&[])), SpinnerFrame::REST);
    assert_eq!(pane.selected(), None);
    pane.show(Arc::new(board(&left)), SpinnerFrame::REST);
    assert_eq!(selected(&pane), "card 01");
}

#[test]
fn an_empty_board_says_how_to_start_a_ship() {
    let mut pane = pane_of(board(&[]));
    let shown = text(&drawn(&mut pane, 100, 24));
    assert!(shown.contains("No flows yet"), "{shown}");
    assert!(shown.contains("Space s"), "{shown}");
    assert!(shown.contains("lune start --ship"), "{shown}");
}

#[test]
fn any_size_draws_and_every_look_keeps_its_contrast() {
    let mut pane = pane_of(busy_board());
    for width in [0, 1, 2, 5, 12, 27, 28, 29, 60, 120, 180, 260] {
        for height in [0, 1, 2, 3, 7, 8, 9, 15, 16, 60] {
            let buffer = drawn(&mut pane, width, height);
            assert_eq!(buffer.area, Rect::new(0, 0, width, height));
        }
    }
    for (width, height) in [(200, 40), (80, 24), (40, 20)] {
        for step in 0..5 {
            let buffer = drawn(&mut pane, width, height);
            moonlight::assert_buffer_contrast(&buffer, &format!("board {width} {step}"));
            press(&mut pane, KeyCode::Char('l'));
        }
    }
}

#[test]
fn repositories_keep_their_places_and_each_name_sits_on_its_first_card() {
    let now = Instant::now();
    let lands = |first: &str| {
        let waits = LandingTurn::Waits;
        board(&[
            landing(1, "Zoom the page", "acme/widget", 1, waits),
            landing(2, "Ask before a reset", first, 1, waits),
            landing(3, "Bind every key", first, 2, waits),
        ])
    };
    let in_order = ["Ask before a reset", "Bind every key", "Zoom the page"];
    assert_eq!(titles(&lands("gadget"), Column::Landing), in_order);
    let named = lands("acme/gadget");
    assert_eq!(
        titles(&named, Column::Landing),
        in_order,
        "a pull request that names the repository moves no group"
    );

    let mut pane = pane_of(named);
    let buffer = drawn(&mut pane, 200, 40);
    let shown = lines(&buffer);
    let gadget = spot_of(&buffer, "gadget 2");
    assert!(shown[usize::from(gadget.y) + 1].contains("1 Ask before a reset"));
    let widget = spot_of(&buffer, "widget 1");
    assert!(shown[usize::from(widget.y) + 1].contains("1 Zoom the page"));

    let second = spot_of(&buffer, "2 Bind every key");
    mouse(&mut pane, DOWN, second, now);
    mouse(&mut pane, DRAG, gadget, now);
    let shown = lines(&drawn(&mut pane, 200, 40));
    assert!(
        shown[usize::from(gadget.y)].contains("gadget 2 ━━━"),
        "the first place is shown beside the name: {}",
        shown[usize::from(gadget.y)]
    );
    let BoardAction::Move(asks) = mouse(&mut pane, UP, gadget, now) else {
        panic!("the drop moves the card");
    };
    assert_eq!(asks.asked.to, MoveTo::Before(wt(2)));
}

#[test]
fn a_running_card_spins_and_a_queued_one_rests() {
    let still = Arc::new(board(&[queued(1, "Copy sessions", 1)]));
    let moving = Arc::new(board(&[building(2, "Say why a pane is dead")]));
    let mut pane = BoardPane::default();
    pane.show(still, SpinnerFrame::REST);
    assert!(!pane.cadence().spinning());
    for frame in [SpinnerFrame::F0, SpinnerFrame::F4] {
        pane.show(Arc::clone(&moving), frame);
        assert!(pane.cadence().spinning());
        let shown = text(&drawn(&mut pane, 200, 40));
        let doing = format!("{} 1/4 implement", frame.glyph());
        assert!(shown.contains(&doing), "{shown}");
    }
}

#[test]
fn a_tight_footer_keeps_what_acts_on_the_card() {
    let mut pane = pane_of(busy_board());
    press(&mut pane, KeyCode::Char('j'));
    let footer = |pane: &mut BoardPane, width| lines(&drawn(pane, width, 24)).pop().unwrap();
    let wide = footer(&mut pane, 200);
    for said in [
        "J/K reorder",
        "Enter open",
        "Space s ship",
        "goes first",
        "? keys",
        "h/l column",
        "j/k card",
    ] {
        assert!(wide.contains(said), "{said}: {wide}");
    }
    for width in [48, 32] {
        let shown = lines(&drawn(&mut pane, width, 24));
        let footer = shown[shown.len() - 2..].join("\n");
        for said in ["J/K reorder", "Enter open", "Space s ship"] {
            assert!(footer.contains(said), "{said}: {footer}");
        }
        assert!(!footer.contains("goes first"), "{footer}");
    }
}

#[test]
fn a_filtered_board_names_its_project() {
    let mut filtered = busy_board();
    filtered.project = Some("lune".to_owned());
    let mut pane = pane_of(filtered);
    let shown = lines(&drawn(&mut pane, 200, 40));
    assert!(shown[0].contains("Dependencies    lune"), "{}", shown[0]);
    assert!(!shown[0].contains("all projects"), "{}", shown[0]);
}

#[test]
fn an_update_leaves_the_scroll_alone_while_the_selected_card_is_still_in_view() {
    let now = Instant::now();
    let mut pane = pane_of(board(&many_building(12)));
    for _ in 0..2 {
        press(&mut pane, KeyCode::Char('j'));
    }
    let over = spot_of(&drawn(&mut pane, 200, 30), "card 02");
    for _ in 0..3 {
        mouse(&mut pane, MouseEventKind::ScrollDown, over, now);
    }
    let scrolled = lines(&drawn(&mut pane, 200, 30));
    assert_eq!(selected(&pane), "card 03");
    pane.show(Arc::new(board(&many_building(12))), SpinnerFrame::REST);
    assert_eq!(lines(&drawn(&mut pane, 200, 30)), scrolled);

    for _ in 0..3 {
        mouse(&mut pane, MouseEventKind::ScrollDown, over, now);
    }
    let mut unpainted = pane.clone();
    let away = lines(&drawn(&mut pane, 200, 30));
    unpainted.show(Arc::new(board(&many_building(12))), SpinnerFrame::REST);
    assert_eq!(
        lines(&drawn(&mut unpainted, 200, 30)),
        away,
        "an update before the scroll is painted keeps it too"
    );
    for key in ['k', 'j'] {
        press(&mut pane, KeyCode::Char(key));
    }
    let _ = drawn(&mut pane, 200, 30);

    let mut grown = many_building(12);
    grown[0].notes = vec!["a hold".to_owned(), "a note".to_owned()];
    grown[1].notes = grown[0].notes.clone();
    pane.show(Arc::new(board(&grown)), SpinnerFrame::REST);
    let shown = text(&drawn(&mut pane, 200, 30));
    assert!(shown.contains("card 03"), "it stays in view: {shown}");
}

#[test]
fn a_click_that_slips_within_its_card_says_nothing() {
    let now = Instant::now();
    let mut pane = pane_of(busy_board());
    let at = spot_of(&drawn(&mut pane, 200, 40), "Keep the tab bar");
    mouse(&mut pane, DOWN, at, now);
    let slipped = Position::new(at.x + 1, at.y);
    mouse(&mut pane, DRAG, slipped, now);
    assert_eq!(mouse(&mut pane, UP, slipped, now), BoardAction::Redraw);
}

#[test]
fn a_drag_whose_release_was_never_heard_ends_once_the_pointer_moves_freely() {
    let now = Instant::now();
    let mut pane = pane_of(busy_board());
    let buffer = drawn(&mut pane, 200, 40);
    let first = spot_of(&buffer, "1 Copy sessions");
    let second = spot_of(&buffer, "starts after Say why");
    mouse(&mut pane, DOWN, first, now);
    mouse(&mut pane, DRAG, second, now);
    mouse(&mut pane, MouseEventKind::Moved, second, now);
    assert!(!pane.is_dragging());
    assert_eq!(mouse(&mut pane, UP, second, now), BoardAction::None);
}

#[test]
fn an_unnumbered_landing_names_the_machine_of_its_own_card() {
    let old = |id, on: &str| FlowEntry {
        on: far(on),
        place: None,
        since: Some(before(100 - id)),
        ..landing(id, on, "acme/lune", 1, LandingTurn::Waits)
    };
    let shown = board_with(&[old(1, "mac"), old(2, "nas")], &[], &[], true);
    for (at, card) in shown.places_in(Column::Landing) {
        let why = shown.step(at, 1).unwrap_err();
        assert!(why.contains(&format!("luned on {}", card.title)), "{why}");
    }
}

#[test]
fn a_landed_flow_shows_what_it_landed_and_not_a_newer_pull_request_of_its_folder() {
    let flow = FlowEntry {
        pull_request: Some(pull("acme/lune", 13)),
        verdict: "merged".to_owned(),
        since: Some(before(60)),
        ..entry(1, "second", FlowStatus::Merged, FlowStageKind::Land)
    };
    let landings = [
        (
            Machine::Local,
            landed(11, Some("first"), "/w/issue-1", HOUR),
        ),
        (Machine::Local, landed(12, Some("second"), "/w/issue-1", 60)),
    ];
    let shown = board_with(&[flow], &[], &landings, false);
    let cards: Vec<_> = shown
        .places_in(Column::Done)
        .map(|(_, card)| (card.title.as_str(), card.doing.as_deref()))
        .collect();
    assert_eq!(
        cards,
        [
            ("second", Some("!12 merged")),
            ("first", Some("!11 merged"))
        ]
    );
}

#[test]
fn a_flow_that_landed_as_the_day_began_is_shown_once_by_either_clock() {
    let flow = FlowEntry {
        pull_request: Some(pull("acme/lune", 12)),
        since: Some(before(12 * HOUR + 1)),
        ..entry(1, "at midnight", FlowStatus::Merged, FlowStageKind::Land)
    };
    let event = landed(12, Some("at midnight"), "/w/issue-1", 12 * HOUR);
    let landings = [(Machine::Local, event)];
    let shown = board_with(&[flow], &[], &landings, false);
    assert_eq!(titles(&shown, Column::Done), ["at midnight"]);
}

#[test]
fn a_narrow_header_keeps_both_tabs_and_ultra_narrow_toggles_on_click() {
    let now = moment();
    let mut pane = pane_of(busy_board());

    let exact = lines(&drawn(&mut pane, 23, 12));
    assert!(exact[0].contains("▸ Board"), "{}", exact[0]);
    assert!(exact[0].contains("Dependencies"), "{}", exact[0]);

    let buffer = drawn(&mut pane, 18, 12);
    let shown = lines(&buffer);
    assert!(shown[0].contains("▸ Board"), "{}", shown[0]);
    assert!(shown[0].contains("Deps"), "{}", shown[0]);
    assert!(!shown[0].contains("Dependencies"), "{}", shown[0]);

    let board_spot = spot_of(&buffer, "Board");
    assert_eq!(mouse(&mut pane, DOWN, board_spot, now), BoardAction::None);
    assert_eq!(pane.tab, BoardTab::Board);

    let deps_spot = spot_of(&buffer, "Deps");
    assert_eq!(mouse(&mut pane, DOWN, deps_spot, now), BoardAction::Redraw);
    assert_eq!(pane.tab, BoardTab::Dependencies);

    let buffer = drawn(&mut pane, 18, 12);
    let shown = lines(&buffer);
    assert!(shown[0].contains("Board"), "{}", shown[0]);
    assert!(shown[0].contains("▸ Deps"), "{}", shown[0]);

    let board_spot = spot_of(&buffer, "Board");
    assert_eq!(mouse(&mut pane, DOWN, board_spot, now), BoardAction::Redraw);
    assert_eq!(pane.tab, BoardTab::Board);

    let buffer = drawn(&mut pane, 12, 12);
    let shown = lines(&buffer);
    assert!(shown[0].contains("▸ Board"), "{}", shown[0]);
    assert!(!shown[0].contains("Deps"), "{}", shown[0]);
    assert!(!shown[0].contains("flow"), "{}", shown[0]);

    let sole = spot_of(&buffer, "Board");
    assert_eq!(mouse(&mut pane, DOWN, sole, now), BoardAction::Redraw);
    assert_eq!(pane.tab, BoardTab::Dependencies);

    let buffer = drawn(&mut pane, 12, 12);
    let shown = lines(&buffer);
    assert!(shown[0].contains("▸ Deps"), "{}", shown[0]);
    assert!(!shown[0].contains("Board"), "{}", shown[0]);
    assert!(!shown[0].contains("chain"), "{}", shown[0]);

    assert_eq!(
        mouse(&mut pane, DOWN, Position::new(0, 0), now),
        BoardAction::Redraw
    );
    assert_eq!(pane.tab, BoardTab::Board);

    let _ = drawn(&mut pane, 0, 0);
    assert_eq!(
        mouse(&mut pane, DOWN, Position::new(0, 0), now),
        BoardAction::None
    );
    assert_eq!(pane.tab, BoardTab::Board);
}

#[test]
fn a_short_viewport_keeps_footer_rows_from_three_to_seven_rows() {
    for height in 0..=2 {
        let area = Rect::new(0, 0, 80, height);
        assert_eq!(Frame::of(area, false, 1).footer, None);
        assert_eq!(Frame::of(area, true, 3).footer, None);
    }
    for (height, cap) in [(3, 1), (4, 2), (5, 2), (6, 3), (7, 3)] {
        let area = Rect::new(0, 0, 80, height);
        let one = Frame::of(area, false, 1).footer.unwrap();
        assert_eq!(one.height, 1);
        assert_eq!(one, Frame::of(area, true, 1).footer.unwrap());
        let four = Frame::of(area, false, 4).footer.unwrap();
        assert_eq!(four.height, cap);
        assert_eq!(four, Frame::of(area, true, 4).footer.unwrap());
    }
    for height in [8, 12, 16, 24] {
        let area = Rect::new(0, 0, 80, height);
        let frame = Frame::of(area, true, 50);
        let footer = frame.footer.unwrap();
        let hidden = frame.hidden.unwrap();
        assert!(footer.top() >= hidden.bottom(), "{height}: {frame:?}");
        assert_eq!(footer.bottom(), area.bottom(), "{height}: {frame:?}");
    }
    let mut pane = pane_of(busy_board());
    for width in [48, 80] {
        for height in 3..=7 {
            let shown = lines(&drawn(&mut pane, width, height));
            assert!(
                shown.last().unwrap().contains("Enter open"),
                "{width}x{height}: {}",
                shown.join("\n")
            );
        }
    }
    let tiny = lines(&drawn(&mut pane, 80, 2));
    assert!(tiny[0].contains("▸ Board"), "{}", tiny[0]);

    let mut empty = pane_of(board(&[]));
    let shown = text(&drawn(&mut empty, 80, 3));
    assert!(shown.contains("No flows yet"), "{shown}");
}

#[test]
fn a_short_pane_keeps_wait_prompt_action_and_exit_hints() {
    let first = queued(1, "Keep narrow headers and compact tabs clickable", 1);
    let second = building(2, "Preserve prompt exit hints in short panes");
    let mut pane = pane_of(board(&[first, second]));
    let _ = drawn(&mut pane, 80, 24);
    assert_eq!(press(&mut pane, KeyCode::Char('a')), BoardAction::Redraw);

    let waits_short = text(&drawn(&mut pane, 48, 3));
    assert!(waits_short.contains("Esc cancel"), "{waits_short}");

    let waits_two_rows = text(&drawn(&mut pane, 48, 4));
    assert!(waits_two_rows.contains('◆'), "{waits_two_rows}");
    assert!(waits_two_rows.contains("Esc cancel"), "{waits_two_rows}");

    press(&mut pane, KeyCode::Char('l'));
    let ultra_narrow_short = text(&drawn(&mut pane, 20, 3));
    assert!(
        ultra_narrow_short.contains("Esc cancel"),
        "{ultra_narrow_short}"
    );
    for width in [48, 80] {
        for height in 3..=7 {
            let shown = text(&drawn(&mut pane, width, height));
            assert!(shown.contains("Enter set it"), "{width}x{height}:\n{shown}");
            assert!(shown.contains("Esc cancel"), "{width}x{height}:\n{shown}");
            if height >= 4 {
                assert!(shown.contains('◆'), "{width}x{height}:\n{shown}");
            }
        }
    }

    let mut waiting = building(2, "Already waiting");
    waiting.land_after = chart::after_flow(1);
    let mut refused = pane_of(board(&[queued(1, "Source", 1), waiting]));
    let _ = drawn(&mut refused, 80, 24);
    assert_eq!(press(&mut refused, KeyCode::Char('a')), BoardAction::Redraw);
    press(&mut refused, KeyCode::Char('l'));
    let refused_short = text(&drawn(&mut refused, 48, 4));
    assert!(
        refused_short.contains("already waits on"),
        "{refused_short}"
    );
    assert!(refused_short.contains("Esc cancel"), "{refused_short}");

    let mut both_waits = queued(1, "Flow waiting to start and to land", 1);
    both_waits.start_after = chart::after_flow(2);
    both_waits.land_after = chart::after_flow(3);
    let mut pane = pane_of(board(&[
        both_waits,
        building(2, "First target"),
        building(3, "Second target"),
    ]));
    let _ = drawn(&mut pane, 80, 24);
    assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);

    let one_row = text(&drawn(&mut pane, 80, 3));
    assert!(one_row.contains("Esc keep both"), "{one_row}");

    let two_rows = text(&drawn(&mut pane, 80, 5));
    assert!(two_rows.contains("a starts after"), "{two_rows}");
    assert!(two_rows.contains("Esc keep both"), "{two_rows}");

    let three_rows = text(&drawn(&mut pane, 80, 7));
    assert!(three_rows.contains("a starts after"), "{three_rows}");
    assert!(three_rows.contains("A lands after"), "{three_rows}");
    assert!(three_rows.contains("Esc keep both"), "{three_rows}");
}

#[test]
fn clicking_lane_overflow_banners_scrolls_without_selecting_dragging_or_opening() {
    let now = moment();
    let mut pane = pane_of(board(&many_building(12)));
    let buffer = drawn(&mut pane, 200, 14);
    assert_eq!(selected(&pane), "card 01");
    assert_eq!(pane.tops[Column::Building.index()], 0);

    let down = spot_of(&buffer, "↓ ");
    assert_eq!(mouse(&mut pane, DOWN, down, now), BoardAction::Redraw);
    let after_down = pane.tops[Column::Building.index()];
    assert!(after_down > 0);
    assert_eq!(selected(&pane), "card 01");
    assert!(!pane.is_dragging());

    let buffer = drawn(&mut pane, 200, 14);
    let down_again = spot_of(&buffer, "↓ ");
    let second = mouse(&mut pane, DOWN, down_again, soon_after(now));
    assert_eq!(second, BoardAction::Redraw);
    assert!(pane.tops[Column::Building.index()] > after_down);
    assert_eq!(selected(&pane), "card 01");
    assert!(!pane.is_dragging());

    let buffer = drawn(&mut pane, 200, 14);
    let up = spot_of(&buffer, "↑ ");
    let before_up = pane.tops[Column::Building.index()];
    assert_eq!(mouse(&mut pane, DOWN, up, now), BoardAction::Redraw);
    assert!(pane.tops[Column::Building.index()] < before_up);
    assert_eq!(selected(&pane), "card 01");
    assert!(!pane.is_dragging());

    let short = drawn(&mut pane, 200, 6);
    if text(&short).contains("↑ ") {
        let top_before = pane.tops[Column::Building.index()];
        let top_banner = spot_of(&short, "↑ ");
        assert_eq!(mouse(&mut pane, DOWN, top_banner, now), BoardAction::Redraw);
        assert!(pane.tops[Column::Building.index()] < top_before);
        assert_eq!(selected(&pane), "card 01");
        assert!(!pane.is_dragging());
    }
}

#[test]
fn clicking_chart_overflow_banners_scrolls_without_selecting_or_opening() {
    let now = moment();
    let mut pane = pane_of(board(&many_building(12)));
    pane.turn_to(super::BoardTab::Dependencies);
    let buffer = drawn(&mut pane, 60, 10);
    let picked = selected(&pane).to_owned();
    let before = text(&buffer);

    let down = spot_of(&buffer, "↓ ");
    assert_eq!(mouse(&mut pane, DOWN, down, now), BoardAction::Redraw);
    assert_eq!(selected(&pane), picked);

    let after_first = drawn(&mut pane, 60, 10);
    assert_ne!(text(&after_first), before);
    let down_again = spot_of(&after_first, "↓ ");
    let second = mouse(&mut pane, DOWN, down_again, soon_after(now));
    assert!(matches!(second, BoardAction::Redraw | BoardAction::None));
    assert_eq!(selected(&pane), picked);

    let scrolled = drawn(&mut pane, 60, 10);
    let scrolled_text = text(&scrolled);
    let up = spot_of(&scrolled, "↑ ");
    assert_eq!(mouse(&mut pane, DOWN, up, now), BoardAction::Redraw);
    assert_eq!(selected(&pane), picked);
    assert_ne!(text(&drawn(&mut pane, 60, 10)), scrolled_text);

    let mut at_top = pane_of(board(&many_building(12)));
    at_top.turn_to(super::BoardTab::Dependencies);
    let top_buf = drawn(&mut at_top, 60, 10);
    let down_pos = spot_of(&top_buf, "↓ ");
    while mouse(&mut at_top, DOWN, down_pos, now) == BoardAction::Redraw {}
    assert_eq!(
        mouse(&mut at_top, DOWN, down_pos, soon_after(now)),
        BoardAction::None
    );
    assert_eq!(selected(&at_top), picked);
}

#[test]
fn clicking_dismisses_clear_wait_prompt_without_mutating_previous_flow() {
    let now = moment();
    let dep = |id: u64| DependencySummary {
        target: format!("#{id}"),
        worktree: Some(wt(id)),
        pull: None,
    };
    let mut flows = many_building(12);
    flows.push(FlowEntry {
        start_after: Some(dep(1)),
        land_after: Some(dep(2)),
        ..queued(20, "dual waiter", 1)
    });

    let open_clear = |pane: &mut BoardPane| {
        let buffer = drawn(pane, 200, 40);
        let at = spot_of(&buffer, "dual waiter");
        mouse(pane, DOWN, at, now);
        mouse(pane, UP, at, now);
        assert_eq!(selected(pane), "dual waiter");
        assert_eq!(press(pane, KeyCode::Char('x')), BoardAction::Redraw);
        assert!(pane.is_capturing_keys());
    };

    let mut pane = pane_of(board(&flows));
    open_clear(&mut pane);
    let other = spot_of(&drawn(&mut pane, 200, 40), "card 01");
    assert_eq!(mouse(&mut pane, DOWN, other, now), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());
    assert_eq!(selected(&pane), "card 01");
    let follow_up = press(&mut pane, KeyCode::Char('a'));
    assert!(!matches!(follow_up, BoardAction::Wait(_)), "{follow_up:?}");

    open_clear(&mut pane);
    let empty = Position::new(195, 35);
    assert_eq!(mouse(&mut pane, DOWN, empty, now), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());

    open_clear(&mut pane);
    let same_tab = spot_of(&drawn(&mut pane, 200, 40), "Board");
    assert_eq!(mouse(&mut pane, DOWN, same_tab, now), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());

    open_clear(&mut pane);
    let other_tab = spot_of(&drawn(&mut pane, 200, 40), "Dependencies");
    assert_eq!(mouse(&mut pane, DOWN, other_tab, now), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());

    pane.turn_to(super::BoardTab::Board);
    open_clear(&mut pane);
    let banner = spot_of(&drawn(&mut pane, 200, 14), "↓ ");
    assert_eq!(mouse(&mut pane, DOWN, banner, now), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());

    let mut chart = pane_of(board(&flows));
    chart.turn_to(super::BoardTab::Dependencies);
    open_clear(&mut chart);
    let other_node = spot_of(&drawn(&mut chart, 200, 40), "card 01");
    assert_eq!(
        mouse(&mut chart, DOWN, other_node, now),
        BoardAction::Redraw
    );
    assert!(!chart.is_capturing_keys());
    assert_eq!(selected(&chart), "card 01");
    let follow_up = press(&mut chart, KeyCode::Char('A'));
    assert_eq!(follow_up, BoardAction::Redraw);
    assert_eq!(press(&mut chart, KeyCode::Esc), BoardAction::Redraw);

    open_clear(&mut chart);
    assert_eq!(mouse(&mut chart, DOWN, empty, now), BoardAction::Redraw);
    assert!(!chart.is_capturing_keys());

    open_clear(&mut chart);
    let chart_banner = spot_of(&drawn(&mut chart, 60, 10), "↓ ");
    assert_eq!(
        mouse(&mut chart, DOWN, chart_banner, now),
        BoardAction::Redraw
    );
    assert!(!chart.is_capturing_keys());
}

#[test]
fn clicking_and_double_clicking_target_still_work_while_pointing() {
    let now = moment();
    let flows = [queued(1, "waits on target", 1), building(2, "goes first")];
    for tab in [super::BoardTab::Board, super::BoardTab::Dependencies] {
        let mut pane = pane_of(board(&flows));
        pane.turn_to(tab);
        let buffer = drawn(&mut pane, 200, 40);
        let source = spot_of(&buffer, "waits on target");
        mouse(&mut pane, DOWN, source, now);
        mouse(&mut pane, UP, source, now);
        assert_eq!(press(&mut pane, KeyCode::Char('a')), BoardAction::Redraw);
        assert!(pane.is_capturing_keys());

        let target = spot_of(&drawn(&mut pane, 200, 40), "goes first");
        assert_eq!(mouse(&mut pane, DOWN, target, now), BoardAction::Redraw);
        assert!(pane.is_capturing_keys());
        assert!(!pane.is_dragging());

        let action = mouse(&mut pane, DOWN, target, soon_after(now));
        assert!(matches!(action, BoardAction::Wait(_)), "{action:?}");
        assert!(!pane.is_capturing_keys());
    }
}

#[test]
fn dismissing_clear_wait_prompt_with_noop_key_or_turn_to_redraws_and_clears_capture() {
    let dep = |id: u64| DependencySummary {
        target: format!("#{id}"),
        worktree: Some(wt(id)),
        pull: None,
    };
    let flows = [
        FlowEntry {
            start_after: Some(dep(2)),
            land_after: Some(dep(3)),
            ..queued(1, "dual waiter", 1)
        },
        building(2, "first target"),
        building(3, "second target"),
    ];
    let mut pane = pane_of(board(&flows));
    assert_eq!(selected(&pane), "dual waiter");

    assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);
    assert!(pane.is_capturing_keys());
    assert_eq!(press(&mut pane, KeyCode::Char('d')), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());

    assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);
    assert!(pane.is_capturing_keys());
    assert_eq!(press(&mut pane, KeyCode::Char('h')), BoardAction::Redraw);
    assert!(!pane.is_capturing_keys());

    assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);
    assert!(pane.is_capturing_keys());
    pane.turn_to(super::BoardTab::Dependencies);
    assert!(!pane.is_capturing_keys());

    pane.turn_to(super::BoardTab::Board);
    assert_eq!(press(&mut pane, KeyCode::Char('a')), BoardAction::Redraw);
    assert!(pane.is_capturing_keys());
    pane.turn_to(super::BoardTab::Dependencies);
    assert!(pane.is_capturing_keys());
}

#[test]
fn intervening_banner_click_or_prompt_key_cancels_double_click() {
    let now = moment();
    let second = soon_after(now);
    let third = soon_after(second);

    let dep = |id: u64| DependencySummary {
        target: format!("#{id}"),
        worktree: Some(wt(id)),
        pull: None,
    };
    let mut flows = many_building(12);
    flows.push(FlowEntry {
        start_after: Some(dep(1)),
        land_after: Some(dep(2)),
        ..queued(20, "dual waiter", 1)
    });

    for tab in [super::BoardTab::Board, super::BoardTab::Dependencies] {
        let mut pane = pane_of(board(&flows));
        pane.turn_to(tab);
        let buffer = drawn(&mut pane, 200, 40);
        let waiter = spot_of(&buffer, "dual waiter");
        assert_eq!(mouse(&mut pane, DOWN, waiter, now), BoardAction::Redraw);
        let _ = mouse(&mut pane, UP, waiter, now);
        assert_eq!(press(&mut pane, KeyCode::Char('x')), BoardAction::Redraw);
        assert!(pane.is_capturing_keys());
        assert_eq!(mouse(&mut pane, DOWN, waiter, second), BoardAction::Redraw);
        assert!(!pane.is_capturing_keys());
    }

    let mut lane = pane_of(board(&many_building(12)));
    let buffer = drawn(&mut lane, 200, 14);
    let card = spot_of(&buffer, "card 01");
    let down = spot_of(&buffer, "↓ ");
    assert_eq!(mouse(&mut lane, DOWN, card, now), BoardAction::Redraw);
    let _ = mouse(&mut lane, UP, card, now);
    assert_eq!(mouse(&mut lane, DOWN, down, second), BoardAction::Redraw);
    let after_down = drawn(&mut lane, 200, 14);
    let up = spot_of(&after_down, "↑ ");
    assert_eq!(mouse(&mut lane, DOWN, up, second), BoardAction::Redraw);
    let back = drawn(&mut lane, 200, 14);
    let card_again = spot_of(&back, "card 01");
    assert_eq!(
        mouse(&mut lane, DOWN, card_again, third),
        BoardAction::Redraw
    );

    let mut chart = pane_of(board(&many_building(12)));
    chart.turn_to(super::BoardTab::Dependencies);
    let buffer = drawn(&mut chart, 60, 10);
    let node = spot_of(&buffer, "card 01");
    let down = spot_of(&buffer, "↓ ");
    assert_eq!(mouse(&mut chart, DOWN, node, now), BoardAction::Redraw);
    assert_eq!(mouse(&mut chart, DOWN, down, second), BoardAction::Redraw);
    let after_down = drawn(&mut chart, 60, 10);
    let up = spot_of(&after_down, "↑ ");
    assert_eq!(mouse(&mut chart, DOWN, up, second), BoardAction::Redraw);
    let back = drawn(&mut chart, 60, 10);
    let node_again = spot_of(&back, "card 01");
    assert_eq!(
        mouse(&mut chart, DOWN, node_again, third),
        BoardAction::Redraw
    );
}

#[test]
fn footer_hints_omit_reorder_on_overnight_unnumbered_and_fixed_cards() {
    let overnight = board_with(
        &[],
        &[order(&Machine::Local, 42, OvernightOrderState::Queued)],
        &[],
        false,
    );
    let mut pane = pane_of(overnight);
    let shown = text(&drawn(&mut pane, 120, 24));
    assert!(!shown.contains("J/K reorder"), "{shown}");
    assert!(shown.contains("Enter open"), "{shown}");
    assert!(!shown.contains("Enter open PR"), "{shown}");

    let unnumbered = FlowEntry {
        place: None,
        ..entry(
            1,
            "unnumbered landing",
            FlowStatus::Running,
            FlowStageKind::Land,
        )
    };
    let mut pane = pane_of(board(&[unnumbered]));
    let shown = text(&drawn(&mut pane, 120, 24));
    assert!(!shown.contains("J/K reorder"), "{shown}");

    let fixed = landing(2, "holding turn", "acme/lune", 1, LandingTurn::Holds);
    let movable = landing(3, "waiting behind", "acme/lune", 2, LandingTurn::Waits);
    let beside = landing(4, "waiting last", "acme/lune", 3, LandingTurn::Waits);
    let mut stuck = pane_of(board(&[fixed.clone(), movable.clone()]));
    let mut pane = pane_of(board(&[fixed, movable, beside]));
    for (pane, reorders) in [(&mut stuck, false), (&mut pane, true)] {
        let shown = text(&drawn(pane, 120, 24));
        assert!(!shown.contains("J/K reorder"), "{shown}");
        press(pane, KeyCode::Char('j'));
        let shown = text(&drawn(pane, 120, 24));
        assert_eq!(shown.contains("J/K reorder"), reorders, "{shown}");
    }

    let mut alone = pane_of(board(&[queued(5, "alone in line", 1)]));
    let shown = text(&drawn(&mut alone, 120, 24));
    assert!(!shown.contains("J/K reorder"), "{shown}");
}

#[test]
fn the_footer_offers_to_stop_waiting_only_when_x_can_end_the_wait() {
    for (land_hold, ends) in [(LandHoldEdit::Free, true), (LandHoldEdit::Fixed, false)] {
        let mut waiting = landing(1, "waits", "acme/lune", 1, LandingTurn::Waits);
        waiting.land_after = chart::after_flow(2);
        waiting.land_hold = land_hold;
        let mut pane = pane_of(board(&[waiting]));
        let shown = text(&drawn(&mut pane, 200, 24));
        assert_eq!(shown.contains("x stop waiting"), ends, "{shown}");
        let action = press(&mut pane, KeyCode::Char('x'));
        assert_eq!(matches!(action, BoardAction::Wait(_)), ends, "{action:?}");
    }
}

#[test]
fn footer_hints_gate_wait_and_open_shortcuts_on_real_action_guards() {
    let mut pane = pane_of(board(&[
        building(1, "building flow"),
        building(2, "target flow"),
    ]));
    for width in [80, 120, 200] {
        let shown = text(&drawn(&mut pane, width, 24));
        assert!(shown.contains("A land after"), "{width}:\n{shown}");
        assert!(!shown.contains("a/A start/land after"), "{width}:\n{shown}");
        assert!(!shown.contains("J/K reorder"), "{width}:\n{shown}");
        assert!(shown.contains("Enter open"), "{width}:\n{shown}");
    }

    assert_eq!(press(&mut pane, KeyCode::Char('A')), BoardAction::Redraw);
    let pointing = text(&drawn(&mut pane, 120, 24));
    assert!(pointing.contains("A land after"), "{pointing}");
    assert!(!pointing.contains("a/A start/land after"), "{pointing}");

    let area = Rect::new(0, 0, 120, 24);
    let mut buffer = Buffer::empty(area);
    let _ = pane.draw(&mut buffer, area, true, SingleKeyShortcuts::Disabled);
    let disabled = text(&buffer);
    assert!(!disabled.contains("A land after"), "{disabled}");
    assert!(!disabled.contains("? keys"), "{disabled}");

    let reviewed_without_pr = entry(
        3,
        "reviewed without pr",
        FlowStatus::Reviewed,
        FlowStageKind::Review,
    );
    let mut reviewed_with_pr = entry(
        4,
        "reviewed with pr",
        FlowStatus::Reviewed,
        FlowStageKind::Review,
    );
    reviewed_with_pr.pull_request = Some(pull("acme/lune", 4));
    let mut done_pane = pane_of(board(&[reviewed_without_pr, reviewed_with_pr]));
    let shown = text(&drawn(&mut done_pane, 120, 24));
    assert!(shown.contains("Enter open"), "{shown}");
    assert!(!shown.contains("Enter open PR"), "{shown}");
    press(&mut done_pane, KeyCode::Char('j'));
    let shown = text(&drawn(&mut done_pane, 120, 24));
    assert!(shown.contains("Enter open PR"), "{shown}");

    let unlisted = DependencySummary {
        target: "#999".to_owned(),
        worktree: None,
        pull: None,
    };
    let mut waiting_unlisted = building(5, "waits on unlisted");
    waiting_unlisted.land_after = Some(unlisted);
    let mut chart = pane_of(board(&[waiting_unlisted]));
    chart.turn_to(BoardTab::Dependencies);
    let _ = drawn(&mut chart, 120, 24);
    press(&mut chart, KeyCode::Char('h'));
    let shown = text(&drawn(&mut chart, 120, 24));
    assert!(!shown.contains("Enter open"), "{shown}");
    assert!(!shown.contains("A land after"), "{shown}");
    assert!(shown.contains("Tab board"), "{shown}");

    let mut waiting_pull = building(6, "waits on pull");
    waiting_pull.land_after = Some(chart::after_pull("acme/lune", 77));
    let mut pull_chart = pane_of(board(&[waiting_pull]));
    pull_chart.turn_to(BoardTab::Dependencies);
    let _ = drawn(&mut pull_chart, 120, 24);
    press(&mut pull_chart, KeyCode::Char('h'));
    let shown = text(&drawn(&mut pull_chart, 120, 24));
    assert!(shown.contains("Enter open PR"), "{shown}");
}

#[test]
fn loading_state_is_centered_before_board_arrives_and_handles_one_row() {
    let mut pane = BoardPane::default();
    for width in [80, 120, 200] {
        let buffer = drawn(&mut pane, width, 24);
        let shown = text(&buffer);
        assert!(shown.contains("Loading flow board…"), "{width}:\n{shown}");
        let spot = spot_of(&buffer, "Loading flow board…");
        assert!(spot.x > 0, "{width}: expected centered text at {spot:?}");
        moonlight::assert_buffer_contrast(&buffer, "loading flow board");
    }
    let one_row = drawn(&mut pane, 80, 1);
    assert!(
        text(&one_row).contains("Loading flow board…"),
        "{}",
        text(&one_row)
    );
    let tiny = drawn(&mut pane, 10, 1);
    assert!(!text(&tiny).is_empty(), "{}", text(&tiny));
}

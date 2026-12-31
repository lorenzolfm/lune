use std::collections::BTreeSet;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{FlowStatus, PauseReason, StepAt};
use lune_domain::projects::{ViewId, WorktreeId};
use lune_protocol::telemetry::{AgentUsage, TelemetryText, UsageWindow, UsedPermille};
use luned::hardware::Use;
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;

use crate::hardware;
use crate::machines::Machine;
use crate::moonlight;

use super::model::{
    AgentLine, AskLine, AutomationLine, AutomationRunDetail, Checks, Cost, FlowLine, Gauges,
    MachineWork, NeedTarget, Place, PullLine, Reach, ReviewLine, Spot,
};
use super::plots::{
    Pace, meter_colour, pace_of, parse_window_duration, quota_colour, quota_meter, spark, spark_3m,
};
use super::{
    AutomationDetail, AutomationTarget, Board, DashboardAction, DashboardPane, Jump, Section,
    State, Work,
};

fn wall() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_hours(500_000)
}

fn permille(value: u16) -> UsedPermille {
    UsedPermille::try_new(value).unwrap()
}

fn step(number: u32, total: u32) -> StepAt {
    StepAt::of(number, total).unwrap()
}

fn place(project: &str, worktree: &str) -> Place {
    Place {
        project: project.to_owned(),
        worktree: worktree.to_owned(),
        flow: None,
    }
}

fn remote(name: &str) -> Machine {
    Machine::Remote(name.parse().unwrap())
}

fn view_jump(on: Machine, worktree: u64, view: u64) -> Jump {
    Jump::View {
        on,
        worktree: WorktreeId::of(worktree).unwrap(),
        view: ViewId::of(view).unwrap(),
    }
}

fn wt_jump(on: Machine, worktree: u64) -> Jump {
    Jump::Worktree {
        on,
        worktree: WorktreeId::of(worktree).unwrap(),
    }
}

fn usage_windows(cost_micro_usd: Option<u64>, windows: Vec<(&str, u16, u64)>) -> AgentUsage {
    let windows = windows
        .into_iter()
        .map(|(label, used, left_secs)| UsageWindow {
            label: TelemetryText::parse(label).unwrap(),
            used_permille: permille(used),
            resets_at: Some(wall() + Duration::from_secs(left_secs)),
        })
        .collect();
    AgentUsage::new(windows, cost_micro_usd).unwrap()
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn screen_buffer(pane: &mut DashboardPane, width: u16, height: u16, focused: bool) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    pane.draw(&mut buffer, area, focused, SingleKeyShortcuts::Enabled);
    buffer
}

fn screen(pane: &mut DashboardPane, width: u16, height: u16) -> Vec<String> {
    let buffer = screen_buffer(pane, width, height, true);
    (0..height)
        .map(|y| {
            let row: String = (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn mock_fixture() -> Board {
    let now = wall();
    let mac = remote("mac");
    let homelab = remote("homelab");

    let claude_usage = usage_windows(
        Some(4_900_000),
        vec![
            ("5h", 780, 3600 + 52 * 60),
            ("7d", 310, 4 * 86_400 + 6 * 3600),
        ],
    );
    let codex_usage = usage_windows(Some(3_100_000), vec![("5h", 120, 3 * 3600 + 10 * 60)]);

    let make_agent = |name: &str,
                      proj: &str,
                      wt: &str,
                      on: Machine,
                      wt_id: u64,
                      view_id: u64,
                      harness: Harness,
                      state: State,
                      reason: Option<&str>,
                      age_secs: u64,
                      ctx: u16,
                      cost: Cost,
                      usage: Option<AgentUsage>| AgentLine {
        name: name.to_owned(),
        spot: Some(Spot {
            place: place(proj, wt),
            jump: view_jump(on, wt_id, view_id),
        }),
        harness: Some(harness),
        state,
        reason: reason.map(str::to_owned),
        since: Some(now - Duration::from_secs(age_secs)),
        context: Some(permille(ctx)),
        cost,
        usage,
    };

    let nixos_work = MachineWork {
        on: Machine::Local,
        name: "nixos".to_owned(),
        reach: Reach::Here,
        agents: vec![
            make_agent(
                "fix-auth-race",
                "lune",
                "issue-1188",
                Machine::Local,
                10,
                11,
                Harness::ClaudeCode,
                State::Blocked,
                Some("asks permission"),
                12 * 60,
                400,
                Cost::Reported(4_900_000),
                Some(claude_usage.clone()),
            ),
            make_agent(
                "builder-1203",
                "lune",
                "issue-1203",
                Machine::Local,
                12,
                13,
                Harness::ClaudeCode,
                State::Working,
                None,
                18 * 60,
                520,
                Cost::Reported(4_900_000),
                Some(claude_usage),
            ),
            make_agent(
                "implement-typo",
                "docs",
                "typo",
                Machine::Local,
                14,
                15,
                Harness::ClaudeCode,
                State::Working,
                None,
                2 * 60,
                90,
                Cost::Reported(1_300_000),
                None,
            ),
            make_agent(
                "review-1180",
                "lune",
                "issue-1180",
                Machine::Local,
                16,
                17,
                Harness::ClaudeCode,
                State::Idle,
                None,
                2 * 3600,
                380,
                Cost::Unreported,
                None,
            ),
            make_agent(
                "talk",
                "lune",
                "main",
                Machine::Local,
                18,
                19,
                Harness::ClaudeCode,
                State::Idle,
                None,
                5 * 3600,
                120,
                Cost::Unreported,
                None,
            ),
            make_agent(
                "spike-tui",
                "lune",
                "spike",
                Machine::Local,
                20,
                21,
                Harness::ClaudeCode,
                State::Idle,
                None,
                86_400,
                610,
                Cost::Reported(0),
                None,
            ),
        ],
        flows: vec![
            FlowLine {
                harness: Some(Harness::Pi),
                harness_next: None,
                name: "ship".to_owned(),
                place: place("lune", "issue-1203"),
                step: step(2, 3),
                stage: "review".to_owned(),
                badge: "running".to_owned(),
                status: FlowStatus::Running,
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                up_next: None,
                pending_hold: None,
                since: Some(now - Duration::from_mins(18)),
                jump: view_jump(Machine::Local, 12, 13),
            },
            FlowLine {
                harness: Some(Harness::ClaudeCode),
                harness_next: None,
                name: "ship".to_owned(),
                place: place("docs", "typo"),
                step: step(1, 3),
                stage: "implement".to_owned(),
                badge: "running".to_owned(),
                status: FlowStatus::Running,
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                up_next: None,
                pending_hold: None,
                since: Some(now - Duration::from_mins(2)),
                jump: view_jump(Machine::Local, 14, 15),
            },
        ],
        pulls: vec![
            PullLine {
                number: "#1207".to_owned(),
                spot: Some(Spot {
                    place: place("lune", "issue-1199"),
                    jump: wt_jump(Machine::Local, 30),
                }),
                draft: false,
                conflicting: false,
                checks: Checks {
                    pending: 0,
                    failed: 2,
                    passed: 12,
                },
            },
            PullLine {
                number: "#1204".to_owned(),
                spot: Some(Spot {
                    place: place("lune", "issue-1203"),
                    jump: wt_jump(Machine::Local, 12),
                }),
                draft: false,
                conflicting: false,
                checks: Checks {
                    pending: 0,
                    failed: 0,
                    passed: 14,
                },
            },
            PullLine {
                number: "#1209".to_owned(),
                spot: Some(Spot {
                    place: place("docs", "typo"),
                    jump: wt_jump(Machine::Local, 14),
                }),
                draft: true,
                conflicting: false,
                checks: Checks::default(),
            },
            PullLine {
                number: "#1210".to_owned(),
                spot: Some(Spot {
                    place: place("lune", "issue-1211"),
                    jump: wt_jump(Machine::Local, 31),
                }),
                draft: false,
                conflicting: false,
                checks: Checks::default(),
            },
        ],
        reviews: Vec::new(),
        asks: Vec::new(),
        automations: Vec::new(),
    };

    let mac_work = MachineWork {
        on: mac.clone(),
        name: "mac".to_owned(),
        reach: Reach::Reached,
        agents: vec![
            make_agent(
                "land-1195",
                "lune",
                "issue-1195",
                mac.clone(),
                40,
                41,
                Harness::ClaudeCode,
                State::Working,
                None,
                6 * 60,
                210,
                Cost::Reported(0),
                None,
            ),
            make_agent(
                "ci-runner",
                "garimpo",
                "runner",
                mac.clone(),
                42,
                43,
                Harness::Codex,
                State::Working,
                None,
                31 * 60,
                830,
                Cost::Reported(3_100_000),
                Some(codex_usage),
            ),
        ],
        flows: vec![
            FlowLine {
                harness: Some(Harness::Codex),
                harness_next: None,
                name: "ship".to_owned(),
                place: place("lune", "issue-1201"),
                step: step(2, 3),
                stage: "review".to_owned(),
                badge: "paused".to_owned(),
                status: FlowStatus::Paused {
                    reason: PauseReason::StepFailed,
                    taken_over: false,
                    notice_dismissed: false,
                },
                detail: Some("the step failed".to_owned()),
                awaiting_idle: None,
                limit_resets_at: None,
                up_next: None,
                pending_hold: None,
                since: Some(now - Duration::from_mins(40)),
                jump: wt_jump(mac.clone(), 44),
            },
            FlowLine {
                harness: Some(Harness::Antigravity),
                harness_next: None,
                name: "ship".to_owned(),
                place: place("lune", "issue-1195"),
                step: step(3, 3),
                stage: "land".to_owned(),
                badge: "running".to_owned(),
                status: FlowStatus::Running,
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                up_next: None,
                pending_hold: None,
                since: Some(now - Duration::from_mins(6)),
                jump: view_jump(mac.clone(), 40, 41),
            },
        ],
        pulls: vec![
            PullLine {
                number: "#1206".to_owned(),
                spot: Some(Spot {
                    place: place("lune", "issue-1195"),
                    jump: wt_jump(mac.clone(), 40),
                }),
                draft: false,
                conflicting: false,
                checks: Checks {
                    pending: 5,
                    failed: 0,
                    passed: 9,
                },
            },
            PullLine {
                number: "#1198".to_owned(),
                spot: Some(Spot {
                    place: place("garimpo", "runner"),
                    jump: wt_jump(mac.clone(), 42),
                }),
                draft: false,
                conflicting: false,
                checks: Checks {
                    pending: 0,
                    failed: 0,
                    passed: 8,
                },
            },
        ],
        reviews: Vec::new(),
        asks: Vec::new(),
        automations: Vec::new(),
    };

    let homelab_work = MachineWork {
        on: homelab.clone(),
        name: "homelab".to_owned(),
        reach: Reach::Unreached(
            "ssh: connect to host homelab port 22: No route to host".to_owned(),
        ),
        agents: Vec::new(),
        flows: Vec::new(),
        pulls: Vec::new(),
        reviews: Vec::new(),
        asks: Vec::new(),
        automations: Vec::new(),
    };

    let nixos_samples: Vec<Use> = (0..30)
        .map(|i| Use {
            cpu: permille(200 + u16::try_from((i * 37) % 600).unwrap()),
            memory: permille(710),
            disk: Some(permille(410)),
        })
        .collect();
    let mac_samples: Vec<Use> = (0..30)
        .map(|_| Use {
            cpu: permille(180),
            memory: permille(440),
            disk: Some(permille(620)),
        })
        .collect();

    Board {
        machines: vec![
            (
                nixos_work,
                Gauges {
                    used: Some(Use {
                        cpu: permille(580),
                        memory: permille(710),
                        disk: Some(permille(410)),
                    }),
                    samples: nixos_samples,
                },
            ),
            (
                mac_work,
                Gauges {
                    used: Some(Use {
                        cpu: permille(180),
                        memory: permille(440),
                        disk: Some(permille(620)),
                    }),
                    samples: mac_samples,
                },
            ),
            (
                homelab_work,
                Gauges {
                    used: None,
                    samples: Vec::new(),
                },
            ),
        ],
        github_budget: None,
        wall: now,
    }
}

fn board_single(agents: Vec<AgentLine>, flows: Vec<FlowLine>, pulls: Vec<PullLine>) -> Board {
    let work = Work {
        machines: vec![MachineWork {
            on: Machine::Local,
            name: "box".to_owned(),
            reach: Reach::Here,
            agents,
            flows,
            pulls,
            reviews: Vec::new(),
            asks: Vec::new(),
            automations: Vec::new(),
        }],
        github_budget: None,
    };
    Board::new(work, &hardware::Poll::default(), wall())
}

fn simple_agent(name: &str, state: State, view: u64, cost: Cost) -> AgentLine {
    AgentLine {
        name: name.to_owned(),
        spot: Some(Spot {
            place: place("lune", "issue-1"),
            jump: view_jump(Machine::Local, 2, view),
        }),
        harness: Some(Harness::ClaudeCode),
        state,
        reason: (state == State::Blocked).then(|| "asks permission".to_owned()),
        since: Some(wall() - Duration::from_secs(300)),
        context: Some(permille(420)),
        cost,
        usage: None,
    }
}

#[test]
fn render_120x40_shows_ranked_boxes_headings_counts_and_rows() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));
    let lines = screen(&mut pane, 120, 40);
    let text = lines.join("\n");

    assert!(
        lines[0].contains("lune")
            && lines[0].contains("3 need you")
            && lines[0].contains("4 working")
            && lines[0].contains("3 flows running")
            && lines[0].contains("6 PRs open")
            && lines[0].contains("1 of 3 machines down")
            && lines[0].contains("claude 5h 78%"),
        "summary header mismatch:\n{}",
        lines[0]
    );
    assert!(
        lines[39].contains("Tab next section"),
        "footer:\n{}",
        lines[39]
    );

    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
    };
    for (place, harness) in [
        ("lune/issue-1203", Harness::Pi),
        ("docs/typo", Harness::ClaudeCode),
        ("lune/issue-1195", Harness::Antigravity),
        ("lune/issue-1201", Harness::Codex),
    ] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains(place) && line.contains(crate::icons::harness(harness))),
            "{place}: {text}"
        );
    }
    let needs_at = pos("Needs you 3");
    let flows_at = pos("Flows 3 running");
    let pulls_at = pos("Pull requests 5");
    let agents_at = pos("Agents 4 working · 3 idle");
    let usage_at = pos("Usage");
    let machines_at = pos("Machines 3 · 1 down");
    assert!(needs_at < flows_at);
    assert!(flows_at < agents_at);
    assert!(pulls_at < usage_at);
    assert!(agents_at < machines_at);

    assert!(
        text.contains("paused at 2/3 review: the step failed"),
        "{text}"
    );
    assert!(text.contains("asks permission"), "{text}");
    assert!(text.contains("2 of 14 checks failed"), "{text}");
    assert!(
        text.contains("■▸□") && text.contains("2/3 review"),
        "{text}"
    );
    assert!(
        text.contains("● builder-1203") && text.contains("52%"),
        "{text}"
    );
    assert!(text.contains("○ review-1180"), "{text}");
    assert!(
        text.contains("◌ #1206") && text.contains("9/14 · 5 pending"),
        "{text}"
    );
    assert!(
        text.contains("✓ #1204") && text.contains("14/14 passed"),
        "{text}"
    );
    assert!(
        text.contains("Spend, running sessions") && text.contains("$14.20"),
        "{text}"
    );
    assert!(text.contains("2 sessions do not report cost"), "{text}");
    assert!(
        text.contains("● nixos") && text.contains("3m") && text.contains("6 agents"),
        "{text}"
    );
    assert!(
        text.contains("✗ homelab") && text.contains("unreached: ssh:"),
        "{text}"
    );
}

#[test]
fn render_80x24_stacks_sections_by_urgency_with_folds_and_machine_summary() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));
    let lines = screen(&mut pane, 80, 24);
    let text = lines.join("\n");

    assert!(
        lines[0].contains("3 need you")
            && lines[0].contains("4 working")
            && lines[0].contains("3 flows")
            && lines[0].contains("6 PRs")
            && lines[0].contains("1 machine down"),
        "narrow header:\n{}",
        lines[0]
    );
    assert!(
        lines[23].contains("Tab section"),
        "narrow footer:\n{}",
        lines[23]
    );

    let row_of = |needle: &str| {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle:?} in 80x24:\n{text}"))
    };
    let needs_row = row_of("── Needs you 3");
    let flows_row = row_of("── Flows 3 running");
    let agents_row = row_of("── Agents 4 working · 3 idle");
    let pulls_row = row_of("── Pull requests 5");
    let usage_row = row_of("── Usage");
    let machines_row = row_of("── Machines 3 · 1 down");
    assert!(
        needs_row < flows_row
            && flows_row < agents_row
            && agents_row < pulls_row
            && pulls_row < usage_row
            && usage_row < machines_row,
        "section order:\n{text}"
    );

    assert!(text.contains("+ 3 idle"), "idle tail folded:\n{text}");
    assert!(text.contains("+ 3 more"), "PR tail folded:\n{text}");
    assert!(
        lines[machines_row].contains("nixos 58% · mac 18% · homelab down"),
        "collapsed machine summary:\n{}",
        lines[machines_row]
    );
    assert!(text.contains("spend now $14.20"), "compact usage:\n{text}");
}

#[test]
fn each_agent_flow_and_pr_appears_on_exactly_one_row() {
    let mut fixture = mock_fixture();
    fixture.machines[0].0.pulls.push(PullLine {
        number: "#1215".to_owned(),
        spot: Some(Spot {
            place: place("lune", "conflict-branch"),
            jump: wt_jump(Machine::Local, 99),
        }),
        draft: false,
        conflicting: true,
        checks: Checks {
            pending: 0,
            failed: 0,
            passed: 4,
        },
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    let text = screen(&mut pane, 120, 40).join("\n");

    for unique in [
        "fix-auth-race",
        "builder-1203",
        "land-1195",
        "implement-typo",
        "ci-runner",
        "review-1180",
        "talk",
        "spike-tui",
        "lune/issue-1201",
        "lune/issue-1203",
        "#1207",
        "#1215",
        "#1206",
        "#1204",
        "#1198",
        "#1209",
        "#1210",
    ] {
        let count = text.matches(unique).count();
        if unique == "lune/issue-1203" {
            assert_eq!(count, 3, "worktree appears once per kind (flow, agent, PR)");
        } else {
            assert_eq!(
                count, 1,
                "{unique:?} must appear exactly once on the board:\n{text}"
            );
        }
    }
    assert!(text.contains("conflicts with base"), "{text}");
}

#[test]
fn tab_shift_tab_j_unfold_and_enter_work_across_all_six_sections() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));
    let _ = screen(&mut pane, 80, 24);

    assert_eq!(pane.focused_section(), Section::NeedsYou);
    let expected = [
        Section::Flows,
        Section::Agents,
        Section::PullRequests,
        Section::Usage,
        Section::Machines,
        Section::NeedsYou,
    ];
    for next in expected {
        assert_eq!(
            pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
        assert_eq!(pane.focused_section(), next);
    }
    assert_eq!(
        pane.key(&press(KeyCode::BackTab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Machines);
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::NeedsYou);

    let DashboardAction::Jump(first_jump) =
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled)
    else {
        panic!("Enter on Needs you item returns its Jump");
    };
    assert_eq!(first_jump, wt_jump(remote("mac"), 44));

    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::NeedsYou);
    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.focused_section(),
        Section::Flows,
        "j past last row of Needs you enters Flows"
    );

    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Agents);
    for _ in 0..4 {
        assert_eq!(
            pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
    assert_eq!(pane.focused_section(), Section::Agents);
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw,
        "Enter on + 3 idle unfolds Agents"
    );
    let unfolded = screen(&mut pane, 80, 24).join("\n");
    assert!(
        unfolded.contains("review-1180"),
        "unfolded idle agent visible:\n{unfolded}"
    );
    assert!(
        !unfolded.contains("+ 3 idle"),
        "fold row gone after unfold:\n{unfolded}"
    );
}

#[test]
fn hardware_cursor_follows_the_focused_row_in_both_layouts() {
    for (width, height) in [(120, 34), (80, 24)] {
        let mut pane = DashboardPane::default();
        pane.show(Arc::new(board_single(
            vec![
                simple_agent("one", State::Working, 3, Cost::Unreported),
                simple_agent("two", State::Working, 4, Cost::Unreported),
            ],
            Vec::new(),
            Vec::new(),
        )));
        let area = Rect::new(0, 0, width, height);
        let _ = screen(&mut pane, width, height);
        let _ = pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled);
        let _ = pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled);
        assert_eq!(pane.focused_section(), Section::Agents);
        for expected in ["one", "two"] {
            let mut buffer = Buffer::empty(area);
            let cursor = pane
                .draw(&mut buffer, area, true, SingleKeyShortcuts::Enabled)
                .expect("a focused dashboard has a cursor");
            let at = cursor.position;
            let row: String = (at.x..width).map(|x| buffer[(x, at.y)].symbol()).collect();
            assert!(row.contains(expected), "{expected}: {row}");
            let _ = pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled);
        }
    }
}

#[test]
fn cursor_and_focused_section_survive_board_refresh_and_reordering() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(
        vec![
            simple_agent("one", State::Working, 3, Cost::Unreported),
            simple_agent("two", State::Working, 4, Cost::Unreported),
        ],
        Vec::new(),
        Vec::new(),
    )));
    let _ = screen(&mut pane, 120, 34);
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Agents);
    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Jump(view_jump(Machine::Local, 2, 4))
    );

    pane.show(Arc::new(board_single(
        vec![
            simple_agent("one", State::Blocked, 3, Cost::Unreported),
            simple_agent("two", State::Working, 4, Cost::Unreported),
        ],
        Vec::new(),
        Vec::new(),
    )));
    assert_eq!(pane.focused_section(), Section::Agents);
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Jump(view_jump(Machine::Local, 2, 4)),
        "blocking one moves it to Needs you without moving cursor off two"
    );
}

#[test]
fn tall_board_at_80x24_can_scroll_every_line_into_view_including_usage_and_machines() {
    let mut fixture = mock_fixture();
    for (idx, project) in ["alpha", "beta", "gamma", "delta", "epsilon"]
        .iter()
        .enumerate()
    {
        let id = 200 + u64::try_from(idx).unwrap();
        fixture.machines[0].0.agents.push(AgentLine {
            name: format!("worker-{project}"),
            spot: Some(Spot {
                place: place(project, "main"),
                jump: view_jump(Machine::Local, id, id + 1),
            }),
            harness: Some(Harness::ClaudeCode),
            state: State::Idle,
            reason: None,
            since: Some(wall() - Duration::from_secs(600)),
            context: Some(permille(300)),
            cost: Cost::Reported(500_000 + u64::try_from(idx).unwrap() * 100_000),
            usage: None,
        });
    }

    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));

    let mut seen = BTreeSet::new();
    let mut collect = |pane: &mut DashboardPane| {
        for line in screen(pane, 80, 24) {
            seen.insert(line);
        }
    };
    collect(&mut pane);

    for _ in 0..80 {
        let action = pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled);
        collect(&mut pane);
        if action == DashboardAction::None {
            break;
        }
    }
    let all_seen: String = seen.into_iter().collect::<Vec<_>>().join("\n");
    assert!(
        all_seen.contains("Spend, running sessions"),
        "Usage spend reached:\n{all_seen}"
    );
    assert!(
        all_seen.contains("other"),
        "Usage folded other project reached:\n{all_seen}"
    );
    assert!(
        all_seen.contains("sessions do not report cost"),
        "Usage unreported count reached:\n{all_seen}"
    );
    assert!(
        all_seen.contains("● nixos") && all_seen.contains("6 agents")
            || all_seen.contains("11 agents"),
        "Machines nixos reached:\n{all_seen}"
    );
    assert!(
        all_seen.contains("● mac"),
        "Machines mac reached:\n{all_seen}"
    );
    assert!(
        all_seen.contains("✗ homelab"),
        "Machines homelab reached:\n{all_seen}"
    );
}

#[test]
fn drawn_buffer_uses_only_scope_9_colors_and_never_colors_numbers_with_status() {
    let allowed_fg = [
        Color::Reset,
        moonlight::YELLOW,
        moonlight::RED,
        moonlight::BLUE,
        moonlight::GREEN,
        moonlight::MUTE,
        moonlight::TEXT,
        moonlight::RULE,
        moonlight::ACCENT,
    ];
    let permitted_bg = [Color::Reset, moonlight::SURFACE];
    let status_colors = [
        moonlight::YELLOW,
        moonlight::RED,
        moonlight::BLUE,
        moonlight::GREEN,
    ];
    let border_chars = ["┌", "─", "┐", "│", "└", "┘", " "];

    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));

    for (w, h) in [(120u16, 40u16), (80u16, 24u16)] {
        let buf = screen_buffer(&mut pane, w, h, true);
        moonlight::assert_buffer_contrast(&buf, "dashboard");
        for y in 0..h {
            for x in 0..w {
                let cell = &buf[(x, y)];
                assert!(
                    allowed_fg.contains(&cell.fg),
                    "disallowed fg {:?} at ({x},{y}) on {w}x{h} symbol {:?}",
                    cell.fg,
                    cell.symbol()
                );
                assert!(
                    permitted_bg.contains(&cell.bg),
                    "disallowed bg {:?} at ({x},{y}) on {w}x{h}",
                    cell.bg
                );
                if cell.fg == moonlight::ACCENT {
                    assert!(
                        border_chars.contains(&cell.symbol()),
                        "ACCENT used on non-border symbol {:?} at ({x},{y}) on {w}x{h}",
                        cell.symbol()
                    );
                }
                if status_colors.contains(&cell.fg) {
                    let sym = cell.symbol();
                    assert!(
                        !sym.chars().all(|c| c.is_ascii_digit() || c == '%'),
                        "status color {:?} applied to number {:?} at ({x},{y}) on {w}x{h}",
                        cell.fg,
                        sym
                    );
                }
            }
        }
    }
}

#[test]
fn usage_pace_marker_and_ahead_of_pace_warning_rules() {
    let now = wall();
    assert_eq!(parse_window_duration("30m"), Some(Duration::from_mins(30)));
    assert_eq!(parse_window_duration("5h"), Some(Duration::from_hours(5)));
    assert_eq!(parse_window_duration("7d"), Some(Duration::from_hours(168)));
    assert_eq!(parse_window_duration("monthly"), None);
    assert_eq!(parse_window_duration("0h"), None);
    assert_eq!(parse_window_duration("0m"), None);
    assert_eq!(Pace::new(1001, NonZeroU64::new(1000).unwrap()), None);

    let left_1h52m = Some(now + Duration::from_mins(112));
    let pace = pace_of("5h", left_1h52m, now).expect("5h pace parses");
    assert!(
        (620..=635).contains(&pace.elapsed_permille()),
        "elapsed={}",
        pace.elapsed_permille()
    );
    assert_eq!(pace.column(16), 10);
    assert_eq!(pace.column(9), 5);

    let bar: String = quota_meter(permille(780), Some(pace), 16)
        .into_iter()
        .map(|seg| seg.text)
        .collect();
    assert!(bar.contains('┃'), "pace marker present: {bar}");
    assert_eq!(bar.chars().position(|c| c == '┃'), Some(11));

    let unknown_pace = pace_of("monthly", left_1h52m, now);
    assert_eq!(unknown_pace, None);
    let no_marker: String = quota_meter(permille(780), unknown_pace, 16)
        .into_iter()
        .map(|seg| seg.text)
        .collect();
    assert!(
        !no_marker.contains('┃'),
        "unknown label has no marker: {no_marker}"
    );

    assert_eq!(quota_colour(permille(780), Some(pace)), moonlight::YELLOW);
    let tenth = Pace::new(100, NonZeroU64::new(1000).unwrap()).unwrap();
    assert_eq!(quota_colour(permille(500), Some(tenth)), moonlight::YELLOW);
    assert_eq!(quota_colour(permille(490), Some(tenth)), moonlight::MUTE);
    assert_eq!(quota_colour(permille(600), Some(pace)), moonlight::MUTE);
    assert_eq!(quota_colour(permille(800), None), moonlight::YELLOW);
    assert_eq!(quota_colour(permille(950), None), moonlight::RED);
}

#[test]
fn meter_colour_thresholds_are_neutral_58_yellow_83_red_96() {
    assert_eq!(meter_colour(permille(580)), moonlight::MUTE);
    assert_eq!(meter_colour(permille(799)), moonlight::MUTE);
    assert_eq!(meter_colour(permille(800)), moonlight::YELLOW);
    assert_eq!(meter_colour(permille(830)), moonlight::YELLOW);
    assert_eq!(meter_colour(permille(949)), moonlight::YELLOW);
    assert_eq!(meter_colour(permille(950)), moonlight::RED);
    assert_eq!(meter_colour(permille(960)), moonlight::RED);
}

#[test]
fn no_name_is_cut_with_ellipsis_at_80_columns() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));
    let lines = screen(&mut pane, 80, 24);
    let text = lines.join("\n");
    assert!(
        !text.contains('…'),
        "no ellipsis anywhere at 80 cols:\n{text}"
    );
    for name in [
        "fix-auth-race",
        "builder-1203",
        "land-1195",
        "implement-typo",
        "ci-runner",
        "nixos",
        "mac",
        "homelab",
    ] {
        assert!(
            text.contains(name),
            "name {name:?} kept whole at 80 cols:\n{text}"
        );
    }
}

#[test]
fn empty_states_fit_in_80x24_with_nothing_needs_you_and_every_section_empty_line() {
    let board = board_single(Vec::new(), Vec::new(), Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let lines = screen(&mut pane, 80, 24);
    let text = lines.join("\n");

    assert!(text.contains("✓ Nothing needs you"), "{text}");
    assert!(text.contains("no flows"), "{text}");
    assert!(text.contains("no agents"), "{text}");
    assert!(text.contains("no open pull requests"), "{text}");
    assert!(text.contains("no usage or spend"), "{text}");
    assert!(text.contains("hardware not read yet"), "{text}");
    assert!(
        lines[23].contains("Tab next section") && !lines[23].contains("Enter"),
        "{text}"
    );
}

#[test]
fn sparkline_draws_two_samples_per_cell_and_3m_downsamples_to_15_cells() {
    let samples = [permille(0), permille(1000), permille(250), permille(500)];
    assert_eq!(spark(&samples, 2), "⢸⣠");
    assert_eq!(spark(&samples, 1), "⣠", "only the newest samples fit");
    assert_eq!(spark(&[permille(1000)], 3), "⡇");

    let sixty: Vec<UsedPermille> = (0..60)
        .map(|i| permille(u16::try_from((i * 15) % 1000).unwrap()))
        .collect();
    assert_eq!(spark_3m(&sixty, 15).chars().count(), 15);
}

#[test]
fn paused_flow_waits_on_user_until_notice_is_dismissed() {
    let flow = |notice_dismissed| FlowLine {
        harness: Some(Harness::Codex),
        harness_next: None,
        name: "ship".to_owned(),
        place: place("lune", "issue-1"),
        step: step(2, 3),
        stage: "review".to_owned(),
        badge: "paused".to_owned(),
        status: FlowStatus::Paused {
            reason: PauseReason::StepFailed,
            taken_over: false,
            notice_dismissed,
        },
        detail: None,
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(600)),
        jump: view_jump(Machine::Local, 2, 3),
    };
    let check = |notice_dismissed| {
        let mut pane = DashboardPane::default();
        pane.show(Arc::new(board_single(
            Vec::new(),
            vec![flow(notice_dismissed)],
            Vec::new(),
        )));
        screen(&mut pane, 120, 34).join("\n")
    };
    assert!(check(false).contains("Needs you 1"));
    assert!(check(true).contains("Needs you 0"));
    assert!(check(true).contains("✓ Nothing needs you"));
}

#[test]
fn a_paused_flow_that_needs_you_says_what_it_waits_for() {
    let flow = FlowLine {
        harness: Some(Harness::Codex),
        harness_next: None,
        name: "ship".to_owned(),
        place: place("lune", "issue-1"),
        step: step(2, 3),
        stage: "review".to_owned(),
        badge: "paused".to_owned(),
        status: FlowStatus::Paused {
            reason: PauseReason::UserPaused,
            taken_over: false,
            notice_dismissed: false,
        },
        detail: Some("you paused it".to_owned()),
        awaiting_idle: Some("current step is still ending".to_owned()),
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: None,
        jump: view_jump(Machine::Local, 2, 3),
    };
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(Vec::new(), vec![flow], Vec::new())));
    let shown = screen(&mut pane, 160, 34).join("\n");
    assert!(
        shown.contains("paused at 2/3 review: you paused it · current step is still ending"),
        "{shown}"
    );
}

#[test]
fn board_jumps_lists_each_item_once_and_includes_reviews_in_needs_you() {
    let mut fixture = mock_fixture();
    fixture.machines[0].0.reviews.push(ReviewLine {
        number: "#1220".to_owned(),
        spot: Some(Spot {
            place: place("lune", "review-pr"),
            jump: wt_jump(Machine::Local, 77),
        }),
    });
    let jumps = fixture.jumps();
    let unique: usize = jumps
        .iter()
        .filter(|jump| **jump == wt_jump(Machine::Local, 77))
        .count();
    assert_eq!(unique, 1);
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    let text = screen(&mut pane, 120, 40).join("\n");
    assert!(
        text.contains("review") && text.contains("#1220") && text.contains("findings to act on"),
        "{text}"
    );
}

#[test]
fn an_open_need_shows_in_needs_you_with_what_to_do_and_counts() {
    let mut fixture = mock_fixture();
    let before = {
        let mut pane = DashboardPane::default();
        pane.show(Arc::new(fixture.clone()));
        screen(&mut pane, 160, 40).join("\n")
    };
    fixture.machines[0].0.asks.push(AskLine {
        id: NonZeroU32::new(3).unwrap(),
        project: "elo".to_owned(),
        what: "gh's token lacks the workflow scope".to_owned(),
        action: "gh auth refresh -s workflow".to_owned(),
        since: Some(wall() - Duration::from_secs(600)),
        jump: Jump::Machine(Machine::Local),
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    let text = screen(&mut pane, 160, 40).join("\n");
    let row = text
        .lines()
        .find(|line| line.contains("asked"))
        .unwrap_or_else(|| panic!("{text}"));
    for said in [
        "elo",
        "need 3",
        "gh's token lacks the workflow scope",
        "do: gh auth refresh -s workflow",
    ] {
        assert!(row.contains(said), "{said}: {row}");
    }
    let count = |text: &str| {
        let at = text.find("Needs you ").unwrap();
        let digits: String = text[at + "Needs you ".len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse::<usize>().unwrap()
    };
    assert_eq!(count(&text), count(&before) + 1);
}

#[test]
fn narrow_scroll_keeps_cursor_visible_when_entering_tall_section_from_below() {
    let agents: Vec<AgentLine> = (0..30)
        .map(|idx| {
            let id = u64::try_from(idx + 10).unwrap();
            simple_agent(
                &format!("worker-{idx:02}"),
                State::Working,
                id,
                Cost::Unreported,
            )
        })
        .collect();
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(agents, Vec::new(), Vec::new())));
    let _ = screen(&mut pane, 80, 24);

    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Agents);
    for _ in 0..32 {
        let before = pane.focused_section();
        let _ = pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled);
        let _ = screen(&mut pane, 80, 24);
        if before != Section::Agents {
            break;
        }
        let _ = pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled);
        if pane.focused_section() == Section::PullRequests {
            break;
        }
    }
    assert_eq!(pane.focused_section(), Section::PullRequests);
    assert_eq!(
        pane.key(&press(KeyCode::Char('G')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    let _ = screen(&mut pane, 80, 24);
    assert_eq!(
        pane.key(&press(KeyCode::BackTab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::BackTab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::PullRequests);
    let _ = screen(&mut pane, 80, 24);
    assert_eq!(
        pane.key(&press(KeyCode::Char('k')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Agents);

    let lines = screen(&mut pane, 80, 24);
    let text = lines.join("\n");
    assert!(
        lines.iter().any(|line| line.contains("▸ ● worker-29")),
        "cursor on last row of tall Agents section must remain inside 80x24 viewport:\n{text}"
    );
}

#[test]
fn spend_other_bucket_scales_against_true_max_and_does_not_collide_with_project_named_other() {
    let mut agents = Vec::new();
    for (idx, project) in [
        "alpha", "beta", "gamma", "other", "delta", "epsilon", "zeta", "eta", "theta", "iota",
    ]
    .iter()
    .enumerate()
    {
        let id = u64::try_from(idx + 1).unwrap();
        agents.push(AgentLine {
            name: format!("agent-{project}"),
            spot: Some(Spot {
                place: place(project, "main"),
                jump: view_jump(Machine::Local, id, id + 100),
            }),
            harness: Some(Harness::ClaudeCode),
            state: State::Working,
            reason: None,
            since: Some(wall() - Duration::from_secs(60)),
            context: None,
            cost: Cost::Reported(1_000_000),
            usage: None,
        });
    }
    agents.push(AgentLine {
        name: "unspotted".to_owned(),
        spot: None,
        harness: Some(Harness::ClaudeCode),
        state: State::Working,
        reason: None,
        since: Some(wall() - Duration::from_secs(60)),
        context: None,
        cost: Cost::Reported(2_000_000),
        usage: None,
    });

    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(agents, Vec::new(), Vec::new())));
    let lines = screen(&mut pane, 120, 40);
    let text = lines.join("\n");
    assert!(
        text.contains("$12.00"),
        "total spend sums all 11 agents:\n{text}"
    );
    assert!(
        text.contains("$8.00"),
        "other bucket folds 6 tail + $2 unspotted:\n{text}"
    );
    let alpha_line = lines
        .iter()
        .find(|line| line.contains("alpha") && line.contains("$1.00"))
        .unwrap_or_else(|| panic!("alpha spend row missing:\n{text}"));
    let other_line = lines
        .iter()
        .find(|line| line.contains("other") && line.contains("$8.00"))
        .unwrap_or_else(|| panic!("other spend row missing:\n{text}"));
    let alpha_blocks = alpha_line.chars().filter(|&c| c == '█').count();
    let other_blocks = other_line.chars().filter(|&c| c == '█').count();
    assert!(
        alpha_blocks < other_blocks,
        "alpha ($1) must have fewer filled blocks ({alpha_blocks}) than other ($8) ({other_blocks}):\n{alpha_line}\n{other_line}"
    );
}

#[test]
fn control_characters_in_untrusted_text_are_sanitized_before_rendering() {
    let mut fixture = mock_fixture();
    fixture.machines[0].0.agents[0].name = "bad\x1b[31mname\r\nline2".to_owned();
    fixture.machines[0].0.agents[0].reason = Some("ask\x1b]0;pwn\x07\nperm".to_owned());
    fixture.machines[2].0.reach = Reach::Unreached("ssh failed\r\n\x1b[2Jno route".to_owned());

    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    for (w, h) in [(120u16, 40u16), (80u16, 24u16)] {
        let buf = screen_buffer(&mut pane, w, h, true);
        for y in 0..h {
            for x in 0..w {
                let sym = buf[(x, y)].symbol();
                assert!(
                    !sym.chars().any(char::is_control),
                    "control char leaked into cell ({x},{y}) at {w}x{h}: {sym:?}"
                );
            }
        }
    }
}

#[test]
fn wide_unicode_agent_names_keep_columns_aligned_and_box_corners_intact() {
    let agents = vec![
        simple_agent("🚀 fix-auth", State::Working, 10, Cost::Unreported),
        simple_agent("ascii-agent", State::Working, 11, Cost::Unreported),
        simple_agent("idle-one", State::Idle, 12, Cost::Unreported),
        simple_agent("done-one", State::Done, 13, Cost::Unreported),
        simple_agent("stop-one", State::Stopped, 14, Cost::Unreported),
        simple_agent("what-one", State::Other, 15, Cost::Unreported),
    ];
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(agents, Vec::new(), Vec::new())));
    let buf = screen_buffer(&mut pane, 100, 30, true);
    let lines = screen(&mut pane, 100, 30);
    let text = lines.join("\n");

    let col_of = |name: &str| {
        let y = lines
            .iter()
            .position(|line| line.contains(name))
            .unwrap_or_else(|| panic!("missing {name:?}:\n{text}"));
        (0..100u16)
            .find(|&x| {
                (0..4u16)
                    .map(|dx| buf[(x + dx, u16::try_from(y).unwrap())].symbol())
                    .collect::<String>()
                    == "lune"
            })
            .unwrap_or_else(|| panic!("missing place on {name:?} row:\n{}", lines[y]))
    };
    assert_eq!(
        col_of("fix-auth"),
        col_of("ascii-agent"),
        "wide unicode name must align with ASCII name:\n{text}"
    );

    for (y, line) in lines.iter().enumerate() {
        if line.contains('┌') {
            assert!(
                line.contains('┐'),
                "top border on row {y} lost its right corner ┐:\n{line}"
            );
        }
    }
}

#[test]
fn usage_blank_spacer_never_draws_cursor_marker_and_compact_wrap_aligns_windows() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));
    let _ = screen(&mut pane, 120, 40);
    for _ in 0..4 {
        assert_eq!(
            pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
    assert_eq!(pane.focused_section(), Section::Usage);
    for _ in 0..12 {
        let lines = screen(&mut pane, 120, 40);
        for line in &lines {
            if let Some((_, after)) = line.split_once("▸ ") {
                let inside = after.split('│').next().unwrap_or(after);
                assert!(
                    !inside.trim().is_empty(),
                    "cursor marker drawn on blank Usage spacer row:\n{line}"
                );
            }
        }
        if pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled)
            == DashboardAction::None
            || pane.focused_section() != Section::Usage
        {
            break;
        }
    }

    let mut narrow = DashboardPane::default();
    narrow.show(Arc::new(mock_fixture()));
    let lines = screen(&mut narrow, 45, 32);
    let text = lines.join("\n");
    let first = lines
        .iter()
        .find(|line| line.contains("claude") && line.contains("5h"))
        .unwrap_or_else(|| panic!("missing first claude compact row:\n{text}"));
    let wrapped = lines
        .iter()
        .find(|line| !line.contains("claude") && line.contains("7d"))
        .unwrap_or_else(|| panic!("missing wrapped claude 7d row:\n{text}"));
    assert_eq!(
        first.find("5h"),
        wrapped.find("7d"),
        "wrapped quota window aligns under first window:\n{first}\n{wrapped}"
    );
}

#[test]
fn long_machine_hostname_tightens_spacing_so_all_gauges_fit() {
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.machines[0].0.name =
        "sat12-dp151-dab4ddbb-f11e-473a-a41f-03b5b517189a-42BCBA7F326C".to_owned();
    board.machines[0].1.used = Some(Use {
        cpu: permille(430),
        memory: permille(610),
        disk: Some(permille(300)),
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 98, 26).join("\n");
    assert!(text.contains("cpu 43%"), "{text}");
    assert!(text.contains("mem 61%"), "{text}");
    assert!(text.contains("disk 30%"), "{text}");
    assert!(!text.contains('…'), "{text}");
}

fn row_text(buf: &Buffer, y: u16) -> String {
    assert!(y >= buf.area.top());
    assert!(y < buf.area.bottom());
    (buf.area.left()..buf.area.right())
        .map(|x| buf[(x, y)].symbol())
        .collect()
}

fn find_row_with(buf: &Buffer, needle: &str) -> u16 {
    assert_ne!(needle, "");
    for y in buf.area.top()..buf.area.bottom() {
        if row_text(buf, y).contains(needle) {
            return y;
        }
    }
    panic!("missing row containing {needle:?}");
}

fn assert_token_fg(buf: &Buffer, y: u16, token: &str, expected: Color) {
    assert_ne!(token, "");
    assert!(y >= buf.area.top());
    assert!(y < buf.area.bottom());
    let mut row = String::new();
    let mut cell_at_byte: Vec<(usize, u16)> = Vec::with_capacity(usize::from(buf.area.width));
    for x in buf.area.left()..buf.area.right() {
        cell_at_byte.push((row.len(), x));
        row.push_str(buf[(x, y)].symbol());
    }
    let byte_start = row
        .find(token)
        .unwrap_or_else(|| panic!("missing token {token:?} in row:\n{row}"));
    assert_eq!(
        row.rfind(token),
        Some(byte_start),
        "ambiguous token {token:?} appears multiple times in row:\n{row}"
    );
    let byte_end = byte_start + token.len();
    let matched: Vec<u16> = cell_at_byte
        .iter()
        .filter_map(|&(byte, x)| (byte >= byte_start && byte < byte_end).then_some(x))
        .collect();
    let rebuilt: String = matched.iter().map(|&x| buf[(x, y)].symbol()).collect();
    assert_eq!(
        rebuilt, token,
        "matched cells drifted for {token:?} in row:\n{row}"
    );
    for x in matched {
        assert_eq!(
            buf[(x, y)].fg,
            expected,
            "unexpected fg for {token:?} cell {:?} at ({x},{y}) in row:\n{row}",
            buf[(x, y)].symbol()
        );
    }
}

#[test]
fn barless_machine_gauge_labels_follow_meter_pressure_colors() {
    let cases = [
        (
            "normal",
            Use {
                cpu: permille(430),
                memory: permille(610),
                disk: Some(permille(300)),
            },
            ("43%", "61%", "30%"),
            moonlight::MUTE,
            moonlight::MUTE,
            moonlight::MUTE,
        ),
        (
            "warning",
            Use {
                cpu: permille(800),
                memory: permille(850),
                disk: Some(permille(940)),
            },
            ("80%", "85%", "94%"),
            moonlight::YELLOW,
            moonlight::YELLOW,
            moonlight::YELLOW,
        ),
        (
            "critical",
            Use {
                cpu: permille(950),
                memory: permille(970),
                disk: Some(permille(990)),
            },
            ("95%", "97%", "99%"),
            moonlight::RED,
            moonlight::RED,
            moonlight::RED,
        ),
        (
            "mixed-crit-norm-warn",
            Use {
                cpu: permille(950),
                memory: permille(794),
                disk: Some(permille(800)),
            },
            ("95%", "79%", "80%"),
            moonlight::RED,
            moonlight::MUTE,
            moonlight::YELLOW,
        ),
        (
            "mixed-norm-warn-crit",
            Use {
                cpu: permille(430),
                memory: permille(944),
                disk: Some(permille(950)),
            },
            ("43%", "94%", "95%"),
            moonlight::MUTE,
            moonlight::YELLOW,
            moonlight::RED,
        ),
    ];

    let layouts = [
        ("full", 120u16, 40u16, true, true),
        ("meters", 90u16, 26u16, true, false),
        ("numbers", 68u16, 26u16, false, false),
        ("compact", 48u16, 26u16, false, false),
    ];

    for (tier, used, (cpu_pct, mem_pct, disk_pct), cpu_colour, mem_colour, disk_colour) in cases {
        let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
        board.machines[0].1.used = Some(used);
        board.machines[0].1.samples = vec![used, used];
        let mut pane = DashboardPane::default();
        pane.show(Arc::new(board));

        for (layout_name, width, height, has_bars, has_spark) in layouts {
            let buf = screen_buffer(&mut pane, width, height, true);
            moonlight::assert_buffer_contrast(&buf, &format!("{tier}-{layout_name}"));
            let y = find_row_with(&buf, "● box");
            let row = row_text(&buf, y);

            assert_eq!(row.contains('▕'), has_bars, "{tier} {layout_name}:\n{row}");
            assert_eq!(
                row.contains("3m"),
                has_spark,
                "{tier} {layout_name}:\n{row}"
            );

            let expected_cpu_label = if has_bars {
                moonlight::MUTE
            } else {
                cpu_colour
            };
            let expected_mem_label = if has_bars {
                moonlight::MUTE
            } else {
                mem_colour
            };

            assert_token_fg(&buf, y, "cpu", expected_cpu_label);
            assert_token_fg(&buf, y, "mem", expected_mem_label);
            assert_token_fg(&buf, y, "disk", disk_colour);
            assert_token_fg(&buf, y, cpu_pct, moonlight::TEXT);
            assert_token_fg(&buf, y, mem_pct, moonlight::TEXT);
            assert_token_fg(&buf, y, disk_pct, moonlight::TEXT);
        }
    }

    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.machines[0].1.used = Some(Use {
        cpu: permille(960),
        memory: permille(820),
        disk: None,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    for _ in 0..5 {
        assert_eq!(
            pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
    assert_eq!(pane.focused_section(), Section::Machines);

    for (width, height) in [(68u16, 26u16), (48u16, 26u16)] {
        let buf = screen_buffer(&mut pane, width, height, true);
        moonlight::assert_buffer_contrast(&buf, "no-disk-focused");
        let y = find_row_with(&buf, "● box");
        let row = row_text(&buf, y);
        assert!(
            row.contains('▸'),
            "focused machine row should be active:\n{row}"
        );
        assert!(
            (buf.area.left()..buf.area.right()).any(|x| buf[(x, y)].bg == moonlight::SURFACE),
            "focused machine row should paint on SURFACE:\n{row}"
        );
        assert!(!row.contains("disk"), "{row}");
        assert_token_fg(&buf, y, "cpu", moonlight::RED);
        assert_token_fg(&buf, y, "mem", moonlight::YELLOW);
        assert_token_fg(&buf, y, "96%", moonlight::TEXT);
        assert_token_fg(&buf, y, "82%", moonlight::TEXT);
    }
}

#[test]
fn dashboard_renders_github_budget_in_usage_section() {
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    let now = wall();
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4250,
            resets_at: now + Duration::from_mins(40),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4960,
            resets_at: now + Duration::from_mins(55),
        }),
        backoff_until: Some(now + Duration::from_secs(45)),
        rate_limit_hits: 3,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 120, 40).join("\n");
    assert!(text.contains("GitHub"), "{text}");
    assert!(text.contains("waiting for GitHub"), "{text}");
    assert!(text.contains("4250/5000"), "{text}");
    assert!(text.contains("4960/5000"), "{text}");
}

fn rebuild_plan(pane: &mut DashboardPane) {
    if let Some(loaded) = &mut pane.loaded {
        loaded.cached = super::CachedPlan::build(&loaded.board, &pane.nav);
    }
}

fn plan_identity(pane: &DashboardPane) -> Option<(Option<super::FramedPlanKey>, usize)> {
    let loaded = pane.loaded.as_ref()?;
    let (key, ptr) = match &loaded.cached {
        super::CachedPlan::Unbounded(sections) => (None, sections[0].rows().as_ptr() as usize),
        super::CachedPlan::Framed { key, plan } => {
            (Some(*key), plan.sections[0].rows().as_ptr() as usize)
        }
    };
    Some((key, ptr))
}

#[test]
fn cached_plan_matches_fresh_renders_across_steady_frames_and_navigation() {
    let board = Arc::new(mock_fixture());
    let keys = [
        press(KeyCode::Char('j')),
        press(KeyCode::Char('j')),
        press(KeyCode::Char('k')),
        press(KeyCode::Tab),
        press(KeyCode::Tab),
        press(KeyCode::BackTab),
        press(KeyCode::PageDown),
        press(KeyCode::PageUp),
        press(KeyCode::Char('G')),
        press(KeyCode::Char('g')),
        press(KeyCode::Tab),
        press(KeyCode::Char('j')),
        press(KeyCode::Enter),
    ];

    for (width, height) in [(120u16, 40u16), (80u16, 24u16)] {
        let mut cached = DashboardPane::default();
        let mut fresh = DashboardPane::default();

        cached.show(Arc::clone(&board));
        fresh.show(Arc::clone(&board));
        rebuild_plan(&mut fresh);

        assert_eq!(
            screen_buffer(&mut cached, width, height, true),
            screen_buffer(&mut fresh, width, height, true),
        );

        let before_id = plan_identity(&cached);
        cached.show(Arc::clone(&board));
        assert_eq!(plan_identity(&cached), before_id);
        rebuild_plan(&mut fresh);
        assert_eq!(
            screen_buffer(&mut cached, width, height, true),
            screen_buffer(&mut fresh, width, height, true),
        );
        assert_eq!(plan_identity(&cached), before_id);

        for key in &keys {
            rebuild_plan(&mut fresh);
            let cached_action = cached.key(key, SingleKeyShortcuts::Enabled);
            let fresh_action = fresh.key(key, SingleKeyShortcuts::Enabled);
            assert_eq!(cached_action, fresh_action);
            rebuild_plan(&mut fresh);
            assert_eq!(
                screen_buffer(&mut cached, width, height, true),
                screen_buffer(&mut fresh, width, height, true),
            );
        }

        wheel(&mut cached, MouseEventKind::ScrollDown, 4, 4);
        rebuild_plan(&mut fresh);
        wheel(&mut fresh, MouseEventKind::ScrollDown, 4, 4);
        rebuild_plan(&mut fresh);
        assert_eq!(
            screen_buffer(&mut cached, width, height, true),
            screen_buffer(&mut fresh, width, height, true),
        );

        let (alt_w, alt_h) = if width == 120 { (80, 24) } else { (120, 40) };
        rebuild_plan(&mut fresh);
        assert_eq!(
            screen_buffer(&mut cached, alt_w, alt_h, true),
            screen_buffer(&mut fresh, alt_w, alt_h, true),
        );

        let mut updated = mock_fixture();
        updated.machines[0].0.agents.push(simple_agent(
            "fresh-agent",
            State::Blocked,
            99,
            Cost::Unreported,
        ));
        let updated = Arc::new(updated);
        cached.show(Arc::clone(&updated));
        fresh.show(Arc::clone(&updated));
        rebuild_plan(&mut fresh);
        assert_eq!(
            screen_buffer(&mut cached, width, height, true),
            screen_buffer(&mut fresh, width, height, true),
        );
    }
}

#[test]
fn cached_plan_reuses_plan_on_steady_frames_and_wide_navigation_and_rebuilds_on_changes() {
    let board = Arc::new(board_single(working_agents(30), Vec::new(), Vec::new()));
    let wide_area = Rect::new(0, 0, 120, 40);
    let shifted_wide = Rect::new(2, 1, 120, 40);
    let narrow_area = Rect::new(0, 0, 80, 24);
    let shifted_narrow = Rect::new(4, 2, 80, 24);

    let mut pane = DashboardPane::default();
    pane.show(Arc::clone(&board));
    assert_eq!(plan_identity(&pane).and_then(|(key, _)| key), None);

    let mut wide_buf = Buffer::empty(wide_area);
    pane.draw(&mut wide_buf, wide_area, true, SingleKeyShortcuts::Enabled);
    let wide_id = plan_identity(&pane).expect("wide plan cached");
    assert!(wide_id.0.is_some());

    pane.show(Arc::clone(&board));
    pane.draw(&mut wide_buf, wide_area, true, SingleKeyShortcuts::Enabled);
    assert_eq!(plan_identity(&pane), Some(wide_id));

    for key in [
        press(KeyCode::Char('j')),
        press(KeyCode::Char('k')),
        press(KeyCode::Tab),
        press(KeyCode::Tab),
        press(KeyCode::BackTab),
        press(KeyCode::PageDown),
        press(KeyCode::PageUp),
        press(KeyCode::Char('G')),
        press(KeyCode::Char('g')),
    ] {
        let _ = pane.key(&key, SingleKeyShortcuts::Enabled);
        pane.draw(&mut wide_buf, wide_area, true, SingleKeyShortcuts::Enabled);
        assert_eq!(
            plan_identity(&pane),
            Some(wide_id),
            "wide navigation must reuse the cached FramePlan"
        );
    }

    wheel(&mut pane, MouseEventKind::ScrollDown, 4, 4);
    pane.draw(&mut wide_buf, wide_area, true, SingleKeyShortcuts::Enabled);
    assert_eq!(plan_identity(&pane), Some(wide_id));

    let mut shifted_wide_buf = Buffer::empty(shifted_wide);
    pane.draw(
        &mut shifted_wide_buf,
        shifted_wide,
        true,
        SingleKeyShortcuts::Enabled,
    );
    let shifted_wide_id = plan_identity(&pane).expect("shifted wide plan cached");
    assert_ne!(shifted_wide_id.0, wide_id.0);

    let mut narrow_buf = Buffer::empty(narrow_area);
    pane.draw(
        &mut narrow_buf,
        narrow_area,
        true,
        SingleKeyShortcuts::Enabled,
    );
    let narrow_id = plan_identity(&pane).expect("narrow plan cached");
    assert_ne!(narrow_id.0, shifted_wide_id.0);

    let mut shifted_narrow_buf = Buffer::empty(shifted_narrow);
    pane.draw(
        &mut shifted_narrow_buf,
        shifted_narrow,
        true,
        SingleKeyShortcuts::Enabled,
    );
    assert_eq!(
        plan_identity(&pane),
        Some(narrow_id),
        "narrow plan depends only on dimensions, not origin"
    );

    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    let after_narrow_tab = plan_identity(&pane).expect("narrow plan rebuilt on focus change");
    assert_ne!(after_narrow_tab.0, narrow_id.0);

    let fresh_board = Arc::new(board_single(working_agents(30), Vec::new(), Vec::new()));
    pane.show(fresh_board);
    let after_new_board = plan_identity(&pane).expect("new board rebuilds cached plan");
    assert_ne!(after_new_board.1, after_narrow_tab.1);
}

fn wheel(pane: &mut DashboardPane, kind: MouseEventKind, column: u16, row: u16) {
    let mouse = MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    pane.mouse(mouse, Position::new(column, row));
}

fn working_agents(count: usize) -> Vec<AgentLine> {
    (0..count)
        .map(|idx| {
            let id = u64::try_from(idx + 10).unwrap();
            simple_agent(
                &format!("worker-{idx:02}"),
                State::Working,
                id,
                Cost::Unreported,
            )
        })
        .collect()
}

fn unfold_agents(pane: &mut DashboardPane, width: u16, height: u16) {
    let _ = screen(pane, width, height);
    while pane.focused_section() != Section::Agents {
        assert_eq!(
            pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
    for _ in 0..40 {
        if screen(pane, width, height)
            .iter()
            .any(|line| line.contains("▸") && line.contains("more"))
        {
            break;
        }
        assert_eq!(
            pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Char('g')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    while pane.focused_section() != Section::Agents {
        assert_eq!(
            pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
}

#[test]
fn wheel_over_a_wide_section_scrolls_only_that_section_and_leaves_the_cursor() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(
        working_agents(30),
        Vec::new(),
        Vec::new(),
    )));
    unfold_agents(&mut pane, 120, 40);
    let before = screen(&mut pane, 120, 40);
    let agents_top = before
        .iter()
        .position(|line| line.starts_with("┌ Agents 30"))
        .unwrap();
    let agents_left = |line: &str| line.chars().take(70).collect::<String>();
    let beside_agents = |line: &str| line.chars().skip(70).collect::<String>();
    assert!(
        before[agents_top + 1].contains("▸ ● worker-00"),
        "{before:#?}"
    );

    wheel(&mut pane, MouseEventKind::ScrollDown, 10, 12);
    let after = screen(&mut pane, 120, 40);
    assert!(
        agents_left(&after[agents_top + 1]).contains("  ● worker-03"),
        "a notch scrolls three rows:\n{}",
        after.join("\n")
    );
    assert!(
        after.iter().all(|line| !line.contains('▸')),
        "the cursor stays on worker-00, out of view:\n{}",
        after.join("\n")
    );
    for (y, (was, is)) in before.iter().zip(&after).enumerate() {
        if (agents_top..agents_top + 29).contains(&y) {
            assert_eq!(beside_agents(was), beside_agents(is), "row {y}");
        } else {
            assert_eq!(was, is, "only Agents scrolls, row {y}");
        }
    }

    wheel(&mut pane, MouseEventKind::ScrollDown, 10, 12);
    assert_eq!(
        screen(&mut pane, 120, 40),
        after,
        "the box ends at worker-29"
    );
    for (column, row) in [(100, 12), (10, 0), (10, 39)] {
        wheel(&mut pane, MouseEventKind::ScrollDown, column, row);
        assert_eq!(
            screen(&mut pane, 120, 40),
            after,
            "a wheel at {column},{row} is over no scrollable section"
        );
    }

    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Jump(view_jump(Machine::Local, 2, 10)),
        "Enter opens worker-00, where the cursor stayed"
    );
    wheel(&mut pane, MouseEventKind::ScrollUp, 10, 12);
    assert_eq!(screen(&mut pane, 120, 40), before);

    wheel(&mut pane, MouseEventKind::ScrollDown, 10, 12);
    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    let moved = screen(&mut pane, 120, 40);
    assert!(
        moved[agents_top + 1].contains("▸ ● worker-01"),
        "a key brings the view back to the cursor:\n{}",
        moved.join("\n")
    );
}

#[test]
fn wheel_over_the_narrow_layout_scrolls_the_whole_board() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(
        working_agents(30),
        Vec::new(),
        Vec::new(),
    )));
    unfold_agents(&mut pane, 80, 24);
    let before = screen(&mut pane, 80, 24);

    wheel(&mut pane, MouseEventKind::ScrollDown, 40, 0);
    let after = screen(&mut pane, 80, 24);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[23], before[23]);
    assert_eq!(
        after[1..20],
        before[4..23],
        "a notch moves every section up three rows:\n{}",
        after.join("\n")
    );

    wheel(&mut pane, MouseEventKind::ScrollUp, 40, 12);
    assert_eq!(screen(&mut pane, 80, 24), before);
    wheel(&mut pane, MouseEventKind::ScrollUp, 40, 12);
    wheel(&mut pane, MouseEventKind::ScrollUp, 40, 12);
    let top = screen(&mut pane, 80, 24);
    assert!(top[1].contains("Needs you"), "{}", top.join("\n"));

    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    let moved = screen(&mut pane, 80, 24);
    assert!(
        moved.iter().any(|line| line.contains("▸ ● worker-01")),
        "a key brings the board back to the cursor:\n{}",
        moved.join("\n")
    );
}

#[test]
fn a_key_that_cannot_move_the_cursor_still_brings_a_wheeled_board_back() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(
        working_agents(30),
        Vec::new(),
        Vec::new(),
    )));
    unfold_agents(&mut pane, 80, 24);
    assert_eq!(
        pane.key(&press(KeyCode::Char('g')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    let top = screen(&mut pane, 80, 24);
    wheel(&mut pane, MouseEventKind::ScrollDown, 40, 12);
    assert_ne!(screen(&mut pane, 80, 24), top);

    assert_eq!(
        pane.key(&press(KeyCode::Char('k')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw,
        "k cannot move above the first row, yet it brings the held board back"
    );
    assert_eq!(screen(&mut pane, 80, 24), top);
    assert_eq!(
        pane.key(&press(KeyCode::Char('k')), SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
}

#[test]
fn step_tracker_distinguishes_queued_from_paused() {
    let step = StepAt::of(2, 4).unwrap();
    let queued = super::plots::step_tracker(step, FlowStatus::Queued);
    let paused = super::plots::step_tracker(
        step,
        FlowStatus::Paused {
            reason: PauseReason::UserPaused,
            taken_over: false,
            notice_dismissed: false,
        },
    );
    assert_ne!(queued[1], paused[1]);
    assert_eq!(queued[1].text, "◦");
    assert_eq!(queued[1].style.fg, Some(moonlight::YELLOW));
}

#[test]
fn waiting_flows_stand_in_the_order_they_start_and_not_by_age() {
    let waiting = |name: &str, number: Option<u32>, age_secs: u64| FlowLine {
        badge: "queued".to_owned(),
        status: FlowStatus::Queued,
        up_next: number.and_then(NonZeroU32::new),
        since: Some(wall() - Duration::from_secs(age_secs)),
        ..running_flow(name, name)
    };
    let flows = vec![
        waiting("unnumbered", None, 900),
        waiting("second", Some(2), 600),
        waiting("first", Some(1), 60),
    ];
    let board = board_single(Vec::new(), flows, Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let shown = screen(&mut pane, 160, 32).join("\n");
    let at = |name: &str| {
        shown
            .find(name)
            .unwrap_or_else(|| panic!("{name}: {shown}"))
    };
    assert!(at("first") < at("second"), "{shown}");
    assert!(at("second") < at("unnumbered"), "{shown}");
}

#[test]
fn dashboard_queued_flow_row_shows_indicator_and_detail_without_ellipsis() {
    let flow = FlowLine {
        harness: None,
        harness_next: None,
        name: "ship".to_owned(),
        place: place("lune", "fix-auth"),
        step: StepAt::of(1, 3).unwrap(),
        stage: "implement".to_owned(),
        badge: "queued".to_owned(),
        status: FlowStatus::Queued,
        detail: Some("waits for a machine slot, 2 of 2 running".to_owned()),
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(30)),
        jump: wt_jump(Machine::Local, 1),
    };
    let board = board_single(Vec::new(), vec![flow], Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let wide = screen(&mut pane, 160, 32).join("\n");
    assert!(wide.contains("◦"), "{wide}");
    assert!(wide.contains("queued"), "{wide}");
    assert!(wide.contains("waits for a machine slot"), "{wide}");
    assert!(!wide.contains('…'), "{wide}");

    let narrow = screen(&mut pane, 80, 26).join("\n");
    assert!(narrow.contains("queued"), "{narrow}");
    assert!(!narrow.contains('…'), "{narrow}");

    let tight = screen(&mut pane, 50, 26).join("\n");
    let flow_line = tight
        .lines()
        .find(|line| line.contains("lune/fix-auth"))
        .expect("flow row renders at 50 cols");
    assert!(flow_line.contains("◦"), "{flow_line}");
    assert!(!flow_line.ends_with("  q"), "{flow_line}");
    assert!(!flow_line.ends_with("  qu"), "{flow_line}");
    assert!(!flow_line.ends_with("  que"), "{flow_line}");
    assert!(!flow_line.ends_with("  queu"), "{flow_line}");
    assert!(!flow_line.ends_with("  queue"), "{flow_line}");
}

fn running_flow(name: &str, worktree: &str) -> FlowLine {
    FlowLine {
        harness: Some(Harness::ClaudeCode),
        harness_next: None,
        name: name.to_owned(),
        place: place("lune", worktree),
        step: StepAt::of(2, 3).unwrap(),
        stage: "review".to_owned(),
        badge: "2/3 review".to_owned(),
        status: FlowStatus::Running,
        detail: None,
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_mins(41)),
        jump: wt_jump(Machine::Local, 1),
    }
}

#[test]
fn a_flow_row_leads_with_its_title_and_keeps_its_worktree_and_step_however_long_it_is() {
    let title = "Show what each ship flow is doing";
    let long = "Lead ship flow rows with what they are doing ".repeat(5);
    let wide = "修复会话标题在窄终端里的显示问题".repeat(4);
    let flows = vec![
        running_flow(title, "issue-1602"),
        running_flow("issue-9", "issue-9"),
        running_flow(&long, "issue-10"),
        running_flow(&wide, "issue-11"),
    ];
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(Vec::new(), flows, Vec::new())));
    for width in [70u16, 80, 120, 200] {
        let lines = screen(&mut pane, width, 40);
        let text = lines.join("\n");
        let row = |part: &str| {
            let found = lines.iter().find(|line| line.contains(part));
            found.unwrap_or_else(|| panic!("no row with {part:?} at {width}:\n{text}"))
        };
        for worktree in ["lune/issue-1602", "lune/issue-10", "lune/issue-11"] {
            let line = row(worktree);
            assert!(line.contains("2/3 review"), "{width}: {line}");
            assert!(line.contains("41m"), "{width}: {line}");
        }
        let first = row("lune/issue-1602");
        let leads = first.find("Show what each").expect("the title leads");
        assert!(leads < first.find("lune/issue-1602").unwrap(), "{first}");
        assert!(row("lune/issue-10").contains("Lead ship flow"), "{text}");
        assert!(row("lune/issue-11").contains("修"), "{text}");
        let once = row("issue-9");
        assert_eq!(once.matches("issue-9").count(), 1, "{once}");
        assert!(once.contains("lune"), "{once}");
    }
    let text = screen(&mut pane, 200, 40).join("\n");
    assert!(text.contains(title), "{text}");
}

#[test]
fn a_flow_row_sheds_its_tracker_then_its_age_before_its_title_loses_too_much() {
    let title = "Lead ship flow rows with what they are doing, not the worktree name";
    let flows = vec![running_flow(title, "cache-proofs")];
    let board = Arc::new(board_single(Vec::new(), flows, Vec::new()));
    let row_at = |width: u16| {
        let mut pane = DashboardPane::default();
        pane.show(Arc::clone(&board));
        let lines = screen(&mut pane, width, 40);
        let mut found = lines.into_iter().filter(|line| line.contains("lune/cache"));
        found.next().expect("the flow's row")
    };
    let stage = "2/3 review";
    for (width, tracker, age) in [(80, true, true), (64, false, true), (58, false, false)] {
        let row = row_at(width);
        assert!(row.contains("Lead ship flow rows wit"), "{width}: {row}");
        assert!(row.contains("lune/cache-proofs"), "{width}: {row}");
        assert!(row.contains(stage), "{width}: {row}");
        assert_eq!(row.contains('▸'), tracker, "{width}: {row}");
        assert_eq!(row.contains("41m"), age, "{width}: {row}");
    }
}

#[test]
fn a_folded_flows_heading_says_the_step_of_more_than_one_long_titled_flow() {
    let agents = [("one", 4), ("two", 5)];
    let agents =
        agents.map(|(name, view)| simple_agent(name, State::Working, view, Cost::Unreported));
    let flows = vec![
        running_flow("Fix lost file events and held pipes on macOS", "issue-1601"),
        running_flow("Lead ship flow rows with what they are doing", "issue-1602"),
    ];
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(agents.into(), flows, Vec::new())));
    let lines = screen(&mut pane, 80, 9);
    let heading = lines.iter().find(|line| line.contains("Flows 2"));
    let heading = heading.expect("the Flows heading");
    for shown in ["Fix lost file events", "Lead ship flow rows"] {
        assert!(heading.contains(shown), "{heading}");
    }
    assert_eq!(heading.matches("… 2/3").count(), 2, "{heading}");
}

#[test]
fn a_flow_that_needs_you_leads_with_its_title_and_says_why_however_long_it_is() {
    let mut flow = running_flow(&"Lead with the title ".repeat(8), "issue-1602");
    flow.status = FlowStatus::Paused {
        reason: PauseReason::StepFailed,
        taken_over: false,
        notice_dismissed: false,
    };
    flow.detail = Some("the step failed".to_owned());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board_single(Vec::new(), vec![flow], Vec::new())));
    for width in [80u16, 120, 200] {
        let lines = screen(&mut pane, width, 30);
        let line = lines
            .iter()
            .find(|line| line.contains("lune/issue-1602"))
            .unwrap_or_else(|| panic!("no row at {width}:\n{}", lines.join("\n")));
        assert!(line.contains("Lead with the title"), "{width}: {line}");
        assert!(line.contains("review"), "{width}: {line}");
    }
}

#[test]
fn dashboard_flow_row_shows_pending_harness_switch() {
    let flow = FlowLine {
        harness: Some(Harness::ClaudeCode),
        harness_next: Some(FlowHarness::Codex),
        name: "ship".to_owned(),
        place: place("lune", "switch-harness"),
        step: StepAt::of(2, 3).unwrap(),
        stage: "implement".to_owned(),
        badge: "2/3 implement".to_owned(),
        status: FlowStatus::Running,
        detail: None,
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(30)),
        jump: wt_jump(Machine::Local, 1),
    };
    let board = board_single(Vec::new(), vec![flow], Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let wide = screen(&mut pane, 160, 32).join("\n");
    assert!(wide.contains("→ codex"), "{wide}");
}

#[test]
fn dashboard_shows_held_flow_in_needs_you_and_in_flows_once_dismissed() {
    let held = |notice_dismissed| FlowLine {
        harness: Some(Harness::ClaudeCode),
        harness_next: None,
        name: "default".to_owned(),
        place: place("lune", "hold-land"),
        step: StepAt::of(3, 3).unwrap(),
        stage: "land".to_owned(),
        badge: "held".to_owned(),
        status: FlowStatus::Held { notice_dismissed },
        detail: Some("waiting for deploy".to_owned()),
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(30)),
        jump: wt_jump(Machine::Local, 1),
    };

    let board = board_single(Vec::new(), vec![held(false)], Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let wide = screen(&mut pane, 160, 32).join("\n");
    assert!(
        wide.contains("held before land: waiting for deploy"),
        "{wide}"
    );

    let dismissed_board = board_single(Vec::new(), vec![held(true)], Vec::new());
    pane.show(Arc::new(dismissed_board));
    let dismissed_wide = screen(&mut pane, 160, 32).join("\n");
    assert!(dismissed_wide.contains("1 held"), "{dismissed_wide}");
    assert!(
        dismissed_wide.contains("waiting for deploy"),
        "{dismissed_wide}"
    );
}

#[test]
fn dashboard_shows_the_pending_hold_of_each_unfinished_flow_and_clips_it_narrowly() {
    let held = |name: &str, status, detail: Option<&str>, hold: &str| FlowLine {
        status,
        detail: detail.map(str::to_owned),
        pending_hold: Some(hold.to_owned()),
        ..running_flow(name, name)
    };
    let paused = FlowStatus::Paused {
        reason: PauseReason::UserPaused,
        taken_over: false,
        notice_dismissed: true,
    };
    let limited = FlowStatus::Paused {
        reason: PauseReason::GitHubRateLimited,
        taken_over: false,
        notice_dismissed: false,
    };
    let running = FlowStatus::Running;
    let board = board_single(
        Vec::new(),
        vec![
            held("by-hand", running, None, "hold: wait for QA signoff"),
            held("stacked", running, None, "lands after #1606"),
            held("resting", paused, None, "hold: freeze window"),
            held("limited", limited, None, "lands after #7"),
            held(
                "queued-up",
                FlowStatus::Queued,
                Some("2 flows ahead"),
                "lands after #99",
            ),
        ],
        Vec::new(),
    );
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));

    let wide = screen(&mut pane, 160, 32);
    let row = |name: &str| {
        let row = wide.iter().find(|row| row.contains(name));
        row.unwrap_or_else(|| panic!("{name}: {wide:#?}"))
    };
    assert!(row("by-hand").contains("  hold: wait for QA signoff"));
    assert!(row("stacked").contains("  lands after #1606"));
    assert!(row("resting").contains("  hold: freeze window"));
    assert!(row("limited").contains(" · lands after #7"));
    assert!(row("queued-up").contains("queued · 2 flows ahead · lands after #99"));

    let narrow = screen(&mut pane, 44, 32);
    for line in &narrow {
        assert!(line.chars().count() <= 44, "line overflowed: {line}");
    }
    let joined = narrow.join("\n");
    assert!(joined.contains("by-hand"), "{joined}");
    assert!(joined.contains("stacked"), "{joined}");
}

#[test]
fn limit_waiting_flows_do_not_need_you_and_render_in_waiting_flows_pane() {
    let quota_flow = FlowLine {
        harness: Some(Harness::ClaudeCode),
        harness_next: None,
        name: "ship".to_owned(),
        place: place("lune", "quota-wait"),
        step: StepAt::of(2, 3).unwrap(),
        stage: "implement".to_owned(),
        badge: "agent quota limit".to_owned(),
        status: FlowStatus::Paused {
            reason: PauseReason::AgentQuotaLimited,
            taken_over: false,
            notice_dismissed: false,
        },
        detail: Some("waiting for agent quota until 18:20 UTC: 5-hour limit reached".to_owned()),
        awaiting_idle: None,
        limit_resets_at: Some(wall() + Duration::from_secs(3600)),
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(60)),
        jump: wt_jump(Machine::Local, 10),
    };
    let github_flow = FlowLine {
        harness: Some(Harness::Codex),
        harness_next: None,
        name: "ship".to_owned(),
        place: place("lune", "github-wait"),
        step: StepAt::of(3, 3).unwrap(),
        stage: "land".to_owned(),
        badge: "GitHub rate limit".to_owned(),
        status: FlowStatus::Paused {
            reason: PauseReason::GitHubRateLimited,
            taken_over: false,
            notice_dismissed: false,
        },
        detail: Some("waiting for GitHub's rate limit until 19:00 UTC: API rate limit".to_owned()),
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(120)),
        jump: wt_jump(Machine::Local, 11),
    };
    let board = board_single(Vec::new(), vec![quota_flow, github_flow], Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let rendered = screen(&mut pane, 160, 34).join("\n");
    assert!(rendered.contains("0 need you"), "{rendered}");
    assert!(rendered.contains("Needs you 0"), "{rendered}");
    assert!(rendered.contains("✓ Nothing needs you"), "{rendered}");
    assert!(rendered.contains("2 waiting"), "{rendered}");
    assert!(
        rendered.contains("waiting · agent quota until"),
        "{rendered}"
    );
    assert!(
        rendered.contains("waiting · GitHub's rate limit until 19:00"),
        "{rendered}"
    );
}

#[test]
fn a_pending_harness_switch_outlasts_the_machine_name_on_a_narrow_row() {
    let mut fixture = mock_fixture();
    let machine = fixture.machines[0].0.name.clone();
    fixture.machines[0].0.flows.truncate(1);
    fixture.machines[1].0.flows.clear();
    let flow = &mut fixture.machines[0].0.flows[0];
    flow.harness_next = Some(FlowHarness::Antigravity);
    let name = flow.place.named();
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    let mut with_machine = 0;
    let mut without_machine = 0;
    for width in 40..160 {
        let drawn = screen(&mut pane, width, 40);
        let Some(row) = drawn
            .iter()
            .find(|row| row.contains(&name) && row.contains("→"))
        else {
            continue;
        };
        if row.contains(&machine) {
            assert!(row.contains("→ agy"), "{width}: {row}");
            with_machine += 1;
        } else {
            without_machine += 1;
        }
    }
    assert!(with_machine > 0, "a wide row names the machine");
    assert!(without_machine > 0, "a narrow row drops the machine first");
}

#[test]
fn asked_rows_jump_to_orchestrator_resolve_with_r_and_show_action_in_narrow_layout() {
    let mut fixture = mock_fixture();
    let target_jump = Jump::View {
        on: Machine::Local,
        worktree: WorktreeId::of(70).unwrap(),
        view: ViewId::of(71).unwrap(),
    };
    fixture.machines[0].0.asks.push(AskLine {
        id: NonZeroU32::new(9).unwrap(),
        project: "elo".to_owned(),
        what: "token expired".to_owned(),
        action: "gh auth login".to_owned(),
        since: Some(wall() - Duration::from_secs(3600)),
        jump: target_jump.clone(),
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));

    assert_eq!(
        pane.key(&press(KeyCode::Char('r')), SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
    let wide = screen(&mut pane, 120, 40);
    assert!(
        wide[39].contains("r resolve"),
        "footer should show r resolve on focused asked row:\n{}",
        wide[39]
    );

    let repeat =
        KeyEvent::new_with_kind(KeyCode::Char('r'), KeyModifiers::NONE, KeyEventKind::Repeat);
    assert_eq!(
        pane.key(&repeat, SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
    assert_eq!(
        pane.key(&press(KeyCode::Char('d')), SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Jump(target_jump)
    );
    assert_eq!(
        pane.key(&press(KeyCode::Char('r')), SingleKeyShortcuts::Enabled),
        DashboardAction::ResolveNeed(NeedTarget {
            on: Machine::Local,
            id: NonZeroU32::new(9).unwrap(),
        })
    );

    assert_eq!(
        pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Char('r')), SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
    let after_move = screen(&mut pane, 120, 40);
    assert!(
        !after_move[39].contains("r resolve"),
        "footer should hide r resolve on non-asked row:\n{}",
        after_move[39]
    );

    assert_eq!(
        pane.key(&press(KeyCode::Char('k')), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    let narrow = screen(&mut pane, 80, 24).join("\n");
    assert!(narrow.contains("token expired"), "{narrow}");
    assert!(narrow.contains("do: gh auth login"), "{narrow}");
    assert!(narrow.contains("r resolve"), "{narrow}");
}

#[test]
fn resolve_follows_a_need_across_refreshes_and_requires_a_visible_selection() {
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    let ask = |id| AskLine {
        id: NonZeroU32::new(id).unwrap(),
        project: "lune".to_owned(),
        what: format!("request {id}"),
        action: "sign in".to_owned(),
        since: Some(wall() - Duration::from_secs(10 - u64::from(id))),
        jump: Jump::Machine(Machine::Local),
    };
    board.machines[0].0.asks = vec![ask(1), ask(2), ask(3)];
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board.clone()));
    let resolve = press(KeyCode::Char('r'));
    let second = DashboardAction::ResolveNeed(NeedTarget {
        on: Machine::Local,
        id: NonZeroU32::new(2).unwrap(),
    });
    screen(&mut pane, 80, 12);
    assert_eq!(
        pane.key(&press(KeyCode::Down), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&resolve, SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
    screen(&mut pane, 80, 12);
    assert_eq!(pane.key(&resolve, SingleKeyShortcuts::Enabled), second);

    board.machines[0].0.asks.remove(0);
    board.machines[0].0.asks[0].jump = view_jump(Machine::Local, 20, 22);
    pane.show(Arc::new(board.clone()));
    screen(&mut pane, 80, 12);
    assert_eq!(pane.key(&resolve, SingleKeyShortcuts::Enabled), second);
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Enabled),
        DashboardAction::Jump(view_jump(Machine::Local, 20, 22))
    );
    screen(&mut pane, 80, 8);
    wheel(&mut pane, MouseEventKind::ScrollDown, 40, 2);
    let scrolled = screen(&mut pane, 80, 8);
    assert!(!scrolled.join("\n").contains("request 2"));
    assert!(!scrolled.join("\n").contains("r resolve"), "{scrolled:?}");
    assert_eq!(
        pane.key(&resolve, SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );

    assert_eq!(
        pane.key(&press(KeyCode::Home), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    screen(&mut pane, 80, 12);
    assert_eq!(pane.key(&resolve, SingleKeyShortcuts::Enabled), second);
    board.machines[0].0.asks.remove(0);
    pane.show(Arc::new(board));
    assert_eq!(
        pane.key(&resolve, SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
    screen(&mut pane, 80, 12);
    assert_eq!(
        pane.key(&resolve, SingleKeyShortcuts::Enabled),
        DashboardAction::ResolveNeed(NeedTarget {
            on: Machine::Local,
            id: NonZeroU32::new(3).unwrap(),
        })
    );
    screen_buffer(&mut pane, 80, 12, false);
    assert_eq!(
        pane.key(&resolve, SingleKeyShortcuts::Enabled),
        DashboardAction::None
    );
}

#[test]
fn dashboard_shows_only_valid_open_pull_details() {
    use luned::api::{self, pull_request};

    let open = |mergeability| {
        pull_request::Detail::Open(pull_request::Open {
            draft: true,
            checks: None,
            mergeability,
        })
    };
    #[expect(
        deprecated,
        reason = "obsolete checks must not fill in missing open checks"
    )]
    let pull = api::PullRequest {
        dir: "/w/repo".to_owned(),
        url: "https://github.com/o/r/pull/7".to_owned(),
        detail: Some(open(api::Mergeability::Conflicting.into())),
        checks: Some(api::Checks {
            failed: 1,
            ..api::Checks::default()
        }),
        ..api::PullRequest::default()
    };
    let host = api::Host {
        projects: Some(api::Projects {
            held: Some(api::projects::Held::Kept(api::projects::Kept::default())),
        }),
        pull_requests: vec![
            api::PullRequest {
                detail: Some(open(99)),
                ..pull.clone()
            },
            api::PullRequest {
                url: String::new(),
                ..pull.clone()
            },
            api::PullRequest {
                detail: None,
                ..pull.clone()
            },
            api::PullRequest {
                detail: Some(pull_request::Detail::Merged(())),
                ..pull.clone()
            },
            pull,
        ],
        ..api::Host::default()
    };
    let projected = crate::projected::Projected::adapted(&host).unwrap();
    let work = Work::of(&host, &projected, "here");
    assert_eq!(
        work.machines[0].pulls,
        [PullLine {
            number: "#7".to_owned(),
            spot: None,
            draft: true,
            conflicting: true,
            checks: Checks::default(),
        }]
    );
}

#[test]
fn work_of_resolves_needs_to_main_or_project_orchestrator_or_machine_fallback() {
    let main_orch = luned::api::Terminal {
        id: 11,
        folder: "/state/main".to_owned(),
        role: Some(luned::api::TerminalRole::MainOrchestrator.into()),
        state: Some(luned::api::terminal::State::Running(
            luned::api::terminal::Running {
                key: Some(luned::api::TerminalKey {
                    id: 11,
                    made_at: Some(prost_types::Timestamp {
                        seconds: 1,
                        nanos: 0,
                    }),
                }),
                ..luned::api::terminal::Running::default()
            },
        )),
        ..luned::api::Terminal::default()
    };
    let project_orch = luned::api::Terminal {
        id: 22,
        folder: "/w/lune/main".to_owned(),
        role: Some(luned::api::TerminalRole::ProjectOrchestrator.into()),
        state: Some(luned::api::terminal::State::Running(
            luned::api::terminal::Running {
                key: Some(luned::api::TerminalKey {
                    id: 22,
                    made_at: Some(prost_types::Timestamp {
                        seconds: 1,
                        nanos: 0,
                    }),
                }),
                ..luned::api::terminal::Running::default()
            },
        )),
        ..luned::api::Terminal::default()
    };
    let main_project = luned::api::Project {
        id: 1,
        name: "Orchestrator".to_owned(),
        dir: "/state/main".to_owned(),
        holds: Some(luned::api::project::Holds::Folder(luned::api::Worktree {
            id: 10,
            name: "Orchestrator".to_owned(),
            folder: "/state/main".to_owned(),
            seen: Some(luned::api::worktree::Seen::Unread(())),
            terminals: vec![main_orch],
            ..luned::api::Worktree::default()
        })),
        ..luned::api::Project::default()
    };
    let lune_project = luned::api::Project {
        id: 2,
        name: "lune".to_owned(),
        dir: "/w/lune".to_owned(),
        holds: Some(luned::api::project::Holds::Folder(luned::api::Worktree {
            id: 20,
            name: "main".to_owned(),
            folder: "/w/lune".to_owned(),
            seen: Some(luned::api::worktree::Seen::Unread(())),
            terminals: vec![project_orch],
            ..luned::api::Worktree::default()
        })),
        ..luned::api::Project::default()
    };
    let host = luned::api::Host {
        projects: Some(luned::api::Projects {
            held: Some(luned::api::projects::Held::Kept(
                luned::api::projects::Kept {
                    projects: vec![main_project, lune_project],
                    version: None,
                },
            )),
        }),
        needs: vec![
            luned::api::Need {
                id: 1,
                project: "main".to_owned(),
                what: "disk full".to_owned(),
                action: "free space".to_owned(),
                since: None,
            },
            luned::api::Need {
                id: 2,
                project: "lune".to_owned(),
                what: "login".to_owned(),
                action: "gh auth login".to_owned(),
                since: None,
            },
            luned::api::Need {
                id: 3,
                project: "stopped".to_owned(),
                what: "restart".to_owned(),
                action: "start orchestrator".to_owned(),
                since: None,
            },
        ],
        ..luned::api::Host::default()
    };
    let projected = crate::projected::Projected::adapted(&host).expect("projected");
    let work = Work::of(&host, &projected, "here");
    let asks = &work.machines[0].asks;
    assert_eq!(asks.len(), 3);
    assert_eq!(
        asks[0].jump,
        Jump::View {
            on: Machine::Local,
            worktree: WorktreeId::of(10).unwrap(),
            view: ViewId::of(11).unwrap(),
        }
    );
    assert_eq!(
        asks[1].jump,
        Jump::View {
            on: Machine::Local,
            worktree: WorktreeId::of(20).unwrap(),
            view: ViewId::of(22).unwrap(),
        }
    );
    assert_eq!(asks[2].jump, Jump::Machine(Machine::Local));

    let mut host = host;
    let Some(luned::api::projects::Held::Kept(kept)) = &mut host.projects.as_mut().unwrap().held
    else {
        unreachable!()
    };
    let Some(luned::api::project::Holds::Folder(folder)) = &mut kept.projects[1].holds else {
        unreachable!()
    };
    folder.terminals[0].state = Some(luned::api::terminal::State::Ended(
        luned::api::terminal::Ended {
            key: Some(luned::api::TerminalKey {
                id: 22,
                made_at: Some(prost_types::Timestamp {
                    seconds: 1,
                    nanos: 0,
                }),
            }),
            titled: None,
        },
    ));
    let projected = crate::projected::Projected::adapted(&host).unwrap();
    let work = Work::of(&host, &projected, "here");
    assert_eq!(work.machines[0].asks[1].jump, Jump::Machine(Machine::Local));
}

#[test]
fn dashboard_respects_single_key_shortcuts_modes() {
    let mut fixture = mock_fixture();
    let target_jump = Jump::View {
        on: Machine::Local,
        worktree: WorktreeId::of(70).unwrap(),
        view: ViewId::of(71).unwrap(),
    };
    fixture.machines[0].0.asks.push(AskLine {
        id: NonZeroU32::new(9).unwrap(),
        project: "elo".to_owned(),
        what: "token expired".to_owned(),
        action: "gh auth login".to_owned(),
        since: Some(wall() - Duration::from_secs(3600)),
        jump: target_jump.clone(),
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    let _ = screen(&mut pane, 120, 40);

    let area = Rect::new(0, 0, 120, 40);
    for (mode, footer) in [
        (
            SingleKeyShortcuts::Alt,
            "Alt j/k move · Enter open · Alt R resolve · Alt g/G first/last · Alt ? keys",
        ),
        (
            SingleKeyShortcuts::Disabled,
            "Tab next section · Shift-Tab back · Enter open · Space l R resolve",
        ),
    ] {
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, true, mode);
        let shown: String = (0..area.width).map(|x| buffer[(x, 39)].symbol()).collect();
        assert!(shown.contains(footer), "{mode:?}: {shown}");
    }

    for ch in ['j', 'k', 'g', 'G', 'r'] {
        assert_eq!(
            pane.key(&press(KeyCode::Char(ch)), SingleKeyShortcuts::Disabled),
            DashboardAction::None,
            "bare {ch} suppressed in Disabled mode"
        );
        assert_eq!(
            pane.key(&press(KeyCode::Char(ch)), SingleKeyShortcuts::Alt),
            DashboardAction::None,
            "bare {ch} suppressed in Alt mode"
        );
    }
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT),
            SingleKeyShortcuts::Alt
        ),
        DashboardAction::None,
        "Alt+r stays free for dictation"
    );
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('R'), KeyModifiers::ALT | KeyModifiers::SHIFT),
            SingleKeyShortcuts::Alt
        ),
        DashboardAction::ResolveNeed(NeedTarget {
            on: Machine::Local,
            id: NonZeroU32::new(9).unwrap(),
        })
    );
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT),
            SingleKeyShortcuts::Alt
        ),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Up), SingleKeyShortcuts::Disabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Enter), SingleKeyShortcuts::Disabled),
        DashboardAction::Jump(target_jump)
    );
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Disabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::BackTab), SingleKeyShortcuts::Disabled),
        DashboardAction::Redraw
    );
}

#[test]
fn automations_render_next_run_and_recent_outcomes_in_wide_and_narrow_layouts() {
    let now = wall();
    let host = luned::api::Host {
        automations: vec![
            luned::api::AutomationSummary {
                id: "daily-triage".to_owned(),
                name: "daily-triage".to_owned(),
                project: "lune".to_owned(),
                schedule_label: "daily 09:00".to_owned(),
                timezone: "UTC".to_owned(),
                paused: false,
                next_run_at: Some((now + Duration::from_mins(90)).into()),
                last_run_status: luned::api::AutomationRunStatus::Succeeded as i32,
                last_run_at: Some((now - Duration::from_hours(1)).into()),
                recent_statuses: vec![
                    luned::api::AutomationRunStatus::Succeeded as i32,
                    luned::api::AutomationRunStatus::SkippedPrecheck as i32,
                    luned::api::AutomationRunStatus::Failed as i32,
                ],
            },
            luned::api::AutomationSummary {
                id: "nightly-audit".to_owned(),
                name: "nightly-audit".to_owned(),
                project: "docs".to_owned(),
                schedule_label: "0 2 * * *".to_owned(),
                timezone: "America/New_York".to_owned(),
                paused: true,
                next_run_at: None,
                last_run_status: luned::api::AutomationRunStatus::Quiet as i32,
                last_run_at: Some((now - Duration::from_hours(2)).into()),
                recent_statuses: vec![luned::api::AutomationRunStatus::Quiet as i32],
            },
        ],
        ..luned::api::Host::default()
    };
    let projected = crate::projected::Projected::adapted(&host).expect("projected");
    let work = Work::of(&host, &projected, "here");
    assert_eq!(work.machines[0].automations.len(), 2);

    let board = Board::new(work, &hardware::Poll::default(), now);
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));

    let wide = screen(&mut pane, 120, 40).join("\n");
    assert!(
        wide.contains("Automations"),
        "missing Automations header:\n{wide}"
    );
    assert!(
        wide.contains("daily-triage"),
        "missing daily-triage:\n{wide}"
    );
    assert!(wide.contains("next in"), "missing next run timing:\n{wide}");
    assert!(wide.contains("ok"), "missing ok badge:\n{wide}");
    assert!(
        wide.contains("nightly-audit"),
        "missing nightly-audit:\n{wide}"
    );
    assert!(wide.contains("paused"), "missing paused badge:\n{wide}");

    let narrow = screen(&mut pane, 70, 40).join("\n");
    assert!(
        narrow.contains("daily-triage"),
        "missing daily-triage in narrow:\n{narrow}"
    );
    assert!(
        narrow.contains("nightly-audit"),
        "missing nightly-audit in narrow:\n{narrow}"
    );

    let tight = screen(&mut pane, 70, 14).join("\n");
    assert!(
        tight.contains("Flows"),
        "missing Flows header in tight layout:\n{tight}"
    );
}

#[test]
fn step_tracker_renders_distinct_stage_glyphs_under_colourless() {
    use std::collections::HashSet;

    let step = StepAt::of(2, 3).unwrap();
    let paused = FlowStatus::Paused {
        reason: PauseReason::UserPaused,
        taken_over: false,
        notice_dismissed: false,
    };
    let make_flow = |name: &str, status: FlowStatus| FlowLine {
        harness: None,
        harness_next: None,
        name: name.to_owned(),
        place: place("lune", name),
        step,
        stage: "review".to_owned(),
        badge: "stage".to_owned(),
        status,
        detail: None,
        awaiting_idle: None,
        limit_resets_at: None,
        up_next: None,
        pending_hold: None,
        since: Some(wall() - Duration::from_secs(60)),
        jump: wt_jump(Machine::Local, 1),
    };
    let flows = vec![
        make_flow("run-flow", FlowStatus::Running),
        make_flow("done-flow", FlowStatus::Merged),
        make_flow("queue-flow", FlowStatus::Queued),
        make_flow("pause-flow", paused),
    ];
    let board = board_single(Vec::new(), flows, Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let area = Rect::new(0, 0, 120, 30);
    let mut buffer = Buffer::empty(area);
    pane.draw(&mut buffer, area, true, SingleKeyShortcuts::Enabled);
    moonlight::Look::Colourless.recolour(&mut buffer);

    let text: String = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    let expected_pane_trackers = ["■▸□", "■✓□", "■◦□"];
    for tracker in expected_pane_trackers {
        assert!(text.contains(tracker), "missing {tracker} in:\n{text}");
    }

    let render_tracker_colourless = |status: FlowStatus| -> String {
        let segs = super::plots::step_tracker(step, status);
        let spans: Vec<ratatui::text::Span<'static>> = segs
            .into_iter()
            .map(|seg| ratatui::text::Span::styled(seg.text, seg.style))
            .collect();
        let line = ratatui::text::Line::from(spans);
        let tracker_area = Rect::new(0, 0, 3, 1);
        let mut tracker_buf = Buffer::empty(tracker_area);
        ratatui::widgets::Widget::render(line, tracker_area, &mut tracker_buf);
        moonlight::Look::Colourless.recolour(&mut tracker_buf);
        (0..3)
            .map(|x| tracker_buf[(x, 0)].symbol())
            .collect::<String>()
    };
    let rendered = [
        render_tracker_colourless(FlowStatus::Running),
        render_tracker_colourless(FlowStatus::Merged),
        render_tracker_colourless(FlowStatus::Queued),
        render_tracker_colourless(paused),
    ];
    assert_eq!(rendered, ["■▸□", "■✓□", "■◦□", "■⏸□"]);
    let stage_symbols: HashSet<char> = rendered
        .iter()
        .flat_map(|tracker| tracker.chars())
        .collect();
    assert_eq!(stage_symbols.len(), 6, "{stage_symbols:?}");
}

#[test]
fn dashboard_resolve_need_command_works_in_disabled_mode() {
    let mut fixture = mock_fixture();
    let target_jump = Jump::View {
        on: Machine::Local,
        worktree: WorktreeId::of(70).unwrap(),
        view: ViewId::of(71).unwrap(),
    };
    fixture.machines[0].0.asks.push(AskLine {
        id: NonZeroU32::new(9).unwrap(),
        project: "elo".to_owned(),
        what: "token expired".to_owned(),
        action: "gh auth login".to_owned(),
        since: Some(wall() - Duration::from_secs(3600)),
        jump: target_jump,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(fixture));
    let _ = screen(&mut pane, 120, 40);

    assert_eq!(
        pane.key(&press(KeyCode::Char('r')), SingleKeyShortcuts::Disabled),
        DashboardAction::None
    );
    assert_eq!(
        pane.chosen_need(),
        Some(&NeedTarget {
            on: Machine::Local,
            id: NonZeroU32::new(9).unwrap(),
        })
    );

    let empty = board_single(Vec::new(), Vec::new(), Vec::new());
    let mut empty_pane = DashboardPane::default();
    empty_pane.show(Arc::new(empty));
    assert_eq!(empty_pane.chosen_need(), None);
}

fn sample_automation(id: &str, name: &str, paused: bool) -> AutomationLine {
    AutomationLine {
        id: id.to_owned(),
        name: name.to_owned(),
        project: "/repo".to_owned(),
        schedule_label: "daily 09:00".to_owned(),
        timezone: "UTC".to_owned(),
        paused,
        next_run_at: if paused {
            None
        } else {
            Some(wall() + Duration::from_mins(45))
        },
        last_run_at: Some(wall() - Duration::from_hours(1)),
        last_run_status: luned::api::AutomationRunStatus::Failed,
        recent_statuses: vec![luned::api::AutomationRunStatus::Failed],
    }
}

#[test]
fn collapsed_flows_summary_shows_scheduled_automation_count_instead_of_no_flows() {
    let mut work = Work {
        machines: vec![MachineWork {
            on: Machine::Local,
            name: "here".to_owned(),
            reach: Reach::Here,
            agents: Vec::new(),
            flows: Vec::new(),
            pulls: Vec::new(),
            reviews: Vec::new(),
            asks: Vec::new(),
            automations: vec![
                sample_automation("auto-1", "daily-triage", false),
                sample_automation("auto-2", "nightly-audit", true),
            ],
        }],
        github_budget: None,
    };
    let board = Board::new(work.clone(), &hardware::Poll::default(), wall());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));

    let tight = screen(&mut pane, 70, 9).join("\n");
    assert!(
        tight.contains("2 scheduled automations"),
        "expected scheduled automation count in collapsed Flows:\n{tight}"
    );
    assert!(
        !tight.contains("no flows"),
        "collapsed Flows should not say no flows when automations exist:\n{tight}"
    );

    work.machines[0].automations.truncate(1);
    pane.show(Arc::new(Board::new(
        work,
        &hardware::Poll::default(),
        wall(),
    )));
    let single = screen(&mut pane, 70, 9).join("\n");
    assert!(
        single.contains("1 scheduled automation"),
        "expected singular scheduled automation count:\n{single}"
    );
    assert!(!single.contains("no flows"), "{single}");
}

#[test]
fn automation_row_controls_shortcuts_footer_hints_and_remote_target() {
    let remote_host = remote("build-box");
    let work = Work {
        machines: vec![MachineWork {
            on: remote_host.clone(),
            name: "build-box".to_owned(),
            reach: Reach::Reached,
            agents: Vec::new(),
            flows: Vec::new(),
            pulls: Vec::new(),
            reviews: Vec::new(),
            asks: Vec::new(),
            automations: vec![
                sample_automation("auto-1", "daily-triage", false),
                sample_automation("auto-2", "nightly-audit", true),
            ],
        }],
        github_budget: None,
    };
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(Board::new(
        work.clone(),
        &hardware::Poll::default(),
        wall(),
    )));
    let _ = screen(&mut pane, 120, 40);

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Flows);
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::Redraw
    );

    let frame = screen(&mut pane, 120, 40).join("\n");
    let footer = frame.lines().last().unwrap_or_default();
    assert!(footer.contains("details"), "missing details hint: {footer}");
    assert!(footer.contains("pause"), "missing pause hint: {footer}");
    assert!(footer.contains("run"), "missing run hint: {footer}");
    for width in [66, 89, 90, 105, 106] {
        let frame = screen(&mut pane, width, 40).join("\n");
        let footer = frame.lines().last().unwrap_or_default().trim_end();
        assert!(footer.ends_with("? keys"), "cut at {width}: {footer}");
    }
    let _ = screen(&mut pane, 120, 40);

    let expected_first = AutomationTarget {
        on: remote_host.clone(),
        id: "auto-1".to_owned(),
        name: "daily-triage".to_owned(),
        paused: false,
    };

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
            SingleKeyShortcuts::Disabled
        ),
        DashboardAction::None
    );
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            SingleKeyShortcuts::Disabled
        ),
        DashboardAction::None
    );

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::ToggleAutomationPause(expected_first.clone())
    );
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::RunAutomationNow(expected_first.clone())
    );
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT),
            SingleKeyShortcuts::Alt
        ),
        DashboardAction::ToggleAutomationPause(expected_first)
    );

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::Redraw
    );
    let paused_frame = screen(&mut pane, 120, 40).join("\n");
    let paused_footer = paused_frame.lines().last().unwrap_or_default();
    assert!(
        paused_footer.contains("resume"),
        "expected resume hint on paused automation: {paused_footer}"
    );

    let mut refreshed = work;
    refreshed.machines[0].automations[1].paused = false;
    pane.show(Arc::new(Board::new(
        refreshed,
        &hardware::Poll::default(),
        wall(),
    )));
    for paused in [true, false] {
        assert_eq!(
            pane.key(
                &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled
            ),
            DashboardAction::ToggleAutomationPause(AutomationTarget {
                on: remote_host.clone(),
                id: "auto-2".to_owned(),
                name: "nightly-audit".to_owned(),
                paused,
            }),
            "p does what the footer on screen says"
        );
        let _ = screen(&mut pane, 120, 40);
    }
}

#[test]
fn automation_keys_only_act_on_the_automation_drawn_as_selected() {
    let board = |ids: std::ops::Range<usize>| {
        let line =
            |at: usize| sample_automation(&format!("auto-{at}"), &format!("job-{at}"), false);
        let machine = MachineWork {
            on: Machine::Local,
            name: "here".to_owned(),
            reach: Reach::Here,
            agents: Vec::new(),
            flows: Vec::new(),
            pulls: Vec::new(),
            reviews: Vec::new(),
            asks: Vec::new(),
            automations: ids.map(line).collect(),
        };
        let work = Work {
            machines: vec![machine],
            github_budget: None,
        };
        Arc::new(Board::new(work, &hardware::Poll::default(), wall()))
    };
    let press = |pane: &mut DashboardPane, code| {
        pane.key(
            &KeyEvent::new(code, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled,
        )
    };
    let keys = [KeyCode::Char('p'), KeyCode::Char('x')];
    let mut pane = DashboardPane::default();
    pane.show(board(0..3));
    let _ = screen(&mut pane, 100, 24);
    let _ = press(&mut pane, KeyCode::Tab);
    let _ = press(&mut pane, KeyCode::Down);
    for key in keys {
        assert_eq!(press(&mut pane, key), DashboardAction::None, "{key:?}");
    }
    let _ = screen(&mut pane, 100, 24);
    for key in keys {
        assert_ne!(press(&mut pane, key), DashboardAction::None, "{key:?}");
    }

    pane.show(board(1..3));
    for key in keys {
        assert_eq!(
            press(&mut pane, key),
            DashboardAction::None,
            "{key:?} ran on the automation that took the place of the one drawn"
        );
    }
    let _ = screen(&mut pane, 100, 24);
    for key in keys {
        assert_ne!(press(&mut pane, key), DashboardAction::None, "{key:?}");
    }
}

#[test]
fn automation_detail_overlay_renders_full_multiline_output_scrolls_and_closes() {
    let work = Work {
        machines: vec![MachineWork {
            on: Machine::Local,
            name: "here".to_owned(),
            reach: Reach::Here,
            agents: Vec::new(),
            flows: Vec::new(),
            pulls: Vec::new(),
            reviews: Vec::new(),
            asks: Vec::new(),
            automations: vec![sample_automation("auto-1", "daily-triage", false)],
        }],
        github_budget: None,
    };
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(Board::new(
        work,
        &hardware::Poll::default(),
        wall(),
    )));
    let _ = screen(&mut pane, 100, 24);

    let _ = pane.key(
        &KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        SingleKeyShortcuts::Enabled,
    );
    let _ = pane.key(
        &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        SingleKeyShortcuts::Enabled,
    );

    let target = AutomationTarget {
        on: Machine::Local,
        id: "auto-1".to_owned(),
        name: "daily-triage".to_owned(),
        paused: false,
    };
    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::InspectAutomation(target.clone())
    );
    assert!(pane.is_capturing_keys());

    let loading = screen(&mut pane, 100, 24).join("\n");
    assert!(loading.contains("Loading automation details"), "{loading}");
    assert_eq!(
        loading.lines().last().map(str::trim),
        Some("j/k scroll · PgUp/PgDn page · g/G top/bottom · Esc close"),
        "the overlay's keys replace the dashboard's"
    );

    let stale_target = AutomationTarget {
        on: Machine::Local,
        id: "other-auto".to_owned(),
        name: "other".to_owned(),
        paused: false,
    };
    assert!(!pane.automation_detail_loaded(&stale_target, &Err("stale".to_owned())));

    let mut summary = String::from("SUMMARY_TOP_LINE\n\tindented\tline\n");
    while summary.len() < 3800 {
        summary.push_str("report line with detailed findings from scheduled run\n");
    }
    summary.push_str("SUMMARY_BOTTOM_MARKER");

    let mut error = String::from("ERROR_TOP_LINE\n");
    while error.len() < 900 {
        error.push_str("trace line explaining failure context\n");
    }
    error.push_str("ERROR_BOTTOM_MARKER");

    let detail = AutomationDetail {
        id: "auto-1".to_owned(),
        name: "daily-triage".to_owned(),
        project: "/repo".to_owned(),
        prompt: "Inspect failures and report".to_owned(),
        schedule_label: "daily 09:00".to_owned(),
        timezone: "UTC".to_owned(),
        paused: false,
        quiet: false,
        session_mode: luned::api::AutomationSessionMode::Fresh,
        missed_run_grace_minutes: 15,
        precheck: Some("git status".to_owned()),
        precheck_timeout_secs: 30,
        next_run_at: Some(wall() + Duration::from_mins(45)),
        last_run_at: Some(wall() - Duration::from_hours(1)),
        last_run_status: luned::api::AutomationRunStatus::Failed,
        recent_runs: vec![AutomationRunDetail {
            id: "run-77".to_owned(),
            trigger: "scheduled".to_owned(),
            status: luned::api::AutomationRunStatus::Failed,
            started_at: Some(wall() - Duration::from_hours(1)),
            finished_at: Some(wall() - Duration::from_mins(58)),
            summary: Some(summary),
            error: Some(error),
            precheck_exit_code: Some(0),
        }],
    };
    assert!(pane.automation_detail_loaded(&target, &Ok(detail)));

    let top = screen(&mut pane, 100, 24).join("\n");
    assert!(top.contains("Automation · daily-triage"), "{top}");
    assert!(top.contains("Inspect failures and report"), "{top}");
    assert!(top.contains("Esc close"), "{top}");
    assert!(!top.contains("SUMMARY_BOTTOM_MARKER"), "{top}");

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::Redraw
    );
    let bottom = screen(&mut pane, 100, 24).join("\n");
    assert!(
        bottom.contains("SUMMARY_BOTTOM_MARKER"),
        "expected bottom of 4 KiB summary after scrolling:\n{bottom}"
    );

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::Redraw
    );
    pane.mouse(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        },
        Position::new(10, 10),
    );
    let scrolled = screen(&mut pane, 100, 24).join("\n");
    assert!(scrolled.contains("ERROR_TOP_LINE"), "{scrolled}");
    let mut shown = scrolled;
    while !shown.contains("    indented    line") {
        assert!(!shown.contains("SUMMARY_BOTTOM_MARKER"), "{shown}");
        let _ = pane.key(
            &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled,
        );
        shown = screen(&mut pane, 100, 24).join("\n");
    }

    assert_eq!(
        pane.key(
            &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled
        ),
        DashboardAction::Redraw
    );
    assert!(!pane.is_capturing_keys());
    let closed = screen(&mut pane, 100, 24).join("\n");
    assert!(!closed.contains("Automation · daily-triage"), "{closed}");
}

#[test]
fn footer_enter_hint_tracks_unfold_passive_unfocused_and_scrolled_rows() {
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(mock_fixture()));
    let _ = screen(&mut pane, 80, 24);

    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Agents);
    for _ in 0..4 {
        assert_eq!(
            pane.key(&press(KeyCode::Char('j')), SingleKeyShortcuts::Enabled),
            DashboardAction::Redraw
        );
    }
    let unfold_footer = screen(&mut pane, 80, 24)[23].clone();
    assert!(
        unfold_footer.contains("Enter expand"),
        "expected Enter expand on fold row: {unfold_footer}"
    );

    let unfocused_buf = screen_buffer(&mut pane, 80, 24, false);
    let unfocused_footer: String = (0..80)
        .map(|x| unfocused_buf[(x, 23)].symbol())
        .collect::<String>();
    assert!(
        !unfocused_footer.contains("Enter"),
        "expected no Enter when pane unfocused: {unfocused_footer}"
    );

    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(
        pane.key(&press(KeyCode::Tab), SingleKeyShortcuts::Enabled),
        DashboardAction::Redraw
    );
    assert_eq!(pane.focused_section(), Section::Usage);
    let passive_footer = screen(&mut pane, 80, 24)[23].clone();
    assert!(
        !passive_footer.contains("Enter"),
        "expected no Enter on passive Usage row: {passive_footer}"
    );

    let mut need_board = board_single(Vec::new(), Vec::new(), Vec::new());
    let ask = |id| AskLine {
        id: NonZeroU32::new(id).unwrap(),
        project: "lune".to_owned(),
        what: format!("request {id}"),
        action: "sign in".to_owned(),
        since: Some(wall() - Duration::from_secs(10 - u64::from(id))),
        jump: Jump::Machine(Machine::Local),
    };
    need_board.machines[0].0.asks = vec![ask(1), ask(2), ask(3)];
    let mut need_pane = DashboardPane::default();
    need_pane.show(Arc::new(need_board));
    let _ = screen(&mut need_pane, 80, 8);
    wheel(&mut need_pane, MouseEventKind::ScrollDown, 40, 2);
    let scrolled_footer = screen(&mut need_pane, 80, 8)[7].clone();
    assert!(
        scrolled_footer.contains("Enter open"),
        "expected Enter open while Need cursor stays active: {scrolled_footer}"
    );
    assert!(
        !scrolled_footer.contains("resolve"),
        "expected resolve hidden when Need row scrolled off screen: {scrolled_footer}"
    );
}

#[test]
fn compact_usage_renders_github_only_view() {
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    let now = wall();
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 0,
            resets_at: now + Duration::from_mins(12),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4920,
            resets_at: now + Duration::from_mins(41),
        }),
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 2,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 80, 24).join("\n");
    assert!(!text.contains("no usage or spend"), "{text}");
    assert!(text.contains("GitHub"), "{text}");
    assert!(text.contains("waiting for GitHub (12m)"), "{text}");
    assert!(text.contains("graphql 0/5000 12m"), "{text}");
    assert!(text.contains("rest 4920/5000 41m"), "{text}");
}

#[test]
fn compact_usage_renders_github_backoff_across_narrow_widths() {
    let now = wall();
    let claude = AgentLine {
        name: "worker".to_owned(),
        spot: Some(Spot {
            place: place("lune", "main"),
            jump: view_jump(Machine::Local, 1, 1),
        }),
        harness: Some(Harness::ClaudeCode),
        state: State::Working,
        reason: None,
        since: Some(now - Duration::from_mins(3)),
        context: Some(permille(300)),
        cost: Cost::Reported(1_200_000),
        usage: Some(usage_windows(
            Some(1_200_000),
            vec![("5h", 420, 2 * 3600), ("7d", 180, 4 * 86_400)],
        )),
    };
    let mut board = board_single(vec![claude], Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 0,
            resets_at: now + Duration::from_mins(12),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4920,
            resets_at: now + Duration::from_mins(41),
        }),
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 3,
    });
    let board = Arc::new(board);

    for (width, expect_meters) in [(80u16, false), (120u16, true), (200u16, true)] {
        let mut pane = DashboardPane::default();
        pane.show(Arc::clone(&board));
        let buffer = screen_buffer(&mut pane, width, 24, true);
        let lines: Vec<String> = (0..24)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        let text = lines.join("\n");
        let github_y = lines
            .iter()
            .position(|line| line.contains("GitHub"))
            .unwrap_or_else(|| panic!("missing GitHub row at {width}x24:\n{text}"));
        let github_line = &lines[github_y];
        assert!(
            github_line.contains("waiting for GitHub (12m)"),
            "missing backoff warning at {width}x24:\n{text}"
        );
        let warning_x = github_line
            .find("waiting for GitHub (12m)")
            .expect("warning substring position");
        let cell_x = u16::try_from(warning_x).expect("warning column fits in u16");
        let cell_y = u16::try_from(github_y).expect("github row fits in u16");
        assert_eq!(
            buffer[(cell_x, cell_y)].fg,
            moonlight::YELLOW,
            "expected yellow backoff warning at {width}x24:\n{text}"
        );
        assert!(github_line.contains("0/5000 12m"), "{text}");
        assert!(github_line.contains("4920/5000 41m"), "{text}");
        if expect_meters {
            assert!(
                github_line.contains("graphql ▕█████████▏ 0/5000 12m"),
                "expected narrow graphql meter at {width}x24:\n{text}"
            );
            assert!(
                github_line.contains("rest ▕░░░░░░░░░▏ 4920/5000 41m"),
                "expected narrow rest meter at {width}x24:\n{text}"
            );
        } else {
            assert!(
                github_line.contains("graphql 0/5000 12m"),
                "expected compact graphql text at {width}x24:\n{text}"
            );
            assert!(
                github_line.contains("rest 4920/5000 41m"),
                "expected compact rest text at {width}x24:\n{text}"
            );
        }
    }
}

#[test]
fn compact_usage_renders_non_backoff_github_quotas_and_limit_hits() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4250,
            resets_at: now + Duration::from_mins(40),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4960,
            resets_at: now + Duration::from_mins(55),
        }),
        backoff_until: Some(now),
        rate_limit_hits: 2,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 120, 24).join("\n");
    assert!(!text.contains("waiting for GitHub"), "{text}");
    assert!(text.contains("2 limit hits"), "{text}");
    assert!(text.contains("graphql"), "{text}");
    assert!(text.contains("4250/5000 40m"), "{text}");
    assert!(text.contains("rest"), "{text}");
    assert!(text.contains("4960/5000 55m"), "{text}");

    let mut clean_board = board_single(Vec::new(), Vec::new(), Vec::new());
    clean_board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4250,
            resets_at: now + Duration::from_mins(40),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4960,
            resets_at: now + Duration::from_mins(55),
        }),
        backoff_until: None,
        rate_limit_hits: 0,
    });
    let mut clean_pane = DashboardPane::default();
    clean_pane.show(Arc::new(clean_board));
    let clean_text = screen(&mut clean_pane, 80, 24).join("\n");
    assert!(clean_text.contains("GitHub"), "{clean_text}");
    assert!(clean_text.contains("4250/5000 40m"), "{clean_text}");
    assert!(clean_text.contains("4960/5000 55m"), "{clean_text}");
    assert!(clean_text.contains('█'), "{clean_text}");
}

#[test]
fn compact_usage_renders_github_backoff_without_quotas() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: None,
        rest: None,
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 1,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 80, 24).join("\n");
    assert!(!text.contains("no usage or spend"), "{text}");
    assert!(text.contains("GitHub"), "{text}");
    assert!(text.contains("waiting for GitHub (12m)"), "{text}");
    assert!(!text.contains("graphql"), "{text}");
    assert!(!text.contains("rest"), "{text}");
}

#[test]
fn compact_usage_wraps_overflowing_github_quota_onto_indented_row() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 0,
            resets_at: now + Duration::from_mins(12),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4920,
            resets_at: now + Duration::from_mins(41),
        }),
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 1,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let lines = screen(&mut pane, 56, 24);
    let text = lines.join("\n");
    let github_y = lines
        .iter()
        .position(|line| line.contains("GitHub"))
        .unwrap_or_else(|| panic!("missing GitHub row:\n{text}"));
    assert!(
        lines[github_y].contains("waiting for GitHub (12m)"),
        "{text}"
    );
    assert!(lines[github_y].contains("graphql 0/5000 12m"), "{text}");
    assert!(!lines[github_y].contains("rest 4920/5000 41m"), "{text}");
    assert!(
        lines[github_y + 1].contains("         rest 4920/5000 41m"),
        "expected indented continuation row:\n{text}"
    );
}

#[test]
fn usage_omits_blank_github_row_when_backoff_expired_without_quotas_or_hits() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: None,
        rest: None,
        backoff_until: Some(now),
        rate_limit_hits: 0,
    });
    let board = Arc::new(board);

    let mut narrow_pane = DashboardPane::default();
    narrow_pane.show(Arc::clone(&board));
    let narrow_text = screen(&mut narrow_pane, 80, 24).join("\n");
    assert!(narrow_text.contains("no usage or spend"), "{narrow_text}");
    assert!(!narrow_text.contains("GitHub"), "{narrow_text}");

    let mut wide_pane = DashboardPane::default();
    wide_pane.show(board);
    let wide_text = screen(&mut wide_pane, 120, 40).join("\n");
    assert!(wide_text.contains("no usage or spend"), "{wide_text}");
    assert!(!wide_text.contains("GitHub"), "{wide_text}");

    let mut single_hit_board = board_single(Vec::new(), Vec::new(), Vec::new());
    single_hit_board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: None,
        rest: None,
        backoff_until: Some(now),
        rate_limit_hits: 1,
    });
    let mut single_hit_pane = DashboardPane::default();
    single_hit_pane.show(Arc::new(single_hit_board));
    let single_hit_text = screen(&mut single_hit_pane, 80, 24).join("\n");
    assert!(single_hit_text.contains("GitHub"), "{single_hit_text}");
    assert!(single_hit_text.contains("1 limit hit"), "{single_hit_text}");
    assert!(
        !single_hit_text.contains("1 limit hits"),
        "{single_hit_text}"
    );
}

#[test]
fn dashboard_quiet_flow_queued_and_held_colours_match_indicators_and_recolour() {
    use lune_protocol::moonlight::{ColorScheme, Contrast};
    use ratatui::style::Color;

    let queued = FlowLine {
        badge: "queued".to_owned(),
        status: FlowStatus::Queued,
        detail: Some("2 ahead".to_owned()),
        ..running_flow("alpha-ship", "wt-alpha")
    };
    let held = FlowLine {
        badge: "held".to_owned(),
        status: FlowStatus::Held {
            notice_dismissed: true,
        },
        detail: Some("waiting for deploy".to_owned()),
        ..running_flow("beta-land", "wt-beta")
    };
    let board = board_single(Vec::new(), vec![queued, held], Vec::new());
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));

    let area = Rect::new(0, 0, 140, 32);
    let buf = screen_buffer(&mut pane, area.width, area.height, true);

    let find_word_fg = |buffer: &Buffer, row_needle: &str, word: &str| -> Color {
        for y in 0..area.height {
            let row: String = (0..area.width)
                .map(|x| buffer.cell((x, y)).unwrap().symbol())
                .collect();
            if row.contains(row_needle)
                && let Some(byte_col) = row.find(word)
            {
                let col = unicode_width::UnicodeWidthStr::width(&row[..byte_col]);
                return buffer.cell((u16::try_from(col).unwrap(), y)).unwrap().fg;
            }
        }
        panic!("missing {word:?} on row containing {row_needle:?}");
    };

    let queued_fg = find_word_fg(&buf, "alpha-ship", "queued");
    let held_fg = find_word_fg(&buf, "beta-land", "held");
    assert_eq!(
        queued_fg,
        crate::indicators::SemanticStatus::Queued.colour()
    );
    assert_eq!(queued_fg, moonlight::MUTE);
    assert_eq!(held_fg, crate::indicators::SemanticStatus::Held.colour());
    assert_eq!(held_fg, moonlight::YELLOW);

    let mut light = buf.clone();
    moonlight::Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut light);
    assert_ne!(find_word_fg(&light, "alpha-ship", "queued"), queued_fg);
    assert_ne!(find_word_fg(&light, "beta-land", "held"), held_fg);

    let mut colourless = buf;
    moonlight::Look::Colourless.recolour(&mut colourless);
    assert_eq!(
        find_word_fg(&colourless, "alpha-ship", "queued"),
        Color::Reset
    );
    assert_eq!(find_word_fg(&colourless, "beta-land", "held"), Color::Reset);
}

#[test]
fn compact_usage_renders_github_only_view() {
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    let now = wall();
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 0,
            resets_at: now + Duration::from_mins(12),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4920,
            resets_at: now + Duration::from_mins(41),
        }),
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 2,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 80, 24).join("\n");
    assert!(!text.contains("no usage or spend"), "{text}");
    assert!(text.contains("GitHub"), "{text}");
    assert!(text.contains("waiting for GitHub (12m)"), "{text}");
    assert!(text.contains("graphql 0/5000 12m"), "{text}");
    assert!(text.contains("rest 4920/5000 41m"), "{text}");
}

#[test]
fn compact_usage_renders_github_backoff_across_narrow_widths() {
    let now = wall();
    let claude = AgentLine {
        name: "worker".to_owned(),
        spot: Some(Spot {
            place: place("lune", "main"),
            jump: view_jump(Machine::Local, 1, 1),
        }),
        harness: Some(Harness::ClaudeCode),
        state: State::Working,
        reason: None,
        since: Some(now - Duration::from_mins(3)),
        context: Some(permille(300)),
        cost: Cost::Reported(1_200_000),
        usage: Some(usage_windows(
            Some(1_200_000),
            vec![("5h", 420, 2 * 3600), ("7d", 180, 4 * 86_400)],
        )),
    };
    let mut board = board_single(vec![claude], Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 0,
            resets_at: now + Duration::from_mins(12),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4920,
            resets_at: now + Duration::from_mins(41),
        }),
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 3,
    });
    let board = Arc::new(board);

    for (width, expect_meters) in [(80u16, false), (120u16, true), (200u16, true)] {
        let mut pane = DashboardPane::default();
        pane.show(Arc::clone(&board));
        let buffer = screen_buffer(&mut pane, width, 24, true);
        let lines: Vec<String> = (0..24)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        let text = lines.join("\n");
        let github_y = lines
            .iter()
            .position(|line| line.contains("GitHub"))
            .unwrap_or_else(|| panic!("missing GitHub row at {width}x24:\n{text}"));
        let github_line = &lines[github_y];
        assert!(
            github_line.contains("waiting for GitHub (12m)"),
            "missing backoff warning at {width}x24:\n{text}"
        );
        let warning_x = github_line
            .find("waiting for GitHub (12m)")
            .expect("warning substring position");
        let cell_x = u16::try_from(warning_x).expect("warning column fits in u16");
        let cell_y = u16::try_from(github_y).expect("github row fits in u16");
        assert_eq!(
            buffer[(cell_x, cell_y)].fg,
            moonlight::YELLOW,
            "expected yellow backoff warning at {width}x24:\n{text}"
        );
        assert!(github_line.contains("0/5000 12m"), "{text}");
        assert!(github_line.contains("4920/5000 41m"), "{text}");
        if expect_meters {
            assert!(
                github_line.contains("graphql ▕█████████▏ 0/5000 12m"),
                "expected narrow graphql meter at {width}x24:\n{text}"
            );
            assert!(
                github_line.contains("rest ▕░░░░░░░░░▏ 4920/5000 41m"),
                "expected narrow rest meter at {width}x24:\n{text}"
            );
        } else {
            assert!(
                github_line.contains("graphql 0/5000 12m"),
                "expected compact graphql text at {width}x24:\n{text}"
            );
            assert!(
                github_line.contains("rest 4920/5000 41m"),
                "expected compact rest text at {width}x24:\n{text}"
            );
        }
    }
}

#[test]
fn compact_usage_renders_non_backoff_github_quotas_and_limit_hits() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4250,
            resets_at: now + Duration::from_mins(40),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4960,
            resets_at: now + Duration::from_mins(55),
        }),
        backoff_until: Some(now),
        rate_limit_hits: 2,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 120, 24).join("\n");
    assert!(!text.contains("waiting for GitHub"), "{text}");
    assert!(text.contains("2 limit hits"), "{text}");
    assert!(text.contains("graphql"), "{text}");
    assert!(text.contains("4250/5000 40m"), "{text}");
    assert!(text.contains("rest"), "{text}");
    assert!(text.contains("4960/5000 55m"), "{text}");

    let mut clean_board = board_single(Vec::new(), Vec::new(), Vec::new());
    clean_board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4250,
            resets_at: now + Duration::from_mins(40),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4960,
            resets_at: now + Duration::from_mins(55),
        }),
        backoff_until: None,
        rate_limit_hits: 0,
    });
    let mut clean_pane = DashboardPane::default();
    clean_pane.show(Arc::new(clean_board));
    let clean_text = screen(&mut clean_pane, 80, 24).join("\n");
    assert!(clean_text.contains("GitHub"), "{clean_text}");
    assert!(clean_text.contains("4250/5000 40m"), "{clean_text}");
    assert!(clean_text.contains("4960/5000 55m"), "{clean_text}");
    assert!(clean_text.contains('█'), "{clean_text}");
}

#[test]
fn compact_usage_renders_github_backoff_without_quotas() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: None,
        rest: None,
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 1,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let text = screen(&mut pane, 80, 24).join("\n");
    assert!(!text.contains("no usage or spend"), "{text}");
    assert!(text.contains("GitHub"), "{text}");
    assert!(text.contains("waiting for GitHub (12m)"), "{text}");
    assert!(!text.contains("graphql"), "{text}");
    assert!(!text.contains("rest"), "{text}");
}

#[test]
fn compact_usage_wraps_overflowing_github_quota_onto_indented_row() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 0,
            resets_at: now + Duration::from_mins(12),
        }),
        rest: Some(super::model::GitHubQuotaView {
            limit: 5000,
            remaining: 4920,
            resets_at: now + Duration::from_mins(41),
        }),
        backoff_until: Some(now + Duration::from_mins(12)),
        rate_limit_hits: 1,
    });
    let mut pane = DashboardPane::default();
    pane.show(Arc::new(board));
    let lines = screen(&mut pane, 56, 24);
    let text = lines.join("\n");
    let github_y = lines
        .iter()
        .position(|line| line.contains("GitHub"))
        .unwrap_or_else(|| panic!("missing GitHub row:\n{text}"));
    assert!(
        lines[github_y].contains("waiting for GitHub (12m)"),
        "{text}"
    );
    assert!(lines[github_y].contains("graphql 0/5000 12m"), "{text}");
    assert!(!lines[github_y].contains("rest 4920/5000 41m"), "{text}");
    assert!(
        lines[github_y + 1].contains("         rest 4920/5000 41m"),
        "expected indented continuation row:\n{text}"
    );
}

#[test]
fn usage_omits_blank_github_row_when_backoff_expired_without_quotas_or_hits() {
    let now = wall();
    let mut board = board_single(Vec::new(), Vec::new(), Vec::new());
    board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: None,
        rest: None,
        backoff_until: Some(now),
        rate_limit_hits: 0,
    });
    let board = Arc::new(board);

    let mut narrow_pane = DashboardPane::default();
    narrow_pane.show(Arc::clone(&board));
    let narrow_text = screen(&mut narrow_pane, 80, 24).join("\n");
    assert!(narrow_text.contains("no usage or spend"), "{narrow_text}");
    assert!(!narrow_text.contains("GitHub"), "{narrow_text}");

    let mut wide_pane = DashboardPane::default();
    wide_pane.show(board);
    let wide_text = screen(&mut wide_pane, 120, 40).join("\n");
    assert!(wide_text.contains("no usage or spend"), "{wide_text}");
    assert!(!wide_text.contains("GitHub"), "{wide_text}");

    let mut single_hit_board = board_single(Vec::new(), Vec::new(), Vec::new());
    single_hit_board.github_budget = Some(super::model::GitHubBudgetView {
        graphql: None,
        rest: None,
        backoff_until: Some(now),
        rate_limit_hits: 1,
    });
    let mut single_hit_pane = DashboardPane::default();
    single_hit_pane.show(Arc::new(single_hit_board));
    let single_hit_text = screen(&mut single_hit_pane, 80, 24).join("\n");
    assert!(single_hit_text.contains("GitHub"), "{single_hit_text}");
    assert!(single_hit_text.contains("1 limit hit"), "{single_hit_text}");
    assert!(
        !single_hit_text.contains("1 limit hits"),
        "{single_hit_text}"
    );
}

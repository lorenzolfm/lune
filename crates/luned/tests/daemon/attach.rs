use std::fs;
use std::path::Path;

use lune_domain::projects::Grouped;
use lune_waits::{QUIET, Span, eventually, eventually_or_stalled, eventually_showing};
use serde_json::json;

use crate::host::{LUNE, script};
use crate::own::Owned;
use crate::projects::{project, worktree};
use crate::starts::UNSHOWN;
use crate::starts::{
    MENU, NORMAL, PULL_REQUEST, SPLIT, TAB, Window, cloned, directory, from_normal, grouped,
    in_sidebar, is_seated_row, is_worktree_row, key_of, mode, mouse, project_row, projects_of,
    seats_in, shown, sidebar_view_rows, work_in, worktree_row,
};
use crate::worktree::{git, worktree_added};

const NO_PROJECTS: &str = "No projects yet.";

const TYPED: &str = "printf 'own-%s\\n' 42\r";

const PRINTED: &str = "own-42";

const TYPED_FIRST: &str = "printf 'own-%s\\n' 41\r";

const PRINTED_FIRST: &str = "own-41";

const SHORT_PROMPTED: &str = "exec env PS1=tab'> ' sh\r";

const SHORT_PROMPT: &str = "tab> ";

const HERE: &str = "lune runs here";

const UNHOSTED: &str = "no remote on GitHub, so nothing is listed here";

const LEFT: &str = "\x1b[104;5u";

const RIGHT: &str = "\x1b[108;5u";

const WINDOW: &str = "\x1b[119;5u";

const GROW: &str = "\x1b[61;3u";

const SHRINK: &str = "\x1b[45;3u";

const PALETTE: &str = "\x1b[107;9u";

const PROJECTS: &str = "\x1b[111;9u";

const ESC: &str = "\x1b[27u";

const MENU_SHOWS: &str = "t  Terminal ▸";

const LEGEND: &str = "─ All keys ─";

const WELCOMES: &str = "d d  close it";

const CLOSE: &str = from_normal!(" td");

const WELCOME: &str = from_normal!(" th");

const REVIEW: &str = from_normal!(" rd");

const PANES: &str = from_normal!(" lp");

const TABS: &str = from_normal!(" lt");

fn as_panes(owned: &Owned, window: &mut Window, folder: &Path) {
    window.send(PANES);
    eventually("the worktree is shown as panes", || {
        (grouped(&shown(owned, folder)?) == Some(Grouped::Panes)).then_some(())
    });
}

fn frames_in(screen: &[String]) -> Option<usize> {
    screen.iter().map(|line| line.matches('╭').count()).max()
}

fn frames(window: &Window) -> Option<usize> {
    frames_in(&window.screen())
}

fn seam(window: &Window) -> Option<usize> {
    window.screen().iter().find_map(|line| {
        let (at, _) = line.char_indices().filter(|(_, c)| *c == '╭').nth(1)?;
        Some(line[..at].chars().count())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

fn sidebar_edge(window: &Window) -> Option<usize> {
    window
        .screen()
        .first()
        .and_then(|line| line.chars().position(|it| it == '╮'))
}

fn cursor_in_sidebar(window: &Window) -> bool {
    let Some((_, column)) = window.cursor() else {
        return false;
    };
    sidebar_edge(window).is_some_and(|edge| column < edge)
}

fn cursor_in_view(window: &Window) -> bool {
    let Some((_, column)) = window.cursor() else {
        return false;
    };
    sidebar_edge(window).is_some_and(|edge| column > edge)
}

fn side(window: &Window, split: usize) -> Option<Side> {
    let (_, column) = window.cursor()?;
    let edge = sidebar_edge(window)?;
    if column <= edge {
        return None;
    }
    Some(if column >= split {
        Side::Right
    } else {
        Side::Left
    })
}

fn tops_in(screen: &[String]) -> Vec<(usize, usize)> {
    let edge = screen
        .first()
        .and_then(|line| line.chars().position(|it| it == '╮'));
    let edge = edge.expect("the sidebar's edge is drawn");
    let tops = screen.iter().enumerate().flat_map(|(row, line)| {
        let cells: Vec<char> = line.chars().collect();
        let pane_top = |column: usize| {
            cells[column] == '╭' && cells.get(column + 1..column + 3) != Some(&['─', ' '])
        };
        let columns: Vec<usize> = (edge..cells.len()).filter(|&it| pane_top(it)).collect();
        columns.into_iter().map(move |column| (row, column))
    });
    tops.collect()
}

fn tops(window: &Window) -> Vec<(usize, usize)> {
    tops_in(&window.screen())
}

#[test]
fn lune_shows_its_worktree_and_what_its_shell_prints() {
    let owned = Owned::new();
    owned.host.notices_stay();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    eventually("the sidebar lists it", || {
        let screen = window.screen();
        screen
            .iter()
            .any(|line| line.contains(" work "))
            .then_some(())
    });

    window.send(TYPED);
    let (row, column) = window.spot_of(PRINTED);
    let end = (row, column + PRINTED.len() - 1);
    let swept = [
        mouse(0, (row, column), 'M'),
        mouse(32, end, 'M'),
        mouse(0, end, 'm'),
    ];
    window.send(&swept.concat());
    eventually("the drag copies what it went over", || {
        window.copied().contains(&PRINTED.to_owned()).then_some(())
    });
    let said = format!(" copied \"{PRINTED}\"");
    eventually("the sidebar says what was copied", || {
        window.shows(&said).then_some(())
    });
}

#[test]
fn a_program_s_osc_52_copy_in_a_pane_reaches_lune_s_terminal_and_shows_the_note() {
    let owned = Owned::new();
    owned.host.notices_stay();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));

    window.send("printf '\\033]52;c;ZnJvbS1wYW5l\\007' && echo osc-done\r");
    eventually("the pane finishes printing the osc 52 sequence", || {
        window.shows("osc-done").then_some(())
    });
    eventually("the osc 52 copy reaches lune's own terminal", || {
        window
            .copied()
            .contains(&"from-pane".to_owned())
            .then_some(())
    });
    eventually("the sidebar shows the copy note", || {
        window.shows(" copied \"from-pane\"").then_some(())
    });
}

#[test]
fn a_click_on_a_pull_request_s_number_copies_its_link_and_says_so() {
    let owned = Owned::new();
    owned.host.notices_stay();
    let dir = work_in(&owned, "work");
    let page = "https://github.com/owner/repo/pull/7";
    let pull = json!({ "number": 7, "state": "OPEN", "isDraft": false, "url": page });
    owned.host.gh.open("main", &pull);
    let mut window = Window::open(&owned.host, &dir, &[]);
    let at = window.spot_of(&format!("{PULL_REQUEST}7"));
    window.send(&[mouse(0, at, 'M'), mouse(0, at, 'm')].concat());
    eventually("the click copies the pull request's link", || {
        window.copied().contains(&page.to_owned()).then_some(())
    });
    eventually("the sidebar says what was copied", || {
        window.shows(" copied !7").then_some(())
    });
}

#[test]
fn the_menu_opens_a_view_beside_the_one_lune_shows_and_closes_it() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(SPLIT);
    let split = eventually("a second terminal opens in the layout", || {
        let terminals = shown(&owned, &dir.path)?.terminals;
        let found = terminals.iter().filter_map(key_of);
        (found.count() == 2).then_some(terminals)
    });
    assert_eq!(split.len(), 2);
    eventually("both frames are drawn beside each other", || {
        let tops = window
            .screen()
            .iter()
            .map(|line| line.matches('╭').count())
            .max()?;
        (tops == 2).then_some(())
    });
    window.send(CLOSE);
    let id = eventually("the view lune is on closes", || {
        let worktree = shown(&owned, &dir.path)?;
        let screen = window.screen();
        let closed = worktree.terminals.len() == 1
            && frames_in(&screen) == Some(1)
            && seats_in(&screen, "work/main");
        closed.then_some(worktree.id)
    });
    window.send(CLOSE);
    eventually(
        "the worktree goes with its last view, and lune leaves it",
        || {
            let projects = projects_of(&owned);
            let mut worktrees = projects.iter().flat_map(|it| it.worktrees().unwrap());
            let gone = worktrees.all(|it| it.id != id);
            (gone && projects.len() == 1 && window.shows(UNSHOWN)).then_some(())
        },
    );
    assert!(!window.shows("Layout: "), "lune leaves it with no note");
}

#[test]
fn views_open_as_tabs_g_t_steps_through_them_and_the_menu_shows_panes_and_back() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(&format!("{NORMAL}{RIGHT}i{TYPED_FIRST}"));
    eventually("the first tab has the keys", || {
        window.shows(PRINTED_FIRST).then_some(())
    });
    window.send(TAB);
    eventually("a second terminal opens as a tab of the first", || {
        let terminals = shown(&owned, &dir.path)?.terminals;
        let found = terminals.iter().filter_map(key_of);
        (found.count() == 2 && frames(&window) == Some(1)).then_some(())
    });
    assert!(
        seam(&window).is_none(),
        "one tab fills the view: {:?}",
        window.screen()
    );
    window.send(SHORT_PROMPTED);
    eventually("the tab opened prompts too short to wrap in a pane", || {
        window.shows(SHORT_PROMPT).then_some(())
    });
    window.send(TYPED);
    eventually("the tab opened has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}gT"));
    eventually("g T shows the tab before", || {
        (window.shows(PRINTED_FIRST) && !window.shows(PRINTED)).then_some(())
    });
    window.send("gt");
    eventually("g t shows the tab after", || {
        window.shows(PRINTED).then_some(())
    });
    window.seated("work/main");
    as_panes(&owned, &mut window, &dir.path);
    eventually("panes are drawn beside each other", || seam(&window));
    window.send(TABS);
    eventually_or_stalled(
        "tabs again, one filling the view",
        || {
            let tabbed = grouped(&shown(&owned, &dir.path)?) == Some(Grouped::Tabs);
            let tabs = tabbed && seam(&window).is_none();
            (tabs && window.shows(PRINTED)).then_some(())
        },
        || tabs_stood(&owned, &window, &dir.path),
    );
}

fn tabs_stood(owned: &Owned, window: &Window, folder: &Path) -> String {
    let tabs = shown(owned, folder).map(|worktree| {
        let views = worktree.tabs.iter().map(|tab| tab.views.len());
        views.collect::<Vec<_>>()
    });
    let log = owned.host.home.path().join(".local/state/lune/lune.log");
    format!(
        "luned's tabs held views {tabs:?}, the seam stood at {:?}, {PRINTED} shown: {}\n\
         lune drew:\n{}\nlune.log:\n{}",
        seam(window),
        window.shows(PRINTED),
        window.screen().join("\n"),
        fs::read_to_string(log).unwrap_or_default()
    )
}

#[test]
fn a_split_stays_in_its_tab_a_tab_opens_after_it_and_ctrl_l_stays_inside_the_tab() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    let tabs = |owned: &Owned| -> Option<Vec<usize>> {
        let worktree = shown(owned, &dir.path)?;
        Some(worktree.tabs.iter().map(|tab| tab.views.len()).collect())
    };
    window.send(SPLIT);
    eventually("a split draws two panes in the one tab", || {
        (tabs(&owned)? == [2] && seam(&window).is_some()).then_some(())
    });
    window.send(TAB);
    eventually("a tab opens after it and fills the view", || {
        let opened = tabs(&owned)? == [2, 1];
        (opened && seam(&window).is_none() && frames(&window) == Some(1)).then_some(())
    });
    window.send(TYPED);
    eventually("the tab opened has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    let again = "printf 'own-%s\\n' 43\r";
    window.send(&format!("{NORMAL}{RIGHT}{RIGHT}i{again}"));
    eventually("Ctrl l at the tab's edge stays in it", || {
        let both = window.shows(PRINTED) && window.shows("own-43");
        (both && seam(&window).is_none()).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}gT"));
    eventually("g T shows the split tab again", || {
        (seam(&window).is_some() && !window.shows(PRINTED)).then_some(())
    });
}

#[test]
fn keys_typed_right_after_opening_a_tab_reach_the_tab_opened() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(&format!("{TAB}{TYPED}"));
    eventually("the tab opened has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}gT"));
    eventually("the first tab got none of them", || {
        (!window.shows(PRINTED)).then_some(())
    });
}

#[test]
fn keys_typed_right_after_stepping_to_a_tab_reach_the_tab_stepped_to() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(TAB);
    eventually("a second terminal opens as a tab of the first", || {
        let terminals = shown(&owned, &dir.path)?.terminals;
        let found = terminals.iter().filter_map(key_of);
        (found.count() == 2 && frames(&window) == Some(1)).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}gTi{TYPED}"));
    eventually("the tab stepped to has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}gt"));
    eventually("the tab stepped away from got none of them", || {
        (!window.shows(PRINTED)).then_some(())
    });
}

#[test]
fn keys_typed_right_after_stepping_into_a_staying_right_edge_reach_the_terminal() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(&format!("{NORMAL}{RIGHT}{RIGHT}i{TYPED}"));
    eventually("the terminal that kept focus gets the keys", || {
        window.shows(PRINTED).then_some(())
    });
}

#[test]
fn the_menu_opens_a_welcome_view_beside_the_terminal_and_d_d_in_it_closes_it() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(WELCOME);
    eventually("a welcome view is drawn beside the terminal", || {
        (frames(&window) == Some(2) && window.shows("runs no terminal")).then_some(())
    });
    let ids = || -> Vec<u64> {
        shown(&owned, &dir.path)
            .expect("the worktree")
            .terminals
            .iter()
            .map(|it| it.id)
            .collect()
    };
    let terminals = ids();
    assert_eq!(terminals.len(), 1, "a welcome view runs no terminal");
    window.send("dd");
    eventually("the welcome view closes and the terminal stays", || {
        (frames(&window) == Some(1) && !window.shows("runs no terminal")).then_some(())
    });
    assert_eq!(ids(), terminals);
}

#[test]
fn the_menu_and_its_note_over_the_view_give_the_keys_back_as_they_close() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    assert!(!window.shows(MENU_SHOWS), "no menu is open yet");
    window.send(&format!("{NORMAL}{RIGHT} "));
    window.spot_of(MENU_SHOWS);
    window.send(ESC);
    eventually("Esc closes the menu", || {
        (!window.shows(MENU_SHOWS)).then_some(())
    });
    window.send(&format!("i{TYPED}"));
    window.spot_of(PRINTED);
    window.send(WELCOME);
    window.spot_of(WELCOMES);
    window.send(" ");
    window.spot_of(MENU_SHOWS);
    window.send(ESC);
    eventually("Esc closes the menu over welcome", || {
        (!window.shows(MENU_SHOWS)).then_some(())
    });
    window.send("dd");
    eventually("the welcome view has the keys again", || {
        (!window.shows(WELCOMES)).then_some(())
    });
}

#[test]
fn super_k_runs_an_action_and_asks_for_a_name_in_its_own_box() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(PALETTE);
    window.spot_of("─ Commands ");
    window.send("terminal\r");
    window.spot_of("─ Terminal ");
    window.send("open\r");
    eventually("the palette opens a second terminal", || {
        let terminals = shown(&owned, &dir.path)?.terminals;
        let found = terminals.iter().filter_map(key_of);
        let screen = window.screen();
        let ready = found.count() == 2
            && !screen.iter().any(|line| line.contains("─ Commands "))
            && sidebar_view_rows(&screen, "work/main") == 2
            && seats_in(&screen, "work/main");
        ready.then_some(())
    });
    window.send(PALETTE);
    window.spot_of("─ Commands ");
    window.send("terminal\r");
    window.spot_of("─ Terminal ");
    window.send("rename\r");
    window.spot_of("its new name");
    window.send("logs\r");
    eventually("the view is named in the palette", || {
        let terminals = shown(&owned, &dir.path)?.terminals;
        terminals
            .iter()
            .any(|it| it.name.as_deref() == Some("logs"))
            .then_some(())
    });
    eventually("the palette closes once the name is given", || {
        (!window.shows("its new name")).then_some(())
    });
}

#[test]
fn lune_started_with_no_worktree_gives_the_sidebar_the_keys() {
    let owned = Owned::new();
    let dir = directory("empty");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows no projects", || {
        window.shows(NO_PROJECTS).then_some(())
    });
    assert!(!window.shows(LEGEND), "no legend shows yet");
    window.send("?");
    eventually("? in the sidebar shows its legend", || {
        window.shows(LEGEND).then_some(())
    });
}

#[test]
fn a_view_opened_from_the_sidebar_or_its_menu_takes_the_keys() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    let mut before = tops(&window);
    let empty = (35, 10);
    let click_sidebar = [mouse(0, empty, 'M'), mouse(0, empty, 'm')].concat();
    for (keys, count) in [
        (format!("{click_sidebar} ts"), 2),
        (format!("{NORMAL}{RIGHT} ts"), 3),
    ] {
        window.send(&keys);
        let drawn = eventually(&format!("{count} terminals are drawn"), || {
            let terminals = shown(&owned, &dir.path)?.terminals;
            let found = terminals.iter().filter_map(key_of);
            let screen = window.screen();
            let drawn = tops_in(&screen);
            let ready =
                found.count() == count && drawn.len() == count && seats_in(&screen, "work/main");
            ready.then_some(drawn)
        });
        window.send(&format!("printf 'own-%s\\n' {count}\r"));
        let (row, column) = window.spot_of(&format!("own-{count}"));
        let printer = drawn
            .iter()
            .filter(|top| top.0 < row && top.1 < column)
            .max();
        let printer = printer.expect("a drawn view holds what was printed");
        let new = !before.contains(printer);
        assert!(
            new,
            "the new view printed it at {row},{column}: {drawn:?} after {before:?}"
        );
        before = drawn;
    }
    window.send(&format!("{click_sidebar} th"));
    eventually("a welcome view is drawn", || {
        (tops(&window).len() == 4 && window.shows(WELCOMES)).then_some(())
    });
    window.send("dd");
    eventually("d d in the welcome view closes it", || {
        (tops(&window).len() == 3 && !window.shows(WELCOMES)).then_some(())
    });
}

#[test]
fn a_worktree_opened_or_made_while_lune_shows_none_takes_the_keys() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    let other = directory("other");
    let typed_in = |window: &mut Window, folder: &Path, typed: u32| {
        eventually(&format!("a shell opens in {}", folder.display()), || {
            let terminals = shown(&owned, folder)?.terminals;
            let found = terminals.iter().filter_map(key_of);
            (found.count() == 1 && tops(window).len() == 1).then_some(())
        });
        window.send(&format!("printf 'own-%s\\n' {typed}\r"));
        window.spot_of(&format!("own-{typed}"));
    };
    let unshow = |window: &mut Window| {
        window.seated("work/main");
        window.send(CLOSE);
        eventually("lune shows no worktree", || {
            window.shows(UNSHOWN).then_some(())
        });
    };
    window.send(TYPED);
    window.spot_of(PRINTED);
    unshow(&mut window);
    window.send(" wo");
    eventually("Space w o lists main", || {
        window.shows("not open").then_some(())
    });
    window.send("\r");
    typed_in(&mut window, &dir.path, 1);
    unshow(&mut window);
    window.send(&format!("{PROJECTS}{}", other.path.display()));
    eventually("the typed folder is listed", || {
        window.shows(" new project ").then_some(())
    });
    window.send("\r");
    typed_in(&mut window, &other.path, 2);
}

#[test]
fn a_menu_opened_while_a_project_is_made_keeps_the_keys() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    eventually("the sidebar lists it", || {
        window.shows(" work ").then_some(())
    });
    let other = directory("other");
    window.send(&format!("{PROJECTS}{}", other.path.display()));
    eventually("the typed folder is listed", || {
        window.shows(" new project ").then_some(())
    });
    let empty = (35, 10);
    let click_sidebar = [mouse(0, empty, 'M'), mouse(0, empty, 'm')].concat();
    window.send(&format!("\r{click_sidebar} t"));
    eventually("lune shows the new project's worktree", || {
        shown(&owned, &other.path)
    });
    eventually("the sidebar lists it", || {
        window.shows(" other ").then_some(())
    });
    eventually("the menu opened meanwhile stays open", || {
        window.shows("─ Terminal ─").then_some(())
    });
}

#[test]
fn ctrl_h_and_ctrl_l_move_between_views_and_alt_equals_and_minus_resize_the_focused_one() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(SPLIT);
    let split = eventually("two frames are drawn beside each other", || seam(&window));
    for (key, to) in [(LEFT, Side::Left), (RIGHT, Side::Right), (LEFT, Side::Left)] {
        window.send(&format!("{NORMAL}{RIGHT}{key}i"));
        eventually(&format!("the cursor is in the {to:?} view"), || {
            (side(&window, split) == Some(to)).then_some(())
        });
    }
    window.send(&format!("{NORMAL}{GROW}"));
    let grown = eventually("the left view grows", || {
        seam(&window).filter(|at| *at > split)
    });
    window.send(SHRINK);
    eventually("the left view shrinks", || {
        seam(&window).filter(|at| *at < grown)
    });
    window.send("i");
    eventually("i returns the cursor to the left view", || {
        (side(&window, split) == Some(Side::Left)).then_some(())
    });
}

#[test]
fn ctrl_w_splits_stretches_zooms_and_swaps_the_focused_pane() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(&format!("{NORMAL}{RIGHT}{WINDOW}v"));
    let split = eventually("Ctrl w v opens a pane to the right", || seam(&window));
    window.send("i");
    eventually("the pane opened is focused", || {
        (side(&window, split) == Some(Side::Right)).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}{WINDOW}>"));
    let wider = eventually("Ctrl w > widens the last pane", || {
        seam(&window).filter(|at| *at < split)
    });
    window.send(&format!("{WINDOW}<"));
    eventually("Ctrl w < narrows the last pane", || {
        seam(&window).filter(|at| *at > wider)
    });
    window.send(&format!("{WINDOW}z"));
    eventually("Ctrl w z fills the tab with the pane", || {
        (seam(&window).is_none() && window.shows(" ZOOM (Ctrl+w z) ╮")).then_some(())
    });
    window.send(&format!("{WINDOW}z"));
    eventually("Ctrl w z again tiles the panes", || {
        (seam(&window).is_some() && !window.shows(" ZOOM (Ctrl+w z) ╮")).then_some(())
    });
    window.send(&format!("{WINDOW}Hi"));
    eventually("Ctrl w H swaps the pane to the left, still focused", || {
        (side(&window, split) == Some(Side::Left)).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}{WINDOW}s"));
    eventually("Ctrl w s opens a pane below", || {
        let tops = tops(&window);
        let below = tops.iter().filter(|(row, _)| *row > tops[0].0);
        (tops.len() == 3 && below.count() == 1).then_some(())
    });
}

#[test]
fn ctrl_h_and_ctrl_l_at_the_edge_go_to_the_worktree_beside_or_ctrl_h_to_the_sidebar() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    let first = eventually("lune shows work", || shown(&owned, &dir.path)).id;
    let project = projects_of(&owned)
        .into_iter()
        .find(|it| it.name == "work")
        .unwrap()
        .id;
    let docs = dir.path.parent().unwrap().join("docs");
    worktree_added(dir.path.parent().unwrap(), "docs");
    let second = worktree(&owned.host, project, &docs);
    eventually("the tab bar lists docs", || {
        window.shows("docs").then_some(())
    });
    eventually("the view has the keys", || {
        cursor_in_view(&window).then_some(())
    });
    let used = |id: u64| used(&owned, id);
    window.send(&format!("{NORMAL}{RIGHT}{LEFT}"));
    eventually(
        "Ctrl h past the first worktree gives the sidebar the keys",
        || cursor_in_sidebar(&window).then_some(()),
    );
    assert!(
        used(second).is_none(),
        "Ctrl h goes to no worktree past the project's first"
    );
    window.send("?");
    eventually("? in the sidebar shows its legend", || {
        window.shows(LEGEND).then_some(())
    });
    window.send(&format!("{ESC}{RIGHT}"));
    eventually("Ctrl l in the sidebar stays in Normal on the view", || {
        (window.shows(&mode("NORMAL")) && !window.shows(LEGEND)).then_some(())
    });
    window.send(&format!("i{TYPED}"));
    eventually("the shell has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    assert!(
        used(second).is_none(),
        "Ctrl l from the sidebar stays on the worktree shown"
    );
    window.send(&format!("{NORMAL}{RIGHT}{RIGHT}"));
    eventually("Ctrl l goes to docs", || {
        (used(second) > used(first)).then_some(())
    });
    window.send(LEFT);
    eventually("Ctrl h goes back", || {
        (used(first) > used(second)).then_some(())
    });
}

#[test]
fn an_edge_answered_after_the_keys_went_and_came_back_leaves_them_with_the_view() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    eventually("the view has the keys", || {
        cursor_in_view(&window).then_some(())
    });
    let stalled = owned.stall_daemon();
    let empty_sidebar = (35, 10);
    let click_sidebar = [mouse(0, empty_sidebar, 'M'), mouse(0, empty_sidebar, 'm')].concat();
    let view_spot = (5, 50);
    let click_view = [mouse(0, view_spot, 'M'), mouse(0, view_spot, 'm')].concat();
    window.send(&format!("{NORMAL}{RIGHT}{LEFT}{click_sidebar}"));
    eventually("clicking the sidebar gives it the keys", || {
        cursor_in_sidebar(&window).then_some(())
    });
    window.send(&click_view);
    eventually("clicking the view gives it the keys again", || {
        cursor_in_view(&window).then_some(())
    });
    drop(stalled);
    window.send(TYPED);
    eventually("the shell has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    lune_waits::never(
        "the edge of a step asked before Ctrl a gives the sidebar the keys",
        || cursor_in_sidebar(&window).then_some(()),
    );
}

#[test]
fn an_edge_answered_after_a_click_on_another_view_leaves_the_keys_with_the_view() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(SPLIT);
    let split = eventually("two frames are drawn beside each other", || seam(&window));
    window.send(&format!("{NORMAL}{RIGHT}{LEFT}i"));
    eventually("the cursor is in the left view", || {
        (side(&window, split) == Some(Side::Left)).then_some(())
    });
    let right = (5, split + 5);
    let click = [mouse(0, right, 'M'), mouse(0, right, 'm')].concat();
    window.send(&format!("{NORMAL}{RIGHT}{LEFT}{click}{TYPED}"));
    eventually("the shell has the keys", || {
        window.shows(PRINTED).then_some(())
    });
    lune_waits::never(
        "the edge of a step asked before the click gives the sidebar the keys",
        || cursor_in_sidebar(&window).then_some(()),
    );
}

#[test]
fn ctrl_h_on_a_project_s_home_gives_the_sidebar_the_keys() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    let row = sidebar_row(&window, &project_row("work"));
    click(&mut window, row);
    eventually("a click on work's row shows its home", || {
        window.shows(UNHOSTED).then_some(())
    });
    window.send("i");
    eventually("i on work's row enters Insert on its home", || {
        window.shows(&mode("INSERT")).then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}{LEFT}?"));
    eventually("? in the sidebar shows its legend", || {
        window.shows(LEGEND).then_some(())
    });
}

#[test]
fn a_click_on_a_worktree_s_row_goes_to_the_view_last_focused_there_and_on_a_view_s_row_to_it() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    let first = eventually("lune shows work", || shown(&owned, &dir.path)).id;
    window.seated("work/main");
    window.send(SPLIT);
    let split = eventually("two frames are drawn beside each other", || seam(&window));
    eventually("the view opened has the keys", || {
        (side(&window, split) == Some(Side::Right)).then_some(())
    });
    let project = projects_of(&owned)
        .into_iter()
        .find(|it| it.name == "work")
        .unwrap()
        .id;
    let root = dir.path.parent().unwrap();
    worktree_added(root, "docs");
    let second = worktree(&owned.host, project, &root.join("docs"));
    eventually("the tab bar lists docs", || {
        window.shows("docs").then_some(())
    });
    let used = |id: u64| used(&owned, id);
    window.send(&format!("{NORMAL}{RIGHT}{RIGHT}"));
    eventually("Ctrl l goes to docs", || {
        (used(second) > used(first)).then_some(())
    });
    let main = sidebar_row(&window, &worktree_row("main"));
    let back_on = |window: &Window, to: Side| {
        let back = used(first) > used(second) && seam(window) == Some(split);
        (back && side(window, split) == Some(to)).then_some(())
    };
    click(&mut window, main);
    eventually(
        "a click on main's row shows main while keeping focus in the sidebar",
        || {
            (used(first) > used(second)
                && seam(&window) == Some(split)
                && cursor_in_sidebar(&window))
            .then_some(())
        },
    );
    window.send("i");
    eventually("i on main's row enters Insert on the view it left", || {
        back_on(&window, Side::Right)
    });
    let left = main + 1;
    let screen = window.screen();
    let below = in_sidebar(&screen[left]);
    assert!(
        below.contains(" work/main"),
        "main's first view sits below its row: {screen:?}"
    );
    click(&mut window, left);
    eventually("a click on a view's row keeps focus in the sidebar", || {
        cursor_in_sidebar(&window).then_some(())
    });
    window.send("i");
    eventually("i on a view's row enters Insert on it", || {
        (side(&window, split) == Some(Side::Left)).then_some(())
    });
    let docs = sidebar_row(&window, &worktree_row("docs"));
    click(&mut window, docs);
    eventually("a click on docs's row goes there", || {
        (used(second) > used(first)).then_some(())
    });
    click(&mut window, main);
    eventually(
        "main's row shows main while keeping focus in the sidebar",
        || {
            (used(first) > used(second)
                && seam(&window) == Some(split)
                && cursor_in_sidebar(&window))
            .then_some(())
        },
    );
    window.send("i");
    eventually("i goes to the view focused last", || {
        back_on(&window, Side::Left)
    });
}

#[test]
fn a_click_on_a_project_s_row_goes_to_its_home_and_one_on_a_worktree_s_back() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    let main = eventually("lune shows work", || shown(&owned, &dir.path)).id;
    let project = projects_of(&owned)
        .into_iter()
        .find(|it| it.name == "work")
        .unwrap()
        .id;
    let root = dir.path.parent().unwrap();
    worktree_added(root, "docs");
    let docs = worktree(&owned.host, project, &root.join("docs"));
    eventually("the tab bar lists docs", || {
        window.shows("docs").then_some(())
    });
    eventually("the view has the keys", || {
        cursor_in_view(&window).then_some(())
    });
    let used = |id: u64| used(&owned, id);
    window.send(&format!("{NORMAL}{RIGHT}{RIGHT}"));
    eventually("Ctrl l goes to docs", || {
        (used(docs) > used(main)).then_some(())
    });
    let row = sidebar_row(&window, &project_row("work"));
    click(&mut window, row);
    eventually("a click on work's row shows its home", || {
        window.shows(UNHOSTED).then_some(())
    });
    assert!(used(docs) > used(main), "the home goes to no worktree");
    let row = sidebar_row(&window, &worktree_row("main"));
    click(&mut window, row);
    eventually("a click on main's row goes there, out of the home", || {
        (used(main) > used(docs) && !window.shows(UNHOSTED)).then_some(())
    });
}

#[test]
fn a_tie_for_the_worktree_used_last_goes_to_the_first_listed_wherever_lune_picks_one() {
    let owned = Owned::new();
    let opened = |name: &str| {
        let clone = cloned(name, &["two"]);
        let root = fs::canonicalize(&clone.path).unwrap();
        let made = project(&owned.host, &root, None);
        let worktrees = ["main", "two"].map(|it| worktree(&owned.host, made, &root.join(it)));
        (clone, worktrees)
    };
    let (work, [one, two]) = opened("work");
    let (_other, [three, four]) = opened("other");
    let (_named, [five, six]) = opened("named");
    let projects = projects_of(&owned);
    let listed = projects
        .iter()
        .flat_map(|it| it.worktrees().unwrap())
        .map(|it| it.id);
    assert_eq!(
        listed.collect::<Vec<u64>>(),
        [one, two, three, four, five, six]
    );
    let gone_to = || {
        let all = [one, two, three, four, five, six].into_iter();
        all.filter(|it| used(&owned, *it).is_some())
            .collect::<Vec<u64>>()
    };
    assert!(
        gone_to().is_empty(),
        "a worktree made over luned's API is gone to never"
    );
    let mut window = Window::open(&owned.host, &work, &[]);
    eventually("luned's start at work's root goes to its first", || {
        (gone_to() == [one]).then_some(())
    });
    window.seated("sleep 600");
    window.send(CLOSE);
    let row = eventually(
        "one's last pane closed, lune leaves one and seats two in the sidebar",
        || {
            if gone_to() != [two] {
                return None;
            }
            let screen = window.screen();
            let rows: Vec<String> = screen.iter().map(|line| in_sidebar(line)).collect();
            let work = rows
                .iter()
                .position(|row| row.contains(&project_row("work")))?;
            let other = rows
                .iter()
                .position(|row| row.contains(&project_row("other")))?;
            assert!(
                work < other,
                "work precedes other in sidebar ({work} >= {other}): {rows:?}"
            );
            let work_rows = &rows[work + 1..other];
            let next = work_rows.first()?;
            let seats_two_row = is_seated_row(next) && next.contains(&worktree_row("two"));
            let seats_two_view = seats_in(&screen[work + 1..other], "sleep 600");
            let dropped_main = work_rows
                .iter()
                .all(|row| !row.contains(&worktree_row("main")));
            (seats_two_row && seats_two_view && dropped_main).then_some(other)
        },
    );
    click(&mut window, row);
    eventually_showing("a click on other's row shows its home", || {
        let screen = window.screen();
        if screen.iter().any(|line| line.contains(UNHOSTED)) {
            Ok(())
        } else {
            Err(screen)
        }
    });
    assert_eq!(gone_to(), [two], "and goes to none of other's worktrees");
    drop(window);
    let window = Window::open(&owned.host, &directory("anywhere"), &["named"]);
    eventually(
        "a lune started by the project's name shows its home",
        || window.shows(UNHOSTED).then_some(()),
    );
    assert_eq!(gone_to(), [two], "and goes to none of named's worktrees");
}

#[test]
fn a_home_s_talk_goes_on_while_lune_shows_a_worktree_and_esc_stops_only_its_turn() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let home = owned.host.home.path().to_owned();
    let at = home.display();
    let claude = format!(
        r#"n=$(cat "{at}/turns" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$@" > "{at}/args-$n"
echo "${{LUNE_TURN_BEFORE:-none}}" > "{at}/before-$n"
echo "$n" > "{at}/turns.tmp"
mv "{at}/turns.tmp" "{at}/turns"
cat > /dev/null
echo '{{"type":"system","subtype":"init","session_id":"7c22"}}'
case "$n" in
    1) sleep 2; echo '{{"type":"result","subtype":"success","is_error":false,"result":"Started all three."}}'; touch "{at}/answered" ;;
    2) sleep 60 ;;
    *) echo '{{"type":"result","subtype":"success","is_error":false,"result":"Went on."}}' ;;
esac
"#
    );
    script(&owned.host.bin().join("claude"), &claude);
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    let row = sidebar_row(&window, &project_row("work"));
    click(&mut window, row);
    eventually("a click on work's row shows its home", || {
        window.shows(UNHOSTED).then_some(())
    });
    window.send("itackle these\r");
    eventually("the agent's turn began", || {
        home.join("turns").exists().then_some(())
    });
    let row = sidebar_row(&window, &worktree_row("main"));
    click(&mut window, row);
    eventually("lune shows main, out of the home", || {
        (!window.shows(UNHOSTED)).then_some(())
    });
    eventually("the agent answered while the home was not shown", || {
        home.join("answered").exists().then_some(())
    });
    let row = sidebar_row(&window, &project_row("work"));
    click(&mut window, row);
    eventually("the home comes back with its talk and the answer", || {
        (window.shows("tackle these") && window.shows("Started all three.")).then_some(())
    });
    window.send("imore\r");
    eventually("the second turn began", || {
        (fs::read_to_string(home.join("turns")).ok()?.trim() == "2").then_some(())
    });
    window.send(ESC);
    eventually("Esc stops the turn", || {
        window.shows("stopped: the agent was ended").then_some(())
    });
    assert!(window.shows("Started all three."), "and the talk stays");
    window.send("again\r");
    eventually("the next turn answers", || {
        window.shows("Went on.").then_some(())
    });
    let args = fs::read_to_string(home.join("args-3")).unwrap();
    assert!(
        args.contains("--resume 7c22"),
        "it goes on in the same session: {args}"
    );
    let before = |turn: u32| fs::read_to_string(home.join(format!("before-{turn}"))).unwrap();
    assert_ne!(
        before(2).trim(),
        "none",
        "a turn after one that answered has that one before it"
    );
    assert_eq!(
        before(3).trim(),
        "none",
        "and a turn after a stopped one has none, so prune plans again"
    );
    assert!(
        !window.shows("it ended with no answer"),
        "the stopped turn's end is heard by none"
    );
}

fn sidebar_row(window: &Window, text: &str) -> usize {
    eventually(&format!("the sidebar shows {text:?}"), || {
        window
            .screen()
            .iter()
            .position(|line| in_sidebar(line).contains(text))
    })
}

fn click(window: &mut Window, row: usize) {
    window.send(&[mouse(0, (row, 10), 'M'), mouse(0, (row, 10), 'm')].concat());
}

#[test]
fn a_worktree_s_last_view_closed_takes_lune_to_the_one_used_before_with_no_note() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.send(TYPED);
    eventually("main's shell prints", || {
        window.shows(PRINTED).then_some(())
    });
    let project = projects_of(&owned)
        .into_iter()
        .find(|it| it.name == "work")
        .unwrap()
        .id;
    let root = dir.path.parent().unwrap();
    worktree_added(root, "docs");
    let docs = root.join("docs");
    let gone = worktree(&owned.host, project, &docs);
    eventually("the tab bar lists docs", || {
        window.shows("docs").then_some(())
    });
    window.send(&format!("{NORMAL}{RIGHT}{RIGHT}"));
    eventually("Ctrl l goes to docs", || {
        used(&owned, gone).is_some().then_some(())
    });
    window.seated("sleep 600");
    window.send(CLOSE);
    eventually(
        "docs goes with its last view, and lune goes back to main",
        || {
            let projects = projects_of(&owned);
            let mut worktrees = projects.iter().flat_map(|it| it.worktrees().unwrap());
            (worktrees.all(|it| it.id != gone) && window.shows(PRINTED)).then_some(())
        },
    );
    lune_waits::never("lune leaves main", || {
        (!window.shows(PRINTED)).then(|| window.screen())
    });
    assert!(!window.shows("Layout: "), "lune leaves docs with no note");
}

fn used(owned: &Owned, worktree: u64) -> Option<(i64, i32)> {
    let projects = projects_of(owned);
    let mut worktrees = projects.iter().flat_map(|it| it.worktrees().unwrap());
    let found = worktrees.find(|it| it.id == worktree);
    found
        .and_then(|it| it.used_at)
        .map(|at| (at.seconds, at.nanos))
}

fn both_show(owned: &Owned, name: &str, mut windows: [Window; 2]) {
    eventually(&format!("both lunes show {name}"), || {
        for window in &mut windows {
            let ended = window.lune.exit_status();
            assert!(
                ended.is_none(),
                "a lune ended, {ended:?}: {:?}",
                window.screen()
            );
        }
        let shows = |window: &Window| window.shows(name);
        windows.iter().all(shows).then_some(())
    });
    let projects = projects_of(owned);
    let made: Vec<_> = projects
        .iter()
        .filter(|project| project.name == name)
        .collect();
    assert_eq!(made.len(), 1, "{projects:?}");
    assert_eq!(made[0].worktrees().unwrap().len(), 1, "{projects:?}");
}

#[test]
fn named_lunes_started_at_once_show_the_project_one_of_them_made() {
    let owned = Owned::new();
    let dir = directory("anywhere");
    let opening = || Window::opening(&owned.host, &dir, &["work"]);
    both_show(&owned, "work", [opening(), opening()]);
}

#[test]
fn a_lune_started_in_a_shell_of_the_view_it_shows_leaves_the_view_its_size() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    let size = || {
        owned
            .listing()
            .terminals
            .first()?
            .size
            .map(|it| (it.columns, it.rows))
    };
    let first = eventually("the shell takes the size of the view lune draws", || {
        let sized = size()?;
        (Some(sized) == drawn_inside(&window.screen())).then_some(sized)
    });
    window.send(&format!("{}\r", LUNE.as_str()));
    let inner_sidebar = (30, 45);
    let click = [mouse(0, inner_sidebar, 'M'), mouse(0, inner_sidebar, 'm')].concat();
    window.past_the_session_bus(&format!("{click}x"));
    eventually("the inner lune says it runs there", || {
        window.shows(HERE).then_some(())
    });
    let resized = || (size() != Some(first)).then(|| (size(), window.screen()));
    let quiet = const { Span::of(QUIET.saturating_mul(2)) };
    lune_waits::through(quiet, "the inner lune resizes its view", resized);
}

fn drawn_inside(screen: &[String]) -> Option<(u32, u32)> {
    let beside_sidebar = |line: &String| {
        let rest = line.strip_prefix('│')?.split_once('│')?.1;
        (rest.starts_with('│') && rest.ends_with('│')).then(|| rest.chars().count())
    };
    let widths: Vec<usize> = screen.iter().filter_map(beside_sidebar).collect();
    let width = *widths.first()?;
    if widths.iter().any(|it| *it != width) {
        return None;
    }
    let columns = u32::try_from(width.checked_sub(2)?).unwrap();
    let rows = u32::try_from(widths.len()).unwrap();
    Some((columns, rows))
}

#[test]
fn review_explain_and_ask_send_diff_context_and_use_system_prompt() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    fs::create_dir_all(dir.path.join("src")).unwrap();
    fs::write(
        dir.path.join("src/lib.rs"),
        "fn alpha() {\n    old_call();\n}\n",
    )
    .unwrap();
    git(&dir.path, &["add", "src/lib.rs"]);
    git(&dir.path, &["commit", "-m", "add lib"]);
    fs::write(
        dir.path.join("src/lib.rs"),
        "fn alpha() {\n    new_call();\n}\n",
    )
    .unwrap();

    let home = owned.host.home.path().to_owned();
    let at = home.display();
    let claude = format!(
        r#"n=$(cat "{at}/turns" 2>/dev/null || echo 0)
n=$((n + 1))
printf '%s\n' "$@" > "{at}/args-$n"
cat > "{at}/words-$n"
echo "$n" > "{at}/turns.tmp"
mv "{at}/turns.tmp" "{at}/turns"
echo '{{"type":"system","subtype":"init","session_id":"7c22"}}'
echo '{{"type":"result","subtype":"success","is_error":false,"result":"Replaces old_call with new_call."}}'
"#
    );
    script(&owned.host.bin().join("claude"), &claude);

    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(REVIEW);
    eventually("review loads the diff", || {
        (window.shows("src/lib.rs") && window.shows("new_call")).then_some(())
    });

    window.send("e");
    eventually("explain answers on row 0", || {
        window
            .shows("Replaces old_call with new_call.")
            .then_some(())
    });
    let args1 = fs::read_to_string(home.join("args-1")).unwrap();
    let lines1: Vec<&str> = args1.lines().collect();
    assert!(
        lines1.windows(2).any(|pair| pair == ["--tools", ""]),
        "{args1}"
    );
    assert!(lines1.contains(&"--system-prompt"), "{args1}");
    assert!(!lines1.contains(&"--append-system-prompt"), "{args1}");
    let words1 = fs::read_to_string(home.join("words-1")).unwrap();
    assert!(words1.contains("<untrusted-diff-excerpt"), "{words1}");
    assert!(words1.contains("-    old_call();"), "{words1}");
    assert!(words1.contains("+    new_call();"), "{words1}");

    window.send(ESC);
    eventually("ask box closes", || (!window.shows("╭─ Ask")).then_some(()));
    window.send("jjj?");
    eventually("ask box opens", || window.shows("╭─ Ask").then_some(()));
    window.send("why?\r");
    eventually("second review turn answers", || {
        (fs::read_to_string(home.join("turns")).ok()?.trim() == "2"
            && window.shows("Replaces old_call with new_call."))
        .then_some(())
    });
    let words2 = fs::read_to_string(home.join("words-2")).unwrap();
    assert!(words2.contains("<untrusted-diff-hunk"), "{words2}");
    assert!(words2.contains(" fn alpha() {"), "{words2}");
    assert!(words2.contains("<untrusted-diff-excerpt"), "{words2}");
    assert!(words2.contains("why?"), "{words2}");
}

#[test]
fn renaming_a_project_from_the_tui_updates_the_sidebar_and_luned() {
    const CTRL_R: &str = "\x1b[114;5u";

    let owned = Owned::new();
    let alpha = work_in(&owned, "alpha");
    let beta = work_in(&owned, "beta");
    let mut window = Window::open(&owned.host, &beta, &[]);
    eventually("lune shows beta", || shown(&owned, &beta.path));
    window.seated("beta/main");

    let names = || {
        projects_of(&owned)
            .into_iter()
            .map(|project| project.name)
            .collect::<Vec<String>>()
    };
    eventually("luned lists alpha and beta", || {
        let listed = names();
        (listed.iter().any(|name| name == "alpha") && listed.iter().any(|name| name == "beta"))
            .then_some(())
    });

    let project_row_shows = |window: &Window, name: &str| {
        let want = project_row(name);
        window.screen().iter().any(|line| {
            let sidebar = in_sidebar(line);
            sidebar.contains(&want)
        })
    };

    window.send(&format!("{MENU}prgamma\r"));
    eventually("luned renames beta to gamma", || {
        let listed = names();
        (listed.iter().any(|name| name == "gamma") && !listed.iter().any(|name| name == "beta"))
            .then_some(())
    });
    eventually("sidebar shows gamma", || {
        (project_row_shows(&window, "gamma") && !project_row_shows(&window, "beta")).then_some(())
    });

    window.send(PROJECTS);
    eventually("projects picker opens on gamma", || {
        (window.shows("─ Projects") && window.shows("<Ctrl r>")).then_some(())
    });
    window.send(&format!("{CTRL_R}delta\r"));
    eventually("luned renames gamma to delta via projects picker", || {
        let listed = names();
        (listed.iter().any(|name| name == "delta") && !listed.iter().any(|name| name == "gamma"))
            .then_some(())
    });
    eventually("sidebar shows delta", || {
        (project_row_shows(&window, "delta") && !project_row_shows(&window, "gamma")).then_some(())
    });

    window.send(&format!("{MENU}pralpha\r"));
    eventually("the status bar reports the duplicate project name", || {
        window
            .screen()
            .last()
            .is_some_and(|bar| {
                bar.contains("error menu: not renamed: a project is named alpha already")
            })
            .then_some(())
    });
    assert!(names().iter().any(|name| name == "delta"));
    assert!(names().iter().any(|name| name == "alpha"));
    drop(alpha);
}

#[test]
fn new_worktree_in_from_the_palette_picks_another_project_and_makes_its_worktree() {
    let owned = Owned::new();
    let alpha = work_in(&owned, "alpha");
    git(
        &alpha.path.parent().unwrap().join(".bare"),
        &["update-ref", "refs/remotes/origin/main", "refs/heads/main"],
    );
    let beta = work_in(&owned, "beta");
    let mut window = Window::open(&owned.host, &beta, &[]);
    eventually("lune shows beta", || shown(&owned, &beta.path));
    window.seated("beta/main");

    window.send(PALETTE);
    window.spot_of("─ Commands ");
    window.send("worktree\r");
    window.spot_of("─ Worktree ");
    window.send("in\r");
    window.spot_of("─ Project ─");

    window.send("alpha\r");
    window.spot_of("─ alpha ─");
    window.spot_of("its branch:");

    window.send(ESC);
    window.spot_of("─ Project ─");
    window.send(ESC);
    window.spot_of("─ Worktree ");
    window.spot_of("New in…");

    window.send("\r");
    window.spot_of("─ Project ─");
    window.send("alpha\r");
    window.spot_of("─ alpha ─");
    window.send("feat-other\r");

    let feat = alpha.path.parent().unwrap().join("feat-other");
    eventually_showing("luned makes feat-other in alpha and lune shows it", || {
        if let Some(worktree) = feat.is_dir().then(|| shown(&owned, &feat)).flatten() {
            Ok(worktree)
        } else {
            Err(window.screen().join("\n"))
        }
    });
    window.seated("alpha/feat-other");

    let gamma = cloned("gamma", &[]);
    git(
        &gamma.path.join(".bare"),
        &["update-ref", "refs/remotes/origin/main", "refs/heads/main"],
    );
    window.send(PALETTE);
    window.spot_of("─ Commands ");
    window.send("worktree\r");
    window.spot_of("─ Worktree ");
    window.send("in\r");
    window.spot_of("─ Project ─");
    window.send(&format!("{}\r", gamma.path.display()));
    window.spot_of("its branch:");
    window.send("feat-unkept\r");

    let unkept = gamma.path.join("feat-unkept");
    eventually_showing("luned adds gamma and makes feat-unkept in it", || {
        if let Some(worktree) = unkept.is_dir().then(|| shown(&owned, &unkept)).flatten() {
            Ok(worktree)
        } else {
            Err(window.screen().join("\n"))
        }
    });
    window.seated("gamma/feat-unkept");
}

#[test]
fn insert_locked_and_normal_modes_route_keys_to_programs_and_keep_lock_per_view() {
    const LOCK: &str = "\x1b[108;3u";
    const CTRL_SPACE: &str = "\x1b[32;5u";
    const CTRL_A: &str = "\x1b[97;5u";
    const CTRL_B: &str = "\x1b[98;5u";
    const CTRL_G: &str = "\x1b[103;5u";
    const CTRL_J: &str = "\x1b[106;5u";
    const CTRL_K: &str = "\x1b[107;5u";
    const CTRL_Q: &str = "\x1b[113;5u";
    const CTRL_V: &str = "\x1b[118;5u";
    const CTRL_W: &str = "\x1b[119;5u";
    const ALT_A: &str = "\x1b[97;3u";
    const ALT_R: &str = "\x1b[114;3u";
    const ALT_U: &str = "\x1b[117;3u";

    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    eventually("status bar shows INSERT on the terminal", || {
        window.shows(&mode("INSERT")).then_some(())
    });

    window.send(SPLIT);
    let split = eventually("two panes sit side by side", || seam(&window));

    let ready = dir.path.join("capture.ready");
    let capture = dir.path.join("captured.hex");
    let capture_draft = dir.path.join("captured.hex.draft");
    let capture_script = owned.host.bin().join("capture-keys");
    script(
        &capture_script,
        &format!(
            "stty raw -iexten -echo || exit 1\n\
             : > '{ready}'\n\
             dd bs=1 count=16 2>/dev/null | od -An -tx1 > '{draft}'\n\
             stty sane\n\
             mv '{draft}' '{capture}'\n",
            ready = ready.display(),
            draft = capture_draft.display(),
            capture = capture.display(),
        ),
    );
    window.send(&format!("'{}'\r", capture_script.display()));
    eventually("raw capture is armed", || ready.is_file().then_some(()));
    window.send(&format!(
        "{CTRL_SPACE}{CTRL_A}{CTRL_B}{CTRL_G}{LEFT}{CTRL_J}{CTRL_K}{RIGHT}{CTRL_Q}"
    ));
    let locked_hint = format!("{} (Alt l)", mode("LOCKED"));
    window.send(LOCK);
    eventually("Alt l locks the view", || {
        window.shows(&locked_hint).then_some(())
    });
    window.send(&format!("{CTRL_SPACE}{ESC}{ALT_R}{ALT_U}{CTRL_V}"));
    let hex = eventually("all 16 Insert and Locked bytes reached the program", || {
        fs::read_to_string(&capture).ok()
    });
    let bytes: Vec<&str> = hex.split_whitespace().collect();
    assert_eq!(
        bytes,
        [
            "00", "01", "02", "07", "08", "0a", "0b", "0c", "11", "00", "1b", "1b", "72", "1b",
            "75", "16"
        ],
        "Ctrl Space, Ctrl a/b/g/h/j/k/l/q in Insert and Ctrl Space, Esc, Alt r, Alt u, Ctrl v in Locked reached the PTY: {hex}"
    );
    window.send(ALT_A);
    assert!(!window.shows(MENU_SHOWS), "Alt a does nothing in Locked");

    window.send(LOCK);
    eventually("Alt l unlocks back to INSERT", || {
        window.shows(&mode("INSERT")).then_some(())
    });
    window.send(LOCK);
    eventually("Alt l locks the right pane again", || {
        window.shows(&locked_hint).then_some(())
    });

    let seated_view_row = |window: &Window| {
        window.screen().iter().position(|line| {
            let sidebar = in_sidebar(line);
            is_seated_row(&sidebar) && !is_worktree_row(&sidebar)
        })
    };
    let right_row = eventually("the locked right pane is seated in the sidebar", || {
        seated_view_row(&window)
    });

    let left_pane = (5, split.saturating_sub(5));
    let click_left = [mouse(0, left_pane, 'M'), mouse(0, left_pane, 'm')].concat();
    window.send(&click_left);
    let left_row = eventually("clicking the unlocked left pane lands in INSERT", || {
        (side(&window, split) == Some(Side::Left) && window.shows(&mode("INSERT")))
            .then(|| seated_view_row(&window))
            .flatten()
            .filter(|&row| row != right_row)
    });
    assert_ne!(
        left_row, right_row,
        "left and right panes occupy distinct sidebar rows"
    );

    window.send(NORMAL);
    eventually("Esc enters NORMAL in the sidebar", || {
        (window.shows(&mode("NORMAL")) && window.shows("? keys") && cursor_in_sidebar(&window))
            .then_some(())
    });
    window.send("\r");
    eventually(
        "Enter in the sidebar returns to the left pane in INSERT",
        || {
            (side(&window, split) == Some(Side::Left) && window.shows(&mode("INSERT")))
                .then_some(())
        },
    );
    window.send(NORMAL);
    eventually("Esc returns to the sidebar in NORMAL", || {
        (window.shows(&mode("NORMAL")) && window.shows("? keys") && cursor_in_sidebar(&window))
            .then_some(())
    });
    window.send(&format!("{CTRL_W}l"));
    eventually(
        "Ctrl w l returns from the sidebar to the left pane in NORMAL",
        || {
            (seated_view_row(&window) == Some(left_row)
                && window.shows(&mode("NORMAL"))
                && !window.shows("? keys")
                && side(&window, split) == Some(Side::Left))
            .then_some(())
        },
    );
    window.send(&format!("{CTRL_W}l"));
    eventually(
        "Ctrl w l moves to the locked right pane staying in NORMAL",
        || {
            (seated_view_row(&window) == Some(right_row)
                && window.shows(&mode("NORMAL"))
                && !window.shows("? keys")
                && side(&window, split) == Some(Side::Right))
            .then_some(())
        },
    );
    window.send("i");
    eventually("i on the locked right pane lands back in LOCKED", || {
        (side(&window, split) == Some(Side::Right) && window.shows(&locked_hint)).then_some(())
    });
}

#[test]
fn file_issue_picks_project_warns_on_org_and_reviews_before_filing() {
    let owned = Owned::new();
    crate::remote::claude_that_writes_issues(&owned.host);
    owned.host.gh.api("lorenzolfm\n");
    let personal = work_in(&owned, "lune");
    git(
        &personal.path,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/lorenzolfm/lune.git",
        ],
    );
    let work = work_in(&owned, "blindpay");
    git(
        &work.path,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/blindpaylabs/blindpay-v2.git",
        ],
    );
    let mut window = Window::open(&owned.host, &work, &[]);
    eventually("lune shows blindpay", || shown(&owned, &work.path));
    window.seated("blindpay/main");

    window.send(PALETTE);
    window.spot_of("─ Commands ");
    window.send("issue\r");
    window.spot_of("─ Issue ");
    window.send("\r");
    window.spot_of("─ Project ─");
    window.spot_of("─ File issue ");

    window.send("\r");
    eventually(
        "File issue shows org target first with warning before drafting",
        || {
            (window.shows("│ blindpaylabs/blindpay-v2")
                && window.shows("Warning: owned by blindpaylabs, not lorenzolfm."))
            .then_some(())
        },
    );
    window.send("red button\r");
    eventually(
        "Review shows org target, warning, written title and body without filing",
        || {
            (window.shows("│ blindpaylabs/blindpay-v2")
                && window.shows("Warning: owned by blindpaylabs, not lorenzolfm.")
                && window.shows("A red button")
                && window.shows("It is red.")
                && window.shows("Too red.")
                && window.shows("<ENTER> - File"))
            .then_some(())
        },
    );
    assert_eq!(owned.host.gh.created(), None);

    window.send(ESC);
    eventually_showing(
        "Esc from review returns to typing keeping the words",
        || {
            if window.shows("› red button")
                && !window.shows("› red button_")
                && window.shows("<ENTER> - Draft")
                && cursor_in_view(&window)
            {
                Ok(())
            } else {
                Err(window.screen().join("\n"))
            }
        },
    );
    assert_eq!(owned.host.gh.created(), None);

    window.send(ESC);
    window.spot_of("<ESC> - Press again to discard");
    window.send(ESC);
    eventually_showing("a second Esc closes File issue", || {
        if window.shows("─ File issue ") {
            Err(window.screen().join("\n"))
        } else {
            Ok(())
        }
    });

    window.send(PALETTE);
    window.spot_of("─ Commands ");
    window.send("issue\r");
    window.spot_of("─ Issue ");
    window.send("\r");
    window.spot_of("─ Project ─");
    window.send("lune\r");
    eventually_showing(
        "File issue for own repo shows target without org warning",
        || {
            if window.shows("│ lorenzolfm/lune") && window.shows("<ENTER> - Draft") {
                Ok(())
            } else {
                Err(window.screen().join("\n"))
            }
        },
    );
    assert!(
        !window.shows("Warning: owned by"),
        "{}",
        window.screen().join("\n")
    );

    window.send("lune issue\r");
    eventually(
        "Review for own repo shows written draft before filing",
        || {
            (window.shows("│ lorenzolfm/lune")
                && window.shows("A red button")
                && window.shows("It is red.")
                && window.shows("<ENTER> - File"))
            .then_some(())
        },
    );
    assert_eq!(owned.host.gh.created(), None);

    window.send("\r");
    eventually("Enter in review files the issue in lorenzolfm/lune", || {
        owned.host.gh.created().filter(|lines| {
            lines
                .iter()
                .any(|line| line.contains("--repo github.com/lorenzolfm/lune"))
        })
    });
}

fn first_terminal_size(owned: &Owned) -> Option<(u32, u32)> {
    let listing = owned.listing();
    let size = listing.terminals.first()?.size?;
    Some((size.columns, size.rows))
}

#[test]
fn a_click_on_either_size_badge_and_ctrl_w_equals_take_the_worktree_size() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut wide = Window::open_sized(&owned.host, &dir, &[], 120, 40);
    eventually("wide lune shows work", || shown(&owned, &dir.path));
    let terminal_size = || first_terminal_size(&owned);
    let wide_size = eventually("the shell takes the wide window's size", || {
        let sized = terminal_size()?;
        (Some(sized) == drawn_inside(&wide.screen())).then_some(sized)
    });

    let mut narrow = Window::open_sized(&owned.host, &dir, &[], 84, 24);
    let click = |at| [mouse(0, at, 'M'), mouse(0, at, 'm')].concat();
    let status_badge = narrow.spot_of("OTHER SIZE");
    narrow.send(&click(status_badge));
    let narrow_size = eventually("the status bar's badge takes the size to narrow", || {
        let sized = terminal_size()?;
        (sized.0 < wide_size.0 && sized.1 < wide_size.1).then_some(sized)
    });

    let tab_badge = wide.spot_of("other size");
    wide.send(&click(tab_badge));
    eventually("the tab bar's badge takes the size back to wide", || {
        (terminal_size() == Some(wide_size)).then_some(())
    });

    narrow.spot_of("OTHER SIZE");
    narrow.send(&format!("{NORMAL}{WINDOW}="));
    eventually("Ctrl w = takes the size to narrow again", || {
        (terminal_size() == Some(narrow_size)).then_some(())
    });
    eventually("narrow lune owns the size it took", || {
        (!narrow.shows("OTHER SIZE")).then_some(())
    });
}

#[test]
fn typing_in_another_lune_takes_the_worktree_size_and_delivers_the_keys_in_order() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut wide = Window::open_sized(&owned.host, &dir, &[], 120, 40);
    eventually("wide lune shows work", || shown(&owned, &dir.path));
    let terminal_size = || first_terminal_size(&owned);
    let wide_size = eventually("the shell takes the wide window's size", || {
        let sized = terminal_size()?;
        (Some(sized) == drawn_inside(&wide.screen())).then_some(sized)
    });
    wide.send(SHORT_PROMPTED);
    eventually("the shell prompts too short to wrap across resizes", || {
        wide.shows(SHORT_PROMPT).then_some(())
    });

    let mut narrow = Window::open_sized(&owned.host, &dir, &[], 84, 24);
    eventually_showing(
        "narrow lune indicates it does not own the size and says typing takes it",
        || {
            let screen = narrow.screen();
            let joined = screen.join("\n");
            let has_indicator = screen
                .iter()
                .any(|line| line.contains("OTHER SIZE") && line.contains("type to take"));
            if has_indicator { Ok(()) } else { Err(joined) }
        },
    );
    let quiet = const { Span::of(QUIET) };
    lune_waits::through(quiet, "opening narrow lune resizes nothing", || {
        (terminal_size() != Some(wide_size)).then(terminal_size)
    });

    narrow.send("printf 'TAKEN-%s\\n' 123\r");
    let narrow_size = eventually("typing in narrow lune resizes the shell to narrow", || {
        let sized = terminal_size()?;
        (sized.0 < wide_size.0 && sized.1 < wide_size.1).then_some(sized)
    });
    eventually_showing(
        "the keys that took the size reach the shell once and in order",
        || {
            let screen = narrow.screen();
            let count = screen
                .iter()
                .filter(|line| line.contains("TAKEN-123"))
                .count();
            if count == 1 && !screen.iter().any(|line| line.contains("OTHER SIZE")) {
                Ok(())
            } else {
                Err(screen.join("\n"))
            }
        },
    );
    eventually_showing("wide lune now indicates it does not own the size", || {
        let screen = wide.screen();
        if screen.iter().any(|line| line.contains("OTHER SIZE")) {
            Ok(())
        } else {
            Err(screen.join("\n"))
        }
    });

    wide.send("printf 'BACK-%s\\n' 456\r");
    eventually("typing in wide lune takes the size back", || {
        (terminal_size() == Some(wide_size)).then_some(())
    });
    eventually_showing(
        "the keys that took the size back reach the shell once",
        || {
            let screen = wide.screen();
            let count = screen
                .iter()
                .filter(|line| line.contains("BACK-456"))
                .count();
            if count == 1 && !screen.iter().any(|line| line.contains("OTHER SIZE")) {
                Ok(())
            } else {
                Err(screen.join("\n"))
            }
        },
    );

    drop((wide, narrow));
    let reopened = Window::open_sized(&owned.host, &dir, &[], 100, 30);
    eventually(
        "reopening on the same computer fits the new window size at once",
        || {
            let sized = terminal_size()?;
            (sized != wide_size
                && sized != narrow_size
                && Some(sized) == drawn_inside(&reopened.screen()))
            .then_some(())
        },
    );
    assert!(
        !reopened.shows("OTHER SIZE"),
        "{}",
        reopened.screen().join("\n")
    );
}

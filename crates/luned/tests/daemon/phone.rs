use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};

use lune_phone::{
    At, Chat, Core, Explained, Found, Framed, Grid, GridScroll, Harness, Held, HoldEnd, HoldResize,
    HoldStart, KeyName, Landed, Listed, Marked, Model, NonZeroDuration, Observer, Reached,
    Refusals, Step, Telling, TerminalSize, TerminalView, Unanswered, View, Visits, Watched,
    Worktree, gathered, waits,
};
use lune_waits::{OUTLASTING, PATIENCE, Patience, eventually, never, shell};
use luned::program;

use crate::host::{Host, folder_in, script, start};
use crate::own::Owned;
use crate::projects::project;
use crate::remote::{FakeSsh, claude_that_takes_turns, hosts, reached, told};
use crate::worktree::{cloned_as_wt, git};

#[derive(Debug)]
enum Heard {
    Changed(Arc<Telling>),
    Lost(String),
}

struct Told(Mutex<mpsc::Sender<Heard>>);

impl Observer for Told {
    fn changed(&self, telling: Arc<Telling>) {
        let _ = self.0.lock().unwrap().send(Heard::Changed(telling));
    }

    fn lost(&self, why: Explained) {
        let _ = self
            .0
            .lock()
            .unwrap()
            .send(Heard::Lost(why.diagnostic().to_owned()));
    }
}

struct Phone {
    name: String,
    core: Arc<Core>,
    heard: mpsc::Receiver<Heard>,
    runtime: tokio::runtime::Runtime,
}

const HERE: &str = "here";

const TEST_PATIENCE: NonZeroDuration = NonZeroDuration::new(PATIENCE).unwrap();
const TEST_OUTLASTING: NonZeroDuration = NonZeroDuration::new(OUTLASTING).unwrap();

impl Phone {
    fn of(host: &Host) -> Phone {
        Phone::named(HERE, host)
    }

    fn named(name: &str, host: &Host) -> Phone {
        let folder = folder_in(host.runtime.path()).expect("no daemon has made its folder");
        Phone::watching(
            name,
            Core::over_socket(name, folder.socket(), TEST_PATIENCE, waits::again).unwrap(),
        )
    }

    fn backing_off(host: &Host) -> Phone {
        let folder = folder_in(host.runtime.path()).expect("no daemon has made its folder");
        Phone::watching(
            HERE,
            Core::over_socket(HERE, folder.socket(), TEST_PATIENCE, |_, _| TEST_OUTLASTING)
                .unwrap(),
        )
    }

    fn watching(name: &str, core: Arc<Core>) -> Phone {
        let (tell, heard) = mpsc::channel();
        core.watch(Arc::new(Told(Mutex::new(tell))));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Phone {
            name: name.to_owned(),
            core,
            heard,
            runtime,
        }
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    fn loses(&self, what: &str) -> String {
        let patience = Patience::begun();
        loop {
            if let Heard::Lost(why) = patience.heard(what, &self.heard) {
                return why;
            }
        }
    }

    fn heard(&self, telling: &Arc<Telling>) -> Watched {
        Watched {
            luned: self.name.clone(),
            reached: Reached::Reached,
            known: None,
            telling: Some(Arc::clone(telling)),
        }
    }

    fn lost(&self, known: Option<u64>) -> Watched {
        Watched {
            luned: self.name.clone(),
            reached: Reached::Unreached {
                why: Explained::plain("luned is out of reach"),
                since: None,
            },
            known,
            telling: None,
        }
    }

    fn tells(&self, what: &str, wanted: impl Fn(&Model) -> bool) -> Arc<Telling> {
        let patience = Patience::begun();
        loop {
            match patience.heard(what, &self.heard) {
                Heard::Changed(telling)
                    if wanted(&gathered(&[self.heard(&telling)], &Visits::default())) =>
                {
                    return telling;
                }
                Heard::Changed(_) | Heard::Lost(_) => {}
            }
        }
    }

    fn sees(&self, what: &str, wanted: impl Fn(&Model) -> bool) -> Model {
        gathered(&[self.heard(&self.tells(what, wanted))], &Visits::default())
    }

    fn steps(&self, asking: &lune_phone::Asking) -> Result<Vec<Step>, Unanswered> {
        let patience = Patience::begun();
        let mut steps = Vec::new();
        while let Some(step) = self.block_on(patience.awaited("the next step", asking.next()))? {
            steps.push(step);
        }
        Ok(steps)
    }
}

fn projects_here(model: &Model) -> &[lune_phone::Project] {
    let here = &model.machines[0];
    assert_eq!(here.at, At::luned(HERE));
    match &here.held {
        Held::Kept { projects } => projects,
        held => panic!("this machine keeps its projects: {held:?}"),
    }
}

fn worktree_of(model: &Model, worktree: u64) -> Option<&Worktree> {
    projects_here(model)
        .iter()
        .flat_map(|it| it.holds.worktrees())
        .find(|it| it.id == worktree)
}

fn started_view(model: &Model, worktree: u64) -> Option<View> {
    let view = worktree_of(model, worktree)?.views.first()?;
    matches!(view.found, Found::Key { .. }).then(|| view.clone())
}

fn texts(grid: &Grid) -> Vec<String> {
    let line = |row: &lune_phone::Row| {
        let mut line = String::new();
        for run in &row.runs {
            let at = usize::from(run.column);
            let drawn = line.chars().count();
            line.extend(std::iter::repeat_n(' ', at.saturating_sub(drawn)));
            line.push_str(&run.text);
        }
        line.trim_end().to_owned()
    };
    grid.rows.iter().map(line).collect()
}

struct ShownView {
    view: Arc<TerminalView>,
    grid: Option<Grid>,
}

impl ShownView {
    fn new(view: Arc<TerminalView>) -> ShownView {
        ShownView { view, grid: None }
    }

    fn apply(&mut self, framed: Framed) -> Result<&Grid, Framed> {
        match framed {
            Framed::Shown { grid } => Ok(self.grid.insert(grid)),
            Framed::Changed { delta } => {
                let grid = self
                    .grid
                    .as_mut()
                    .expect("a delta arrives after a shown grid");
                assert!(
                    delta.scrolled_back <= delta.scrollback,
                    "delta scrolled_back exceeds scrollback: {delta:?}"
                );
                if let Some(cursor) = delta.cursor {
                    assert!(
                        usize::from(cursor.row) < grid.rows.len(),
                        "delta cursor row out of bounds: {cursor:?}"
                    );
                    assert!(
                        cursor.column < grid.width,
                        "delta cursor column out of bounds: {cursor:?}"
                    );
                }
                let revealed = match delta.scroll {
                    None => 0..0,
                    Some(GridScroll::Up { rows }) => {
                        let shift = usize::from(rows);
                        assert!(
                            shift > 0 && shift < grid.rows.len(),
                            "delta scroll out of bounds: {delta:?}"
                        );
                        for index in 0..(grid.rows.len() - shift) {
                            grid.rows[index] = grid.rows[index + shift].clone();
                        }
                        (grid.rows.len() - shift)..grid.rows.len()
                    }
                    Some(GridScroll::Down { rows }) => {
                        let shift = usize::from(rows);
                        assert!(
                            shift > 0 && shift < grid.rows.len(),
                            "delta scroll out of bounds: {delta:?}"
                        );
                        for index in (shift..grid.rows.len()).rev() {
                            grid.rows[index] = grid.rows[index - shift].clone();
                        }
                        0..shift
                    }
                };
                let mut seen_revealed = vec![false; revealed.len()];
                let mut covered_revealed = 0;
                for changed in delta.rows {
                    let index = usize::from(changed.index);
                    assert!(
                        index < grid.rows.len(),
                        "delta row index {index} out of bounds for {} rows",
                        grid.rows.len()
                    );
                    if revealed.contains(&index) {
                        let offset = index - revealed.start;
                        assert!(
                            !seen_revealed[offset],
                            "delta updates revealed row {index} twice"
                        );
                        seen_revealed[offset] = true;
                        covered_revealed += 1;
                    }
                    grid.rows[index] = changed.row;
                }
                assert_eq!(
                    covered_revealed,
                    revealed.len(),
                    "delta missing revealed rows: {revealed:?}"
                );
                grid.cursor = delta.cursor;
                grid.scrolled_back = delta.scrolled_back;
                grid.scrollback = delta.scrollback;
                Ok(grid)
            }
            Framed::Pending { .. } => Err(framed),
            ended @ (Framed::Closed | Framed::Lost { .. } | Framed::Refused { .. }) => Err(ended),
        }
    }
}

fn shows(phone: &Phone, view: &mut ShownView, what: &str, shown: impl Fn(&Grid) -> bool) -> Grid {
    found(phone, view, what, |grid| shown(grid).then(|| grid.clone()))
}

fn found<T>(
    phone: &Phone,
    view: &mut ShownView,
    what: &str,
    find: impl Fn(&Grid) -> Option<T>,
) -> T {
    let patience = Patience::begun();
    loop {
        let waited = format!("{what}, not only {:?}", view.grid.as_ref().map(texts));
        let framed = phone.block_on(patience.awaited(waited, view.view.next()));
        if matches!(framed, Framed::Pending { .. }) {
            continue;
        }
        match view.apply(framed) {
            Ok(grid) => {
                if let Some(found) = find(grid) {
                    return found;
                }
            }
            Err(ended) => panic!("the terminal is not shown: {ended:?}"),
        }
    }
}

fn screen_of(grid: &Grid) -> shell::Screen {
    let cursor = grid.cursor.as_ref().map(|cursor| shell::Cursor {
        row: usize::from(cursor.row),
        column: usize::from(cursor.column),
    });
    shell::Screen::new(texts(grid), cursor)
        .unwrap_or_else(|why| panic!("the terminal's screen is broken: {why}"))
}

fn prompted(phone: &Phone, view: &mut ShownView) -> (Grid, shell::Prompted) {
    found(phone, view, "the shell's prompt", |grid| {
        shell::prompted(&screen_of(grid)).map(|it| (grid.clone(), it))
    })
}

fn said(phone: &Phone, view: &mut ShownView, typed: &shell::Typed) -> Vec<String> {
    let what = format!("what {:?} says, then the shell's next prompt", typed.line());
    found(phone, view, &what, |grid| {
        typed.said(&screen_of(grid)).map(<[String]>::to_vec)
    })
}

fn ends(phone: &Phone, view: &TerminalView, what: &str) -> Framed {
    let patience = Patience::begun();
    loop {
        match phone.block_on(patience.awaited(what, view.next())) {
            Framed::Shown { .. } | Framed::Changed { .. } | Framed::Pending { .. } => {}
            ended @ (Framed::Closed | Framed::Lost { .. } | Framed::Refused { .. }) => {
                return ended;
            }
        }
    }
}

fn names(model: &Model) -> Vec<&str> {
    projects_here(model)
        .iter()
        .map(|it| it.tag.name.as_str())
        .collect()
}

fn refused<T: std::fmt::Debug>(answered: Result<T, Unanswered>) -> String {
    match answered {
        Err(Unanswered::Refused { why }) => why.summary,
        answered => panic!("luned refuses it: {answered:?}"),
    }
}

#[test]
fn the_phone_hears_this_machine_s_projects_and_reconnects_when_luned_returns() {
    let host = Host::new();
    let daemon = start(host.vars()).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    for dir in ["a", "b"] {
        fs::create_dir(scratch.join(dir)).unwrap();
    }
    project(&host, &scratch.join("a"), Some("alpha"));
    project(&host, &scratch.join("b"), Some("beta"));
    let phone = Phone::of(&host);
    phone.sees("both projects, in the order made", |model| {
        names(model) == ["alpha", "beta"]
    });

    drop(daemon);
    phone.loses("luned ended");
    host.until_the_folder_is_let_go();
    let _again = start(host.vars()).unwrap();
    phone.sees("the projects, once luned is back", |model| {
        names(model) == ["alpha", "beta"]
    });
}

#[test]
fn the_phone_closes_a_clone_s_view_and_worktree() {
    let owned = Owned::new();
    let (made, main, two) = crate::layouts::two_in_a_clone(&owned, "clone");
    let phone = Phone::of(&owned.host);
    let model = phone.sees("both worktrees' views run", |model| {
        started_view(model, main).is_some() && started_view(model, two).is_some()
    });
    let order = |model: &Model| -> Vec<u64> {
        let project = projects_here(model).iter().find(|it| it.tag.id == made);
        project.map_or_default(|it| it.holds.worktrees().iter().map(|it| it.id).collect())
    };
    assert_eq!(order(&model), [main, two]);
    let (view, last) = (
        started_view(&model, main).unwrap(),
        started_view(&model, two).unwrap(),
    );

    let Found::Key { key } = last.found else {
        panic!("the last view has its terminal: {last:?}");
    };
    phone.block_on(phone.core.close_view(None, key)).unwrap();
    phone.sees("the last view closed takes its worktree", |model| {
        order(model) == [main]
    });
    let stale = refused(phone.block_on(phone.core.close_worktree(None, main, Vec::new())));
    assert!(stale.contains("changed since"), "{stale}");
    phone
        .block_on(phone.core.close_worktree(None, main, vec![view.id]))
        .unwrap();
    phone.sees("the worktree closed", |model| order(model).is_empty());
}

#[test]
fn the_phone_shows_a_terminal_types_into_it_scrolls_back_lets_it_go_and_hears_it_close() {
    let owned = Owned::new();
    let worktree = crate::layouts::worktree_in_home(&owned);
    let mut shown = crate::layouts::Shown::new(&owned, worktree, 80, 24);
    shown.open_running(&shell::AT_A_PROMPT);
    shown.open_running(&["sleep", "600"]);
    let phone = Phone::of(&owned.host);
    let keyed = |model: &Model| {
        let views = worktree_of(model, worktree).map_or(&[][..], |it| it.views.as_slice());
        views
            .iter()
            .filter(|view| matches!(view.found, Found::Key { .. }))
            .count()
    };
    let model = phone.sees("both views run", |model| keyed(model) == 2);
    let Some(View {
        found: Found::Key { key: shell },
        ..
    }) = started_view(&model, worktree)
    else {
        panic!("the shell's view has its terminal");
    };
    let mut shown = ShownView::new(phone.core.terminal(None, &shell));
    let (first, at_the_prompt) = prompted(&phone, &mut shown);
    assert_eq!(first.scrolled_back, 0);

    shown.view.typed("echo wr''ong", false).unwrap();
    shown.view.typed("u", true).unwrap();
    let right = at_the_prompt.typed("echo right-$((40 + 2))");
    shown.view.pasted(right.line()).unwrap();
    shown.view.pressed(KeyName::Enter, false).unwrap();
    assert_eq!(
        said(&phone, &mut shown, &right),
        ["right-42"],
        "ctrl-u let the first line go"
    );

    shown.view.typed("seq 1 200", false).unwrap();
    shown.view.pressed(KeyName::Enter, false).unwrap();
    shows(
        &phone,
        &mut shown,
        "the shell counts to 200, then prompts",
        |grid| {
            let screen = screen_of(grid);
            let above = screen.cursor().and_then(|cursor| cursor.row.checked_sub(1));
            shell::prompted(&screen).is_some()
                && above.map(|row| screen.rows()[row].as_str()) == Some("200")
        },
    );
    shown.view.scroll(5).unwrap();
    let back = shows(&phone, &mut shown, "the screen five rows back", |grid| {
        grid.scrolled_back == 5
    });
    assert!(back.scrollback >= 5, "{back:?}");
    shown.view.pressed(KeyName::Left, false).unwrap();
    shows(
        &phone,
        &mut shown,
        "a key brings the screen back to now",
        |grid| grid.scrolled_back == 0,
    );

    let mut again = ShownView::new(phone.core.terminal(None, &shell));
    shows(
        &phone,
        &mut again,
        "the terminal's screen shown twice",
        |_| true,
    );
    again.view.close();
    assert!(matches!(
        phone.block_on(again.view.next()),
        Framed::Lost { .. }
    ));
    let gone = again.view.typed("x", false);
    assert!(matches!(gone, Err(Unanswered::Refused { .. })), "{gone:?}");

    phone
        .block_on(phone.core.close_view(None, shell.clone()))
        .unwrap();
    assert_eq!(
        ends(&phone, &shown.view, "the shown terminal closes"),
        Framed::Closed
    );
    let closed = shown.view.typed("x", false);
    assert!(
        matches!(closed, Err(Unanswered::Refused { .. })),
        "{closed:?}"
    );
    phone.sees("the shell's view gone", |model| keyed(model) == 1);
    let unmade = phone.core.terminal(None, &shell);
    let refused = phone.block_on(Patience::begun().awaited("luned refuses it", unmade.next()));
    assert!(
        matches!(refused, Framed::Refused { .. }),
        "a closed terminal is no one's to show: {refused:?}"
    );
}

#[test]
fn a_new_agent_starts_alone_in_its_branch_s_worktree_on_the_words_the_phone_gave() {
    let owned = Owned::new();
    let host = &owned.host;
    let asked = host.home.path().join("claude-asked");
    let claude = format!(
        "printf '%s\\n' \"$@\" > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        asked.display()
    );
    script(&host.bin().join("claude"), &claude);
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let clone = scratch.join("lune");
    cloned_as_wt(&scratch, &scratch.join("up"), &clone);
    git(
        &clone.join(".bare"),
        &["update-ref", "refs/remotes/origin/main", "main"],
    );
    let lune = project(host, &clone, None);
    let phone = Phone::of(host);

    let words = "Make the button blue\nand say so".to_owned();
    let landed = phone.core.new_agent(
        None,
        lune,
        "feat".to_owned(),
        Harness::ClaudeCode,
        words.clone(),
        None,
    );
    let Landed::Started { worktree } = phone.block_on(landed).unwrap() else {
        panic!("a branch with no worktree gets one made");
    };
    let told = eventually("claude starts in the worktree", || {
        fs::read_to_string(&asked).ok()
    });
    assert_eq!(told, format!("--\n{words}\n"));
    let model = phone.sees("the agent's view runs", |model| {
        started_view(model, worktree).is_some()
    });
    let feat = worktree_of(&model, worktree).unwrap();
    assert_eq!(
        (feat.folder.as_str(), feat.views.len()),
        (clone.join("feat").to_str().unwrap(), 1)
    );

    fs::remove_file(&asked).unwrap();
    let again = phone.core.new_agent(
        None,
        lune,
        "feat".to_owned(),
        Harness::ClaudeCode,
        "Again".to_owned(),
        None,
    );
    assert_eq!(phone.block_on(again).unwrap(), Landed::Found { worktree });
    let blank = phone.core.new_agent(
        None,
        lune,
        "other".to_owned(),
        Harness::ClaudeCode,
        "  ".to_owned(),
        None,
    );
    let blank = refused(phone.block_on(blank));
    assert!(blank.contains("no words"), "{blank}");
    assert!(
        !clone.join("other").exists(),
        "words refused make no worktree"
    );
    assert!(!asked.exists(), "a worktree found starts no second agent");
    for (harness, program) in [
        (Harness::Codex, "codex"),
        (Harness::Antigravity, "agy"),
        (Harness::Pi, "pi"),
    ] {
        let log = host.home.path().join(format!("{program}-asked"));
        let launch = format!(
            "printf '%s\\n' \"$@\" > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
            log.display()
        );
        script(&host.bin().join(program), &launch);
        let request =
            phone
                .core
                .new_agent(None, lune, program.to_owned(), harness, words.clone(), None);
        assert!(matches!(
            phone.block_on(request).unwrap(),
            Landed::Started { .. }
        ));
        let args = eventually("the selected agent starts", || {
            fs::read_to_string(&log).ok()
        });
        assert!(args.contains(&words), "{program}: {args}");
        assert!(!asked.exists(), "{program} must not start Claude");
    }

    let config = host.home.path().join(".config/lune");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "[agents.defaults.claude]\npermission_mode = \"full-access\"\n",
    )
    .unwrap();
    for (branch, mode, flags) in [
        ("unsaid", None, "--dangerously-skip-permissions\n"),
        (
            "supervised",
            Some(lune_phone::PermissionMode::Supervised),
            "--permission-mode\ndefault\n",
        ),
    ] {
        let options = lune_phone::LaunchOptions {
            permission_mode: mode,
            ..lune_phone::LaunchOptions::default()
        };
        let request = phone.core.new_agent(
            None,
            lune,
            branch.to_owned(),
            Harness::ClaudeCode,
            words.clone(),
            Some(options),
        );
        assert!(matches!(
            phone.block_on(request).unwrap(),
            Landed::Started { .. }
        ));
        let told = eventually("claude starts as asked", || fs::read_to_string(&asked).ok());
        assert_eq!(told, format!("{flags}--\n{words}\n"), "{branch}");
        fs::remove_file(&asked).unwrap();
    }
}

fn kept(held: &Held) -> Vec<&str> {
    match held {
        Held::Kept { projects } => projects.iter().map(|it| it.tag.name.as_str()).collect(),
        Held::Unkept { .. } | Held::Untold => Vec::new(),
    }
}

fn held(model: &Model) -> Vec<(&str, &At, Vec<&str>)> {
    model
        .machines
        .iter()
        .map(|it| (it.name.as_str(), &it.at, kept(&it.held)))
        .collect()
}

#[test]
fn the_phone_completes_only_the_need_on_the_selected_machine() {
    let here = Host::new();
    let far = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    let _far = start(far.vars()).unwrap();
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |_| true);
    for host in [&here, &far] {
        let output = program::output(
            host.vars()
                .command(&crate::host::LUNE)
                .current_dir("/")
                .args(["needs", "login required", "--do", "sign in"]),
        )
        .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let phone = Phone::of(&here);
    let both = phone.sees("both machines need a login", |model| model.needs.len() == 2);
    assert!(both.needs.iter().all(|need| need.id == 1));
    let remote = both
        .machines
        .iter()
        .find(|machine| machine.name == "far")
        .unwrap();
    assert_eq!(remote.at.on.as_deref(), Some("far"));
    phone
        .block_on(phone.core.need_done(remote.at.on.clone(), 1))
        .unwrap();
    let remaining = phone.sees("only the local need remains", |model| {
        model.needs.len() == 1
    });
    assert_eq!(remaining.needs[0].machine, HERE);
    assert!(matches!(
        phone.block_on(phone.core.need_done(remote.at.on.clone(), 1)),
        Err(Unanswered::Refused { .. })
    ));
    assert_eq!(here.host().needs.len(), 1);
    assert_eq!(far.host().needs, Vec::new());
    phone.block_on(phone.core.need_done(None, 1)).unwrap();
    phone.sees("the phone sees both needs cleared", |model| {
        model.needs.is_empty()
    });
    assert_eq!(here.host().needs, Vec::new());
}

#[test]
fn the_phone_watches_two_luneds_and_shows_each_machine_once_by_the_way_that_reaches_it() {
    let here = Host::new();
    let far = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    let _far = start(far.vars()).unwrap();
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |_| true);
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    for dir in ["a", "b"] {
        fs::create_dir(scratch.join(dir)).unwrap();
    }
    project(&here, &scratch.join("a"), Some("alpha"));
    let beta = project(&far, &scratch.join("b"), Some("beta"));
    let on_here = Phone::named("here", &here);
    let on_far = Phone::named("far", &far);
    let bridged = At {
        via: "here".to_owned(),
        on: Some("far".to_owned()),
    };
    let from_here = on_here.tells("its project, and far's through the bridge", |model| {
        held(model)
            == [
                ("here", &At::luned("here"), vec!["alpha"]),
                ("far", &bridged, vec!["beta"]),
            ]
    });
    let from_far = on_far.tells("far's own project", |model| {
        held(model) == [("far", &At::luned("far"), vec!["beta"])]
    });
    assert!(from_here.id().is_some(), "a luned tells an id of its own");
    assert_ne!(from_here.id(), from_far.id(), "and each luned its own");

    let both = gathered(
        &[on_here.heard(&from_here), on_far.heard(&from_far)],
        &Visits::default(),
    );
    assert_eq!(
        held(&both),
        [
            ("here", &At::luned("here"), vec!["alpha"]),
            ("far", &At::luned("far"), vec!["beta"]),
        ]
    );

    let through = gathered(
        &[on_here.heard(&from_here), on_far.lost(None)],
        &Visits::default(),
    );
    assert_eq!(
        held(&through),
        [
            ("here", &At::luned("here"), vec!["alpha"]),
            ("far", &bridged, vec!["beta"]),
        ]
    );

    let on_elsewhere = Phone::named("elsewhere", &far);
    let from_elsewhere = on_elsewhere.tells("far's project under another name", |model| {
        held(model) == [("elsewhere", &At::luned("elsewhere"), vec!["beta"])]
    });
    assert_eq!(from_elsewhere.id(), from_far.id());
    let by_id = gathered(
        &[
            on_here.heard(&from_here),
            on_elsewhere.heard(&from_elsewhere),
        ],
        &Visits::default(),
    );
    assert_eq!(
        held(&by_id),
        [
            ("here", &At::luned("here"), vec!["alpha"]),
            ("elsewhere", &At::luned("elsewhere"), vec!["beta"]),
        ],
        "the machine bridged to as far is the one watched as elsewhere, by the id both tell"
    );
    let by_id_through = gathered(
        &[
            on_here.heard(&from_here),
            on_elsewhere.lost(from_elsewhere.id()),
        ],
        &Visits::default(),
    );
    assert_eq!(
        held(&by_id_through),
        [
            ("here", &At::luned("here"), vec!["alpha"]),
            ("elsewhere", &bridged, vec!["beta"]),
        ]
    );

    let route = &through.machines[1].at;
    let listed = on_here.core.work(route.on.clone(), beta);
    assert_eq!(on_here.block_on(listed).unwrap(), Listed::Unhosted);
}

#[test]
fn the_phone_asks_in_turns_and_tackles_what_it_marked() {
    let host = Host::new();
    claude_that_takes_turns(&host);
    let _daemon = start(host.vars()).unwrap();
    let dir = fs::canonicalize(host.home.path()).unwrap().join("w");
    fs::create_dir(&dir).unwrap();
    let phone = Phone::of(&host);
    let on = |told: &[String], key: &str| -> String {
        let line = told
            .iter()
            .find_map(|line| line.strip_prefix(&format!("{key}=")));
        line.unwrap_or_else(|| panic!("claude was told its {key}: {told:?}"))
            .to_owned()
    };

    let cwd = || Some(dir.to_str().unwrap().to_owned());
    let talk = phone.core.clone().converse(None, cwd());
    assert!(!talk.resumes());
    let first = talk.clone().ask("which agents run".to_owned()).unwrap();
    phone
        .block_on(Patience::begun().awaited("luned takes the words", first.arrived()))
        .unwrap();
    let ran = Step::Ran {
        id: "toolu_1".to_owned(),
        command: "lune agents".to_owned(),
    };
    let said = Step::Said {
        text: "No agent runs.".to_owned(),
    };
    assert_eq!(phone.steps(&first).unwrap(), [ran.clone(), said.clone()]);
    assert!(
        talk.resumes(),
        "the session luned named is the conversation's"
    );
    let (told_first, words) = told(&host);
    assert_eq!(
        (on(&told_first, "cwd"), on(&told_first, "before")),
        (dir.display().to_string(), "unset".to_owned())
    );
    assert_eq!(words, "which agents run");

    let again = talk.clone().ask("yes".to_owned()).unwrap();
    assert_eq!(phone.steps(&again).unwrap(), [ran.clone(), said]);
    let (told_again, _) = told(&host);
    assert_eq!(
        (on(&told_again, "resumed"), on(&told_again, "cwd")),
        ("7c22".to_owned(), dir.display().to_string())
    );
    assert_eq!(
        on(&told_again, "before"),
        on(&told_first, "turn"),
        "the turn before is the session's last"
    );
    assert_ne!(on(&told_again, "turn"), on(&told_first, "turn"));

    let unread = talk.clone().ask("and then".to_owned()).unwrap();
    let heard = phone.block_on(Patience::begun().awaited("the first step", unread.next()));
    assert_eq!(heard.unwrap(), Some(ran));
    let twice = talk.clone().ask("and then".to_owned());
    assert!(
        matches!(twice, Err(Unanswered::Refused { .. })),
        "a conversation takes one turn at a time"
    );
    drop(unread);
    let after = talk.clone().ask("yes".to_owned()).unwrap();
    phone.steps(&after).unwrap();
    let (told_after, _) = told(&host);
    let unread = "a turn left unread is none before, so no answer agrees to its plan";
    assert_eq!(
        (on(&told_after, "resumed"), on(&told_after, "before")),
        ("7c22".to_owned(), "unset".to_owned()),
        "{unread}"
    );

    let these = Marked {
        issues: vec![lune_phone::IssueNumber::of(7).unwrap()],
        pulls: vec![lune_phone::PullNumber::of(12).unwrap()],
    };
    let tackled = phone
        .core
        .clone()
        .converse(None, cwd())
        .tackle(these)
        .unwrap();
    phone.steps(&tackled).unwrap();
    let (told_tackled, words) = told(&host);
    assert_eq!(
        on(&told_tackled, "resumed"),
        "none",
        "a new conversation resumes no session"
    );
    assert!(
        words.ends_with(&format!("\n\n{}", lune_phone::TACKLE)),
        "{words}"
    );
    assert!(
        words.contains("the user marked issue #7, and pull request !12"),
        "{words}"
    );

    let failing = phone
        .core
        .clone()
        .converse(None, None)
        .ask("please-fail".to_owned())
        .unwrap();
    phone
        .block_on(Patience::begun().awaited("luned takes the words", failing.arrived()))
        .unwrap();
    assert_eq!(refused(phone.steps(&failing)), "Not logged in");
    let blank = phone
        .core
        .clone()
        .converse(None, None)
        .ask(" ".to_owned())
        .unwrap();
    assert!(refused(phone.steps(&blank)).contains("nothing asked"));
}

#[test]
fn the_phone_hears_whether_luned_took_its_words_and_sends_them_again_once_luned_is_back() {
    let mut owned = Owned::new();
    claude_that_takes_turns(&owned.host);
    let phone = Phone::of(&owned.host);
    let talk = phone.core.clone().converse(None, None);
    let arrived = |asking: &lune_phone::Asking| {
        phone.block_on(Patience::begun().awaited("luned takes the words or not", asking.arrived()))
    };

    let blank = talk.clone().ask(" ".to_owned()).unwrap();
    assert!(refused(arrived(&blank)).contains("nothing asked"));
    assert_eq!(
        phone.steps(&blank).unwrap(),
        [],
        "a turn luned refused says nothing more"
    );
    assert!(
        arrived(&blank).is_err(),
        "a turn luned refused never arrives"
    );

    owned.stop_daemon();
    phone.loses("luned ended");
    let unreached = talk.clone().ask("which agents run".to_owned()).unwrap();
    let down = arrived(&unreached);
    assert!(
        matches!(down, Err(Unanswered::InDoubt { .. })),
        "down: {down:?}"
    );
    drop(unreached);

    owned.start_daemon();
    let again = talk.clone().ask("which agents run".to_owned()).unwrap();
    arrived(&again).unwrap();
    arrived(&again).unwrap();
    assert_eq!(phone.steps(&again).unwrap().len(), 2);
    assert!(talk.resumes(), "the words sent again began the session");
}

fn claude_that_only_waits(host: &Host) -> PathBuf {
    let ran = host.home.path().join("claude-pid");
    let claude = format!(
        "echo $$ > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        ran.display()
    );
    script(&host.bin().join("claude"), &claude);
    ran
}

fn runs(pid: &str) -> bool {
    program::status(Command::new("kill").args(["-0", pid.trim()]))
        .unwrap()
        .success()
}

#[test]
fn a_turn_the_phone_lets_go_of_stops_its_claude_before_claude_says_anything() {
    let host = Host::new();
    let ran = claude_that_only_waits(&host);
    let _daemon = start(host.vars()).unwrap();
    let phone = Phone::of(&host);

    let asking = phone
        .core
        .clone()
        .converse(None, None)
        .ask("take your time".to_owned())
        .unwrap();
    let pid = eventually("claude starts", || fs::read_to_string(&ran).ok());
    assert!(runs(&pid), "claude {pid} runs");
    drop(asking);
    eventually("claude is stopped", || (!runs(&pid)).then_some(()));
}

#[test]
fn a_turn_the_phone_stops_while_it_waits_for_a_step_ends_at_once_and_lets_the_next_begin() {
    let host = Host::new();
    let ran = claude_that_only_waits(&host);
    let _daemon = start(host.vars()).unwrap();
    let phone = Phone::of(&host);
    let talk = phone.core.clone().converse(None, None);
    let in_doubt = |why: Unanswered| match why {
        Unanswered::InDoubt { why } => why.summary,
        refused @ Unanswered::Refused { .. } => panic!("a stopped turn is in doubt: {refused}"),
    };

    let asking = talk.clone().ask("take your time".to_owned()).unwrap();
    let pid = eventually("claude starts", || fs::read_to_string(&ran).ok());
    let (waited, ()) = phone.block_on(async {
        let waiting = Patience::begun().awaited("the stopped turn", asking.next());
        tokio::join!(biased; waiting, async { asking.stop() })
    });
    assert_eq!(
        in_doubt(waited.unwrap_err()),
        "the phone stopped the turn before the turn ended"
    );
    eventually("claude is stopped", || (!runs(&pid)).then_some(()));
    assert_eq!(
        phone.steps(&asking).unwrap(),
        [],
        "a stopped turn says nothing more"
    );

    let early = talk.clone().ask("never mind".to_owned()).unwrap();
    early.stop();
    let arrived = phone.block_on(Patience::begun().awaited("the stopped words", early.arrived()));
    assert_eq!(
        in_doubt(arrived.unwrap_err()),
        "the phone stopped the turn before luned took the words"
    );
    talk.clone().ask("go on".to_owned()).unwrap();
}

#[test]
fn the_phone_takes_a_code_for_a_refusal_where_luned_s_own_reader_of_that_verb_does() {
    use luned::changes::Unchanged;
    use luned::rebases::Unrebased;
    use tonic::{Code, Status};
    let refused = |code, refusals| {
        let read = Unanswered::of(&Status::new(code, "w"), refusals);
        matches!(read, Unanswered::Refused { .. })
    };
    for code in (0..=16).map(Code::from) {
        let changed = matches!(
            Unchanged::of(&Status::new(code, "w")),
            Unchanged::Refused(_)
        );
        assert_eq!(
            refused(code, Refusals::Changes),
            changed,
            "a change: {code:?}"
        );
        let rebased = matches!(
            Unrebased::of("w".to_owned(), Some(code)),
            Unrebased::Refused(_)
        );
        assert_eq!(
            refused(code, Refusals::Others),
            rebased,
            "a rebase: {code:?}"
        );
    }
}

#[test]
fn the_phone_waits_for_each_verb_as_long_as_luned_may_work_at_it() {
    assert!(
        waits::ANSWER > luned::WATCH,
        "a watch parks for less than the phone waits"
    );
    assert!(waits::CHANGING > luned::projects::CHANGE_MAX);
    assert!(waits::TURN >= luned::asks::TURN);
    assert!(waits::MAKING >= luned::links::WORKTREE_PATIENCE);
    assert!(waits::LISTING >= luned::work::ANSWERED_MAX);
}

#[test]
fn a_call_that_gets_through_wakes_a_backed_off_watch() {
    const DRAIN_MAX: usize = 64;
    let mut owned = Owned::new();
    claude_that_takes_turns(&owned.host);
    let worktree = crate::layouts::worktree_in_home(&owned);
    let mut shown = crate::layouts::Shown::new(&owned, worktree, 80, 24);
    shown.open_running(&["sleep", "600"]);
    let phone = Phone::backing_off(&owned.host);
    let model = phone.sees("the view runs", |model| {
        started_view(model, worktree).is_some()
    });
    let project = projects_here(&model)[0].tag.id;
    let Some(View {
        found: Found::Key { key },
        ..
    }) = started_view(&model, worktree)
    else {
        panic!("the view has its terminal");
    };
    let back = |phone: &Phone| {
        phone.sees(
            "the watch brings the model back without waiting for its next retry",
            |model| started_view(model, worktree).is_some(),
        )
    };

    phone
        .block_on(phone.core.waiting(None, key.clone()))
        .unwrap();
    owned.stop_daemon();
    phone.loses("luned ended");
    let down = phone.block_on(phone.core.waiting(None, key.clone()));
    assert!(
        matches!(down, Err(Unanswered::InDoubt { .. })),
        "down: {down:?}"
    );
    owned.start_daemon();
    never(
        "a healthy call before the loss and a failed call while down do not wake the watch",
        || match phone.heard.try_recv() {
            Ok(heard) => Some(heard),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => panic!("watch ended while backed off"),
        },
    );

    phone
        .block_on(phone.core.waiting(None, key.clone()))
        .unwrap();
    back(&phone);

    owned.stop_daemon();
    phone.loses("luned ended before work");
    owned.start_daemon();
    assert_eq!(
        phone.block_on(phone.core.work(None, project)).unwrap(),
        Listed::Unhosted
    );
    back(&phone);

    owned.stop_daemon();
    phone.loses("luned ended before refusal");
    owned.start_daemon();
    refused(phone.block_on(phone.core.close_worktree(None, worktree, Vec::new())));
    back(&phone);

    owned.stop_daemon();
    phone.loses("luned ended before ask");
    owned.start_daemon();
    let asking = phone
        .core
        .clone()
        .converse(None, None)
        .ask("hi".to_owned())
        .unwrap();
    phone.steps(&asking).unwrap();
    back(&phone);

    owned.stop_daemon();
    phone.loses("luned ended before refused ask");
    owned.start_daemon();
    let blank = phone
        .core
        .clone()
        .converse(None, None)
        .ask(" ".to_owned())
        .unwrap();
    assert!(refused(phone.steps(&blank)).contains("nothing asked"));
    back(&phone);

    owned.stop_daemon();
    phone.loses("luned ended before terminal");
    owned.start_daemon();
    let mut view = ShownView::new(phone.core.terminal(None, &key));
    shows(&phone, &mut view, "the terminal opens", |_| true);
    back(&phone);
    view.view.close();

    phone.core.stop();
    eventually("the stopped watch drops its observer", || {
        for _ in 0..DRAIN_MAX {
            match phone.heard.try_recv() {
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => return Some(()),
            }
        }
        panic!("stopped watch kept sending past {DRAIN_MAX} messages");
    });
    phone.block_on(phone.core.waiting(None, key)).unwrap();
    never("a call while stopped starts no watch", || {
        phone.heard.try_recv().ok()
    });
}

fn mux_size(owned: &Owned, terminal_id: u32) -> Option<(u32, u32)> {
    owned
        .listing()
        .terminals
        .into_iter()
        .find(|terminal| terminal.key.as_ref().is_some_and(|k| k.id == terminal_id))
        .and_then(|terminal| terminal.size)
        .map(|size| (size.columns, size.rows))
}

fn view_mux_id(laid: &luned::api::show_response::Laid, view_id: u64) -> Option<u32> {
    laid.views
        .iter()
        .find(|view| view.id == view_id)
        .and_then(|view| match &view.found {
            Some(luned::api::show_response::view::Found::Key(key)) => Some(key.id),
            _ => None,
        })
}

fn view_phone_size(laid: &luned::api::show_response::Laid, view_id: u64) -> Option<(u32, u32)> {
    laid.views
        .iter()
        .find(|view| view.id == view_id)
        .and_then(|view| view.phone_size.as_ref())
        .map(|size| (size.columns, size.rows))
}

#[test]
fn the_phone_takes_over_one_terminal_s_size_and_the_desktop_takes_it_back() {
    use luned::api::show_request;
    let owned = Owned::new();
    let worktree = crate::layouts::worktree_in_home(&owned);
    let mut shown = crate::layouts::Shown::new(&owned, worktree, 100, 30);
    let first = shown.open_running(&["sleep", "600"]);
    let second = shown.open_running(&["sleep", "600"]);
    shown.ask(show_request::Event::Arrange(
        luned::api::Arrangement::Panes.into(),
    ));
    let phone = Phone::of(&owned.host);
    let model = phone.sees("both views run", |model| {
        worktree_of(model, worktree).is_some_and(|it| {
            it.views.len() == 2
                && it
                    .views
                    .iter()
                    .all(|view| matches!(view.found, Found::Key { .. }))
        })
    });
    let views = &worktree_of(&model, worktree).unwrap().views;
    let key_of = |view_id: u64| match &views.iter().find(|v| v.id == view_id).unwrap().found {
        Found::Key { key } => key.clone(),
        other => panic!("view {view_id} has its terminal: {other:?}"),
    };
    let first_key = key_of(first);
    let initial = shown.until("desktop knows both terminal keys", |laid| {
        view_mux_id(laid, first).is_some() && view_mux_id(laid, second).is_some()
    });
    let first_mux = view_mux_id(&initial, first).unwrap();
    let second_mux = view_mux_id(&initial, second).unwrap();

    eventually("both panes settle to their layout size", || {
        (mux_size(&owned, first_mux) == Some((48, 28))
            && mux_size(&owned, second_mux) == Some((48, 28)))
        .then_some(())
    });

    let size = |columns, rows| TerminalSize::of(columns, rows).unwrap();
    let patience = Patience::begun();
    let hold = phone.core.hold_size(None, &first_key, &size(42, 20));
    assert_eq!(
        phone.block_on(patience.awaited("phone hold confirmed", hold.started())),
        HoldStart::Held
    );
    eventually(
        "first pane resizes to phone size while second stays desktop size",
        || {
            (mux_size(&owned, first_mux) == Some((42, 20))
                && mux_size(&owned, second_mux) == Some((48, 28)))
            .then_some(())
        },
    );
    shown.until("desktop sees phone_size only on the first pane", |laid| {
        view_phone_size(laid, first) == Some((42, 20)) && view_phone_size(laid, second).is_none()
    });

    assert_eq!(hold.resize(&size(36, 18)).unwrap(), HoldResize::Sent);
    eventually("first pane follows phone resize", || {
        (mux_size(&owned, first_mux) == Some((36, 18))).then_some(())
    });
    shown.until("desktop sees updated phone_size", |laid| {
        view_phone_size(laid, first) == Some((36, 18))
    });

    shown.ask(show_request::Event::Size(show_request::Size {
        columns: 120,
        rows: 34,
    }));
    eventually("desktop resize updates only the unheld second pane", || {
        (mux_size(&owned, second_mux) == Some((58, 32))
            && mux_size(&owned, first_mux) == Some((36, 18)))
        .then_some(())
    });

    shown.ask(show_request::Event::TakeBack(first));
    shown.until("desktop clears phone_size after take-back", |laid| {
        view_phone_size(laid, first).is_none()
    });
    assert_eq!(
        phone.block_on(patience.awaited("phone hears desktop take-back", hold.ended())),
        HoldEnd::TakenBack
    );
    eventually(
        "first pane returns to the updated desktop layout size",
        || (mux_size(&owned, first_mux) == Some((58, 32))).then_some(()),
    );

    let hold_again = phone.core.hold_size(None, &first_key, &size(44, 19));
    assert_eq!(
        phone.block_on(patience.awaited("second hold confirmed", hold_again.started())),
        HoldStart::Held
    );
    eventually("first pane takes phone size again", || {
        (mux_size(&owned, first_mux) == Some((44, 19))).then_some(())
    });
    shown.until("desktop shows phone_size again", |laid| {
        view_phone_size(laid, first) == Some((44, 19))
    });
    hold_again.release();
    shown.until("desktop clears phone_size when phone releases", |laid| {
        view_phone_size(laid, first).is_none()
    });
    eventually(
        "first pane returns to desktop size after phone release",
        || (mux_size(&owned, first_mux) == Some((58, 32))).then_some(()),
    );

    let first_phone = phone.core.hold_size(None, &first_key, &size(40, 16));
    assert_eq!(
        phone.block_on(patience.awaited("first phone holds", first_phone.started())),
        HoldStart::Held
    );
    let second_phone = phone.core.hold_size(None, &first_key, &size(50, 22));
    assert_eq!(
        phone.block_on(patience.awaited("first phone taken over by second", first_phone.ended())),
        HoldEnd::TakenBack
    );
    assert_eq!(
        first_phone.resize(&size(41, 17)).unwrap(),
        HoldResize::Ended,
        "a taken-back hold reports Ended for further resizes immediately"
    );
    assert_eq!(
        phone.block_on(patience.awaited("second phone holds", second_phone.started())),
        HoldStart::Held
    );
    eventually("terminal takes second phone's size", || {
        (mux_size(&owned, first_mux) == Some((50, 22))).then_some(())
    });

    shown.ask(show_request::Event::Close(first));
    shown.until("desktop removes closed pane", |laid| {
        laid.views.iter().all(|view| view.id != first)
    });
    assert_eq!(
        phone.block_on(patience.awaited("closing terminal ends the hold", second_phone.ended())),
        HoldEnd::Closed
    );
}

#[test]
fn the_phone_holds_a_terminal_s_size_over_a_bridge_and_restores_it_when_unshown() {
    let far = Owned::new();
    let here = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.host.vars());
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |_| true);

    let worktree = crate::layouts::worktree_in_home(&far);
    let mut far_shown = crate::layouts::Shown::new(&far, worktree, 100, 30);
    let view_id = far_shown.open_running(&["sleep", "600"]);
    let far_initial = far_shown.until("far desktop knows terminal key", |laid| {
        view_mux_id(laid, view_id).is_some()
    });
    let far_mux = view_mux_id(&far_initial, view_id).unwrap();
    eventually("far pane settles to desktop size", || {
        (mux_size(&far, far_mux) == Some((98, 28))).then_some(())
    });
    drop(far_shown);

    let phone = Phone::of(&here);
    let far_key = |model: &Model| {
        let far = model.machines.iter().find(|m| m.name == "far")?;
        let Held::Kept { projects } = &far.held else {
            return None;
        };
        let view = projects
            .iter()
            .flat_map(|p| p.holds.worktrees())
            .find(|w| w.id == worktree)?
            .views
            .iter()
            .find(|v| v.id == view_id)?;
        match &view.found {
            Found::Key { key } => Some((far.at.on.clone(), key.clone())),
            _ => None,
        }
    };
    let model = phone.sees("here bridges far's terminal", |model| {
        far_key(model).is_some()
    });
    let (far_route, bridged_key) = far_key(&model).unwrap();
    assert_eq!(far_route.as_deref(), Some("far"));

    let patience = Patience::begun();
    let bridged_size = TerminalSize::of(40, 18).unwrap();
    let hold = phone.core.hold_size(far_route, &bridged_key, &bridged_size);
    assert_eq!(
        phone.block_on(patience.awaited("bridged hold confirmed", hold.started())),
        HoldStart::Held
    );
    eventually(
        "far terminal resizes over bridge even with no desktop Show",
        || (mux_size(&far, far_mux) == Some((40, 18))).then_some(()),
    );

    hold.release();
    eventually(
        "far terminal restores its previous desktop size after release",
        || (mux_size(&far, far_mux) == Some((98, 28))).then_some(()),
    );
}

#[test]
fn phone_hold_goes_before_owner_and_restores_to_the_size_the_layout_has_then() {
    use luned::api::show_request;
    let owned = Owned::new();
    let worktree = crate::layouts::worktree_in_home(&owned);
    let mut first = crate::layouts::Shown::new(&owned, worktree, 100, 30);
    let view_id = first.open_running(&["sleep", "600"]);
    let initial = first.until("desktop knows terminal key", |laid| {
        view_mux_id(laid, view_id).is_some()
    });
    let mux_id = view_mux_id(&initial, view_id).unwrap();
    eventually("terminal settles to first owner", || {
        (mux_size(&owned, mux_id) == Some((98, 28))).then_some(())
    });

    let mut second = crate::layouts::Shown::new(&owned, worktree, 70, 22);
    second.until("second sees first owner size", |laid| {
        laid.size
            == Some(show_request::Size {
                columns: 100,
                rows: 30,
            })
    });

    let phone = Phone::of(&owned.host);
    let model = phone.sees("phone sees live terminal", |model| {
        worktree_of(model, worktree).is_some_and(|it| {
            it.views
                .iter()
                .any(|v| v.id == view_id && matches!(v.found, Found::Key { .. }))
        })
    });
    let key = match &worktree_of(&model, worktree)
        .unwrap()
        .views
        .iter()
        .find(|v| v.id == view_id)
        .unwrap()
        .found
    {
        Found::Key { key } => key.clone(),
        other => panic!("expected live terminal key, got {other:?}"),
    };

    let patience = Patience::begun();
    let phone_size = TerminalSize::of(40, 18).unwrap();
    let hold = phone.core.hold_size(None, &key, &phone_size);
    assert_eq!(
        phone.block_on(patience.awaited("phone hold starts", hold.started())),
        HoldStart::Held
    );
    eventually("phone hold overrides desktop owner size", || {
        (mux_size(&owned, mux_id) == Some((40, 18))).then_some(())
    });

    second.ask(show_request::Event::TakeSize(()));
    second.until(
        "second takes layout ownership while phone holds terminal",
        |laid| {
            laid.size
                == Some(show_request::Size {
                    columns: 70,
                    rows: 22,
                })
                && laid.owns_size == Some(true)
        },
    );
    assert_eq!(
        mux_size(&owned, mux_id),
        Some((40, 18)),
        "phone hold stays ahead of the new owner"
    );

    drop((first, second));
    hold.release();
    eventually(
        "releasing phone hold restores to the layout's current owner size even after owner left",
        || (mux_size(&owned, mux_id) == Some((68, 20))).then_some(()),
    );
}

#[test]
fn phone_chat_keeps_each_agent_and_its_session_across_the_bridge() {
    let here = Host::new();
    let far = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    let cases = [
        (
            Harness::ClaudeCode,
            "claude",
            "--resume",
            "aa11",
            r#"{"type":"system","subtype":"init","session_id":"aa11"}
{"type":"result","subtype":"success","is_error":false,"result":"claude"}"#,
        ),
        (
            Harness::Antigravity,
            "agy",
            "--conversation",
            "bb22",
            r#"{"event":"init","conversation_id":"bb22"}
{"event":"result","result":{"conversation_id":"bb22","status":"SUCCESS","response":"agy"}}"#,
        ),
        (
            Harness::Codex,
            "codex",
            "resume",
            "cc33",
            r#"{"type":"thread.started","thread_id":"cc33"}
{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"codex"}}
{"type":"turn.completed"}"#,
        ),
        (
            Harness::Pi,
            "pi",
            "--session",
            "dd44",
            r#"{"type":"session","version":3,"id":"dd44"}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"pi"}],"stopReason":"stop"}}
{"type":"agent_settled","aborted":false}"#,
        ),
    ];
    for (_, program, _, _, output) in cases {
        let body = format!(
            r#"cat > "$HOME/words"
printf '%s\n' "$@" > "$HOME/told"
echo '{output}'
"#
        );
        script(&far.bin().join(program), &body);
    }
    let _far = start(far.vars()).unwrap();
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |_| true);
    let phone = Phone::of(&here);
    let direct = Phone::of(&far);
    for (harness, program, resume, id, _) in cases {
        let chat = Chat::new(harness);
        for (message, follows, route, on) in [
            ("hello", false, &phone, Some("far".to_owned())),
            ("continue", true, &phone, Some("far".to_owned())),
            ("direct", true, &direct, None),
        ] {
            assert_eq!(chat.resumes(), follows);
            let turn = chat
                .ask(route.core.clone(), on, message.to_owned())
                .unwrap();
            assert!(
                chat.ask(direct.core.clone(), None, "overlap".to_owned())
                    .is_err()
            );
            assert_eq!(
                route.steps(&turn).unwrap(),
                [Step::Said {
                    text: program.to_owned()
                }]
            );
            let (args, words) = told(&far);
            assert!(words.contains(message), "{program}: {words}");
            assert!(!args.iter().any(|s| s == "--model"), "{args:?}");
            match harness {
                Harness::ClaudeCode => {
                    assert!(args.iter().any(|s| s == "--disable-slash-commands"));
                    assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
                }
                Harness::Pi => assert!(args.iter().any(|s| s == "--no-tools")),
                Harness::Antigravity => {
                    assert!(args.iter().any(|s| s == luned::headless::AGY_STRICT));
                }
                Harness::Codex => assert!(
                    args.windows(2)
                        .any(|pair| pair == ["--sandbox", "read-only"])
                ),
            }
            assert_eq!(
                args.windows(2).any(|pair| pair == [resume, id]),
                follows,
                "{args:?}"
            );
        }
    }
}

#[test]
fn chat_does_not_fall_back_or_switch_sessions_on_a_bad_reply() {
    let host = Host::new();
    let claude = host.home.path().join("started-claude");
    script(
        &host.bin().join("claude"),
        r#"touch "$HOME/started-claude""#,
    );
    let codex = host.bin().join("codex");
    script(
        &codex,
        r"echo 'codex unavailable' >&2
exit 1",
    );
    let _daemon = start(host.vars()).unwrap();
    let phone = Phone::of(&host);
    let chat = Chat::new(Harness::Codex);
    let ask = || {
        let turn = chat
            .ask(phone.core.clone(), None, "hello".to_owned())
            .unwrap();
        phone.steps(&turn)
    };
    assert!(refused(ask()).contains("codex unavailable"));
    assert!(!chat.resumes());
    assert!(!claude.exists());

    let reply = r#"{"type":"item.completed","item":{"type":"agent_message","text":"answer"}}
{"type":"turn.completed"}"#;
    script(&codex, &format!("echo '{reply}'"));
    assert!(ask().unwrap_err().why().contains("session"));
    assert!(!chat.resumes());
    let identify = |id: &str| {
        script(
            &codex,
            &format!(
                r#"printf '%s\n' "$@" > "$HOME/told"
cat > "$HOME/words"
echo '{{"type":"thread.started","thread_id":"{id}"}}
{reply}'"#
            ),
        );
    };
    identify("1234");
    assert!(ask().is_ok());
    assert!(chat.resumes());
    identify("5678");
    assert!(ask().unwrap_err().why().contains("changed chat sessions"));
    let fresh = Chat::new(Harness::Codex);
    let turn = fresh
        .ask(phone.core.clone(), None, "new".to_owned())
        .unwrap();
    assert!(
        phone.steps(&turn).is_ok(),
        "a rejected session was not recorded"
    );
    assert!(fresh.resumes());
    identify("1234");
    let collision = Chat::new(Harness::Codex);
    let turn = collision
        .ask(phone.core.clone(), None, "other".to_owned())
        .unwrap();
    assert!(refused(phone.steps(&turn)).contains("reused"));
    assert!(!collision.resumes());
    assert!(ask().is_ok());
    let (args, _) = told(&host);
    assert!(args.windows(2).any(|pair| pair == ["resume", "1234"]));
    assert!(!claude.exists());
}

#[test]
fn chat_deduplicates_retried_turns_across_dropped_connections() {
    let host = Host::new();
    let codex = host.bin().join("codex");
    script(
        &codex,
        r#"cat > /dev/null
count=$(wc -l < "$HOME/runs" 2>/dev/null || echo 0)
count=$((count + 1))
printf 'run-%s\n' "$count" >> "$HOME/runs"
touch "$HOME/started-$count"
while [ ! -f "$HOME/release-$count" ]; do
    sleep 0.02
done
printf '{"type":"thread.started","thread_id":"1234"}\n'
printf '{"type":"item.completed","item":{"type":"agent_message","text":"reply-%s"}}\n' "$count"
printf '{"type":"turn.completed"}\n'
touch "$HOME/done-$count""#,
    );
    let _daemon = start(host.vars()).unwrap();
    let phone = Phone::of(&host);
    let chat = Chat::new(Harness::Codex);
    let home = host.home.path();

    let first = chat
        .ask(phone.core.clone(), None, "hello".to_owned())
        .unwrap();
    phone
        .block_on(Patience::begun().awaited("first turn accepted", first.arrived()))
        .unwrap();
    eventually("first codex process starts", || {
        home.join("started-1").exists().then_some(())
    });
    first.stop();
    assert!(matches!(
        phone.steps(&first),
        Err(Unanswered::InDoubt { .. })
    ));

    let retried_in_flight = chat
        .ask(phone.core.clone(), None, "hello".to_owned())
        .unwrap();
    phone
        .block_on(
            Patience::begun().awaited("in-flight retry accepted", retried_in_flight.arrived()),
        )
        .unwrap();
    fs::write(home.join("release-1"), "").unwrap();
    assert_eq!(
        phone.steps(&retried_in_flight).unwrap(),
        [Step::Said {
            text: "reply-1".to_owned()
        }]
    );
    assert!(chat.resumes());
    assert_eq!(
        fs::read_to_string(home.join("runs"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let second = chat
        .ask(phone.core.clone(), None, "follow up".to_owned())
        .unwrap();
    phone
        .block_on(Patience::begun().awaited("second turn accepted", second.arrived()))
        .unwrap();
    eventually("second codex process starts", || {
        home.join("started-2").exists().then_some(())
    });
    fs::write(home.join("release-2"), "").unwrap();
    eventually("second codex process finishes", || {
        home.join("done-2").exists().then_some(())
    });
    second.stop();
    assert!(matches!(
        phone.steps(&second),
        Err(Unanswered::InDoubt { .. })
    ));

    let retried_completed = chat
        .ask(phone.core.clone(), None, "follow up".to_owned())
        .unwrap();
    assert_eq!(
        phone.steps(&retried_completed).unwrap(),
        [Step::Said {
            text: "reply-2".to_owned()
        }]
    );
    assert_eq!(
        fs::read_to_string(home.join("runs"))
            .unwrap()
            .lines()
            .count(),
        2
    );

    let dropped_other = chat
        .ask(phone.core.clone(), None, "abandoned".to_owned())
        .unwrap();
    phone
        .block_on(Patience::begun().awaited("third turn accepted", dropped_other.arrived()))
        .unwrap();
    eventually("third codex process starts", || {
        home.join("started-3").exists().then_some(())
    });
    dropped_other.stop();
    assert!(matches!(
        phone.steps(&dropped_other),
        Err(Unanswered::InDoubt { .. })
    ));
    fs::write(home.join("release-3"), "").unwrap();

    fs::write(home.join("release-4"), "").unwrap();
    let fresh_prompt = chat
        .ask(phone.core.clone(), None, "different".to_owned())
        .unwrap();
    assert_eq!(
        phone.steps(&fresh_prompt).unwrap(),
        [Step::Said {
            text: "reply-4".to_owned()
        }]
    );
    assert_eq!(
        fs::read_to_string(home.join("runs"))
            .unwrap()
            .lines()
            .count(),
        4
    );
}

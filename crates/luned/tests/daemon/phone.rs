use std::fs;
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};

use lune_phone::{
    At, Came, Core, Explained, Found, Framed, Grid, Held, HoldEnd, HoldResize, HoldStart, KeyName,
    Landed, Listed, Marked, Model, NonZeroDuration, Observer, Order, Plan, Pruned, Reached, Rebase,
    Refusals, Step, Telling, TerminalSize, TerminalView, Unanswered, View, Visits, Watched,
    Worktree, gathered, waits,
};
use lune_waits::{OUTLASTING, PATIENCE, Patience, eventually, never, shell};

use crate::host::{Host, folder_in, script, start};
use crate::own::Owned;
use crate::projects::project;
use crate::prune::{self, merged, serving};
use crate::rebase::{self, commit};
use crate::remote::{
    FakeSsh, claude_that_takes_turns, claude_that_writes_issues, hosts, reached, told,
};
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

fn shows(phone: &Phone, view: &TerminalView, what: &str, shown: impl Fn(&Grid) -> bool) -> Grid {
    found(phone, view, what, |grid| shown(grid).then(|| grid.clone()))
}

fn found<T>(
    phone: &Phone,
    view: &TerminalView,
    what: &str,
    find: impl Fn(&Grid) -> Option<T>,
) -> T {
    let patience = Patience::begun();
    let mut last = None;
    loop {
        let waited = format!("{what}, not only {:?}", last.as_ref().map(texts));
        match phone.block_on(patience.awaited(waited, view.next())) {
            Framed::Shown { grid } => match find(&grid) {
                Some(found) => return found,
                None => last = Some(grid),
            },
            ended @ (Framed::Closed | Framed::Lost { .. } | Framed::Refused { .. }) => {
                panic!("the terminal is not shown: {ended:?}")
            }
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

fn prompted(phone: &Phone, view: &TerminalView) -> (Grid, shell::Prompted) {
    found(phone, view, "the shell's prompt", |grid| {
        shell::prompted(&screen_of(grid)).map(|it| (grid.clone(), it))
    })
}

fn said(phone: &Phone, view: &TerminalView, typed: &shell::Typed) -> Vec<String> {
    let what = format!("what {:?} says, then the shell's next prompt", typed.line());
    found(phone, view, &what, |grid| {
        typed.said(&screen_of(grid)).map(<[String]>::to_vec)
    })
}

fn ends(phone: &Phone, view: &TerminalView, what: &str) -> Framed {
    let patience = Patience::begun();
    loop {
        match phone.block_on(patience.awaited(what, view.next())) {
            Framed::Shown { .. } => {}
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
fn the_phone_hears_this_machine_s_projects_and_renames_and_reorders_them() {
    let host = Host::new();
    let daemon = start(host.vars()).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    for dir in ["a", "b"] {
        fs::create_dir(scratch.join(dir)).unwrap();
    }
    let a = project(&host, &scratch.join("a"), Some("alpha"));
    let b = project(&host, &scratch.join("b"), Some("beta"));
    let phone = Phone::of(&host);
    phone.sees("both projects, in the order made", |model| {
        names(model) == ["alpha", "beta"]
    });

    phone
        .block_on(phone.core.rename_project(None, a, "gamma".to_owned()))
        .unwrap();
    phone.sees("the project renamed", |model| {
        names(model) == ["gamma", "beta"]
    });
    let taken = refused(phone.block_on(phone.core.rename_project(None, b, "gamma".to_owned())));
    assert!(taken.contains("gamma"), "{taken}");

    let reorder = Order {
        seen: vec![a, b],
        wanted: vec![b, a],
    };
    phone
        .block_on(phone.core.reorder_projects(None, reorder))
        .unwrap();
    phone.sees("the projects reordered", |model| {
        names(model) == ["beta", "gamma"]
    });
    let stale = phone.core.reorder_projects(
        None,
        Order {
            seen: vec![a, b],
            wanted: vec![a, b],
        },
    );
    let stale = refused(phone.block_on(stale));
    assert!(stale.contains("changed since"), "{stale}");

    drop(daemon);
    phone.loses("luned ended");
    host.until_the_folder_is_let_go();
    let _again = start(host.vars()).unwrap();
    phone.sees("the projects, once luned is back", |model| {
        names(model) == ["beta", "gamma"]
    });
}

#[test]
fn the_phone_renames_and_reorders_a_clone_s_worktrees_and_closes_a_view_and_a_worktree() {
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

    phone
        .block_on(
            phone
                .core
                .rename_worktree(None, main, Some("desk".to_owned())),
        )
        .unwrap();
    phone
        .block_on(
            phone
                .core
                .rename_view(None, view.id, Some("server".to_owned())),
        )
        .unwrap();
    phone.sees("the worktree and its view renamed", |model| {
        let renamed = worktree_of(model, main).is_some_and(|it| it.renamed && it.name == "desk");
        renamed && started_view(model, main).is_some_and(|it| it.name.as_deref() == Some("server"))
    });
    let reorder = Order {
        seen: vec![main, two],
        wanted: vec![two, main],
    };
    let reorder = phone.core.reorder_worktrees(None, made, reorder);
    phone.block_on(reorder).unwrap();
    phone.sees("the worktrees reordered", |model| {
        order(model) == [two, main]
    });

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
    let view = phone.core.terminal(None, &shell);
    let (first, at_the_prompt) = prompted(&phone, &view);
    assert_eq!(first.scrolled_back, 0);

    view.typed("echo wr''ong", false).unwrap();
    view.typed("u", true).unwrap();
    let right = at_the_prompt.typed("echo right-$((40 + 2))");
    view.typed(right.line(), false).unwrap();
    view.pressed(KeyName::Enter, false).unwrap();
    assert_eq!(
        said(&phone, &view, &right),
        ["right-42"],
        "ctrl-u let the first line go"
    );

    view.typed("seq 1 200", false).unwrap();
    view.pressed(KeyName::Enter, false).unwrap();
    shows(
        &phone,
        &view,
        "the shell counts to 200, then prompts",
        |grid| {
            let screen = screen_of(grid);
            let above = screen.cursor().and_then(|cursor| cursor.row.checked_sub(1));
            shell::prompted(&screen).is_some()
                && above.map(|row| screen.rows()[row].as_str()) == Some("200")
        },
    );
    view.scroll(5).unwrap();
    let back = shows(&phone, &view, "the screen five rows back", |grid| {
        grid.scrolled_back == 5
    });
    assert!(back.scrollback >= 5, "{back:?}");
    view.pressed(KeyName::Left, false).unwrap();
    shows(
        &phone,
        &view,
        "a key brings the screen back to now",
        |grid| grid.scrolled_back == 0,
    );

    let again = phone.core.terminal(None, &shell);
    shows(&phone, &again, "the terminal's screen shown twice", |_| {
        true
    });
    again.close();
    assert!(matches!(phone.block_on(again.next()), Framed::Lost { .. }));
    let gone = again.typed("x", false);
    assert!(matches!(gone, Err(Unanswered::Refused { .. })), "{gone:?}");

    phone
        .block_on(phone.core.close_view(None, shell.clone()))
        .unwrap();
    assert_eq!(
        ends(&phone, &view, "the shown terminal closes"),
        Framed::Closed
    );
    let closed = view.typed("x", false);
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
    let landed = phone
        .core
        .new_agent(None, lune, "feat".to_owned(), words.clone());
    let Landed::Started { worktree } = phone.block_on(landed).unwrap() else {
        panic!("a branch with no worktree gets one made");
    };
    let told = eventually("claude starts in the worktree", || {
        fs::read_to_string(&asked).ok()
    });
    assert_eq!(
        told,
        format!("--dangerously-skip-permissions\n--\n{words}\n")
    );
    let model = phone.sees("the agent's view runs", |model| {
        started_view(model, worktree).is_some()
    });
    let feat = worktree_of(&model, worktree).unwrap();
    assert_eq!(
        (feat.folder.as_str(), feat.views.len()),
        (clone.join("feat").to_str().unwrap(), 1)
    );

    fs::remove_file(&asked).unwrap();
    let again = phone
        .core
        .new_agent(None, lune, "feat".to_owned(), "Again".to_owned());
    assert_eq!(phone.block_on(again).unwrap(), Landed::Found { worktree });
    let blank = phone
        .core
        .new_agent(None, lune, "other".to_owned(), "  ".to_owned());
    let blank = refused(phone.block_on(blank));
    assert!(blank.contains("no words"), "{blank}");
    assert!(
        !clone.join("other").exists(),
        "words refused make no worktree"
    );
    assert!(!asked.exists(), "a worktree found starts no second agent");
}

#[test]
fn the_phone_rebases_a_branch_onto_upstream_and_hears_why_not() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let repository = rebase::Repository::new(&scratch);
    let fix = repository.fix.to_str().unwrap().to_owned();
    let phone = Phone::of(&host);

    commit(&repository.fix, "own", "o\n");
    commit(&repository.up, "theirs", "t\n");
    fs::write(repository.fix.join("own"), "not committed\n").unwrap();
    let dirty = refused(phone.block_on(phone.core.rebase(None, fix.clone(), None)));
    assert!(
        dirty.ends_with("has changes not committed: commit or stash them first"),
        "{dirty}"
    );
    git(&repository.fix, &["checkout", "-q", "own"]);
    let rebased = phone
        .block_on(phone.core.rebase(None, fix.clone(), None))
        .unwrap();
    assert_eq!(
        (rebased.branch.as_str(), rebased.onto.as_str()),
        ("fix", "origin/main")
    );
    assert_eq!(rebased.came, Rebase::Clean { ahead: 1 });

    commit(&repository.fix, "theirs", "mine\n");
    commit(&repository.up, "theirs", "yours\n");
    let stopped = phone
        .block_on(phone.core.rebase(None, fix, Some("fix".to_owned())))
        .unwrap();
    let Rebase::Stopped { named, unnamed, .. } = stopped.came else {
        panic!("a conflict stops the rebase: {stopped:?}");
    };
    assert_eq!((named, unnamed), (vec!["theirs".to_owned()], 0));
}

#[test]
fn the_phone_plans_a_prune_and_deletes_what_it_agreed_to_once_the_plan_stands() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = prune::Repository::new(&scratch);
    host.gh.api("me\n");
    let mine = repository.pushed("mine");
    host.gh.open("mine", &merged(1, &mine, "me"));
    let _serving = serving(&host, &repository.at("main"));
    let main = repository.at("main").to_str().unwrap().to_owned();
    let phone = Phone::of(&host);

    let plan = phone
        .block_on(phone.core.prunes(None, main.clone()))
        .unwrap();
    let Plan { goes, .. } = &plan;
    let mine_at = repository.at("mine").to_str().unwrap().to_owned();
    assert_eq!(
        goes.iter()
            .map(|it| (it.folder.as_str(), it.number.raw()))
            .collect::<Vec<_>>(),
        [(mine_at.as_str(), 1)]
    );

    let mut stale = goes[0].clone();
    stale.head = "0".repeat(40);
    let changed = phone
        .block_on(phone.core.prune(None, main.clone(), vec![stale]))
        .unwrap();
    let Pruned::Changed { plan: now } = changed else {
        panic!("a plan agreed to that is not luned's deletes nothing: {changed:?}");
    };
    let heads = |plan: &Plan| {
        plan.goes
            .iter()
            .map(|it| (it.folder.clone(), it.head.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(heads(&now), heads(&plan), "and says luned's own");
    assert!(repository.at("mine").exists());

    let pruned = phone
        .block_on(phone.core.prune(None, main, plan.goes))
        .unwrap();
    let Pruned::Went { outcomes } = pruned else {
        panic!("the plan agreed to is deleted: {pruned:?}");
    };
    let came: Vec<(&str, &Came)> = outcomes
        .iter()
        .map(|it| (it.folder.as_str(), &it.came))
        .collect();
    assert_eq!(came, [(mine_at.as_str(), &Came::Gone)]);
    assert!(!repository.at("mine").exists());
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
    let renamed = on_here
        .core
        .rename_project(route.on.clone(), beta, "gamma".to_owned());
    on_here.block_on(renamed).unwrap();
    on_far.sees("the project renamed through the bridge", |model| {
        held(model) == [("far", &At::luned("far"), vec!["gamma"])]
    });
}

#[test]
fn the_phone_files_an_issue_on_the_machine_it_names() {
    let here = Host::new();
    let far = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    claude_that_writes_issues(&far);
    let _far = start(far.vars()).unwrap();
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |_| true);
    let dir = far.home.path().join("w");
    fs::create_dir(&dir).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["remote", "add", "origin", "git@github.com:o/n.git"],
    ] {
        git(&dir, args);
    }
    let dir = dir.to_str().unwrap().to_owned();
    let phone = Phone::of(&here);
    let far_on = || Some("far".to_owned());

    let listed = phone
        .block_on(phone.core.issue_repositories(far_on(), dir.clone()))
        .unwrap();
    let listed: Vec<(&str, &str)> = listed
        .iter()
        .map(|it| (it.remote.as_str(), it.repository.as_str()))
        .collect();
    assert_eq!(listed, [("origin", "o/n")]);
    let filed = phone.core.file_issue(
        far_on(),
        dir.clone(),
        "o/n".to_owned(),
        "a red button".to_owned(),
    );
    let filed = phone.block_on(filed).unwrap();
    assert_eq!(
        (filed.url.as_str(), filed.title.as_str()),
        ("https://github.com/o/n/issues/360", "A red button")
    );
    assert!(
        far.gh.created().is_some() && here.gh.created().is_none(),
        "filed on far alone"
    );
    let relative = phone.core.issue_repositories(far_on(), "w".to_owned());
    assert!(refused(phone.block_on(relative)).contains("absolute"));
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

#[test]
fn a_turn_the_phone_lets_go_of_stops_its_claude_before_claude_says_anything() {
    let host = Host::new();
    let ran = host.home.path().join("claude-pid");
    let claude = format!(
        "echo $$ > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        ran.display()
    );
    script(&host.bin().join("claude"), &claude);
    let _daemon = start(host.vars()).unwrap();
    let phone = Phone::of(&host);

    let asking = phone
        .core
        .clone()
        .converse(None, None)
        .ask("take your time".to_owned())
        .unwrap();
    let pid = eventually("claude starts", || fs::read_to_string(&ran).ok());
    let alive = || {
        Command::new("kill")
            .args(["-0", pid.trim()])
            .status()
            .unwrap()
            .success()
    };
    assert!(alive(), "claude {pid} runs");
    drop(asking);
    eventually("claude is stopped", || (!alive()).then_some(()));
}

#[test]
fn the_phone_takes_a_code_for_a_refusal_where_luned_s_own_reader_of_that_verb_does() {
    use luned::changes::Unchanged;
    use luned::issues::Unfiled;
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
        let filed = matches!(Unfiled::of("w".to_owned(), Some(code)), Unfiled::Refused(_));
        assert_eq!(
            refused(code, Refusals::Filings),
            filed,
            "an issue filed: {code:?}"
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
    assert!(waits::TURN >= luned::asks::TURN);
    assert!(waits::MAKING >= luned::links::WORKTREE_PATIENCE);
    assert!(waits::LISTING >= luned::work::ANSWERED_MAX);
    assert!(waits::PLANNING >= luned::prunes::PLANNING);
    assert!(waits::DELETING >= luned::prunes::PLANNING + luned::prunes::DELETING);
    assert!(waits::REBASING >= luned::rebases::REBASING);
    assert!(waits::FILING >= luned::issues::AT_MOST);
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
    refused(phone.block_on(phone.core.issue_repositories(None, "relative".to_owned())));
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
    let view = phone.core.terminal(None, &key);
    shows(&phone, &view, "the terminal opens", |_| true);
    back(&phone);
    view.close();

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

#[test]
fn the_phone_falls_back_to_watch_against_an_older_luned_and_upgrades_on_reconnect() {
    use std::num::NonZeroU32;
    use std::os::unix::net::UnixListener as StdUnixListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    use lune_protocol::watch::HostVersion;
    use luned::api::daemon_server::{Daemon, DaemonServer};
    use luned::api::{
        self, AnswerRequest, AskRequest, AskResponse, AskReviewRequest, ChangeProjectsRequest,
        ChangeProjectsResponse, FileIssueRequest, FileIssueResponse, FramesRequest, InfoResponse,
        IssueRepositoriesRequest, IssueRepositoriesResponse, KeepChecksRequest, KeepChecksResponse,
        KeepImageRequest, KeepImageResponse, KeepPrintedRequest, KeepPrintedResponse,
        ListAgentsResponse, ListContentsRequest, ListContentsResponse, ListRepositoriesRequest,
        ListRepositoriesResponse, ListResumeRequest, ListResumeResponse, ListSkillsRequest,
        ListSkillsResponse, ListWorkRequest, ListWorkResponse, MakeWorktreeRequest,
        MakeWorktreeResponse, PasteRequest, PasteResponse, PruneRequest, PruneResponse,
        PrunesRequest, PrunesResponse, ReadDiffRequest, ReadDiffResponse, RebaseRequest,
        RebaseResponse, ReloadResumeRequest, ReloadResumeResponse, SayRequest, ShowRequest,
        ShowResponse, TranscriptEndsRequest, TranscriptEndsResponse, Version, WaitingRequest,
        WaitingResponse, WatchChangesRequest, WatchLocalChangesRequest, WatchRequest,
    };
    use tokio::net::UnixListener;
    use tokio::sync::{oneshot, watch};
    use tokio_stream::wrappers::UnixListenerStream;
    use tonic::transport::Server;
    use tonic::{Request, Response, Status, Streaming};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Stage {
        LegacyFirst,
        LegacySecond,
        Restarting,
        Upgraded,
    }

    struct Upgrading {
        stage: watch::Sender<Stage>,
        watch_changes_calls: Arc<AtomicUsize>,
        watch_calls: Arc<AtomicUsize>,
        watch_calls_after_upgrade: Arc<AtomicUsize>,
        unchanged_legacy_sent: Arc<AtomicBool>,
        restart_sent: Arc<AtomicBool>,
        upgraded_long_poll: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    }

    fn host_named(pid: u32, seq: u64, name: &str) -> api::Host {
        let project = api::Project {
            id: 1,
            name: name.to_owned(),
            dir: "/w".to_owned(),
            holds: Some(api::project::Holds::Folder(api::Worktree {
                id: 1,
                name: "main".to_owned(),
                folder: "/w".to_owned(),
                seen: Some(api::worktree::Seen::Unread(())),
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let kept = api::projects::Held::Kept(api::projects::Kept {
            projects: vec![project],
            version: None,
        });
        api::Host {
            version: Some(Version { pid, seq }),
            projects: Some(api::Projects { held: Some(kept) }),
            ..api::Host::default()
        }
    }

    #[tonic::async_trait]
    impl Daemon for Upgrading {
        async fn info(&self, _: Request<()>) -> Result<Response<InfoResponse>, Status> {
            Err(Status::permission_denied("not served"))
        }

        async fn list_agents(
            &self,
            _: Request<()>,
        ) -> Result<Response<ListAgentsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn watch(
            &self,
            request: Request<WatchRequest>,
        ) -> Result<Response<api::Host>, Status> {
            let request = request.into_inner();
            assert!(
                request.kept.is_none() && request.shown,
                "phone watches as a window: {request:?}"
            );
            self.watch_calls.fetch_add(1, Ordering::SeqCst);
            if *self.stage.borrow() == Stage::Upgraded {
                self.watch_calls_after_upgrade
                    .fetch_add(1, Ordering::SeqCst);
                return Err(Status::failed_precondition(
                    "legacy watch called after upgrade",
                ));
            }
            match request.after {
                None => Ok(Response::new(host_named(1, 1, "alpha"))),
                Some(Version { pid: 1, seq: 1 }) => {
                    if !self.unchanged_legacy_sent.swap(true, Ordering::SeqCst) {
                        return Ok(Response::new(host_named(1, 1, "alpha")));
                    }
                    let mut stage = self.stage.subscribe();
                    let _ = stage
                        .wait_for(|current| *current != Stage::LegacyFirst)
                        .await;
                    Ok(Response::new(host_named(1, 2, "beta")))
                }
                Some(Version { pid: 1, seq: 2 }) => {
                    let mut stage = self.stage.subscribe();
                    let _ = stage
                        .wait_for(|current| matches!(current, Stage::Restarting | Stage::Upgraded))
                        .await;
                    if !self.restart_sent.swap(true, Ordering::SeqCst) {
                        self.stage.send_replace(Stage::Upgraded);
                        return Err(Status::unavailable("restarting"));
                    }
                    self.watch_calls_after_upgrade
                        .fetch_add(1, Ordering::SeqCst);
                    Err(Status::unavailable("restarting"))
                }
                Some(other) => Err(Status::invalid_argument(format!(
                    "unexpected after {other:?}"
                ))),
            }
        }

        async fn watch_changes(
            &self,
            request: Request<WatchChangesRequest>,
        ) -> Result<Response<api::WatchResponse>, Status> {
            self.watch_changes_calls.fetch_add(1, Ordering::SeqCst);
            if *self.stage.borrow() != Stage::Upgraded {
                return Err(Status::unimplemented(""));
            }
            let version = HostVersion::new(NonZeroU32::new(2).unwrap(), 1);
            match request.into_inner().after {
                None => Ok(Response::new(api::WatchResponse::host(
                    version,
                    host_named(2, 1, "gamma"),
                ))),
                Some(after) if after == version.to_api() => {
                    if let Some(done) = self.upgraded_long_poll.lock().unwrap().take() {
                        let _ = done.send(());
                    }
                    Ok(Response::new(api::WatchResponse::unchanged(version)))
                }
                Some(other) => Err(Status::invalid_argument(format!(
                    "unexpected after {other:?}"
                ))),
            }
        }

        async fn watch_local_changes(
            &self,
            _: Request<WatchLocalChangesRequest>,
        ) -> Result<Response<api::WatchLocalResponse>, Status> {
            Err(Status::permission_denied("not served"))
        }

        type KeepChecksStream = tokio_stream::Empty<Result<KeepChecksResponse, Status>>;

        async fn keep_checks(
            &self,
            _: Request<KeepChecksRequest>,
        ) -> Result<Response<Self::KeepChecksStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type FileIssueStream = tokio_stream::Empty<Result<FileIssueResponse, Status>>;

        async fn file_issue(
            &self,
            _: Request<FileIssueRequest>,
        ) -> Result<Response<Self::FileIssueStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type DraftIssueStream = tokio_stream::Empty<Result<api::DraftIssueResponse, Status>>;

        async fn draft_issue(
            &self,
            _: Request<api::DraftIssueRequest>,
        ) -> Result<Response<Self::DraftIssueStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type CreateIssueStream = tokio_stream::Empty<Result<FileIssueResponse, Status>>;

        async fn create_issue(
            &self,
            _: Request<api::CreateIssueRequest>,
        ) -> Result<Response<Self::CreateIssueStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn issue_repositories(
            &self,
            _: Request<IssueRepositoriesRequest>,
        ) -> Result<Response<IssueRepositoriesResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type InspectPullAckStream =
            tokio_stream::Empty<Result<api::InspectPullAckResponse, Status>>;

        async fn inspect_pull_ack(
            &self,
            _: Request<api::InspectPullAckRequest>,
        ) -> Result<Response<Self::InspectPullAckStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type PostPullAckStream = tokio_stream::Empty<Result<api::PostPullAckResponse, Status>>;

        async fn post_pull_ack(
            &self,
            _: Request<api::PostPullAckRequest>,
        ) -> Result<Response<Self::PostPullAckStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type InspectReviewPostStream =
            tokio_stream::Empty<Result<api::InspectReviewPostResponse, Status>>;

        async fn inspect_review_post(
            &self,
            _: Request<api::InspectReviewPostRequest>,
        ) -> Result<Response<Self::InspectReviewPostStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type PostReviewCommentsStream =
            tokio_stream::Empty<Result<api::PostReviewCommentsResponse, Status>>;

        async fn post_review_comments(
            &self,
            _: Request<api::PostReviewCommentsRequest>,
        ) -> Result<Response<Self::PostReviewCommentsStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn watch_review(
            &self,
            _: Request<api::WatchReviewRequest>,
        ) -> Result<Response<()>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn unwatch_review(
            &self,
            _: Request<api::UnwatchReviewRequest>,
        ) -> Result<Response<api::UnwatchReviewResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn start_orchestrator(
            &self,
            _: Request<api::StartOrchestratorRequest>,
        ) -> Result<Response<api::StartOrchestratorResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn stop_orchestrator(
            &self,
            _: Request<api::StopOrchestratorRequest>,
        ) -> Result<Response<api::StopOrchestratorResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_orchestrators(
            &self,
            _: Request<api::ListOrchestratorsRequest>,
        ) -> Result<Response<api::ListOrchestratorsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn note_journal(
            &self,
            _: Request<api::NoteJournalRequest>,
        ) -> Result<Response<api::NoteJournalResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn need_you(
            &self,
            _: Request<api::NeedYouRequest>,
        ) -> Result<Response<api::NeedYouResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn need_done(
            &self,
            _: Request<api::NeedDoneRequest>,
        ) -> Result<Response<api::NeedDoneResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_needs(
            &self,
            _: Request<api::ListNeedsRequest>,
        ) -> Result<Response<api::ListNeedsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn talk_brief(
            &self,
            _: Request<api::TalkBriefRequest>,
        ) -> Result<Response<api::TalkBriefResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn note_input(
            &self,
            _: Request<api::NoteInputRequest>,
        ) -> Result<Response<()>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn change_projects(
            &self,
            _: Request<ChangeProjectsRequest>,
        ) -> Result<Response<ChangeProjectsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type MakeWorktreeStream = tokio_stream::Empty<Result<MakeWorktreeResponse, Status>>;

        async fn make_worktree(
            &self,
            _: Request<MakeWorktreeRequest>,
        ) -> Result<Response<Self::MakeWorktreeStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type ListWorkStream = tokio_stream::Empty<Result<ListWorkResponse, Status>>;

        async fn list_work(
            &self,
            _: Request<ListWorkRequest>,
        ) -> Result<Response<Self::ListWorkStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type ReadDiffStream = tokio_stream::Empty<Result<ReadDiffResponse, Status>>;

        async fn read_diff(
            &self,
            _: Request<ReadDiffRequest>,
        ) -> Result<Response<Self::ReadDiffStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_skills(
            &self,
            _: Request<ListSkillsRequest>,
        ) -> Result<Response<ListSkillsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_repositories(
            &self,
            _: Request<ListRepositoriesRequest>,
        ) -> Result<Response<ListRepositoriesResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type ListGithubRepositoriesStream =
            tokio_stream::Empty<Result<api::ListGithubRepositoriesResponse, Status>>;

        async fn list_github_repositories(
            &self,
            _: Request<api::ListGithubRepositoriesRequest>,
        ) -> Result<Response<Self::ListGithubRepositoriesStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type CloneRepositoryStream =
            tokio_stream::Empty<Result<api::CloneRepositoryResponse, Status>>;

        async fn clone_repository(
            &self,
            _: Request<api::CloneRepositoryRequest>,
        ) -> Result<Response<Self::CloneRepositoryStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn keep_printed(
            &self,
            _: Request<KeepPrintedRequest>,
        ) -> Result<Response<KeepPrintedResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_contents(
            &self,
            _: Request<ListContentsRequest>,
        ) -> Result<Response<ListContentsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn transcript_ends(
            &self,
            _: Request<TranscriptEndsRequest>,
        ) -> Result<Response<TranscriptEndsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn waiting(
            &self,
            _: Request<WaitingRequest>,
        ) -> Result<Response<WaitingResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn answer(&self, _: Request<AnswerRequest>) -> Result<Response<()>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn start_flow(
            &self,
            _: Request<api::StartFlowRequest>,
        ) -> Result<Response<api::FlowStateResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn start_review_flow(
            &self,
            _: Request<api::StartReviewFlowRequest>,
        ) -> Result<Response<api::FlowStateResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn start_review_fix_flow(
            &self,
            _: Request<api::StartReviewFixFlowRequest>,
        ) -> Result<Response<api::FlowStateResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn control_flow(
            &self,
            _: Request<api::ControlFlowRequest>,
        ) -> Result<Response<api::FlowStateResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn set_flow_limits(
            &self,
            _: Request<api::SetFlowLimitsRequest>,
        ) -> Result<Response<api::SetFlowLimitsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn report_flow_step(
            &self,
            _: Request<api::ReportFlowStepRequest>,
        ) -> Result<Response<api::ReportFlowStepResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_flows(
            &self,
            _: Request<api::ListFlowsRequest>,
        ) -> Result<Response<api::ListFlowsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn hardware(
            &self,
            _: Request<api::HardwareRequest>,
        ) -> Result<Response<api::HardwareResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn builds(
            &self,
            _: Request<api::BuildsRequest>,
        ) -> Result<Response<api::BuildsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn update_mux(
            &self,
            _: Request<api::UpdateMuxRequest>,
        ) -> Result<Response<api::UpdateMuxResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn journal(
            &self,
            _: Request<api::JournalRequest>,
        ) -> Result<Response<api::JournalResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_listening_ports(
            &self,
            _: Request<api::ListListeningPortsRequest>,
        ) -> Result<Response<api::ListListeningPortsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn open_forward(
            &self,
            _: Request<api::OpenForwardRequest>,
        ) -> Result<Response<api::OpenForwardResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn close_forward(
            &self,
            _: Request<api::CloseForwardRequest>,
        ) -> Result<Response<api::CloseForwardResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_forwards(
            &self,
            _: Request<api::ListForwardsRequest>,
        ) -> Result<Response<api::ListForwardsResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type TunnelStream = tokio_stream::Empty<Result<api::TunnelFromServer, Status>>;

        async fn tunnel(
            &self,
            _: Request<Streaming<api::TunnelFromClient>>,
        ) -> Result<Response<Self::TunnelStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type AskStream = tokio_stream::Empty<Result<AskResponse, Status>>;

        async fn ask(&self, _: Request<AskRequest>) -> Result<Response<Self::AskStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type AskReviewStream = tokio_stream::Empty<Result<AskResponse, Status>>;

        async fn ask_review(
            &self,
            _: Request<AskReviewRequest>,
        ) -> Result<Response<Self::AskReviewStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type PasteStream = tokio_stream::Empty<Result<PasteResponse, Status>>;

        async fn paste(
            &self,
            _: Request<PasteRequest>,
        ) -> Result<Response<Self::PasteStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type PrunesStream = tokio_stream::Empty<Result<PrunesResponse, Status>>;

        async fn prunes(
            &self,
            _: Request<PrunesRequest>,
        ) -> Result<Response<Self::PrunesStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type PruneStream = tokio_stream::Empty<Result<PruneResponse, Status>>;

        async fn prune(
            &self,
            _: Request<PruneRequest>,
        ) -> Result<Response<Self::PruneStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type RebaseStream = tokio_stream::Empty<Result<RebaseResponse, Status>>;

        async fn rebase(
            &self,
            _: Request<RebaseRequest>,
        ) -> Result<Response<Self::RebaseStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type KeepImageStream = tokio_stream::Empty<Result<KeepImageResponse, Status>>;

        async fn keep_image(
            &self,
            _: Request<Streaming<KeepImageRequest>>,
        ) -> Result<Response<Self::KeepImageStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn say(&self, _: Request<SayRequest>) -> Result<Response<()>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type ShowStream = tokio_stream::Empty<Result<ShowResponse, Status>>;

        async fn show(
            &self,
            _: Request<Streaming<ShowRequest>>,
        ) -> Result<Response<Self::ShowStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type FramesStream = tokio_stream::Empty<Result<luned::mux::own::api::ToViewer, Status>>;

        async fn frames(
            &self,
            _: Request<Streaming<FramesRequest>>,
        ) -> Result<Response<Self::FramesStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        type HoldSizeStream = tokio_stream::Empty<Result<api::HoldSizeResponse, Status>>;

        async fn hold_size(
            &self,
            _: Request<Streaming<api::HoldSizeRequest>>,
        ) -> Result<Response<Self::HoldSizeStream>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn list_resume(
            &self,
            _: Request<ListResumeRequest>,
        ) -> Result<Response<ListResumeResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn reload_resume(
            &self,
            _: Request<ReloadResumeRequest>,
        ) -> Result<Response<ReloadResumeResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }
    }

    let scratch = tempfile::tempdir().unwrap();
    let socket = scratch.path().join("legacy.sock");
    let listener = StdUnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let (stage, _) = watch::channel(Stage::LegacyFirst);
    let watch_changes_calls = Arc::new(AtomicUsize::new(0));
    let watch_calls = Arc::new(AtomicUsize::new(0));
    let watch_calls_after_upgrade = Arc::new(AtomicUsize::new(0));
    let (upgraded_done_tx, upgraded_done_rx) = oneshot::channel();
    let service = Upgrading {
        stage: stage.clone(),
        watch_changes_calls: Arc::clone(&watch_changes_calls),
        watch_calls: Arc::clone(&watch_calls),
        watch_calls_after_upgrade: Arc::clone(&watch_calls_after_upgrade),
        unchanged_legacy_sent: Arc::new(AtomicBool::new(false)),
        restart_sent: Arc::new(AtomicBool::new(false)),
        upgraded_long_poll: Arc::new(Mutex::new(Some(upgraded_done_tx))),
    };
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let incoming = UnixListenerStream::new(UnixListener::from_std(listener).unwrap());
            let _ = Server::builder()
                .add_service(DaemonServer::new(service))
                .serve_with_incoming_shutdown(incoming, async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });
    });

    let phone = Phone::watching(
        HERE,
        Core::over_socket(HERE, socket, TEST_PATIENCE, waits::again).unwrap(),
    );
    let patience = Patience::begun();

    let first = patience.heard(
        "the phone falls back to legacy Watch without reporting a loss",
        &phone.heard,
    );
    let Heard::Changed(first) = first else {
        panic!("expected initial model via Watch fallback, got {first:?}");
    };
    assert_eq!(
        names(&gathered(&[phone.heard(&first)], &Visits::default())),
        ["alpha"]
    );

    stage.send_replace(Stage::LegacySecond);
    let second = patience.heard(
        "the phone receives the next update via legacy Watch",
        &phone.heard,
    );
    let Heard::Changed(second) = second else {
        panic!("expected updated model via Watch without spurious loss, got {second:?}");
    };
    assert_eq!(
        names(&gathered(&[phone.heard(&second)], &Visits::default())),
        ["beta"]
    );
    assert_eq!(
        watch_changes_calls.load(Ordering::SeqCst),
        1,
        "legacy long-polling does not re-probe WatchChanges on every poll"
    );
    assert!(watch_calls.load(Ordering::SeqCst) >= 3);

    stage.send_replace(Stage::Restarting);
    let lost = patience.heard(
        "the phone reports loss when the server restarts",
        &phone.heard,
    );
    let Heard::Lost(why) = lost else {
        panic!("expected loss during restart, got {lost:?}");
    };
    assert_eq!(why, "restarting");

    let upgraded = patience.heard(
        "the phone re-probes WatchChanges after reconnect",
        &phone.heard,
    );
    let Heard::Changed(upgraded) = upgraded else {
        panic!("expected model via WatchChanges after reconnect, got {upgraded:?}");
    };
    assert_eq!(
        names(&gathered(&[phone.heard(&upgraded)], &Visits::default())),
        ["gamma"]
    );

    phone
        .block_on(patience.awaited(
            "the phone long-polls WatchChanges after upgrading",
            upgraded_done_rx,
        ))
        .unwrap();
    assert!(watch_changes_calls.load(Ordering::SeqCst) >= 3);
    assert_eq!(watch_calls_after_upgrade.load(Ordering::SeqCst), 0);

    drop(phone);
    let _ = shutdown_tx.send(());
    server.join().unwrap();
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

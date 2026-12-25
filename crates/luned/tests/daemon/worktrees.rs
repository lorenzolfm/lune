use std::fs;
use std::path::Path;
use std::process::Output;
use std::sync::mpsc;

use lune_domain::projects::{Size, WorktreeId};
use lune_waits::eventually;
use luned::api::Project;
use luned::api::projects::Held;
use luned::program;
use luned::{Beside, FocusAsked, Heard, Where};

use crate::host::{Host, LUNE, folder_in, script};
use crate::own::Owned;
use crate::projects::{command, project, worktree};
use crate::worktree::{cloned_as_wt, git};

fn started(host: &Host, from: &Path, what: &str, env: &[(&str, String)]) -> Output {
    let mut lune = host.vars().command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(["start", what]);
    lune.envs(env.iter().map(|(name, value)| (*name, value)));
    program::output(&mut lune).unwrap()
}

fn said(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune start failed: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn refused(output: &Output) -> String {
    assert!(!output.status.success(), "lune start went ahead");
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.lines().last().unwrap_or_default().to_owned()
}

fn projects(host: &Host) -> Vec<Project> {
    let Some(Held::Kept(kept)) = host.host().projects.and_then(|projects| projects.held) else {
        panic!("luned keeps no projects");
    };
    kept.projects
}

fn folders(host: &Host) -> Vec<(String, String, Vec<String>)> {
    let folders = |project: Project| {
        let worktrees = project
            .worktrees()
            .unwrap()
            .iter()
            .map(|it| it.folder.clone())
            .collect();
        (project.name, project.dir, worktrees)
    };
    projects(host).into_iter().map(folders).collect()
}

fn shown(dir: &Path) -> String {
    format!("{}\n", dir.display())
}

#[test]
fn a_folder_starts_the_worktree_of_its_project_or_of_one_made_of_it() {
    let owned = Owned::new();
    let home = fs::canonicalize(owned.host.home.path()).unwrap();
    let (work, docs) = (home.join("work"), home.join("work/docs"));
    fs::create_dir_all(&docs).unwrap();

    let made = started(&owned.host, &home, "work", &[]);
    assert_eq!(said(&made), shown(&work));
    assert!(
        made.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let work_s = work.display().to_string();
    let made = vec![("work".to_owned(), work_s.clone(), vec![work_s.clone()])];
    assert_eq!(
        folders(&owned.host),
        made,
        "a folder's project holds one worktree there"
    );
    assert_eq!(
        said(&started(&owned.host, &work, "docs", &[])),
        shown(&docs)
    );
    assert_eq!(folders(&owned.host), made, "a folder in it starts that one");
    assert_eq!(said(&started(&owned.host, &docs, "..", &[])), shown(&work));
    assert_eq!(folders(&owned.host), made);

    assert_eq!(
        refused(&started(&owned.host, &home, "./gone", &[])),
        format!("lune: {} is no folder", home.join("./gone").display())
    );
}

#[test]
fn a_branch_starts_in_a_worktree_of_the_clone_wt_made_and_only_there() {
    let owned = Owned::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));

    assert_eq!(
        said(&started(&owned.host, &main, "feat", &[])),
        shown(&feat)
    );
    assert!(feat.join(".git").is_file(), "wt made the worktree");
    let opened = vec![feat.display().to_string()];
    let made = vec![("n".to_owned(), clone.display().to_string(), opened)];
    assert_eq!(
        folders(&owned.host),
        made,
        "only the worktree started opens"
    );
    assert_eq!(
        said(&started(&owned.host, &main, "feat", &[])),
        shown(&feat)
    );
    assert_eq!(folders(&owned.host), made, "the worktree is started again");

    worktree(&owned.host, projects(&owned.host)[0].id, &main);
    let projects = projects(&owned.host);
    let worktrees = projects[0].worktrees().unwrap();
    let [there, here] = [0, 1].map(|at| WorktreeId::of(worktrees[at].id).unwrap());
    let folder = folder_in(owned.host.runtime.path()).unwrap();
    let (heard, hearing) = mpsc::channel();
    let size = Size::of(80, 24).unwrap();
    let at = Where::Here { runs_in: None };
    let mut show = luned::show(folder, at, here, size, false, move |it| {
        drop(heard.send(it));
    });
    let _ = show.ask_focus(FocusAsked::Open {
        beside: Beside::Alone,
        opens: command(&["sleep", "600"]),
    });
    let laid = eventually("the layout lays out the terminal", || {
        match hearing.try_recv() {
            Ok(Heard::Laid { laid, .. }) if !laid.is_empty() => Some(laid),
            Ok(_) | Err(_) => None,
        }
    });
    let key = laid
        .focused()
        .and_then(luned::View::key)
        .expect("a terminal of the mux's");
    let inside = [
        ("LUNE_MUX_TERMINAL", key.id.to_string()),
        ("LUNE_MUX_TERMINAL_MADE", key.made.nanos().to_string()),
    ];
    assert_eq!(
        said(&started(&owned.host, &main, "feat", &inside)),
        shown(&feat)
    );
    let sent = eventually("lune is sent to the worktree started", || {
        match hearing.try_recv() {
            Ok(Heard::Sent(to)) => Some(to),
            Ok(_) | Err(_) => None,
        }
    });
    assert_eq!(sent, there);
    let unseen = [
        ("LUNE_MUX_TERMINAL", (key.id.get() + 100).to_string()),
        ("LUNE_MUX_TERMINAL_MADE", key.made.nanos().to_string()),
    ];
    let stayed = started(&owned.host, &main, "feat", &unseen);
    assert_eq!(
        said(&stayed),
        shown(&feat),
        "no lune on the terminal is no failure"
    );
    let stderr = String::from_utf8_lossy(&stayed.stderr);
    assert!(stderr.contains("no lune is on this terminal"), "{stderr}");

    git(
        &scratch,
        &["clone", "-q", &up.display().to_string(), "plain"],
    );
    let plain_out = said(&started(&owned.host, &scratch.join("plain"), "feat", &[]));
    let plain_dir = Path::new(plain_out.trim_end());
    let xdg_root = fs::canonicalize(owned.host.home.path())
        .unwrap()
        .join(".local/share/lune/worktrees");
    assert!(
        plain_dir.starts_with(&xdg_root),
        "expected {} under {}",
        plain_dir.display(),
        xdg_root.display()
    );
    assert!(plain_dir.join(".git").is_file());
    assert!(!scratch.join("plain/.git/feat").exists());
    git(
        &scratch,
        &[
            "clone",
            "-q",
            "--bare",
            &up.display().to_string(),
            "infra.git",
        ],
    );
    let bare = refused(&started(
        &owned.host,
        &scratch.join("infra.git"),
        "feat",
        &[],
    ));
    assert!(
        bare.contains("is in a bare repository, not in a worktree of it"),
        "{bare}"
    );
    let nowhere = started(&owned.host, &scratch, "feat", &[]);
    refused(&nowhere);
    let stderr = String::from_utf8_lossy(&nowhere.stderr);
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("lune: wt add: ")),
        "{stderr}"
    );
}

#[test]
fn a_branch_shipped_on_codex_passes_harness_validation_and_starts_without_flow() {
    let owned = Owned::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    let state = owned.host.home.path().join(".local/state/lune");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("agent"), "codex\n").unwrap();

    let mut shipped = owned.host.vars().command(&LUNE);
    luned::local_git(&mut shipped);
    shipped.current_dir(&main).args(["start", "feat", "--ship"]);
    let why = refused(&program::output(&mut shipped).unwrap());
    assert!(why.contains("feat has no open pull request"), "{why}");
    assert!(!why.contains("no flow runs on codex"), "{why}");

    assert_eq!(
        said(&started(&owned.host, &main, "feat", &[])),
        shown(&feat),
        "the branch starts on Codex once no flow is asked of it"
    );
}

#[test]
fn a_project_asked_for_at_a_worktree_is_its_clone_s_and_a_branch_joins_it() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    let made = project(host, &main, None);
    worktree(host, made, &main);
    let rooted = vec![(
        "n".to_owned(),
        clone.display().to_string(),
        vec![main.display().to_string()],
    )];
    assert_eq!(
        folders(host),
        rooted,
        "a project is made at its clone's root"
    );
    let docs = clone.join("docs");
    git(
        &clone.join(".bare"),
        &["worktree", "add", "-q", "-b", "docs", "../docs", "main"],
    );

    assert_eq!(said(&started(host, &clone, "docs", &[])), shown(&docs));
    let joined = [&main, &docs].map(|it| it.display().to_string()).to_vec();
    let joined = vec![("n".to_owned(), clone.display().to_string(), joined)];
    assert_eq!(folders(host), joined, "a worktree's folder joins it too");
    assert_eq!(said(&started(host, &main, "feat", &[])), shown(&feat));
    let all = [&main, &docs, &feat]
        .map(|it| it.display().to_string())
        .to_vec();
    assert_eq!(
        folders(host),
        vec![("n".to_owned(), clone.display().to_string(), all)]
    );
    assert_eq!(
        projects(host)[0].id,
        made,
        "the worktree joins the project there was"
    );
}

#[test]
fn a_branch_in_a_clone_a_folder_s_project_holds_makes_nothing_and_its_folder_goes_there() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, notes) = (scratch.join("up"), scratch.join("notes"));
    fs::create_dir(&notes).unwrap();
    let clone = notes.join("n");
    cloned_as_wt(&scratch, &up, &clone);
    project(host, &notes, None);
    let notes_s = notes.display().to_string();
    let kept = vec![("notes".to_owned(), notes_s.clone(), vec![notes_s.clone()])];
    assert_eq!(folders(host), kept);
    let main = clone.join("main");

    let side = scratch.join("side");
    git(
        &clone.join(".bare"),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            &side.display().to_string(),
        ],
    );

    let one = "notes is a folder, and its own is its one worktree";
    let held = format!(
        "{} is in {notes_s}, project notes's folder; {one}",
        clone.display()
    );
    let refusal = format!("lune: nothing made: {held}");
    assert_eq!(refused(&started(host, &main, "feat", &[])), refusal);
    assert_eq!(
        refused(&started(host, &side, "feat", &[])),
        refusal,
        "wt makes it in the clone"
    );
    assert!(!clone.join("feat").exists(), "wt makes no worktree");
    assert_eq!(folders(host), kept);

    let went = started(host, &clone, "main", &[]);
    assert_eq!(
        said(&went),
        shown(&main),
        "a worktree's folder goes to the folder's project"
    );
    assert!(
        went.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&went.stderr)
    );
    assert_eq!(folders(host), kept, "and makes it no row");
}

#[test]
fn an_issue_starts_in_a_worktree_named_after_it_with_an_agent_on_it() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let bare = clone.join(".bare");
    let github = "git@github.com:o/n.git";
    git(&bare, &["remote", "add", "upstream", github]);
    git(
        &bare,
        &["config", &format!("url.{}.insteadOf", up.display()), github],
    );
    host.gh.issue(7, "https://github.com/o/n/issues/7");
    let asked = host.home.path().join("claude-asked");
    let claude = format!(
        "printf '%s\\n' \"$@\" > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        asked.display()
    );
    script(&host.bin().join("claude"), &claude);

    let issue = clone.join("issue-7");
    assert_eq!(
        said(&started(host, &clone.join("main"), "#7", &[])),
        shown(&issue)
    );
    assert!(issue.join(".git").is_file(), "the issue's worktree is made");
    let agent = eventually("an agent starts on the issue", || {
        fs::read_to_string(&asked).ok()
    });
    assert_eq!(agent, "--\nTackle https://github.com/o/n/issues/7\n");
    let kept = |branch: &str| {
        let key = format!("branch.{branch}.lune-issue");
        let mut asked = std::process::Command::new("git");
        asked
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        let said = asked.arg("-C").arg(&bare).args(["config", "--get", &key]);
        let said = program::output(said).unwrap();
        String::from_utf8(said.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    };
    assert_eq!(kept("issue-7"), "https://github.com/o/n/issues/7");
    let opened = vec![issue.display().to_string()];
    let made = vec![("n".to_owned(), clone.display().to_string(), opened)];
    assert_eq!(folders(host), made, "only the issue's worktree opens");
    let terminals = || projects(host)[0].worktrees().unwrap()[0].terminals.len();
    assert_eq!(terminals(), 1);

    let link = "https://github.com/o/n/issues/7";
    assert_eq!(
        said(&started(host, &clone.join("main"), link, &[])),
        shown(&issue)
    );
    assert_eq!(
        (folders(host), terminals()),
        (made, 1),
        "no second agent starts on it"
    );
    let unknown = refused(&started(host, &clone.join("main"), "#8", &[]));
    assert!(unknown.starts_with("lune: gh issue view: "), "{unknown}");

    host.gh.issue(9, "https://github.com/o/n/issues/9");
    let nine = clone.join("issue-9");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "issue-9",
            "../issue-9",
            "main",
        ],
    );
    fs::remove_file(&asked).unwrap();
    assert_eq!(
        said(&started(host, &clone.join("main"), "#9", &[])),
        shown(&nine)
    );
    let agent = eventually("an agent starts in one not open", || {
        fs::read_to_string(&asked).ok()
    });
    assert_eq!(agent, "--\nTackle https://github.com/o/n/issues/9\n");
    assert_eq!(
        kept("issue-9"),
        "https://github.com/o/n/issues/9",
        "a worktree made before keeps the issue it is opened for"
    );
    let projects = projects(host);
    let mut held = projects.iter().flat_map(|it| it.worktrees().unwrap());
    let nine = nine.display().to_string();
    let there = held
        .find(|it| it.folder == nine)
        .expect("the worktree started opens");
    assert_eq!(
        there.terminals.len(),
        1,
        "with its agent as its one terminal"
    );
}

fn started_args(host: &Host, from: &Path, args: &[&str]) -> Output {
    let mut lune = host.vars().command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    program::output(&mut lune).unwrap()
}

#[test]
fn start_harness_overrides_issue_agent_without_changing_kept_harness_and_refuses_non_issues() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (bare, main, feat) = (clone.join(".bare"), clone.join("main"), clone.join("feat"));
    let github = "git@github.com:o/n.git";
    git(&bare, &["remote", "add", "upstream", github]);
    git(
        &bare,
        &["config", &format!("url.{}.insteadOf", up.display()), github],
    );
    let state = host.home.path().join(".local/state/lune");
    fs::create_dir_all(&state).unwrap();
    let agent_file = state.join("agent");
    fs::write(&agent_file, "claude\n").unwrap();

    for args in [
        &["start", "feat", "--harness", "agy"][..],
        &["start", "main", "--harness", "agy"][..],
        &["start", "https://github.com/o/n/pull/5", "--harness", "agy"][..],
    ] {
        let why = refused(&started_args(host, &main, args));
        assert!(
            why.contains("--harness applies only with --ship or to an issue"),
            "{args:?}: {why}"
        );
    }
    assert!(!feat.exists(), "refused --harness starts make no worktree");

    host.gh.issue(11, "https://github.com/o/n/issues/11");
    let asked = host.home.path().join("codex-asked");
    let codex = format!(
        "printf '%s\\n' \"$@\" > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        asked.display()
    );
    script(&host.bin().join("codex"), &codex);

    let issue = clone.join("issue-11");
    assert_eq!(
        said(&started_args(
            host,
            &main,
            &["start", "#11", "--harness", "codex"]
        )),
        shown(&issue)
    );
    let agent = eventually("codex starts on the issue", || {
        fs::read_to_string(&asked).ok()
    });
    assert_eq!(
        agent,
        format!(
            "-c=projects={{{}={{trust_level=\"trusted\"}}}}\n--\nTackle https://github.com/o/n/issues/11\n",
            serde_json::to_string(issue.to_str().unwrap()).unwrap()
        )
    );
    assert_eq!(
        fs::read_to_string(&agent_file).unwrap(),
        "claude\n",
        "CLI --harness applies to this start only"
    );
}

#[test]
fn launch_options_start_an_agent_on_a_branch_whether_or_not_it_is_open() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    let config = host.home.path().join(".config/lune");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "[agents.defaults.claude]\neffort = \"high\"\npermission_mode = \"full-access\"\n",
    )
    .unwrap();
    let asked = host.home.path().join("claude-asked");
    let claude = format!(
        "printf '%s\\n' \"$@\" > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        asked.display()
    );
    script(&host.bin().join("claude"), &claude);

    let start = |model: &str| {
        let args = [
            "start",
            "feat",
            "--harness",
            "claude",
            "--model",
            model,
            "--permission-mode",
            "supervised",
        ];
        assert_eq!(said(&started_args(host, &main, &args)), shown(&feat));
        let told = eventually("claude starts on the branch", || {
            fs::read_to_string(&asked).ok()
        });
        fs::remove_file(&asked).unwrap();
        told
    };
    let told =
        |model: &str| format!("--model\n{model}\n--effort\nhigh\n--permission-mode\ndefault\n");
    assert_eq!(start("opus"), told("opus"), "in the worktree it makes");
    assert_eq!(start("sonnet"), told("sonnet"), "and in the one it finds");
}

fn ship_clone(scratch: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(scratch, &up, &clone);
    let (bare, main) = (clone.join(".bare"), clone.join("main"));
    let github = "git@github.com:o/n.git";
    git(&bare, &["remote", "add", "upstream", github]);
    git(
        &bare,
        &["config", &format!("url.{}.insteadOf", up.display()), github],
    );
    (clone, main)
}

#[test]
fn a_default_ship_opens_only_its_step_and_keeps_the_worktree_between_runs() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let (clone, main) = ship_clone(&fs::canonicalize(scratch.path()).unwrap());
    let issue = clone.join("issue-12");
    host.gh.issue(12, "https://github.com/o/n/issues/12");
    script(&host.bin().join("claude"), "exec sleep 600\n");

    let start = || {
        assert_eq!(
            said(&started_args(host, &main, &["start", "#12", "--ship"])),
            shown(&issue)
        );
        let (row, active) = eventually("the ship step has its view", || {
            let kept = projects(host);
            let row = kept.first()?.worktrees()?.first()?;
            let view = row.flow.as_ref()?.active_view?;
            Some((row.clone(), view))
        });
        assert_eq!(row.listed_views.len(), 1, "{row:?}");
        assert_eq!(row.listed_views[0].id, active);
        assert_eq!(row.terminals.len(), 1);
        assert_eq!(row.terminals[0].id, active);
        assert_eq!(row.terminals[0].ship_log, Some(true));
        (row.id, active)
    };
    let (id, log) = start();
    said(&started_args(host, &issue, &["flow", "abort"]));
    eventually("the ship's log stays without a step", || {
        let kept = projects(host);
        let row = kept.first()?.worktrees()?.first()?;
        let views: Vec<u64> = row.listed_views.iter().map(|view| view.id).collect();
        let [terminal] = row.terminals.as_slice() else {
            return None;
        };
        assert_eq!(terminal.ship_log, Some(true));
        let runs = match &terminal.state {
            Some(luned::api::terminal::State::Running(running)) => running.command.as_deref(),
            _ => None,
        };
        (row.id == id && row.flow.is_none() && views == [log] && runs == Some("Ship log"))
            .then_some(())
    });
    assert_eq!(start(), (id, log));
}

#[test]
fn start_ship_harness_overrides_kept_harness_without_changing_it() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (clone, main) = ship_clone(&scratch);
    let state = host.home.path().join(".local/state/lune");
    fs::create_dir_all(&state).unwrap();
    let agent_file = state.join("agent");
    fs::write(&agent_file, "codex\n").unwrap();

    host.gh.issue(12, "https://github.com/o/n/issues/12");
    let agy = concat!(
        "printf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"conv-1041\",\"init\":{\"cwd\":\"/w\",\"permission_mode\":\"always-proceed\"}}'\n",
        "printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"conv-1041\",\"status\":\"SUCCESS\",\"response\":\"Done\\n\"}}'\n",
    );
    script(&host.bin().join("agy"), agy);

    let issue = clone.join("issue-12");
    assert_eq!(
        said(&started_args(
            host,
            &main,
            &[
                "start",
                "#12",
                "--ship",
                "--harness",
                "agy",
                "--effort",
                "high"
            ]
        )),
        shown(&issue)
    );
    let status = said(&started_args(host, &issue, &["flow", "status"]));
    assert!(status.contains("effort: high"), "{status}");
    let dir = issue.display().to_string();
    let flow_said = |what: &str| format!("flow {dir}: {what}");
    let log_path = state.join("lune.log");
    let log = eventually("the shipped flow runs its step on agy and pauses", || {
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        log.contains(&flow_said("Flow paused")).then_some(log)
    });
    assert!(
        log.contains(&flow_said(
            "default starts unattended from a prompt, on agy, through implement"
        )),
        "{log}"
    );
    assert_eq!(
        fs::read_to_string(&agent_file).unwrap(),
        "codex\n",
        "CLI --ship --harness does not overwrite the kept harness"
    );
}

#[test]
fn start_refuses_corrupt_agent_file_without_harness_override() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (bare, main, feat) = (clone.join(".bare"), clone.join("main"), clone.join("feat"));
    let github = "git@github.com:o/n.git";
    git(&bare, &["remote", "add", "upstream", github]);
    git(
        &bare,
        &["config", &format!("url.{}.insteadOf", up.display()), github],
    );
    let state = host.home.path().join(".local/state/lune");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("agent"), "opencode\n").unwrap();
    host.gh.issue(13, "https://github.com/o/n/issues/13");

    for args in [&["start", "#13"][..], &["start", "feat", "--ship"][..]] {
        let why = refused(&started_args(host, &main, args));
        assert!(
            why.contains("\"opencode\" is no harness lune knows"),
            "{args:?}: {why}"
        );
    }
    assert!(
        !clone.join("issue-13").exists() && !feat.exists(),
        "corrupt agent file refuses before creating any worktree"
    );
}

#[test]
fn a_ship_start_github_refuses_for_its_rate_limit_fails_saying_so_and_is_journaled() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (bare, main) = (clone.join(".bare"), clone.join("main"));
    let github = "git@github.com:o/n.git";
    git(&bare, &["remote", "add", "upstream", github]);
    git(
        &bare,
        &["config", &format!("url.{}.insteadOf", up.display()), github],
    );
    let resets = crate::flows::unix_now() + 600;
    host.gh.graphql_resets_at(resets);
    host.gh.limit_every_ask();
    let clock = lune_domain::flows::utc_clock(resets + luned::github_quota::RESET_SPARE_SECS);

    let link = "https://github.com/o/n/pull/1204";
    let ran = started_args(
        host,
        &main,
        &["start", link, "--ship", "--harness", "claude"],
    );
    let why = refused(&ran);
    assert!(
        String::from_utf8_lossy(&ran.stdout).is_empty(),
        "no folder is printed where no flow started"
    );
    assert!(
        why.starts_with(&format!("lune: no flow started on {link}: ")),
        "{why}"
    );
    assert!(why.contains("API rate limit already exceeded"), "{why}");
    assert!(
        why.ends_with(&format!(
            "GitHub's rate limit stops it until {clock} UTC, so start it again then"
        )),
        "{why}"
    );
    let events = crate::journal::journal(host.vars(), &["--kind", "flow_not_started"]);
    let [event] = events.as_slice() else {
        panic!("one flow_not_started is journaled: {events:?}");
    };
    let reason = event["reason"].as_str().unwrap();
    assert_eq!(format!("lune: {reason}"), why);
}

#[test]
fn a_linear_issue_starts_in_a_worktree_named_after_its_key_with_an_agent_on_it() {
    let owned = Owned::new();
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let bare = clone.join(".bare");
    let asked = host.home.path().join("claude-asked");
    let claude = format!(
        "printf '%s\\n' \"$@\" > {0}.part && mv {0}.part {0}\nexec sleep 600\n",
        asked.display()
    );
    script(&host.bin().join("claude"), &claude);

    let url = "https://linear.app/acme/issue/ENG-123/fix-login";
    let canonical = "https://linear.app/acme/issue/ENG-123";
    let issue = clone.join("eng-123");
    assert_eq!(
        said(&started(host, &clone.join("main"), url, &[])),
        shown(&issue)
    );
    assert!(
        issue.join(".git").is_file(),
        "the Linear issue's worktree is made"
    );
    let agent = eventually("an agent starts on the Linear issue", || {
        fs::read_to_string(&asked).ok()
    });
    assert_eq!(agent, format!("--\nTackle {canonical}\n"));

    let key = "branch.eng-123.lune-issue";
    let mut kept = std::process::Command::new("git");
    kept.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    let kept = program::output(kept.arg("-C").arg(&bare).args(["config", "--get", key])).unwrap();
    assert_eq!(
        String::from_utf8(kept.stdout).unwrap().trim_end(),
        canonical
    );

    let reported = eventually("luned reports the remembered Linear issue", || {
        host.host()
            .issues
            .into_iter()
            .find(|it| it.dir == issue.display().to_string())
    });
    let parsed = lune_protocol::github::Issue::of_api(&reported)
        .expect("reported Linear issue decodes off the wire");
    assert_eq!(parsed.url(), canonical);
    assert_eq!(parsed.label(), "ENG-123");
    assert!(
        host.gh.issue_states_asked().is_empty(),
        "gh issue view is never called for a Linear issue"
    );

    let collision = started(
        host,
        &clone.join("main"),
        "https://linear.app/beta/issue/ENG-123/other-workspace",
        &[],
    );
    assert!(
        !collision.status.success(),
        "a different workspace sharing key ENG-123 must not overwrite acme/ENG-123"
    );
    let stderr = String::from_utf8_lossy(&collision.stderr);
    assert!(
        stderr.contains("branch eng-123 already works on") && stderr.contains(canonical),
        "{stderr}"
    );
    let mut still_kept = std::process::Command::new("git");
    still_kept
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    let still_kept = program::output(
        still_kept
            .arg("-C")
            .arg(&bare)
            .args(["config", "--local", "--get", key]),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(still_kept.stdout).unwrap().trim_end(),
        canonical,
        "existing stored issue is untouched after collision refusal"
    );
}

#[test]
fn starting_a_ship_from_an_agent_session_leaves_focus_on_that_session() {
    const DRAIN_MAX: usize = 1024;
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (bare, main, feat) = (clone.join(".bare"), clone.join("main"), clone.join("feat"));
    let github = "git@github.com:o/n.git";
    git(&bare, &["remote", "add", "upstream", github]);
    git(
        &bare,
        &["config", &format!("url.{}.insteadOf", up.display()), github],
    );
    let made = project(host, &main, None);
    worktree(host, made, &main);
    let here = WorktreeId::of(projects(host)[0].worktrees().unwrap()[0].id).unwrap();

    let folder = folder_in(host.runtime.path()).unwrap();
    let (heard, hearing) = mpsc::channel();
    let size = Size::of(80, 24).unwrap();
    let at = Where::Here { runs_in: None };
    let mut show = luned::show(folder, at, here, size, false, move |it| {
        drop(heard.send(it));
    });
    let _ = show.ask_focus(FocusAsked::Open {
        beside: Beside::Alone,
        opens: command(&["sleep", "600"]),
    });
    let laid = eventually(
        "the layout lays out the agent session terminal",
        || match hearing.try_recv() {
            Ok(Heard::Laid { laid, .. }) if !laid.is_empty() => Some(laid),
            Ok(_) | Err(_) => None,
        },
    );
    let key = laid
        .focused()
        .and_then(luned::View::key)
        .expect("a terminal of the mux's");
    let inside = [
        ("LUNE_MUX_TERMINAL", key.id.to_string()),
        ("LUNE_MUX_TERMINAL_MADE", key.made.nanos().to_string()),
    ];

    host.gh.issue(1350, "https://github.com/o/n/issues/1350");
    let agy = concat!(
        "printf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"conv-1350\",\"init\":{\"cwd\":\"/w\",\"permission_mode\":\"always-proceed\"}}'\n",
        "printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"conv-1350\",\"status\":\"SUCCESS\",\"response\":\"Done\\n\"}}'\n",
    );
    script(&host.bin().join("agy"), agy);

    let issue = clone.join("issue-1350");
    let mut ship = host.vars().command(&LUNE);
    luned::local_git(&mut ship);
    ship.current_dir(&main)
        .args(["start", "#1350", "--ship", "--harness", "agy"])
        .envs(inside.iter().map(|(name, value)| (*name, value)));
    let shipped = program::output(&mut ship).unwrap();
    assert_eq!(said(&shipped), shown(&issue));
    let stderr = String::from_utf8_lossy(&shipped.stderr);
    assert!(
        !stderr.contains("no lune is on this terminal"),
        "ship does not try to bring focus: {stderr}"
    );

    let state = host.home.path().join(".local/state/lune");
    let log_path = state.join("lune.log");
    let dir = issue.display().to_string();
    let flow_said = format!("flow {dir}: default starts unattended from a prompt, on agy");
    eventually("the ship flow starts on the issue worktree", || {
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        log.contains(&flow_said).then_some(())
    });

    let mut sent_during_ship = Vec::new();
    let mut drained = false;
    for _ in 0..DRAIN_MAX {
        match hearing.try_recv() {
            Ok(Heard::Sent(to)) => sent_during_ship.push(to),
            Ok(_) => {}
            Err(_) => {
                drained = true;
                break;
            }
        }
    }
    assert!(drained, "mux events drain within {DRAIN_MAX} messages");
    assert!(
        sent_during_ship.is_empty(),
        "starting a ship must not move focus away from the agent session: {sent_during_ship:?}"
    );

    assert_eq!(said(&started(host, &main, "feat", &inside)), shown(&feat));
    let feat_id = projects(host)[0]
        .worktrees()
        .unwrap()
        .iter()
        .find(|wt| wt.folder == feat.display().to_string())
        .and_then(|wt| WorktreeId::of(wt.id))
        .expect("feat worktree is kept");
    let sent = eventually(
        "non-ship lune start still takes the focused client",
        || match hearing.try_recv() {
            Ok(Heard::Sent(to)) => Some(to),
            Ok(_) | Err(_) => None,
        },
    );
    assert_eq!(sent, feat_id);
}

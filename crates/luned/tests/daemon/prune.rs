use std::collections::BTreeSet;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use lune_domain::projects::Dir;
use lune_waits::eventually;
use luned::api::daemon_client::DaemonClient;
use luned::api::projects::Held;
use luned::api::{On, PrunesRequest};
use luned::program;
use luned::prunes::{self, Came, Deleting, Goes, Plan, Pruned, Pushed, RemoteBranch};
use serde_json::json;
use tonic::Code;

use crate::host::{Daemon, Host, LUNE, LUNED, PATIENT, answered, folder_in, start, start_as};
use crate::projects::{project, worktree};
use crate::remote::{FakeSsh, hosts, reached};
use crate::worktree::{cloned_as_wt, git};

const PLANNED: i32 = 3;

const GRAPHQL_CAPACITY: u32 = 40;
const BRANCHES_PER_BATCH_MAX: usize = 25;

fn said_by(dir: &Path, args: &[&str]) -> String {
    let mut git = std::process::Command::new("git");
    luned::local_git(&mut git);
    let said = program::output(git.arg("-C").arg(dir).args(args)).unwrap();
    assert!(
        said.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&said.stderr)
    );
    String::from_utf8(said.stdout).unwrap().trim().to_owned()
}

pub struct Repository {
    pub clone: PathBuf,
    pub up: PathBuf,
}

impl Repository {
    pub fn new(scratch: &Path) -> Self {
        let (up, clone) = (scratch.join("up"), scratch.join("n"));
        cloned_as_wt(scratch, &up, &clone);
        let bare = clone.join(".bare");
        let github = "git@github.com:o/n.git";
        git(&bare, &["config", "remote.origin.url", github]);
        git(
            &bare,
            &["config", &format!("url.{}.insteadOf", up.display()), github],
        );
        git(
            &bare,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        git(&bare, &["fetch", "-q", "origin"]);
        git(
            &bare,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        Repository { clone, up }
    }

    pub fn at(&self, name: &str) -> PathBuf {
        self.clone.join(name)
    }

    pub fn pushed(&self, name: &str) -> String {
        let (bare, at) = (self.clone.join(".bare"), self.at(name));
        git(
            &bare,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                name,
                &at.display().to_string(),
                "main",
            ],
        );
        git(&at, &["commit", "-q", "--allow-empty", "-m", name]);
        git(&at, &["push", "-q", "-u", "origin", name]);
        said_by(&at, &["rev-parse", "HEAD"])
    }

    fn on_origin(&self, name: &str) -> bool {
        let up = said_by(&self.up, &["for-each-ref", "--format=%(refname)"]);
        up.lines().any(|line| line == format!("refs/heads/{name}"))
    }

    fn on_clone(&self, name: &str) -> bool {
        let bare = self.clone.join(".bare");
        let heads = said_by(
            &bare,
            &["for-each-ref", "--format=%(refname)", "refs/heads"],
        );
        heads
            .lines()
            .any(|line| line == format!("refs/heads/{name}"))
    }
}

pub fn merged(number: u32, head: &str, author: &str) -> serde_json::Value {
    json!({
        "number": number,
        "state": "MERGED",
        "isDraft": false,
        "url": format!("https://github.com/o/n/pull/{number}"),
        "headRefOid": head,
        "author": { "id": "U", "is_bot": false, "login": author, "name": author },
        "headRepository": { "id": "R", "name": "n" },
        "headRepositoryOwner": { "id": "O", "login": "o" },
    })
}

pub fn serving(host: &Host, dir: &Path) -> (Daemon, u64) {
    serving_as(host, dir, host.vars().command(&LUNED))
}

fn serving_as(host: &Host, dir: &Path, luned: Command) -> (Daemon, u64) {
    let daemon = start_as(luned).unwrap();
    let made = project(host, dir, None);
    worktree(host, made, dir);
    let one = || (terminals(&host.host()) == 1).then_some(());
    eventually("the daemon holds a terminal there", one);
    (daemon, made)
}

fn terminals(host: &luned::api::Host) -> usize {
    let held = host
        .projects
        .as_ref()
        .and_then(|projects| projects.held.as_ref());
    let Some(Held::Kept(kept)) = held else {
        return 0;
    };
    let worktrees = kept
        .projects
        .iter()
        .flat_map(|project| project.worktrees().unwrap_or(&[]));
    worktrees.map(|worktree| worktree.terminals.len()).sum()
}

fn prune(host: &Host, from: &Path, repo: &Path, more: &[&str]) -> Output {
    let mut command = host.vars().command(&LUNE);
    command
        .current_dir(from)
        .args(["prune", "--repo"])
        .arg(repo)
        .args(more);
    answered(&mut command)
}

fn planned(said: &Output) -> (String, String) {
    let why = String::from_utf8_lossy(&said.stderr);
    assert_eq!(said.status.code(), Some(PLANNED), "{why}");
    let plan = why
        .split_once("--yes ")
        .and_then(|(_, after)| after.split_whitespace().next());
    let plan = plan
        .unwrap_or_else(|| panic!("a plan tells --yes its word: {why}"))
        .to_owned();
    (String::from_utf8(said.stdout.clone()).unwrap(), plan)
}

#[test]
fn it_lists_what_is_merged_at_its_head_and_deletes_only_that_once_told_yes() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");

    let mine = repository.pushed("mine");
    host.gh.open("mine", &merged(1, &mine, "me"));
    fs::create_dir_all(repository.at("mine").join("target/debug")).unwrap();
    fs::write(repository.at("mine").join("target/debug/built"), "binary").unwrap();
    fs::create_dir_all(repository.clone.join(".bare/info")).unwrap();
    fs::write(repository.clone.join(".bare/info/exclude"), "target/\n").unwrap();

    let theirs = repository.pushed("theirs");
    host.gh.open("theirs", &merged(2, &theirs, "them"));

    let moved_on = repository.pushed("moved-on");
    host.gh.open("moved-on", &merged(3, &moved_on, "me"));
    git(
        &repository.at("moved-on"),
        &["commit", "-q", "--allow-empty", "-m", "since"],
    );
    let since = said_by(&repository.at("moved-on"), &["rev-parse", "HEAD"]);
    git(&repository.at("moved-on"), &["push", "-q"]);
    git(
        &repository.at("moved-on"),
        &["reset", "-q", "--hard", &moved_on],
    );

    let renamed = repository.pushed("renamed");
    host.gh.open(
        "renamed",
        &merged(4, "0000000000000000000000000000000000000000", "me"),
    );
    assert_ne!(renamed, "0000000000000000000000000000000000000000");

    let changed = repository.pushed("changed");
    host.gh.open("changed", &merged(5, &changed, "me"));
    fs::write(repository.at("changed").join("new"), "not yet added").unwrap();

    let viewed = repository.pushed("viewed");
    host.gh.open("viewed", &merged(6, &viewed, "me"));

    let based = repository.pushed("based");
    host.gh.open("based", &merged(7, &based, "me"));
    host.gh.based_on("based", 70);

    let lasting = repository.pushed("lasting");
    host.gh.open("lasting", &merged(12, &lasting, "me"));
    host.gh.merged_into("lasting", 120);

    let from = repository.pushed("from");
    host.gh.open("from", &merged(8, &from, "me"));

    let locked = repository.pushed("locked");
    host.gh.open("locked", &merged(9, &locked, "me"));
    git(
        &repository.clone.join(".bare"),
        &[
            "worktree",
            "lock",
            &repository.at("locked").display().to_string(),
        ],
    );

    let main = said_by(&repository.at("main"), &["rev-parse", "HEAD"]);
    host.gh.open("main", &merged(10, &main, "me"));

    repository.pushed("open");
    let open = json!({ "number": 11, "state": "OPEN", "isDraft": false, "url": "https://github.com/o/n/pull/11" });
    host.gh.open("open", &open);

    repository.pushed("no-pull");

    let _serving = serving(&host, &repository.at("viewed"));

    let asked = prune(&host, &repository.at("from"), &repository.at("main"), &[]);
    let (said, plan) = planned(&asked);
    let lines: Vec<&str> = said.lines().collect();
    let wanted = [
        "keep changed !5: it has modified or untracked files: new",
        "keep from !8: a lune runs from it",
        "keep locked !9: it is locked",
        "keep main !10: it is the default branch",
        "keep viewed !6: it has a view",
        "keep renamed !4: its HEAD is not its pull request's head",
        "keep based !7: !70 is based on it",
    ];
    for keep in wanted {
        assert!(lines.contains(&keep), "{keep:?} in {said}");
    }
    let goes: Vec<&&str> = lines
        .iter()
        .filter(|line| line.starts_with("delete "))
        .collect();
    assert_eq!(goes.len(), 4, "{said}");
    let line_of = |name: &str| {
        let starts = format!("delete {name:<8}");
        **goes
            .iter()
            .find(|line| line.starts_with(&starts))
            .unwrap_or_else(|| panic!("{name} in {said}"))
    };
    assert!(
        line_of("mine").ends_with("branch mine, and mine on origin"),
        "{said}"
    );
    assert!(line_of("mine").contains(" !1  "), "{said}");
    assert!(
        line_of("theirs")
            .ends_with("what is pushed of it stays: someone else wrote its pull request"),
        "{said}"
    );
    assert!(
        line_of("moved-on")
            .ends_with("what is pushed of it stays: origin has it at another commit"),
        "{said}"
    );
    assert!(
        line_of("lasting").ends_with("what is pushed of it stays: !120 was merged into it"),
        "{said}"
    );
    assert!(!said.contains("open"), "{said}");
    assert!(!said.contains("no-pull"), "{said}");
    assert!(
        repository.at("mine").exists(),
        "it deleted before it was told yes"
    );

    let told = prune(
        &host,
        &repository.at("from"),
        &repository.at("main"),
        &["--yes", &plan],
    );
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    let printed = String::from_utf8(told.stdout).unwrap();
    for name in ["mine", "theirs", "moved-on", "lasting"] {
        assert!(printed.contains(&format!("deleted {name}\n")), "{printed}");
        assert!(!repository.at(name).exists(), "{name} stays");
        assert!(!repository.on_clone(name), "{name}'s branch stays");
    }
    assert!(!repository.on_origin("mine"));
    assert!(
        repository.on_origin("theirs"),
        "it deleted someone else's branch"
    );
    assert!(
        repository.on_origin("lasting"),
        "it deleted a branch another was merged into"
    );
    assert_eq!(
        said_by(&repository.up, &["rev-parse", "refs/heads/moved-on"]),
        since,
        "it deleted a branch origin moved on from"
    );
    for name in [
        "changed", "from", "locked", "main", "viewed", "renamed", "based", "open", "no-pull",
    ] {
        assert!(repository.at(name).join(".git").is_file(), "{name} went");
        assert!(repository.on_clone(name), "{name}'s branch went");
    }
    let once_more = prune(&host, &repository.at("from"), &repository.at("main"), &[]);
    assert!(
        once_more.status.success(),
        "{}",
        String::from_utf8_lossy(&once_more.stderr)
    );
    let why = String::from_utf8_lossy(&once_more.stderr);
    assert!(why.contains("n has no merged worktree to delete"), "{why}");
}

#[test]
fn a_plan_that_changed_deletes_nothing_and_says_the_new_one() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    for name in ["one", "two"] {
        let head = repository.pushed(name);
        host.gh.open(name, &merged(1, &head, "me"));
    }
    let (_daemon, made) = serving(&host, &repository.at("main"));
    let (_, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));

    worktree(&host, made, &repository.at("one"));
    let two = || (terminals(&host.host()) == 2).then_some(());
    eventually("the daemon holds the new terminal", two);
    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    let (said, now) = planned(&told);
    assert_ne!(now, plan);
    assert!(said.contains("keep one !1: it has a view"), "{said}");
    assert!(said.contains("delete two"), "{said}");
    let why = String::from_utf8_lossy(&told.stderr);
    assert!(why.contains("told yes to another plan"), "{why}");
    assert!(
        repository.at("one").exists() && repository.at("two").exists(),
        "it deleted"
    );
}

#[test]
fn it_deletes_nothing_while_no_luned_says_where_the_views_are() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    let said = prune(&host, &scratch, &repository.at("main"), &["--yes", "0"]);
    let why = String::from_utf8_lossy(&said.stderr);
    assert_eq!(said.status.code(), Some(1), "{why}");
    assert!(
        why.contains("cannot tell where the views are, so it deletes nothing"),
        "{why}"
    );
    assert_eq!(host.gh.asked(), [] as [String; 0]);
    assert!(repository.at("one").exists());
}

#[test]
fn it_deletes_nothing_while_a_pi_file_it_cannot_read_could_be_in_any_worktree() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    let _serving = serving(&host, &repository.at("main"));
    let pi = crate::agents::process(None);
    let file = host
        .runtime
        .path()
        .join(format!("lune/pi/{}.json", pi.pid()));
    fs::write(&file, "{").unwrap();
    eventually("the file is unread", || {
        (host.host().unread == 1).then_some(())
    });

    let said = prune(&host, &scratch, &repository.at("main"), &[]);
    let why = String::from_utf8_lossy(&said.stderr);
    assert_eq!(said.status.code(), Some(1), "{why}");
    let refused = format!(
        "cannot tell where the views are, so it deletes nothing: luned cannot read pi's status \
         file of agent {}, which runs in no terminal",
        pi.pid()
    );
    assert!(why.contains(&refused), "{why}");
    assert!(repository.at("one").exists());
}

#[test]
fn a_directory_in_no_repository_says_so() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let _daemon = start(host.vars()).unwrap();
    let said = prune(&host, &scratch, &scratch, &[]);
    let why = String::from_utf8_lossy(&said.stderr);
    assert_eq!(said.status.code(), Some(1), "{why}");
    assert!(why.contains("is in no repository"), "{why}");
}

#[test]
fn a_worktree_git_refuses_stays_and_the_others_go() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let other = repository.pushed("plain");
    host.gh.open("plain", &merged(1, &other, "me"));
    let before = repository.pushed("held");
    let at = repository.at("held");
    git(
        &at,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &repository.up.display().to_string(),
            "sub",
        ],
    );
    git(&at, &["commit", "-q", "-m", "sub"]);
    let head = said_by(&at, &["rev-parse", "HEAD"]);
    git(&at, &["push", "-q"]);
    assert_ne!(head, before);
    host.gh.open("held", &merged(2, &head, "me"));
    let _serving = serving(&host, &repository.at("main"));
    let (_, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    let why = String::from_utf8_lossy(&told.stderr);
    assert_eq!(told.status.code(), Some(1), "{why}");
    assert!(why.contains("held stays: "), "{why}");
    assert!(why.contains("submodules"), "{why}");
    assert!(!repository.at("plain").exists());
    assert!(at.exists());
    assert!(repository.on_clone("held"));
    assert!(!repository.on_origin("held"));
    assert!(!repository.on_origin("plain"));
    let (said, _) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("branch held\n"), "{said}");
}

#[test]
fn a_far_branch_it_could_not_delete_keeps_its_worktree_to_try_again() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    git(&repository.up, &["config", "receive.denyDeletes", "true"]);
    let _serving = serving(&host, &repository.at("main"));

    let (_, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    let why = String::from_utf8_lossy(&told.stderr);
    assert_eq!(told.status.code(), Some(1), "{why}");
    assert!(
        why.contains("one stays: its branch on origin stays: "),
        "{why}"
    );
    assert!(
        repository.at("one").join(".git").is_file(),
        "the worktree went: {why}"
    );
    assert!(repository.on_clone("one") && repository.on_origin("one"));

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("branch one, and one on origin"), "{said}");
    git(
        &repository.up,
        &["config", "--unset", "receive.denyDeletes"],
    );
    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    assert!(!repository.at("one").exists());
    assert!(!repository.on_clone("one") && !repository.on_origin("one"));
}

#[test]
fn in_the_ask_box_a_plan_takes_its_yes_only_in_the_next_turn() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    let _serving = serving(&host, &repository.at("main"));
    let in_turn = |vars: &[(&str, &str)], more: &[&str]| {
        let mut command = host.vars().command(&LUNE);
        command
            .current_dir(&scratch)
            .args(["prune", "--repo"])
            .arg(repository.at("main"))
            .args(more);
        for (name, value) in vars {
            command.env(name, value);
        }
        answered(&mut command)
    };
    let first = [("LUNE_TURN", "00000000000000aa")];
    let second = [
        ("LUNE_TURN", "00000000000000bb"),
        ("LUNE_TURN_BEFORE", "00000000000000aa"),
    ];
    let (_, plan) = planned(&in_turn(&first, &[]));
    let same_turn = in_turn(&first, &["--yes", &plan]);
    assert_eq!(same_turn.status.code(), Some(PLANNED));
    let why = String::from_utf8_lossy(&same_turn.stderr);
    assert!(why.contains("only in the turn after"), "{why}");
    assert!(repository.at("one").exists());
    let next = in_turn(&second, &["--yes", &plan]);
    assert!(
        next.status.success(),
        "{}",
        String::from_utf8_lossy(&next.stderr)
    );
    assert!(!repository.at("one").exists());
}

#[test]
fn a_branch_that_pushes_to_the_default_under_another_name_stays() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let bare = repository.clone.join(".bare");
    let head = said_by(&repository.at("main"), &["rev-parse", "HEAD"]);
    let pushes_to = |branch: &str, there: &str| {
        let at = repository.at(branch).display().to_string();
        git(&bare, &["worktree", "add", "-q", "-b", branch, &at, "main"]);
        let refspec = format!("refs/heads/{branch}:refs/heads/{there}");
        git(&bare, &["config", "--add", "remote.origin.push", &refspec]);
        git(
            &bare,
            &["config", &format!("branch.{branch}.remote"), "origin"],
        );
        let merge = format!("refs/heads/{there}");
        git(
            &bare,
            &["config", &format!("branch.{branch}.merge"), &merge],
        );
    };
    pushes_to("my-main", "main");
    pushes_to("my-dev", "dev");
    git(
        &bare,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/dev",
        ],
    );
    host.gh.open("my-main", &merged(1, &head, "me"));
    host.gh.open("my-dev", &merged(2, &head, "me"));
    let _serving = serving(&host, &repository.at("main"));

    let said = prune(&host, &scratch, &repository.at("main"), &[]);
    let listed = String::from_utf8_lossy(&said.stdout);
    assert!(
        said.status.success(),
        "{listed}{}",
        String::from_utf8_lossy(&said.stderr)
    );
    assert!(
        listed.contains("keep my-main !1: it is the default branch"),
        "{listed}"
    );
    assert!(
        listed.contains("keep my-dev !2: it is the default branch"),
        "{listed}"
    );
    assert!(!listed.contains("delete "), "{listed}");
}

#[test]
fn a_branch_that_is_the_default_of_a_remote_never_fetched_stays() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let bare = repository.clone.join(".bare");
    let head = repository.pushed("dev");
    host.gh.open("dev", &merged(1, &head, "me"));
    git(&repository.up, &["symbolic-ref", "HEAD", "refs/heads/dev"]);
    git(
        &bare,
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    let _serving = serving(&host, &repository.at("main"));

    let said = prune(&host, &scratch, &repository.at("main"), &[]);
    let listed = String::from_utf8_lossy(&said.stdout);
    assert!(
        said.status.success(),
        "{listed}{}",
        String::from_utf8_lossy(&said.stderr)
    );
    assert!(
        listed.contains("keep dev !1: it is the default branch"),
        "{listed}"
    );

    git(&bare, &["config", "remote.origin.url", "/nowhere"]);
    let said = prune(&host, &scratch, &repository.at("main"), &[]);
    let listed = String::from_utf8_lossy(&said.stdout);
    assert_eq!(said.status.code(), Some(1), "{listed}");
    assert!(listed.contains("keep dev: git ls-remote"), "{listed}");
    assert!(!listed.contains("delete "), "{listed}");
    assert!(repository.at("dev").exists());
}

#[test]
fn an_untracked_file_keeps_its_worktree_whatever_git_is_set_to_show() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    fs::write(repository.at("one").join("new"), "not yet added").unwrap();
    git(
        &repository.clone.join(".bare"),
        &["config", "status.showUntrackedFiles", "no"],
    );
    let _serving = serving(&host, &repository.at("main"));

    let said = prune(&host, &scratch, &repository.at("main"), &[]);
    let listed = String::from_utf8_lossy(&said.stdout);
    assert!(
        listed.contains("keep one !1: it has modified or untracked files"),
        "{listed}"
    );
    assert!(
        said.status.success(),
        "{}",
        String::from_utf8_lossy(&said.stderr)
    );
}

#[test]
fn a_worktree_with_another_in_it_stays_until_that_one_has_gone() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("outer");
    host.gh.open("outer", &merged(1, &head, "me"));
    let bare = repository.clone.join(".bare");
    fs::create_dir_all(bare.join("info")).unwrap();
    fs::write(bare.join("info/exclude"), ".claude/\n").unwrap();
    let inner = repository.at("outer").join(".claude/worktrees/inner");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "inner",
            &inner.display().to_string(),
            "main",
        ],
    );
    fs::write(inner.join("new"), "not yet added").unwrap();
    let _serving = serving(&host, &repository.at("main"));

    let said = prune(&host, &scratch, &repository.at("main"), &[]);
    let listed = String::from_utf8_lossy(&said.stdout);
    assert!(
        listed.contains("keep outer !1: another worktree is in it"),
        "{listed}"
    );
    assert!(
        said.status.success(),
        "{}",
        String::from_utf8_lossy(&said.stderr)
    );

    fs::remove_dir_all(&inner).unwrap();
    let (said, _) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("delete outer"), "{said}");
}

#[test]
fn a_plan_does_not_need_the_directory_it_runs_in() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    let gone = scratch.join("gone");
    fs::create_dir(&gone).unwrap();
    let mut from_there = host.vars().command(&LUNED);
    from_there.current_dir(&gone);
    let main = repository.at("main").display().to_string();
    let _serving = serving_as(&host, &repository.at("main"), from_there);
    fs::remove_dir(&gone).unwrap();

    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon: DaemonClient<_> = luned::connect(&folder, PATIENT).await.unwrap();
        let main = Dir::parse(&main).unwrap();
        let asked = prunes::asked(None, &main);
        let answer = daemon
            .prunes(asked)
            .await
            .unwrap()
            .into_inner()
            .message()
            .await;
        let plan = Plan::try_from(answer.unwrap().unwrap()).unwrap();
        let goes: Vec<&str> = plan.goes.iter().map(|goes| goes.branch.as_str()).collect();
        assert_eq!(goes, ["one"]);
    });
}

fn a_lune_in(host: &Host, dir: &Path) -> Child {
    let mut command = host.vars().command(&LUNE);
    command
        .current_dir(dir)
        .arg("bridge")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = program::spawn(&mut command).unwrap();
    let mut said = [0; 6];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut said)
        .expect("the lune says luned answers");
    assert_eq!(&said, b"luned\n");
    child
}

#[test]
fn a_plan_keeps_each_worktree_a_lune_runs_from_and_not_luned_s() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    let head = repository.pushed("two");
    host.gh.open("two", &merged(2, &head, "me"));
    let mut from_one = host.vars().command(&LUNED);
    from_one.current_dir(repository.at("one"));
    let _serving = serving_as(&host, &repository.at("main"), from_one);

    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon: DaemonClient<_> = luned::connect(&folder, PATIENT).await.unwrap();
        let main = Dir::parse(&repository.at("main").display().to_string()).unwrap();
        let answer = daemon.prunes(prunes::asked(None, &main)).await;
        let all = Plan::try_from(
            answer
                .unwrap()
                .into_inner()
                .message()
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let goes: Vec<&str> = all.goes.iter().map(|goes| goes.branch.as_str()).collect();
        assert_eq!(goes, ["one", "two"], "luned's own directory keeps nothing");

        let mut lune = a_lune_in(&host, &repository.at("two"));
        let answer = daemon.prunes(prunes::asked(None, &main)).await;
        let plan = Plan::try_from(
            answer
                .unwrap()
                .into_inner()
                .message()
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let goes: Vec<&str> = plan.goes.iter().map(|goes| goes.branch.as_str()).collect();
        assert_eq!(goes, ["one"]);
        let kept: Vec<(&str, &str)> = plan
            .kept
            .iter()
            .map(|kept| (kept.folder.as_str(), kept.why.as_str()))
            .collect();
        let two = repository.at("two").display().to_string();
        assert_eq!(kept, [(two.as_str(), "a lune runs from it")]);

        let told = prunes::told(None, &main, &all.deletes());
        let answer = daemon
            .prune(told)
            .await
            .unwrap()
            .into_inner()
            .message()
            .await;
        let pruned = prunes::pruned_of(answer.unwrap().unwrap()).unwrap();
        lune.kill().unwrap();
        lune.wait().unwrap();
        let Pruned::Changed(now) = pruned else {
            panic!("it deleted the worktree a lune runs from: {pruned:?}");
        };
        assert_eq!(now.deletes(), plan.deletes());
    });
    assert!(repository.at("one").exists(), "it deleted one");
    assert!(repository.at("two").exists(), "it deleted two");
}

#[test]
fn the_daemon_deletes_only_what_it_would_plan_itself() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    repository.pushed("wip");
    git(
        &repository.at("wip"),
        &["commit", "-q", "--allow-empty", "-m", "unpushed"],
    );
    let unpushed = said_by(&repository.at("wip"), &["rev-parse", "HEAD"]);
    let head = repository.pushed("one");
    host.gh.open("one", &merged(1, &head, "me"));
    git(&repository.up, &["branch", "other", &head]);
    let _serving = serving(&host, &repository.at("main"));

    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon: DaemonClient<_> = luned::connect(&folder, PATIENT).await.unwrap();
        let main = Dir::parse(&repository.at("main").display().to_string()).unwrap();
        let deleting = |name: &str, head: &str, remote: Option<&str>| Deleting {
            folder: Dir::parse(&repository.at(name).display().to_string()).unwrap(),
            branch: prunes::ShortBranch::parse(name).unwrap(),
            head: lune_domain::flows::GitOid::parse(head).unwrap(),
            number: lune_protocol::github::PullNumber::of(1).unwrap(),
            remote: remote.map(|branch| RemoteBranch {
                remote: prunes::RemoteName::parse("origin").unwrap(),
                branch: prunes::ShortBranch::parse(branch).unwrap(),
            }),
        };
        for agreed in [
            vec![deleting("wip", &unpushed, None)],
            vec![deleting("one", &head, Some("other"))],
            vec![
                deleting("one", &head, Some("one")),
                deleting("wip", &unpushed, None),
            ],
        ] {
            let agreed: BTreeSet<Deleting> = agreed.into_iter().collect();
            let told = prunes::told(None, &main, &agreed);
            let answer = daemon
                .prune(told)
                .await
                .unwrap()
                .into_inner()
                .message()
                .await;
            let pruned = prunes::pruned_of(answer.unwrap().unwrap()).unwrap();
            let Pruned::Changed(plan) = pruned else {
                panic!("it deleted {agreed:?}: {pruned:?}");
            };
            assert_eq!(
                plan.deletes(),
                BTreeSet::from([deleting("one", &head, Some("one"))])
            );
        }
    });
    assert!(
        repository.at("wip").join(".git").is_file(),
        "it deleted a worktree it did not list"
    );
    assert!(
        repository.on_clone("wip"),
        "it deleted a branch with an unpushed commit"
    );
    assert!(repository.at("one").join(".git").is_file());
    assert!(repository.on_origin("one") && repository.on_origin("other"));
}

#[test]
fn a_branch_on_a_remote_that_is_not_where_its_head_is_stays() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    let head = repository.pushed("on-fork");
    let mut said = merged(1, &head, "me");
    said["headRepositoryOwner"]["login"] = json!("me");
    host.gh.open("on-fork", &said);
    let head = repository.pushed("fork-gone");
    let mut said = merged(2, &head, "me");
    said["headRepository"] = json!(null);
    said["headRepositoryOwner"] = json!(null);
    host.gh.open("fork-gone", &said);
    let head = repository.pushed("own");
    host.gh.open("own", &merged(3, &head, "me"));
    let _serving = serving(&host, &repository.at("main"));

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    let not_there = "branch on-fork; what is pushed of it stays: origin is not where its pull \
                     request's head is";
    assert!(said.contains(not_there), "{said}");
    let gone = "branch fork-gone; what is pushed of it stays: its pull request's head repository \
                has gone";
    assert!(said.contains(gone), "{said}");
    assert!(said.contains("branch own, and own on origin"), "{said}");

    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    for name in ["on-fork", "fork-gone", "own"] {
        assert!(!repository.at(name).exists(), "{name} stays");
        assert!(!repository.on_clone(name), "{name}'s branch stays");
    }
    assert!(
        repository.on_origin("on-fork"),
        "it deleted another repository's branch"
    );
    assert!(
        repository.on_origin("fork-gone"),
        "it deleted another repository's branch"
    );
    assert!(!repository.on_origin("own"));
}

#[test]
fn what_was_agreed_goes_in_whatever_order_it_is_told() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    for name in ["one", "two"] {
        let head = repository.pushed(name);
        host.gh.open(name, &merged(1, &head, "me"));
    }
    let _serving = serving(&host, &repository.at("main"));

    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon: DaemonClient<_> = luned::connect(&folder, PATIENT).await.unwrap();
        let main = Dir::parse(&repository.at("main").display().to_string()).unwrap();
        let asked = prunes::asked(None, &main);
        let answer = daemon
            .prunes(asked)
            .await
            .unwrap()
            .into_inner()
            .message()
            .await;
        let plan = Plan::try_from(answer.unwrap().unwrap()).unwrap();
        let mut told = prunes::told(None, &main, &plan.deletes());
        told.agreed.reverse();
        let answer = daemon
            .prune(told)
            .await
            .unwrap()
            .into_inner()
            .message()
            .await;
        let pruned = prunes::pruned_of(answer.unwrap().unwrap()).unwrap();
        let Pruned::Went(outcomes) = pruned else {
            panic!("it took the same plan for another: {pruned:?}");
        };
        assert!(
            outcomes.iter().all(|outcome| outcome.came == Came::Gone),
            "{outcomes:?}"
        );
    });
    assert!(!repository.at("one").exists() && !repository.at("two").exists());
}

#[test]
fn a_pull_request_open_on_the_parent_keeps_a_worktree_merged_on_the_fork() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    host.gh.fork_of("parent", "n");
    let parent = "github.com/parent/n";
    let on_parent = |number: u32, state: &str, head: &str| {
        let mut said = merged(number, head, "me");
        said["state"] = json!(state);
        said["url"] = json!(format!("https://github.com/parent/n/pull/{number}"));
        said
    };
    let open = repository.pushed("open-there");
    host.gh.open("open-there", &merged(1, &open, "me"));
    host.gh
        .open_in(parent, "open-there", &on_parent(10, "OPEN", &open));
    let draft = repository.pushed("draft-there");
    host.gh.open("draft-there", &merged(2, &draft, "me"));
    let mut said = on_parent(20, "OPEN", &draft);
    said["isDraft"] = json!(true);
    host.gh.open_in(parent, "draft-there", &said);
    let closed = repository.pushed("closed-there");
    host.gh.open("closed-there", &merged(3, &closed, "me"));
    host.gh
        .open_in(parent, "closed-there", &on_parent(30, "CLOSED", &closed));
    let merged_there = repository.pushed("merged-there");
    host.gh.open_in(
        parent,
        "merged-there",
        &on_parent(40, "MERGED", &merged_there),
    );
    let _serving = serving(&host, &repository.at("main"));

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(
        said.contains("keep open-there !1: !10 is open on its parent"),
        "{said}"
    );
    assert!(
        said.contains("keep draft-there !2: !20 is open on its parent"),
        "{said}"
    );
    assert!(said.contains("delete closed-there"), "{said}");
    assert!(said.contains("delete merged-there"), "{said}");

    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    for name in ["open-there", "draft-there"] {
        assert!(repository.at(name).join(".git").is_file(), "{name} went");
        assert!(
            repository.on_clone(name) && repository.on_origin(name),
            "{name}'s branch went"
        );
    }
    for name in ["closed-there", "merged-there"] {
        assert!(!repository.at(name).exists(), "{name} stays");
    }
}

#[test]
fn a_far_row_lists_and_deletes_on_its_own_machine() {
    let here = Host::new();
    let far = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    far.gh.api("me\n");
    let head = repository.pushed("one");
    far.gh.open("one", &merged(1, &head, "me"));
    let head = repository.pushed("viewed");
    far.gh.open("viewed", &merged(2, &head, "me"));
    let _serving = serving(&far, &repository.at("viewed"));
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |far| {
        let kept = far
            .projects
            .as_ref()
            .and_then(|projects| projects.held.as_ref());
        matches!(kept, Some(Held::Kept(kept)) if !kept.projects.is_empty())
    });

    let folder = folder_in(here.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon: DaemonClient<_> = luned::connect(&folder, PATIENT).await.unwrap();
        let on = || {
            Some(On {
                destination: "far".to_owned(),
            })
        };
        let main = Dir::parse(&repository.at("main").display().to_string()).unwrap();
        let asked = prunes::asked(on(), &main);
        let answer = daemon
            .prunes(asked)
            .await
            .unwrap()
            .into_inner()
            .message()
            .await;
        let plan = Plan::try_from(answer.unwrap().unwrap()).unwrap();
        let goes: Vec<&str> = plan.goes.iter().map(|goes| goes.branch.as_str()).collect();
        assert_eq!(goes, ["one"]);
        assert_eq!(plan.kept[0].why, "it has a view");
        let Goes { pushed, .. } = &plan.goes[0];
        let origin = Pushed::Goes(RemoteBranch {
            remote: prunes::RemoteName::parse("origin").unwrap(),
            branch: prunes::ShortBranch::parse("one").unwrap(),
        });
        assert_eq!(pushed, &origin);
        assert_eq!(here.gh.asked(), [] as [String; 0]);

        let told = prunes::told(on(), &main, &plan.deletes());
        let answer = daemon
            .prune(told)
            .await
            .unwrap()
            .into_inner()
            .message()
            .await;
        let pruned = prunes::pruned_of(answer.unwrap().unwrap()).unwrap();
        let Pruned::Went(outcomes) = pruned else {
            panic!("it deleted nothing: {pruned:?}");
        };
        assert!(
            outcomes.iter().all(|outcome| outcome.came == Came::Gone),
            "{outcomes:?}"
        );
        assert!(!repository.at("one").exists());
        assert!(!repository.on_origin("one"));
        assert!(repository.at("viewed").exists());

        let relative = PrunesRequest {
            on: on(),
            dir: "n/main".to_owned(),
        };
        let refused = daemon.prunes(relative).await.unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
    });
}

#[test]
fn more_worktrees_than_the_budget_go_in_one_pass_from_batches() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    host.gh.repository("o", "n", None);
    let main = said_by(&repository.at("main"), &["rev-parse", "HEAD"]);
    host.gh
        .batch("o/n", "main", &[merged(400, &main, "me")], [None, None]);

    let names: Vec<String> = (1..=GRAPHQL_CAPACITY + 1)
        .map(|at| format!("wt-{at:02}"))
        .collect();
    for (number, name) in (1..).zip(&names) {
        let head = repository.pushed(name);
        host.gh
            .batch("o/n", name, &[merged(number, &head, "me")], [None, None]);
    }
    let head = repository.pushed("based-open");
    let based = [Some(201), Some(202)];
    host.gh
        .batch("o/n", "based-open", &[merged(200, &head, "me")], based);
    let head = repository.pushed("based-merged");
    let based = [None, Some(301)];
    host.gh
        .batch("o/n", "based-merged", &[merged(300, &head, "me")], based);
    let _serving = serving(&host, &repository.at("main"));

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(!said.contains("rate limit"), "{said}");
    assert!(!said.contains("!400"), "{said}");
    assert!(
        said.contains("keep based-open !200: !201 is based on it"),
        "{said}"
    );
    assert!(said.contains("!301 was merged into it"), "{said}");
    let deletes = said.lines().filter(|line| line.starts_with("delete "));
    assert_eq!(deletes.count(), names.len() + 1, "{said}");

    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    for name in &names {
        assert!(!repository.at(name).exists(), "{name} stays");
        assert!(!repository.on_clone(name), "{name} stays on the clone");
        assert!(!repository.on_origin(name), "{name} stays on origin");
    }
    assert!(repository.at("based-open").join(".git").is_file());
    assert!(!repository.at("based-merged").exists());
    assert!(repository.on_origin("based-merged"));

    let batches = (names.len() + 3).div_ceil(BRANCHES_PER_BATCH_MAX);
    let plans = 3;
    assert_eq!(host.gh.batched().len(), plans * batches);
    assert_eq!(host.gh.based_asked(), [] as [String; 0]);
    let asked = host.gh.asked();
    assert!(asked.iter().all(|branch| branch == "main"), "{asked:?}");
}

#[test]
fn a_batch_of_the_parent_keeps_what_is_open_there_and_takes_what_merged_there() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    host.gh.repository("o", "n", Some(("parent", "n")));
    host.gh.batches("parent", "n");
    let none = [None, None];
    let on_parent = |number: u32, state: &str, head: &str| {
        let mut said = merged(number, head, "me");
        said["state"] = json!(state);
        said["url"] = json!(format!("https://github.com/parent/n/pull/{number}"));
        said
    };
    let open = repository.pushed("open-there");
    host.gh
        .batch("o/n", "open-there", &[merged(1, &open, "me")], none);
    let there = [on_parent(10, "OPEN", &open)];
    host.gh.batch("parent/n", "open-there", &there, none);
    let closed = repository.pushed("closed-there");
    host.gh
        .batch("o/n", "closed-there", &[merged(2, &closed, "me")], none);
    let there = [on_parent(20, "CLOSED", &closed)];
    host.gh.batch("parent/n", "closed-there", &there, none);
    let merged_there = repository.pushed("merged-there");
    let there = [on_parent(30, "MERGED", &merged_there)];
    host.gh.batch("parent/n", "merged-there", &there, none);
    let _serving = serving(&host, &repository.at("main"));

    let (said, _) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(
        said.contains("keep open-there !1: !10 is open on its parent"),
        "{said}"
    );
    assert!(said.contains("delete closed-there  !2"), "{said}");
    assert!(said.contains("delete merged-there  !30"), "{said}");
    let batched = host.gh.batched();
    let [own, parent] = batched.as_slice() else {
        panic!("one batch for each repository: {batched:?}");
    };
    assert!(own.starts_with("o/n ") && parent.starts_with("parent/n "));
    let asked = host.gh.asked();
    assert!(
        asked.iter().all(|branch| !branch.contains("there")),
        "{asked:?}"
    );
}

#[test]
fn a_branch_pushed_to_another_repository_than_gh_reads_is_asked_about_alone() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    host.gh.repository("upstream", "n", None);
    let head = repository.pushed("fix");
    host.gh.open("fix", &merged(1, &head, "me"));
    let _serving = serving(&host, &repository.at("main"));

    let (said, _) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("delete fix  !1"), "{said}");
    assert_eq!(host.gh.batched(), ["upstream/n main"]);
    assert_eq!(host.gh.based_asked(), ["github.com/o/n fix"]);
}

#[test]
fn a_pull_request_based_on_a_branch_since_the_plan_keeps_its_worktree() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");
    host.gh.repository("o", "n", None);
    let head = repository.pushed("one");
    let heads = [merged(1, &head, "me")];
    host.gh.batch("o/n", "one", &heads, [None, None]);
    let _serving = serving(&host, &repository.at("main"));

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("delete one"), "{said}");
    host.gh.batch("o/n", "one", &heads, [Some(2), None]);
    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    let said = String::from_utf8_lossy(&told.stdout);
    assert!(said.contains("keep one !1: !2 is based on it"), "{said}");
    assert!(repository.at("one").exists() && repository.on_origin("one"));
}

#[test]
fn lune_prune_uses_the_same_ignored_file_rules_and_project_config() {
    use std::os::unix::fs::PermissionsExt as _;

    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let repository = Repository::new(&scratch);
    host.gh.api("me\n");

    let bare = repository.clone.join(".bare");
    fs::create_dir_all(bare.join("info")).unwrap();
    fs::write(
        bare.join("info/exclude"),
        ".env\nweb/build/\nmutants.out/\ntest.db\n",
    )
    .unwrap();
    fs::write(repository.at("main").join(".env"), "TOKEN=shared\n").unwrap();

    let rebuildable = repository.pushed("rebuildable");
    host.gh.open("rebuildable", &merged(1, &rebuildable, "me"));
    let rwt = repository.at("rebuildable");
    fs::create_dir_all(rwt.join(".ruff_cache/0.17.8")).unwrap();
    fs::write(rwt.join(".ruff_cache/.gitignore"), "*\n").unwrap();
    fs::write(
        rwt.join(".ruff_cache/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(rwt.join(".ruff_cache/0.17.8/entry"), "x").unwrap();
    fs::create_dir_all(rwt.join("web/build")).unwrap();
    fs::write(rwt.join("web/build/app.js"), "built").unwrap();
    fs::create_dir_all(rwt.join("mutants.out")).unwrap();
    fs::write(rwt.join("mutants.out/outcomes.json"), "{}").unwrap();
    fs::write(rwt.join(".env"), "TOKEN=shared\n").unwrap();

    let diff_env = repository.pushed("diff-env");
    host.gh.open("diff-env", &merged(2, &diff_env, "me"));
    fs::create_dir_all(repository.at("diff-env").join("web/build")).unwrap();
    fs::write(repository.at("diff-env").join("web/build/app.js"), "built").unwrap();
    fs::write(repository.at("diff-env").join(".env"), "TOKEN=secret\n").unwrap();

    let custom = repository.pushed("custom");
    host.gh.open("custom", &merged(3, &custom, "me"));
    fs::write(repository.at("custom").join("test.db"), "sqlite").unwrap();

    let _serving = serving(&host, &repository.at("main"));

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("delete rebuildable"), "{said}");
    assert!(
        said.contains("keep diff-env !2: it has ignored files: .env"),
        "{said}"
    );
    assert!(
        said.contains("keep custom !3: it has ignored files: test.db"),
        "{said}"
    );

    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    assert!(!repository.at("rebuildable").exists());
    assert!(repository.at("diff-env").exists());
    assert!(repository.at("custom").exists());

    let config_dir = host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    let config_path = config_dir.join("config.toml");
    fs::write(
        &config_path,
        "[prune.projects.n]\nrebuildable = [\"test.db\"]\n",
    )
    .unwrap();
    fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();

    let (said, plan) = planned(&prune(&host, &scratch, &repository.at("main"), &[]));
    assert!(said.contains("delete custom"), "{said}");
    assert!(
        said.contains("keep diff-env !2: it has ignored files: .env"),
        "{said}"
    );

    let told = prune(&host, &scratch, &repository.at("main"), &["--yes", &plan]);
    assert!(
        told.status.success(),
        "{}",
        String::from_utf8_lossy(&told.stderr)
    );
    assert!(!repository.at("custom").exists());
    assert!(repository.at("diff-env").exists());
}

use std::fs;
use std::path::Path;
use std::process::Output;

use lune_protocol::copy::{CatalogEntry, ServiceState, format as copy_format};
use lune_waits::eventually;
use luned::api::{AckKind, JournalRequest, On, PostPullAckRequest};
use luned::program;
use serde_json::{Value, json};

use crate::host::{Host, LUNE, PATIENT, Vars, folder_in, script, start};
use crate::own::Owned;
use crate::remote::{FakeSsh, hosts, reached};
use crate::worktree::{cloned_as_wt, git};

fn lune(vars: Vars, from: &Path, args: &[&str]) -> Output {
    let mut lune = vars.command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    program::output(&mut lune).unwrap()
}

fn said(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune failed: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn journal(vars: Vars, args: &[&str]) -> Vec<Value> {
    let mut asked = vec!["journal", "--json"];
    asked.extend_from_slice(args);
    let printed = said(&lune(vars, Path::new("/"), &asked));
    printed
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{line}: {error}")))
        .collect()
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect()
}

fn of_kind<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["kind"] == kind)
        .collect()
}

fn journaled(vars: Vars, what: &str, kind: &str, count: usize) -> Vec<Value> {
    eventually(what, || {
        let events = journal(vars, &[]);
        (of_kind(&events, kind).len() >= count).then_some(events)
    })
}

#[test]
fn lune_journal_says_so_and_exits_5_where_no_luned_runs() {
    let host = Host::new();
    let none = lune(host.vars(), Path::new("/"), &["journal"]);
    assert_eq!(none.status.code(), Some(5), "{none:?}");
    let stderr = String::from_utf8_lossy(&none.stderr);
    let expected = copy_format(CatalogEntry::Service(ServiceState::NotRunning)).render();
    assert!(stderr.contains(&expected), "{stderr}");
    let unknown = lune(host.vars(), Path::new("/"), &["journal", "--kind", "flow"]);
    assert_eq!(unknown.status.code(), Some(2), "{unknown:?}");
    let unread = lune(
        host.vars(),
        Path::new("/"),
        &["journal", "--since", "lately"],
    );
    assert_eq!(unread.status.code(), Some(2), "{unread:?}");
}

#[test]
fn a_flow_s_life_is_journaled_and_lune_journal_filters_it() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    let vars = owned.host.vars();
    said(&lune(vars, &main, &["start", "feat"]));
    script(
        &owned.host.bin().join("lune"),
        &format!("exec '{}' \"$@\"\n", *LUNE),
    );
    let claude = "case \"$*\" in\n\
           *tigerstyle*)\n\
             printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-tiger\"}'\n\
             exec sleep 120\n\
             ;;\n\
         esac\n\
         printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-one\"}'\n\
         test -n \"$LUNE_FLOW_STEP_STAMP\" && lune flow report \"gh login expired\"\n\
         printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"blocked\"}'\n";
    script(&owned.host.bin().join("claude"), claude);
    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.two]\nstages = [\"implement\", \"/tigerstyle\", \"land\"]\n",
    )
    .unwrap();
    let dir = feat.display().to_string();
    let flow = |args: &[&str]| {
        let mut asked = vec!["flow"];
        asked.extend_from_slice(args);
        said(&lune(vars, &feat, &asked))
    };

    flow(&[
        "start",
        "--flow",
        "two",
        "--harness",
        "claude",
        "--prompt",
        "fix it",
    ]);
    let events = journaled(vars, "implement reports and pauses", "flow_paused", 1);
    let paused = of_kind(&events, "flow_paused")[0];
    assert_eq!(paused["worktree"], dir.as_str(), "{paused}");
    assert_eq!(paused["flow"], "two", "{paused}");
    assert_eq!(paused["step"], "implement", "{paused}");
    assert_eq!(paused["reason"], "step failed", "{paused}");
    assert!(
        paused["detail"]
            .as_str()
            .unwrap()
            .contains("gh login expired"),
        "{paused}"
    );
    assert_eq!(paused["project"], "n", "{paused}");
    let reported = of_kind(&events, "step_reported")[0];
    assert_eq!(reported["detail"], "gh login expired", "{reported}");
    assert_eq!(reported["step"], "implement", "{reported}");

    eventually("implement is ready to retry", || {
        let out = flow(&["status"]);
        crate::flows::offers_control(&out, "retry").then_some(out)
    });
    flow(&["retry"]);
    journaled(vars, "the retried step pauses again", "flow_paused", 2);
    eventually("implement is ready to skip", || {
        let out = flow(&["status"]);
        crate::flows::offers_control(&out, "skip").then_some(out)
    });
    flow(&["skip"]);
    eventually("tigerstyle starts and captures its session", || {
        let out = flow(&["status"]);
        (out.contains("stage: 2/3 tigerstyle") && out.contains("session: sess-tiger"))
            .then_some(out)
    });
    flow(&["takeover"]);
    eventually("the takeover opens", || {
        let out = flow(&["status"]);
        (out.contains("you took over at step 2/3 tigerstyle")
            && crate::flows::offers_control(&out, "resume"))
        .then_some(out)
    });
    flow(&["resume"]);
    journaled(vars, "land pauses", "flow_paused", 3);
    flow(&["abort"]);
    let events = journaled(vars, "the abort is journaled", "flow_aborted", 1);

    let lived: Vec<&str> = kinds(&events)
        .into_iter()
        .filter(|kind| kind.starts_with("flow_") || kind.starts_with("step_"))
        .collect();
    assert_eq!(
        lived,
        [
            "flow_started",
            "step_started",
            "step_reported",
            "flow_paused",
            "step_started",
            "flow_retried",
            "step_reported",
            "flow_paused",
            "step_started",
            "flow_taken_over",
            "flow_resumed",
            "flow_paused",
            "flow_aborted",
        ]
    );
    let started: Vec<&str> = of_kind(&events, "step_started")
        .iter()
        .map(|event| event["step"].as_str().unwrap())
        .collect();
    assert_eq!(started, ["implement", "implement", "tigerstyle"]);
    for event in &events {
        assert_eq!(event["machine"].as_str().unwrap().len(), 16, "{event}");
        assert_eq!(event.get("on"), None, "{event}");
    }
    let ats: Vec<&str> = events
        .iter()
        .map(|event| event["at"].as_str().unwrap())
        .collect();
    assert!(ats.is_sorted(), "{ats:?}");

    let filtered = journal(vars, &["--kind", "flow_paused", "--kind", "flow_aborted"]);
    assert_eq!(
        kinds(&filtered),
        ["flow_paused", "flow_paused", "flow_paused", "flow_aborted"]
    );
    assert_eq!(journal(vars, &["--since", "1h"]), events);
    assert_eq!(
        journal(vars, &["--since", "2999-01-01T00:00:00Z"]),
        Vec::<Value>::new()
    );
    let since_abort = journal(
        vars,
        &[
            "--since",
            of_kind(&events, "flow_aborted")[0]["at"].as_str().unwrap(),
        ],
    );
    assert_eq!(kinds(&since_abort).first(), Some(&"flow_aborted"));

    let readable = said(&lune(vars, &feat, &["journal", "--kind", "flow_paused"]));
    let first = readable.lines().next().unwrap();
    assert!(
        first.contains(&format!(
            "  here  flow_paused  n  {dir}  flow two  step implement — step failed: "
        )),
        "{readable}"
    );
}

pub fn origin_on_github(up: &Path, clone: &Path) {
    let bare = clone.join(".bare");
    let origin_url = "git@github.com:owner/repo.git";
    git(&bare, &["config", "remote.origin.url", origin_url]);
    git(
        &bare,
        &[
            "config",
            "--add",
            &format!("url.{}.insteadOf", up.display()),
            origin_url,
        ],
    );
    git(
        &bare,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    for (key, value) in [
        ("user.name", "t"),
        ("user.email", "t@t"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(&bare, &["config", key, value]);
    }
    git(&bare, &["fetch", "-q", "origin"]);
    git(
        &bare,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
}

fn head_of(dir: &Path) -> String {
    let mut git = std::process::Command::new("git");
    luned::local_git(&mut git);
    let said = program::output(git.current_dir(dir).args(["rev-parse", "HEAD"])).unwrap();
    assert!(said.status.success());
    String::from_utf8(said.stdout).unwrap().trim().to_owned()
}

#[test]
fn a_flow_whose_pull_request_merges_is_journaled_as_landed() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    origin_on_github(&up, &clone);
    let main = clone.join("main");
    git(&main, &["merge", "-q", "--ff-only", "origin/main"]);
    let vars = owned.host.vars();
    said(&lune(vars, &main, &["start", "first"]));
    let first = clone.join("first");
    fs::write(first.join("first.txt"), "first\n").unwrap();
    git(&first, &["add", "first.txt"]);
    git(&first, &["commit", "-q", "-m", "first"]);
    git(&first, &["push", "-q", "-u", "origin", "first"]);
    let head = head_of(&first);
    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.land]\nstages = [\"land\"]\n",
    )
    .unwrap();
    let url = "https://github.com/owner/repo/pull/1";
    let pull = |state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": url,
            "title": "Put the first thing first",
            "baseRefName": "main",
            "headRefName": "first",
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"
            }]
        })
    };
    owned.host.gh.open("first", &pull("OPEN"));

    said(&lune(
        vars,
        &first,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--interactive",
        ],
    ));
    eventually("the flow waits to be told to merge", || {
        let out = said(&lune(vars, &first, &["flow", "status"]));
        out.contains("ready to merge").then_some(out)
    });
    owned.host.gh.open("first", &pull("MERGED"));
    let events = journaled(vars, "the merge is seen and journaled", "flow_landed", 1);
    let landed = of_kind(&events, "flow_landed")[0];
    assert_eq!(landed["pr"], url, "{landed}");
    assert_eq!(landed["flow"], "land", "{landed}");
    assert_eq!(landed["title"], "Put the first thing first", "{landed}");
    assert_eq!(landed["worktree"], first.display().to_string(), "{landed}");
    assert_eq!(of_kind(&events, "flow_done"), Vec::<&Value>::new());
    eventually("the externally merged worktree is removed", || {
        (!first.exists()).then_some(())
    });
}

fn shown_open(host: &Host, dir: &str, number: u32) {
    eventually("the pull request shows", || {
        let shown = host.host().pull_requests.into_iter();
        shown
            .into_iter()
            .find(|it| it.dir == dir && it.url.ends_with(&format!("/pull/{number}")))
    });
}

fn listens(host: &Host, number: u32) {
    eventually("gh listens to the pull request's events", || {
        host.gh
            .listens()
            .iter()
            .any(|(listened, _)| *listened == number)
            .then_some(())
    });
}

fn repository(dir: &Path, branch: &str) {
    let git = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        luned::local_git(&mut git);
        git.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .current_dir(dir)
            .args(args);
        assert!(program::status(&mut git).unwrap().success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", branch]);
    fs::write(dir.join("README"), "start\n").unwrap();
    git(&["add", "README"]);
    git(&["commit", "-q", "-m", "start"]);
}

#[test]
fn a_pull_request_s_changes_are_journaled_as_gh_tells_of_them() {
    let host = Host::new();
    host.gh.stream();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (merging, closing) = (scratch.join("merging"), scratch.join("closing"));
    fs::create_dir(&merging).unwrap();
    fs::create_dir(&closing).unwrap();
    repository(&merging, "main");
    repository(&closing, "fix");
    let page = |number: u32| format!("https://github.com/owner/repo/pull/{number}");
    let checks = |conclusion: &str| json!([{ "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": conclusion }]);
    let pull = |number: u32, state: &str, rollup: Value| {
        json!({
            "number": number, "state": state, "isDraft": false, "url": page(number),
            "statusCheckRollup": rollup, "mergeable": "MERGEABLE",
        })
    };
    let pending = json!([{ "__typename": "StatusContext", "context": "ci", "state": "PENDING" }]);
    host.gh.open("main", &pull(7, "OPEN", pending));
    host.gh.open("fix", &pull(8, "OPEN", checks("SUCCESS")));
    let _daemon = start(host.vars()).unwrap();
    let vars = host.vars();
    let (merging_dir, closing_dir) = (merging.display().to_string(), closing.display().to_string());
    crate::projects::project(&host, &merging, None);
    crate::projects::project(&host, &closing, None);
    shown_open(&host, &merging_dir, 7);
    shown_open(&host, &closing_dir, 8);
    listens(&host, 7);
    listens(&host, 8);
    let told = r#"{"type":"com.github.pull_request.check_suite.status.changed.v1"}"#;

    host.gh.open("main", &pull(7, "OPEN", checks("FAILURE")));
    host.gh.tell(7, told);
    journaled(vars, "the checks fail", "checks_failing", 1);
    said(&lune(
        vars,
        &merging,
        &["needs", "CI failed", "--do", "retry"],
    ));
    host.gh.open("main", &pull(7, "OPEN", checks("SUCCESS")));
    host.gh.tell(7, told);
    journaled(vars, "the checks pass", "checks_passing", 1);
    host.gh.open("main", &pull(7, "MERGED", checks("SUCCESS")));
    host.gh
        .tell(7, r#"{"type":"com.github.pull_request.state.changed.v1"}"#);
    journaled(vars, "the pull request merges", "pr_merged", 1);

    host.gh.open("fix", &pull(9, "OPEN", checks("SUCCESS")));
    host.gh
        .tell(8, r#"{"type":"com.github.pull_request.state.changed.v1"}"#);
    journaled(vars, "another pull request opens for fix", "pr_opened", 1);
    listens(&host, 9);
    host.gh.open("fix", &pull(9, "CLOSED", checks("SUCCESS")));
    host.gh
        .tell(9, r#"{"type":"com.github.pull_request.state.changed.v1"}"#);
    let events = journaled(vars, "it is closed", "pr_closed", 1);

    let told: Vec<(&str, &str, &str)> = events
        .iter()
        .filter_map(|event| {
            let kind = event["kind"].as_str().unwrap();
            if !kind.starts_with("pr_") && !kind.starts_with("checks_") {
                return None;
            }
            Some((
                kind,
                event["pr"].as_str().unwrap(),
                event["worktree"].as_str().unwrap(),
            ))
        })
        .collect();
    let (seven, nine) = (page(7), page(9));
    assert_eq!(
        told,
        [
            ("checks_failing", seven.as_str(), merging_dir.as_str()),
            ("checks_passing", seven.as_str(), merging_dir.as_str()),
            ("pr_merged", seven.as_str(), merging_dir.as_str()),
            ("pr_opened", nine.as_str(), closing_dir.as_str()),
            ("pr_closed", nine.as_str(), closing_dir.as_str()),
        ]
    );
}

#[test]
fn agents_are_journaled_as_they_wait_stop_waiting_and_end() {
    use crate::agents::{Host, file_for, process};

    let host = Host::new();
    let agent = process(None);
    let pid = agent.pid();
    host.write(pid, &file_for("one", &agent, "busy"));
    let _daemon = start(host.vars()).unwrap();
    eventually("the agent is listed", || host.agent("one"));
    let mut waiting = file_for("one", &agent, "waiting");
    waiting["waitingFor"] = json!("Permission Prompt");
    host.write(pid, &waiting);
    let vars = host.vars();
    journaled(vars, "the agent waits", "agent_waiting", 1);
    host.write(pid, &file_for("one", &agent, "busy"));
    journaled(vars, "the agent works again", "agent_stopped_waiting", 1);
    drop(agent);
    let events = journaled(vars, "the agent ends", "agent_ended", 1);
    assert_eq!(
        kinds(&events),
        ["agent_waiting", "agent_stopped_waiting", "agent_ended"]
    );
    let waits = &events[0];
    assert_eq!(waits["agent"], "one-name", "{waits}");
    assert_eq!(waits["worktree"], "/home/you/work", "{waits}");
    assert_eq!(waits["detail"], "a permission prompt", "{waits}");
}

#[test]
fn an_agent_that_leaves_the_list_while_it_runs_is_journaled_as_it_ends() {
    use crate::agents::{Host, file_for, process};

    let host = Host::new();
    let agent = process(None);
    host.write(agent.pid(), &file_for("one", &agent, "busy"));
    let _daemon = start(host.vars()).unwrap();
    eventually("the agent is listed", || host.agent("one"));
    host.forget(agent.pid());
    eventually("the agent leaves the list", || {
        host.agents().is_empty().then_some(())
    });
    assert_eq!(journal(host.vars(), &[]), Vec::<Value>::new());
    drop(agent);
    let events = journaled(host.vars(), "the agent ends", "agent_ended", 1);
    assert_eq!(kinds(&events), ["agent_ended"]);
    assert_eq!(events[0]["agent"], "one-name", "{}", events[0]);
}

#[test]
fn an_ack_posted_on_another_machine_is_read_there_and_merged_in_here() {
    let here = Host::new();
    let far = Host::new();
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    let head = "a".repeat(40);
    let url = "https://github.com/owner/repo/pull/42";
    let review = "https://github.com/owner/repo/pull/42#pullrequestreview-555";
    let gh = format!(
        "if [ \"$*\" = 'pr view {url} --json state,headRefOid' ]; then\n\
             printf '{{\"state\":\"OPEN\",\"headRefOid\":\"{head}\"}}\\n'\n\
             exit 0\n\
         fi\n\
         if [ \"$*\" = 'api --hostname github.com repos/owner/repo/pulls/42/reviews --method POST --input -' ]; then\n\
             cat > /dev/null\n\
             printf '{{\"html_url\":\"{review}\"}}\\n'\n\
             exit 0\n\
         fi\n\
         if [ \"$1 $2\" = 'event listen' ]; then exec sleep 600; fi\n\
         echo \"no pull requests found\" >&2\n\
         exit 1\n"
    );
    script(&far.bin().join("gh"), &gh);
    let _far = start(far.vars()).unwrap();
    hosts(&here, "far\n");
    let _here = start(here.vars()).unwrap();
    reached(&here, "far", |_| true);

    let folder = folder_in(here.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let on = |destination: &str| {
        Some(On {
            destination: destination.to_owned(),
        })
    };
    runtime.block_on(async {
        let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
        let posted = daemon
            .post_pull_ack(PostPullAckRequest {
                on: on("far"),
                url: url.to_owned(),
                head_oid: head.clone(),
                kind: AckKind::Ack.into(),
                note: None,
            })
            .await
            .unwrap()
            .into_inner()
            .message()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(posted.review_url, review);
        let read = |on: Option<On>| JournalRequest {
            on,
            since: None,
            kinds: vec!["ack_posted".to_owned()],
        };
        let there = daemon.journal(read(on("far"))).await.unwrap().into_inner();
        let [acked] = there.events.as_slice() else {
            panic!("{there:?}");
        };
        assert_eq!(acked.kind, "ack_posted");
        assert_eq!(acked.pr.as_deref(), Some(url));
        assert_eq!(
            acked.detail.as_deref(),
            Some(format!("ACK {head} at {review}").as_str())
        );
        let here_read = daemon.journal(read(None)).await.unwrap().into_inner();
        assert_eq!(here_read.events, Vec::new());
        let nowhere = daemon.journal(read(on("nowhere"))).await.unwrap_err();
        assert_eq!(nowhere.code(), tonic::Code::Unavailable, "{nowhere:?}");
        let unknown = JournalRequest {
            kinds: vec!["flow".to_owned()],
            ..read(None)
        };
        let unknown = daemon.journal(unknown).await.unwrap_err();
        assert_eq!(unknown.code(), tonic::Code::InvalidArgument, "{unknown:?}");
    });

    let merged = journal(here.vars(), &["--kind", "ack_posted"]);
    let [acked] = merged.as_slice() else {
        panic!("{merged:?}");
    };
    assert_eq!(acked["on"], "far", "{acked}");
    let only_far = journal(here.vars(), &["--on", "far"]);
    assert_eq!(kinds(&only_far), ["ack_posted"]);
}

#[test]
fn a_review_posted_to_github_is_journaled() {
    let host = Host::new();
    let head = "b".repeat(40);
    let url = "https://github.com/acme/widget/pull/42";
    let review = "https://github.com/acme/widget/pull/42#pullrequestreview-7";
    let gh = format!(
        "case \"$*\" in\n\
           'api --hostname github.com repos/acme/widget/pulls/42/reviews --method POST --input '*)\n\
             printf '{{\"id\":7,\"html_url\":\"{review}\"}}\\n'\n\
             exit 0\n\
             ;;\n\
         esac\n\
         echo 'gh: Not Found (HTTP 404)' >&2\n\
         exit 1\n"
    );
    script(&host.bin().join("gh"), &gh);
    let folder = host
        .home
        .path()
        .join(".local/state/lune/reviews/acme/widget/42")
        .join(&head);
    fs::create_dir_all(&folder).unwrap();
    let raw = format!(
        r#"{{"head_sha":"{head}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/a.rs","line":10,"side":"RIGHT","summary":"bug","body":"fix?"}}]}}"#
    );
    fs::write(folder.join("review.json"), &raw).unwrap();
    let digest = lune_domain::reviews::ReviewReport::parse(&raw)
        .unwrap()
        .postable_digest();
    let _daemon = start(host.vars()).unwrap();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let luned_folder = folder_in(host.runtime.path()).unwrap();
    runtime.block_on(async {
        let mut daemon = luned::connect(&luned_folder, PATIENT).await.unwrap();
        let posted = daemon
            .post_review_comments(luned::api::PostReviewCommentsRequest {
                on: None,
                url: url.to_owned(),
                dir: None,
                reviewed_head: head.clone(),
                head_policy: luned::api::PostHeadPolicy::AllowOutdated.into(),
                report_digest: digest.as_str().to_owned(),
            })
            .await
            .unwrap()
            .into_inner()
            .message()
            .await
            .unwrap();
        assert!(posted.is_some(), "the review is posted");
    });

    let events = journal(host.vars(), &[]);
    let [posted] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(posted["kind"], "review_posted", "{posted}");
    assert_eq!(posted["pr"], url, "{posted}");
    assert_eq!(
        posted["detail"],
        format!("1 comment(s), 0 reply(ies) at {review}"),
        "{posted}"
    );
}

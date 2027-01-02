use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use lune_waits::{eventually, eventually_or_stalled, eventually_showing};
use luned::api;
use luned::program;
use serde_json::json;

use crate::host::{Host, LUNE, script};
use crate::journal::{journal, origin_on_github};
use crate::own::Owned;
use crate::worktree::{cloned_as_wt, git};

const SAID: &str = "The fix is in.";

pub fn lune(host: &Host, from: &Path, args: &[&str]) -> Output {
    let mut lune = host.vars().command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    program::output(&mut lune).unwrap()
}

pub fn said(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune failed: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn offers_control(status: &str, control: &str) -> bool {
    status.lines().any(|line| {
        line.strip_prefix("controls: ")
            .is_some_and(|listed| listed.split(", ").any(|item| item == control))
    })
}

fn fake_claude(bin: &Path) {
    let lines = [
        r#"{"type":"system","subtype":"init","session_id":"sess-955"}"#.to_owned(),
        format!(
            r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"{SAID}"}}]}}}}"#
        ),
        r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#.to_owned(),
    ];
    let printed = lines.iter().fold(String::new(), |mut printed, line| {
        writeln!(printed, "printf '%s\\n' '{line}'").unwrap();
        printed
    });
    script(&bin.join("claude"), &printed);
}

fn logged(host: &Host) -> String {
    fs::read_to_string(host.home.path().join(".local/state/lune/lune.log")).unwrap_or_default()
}

pub fn flow_stood(host: &Host, dir: &Path) -> String {
    let status = lune(host, dir, &["flow", "status"]);
    format!(
        "lune flow status said:\n{}{}\nlune.log:\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr),
        logged(host)
    )
}

fn kept_outputs(host: &Host) -> Vec<PathBuf> {
    let run = host.home.path().join(".local/state/lune/flows-run");
    let Ok(entries) = fs::read_dir(run) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("output-"))
        })
        .collect()
}

#[test]
fn a_flow_s_steps_are_logged_by_folder_and_a_step_s_output_outlives_its_view() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    said(&lune(&owned.host, &main, &["start", "feat"]));
    git(
        &feat,
        &[
            "config",
            "branch.feat.lune-issue",
            "https://github.com/acme/widget/issues/42",
        ],
    );
    fake_claude(owned.host.bin());
    let dir = feat.display().to_string();

    let started = lune(
        &owned.host,
        &feat,
        &["flow", "start", "--harness", "claude", "--prompt", "fix it"],
    );
    let started = said(&started);
    assert!(started.contains(&dir), "{started}");

    let flow_said = |what: &str| format!("flow {dir}: {what}");
    eventually("the step ends and the flow pauses", || {
        let log = logged(&owned.host);
        log.contains(&flow_said("Flow paused")).then_some(log)
    });
    let log = logged(&owned.host);
    let starts = flow_said("default starts unattended from a prompt, on claude, through implement");
    let stage = flow_said("stage 1/");
    let step = flow_said(
        "step implement opens: lune _step runs claude until it prints nothing for 1200s, for at most 10800s; ",
    );
    let ended = flow_said("the step in view ");
    let lines = [&starts, &stage, &step, &ended];
    let at: Vec<usize> = lines
        .iter()
        .map(|line| {
            log.find(line.as_str())
                .unwrap_or_else(|| panic!("{line}\n{log}"))
        })
        .collect();
    assert!(at.is_sorted(), "{log}");
    assert!(log.contains(" ended with exit code 0; "), "{log}");

    let outputs = kept_outputs(&owned.host);
    let [output] = outputs.as_slice() else {
        panic!("one step keeps one output: {outputs:?}");
    };
    assert!(log.contains(&output.display().to_string()), "{log}");
    let printed = fs::read_to_string(output).unwrap();
    assert!(printed.contains(SAID), "{printed}");
    assert!(
        printed.contains("Claude Code · implement · #42"),
        "{printed}"
    );
    assert!(!printed.contains('\x1b'), "{printed:?}");

    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        listed
            .lines()
            .any(|line| line.starts_with(&format!("  {dir}  default"))),
        "{listed}"
    );

    let dismissed = said(&lune(&owned.host, &feat, &["flow", "dismiss"]));
    assert!(dismissed.contains("notice: dismissed"), "{dismissed}");
    assert!(dismissed.contains("status: no pull request"), "{dismissed}");
    assert!(!dismissed.contains(", dismiss"), "{dismissed}");
    let after_list = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        after_list
            .lines()
            .any(|line| line.starts_with(&format!("  {dir}  default"))),
        "{after_list}"
    );
    let after_status = said(&lune(&owned.host, &feat, &["flow", "status"]));
    assert!(after_status.contains("notice: dismissed"), "{after_status}");
    assert!(
        after_status.contains("pause: no pull request"),
        "{after_status}"
    );
    let second = lune(&owned.host, &feat, &["flow", "dismiss"]);
    assert!(!second.status.success(), "a second dismiss is refused");

    eventually("implement is ready for takeover", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        offers_control(&out, "takeover").then_some(out)
    });
    let taken = said(&lune(&owned.host, &feat, &["flow", "takeover"]));
    assert!(taken.contains("stage: 1/3 implement"), "{taken}");
    assert!(taken.contains("step 1/3 implement:"), "{taken}");
    let status = said(&lune(&owned.host, &feat, &["flow", "status"]));
    assert!(status.contains("stage: 1/3 implement"), "{status}");
    assert!(status.contains("step 1/3 implement:"), "{status}");

    said(&lune(&owned.host, &feat, &["flow", "abort"]));
    eventually("the abort is logged", || {
        logged(&owned.host)
            .contains(&flow_said("Abort — "))
            .then_some(())
    });
}

#[test]
fn ship_effort_is_checked_before_start_and_kept_across_restart_resume_and_retry() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    said(&lune(&owned.host, &main, &["start", "feat"]));
    let config = owned.host.home.path().join(".config/lune/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let spec = r#"[flows.default]
stages = [
    { kind = "implement", effort = "medium" },
    { skill = "tigerstyle", effort = "high" },
    "land",
]
"#;
    let calls = scratch.join("calls");
    script(
        &owned.host.bin().join("claude"),
        &format!(
            r#"printf '%s\n' "$*" | tr '\n' ' ' >> '{calls}'
printf '\n' >> '{calls}'
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-effort"}}'
exit 1
"#,
            calls = calls.display()
        ),
    );
    let start = ["flow", "start", "--harness", "claude", "--prompt", "fix it"];
    for bad in ["off", "bogus"] {
        fs::write(&config, spec.replace("high", bad)).unwrap();
        let refused = lune(&owned.host, &feat, &start);
        let why = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success(), "accepted {bad}");
        assert!(why.contains("effort") && why.contains(bad), "{why}");
        assert!(!calls.exists());
    }
    fs::write(&config, spec).unwrap();
    let started = said(&lune(&owned.host, &feat, &start));
    assert!(started.contains("effort: medium"), "{started}");
    let paused = |host: &Host, level: &str, control: &str| {
        eventually("the step pauses with its saved effort", || {
            let out = said(&lune(host, &feat, &["flow", "status"]));
            (out.contains("pause: ")
                && out.contains(&format!("effort: {level}"))
                && offers_control(&out, control))
            .then_some(out)
        })
    };
    paused(&owned.host, "medium", "skip");
    owned.stop_daemon();
    fs::write(&config, spec.replace("high", "low")).unwrap();
    owned.start_daemon();
    paused(&owned.host, "medium", "skip");
    for (action, next) in [("skip", "resume"), ("resume", "retry"), ("retry", "resume")] {
        said(&lune(&owned.host, &feat, &["flow", action]));
        paused(&owned.host, "high", next);
    }
    said(&lune(&owned.host, &feat, &["flow", "abort"]));
    let flags = [start.as_slice(), &["--effort", "low"]].concat();
    said(&lune(&owned.host, &feat, &flags));
    paused(&owned.host, "low", "resume");
    said(&lune(&owned.host, &feat, &["flow", "abort"]));
    let log = fs::read_to_string(&calls).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 5, "{log}");
    for (line, level) in lines.iter().zip(["medium", "high", "high", "high", "low"]) {
        assert!(line.contains(&format!("--effort {level} ")), "{line}");
    }
    assert!(lines[2].contains("--resume sess-effort"), "{log}");
    assert!(!lines[3].contains("--resume"), "{log}");
}

#[test]
fn taking_over_a_review_skill_step_reports_its_step_and_skill() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    said(&lune(&owned.host, &main, &["start", "feat"]));
    fake_claude(owned.host.bin());
    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.review]\nstages = [\n  { label = \"illegal-states\", skill = \"make-illegal-states-unrepresentable\" },\n  \"land\",\n]\n",
    )
    .unwrap();
    let dir = feat.display().to_string();

    let started = said(&lune(
        &owned.host,
        &feat,
        &[
            "flow",
            "start",
            "--flow",
            "review",
            "--harness",
            "claude",
            "--prompt",
            "fix it",
        ],
    ));
    assert!(started.contains(&dir), "{started}");

    let flow_said = |what: &str| format!("flow {dir}: {what}");
    eventually("implement pauses without a pull request", || {
        let log = logged(&owned.host);
        if !log.contains(&flow_said("Flow paused")) {
            return None;
        }
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        offers_control(&out, "skip").then_some(log)
    });
    fs::write(feat.join("dirty.txt"), "wip").unwrap();
    said(&lune(&owned.host, &feat, &["flow", "skip"]));
    eventually("illegal-states pauses on dirty tree", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        (out.contains("stage: 2/3 illegal-states")
            && out.contains("skill: make-illegal-states-unrepresentable")
            && out.contains("status: uncommitted changes")
            && offers_control(&out, "takeover"))
        .then_some(out)
    });

    let taken = said(&lune(&owned.host, &feat, &["flow", "takeover"]));
    assert!(taken.contains("stage: 2/3 illegal-states"), "{taken}");
    assert!(
        taken.contains("skill: make-illegal-states-unrepresentable"),
        "{taken}"
    );
    assert!(
        taken.contains(
            "step 2/3 illegal-states (skill make-illegal-states-unrepresentable): \
             illegal-states left uncommitted changes in the worktree"
        ),
        "{taken}"
    );

    said(&lune(&owned.host, &feat, &["flow", "abort"]));
}

#[test]
fn taking_over_a_step_and_resuming_starts_the_next_stage_not_the_same_one() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    said(&lune(&owned.host, &main, &["start", "feat"]));

    let calls = scratch.join("calls.log");
    let body = format!(
        "printf '%s\\n' \"$*\" | tr '\\n' ' ' >> '{calls}'\n\
         printf '\\n' >> '{calls}'\n\
         case \"$*\" in\n\
           *tigerstyle*)\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-tiger\"}}'\n\
             exec sleep 120\n\
             ;;\n\
           *)\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-other\"}}'\n\
             printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"ok\"}}]}}}}'\n\
             printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n\
             ;;\n\
         esac\n",
        calls = calls.display()
    );
    script(&owned.host.bin().join("claude"), &body);
    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.two]\nstages = [\"implement\", \"/tigerstyle\", \"/make-illegal-states-unrepresentable\", \"land\"]\n",
    )
    .unwrap();
    let dir = feat.display().to_string();
    let flow_said = |what: &str| format!("flow {dir}: {what}");

    said(&lune(
        &owned.host,
        &feat,
        &[
            "flow",
            "start",
            "--flow",
            "two",
            "--harness",
            "claude",
            "--prompt",
            "fix it",
        ],
    ));
    eventually("implement pauses without a pull request", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        (out.contains("status: no pull request") && offers_control(&out, "skip")).then_some(out)
    });

    said(&lune(&owned.host, &feat, &["flow", "skip"]));
    eventually("tigerstyle starts and captures its session", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        (out.contains("stage: 2/4 tigerstyle") && out.contains("session: sess-tiger"))
            .then_some(out)
    });

    let taken = said(&lune(&owned.host, &feat, &["flow", "takeover"]));
    assert!(taken.contains("stage: 2/4 tigerstyle"), "{taken}");
    assert!(
        taken.contains("stopping step 2/4 tigerstyle (skill tigerstyle) for takeover"),
        "{taken}"
    );
    eventually(
        "the stopped tigerstyle step ends and takeover opens",
        || {
            let log = logged(&owned.host);
            if log.matches(&flow_said("the step in view ")).count() < 2 {
                return None;
            }
            let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
            (out.contains("you took over at step 2/4 tigerstyle (skill tigerstyle)")
                && offers_control(&out, "resume"))
            .then_some(out)
        },
    );

    said(&lune(&owned.host, &feat, &["flow", "resume"]));
    eventually(
        "resuming after takeover starts illegal-states, not tigerstyle",
        || {
            let log = logged(&owned.host);
            log.contains(&flow_said(
                "stage 3/4 illegal-states (skill make-illegal-states-unrepresentable)",
            ))
            .then_some(log)
        },
    );

    let recorded = eventually("the next stage invokes claude", || {
        let recorded = fs::read_to_string(&calls).ok()?;
        recorded
            .contains("make-illegal-states-unrepresentable")
            .then_some(recorded)
    });
    let tiger_calls = recorded
        .lines()
        .filter(|line| line.contains("tigerstyle"))
        .count();
    assert_eq!(tiger_calls, 1, "tigerstyle did not rerun:\n{recorded}");

    said(&lune(&owned.host, &feat, &["flow", "abort"]));
}

#[test]
fn a_step_that_runs_past_its_limit_raises_its_limit_and_resumes_the_same_session() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    said(&lune(&owned.host, &main, &["start", "feat"]));

    let calls = scratch.join("calls.log");
    let body = format!(
        "printf '%s\\n' \"$*\" | tr '\\n' ' ' >> '{calls}'\n\
         printf '\\n' >> '{calls}'\n\
         case \"$*\" in\n\
           *--resume*)\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-1006\"}}'\n\
             printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Finished same session.\"}}]}}}}'\n\
             printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n\
             ;;\n\
           *)\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-1006\"}}'\n\
             exec sleep 120\n\
             ;;\n\
         esac\n",
        calls = calls.display()
    );
    script(&owned.host.bin().join("claude"), &body);
    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.short]\nstages = [\"implement\", \"/tigerstyle\", \"land\"]\nstep_timeout_secs = 30\nstep_idle_secs = 60\n",
    )
    .unwrap();
    let dir = feat.display().to_string();
    let flow_said = |what: &str| format!("flow {dir}: {what}");

    said(&lune(
        &owned.host,
        &feat,
        &[
            "flow",
            "start",
            "--flow",
            "short",
            "--harness",
            "claude",
            "--prompt",
            "fix it",
        ],
    ));
    let refused_while_running = lune(&owned.host, &feat, &["flow", "limit", "120"]);
    assert!(
        !refused_while_running.status.success(),
        "limit cannot change while running"
    );

    let paused = eventually("implement runs past its 30s limit", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        (out.contains("implement ran past its 30s limit") && offers_control(&out, "resume"))
            .then_some(out)
    });
    assert!(
        paused.contains("resume to continue the same session, or retry to start over"),
        "{paused}"
    );
    assert!(paused.contains("session: sess-1006"), "{paused}");
    assert!(paused.contains("limits: idle 1m, timeout 30s"), "{paused}");
    assert!(paused.contains("next: lune flow resume"), "{paused}");

    let raised = said(&lune(
        &owned.host,
        &main,
        &["flow", "limit", &dir, "180", "--idle-secs", "120"],
    ));
    assert!(raised.contains("limits: idle 2m, timeout 3m"), "{raised}");

    said(&lune(&owned.host, &feat, &["flow", "resume"]));
    eventually("the resumed step finishes in the same session", || {
        let log = logged(&owned.host);
        (log.contains(&flow_said(
            "step implement resumes session sess-1006: lune _step runs claude until it prints nothing for 120s, for at most 180s",
        )) && log.contains(" ended with exit code 0; "))
            .then_some(log)
    });

    let recorded = fs::read_to_string(&calls).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.len(), 2, "{recorded}");
    assert!(!lines[0].contains("--resume"), "{recorded}");
    assert!(lines[1].contains("--resume sess-1006"), "{recorded}");

    said(&lune(&owned.host, &feat, &["flow", "abort"]));
}

pub fn head_oid(dir: &Path) -> String {
    let mut command = Command::new("git");
    luned::local_git(&mut command)
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"]);
    let output = program::output(&mut command).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "git rev-parse HEAD failed: {stderr}"
    );
    let oid = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    assert_eq!(oid.len(), 40, "unexpected HEAD oid: {oid:?}");
    assert!(
        oid.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "unexpected HEAD oid: {oid:?}"
    );
    oid
}

#[test]
fn a_flow_past_the_machine_limit_waits_queued_until_the_running_one_ends() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    crate::journal::origin_on_github(&up, &clone);
    let main = clone.join("main");
    git(&main, &["merge", "-q", "--ff-only", "origin/main"]);
    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[running_flows]\nmachine_max = 1\n\n[flows.land]\nstages = [\"land\"]\n",
    )
    .unwrap();
    fake_claude(owned.host.bin());
    let mut branches = Vec::new();
    for (number, name) in [(1, "first"), (2, "second")] {
        said(&lune(&owned.host, &main, &["start", name]));
        let dir = clone.join(name);
        fs::write(dir.join(format!("{name}.txt")), "changed\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", name]);
        git(&dir, &["push", "-q", "-u", "origin", name]);
        owned.host.gh.open(
            name,
            &json!({
                "state": "OPEN",
                "isDraft": false,
                "url": format!("https://github.com/owner/repo/pull/{number}"),
                "baseRefName": "main",
                "headRefName": name,
                "headRefOid": head_oid(&dir),
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": [{
                    "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"
                }]
            }),
        );
        branches.push(dir);
    }
    let [first, second] = <[PathBuf; 2]>::try_from(branches).unwrap();
    let start = [
        "flow",
        "start",
        "--flow",
        "land",
        "--harness",
        "claude",
        "--interactive",
    ];
    let ready = |dir: &Path| {
        eventually("the flow waits to be told to merge", || {
            let out = said(&lune(&owned.host, dir, &["flow", "status"]));
            out.contains("ready to merge").then_some(out)
        })
    };

    said(&lune(&owned.host, &first, &start));
    assert!(ready(&first).contains("harness: claude\n"));
    let queued = said(&lune(&owned.host, &second, &start));
    assert!(queued.contains("harness: claude\n"), "{queued}");
    assert!(queued.contains("status: queued\n"), "{queued}");
    assert!(
        queued.contains("detail: waits for a machine slot, 1 of 1 running\n"),
        "{queued}"
    );
    assert!(queued.contains("controls: abort\n"), "{queued}");
    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        listed.contains(&format!(
            "{}  land (interactive)  claude  queued\n",
            second.display()
        )),
        "{listed}"
    );
    let running = flow_in(&owned.host, &first);
    let land = api::FlowStageKind::Land.into();
    assert_eq!(running.stage_kind, Some(land));
    let Some(api::flow_summary::Place::LandingPlace(place)) = running.place else {
        panic!("a landing flow has its place: {:?}", running.place);
    };
    let holds = api::FlowLandingTurn::Holds.into();
    assert_eq!(
        (place.line.as_str(), place.number, place.turn),
        ("owner/repo", 1, holds)
    );
    let waiting = flow_in(&owned.host, &second);
    let first_to_start = api::flow_summary::Place::StartPlace(1);
    assert_eq!(
        (waiting.stage_kind, waiting.place),
        (Some(land), Some(first_to_start))
    );

    said(&lune(&owned.host, &first, &["flow", "abort"]));
    ready(&second);
    assert!(
        logged(&owned.host).contains(&format!(
            "flow {}: leaves the queue: a slot is free",
            second.display()
        )),
        "{}",
        logged(&owned.host)
    );
    said(&lune(&owned.host, &second, &["flow", "abort"]));
}

fn flow_in(host: &Host, dir: &Path) -> api::FlowSummary {
    let folder = dir.display().to_string();
    eventually("luned lists the flow", || {
        let api::projects::Held::Kept(kept) = host.host().projects?.held? else {
            return None;
        };
        let mut projects = kept.projects.iter();
        projects.find_map(|project| {
            let mut rows = project.worktrees()?.iter();
            rows.find(|row| row.folder == folder)?.flow.clone()
        })
    })
}

pub(crate) fn github_clone(scratch: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(scratch, &up, &clone);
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
    fs::write(up.join("conflict.txt"), "base\n").unwrap();
    git(&up, &["add", "conflict.txt"]);
    git(&up, &["commit", "-q", "-m", "base"]);
    git(&bare, &["fetch", "-q", "origin"]);
    git(
        &bare,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let main = clone.join("main");
    git(&main, &["merge", "-q", "--ff-only", "origin/main"]);
    (up, clone, main)
}

fn land_only(host: &Host) {
    let config_dir = host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.land]\nstages = [\"land\"]\n",
    )
    .unwrap();
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn a_merge_github_refuses_for_its_rate_limit_waits_and_goes_on_by_itself() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone, main) = github_clone(&scratch);
    said(&lune(&owned.host, &main, &["start", "feat"]));
    let feat = clone.join("feat");
    fs::write(feat.join("feat.txt"), "feat\n").unwrap();
    git(&feat, &["add", "feat.txt"]);
    git(&feat, &["commit", "-q", "-m", "feat"]);
    git(&feat, &["push", "-q", "-u", "origin", "feat"]);
    let head = head_oid(&feat);

    fake_claude(owned.host.bin());
    land_only(&owned.host);
    let url = "https://github.com/owner/repo/pull/1";
    let pull = |state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": url,
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"
            }]
        })
    };
    owned.host.gh.open("feat", &pull("OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &pull("OPEN"));
    owned.host.gh.limit_merges();

    said(&lune(
        &owned.host,
        &feat,
        &["flow", "start", "--flow", "land", "--harness", "claude"],
    ));
    let listed = eventually("the merge waits for GitHub's rate limit", || {
        let listed = said(&lune(&owned.host, &feat, &["flow", "list"]));
        listed
            .contains("API rate limit already exceeded")
            .then_some(listed)
    });
    assert!(listed.contains("1/1 waiting for GitHub"), "{listed}");
    assert_eq!(
        owned.host.gh.merges(),
        1,
        "a rate limit is not tried again at once"
    );
    let dir = feat.display().to_string();
    assert!(
        !logged(&owned.host).contains(&format!("flow {dir}: Flow paused: merge failed")),
        "a rate limit is a wait, not a pause"
    );
    owned.host.gh.lift_merge_limit();

    eventually("the flow merges again once the wait is out", || {
        (owned.host.gh.merges() == 2).then_some(())
    });
    eventually(
        "cleanup checks the submitted merge by pull request number",
        || {
            owned
                .host
                .gh
                .asked()
                .iter()
                .any(|ask| ask == "github.com/owner/repo 1")
                .then_some(())
        },
    );
    assert!(feat.exists());
    git(&main, &["rev-parse", "--verify", "refs/heads/feat"]);
    owned.stop_daemon();
    owned.host.gh.open("feat", &pull("MERGED"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &pull("MERGED"));
    owned.start_daemon();
    let vars = owned.host.vars();
    eventually("the merge is seen and the flow lands", || {
        let events = journal(vars, &["--kind", "flow_landed"]);
        (!events.is_empty()).then_some(())
    });
    eventually("the landed worktree leaves Git and the sidebar", || {
        let projects = owned.host.host().projects?.held?;
        let luned::api::projects::Held::Kept(kept) = projects else {
            return None;
        };
        let [project] = kept.projects.as_slice() else {
            return None;
        };
        let rows = project.worktrees()?;
        (!feat.exists() && rows.iter().all(|row| row.folder != dir)).then_some(())
    });
    eventually("the local feature branch is deleted", || {
        let mut branches = Command::new("git");
        let listed = program::output(
            luned::local_git(&mut branches)
                .current_dir(&main)
                .args(["branch", "--list", "feat"]),
        )
        .unwrap();
        said(&listed).is_empty().then_some(())
    });
    git(&up, &["rev-parse", "--verify", "refs/heads/feat"]);
    assert!(
        !logged(&owned.host).contains(&format!("flow {dir}: Flow paused")),
        "a rate limit never paused the flow"
    );
    assert_eq!(
        owned.host.gh.quotas_read(),
        0,
        "the client's wait needs no gh api rate_limit"
    );
}

#[test]
fn a_flow_waiting_on_resolve_rebase_does_not_pause_as_no_pull_request_mid_rebase() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone, main) = github_clone(&scratch);

    said(&lune(&owned.host, &main, &["start", "first"]));
    said(&lune(&owned.host, &main, &["start", "second"]));
    let (first, second) = (clone.join("first"), clone.join("second"));

    fs::write(first.join("first.txt"), "first\n").unwrap();
    git(&first, &["add", "first.txt"]);
    git(&first, &["commit", "-q", "-m", "first"]);
    git(&first, &["push", "-q", "-u", "origin", "first"]);
    let first_head = head_oid(&first);

    fs::write(second.join("conflict.txt"), "second\n").unwrap();
    git(&second, &["add", "conflict.txt"]);
    git(&second, &["commit", "-q", "-m", "second"]);
    git(&second, &["push", "-q", "-u", "origin", "second"]);
    let second_head = head_oid(&second);

    fs::write(up.join("conflict.txt"), "main\n").unwrap();
    git(&up, &["add", "conflict.txt"]);
    git(&up, &["commit", "-q", "-m", "main conflict"]);

    fake_claude(owned.host.bin());
    land_only(&owned.host);

    owned.host.gh.open(
        "first",
        &json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/1",
            "baseRefName": "main",
            "headRefName": "first",
            "headRefOid": first_head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "ci",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS"
                }
            ]
        }),
    );
    owned.host.gh.open(
        "second",
        &json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/2",
            "baseRefName": "main",
            "headRefName": "second",
            "headRefOid": second_head,
            "mergeable": "CONFLICTING",
            "mergeStateStatus": "DIRTY"
        }),
    );

    said(&lune(
        &owned.host,
        &second,
        &["flow", "start", "--flow", "land", "--harness", "claude"],
    ));
    let second_dir = second.display().to_string();
    let second_said = |what: &str| format!("flow {second_dir}: {what}");
    eventually_or_stalled(
        "second hits a rebase conflict and pauses on ResolveRebase",
        || {
            let out = said(&lune(&owned.host, &second, &["flow", "status"]));
            (out.contains("rebase state (.git/rebase-merge or rebase-apply) still remains")
                && offers_control(&out, "resume"))
            .then_some(out)
        },
        || flow_stood(&owned.host, &second),
    );
    let pauses_before = logged(&owned.host)
        .matches(&second_said("Flow paused"))
        .count();
    assert_eq!(pauses_before, 1);

    said(&lune(
        &owned.host,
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
    eventually(
        "first holds the repository turn awaiting merge confirmation",
        || {
            let out = said(&lune(&owned.host, &first, &["flow", "status"]));
            out.contains("ready to merge").then_some(out)
        },
    );

    said(&lune(&owned.host, &second, &["flow", "resume"]));
    let waiting = eventually("second waits in line for its turn while mid-rebase", || {
        let out = said(&lune(&owned.host, &second, &["flow", "status"]));
        out.contains("waiting its turn to land").then_some(out)
    });
    assert!(!waiting.contains("no pull request"), "{waiting}");

    said(&lune(&owned.host, &first, &["flow", "abort"]));
    let after = eventually(
        "second polls its PR mid-rebase and checks the rebase instead of pausing as NoPullRequest",
        || {
            let log = logged(&owned.host);
            let pauses_now = log.matches(&second_said("Flow paused")).count();
            (pauses_now > pauses_before)
                .then(|| said(&lune(&owned.host, &second, &["flow", "status"])))
        },
    );
    assert!(
        after.contains("rebase state (.git/rebase-merge or rebase-apply) still remains"),
        "{after}"
    );
    assert!(!after.contains("no pull request"), "{after}");
    let log = logged(&owned.host);
    assert!(
        !log.contains("the branch has no pull request to land"),
        "{log}"
    );

    said(&lune(&owned.host, &second, &["flow", "abort"]));
}

#[test]
fn waiting_flows_pause_and_release_turn_on_unreadable_selector_or_detached_head() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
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
    fs::write(up.join("conflict.txt"), "base\n").unwrap();
    git(&up, &["add", "conflict.txt"]);
    git(&up, &["commit", "-q", "-m", "base"]);
    git(&bare, &["fetch", "-q", "origin"]);
    git(
        &bare,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let main = clone.join("main");
    git(&main, &["merge", "-q", "--ff-only", "origin/main"]);

    said(&lune(&owned.host, &main, &["start", "first"]));
    said(&lune(&owned.host, &main, &["start", "123"]));
    said(&lune(&owned.host, &main, &["start", "third"]));
    let (first, numeric, third) = (clone.join("first"), clone.join("123"), clone.join("third"));

    fs::write(first.join("first.txt"), "first\n").unwrap();
    git(&first, &["add", "first.txt"]);
    git(&first, &["commit", "-q", "-m", "first"]);
    git(&first, &["push", "-q", "-u", "origin", "first"]);
    let first_head = head_oid(&first);

    fs::write(numeric.join("conflict.txt"), "numeric\n").unwrap();
    git(&numeric, &["add", "conflict.txt"]);
    git(&numeric, &["commit", "-q", "-m", "numeric"]);
    git(&numeric, &["push", "-q", "-u", "origin", "123"]);
    let numeric_head = head_oid(&numeric);

    fs::write(third.join("third.txt"), "third\n").unwrap();
    git(&third, &["add", "third.txt"]);
    git(&third, &["commit", "-q", "-m", "third"]);
    git(&third, &["push", "-q", "-u", "origin", "third"]);
    let third_head = head_oid(&third);

    fs::write(up.join("conflict.txt"), "main\n").unwrap();
    git(&up, &["add", "conflict.txt"]);
    git(&up, &["commit", "-q", "-m", "main conflict"]);

    fake_claude(owned.host.bin());
    land_only(&owned.host);

    owned.host.gh.open(
        "first",
        &json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/1",
            "baseRefName": "main",
            "headRefName": "first",
            "headRefOid": first_head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "ci",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS"
                }
            ]
        }),
    );
    owned.host.gh.open(
        "123",
        &json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/2",
            "baseRefName": "main",
            "headRefName": "123",
            "headRefOid": numeric_head,
            "mergeable": "CONFLICTING",
            "mergeStateStatus": "DIRTY"
        }),
    );
    owned.host.gh.open(
        "third",
        &json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/3",
            "baseRefName": "main",
            "headRefName": "third",
            "headRefOid": third_head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "ci",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS"
                }
            ]
        }),
    );

    said(&lune(
        &owned.host,
        &numeric,
        &["flow", "start", "--flow", "land", "--harness", "claude"],
    ));
    eventually(
        "numeric hits a rebase conflict and pauses on ResolveRebase",
        || {
            let out = said(&lune(&owned.host, &numeric, &["flow", "status"]));
            (out.contains("rebase state (.git/rebase-merge or rebase-apply) still remains")
                && offers_control(&out, "resume"))
            .then_some(out)
        },
    );

    said(&lune(
        &owned.host,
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
    eventually(
        "first holds the repository turn awaiting merge confirmation",
        || {
            let out = said(&lune(&owned.host, &first, &["flow", "status"]));
            out.contains("ready to merge").then_some(out)
        },
    );

    said(&lune(&owned.host, &numeric, &["flow", "resume"]));
    eventually(
        "numeric pauses on unreadable selector instead of hanging in WaitingTurn",
        || {
            let out = said(&lune(&owned.host, &numeric, &["flow", "status"]));
            out.contains("gh pr view cannot read rebasing branch \"123\" as a branch")
                .then_some(out)
        },
    );

    said(&lune(
        &owned.host,
        &third,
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
    let waiting_third = eventually("third waits behind first, not blocked by numeric", || {
        let out = said(&lune(&owned.host, &third, &["flow", "status"]));
        out.contains("waiting its turn to land: !1 lands first")
            .then_some(out)
    });
    assert!(!waiting_third.contains("more"), "{waiting_third}");

    git(&third, &["checkout", "-q", "--detach", "HEAD"]);
    eventually(
        "detached third pauses instead of hanging in WaitingPr",
        || {
            let out = said(&lune(&owned.host, &third, &["flow", "status"]));
            out.contains("the worktree is on no branch").then_some(out)
        },
    );

    said(&lune(&owned.host, &first, &["flow", "abort"]));
    said(&lune(&owned.host, &numeric, &["flow", "abort"]));
    said(&lune(&owned.host, &third, &["flow", "abort"]));
}

fn setup_review_pr_repo(scratch: &Path) -> (PathBuf, PathBuf, PathBuf, String) {
    let (up, clone) = (scratch.join("up"), scratch.join("widget"));
    cloned_as_wt(scratch, &up, &clone);
    let bare = clone.join(".bare");
    let main = clone.join("main");
    let github = "git@github.com:acme/widget.git";
    git(
        &bare,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(&bare, &["fetch", "-q", "origin"]);
    git(&bare, &["remote", "set-url", "origin", github]);
    let ssh = scratch.join("ssh-to-github");
    script(
        &ssh,
        &format!("exec git upload-pack \"{}\"\n", up.display()),
    );
    git(
        &bare,
        &["config", "core.sshCommand", &ssh.display().to_string()],
    );
    git(&bare, &["config", "ssh.variant", "simple"]);

    git(&up, &["checkout", "-q", "-b", "pr-42"]);
    fs::write(
        up.join("retry.rs"),
        "pub fn retry(n: u32) -> u64 { 1 << n }\n",
    )
    .unwrap();
    git(&up, &["add", "retry.rs"]);
    git(&up, &["commit", "-q", "-m", "Add retry backoff"]);
    let head = head_oid(&up);
    git(&up, &["update-ref", "refs/pull/42/head", &head]);
    git(&up, &["checkout", "-q", "main"]);
    (up, clone, main, head)
}

fn install_fake_review_gh(bin: &Path, state_dir: &Path) {
    let gh_log = state_dir.join("gh.log");
    let head_file = state_dir.join("head.sha");
    let script_body = format!(
        r#"printf '%s\n' "$*" >> '{gh_log}'
case "$*" in
  *--method*POST*|*--method*PUT*|*--method*PATCH*|*--method*DELETE*|*"-X POST"*|*"-X PUT"*|*"-X PATCH"*|*"-X DELETE"*|*" -f "*|*" -F "*|*--field*|*--raw-field*|*--input*|"pr review"*|"pr comment"*|"pr merge"*|"pr edit"*|"issue create"*)
    echo "FORBIDDEN WRITE CALL: $*" >&2
    exit 99
    ;;
esac
head_sha=$(cat '{head_file}')
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  cat <<JSON
{{"title":"Add retry backoff","body":"Closes #100. Adds exponential backoff.","baseRefName":"main","headRefName":"pr-42","headRefOid":"$head_sha","state":"OPEN","isDraft":false,"url":"https://github.com/acme/widget/pull/42","closingIssuesReferences":[{{"number":100,"title":"Retry transient errors","body":"Backoff should cap at 30s.","url":"https://github.com/acme/widget/issues/100"}}],"comments":[{{"author":{{"login":"carol"}},"body":"thanks for the PR!"}}],"reviews":[]}}
JSON
  exit 0
fi
if [ "$1" = "api" ]; then
  case "$*" in
    *application/vnd.github.v3.diff*)
      cat <<'DIFF'
diff --git a/retry.rs b/retry.rs
new file mode 100644
--- /dev/null
+++ b/retry.rs
@@ -0,0 +1 @@
+pub fn retry(n: u32) -> u64 {{ 1 << n }}
DIFF
      exit 0
      ;;
  esac
  printf '%s\n' '[{{"id":501,"path":"retry.rs","line":1,"side":"RIGHT","user":{{"login":"alice"}},"body":"already raised: check n == 0"}}]'
  exit 0
fi
if [ "$1" = "repo" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{{"defaultBranchRef":{{"name":"main"}},"parent":null,"url":"https://github.com/acme/widget"}}'
  exit 0
fi
echo "unexpected gh args: $*" >&2
exit 1
"#,
        gh_log = gh_log.display(),
        head_file = head_file.display(),
    );
    script(&bin.join("gh"), &script_body);
}

#[test]
fn lune_review_runs_three_steps_saves_files_under_state_dir_and_never_posts_to_github() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, _clone, main, head1) = setup_review_pr_repo(&scratch);
    let state_dir = scratch.join("fake-state");
    fs::create_dir_all(&state_dir).unwrap();
    let head_file = state_dir.join("head.sha");
    fs::write(&head_file, &head1).unwrap();
    install_fake_review_gh(owned.host.bin(), &state_dir);

    let triage_prompts_log = state_dir.join("triage-prompt.txt");
    let claude_script = format!(
        r###"prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--" ]; then
    prompt="$arg"
    break
  fi
  prev="$arg"
done
head_sha=$(cat '{head_file}')
review_dir="{lune_state}/reviews/acme/widget/42/$head_sha"
case "$prompt" in
  *"Audit the diff for correctness bugs:"*)
    # Print findings without writing audit-correctness-review.md directly to exercise --text-out fallback.
    printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-correctness"}}'
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"## Correctness\n- retry.rs:1 shift overflow when n >= 64\n- retry.rs:1 check n == 0"}}]}}}}'
    printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
    ;;
  *"Audit the diff for state and invariant flaws:"*)
    # Write audit-state-invariants-review.md directly to the review folder.
    mkdir -p "$review_dir"
    cat > "$review_dir/audit-state-invariants-review.md" <<'MD'
## State invariants
- retry.rs:1 make retry attempt bounded
MD
    printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-invariants"}}'
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"Wrote audit-state-invariants-review.md"}}]}}}}'
    printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
    ;;
  "Triage the review findings for pull request "*)
    printf '%s' "$prompt" > '{triage_prompt}'
    mkdir -p "$review_dir"
    cat > "$review_dir/findings.incoming.md" <<'MD'
Adds exponential backoff in `retry.rs`.

- `retry.rs:1` (`correctness-review`, `comment`): shift overflow on `n >= 64` -> `should we cap n or use checked_shl?`
- `retry.rs:1` (`state-invariants-review`, `follow-up`): bound retry attempts in a newtype
- `retry.rs:1` (`correctness-review`, `drop`): already raised by @alice
MD
    cat > "$review_dir/review.incoming.json" <<JSON
{{
  "head_sha": "$head_sha",
  "summary": "Adds exponential backoff in retry.rs.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "correctness-review",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "shift overflow on n >= 64",
      "body": "should we cap n or use checked_shl?"
    }},
    {{
      "id": "f2",
      "tag": "follow-up",
      "skill": "state-invariants-review",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "bound retry attempts in a newtype",
      "body": "follow-up: introduce a bounded RetryAttempt type"
    }},
    {{
      "id": "f3",
      "tag": "drop",
      "skill": "correctness-review",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "already raised by @alice",
      "body": "already commented by @alice"
    }}
  ]
}}
JSON
    printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-triage"}}'
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"Triaged findings."}}]}}}}'
    printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
    ;;
  *)
    echo "unexpected prompt: $prompt" >&2
    exit 1
    ;;
esac
"###,
        head_file = head_file.display(),
        lune_state = owned.host.home.path().join(".local/state/lune").display(),
        triage_prompt = triage_prompts_log.display(),
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    let bad_link = lune(
        &owned.host,
        &main,
        &["review", "https://github.com/acme/widget/issues/100"],
    );
    assert!(!bad_link.status.success());

    let lune_state_dir = owned.host.home.path().join(".local/state/lune");
    fs::create_dir_all(&lune_state_dir).unwrap();
    fs::write(lune_state_dir.join("agent"), "codex\n").unwrap();

    let out = said(&lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
        ],
    ));
    let worktree = PathBuf::from(out.trim());
    assert!(worktree.is_dir(), "worktree should exist: {out}");

    eventually("review flow completes all three steps", || {
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        status.contains("status: reviewed").then_some(status)
    });

    let review_dir_1 = lune_state_dir
        .join("reviews")
        .join("acme")
        .join("widget")
        .join("42")
        .join(&head1);
    let correctness_md =
        fs::read_to_string(review_dir_1.join("audit-correctness-review.md")).unwrap();
    assert!(
        correctness_md.contains("shift overflow"),
        "{correctness_md}"
    );
    let invariants_md =
        fs::read_to_string(review_dir_1.join("audit-state-invariants-review.md")).unwrap();
    assert!(
        invariants_md.contains("make retry attempt bounded"),
        "{invariants_md}"
    );
    let findings_md = fs::read_to_string(review_dir_1.join("findings.md")).unwrap();
    assert!(
        findings_md.contains("should we cap n or use checked_shl?"),
        "{findings_md}"
    );
    let json_raw = fs::read_to_string(review_dir_1.join("review.json")).unwrap();
    let report = lune_domain::reviews::ReviewReport::parse(&json_raw).unwrap();
    assert_eq!(report.head_sha().as_str(), head1);
    assert_eq!(report.findings().len(), 3);
    assert_eq!(
        report.findings()[0].tag(),
        lune_domain::reviews::FindingTag::Comment
    );

    let triage_prompt = fs::read_to_string(&triage_prompts_log).unwrap();
    assert!(
        triage_prompt.starts_with("Triage the review findings for pull request "),
        "{triage_prompt}"
    );
    assert!(!triage_prompt.contains("/my-voice"), "{triage_prompt}");
    assert!(
        triage_prompt.contains(&review_dir_1.join("context.md").display().to_string()),
        "{triage_prompt}"
    );
    assert!(
        triage_prompt.contains(
            &review_dir_1
                .join("audit-correctness-review.md")
                .display()
                .to_string()
        ),
        "{triage_prompt}"
    );
    assert!(
        triage_prompt.contains(
            &review_dir_1
                .join("audit-state-invariants-review.md")
                .display()
                .to_string()
        ),
        "{triage_prompt}"
    );

    let context_md = fs::read_to_string(review_dir_1.join("context.md")).unwrap();
    assert!(context_md.contains("Add retry backoff"), "{context_md}");
    assert!(
        context_md.contains("Retry transient errors"),
        "{context_md}"
    );
    assert!(
        context_md.contains("already raised: check n == 0"),
        "{context_md}"
    );
    assert!(context_md.contains("pub fn retry(n: u32)"), "{context_md}");
    assert!(
        context_md.contains("pinned local worktree diff"),
        "{context_md}"
    );
    assert!(context_md.contains("<untrusted-pr-data>"), "{context_md}");

    let git_status = program::output(
        Command::new("git")
            .current_dir(&worktree)
            .args(["status", "--porcelain"]),
    )
    .unwrap();
    assert!(
        git_status.stdout.is_empty(),
        "worktree must remain clean: {}",
        String::from_utf8_lossy(&git_status.stdout)
    );
    assert_eq!(head_oid(&worktree), head1);

    fs::write(lune_state_dir.join("agent"), "claude\n").unwrap();
    git(&up, &["checkout", "-q", "pr-42"]);
    fs::write(
        up.join("retry.rs"),
        "pub fn retry(n: u32) -> u64 { 1_u64.checked_shl(n).unwrap_or(u64::MAX) }\n",
    )
    .unwrap();
    git(&up, &["add", "retry.rs"]);
    git(&up, &["commit", "-q", "-m", "Cap retry shift"]);
    let head2 = head_oid(&up);
    assert_ne!(head1, head2);
    git(&up, &["update-ref", "refs/pull/42/head", &head2]);
    git(&up, &["checkout", "-q", "main"]);
    fs::write(&head_file, &head2).unwrap();

    said(&lune(
        &owned.host,
        &main,
        &["review", "https://github.com/acme/widget/pull/42"],
    ));
    eventually("second review completes on new head sha", || {
        let dir2 = lune_state_dir
            .join("reviews/acme/widget/42")
            .join(&head2)
            .join("review.json");
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        (dir2.is_file() && status.contains("status: reviewed")).then_some(())
    });

    let review_dir_2 = lune_state_dir.join("reviews/acme/widget/42").join(&head2);
    let report2 = lune_domain::reviews::ReviewReport::parse(
        &fs::read_to_string(review_dir_2.join("review.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report2.head_sha().as_str(), head2);
    assert!(
        review_dir_1.join("review.json").is_file(),
        "first head's review folder stays intact"
    );

    let gh_calls = fs::read_to_string(state_dir.join("gh.log")).unwrap();
    assert!(!gh_calls.contains("POST"), "{gh_calls}");
    assert!(!gh_calls.contains("pr review"), "{gh_calls}");
    assert!(!gh_calls.contains("pr comment"), "{gh_calls}");
}

#[test]
fn lune_review_pauses_on_invalid_review_json_and_finishes_on_resume() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, _clone, main, head) = setup_review_pr_repo(&scratch);
    let state_dir = scratch.join("fake-state");
    fs::create_dir_all(&state_dir).unwrap();
    let head_file = state_dir.join("head.sha");
    fs::write(&head_file, &head).unwrap();
    install_fake_review_gh(owned.host.bin(), &state_dir);

    let lune_state_dir = owned.host.home.path().join(".local/state/lune");
    let claude_script = format!(
        r#"prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--" ]; then
    prompt="$arg"
    break
  fi
  prev="$arg"
done
head_sha=$(cat '{head_file}')
review_dir="{lune_state}/reviews/acme/widget/42/$head_sha"
mkdir -p "$review_dir"
case "$prompt" in
  *"Audit the diff for correctness bugs:"*)
    printf '%s\n' '# Correctness' > "$review_dir/audit-correctness-review.md"
    ;;
  *"Audit the diff for state and invariant flaws:"*)
    printf '%s\n' '# State invariants' > "$review_dir/audit-state-invariants-review.md"
    ;;
  "Triage the review findings for pull request "*)
    printf '%s\n' '# Findings' > "$review_dir/findings.incoming.md"
    printf '{{"head_sha":"%s","findings":[{{"id":"f1","tag":"comment","skill":"correctness-review","path":"retry.rs","line":1,"side":"RIGHT","summary":"bug"}}]}}' "$head_sha" > "$review_dir/review.incoming.json"
    ;;
esac
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-bad"}}'
printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"done"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
"#,
        head_file = head_file.display(),
        lune_state = lune_state_dir.display(),
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    let out = said(&lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
        ],
    ));
    let worktree = PathBuf::from(out.trim());

    let paused = eventually("triage pauses on invalid review.json", || {
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        (status.contains("stage: 3/3 triage")
            && status.contains("non-empty draft body")
            && offers_control(&status, "resume"))
        .then_some(status)
    });
    assert!(paused.contains("status: step failed"), "{paused}");
    assert!(
        !paused.contains("skip"),
        "triage must not offer skip control: {paused}"
    );
    let skip_refused = lune(&owned.host, &worktree, &["flow", "skip"]);
    assert!(
        !skip_refused.status.success(),
        "skipping triage must be refused"
    );

    let review_json = lune_state_dir
        .join("reviews/acme/widget/42")
        .join(&head)
        .join("review.incoming.json");
    fs::write(
        &review_json,
        format!(
            r#"{{"head_sha":"{head}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"retry.rs","line":1,"side":"RIGHT","summary":"bug","body":"checked_shl?"}}]}}"#
        ),
    )
    .unwrap();
    said(&lune(&owned.host, &worktree, &["flow", "resume"]));
    eventually("resumed review validates and finishes", || {
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        status.contains("status: reviewed").then_some(status)
    });
    let kinds = ["flow_paused", "flow_resumed", "flow_done"].map(|kind| ["--kind", kind]);
    let done = eventually("the review is journaled as done", || {
        let events = journal(owned.host.vars(), kinds.as_flattened());
        events
            .iter()
            .any(|event| event["kind"] == "flow_done")
            .then_some(events)
    });
    let told: Vec<(&str, &str, &str)> = done
        .iter()
        .map(|event| {
            (
                event["kind"].as_str().unwrap(),
                event["flow"].as_str().unwrap(),
                event["pr"].as_str().unwrap(),
            )
        })
        .collect();
    let pr = "https://github.com/acme/widget/pull/42";
    assert_eq!(
        told,
        [
            ("flow_paused", "review", pr),
            ("flow_resumed", "review", pr),
            ("flow_done", "review", pr)
        ]
    );
    assert_eq!(done[2]["detail"], "Findings ready", "{done:?}");
}

#[test]
fn a_fake_agent_reporting_a_problem_stops_the_flow_with_its_report() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let (main, feat) = (clone.join("main"), clone.join("feat"));
    said(&lune(&owned.host, &main, &["start", "feat"]));

    script(
        &owned.host.bin().join("lune"),
        &format!("exec '{}' \"$@\"\n", *LUNE),
    );
    let calls = scratch.join("calls.log");
    let stamp_file = scratch.join("stage1.stamp");
    let claude_script = format!(
        "printf '%s\\n' \"$*\" | tr '\\n' ' ' >> '{calls}'\n\
         printf '\\n' >> '{calls}'\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-report\"}}'\n\
         test -n \"$LUNE_FLOW_STEP_STAMP\" || exit 97\n\
         case \"$*\" in\n\
           *\"Audit the diff for correctness bugs\"*)\n\
             old_stamp=$(cat '{stamp_file}')\n\
             if LUNE_FLOW_STEP_STAMP=\"$old_stamp\" lune flow report \"stale report from stage 1\"; then\n\
               exit 98\n\
             fi\n\
             if LUNE_FLOW_STEP_STAMP=\"\" lune flow report \"empty stamp bypass\"; then\n\
               exit 96\n\
             fi\n\
             if env -u LUNE_FLOW_STEP_STAMP lune flow report \"unset stamp bypass\"; then\n\
               exit 95\n\
             fi\n\
             lune flow report \"missing cargo clippy component\" || exit 99\n\
             ;;\n\
           *)\n\
             printf '%s' \"$LUNE_FLOW_STEP_STAMP\" > '{stamp_file}'\n\
             printf 'wip\\n' > dirty.txt\n\
             lune flow report \"gh login expired; run gh auth login\" || exit 99\n\
             ;;\n\
         esac\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Reported blocker and stopping.\"}}]}} }}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"blocked\"}}'\n",
        calls = calls.display(),
        stamp_file = stamp_file.display()
    );
    script(&owned.host.bin().join("claude"), &claude_script);
    let dir = feat.display().to_string();

    said(&lune(
        &owned.host,
        &feat,
        &["flow", "start", "--harness", "claude", "--prompt", "fix it"],
    ));

    let paused = eventually(
        "implement pauses with the agent's report instead of dirty tree or no pull request",
        || {
            let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
            (out.contains("status: step failed") && offers_control(&out, "skip")).then_some(out)
        },
    );
    assert!(paused.contains("pause: step failed"), "{paused}");
    assert!(
        paused.contains("implement reported: gh login expired; run gh auth login"),
        "{paused}"
    );
    assert!(
        !paused.contains("uncommitted changes") && !paused.contains("no pull request"),
        "report must supersede dirty tree and missing PR:\n{paused}"
    );
    assert!(paused.contains("session: sess-report"), "{paused}");

    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        listed.contains("implement reported: gh login expired; run gh auth login"),
        "{listed}"
    );
    let log = logged(&owned.host);
    assert!(
        log.contains(&format!(
            "flow {dir}: implement reported: gh login expired; run gh auth login"
        )),
        "{log}"
    );

    let refused = lune(&owned.host, &feat, &["flow", "report", "too late"]);
    assert!(
        !refused.status.success(),
        "reporting without LUNE_FLOW_STEP_STAMP must be refused"
    );
    let stage1_stamp = fs::read_to_string(&stamp_file).unwrap();
    let mut paused_report = owned.host.vars().command(&LUNE);
    luned::local_git(&mut paused_report);
    let refused_paused = program::output(
        paused_report
            .current_dir(&feat)
            .env(lune_domain::flows::STEP_STAMP_ENV, &stage1_stamp)
            .args(["flow", "report", "too late"]),
    )
    .unwrap();
    assert!(
        !refused_paused.status.success(),
        "reporting on a paused flow with its prior stamp must be refused"
    );

    said(&lune(&owned.host, &feat, &["flow", "skip"]));
    let review_paused = eventually("review pauses with its report", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        (out.contains("stage: 2/3 review") && out.contains("status: step failed")).then_some(out)
    });
    assert!(
        review_paused.contains("review reported: missing cargo clippy component"),
        "{review_paused}"
    );
    let recorded = fs::read_to_string(&calls).unwrap();
    let review_calls = recorded
        .lines()
        .filter(|line| line.contains("Audit the diff for correctness bugs"))
        .count();
    assert_eq!(
        review_calls, 1,
        "review stage must not rerun after reporting:\n{recorded}"
    );
    assert!(
        recorded.contains("lune flow report"),
        "the step prompt must name lune flow report:\n{recorded}"
    );

    said(&lune(&owned.host, &feat, &["flow", "abort"]));
}

struct ShipClone {
    owned: Owned,
    _scratch: tempfile::TempDir,
    clone: PathBuf,
    calls: PathBuf,
}

impl ShipClone {
    fn new() -> ShipClone {
        let mut owned = Owned::new();
        owned.spawn_mux(|_| {});
        let scratch = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let (up, clone) = (root.join("up"), root.join("n"));
        cloned_as_wt(&root, &up, &clone);
        origin_on_github(&up, &clone);
        let calls = root.join("ship-calls.log");
        let claude_script = format!(
            r#"prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--" ]; then
    prompt="$arg"
    break
  fi
  prev="$arg"
done
printf 'CWD=%s PROMPT=%s\n' "$(pwd)" "$(printf '%s' "$prompt" | tr '\n' ' ')" >> '{calls}'
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-ship"}}'
printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"done"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
"#,
            calls = calls.display(),
        );
        script(&owned.host.bin().join("claude"), &claude_script);
        ShipClone {
            owned,
            _scratch: scratch,
            clone,
            calls,
        }
    }

    fn branch(&self, name: &str) -> PathBuf {
        let main = self.clone.join("main");
        said(&lune(&self.owned.host, &main, &["start", name]));
        let wt = self.clone.join(name);
        fs::write(wt.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
        git(&wt, &["add", &format!("{name}.txt")]);
        git(&wt, &["commit", "-q", "-m", name]);
        git(&wt, &["push", "-q", "-u", "origin", name]);
        wt
    }

    fn open_draft(&self, wt: &Path, name: &str, number: u32) {
        self.owned.host.gh.open(
            name,
            &json!({
                "state": "OPEN",
                "isDraft": true,
                "url": format!("https://github.com/owner/repo/pull/{number}"),
                "baseRefName": "main",
                "headRefName": name,
                "headRefOid": head_oid(wt),
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": [
                    {
                        "__typename": "CheckRun",
                        "name": "ci",
                        "status": "COMPLETED",
                        "conclusion": "SUCCESS"
                    }
                ]
            }),
        );
    }

    fn ship(&self, wt: &Path, prompt: &str, skills: &[&str]) {
        let mut args = vec!["flow", "start", "--harness", "claude", "--prompt", prompt];
        args.extend(skills);
        said(&lune(&self.owned.host, wt, &args));
    }

    fn status(&self, wt: &Path) -> String {
        said(&lune(&self.owned.host, wt, &["flow", "status"]))
    }

    fn reaches_land(&self, what: &str, wt: &Path, stage: &str) {
        eventually(what, || {
            let out = self.status(wt);
            (out.contains(stage) && out.contains("status: pull request is a draft")).then_some(())
        });
    }

    fn calls(&self) -> String {
        fs::read_to_string(&self.calls).unwrap()
    }
}

const NO_PULL_NUDGE: &str = "Your run ended without an open pull request.";

#[test]
fn a_picked_skill_replaces_the_review_stage_and_survives_a_luned_restart() {
    let mut ship = ShipClone::new();
    let one = ship.branch("ship-one");
    ship.ship(&one, "implement one", &["--skills", "tigerstyle"]);
    let paused_one = eventually("ship-one pauses after implement with no PR yet", || {
        let out = ship.status(&one);
        (out.contains("status: no pull request") && offers_control(&out, "skip")).then_some(out)
    });
    assert!(paused_one.contains("stage: 1/3 implement"), "{paused_one}");

    ship.owned.stop_daemon();
    ship.owned.start_daemon();
    eventually("ship-one is ready to skip after restart", || {
        offers_control(&ship.status(&one), "skip").then_some(())
    });
    ship.open_draft(&one, "ship-one", 101);
    said(&lune(&ship.owned.host, &one, &["flow", "skip"]));
    ship.reaches_land(
        "ship-one runs 1-skill review and reaches land",
        &one,
        "stage: 3/3 land",
    );
    let one_log = logged(&ship.owned.host);
    assert!(
        one_log.contains("stage 2/3 tigerstyle (skill tigerstyle)"),
        "single picked skill must survive restart and run in review stage:\n{one_log}"
    );

    let log = ship.calls();
    let one_implement = log
        .lines()
        .find(|line| line.contains("implement one"))
        .unwrap_or_else(|| panic!("missing implement call for ship-one:\n{log}"));
    assert!(
        one_implement.contains("`gh pr create --draft`"),
        "a branch without a pull request opens it as a draft:\n{one_implement}"
    );
    let one_nudged = log
        .lines()
        .filter(|line| line.contains(NO_PULL_NUDGE))
        .count();
    assert_eq!(
        one_nudged, 1,
        "ship-one resumes its session once before pausing for no PR:\n{log}"
    );
    let one_review = log
        .lines()
        .find(|line| !line.contains("implement one") && !line.contains(NO_PULL_NUDGE))
        .unwrap_or_else(|| panic!("missing review call for ship-one:\n{log}"));
    assert!(one_review.contains("tigerstyle"), "{one_review}");
    assert!(
        !one_review.contains("Audit the diff for correctness bugs:")
            && !one_review.contains("Audit the diff for state and invariant flaws:"),
        "ship-one review must only ask for tigerstyle:\n{one_review}"
    );
}

#[test]
fn three_picked_skills_run_together_in_the_review_stage() {
    let ship = ShipClone::new();
    let three = ship.branch("ship-three");
    ship.open_draft(&three, "ship-three", 102);
    ship.ship(
        &three,
        "implement three",
        &["--skills", "security-audit,tigerstyle,code-review"],
    );
    ship.reaches_land(
        "ship-three finishes 3-skill review and reaches land",
        &three,
        "stage: 3/3 land",
    );
    let three_log = logged(&ship.owned.host);
    assert!(
        three_log.contains("stage 2/3 review (skills security-audit, tigerstyle, code-review)"),
        "all three picked skills must appear in stage log:\n{three_log}"
    );

    let log = ship.calls();
    let three_implement = log
        .lines()
        .find(|line| line.contains("implement three"))
        .unwrap_or_else(|| panic!("missing implement call for ship-three:\n{log}"));
    assert!(
        three_implement.contains("`gh pr create`") && !three_implement.contains("--draft"),
        "a branch that already has a draft does not claim it:\n{three_implement}"
    );
    let three_review = log
        .lines()
        .find(|line| !line.contains("implement three"))
        .unwrap_or_else(|| panic!("missing review call for ship-three:\n{log}"));
    for skill in ["security-audit", "tigerstyle", "code-review"] {
        assert!(
            three_review.contains(skill),
            "{skill} missing:\n{three_review}"
        );
    }
    assert!(
        !three_review.contains("Audit the diff for correctness bugs:"),
        "ship-three review must replace defaults:\n{three_review}"
    );
}

#[test]
fn a_ship_with_no_skill_picked_has_no_review_stage() {
    let ship = ShipClone::new();
    let zero = ship.branch("ship-zero");
    ship.open_draft(&zero, "ship-zero", 103);
    ship.ship(&zero, "implement zero", &["--skills", ""]);
    ship.reaches_land(
        "ship-zero skips review and reaches 2/2 land",
        &zero,
        "stage: 2/2 land",
    );
    let log = ship.calls();
    assert_eq!(
        log.lines().count(),
        1,
        "ship-zero must run only implement and never a review stage:\n{log}"
    );
}

#[test]
fn a_ship_that_picks_no_skills_runs_the_default_review() {
    let ship = ShipClone::new();
    let default = ship.branch("ship-default");
    ship.open_draft(&default, "ship-default", 104);
    ship.ship(&default, "implement default", &[]);
    ship.reaches_land(
        "ship-default finishes default review and reaches land",
        &default,
        "stage: 3/3 land",
    );
    let log = logged(&ship.owned.host);
    assert!(
        log.contains("stage 2/3 review (skills correctness-review, state-invariants-review)"),
        "default config review skills must stay intact:\n{log}"
    );
}

#[test]
fn a_ship_flow_opens_its_pull_request_as_a_draft_and_marks_it_ready_before_landing() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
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
    let main = clone.join("main");

    let calls = scratch.join("draft-calls.log");
    let claude_script = format!(
        r#"prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--" ]; then
    prompt="$arg"
    break
  fi
  prev="$arg"
done
printf 'PROMPT=%s\n' "$(printf '%s' "$prompt" | tr '\n' ' ')" >> '{calls}'
case "$prompt" in
*'gh pr create --draft'*)
  pulls="${{0%/*}}/pulls"
  branch=$(git symbolic-ref HEAD)
  branch=${{branch#refs/heads/}}
  head=$(git rev-parse HEAD)
  printf '{{"state":"OPEN","isDraft":true,"url":"https://github.com/owner/repo/pull/105","baseRefName":"main","headRefName":"%s","headRefOid":"%s","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","statusCheckRollup":[{{"__typename":"CheckRun","name":"ci","status":"COMPLETED","conclusion":"SUCCESS"}}]}}' "$branch" "$head" > "$pulls/$branch.writing"
  mv "$pulls/$branch.writing" "$pulls/$branch.json"
  ;;
esac
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-draft"}}'
printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"done"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
"#,
        calls = calls.display(),
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    said(&lune(&owned.host, &main, &["start", "ship-draft"]));
    let wt = clone.join("ship-draft");
    fs::write(wt.join("ship-draft.txt"), "ship-draft\n").unwrap();
    git(&wt, &["add", "ship-draft.txt"]);
    git(&wt, &["commit", "-q", "-m", "ship-draft"]);
    git(&wt, &["push", "-q", "-u", "origin", "ship-draft"]);

    said(&lune(
        &owned.host,
        &wt,
        &[
            "flow",
            "start",
            "--harness",
            "claude",
            "--prompt",
            "implement draft",
            "--skills",
            "tigerstyle",
        ],
    ));
    eventually("the flow marks its draft ready and merges it", || {
        (owned.host.gh.merges() > 0).then_some(())
    });
    assert_eq!(
        owned.host.gh.readied(),
        ["https://github.com/owner/repo/pull/105"],
        "the flow marks the draft it opened ready once"
    );

    let log = fs::read_to_string(&calls).unwrap();
    let prompts: Vec<&str> = log.lines().collect();
    assert_eq!(
        prompts.len(),
        2,
        "implement and review run once each:\n{log}"
    );
    assert!(
        prompts[0].contains("implement draft") && prompts[0].contains("`gh pr create --draft`"),
        "{log}"
    );
    assert!(prompts[1].contains("tigerstyle"), "{log}");
    eventually("the flow says it merged", || {
        said(&lune(&owned.host, &wt, &["flow", "status"]))
            .contains("merged")
            .then_some(())
    });
}

#[test]
fn review_picked_skills_runs_one_or_three_audits_tags_findings_and_refuses_zero() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, _clone, main, head1) = setup_review_pr_repo(&scratch);
    let state_dir = scratch.join("fake-state");
    fs::create_dir_all(&state_dir).unwrap();
    let head_file = state_dir.join("head.sha");
    fs::write(&head_file, &head1).unwrap();
    install_fake_review_gh(owned.host.bin(), &state_dir);

    let triage_prompts_log = state_dir.join("triage-prompt.txt");
    let lune_state_dir = owned.host.home.path().join(".local/state/lune");
    let claude_script = format!(
        r#"prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--" ]; then
    prompt="$arg"
    break
  fi
  prev="$arg"
done
head_sha=$(cat '{head_file}')
review_dir="{lune_state}/reviews/acme/widget/42/$head_sha"
mkdir -p "$review_dir"
case "$prompt" in
  "/tigerstyle "*)
    printf '%s\n' '## TigerStyle' '- retry.rs:1 bound shift count' > "$review_dir/audit-tigerstyle.md"
    ;;
  "/make-illegal-states-unrepresentable "*)
    printf '%s\n' '## Illegal states' '- retry.rs:1 wrap retry count' > "$review_dir/audit-make-illegal-states-unrepresentable.md"
    ;;
  "/thermo-nuclear-review "*)
    printf '%s\n' '## Thermo nuclear' '- retry.rs:1 shift overflow' > "$review_dir/audit-thermo-nuclear-review.md"
    ;;
  "Triage the review findings for pull request "*)
    printf '%s' "$prompt" > '{triage_prompt}'
    printf '%s\n' 'Triaged summary.' > "$review_dir/findings.incoming.md"
    if [ -f "$review_dir/audit-thermo-nuclear-review.md" ]; then
      cat > "$review_dir/review.incoming.json" <<JSON
{{
  "head_sha": "$head_sha",
  "summary": "Three-skill review summary.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "tigerstyle",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "bound shift count",
      "body": "should we assert n < 64?"
    }},
    {{
      "id": "f2",
      "tag": "follow-up",
      "skill": "thermo-nuclear-review",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "shift overflow",
      "body": "follow-up: checked_shl"
    }},
    {{
      "id": "f3",
      "tag": "comment",
      "skill": "make-illegal-states-unrepresentable, tigerstyle",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "wrap retry count",
      "body": "introduce RetryAttempt newtype"
    }}
  ]
}}
JSON
    else
      cat > "$review_dir/review.incoming.json" <<JSON
{{
  "head_sha": "$head_sha",
  "summary": "Single-skill review summary.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "tigerstyle",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "bound shift count",
      "body": "should we assert n < 64?"
    }}
  ]
}}
JSON
    fi
    ;;
  *)
    echo "unexpected prompt: $prompt" >&2
    exit 1
    ;;
esac
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-rev"}}'
printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"done"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
"#,
        head_file = head_file.display(),
        lune_state = lune_state_dir.display(),
        triage_prompt = triage_prompts_log.display(),
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    let zero_refused = lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
            "--skills",
            "",
        ],
    );
    assert!(
        !zero_refused.status.success(),
        "review with 0 skills must be refused"
    );
    let zero_err = String::from_utf8_lossy(&zero_refused.stderr);
    assert!(
        zero_err.contains("at least one skill"),
        "expected clear refusal message, got: {zero_err}"
    );

    let out = said(&lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
            "--skills",
            "tigerstyle",
        ],
    ));
    let worktree = PathBuf::from(out.trim());
    let status1 = eventually("1-skill review finishes", || {
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        status.contains("status: reviewed").then_some(status)
    });
    assert!(status1.contains("stage: 2/2 triage"), "{status1}");

    let review_dir_1 = lune_state_dir.join("reviews/acme/widget/42").join(&head1);
    assert!(review_dir_1.join("audit-tigerstyle.md").is_file());
    assert!(!review_dir_1.join("audit-thermo-nuclear-review.md").exists());
    let triage_1 = fs::read_to_string(&triage_prompts_log).unwrap();
    assert!(triage_1.contains("audit-tigerstyle.md"), "{triage_1}");
    assert!(
        !triage_1.contains("audit-thermo-nuclear-review.md"),
        "{triage_1}"
    );
    let report1 = lune_domain::reviews::ReviewReport::parse(
        &fs::read_to_string(review_dir_1.join("review.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report1.findings().len(), 1);
    assert_eq!(report1.findings()[0].skill().as_str(), "tigerstyle");

    git(&up, &["checkout", "-q", "pr-42"]);
    fs::write(
        up.join("retry.rs"),
        "pub fn retry(n: u32) -> u64 { 1_u64.checked_shl(n).unwrap_or(u64::MAX) }\n",
    )
    .unwrap();
    git(&up, &["add", "retry.rs"]);
    git(&up, &["commit", "-q", "-m", "Cap retry shift"]);
    let head2 = head_oid(&up);
    git(&up, &["update-ref", "refs/pull/42/head", &head2]);
    git(&up, &["checkout", "-q", "main"]);
    fs::write(&head_file, &head2).unwrap();

    said(&lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
            "--skills",
            "make-illegal-states-unrepresentable,thermo-nuclear-review,tigerstyle",
        ],
    ));
    let status2 = eventually("3-skill review finishes", || {
        let dir2 = lune_state_dir
            .join("reviews/acme/widget/42")
            .join(&head2)
            .join("review.json");
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        (dir2.is_file() && status.contains("status: reviewed")).then_some(status)
    });
    assert!(status2.contains("stage: 4/4 triage"), "{status2}");

    let review_dir_2 = lune_state_dir.join("reviews/acme/widget/42").join(&head2);
    for file in [
        "audit-make-illegal-states-unrepresentable.md",
        "audit-thermo-nuclear-review.md",
        "audit-tigerstyle.md",
    ] {
        assert!(
            review_dir_2.join(file).is_file(),
            "missing expected audit artifact {file}"
        );
    }
    let triage_2 = fs::read_to_string(&triage_prompts_log).unwrap();
    for file in [
        "audit-make-illegal-states-unrepresentable.md",
        "audit-thermo-nuclear-review.md",
        "audit-tigerstyle.md",
    ] {
        assert!(
            triage_2.contains(file),
            "triage prompt must reference {file}:\n{triage_2}"
        );
    }
    let report2 = lune_domain::reviews::ReviewReport::parse(
        &fs::read_to_string(review_dir_2.join("review.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report2.findings().len(), 3);
    assert_eq!(report2.findings()[0].skill().as_str(), "tigerstyle");
    assert_eq!(
        report2.findings()[1].skill().as_str(),
        "thermo-nuclear-review"
    );
    assert_eq!(
        report2.findings()[2].skill().as_str(),
        "make-illegal-states-unrepresentable, tigerstyle"
    );
}

#[test]
fn lune_own_pr_review_and_fix_flow_commits_locally_without_pushing_and_records_outcomes() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, _clone, main, head1) = setup_review_pr_repo(&scratch);

    let state_dir = scratch.join("gh-state");
    fs::create_dir_all(&state_dir).unwrap();
    let head_file = state_dir.join("head.sha");
    fs::write(&head_file, &head1).unwrap();
    let gh_log = state_dir.join("gh.log");
    let gh_script = format!(
        r#"printf '%s\n' "$*" >> '{gh_log}'
case "$*" in
  *--method*POST*|*--method*PUT*|*--method*PATCH*|*--method*DELETE*|*"-X POST"*|*"-X PUT"*|*"-X PATCH"*|*"-X DELETE"*|*" -f "*|*" -F "*|*--field*|*--raw-field*|*--input*|"pr review"*|"pr comment"*|"pr merge"*|"pr edit"*|"issue create"*)
    echo "FORBIDDEN WRITE CALL: $*" >&2
    exit 99
    ;;
esac
head_sha=$(cat '{head_file}')
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  cat <<JSON
{{"title":"Add retry backoff","body":"Closes #100.","baseRefName":"main","headRefName":"pr-42","headRefOid":"$head_sha","author":{{"login":"Lorenzo"}},"state":"OPEN","isDraft":false,"url":"https://github.com/acme/widget/pull/42","closingIssuesReferences":[],"comments":[],"reviews":[]}}
JSON
  exit 0
fi
if [ "$1" = "api" ] && [ "$2" = "user" ]; then
  printf '%s\n' 'lorenzo'
  exit 0
fi
if [ "$1" = "api" ]; then
  case "$*" in
    *application/vnd.github.v3.diff*)
      cat <<'DIFF'
diff --git a/retry.rs b/retry.rs
new file mode 100644
--- /dev/null
+++ b/retry.rs
@@ -0,0 +1 @@
+pub fn retry(n: u32) -> u64 {{ 1 << n }}
DIFF
      exit 0
      ;;
  esac
  printf '%s\n' '[]'
  exit 0
fi
if [ "$1" = "repo" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{{"defaultBranchRef":{{"name":"main"}},"parent":null,"url":"https://github.com/acme/widget"}}'
  exit 0
fi
echo "unexpected gh args: $*" >&2
exit 1
"#,
        gh_log = gh_log.display(),
        head_file = head_file.display(),
    );
    script(&owned.host.bin().join("gh"), &gh_script);

    let triage_prompts_log = state_dir.join("triage-prompts.log");
    let fix_prompts_log = state_dir.join("fix-prompts.log");
    let lune_state = owned.host.home.path().join(".local/state/lune");
    let claude_script = format!(
        r##"prompt=""
for arg in "$@"; do
  prompt="$arg"
done
head_sha=$(cat '{head_file}')
review_dir="{lune_state}/reviews/acme/widget/42/$head_sha"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-own-pr"}}'
case "$prompt" in
  *"Audit the diff for correctness bugs:"*)
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"# Correctness\n- shift overflow"}}]}} }}'
    ;;
  *"Audit the diff for state and invariant flaws:"*)
    mkdir -p "$review_dir"
    printf '%s\n' '# State invariants' > "$review_dir/audit-state-invariants-review.md"
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"wrote audit-state-invariants-review.md"}}]}} }}'
    ;;
  *"fix-outcomes.incoming.json"*)
    printf '%s\n' "$prompt" >> '{fix_prompts_log}'
    printf '%s\n' 'pub fn retry(n: u32) -> u64 {{ 1_u64.checked_shl(n).unwrap_or(u64::MAX) }}' > retry.rs
    git add retry.rs
    git -c user.name=Test -c user.email=test@example.com commit -q -m "Fix shift overflow"
    fix_sha=$(git rev-parse HEAD)
    cat > "$review_dir/fix-outcomes.incoming.json" <<JSON
{{"outcomes":[
  {{"id":"f1","status":"fixed","sha":"$fix_sha"}},
  {{"id":"f2","status":"not-fixed","reason":"needs wider refactor"}}
]}}
JSON
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"fixed f1"}}]}} }}'
    ;;
  *)
    printf '%s\n' "$prompt" >> '{triage_prompts_log}'
    mkdir -p "$review_dir"
    printf '%s\n' '# Findings' > "$review_dir/findings.incoming.md"
    cat > "$review_dir/review.incoming.json" <<JSON
{{
  "head_sha": "$head_sha",
  "mode": "own-pr",
  "summary": "Adds retry helper.",
  "findings": [
    {{
      "id": "f1",
      "tag": "fix",
      "skill": "thermo-nuclear",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "Shift overflow",
      "body": "Use checked_shl instead of 1 << n."
    }},
    {{
      "id": "f2",
      "tag": "fix",
      "skill": "illegal-states",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "Bound attempt count",
      "body": "Introduce a bounded Attempt type."
    }},
    {{
      "id": "f3",
      "tag": "follow-up",
      "skill": "illegal-states",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "Add jitter later",
      "body": "Track jitter in a follow-up."
    }}
  ]
}}
JSON
    printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"triaged own pr"}}]}} }}'
    ;;
esac
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
"##,
        head_file = head_file.display(),
        lune_state = lune_state.display(),
        triage_prompts_log = triage_prompts_log.display(),
        fix_prompts_log = fix_prompts_log.display(),
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    let out = said(&lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
        ],
    ));
    let worktree = PathBuf::from(out.trim());
    assert!(worktree.is_dir(), "worktree should exist: {out}");

    eventually("own-PR review completes", || {
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        status.contains("status: reviewed").then_some(status)
    });

    let review_dir = lune_state.join("reviews/acme/widget/42").join(&head1);
    let report = lune_domain::reviews::ReviewReport::parse(
        &fs::read_to_string(review_dir.join("review.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report.mode(), lune_domain::reviews::ReviewMode::OwnPr);
    assert_eq!(report.findings().len(), 3);
    assert!(report.findings()[0].is_picked());
    assert!(report.findings()[1].is_picked());
    assert!(!report.findings()[2].is_picked());

    let triage_prompt = fs::read_to_string(&triage_prompts_log).unwrap();
    assert!(
        !triage_prompt.contains("/my-voice"),
        "own-PR triage must skip /my-voice:\n{triage_prompt}"
    );
    assert!(
        triage_prompt.contains(r#""mode": "own-pr""#),
        "{triage_prompt}"
    );

    let post_refused = lune(
        &owned.host,
        &worktree,
        &["review", "--post", "https://github.com/acme/widget/pull/42"],
    );
    assert!(
        !post_refused.status.success(),
        "review --post must refuse own-PR reviews"
    );
    assert!(
        String::from_utf8_lossy(&post_refused.stderr).contains("own pull request"),
        "{}",
        String::from_utf8_lossy(&post_refused.stderr)
    );

    let target_dir = worktree.display().to_string();
    let projects = crate::starts::projects_of(&owned);
    let worktree_id = projects
        .iter()
        .flat_map(|project| project.worktrees().into_iter().flatten())
        .find(|wt| wt.folder == target_dir)
        .map(|wt| wt.id)
        .expect("reviewed worktree must exist in daemon");

    let mut shown = crate::layouts::Shown::new(&owned, worktree_id, 80, 24);
    let _ = shown.until(
        "finished review opens Findings view in background",
        |laid| {
            laid.views.iter().any(|view| {
                matches!(
                    view.found,
                    Some(luned::api::show_response::view::Found::Findings(()))
                )
            })
        },
    );
    drop(shown);

    let folder = crate::host::folder_in(owned.host.runtime.path()).unwrap();
    let pr_page =
        lune_protocol::github::GitHubPullPage::parse("https://github.com/acme/widget/pull/42")
            .unwrap();
    let reviewed_oid = lune_domain::flows::GitOid::parse(&head1).unwrap();
    let fix_ctx = lune_domain::flows::ReviewFixContext::new(
        pr_page,
        reviewed_oid,
        vec![
            lune_domain::reviews::FindingId::parse("f1").unwrap(),
            lune_domain::reviews::FindingId::parse("f2").unwrap(),
        ],
    )
    .unwrap();
    let fix_req = lune_domain::flows::start_review_fix_request(
        lune_domain::projects::WorktreeId::of(worktree_id).unwrap(),
        lune_domain::agent::FlowHarness::ClaudeCode,
        &fix_ctx,
    );
    owned.runtime.block_on(async {
        let mut daemon = luned::connect(&folder, crate::host::PATIENT).await.unwrap();
        daemon.start_review_fix_flow(fix_req).await.unwrap();
    });

    eventually_showing(
        "fix flow finishes and records outcomes in review.json",
        || {
            let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
            assert!(
                !status.contains("pause:"),
                "fix flow paused unexpectedly:\n{status}\nlog:\n{}",
                logged(&owned.host)
            );
            let parsed = fs::read_to_string(review_dir.join("review.json"))
                .ok()
                .and_then(|raw| lune_domain::reviews::ReviewReport::parse(&raw).ok());
            match parsed {
                Some(parsed)
                    if parsed.findings()[0].fixed_sha().is_some()
                        && status.contains("status: fixed") =>
                {
                    Ok(parsed)
                }
                _ => Err(flow_stood(&owned.host, &worktree)),
            }
        },
    );

    let fix_head = head_oid(&worktree);
    assert_ne!(
        fix_head, head1,
        "fix agent should have created a local commit"
    );
    let final_report = lune_domain::reviews::ReviewReport::parse(
        &fs::read_to_string(review_dir.join("review.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        final_report.findings()[0]
            .fixed_sha()
            .map(lune_domain::flows::GitOid::as_str),
        Some(fix_head.as_str())
    );
    assert_eq!(
        final_report.findings()[1]
            .not_fixed_reason()
            .map(lune_domain::reviews::FindingSummary::as_str),
        Some("needs wider refactor")
    );
    let final_md = fs::read_to_string(review_dir.join("findings.md")).unwrap();
    assert!(final_md.contains(&fix_head[..7]), "{final_md}");
    assert!(final_md.contains("needs wider refactor"), "{final_md}");

    let up_pr_head = program::output(
        Command::new("git")
            .current_dir(&up)
            .args(["rev-parse", "refs/heads/pr-42"]),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&up_pr_head.stdout).trim(),
        head1,
        "fix agent must NOT push to upstream"
    );
    let fix_prompt = fs::read_to_string(&fix_prompts_log).unwrap();
    assert!(fix_prompt.contains("Do NOT push to GitHub"), "{fix_prompt}");

    let gh_calls = fs::read_to_string(&gh_log).unwrap();
    assert!(!gh_calls.contains("POST"), "{gh_calls}");
    assert!(!gh_calls.contains("pr review"), "{gh_calls}");
}

#[tokio::test(flavor = "current_thread")]
async fn followup_finding_files_issue_via_fake_gh_records_url_and_blocks_duplicate() {
    let host = Host::new();
    let _running = crate::host::start(host.vars()).unwrap();
    let repo = tempfile::tempdir().unwrap();
    let pr =
        lune_protocol::github::GitHubPullPage::parse("https://github.com/o/n/pull/42").unwrap();
    let head = lune_domain::flows::GitOid::parse(&"e".repeat(40)).unwrap();
    let review_dir =
        lune_domain::reviews::review_dir(&host.home.path().join(".local/state/lune"), &pr, &head)
            .unwrap();
    let report = lune_domain::reviews::ReviewReport::parse(&format!(
        r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds retry backoff","findings":[
            {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
            {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","start_line":10,"line":14,"side":"RIGHT","summary":"Add retry jitter","body":"Use bounded jitter between retry attempts."}}
        ]}}"#
    ))
    .unwrap();
    luned::flows::review_store::save_review_dir(&review_dir, &report, Some("Adds retry backoff"))
        .unwrap();

    let f2 = lune_domain::reviews::FindingId::parse("f2").unwrap();
    let finding = report.finding(&f2).unwrap();
    let body = lune_domain::reviews::format_followup_issue_body(&pr, &head, finding);
    assert_eq!(host.gh.created(), None);

    let folder = crate::host::folder_in(host.runtime.path()).unwrap();
    let mut daemon = luned::connect(&folder, crate::host::PATIENT).await.unwrap();
    let created = daemon
        .create_issue(luned::api::CreateIssueRequest {
            on: None,
            dir: repo.path().display().to_string(),
            repository: pr.repository().to_string(),
            title: finding.summary().as_str().to_owned(),
            body: body.clone(),
            label: None,
        })
        .await
        .unwrap()
        .into_inner()
        .message()
        .await
        .unwrap()
        .unwrap();
    let filed = luned::issues::Filed::of(created).unwrap();
    let issue_url = filed.link().url();
    assert_eq!(issue_url, "https://github.com/o/n/issues/360");

    let gh_created = host
        .gh
        .created()
        .expect("fake gh recorded issue create")
        .join("\n");
    assert!(
        gh_created
            .contains("issue create --title Add retry jitter --body-file - --repo github.com/o/n"),
        "unexpected gh invocation: {gh_created}"
    );
    assert!(
        gh_created.contains("Use bounded jitter between retry attempts."),
        "{gh_created}"
    );
    assert!(gh_created.contains("src/client.rs:10-14"), "{gh_created}");
    assert!(gh_created.contains(pr.url()), "{gh_created}");

    let link = lune_domain::reviews::IssueLink::parse(&issue_url).unwrap();
    let updated =
        luned::flows::review_store::record_finding_issue(&review_dir, &head, &f2, link.clone())
            .unwrap();
    assert_eq!(updated.finding(&f2).unwrap().issue_url(), Some(&link));

    let reloaded = lune_domain::reviews::ReviewReport::parse(
        &fs::read_to_string(review_dir.join("review.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(reloaded.finding(&f2).unwrap().issue_url(), Some(&link));

    let markdown = fs::read_to_string(review_dir.join("findings.md")).unwrap();
    assert!(markdown.contains("[filed: #360]"), "{markdown}");
    assert!(markdown.contains(&issue_url), "{markdown}");

    assert!(
        luned::flows::review_store::record_finding_issue(
            &review_dir,
            &head,
            &f2,
            lune_domain::reviews::IssueLink::parse("https://github.com/o/n/issues/361").unwrap(),
        )
        .is_err(),
        "already-filed finding cannot be filed a second time"
    );
}

#[test]
fn lune_review_respects_config_review_skills_and_voice_skill_overrides() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, _clone, main, head1) = setup_review_pr_repo(&scratch);
    let state_dir = scratch.join("fake-state");
    fs::create_dir_all(&state_dir).unwrap();
    let head_file = state_dir.join("head.sha");
    fs::write(&head_file, &head1).unwrap();
    install_fake_review_gh(owned.host.bin(), &state_dir);

    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[review]\nskills = [\"custom-audit\"]\nvoice_skill = \"initial-voice\"\n",
    )
    .unwrap();

    let triage_prompts_log = state_dir.join("triage-prompt.txt");
    let lune_state_dir = owned.host.home.path().join(".local/state/lune");
    let claude_script = format!(
        r#"prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--" ]; then
    prompt="$arg"
    break
  fi
  prev="$arg"
done
head_sha=$(cat '{head_file}')
review_dir="{lune_state}/reviews/acme/widget/42/$head_sha"
mkdir -p "$review_dir"
case "$prompt" in
  "/custom-audit "*)
    printf '%s\n' '[review]' 'voice_skill = "team-voice"' > '{config}'
    printf '%s\n' '## Custom audit' '- retry.rs:1 check shift' > "$review_dir/audit-custom-audit.md"
    ;;
  "/team-voice "*)
    printf '%s' "$prompt" > '{triage_prompt}'
    printf '%s\n' '# Findings' > "$review_dir/findings.incoming.md"
    cat > "$review_dir/review.incoming.json" <<JSON
{{
  "head_sha": "$head_sha",
  "summary": "Custom review.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "custom-audit",
      "path": "retry.rs",
      "line": 1,
      "side": "RIGHT",
      "summary": "check shift",
      "body": "mind capping n?"
    }}
  ]
}}
JSON
    ;;
  *)
    echo "unexpected prompt: $prompt" >&2
    exit 1
    ;;
esac
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-cfg"}}'
printf '%s\n' '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"done"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done"}}'
"#,
        config = config_dir.join("config.toml").display(),
        head_file = head_file.display(),
        lune_state = lune_state_dir.display(),
        triage_prompt = triage_prompts_log.display(),
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    let out = said(&lune(
        &owned.host,
        &main,
        &[
            "review",
            "https://github.com/acme/widget/pull/42",
            "--harness",
            "claude",
        ],
    ));
    let worktree = PathBuf::from(out.trim());
    eventually("configured review flow finishes", || {
        let status = said(&lune(&owned.host, &worktree, &["flow", "status"]));
        status.contains("status: reviewed").then_some(status)
    });

    let review_dir = lune_state_dir
        .join("reviews")
        .join("acme")
        .join("widget")
        .join("42")
        .join(&head1);
    assert!(review_dir.join("audit-custom-audit.md").is_file());
    assert!(!review_dir.join("audit-correctness-review.md").exists());
    let triage_prompt = fs::read_to_string(&triage_prompts_log).unwrap();
    assert!(triage_prompt.starts_with("/team-voice "), "{triage_prompt}");
    assert!(triage_prompt.contains("`/team-voice`"), "{triage_prompt}");
    assert!(!triage_prompt.contains("/my-voice"), "{triage_prompt}");
}

#[test]
fn a_landed_flow_removes_a_built_cargo_worktree_and_logs_kept_ignored_files() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone, main) = github_clone(&scratch);

    let cargo_home = scratch.join("cargo-home");
    fs::create_dir(&cargo_home).unwrap();
    let write_and_build = |dir: &Path, branch: &str, answer: u32| {
        fs::write(dir.join(".gitignore"), "/target\n/.env\n").unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::create_dir(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            format!("pub fn answer() -> u32 {{ {answer} }}\n"),
        )
        .unwrap();
        let out = program::output(
            Command::new("cargo")
                .args(["check", "--offline", "--quiet"])
                .current_dir(dir)
                .env("CARGO_HOME", &cargo_home)
                .env_remove("CARGO_TARGET_DIR")
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_BUILD_RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS"),
        )
        .unwrap();
        assert!(
            out.status.success(),
            "cargo check failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(dir.join("target/CACHEDIR.TAG").is_file());
        git(
            dir,
            &[
                "add",
                ".gitignore",
                "Cargo.toml",
                "Cargo.lock",
                "src/lib.rs",
            ],
        );
        git(dir, &["commit", "-q", "-m", branch]);
        git(dir, &["push", "-q", "-u", "origin", branch]);
    };

    fake_claude(owned.host.bin());
    land_only(&owned.host);

    said(&lune(&owned.host, &main, &["start", "built"]));
    let built = clone.join("built");
    write_and_build(&built, "built", 43);
    let built_head = head_oid(&built);

    said(&lune(&owned.host, &main, &["start", "secret"]));
    let secret = clone.join("secret");
    write_and_build(&secret, "secret", 44);
    fs::write(secret.join(".env"), "TOKEN=keep\n").unwrap();
    let secret_head = head_oid(&secret);

    let pull = |number: u32, branch: &str, head: &str, state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/owner/repo/pull/{number}"),
            "baseRefName": "main",
            "headRefName": branch,
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"
            }]
        })
    };
    owned
        .host
        .gh
        .open("built", &pull(1, "built", &built_head, "OPEN"));
    owned.host.gh.open_in(
        "github.com/owner/repo",
        "1",
        &pull(1, "built", &built_head, "OPEN"),
    );
    owned
        .host
        .gh
        .open("secret", &pull(2, "secret", &secret_head, "OPEN"));
    owned.host.gh.open_in(
        "github.com/owner/repo",
        "2",
        &pull(2, "secret", &secret_head, "OPEN"),
    );

    said(&lune(
        &owned.host,
        &built,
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
    eventually("the built flow waits to be merged", || {
        let status = said(&lune(&owned.host, &built, &["flow", "status"]));
        status.contains("ready to merge").then_some(())
    });
    owned
        .host
        .gh
        .open("built", &pull(1, "built", &built_head, "MERGED"));
    owned.host.gh.open_in(
        "github.com/owner/repo",
        "1",
        &pull(1, "built", &built_head, "MERGED"),
    );

    let built_dir = built.display().to_string();
    eventually("the built worktree leaves Git and the sidebar", || {
        let projects = owned.host.host().projects?.held?;
        let luned::api::projects::Held::Kept(kept) = projects else {
            return None;
        };
        let [project] = kept.projects.as_slice() else {
            return None;
        };
        let rows = project.worktrees()?;
        (!built.exists() && rows.iter().all(|row| row.folder != built_dir)).then_some(())
    });
    eventually("the built worktree's local branch is deleted", || {
        let mut branches = Command::new("git");
        let listed = program::output(
            luned::local_git(&mut branches)
                .current_dir(&main)
                .args(["branch", "--list", "built"]),
        )
        .unwrap();
        said(&listed).is_empty().then_some(())
    });
    git(&up, &["rev-parse", "--verify", "refs/heads/built"]);

    said(&lune(
        &owned.host,
        &secret,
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
    eventually("the secret flow waits to be merged", || {
        let status = said(&lune(&owned.host, &secret, &["flow", "status"]));
        status.contains("ready to merge").then_some(())
    });
    owned
        .host
        .gh
        .open("secret", &pull(2, "secret", &secret_head, "MERGED"));
    owned.host.gh.open_in(
        "github.com/owner/repo",
        "2",
        &pull(2, "secret", &secret_head, "MERGED"),
    );

    let secret_dir = secret.display().to_string();
    let kept_line = format!("flow {secret_dir}: merged worktree kept: it has ignored files: .env");
    eventually(
        "the worktree with .env is kept and logged by filename",
        || logged(&owned.host).contains(&kept_line).then_some(()),
    );
    assert!(secret.exists());
    assert_eq!(fs::read(secret.join(".env")).unwrap(), b"TOKEN=keep\n");
    git(&main, &["rev-parse", "--verify", "refs/heads/secret"]);
}

#[test]
fn a_merged_ship_removes_rebuildable_and_matching_env_ignores_ship_log_and_retries_kept() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);

    let bare = clone.join(".bare");
    fs::create_dir_all(bare.join("info")).unwrap();
    fs::write(
        bare.join("info/exclude"),
        ".env\nweb/build/\nmutants.out/\ntest.db\n",
    )
    .unwrap();
    fs::write(main.join(".env"), "TOKEN=shared\n").unwrap();

    fake_claude(owned.host.bin());
    land_only(&owned.host);
    let config_path = owned.host.home.path().join(".config/lune/config.toml");
    fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();

    let pull = |number: u32, branch: &str, head: &str, state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/owner/repo/pull/{number}"),
            "baseRefName": "main",
            "headRefName": branch,
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"
            }]
        })
    };

    let make_branch = |name: &str| {
        said(&lune(&owned.host, &main, &["start", name]));
        let dir = clone.join(name);
        fs::write(dir.join(format!("{name}.txt")), "work\n").unwrap();
        git(&dir, &["add", &format!("{name}.txt")]);
        git(&dir, &["commit", "-q", "-m", name]);
        git(&dir, &["push", "-q", "-u", "origin", name]);
        let head = head_oid(&dir);
        (dir, head)
    };

    let (clean_wt, clean_head) = make_branch("clean-ship");
    fs::create_dir_all(clean_wt.join(".ruff_cache/0.17.8")).unwrap();
    fs::write(clean_wt.join(".ruff_cache/.gitignore"), "*\n").unwrap();
    fs::write(
        clean_wt.join(".ruff_cache/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(clean_wt.join(".ruff_cache/0.17.8/entry"), "x").unwrap();
    fs::create_dir_all(clean_wt.join("web/build")).unwrap();
    fs::write(clean_wt.join("web/build/app.js"), "built").unwrap();
    fs::create_dir_all(clean_wt.join("mutants.out")).unwrap();
    fs::write(clean_wt.join("mutants.out/outcomes.json"), "{}").unwrap();
    fs::write(clean_wt.join(".env"), "TOKEN=shared\n").unwrap();

    let (custom_wt, custom_head) = make_branch("custom-ignored");
    fs::create_dir_all(custom_wt.join("web/build")).unwrap();
    fs::write(custom_wt.join("web/build/app.js"), "built").unwrap();
    fs::write(custom_wt.join("test.db"), "sqlite").unwrap();

    let (diff_wt, diff_head) = make_branch("diff-env");
    fs::write(diff_wt.join(".env"), "TOKEN=unique\n").unwrap();

    let (dirty_wt, dirty_head) = make_branch("dirty-wt");
    let (extra_wt, extra_head) = make_branch("extra-commit");

    for (number, name, head) in [
        (1, "clean-ship", &clean_head),
        (2, "custom-ignored", &custom_head),
        (3, "diff-env", &diff_head),
        (4, "dirty-wt", &dirty_head),
        (5, "extra-commit", &extra_head),
    ] {
        let open = pull(number, name, head, "OPEN");
        owned.host.gh.open(name, &open);
        owned
            .host
            .gh
            .open_in("github.com/owner/repo", &number.to_string(), &open);
    }

    said(&lune(
        &owned.host,
        &clean_wt,
        &["flow", "start", "--flow", "land", "--harness", "claude"],
    ));
    let clean_dir = clean_wt.display().to_string();
    eventually("clean-ship opens its ship log view and lands", || {
        let projects = owned.host.host().projects?.held?;
        let luned::api::projects::Held::Kept(kept) = projects else {
            return None;
        };
        let has_log = kept.projects.iter().any(|project| {
            project.worktrees().into_iter().flatten().any(|row| {
                row.folder == clean_dir
                    && row.terminals.iter().any(|term| term.ship_log == Some(true))
            })
        });
        has_log.then_some(())
    });

    for wt in [&custom_wt, &diff_wt, &dirty_wt, &extra_wt] {
        said(&lune(
            &owned.host,
            wt,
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
    }
    for (wt, name, number, head) in [
        (&custom_wt, "custom-ignored", 2, &custom_head),
        (&diff_wt, "diff-env", 3, &diff_head),
        (&dirty_wt, "dirty-wt", 4, &dirty_head),
        (&extra_wt, "extra-commit", 5, &extra_head),
    ] {
        eventually("flow waits to be merged", || {
            let status = said(&lune(&owned.host, wt, &["flow", "status"]));
            status.contains("ready to merge").then_some(())
        });
        if name == "dirty-wt" {
            fs::write(wt.join("uncommitted.txt"), "wip\n").unwrap();
        }
        if name == "extra-commit" {
            fs::write(wt.join("later.txt"), "later\n").unwrap();
            git(wt, &["add", "later.txt"]);
            git(wt, &["commit", "-q", "-m", "extra"]);
        }
        let merged = pull(number, name, head, "MERGED");
        owned.host.gh.open(name, &merged);
        owned
            .host
            .gh
            .open_in("github.com/owner/repo", &number.to_string(), &merged);
    }

    let clean_merged = pull(1, "clean-ship", &clean_head, "MERGED");
    owned.host.gh.open("clean-ship", &clean_merged);
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &clean_merged);

    let row_present = |host: &Host, folder: &str| {
        let Some(projects) = host.host().projects.and_then(|p| p.held) else {
            return true;
        };
        let luned::api::projects::Held::Kept(kept) = projects else {
            return true;
        };
        kept.projects.iter().any(|project| {
            project
                .worktrees()
                .into_iter()
                .flatten()
                .any(|row| row.folder == folder)
        })
    };

    eventually(
        "clean-ship with open ship log, rebuildable files, and matching .env goes",
        || (!clean_wt.exists() && !row_present(&owned.host, &clean_dir)).then_some(()),
    );

    let custom_dir = custom_wt.display().to_string();
    let diff_dir = diff_wt.display().to_string();
    let dirty_dir = dirty_wt.display().to_string();
    let extra_dir = extra_wt.display().to_string();

    let custom_kept =
        format!("flow {custom_dir}: merged worktree kept: it has ignored files: test.db");
    let diff_kept = format!("flow {diff_dir}: merged worktree kept: it has ignored files: .env");
    let dirty_kept = format!(
        "flow {dirty_dir}: merged worktree kept: it has modified or untracked files: uncommitted.txt"
    );
    let extra_kept =
        format!("flow {extra_dir}: merged worktree kept: its HEAD is not its pull request's head");
    eventually(
        "each non-clean worktree is kept with its exact reason",
        || {
            let log = logged(&owned.host);
            (log.contains(&custom_kept)
                && log.contains(&diff_kept)
                && log.contains(&dirty_kept)
                && log.contains(&extra_kept))
            .then_some(())
        },
    );
    assert!(custom_wt.exists());
    assert!(diff_wt.exists());
    assert!(dirty_wt.exists());
    assert!(extra_wt.exists());

    fs::write(
        &config_path,
        "[flows.land]\nstages = [\"land\"]\n\n[prune.projects.n]\nrebuildable = [\"test.db\"]\n",
    )
    .unwrap();
    fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();

    eventually(
        "kept worktree with test.db goes automatically after adding a project pattern",
        || (!custom_wt.exists() && !row_present(&owned.host, &custom_dir)).then_some(()),
    );
    assert!(diff_wt.exists());
    assert!(dirty_wt.exists());
    assert!(extra_wt.exists());

    owned.stop_daemon();
    fs::write(diff_wt.join(".env"), "TOKEN=shared\n").unwrap();
    owned.start_daemon();

    eventually(
        "kept worktree whose .env now matches main goes when luned starts",
        || (!diff_wt.exists() && !row_present(&owned.host, &diff_dir)).then_some(()),
    );
    assert!(dirty_wt.exists());
    assert!(extra_wt.exists());
}

struct ShipsInEveryStage {
    owned: Owned,
    _scratch: tempfile::TempDir,
    calls: PathBuf,
    imp: PathBuf,
    rev: PathBuf,
    fix: PathBuf,
    land: PathBuf,
    paused: PathBuf,
}

impl ShipsInEveryStage {
    fn started() -> ShipsInEveryStage {
        let mut owned = Owned::new();
        owned.spawn_mux(|_| {});
        let scratch = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let (up, clone) = (root.join("up"), root.join("n"));
        cloned_as_wt(&root, &up, &clone);
        origin_on_github(&up, &clone);
        let main = clone.join("main");

        let make_wt = |name: &str| {
            said(&lune(&owned.host, &main, &["start", name]));
            let wt = clone.join(name);
            fs::write(wt.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
            git(&wt, &["add", "."]);
            git(&wt, &["commit", "-m", name]);
            git(&wt, &["push", "-u", "origin", name]);
            wt
        };

        let imp = make_wt("imp");
        let rev = make_wt("rev");
        let fix = make_wt("fix");
        let land = make_wt("land");
        let paused = make_wt("paused");

        let rev_head = head_oid(&rev);
        let fix_head = head_oid(&fix);
        let land_head = head_oid(&land);

        let failed_job_url = "https://github.com/owner/repo/actions/runs/99/job/77";
        let failed_rollup = json!([{
            "__typename": "CheckRun",
            "name": "test",
            "workflowName": "ci",
            "status": "COMPLETED",
            "conclusion": "FAILURE",
            "detailsUrl": failed_job_url,
        }]);
        let pending_rollup = json!([{
            "__typename": "CheckRun",
            "name": "ci",
            "workflowName": "ci",
            "status": "IN_PROGRESS",
            "conclusion": "",
        }]);

        owned.host.gh.open(
            "rev",
            &json!({
                "state": "OPEN",
                "isDraft": false,
                "url": "https://github.com/owner/repo/pull/11",
                "baseRefName": "main",
                "headRefName": "rev",
                "headRefOid": rev_head,
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": [],
            }),
        );
        owned.host.gh.open(
            "fix",
            &json!({
                "state": "OPEN",
                "isDraft": false,
                "url": "https://github.com/owner/repo/pull/12",
                "baseRefName": "main",
                "headRefName": "fix",
                "headRefOid": fix_head,
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": failed_rollup,
            }),
        );
        owned.host.gh.checks(12, "OPEN", &fix_head, &failed_rollup);
        owned
            .host
            .gh
            .log(77, "test\tRun\terror[E0308]: mismatched types\n");
        owned.host.gh.open(
            "land",
            &json!({
                "state": "OPEN",
                "isDraft": false,
                "url": "https://github.com/owner/repo/pull/13",
                "baseRefName": "main",
                "headRefName": "land",
                "headRefOid": land_head,
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": pending_rollup,
            }),
        );

        let config_dir = owned.host.home.path().join(".config/lune");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("config.toml"),
            "[flows.land]\nstages = [{ kind = 'land', effort = 'low' }]\n",
        )
        .unwrap();

        let calls_log = root.join("claude_calls.log");
        let fake_script = format!(
            "wt=$(basename \"$PWD\")\n\
             printf '%s|%s\\n' \"$wt\" \"$*\" >> '{calls}'\n\
             printf '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-%s\"}}\\n' \"$wt\"\n\
             trap 'exit 0' TERM HUP INT\n\
             exec tail -f /dev/null\n",
            calls = calls_log.display(),
        );
        script(&owned.host.bin().join("claude"), &fake_script);

        said(&lune(
            &owned.host,
            &imp,
            &[
                "flow",
                "start",
                "--harness",
                "claude",
                "--prompt",
                "build imp",
            ],
        ));
        said(&lune(
            &owned.host,
            &rev,
            &["flow", "start", "--harness", "claude"],
        ));
        said(&lune(
            &owned.host,
            &fix,
            &[
                "flow",
                "start",
                "--flow",
                "land",
                "--harness",
                "claude",
                "--effort",
                "high",
            ],
        ));
        said(&lune(
            &owned.host,
            &land,
            &["flow", "start", "--flow", "land", "--harness", "claude"],
        ));
        said(&lune(
            &owned.host,
            &paused,
            &[
                "flow",
                "start",
                "--harness",
                "claude",
                "--prompt",
                "paused task",
            ],
        ));

        let flows = ShipsInEveryStage {
            owned,
            _scratch: scratch,
            calls: calls_log,
            imp,
            rev,
            fix,
            land,
            paused,
        };
        eventually_showing(
            "all four active flows reach their target steps and capture sessions",
            || {
                let imp_st = flows.status(&flows.imp);
                let rev_st = flows.status(&flows.rev);
                let fix_st = flows.status(&flows.fix);
                let land_st = flows.status(&flows.land);
                let imp_ok =
                    imp_st.contains("stage: 1/3 implement") && imp_st.contains("session: sess-imp");
                let rev_ok = rev_st.contains("review") && rev_st.contains("session: sess-rev");
                let fix_ok = fix_st.contains("fix CI") && fix_st.contains("session: sess-fix");
                let land_ok =
                    land_st.contains("stage: 1/1 land") && land_st.contains("status: 1/1 CI");
                if imp_ok && rev_ok && fix_ok && land_ok {
                    Ok(())
                } else {
                    Err(format!(
                        "imp:\n{imp_st}\nrev:\n{rev_st}\nfix:\n{fix_st}\nland:\n{land_st}"
                    ))
                }
            },
        );

        eventually("paused flow opens its step before user pauses it", || {
            (!flows.calls_for("paused").is_empty()).then_some(())
        });
        assert!(flows.status(&flows.land).contains("effort: low"));
        assert!(flows.status(&flows.fix).contains("effort: high"));
        said(&lune(&flows.owned.host, &flows.paused, &["flow", "pause"]));
        eventually("user-paused flow settles in paused state", || {
            let st = flows.status(&flows.paused);
            st.contains("pause: paused").then_some(())
        });
        flows
    }

    fn status(&self, wt: &Path) -> String {
        said(&lune(&self.owned.host, wt, &["flow", "status"]))
    }

    fn calls_for(&self, wt: &str) -> Vec<String> {
        fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with(&format!("{wt}|")))
            .map(str::to_owned)
            .collect()
    }

    fn told_all_resumed(&self) -> Option<luned::api::RestartNotice> {
        let notice = self.owned.host.host().restart_notice?;
        notice
            .text
            .contains("Resumed 4 flows and 0 agents after restart")
            .then_some(notice)
    }

    fn all_resume(&self, what: &str) {
        let notice = eventually(what, || {
            let notice = self.told_all_resumed()?;
            let running = [&self.imp, &self.rev]
                .into_iter()
                .all(|wt| !self.status(wt).contains("pause:"));
            let (fix, land) = (self.status(&self.fix), self.status(&self.land));
            let staged = !fix.contains("pause:")
                && !land.contains("pause:")
                && fix.contains("fix CI")
                && land.contains("status: 1/1 CI");
            (running && staged).then_some(notice)
        });
        assert!(!notice.warn, "{notice:?}");
        self.paused_stays();
    }

    fn paused_stays(&self) {
        let status = self.status(&self.paused);
        assert!(
            status.contains("pause: paused"),
            "a flow the user paused stays paused:\n{status}"
        );
    }
}

#[test]
fn ships_in_every_stage_resume_their_sessions_after_a_luned_restart() {
    let mut flows = ShipsInEveryStage::started();
    flows.owned.stop_daemon();
    flows.owned.start_daemon();
    flows.all_resume("all four flows auto-resume after luned-only restart and report summary");

    eventually_showing("each resumed step reuses its session", || {
        for wt in ["imp", "rev", "fix"] {
            let calls = flows.calls_for(wt);
            let resume = format!("--resume sess-{wt}");
            if !calls.iter().any(|line| line.contains(&resume)) {
                return Err(format!("expected {resume} in {calls:?}"));
            }
        }
        Ok(())
    });
    let fix_calls = flows.calls_for("fix");
    assert_eq!(fix_calls.len(), 2, "{fix_calls:?}");
    for call in fix_calls {
        assert!(call.contains("--effort high "), "{call}");
    }
    let vars = flows.owned.host.vars();
    let resumed_events = journal(vars, &["--kind", "flow_resumed"]);
    assert!(
        resumed_events.len() >= 4,
        "expected flow_resumed journal entries: {resumed_events:?}"
    );
    let summary_events = journal(vars, &["--kind", "restart_resumed"]);
    assert!(
        !summary_events.is_empty(),
        "expected restart_resumed journal entry"
    );
}

#[test]
fn ships_in_every_stage_resume_after_luned_and_lune_mux_restart() {
    let mut flows = ShipsInEveryStage::started();
    flows.owned.stop_daemon();
    flows.owned.mux.kill();
    flows.owned.spawn_mux(|_| {});
    flows.owned.start_daemon();
    flows.all_resume("all four flows auto-resume after luned + lune-mux restart");
}

#[test]
fn the_fourth_restart_in_a_row_pauses_the_ships_of_every_stage() {
    let mut flows = ShipsInEveryStage::started();
    for restart in 1..=3 {
        flows.owned.stop_daemon();
        flows.owned.start_daemon();
        eventually(
            &format!("restart {restart} in a row still resumes all four flows"),
            || flows.told_all_resumed(),
        );
    }

    flows.owned.stop_daemon();
    flows.owned.start_daemon();
    let capped = eventually(
        "fourth consecutive restart reaches limit and pauses with clear reason",
        || {
            let notice = flows.owned.host.host().restart_notice?;
            let all_capped = [&flows.imp, &flows.rev, &flows.fix, &flows.land]
                .into_iter()
                .all(|wt| flows.status(wt).contains("pause: restart limit reached"));
            (all_capped && notice.warn).then_some(notice)
        },
    );
    assert!(
        capped
            .text
            .contains("Resumed 0 flows and 0 agents after restart; not resumed:"),
        "{capped:?}"
    );
    assert!(
        capped.text.contains("imp (restart limit reached)"),
        "{capped:?}"
    );
    flows.paused_stays();
}

#[test]
fn hold_stops_before_land_and_advance_lands_in_one_flow() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);

    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[flows.review-land]\nstages = [\"/tigerstyle\", \"land\"]\n\n[flows.land]\nstages = [\"land\"]\n",
    )
    .unwrap();
    fake_claude(owned.host.bin());

    said(&lune(&owned.host, &main, &["start", "feat"]));
    let feat = clone.join("feat");
    fs::write(feat.join("feat.txt"), "feat\n").unwrap();
    git(&feat, &["add", "feat.txt"]);
    git(&feat, &["commit", "-q", "-m", "feat"]);
    git(&feat, &["push", "-q", "-u", "origin", "feat"]);
    let feat_head = head_oid(&feat);

    let pull = |num: u32, head: &str, state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/owner/repo/pull/{num}"),
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun",
                "name": "ci",
                "status": "COMPLETED",
                "conclusion": "SUCCESS"
            }]
        })
    };
    owned.host.gh.open("feat", &pull(1, &feat_head, "OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &pull(1, &feat_head, "OPEN"));

    said(&lune(
        &owned.host,
        &main,
        &[
            "start",
            &feat.display().to_string(),
            "--ship",
            "--flow",
            "review-land",
            "--harness",
            "claude",
            "--hold",
            "waiting for deploy",
        ],
    ));

    let held_status = eventually(
        "the flow runs review then stops as held before land",
        || {
            let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
            out.contains("status: held").then_some(out)
        },
    );
    assert!(
        held_status.contains("detail: waiting for deploy"),
        "{held_status}"
    );
    assert!(
        held_status.contains("next: lune flow advance"),
        "{held_status}"
    );
    assert!(
        held_status.contains("controls: advance, dismiss, abort"),
        "{held_status}"
    );
    assert_eq!(
        owned.host.gh.merges(),
        0,
        "a held flow must not merge before advance"
    );

    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        listed.contains("held") && listed.contains("waiting for deploy"),
        "{listed}"
    );

    let ships_dir = owned.host.home.path().join(".local/state/lune/flows-ships");
    let held_ship_log = eventually("ship log notes held before land with reason", || {
        let entries = fs::read_dir(&ships_dir).ok()?;
        for entry in entries.flatten() {
            let orders = entry.path().join("orders.json");
            let text = fs::read_to_string(&orders).ok()?;
            if text.contains("Held before land · waiting for deploy") {
                return Some((orders, text));
            }
        }
        None
    });
    let (ship_orders_path, _) = held_ship_log;

    let dismissed = said(&lune(&owned.host, &feat, &["flow", "dismiss"]));
    assert!(dismissed.contains("status: held"), "{dismissed}");
    assert!(dismissed.contains("notice: dismissed"), "{dismissed}");
    assert!(
        dismissed.contains("controls: advance, abort"),
        "{dismissed}"
    );

    said(&lune(&owned.host, &main, &["start", "other"]));
    let other = clone.join("other");
    fs::write(other.join("other.txt"), "other\n").unwrap();
    git(&other, &["add", "other.txt"]);
    git(&other, &["commit", "-q", "-m", "other"]);
    git(&other, &["push", "-q", "-u", "origin", "other"]);
    let other_head = head_oid(&other);
    owned.host.gh.open("other", &pull(2, &other_head, "OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "2", &pull(2, &other_head, "OPEN"));

    said(&lune(
        &owned.host,
        &other,
        &["flow", "start", "--flow", "land", "--harness", "claude"],
    ));
    let other_dir = other.display().to_string();
    let vars = owned.host.vars();
    eventually(
        "another flow in the same repo lands while feat is held",
        || {
            if owned.host.gh.merges() < 1 {
                return None;
            }
            let landed = journal(vars, &["--kind", "flow_landed"]);
            landed
                .iter()
                .any(|event| event["worktree"].as_str() == Some(other_dir.as_str()))
                .then_some(())
        },
    );
    owned.host.gh.open("other", &pull(2, &other_head, "MERGED"));
    owned.host.gh.open_in(
        "github.com/owner/repo",
        "2",
        &pull(2, &other_head, "MERGED"),
    );

    said(&lune(&owned.host, &feat, &["flow", "advance"]));
    eventually("advancing the held flow merges it in the same flow", || {
        (owned.host.gh.merges() == 2).then_some(())
    });
    owned.host.gh.open("feat", &pull(1, &feat_head, "MERGED"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &pull(1, &feat_head, "MERGED"));

    let feat_dir = feat.display().to_string();
    eventually("feat finishes landing with one continuous flow", || {
        let landed = journal(vars, &["--kind", "flow_landed"]);
        landed
            .iter()
            .any(|event| event["worktree"].as_str() == Some(feat_dir.as_str()))
            .then_some(())
    });
    let starts = journal(vars, &["--kind", "flow_started"]);
    let feat_starts = starts
        .iter()
        .filter(|event| event["worktree"].as_str() == Some(feat_dir.as_str()))
        .count();
    assert_eq!(feat_starts, 1, "hold -> advance -> land uses one flow");
    let final_ship_log = eventually(
        "ship log continues through hold and land in one log",
        || {
            let text = fs::read_to_string(&ship_orders_path).ok()?;
            (text.contains("Held before land · waiting for deploy") && text.contains("Landed"))
                .then_some(text)
        },
    );
    assert!(
        final_ship_log.contains("Held before land · waiting for deploy")
            && final_ship_log.contains("Landed"),
        "{final_ship_log}"
    );
}

#[test]
fn a_flow_goes_by_its_worktree_then_its_issue_then_its_pull_request_across_a_restart() {
    const ISSUE: &str = "https://github.com/owner/repo/issues/662";
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);
    fake_claude(owned.host.bin());
    owned.host.gh.hang_issue_title(662);

    said(&lune(&owned.host, &main, &["start", "issue-662"]));
    let shipping = clone.join("issue-662");
    let prompt = format!("Tackle {ISSUE}\n\nKeep it small.");
    let started = said(&lune(
        &owned.host,
        &shipping,
        &["flow", "start", "--harness", "claude", "--prompt", &prompt],
    ));
    assert!(started.contains("title: issue-662\n"), "{started}");
    said(&lune(&owned.host, &main, &["start", "typed"]));
    let typed = clone.join("typed");
    let started = said(&lune(
        &owned.host,
        &typed,
        &[
            "flow",
            "start",
            "--harness",
            "claude",
            "--prompt",
            "\n  Cache proofs   between runs\nand measure it",
        ],
    ));
    assert!(
        started.contains("title: Cache proofs between runs\n"),
        "{started}"
    );

    let goes_by = |host: &Host, title: &str| {
        eventually_showing(&format!("the flow goes by {title:?}"), || {
            let stands = said(&lune(host, &shipping, &["flow", "status"]));
            let found = stands.contains(&format!("title: {title}\n"));
            found.then_some(()).ok_or(stands)
        });
    };
    eventually("gh is asked for the issue's title", || {
        (owned.host.gh.issue_titles_asked() == [ISSUE]).then_some(())
    });
    owned
        .host
        .gh
        .answer_issue_title(662, "Cache the proofs of a run");
    goes_by(&owned.host, "Cache the proofs of a run");

    fs::write(shipping.join("cache.txt"), "cache\n").unwrap();
    git(&shipping, &["add", "cache.txt"]);
    git(&shipping, &["commit", "-q", "-m", "cache"]);
    let head = head_oid(&shipping);
    let pull = |title: &str| {
        json!({
            "state": "OPEN",
            "isDraft": true,
            "url": "https://github.com/owner/repo/pull/700",
            "title": title,
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "BLOCKED",
            "statusCheckRollup": [
                { "__typename": "StatusContext", "context": "ci", "state": "PENDING" }
            ]
        })
    };
    git(&shipping, &["push", "-q", "-u", "origin", "issue-662"]);
    owned.host.gh.hang("issue-662");
    owned.stop_daemon();
    owned.start_daemon();
    goes_by(&owned.host, "Cache the proofs of a run");
    owned.host.gh.open("issue-662", &pull("Cache proofs"));
    owned.host.gh.answer("issue-662");
    goes_by(&owned.host, "Cache proofs");
    owned
        .host
        .gh
        .open("issue-662", &pull("Cache proofs between two runs"));
    goes_by(&owned.host, "Cache proofs between two runs");

    owned.host.gh.fail("issue-662");
    owned.stop_daemon();
    owned.start_daemon();
    goes_by(&owned.host, "Cache proofs between two runs");
    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    let mut lines = listed.lines();
    assert!(
        lines.any(|line| line == "Cache proofs between two runs"),
        "{listed}"
    );
    let state = lines.next().unwrap_or_default();
    assert!(
        state.contains(&shipping.display().to_string()),
        "the folder stands under the title: {listed}"
    );
    assert_eq!(
        owned.host.gh.issue_titles_asked(),
        [ISSUE],
        "a title once read is not read again"
    );
}

#[test]
fn held_flow_survives_daemon_restart_and_legacy_flows_json_loads() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);
    land_only(&owned.host);
    fake_claude(owned.host.bin());

    said(&lune(&owned.host, &main, &["start", "feat"]));
    let feat = clone.join("feat");
    fs::write(feat.join("feat.txt"), "feat\n").unwrap();
    git(&feat, &["add", "feat.txt"]);
    git(&feat, &["commit", "-q", "-m", "feat"]);
    git(&feat, &["push", "-q", "-u", "origin", "feat"]);
    let feat_head = head_oid(&feat);

    let pull = |state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/3",
            "headRefOid": feat_head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun",
                "name": "ci",
                "status": "COMPLETED",
                "conclusion": "SUCCESS"
            }]
        })
    };
    owned.host.gh.open("feat", &pull("OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "3", &pull("OPEN"));

    let started = said(&lune(
        &owned.host,
        &feat,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--hold",
            "waiting for user",
        ],
    ));
    assert!(started.contains("status: held"), "{started}");
    assert!(started.contains("detail: waiting for user"), "{started}");

    owned.stop_daemon();
    let flows_json_path = owned.host.home.path().join(".local/state/lune/flows.json");
    let saved_json = fs::read_to_string(&flows_json_path).unwrap();
    let mut parsed: serde_json::Value = serde_json::from_str(&saved_json).unwrap();
    for flow in parsed["flows"].as_array_mut().unwrap() {
        flow.as_object_mut().unwrap().remove("land_hold");
    }
    fs::write(&flows_json_path, serde_json::to_string(&parsed).unwrap()).unwrap();
    owned.start_daemon();

    let after_restart = eventually("held flow persists across luned restart", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        out.contains("status: held").then_some(out)
    });
    assert!(
        after_restart.contains("detail: waiting for user"),
        "{after_restart}"
    );
    assert!(
        after_restart.contains("controls: advance, dismiss, abort"),
        "{after_restart}"
    );
    assert_eq!(owned.host.gh.merges(), 0);

    said(&lune(&owned.host, &feat, &["flow", "advance"]));
    eventually("held flow lands after restart and advance", || {
        (owned.host.gh.merges() == 1).then_some(())
    });

    said(&lune(&owned.host, &main, &["start", "abortable"]));
    let abortable = clone.join("abortable");
    fs::write(abortable.join("a.txt"), "a\n").unwrap();
    git(&abortable, &["add", "a.txt"]);
    git(&abortable, &["commit", "-q", "-m", "a"]);
    git(&abortable, &["push", "-q", "-u", "origin", "abortable"]);
    let a_head = head_oid(&abortable);
    let a_pull = json!({
        "state": "OPEN",
        "isDraft": false,
        "url": "https://github.com/owner/repo/pull/4",
        "headRefOid": a_head,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN",
        "statusCheckRollup": []
    });
    owned.host.gh.open("abortable", &a_pull);
    said(&lune(
        &owned.host,
        &abortable,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--hold",
        ],
    ));
    assert!(said(&lune(&owned.host, &abortable, &["flow", "status"])).contains("status: held"));
    let aborted = said(&lune(&owned.host, &abortable, &["flow", "abort"]));
    assert!(aborted.contains("flow cleared"), "{aborted}");
}

#[test]
fn land_after_pr_releases_on_merge_and_pauses_on_close() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);
    land_only(&owned.host);
    fake_claude(owned.host.bin());

    let pull = |num: u32, head: &str, state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/owner/repo/pull/{num}"),
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun",
                "name": "ci",
                "status": "COMPLETED",
                "conclusion": "SUCCESS"
            }]
        })
    };

    said(&lune(&owned.host, &main, &["start", "feat1"]));
    let feat1 = clone.join("feat1");
    fs::write(feat1.join("f1.txt"), "1\n").unwrap();
    git(&feat1, &["add", "f1.txt"]);
    git(&feat1, &["commit", "-q", "-m", "f1"]);
    git(&feat1, &["push", "-q", "-u", "origin", "feat1"]);
    let head1 = head_oid(&feat1);
    owned.host.gh.open("feat1", &pull(1, &head1, "OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &pull(1, &head1, "OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "10", &pull(10, &head1, "OPEN"));

    let started1 = said(&lune(
        &owned.host,
        &feat1,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--land-after",
            "https://github.com/owner/repo/pull/10",
        ],
    ));
    assert!(started1.contains("status: held"), "{started1}");
    assert!(started1.contains("waits for #10 to land"), "{started1}");
    assert_eq!(owned.host.gh.merges(), 0);

    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "10", &pull(10, &head1, "MERGED"));
    eventually(
        "land-after PR merge releases the held flow into land",
        || (owned.host.gh.merges() == 1).then_some(()),
    );
    owned.host.gh.open("feat1", &pull(1, &head1, "MERGED"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "1", &pull(1, &head1, "MERGED"));

    said(&lune(&owned.host, &main, &["start", "feat2"]));
    let feat2 = clone.join("feat2");
    fs::write(feat2.join("f2.txt"), "2\n").unwrap();
    git(&feat2, &["add", "f2.txt"]);
    git(&feat2, &["commit", "-q", "-m", "f2"]);
    git(&feat2, &["push", "-q", "-u", "origin", "feat2"]);
    let head2 = head_oid(&feat2);
    owned.host.gh.open("feat2", &pull(2, &head2, "OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "2", &pull(2, &head2, "OPEN"));
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "11", &pull(11, &head2, "OPEN"));

    let started2 = said(&lune(
        &owned.host,
        &feat2,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--land-after",
            "#11",
        ],
    ));
    assert!(started2.contains("status: held"), "{started2}");
    assert!(started2.contains("waits for #11 to land"), "{started2}");

    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "11", &pull(11, &head2, "CLOSED"));
    let paused = eventually("closing the land-after PR pauses the held flow", || {
        let out = said(&lune(&owned.host, &feat2, &["flow", "status"]));
        out.contains("pause: dependency closed").then_some(out)
    });
    assert!(paused.contains("was closed without merging"), "{paused}");
    assert_eq!(owned.host.gh.merges(), 1);
}

#[test]
fn land_after_worktree_releases_on_land_and_pauses_on_abort() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);
    land_only(&owned.host);
    fake_claude(owned.host.bin());

    let pull = |num: u32, head: &str, state: &str| {
        json!({
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/owner/repo/pull/{num}"),
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun",
                "name": "ci",
                "status": "COMPLETED",
                "conclusion": "SUCCESS"
            }]
        })
    };

    for (name, num) in [
        ("dep1", 20_u32),
        ("child1", 21),
        ("dep2", 22),
        ("child2", 23),
    ] {
        said(&lune(&owned.host, &main, &["start", name]));
        let dir = clone.join(name);
        fs::write(dir.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", name]);
        git(&dir, &["push", "-q", "-u", "origin", name]);
        let head = head_oid(&dir);
        owned.host.gh.open(name, &pull(num, &head, "OPEN"));
        owned.host.gh.open_in(
            "github.com/owner/repo",
            &num.to_string(),
            &pull(num, &head, "OPEN"),
        );
    }

    let dep1 = clone.join("dep1");
    let child1 = clone.join("child1");
    said(&lune(
        &owned.host,
        &dep1,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--hold",
            "wait",
        ],
    ));
    let started_child1 = said(&lune(
        &owned.host,
        &child1,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--land-after",
            &dep1.display().to_string(),
        ],
    ));
    assert!(started_child1.contains("status: held"), "{started_child1}");
    assert!(
        started_child1.contains("waits for dep1 to land"),
        "{started_child1}"
    );

    said(&lune(&owned.host, &dep1, &["flow", "abort"]));
    let paused_child1 = eventually("aborting dep1 pauses child1", || {
        let out = said(&lune(&owned.host, &child1, &["flow", "status"]));
        out.contains("pause: dependency closed").then_some(out)
    });
    assert!(
        paused_child1.contains("dep1 was aborted"),
        "{paused_child1}"
    );

    let dep2 = clone.join("dep2");
    let child2 = clone.join("child2");
    said(&lune(
        &owned.host,
        &dep2,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--hold",
            "wait",
        ],
    ));
    let started_child2 = said(&lune(
        &owned.host,
        &child2,
        &[
            "flow",
            "start",
            "--flow",
            "land",
            "--harness",
            "claude",
            "--land-after",
            &dep2.display().to_string(),
        ],
    ));
    assert!(started_child2.contains("status: held"), "{started_child2}");
    assert!(
        started_child2.contains("waits for dep2 to land"),
        "{started_child2}"
    );

    said(&lune(&owned.host, &dep2, &["flow", "advance"]));
    eventually(
        "advancing dep2 lands dep2 and then automatically releases and lands child2",
        || (owned.host.gh.merges() == 2).then_some(()),
    );
}

fn pull_in_state(number: u32, head: &str, state: &str) -> serde_json::Value {
    json!({
        "state": state,
        "isDraft": false,
        "url": format!("https://github.com/owner/repo/pull/{number}"),
        "headRefOid": head,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN",
        "statusCheckRollup": [{
            "__typename": "CheckRun",
            "name": "ci",
            "status": "COMPLETED",
            "conclusion": "SUCCESS"
        }]
    })
}

fn step_opens(host: &Host, dir: &Path) -> bool {
    logged(host).contains(&format!("flow {}: step implement opens", dir.display()))
}

#[test]
fn a_flow_that_starts_after_a_pull_request_waits_through_a_restart_and_starts_on_the_new_base() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone, main) = github_clone(&scratch);
    fake_claude(owned.host.bin());
    said(&lune(&owned.host, &main, &["start", "late"]));
    let late = clone.join("late");
    let cut_at = head_oid(&late);
    let target = |state: &str| {
        owned.host.gh.open_in(
            "github.com/owner/repo",
            "10",
            &pull_in_state(10, &cut_at, state),
        );
    };
    target("OPEN");

    let started = said(&lune(
        &owned.host,
        &late,
        &[
            "flow",
            "start",
            "--harness",
            "claude",
            "--prompt",
            "build on it",
            "--start-after",
            "https://github.com/owner/repo/pull/10",
        ],
    ));
    let waits = |status: &str| {
        status.contains("status: queued\n") && status.contains("detail: starts after #10 lands\n")
    };
    assert!(waits(&started), "{started}");

    let merged_as = cut_at.clone();
    owned.stop_daemon();
    owned.start_daemon();
    eventually("the flow still waits after a restart", || {
        let status = lune(&owned.host, &late, &["flow", "status"]);
        waits(&String::from_utf8_lossy(&status.stdout)).then_some(())
    });
    assert!(!step_opens(&owned.host, &late), "{}", logged(&owned.host));
    assert_eq!(head_oid(&late), cut_at);

    fs::write(up.join("landed.txt"), "landed\n").unwrap();
    git(&up, &["add", "landed.txt"]);
    git(&up, &["commit", "-q", "-m", "landed"]);
    let landed = head_oid(&up);
    owned.host.gh.open_in(
        "github.com/owner/repo",
        "10",
        &pull_in_state(10, &merged_as, "MERGED"),
    );
    eventually_or_stalled(
        "the flow starts once the pull request merges",
        || step_opens(&owned.host, &late).then_some(()),
        || flow_stood(&owned.host, &late),
    );
    assert_eq!(head_oid(&late), landed, "{}", logged(&owned.host));
    assert!(late.join("landed.txt").exists());
    let log = logged(&owned.host);
    let caught_up = log
        .find("moves up to its base")
        .unwrap_or_else(|| panic!("{log}"));
    let opened = log.find("step implement opens").unwrap();
    assert!(caught_up < opened, "{log}");
}

#[test]
fn a_flow_whose_target_closes_or_is_aborted_pauses_without_a_start_and_says_why() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);
    fake_claude(owned.host.bin());
    for name in ["ahead", "orphan", "child"] {
        said(&lune(&owned.host, &main, &["start", name]));
    }
    let [ahead, orphan, child] = ["ahead", "orphan", "child"].map(|name| clone.join(name));
    let head = head_oid(&main);
    let target = |state: &str| pull_in_state(11, &head, state);
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "11", &target("OPEN"));
    let starts = |dir: &Path, after: &str| {
        lune(
            &owned.host,
            dir,
            &[
                "flow",
                "start",
                "--harness",
                "claude",
                "--prompt",
                "go on",
                "--start-after",
                after,
            ],
        )
    };
    let ahead_waits = said(&starts(&ahead, "#11"));
    assert!(
        ahead_waits.contains("detail: starts after #11 lands\n"),
        "{ahead_waits}"
    );
    let child_waits = said(&starts(&child, &ahead.display().to_string()));
    assert!(
        child_waits.contains("detail: starts after ahead lands\n"),
        "{child_waits}"
    );
    let looped = lune(
        &owned.host,
        &ahead,
        &[
            "flow",
            "hold",
            "--start-after",
            &child.display().to_string(),
        ],
    );
    let refused = String::from_utf8_lossy(&looped.stderr);
    assert!(!looped.status.success(), "a cycle is refused");
    assert!(
        refused.contains("--start-after would form a cycle"),
        "{refused}"
    );
    said(&starts(&orphan, "#11"));

    let paused = |dir: &Path, why: &str| {
        eventually_or_stalled(
            "the flow pauses without a start",
            || {
                let status = said(&lune(&owned.host, dir, &["flow", "status"]));
                (status.contains("pause: not started") && status.contains(why)).then_some(())
            },
            || flow_stood(&owned.host, dir),
        );
        assert!(!step_opens(&owned.host, dir), "{}", logged(&owned.host));
    };
    said(&lune(&owned.host, &ahead, &["flow", "abort"]));
    paused(&child, "ahead was aborted");
    owned
        .host
        .gh
        .open_in("github.com/owner/repo", "11", &target("CLOSED"));
    paused(&orphan, "was closed without merging");
}

#[test]
fn waiting_flows_start_in_the_order_they_are_moved_to() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (_up, clone, main) = github_clone(&scratch);
    land_only(&owned.host);
    fs::write(
        owned.host.home.path().join(".config/lune/config.toml"),
        "[running_flows]\nproject_max = 1\n\n[flows.land]\nstages = [\"land\"]\n",
    )
    .unwrap();
    fake_claude(owned.host.bin());
    let names = ["one", "two", "three", "four"];
    for (number, name) in (1..).zip(names) {
        said(&lune(&owned.host, &main, &["start", name]));
        let dir = clone.join(name);
        fs::write(dir.join(format!("{name}.txt")), "changed\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", name]);
        git(&dir, &["push", "-q", "-u", "origin", name]);
        let pull = pull_in_state(number, &head_oid(&dir), "OPEN");
        owned.host.gh.open(name, &pull);
    }
    let [one, two, three, four] = names.map(|name| clone.join(name));
    let start = |host: &Host, dir: &Path, more: &[&str]| {
        let args = ["flow", "start", "--flow", "land", "--harness", "claude"];
        let args: Vec<&str> = args.iter().chain(more).copied().collect();
        said(&lune(host, dir, &args))
    };
    let ready = |host: &Host, dir: &Path| {
        eventually_or_stalled(
            "the flow has the slot",
            || {
                let status = lune(host, dir, &["flow", "status"]);
                let status = String::from_utf8_lossy(&status.stdout);
                status.contains("ready to merge").then_some(())
            },
            || flow_stood(host, dir),
        );
    };
    let waiting = |host: &Host| {
        let listed = said(&lune(host, &main, &["flow", "list"]));
        let numbered = listed.lines().filter(|line| line.contains(" queued"));
        let order: Vec<String> = numbered
            .map(|line| {
                let name = names
                    .into_iter()
                    .find(|name| line.contains(&clone.join(name).display().to_string()));
                name.unwrap_or_else(|| panic!("{line}")).to_owned()
            })
            .collect();
        (order, listed)
    };

    start(&owned.host, &one, &["--interactive"]);
    ready(&owned.host, &one);
    start(&owned.host, &two, &["--interactive"]);
    start(&owned.host, &three, &["--interactive"]);
    start(&owned.host, &four, &["--interactive", "--first"]);
    let (order, listed) = waiting(&owned.host);
    assert_eq!(order, ["four", "two", "three"], "{listed}");
    assert!(
        listed.contains("waits for a n slot, 1 of 1 running"),
        "{listed}"
    );

    said(&lune(
        &owned.host,
        &three,
        &["flow", "move", "--before", &two.display().to_string()],
    ));
    said(&lune(
        &owned.host,
        &main,
        &[
            "flow",
            "move",
            "--dir",
            &four.display().to_string(),
            "--last",
        ],
    ));
    let (order, listed) = waiting(&owned.host);
    assert_eq!(order, ["three", "two", "four"], "{listed}");

    owned.stop_daemon();
    owned.start_daemon();
    ready(&owned.host, &one);
    let (order, listed) = waiting(&owned.host);
    assert_eq!(order, ["three", "two", "four"], "{listed}");
    for (ends, starts) in [(&one, &three), (&three, &two), (&two, &four)] {
        said(&lune(&owned.host, ends, &["flow", "abort"]));
        ready(&owned.host, starts);
    }
    said(&lune(&owned.host, &four, &["flow", "abort"]));
}

#[test]
fn ship_flow_moves_to_next_harness_on_quota_keeps_work_journals_switch_and_shows_states() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    origin_on_github(&up, &clone);
    let main = clone.join("main");
    git(&main, &["merge", "-q", "--ff-only", "origin/main"]);

    let config_dir = owned.host.home.path().join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[harnesses]\norder = [\"agy\", \"claude\"]\n\n[flows.review_only]\nstages = [\"tigerstyle\"]\n",
    )
    .unwrap();

    said(&lune(&owned.host, &main, &["start", "feat"]));
    let feat = clone.join("feat");
    fs::write(feat.join("feature.txt"), "initial\n").unwrap();
    git(&feat, &["add", "."]);
    git(&feat, &["commit", "-q", "-m", "initial"]);
    git(&feat, &["push", "-q", "-u", "origin", "feat"]);
    let pull = pull_in_state(77, &head_oid(&feat), "OPEN");
    owned.host.gh.open("feat", &pull);

    let marker = feat.join("review-work.txt");
    let agy_script = format!(
        "printf 'kept from agy\\n' > '{}'\n\
         printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"status\":\"ERROR\",\"error\":{{\"type\":\"RATE_LIMIT\",\"message\":\"Individual quota reached\"}}}}}}'\n\
         exit 1\n",
        marker.display()
    );
    script(&owned.host.bin().join("agy"), &agy_script);

    let claude_script = format!(
        "test -f '{}' || exit 9\n\
         git add review-work.txt\n\
         git commit -q -m 'keep agy review work'\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"claude-rev-1\"}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"review done\"}}'\n",
        marker.display()
    );
    script(&owned.host.bin().join("claude"), &claude_script);

    let started = said(&lune(
        &owned.host,
        &feat,
        &["flow", "start", "--flow", "review_only"],
    ));
    assert!(started.contains("harness: agy\n"), "{started}");

    eventually_or_stalled(
        "flow switches to claude and finishes review stage",
        || {
            let status = lune(&owned.host, &feat, &["flow", "status"]);
            let text = String::from_utf8_lossy(&status.stdout);
            (text.contains("harness: claude (agy out until") && text.contains("status: pr open"))
                .then_some(())
        },
        || flow_stood(&owned.host, &feat),
    );

    assert_eq!(fs::read_to_string(&marker).unwrap(), "kept from agy\n");

    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        listed.contains("harnesses: agy (out until ") && listed.contains("claude (unknown)"),
        "{listed}"
    );
    assert!(listed.contains("claude (agy out until "), "{listed}");

    let info = said(&lune(&owned.host, &main, &["info"]));
    assert!(
        info.contains("harnesses: agy (out until ") && info.contains("claude (unknown)"),
        "{info}"
    );

    let entries = journal(owned.host.vars(), &["--kind", "flow_switched"]);
    assert!(
        entries.iter().any(|entry| {
            entry["kind"] == "flow_switched"
                && entry["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("agy") && detail.contains("claude"))
        }),
        "expected flow_switched in journal: {entries:?}"
    );
}

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use lune_waits::eventually;

use crate::host::{Host, LUNE, script};
use crate::own::Owned;
use crate::worktree::cloned_as_wt;

const SAID: &str = "The fix is in.";

fn lune(host: &Host, from: &Path, args: &[&str]) -> Output {
    let mut lune = host.vars().command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    lune.output().unwrap()
}

fn said(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune failed: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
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
    assert!(printed.contains("═══ implement (claude) ═══"), "{printed}");
    assert!(!printed.contains('\x1b'), "{printed:?}");

    let listed = said(&lune(&owned.host, &main, &["flow", "list"]));
    assert!(
        listed
            .lines()
            .any(|line| line.starts_with(&format!("{dir}  default"))),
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
            .any(|line| line.starts_with(&format!("{dir}  default"))),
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

    let taken = said(&lune(&owned.host, &feat, &["flow", "takeover"]));
    assert!(taken.contains("stage: 1/5 implement"), "{taken}");
    assert!(taken.contains("step 1/5 implement:"), "{taken}");
    let status = said(&lune(&owned.host, &feat, &["flow", "status"]));
    assert!(status.contains("stage: 1/5 implement"), "{status}");
    assert!(status.contains("step 1/5 implement:"), "{status}");

    said(&lune(&owned.host, &feat, &["flow", "abort"]));
    eventually("the abort is logged", || {
        logged(&owned.host)
            .contains(&flow_said("Abort — "))
            .then_some(())
    });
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
        log.contains(&flow_said("Flow paused")).then_some(log)
    });
    fs::write(feat.join("dirty.txt"), "wip").unwrap();
    said(&lune(&owned.host, &feat, &["flow", "skip"]));
    eventually("illegal-states pauses on dirty tree", || {
        let out = said(&lune(&owned.host, &feat, &["flow", "status"]));
        (out.contains("stage: 2/3 illegal-states")
            && out.contains("skill: make-illegal-states-unrepresentable")
            && out.contains("status: uncommitted changes"))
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
        out.contains("status: no pull request").then_some(out)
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
            out.contains("you took over at step 2/4 tigerstyle (skill tigerstyle)")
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
        out.contains("implement ran past its 30s limit")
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

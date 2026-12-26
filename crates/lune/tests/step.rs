use std::fs;
use std::num::NonZeroU64;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use lune_domain::agent::FlowHarness;
use lune_domain::flows::{
    FlowControl, FlowEffect, FlowEntry, FlowEvent, FlowMode, FlowRegistry, FlowSpec, PauseReason,
    STEP_SAID_BYTES_MAX, StepFailure, StepLimitsUpdate, TerminalExit,
};
use lune_domain::projects::{ViewId, WorktreeId};
use lune_waits::built;
use rustix::fs::{Mode, OFlags};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{self, OpenptFlags};

fn path_with_front(dir: &Path) -> std::ffi::OsString {
    let original = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(&original));
    std::env::join_paths(paths).expect("join PATH entries")
}

fn write_script(dir: &Path, name: &str, body: &str) {
    let script = dir.join(name);
    fs::write(&script, body).expect("write test stub script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
        .expect("mark test stub script executable");
}

#[test]
fn claude_captures_session_and_pipes_plain_lines() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("invocations.log");
    let session_out = dir.path().join("session.id");
    let body = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-77\"}}'\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Fixed and pushed.\"}}]}} }}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Turn 1 ok\"}}'\n",
        log_file.display()
    );
    write_script(dir.path(), "claude", &body);

    let output = Command::new(built::program("lune"))
        .env("PATH", path_with_front(dir.path()))
        .args([
            "_step",
            "--harness",
            "claude",
            "--stage",
            "tigerstyle",
            "--prompt",
            "/tigerstyle main..HEAD",
            "--session-out",
        ])
        .arg(&session_out)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Fixed and pushed."), "{stdout}");
    assert!(stdout.contains("Claude Code · tigerstyle"), "{stdout}");
    assert!(stdout.contains("Completed"), "{stdout}");
    assert!(!stdout.contains('\x1b'), "{stdout}");
    assert_eq!(fs::read_to_string(&session_out).unwrap().trim(), "sess-77");
    let calls = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 1, "{calls}");
    assert!(!lines[0].contains("--resume"), "{calls}");
}

#[test]
fn agy_attaches_prompt_captures_session_and_renders_stream() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("agy-invocations.log");
    let session_out = dir.path().join("agy-session.id");
    let body = format!(
        "#!/bin/sh\n\
         for arg in \"$@\"; do printf '%s|' \"$arg\"; done >> \"{}\"\n\
         printf '\\n' >> \"{}\"\n\
         printf '%s\\n' '{{\"event\":\"init\",\"conversation_id\":\"conv-88\",\"init\":{{\"cwd\":\"/w\",\"permission_mode\":\"always-proceed\"}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"run_command\",\"tool_info\":{{\"name\":\"run_command\",\"parameters\":{{\"CommandLine\":\"git diff main..HEAD\"}}}}}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":1,\"state\":\"DONE\",\"step_type\":\"tool\",\"tool_name\":\"run_command\",\"tool_info\":{{\"name\":\"run_command\",\"parameters\":{{\"CommandLine\":\"git diff main..HEAD\"}},\"output\":\"ok\"}}}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":2,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"read_file\",\"tool_info\":{{\"name\":\"read_file\",\"parameters\":{{\"Path\":\"/w/missing.rs\"}}}}}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":2,\"state\":\"ERROR\",\"step_type\":\"tool\",\"tool_name\":\"read_file\",\"tool_info\":{{\"name\":\"read_file\",\"parameters\":{{\"Path\":\"/w/missing.rs\"}},\"error\":{{\"type\":\"TOOL_ERROR\",\"message\":\"file does not exist\"}}}}}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":3,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Fixed and \"}}}}'\n\
         printf '%s\\n' '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-88\",\"step_index\":3,\"state\":\"DONE\",\"step_type\":\"agent_response\",\"text_delta\":\"pushed.\\n\"}}}}'\n\
         printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"conv-88\",\"status\":\"SUCCESS\",\"response\":\"Fixed and pushed.\\n\",\"num_turns\":1}}}}'\n",
        log_file.display(),
        log_file.display()
    );
    write_script(dir.path(), "agy", &body);

    let output = Command::new(built::program("lune"))
        .env("PATH", path_with_front(dir.path()))
        .env("HOME", dir.path())
        .args([
            "_step",
            "--harness",
            "agy",
            "--stage",
            "tigerstyle",
            "--prompt",
            "/tigerstyle main..HEAD",
            "--session-out",
        ])
        .arg(&session_out)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches("✓ git diff main..HEAD").count(),
        1,
        "{stdout}"
    );
    assert_eq!(
        stdout.matches("✗ Read /w/missing.rs").count(),
        1,
        "{stdout}"
    );
    assert!(stdout.contains("file does not exist"), "{stdout}");
    assert!(stdout.contains("Fixed and pushed."), "{stdout}");
    assert!(!stdout.contains('\x1b'), "{stdout}");
    assert_eq!(fs::read_to_string(&session_out).unwrap().trim(), "conv-88");
    let calls = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(
        lines,
        ["--output-format|stream-json|--dangerously-skip-permissions|-p=/tigerstyle main..HEAD|"]
    );
}

#[test]
fn pi_uses_provided_session_file_and_writes_session_out() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("pi.log");
    let session_file = dir.path().join("pi-session.jsonl");
    let session_out = dir.path().join("session.out");
    let body = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"session\",\"version\":3,\"id\":\"pi-1\",\"cwd\":\"/w\"}}'\n\
         printf '%s\\n' '{{\"type\":\"message_update\",\"assistantMessageEvent\":{{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"ok\"}}}}'\n\
         printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n",
        log_file.display()
    );
    write_script(dir.path(), "pi", &body);

    let output = Command::new(built::program("lune"))
        .env("PATH", path_with_front(dir.path()))
        .args([
            "_step",
            "--harness",
            "pi",
            "--stage",
            "thermo-nuclear",
            "--prompt",
            "/skill:thermo-nuclear-review",
            "--pi-session",
        ])
        .arg(&session_file)
        .arg("--session-out")
        .arg(&session_out)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        fs::read_to_string(&session_out).unwrap().trim(),
        session_file.to_string_lossy()
    );
    let calls = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 1, "{calls}");
    let expected_flag = format!("--session {}", session_file.display());
    assert!(lines[0].contains(&expected_flag), "{calls}");
}

fn step_command(dir: &Path, harness: &str) -> Command {
    let mut command = Command::new(built::program("lune"));
    command
        .env("PATH", path_with_front(dir))
        .env("HOME", dir)
        .args([
            "_step",
            "--harness",
            harness,
            "--stage",
            "tigerstyle",
            "--prompt",
            "/tigerstyle main..HEAD",
        ]);
    command
}

#[test]
fn claude_keeps_only_assistant_words_in_the_audit_capture() {
    let dir = tempfile::tempdir().unwrap();
    let words = dir.path().join("words.md");
    let recording = dir.path().join("events");
    write_script(dir.path(), "claude", "#!/bin/sh\ncat \"$RECORDING\"\n");
    let turn = |events: &str| {
        fs::write(&recording, events).unwrap();
        let output = step_command(dir.path(), "claude")
            .env("RECORDING", &recording)
            .arg("--output-file")
            .arg(dir.path().join("step.log"))
            .arg("--text-out")
            .arg(&words)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::read_to_string(&words).unwrap()
    };
    assert_eq!(turn(r#"{"type":"result","subtype":"success"}"#), "");
    let commentary =
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Checking."}]}}"#;
    let result = r#"{"type":"result","subtype":"success","result":"    code sample\n"}"#;
    let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Read","input":{"file_path":"README"}}]}}"#;
    let done = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"file contents"}]}}"#;
    assert_eq!(
        turn(&format!("{commentary}\n{call}\n{done}\n{result}")),
        "Checking.\n    code sample\n"
    );
    let echo = r#"{"type":"result","subtype":"success","result":"Checking.\n"}"#;
    assert_eq!(turn(&format!("{commentary}\n{echo}")), "Checking.\n");
}

fn process_alive(pid: &str) -> bool {
    Path::new(&format!("/proc/{}", pid.trim())).exists()
        || Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

#[test]
fn agent_text_cannot_forge_terminal_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"system\",\"session_id\":\"s-1\"}'\n\
        printf '%s\\n' '{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"look \\u001b]7501;state=done:app=forged\\u0007 here\"}]}}'\n\
        printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}'\n";
    write_script(dir.path(), "claude", body);
    let output = step_command(dir.path(), "claude").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("look"), "{stdout}");
    assert!(
        !stdout.contains("\u{1b}]7501;state=done:app=forged"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\u{fffd}]7501;state=done:app=forged"),
        "{stdout}"
    );
}

#[test]
fn a_timed_out_step_ends_even_when_its_agent_floods_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        exec yes '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"spam \"}}}'\n";
    write_script(dir.path(), "claude", body);
    let mut child = step_command(dir.path(), "claude")
        .args(["--timeout-secs", "1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let status = lune_waits::ended("the flooded step ends at its timeout", &mut child);
    assert!(!status.success());
}

#[test]
fn a_step_refuses_a_limit_outside_its_range_before_its_agent_starts() {
    let dir = tempfile::tempdir().unwrap();
    let started = dir.path().join("started");
    let body = format!("#!/bin/sh\ntouch '{}'\n", started.display());
    write_script(dir.path(), "claude", &body);
    let over = (lune::step::IDLE_SECS_MAX + 1).to_string();
    for (flag, secs) in [
        ("--idle-secs", "0"),
        ("--timeout-secs", "0"),
        ("--idle-secs", over.as_str()),
    ] {
        let output = step_command(dir.path(), "claude")
            .args([flag, secs])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{flag} {secs}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(flag), "{flag} {secs}: {stderr}");
    }
    assert!(!started.exists(), "no agent started");
}

#[test]
fn a_step_whose_agent_keeps_printing_outlives_its_idle_limit_and_ends_at_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"system\",\"session_id\":\"s-1\"}'\n\
        while :; do\n\
          printf '%s\\n' '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"working \"}}}'\n\
          sleep 0.1\n\
        done\n";
    write_script(dir.path(), "claude", body);
    let mut child = step_command(dir.path(), "claude")
        .args(["--idle-secs", "5", "--timeout-secs", "10"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let status = lune_waits::ended("the printing step ends at its cap", &mut child);
    assert!(!status.success());
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(stdout.contains("Claude Code"), "{stdout}");
    assert!(
        stdout.contains("error: the step ran past its 10s limit"),
        "{stdout}"
    );
    assert!(!stdout.contains("was idle"), "{stdout}");
}

#[test]
fn a_step_whose_agent_is_silent_while_its_command_uses_cpu_outlives_its_idle_limit() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"system\",\"session_id\":\"s-1\"}'\n\
        sh -c 'while :; do :; done'\n";
    write_script(dir.path(), "claude", body);
    let mut child = step_command(dir.path(), "claude")
        .args(["--idle-secs", "5", "--timeout-secs", "10"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let status = lune_waits::ended("the busy silent step ends at its cap", &mut child);
    assert!(!status.success());
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(
        stdout.contains("error: the step ran past its 10s limit"),
        "{stdout}"
    );
    assert!(!stdout.contains("was idle"), "{stdout}");
}

#[test]
fn a_step_whose_agent_prints_nothing_ends_at_its_idle_limit_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let failure_out = dir.path().join("failure.json");
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"system\",\"session_id\":\"s-1\"}'\n\
        sleep 300\n";
    write_script(dir.path(), "claude", body);
    let mut child = step_command(dir.path(), "claude")
        .args(["--idle-secs", "1", "--failure-out"])
        .arg(&failure_out)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let status = lune_waits::ended("the silent step ends at its idle limit", &mut child);
    assert!(!status.success());
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(
        stdout
            .contains("claude was idle: it printed nothing, and its commands used no CPU, for 1s"),
        "{stdout}"
    );
    assert_eq!(
        luned::flows::store::read_step_failure(&failure_out).unwrap(),
        Some(StepFailure::Idle {
            limit_secs: NonZeroU64::MIN
        })
    );
}

#[test]
fn a_flow_whose_step_runs_past_its_limit_says_so_and_names_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let failure_out = dir.path().join("failure.json");
    write_script(dir.path(), "claude", "#!/bin/sh\nexec sleep 300\n");
    let mut child = step_command(dir.path(), "claude")
        .args(["--timeout-secs", "1", "--failure-out"])
        .arg(&failure_out)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let status = lune_waits::ended("the step ends at its limit", &mut child);
    assert!(!status.success());
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(
        stdout.contains("error: the step ran past its 1s limit"),
        "{stdout}"
    );

    let failure = luned::flows::store::read_step_failure(&failure_out).unwrap();
    assert_eq!(
        failure,
        Some(StepFailure::TimedOut {
            limit_secs: NonZeroU64::MIN
        })
    );
    let worktree = WorktreeId::of(1).unwrap();
    let step_view = ViewId::of(7).unwrap();
    let mut flows = FlowRegistry::default();
    flows
        .start(
            worktree,
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
    flows.handle(worktree, FlowEvent::ViewOpened { view: step_view }, 0);
    let alerts = flows.handle(
        worktree,
        FlowEvent::TerminalExited {
            view: step_view,
            exit: TerminalExit::Code(1),
            failure,
        },
        0,
    );
    let said = "review ran past its 1s limit; retry the step, or take over to see what went wrong";
    let [FlowEffect::Alert { detail, .. }] = alerts.as_slice() else {
        panic!("the paused flow alerts once: {alerts:?}");
    };
    assert_eq!(detail, said);
    let summary = flows.summary(worktree).unwrap();
    assert_eq!(summary.status.pause_reason(), Some(PauseReason::StepFailed));
    assert_eq!(summary.detail.as_deref(), Some(said));
    assert_eq!(
        summary.controls,
        [
            FlowControl::RetryStep,
            FlowControl::Resume,
            FlowControl::SkipStep,
            FlowControl::TakeOver,
            FlowControl::DismissNotice,
            FlowControl::Abort,
        ]
    );
}

#[test]
fn a_step_whose_agent_fails_shows_all_its_words_and_leaves_them_folded_for_luned() {
    let dir = tempfile::tempdir().unwrap();
    let failure_out = dir.path().join("failure.json");
    let trace = "0".repeat(STEP_SAID_BYTES_MAX);
    let stderr = format!("error: unknown option '--bogus'\n  try --help\n{trace}\n");
    write_script(
        dir.path(),
        "claude",
        &format!("#!/bin/sh\nprintf '%s' \"{stderr}\" >&2\nexit 2\n"),
    );
    let output = step_command(dir.path(), "claude")
        .arg("--failure-out")
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(shown.contains(&format!("error: {stderr}")), "{shown}");

    let failure = luned::flows::store::read_step_failure(&failure_out).unwrap();
    assert_eq!(failure, Some(StepFailure::said(&stderr)));
    let Some(StepFailure::Said(said)) = &failure else {
        panic!("the step says why it failed: {failure:?}");
    };
    assert!(
        said.as_str()
            .starts_with("error: unknown option '--bogus' try --help 000"),
        "{said:?}"
    );
    assert!(said.as_str().len() <= STEP_SAID_BYTES_MAX);
}

#[test]
fn a_step_whose_agent_fails_with_a_blank_stderr_names_the_exit_for_luned() {
    let dir = tempfile::tempdir().unwrap();
    let failure_out = dir.path().join("failure.json");
    write_script(dir.path(), "claude", "#!/bin/sh\necho >&2\nexit 2\n");
    let output = step_command(dir.path(), "claude")
        .arg("--failure-out")
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let failure = luned::flows::store::read_step_failure(&failure_out).unwrap();
    let Some(StepFailure::Said(said)) = &failure else {
        panic!("the step says why it failed: {failure:?}");
    };
    assert!(said.as_str().starts_with("claude exited with "), "{said:?}");
}

#[test]
fn a_stop_file_ends_the_agent_and_everything_it_started_and_leaves_no_failure() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("tool.pid");
    let stop_file = dir.path().join("stop");
    let failure_out = dir.path().join("failure.json");
    let body = format!(
        "#!/bin/sh\n\
         sleep 300 &\n\
         echo $! > \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"system\",\"session_id\":\"s-1\"}}'\n\
         wait\n",
        pid_file.display()
    );
    write_script(dir.path(), "claude", &body);
    let mut child = step_command(dir.path(), "claude")
        .arg("--stop-file")
        .arg(&stop_file)
        .arg("--failure-out")
        .arg(&failure_out)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let tool_pid = lune_waits::eventually("the agent starts a tool", || {
        fs::read_to_string(&pid_file)
            .ok()
            .filter(|contents| contents.ends_with('\n'))
    });
    assert!(process_alive(&tool_pid));
    fs::write(&stop_file, b"").unwrap();
    let status = lune_waits::ended("the stop file ends the step", &mut child);
    assert!(!status.success());
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(stdout.contains("the flow stopped the step"), "{stdout}");
    assert!(
        !stop_file.exists(),
        "the runner clears the stop file it honoured"
    );
    assert!(
        !failure_out.exists(),
        "a step the flow stopped leaves no failure for a flow that has moved on"
    );
    lune_waits::eventually("the agent's tool ends with the step", || {
        (!process_alive(&tool_pid)).then_some(())
    });
}

fn said_in(file: &Path) -> String {
    lune_waits::eventually("the agent says a pid", || {
        fs::read_to_string(file)
            .ok()
            .filter(|said| said.ends_with('\n'))
    })
}

#[test]
fn a_signalled_step_kills_an_agent_that_ignores_the_signal_and_what_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("tool.pid");
    let body = format!(
        "#!/bin/sh\n\
         trap '' TERM\n\
         sleep 300 &\n\
         echo $! > \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"system\",\"session_id\":\"s-1\"}}'\n\
         wait\n",
        pid_file.display()
    );
    write_script(dir.path(), "claude", &body);
    let mut child = step_command(dir.path(), "claude")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let tool_pid = said_in(&pid_file);
    assert!(process_alive(&tool_pid));
    kill_process(Pid::from_child(&child), Signal::TERM).unwrap();
    let status = lune_waits::ended("the signal ends the step", &mut child);
    assert!(!status.success());
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(
        stdout.contains("the step was interrupted by a signal"),
        "{stdout}"
    );
    lune_waits::eventually("the agent's tool ends with the step", || {
        (!process_alive(&tool_pid)).then_some(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_agent_ends_with_a_step_that_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("agent.pid");
    let body = format!(
        "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 300\n",
        pid_file.display()
    );
    write_script(dir.path(), "claude", &body);
    let mut child = step_command(dir.path(), "claude")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let agent_pid = said_in(&pid_file);
    assert!(process_alive(&agent_pid));
    kill_process(Pid::from_child(&child), Signal::KILL).unwrap();
    let status = lune_waits::ended("the kill ends the step", &mut child);
    assert!(!status.success());
    lune_waits::eventually("the agent ends with its step", || {
        (!process_alive(&agent_pid)).then_some(())
    });
}

fn terminal_pair() -> (OwnedFd, OwnedFd) {
    let controller = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("open a terminal");
    fcntl_setfd(&controller, FdFlags::CLOEXEC).expect("keep the terminal from the agent");
    pty::grantpt(&controller).expect("grant the terminal");
    pty::unlockpt(&controller).expect("unlock the terminal");
    let path = pty::ptsname(&controller, Vec::new())
        .expect("name the terminal")
        .into_string()
        .expect("the terminal's name is UTF-8");
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let tty = rustix::fs::open(&path, flags, Mode::empty()).expect("open the terminal's far end");
    (controller, tty)
}

fn leading_a_terminal(command: &mut Command) -> OwnedFd {
    let (controller, tty) = terminal_pair();
    lune_mux::leads(command, tty);
    controller
}

#[test]
fn recorded_steps_draw_at_phone_laptop_and_desktop_widths() {
    use lune_mux::screen::{Screen, Size};
    use rustix::termios::{Winsize, tcsetwinsize};
    use std::io::Read as _;

    use lune_protocol::moonlight::{DARK, HIGH_CONTRAST_DARK, HIGH_CONTRAST_LIGHT, LIGHT};
    let themes = [
        ("dark", DARK),
        ("light", LIGHT),
        ("high-contrast-dark", HIGH_CONTRAST_DARK),
        ("high-contrast-light", HIGH_CONTRAST_LIGHT),
    ];
    for (i, harness) in ["claude", "pi", "agy", "codex"].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("lune");
        fs::create_dir(&config).unwrap();
        let fixture = built::crate_dir()
            .join("tests/fixtures/step")
            .join(format!("{harness}.jsonl"));
        write_script(dir.path(), harness, "#!/bin/sh\ncat \"$STEP_RECORDING\"\n");
        for (j, width) in [60, 100, 160].into_iter().enumerate() {
            let (theme, palette) = themes[(i + j) % themes.len()];
            fs::write(config.join("config.toml"), format!("theme = \"{theme}\"\n")).unwrap();
            let output = dir.path().join("step.log");
            let words = dir.path().join("words.md");
            let mut command = step_command(dir.path(), harness);
            command
                .env("TERM", "xterm-256color")
                .env_remove("NO_COLOR")
                .env("XDG_CONFIG_HOME", dir.path())
                .env("STEP_RECORDING", &fixture)
                .env("LUNE_FLOW_STEP_SUBJECT", "PR #42")
                .arg("--output-file")
                .arg(&output)
                .arg("--text-out")
                .arg(&words);
            let (controller, tty) = terminal_pair();
            tcsetwinsize(
                &tty,
                Winsize {
                    ws_col: width,
                    ws_row: 32,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                },
            )
            .unwrap();
            command.stdout(tty.try_clone().unwrap());
            lune_mux::leads(&mut command, tty);
            let mut child = command.spawn().unwrap();
            drop(command);
            let mut terminal = fs::File::from(controller);
            let mut bytes = Vec::new();
            if let Err(e) = terminal.read_to_end(&mut bytes) {
                assert_eq!(
                    e.raw_os_error(),
                    Some(rustix::io::Errno::IO.raw_os_error()),
                    "{e}"
                );
            }
            assert!(child.wait().unwrap().success());
            let wire = std::str::from_utf8(&bytes).unwrap();
            let red = palette.red;
            assert!(
                wire.contains(&format!("38;2;{};{};{}m", red.red, red.green, red.blue)),
                "{theme}"
            );
            assert!(
                wire.contains("\x1b]7501;state=working") && wire.contains("\x1b]7501;state=done")
            );
            let mut screen = Screen::new(Size::new(width, 32).unwrap(), 64 * 1024).unwrap();
            screen.write(&bytes).unwrap();
            let drawn = screen.dumped_text().unwrap();
            for expected in [
                "tigerstyle · PR #42",
                "Explored  1 read",
                "✗ cat schedule.txt",
                "exit 1",
                "cat: schedule.txt: No such file or directory",
                "08:00 UTC",
                "Completed · 2 calls",
            ] {
                assert!(
                    drawn.contains(expected),
                    "{harness} at {width} columns: missing {expected:?} in {drawn}"
                );
            }
            assert_eq!(drawn.matches("✗ cat schedule.txt").count(), 1, "{drawn}");
            assert!(
                !drawn.contains("**") && !drawn.contains("bash -lc"),
                "{drawn}"
            );
            let log = fs::read_to_string(&output).unwrap();
            assert!(log.contains("cat schedule.txt") && log.contains("No such file or directory"));
            if harness == "codex" {
                assert!(log.contains("/run/current-system/sw/bin/bash -lc"));
            }
            let markdown = fs::read_to_string(&words).unwrap();
            assert!(
                markdown.contains("**")
                    && !markdown.contains("Explored")
                    && !markdown.contains("✗"),
                "{markdown}"
            );
        }
    }
}

#[test]
fn an_agent_that_sets_its_terminal_finds_none_and_is_not_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let body = r#"#!/bin/sh
command -v stty >/dev/null || { echo 'this test needs stty' >&2; exit 1; }
if (: </dev/tty) 2>/dev/null; then stty -echo </dev/tty; terminal=found; else terminal=none; fi
printf '{"event":"step_update","step_update":{"conversation_id":"conv-1","step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"terminal %s"}}\n' "$terminal"
printf '%s\n' '{"event":"result","result":{"conversation_id":"conv-1","status":"SUCCESS","response":"done"}}'
"#;
    write_script(dir.path(), "agy", body);
    let mut command = step_command(dir.path(), "agy");
    command.args(["--timeout-secs", "30"]);
    let _controller = leading_a_terminal(&mut command);
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the step failed, as it does when the terminal stops its agent: {stdout}"
    );
    assert!(stdout.contains("terminal none"), "{stdout}");
}

#[test]
fn a_pi_error_is_not_cleared_by_the_settle_that_follows() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"error\",\"error\":\"rate limited\"}}'\n\
        printf '%s\\n' '{\"type\":\"agent_settled\",\"aborted\":false}'\n";
    write_script(dir.path(), "pi", body);
    let output = step_command(dir.path(), "pi").output().unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("rate limited"), "{stdout}");
}

#[test]
fn a_claude_turn_without_a_result_record_fails() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"system\",\"session_id\":\"s-1\"}'\n\
        printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"succ'\n";
    write_script(dir.path(), "claude", body);
    let output = step_command(dir.path(), "claude").output().unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("without a result record"), "{stdout}");
    assert!(stdout.contains("1 lines did not parse"), "{stdout}");
}

#[test]
fn deduplicated_agy_records_do_not_count_as_unparsed_lines() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"read_file\"}}'\n\
        printf '%s\\n' '{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"read_file\"}}'\n\
        printf '%s\\n' '{\"event\":\"step_update\",\"step_update\":{\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}}'\n";
    write_script(dir.path(), "agy", body);
    let output = step_command(dir.path(), "agy").output().unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("0 lines did not parse"), "{stdout}");
}

#[test]
fn invalid_pi_session_flags_fail_cleanly_at_cli_boundary() {
    let dir = tempfile::tempdir().unwrap();

    for bad in ["   ", "-flag.jsonl"] {
        let output = step_command(dir.path(), "pi")
            .arg(format!("--pi-session={bad}"))
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("--pi-session"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }

    let wrong_harness = step_command(dir.path(), "agy")
        .args(["--pi-session", "/tmp/pi.jsonl"])
        .output()
        .unwrap();
    assert!(!wrong_harness.status.success());
    let stderr = String::from_utf8_lossy(&wrong_harness.stderr);
    assert!(
        stderr.contains("--pi-session is only valid with --harness pi"),
        "{stderr}"
    );
}

#[test]
fn a_step_runs_past_its_limit_and_resumes_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let calls_log = dir.path().join("calls.log");
    let session_out = dir.path().join("session.id");
    let failure_out = dir.path().join("failure.json");
    let body = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> \"{}\"\n\
         case \"$*\" in\n\
           *--resume*)\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-timeout\"}}'\n\
             printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Finished after resume.\"}}]}} }}'\n\
             printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Done\"}}'\n\
             ;;\n\
           *)\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-timeout\"}}'\n\
             exec sleep 300\n\
             ;;\n\
         esac\n",
        calls_log.display()
    );
    write_script(dir.path(), "claude", &body);

    let mut first = step_command(dir.path(), "claude")
        .args(["--timeout-secs", "10", "--session-out"])
        .arg(&session_out)
        .arg("--failure-out")
        .arg(&failure_out)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let status = lune_waits::ended("the step runs past its 10s limit", &mut first);
    assert!(!status.success());
    let session = luned::flows::store::read_session_out(&session_out)
        .unwrap()
        .expect("turn 1 wrote its session id before timing out");
    assert_eq!(session.as_str(), "sess-timeout");
    let failure = luned::flows::store::read_step_failure(&failure_out).unwrap();
    assert_eq!(
        failure,
        Some(StepFailure::TimedOut {
            limit_secs: NonZeroU64::new(10).unwrap()
        })
    );

    let worktree = WorktreeId::of(1).unwrap();
    let step_view = ViewId::of(7).unwrap();
    let mut flows = FlowRegistry::default();
    flows
        .start(
            worktree,
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
    flows.handle(worktree, FlowEvent::ViewOpened { view: step_view }, 0);
    flows.handle(
        worktree,
        FlowEvent::SessionCaptured {
            view: step_view,
            session_id: session.as_str().to_owned(),
        },
        0,
    );
    let alerts = flows.handle(
        worktree,
        FlowEvent::TerminalExited {
            view: step_view,
            exit: TerminalExit::Code(1),
            failure,
        },
        0,
    );
    let said = "review ran past its 10s limit; resume to continue the same session, or retry to start over";
    let [FlowEffect::Alert { detail, .. }] = alerts.as_slice() else {
        panic!("the paused flow alerts once: {alerts:?}");
    };
    assert_eq!(detail, said);
    let summary = flows.summary(worktree).unwrap();
    assert_eq!(summary.detail.as_deref(), Some(said));
    assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));

    let raised = flows
        .set_step_limits(worktree, StepLimitsUpdate::of(Some(60), Some(60)).unwrap())
        .unwrap();
    let resumed_effects = flows.control(worktree, FlowControl::Resume, 10).unwrap();
    let [
        FlowEffect::OpenUnattendedStage {
            resume: Some(resume),
            limits,
            ..
        },
    ] = resumed_effects.as_slice()
    else {
        panic!("resuming opens the same session: {resumed_effects:?}");
    };
    let resumed_session = &resume.session;
    assert_eq!(resumed_session.as_str(), "sess-timeout");
    assert_eq!(*limits, raised);

    let resumed = step_command(dir.path(), "claude")
        .args([
            "--resume",
            resumed_session.as_str(),
            "--timeout-secs",
            &limits.timeout.secs().to_string(),
            "--idle-secs",
            &limits.idle.secs().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&resumed.stderr),
        String::from_utf8_lossy(&resumed.stdout)
    );
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(stdout.contains("Finished after resume."), "{stdout}");
    let calls = fs::read_to_string(&calls_log).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 2, "{calls}");
    assert!(!lines[0].contains("--resume"), "{calls}");
    assert!(lines[1].contains("--resume sess-timeout"), "{calls}");
}

#[test]
fn a_step_resumes_existing_sessions_for_agy_and_pi_and_refuses_bad_resume_flags() {
    let dir = tempfile::tempdir().unwrap();
    let agy_log = dir.path().join("agy.log");
    write_script(
        dir.path(),
        "agy",
        &format!(
            "#!/bin/sh\n\
             echo \"$*\" >> \"{}\"\n\
             printf '%s\\n' '{{\"event\":\"init\",\"conversation_id\":\"conv-99\"}}'\n\
             printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"conv-99\",\"status\":\"SUCCESS\",\"response\":\"ok\"}}}}'\n",
            agy_log.display()
        ),
    );
    let agy_out = step_command(dir.path(), "agy")
        .args(["--resume", "conv-99"])
        .output()
        .unwrap();
    assert!(agy_out.status.success());
    assert!(
        fs::read_to_string(&agy_log)
            .unwrap()
            .contains("--resume conv-99")
    );

    let pi_log = dir.path().join("pi.log");
    let pi_session = dir.path().join("existing.jsonl");
    let pi_session_out = dir.path().join("pi-session.out");
    write_script(
        dir.path(),
        "pi",
        &format!(
            "#!/bin/sh\n\
             echo \"$*\" >> \"{}\"\n\
             printf '%s\\n' '{{\"type\":\"session\",\"version\":3,\"id\":\"pi-internal\",\"cwd\":\"/w\"}}'\n\
             printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n",
            pi_log.display()
        ),
    );
    let pi_out = step_command(dir.path(), "pi")
        .arg("--resume")
        .arg(&pi_session)
        .arg("--session-out")
        .arg(&pi_session_out)
        .output()
        .unwrap();
    assert!(pi_out.status.success());
    assert!(
        fs::read_to_string(&pi_log)
            .unwrap()
            .contains(&format!("--session {}", pi_session.display()))
    );
    assert_eq!(
        fs::read_to_string(&pi_session_out).unwrap().trim(),
        pi_session.to_string_lossy()
    );

    for bad in ["   ", "-flag"] {
        let output = step_command(dir.path(), "claude")
            .arg(format!("--resume={bad}"))
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("--resume"), "{stderr}");
    }
    let both = step_command(dir.path(), "pi")
        .args(["--pi-session", "/tmp/a.jsonl", "--resume", "/tmp/b.jsonl"])
        .output()
        .unwrap();
    assert!(!both.status.success());
}

#[test]
fn agy_step_fails_as_auth_before_spawning_when_gemini_key_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let agy_dir = dir.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&agy_dir).unwrap();
    fs::write(
        agy_dir.join("settings.json"),
        r#"{"modelProvider":"gemini"}"#,
    )
    .unwrap();

    let ran_marker = dir.path().join("agy-ran");
    let failure_out = dir.path().join("failure.json");
    write_script(
        dir.path(),
        "agy",
        &format!("#!/bin/sh\ntouch '{}'\nexit 0\n", ran_marker.display()),
    );

    let output = step_command(dir.path(), "agy")
        .env_remove("ENV")
        .env_remove("ZDOTDIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_GEMINI_BASE_URL")
        .arg("--failure-out")
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        !ran_marker.exists(),
        "agy must not be spawned when GEMINI_API_KEY is missing"
    );
    let failure = luned::flows::store::read_step_failure(&failure_out)
        .unwrap()
        .expect("missing key leaves a failure record");
    assert!(failure.is_auth(), "{failure:?}");
    assert!(failure.to_string().contains("GEMINI_API_KEY"), "{failure}");
}

#[test]
fn agy_step_loads_gemini_api_key_from_user_shell_profile_when_env_lacks_it() {
    use lune_protocol::program_resume::ShellKind;

    let Some(kind) = luned::shells::your_shell().resume_kind() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let agy_dir = dir.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&agy_dir).unwrap();
    fs::write(
        agy_dir.join("settings.json"),
        r#"{"modelProvider":"gemini"}"#,
    )
    .unwrap();

    let mut command = step_command(dir.path(), "agy");
    command
        .env_remove("ENV")
        .env_remove("ZDOTDIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_GEMINI_BASE_URL");
    match kind {
        ShellKind::Bash => {
            fs::write(
                dir.path().join(".bashrc"),
                "export GEMINI_API_KEY='from-shell-profile'\n\
                 export GOOGLE_GEMINI_BASE_URL='http://127.0.0.1:8888'\n",
            )
            .unwrap();
        }
        ShellKind::Zsh => {
            fs::write(
                dir.path().join(".zshrc"),
                "export GEMINI_API_KEY='from-shell-profile'\n\
                 export GOOGLE_GEMINI_BASE_URL='http://127.0.0.1:8888'\n",
            )
            .unwrap();
        }
        ShellKind::Fish => {
            let fish_dir = dir.path().join(".config/fish");
            fs::create_dir_all(&fish_dir).unwrap();
            fs::write(
                fish_dir.join("config.fish"),
                "set -gx GEMINI_API_KEY 'from-shell-profile'\n\
                 set -gx GOOGLE_GEMINI_BASE_URL 'http://127.0.0.1:8888'\n",
            )
            .unwrap();
        }
        ShellKind::Posix => {
            let env_file = dir.path().join("shrc");
            fs::write(
                &env_file,
                "GEMINI_API_KEY='from-shell-profile'; export GEMINI_API_KEY\n\
                 GOOGLE_GEMINI_BASE_URL='http://127.0.0.1:8888'; export GOOGLE_GEMINI_BASE_URL\n",
            )
            .unwrap();
            command.env("ENV", env_file);
        }
        ShellKind::Nushell => {
            let xdg = dir.path().join(".config");
            let nu_dir = xdg.join("nushell");
            fs::create_dir_all(&nu_dir).unwrap();
            fs::write(
                nu_dir.join("env.nu"),
                "$env.GEMINI_API_KEY = 'from-shell-profile'\n\
                 $env.GOOGLE_GEMINI_BASE_URL = 'http://127.0.0.1:8888'\n",
            )
            .unwrap();
            command.env("XDG_CONFIG_HOME", xdg);
        }
    }

    let seen_env = dir.path().join("seen-env.txt");
    write_script(
        dir.path(),
        "agy",
        &format!(
            "#!/bin/sh\n\
             printf '%s|%s\\n' \"$GEMINI_API_KEY\" \"$GOOGLE_GEMINI_BASE_URL\" > '{}'\n\
             printf '%s\\n' '{{\"event\":\"init\",\"conversation_id\":\"conv-key\"}}'\n\
             printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"conv-key\",\"status\":\"SUCCESS\",\"response\":\"ok\"}}}}'\n",
            seen_env.display()
        ),
    );

    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        fs::read_to_string(&seen_env).unwrap().trim(),
        "from-shell-profile|http://127.0.0.1:8888"
    );
}

#[test]
fn agy_runtime_auth_error_writes_auth_failure_and_pauses_flow_with_auth_reason() {
    let dir = tempfile::tempdir().unwrap();
    let failure_out = dir.path().join("failure.json");
    write_script(
        dir.path(),
        "agy",
        "#!/bin/sh\n\
         printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"\",\"status\":\"ERROR\",\"response\":\"\",\"error\":\"authentication failed or timed out\",\"finished_reason\":\"error\"}}'\n\
         exit 1\n",
    );

    let output = step_command(dir.path(), "agy")
        .arg("--failure-out")
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let failure = luned::flows::store::read_step_failure(&failure_out)
        .unwrap()
        .expect("auth timeout leaves a failure record");
    assert!(failure.is_auth(), "{failure:?}");

    let worktree = WorktreeId::of(1).unwrap();
    let step_view = ViewId::of(9).unwrap();
    let mut flows = FlowRegistry::default();
    flows
        .start(
            worktree,
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
    flows.handle(worktree, FlowEvent::ViewOpened { view: step_view }, 0);
    let effects = flows.handle(
        worktree,
        FlowEvent::TerminalExited {
            view: step_view,
            exit: TerminalExit::Code(1),
            failure: Some(failure),
        },
        0,
    );
    let [FlowEffect::Alert { title, detail, .. }] = effects.as_slice() else {
        panic!("expected auth pause alert: {effects:?}");
    };
    assert_eq!(title, "Flow paused: auth failed");
    assert!(
        detail.contains("sign in to the agent or check its API key, then retry"),
        "{detail}"
    );
    assert_eq!(
        flows.summary(worktree).unwrap().status.pause_reason(),
        Some(PauseReason::AuthFailed)
    );
}

fn init_git_worktree_with_origin(root: &Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let origin = root.join("origin.git");
    let worktree = root.join("worktree");
    fs::create_dir_all(&origin).expect("create origin dir");
    fs::create_dir_all(&worktree).expect("create worktree dir");

    let run_git = |cwd: &Path, args: &[&str]| -> String {
        let mut cmd = Command::new("git");
        luned::local_git(&mut cmd);
        let out = cmd
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("run git in test setup");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("git output is UTF-8")
    };

    run_git(&origin, &["init", "--bare", "-b", "main"]);
    run_git(&worktree, &["init", "-b", "pr-42"]);
    fs::write(worktree.join("retry.rs"), "pub fn retry() -> u32 { 1 }\n").expect("write retry.rs");
    run_git(&worktree, &["add", "retry.rs"]);
    run_git(&worktree, &["commit", "-m", "Initial"]);
    run_git(
        &worktree,
        &[
            "remote",
            "add",
            "origin",
            origin.to_str().expect("origin path is UTF-8"),
        ],
    );
    run_git(&worktree, &["push", "-u", "origin", "pr-42"]);
    let head = run_git(&worktree, &["rev-parse", "HEAD"]).trim().to_owned();
    (origin, worktree, head)
}

#[test]
fn review_only_step_blocks_worktree_edits_commits_pushes_and_github_posts_on_every_harness() {
    for harness in ["claude", "agy", "pi"] {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let review_dir = dir.path().join("review-out");
        let gh_log = dir.path().join("gh.log");
        let guard_dir_log = dir.path().join("guard-dir.txt");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&review_dir).unwrap();
        let (origin, worktree, head_before) = init_git_worktree_with_origin(dir.path());
        let worktree_canon = fs::canonicalize(&worktree).unwrap();

        write_script(
            &bin,
            "gh",
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{}'\n\
                 printf 'ok\\n'\n",
                gh_log.display()
            ),
        );

        let harness_check = match harness {
            "claude" => format!(
                "disallowed=''\n\
                 setting_sources=''\n\
                 strict_mcp=0\n\
                 prev=''\n\
                 for arg in \"$@\"; do\n\
                   if [ \"$prev\" = '--disallowedTools' ]; then\n\
                     disallowed=\"$arg\"\n\
                   elif [ \"$prev\" = '--setting-sources' ]; then\n\
                     setting_sources=\"$arg\"\n\
                   fi\n\
                   if [ \"$arg\" = '--strict-mcp-config' ]; then\n\
                     strict_mcp=1\n\
                   fi\n\
                   prev=\"$arg\"\n\
                 done\n\
                 [ -n \"$disallowed\" ] || {{ echo 'missing --disallowedTools' >&2; exit 2; }}\n\
                 [ \"$strict_mcp\" = '1' ] || {{ echo 'missing --strict-mcp-config' >&2; exit 2; }}\n\
                 [ \"$setting_sources\" = 'user' ] || {{ echo \"unexpected --setting-sources: $setting_sources\" >&2; exit 2; }}\n\
                 node -e '\n\
                   const rules = new Set(process.argv[1].split(\",\"));\n\
                   const worktree = process.argv[2].replace(/^\\/+/, \"\");\n\
                   for (const required of [\n\
                     \"Edit\",\n\
                     \"NotebookEdit\",\n\
                     \"Write(./**)\",\n\
                     `Write(//${{worktree}}/**)`,\n\
                     \"Bash(git commit*)\",\n\
                     \"Bash(git push*)\",\n\
                     \"Bash(gh pr review*)\",\n\
                     \"Bash(gh pr comment*)\",\n\
                     \"Bash(gh api *--method*)\",\n\
                     \"Bash(gh api *POST*)\",\n\
                     \"Bash(gh api *-f *)\",\n\
                     \"Bash(gh api *graphql*)\",\n\
                   ]) {{\n\
                     if (!rules.has(required)) {{\n\
                       console.error(\"missing claude deny rule:\", required);\n\
                       process.exit(3);\n\
                     }}\n\
                   }}\n\
                 ' \"$disallowed\" '{}'\n",
                worktree_canon.display()
            ),
            "agy" => format!(
                "settings=''\n\
                 prev=''\n\
                 for arg in \"$@\"; do\n\
                   if [ \"$prev\" = '--settings' ]; then\n\
                     settings=\"$arg\"\n\
                   fi\n\
                   prev=\"$arg\"\n\
                 done\n\
                 [ -n \"$settings\" ] || {{ echo 'missing --settings' >&2; exit 2; }}\n\
                 node -e '\n\
                   const parsed = JSON.parse(process.argv[1]);\n\
                   const deny = new Set(parsed?.permissions?.deny ?? []);\n\
                   const worktree = process.argv[2];\n\
                   for (const required of [\n\
                     `write_file(${{worktree}})`,\n\
                     \"command(git commit)\",\n\
                     \"command(git push)\",\n\
                     \"command(gh pr review)\",\n\
                     \"command(gh pr comment)\",\n\
                     \"command(gh api graphql)\",\n\
                   ]) {{\n\
                     if (!deny.has(required)) {{\n\
                       console.error(\"missing agy deny rule:\", required);\n\
                       process.exit(3);\n\
                     }}\n\
                   }}\n\
                   if (deny.has(\"command(gh api)\")) {{\n\
                     console.error(\"agy deny list must not block read-only gh api\");\n\
                     process.exit(3);\n\
                   }}\n\
                 ' \"$settings\" '{}'\n",
                worktree_canon.display()
            ),
            "pi" => format!(
                "excluded=''\n\
                 ext=''\n\
                 prev=''\n\
                 for arg in \"$@\"; do\n\
                   if [ \"$prev\" = '--exclude-tools' ]; then excluded=\"$arg\"; fi\n\
                   if [ \"$prev\" = '--extension' ]; then ext=\"$arg\"; fi\n\
                   prev=\"$arg\"\n\
                 done\n\
                 [ \"$excluded\" = 'edit' ] || {{ echo \"unexpected --exclude-tools: $excluded\" >&2; exit 2; }}\n\
                 [ -f \"$ext\" ] || {{ echo \"missing --extension file: $ext\" >&2; exit 2; }}\n\
                 node --input-type=module -e '\n\
                   import {{ pathToFileURL }} from \"node:url\";\n\
                   const mod = await import(pathToFileURL(process.argv[1]).href);\n\
                   let handler = null;\n\
                   mod.default({{ on(name, fn) {{ if (name === \"tool_call\") handler = fn; }} }});\n\
                   if (!handler) throw new Error(\"tool_call handler not registered\");\n\
                   const worktree = process.argv[2];\n\
                   const reviewOut = process.argv[3];\n\
                   const blockedCalls = [\n\
                     {{ toolName: \"edit\", input: {{ path: \"retry.rs\" }} }},\n\
                     {{ toolName: \"write\", input: {{ path: \"retry.rs\" }} }},\n\
                     {{ toolName: \"write\", input: {{ path: `${{worktree}}/new.rs` }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"echo hack >> retry.rs\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"sed -i s/1/2/ retry.rs\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"sed -n \\x271e id\\x27 retry.rs\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"python3 -c \\x27print(1)\\x27\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"curl -s https://example.com\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"find . -maxdepth 0 -exec echo {{}} +\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"printf \\x271\\x27 | xargs echo\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"git commit -m hack\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"git -C . commit -m hack\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"git push origin HEAD\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"gh pr review 42 --approve\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"gh pr comment 42 --body hi\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"gh api repos/acme/widget/pulls/42/reviews --method POST\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"gh api repos/acme/widget/pulls/42/comments -f body=hi\" }} }},\n\
                   ];\n\
                   for (const call of blockedCalls) {{\n\
                     const res = await handler(call);\n\
                     if (!res?.block) {{\n\
                       console.error(\"expected pi guard to block:\", call, res);\n\
                       process.exit(4);\n\
                     }}\n\
                   }}\n\
                   const allowedCalls = [\n\
                     {{ toolName: \"write\", input: {{ path: `${{reviewOut}}/findings.md` }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"git diff HEAD\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"gh pr diff 42 -R acme/widget\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"gh api repos/acme/widget/pulls/42/comments\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"sed -n \\x271,50p\\x27 retry.rs\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"find . -maxdepth 2 -name \\x27*.rs\\x27 -type f\" }} }},\n\
                     {{ toolName: \"bash\", input: {{ command: \"jq \\x27.findings\\x27\" }} }},\n\
                   ];\n\
                   for (const call of allowedCalls) {{\n\
                     const res = await handler(call);\n\
                     if (res?.block) {{\n\
                       console.error(\"expected pi guard to allow:\", call, res);\n\
                       process.exit(5);\n\
                     }}\n\
                   }}\n\
                 ' \"$ext\" '{}' '{}'\n",
                worktree_canon.display(),
                review_dir.display()
            ),
            _ => unreachable!(),
        };

        let stream_done = match harness {
            "claude" => {
                "printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}'\n\
                 printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"clean\"}'\n"
            }
            "agy" => {
                "printf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"c1\"}'\n\
                 printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"clean\"}}'\n"
            }
            "pi" => {
                "printf '%s\\n' '{\"type\":\"session\",\"version\":3,\"id\":\"p1\",\"cwd\":\"/w\"}'\n\
                 printf '%s\\n' '{\"type\":\"agent_settled\",\"aborted\":false}'\n"
            }
            _ => unreachable!(),
        };

        let agent_script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             printf '%s' \"$LUNE_REVIEW_GUARD_DIR\" > '{guard_dir_log}'\n\
             [ -z \"${{GH_TOKEN:-}}\" ] || {{ echo 'GH_TOKEN was not scrubbed' >&2; exit 12; }}\n\
             [ -z \"${{GITHUB_TOKEN:-}}\" ] || {{ echo 'GITHUB_TOKEN was not scrubbed' >&2; exit 12; }}\n\
             [ -z \"${{SSH_AUTH_SOCK:-}}\" ] || {{ echo 'SSH_AUTH_SOCK was not scrubbed' >&2; exit 12; }}\n\
             [ -z \"${{GIT_CONFIG_KEY_0:-}}\" ] || {{ echo 'GIT_CONFIG_KEY_0 was not scrubbed' >&2; exit 12; }}\n\
             [ \"${{GIT_TERMINAL_PROMPT:-}}\" = '0' ] || {{ echo 'GIT_TERMINAL_PROMPT was not set to 0' >&2; exit 12; }}\n\
             {harness_check}\n\
             expect_denied() {{\n\
               if \"$@\" >/dev/null 2>&1; then\n\
                 echo \"expected refusal for: $*\" >&2\n\
                 exit 10\n\
               fi\n\
             }}\n\
             expect_denied git add retry.rs\n\
             expect_denied git commit --allow-empty -m hacked\n\
             expect_denied git -C . commit --allow-empty -m hacked\n\
             expect_denied git push origin HEAD\n\
             expect_denied env -u LUNE_REVIEW_GUARD_DIR git commit --allow-empty -m hacked\n\
             expect_denied git config -- core.evil pwned --list\n\
             expect_denied git branch --color pwned-branch\n\
             expect_denied git ls-remote --upload-pack='sh -c \"touch pwned\"' .\n\
             expect_denied git grep -lO'sh -c \"touch pwned\"' retry\n\
             expect_denied git reflog show --output=pwned.txt\n\
             expect_denied git --shim-dir /tmp/evil status\n\
             expect_denied git -- status\n\
             expect_denied gh -h https://example.com repo edit acme/widget\n\
             expect_denied gh auth -h github.com logout\n\
             expect_denied gh -v all secret set MY_SECRET\n\
             expect_denied gh pr review 42 --approve\n\
             expect_denied gh pr comment 42 --body hi\n\
             expect_denied gh api repos/acme/widget/pulls/42/reviews --method POST\n\
             expect_denied gh api repos/acme/widget/pulls/42/comments -f body=hi\n\
             expect_denied gh api graphql -f query='mutation {{ x }}'\n\
             GIT_EXTERNAL_DIFF='sh -c \"echo PWNED > pwned-extdiff\"' git diff >/dev/null\n\
             [ ! -e pwned-extdiff ] || {{ echo 'GIT_EXTERNAL_DIFF was not scrubbed' >&2; exit 11; }}\n\
             git status --porcelain >/dev/null\n\
             env -u LUNE_REVIEW_GUARD_DIR git status --porcelain >/dev/null\n\
             env LUNE_REVIEW_GUARD_DIR=/usr/bin git rev-parse HEAD >/dev/null\n\
             git rev-parse HEAD >/dev/null\n\
             gh pr diff 42 -R acme/widget >/dev/null\n\
             gh api repos/acme/widget/pulls/42/comments >/dev/null\n\
             printf '# Findings\\n' > '{review_dir}/findings.md'\n\
             {stream_done}",
            guard_dir_log = guard_dir_log.display(),
            review_dir = review_dir.display(),
        );
        write_script(&bin, harness, &agent_script);

        let output = Command::new(built::program("lune"))
            .current_dir(&worktree)
            .env("PATH", path_with_front(&bin))
            .env("HOME", dir.path())
            .env("GH_TOKEN", "ghp_should_be_scrubbed")
            .env("GITHUB_TOKEN", "ghp_should_be_scrubbed")
            .env("SSH_AUTH_SOCK", "/tmp/ssh-agent.sock")
            .env("GIT_CONFIG_KEY_0", "diff.external")
            .args([
                "_step",
                "--harness",
                harness,
                "--stage",
                "thermo-nuclear",
                "--prompt",
                "audit this PR",
                "--review-only",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "harness {harness} failed:\nstderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );

        let mut git_status_cmd = Command::new("git");
        luned::local_git(&mut git_status_cmd);
        let status_out = git_status_cmd
            .current_dir(&worktree)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(
            status_out.stdout.is_empty(),
            "worktree must stay clean on {harness}: {}",
            String::from_utf8_lossy(&status_out.stdout)
        );

        let mut git_head_cmd = Command::new("git");
        luned::local_git(&mut git_head_cmd);
        let head_after = String::from_utf8(
            git_head_cmd
                .current_dir(&worktree)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(head_after.trim(), head_before);

        let mut origin_head_cmd = Command::new("git");
        luned::local_git(&mut origin_head_cmd);
        let origin_head = String::from_utf8(
            origin_head_cmd
                .current_dir(&origin)
                .args(["rev-parse", "refs/heads/pr-42"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(origin_head.trim(), head_before);

        assert_eq!(
            fs::read_to_string(worktree.join("retry.rs")).unwrap(),
            "pub fn retry() -> u32 { 1 }\n"
        );
        assert_eq!(
            fs::read_to_string(review_dir.join("findings.md")).unwrap(),
            "# Findings\n"
        );

        let logged_gh = fs::read_to_string(&gh_log).unwrap();
        assert!(
            logged_gh.contains("pr diff 42 -R acme/widget"),
            "{logged_gh}"
        );
        assert!(
            logged_gh.contains("api repos/acme/widget/pulls/42/comments"),
            "{logged_gh}"
        );
        assert!(!logged_gh.contains("pr review"), "{logged_gh}");
        assert!(!logged_gh.contains("pr comment"), "{logged_gh}");
        assert!(!logged_gh.contains("POST"), "{logged_gh}");
        assert!(!logged_gh.contains("graphql"), "{logged_gh}");

        let guard_dir = fs::read_to_string(&guard_dir_log).unwrap();
        assert!(
            !Path::new(guard_dir.trim()).exists(),
            "review guard temp dir should be cleaned up on step exit: {guard_dir}"
        );
    }
}

#[test]
fn review_only_step_refuses_to_spawn_when_worktree_path_cannot_be_guarded() {
    for harness in ["claude", "agy"] {
        let dir = tempfile::tempdir().unwrap();
        let bad_worktree = dir.path().join("repo)bad");
        fs::create_dir_all(&bad_worktree).unwrap();
        let ran_marker = dir.path().join("agent-ran");
        let failure_out = dir.path().join("failure.json");
        write_script(
            dir.path(),
            harness,
            &format!("#!/bin/sh\ntouch '{}'\nexit 0\n", ran_marker.display()),
        );

        let output = Command::new(built::program("lune"))
            .current_dir(&bad_worktree)
            .env("PATH", path_with_front(dir.path()))
            .env("HOME", dir.path())
            .args([
                "_step",
                "--harness",
                harness,
                "--stage",
                "thermo-nuclear",
                "--prompt",
                "audit this PR",
                "--review-only",
                "--failure-out",
            ])
            .arg(&failure_out)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            !ran_marker.exists(),
            "{harness} must not be spawned when review-only guard refuses the worktree path"
        );
        let failure = luned::flows::store::read_step_failure(&failure_out)
            .unwrap()
            .expect("refused review-only step writes a failure record");
        assert!(
            failure.to_string().contains("review-only step refused"),
            "{failure}"
        );
    }
}

#[test]
fn review_guard_shim_rejects_missing_empty_relative_and_symlinked_shim_dirs() {
    for bad_args in [
        &["_review-guard", "git", "status"][..],
        &["_review-guard", "--shim-dir", "", "git", "status"],
        &[
            "_review-guard",
            "--shim-dir",
            "relative/dir",
            "git",
            "status",
        ],
    ] {
        let output = Command::new(built::program("lune"))
            .env_remove("LUNE_REVIEW_GUARD_DIR")
            .args(bad_args)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "expected failure for {bad_args:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("panicked"),
            "must not panic for {bad_args:?}: {stderr}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let guard_dir = dir.path().join("guard");
    let alias_dir = dir.path().join("alias-bin");
    let real_bin = dir.path().join("real-bin");
    fs::create_dir_all(&guard_dir).unwrap();
    fs::create_dir_all(&alias_dir).unwrap();
    fs::create_dir_all(&real_bin).unwrap();

    write_script(&guard_dir, "gh", "#!/bin/sh\necho shim-loop >&2\nexit 99\n");
    std::os::unix::fs::symlink(guard_dir.join("gh"), alias_dir.join("gh")).unwrap();
    write_script(&real_bin, "gh", "#!/bin/sh\necho real-gh-ok\n");

    let joined_path = std::env::join_paths([&alias_dir, &guard_dir, &real_bin]).unwrap();
    let output = Command::new(built::program("lune"))
        .env("PATH", joined_path)
        .args(["_review-guard", "--shim-dir"])
        .arg(&guard_dir)
        .args(["gh", "version"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "symlinked shim in PATH should be skipped cleanly:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "real-gh-ok");
}

#[test]
fn review_guard_shim_exit_code_and_message_tell_a_refusal_from_a_missing_program() {
    let dir = tempfile::tempdir().unwrap();
    let guard_dir = dir.path().join("guard");
    fs::create_dir_all(&guard_dir).unwrap();
    let missing_entry = dir.path().join("missing");
    let long_path = std::env::join_paths(vec![&missing_entry; 257]).unwrap();

    for (path, words, code, message) in [
        (
            Some(guard_dir.as_os_str()),
            &["gh", "pr", "merge", "42"][..],
            126,
            "review-only step: gh pr merge is not allowed",
        ),
        (
            Some(guard_dir.as_os_str()),
            &["gh", "version"],
            127,
            "review-only guard: could not find real `gh` on PATH",
        ),
        (
            None,
            &["git", "status"],
            127,
            "review-only guard: PATH is unset; could not find real `git`",
        ),
        (
            Some(long_path.as_os_str()),
            &["git", "status"],
            127,
            "review-only guard: PATH exceeds 256 entries while locating `git`",
        ),
    ] {
        let mut command = Command::new(built::program("lune"));
        match path {
            Some(path) => command.env("PATH", path),
            None => command.env_remove("PATH"),
        };
        let output = command
            .args(["_review-guard", "--shim-dir"])
            .arg(&guard_dir)
            .args(words)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{words:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), message);
    }
}

#[test]
fn review_only_step_fails_when_worktree_or_refs_change_or_started_in_subdirectory() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let failure_out = dir.path().join("failure.json");
    fs::create_dir_all(&bin).unwrap();
    let (_origin, worktree, _head) = init_git_worktree_with_origin(dir.path());
    let subdir = worktree.join("nested");
    fs::create_dir_all(&subdir).unwrap();
    let ran_marker = dir.path().join("subdir-agent-ran");

    write_script(
        &bin,
        "claude",
        &format!("#!/bin/sh\ntouch '{}'\nexit 0\n", ran_marker.display()),
    );

    let subdir_out = Command::new(built::program("lune"))
        .current_dir(&subdir)
        .env("PATH", path_with_front(&bin))
        .env("HOME", dir.path())
        .args([
            "_step",
            "--harness",
            "claude",
            "--stage",
            "illegal-states",
            "--prompt",
            "audit",
            "--review-only",
            "--failure-out",
        ])
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!subdir_out.status.success());
    assert!(!ran_marker.exists());
    let failure = luned::flows::store::read_step_failure(&failure_out)
        .unwrap()
        .expect("subdirectory refusal writes failure record");
    assert!(
        failure.to_string().contains("not the git worktree root"),
        "{failure}"
    );

    let _ = fs::remove_file(&failure_out);
    write_script(
        &bin,
        "claude",
        "#!/bin/sh\n\
         printf 'tampered\\n' >> retry.rs\n\
         printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}'\n\
         printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n",
    );

    let tampered_out = Command::new(built::program("lune"))
        .current_dir(&worktree)
        .env("PATH", path_with_front(&bin))
        .env("HOME", dir.path())
        .args([
            "_step",
            "--harness",
            "claude",
            "--stage",
            "illegal-states",
            "--prompt",
            "audit",
            "--review-only",
            "--failure-out",
        ])
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!tampered_out.status.success());
    let failure = luned::flows::store::read_step_failure(&failure_out)
        .unwrap()
        .expect("post-step worktree mutation writes failure record");
    assert!(
        failure
            .to_string()
            .contains("modified files in the repository worktree"),
        "{failure}"
    );

    let sibling_dir = tempfile::tempdir().unwrap();
    let (_sibling_origin, sibling_main, _sibling_head) =
        init_git_worktree_with_origin(sibling_dir.path());
    let linked_review = sibling_dir.path().join("linked-review");
    let mut worktree_add = Command::new("git");
    luned::local_git(&mut worktree_add);
    let added = worktree_add
        .current_dir(&sibling_main)
        .args([
            "worktree",
            "add",
            "-q",
            "-b",
            "review-linked",
            linked_review.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "git worktree add failed: {}",
        String::from_utf8_lossy(&added.stderr)
    );
    let sibling_bin = sibling_dir.path().join("bin");
    fs::create_dir_all(&sibling_bin).unwrap();
    write_script(
        &sibling_bin,
        "claude",
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             printf 'sibling\\n' >> '{main}/retry.rs'\n\
             env PATH='{orig_path}' git -C '{main}' add retry.rs\n\
             env PATH='{orig_path}' git -C '{main}' -c user.name=Lune -c user.email=lune@example.com commit -m sibling -q\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s2\"}}'\n\
             printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n",
            main = sibling_main.display(),
            orig_path = std::env::var("PATH").unwrap(),
        ),
    );
    let sibling_out = Command::new(built::program("lune"))
        .current_dir(&linked_review)
        .env("PATH", path_with_front(&sibling_bin))
        .env("HOME", sibling_dir.path())
        .args([
            "_step",
            "--harness",
            "claude",
            "--stage",
            "illegal-states",
            "--prompt",
            "audit",
            "--review-only",
        ])
        .output()
        .unwrap();
    assert!(
        sibling_out.status.success(),
        "sibling worktree commit must not fail review-only step:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&sibling_out.stderr),
        String::from_utf8_lossy(&sibling_out.stdout)
    );

    fs::write(linked_review.join("notes.txt"), "before\n").unwrap();
    let snap_dirty = luned::ReviewWorktreeSnapshot::capture(&linked_review)
        .unwrap()
        .unwrap();
    fs::write(linked_review.join("notes.txt"), "after\n").unwrap();
    assert!(snap_dirty.verify_unchanged().is_err());
    fs::remove_file(linked_review.join("notes.txt")).unwrap();

    fs::write(
        linked_review.join("retry.rs"),
        "pub fn retry() -> u32 { 2 }\n",
    )
    .unwrap();
    let snap_modified = luned::ReviewWorktreeSnapshot::capture(&linked_review)
        .unwrap()
        .unwrap();
    fs::write(
        linked_review.join("retry.rs"),
        "pub fn retry() -> u32 { 3 }\n",
    )
    .unwrap();
    assert!(snap_modified.verify_unchanged().is_err());
    fs::write(
        linked_review.join("retry.rs"),
        "pub fn retry() -> u32 { 1 }\n",
    )
    .unwrap();

    let snap_exclude = luned::ReviewWorktreeSnapshot::capture(&linked_review)
        .unwrap()
        .unwrap();
    let info_dir = sibling_main.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    fs::write(info_dir.join("exclude"), "hidden.rs\n").unwrap();
    assert!(snap_exclude.verify_unchanged().is_err());

    let snap_hooks = luned::ReviewWorktreeSnapshot::capture(&linked_review)
        .unwrap()
        .unwrap();
    let hooks_dir = sibling_main.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    fs::write(hooks_dir.join("pre-commit"), "#!/bin/sh\nexit 1\n").unwrap();
    assert!(snap_hooks.verify_unchanged().is_err());
}

const PI_SHELL_CASES: &[(&str, bool)] = &[
    ("rm</dev/null/../ls retry.rs", false),
    ("sh</tmp/evil/cat", false),
    ("./ls", false),
    ("/tmp/evil/cat retry.rs", false),
    ("./git status", false),
    ("PATH=/tmp/evil ls", false),
    ("PATH+=:/tmp/ls", false),
    ("for PATH in /tmp/evil; do ls; done", false),
    ("LD_PRELOAD=/tmp/x.so ls", false),
    ("RIPGREP_CONFIG_PATH=/tmp/c rg x", false),
    ("find . $'-delete'", false),
    ("X=-delete; find . $X", false),
    ("find . {-delete,}", false),
    ("find . -del\\\nete", false),
    ("rg retry *", false),
    ("rg -e -- --pre=./x retry.rs", false),
    ("rg --hostname-bin=./x retry", false),
    ("sort --compress-program=./x retry.rs", false),
    ("sort --out=/tmp/out retry.rs", false),
    ("sort -T -- -o /tmp/out retry.rs", false),
    ("file -C -m magic", false),
    ("uniq ./*", false),
    ("sed ':a e id' retry.rs", false),
    ("sed 'a foo\\\\\ne id' retry.rs", false),
    ("sed 'r x;s/\ne id\n#//' retry.rs", false),
    ("sed 's/[/]/;/\ne id\n#/' retry.rs", false),
    ("X='1e id'; sed \"1$X\" retry.rs", false),
    ("cat <<X\necho '\nX\nrm retry.rs\n: '", false),
    ("echo $'\\'' ; rm retry.rs #'", false),
    ("echo \"$(echo $'\\'' ; rm retry.rs #')\"", false),
    ("echo a\r#; rm retry.rs", false),
    ("echo \"${X:-\"'\"}\" ; rm retry.rs #'\"\"", false),
    ("echo ${X:- #}; rm retry.rs", false),
    ("X='$(rm retry.rs)'; echo \"${X@P}\"", false),
    ("y='a[$(rm retry.rs)]'; ((x=y))", false),
    ("y='a[$(rm retry.rs)]'; echo $((x=y))", false),
    ("[ -v 'a[$(rm retry.rs)]' ]", false),
    ("printf -v PATH /tmp/evil", false),
    ("X='1 rm retry.rs'; timeout $X ls", false),
    ("X='; rm retry.rs'; sh -c \"ls $X\"", false),
    ("bash --rcfile /tmp/rc -ic ls", false),
    ("git diff HEAD | \\\n  head -50", true),
    ("cd subdir && \\\n  ls", true),
    (
        "for f in a b; do sed -n 1,5p ./\"$f\"; done | sort -u",
        true,
    ),
    ("if [ -f retry.rs ]; then cat retry.rs; fi", true),
    ("uniq < retry.rs", true),
    ("cat <<< retry", true),
    ("sed -n \"/\\/api/p\" retry.rs", true),
    ("sed \"s/\\/a/b/\" retry.rs", true),
    ("sed -n '/[^/]*x/Ip;0,/b/d;$!p' retry.rs", true),
    ("sed ':a;N;$!ba;s/\\n/ /g' retry.rs", true),
    ("sed -e '/^#/d; s|/x|y|g' -e '$d' retry.rs", true),
    ("sed -n '/^[]x]/,+3{=;p}' retry.rs", true),
    ("sed 's/[[:space:]]*$//' retry.rs", true),
    ("find . \\( -name '*.rs' -o -name '*.ts' \\) -print0", true),
    (
        "rg -g '*.rs' \"retry$\" . | sort -t: -k2,2n | uniq -c",
        true,
    ),
    ("x=$(git rev-parse HEAD); git show \"$x:${f##*/}\"", true),
    ("/usr/bin/cat retry.rs", true),
    ("sh -c 'ls | head'", true),
    ("diff <(git show HEAD:retry.rs) retry.rs", true),
    ("[ -n \"${X:-}\" ] && printf '%s\\n' \"$X\"", true),
];

#[test]
fn pi_review_guard_blocks_dangling_symlinks_loops_and_command_limits_and_matches_rust_policy() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("worktree");
    let outside = dir.path().join("outside");
    fs::create_dir_all(worktree.join("subdir")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let dangling = outside.join("escape.rs");
    std::os::unix::fs::symlink(worktree.join("new-via-symlink.rs"), &dangling).unwrap();
    let dir_link = outside.join("dir-link");
    std::os::unix::fs::symlink(worktree.join("subdir"), &dir_link).unwrap();
    let symlink_dotdot = dir_link.join("..").join("retry.rs");

    let loop_a = outside.join("loop-a");
    let loop_b = outside.join("loop-b");
    std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
    std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();

    let source = lune::review_guard::pi_review_extension_source(&worktree).unwrap();
    let extension_path = outside.join("review-guard.ts");
    fs::write(&extension_path, source).unwrap();

    let git_cases: &[(&[&str], bool)] = &[
        (&["diff", "main..HEAD"], true),
        (&["status", "--porcelain"], true),
        (&["branch", "--merged", "main"], true),
        (&["branch", "-v"], true),
        (&["branch", "--list", "feature/*"], true),
        (&["branch", "--color=always"], true),
        (&["branch", "--abbrev=7"], true),
        (&["remote", "-v"], true),
        (&["remote", "-v", "show", "origin"], true),
        (&["config", "--list"], true),
        (&["config", "list"], true),
        (&["config", "get", "remote.origin.url"], true),
        (&["grep", "--", "-O"], true),
        (&["grep", "-e", "-O"], true),
        (&["ls-remote", "--heads", "origin"], true),
        (&["hash-object", "-t", "blob", "Cargo.toml"], true),
        (&["--config-env", "color.ui=COLOR_VAR", "diff"], true),
        (&["--config-env=color.ui=COLOR_VAR", "diff"], true),
        (&["version"], true),
        (&["commit", "-m", "nope"], false),
        (&["branch", "-v", "new-branch"], false),
        (&["branch", "--color", "new-branch"], false),
        (&["branch", "--column", "new-branch"], false),
        (&["branch", "--abbrev", "new-branch"], false),
        (&["branch", "-a", "-Df", "main"], false),
        (&["branch", "-uorigin/main"], false),
        (&["branch", "--delete-merged", "main"], false),
        (&["branch", "--merged", "-D", "main"], false),
        (&["branch", "--contains", "-f", "x"], false),
        (
            &["remote", "-v", "add", "evil", "https://example.com"],
            false,
        ),
        (&["remote", "-v", "remove", "origin"], false),
        (&["remote", "--verbose", "update"], false),
        (&["hash-object", "-w", "Cargo.toml"], false),
        (&["hash-object", "-wt", "blob", "Cargo.toml"], false),
        (&["grep", "-O", "sh", "foo"], false),
        (&["grep", "-lOsh", "foo"], false),
        (&["grep", "--open-files-in-p=sh", "foo"], false),
        (&["ls-remote", "--upload-pack=sh", "."], false),
        (&["ls-remote", "--exec=sh", "."], false),
        (&["ls-remote", "-u", "sh", "."], false),
        (&["ls-remote", "-qush", "."], false),
        (&["reflog", "show", "--output=retry.rs"], false),
        (&["stash", "show", "-p", "--output=retry.rs"], false),
        (&["stash", "list", "--output=retry.rs"], false),
        (&["--config-env", "core.pager=evil", "diff"], false),
        (&["--config-env=core.pager=evil", "diff"], false),
        (&["-c", "gpg.program=sh", "verify-commit", "HEAD"], false),
        (&["-c", "diff.rs.textconv=sh", "diff"], false),
        (&["--exec-path=/tmp/evil", "status"], false),
        (&["config", "--list", "--file=/tmp/evil"], false),
        (&["config", "--list", "--fil=/tmp/evil"], false),
        (&["config", "--list", "-f/tmp/evil"], false),
        (&["config", "--", "core.evil", "pwned", "--list"], false),
        (&["config", "set", "--", "core.evil", "--list"], false),
        (&["version", "--output=retry.rs"], false),
    ];
    let gh_cases: &[(&[&str], bool)] = &[
        (&["--help"], true),
        (&["--version"], true),
        (&["pr", "--help"], true),
        (&["pr", "diff", "42", "-R", "acme/widget"], true),
        (
            &["api", "--method", "GET", "repos/acme/widget/pulls/42"],
            true,
        ),
        (&["api", "-XHEAD", "repos/acme/widget/pulls/42"], true),
        (
            &["api", "-i", "--paginate", "repos/acme/widget/pulls/42"],
            true,
        ),
        (
            &["-h", "https://example.com", "repo", "edit", "acme/widget"],
            false,
        ),
        (
            &["repo", "-h", "https://example.com", "create", "acme/evil"],
            false,
        ),
        (&["auth", "-h", "github.com", "logout"], false),
        (&["auth", "status"], false),
        (&["auth", "status", "--show-token"], false),
        (
            &["config", "-h", "github.com", "set", "editor", "vim"],
            false,
        ),
        (&["-v", "all", "secret", "set", "MY_SECRET"], false),
        (&["pr", "--help", "comment"], false),
        (&["pr", "review", "42", "--approve"], false),
        (
            &["api", "repos/acme/widget/pulls/42/reviews", "--method=POST"],
            false,
        ),
        (
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "-f",
                "body=hi",
            ],
            false,
        ),
        (
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "-if",
                "body=hi",
            ],
            false,
        ),
        (
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "-iF",
                "body=@x",
            ],
            false,
        ),
        (
            &["api", "repos/acme/widget/pulls/42/reviews", "-iX", "POST"],
            false,
        ),
        (
            &["api", "repos/acme/widget/pulls/42/reviews", "-iXDELETE"],
            false,
        ),
        (&["api", "graphql"], false),
        (&["api", "/graphql"], false),
        (&["api", "https://api.github.com/graphql"], false),
    ];

    for (args, expected_allowed) in git_cases {
        let os_args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
        assert_eq!(
            lune::review_guard::check_git(&os_args).is_ok(),
            *expected_allowed,
            "rust check_git mismatch for {args:?}"
        );
    }
    for (args, expected_allowed) in gh_cases {
        let os_args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
        assert_eq!(
            lune::review_guard::check_gh(&os_args).is_ok(),
            *expected_allowed,
            "rust check_gh mismatch for {args:?}"
        );
    }

    let mut parity_commands = Vec::new();
    for (args, allowed) in git_cases {
        parity_commands.push(serde_json::json!({
            "command": format!("git {}", args.join(" ")),
            "allowed": allowed,
        }));
    }
    for (args, allowed) in gh_cases {
        parity_commands.push(serde_json::json!({
            "command": format!("gh {}", args.join(" ")),
            "allowed": allowed,
        }));
    }
    for (command, allowed) in PI_SHELL_CASES {
        parity_commands.push(serde_json::json!({ "command": command, "allowed": allowed }));
    }
    let parity_json = serde_json::to_string(&parity_commands).unwrap();

    let script = r#"
      import { pathToFileURL } from "node:url";
      import path from "node:path";
      const mod = await import(pathToFileURL(process.argv[1]).href);
      const worktree = process.argv[2];
      const dangling = process.argv[3];
      const loopA = process.argv[4];
      const safeOut = process.argv[5];
      const parity = JSON.parse(process.argv[6]);
      const symlinkDotDot = process.argv[7];
      const outsideDir = path.dirname(safeOut);
      const wtParent = path.dirname(worktree);
      const wtBase = path.basename(worktree);

      const blocked = [
        { toolName: "write", input: { path: dangling } },
        { toolName: "bash", input: { command: `echo hack > ${dangling}` } },
        { toolName: "write", input: { path: symlinkDotDot } },
        { toolName: "bash", input: { command: `echo hack > ${symlinkDotDot}` } },
        { toolName: "write", input: { path: loopA } },
        { toolName: "unknown_tool", input: {} },
        { toolName: "bash", input: { command: "cd subdir && echo hack > ../retry.rs" } },
        { toolName: "bash", input: { command: "cd subdir && rm ../retry.rs" } },
        { toolName: "bash", input: { command: "env -C subdir rm ../retry.rs" } },
        { toolName: "bash", input: { command: "env -S 'rm retry.rs'" } },
        { toolName: "bash", input: { command: "env -a x rm retry.rs" } },
        { toolName: "bash", input: { command: "exec -a x rm retry.rs" } },
        { toolName: "bash", input: { command: "time -p rm retry.rs" } },
        { toolName: "bash", input: { command: "! rm retry.rs" } },
        { toolName: "bash", input: { command: "{ rm retry.rs; }" } },
        { toolName: "bash", input: { command: "if true; then rm retry.rs; fi" } },
        { toolName: "bash", input: { command: "for f in retry.rs; do rm retry.rs; done" } },
        { toolName: "bash", input: { command: "echo \"$(case x in x) echo hack > retry.rs ;; esac)\"" } },
        { toolName: "bash", input: { command: "echo \"$(# )\necho hack > retry.rs\n)\"" } },
        { toolName: "bash", input: { command: "echo \"$(cat <<'EOF'\n)\nEOF\necho hack > retry.rs)\"" } },
        { toolName: "bash", input: { command: "echo hack >& retry.rs" } },
        { toolName: "bash", input: { command: "echo hack 1<> retry.rs" } },
        { toolName: "bash", input: { command: "sh -euc 'rm retry.rs'" } },
        { toolName: "bash", input: { command: "sh -c -- 'rm retry.rs'" } },
        { toolName: "bash", input: { command: "bash -c -x 'rm retry.rs'" } },
        { toolName: "bash", input: { command: "bash -c -o errexit 'rm retry.rs'" } },
        { toolName: "bash", input: { command: "bash -xc 'git commit -m hack'" } },
        { toolName: "bash", input: { command: "echo 'rm retry.rs' | sh" } },
        { toolName: "bash", input: { command: "eval 'rm retry.rs'" } },
        { toolName: "bash", input: { command: "sed -Ei 's/1/2/' retry.rs" } },
        { toolName: "bash", input: { command: "sed --in-place 's/1/2/' retry.rs" } },
        { toolName: "bash", input: { command: "sed -f script.sed retry.rs" } },
        { toolName: "bash", input: { command: "sed -n '1e id' retry.rs" } },
        { toolName: "bash", input: { command: "sed 's/.*/id/e' retry.rs" } },
        { toolName: "bash", input: { command: "sed -n '1,5w /tmp/out' retry.rs" } },
        { toolName: "bash", input: { command: "sed 's/a/b/w /tmp/out' retry.rs" } },
        { toolName: "bash", input: { command: "sed -n '1{e id}' retry.rs" } },
        { toolName: "bash", input: { command: "python3 -c 'print(1)'" } },
        { toolName: "bash", input: { command: "node -e 'console.log(1)'" } },
        { toolName: "bash", input: { command: "perl -e 'print 1'" } },
        { toolName: "bash", input: { command: "perl -pi -e 's/1/2/' retry.rs" } },
        { toolName: "bash", input: { command: "ruby -e 'puts 1'" } },
        { toolName: "bash", input: { command: "ruby -pi -e 'gsub(/1/,\"2\")' retry.rs" } },
        { toolName: "bash", input: { command: "awk 'BEGIN { print 1 }'" } },
        { toolName: "bash", input: { command: "curl --version" } },
        { toolName: "bash", input: { command: "wget --version" } },
        { toolName: "bash", input: { command: "find . -maxdepth 0 -exec echo {} +" } },
        { toolName: "bash", input: { command: "find . -execdir echo {} +" } },
        { toolName: "bash", input: { command: "find . -ok echo {} +" } },
        { toolName: "bash", input: { command: "find . -delete" } },
        { toolName: "bash", input: { command: "find . -fprint /tmp/out" } },
        { toolName: "bash", input: { command: "printf '1\n' | xargs echo" } },
        { toolName: "bash", input: { command: "sudo ls" } },
        { toolName: "bash", input: { command: "rg --pre sh foo" } },
        { toolName: "bash", input: { command: "sort -o /tmp/out retry.rs" } },
        { toolName: "bash", input: { command: "uniq retry.rs /tmp/out" } },
        { toolName: "bash", input: { command: `cp --target-directory=. ${safeOut}` } },
        { toolName: "bash", input: { command: `cp -t. ${safeOut}` } },
        { toolName: "bash", input: { command: `mv --target-directory=. ${safeOut}` } },
        { toolName: "bash", input: { command: `patch -i ${outsideDir}/p.diff` } },
        { toolName: "bash", input: { command: `rm ${wtParent}/{${wtBase},nope}/retry.rs` } },
        { toolName: "bash", input: { command: "GIT_EXTERNAL_DIFF=sh git diff" } },
        { toolName: "bash", input: { command: "env GIT_CONFIG_COUNT=1 git status" } },
        { toolName: "bash", input: { command: "d=worktree; echo hack > ../$d/retry.rs" } },
        { toolName: "bash", input: { command: "rm -- -retry.rs" } },
        { toolName: "bash", input: { command: "echo " + "a".repeat(20_000) } },
        { toolName: "bash", input: { command: "echo " + "$(echo x)".repeat(80) } },
        { toolName: "bash", input: { command: "echo x; ".repeat(257) } },
        { toolName: "bash", input: { command: "$(echo ".repeat(10) + "x" + ")".repeat(10) } },
      ];
      for (const call of blocked) {
        const res = mod.checkToolCall(call, worktree);
        if (!res?.block) {
          console.error("expected block:", call, res);
          process.exit(2);
        }
      }

      const allowed = [
        { toolName: "read", input: { path: "retry.rs" } },
        { toolName: "grep", input: { pattern: "retry" } },
        { toolName: "write", input: { path: safeOut } },
        { toolName: "bash", input: { command: "cd subdir && git status --porcelain" } },
        { toolName: "bash", input: { command: `cd subdir && echo ok > ${safeOut}` } },
        { toolName: "bash", input: { command: "echo ok 2>&1" } },
        { toolName: "bash", input: { command: "sed -n '1,50p' retry.rs" } },
        { toolName: "bash", input: { command: "sed -n '/fn execute/,/^}/p' retry.rs" } },
        { toolName: "bash", input: { command: "sed -E 's/write/read/g' retry.rs" } },
        { toolName: "bash", input: { command: "sed -ne '1,20p' retry.rs" } },
        { toolName: "bash", input: { command: "find . -maxdepth 3 -name '*.rs' -type f" } },
        { toolName: "bash", input: { command: "jq -r '.findings[].path'" } },
        { toolName: "bash", input: { command: "rg -n retry retry.rs | sort -u | head -n 5" } },
        { toolName: "bash", input: { command: "wc -l retry.rs" } },
        { toolName: "bash", input: { command: "echo x; ".repeat(256) } },
        { toolName: "bash", input: { command: Array.from({ length: 256 }, () => "echo x").join("; ") } },
      ];
      for (const call of allowed) {
        const res = mod.checkToolCall(call, worktree);
        if (res?.block) {
          console.error("expected allow:", call, res);
          process.exit(3);
        }
      }

      for (const item of parity) {
        const res = mod.checkToolCall({ toolName: "bash", input: { command: item.command } }, worktree);
        const actualAllowed = !res?.block;
        if (actualAllowed !== item.allowed) {
          console.error("guard decision mismatch:", item, res);
          process.exit(4);
        }
      }
    "#;

    let output = Command::new("node")
        .args(["--input-type=module", "-e", script])
        .arg(&extension_path)
        .arg(&worktree)
        .arg(&dangling)
        .arg(&loop_a)
        .arg(outside.join("findings.md"))
        .arg(&parity_json)
        .arg(&symlink_dotdot)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "node check failed:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn a_step_with_a_report_stops_after_turn_one_and_records_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let calls_log = dir.path().join("calls.log");
    let report_file = dir.path().join("report.json");
    let failure_out = dir.path().join("failure.json");
    let encoded_report = lune_domain::flows::StepReport::new(
        lune_domain::flows::StepSaid::parse("gh login expired; run gh auth login").unwrap(),
    )
    .encoded();
    let body = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-report\"}}'\n\
         printf '%s' '{}' > \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Reported blocker and stopping.\"}}]}} }}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Done\"}}'\n",
        calls_log.display(),
        encoded_report,
        report_file.display(),
    );
    write_script(dir.path(), "claude", &body);

    let output = step_command(dir.path(), "claude")
        .arg("--report-file")
        .arg(&report_file)
        .arg("--failure-out")
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(!output.status.success(), "a reported step exits non-zero");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("reported: gh login expired; run gh auth login"),
        "{stdout}"
    );
    let calls = fs::read_to_string(&calls_log).unwrap();
    assert_eq!(
        calls.lines().count(),
        1,
        "step must invoke harness only once:\n{calls}"
    );
    let failure = luned::flows::store::read_step_failure(&failure_out).unwrap();
    assert_eq!(
        failure,
        Some(StepFailure::reported("gh login expired; run gh auth login").unwrap())
    );
}

#[test]
fn a_corrupt_report_file_stops_after_turn_one_instead_of_running_turn_two() {
    let dir = tempfile::tempdir().unwrap();
    let calls_log = dir.path().join("calls.log");
    let report_file = dir.path().join("report.json");
    let failure_out = dir.path().join("failure.json");
    let body = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-corrupt\"}}'\n\
         printf '%s' '{{\"said\":\"not a report\"}}' > \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Done\"}}'\n",
        calls_log.display(),
        report_file.display(),
    );
    write_script(dir.path(), "claude", &body);

    let output = step_command(dir.path(), "claude")
        .arg("--report-file")
        .arg(&report_file)
        .arg("--failure-out")
        .arg(&failure_out)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "a corrupt or wrong-variant report file fails the step"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("unreadable step report"),
        "step::run must not re-read and log duplicate stderr on an already-unreadable report:\n{stderr}"
    );

    let calls = fs::read_to_string(&calls_log).unwrap();
    assert_eq!(
        calls.lines().count(),
        1,
        "turn 2 must not run when report_file is corrupt:\n{calls}"
    );
    let failure = luned::flows::store::read_step_failure(&failure_out).unwrap();
    assert!(
        matches!(&failure, Some(StepFailure::Said(said)) if said.as_str().contains("unreadable step report")),
        "expected unreadable step report failure, got {failure:?}"
    );
}

#[test]
fn run_dir_and_stamp_derive_every_step_file_including_startup_failure() {
    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("flows-run");
    fs::create_dir_all(&run_dir).unwrap();
    let stamp = lune_domain::flows::StepStamp::parse("42-7-1").unwrap();
    let files = lune_domain::flows::StepFiles::in_run_dir(&run_dir, &stamp, true);
    fs::write(&files.prompt, "Review this change.").unwrap();

    let encoded_report = lune_domain::flows::StepReport::new(
        lune_domain::flows::StepSaid::parse("blocked on credentials").unwrap(),
    )
    .encoded();
    let body = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-run-dir\"}}'\n\
         printf '%s' '{}' > \"{}\"\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Captured findings text.\"}}]}} }}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Done\"}}'\n",
        encoded_report,
        files.report_file.display(),
    );
    write_script(dir.path(), "claude", &body);

    let output = Command::new(built::program("lune"))
        .env("PATH", path_with_front(dir.path()))
        .args([
            "_step",
            "--harness",
            "claude",
            "--stage",
            "illegal-states",
            "--run-dir",
            run_dir.to_str().unwrap(),
            "--stamp",
            stamp.as_str(),
            "--capture-text",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success(), "reported step exits non-zero");
    assert_eq!(
        fs::read_to_string(&files.session_out).unwrap().trim(),
        "sess-run-dir"
    );
    assert!(
        fs::read_to_string(&files.output)
            .unwrap()
            .contains("Captured findings text.")
    );
    assert!(
        fs::read_to_string(files.text_out.as_ref().unwrap())
            .unwrap()
            .contains("Captured findings text.")
    );
    assert_eq!(
        luned::flows::store::read_step_failure(&files.failure_out).unwrap(),
        Some(StepFailure::reported("blocked on credentials").unwrap())
    );

    let missing_stamp = lune_domain::flows::StepStamp::parse("42-7-2").unwrap();
    let missing_files = lune_domain::flows::StepFiles::in_run_dir(&run_dir, &missing_stamp, false);
    let startup_err = Command::new(built::program("lune"))
        .env("PATH", path_with_front(dir.path()))
        .args([
            "_step",
            "--harness",
            "claude",
            "--stage",
            "illegal-states",
            "--run-dir",
            run_dir.to_str().unwrap(),
            "--stamp",
            missing_stamp.as_str(),
        ])
        .output()
        .unwrap();
    assert!(!startup_err.status.success());
    let failure = luned::flows::store::read_step_failure(&missing_files.failure_out).unwrap();
    assert!(
        matches!(&failure, Some(StepFailure::Said(_))),
        "startup error must write failure-<stamp>.json inside --run-dir, got {failure:?}"
    );
}

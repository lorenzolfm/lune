use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_waits::eventually;
use luned::api::{self, Agent, Harness, StatusRung, TranscriptEndsRequest, TranscriptEndsResponse};
use serde_json::json;
use tonic::Code;

use crate::host::{Host, LUNED, PATIENT, folder_in, script, start, start_as};
use crate::own::Owned;

const THREAD: &str = "01a222f4-cde9-75d3-9267-061cca269c80";

const NEWER_THREAD: &str = "01a22300-2f28-7b50-b2bb-9f2fa007c110";

fn codex_in(owned: &Owned) -> Option<Agent> {
    let agents = owned.host.host().agents;
    agents
        .into_iter()
        .find(|agent| agent.runs_in() == Harness::Codex)
}

fn said(state: &str) -> String {
    format!("printf '\\033]7501;state={state}\\033\\\\'\n")
}

fn held_until(step: &Path) -> String {
    format!("while [ ! -f '{}' ]; do sleep 0.02; done\n", step.display())
}

#[test]
fn a_codex_in_lune_mux_tells_its_dialogs_its_status_and_the_thread_it_writes() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let codex = owned.host.home.path().join(".codex");
    let locks = codex.join("thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let lock = locks.join(format!("{THREAD}.lock"));

    let dir = tempfile::tempdir().unwrap();
    let step = |number: u8| dir.path().join(format!("step{number}"));
    let script_path = dir.path().join("codex.sh");
    let body = [
        said("blocked:app=codex:kind=permission:id=startup/trust"),
        held_until(&step(1)),
        said("clear:id=startup/trust"),
        format!("exec 9>'{}'\n", lock.display()),
        said("idle:app=codex"),
        held_until(&step(2)),
        said("working:app=codex"),
        held_until(&step(3)),
        said("blocked:app=codex:kind=question"),
        held_until(&step(4)),
        said("clear"),
        held_until(&step(5)),
    ]
    .concat();
    script(&script_path, &body);
    owned.new_terminal_running(b"codex", vec![script_path.to_str().unwrap().to_owned()]);

    let asked = eventually("Codex's trust dialog blocks the agent itself", || {
        codex_in(&owned)
            .filter(|agent| matches!(AgentStatus::of_api(agent), AgentStatus::Blocked { .. }))
    });
    assert_eq!(
        AgentStatus::of_api(&asked),
        AgentStatus::Blocked {
            reason: BlockedReason::Permission,
            message: Some(
                lune_protocol::program_status::Message::parse(
                    "message",
                    "Codex is waiting for folder trust"
                )
                .unwrap()
            ),
        }
    );
    assert_eq!(asked.status_rung, Some(StatusRung::Osc7501.into()));
    assert_eq!(asked.subagents, [], "a dialog is no subagent");
    assert_eq!(
        asked.session_id, None,
        "Codex writes no thread before it is trusted"
    );
    let pid = asked.pid;

    fs::write(step(1), "").unwrap();
    let rested = eventually("the thread Codex holds a lock on is its session", || {
        codex_in(&owned)
            .filter(|agent| agent.session_id.as_deref() == Some(THREAD))
            .filter(|agent| AgentStatus::of_api(agent) == AgentStatus::Stopped)
    });
    assert_eq!(rested.pid, pid);
    assert_eq!(rested.name, None);

    let index = format!(
        "{{\"id\":\"{THREAD}\",\"thread_name\":\"Reply with hello\"}}\n\
         {{\"id\":\"{THREAD}\",\"thread_name\":\"lighthouse\"}}\n"
    );
    fs::write(codex.join("session_index.jsonl"), index).unwrap();
    let named = eventually("the thread's last name in Codex's index names it", || {
        codex_in(&owned).filter(|agent| agent.name.is_some())
    });
    let name = named.name.as_ref().unwrap();
    assert_eq!(name.auto(), Some("lighthouse"));
    assert_eq!(name.given(), None, "Codex names a thread itself, too");

    fs::write(step(2), "").unwrap();
    eventually("a prompt sets Codex working", || {
        codex_in(&owned).filter(|agent| AgentStatus::of_api(agent) == AgentStatus::Working)
    });

    fs::write(step(3), "").unwrap();
    let waits = eventually("a question blocks Codex", || {
        codex_in(&owned)
            .filter(|agent| matches!(AgentStatus::of_api(agent), AgentStatus::Blocked { .. }))
    });
    assert_eq!(
        AgentStatus::of_api(&waits),
        AgentStatus::Blocked {
            reason: BlockedReason::Question,
            message: None,
        }
    );
    assert_eq!(waits.session_id.as_deref(), Some(THREAD));

    fs::write(step(4), "").unwrap();
    eventually("Codex's clear on exit drops its row", || {
        codex_in(&owned).is_none().then_some(())
    });
    fs::write(step(5), "").unwrap();
}

#[test]
fn a_codex_resumed_on_a_thread_runs_it_before_it_writes_and_the_lock_says_what_it_writes() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let locks = owned.host.home.path().join(".codex/thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let lock = locks.join(format!("{NEWER_THREAD}.lock"));

    let dir = tempfile::tempdir().unwrap();
    let step = |number: u8| dir.path().join(format!("step{number}"));
    let script_path = dir.path().join("codex.sh");
    let body = [
        said("idle:app=codex"),
        held_until(&step(1)),
        format!("exec 9>'{}'\n", lock.display()),
        said("working:app=codex"),
        held_until(&step(2)),
    ]
    .concat();
    script(&script_path, &body);
    let argv = [script_path.to_str().unwrap(), "resume", THREAD];
    owned.new_terminal_running(b"codex", argv.map(str::to_owned).to_vec());

    let resumed = eventually("a resumed Codex runs the thread it was started on", || {
        codex_in(&owned)
            .filter(|agent| agent.session_id.is_some())
            .filter(|agent| AgentStatus::of_api(agent) == AgentStatus::Stopped)
    });
    assert_eq!(resumed.session_id.as_deref(), Some(THREAD));

    fs::write(step(1), "").unwrap();
    eventually(
        "the thread Codex writes outranks the one it was started on",
        || codex_in(&owned).filter(|agent| agent.session_id.as_deref() == Some(NEWER_THREAD)),
    );
    fs::write(step(2), "").unwrap();
}

#[test]
fn luned_accepts_codex_as_a_flow_harness() {
    let owned = Owned::new();
    let refused = |harness: Harness| {
        let folder = luned::folder::open(&owned.host.folder()).unwrap().unwrap();
        let request = api::StartFlowRequest {
            on: None,
            worktree: 1,
            flow_name: None,
            mode: api::FlowMode::Unattended.into(),
            harness: harness.into(),
            entry: Some(api::start_flow_request::Entry::PullRequest(())),
            review_skills: None,
            harness_selection: None,
        };
        owned.block_on(async move {
            let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
            daemon.start_flow(request).await.unwrap_err()
        })
    };
    for harness in [Harness::Codex, Harness::ClaudeCode] {
        let error = refused(harness);
        assert_eq!(error.code(), Code::NotFound, "{harness:?}: {error}");
        let why = error.message();
        assert!(
            !why.contains("no flow runs on"),
            "a harness that runs flows is refused only for the worktree luned does not keep: {why}"
        );
    }
}

#[test]
fn luned_follows_no_codex_and_says_so_when_no_folder_of_codex_s_is_named_from_the_root() {
    let host = Host::new();
    let mut luned = host.vars().command(&LUNED);
    luned.env("CODEX_HOME", "codex");
    let _daemon = start_as(luned).unwrap();
    let log = host.home.path().join(".local/state/lune/lune.log");
    let unfollowed = "neither CODEX_HOME nor HOME names a folder, to find Codex's threads in";
    eventually("luned says it follows no Codex", || {
        let said = fs::read_to_string(&log).unwrap_or_default();
        said.contains(unfollowed).then_some(())
    });
}

fn transcript_ends(host: &Host, ids: &[&str]) -> TranscriptEndsResponse {
    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
        let request = TranscriptEndsRequest {
            on: None,
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            share: 8192,
        };
        daemon.transcript_ends(request).await.unwrap().into_inner()
    })
}

#[test]
fn luned_reads_codex_rollouts_over_transcript_ends_and_surfaces_unreadable_folders() {
    const READABLE: &str = "01a223e1-1914-7891-893b-a1ce5b19251a";
    const UNREAD_DIR: &str = "01a20000-0000-7000-8000-000000000001";

    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    let codex = host.home.path().join(".codex");
    let day = codex.join("sessions/2026/11/28");
    let shut = codex.join("sessions/2026/11/21");
    fs::create_dir_all(&day).unwrap();
    fs::create_dir_all(&shut).unwrap();

    let developer = json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": "hidden rules"}],
        },
    });
    let prompt = json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "fix the rollout reader"}],
        },
    });
    let reasoning = json!({
        "type": "response_item",
        "payload": {"type": "reasoning", "encrypted_content": "opaque"},
    });
    let reply = json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "assistant",
            "phase": "final_answer",
            "content": [{"type": "output_text", "text": "Rollout reader ready."}],
        },
    });
    let rollout = day.join(format!("rollout-2026-11-28T20-38-04-{READABLE}.jsonl"));
    fs::write(
        &rollout,
        format!("{developer}\n{prompt}\n{reasoning}\n{reply}\n"),
    )
    .unwrap();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();

    let response = transcript_ends(&host, &[READABLE, UNREAD_DIR]);
    let typed = response
        .typed_ends
        .get(READABLE)
        .expect("the typed codex rollout is returned");
    assert_eq!(typed.harness, i32::from(Harness::Codex));
    assert!(
        typed.lines.contains("fix the rollout reader"),
        "{}",
        typed.lines
    );
    assert!(
        typed.lines.contains("Rollout reader ready."),
        "{}",
        typed.lines
    );
    assert!(!typed.lines.contains("hidden rules"), "{}", typed.lines);
    assert!(!typed.lines.contains("opaque"), "{}", typed.lines);
    assert!(!response.ends.contains_key(READABLE));
    let dir_why = response
        .unread
        .get(UNREAD_DIR)
        .expect("unreadable rollout day folder is surfaced in unread");
    assert!(dir_why.contains("2026/11/21"), "{dir_why}");

    fs::set_permissions(&rollout, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = transcript_ends(&host, &[READABLE]);
    assert!(!unreadable.typed_ends.contains_key(READABLE));
    let file_why = unreadable
        .unread
        .get(READABLE)
        .expect("unreadable rollout file is surfaced in unread");
    assert!(
        file_why.contains(&rollout.display().to_string()),
        "{file_why}"
    );

    fs::set_permissions(&rollout, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
}

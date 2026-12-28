use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use lune_waits::{Span, eventually};
use luned::SWEEP;
use luned::api::{self, ClientWaiter, Harness, WatchChangesRequest, remote::Reached};
use serde_json::{Value, json};

use crate::agents::{file_for, process};
use crate::agy::Agy;
use crate::host::{Host, PATIENT, Running, Slot, Waits, folder_in, script, side_by_side, start};
use crate::own::Owned;
use crate::pi::Pi;
use crate::remote::{FakeSsh, hosts};

const ID: &str = "0b7c5e1a-2f3d-4c6b-9a8e-1d2c3b4a5f60";

const CODEX_ID: &str = "01a223e1-1914-7891-893b-a1ce5b19251a";

const SWEEPS: Span = Span::of(SWEEP.saturating_mul(3));

fn plain_that_names_topics(host: &Host, program: &str) {
    let told = told_file(host);
    let text = format!(
        r#"prompt=$(cat)
{{ echo "cwd=$(pwd -P)"; printf '%s\n' "$@"; echo stdin:; printf '%s\n' "$prompt"; echo end-of-call; }} >> '{told}'
case "$prompt" in
    *please-fail*) echo 'Not logged in'; exit 1 ;;
    *'now the tabs'*) echo 'Tab order' ;;
    *) echo '"Session folds."' ;;
esac
"#,
        told = told.display()
    );
    script(&host.bin().join(program), &text);
}

fn claude_that_names_topics(host: &Host) {
    plain_that_names_topics(host, "claude");
}

fn pi_that_names_topics(host: &Host) {
    plain_that_names_topics(host, "pi");
}

fn codex_that_names_topics(host: &Host) {
    plain_that_names_topics(host, "codex");
}

fn agy_that_names_topics(host: &Host) {
    let told = told_file(host);
    let text = format!(
        r#"prompt=$(cat)
{{ echo "cwd=$(pwd -P)"; printf '%s\n' "$@"; echo stdin:; printf '%s\n' "$prompt"; echo end-of-call; }} >> '{told}'
case "$prompt" in
    *please-fail*) echo 'Not logged in' >&2; exit 1 ;;
    *'now the tabs'*) printf '%s\n' '{{"event":"result","result":{{"status":"SUCCESS","response":"Tab order"}}}}' ;;
    *) printf '%s\n' '{{"event":"result","result":{{"status":"SUCCESS","response":"\"Session folds.\""}}}}' ;;
esac
"#,
        told = told.display()
    );
    script(&host.bin().join("agy"), &text);
}

fn told_file(host: &Host) -> PathBuf {
    host.home.path().join("told")
}

fn calls(host: &Host) -> Vec<String> {
    let told = fs::read_to_string(told_file(host)).unwrap_or_default();
    told.split_inclusive("end-of-call\n")
        .map(str::to_owned)
        .collect()
}

fn agent_at_work(host: &Host) -> Running {
    let agent = process(Some(3));
    let sessions = host.home.path().join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let file = file_for(ID, &agent, "busy").to_string();
    fs::write(sessions.join(format!("{}.json", agent.pid())), file).unwrap();
    agent
}

fn prompted(host: &Host, words: &str) {
    let project = host.home.path().join(".claude/projects/-w");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{ID}.jsonl"));
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(
        file,
        "{}",
        json!({"type": "user", "message": {"content": words}})
    )
    .unwrap();
}

fn seen(host: &Host) -> api::Host {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let folder = folder_in(host.runtime.path()).unwrap();
    runtime.block_on(async {
        let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
        let asked = WatchChangesRequest {
            after: None,
            waiter: ClientWaiter::Window.into(),
        };
        daemon
            .watch_changes(asked)
            .await
            .unwrap()
            .into_inner()
            .read_host()
            .unwrap()
            .into_host()
    })
}

fn topic(agents: &[api::Agent]) -> Option<&str> {
    topic_of(agents, ID)
}

fn topic_of<'a>(agents: &'a [api::Agent], id: &str) -> Option<&'a str> {
    agents
        .iter()
        .find(|agent| agent.session_id.as_deref() == Some(id))?
        .topic
        .as_deref()
}

#[test]
fn the_topics_a_window_has_named_hold_side_by_side() {
    side_by_side(
        const {
            Waits::of([
                (
                    "this daemon names the topic",
                    a_window_has_the_daemon_name_the_topic_on_each_new_prompt,
                ),
                (
                    "another machine names its agents' topics",
                    a_window_here_has_another_machine_name_its_agents_topics,
                ),
                (
                    "this daemon names an agy agent's topic",
                    a_window_has_the_daemon_name_an_agy_agent_s_topic_on_each_new_prompt,
                ),
                (
                    "this daemon names a pi agent's topic",
                    a_window_has_the_daemon_name_a_pi_agent_s_topic_on_each_new_prompt,
                ),
                (
                    "this daemon names the topic of a pi that names its session file",
                    a_window_has_the_daemon_name_the_topic_of_a_pi_that_names_its_session_file,
                ),
                (
                    "this daemon names a codex agent's topic",
                    a_window_has_the_daemon_name_a_codex_agent_s_topic_on_each_new_prompt,
                ),
            ])
        },
    );
}

fn a_window_has_the_daemon_name_the_topic_on_each_new_prompt(_: Slot) {
    let host = Host::new();
    claude_that_names_topics(&host);
    let _daemon = start(host.vars()).unwrap();
    let _agent = agent_at_work(&host);
    prompted(&host, "fold the sessions");

    lune_waits::through(SWEEPS, "a topic is named with no window to show it", || {
        topic(&host.host().agents).map(str::to_owned)
    });
    assert_eq!(calls(&host), Vec::<String>::new());

    eventually("the topic is named", || {
        (topic(&seen(&host).agents) == Some("Session folds")).then_some(())
    });
    let called = calls(&host);
    let [call] = called.as_slice() else {
        panic!("{called:?}");
    };
    let first_line = call.lines().next().unwrap_or_default();
    assert!(
        first_line.starts_with("cwd=") && first_line.ends_with("/lune/bare"),
        "{call}"
    );
    let flags = [
        "-p",
        "--model\nhaiku",
        "--tools\n",
        "--safe-mode",
        "--no-session-persistence",
    ];
    for flag in flags {
        assert!(call.contains(&format!("{flag}\n")), "{call}");
    }
    let (argv, stdin) = call.split_once("stdin:\n").unwrap();
    assert!(!argv.contains("fold the sessions"), "{call}");
    assert!(
        stdin.contains("The developer last asked it: fold the sessions"),
        "{call}"
    );

    prompted(&host, "please-fail on this one");
    eventually("the call on it is made", || {
        seen(&host);
        (calls(&host).len() == 2).then_some(())
    });
    eventually("the log says why it failed", || {
        let log = host.home.path().join(".local/state/lune/lune.log");
        let log = fs::read_to_string(log).unwrap_or_default();
        log.contains("the model named no topic: claude: Not logged in")
            .then_some(())
    });
    prompted(&host, "and now the tabs");
    eventually("the topic moves with the prompt", || {
        (topic(&seen(&host).agents) == Some("Tab order")).then_some(())
    });
    let called = calls(&host);
    assert_eq!(called.len(), 3, "{called:?}");
    assert!(
        called[1].contains("The topic the row goes by now: Session folds"),
        "{called:?}"
    );
    assert!(
        called[2].contains("The topic the row goes by now: Session folds"),
        "{called:?}"
    );

    assert_eq!(topic(&host.host().agents), Some("Tab order"));
}

fn a_window_here_has_another_machine_name_its_agents_topics(_: Slot) {
    let here = Host::new();
    let far = Host::new();
    claude_that_names_topics(&here);
    claude_that_names_topics(&far);
    FakeSsh::new(here.bin()).reaches("far", far.vars());
    FakeSsh::new(far.bin()).reaches("here", here.vars());
    hosts(&here, "far\n");
    hosts(&far, "here\n");
    let _here = start(here.vars()).unwrap();
    let _far = start(far.vars()).unwrap();
    let _agent = agent_at_work(&far);
    prompted(&far, "fold the sessions");

    let far_agents = |host: &api::Host| {
        let remote = host
            .remotes
            .iter()
            .find(|remote| remote.destination == "far");
        match remote.and_then(|remote| remote.reached.as_ref()) {
            Some(Reached::Host(far)) => far.agents.clone(),
            _ => Vec::new(),
        }
    };
    lune_waits::through(SWEEPS, "a topic is named with no window to show it", || {
        topic(&far_agents(&here.host())).map(str::to_owned)
    });
    assert_eq!(calls(&far), Vec::<String>::new());

    eventually("the topic comes through this daemon", || {
        (topic(&far_agents(&seen(&here))) == Some("Session folds")).then_some(())
    });
    assert_eq!(calls(&far).len(), 1);
    assert_eq!(
        calls(&here),
        Vec::<String>::new(),
        "each machine pays for its own"
    );

    let mut prompts = 0;
    eventually("two daemons stop keeping each other shown", || {
        here.host();
        far.host();
        let before = calls(&far).len();
        prompts += 1;
        prompted(&far, &format!("prompt {prompts}"));
        let called =
            lune_waits::seen_within(SWEEPS, || (calls(&far).len() != before).then_some(()));
        called.is_none().then_some(())
    });
}

fn agy_prompted(host: &Host, step: usize, words: &str) {
    let path = host
        .home
        .path()
        .join(".gemini/antigravity-cli/brain")
        .join(ID)
        .join(".system_generated/logs/transcript.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let record = json!({
        "step_index": step,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
    });
    writeln!(file, "{record}").unwrap();
}

fn a_window_has_the_daemon_name_an_agy_agent_s_topic_on_each_new_prompt(_: Slot) {
    let host = Host::new();
    agy_that_names_topics(&host);
    let agy_dir = host.home.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&agy_dir).unwrap();
    assert!(!host.home.path().join(".claude").exists());
    let _daemon = start(host.vars()).unwrap();

    let cmd = eventually("luned wires agy's title hook", || {
        let text = fs::read_to_string(agy_dir.join("settings.json")).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        value["title"]["command"].as_str().map(str::to_owned)
    });

    let mut agy = Agy::start(host.vars(), &cmd);
    let printed = agy.sends(&json!({
        "cwd": "/home/you/work",
        "conversation_id": ID,
        "conversation_title": "Initial agy title",
        "agent_state": "working"
    }));
    assert_eq!(printed, "");
    eventually("the agy agent appears", || {
        host.host().agents.into_iter().find(|agent| {
            agent.session_id.as_deref() == Some(ID) && agent.runs_in() == Harness::Antigravity
        })
    });
    agy_prompted(&host, 0, "fold the sessions");

    lune_waits::through(
        SWEEPS,
        "no topic is named with no window to show it",
        || topic(&host.host().agents).map(str::to_owned),
    );
    assert_eq!(calls(&host), Vec::<String>::new());

    eventually("the agy topic is named", || {
        (topic(&seen(&host).agents) == Some("Session folds")).then_some(())
    });
    let called = calls(&host);
    let [first] = called.as_slice() else {
        panic!("{called:?}");
    };
    assert!(
        first.contains("The topic the row goes by now: Initial agy title"),
        "{first}"
    );
    assert!(
        first.contains("The developer last asked it: fold the sessions"),
        "{first}"
    );

    agy_prompted(&host, 1, "and now the tabs");
    eventually("the agy topic moves with the next prompt", || {
        (topic(&seen(&host).agents) == Some("Tab order")).then_some(())
    });
    let called = calls(&host);
    assert_eq!(called.len(), 2, "{called:?}");
    assert!(
        called[1].contains("The topic the row goes by now: Session folds"),
        "{called:?}"
    );
    assert_eq!(topic(&host.host().agents), Some("Tab order"));
}

fn pi_session(agent_folder: &Path) -> PathBuf {
    agent_folder
        .join("sessions/--w--")
        .join(format!("2026-11-29T10-00-00-000Z_{ID}.jsonl"))
}

fn pi_prompted(path: &Path, step: usize, words: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let record = json!({
        "type": "message",
        "id": format!("{step:08x}"),
        "parentId": null,
        "timestamp": "2026-11-29T10:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "text", "text": words}]}
    });
    writeln!(file, "{record}").unwrap();
}

fn a_window_has_the_daemon_name_a_pi_agent_s_topic_on_each_new_prompt(_: Slot) {
    pi_topic_is_named_on_each_new_prompt(".pi/agent", false);
}

fn a_window_has_the_daemon_name_the_topic_of_a_pi_that_names_its_session_file(_: Slot) {
    pi_topic_is_named_on_each_new_prompt(".local/share/numes/apps/pi", true);
}

fn pi_topic_is_named_on_each_new_prompt(agent_folder: &str, names_its_file: bool) {
    let host = Host::new();
    let session = pi_session(&host.home.path().join(agent_folder));
    pi_that_names_topics(&host);
    let pi_dir = host.home.path().join(".pi/agent");
    fs::create_dir_all(&pi_dir).unwrap();
    assert!(!host.home.path().join(".claude").exists());
    let _daemon = start(host.vars()).unwrap();
    let extension = pi_dir.join("extensions/lune.ts");
    eventually("luned puts its extension where pi finds it", || {
        extension.is_file().then_some(())
    });

    let mut pi = Pi::start_from(host.vars(), &extension, "tui");
    pi.says(&json!({ "load": ID }));
    if names_its_file {
        pi.says(&json!({ "sessionFile": session }));
    }
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    eventually("the pi agent appears at its prompt", || {
        host.host().agents.into_iter().find(|agent| {
            agent.session_id.as_deref() == Some(ID)
                && agent.runs_in() == Harness::Pi
                && agent.at_a_prompt()
        })
    });
    pi_prompted(&session, 0, "fold the sessions");
    pi.says(&json!({ "type": "agent_start" }));

    lune_waits::through(
        SWEEPS,
        "no topic is named with no window to show it",
        || topic(&host.host().agents).map(str::to_owned),
    );
    assert_eq!(calls(&host), Vec::<String>::new());

    eventually("the pi topic is named", || {
        (topic(&seen(&host).agents) == Some("Session folds")).then_some(())
    });
    let called = calls(&host);
    let [first] = called.as_slice() else {
        panic!("{called:?}");
    };
    assert!(
        first.contains("The developer last asked it: fold the sessions"),
        "{first}"
    );

    pi_prompted(&session, 1, "and now the tabs");
    pi.says(&json!({ "type": "agent_start" }));
    eventually("the pi topic moves with the next prompt", || {
        (topic(&seen(&host).agents) == Some("Tab order")).then_some(())
    });
    let called = calls(&host);
    assert_eq!(called.len(), 2, "{called:?}");
    assert!(
        called[1].contains("The topic the row goes by now: Session folds"),
        "{called:?}"
    );
}

fn codex_prompted(path: &Path, words: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let record = json!({
        "timestamp": "2026-11-28T20:38:05.000Z",
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": words}],
        },
    });
    writeln!(file, "{record}").unwrap();
}

fn a_window_has_the_daemon_name_a_codex_agent_s_topic_on_each_new_prompt(_: Slot) {
    let mut owned = Owned::new();
    codex_that_names_topics(&owned.host);
    owned.spawn_mux(|_| {});

    let codex = owned.host.home.path().join(".codex");
    let locks = codex.join("thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let lock = locks.join(format!("{CODEX_ID}.lock"));
    let rollout = codex
        .join("sessions/2026/11/28")
        .join(format!("rollout-2026-11-28T20-38-04-{CODEX_ID}.jsonl"));

    let dir = tempfile::tempdir().unwrap();
    let done = dir.path().join("done");
    let script_path = dir.path().join("codex.sh");
    let body = format!(
        "exec 9>'{}'\nprintf '\\033]7501;state=working:app=codex\\033\\\\'\nwhile [ ! -f '{}' ]; do sleep 0.02; done\n",
        lock.display(),
        done.display(),
    );
    script(&script_path, &body);
    owned.new_terminal_running(b"codex", vec![script_path.to_str().unwrap().to_owned()]);

    eventually("the codex agent appears with its thread id", || {
        owned.host.host().agents.into_iter().find(|agent| {
            agent.session_id.as_deref() == Some(CODEX_ID)
                && agent.runs_in() == Harness::Codex
                && agent.at_a_prompt()
        })
    });
    codex_prompted(&rollout, "fold the sessions");

    lune_waits::through(
        SWEEPS,
        "no topic is named with no window to show it",
        || topic_of(&owned.host.host().agents, CODEX_ID).map(str::to_owned),
    );
    assert_eq!(calls(&owned.host), Vec::<String>::new());

    eventually("the codex topic is named", || {
        (topic_of(&seen(&owned.host).agents, CODEX_ID) == Some("Session folds")).then_some(())
    });
    let called = calls(&owned.host);
    let [first] = called.as_slice() else {
        panic!("{called:?}");
    };
    assert!(
        first.contains("The developer last asked it: fold the sessions"),
        "{first}"
    );

    codex_prompted(&rollout, "and now the tabs");
    eventually("the codex topic moves with the next prompt", || {
        (topic_of(&seen(&owned.host).agents, CODEX_ID) == Some("Tab order")).then_some(())
    });
    let called = calls(&owned.host);
    assert_eq!(called.len(), 2, "{called:?}");
    assert!(
        called[1].contains("The topic the row goes by now: Session folds"),
        "{called:?}"
    );
    fs::write(done, "").unwrap();
}

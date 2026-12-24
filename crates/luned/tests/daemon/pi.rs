use std::fs::{self, FileTimes, Permissions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Stdio};
use std::time::SystemTime;

use lune_protocol::agent_status::AgentStatus;
use lune_protocol::program_status::{MESSAGE_BYTES_MAX, Message};
use lune_waits::eventually;
use luned::api::agent::ReportedStatus;
use luned::api::{
    Agent, Harness, Name, Status, TranscriptEndsRequest, TranscriptEndsResponse, UnreadFile,
};
use luned::program;
use serde_json::{Value, json};

use crate::agents::{Host, MADE_NANOS, hidden, process, terminal};
use crate::host::{Daemon, LUNE, LUNED, PATIENT, Running, Vars, folder_in, start, start_as};

const PI: &str = r#"
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const [, extension, mode] = process.argv;
const url = pathToFileURL(extension).href;
let handlers, loads = 0, session = "first", thinking = undefined, name = undefined;
async function load() {
  handlers = new Map();
  const { default: factory } = await import(`${url}?${loads++}`);
  factory({
    on: (name, handler) => handlers.set(name, handler),
    getThinkingLevel: () => thinking,
  });
}
await load();
const ctx = {
  cwd: "/home/you/work",
  ...(mode ? { mode } : {}),
  sessionManager: { getSessionId: () => session, getSessionName: () => name },
};
for await (const line of createInterface({ input: process.stdin })) {
  const event = JSON.parse(line);
  if (event.load) {
    session = event.load;
    await load();
  } else if (typeof event.idle === "boolean") {
    ctx.isIdle = () => event.idle;
  } else if ("setModel" in event) {
    ctx.model = event.setModel;
  } else if ("setName" in event) {
    name = event.setName ?? undefined;
  } else if ("setThinking" in event) {
    thinking = event.setThinking;
  } else if ("setContext" in event) {
    ctx.getContextUsage = () => event.setContext;
  } else if ("sessionFile" in event) {
    ctx.sessionManager.getSessionFile = () => event.sessionFile;
  } else {
    await handlers.get(event.type)?.(event, ctx);
  }
  console.log("told");
}
"#;

fn extension(host: &Host) -> PathBuf {
    host.pi_folder().join("extensions/lune.ts")
}

fn with_pi() -> (Host, Daemon) {
    let host = Host::new();
    fs::create_dir_all(host.pi_folder()).unwrap();
    let daemon = start(host.vars()).unwrap();
    eventually("the extension is there", || {
        extension(&host).is_file().then_some(())
    });
    (host, daemon)
}

pub(crate) struct Pi {
    process: Running,
    events: ChildStdin,
    told: BufReader<ChildStdout>,
}

impl Pi {
    fn start(host: &Host, mode: &str) -> Self {
        Self::start_with(host, host.vars(), mode)
    }

    fn start_with(host: &Host, vars: Vars<'_>, mode: &str) -> Self {
        Self::start_from(vars, &extension(host), mode)
    }

    pub(crate) fn start_from(vars: Vars<'_>, extension: &Path, mode: &str) -> Self {
        let mut command = vars.command("node");
        command
            .args(["--input-type=module", "--eval", PI])
            .arg(extension)
            .arg(mode)
            .env("LUNE_MUX_TERMINAL", "3")
            .env("LUNE_MUX_TERMINAL_MADE", MADE_NANOS.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut process = Running::spawn(&mut command);
        let (events, told) = process.piped();
        Pi {
            process,
            events,
            told: BufReader::new(told),
        }
    }

    pub(crate) fn says(&mut self, event: &Value) {
        writeln!(self.events, "{event}").unwrap();
        let mut told = String::new();
        self.told.read_line(&mut told).unwrap();
        assert_eq!(told, "told\n", "the stand-in for pi ended");
    }

    fn event(&mut self, name: &str) {
        self.says(&json!({ "type": name }));
    }
}

fn matches_status(agent: &Agent, status: Status) -> bool {
    assert_ne!(status, Status::Unspecified);
    matches!(
        (&agent.reported_status, status),
        (Some(ReportedStatus::Working(())), Status::Busy)
            | (Some(ReportedStatus::Idle(())), Status::Idle)
            | (Some(ReportedStatus::Stopped(())), Status::Stopped)
            | (Some(ReportedStatus::Done(_)), Status::Done)
            | (Some(ReportedStatus::Blocked(_)), Status::Waiting)
            | (Some(ReportedStatus::Error(_)), Status::Error)
            | (Some(ReportedStatus::Shell(())), Status::Shell)
    )
}

fn as_status(host: &Host, pid: u32, status: Status) -> Agent {
    let agent = eventually(&format!("the agent is {status:?}"), || {
        let mut agents = host.agents().into_iter();
        agents.find(|agent| agent.pid == pid && matches_status(agent, status))
    });
    assert_eq!(agent.status, None);
    assert_eq!(agent.waiting_for, None);
    agent
}

fn named(host: &Host, pid: u32, name: Option<&str>) -> Agent {
    eventually(&format!("the agent is named {name:?}"), || {
        let mut agents = host.agents().into_iter();
        agents.find(|agent| agent.pid == pid && agent.name.as_ref().and_then(Name::given) == name)
    })
}

fn since_in(path: &Path) -> u64 {
    let said: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    said["statusSince"].as_u64().unwrap()
}

fn file_of(host: &Host, pid: u32) -> PathBuf {
    host.runtime().join(format!("lune/pi/{pid}.json"))
}

fn says(id: &str) -> Value {
    json!({ "sessionId": id, "cwd": "/w", "status": "idle", "statusSince": 1_000 })
}

fn backdate(path: &Path) {
    let times = FileTimes::new().set_modified(SystemTime::UNIX_EPOCH);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(times)
        .unwrap();
}

fn status_in(path: &Path) -> String {
    let said: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    said["status"].as_str().unwrap().to_owned()
}

#[test]
fn the_extension_goes_where_pi_finds_it_once_pi_has_run() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    assert!(!host.pi_folder().exists());

    fs::create_dir_all(extension(&host).parent().unwrap()).unwrap();
    let older = "// an older lune's";
    fs::write(extension(&host), older).unwrap();
    eventually("the extension is written over", || {
        (fs::read_to_string(extension(&host)).unwrap() != older).then_some(())
    });
    let there: Vec<_> = fs::read_dir(extension(&host).parent().unwrap())
        .unwrap()
        .collect();
    assert_eq!(there.len(), 1, "it leaves only itself: {there:?}");
}

#[test]
fn a_pi_in_a_shell_that_moved_tmpdir_is_listed() {
    let host = Host::new();
    fs::create_dir_all(host.pi_folder()).unwrap();
    let _daemon = start(host.vars()).unwrap();
    eventually("the extension is there", || {
        extension(&host).is_file().then_some(())
    });

    let moved = tempfile::tempdir().unwrap();
    let shell = Vars {
        runtime: None,
        temp: Some(moved.path()),
        ..host.vars()
    };
    let mut pi = Pi::start_with(&host, shell, "tui");
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    as_status(&host, pi.process.pid(), Status::Stopped);
    assert!(!moved.path().join("lune").exists());
}

#[test]
fn a_folder_s_spelling_is_no_code_in_the_extension() {
    let host = Host::new();
    fs::create_dir_all(host.pi_folder()).unwrap();
    let root = host.runtime().join(r#"a"b\c"#);
    fs::create_dir(&root).unwrap();
    let _daemon = start(Vars {
        runtime: Some(&root),
        ..host.vars()
    })
    .unwrap();
    eventually("the extension is there", || {
        extension(&host).is_file().then_some(())
    });

    let mut pi = Pi::start(&host, "tui");
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    assert!(
        root.join(format!("lune/pi/{}.json", pi.process.pid()))
            .is_file()
    );
}

#[test]
fn a_daemon_takes_the_extension_back_from_one_that_took_it_and_went() {
    let (host, _daemon) = with_pi();
    let its_own = fs::read_to_string(extension(&host)).unwrap();
    let (elsewhere, its_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (runtime, home) = (Some(elsewhere.path()), Some(its_home.path()));
    let mut other = Vars {
        runtime,
        home,
        ..host.vars()
    }
    .command(&LUNED);
    other.env("PI_CODING_AGENT_DIR", host.pi_folder());
    let other = start_as(other).unwrap();
    eventually("the other daemon has the extension", || {
        (fs::read_to_string(extension(&host)).unwrap() != its_own).then_some(())
    });
    drop(other);

    eventually("the daemon has it back", || {
        (fs::read_to_string(extension(&host)).unwrap() == its_own).then_some(())
    });
    let mut pi = Pi::start(&host, "tui");
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    as_status(&host, pi.process.pid(), Status::Stopped);
}

#[test]
fn a_pi_agent_is_listed_by_what_its_extension_hears() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();

    let before = SystemTime::now();
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    let stopped = as_status(&host, pid, Status::Stopped);
    assert!(!stopped.is_finished_turn());
    assert_eq!(stopped.runs_in(), Harness::Pi);
    assert_eq!(
        (stopped.session_id.as_deref(), stopped.cwd.as_str()),
        (Some("first"), "/home/you/work")
    );
    assert_eq!(stopped.entrypoint.as_deref(), Some("tui"));
    assert!(stopped.at_a_prompt());
    assert_eq!(stopped.terminal, Some(terminal(3)));
    let since: SystemTime = stopped.status_since.unwrap().try_into().unwrap();
    let millis = |at: SystemTime| {
        at.duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    assert!(
        millis(before) <= millis(since),
        "dated {since:?}, after {before:?}"
    );
    assert!(stopped.started_at.is_some());

    pi.event("agent_start");
    let busy = as_status(&host, pid, Status::Busy);
    assert_ne!(busy.status_since, stopped.status_since);
    pi.event("ui_prompt_start");
    as_status(&host, pid, Status::Waiting);
    pi.event("ui_prompt_end");
    as_status(&host, pid, Status::Busy);
    pi.event("agent_settled");
    let done = as_status(&host, pid, Status::Done);
    assert!(done.is_finished_turn());
}

#[test]
fn a_pi_agent_shows_the_name_its_session_has() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();
    let file = file_of(&host, pid);

    pi.says(&json!({ "setName": "  refactor auth  " }));
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    named(&host, pid, Some("refactor auth"));
    let since = since_in(&file);

    pi.says(&json!({ "setName": "review" }));
    pi.says(&json!({ "type": "session_info_changed", "name": "review" }));
    let renamed = named(&host, pid, Some("review"));
    assert_eq!(renamed.reported_status, Some(ReportedStatus::Stopped(())));
    assert_eq!(renamed.status, None);
    assert_eq!(renamed.waiting_for, None);
    assert_eq!(since_in(&file), since, "a new name is no new status");

    let written = fs::metadata(&file).unwrap().ino();
    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    named(&host, pid, Some("review"));
    assert_eq!(
        fs::metadata(&file).unwrap().ino(),
        written,
        "a reload reads the name back and writes nothing"
    );

    pi.says(&json!({ "setName": "x".repeat(1025) }));
    pi.says(&json!({ "type": "session_info_changed" }));
    named(&host, pid, None);

    pi.says(&json!({ "setName": "back" }));
    pi.says(&json!({ "type": "session_info_changed", "name": "back" }));
    named(&host, pid, Some("back"));
    pi.says(&json!({ "setName": null }));
    pi.says(&json!({ "type": "session_info_changed" }));
    named(&host, pid, None);
    let said: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(said.get("name"), None, "a cleared name leaves the file");
}

#[test]
fn a_prompt_restores_the_state_from_before_it() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();
    let file = file_of(&host, pid);

    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    as_status(&host, pid, Status::Stopped);

    pi.event("ui_prompt_start");
    as_status(&host, pid, Status::Waiting);
    pi.event("ui_prompt_end");
    as_status(&host, pid, Status::Stopped);
    assert_eq!(status_in(&file), "stopped");

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.event("agent_settled");
    as_status(&host, pid, Status::Done);

    pi.event("ui_prompt_start");
    as_status(&host, pid, Status::Waiting);
    pi.event("ui_prompt_end");
    as_status(&host, pid, Status::Done);
    assert_eq!(status_in(&file), "done");

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "error", "errorMessage": "boom\ndetail" }
    }));
    pi.event("agent_settled");
    let failed = as_status(&host, pid, Status::Error);
    assert_eq!(
        AgentStatus::of_api(&failed),
        AgentStatus::Error {
            message: Message::parse("message", "boom").ok()
        }
    );

    pi.event("ui_prompt_start");
    as_status(&host, pid, Status::Waiting);
    pi.event("ui_prompt_end");
    let restored = as_status(&host, pid, Status::Error);
    assert_eq!(
        AgentStatus::of_api(&restored),
        AgentStatus::Error {
            message: Message::parse("message", "boom").ok()
        }
    );

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.event("ui_prompt_start");
    as_status(&host, pid, Status::Waiting);
    pi.event("agent_settled");
    assert_eq!(status_in(&file), "waiting");
    pi.event("ui_prompt_end");
    as_status(&host, pid, Status::Done);
    assert_eq!(status_in(&file), "done");
}

#[test]
fn a_pi_turn_reports_error_on_error_stop_reason_and_stopped_when_aborted() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();
    let file = file_of(&host, pid);

    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    as_status(&host, pid, Status::Stopped);

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.says(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "error",
            "errorMessage": "\nrate limited\nretry after 5s"
        }
    }));
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "toolResult", "content": "ignored" }
    }));
    assert_eq!(status_in(&file), "busy");
    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    let failed = as_status(&host, pid, Status::Error);
    assert!(!failed.is_finished_turn());
    assert_eq!(
        AgentStatus::of_api(&failed),
        AgentStatus::Error {
            message: Message::parse("message", "rate limited").ok()
        }
    );

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "error", "errorMessage": "transient" }
    }));
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "stop" }
    }));
    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    let retried = as_status(&host, pid, Status::Done);
    assert!(retried.is_finished_turn());

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "error", "errorMessage": "cancelled" }
    }));
    pi.says(&json!({ "type": "agent_settled", "aborted": true }));
    let aborted = as_status(&host, pid, Status::Stopped);
    assert!(!aborted.is_finished_turn());
    assert_eq!(status_in(&file), "stopped");

    pi.event("agent_settled");
    assert_eq!(status_in(&file), "stopped");

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "aborted" }
    }));
    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    let stopped = as_status(&host, pid, Status::Stopped);
    assert!(!stopped.is_finished_turn());
    assert_eq!(status_in(&file), "stopped");

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    let prefix = "a".repeat(MESSAGE_BYTES_MAX - 1);
    let boundary_error = format!("{prefix}🔥{}", "x".repeat(MESSAGE_BYTES_MAX * 8));
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "error", "errorMessage": boundary_error }
    }));
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant" }
    }));
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "   " }
    }));
    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    let capped = as_status(&host, pid, Status::Error);
    assert_eq!(
        AgentStatus::of_api(&capped),
        AgentStatus::Error {
            message: Message::parse("message", &prefix).ok()
        }
    );

    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    pi.says(&json!({ "type": "agent_settled", "aborted": true }));
    assert_eq!(status_in(&file), "error");
    assert_eq!(
        AgentStatus::of_api(&as_status(&host, pid, Status::Error)),
        AgentStatus::Error {
            message: Message::parse("message", &prefix).ok()
        }
    );

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "error", "errorMessage": "\u{200b}\u{202e}" }
    }));
    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    let invisible = as_status(&host, pid, Status::Error);
    assert_eq!(
        AgentStatus::of_api(&invisible),
        AgentStatus::Error { message: None }
    );
    let written: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(written.get("statusMessage").is_none(), "{written}");

    pi.event("agent_start");
    as_status(&host, pid, Status::Busy);
    let full = "b".repeat(MESSAGE_BYTES_MAX);
    pi.says(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "error",
            "errorMessage": format!("\u{200b}\n\u{200b}   {full}\nmore")
        }
    }));
    pi.says(&json!({ "type": "agent_settled", "aborted": false }));
    let leading_invisible = as_status(&host, pid, Status::Error);
    assert_eq!(
        AgentStatus::of_api(&leading_invisible),
        AgentStatus::Error {
            message: Message::parse("message", &full).ok()
        }
    );
}

#[test]
fn a_pi_agent_goes_on_through_a_new_session_and_goes_as_it_quits() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();
    let file = file_of(&host, pid);

    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    let first = as_status(&host, pid, Status::Stopped);
    assert_eq!(first.session_id.as_deref(), Some("first"));

    let said = fs::read(&file).unwrap();
    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    assert_eq!(
        fs::read(&file).unwrap(),
        said,
        "it goes on as the extension loads"
    );
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(fs::read(&file).unwrap(), said, "the reload said nothing");

    pi.says(&json!({ "type": "session_shutdown", "reason": "new" }));
    assert_eq!(
        fs::read(&file).unwrap(),
        said,
        "it goes on as the next session loads"
    );
    pi.says(&json!({ "load": "second" }));
    pi.says(&json!({ "type": "session_start", "reason": "new" }));
    eventually("the agent is on its new session", || {
        let agents = host.agents();
        let on_second =
            matches!(agents.as_slice(), [agent] if agent.session_id.as_deref() == Some("second"));
        on_second.then_some(())
    });

    pi.says(&json!({ "type": "session_shutdown", "reason": "quit" }));
    assert!(!file.exists());
    eventually("the agent has gone", || {
        host.agents().is_empty().then_some(())
    });
    pi.event("agent_settled");
    assert!(!file.exists(), "a late event brings no file back");
}

#[test]
fn a_pi_agent_that_is_killed_leaves_the_list_as_it_ends() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    as_status(&host, pid, Status::Stopped);

    pi.process.kill();
    eventually("the agent has gone", || {
        host.agents().is_empty().then_some(())
    });
    assert!(file_of(&host, pid).exists(), "it left its file");
}

#[test]
fn a_pi_at_no_prompt_says_how_it_runs() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "print");
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    let agent = as_status(&host, pi.process.pid(), Status::Stopped);
    assert_eq!(agent.entrypoint.as_deref(), Some("print"));

    let mut modeless = Pi::start(&host, "");
    modeless.says(&json!({ "type": "session_start", "reason": "startup" }));
    let agent = as_status(&host, modeless.process.pid(), Status::Stopped);
    assert_eq!(agent.entrypoint, None);
    modeless.event("agent_start");
    as_status(&host, modeless.process.pid(), Status::Busy);
    modeless.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    modeless.says(&json!({ "load": "first" }));
    modeless.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file_of(&host, modeless.process.pid())), "busy");
}

#[test]
fn a_file_stands_only_for_the_process_that_wrote_it() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    let folder = host.runtime().join("lune/pi");
    let file = |pid: u32| folder.join(format!("{pid}.json"));

    let killed = process(None);
    let killed_pid = killed.pid();
    drop(killed);
    fs::write(file(killed_pid), says("killed").to_string()).unwrap();

    let reused = process(None);
    fs::write(file(reused.pid()), says("reused").to_string()).unwrap();
    backdate(&file(reused.pid()));

    let reused_malformed = process(None);
    fs::write(file(reused_malformed.pid()), "{").unwrap();
    backdate(&file(reused_malformed.pid()));

    let reused_unopenable = process(None);
    fs::write(
        file(reused_unopenable.pid()),
        says("unopenable").to_string(),
    )
    .unwrap();
    backdate(&file(reused_unopenable.pid()));
    fs::set_permissions(file(reused_unopenable.pid()), Permissions::from_mode(0o000)).unwrap();

    let contained = process(None);
    let mut of_another = says("contained");
    of_another["procStart"] = json!("1");
    fs::write(file(contained.pid()), of_another.to_string()).unwrap();

    let unread = [
        json!({ "cwd": "/w", "status": "idle", "statusSince": 1_000 }),
        json!({ "sessionId": "   ", "cwd": "/w", "status": "stopped", "statusSince": 1_000 }),
        json!({ "sessionId": "no status", "cwd": "/w", "statusSince": 1_000 }),
        json!({ "sessionId": "blank status", "cwd": "/w", "status": "   ", "statusSince": 1_000 }),
        json!({ "sessionId": "unknown status", "cwd": "/w", "status": "banana", "statusSince": 1_000 }),
        json!({ "sessionId": "empty start", "cwd": "/w", "status": "stopped", "statusSince": 1_000, "procStart": "" }),
        json!({ "sessionId": "blank start", "cwd": "/w", "status": "stopped", "statusSince": 1_000, "procStart": "   " }),
        json!({
            "sessionId": "mismatch",
            "cwd": "/w",
            "status": "done",
            "statusSince": 1_000,
            "phase": { "kind": "running", "outcome": { "status": "done" } },
            "promptOpen": true
        }),
        json!({ "sessionId": "no date", "cwd": "/w", "status": "idle" }),
        json!({ "sessionId": "relative", "cwd": "w", "status": "idle", "statusSince": 1_000 }),
    ];
    let _unread: Vec<Running> = unread
        .iter()
        .map(|said| {
            let running = process(None);
            fs::write(file(running.pid()), said.to_string()).unwrap();
            running
        })
        .collect();

    let copied = process(None);
    let copy = folder.join(format!("{}-copy.json", copied.pid()));
    fs::write(copy, says("copied").to_string()).unwrap();

    let running = process(None);
    fs::write(file(running.pid()), says("running").to_string()).unwrap();
    let found = eventually("the agent is listed", || {
        let list = host.list();
        list.agents
            .iter()
            .any(|agent| agent.session_id.as_deref() == Some("running"))
            .then_some(list)
    });
    let ids: Vec<Option<&str>> = found
        .agents
        .iter()
        .map(|agent| agent.session_id.as_deref())
        .collect();
    assert_eq!(ids, [Some("running")]);
    assert_eq!(found.unread, 10);
    assert!(
        found
            .unread_files
            .iter()
            .all(|file| file.runs_in() == Harness::Pi),
        "{:?}",
        found.unread_files
    );
}

#[test]
fn a_file_that_does_not_read_is_counted_as_pi_s_while_its_process_runs() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    let (inside, outside) = (process(Some(3)), process(None));
    for running in [&inside, &outside] {
        fs::write(file_of(&host, running.pid()), "{").unwrap();
    }
    let listed = eventually("both files are unread", || {
        let listed = host.list();
        (listed.unread == 2).then_some(listed)
    });
    let in_it = UnreadFile {
        pid: inside.pid(),
        terminal: Some(terminal(3)),
        harness: Some(Harness::Pi.into()),
    };
    let elsewhere = UnreadFile {
        pid: outside.pid(),
        terminal: None,
        harness: Some(Harness::Pi.into()),
    };
    let mut files = vec![in_it, elsewhere];
    files.sort_by_key(|file| file.pid);
    assert_eq!(listed.unread_files, files);
    assert!(listed.agents.is_empty(), "{:?}", listed.agents);

    let output = program::output(host.vars().command(&LUNE).arg("agents")).unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(
        said.contains("luned cannot read 2 of pi's status files, and its log says which"),
        "{said}"
    );

    drop(inside);
    eventually("the file of the process that ended is not counted", || {
        let listed = host.list();
        (listed.unread == 1).then_some(())
    });
}

#[test]
fn a_file_no_process_of_its_pid_wrote_says_nothing_of_that_process_s_terminal() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    let hidden = hidden();
    let pid = hidden.pid;
    let file = host.runtime().join(format!("lune/pi/{pid}.json"));
    let mut of_another = says("of another");
    of_another["procStart"] = json!("1");
    fs::write(&file, of_another.to_string()).unwrap();

    let unwritten = format!("{}: no process of its pid wrote it", file.display());
    let log = eventually("its file is found", || {
        let log = host.logged();
        log.contains(&unwritten).then_some(log)
    });
    assert!(
        !log.contains(&format!("agent {pid} shows in no view")),
        "{log}"
    );
}

#[test]
fn a_file_that_names_its_process_s_start_stands_however_old_it_looks() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    backdate(&file_of(&host, pid));

    let running = process(None);
    fs::write(file_of(&host, running.pid()), says("running").to_string()).unwrap();
    let agents = eventually("the other agent is listed", || {
        let agents = host.agents();
        agents
            .iter()
            .any(|agent| agent.session_id.as_deref() == Some("running"))
            .then_some(agents)
    });
    assert_eq!(
        agents.iter().any(|agent| agent.pid == pid),
        cfg!(target_os = "linux")
    );
}

#[test]
fn a_status_that_could_not_be_written_is_written_when_it_next_comes() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    let file = file_of(&host, pi.process.pid());
    let folder = file.parent().unwrap();

    fs::set_permissions(folder, Permissions::from_mode(0o500)).unwrap();
    pi.event("agent_start");
    fs::set_permissions(folder, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(status_in(&file), "stopped");

    pi.event("agent_start");
    assert_eq!(status_in(&file), "busy");
}

#[test]
fn a_turn_goes_on_through_a_reload() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "rpc");
    let pid = pi.process.pid();
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    pi.event("agent_start");

    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    let file = file_of(&host, pid);
    assert_eq!(status_in(&file), "busy");

    pi.event("ui_prompt_start");
    assert_eq!(status_in(&file), "waiting");

    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file), "waiting");

    pi.event("ui_prompt_end");
    assert_eq!(status_in(&file), "busy");
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "error", "errorMessage": "rate limited" }
    }));
    assert_eq!(status_in(&file), "busy");

    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file), "busy");

    pi.event("agent_settled");
    assert_eq!(status_in(&file), "error");

    pi.event("ui_prompt_start");
    assert_eq!(status_in(&file), "waiting");
    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file), "waiting");

    pi.event("ui_prompt_end");
    let restored = as_status(&host, pid, Status::Error);
    assert_eq!(
        AgentStatus::of_api(&restored),
        AgentStatus::Error {
            message: Message::parse("message", "rate limited").ok()
        }
    );

    pi.event("agent_start");
    pi.event("agent_settled");
    assert_eq!(status_in(&file), "done");
    pi.event("ui_prompt_start");
    assert_eq!(status_in(&file), "waiting");
    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    pi.event("ui_prompt_end");
    assert_eq!(status_in(&file), "done");

    let mut legacy: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("phase");
    legacy.as_object_mut().unwrap().remove("promptOpen");
    legacy["statusSince"] = json!(1_234_567_u64);
    fs::write(&file, legacy.to_string()).unwrap();
    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    let rewritten: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(rewritten["status"], json!("done"));
    assert_eq!(rewritten["statusSince"], json!(1_234_567_u64));
    assert!(rewritten.get("phase").is_some());
    assert_eq!(rewritten["promptOpen"], json!(false));

    let mut stale: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    stale["sessionId"] = json!("stale");
    fs::write(&file, stale.to_string()).unwrap();
    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file), "stopped");
    let refreshed = as_status(&host, pid, Status::Stopped);
    assert_eq!(refreshed.session_id.as_deref(), Some("first"));
}

#[test]
fn a_pi_agent_reports_model_effort_context_and_session_cost_telemetry() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();

    pi.says(&json!({ "setModel": { "id": "claude-opus-4-7", "name": "Opus 4.7", "contextWindow": 1_000_000 } }));
    pi.says(&json!({ "setThinking": "high" }));
    pi.says(
        &json!({ "setContext": { "tokens": 19_000, "contextWindow": 1_000_000, "percent": 1.9 } }),
    );
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    pi.event("agent_start");
    pi.says(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "stop",
            "usage": { "cost": { "total": 0.26 } }
        }
    }));
    pi.event("turn_end");
    pi.event("agent_settled");

    let agent = eventually("pi telemetry arrives", || {
        host.agents().into_iter().find(|agent| {
            agent.pid == pid
                && agent.parsed_telemetry().and_then(|telemetry| {
                    telemetry
                        .usage()
                        .and_then(lune_protocol::telemetry::AgentUsage::session_cost_micro_usd)
                }) == Some(260_000)
        })
    });
    let telemetry = agent.parsed_telemetry().unwrap();
    assert_eq!(
        telemetry
            .model()
            .map(lune_protocol::telemetry::TelemetryText::as_str),
        Some("Opus 4.7")
    );
    assert_eq!(
        telemetry
            .effort()
            .map(lune_protocol::telemetry::TelemetryText::as_str),
        Some("high")
    );
    let context = telemetry.context().unwrap();
    assert_eq!(context.used_permille.get(), 19);
    assert_eq!(context.used_tokens, Some(19_000));
    assert_eq!(
        telemetry.usage().unwrap().session_cost_micro_usd(),
        Some(260_000)
    );
}

#[test]
fn reload_preserves_running_state_across_early_telemetry_events_and_syncs_telemetry() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    let pid = pi.process.pid();

    pi.says(&json!({ "setModel": { "id": "claude-opus-4-7", "name": "Opus 4.7", "contextWindow": 1_000_000 } }));
    pi.says(&json!({ "setThinking": "high" }));
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    pi.event("agent_start");
    let file = file_of(&host, pid);
    assert_eq!(status_in(&file), "busy");

    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "setModel": { "id": "claude-sonnet-4-6", "name": "Sonnet 4.6", "contextWindow": 200_000 } }));
    pi.says(&json!({ "type": "model_select" }));
    pi.says(&json!({ "type": "thinking_level_select" }));
    pi.says(&json!({ "type": "turn_end" }));
    pi.says(&json!({ "type": "session_compact" }));
    pi.says(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "stopReason": "stop", "usage": { "cost": { "total": 0.1 } } }
    }));
    assert_eq!(status_in(&file), "busy");

    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file), "busy");
    let updated: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(updated["telemetry"]["model"], json!("Sonnet 4.6"));

    pi.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    pi.says(&json!({ "load": "first" }));
    pi.says(&json!({ "setModel": null }));
    pi.says(&json!({ "setThinking": null }));
    pi.says(&json!({ "setContext": null }));
    pi.says(&json!({ "type": "session_start", "reason": "reload" }));
    assert_eq!(status_in(&file), "busy");
    let cleared: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(cleared.get("telemetry").is_none(), "{cleared}");
}

fn transcript_ends(host: &Host, ids: &[&str]) -> TranscriptEndsResponse {
    let folder = folder_in(host.runtime()).unwrap();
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

fn session_said(path: &Path, words: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = json!({
        "type": "message",
        "id": "00000000",
        "parentId": null,
        "timestamp": "2026-11-29T10:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "text", "text": words}]}
    });
    fs::write(path, format!("{record}\n")).unwrap();
}

#[test]
fn the_transcript_of_a_pi_with_its_own_agent_folder_is_read_from_the_file_it_names() {
    let (host, _daemon) = with_pi();
    let (away_id, home_id) = (
        "01a2215a-a12d-70e9-af3a-ec1a4e09cb88",
        "01a2215a-a12d-70e9-af3a-ec1a4e09cb89",
    );
    let elsewhere = tempfile::tempdir().unwrap();
    let numes = elsewhere.path().join("numes/apps/pi/sessions/--w--");
    let away_session = numes.join(format!("2026-11-29T10-00-00-000Z_{away_id}.jsonl"));
    let home_session = host
        .pi_folder()
        .join("sessions/--w--")
        .join(format!("2026-11-29T10-00-00-000Z_{home_id}.jsonl"));
    session_said(&away_session, "read me from afar");
    session_said(&home_session, "read me from home");

    let mut away = Pi::start(&host, "tui");
    away.says(&json!({ "load": away_id }));
    away.says(&json!({ "sessionFile": away_session }));
    away.says(&json!({ "type": "session_start", "reason": "startup" }));
    let mut home = Pi::start(&host, "tui");
    home.says(&json!({ "load": home_id }));
    home.says(&json!({ "type": "session_start", "reason": "startup" }));
    let said = |pi: &Pi| -> Value {
        serde_json::from_slice(&fs::read(file_of(&host, pi.process.pid())).unwrap()).unwrap()
    };
    assert_eq!(said(&away)["sessionFile"], json!(away_session));
    assert_eq!(said(&home).get("sessionFile"), None);
    as_status(&host, away.process.pid(), Status::Stopped);
    as_status(&host, home.process.pid(), Status::Stopped);

    let read = eventually("both transcripts are read", || {
        let read = transcript_ends(&host, &[away_id, home_id]);
        (read.typed_ends.len() == 2).then_some(read)
    });
    assert_eq!(read.unread, std::collections::HashMap::new());
    for (id, words) in [
        (away_id, "read me from afar"),
        (home_id, "read me from home"),
    ] {
        let end = &read.typed_ends[id];
        assert_eq!(end.harness, i32::from(Harness::Pi));
        assert!(end.lines.contains(words), "{}", end.lines);
    }

    away.says(&json!({ "sessionFile": numes }));
    away.event("agent_start");
    assert_eq!(said(&away)["sessionFile"], json!(numes));
    eventually("a folder named as the session is not read", || {
        let read = transcript_ends(&host, &[away_id, home_id]);
        let gone = !read.typed_ends.contains_key(away_id) && read.typed_ends.contains_key(home_id);
        gone.then_some(())
    });

    away.says(&json!({ "sessionFile": "sessions/--w--/relative.jsonl" }));
    away.event("agent_settled");
    assert_eq!(said(&away).get("sessionFile"), None);

    away.says(&json!({ "sessionFile": away_session }));
    away.event("agent_start");
    let mut older = said(&away);
    assert_eq!(older["sessionFile"], json!(away_session));
    older.as_object_mut().unwrap().remove("sessionFile");
    fs::write(file_of(&host, away.process.pid()), older.to_string()).unwrap();
    away.says(&json!({ "type": "session_shutdown", "reason": "reload" }));
    away.says(&json!({ "load": away_id }));
    away.says(&json!({ "type": "session_start", "reason": "reload" }));
    let rewritten = said(&away);
    assert_eq!(rewritten["status"], json!("busy"), "{rewritten}");
    assert_eq!(rewritten["sessionFile"], json!(away_session));
}

#[test]
fn the_extension_keeps_a_session_file_exactly_when_luned_takes_it() {
    let (host, _daemon) = with_pi();
    let mut pi = Pi::start(&host, "tui");
    pi.says(&json!({ "load": "01a2215a-a12d-70e9-af3a-ec1a4e09cb88" }));
    pi.says(&json!({ "type": "session_start", "reason": "startup" }));
    let bytes_max = lune_domain::projects::PATH_BYTES_MAX;
    let longest = format!("/{}", "a".repeat(bytes_max - 1));
    let widest = format!("/{}", "é".repeat((bytes_max - 1) / 2));
    let named = [
        "/s/a.jsonl".to_owned(),
        "/".to_owned(),
        "s/a.jsonl".to_owned(),
        String::new(),
        "/s/a\u{1f}.jsonl".to_owned(),
        "/s/a\u{7f}.jsonl".to_owned(),
        "/s/a\u{85}.jsonl".to_owned(),
        "/s/a\u{9f}.jsonl".to_owned(),
        "/s/a\u{a0}.jsonl".to_owned(),
        longest.clone(),
        format!("{longest}a"),
        widest.clone(),
        format!("{widest}é"),
    ];
    for (turn, name) in named.iter().enumerate() {
        pi.says(&json!({ "sessionFile": name }));
        pi.event(if turn % 2 == 0 {
            "agent_start"
        } else {
            "agent_settled"
        });
        let said: Value =
            serde_json::from_slice(&fs::read(file_of(&host, pi.process.pid())).unwrap()).unwrap();
        let kept = luned::transcripts::TranscriptFile::parse(name).is_ok();
        let expected = kept.then(|| json!(name));
        assert_eq!(said.get("sessionFile"), expected.as_ref(), "{name:?}");
    }
}

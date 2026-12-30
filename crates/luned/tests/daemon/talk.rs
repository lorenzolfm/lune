use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use lune_waits::eventually;
use luned::api::projects::Held;
use luned::api::say::Does;
use luned::api::terminal::State;
use luned::program;

use crate::host::{Host, LUNE, answered, script, start};
use crate::own::Owned;
use crate::projects::project;

const BRIEF: &str = "brief me";

fn fake_claude(home: &Path) -> String {
    let home = home.display();
    format!(
        "n=1\n\
         while [ -e {home}/claude-ran-$n ]; do n=$((n + 1)); done\n\
         echo $$ > {home}/claude-pid\n\
         if [ \"$1\" = --session-id ]; then\n\
         echo '{{}}' > {home}/.claude/projects/-talk/$2.jsonl\n\
         fi\n\
         printf '%s\\n' \"$@\" > {home}/claude-ran.part\n\
         mv {home}/claude-ran.part {home}/claude-ran-$n\n\
         while read -r line; do :; done\n"
    )
}

fn talk(host: &Host, flag: &str) -> Output {
    let output = answered(host.vars().command(&LUNE).args(["talk", flag]));
    assert!(
        output.status.success(),
        "lune talk {flag}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn ran(home: &Path, run: u32) -> Vec<String> {
    let path = home.join(format!("claude-ran-{run}"));
    let what = format!("the fake claude runs a time numbered {run}");
    let said = eventually(&what, || {
        let said = fs::read_to_string(&path).ok()?;
        said.ends_with('\n').then_some(said)
    });
    said.lines().map(str::to_owned).collect()
}

fn folder(home: &Path) -> PathBuf {
    home.canonicalize().unwrap().join(".local/state/lune/Talk")
}

fn dirs(host: &Host) -> Vec<String> {
    let Some(Held::Kept(kept)) = host.host().projects.and_then(|projects| projects.held) else {
        return Vec::new();
    };
    kept.projects
        .into_iter()
        .map(|project| project.dir)
        .collect()
}

fn states(host: &Host) -> Option<Vec<Option<State>>> {
    let talk = folder(host.home.path()).display().to_string();
    let Some(Held::Kept(kept)) = host.host().projects.and_then(|projects| projects.held) else {
        return None;
    };
    let project = kept.projects.iter().find(|project| project.dir == talk)?;
    let worktrees = project.worktrees()?;
    let terminals = worktrees.iter().flat_map(|worktree| &worktree.terminals);
    Some(terminals.map(|terminal| terminal.state.clone()).collect())
}

fn running(host: &Host) -> Option<usize> {
    let talk = folder(host.home.path()).display().to_string();
    let Some(Held::Kept(kept)) = host.host().projects.and_then(|projects| projects.held) else {
        return None;
    };
    let project = kept.projects.iter().find(|project| project.dir == talk)?;
    let worktrees = project.worktrees()?;
    let terminals = worktrees.iter().flat_map(|worktree| &worktree.terminals);
    let running = terminals.filter(|terminal| matches!(terminal.state, Some(State::Running(_))));
    Some(running.count())
}

fn stop_claude(home: &Path) {
    let pid = fs::read_to_string(home.join("claude-pid")).unwrap();
    let pid = pid.trim().parse::<i32>().unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
}

#[test]
fn talk_opens_one_session_goes_to_it_and_resumes_it_after_luned_starts_again() {
    let mut owned = Owned::new();
    let home = owned.host.home.path().to_owned();
    script(&owned.host.bin().join("claude"), &fake_claude(&home));
    fs::create_dir_all(home.join(".claude/projects/-talk")).unwrap();
    let notes = home.canonicalize().unwrap().join("notes");
    fs::create_dir_all(&notes).unwrap();
    project(&owned.host, &notes, None);

    let opened = talk(&owned.host, "--open");
    let first = ran(&home, 1);
    let [flag, session, dash, prompt] = first.as_slice() else {
        panic!("a first Talk starts claude on a session of its own: {first:?}");
    };
    assert_eq!(
        (flag.as_str(), dash.as_str(), prompt.as_str()),
        ("--session-id", "--", BRIEF),
        "a Talk never briefed asks for a brief"
    );
    let said = String::from_utf8_lossy(&opened.stdout);
    assert!(said.contains(&format!("session: {session}")), "{said}");
    assert!(said.contains("last talk: never"), "{said}");
    eventually("luned holds Talk's project with its agent", || {
        (running(&owned.host) == Some(1)).then_some(())
    });
    let talk_dir = folder(&home).display().to_string();
    let notes_dir = notes.display().to_string();
    eventually(
        "luned lists Talk before the projects made before it",
        || (dirs(&owned.host) == [talk_dir.clone(), notes_dir.clone()]).then_some(()),
    );
    let skill = folder(&home).join(".claude/skills/lune-talk/SKILL.md");
    assert!(
        fs::read_to_string(skill)
            .unwrap()
            .contains("name: lune-talk")
    );

    talk(&owned.host, "--open");
    assert_eq!(
        running(&owned.host),
        Some(1),
        "Talk is gone to, not opened again"
    );
    assert!(!home.join("claude-ran-2").exists());

    let briefed = talk(&owned.host, "--briefed");
    let briefed = String::from_utf8_lossy(&briefed.stdout);
    assert!(!briefed.contains("last talk: never"), "{briefed}");

    stop_claude(&home);
    eventually("Talk's agent ends", || {
        (running(&owned.host) == Some(0)).then_some(())
    });
    owned.stop_daemon();
    owned.start_daemon();
    eventually("luned knows Talk's ended view again", || {
        let states = states(&owned.host)?;
        let known =
            |state: &Option<State>| matches!(state, Some(State::Ended(_) | State::StateLost(())));
        states.iter().all(known).then_some(())
    });
    talk(&owned.host, "--open");
    assert_eq!(
        ran(&home, 2),
        ["--resume", session.as_str()],
        "Talk resumes its one session, with no brief so soon after the last"
    );

    talk(&owned.host, "--new");
    let fresh = ran(&home, 3);
    let [flag, renewed, dash, seed] = fresh.as_slice() else {
        panic!("a fresh Talk starts claude on a new session: {fresh:?}");
    };
    assert_eq!((flag.as_str(), dash.as_str()), ("--session-id", "--"));
    assert_ne!(renewed, session);
    let transcript = home.join(format!(".claude/projects/-talk/{session}.jsonl"));
    assert!(
        seed.contains(&transcript.display().to_string()),
        "a fresh Talk is seeded with the last: {seed}"
    );
    eventually("the last Talk's view closes", || {
        (running(&owned.host) == Some(1)).then_some(())
    });
}

fn stop_hook(host: &Host, json: &str) -> Output {
    let mut command = host.vars().command(&LUNE);
    command
        .args(["talk", "--answered"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = program::spawn(&mut command).unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (Ok(()) | Err(_)) = stdin.write_all(json.as_bytes());
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "lune talk --answered: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn sayings(host: &Host) -> Vec<String> {
    let does = host
        .host()
        .sayings
        .into_iter()
        .filter_map(|saying| saying.say?.does);
    does.map(|does| match does {
        Does::InTurn(utterance) => utterance.text,
        Does::Now(utterance) => format!("now: {}", utterance.text),
        Does::Stop(()) => "stop".to_owned(),
    })
    .collect()
}

#[test]
fn talk_s_finished_answer_is_read_aloud_only_where_talk_speaks() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();
    let stop = serde_json::json!({
        "session_id": "0c5a2f3b-1d2e-4f00-9a8b-7c6d5e4f3a21",
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "last_assistant_message": "## Done\n\
            - [#1154](https://github.com/o/lune/pull/1183) merged as f3ba9a55.\n\n\
            ## Needs you\n\
            Nothing.\n",
    })
    .to_string();

    stop_hook(&host, &stop);
    assert_eq!(
        sayings(&host),
        Vec::<String>::new(),
        "a quiet Talk says nothing"
    );
    let said = String::from_utf8_lossy(&talk(&host, "--briefed").stdout).into_owned();
    assert!(said.contains("speaks answers: no"), "{said}");
    let default_interrupt = if cfg!(target_os = "macos") {
        "interrupt reading: yes"
    } else {
        "interrupt reading: no"
    };
    assert!(said.contains(default_interrupt), "{said}");

    let talk_folder = folder(host.home.path());
    fs::create_dir_all(&talk_folder).unwrap();
    fs::write(talk_folder.join("speaks"), "").unwrap();
    fs::write(talk_folder.join("interrupt"), "yes\n").unwrap();
    let said = String::from_utf8_lossy(&talk(&host, "--briefed").stdout).into_owned();
    assert!(said.contains("speaks answers: yes"), "{said}");
    assert!(said.contains("interrupt reading: yes"), "{said}");
    stop_hook(&host, &stop);
    assert_eq!(
        sayings(&host),
        ["Done. #1154 merged as. Needs you. Nothing."],
        "the answer is read in turn, without its link or its commit"
    );

    let quiet = serde_json::json!({ "last_assistant_message": "https://x.y/z" }).to_string();
    stop_hook(&host, &quiet);
    assert_eq!(
        sayings(&host).len(),
        1,
        "an answer of links alone says nothing"
    );

    let long = "Another pull request merged today. ".repeat(60);
    let long = serde_json::json!({ "last_assistant_message": long }).to_string();
    stop_hook(&host, &long);
    let said = sayings(&host);
    let [_, first] = said.as_slice() else {
        panic!("the long answer is read: {said:?}");
    };
    assert!(
        first.starts_with("Another pull request merged today.")
            && first.ends_with("The rest is on screen.")
            && first.len() < 1024,
        "a long answer is read in its first part: {first}"
    );
}

#[test]
fn talk_s_agent_is_told_its_answer_is_heard_only_where_talk_speaks() {
    let host = Host::new();
    let quiet = talk(&host, "--asked");
    assert_eq!(
        String::from_utf8_lossy(&quiet.stdout),
        "",
        "a quiet Talk's turns carry no hint"
    );

    let talk_folder = folder(host.home.path());
    fs::create_dir_all(&talk_folder).unwrap();
    fs::write(talk_folder.join("speaks"), "").unwrap();
    let told = talk(&host, "--asked");
    let told: serde_json::Value = serde_json::from_slice(&told.stdout).unwrap();
    let output = &told["hookSpecificOutput"];
    assert_eq!(output["hookEventName"], "UserPromptSubmit");
    let context = output["additionalContext"].as_str().unwrap();
    assert!(context.contains("When heard"), "{context}");
}

fn fake_claude_interactive_and_headless(home: &Path, reply: &str) -> String {
    let home = home.display();
    format!(
        r#"n=1
while [ -e "{home}/claude-ran-$n" ]; do n=$((n + 1)); done
headless=0
session=""
mode=""
after=""
for arg; do
    if [ "$arg" = "-p" ]; then headless=1; fi
    case "$after" in
        --session-id) mode="--session-id"; session="$arg" ;;
        --resume) mode="--resume"; session="$arg" ;;
    esac
    after="$arg"
done
mkdir -p "{home}/.claude/projects/-talk"
if [ "$mode" = "--session-id" ] && [ -n "$session" ]; then
    echo '{{}}' > "{home}/.claude/projects/-talk/$session.jsonl"
fi
if [ "$headless" -eq 1 ]; then
    words=$(cat)
    {{
        echo "cwd=$(pwd -P)"
        echo "mode=$mode"
        echo "session=$session"
        echo "words=$words"
    }} > "{home}/claude-ran.part"
    mv "{home}/claude-ran.part" "{home}/claude-ran-$n"
    printf '{{"type":"system","subtype":"init","session_id":"%s"}}\n' "$session"
    printf '{{"type":"result","subtype":"success","is_error":false,"result":"%s"}}\n' "{reply}"
    exit 0
fi
echo $$ > "{home}/claude-pid"
printf '%s\n' "$@" > "{home}/claude-ran.part"
mv "{home}/claude-ran.part" "{home}/claude-ran-$n"
while read -r line; do :; done
"#
    )
}

#[test]
fn phone_ask_tab_shares_the_exact_same_talk_session_as_desktop_talk() {
    use crate::host::folder_in;
    use lune_phone::{Core, NonZeroDuration, Step, waits};
    use lune_waits::{PATIENCE, Patience};

    let patience = NonZeroDuration::new(PATIENCE).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    {
        let owned = Owned::new();
        let home = owned.host.home.path().to_owned();
        script(
            &owned.host.bin().join("claude"),
            &fake_claude_interactive_and_headless(&home, "All green."),
        );
        talk(&owned.host, "--open");
        let first = ran(&home, 1);
        let session = first[1].clone();
        assert_eq!(first[0], "--session-id");

        let sock = folder_in(owned.host.runtime.path()).unwrap().socket();
        let core = Core::over_socket("here", sock, patience, waits::again).unwrap();
        let phone_talk = core.talk(None);
        assert!(phone_talk.resumes());
        let asking = phone_talk
            .clone()
            .ask("what merged overnight?".to_owned())
            .unwrap();
        let steps = runtime.block_on(async {
            let p = Patience::begun();
            let mut out = Vec::new();
            while let Some(step) = p.awaited("talk step", asking.next()).await.unwrap() {
                out.push(step);
            }
            out
        });
        assert_eq!(
            steps,
            vec![Step::Said {
                text: "All green.".to_owned()
            }]
        );
        let second = ran(&home, 2);
        let talk_dir = folder(&home).display().to_string();
        assert!(second.contains(&format!("cwd={talk_dir}")), "{second:?}");
        assert!(second.contains(&"mode=--resume".to_owned()), "{second:?}");
        assert!(
            second.contains(&format!("session={session}")),
            "phone Ask tab must resume desktop Talk's session {session}: {second:?}"
        );
        assert!(
            second.contains(&"words=what merged overnight?".to_owned()),
            "{second:?}"
        );
    }

    {
        let owned = Owned::new();
        let home = owned.host.home.path().to_owned();
        script(
            &owned.host.bin().join("claude"),
            &fake_claude_interactive_and_headless(&home, "Morning brief ready."),
        );
        let sock = folder_in(owned.host.runtime.path()).unwrap().socket();
        let core = Core::over_socket("here", sock, patience, waits::again).unwrap();
        let asking = core.talk(None).ask("brief me".to_owned()).unwrap();
        let steps = runtime.block_on(async {
            let p = Patience::begun();
            let mut out = Vec::new();
            while let Some(step) = p.awaited("talk step", asking.next()).await.unwrap() {
                out.push(step);
            }
            out
        });
        assert_eq!(
            steps,
            vec![Step::Said {
                text: "Morning brief ready.".to_owned()
            }]
        );
        let first = ran(&home, 1);
        let phone_session = first
            .iter()
            .find_map(|line| line.strip_prefix("session="))
            .unwrap()
            .to_owned();
        assert!(first.contains(&"mode=--session-id".to_owned()), "{first:?}");
        assert_eq!(
            fs::read_to_string(folder(&home).join("session"))
                .unwrap()
                .trim(),
            phone_session
        );

        talk(&owned.host, "--briefed");
        talk(&owned.host, "--open");
        let desktop = ran(&home, 2);
        assert_eq!(
            desktop,
            ["--resume", phone_session.as_str()],
            "desktop Talk must resume the session created by the phone's Ask tab"
        );
    }
}

fn schedule_brief_now(home: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::SystemTime;

    let now_local = luned::talk::tz::local_now(SystemTime::now());
    let brief_at = format!(
        "{:02}:{:02}",
        now_local.time.hour(),
        now_local.time.minute()
    );
    let cfg_dir = home.join(".config/lune");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(&cfg_path, format!("[talk]\nbrief_at = \"{brief_at}\"\n")).unwrap();
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn phone_retries_a_failed_preparation_only_on_request_and_keeps_the_saved_brief() {
    use std::time::SystemTime;

    use crate::host::folder_in;
    use lune_phone::{Core, NonZeroDuration, waits};
    use lune_waits::{PATIENCE, Patience};
    use luned::talk::store::{PreparedBrief, save_brief};

    let host = Host::new();
    let home = host.home.path();
    let talk_folder = luned::talk::Folder::at(folder(home));
    let session = talk_folder.resolve_headless_session(|_| None).unwrap();
    let saved = PreparedBrief {
        session: session.session().clone(),
        at: SystemTime::UNIX_EPOCH,
        text: "Previous brief".to_owned(),
    };
    save_brief(talk_folder.root(), &saved).unwrap();
    let claude = host.bin().join("claude");
    script(
        &claude,
        r#"cat >/dev/null
printf '%s\n' '{"type":"result","subtype":"error","is_error":true,"result":"Try later\rdetails"}'
exit 1"#,
    );
    schedule_brief_now(home);
    let _daemon = start(host.vars()).unwrap();
    let sock = folder_in(host.runtime.path()).unwrap().socket();
    let core = Core::over_socket(
        "here",
        sock,
        NonZeroDuration::new(PATIENCE).unwrap(),
        waits::again,
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fetch = || {
        runtime
            .block_on(Patience::begun().awaited("talk_brief", core.talk_brief(None)))
            .unwrap()
    };
    let failed = eventually("phone receives the failed preparation", || {
        let brief = fetch();
        brief.error.is_some().then_some(brief)
    });
    assert_eq!(failed.error.as_deref(), Some("Try later"));
    assert_eq!(failed.brief.as_deref(), Some(saved.text.as_str()));
    assert_eq!(failed.briefed_at, Some(saved.at));
    assert!(!failed.preparing);

    script(
        &claude,
        &fake_claude_interactive_and_headless(home, "Recovered"),
    );
    assert_eq!(fetch(), failed);
    let retry = || {
        runtime
            .block_on(Patience::begun().awaited("retry_talk_brief", core.retry_talk_brief(None)))
            .unwrap()
    };
    let preparing = retry();
    assert!(preparing.preparing);
    assert_eq!(preparing.error, None);
    assert_eq!(preparing.brief, failed.brief);
    let recovered = eventually("a single retry prepares a new brief", || {
        let brief = fetch();
        (!brief.preparing).then_some(brief)
    });
    assert_eq!(recovered.error, None);
    assert_eq!(recovered.brief.as_deref(), Some("Recovered"));
    assert_eq!(recovered.session, failed.session);
    assert_eq!(retry(), recovered);
    assert!(!home.join("claude-ran-2").exists());
}

#[test]
fn proactive_brief_prepares_at_configured_time_and_is_served_to_phone_and_desktop() {
    use std::time::SystemTime;

    use crate::host::folder_in;
    use lune_phone::{Core, NonZeroDuration, waits};
    use lune_waits::{PATIENCE, Patience};

    let host = Host::new();
    let home = host.home.path().to_owned();
    script(
        &host.bin().join("claude"),
        &fake_claude_interactive_and_headless(&home, "Done: 3 PRs merged."),
    );

    schedule_brief_now(&home);
    let _daemon = start(host.vars()).unwrap();

    let sock = folder_in(host.runtime.path()).unwrap().socket();
    let patience = NonZeroDuration::new(PATIENCE).unwrap();
    let core = Core::over_socket("here", sock, patience, waits::again).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let brief = eventually("luned prepares the scheduled Talk brief", || {
        let fetched = runtime
            .block_on(Patience::begun().awaited("talk_brief", core.talk_brief(None)))
            .ok()?;
        (!fetched.preparing && fetched.brief.is_some()).then_some(fetched)
    });
    assert_eq!(brief.brief.as_deref(), Some("Done: 3 PRs merged."));
    let session = brief.session.expect("brief carries Talk's session id");
    assert!(brief.briefed_at.is_some());
    assert!(!brief.preparing);

    let talk_folder = luned::talk::Folder::at(folder(&home));
    assert!(!talk_folder.away(SystemTime::now()).unwrap());
    let opening = talk_folder
        .opening(luned::talk::Asked::Open, SystemTime::now(), |s| {
            luned::talk::transcript_in(&home.join(".claude/projects"), s)
        })
        .unwrap();
    assert!(!opening.brief, "prepared brief avoids re-asking 'brief me'");
    assert_eq!(
        opening.starts,
        luned::talk::Starts::Resumed(luned::talk::Session::parse(&session).unwrap())
    );
}

fn configure_overnight(home: &Path, floor: u32) {
    use std::time::SystemTime;
    let hour = luned::talk::tz::local_now(SystemTime::now()).time.hour();
    let (from, until) = if hour < 12 {
        ("15:00", "14:00")
    } else {
        ("10:00", "09:00")
    };
    let cfg = home.join(".config/lune");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(
        cfg.join("config.toml"),
        format!(
            "[talk]\nqueue_from = \"{from}\"\nqueue_until = \"{until}\"\nqueue_free_gib = {floor}\n"
        ),
    )
    .unwrap();
}

#[test]
fn overnight_queue_holds_before_creating_a_worktree_when_below_the_disk_floor() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    let home = host.home.path();
    let scratch = tempfile::tempdir().unwrap();
    let (_, clone, main) = crate::flows::github_clone(&scratch.path().canonicalize().unwrap());
    configure_overnight(home, u32::MAX);
    script(&host.bin().join("agy"), r#"touch "$HOME/agy-ran""#);
    let output = answered(host.vars().command(&LUNE).args([
        "talk",
        "queue",
        "add",
        "--repo",
        main.to_str().unwrap(),
        "42",
    ]));
    assert!(output.status.success(), "{output:?}");
    eventually("Talk holds before reading quota", || {
        let state = fs::read_to_string(folder(home).join("ship-queue.json")).ok()?;
        state.contains("disk below").then_some(())
    });
    assert!(!home.join("agy-ran").exists());
    assert!(!clone.join("issue-42").exists());
}

fn overnight_agent(host: &Host) {
    script(
        &host.bin().join("agy"),
        r#"if [ "$*" = 'usage --json' ]; then
    echo '{"status":"SUCCESS","command":{"data":{"groups":[{"buckets":[{"id":"gemini-weekly","remaining_fraction":0.8,"reset_time":"2099-12-20T19:47:28Z"},{"id":"gemini-5h","remaining_fraction":0.4,"reset_time":"2099-12-18T11:34:12Z"}]}]}}}'
    exit 0
fi
printf '%s\n' '{"event":"init","conversation_id":"conv-1177","init":{"cwd":"/w","permission_mode":"always-proceed"}}'
printf '%s\n' '{"event":"result","result":{"conversation_id":"conv-1177","status":"SUCCESS","response":"Done"}}'
"#,
    );
}

#[test]
fn overnight_queue_refuses_a_clean_commit_made_while_held_across_a_restart() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    let scratch = tempfile::tempdir().unwrap();
    let (_, clone, main) = crate::flows::github_clone(&scratch.path().canonicalize().unwrap());
    let filesystem = rustix::fs::statvfs(&main).unwrap();
    if filesystem.f_bavail * filesystem.f_frsize < 21 << 30 {
        return;
    }
    configure_overnight(&home, 1);
    overnight_agent(&owned.host);
    let url = "https://github.com/owner/repo/issues/42";
    owned.host.gh.issue_stands(url, "OPEN");
    owned.host.gh.fail("issue-42");
    let output = answered(owned.host.vars().command(&LUNE).args([
        "talk",
        "queue",
        "add",
        "--repo",
        main.to_str().unwrap(),
        "42",
    ]));
    assert!(output.status.success(), "{output:?}");
    let queue = folder(&home).join("ship-queue.json");
    eventually("the order holds with its starting commit", || {
        let state = fs::read_to_string(&queue).ok()?;
        state.contains("\"head\"").then_some(())
    });
    owned.stop_daemon();
    let dir = clone.join("issue-42");
    crate::worktree::git(&dir, &["commit", "--allow-empty", "-m", "user work"]);
    owned.host.gh.mend("issue-42");
    owned.start_daemon();
    eventually("Talk leaves the user's committed work alone", || {
        let state = fs::read_to_string(&queue).ok()?;
        state
            .contains("expected an unchanged issue-42")
            .then_some(())
    });
    assert!(
        !crate::journal::journal(owned.host.vars(), &[])
            .iter()
            .any(|e| e["kind"] == "flow_started")
    );
}

#[test]
fn overnight_queue_starts_a_flow_leaves_closed_issues_and_briefs_from_the_journal() {
    use crate::journal::journal;

    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    let home = host.home.path();
    let scratch = tempfile::tempdir().unwrap();
    let (_, clone, main) = crate::flows::github_clone(&scratch.path().canonicalize().unwrap());
    let repo = main.to_str().unwrap();
    let url = "https://github.com/owner/repo/issues/42";
    let closed = "https://github.com/owner/repo/issues/41";
    host.gh.issue_stands(url, "OPEN");
    host.gh.issue_stands(closed, "CLOSED");
    let busy = "https://github.com/owner/repo/issues/40";
    host.gh.issue_stands(busy, "OPEN");
    let active = clone.join("issue-40");
    crate::worktree::git(
        &main,
        &[
            "worktree",
            "add",
            "-b",
            "issue-40",
            active.to_str().unwrap(),
        ],
    );
    let file = active.join("conflict.txt");
    fs::write(&file, "unfinished").unwrap();
    configure_overnight(home, 1);
    overnight_agent(host);
    let queue = |args: &[&str]| {
        let output = answered(
            host.vars()
                .command(&LUNE)
                .args(["talk", "queue"])
                .args(args),
        );
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let added = queue(&["add", "--repo", repo, "40", "41", "42", "42", "43"]);
    assert_eq!(added.matches(url).count(), 1, "{added}");
    assert!(!queue(&["remove", "https://github.com/owner/repo/issues/43"]).contains("issues/43"));
    let stats = rustix::fs::statvfs(&main).unwrap();
    if stats.f_bavail * stats.f_frsize < 21 << 30 {
        eventually("Talk holds for disk before creating any worktree", || {
            queue(&[]).contains("held: disk").then_some(())
        });
        assert!(!clone.join("issue-41").exists());
        return;
    }
    lune_waits::eventually_or_stalled(
        "Talk records a paused overnight flow",
        || {
            let log = fs::read_to_string(home.join(".local/state/lune/journal.jsonl")).ok()?;
            log.lines()
                .any(|line| line.contains("flow_paused") && line.contains(url))
                .then_some(())
        },
        || format!("{}\n{:?}", queue(&[]), journal(host.vars(), &[])),
    );
    assert!(!clone.join("issue-41").exists());
    assert!(clone.join("issue-42").is_dir());
    let events = journal(host.vars(), &[]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "unfinished");
    assert!(events.iter().any(|e| {
        e["kind"] == "talk_queue"
            && e["action"] == "needs you"
            && e["issue"] == busy
            && e["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("already exists locally"))
    }));
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "flow_resumed" && e["issue"] == url)
            .count(),
        1
    );
    assert!(
        events.iter().any(|e| e["kind"] == "talk_queue"
            && e["action"] == "needs you"
            && e["issue"] == closed)
    );
    assert!(events.iter().any(|e| e["kind"] == "talk_queue"
        && e["action"] == "started"
        && e["agent"] == "agy"
        && e["issue"] == url));
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "flow_started")
            .count(),
        1
    );
    assert!(queue(&[]).contains("needs you"));
    let reply = "Done. Started 42. Needs you. 40 in use, 41 closed and 42 paused.";
    let brief = format!(
        "lune journal --json > \"$HOME/overnight-events\" || exit 1\n{}",
        fake_claude_interactive_and_headless(home, reply)
    );
    script(&host.bin().join("claude"), &brief);
    schedule_brief_now(home);
    let prepared = eventually("the scheduled brief reads the overnight journal", || {
        luned::talk::store::load_brief(&folder(home)).unwrap()
    });
    assert_eq!(prepared.text, reply);
    let read = fs::read_to_string(home.join("overnight-events")).unwrap();
    assert!(
        read.contains(url)
            && read.contains(closed)
            && read.contains(busy)
            && read.contains("flow_paused")
            && read.contains("flow_resumed"),
        "{read}"
    );
}

#[test]
fn proactive_brief_surfaces_error_for_unsupported_prompt_runner_without_running_claude() {
    use crate::host::folder_in;
    use lune_phone::{Core, NonZeroDuration, waits};
    use lune_waits::{PATIENCE, Patience};

    let host = Host::new();
    let home = host.home.path().to_owned();
    let claude_marker = home.join("claude-should-not-run");
    script(
        &host.bin().join("claude"),
        &format!("touch {}\nexit 1\n", claude_marker.display()),
    );

    schedule_brief_now(&home);
    let config_path = home.join(".config/lune/config.toml");
    let mut existing = fs::read_to_string(&config_path).unwrap();
    existing.push_str("\n[agents]\nprompt_runner = \"codex\"\n");
    fs::write(&config_path, existing).unwrap();

    let _daemon = start(host.vars()).unwrap();
    let sock = folder_in(host.runtime.path()).unwrap().socket();
    let patience = NonZeroDuration::new(PATIENCE).unwrap();
    let core = Core::over_socket("here", sock, patience, waits::again).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let failed = eventually(
        "luned reports BriefError for unsupported prompt_runner",
        || {
            let fetched = runtime
                .block_on(Patience::begun().awaited("talk_brief", core.talk_brief(None)))
                .ok()?;
            fetched.error.is_some().then_some(fetched)
        },
    );
    let error = failed.error.as_deref().unwrap_or_default();
    assert!(
        error.contains("codex") && error.contains("claude") && error.contains("pi"),
        "{error}"
    );
    assert!(
        !claude_marker.exists(),
        "unsupported prompt_runner must not silently invoke claude"
    );
}

#[test]
fn pi_proactive_brief_and_desktop_talk_share_default_session_store() {
    use crate::host::folder_in;
    use lune_phone::{Core, NonZeroDuration, waits};
    use lune_waits::{PATIENCE, Patience};

    let owned = Owned::new();
    let home = owned.host.home.path().to_owned();
    let home_str = home.display();
    script(
        &owned.host.bin().join("pi"),
        &format!(
            "headless=0\n\
             session=''\n\
             prev=''\n\
             for arg in \"$@\"; do\n\
               if [ \"$arg\" = '-p' ]; then headless=1; fi\n\
               if [ \"$arg\" = '--session-dir' ]; then\n\
                 echo 'unexpected --session-dir for Talk' >&2\n\
                 exit 9\n\
               fi\n\
               case \"$prev\" in\n\
                 --session-id|--session) session=\"$arg\" ;;\n\
               esac\n\
               prev=\"$arg\"\n\
             done\n\
             n=1\n\
             while [ -e {home_str}/pi-ran-$n ]; do n=$((n + 1)); done\n\
             printf '%s\\n' \"$@\" > {home_str}/pi-ran.part\n\
             mv {home_str}/pi-ran.part {home_str}/pi-ran-$n\n\
             if [ \"$headless\" = '1' ]; then\n\
               cat >/dev/null\n\
               mkdir -p {home_str}/.pi/agent/sessions/--talk--\n\
               printf '%s\\n' '{{\"type\":\"message\",\"id\":\"m1\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"Pi brief ready.\"}}]}}}}' > {home_str}/.pi/agent/sessions/--talk--/20261229_\"$session\".jsonl\n\
               printf '{{\"type\":\"session\",\"id\":\"%s\"}}\\n' \"$session\"\n\
               printf '%s\\n' '{{\"type\":\"message_end\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"Pi brief ready.\"}}],\"stopReason\":\"stop\"}}}}'\n\
               printf '%s\\n' '{{\"type\":\"agent_settled\"}}'\n\
               exit 0\n\
             fi\n\
             while read -r line; do :; done\n"
        ),
    );

    schedule_brief_now(&home);
    let config_path = home.join(".config/lune/config.toml");
    let mut existing = fs::read_to_string(&config_path).unwrap();
    existing.push_str("\n[agents]\nprompt_runner = \"pi\"\n");
    fs::write(&config_path, existing).unwrap();

    let sock = folder_in(owned.host.runtime.path()).unwrap().socket();
    let patience = NonZeroDuration::new(PATIENCE).unwrap();
    let core = Core::over_socket("here", sock, patience, waits::again).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let brief = eventually("luned prepares the scheduled Pi Talk brief", || {
        let fetched = runtime
            .block_on(Patience::begun().awaited("talk_brief", core.talk_brief(None)))
            .ok()?;
        (!fetched.preparing && fetched.brief.is_some()).then_some(fetched)
    });
    assert_eq!(brief.brief.as_deref(), Some("Pi brief ready."));
    let session = brief.session.expect("brief carries Talk's session id");

    talk(&owned.host, "--open");
    let second = eventually(
        "desktop Talk launches pi resuming the brief session",
        || {
            let said = fs::read_to_string(home.join("pi-ran-2")).ok()?;
            said.ends_with('\n').then_some(said)
        },
    );
    let args: Vec<&str> = second.lines().collect();
    assert_eq!(
        args,
        ["--session", session.as_str()],
        "desktop Pi Talk must resume the session prepared by headless Pi Talk"
    );
}

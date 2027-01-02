use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Output;

use lune_waits::eventually;
use luned::api::change_projects_request::{Change, SleepView};
use luned::api::projects::Held;
use luned::api::{self, TerminalRole};

use crate::agents::file_of_pid;
use crate::demand::Detached;
use crate::host::{Host, LUNE, answered, script};
use crate::idle_sleep::{
    CLAUDE_UUID, claude_project_slug, enable_esm, installed_node, is_saved, list_resume,
    sleeping_terminal_in_host, trusted_rule,
};
use crate::own::Owned;
use crate::projects::asked;
use crate::starts::{NORMAL, Window, started_again_by_lune, work_in};
use crate::worktree::cloned_as_wt;

fn fake_orchestrator_claude(home: &Path) -> String {
    let home = home.display();
    format!(
        "printf '%s\\n' \"$$\" >> {home}/claude-pids\n\
         printf 'What next?\\r\\n'\n\
         while IFS= read -r line; do\n\
           printf '%s\\n' \"$line\" >> {home}/prompts.log\n\
         done\n"
    )
}

fn register_fake_claudes(home: &Path, expected: usize) {
    let pids_file = home.join("claude-pids");
    let pids = eventually("fake claude writes its pid", || {
        let text = fs::read_to_string(&pids_file).ok()?;
        let pids: Vec<u32> = text
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .collect();
        (pids.len() >= expected).then_some(pids)
    });
    let sessions = home.join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let unique: BTreeSet<u32> = pids.into_iter().collect();
    for pid in unique {
        let session_path = sessions.join(format!("{pid}.json"));
        if session_path.exists() {
            continue;
        }
        let session = file_of_pid(&format!("orch-{pid}"), pid, "idle");
        fs::write(session_path, session.to_string()).unwrap();
    }
}

fn lune_ok(host: &Host, args: &[&str]) -> String {
    let output = lune_cmd(host, args);
    assert!(
        output.status.success(),
        "lune {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn lune_cmd(host: &Host, args: &[&str]) -> Output {
    let mut cmd = host.vars().command(&LUNE);
    luned::local_git(&mut cmd);
    cmd.args(args);
    answered(&mut cmd)
}

fn orchestrator_terminals(host: &Host) -> Vec<(String, String, api::Terminal)> {
    let Some(Held::Kept(kept)) = host.host().projects.and_then(|projects| projects.held) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for project in kept.projects {
        let Some(worktrees) = project.worktrees() else {
            continue;
        };
        for worktree in worktrees {
            for terminal in &worktree.terminals {
                if terminal.role.is_some() {
                    found.push((
                        project.name.clone(),
                        worktree.folder.clone(),
                        terminal.clone(),
                    ));
                }
            }
        }
    }
    found
}

fn main_state_dir(home: &Path) -> PathBuf {
    home.canonicalize()
        .unwrap()
        .join(".local/state/lune/Orchestrator")
}

#[test]
fn lune_orchestrate_opens_one_view_on_main_worktree_shows_same_view_and_survives_luned_restart() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    script(
        &owned.host.bin().join("claude"),
        &fake_orchestrator_claude(&home),
    );

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("lune"));
    cloned_as_wt(&scratch, &up, &clone);
    let main_wt = clone.join("main");
    let main_wt_str = main_wt.display().to_string();
    lune_ok(&owned.host, &["start", &main_wt_str]);

    let briefs = home.join(".config/lune/orchestrators");
    fs::create_dir_all(&briefs).unwrap();
    fs::write(briefs.join("common.md"), "COMMON_RULE_MARKER").unwrap();
    fs::write(briefs.join("lune.md"), "LUNE_BRIEF_MARKER").unwrap();
    fs::write(briefs.join("main.md"), "MAIN_BRIEF_MARKER").unwrap();

    let first = lune_ok(&owned.host, &["orchestrate", "lune"]);
    assert!(first.contains("orchestrator lune: started"), "{first}");

    let orch = eventually("lune orchestrator terminal appears with role", || {
        let found = orchestrator_terminals(&owned.host);
        let project_orch = found.into_iter().find(|(proj, _, term)| {
            proj == "lune" && term.role == Some(TerminalRole::ProjectOrchestrator as i32)
        })?;
        Some(project_orch)
    });
    assert_eq!(orch.1, main_wt_str);
    let first_view_id = orch.2.id;

    let second = lune_ok(&owned.host, &["orchestrate", "lune"]);
    assert!(second.contains("orchestrator lune: shown"), "{second}");
    assert!(
        second.contains(&format!("view {first_view_id}")),
        "running orchestrate again shows the same view: {second}"
    );
    let all_lune = orchestrator_terminals(&owned.host)
        .into_iter()
        .filter(|(proj, _, _)| proj == "lune")
        .count();
    assert_eq!(all_lune, 1, "at most one orchestrator per project");

    register_fake_claudes(&home, 1);

    let skill = main_state_dir(&home).join(".claude/skills/lune-orchestrator/SKILL.md");
    let skill_read = format!("(read {})", skill.display());
    eventually(
        "fake claude receives common.md and lune.md brief, told where the skill is",
        || {
            let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
            (prompts.contains("COMMON_RULE_MARKER")
                && prompts.contains("LUNE_BRIEF_MARKER")
                && prompts.contains(&skill_read))
            .then_some(())
        },
    );

    let main_started = lune_ok(&owned.host, &["orchestrate", "--main"]);
    assert!(
        main_started.contains("orchestrator main: started"),
        "{main_started}"
    );
    let main_orch = eventually("main orchestrator appears in state folder", || {
        let found = orchestrator_terminals(&owned.host);
        found
            .into_iter()
            .find(|(_, _, term)| term.role == Some(TerminalRole::MainOrchestrator as i32))
    });
    assert_eq!(main_orch.1, main_state_dir(&home).display().to_string());
    let skill = main_state_dir(&home).join(".claude/skills/lune-orchestrator/SKILL.md");
    assert_eq!(
        fs::read_to_string(skill).unwrap(),
        luned::orchestrators::config::SKILL,
        "the main orchestrator's folder holds the skill its brief names"
    );
    let mut note = owned.host.vars().command(&LUNE);
    luned::local_git(&mut note);
    note.current_dir(main_state_dir(&home)).args([
        "journal",
        "note",
        "the main pass: nothing to do",
    ]);
    let noted = answered(&mut note);
    assert!(
        String::from_utf8_lossy(&noted.stdout).contains("noted for main"),
        "a note from the main orchestrator's folder is main's, though the folder is a project: \
         {noted:?}"
    );
    let main_view_id = main_orch.2.id;

    let main_again = lune_ok(&owned.host, &["orchestrate", "--main"]);
    assert!(
        main_again.contains("orchestrator main: shown")
            && main_again.contains(&format!("view {main_view_id}")),
        "{main_again}"
    );

    register_fake_claudes(&home, 2);

    eventually("main fake claude receives main.md brief", || {
        let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
        prompts.contains("MAIN_BRIEF_MARKER").then_some(())
    });

    let listed = lune_ok(&owned.host, &["orchestrate", "--list"]);
    assert!(listed.contains("main"), "{listed}");
    assert!(listed.contains("lune"), "{listed}");
    assert!(listed.contains("last pass:"), "{listed}");

    owned.stop_daemon();
    owned.start_daemon();

    eventually("both orchestrator roles survive luned restart", || {
        let found = orchestrator_terminals(&owned.host);
        let has_lune = found.iter().any(|(proj, _, term)| {
            proj == "lune"
                && term.id == first_view_id
                && term.role == Some(TerminalRole::ProjectOrchestrator as i32)
        });
        let has_main = found.iter().any(|(_, _, term)| {
            term.id == main_view_id && term.role == Some(TerminalRole::MainOrchestrator as i32)
        });
        (has_lune && has_main).then_some(())
    });

    let stopped = lune_ok(&owned.host, &["orchestrate", "--stop", "lune"]);
    assert!(stopped.contains("stopped"), "{stopped}");
    assert!(stopped.contains("left open"), "{stopped}");

    let listed_after_stop = lune_ok(&owned.host, &["orchestrate", "--list"]);
    let lune_line = listed_after_stop
        .lines()
        .find(|line| line.starts_with("lune "))
        .unwrap_or_else(|| panic!("lune missing from list: {listed_after_stop}"));
    assert!(lune_line.contains("stopped"), "{lune_line}");
    let still_open = orchestrator_terminals(&owned.host)
        .into_iter()
        .any(|(proj, _, term)| proj == "lune" && term.id == first_view_id);
    assert!(still_open, "stopping leaves the orchestrator view open");
}

#[test]
fn old_v17_projects_json_still_loads_in_luned() {
    let scratch = tempfile::tempdir().unwrap();
    let project_dir = fs::canonicalize(scratch.path()).unwrap().join("legacy");
    fs::create_dir_all(&project_dir).unwrap();
    let dir_str = project_dir.display().to_string();

    let host = Host::new();
    let file = crate::projects::kept(&host);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let v17 = serde_json::json!({
        "version": 17,
        "projects": [{
            "id": "0000000000000001",
            "name": "legacy",
            "dir": dir_str,
            "holds": {
                "folder": {
                    "id": "0000000000000002",
                    "layout": {
                        "tabs": [{
                            "focus": { "last": "0000000000000003" },
                            "tree": [{
                                "terminal": {
                                    "id": "0000000000000003",
                                    "folder": dir_str,
                                    "runs": "shell"
                                }
                            }]
                        }]
                    }
                }
            }
        }]
    })
    .to_string();
    fs::write(&file, v17).unwrap();

    let _daemon = crate::host::start(host.vars()).unwrap();
    let held = host
        .host()
        .projects
        .and_then(|projects| projects.held)
        .expect("luned says whether it keeps projects");
    let Held::Kept(kept) = held else {
        panic!("expected v17 projects file to load, got: {held:?}");
    };
    assert!(
        kept.projects
            .iter()
            .any(|project| project.name == "legacy" && project.dir == dir_str),
        "{:?}",
        kept.projects
    );
}

#[test]
fn orchestrator_sends_run_one_pass_on_configured_interval() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    script(
        &owned.host.bin().join("claude"),
        &fake_orchestrator_claude(&home),
    );

    let config_dir = home.join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[orchestrators]\npass_secs = 2\n",
    )
    .unwrap();

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("lune"));
    cloned_as_wt(&scratch, &up, &clone);
    let main_wt = clone.join("main").display().to_string();
    lune_ok(&owned.host, &["start", &main_wt]);

    lune_ok(&owned.host, &["orchestrate", "lune"]);
    register_fake_claudes(&home, 1);

    eventually("luned paces follow-up timer pass after interval", || {
        let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
        let has_brief = prompts.contains("You are the lune orchestrator.");
        let has_pass = prompts
            .lines()
            .any(|line| line.trim() == luned::orchestrators::pacer::TIMER_PASS_PROMPT);
        (has_brief && has_pass).then_some(())
    });
}

#[test]
fn orchestrator_wakes_early_when_project_flow_pauses() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    let home_str = home.display();
    let dual_claude = format!(
        "for arg in \"$@\"; do\n\
           if [ \"$arg\" = \"-p\" ]; then\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-orch-flow\"}}'\n\
             printf '%s\\n' '{{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"done\"}}]}}}}'\n\
             printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n\
             exit 0\n\
           fi\n\
         done\n\
         printf '%s\\n' \"$$\" >> {home_str}/claude-pids\n\
         printf 'What next?\\r\\n'\n\
         while IFS= read -r line; do\n\
           printf '%s\\n' \"$line\" >> {home_str}/prompts.log\n\
         done\n"
    );
    script(&owned.host.bin().join("claude"), &dual_claude);

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("lune"));
    cloned_as_wt(&scratch, &up, &clone);
    let main_wt = clone.join("main");
    let feat_wt = clone.join("feat");
    let main_wt_str = main_wt.display().to_string();
    lune_ok(&owned.host, &["start", &main_wt_str]);

    lune_ok(&owned.host, &["orchestrate", "lune"]);
    register_fake_claudes(&home, 1);

    eventually("initial brief is delivered", || {
        let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
        prompts
            .contains("You are the lune orchestrator.")
            .then_some(())
    });

    let pid: u32 = fs::read_to_string(home.join("claude-pids"))
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let session_file = home.join(format!(".claude/sessions/{pid}.json"));
    fs::write(
        &session_file,
        file_of_pid(&format!("orch-{pid}"), pid, "busy").to_string(),
    )
    .unwrap();
    eventually("luned sees orchestrator working", || {
        let listed = lune_ok(&owned.host, &["orchestrate", "--list"]);
        listed.contains("working").then_some(())
    });
    fs::write(
        &session_file,
        file_of_pid(&format!("orch-{pid}"), pid, "idle").to_string(),
    )
    .unwrap();
    eventually("luned sees orchestrator idle again", || {
        let listed = lune_ok(&owned.host, &["orchestrate", "--list"]);
        listed.contains("idle").then_some(())
    });

    let mut start_feat = owned.host.vars().command(&LUNE);
    luned::local_git(&mut start_feat);
    let out = answered(start_feat.current_dir(&main_wt).args(["start", "feat"]));
    assert!(
        out.status.success(),
        "lune start feat: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut start_flow = owned.host.vars().command(&LUNE);
    luned::local_git(&mut start_flow);
    let out = answered(start_flow.current_dir(&feat_wt).args([
        "flow",
        "start",
        "--harness",
        "claude",
        "--prompt",
        "fix it",
    ]));
    assert!(
        out.status.success(),
        "lune flow start: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let feat_wt_str = feat_wt.display().to_string();
    eventually(
        "flow pause wakes orchestrator early with paused flow named",
        || {
            let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
            (prompts.contains("run one pass. Since your last pass:")
                && prompts.contains("flow paused:")
                && prompts.contains(&format!("feat ({feat_wt_str})")))
            .then_some(())
        },
    );
}

const SLEEPING_VIEWS: &str = ".local/state/lune/sleep/views.json";

const PROJECT_BRIEF: &str = "You are the lune orchestrator.";

fn claude_pids(home: &Path) -> Vec<u32> {
    let text = fs::read_to_string(home.join("claude-pids")).unwrap_or_default();
    text.lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

fn prompted(home: &Path, words: &str) -> usize {
    let prompts = fs::read_to_string(home.join("prompts.log")).unwrap_or_default();
    prompts.matches(words).count()
}

fn prompted_lines(home: &Path, line: &str) -> usize {
    let prompts = fs::read_to_string(home.join("prompts.log")).unwrap_or_default();
    prompts.lines().filter(|entry| entry.trim() == line).count()
}

fn end_claude(home: &Path, nth: usize) {
    let pid = rustix::process::Pid::from_raw(i32::try_from(claude_pids(home)[nth]).unwrap());
    rustix::process::kill_process(pid.unwrap(), rustix::process::Signal::KILL).unwrap();
}

fn listed_as(host: &Host, starts: &str) {
    eventually(&format!("the orchestrator is listed as {starts:?}"), || {
        let listed = lune_ok(host, &["orchestrate", "--list"]);
        listed
            .lines()
            .any(|line| line.starts_with(starts))
            .then_some(())
    });
}

fn ends_noted(host: &Host) -> Vec<serde_json::Value> {
    lune_ok(host, &["journal", "--kind", "orchestrator_ended", "--json"])
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn an_orchestrator_that_ends_restarts_then_says_so_once_opens_need_and_enter_starts_it_again() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    script(
        &owned.host.bin().join("claude"),
        &fake_orchestrator_claude(&home),
    );
    let dir = work_in(&owned, "lune");

    lune_ok(&owned.host, &["orchestrate", "lune"]);
    register_fake_claudes(&home, 1);
    eventually("the first agent gets the brief", || {
        (prompted(&home, PROJECT_BRIEF) == 1).then_some(())
    });
    let first = orchestrator_terminals(&owned.host)[0].2.id;

    end_claude(&home, 0);
    eventually(
        "luned automatically restarts the ended paced orchestrator",
        || (claude_pids(&home).len() == 2).then_some(()),
    );
    let auto_restarted = eventually("replacement orchestrator view stands", || {
        let found = orchestrator_terminals(&owned.host);
        let [(project, _, terminal)] = found.as_slice() else {
            return None;
        };
        assert_eq!(project, "lune");
        assert_eq!(
            terminal.role,
            Some(TerminalRole::ProjectOrchestrator as i32)
        );
        (terminal.id != first).then_some(terminal.id)
    });
    register_fake_claudes(&home, 2);
    eventually("the auto-restarted agent gets the brief", || {
        (prompted(&home, PROJECT_BRIEF) == 2).then_some(())
    });
    assert!(
        ends_noted(&owned.host).is_empty(),
        "successful automatic restart does not note an exhausted end"
    );

    let kept = home.join(".local/state/lune/orchestrators.json");
    owned.stop_daemon();
    let text = fs::read_to_string(&kept).unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&text).unwrap();
    for entry in stored["views"].as_object_mut().unwrap().values_mut() {
        entry["restart_attempts"] =
            serde_json::json!(luned::orchestrators::pacer::RESTART_TRIES_MAX);
    }
    fs::write(&kept, stored.to_string()).unwrap();
    owned.start_daemon();
    listed_as(&owned.host, "lune  pacing  claude  idle");

    let mut window = Window::open_sized(&owned.host, &dir, &[], 140, 40);
    eventually("the window shows the running orchestrator", || {
        window.shows("Orchestrator").then_some(())
    });
    end_claude(&home, 1);
    eventually("a toast says that it ended after the last try", || {
        if window.shows("lune's orchestrator ended: Enter on its row starts it again") {
            return Some(());
        }
        if window.shows(" +1 more") || window.shows(" +2 more") {
            window.send(&format!("{NORMAL}x"));
        }
        None
    });
    listed_as(&owned.host, "lune  ended  claude  ");
    let noted = eventually("the end is noted in the journal", || {
        let noted = ends_noted(&owned.host);
        (!noted.is_empty()).then_some(noted)
    });
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0]["project"], "lune");
    assert_eq!(noted[0]["agent"], "claude");
    let needs_out = eventually("a need is opened after the last restart try", || {
        let out = lune_ok(&owned.host, &["needs"]);
        out.contains("lune orchestrator kept ending").then_some(out)
    });
    assert!(needs_out.contains("lune orchestrate lune"), "{needs_out}");

    let pid = started_again_by_lune(&mut owned);
    let _daemon = Detached {
        host: &owned.host,
        pid,
    };
    listed_as(&owned.host, "lune  ended  claude  ");

    window.send(&format!("{NORMAL} lo"));
    eventually("the Orchestrators section says that it ended", || {
        window.shows("ended · 0 flows").then_some(())
    });
    window.send("\r");

    eventually("Enter starts a third agent in its place", || {
        (claude_pids(&home).len() == 3).then_some(())
    });
    let manual = eventually("one orchestrator view stands after Enter", || {
        let found = orchestrator_terminals(&owned.host);
        let [(project, _, terminal)] = found.as_slice() else {
            return None;
        };
        assert_eq!(project, "lune");
        assert_eq!(
            terminal.role,
            Some(TerminalRole::ProjectOrchestrator as i32)
        );
        (terminal.id != auto_restarted).then_some(terminal.id)
    });
    register_fake_claudes(&home, 3);
    eventually("the manually restarted agent gets the brief", || {
        (prompted(&home, PROJECT_BRIEF) == 3).then_some(())
    });
    listed_as(&owned.host, "lune  pacing  claude  ");
    assert_eq!(
        ends_noted(&owned.host).len(),
        1,
        "a luned started again notes the same end no more"
    );

    lune_ok(&owned.host, &["orchestrate", "--stop", "lune"]);
    end_claude(&home, 2);
    listed_as(&owned.host, "lune  ended  claude  ");
    window.send(&format!("{NORMAL} lo"));
    eventually("the section says that the stopped one ended", || {
        window.shows("ended · 0 flows").then_some(())
    });
    window.send("dd");
    eventually("d d closes the ended view", || {
        orchestrator_terminals(&owned.host)
            .iter()
            .all(|(_, _, terminal)| terminal.id != manual)
            .then_some(())
    });
    assert_eq!(
        claude_pids(&home).len(),
        3,
        "stopped and closed view stays stopped"
    );
    drop(window);
}

#[test]
fn a_due_pass_wakes_a_paced_orchestrator_and_leaves_a_stopped_one_asleep() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    let node = installed_node();
    enable_esm(owned.host.bin());
    let claude = owned.host.bin().join("claude");
    let text = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         fs.appendFileSync('{home}/claude-args', process.argv.slice(2).join(' ') + '\\n');\n\
         fs.appendFileSync('{home}/claude-pids', process.pid + '\\n');\n\
         process.stdin.on('data', (said) => fs.appendFileSync('{home}/prompts.log', said));\n\
         setInterval(() => {{}}, 1000);\n",
        node = node.display(),
        home = home.display(),
    );
    fs::write(&claude, text).unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();

    let dir = work_in(&owned, "lune");
    let folder = fs::canonicalize(&dir.path).unwrap();
    let transcripts = home
        .join(".claude/projects")
        .join(claude_project_slug(&folder));
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(
        transcripts.join(format!("{CLAUDE_UUID}.jsonl")),
        "{\"type\":\"user\"}\n",
    )
    .unwrap();
    let sessions = home.join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let idles = |nth: usize| {
        let pid = eventually("a fake claude starts", || {
            claude_pids(&home).get(nth).copied()
        });
        let mut session = file_of_pid(CLAUDE_UUID, pid, "idle");
        session["cwd"] = serde_json::json!(folder.to_str().unwrap());
        session["entrypoint"] = serde_json::json!("cli");
        fs::write(sessions.join(format!("{pid}.json")), session.to_string()).unwrap();
    };

    lune_ok(&owned.host, &["orchestrate", "lune"]);
    idles(0);
    eventually("the agent gets the brief", || {
        (prompted(&home, PROJECT_BRIEF) == 1).then_some(())
    });
    let view = orchestrator_terminals(&owned.host)[0].2.id;
    lune_ok(&owned.host, &["orchestrate", "--stop", "lune"]);
    eventually("claude's resume record is saved", || {
        let listed = list_resume(&owned, None);
        let mut records = listed.terminals.iter().flat_map(|it| &it.records);
        records
            .any(|record| trusted_rule(record) == Some("claude") && is_saved(record))
            .then_some(())
    });
    eventually("the stopped orchestrator is put to sleep", || {
        asked(&owned.host, Change::SleepView(SleepView { view })).ok()
    });
    eventually("it sleeps", || sleeping_terminal_in_host(&owned, view));
    eventually("its sleep is saved", || {
        let text = fs::read_to_string(home.join(SLEEPING_VIEWS)).ok()?;
        let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
        let views = saved["views"].as_object().unwrap();
        views.contains_key(&format!("{view:016x}")).then_some(())
    });
    listed_as(&owned.host, "lune  stopped  claude  asleep");

    let kept = home.join(".local/state/lune/orchestrators.json");
    let due = |owned: &mut Owned, pacing: bool| {
        owned.stop_daemon();
        let text = fs::read_to_string(&kept).unwrap();
        let mut stored: serde_json::Value = serde_json::from_str(&text).unwrap();
        for entry in stored["views"].as_object_mut().unwrap().values_mut() {
            entry["pacing"] = serde_json::json!(pacing);
            entry["last_pass_millis"] = serde_json::json!(1_000);
        }
        fs::write(&kept, stored.to_string()).unwrap();
        owned.start_daemon();
    };

    due(&mut owned, false);
    listed_as(&owned.host, "lune  stopped  claude  asleep");
    assert_eq!(claude_pids(&home).len(), 1, "a stopped one is not woken");

    due(&mut owned, true);
    idles(1);
    let args = fs::read_to_string(home.join("claude-args")).unwrap();
    assert!(
        args.lines()
            .nth(1)
            .unwrap()
            .starts_with(&format!("--resume {CLAUDE_UUID}")),
        "the pass due wakes the session that slept: {args}"
    );
    eventually("the pass due reaches the agent woken", || {
        (prompted_lines(&home, luned::orchestrators::pacer::TIMER_PASS_PROMPT) == 1).then_some(())
    });
    listed_as(&owned.host, "lune  pacing  claude  idle");
    assert_eq!(
        prompted_lines(&home, luned::orchestrators::pacer::TIMER_PASS_PROMPT),
        1
    );
    assert_eq!(prompted(&home, PROJECT_BRIEF), 1, "no second brief is sent");
    assert_eq!(orchestrator_terminals(&owned.host)[0].2.id, view);
}

#[test]
fn an_agent_opens_and_resumes_without_a_broken_mcp_server_and_the_host_warns_of_it() {
    const WARNING: &str =
        "claude opens without MCP server broken: missing environment variable LUNE_TEST_UNSET";

    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    let node = installed_node();
    enable_esm(owned.host.bin());
    let claude = owned.host.bin().join("claude");
    let text = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         const args = process.argv.slice(2);\n\
         const at = args.indexOf('--mcp-config');\n\
         const mcp = at < 0 ? {{}} : JSON.parse(fs.readFileSync(args[at + 1], 'utf8')).mcpServers;\n\
         const opened = {{ resumed: args.includes('--resume'), servers: Object.keys(mcp) }};\n\
         fs.appendFileSync('{home}/opened', JSON.stringify(opened) + '\\n');\n\
         fs.appendFileSync('{home}/claude-pids', process.pid + '\\n');\n\
         process.stdin.resume();\n\
         setInterval(() => {{}}, 1000);\n",
        node = node.display(),
        home = home.display(),
    );
    fs::write(&claude, text).unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    let config_dir = home.join(".config/lune");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[mcp.servers.broken]\ncommand = \"broken-mcp\"\nargs = [\"${LUNE_TEST_UNSET}\"]\n\
         [mcp.servers.good]\ncommand = \"good-mcp\"\n",
    )
    .unwrap();

    let dir = work_in(&owned, "lune");
    let folder = fs::canonicalize(&dir.path).unwrap();
    let transcripts = home
        .join(".claude/projects")
        .join(claude_project_slug(&folder));
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(
        transcripts.join(format!("{CLAUDE_UUID}.jsonl")),
        "{\"type\":\"user\"}\n",
    )
    .unwrap();
    let sessions = home.join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();

    let opened = |nth: usize| -> serde_json::Value {
        let line = eventually("claude opens", || {
            let text = fs::read_to_string(home.join("opened")).ok()?;
            text.lines().nth(nth).map(str::to_owned)
        });
        serde_json::from_str(&line).unwrap()
    };
    let warned = |host: &Host| {
        eventually("the host warns of the broken server", || {
            host.host().launch_warnings.pop()
        })
    };

    lune_ok(&owned.host, &["orchestrate", "lune"]);
    assert_eq!(
        opened(0),
        serde_json::json!({ "resumed": false, "servers": ["good"] })
    );
    let launched = warned(&owned.host);
    assert_eq!(launched.text, WARNING);

    let pid = eventually("claude writes its pid", || {
        claude_pids(&home).first().copied()
    });
    let mut session = file_of_pid(CLAUDE_UUID, pid, "idle");
    session["cwd"] = serde_json::json!(folder.to_str().unwrap());
    session["entrypoint"] = serde_json::json!("cli");
    fs::write(sessions.join(format!("{pid}.json")), session.to_string()).unwrap();
    eventually("claude's resume record is saved", || {
        let listed = list_resume(&owned, None);
        let mut records = listed.terminals.iter().flat_map(|it| &it.records);
        records
            .any(|record| trusted_rule(record) == Some("claude") && is_saved(record))
            .then_some(())
    });

    owned.mux.kill();
    assert_eq!(
        opened(1),
        serde_json::json!({ "resumed": true, "servers": ["good"] })
    );
    let resumed = eventually("the host warns again on resume", || {
        let warnings = owned.host.host().launch_warnings;
        warnings
            .into_iter()
            .find(|warning| warning.number > launched.number)
    });
    assert_eq!(resumed.text, WARNING);
}

#[test]
fn pending_needs_done_event_survives_luned_restart_and_wakes_orchestrator() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let home = owned.host.home.path().to_owned();
    script(
        &owned.host.bin().join("claude"),
        &fake_orchestrator_claude(&home),
    );
    let dir = work_in(&owned, "lune");

    lune_ok(&owned.host, &["orchestrate", "lune"]);
    register_fake_claudes(&home, 1);
    eventually("the agent gets the brief", || {
        (prompted(&home, PROJECT_BRIEF) == 1).then_some(())
    });

    let pid = claude_pids(&home)[0];
    let session_file = home.join(format!(".claude/sessions/{pid}.json"));
    fs::write(
        &session_file,
        file_of_pid(&format!("orch-{pid}"), pid, "busy").to_string(),
    )
    .unwrap();
    eventually("luned sees orchestrator working", || {
        let listed = lune_ok(&owned.host, &["orchestrate", "--list"]);
        listed.contains("working").then_some(())
    });

    let mut open_need = owned.host.vars().command(&LUNE);
    luned::local_git(&mut open_need);
    let out = answered(open_need.current_dir(&dir.path).args([
        "needs",
        "gh token needs workflow scope",
        "--do",
        "run gh auth refresh -s workflow",
    ]));
    assert!(
        out.status.success(),
        "lune needs open: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    lune_ok(&owned.host, &["needs", "--done", "1"]);

    let kept = home.join(".local/state/lune/orchestrators.json");
    eventually(
        "pending needs_you_done is persisted while agent is busy",
        || {
            let text = fs::read_to_string(&kept).ok()?;
            text.contains("gh token needs workflow scope").then_some(())
        },
    );

    owned.stop_daemon();
    owned.start_daemon();

    fs::write(
        &session_file,
        file_of_pid(&format!("orch-{pid}"), pid, "idle").to_string(),
    )
    .unwrap();

    eventually(
        "restarted luned delivers persisted needs_you_done pass",
        || {
            let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
            (prompts.contains("run one pass. Since your last pass:")
                && prompts.contains("need 1 done: \"gh token needs workflow scope\""))
            .then_some(())
        },
    );
}

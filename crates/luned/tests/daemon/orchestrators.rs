use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use lune_waits::eventually;
use luned::api::projects::Held;
use luned::api::{self, TerminalRole};

use crate::agents::file_of_pid;
use crate::host::{Host, LUNE, answered, script};
use crate::own::Owned;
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
        let session = file_of_pid(&format!("orch-{pid}"), pid, "idle");
        fs::write(sessions.join(format!("{pid}.json")), session.to_string()).unwrap();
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

    eventually("luned paces follow-up run one pass after interval", || {
        let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
        let has_brief = prompts.contains("You are the lune orchestrator.");
        let has_pass = prompts.lines().any(|line| line.trim() == "run one pass");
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

    eventually(
        "flow pause wakes orchestrator early before 600s interval",
        || {
            let prompts = fs::read_to_string(home.join("prompts.log")).ok()?;
            prompts
                .lines()
                .any(|line| line.trim() == "run one pass")
                .then_some(())
        },
    );
}

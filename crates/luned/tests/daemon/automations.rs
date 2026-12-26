use std::fs;
use std::path::Path;
use std::process::Output;
use std::thread;

use lune_waits::eventually;
use serde_json::{Value, json};

use crate::host::{Host, LUNE, Vars, answered, script, start};
use crate::projects::project;
use crate::starts::cloned;

const PLANNED: i32 = 3;

const HELD_PRECHECK: &str =
    "while [ -e hold ]; do sleep 0.05; done; echo nothing to do >&2; exit 3";

fn automations(vars: Vars, args: &[&str]) -> Output {
    let mut lune = vars.command(&LUNE);
    answered(lune.current_dir("/").arg("automations").args(args))
}

fn done(vars: Vars, args: &[&str]) -> String {
    let output = automations(vars, args);
    let why = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {why}");
    String::from_utf8(output.stdout).unwrap()
}

fn refused(vars: Vars, args: &[&str]) -> String {
    let output = automations(vars, args);
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    String::from_utf8(output.stderr).unwrap()
}

fn told(vars: Vars, args: &[&str]) -> Value {
    let printed = done(vars, args);
    serde_json::from_str(&printed).unwrap_or_else(|error| panic!("{printed}: {error}"))
}

fn created(vars: Vars, project: &Path) {
    let project = project.to_str().unwrap();
    let args = [
        "create",
        "--name",
        "triage",
        "--project",
        project,
        "--prompt",
        "triage",
        "--preset",
        "daily",
        "--paused",
        "--precheck",
        HELD_PRECHECK,
    ];
    done(vars, &args);
}

#[test]
fn an_automation_finds_its_project_by_name_and_goes_only_once_agreed() {
    let host = Host::new();
    let vars = host.vars();
    let _luned = start(vars).unwrap();
    let home = fs::canonicalize(host.home.path()).unwrap();
    let (work, play) = (home.join("work"), home.join("play"));
    fs::create_dir(&work).unwrap();
    fs::create_dir(&play).unwrap();
    project(&host, &work, Some("day-job"));

    let create = |name: &'static str, project: &'static str| {
        let daily = ["--prompt", "check", "--preset", "daily", "--at", "09:00"];
        let mut args = vec!["create", "--name", name, "--project", project, "--paused"];
        args.extend(daily);
        args.extend(["--permission-mode", "full-access"]);
        args
    };
    done(vars, &create("triage", "day-job"));
    let shown = done(vars, &["show", "triage"]);
    assert!(
        shown.contains(&format!("project: {}\n", work.display())),
        "{shown}"
    );
    assert!(shown.contains("permission mode: full-access\n"), "{shown}");

    let unknown = refused(vars, &create("lost", "night-job"));
    assert!(
        unknown.contains("`night-job` is neither a registered Lune project"),
        "{unknown}"
    );

    let play = play.display().to_string();
    let edit = ["edit", "triage", "--clear-permission-mode", "--project"];
    done(vars, &[&edit[..], &[play.as_str()]].concat());
    let shown = done(vars, &["show", "triage"]);
    assert!(shown.contains(&format!("project: {play}\n")), "{shown}");
    assert!(!shown.contains("permission mode:"), "{shown}");

    let asked = automations(vars, &["remove", "triage"]);
    assert_eq!(asked.status.code(), Some(PLANNED));
    let preview = String::from_utf8(asked.stdout).unwrap();
    assert!(preview.contains("stored runs: 0\n"), "{preview}");
    assert!(done(vars, &["list"]).contains("triage"));

    done(vars, &["remove", "triage", "--yes"]);
    assert_eq!(done(vars, &["list"]), "no automations\n");
}

#[test]
fn a_run_shows_by_its_id_while_it_runs_and_a_wait_prints_how_it_ended() {
    let host = Host::new();
    let vars = host.vars();
    let _daemon = start(vars).unwrap();
    let project = tempfile::tempdir().unwrap();
    let hold = project.path().join("hold");
    fs::write(&hold, "").unwrap();
    created(vars, project.path());

    let started = told(vars, &["run", "triage", "--json"]);
    assert_eq!(started["status"], "running", "{started}");
    let id = started["id"].as_str().unwrap();
    assert_eq!(told(vars, &["run-show", id, "--json"]), started);
    assert_eq!(told(vars, &["runs", "triage", "--json"]), json!([started]));

    fs::remove_file(&hold).unwrap();
    let ended = eventually("the run ends", || {
        let shown = told(vars, &["run-show", id, "--json"]);
        (shown["status"] != "running").then_some(shown)
    });
    assert_eq!(ended["status"], "skipped_precheck", "{ended}");
    assert_eq!(ended["precheck_exit_code"], 3, "{ended}");

    let waited = told(vars, &["run", "triage", "--wait", "--json"]);
    assert_eq!(waited["status"], "skipped_precheck", "{waited}");
    assert_eq!(waited["error"], "nothing to do", "{waited}");
    assert_ne!(waited["id"], started["id"]);
}

#[test]
fn a_wait_ends_and_names_its_run_where_luned_stops_before_the_run_does() {
    let host = Host::new();
    let vars = host.vars();
    let daemon = start(vars).unwrap();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("hold"), "").unwrap();
    created(vars, project.path());

    thread::scope(|scope| {
        let waiting = scope.spawn(|| automations(vars, &["run", "triage", "--wait"]));
        let id = eventually("the run starts", || {
            let runs = told(vars, &["runs", "triage", "--json"]);
            runs[0]["id"].as_str().map(str::to_owned)
        });
        drop(daemon);
        let waited = waiting.join().unwrap();
        let stderr = String::from_utf8_lossy(&waited.stderr);
        assert_eq!(waited.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&id), "{stderr}");
    });
}

#[test]
fn an_automation_in_a_worktree_gets_only_the_mcp_servers_its_project_allows() {
    let host = Host::new();
    let vars = host.vars();
    let home = fs::canonicalize(host.home.path()).unwrap();
    let given = home.join("given");
    let given_shown = given.display();
    script(
        &host.bin().join("claude"),
        &format!(
            "for word in \"$@\"; do\n\
               if [ \"$last\" = --mcp-config ]; then\n\
                 {{ printf '%s\\n' \"$word\"; cat \"$word\"; }} > {given_shown}.part\n\
                 mv {given_shown}.part {given_shown}\n\
               fi\n\
               last=\"$word\"\n\
             done\n\
             printf 'NO_ACTION\\n'\n"
        ),
    );
    let config = home.join(".config/lune");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "[mcp.servers.good]\ncommand = \"good-mcp\"\n\
         [mcp.servers.kept_out]\ncommand = \"kept-out-mcp\"\n\
         [mcp.projects.day-job]\ndisable = [\"kept_out\"]\n",
    )
    .unwrap();
    let _luned = start(vars).unwrap();
    let clone = cloned("work", &[]);
    let root = fs::canonicalize(&clone.path).unwrap();
    project(&host, &root, Some("day-job"));

    let worktree = root.join("main").display().to_string();
    let mut create = vec!["create", "--name", "triage", "--project", &worktree];
    create.extend(["--prompt", "check", "--preset", "daily", "--at", "09:00"]);
    done(vars, &[&create[..], &["--paused"]].concat());
    done(vars, &["run", "triage"]);

    let given = eventually("claude is given an MCP config", || {
        fs::read_to_string(&given).ok()
    });
    let (path, config) = given.split_once('\n').unwrap();
    let config: Value = serde_json::from_str(config).unwrap();
    let servers: Vec<&String> = config["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(servers, ["good"]);
    eventually("the MCP config goes once the run ends", || {
        (!Path::new(path).exists()).then_some(())
    });
}

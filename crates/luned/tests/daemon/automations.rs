use std::fs;
use std::process::Output;

use crate::host::{Host, LUNE, answered, start};
use crate::projects::project;

const PLANNED: i32 = 3;

fn automations(host: &Host, args: &[&str]) -> Output {
    let mut command = host.vars().command(&LUNE);
    command.arg("automations").args(args);
    answered(&mut command)
}

fn done(host: &Host, args: &[&str]) -> String {
    let output = automations(host, args);
    let why = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {why}");
    String::from_utf8(output.stdout).unwrap()
}

fn refused(host: &Host, args: &[&str]) -> String {
    let output = automations(host, args);
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn an_automation_finds_its_project_by_name_and_goes_only_once_agreed() {
    let host = Host::new();
    let _luned = start(host.vars()).unwrap();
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
    done(&host, &create("triage", "day-job"));
    let shown = done(&host, &["show", "triage"]);
    assert!(
        shown.contains(&format!("project: {}\n", work.display())),
        "{shown}"
    );
    assert!(shown.contains("permission mode: full-access\n"), "{shown}");

    let unknown = refused(&host, &create("lost", "night-job"));
    assert!(
        unknown.contains("`night-job` is neither a registered Lune project"),
        "{unknown}"
    );

    let play = play.display().to_string();
    let edit = ["edit", "triage", "--clear-permission-mode", "--project"];
    done(&host, &[&edit[..], &[play.as_str()]].concat());
    let shown = done(&host, &["show", "triage"]);
    assert!(shown.contains(&format!("project: {play}\n")), "{shown}");
    assert!(!shown.contains("permission mode:"), "{shown}");

    let asked = automations(&host, &["remove", "triage"]);
    assert_eq!(asked.status.code(), Some(PLANNED));
    let preview = String::from_utf8(asked.stdout).unwrap();
    assert!(preview.contains("stored runs: 0\n"), "{preview}");
    assert!(done(&host, &["list"]).contains("triage"));

    done(&host, &["remove", "triage", "--yes"]);
    assert_eq!(done(&host, &["list"]), "no automations\n");
}

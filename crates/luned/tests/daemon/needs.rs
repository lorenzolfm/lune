use std::fs;
use std::path::Path;
use std::process::Output;

use lune_waits::eventually;
use luned::api::say::Does;
use luned::api::{self, Saying};
use luned::program;
use serde_json::Value;

use crate::host::{Host, LUNE, Vars, start};
use crate::journal::journal;
use crate::own::Owned;
use crate::worktree::cloned_as_wt;

fn lune(vars: Vars, from: &Path, args: &[&str]) -> Output {
    let mut lune = vars.command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    program::output(&mut lune).unwrap()
}

fn said(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune failed: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn read_aloud(host: &api::Host) -> Vec<&str> {
    host.sayings
        .iter()
        .filter_map(
            |saying: &Saying| match saying.say.as_ref()?.does.as_ref()? {
                Does::InTurn(utterance) | Does::Now(utterance) => Some(utterance.text.as_str()),
                Does::Stop(()) => None,
            },
        )
        .collect()
}

fn of_kind<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["kind"] == kind)
        .collect()
}

fn listed(vars: Vars) -> Vec<Value> {
    said(&lune(vars, Path::new("/"), &["needs", "--json"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{line}: {error}")))
        .collect()
}

#[test]
fn a_need_is_said_once_per_cause_shown_until_done_and_journaled() {
    let host = Host::new();
    let daemon = start(host.vars()).unwrap();
    let vars = host.vars();
    let elsewhere = Path::new("/");
    let what = "gh's token lacks the workflow scope";
    let action = "gh auth refresh -s workflow";

    let first = said(&lune(vars, elsewhere, &["needs", what, "--do", action]));
    assert!(first.contains("need 1 (main): opened"), "{first}");
    for _pass in 0..3 {
        let again = said(&lune(
            vars,
            elsewhere,
            &[
                "needs",
                "GH's token lacks the  workflow scope",
                "--do",
                action,
            ],
        ));
        assert!(again.contains("need 1 (main): already open"), "{again}");
    }
    let other = said(&lune(
        vars,
        elsewhere,
        &["needs", "approve the App install", "--do", "open the link"],
    ));
    assert!(other.contains("need 2 (main): opened"), "{other}");

    let shown = host.host();
    assert_eq!(
        read_aloud(&shown),
        [
            "main needs you: gh's token lacks the workflow scope",
            "main needs you: approve the App install",
        ],
        "each cause is said once, not once a pass"
    );
    let open: Vec<(u32, &str, &str)> = shown
        .needs
        .iter()
        .map(|need| (need.id, need.what.as_str(), need.action.as_str()))
        .collect();
    assert_eq!(
        open,
        [
            (1, what, action),
            (2, "approve the App install", "open the link")
        ]
    );
    let lines = listed(vars);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["project"], "main");
    assert_eq!(lines[0]["action"], action);

    let done = said(&lune(vars, elsewhere, &["needs", "--done", "1"]));
    assert!(done.contains("need 1 (main) on here is done"), "{done}");
    let gone = lune(vars, elsewhere, &["needs", "--done", "1"]);
    assert!(!gone.status.success());
    assert!(
        String::from_utf8_lossy(&gone.stderr).contains("no need 1 is open"),
        "{gone:?}"
    );
    let ids: Vec<u32> = host.host().needs.iter().map(|need| need.id).collect();
    assert_eq!(ids, [2]);
    let elsewhere_done = lune(
        vars,
        elsewhere,
        &["needs", "--done", "2", "--on", "nowhere"],
    );
    assert!(!elsewhere_done.status.success(), "{elsewhere_done:?}");
    let ids: Vec<u32> = host.host().needs.iter().map(|need| need.id).collect();
    assert_eq!(ids, [2], "an id on another machine never clears this one's");

    let events = journal(vars, &["--kind", "needs_you", "--kind", "needs_you_done"]);
    let opened = of_kind(&events, "needs_you");
    assert_eq!(opened.len(), 2, "{events:?}");
    assert_eq!(opened[0]["need"], "1");
    assert_eq!(opened[0]["project"], "main");
    assert_eq!(opened[0]["detail"], what);
    assert_eq!(opened[0]["action"], action);
    let closed = of_kind(&events, "needs_you_done");
    assert_eq!(closed.len(), 1, "{events:?}");
    assert_eq!(closed[0]["need"], "1");

    drop(daemon);
    host.until_the_folder_is_let_go();
    let _daemon = start(host.vars()).unwrap();
    let kept = eventually("the open need is shown after a restart", || {
        let shown = host.host();
        (!shown.needs.is_empty()).then_some(shown)
    });
    let ids: Vec<u32> = kept.needs.iter().map(|need| need.id).collect();
    assert_eq!(ids, [2]);
    assert_eq!(
        read_aloud(&kept),
        Vec::<&str>::new(),
        "a restart says nothing"
    );
    let again = said(&lune(
        vars,
        elsewhere,
        &["needs", "approve the App install", "--do", "open the link"],
    ));
    assert!(again.contains("already open"), "{again}");
    assert_eq!(read_aloud(&host.host()), Vec::<&str>::new());
}

#[test]
fn what_a_need_lacks_is_refused_and_no_luned_exits_5() {
    let host = Host::new();
    let none = lune(host.vars(), Path::new("/"), &["needs"]);
    assert_eq!(none.status.code(), Some(5), "{none:?}");
    let unnoted = lune(host.vars(), Path::new("/"), &["journal", "note", "hi"]);
    assert_eq!(unnoted.status.code(), Some(5), "{unnoted:?}");
    let _daemon = start(host.vars()).unwrap();
    let vars = host.vars();
    let without_action = lune(vars, Path::new("/"), &["needs", "a login"]);
    assert_eq!(without_action.status.code(), Some(2), "{without_action:?}");
    let blank = lune(vars, Path::new("/"), &["needs", "  ", "--do", "x"]);
    assert!(!blank.status.success());
    assert!(String::from_utf8_lossy(&blank.stderr).contains("blank"));
    let empty = said(&lune(vars, Path::new("/"), &["needs"]));
    assert_eq!(empty.trim(), "nothing needs you");
    let long = "x".repeat(luned::journal::TEXT_MAX + 1);
    let too_long = lune(vars, Path::new("/"), &["journal", "note", &long]);
    assert!(!too_long.status.success());
    assert!(String::from_utf8_lossy(&too_long.stderr).contains("write two"));
    assert_eq!(host.host().needs, Vec::new());
}

#[test]
fn notes_and_needs_are_kept_for_the_project_of_the_folder_they_come_from() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("lune"));
    cloned_as_wt(&scratch, &up, &clone);
    let main = clone.join("main");
    let vars = owned.host.vars();
    said(&lune(vars, &main, &["start", main.to_str().unwrap()]));
    let deeper = main.join("crates");
    fs::create_dir_all(&deeper).unwrap();

    eventually("luned keeps the project", || {
        let held = owned.host.host().projects?.held?;
        let api::projects::Held::Kept(kept) = held else {
            return None;
        };
        kept.projects
            .iter()
            .any(|project| project.name == "lune")
            .then_some(())
    });
    let noted = said(&lune(
        vars,
        &deeper,
        &["journal", "note", "started #12 on claude; #9 landed"],
    ));
    assert!(noted.contains("noted for lune"), "{noted}");
    said(&lune(
        vars,
        Path::new("/"),
        &["journal", "note", "-- the main pass: nothing to do"],
    ));
    let opened = said(&lune(
        vars,
        &main,
        &["needs", "a secret for CI", "--do", "gh secret set TOKEN"],
    ));
    assert!(opened.contains("(lune): opened"), "{opened}");

    let journaled = journal(vars, &["--kind", "orchestrator_note"]);
    let told: Vec<(&str, &str)> = journaled
        .iter()
        .map(|note| {
            (
                note["project"].as_str().unwrap(),
                note["detail"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        told,
        [
            ("lune", "started #12 on claude; #9 landed"),
            ("main", "-- the main pass: nothing to do"),
        ]
    );
    let needs = owned.host.host().needs;
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0].project, "lune");
}

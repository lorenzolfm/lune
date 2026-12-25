use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lune_waits::eventually_showing;
use luned::program;
use serde_json::{Value, json};

use crate::flows::{flow_stood, head_oid, lune, said};
use crate::host::script;
use crate::journal::origin_on_github;
use crate::own::Owned;
use crate::projects::kept;
use crate::worktree::{cloned_as_wt, git};

const BRANCH: &str = "ship-log";

const PR_URL: &str = "https://github.com/owner/repo/pull/105";

struct Gates {
    dir: PathBuf,
}

impl Gates {
    fn new(scratch: &Path) -> Gates {
        let dir = scratch.join("gates");
        fs::create_dir(&dir).unwrap();
        for step in ["implement", "review"] {
            let mut made = Command::new("mkfifo");
            assert!(program::status(made.arg(dir.join(step))).unwrap().success());
        }
        let gates = Gates { dir };
        gates.next_is("implement");
        gates
    }

    fn next_is(&self, step: &str) {
        fs::write(self.dir.join("now"), step).unwrap();
    }

    fn open(&self, step: &str) {
        fs::write(self.dir.join(step), "go\n").unwrap();
    }
}

fn gated_claude(bin: &Path, gates: &Gates) {
    let lines = r#"gates='GATES'
step=$(cat "$gates/now")
printf '%s\n' '{"type":"system","subtype":"init","session_id":"sess-ship"}'
printf '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Working on %s"}]}}\n' "$step"
read -r go < "$gates/$step"
printf '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"The %s is done"}]}}\n' "$step"
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done"}'
"#;
    let dir = gates.dir.display().to_string();
    script(&bin.join("claude"), &lines.replace("GATES", &dir));
}

fn views_in(value: &Value, found: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                if ["terminal", "welcome", "review", "findings"].contains(&name.as_str()) {
                    found.push((name.clone(), field.clone()));
                } else {
                    views_in(field, found);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| views_in(item, found)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn lone_log(owned: &Owned) -> Result<String, String> {
    let text = fs::read_to_string(kept(&owned.host)).map_err(|error| error.to_string())?;
    let value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let mut views = Vec::new();
    views_in(&value, &mut views);
    let [(kind, view)] = views.as_slice() else {
        return Err(format!("a ship shows one view: {views:?}"));
    };
    if kind != "terminal" || view["runs"] != "ship-log" {
        return Err(format!("a ship's one view is its log: {views:?}"));
    }
    Ok(view["id"].as_str().expect("a view has an id").to_owned())
}

fn log_shown(owned: &Owned) -> Result<String, String> {
    let terminals = owned.listing().terminals;
    let [log] = terminals.as_slice() else {
        return Err(format!("a ship runs one terminal: {terminals:?}"));
    };
    Ok(owned.dumped(log.key.expect("a terminal has a key")))
}

fn in_turn(screen: &str, says: &[&str]) -> Result<(), String> {
    let mut rest = screen;
    for line in says {
        let at = rest
            .find(line)
            .ok_or_else(|| format!("{line:?} is not where it should be on:\n{screen}"))?;
        rest = &rest[at + line.len()..];
    }
    Ok(())
}

#[test]
fn a_ship_shows_its_log_and_nothing_else_from_a_failed_launch_to_its_landing_over_restarts() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    origin_on_github(&up, &clone);
    let (main, ship) = (clone.join("main"), clone.join(BRANCH));
    let gates = Gates::new(&scratch);
    gated_claude(owned.host.bin(), &gates);

    let launch = ["start", BRANCH, "--ship", "--harness", "claude"];
    let refused = lune(&owned.host, &main, &launch);
    assert!(!refused.status.success(), "no pull request is open yet");
    let shows = |owned: &Owned, what: &str, says: &[&str]| {
        eventually_showing(what, || {
            let view = lone_log(owned)?;
            in_turn(&log_shown(owned)?, says)
                .map_err(|why| format!("{why}\n{}", flow_stood(&owned.host, &ship)))?;
            Ok::<String, String>(view)
        })
    };
    let unstarted = "could not start";
    let view = shows(
        &owned,
        "the log says why the ship did not start",
        &[unstarted],
    );

    fs::write(ship.join("change.txt"), "change\n").unwrap();
    git(&ship, &["add", "."]);
    git(&ship, &["commit", "-q", "-m", "change"]);
    git(&ship, &["push", "-q", "-u", "origin", BRANCH]);
    let opened = |owned: &Owned, status: &str, conclusion: &str| {
        let pull = json!({
            "state": "OPEN",
            "isDraft": false,
            "url": PR_URL,
            "headRefOid": head_oid(&ship),
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [{
                "__typename": "CheckRun",
                "name": "ci",
                "workflowName": "ci",
                "status": status,
                "conclusion": conclusion,
            }],
        });
        owned.host.gh.open(BRANCH, &pull);
    };
    let start = "flow start --harness claude --skills tigerstyle --prompt build";
    let start: Vec<&str> = start.split(' ').collect();
    said(&lune(&owned.host, &ship, &start));
    let implementing = [unstarted, "1/3 implement", "Working on implement"];
    let in_view = shows(&owned, "implement prints in the log", &implementing);
    assert_eq!(in_view, view);

    owned.stop_daemon();
    owned.start_daemon();
    let resumed = [
        &implementing[..],
        &["Paused", "1/3 implement", "Working on implement"],
    ]
    .concat();
    let in_view = shows(&owned, "implement goes on below after a restart", &resumed);
    assert_eq!(in_view, view);

    opened(&owned, "IN_PROGRESS", "");
    gates.next_is("review");
    gates.open("implement");
    let reviewing = [
        &resumed[..],
        &[
            "The implement is done",
            "2/3 tigerstyle",
            "Working on review",
        ],
    ]
    .concat();
    let in_view = shows(&owned, "review follows implement", &reviewing);
    assert_eq!(in_view, view);

    gates.open("review");
    let waiting = [&reviewing[..], &["The review is done", "Waiting for CI"]].concat();
    let in_view = shows(&owned, "the log says the ship waits for CI", &waiting);
    assert_eq!(in_view, view);

    owned.stop_daemon();
    owned.mux.kill();
    owned.spawn_mux(|_| {});
    owned.start_daemon();
    let returned = [&waiting[..], &["Paused", "Waiting for CI"]].concat();
    let in_view = shows(&owned, "the log comes back with all it said", &returned);
    assert_eq!(in_view, view);

    fs::write(ship.join("unsaved.txt"), "unsaved\n").unwrap();
    opened(&owned, "COMPLETED", "SUCCESS");
    let landed = [&returned[..], &["Landed", PR_URL]].concat();
    let in_view = shows(&owned, "the log says the ship landed", &landed);
    assert_eq!(in_view, view);
}

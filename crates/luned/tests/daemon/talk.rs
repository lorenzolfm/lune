use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use lune_waits::eventually;
use luned::api::projects::Held;
use luned::api::terminal::State;

use crate::host::{Host, LUNE, answered, script};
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
         printf '%s\\n' \"$@\" > {home}/claude-ran-$n\n\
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

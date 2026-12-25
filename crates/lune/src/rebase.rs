use std::path::Path;
use std::process::ExitCode;

use lune_domain::agent::LaunchOptions;
use lune_domain::projects::{Argv, Dir, Opens};
use lune_protocol::said::Said;
use luned::rebases::{self, Came, Rebased, Stopped, Unrebased};

use crate::agents::Kept;
use crate::agreed;
use crate::daemon;
use crate::host::{Event, Events};
use crate::jobs::{self, Job};
use crate::machines::Machine;
use crate::menu::MenuId;
use crate::reach::Luned;
use crate::start::UNFINISHED;
use crate::state;
use crate::worktrees::{self, Landed, Opening};

pub const IN_DOUBT: &str = "no telling how the rebase ended";

pub fn run(dir: Option<&Path>, path: &Path) -> ExitCode {
    let dir = match agreed::directory(dir) {
        Ok(dir) => dir,
        Err(why) => return failed(&why),
    };
    let rebased = Luned::at(path, &Machine::Local, daemon::ASKING).map_err(Unrebased::Refused);
    let rebased = match rebased.and_then(|mut luned| luned.rebase(&dir, None)) {
        Ok(rebased) => rebased,
        Err(Unrebased::Refused(why)) => return failed(&format!("no rebase: {why}")),
        Err(Unrebased::InDoubt(why)) => {
            eprintln!("lune: {IN_DOUBT}, and it may wait for you: {why}");
            return ExitCode::from(UNFINISHED);
        }
    };
    let Came::Stopped(stopped) = &rebased.came else {
        println!("{}", said(&rebased));
        return ExitCode::SUCCESS;
    };
    eprintln!("lune: {}", said(&rebased));
    let agent = rebase_agent_argv(
        Kept::shared(&state::Folder::of_user()).0.harness(),
        &rebased,
        stopped,
    );
    match agent.and_then(|agent| handed(path, &dir, agent)) {
        Ok(()) => eprintln!("lune: an agent resolves it, in a view of the worktree"),
        Err(why) => eprintln!("lune: no agent started, and the rebase waits for you: {why}"),
    }
    ExitCode::from(UNFINISHED)
}

fn rebase_agent_argv(
    harness: lune_domain::agent::Harness,
    rebased: &Rebased,
    stopped: &Stopped,
) -> Result<Argv, String> {
    let words = rebases::prompt(&rebased.branch, &rebased.onto, stopped);
    Argv::launch(harness, &LaunchOptions::default(), Some(words))
}

fn handed(path: &Path, dir: &Dir, agent: Argv) -> Result<(), String> {
    let agent = Opens::Command(agent);
    let folder = worktrees::real(dir.as_path())?;
    match worktrees::worked_in(path, &folder, &agent)? {
        Landed::Made(_) => Ok(()),
        Landed::Found(worktree) => worktrees::opened(path, worktree, agent, Opening::Tab),
    }
}

fn failed(why: &str) -> ExitCode {
    eprintln!("lune: {why}");
    ExitCode::FAILURE
}

pub fn start(
    menu: MenuId,
    on: Machine,
    dir: Dir,
    branch: Said,
    luned: &Path,
    events: &Events,
) -> Result<Job, jobs::Busy> {
    let slot = jobs::try_slot()?;
    let luned = luned.to_owned();
    Ok(slot.run_due(
        events,
        move |rebased: Result<Result<Rebased, Unrebased>, String>| {
            let rebased = rebased.unwrap_or_else(|why| Err(Unrebased::InDoubt(why)));
            Event::Rebased { menu, rebased }
        },
        move |due| due.pay(Ok(rebased(&luned, &on, &dir, &branch))),
    ))
}

fn rebased(luned: &Path, on: &Machine, dir: &Dir, branch: &Said) -> Result<Rebased, Unrebased> {
    let mut luned = Luned::at(luned, on, daemon::ASKING).map_err(Unrebased::Refused)?;
    luned.rebase(dir, Some(branch))
}

#[must_use]
pub fn said(rebased: &Rebased) -> String {
    let Rebased { branch, onto, came } = rebased;
    match came {
        Came::Already => format!("{branch} is on {onto} already"),
        Came::Clean { ahead: 0 } => format!("{branch} is at {onto} now"),
        Came::Clean { ahead: 1 } => format!("{branch} is rebased onto {onto}, one commit on top"),
        Came::Clean { ahead } => format!("{branch} is rebased onto {onto}, {ahead} commits on top"),
        Came::Stopped(Stopped { conflicted, .. }) => match conflicted.count() {
            0 => format!("the rebase of {branch} onto {onto} stopped"),
            1 => format!("the rebase of {branch} onto {onto} stopped on conflicts in a file"),
            files => {
                format!("the rebase of {branch} onto {onto} stopped on conflicts in {files} files")
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use luned::rebases::Conflicted;

    use super::*;

    fn rebased(came: Came) -> Rebased {
        let named = |name: &str| Said::new(name.to_owned()).expect("a name");
        Rebased {
            branch: named("issue-429"),
            onto: named("origin/main"),
            came,
        }
    }

    #[test]
    fn what_a_rebase_came_to_is_said_in_a_line() {
        let stopped = |count: usize| {
            let conflicted = Conflicted::of((0..count).map(|it| it.to_string()).collect());
            Came::Stopped(Stopped {
                at: None,
                conflicted,
            })
        };
        let said: Vec<String> = [
            Came::Already,
            Came::Clean { ahead: 0 },
            Came::Clean { ahead: 1 },
            Came::Clean { ahead: 3 },
            stopped(0),
            stopped(1),
            stopped(2),
        ]
        .into_iter()
        .map(|came| said(&rebased(came)))
        .collect();
        assert_eq!(
            said,
            [
                "issue-429 is on origin/main already",
                "issue-429 is at origin/main now",
                "issue-429 is rebased onto origin/main, one commit on top",
                "issue-429 is rebased onto origin/main, 3 commits on top",
                "the rebase of issue-429 onto origin/main stopped",
                "the rebase of issue-429 onto origin/main stopped on conflicts in a file",
                "the rebase of issue-429 onto origin/main stopped on conflicts in 2 files",
            ]
        );
    }

    #[test]
    fn rebase_conflict_agent_stays_prompted_on_every_harness() {
        use lune_domain::agent::Harness;
        let stopped = Stopped {
            at: None,
            conflicted: Conflicted::of(vec!["src/lib.rs".to_owned()]),
        };
        let rebased = rebased(Came::Stopped(stopped.clone()));
        let prompt = rebases::prompt(&rebased.branch, &rebased.onto, &stopped);
        for (harness, expected) in [
            (Harness::ClaudeCode, ["claude", "--", prompt.as_str()]),
            (Harness::Antigravity, ["agy", "-i", prompt.as_str()]),
            (Harness::Codex, ["codex", "--", prompt.as_str()]),
            (Harness::Pi, ["pi", "--", prompt.as_str()]),
        ] {
            assert_eq!(
                rebase_agent_argv(harness, &rebased, &stopped)
                    .unwrap()
                    .words(),
                expected,
                "{harness:?}"
            );
        }
    }
}

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::{ANSWER, ASKING, GITHUB, Link, MAKING, failure, remote, remotes, said, ssh_host};
use crate::git::{self, Git};
use crate::program::{self, Ran};

const NOTHING_OF_THE_TREE: [(&str, &str); 2] =
    [("core.hooksPath", "/dev/null"), ("core.fsmonitor", "false")];

const FETCH_RACES_MAX: u32 = 4;

const FETCH_RACE_PAUSE: Duration = Duration::from_millis(250);

const REF_RACE_LOST: &str = "cannot lock ref";

const _: () = assert!(FETCH_RACES_MAX > 1);
const _: () = assert!(FETCH_RACE_PAUSE.as_millis() * (FETCH_RACES_MAX as u128) < 5_000);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewed {
    base_ref_name: String,
    head_ref_oid: String,
}

pub(super) fn to_head(dir: &str, link: &Link, remote: Option<&str>) -> Result<(), String> {
    let remote = match remote {
        Some(remote) => Some(remote.to_owned()),
        None => remote_of(dir, link)?,
    };
    let Viewed {
        base_ref_name: base,
        head_ref_oid: head,
    } = viewed(link)?;
    if let Some(remote) = remote {
        fetch(dir, &remote, &base, MAKING)?;
    }
    if here(dir)? == head {
        return Ok(());
    }
    let top = top(dir)?;
    follow(&top)?;
    let here = here(&top)?;
    if here != head {
        return Err(format!(
            "it followed its upstream branch to {here}, and the head of {link} is {head}"
        ));
    }
    if !Path::new(dir).is_dir() {
        return Err("the worktree moved, and where it went has no such directory".to_owned());
    }
    Ok(())
}

fn remote_of(dir: &str, link: &Link) -> Result<Option<String>, String> {
    Ok(remotes(dir)?.and_then(|listed| remote(&listed, link, ssh_host)))
}

fn viewed(link: &Link) -> Result<Viewed, String> {
    let number = link.number.to_string();
    let repository = format!("{GITHUB}/{}", link.repository());
    let mut gh = Command::new("gh");
    gh.args([
        "pr",
        "view",
        &number,
        "--repo",
        &repository,
        "--json",
        "baseRefName,headRefOid",
    ]);
    let ran = program::run(&mut gh, ASKING)
        .map_err(|error| format!("gh pr view could not be run: {error}"))?;
    let said = ran.answer().map_err(|why| format!("gh pr view: {why}"))?;
    serde_json::from_slice(&said).map_err(|error| format!("gh pr view does not read: {error}"))
}

pub(crate) fn fetch(dir: &str, remote: &str, base: &str, limit: Duration) -> Result<(), String> {
    let until = Instant::now() + limit;
    let refspec = format!("+refs/heads/{base}:refs/remotes/{remote}/{base}");
    raced(until, || fetch_once(dir, remote, &refspec, until))
}

fn fetch_once(dir: &str, remote: &str, refspec: &str, until: Instant) -> Result<Ran, String> {
    let left = until.saturating_duration_since(Instant::now());
    let mut git = Git::at(dir, "fetch");
    git.configured(&NOTHING_OF_THE_TREE)
        .saying_in_english()
        .arg("--no-tags");
    git.named([remote, refspec])
        .run_alone(left)
        .map_err(|error| format!("git fetch could not be run: {error}"))
}

pub(super) fn raced(
    until: Instant,
    mut fetch: impl FnMut() -> Result<Ran, String>,
) -> Result<(), String> {
    for race in 1..=FETCH_RACES_MAX {
        let ran = fetch()?;
        let pause = FETCH_RACE_PAUSE * race;
        let again = lost_ref_race(&ran) && race < FETCH_RACES_MAX && Instant::now() + pause < until;
        if again {
            thread::sleep(pause);
            continue;
        }
        return ran
            .answer()
            .map(drop)
            .map_err(|why| format!("git fetch: {why}"));
    }
    unreachable!("the last race returns what git said");
}

fn lost_ref_race(ran: &Ran) -> bool {
    match ran {
        Ran::Ended { status, stderr, .. } if !status.success() => {
            String::from_utf8_lossy(stderr).contains(REF_RACE_LOST)
        }
        Ran::Ended { .. } | Ran::Stuck => false,
    }
}

fn trusting_no_tree(command: &mut Command) -> &mut Command {
    git::configured(command, &NOTHING_OF_THE_TREE)
}

fn here(dir: &str) -> Result<String, String> {
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify", "HEAD"]);
    said(git.run(ANSWER)).ok_or_else(|| "git did not say what HEAD is".to_owned())
}

fn top(dir: &str) -> Result<String, String> {
    let mut git = Git::at(dir, "rev-parse");
    git.arg("--show-toplevel");
    said(git.run(ANSWER)).ok_or_else(|| "git did not say where the worktree's top is".to_owned())
}

fn follow(dir: &str) -> Result<(), String> {
    let unrun = |why| format!("luned follow could not be run: {why}");
    let mut luned = Command::new(program::luned().map_err(unrun)?);
    git::local(trusting_no_tree(&mut luned).args(["follow", dir]));
    let ran = program::run_alone(&mut luned, MAKING)
        .map_err(|error| format!("luned follow could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, .. } if status.success() => Ok(()),
        Ran::Ended { status, stderr, .. } => {
            let said = String::from_utf8_lossy(&stderr);
            Err(failure(&said).unwrap_or_else(|| format!("luned follow: {status}")))
        }
        Ran::Stuck => Err("wt follow did not end in time".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    struct Raced {
        _scratch: tempfile::TempDir,
        seed: PathBuf,
        work: PathBuf,
    }

    fn raced_repositories() -> Raced {
        let scratch = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let (origin, seed, work) = (
            root.join("origin.git"),
            root.join("seed"),
            root.join("work"),
        );
        fs::create_dir(&origin).unwrap();
        git::scratch(&origin, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let origin = origin.to_str().unwrap();
        git::scratch(&root, &["clone", "-q", origin, seed.to_str().unwrap()]).unwrap();
        git::scratch(&seed, &["commit", "-q", "--allow-empty", "-m", "one"]).unwrap();
        git::scratch(&seed, &["push", "-q", "origin", "main"]).unwrap();
        git::scratch(&root, &["clone", "-q", origin, work.to_str().unwrap()]).unwrap();
        git::scratch(&seed, &["commit", "-q", "--allow-empty", "-m", "two"]).unwrap();
        git::scratch(&seed, &["push", "-q", "origin", "main"]).unwrap();
        Raced {
            _scratch: scratch,
            seed,
            work,
        }
    }

    fn head_of(dir: &Path, reference: &str) -> Vec<u8> {
        git::scratch(dir, &["rev-parse", reference]).unwrap()
    }

    #[test]
    fn a_fetch_that_loses_its_ref_to_another_fetch_fetches_again() {
        let raced_in = raced_repositories();
        let work = raced_in.work.to_str().unwrap();
        let lock = raced_in.work.join(".git/refs/remotes/origin/main.lock");
        fs::write(&lock, "").unwrap();
        let until = Instant::now() + MAKING;
        let refspec = "+refs/heads/main:refs/remotes/origin/main";
        let mut fetches = 0;
        raced(until, || {
            fetches += 1;
            let ran = fetch_once(work, "origin", refspec, until);
            if fetches == 1 {
                assert!(
                    lost_ref_race(ran.as_ref().unwrap()),
                    "the held lock loses the race"
                );
                fs::remove_file(&lock).unwrap();
            }
            ran
        })
        .unwrap();
        assert_eq!(fetches, 2);
        assert_eq!(
            head_of(&raced_in.work, "refs/remotes/origin/main"),
            head_of(&raced_in.seed, "HEAD")
        );
    }

    #[test]
    fn a_fetch_that_fails_for_another_reason_is_not_fetched_again() {
        let raced_in = raced_repositories();
        let work = raced_in.work.to_str().unwrap();
        let until = Instant::now() + MAKING;
        let refspec = "+refs/heads/gone:refs/remotes/origin/gone";
        let mut fetches = 0;
        let failed = raced(until, || {
            fetches += 1;
            fetch_once(work, "origin", refspec, until)
        })
        .unwrap_err();
        assert_eq!(fetches, 1, "{failed}");
        assert!(failed.starts_with("git fetch: "), "{failed}");
    }
}

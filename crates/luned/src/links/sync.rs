use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use serde::Deserialize;

use super::{ANSWER, ASKING, GITHUB, Link, MAKING, failure, remote, remotes, said, ssh_host};
use crate::git::{self, Git};
use crate::program::{self, Ran};

const NOTHING_OF_THE_TREE: [(&str, &str); 2] =
    [("core.hooksPath", "/dev/null"), ("core.fsmonitor", "false")];

const FETCH_RACES_MAX: u32 = 4;

const FETCH_RACE_PAUSE_STEP: Duration = Duration::from_millis(250);

const FETCH_LEAST: Duration = Duration::from_secs(5);

const REF_RACE_LOST: &str = "cannot lock ref";

const REF_RACED_BY: [&str; 2] = [" but expected ", ".lock': File exists"];

const _: () = assert!(FETCH_RACES_MAX > 1);
const _: () = assert!(MAKING.as_millis().is_multiple_of(60));
const _: () = assert!(
    FETCH_RACE_PAUSE_STEP.as_millis()
        * ((FETCH_RACES_MAX as u128 - 1) * (FETCH_RACES_MAX as u128) / 2)
        < MAKING.as_millis() / 60
);
const _: () = assert!(FETCH_LEAST.as_millis() < MAKING.as_millis() / 2);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewed {
    base_ref_name: String,
    head_ref_oid: String,
}

pub(crate) fn to_head(dir: &Dir, link: &Link, remote: Option<&str>) -> Result<GitOid, String> {
    let remote = match remote {
        Some(remote) => Some(remote.to_owned()),
        None => remote_of(dir, link)?,
    };
    let Viewed {
        base_ref_name: base,
        head_ref_oid: head,
    } = viewed(link)?;
    let head_oid = GitOid::parse(head.trim())
        .map_err(|why| format!("gh pr view returned invalid headRefOid: {why}"))?;
    if let Some(remote) = remote {
        fetch(dir, &remote, &base, MAKING)?;
    }
    if here(dir)? == head_oid.as_str() {
        return Ok(head_oid);
    }
    let top = top(dir)?;
    follow(&top)?;
    let here = here(&top)?;
    if here != head_oid.as_str() {
        return Err(format!(
            "it followed its upstream branch to {here}, and the head of {link} is {head_oid}"
        ));
    }
    if !dir.as_path().is_dir() {
        return Err("the worktree moved, and where it went has no such directory".to_owned());
    }
    Ok(head_oid)
}

fn remote_of(dir: &Dir, link: &Link) -> Result<Option<String>, String> {
    Ok(remotes(dir)?.and_then(|listed| remote(&listed, link, ssh_host)))
}

fn viewed(link: &Link) -> Result<Viewed, String> {
    let number = link.number().to_string();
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

pub(crate) fn fetch(dir: &Dir, remote: &str, base: &str, limit: Duration) -> Result<(), String> {
    let refspec = format!("+refs/heads/{base}:refs/remotes/{remote}/{base}");
    raced(limit, |left| fetch_once(dir, remote, &refspec, left))
}

fn fetch_once(dir: &Dir, remote: &str, refspec: &str, limit: Duration) -> Result<Ran, String> {
    let mut git = Git::at(dir, "fetch");
    git.configured(&NOTHING_OF_THE_TREE)
        .saying_in_english()
        .arg("--no-tags");
    git.named([remote, refspec])
        .run_alone(limit)
        .map_err(|error| format!("git fetch could not be run: {error}"))
}

pub(super) fn raced(
    limit: Duration,
    mut fetch: impl FnMut(Duration) -> Result<Ran, String>,
) -> Result<(), String> {
    assert!(!limit.is_zero(), "a fetch is given time to run");
    let until = Instant::now() + limit;
    let mut left = limit;
    for races in 1..FETCH_RACES_MAX {
        let why = match fetched(fetch(left)?) {
            Fetched::Answered(answer) => return answer,
            Fetched::Raced { why } => why,
        };
        let Some(after) = paused(until, FETCH_RACE_PAUSE_STEP * races) else {
            return Err(raced_out(RacedOut::NoTimeLeft, &why));
        };
        left = after;
    }
    match fetched(fetch(left)?) {
        Fetched::Answered(answer) => answer,
        Fetched::Raced { why } => Err(raced_out(RacedOut::EveryRace, &why)),
    }
}

enum Fetched {
    Answered(Result<(), String>),
    Raced { why: String },
}

#[derive(Clone, Copy)]
enum RacedOut {
    EveryRace,
    NoTimeLeft,
}

fn fetched(ran: Ran) -> Fetched {
    match locked_ref(&ran) {
        Some(why) => Fetched::Raced { why },
        None => Fetched::Answered(match ran {
            Ran::Ended { status, .. } if status.success() => Ok(()),
            Ran::Ended { status, stderr, .. } => Err(format!(
                "git fetch: {}",
                git::remote_failure(&stderr, status)
            )),
            Ran::Stuck => Err("git fetch: it did not answer in time".to_owned()),
        }),
    }
}

fn locked_ref(ran: &Ran) -> Option<String> {
    match ran {
        Ran::Ended { status, stderr, .. } if !status.success() => String::from_utf8_lossy(stderr)
            .lines()
            .map(str::trim)
            .find(|line| raced_by_another_git(line))
            .map(str::to_owned),
        Ran::Ended { .. } | Ran::Stuck => None,
    }
}

fn raced_by_another_git(line: &str) -> bool {
    line.contains(REF_RACE_LOST) && REF_RACED_BY.iter().any(|raced| line.contains(raced))
}

fn paused(until: Instant, pause: Duration) -> Option<Duration> {
    if until.saturating_duration_since(Instant::now()) < pause + FETCH_LEAST {
        return None;
    }
    thread::sleep(pause);
    let left = until.saturating_duration_since(Instant::now());
    (left >= FETCH_LEAST).then_some(left)
}

fn raced_out(out: RacedOut, why: &str) -> String {
    match out {
        RacedOut::EveryRace => {
            format!("git fetch: the ref stayed locked through {FETCH_RACES_MAX} fetches: {why}")
        }
        RacedOut::NoTimeLeft => {
            format!("git fetch: the ref was locked, with no time left to fetch again: {why}")
        }
    }
}

fn trusting_no_tree(command: &mut Command) -> &mut Command {
    git::configured(command, &NOTHING_OF_THE_TREE)
}

fn here(dir: &Dir) -> Result<String, String> {
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify", "HEAD"]);
    said(git.run(ANSWER)).ok_or_else(|| "git did not say what HEAD is".to_owned())
}

fn top(dir: &Dir) -> Result<Dir, String> {
    let mut git = Git::at(dir, "rev-parse");
    git.arg("--show-toplevel");
    let top = said(git.run(ANSWER))
        .ok_or_else(|| "git did not say where the worktree's top is".to_owned())?;
    Dir::parse(&top)
}

fn follow(dir: &Dir) -> Result<(), String> {
    let unrun = |why| format!("luned follow could not be run: {why}");
    let mut luned = Command::new(program::luned().map_err(unrun)?);
    git::local(trusting_no_tree(&mut luned).args(["follow", dir.as_str()]));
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
    use std::path::{Path, PathBuf};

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
        let work = Dir::parse(raced_in.work.to_str().unwrap()).unwrap();
        let lock = raced_in.work.join(".git/refs/remotes/origin/main.lock");
        fs::write(&lock, "").unwrap();
        let refspec = "+refs/heads/main:refs/remotes/origin/main";
        let mut fetches = 0;
        raced(MAKING, |left| {
            fetches += 1;
            let ran = fetch_once(&work, "origin", refspec, left);
            if fetches == 1 {
                assert!(
                    locked_ref(ran.as_ref().unwrap()).is_some(),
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
        let work = Dir::parse(raced_in.work.to_str().unwrap()).unwrap();
        let refspec = "+refs/heads/gone:refs/remotes/origin/gone";
        let mut fetches = 0;
        let failed = raced(MAKING, |left| {
            fetches += 1;
            fetch_once(&work, "origin", refspec, left)
        })
        .unwrap_err();
        assert_eq!(fetches, 1, "{failed}");
        assert!(failed.starts_with("git fetch: "), "{failed}");
    }

    #[test]
    fn a_ref_that_stays_locked_stops_the_fetch_after_the_last_race() {
        let raced_in = raced_repositories();
        let work = Dir::parse(raced_in.work.to_str().unwrap()).unwrap();
        let lock = raced_in.work.join(".git/refs/remotes/origin/main.lock");
        fs::write(&lock, "").unwrap();
        let refspec = "+refs/heads/main:refs/remotes/origin/main";
        let mut fetches = 0;
        let failed = raced(MAKING, |left| {
            fetches += 1;
            fetch_once(&work, "origin", refspec, left)
        })
        .unwrap_err();
        assert_eq!(fetches, FETCH_RACES_MAX, "{failed}");
        let locked =
            format!("git fetch: the ref stayed locked through {FETCH_RACES_MAX} fetches: ");
        assert!(failed.starts_with(&locked), "{failed}");
        assert!(failed.contains(REF_RACE_LOST), "{failed}");
    }

    #[test]
    fn a_locked_ref_with_too_little_time_left_is_not_fetched_again() {
        let raced_in = raced_repositories();
        let work = Dir::parse(raced_in.work.to_str().unwrap()).unwrap();
        let lock = raced_in.work.join(".git/refs/remotes/origin/main.lock");
        fs::write(&lock, "").unwrap();
        let refspec = "+refs/heads/main:refs/remotes/origin/main";
        let mut fetches = 0;
        let failed = raced(FETCH_LEAST, |left| {
            fetches += 1;
            fetch_once(&work, "origin", refspec, left)
        })
        .unwrap_err();
        assert_eq!(fetches, 1, "{failed}");
        let locked = "git fetch: the ref was locked, with no time left to fetch again: ";
        assert!(failed.starts_with(locked), "{failed}");
        assert!(failed.contains(REF_RACE_LOST), "{failed}");
    }

    #[test]
    fn a_locked_ref_is_told_by_the_line_that_says_so() {
        use std::os::unix::process::ExitStatusExt as _;
        let said = "remote: a notice first\nerror: cannot lock ref 'refs/remotes/origin/main': is at a but expected b\n";
        let ran = Ran::Ended {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: said.as_bytes().to_vec(),
        };
        let Fetched::Raced { why } = fetched(ran) else {
            panic!("a locked ref is raced");
        };
        assert_eq!(
            why,
            "error: cannot lock ref 'refs/remotes/origin/main': is at a but expected b"
        );
    }

    #[test]
    fn a_ref_that_cannot_be_made_is_no_race() {
        use std::os::unix::process::ExitStatusExt as _;
        let said = "error: cannot lock ref 'refs/heads/fix': 'refs/heads/fix/old' exists; cannot create 'refs/heads/fix'\n";
        let ran = Ran::Ended {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: said.as_bytes().to_vec(),
        };
        let Fetched::Answered(answer) = fetched(ran) else {
            panic!("a ref in another's way is no race");
        };
        assert_eq!(
            answer.unwrap_err(),
            "git fetch: error: cannot lock ref 'refs/heads/fix': 'refs/heads/fix/old' exists; cannot create 'refs/heads/fix'"
        );
    }
}

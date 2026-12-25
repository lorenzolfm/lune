use std::path::Path;
use std::process::ExitCode;

use lune_domain::projects::Dir;
use luned::Destination;
use luned::source_control::{
    ManualPush, PushOutcome, StageChange, StagePaths, StageTarget, Uncreated,
};

use crate::agreed;
use crate::daemon;
use crate::machines::Machine;
use crate::reach::Luned;
use crate::review_findings::short_sha;
use crate::start::UNFINISHED;

fn machine_of(on: Option<&Destination>) -> Machine {
    match on {
        Some(destination) => Machine::Remote(destination.clone()),
        None => Machine::Local,
    }
}

fn resolve_dir(dir: Option<&Path>, on: Option<&Destination>) -> Result<Dir, String> {
    if on.is_some() {
        let path = dir.ok_or_else(|| "--dir is required when using --on".to_owned())?;
        let text = path
            .to_str()
            .ok_or_else(|| "dir must be valid UTF-8".to_owned())?;
        Dir::parse(text)
    } else {
        agreed::directory(dir)
    }
}

fn failed(why: &str) -> ExitCode {
    eprintln!("lune: {why}");
    ExitCode::FAILURE
}

fn stage_target(all: bool, paths: &[String]) -> Result<Option<StageTarget>, String> {
    match (all, paths) {
        (true, []) => Ok(Some(StageTarget::All)),
        (true, _) => Err("--all stages every file, so it takes no paths".to_owned()),
        (false, []) => Ok(None),
        (false, paths) => {
            StagePaths::parse(paths.to_vec()).map(|paths| Some(StageTarget::Paths(paths)))
        }
    }
}

pub fn commit(
    dir: Option<&Path>,
    on: Option<&Destination>,
    message: &str,
    amend: bool,
    all: bool,
    paths: &[String],
    folder: &Path,
) -> ExitCode {
    let dir = match resolve_dir(dir, on) {
        Ok(dir) => dir,
        Err(why) => return failed(&why),
    };
    let target = match stage_target(all, paths) {
        Ok(target) => target,
        Err(why) => return failed(&why),
    };
    let machine = machine_of(on);
    let mut luned = match Luned::at(folder, &machine, daemon::ASKING) {
        Ok(luned) => luned,
        Err(why) => return failed(&why),
    };
    if let Some(target) = target
        && let Err(why) = luned.git_stage(&dir, target, StageChange::Stage)
    {
        return failed(&format!("stage failed: {why}"));
    }
    match luned.git_commit(&dir, message.to_owned(), amend) {
        Ok(committed) => {
            println!("{} {}", short_sha(&committed.oid), committed.summary);
            ExitCode::SUCCESS
        }
        Err(why) => failed(&why.to_string()),
    }
}

pub fn push(
    dir: Option<&Path>,
    on: Option<&Destination>,
    force_with_lease: bool,
    folder: &Path,
) -> ExitCode {
    let dir = match resolve_dir(dir, on) {
        Ok(dir) => dir,
        Err(why) => return failed(&why),
    };
    let machine = machine_of(on);
    let mut luned = match Luned::at(folder, &machine, daemon::ASKING) {
        Ok(luned) => luned,
        Err(why) => return failed(&why),
    };
    let push = if force_with_lease {
        ManualPush::ForceWithLease {
            confirmed_head: None,
        }
    } else {
        ManualPush::FastForward
    };
    match luned.git_push(&dir, push) {
        Ok(PushOutcome::Pushed {
            branch,
            oid,
            forced_with_lease,
        }) => {
            let short = short_sha(&oid);
            if forced_with_lease {
                println!("pushed {branch} ({short}) with --force-with-lease");
            } else {
                println!("pushed {branch} ({short})");
            }
            ExitCode::SUCCESS
        }
        Ok(PushOutcome::NeedsForceWithLease {
            branch,
            local_head,
            reason,
        }) => {
            let short = short_sha(&local_head);
            eprintln!(
                "lune: {reason} (branch {branch} at {short}); re-run with --force-with-lease to confirm"
            );
            ExitCode::from(UNFINISHED)
        }
        Err(why) => failed(&why),
    }
}

pub fn create_pr(
    dir: Option<&Path>,
    on: Option<&Destination>,
    title: &str,
    body: &str,
    base: Option<&str>,
    draft: bool,
    folder: &Path,
) -> ExitCode {
    let dir = match resolve_dir(dir, on) {
        Ok(dir) => dir,
        Err(why) => return failed(&why),
    };
    let machine = machine_of(on);
    let mut luned = match Luned::at(folder, &machine, daemon::ASKING) {
        Ok(luned) => luned,
        Err(why) => return failed(&why),
    };
    match luned.create_pull_request(
        &dir,
        title.to_owned(),
        body.to_owned(),
        base.map(str::to_owned),
        draft,
    ) {
        Ok(created) => {
            println!("{}", created.url);
            ExitCode::SUCCESS
        }
        Err(Uncreated::Refused(why)) => failed(&why),
        Err(Uncreated::InDoubt(why)) => {
            eprintln!("lune: pull request status is in doubt: {why}");
            ExitCode::from(UNFINISHED)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use luned::Destination;

    use super::resolve_dir;

    #[test]
    fn resolve_dir_requires_dir_when_on_is_set() {
        let remote: Destination = "devbox".parse().unwrap();
        let error = resolve_dir(None, Some(&remote)).unwrap_err();
        assert_eq!(error, "--dir is required when using --on");
    }

    #[test]
    fn resolve_dir_accepts_remote_dir() {
        let remote: Destination = "devbox".parse().unwrap();
        let dir = resolve_dir(Some(Path::new("/repo")), Some(&remote)).unwrap();
        assert_eq!(dir.as_str(), "/repo");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_dir_rejects_non_utf8_remote_dir() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let remote: Destination = "devbox".parse().unwrap();
        let path = Path::new(OsStr::from_bytes(&[0xff]));
        let error = resolve_dir(Some(path), Some(&remote)).unwrap_err();
        assert_eq!(error, "dir must be valid UTF-8");
    }

    #[test]
    fn resolve_dir_defaults_to_current_directory_locally() {
        let dir = resolve_dir(None, None).unwrap();
        let expected = std::env::current_dir().unwrap();
        assert_eq!(Path::new(dir.as_str()), expected.as_path());
    }
}

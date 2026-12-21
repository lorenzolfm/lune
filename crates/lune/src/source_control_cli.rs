use std::path::Path;
use std::process::ExitCode;

use lune_domain::projects::Dir;
use luned::Destination;
use luned::source_control::{PushOutcome, Uncreated};

use crate::agreed;
use crate::machines::Machine;
use crate::reach::{self, Luned};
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
    let machine = machine_of(on);
    let mut luned = match Luned::at(folder, &machine, reach::ANSWER) {
        Ok(luned) => luned,
        Err(why) => return failed(&why),
    };
    if (all || !paths.is_empty())
        && let Err(why) = luned.git_stage(&dir, paths.to_vec(), all, false)
    {
        return failed(&format!("stage failed: {why}"));
    }
    match luned.git_commit(&dir, message.to_owned(), amend) {
        Ok(committed) => {
            let short = &committed.oid[..committed.oid.len().min(7)];
            println!("{short} {}", committed.summary);
            ExitCode::SUCCESS
        }
        Err(why) => failed(&why),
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
    let mut luned = match Luned::at(folder, &machine, reach::ANSWER) {
        Ok(luned) => luned,
        Err(why) => return failed(&why),
    };
    match luned.git_push(&dir, force_with_lease, None) {
        Ok(PushOutcome::Pushed {
            branch,
            oid,
            forced_with_lease,
        }) => {
            let short = &oid[..oid.len().min(7)];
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
            let short = &local_head[..local_head.len().min(7)];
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
    let mut luned = match Luned::at(folder, &machine, reach::ANSWER) {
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

use std::fmt;
use std::fs;
use std::io;
use std::process::{Command, ExitCode};
use std::time::Duration;

use lune_domain::projects::Dir;

use crate::program::{self, Ran};
use crate::{links, projects};

use super::github::{CloneFolder, owned_root_dir, repository_var_set};
use super::{CLONE_PATIENCE, OWNED_FOLDER, github};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NewFolder(CloneFolder);

impl NewFolder {
    pub fn parse(text: &str) -> Result<NewFolder, String> {
        if text.starts_with('.') {
            return Err(format!(
                "{text:?} is hidden, and a new project's folder is not"
            ));
        }
        if text.starts_with(['~', '-']) {
            return Err(format!(
                "{text:?} starts with {}, and a new project's folder does not",
                &text[..1]
            ));
        }
        CloneFolder::parse(text).map(NewFolder)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn target(&self) -> String {
        format!("~/{OWNED_FOLDER}/{}", self.0)
    }
}

impl fmt::Display for NewFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unmade {
    Present(String),
    Failed(String),
    InDoubt(String),
}

impl fmt::Display for Unmade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unmade::Present(why) | Unmade::Failed(why) | Unmade::InDoubt(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Unmade {}

const MAKING: Duration = Duration::from_mins(3);
const PRESENT: u8 = 3;
const FAILED: u8 = 4;
const _: () = assert!(MAKING.as_secs() < CLONE_PATIENCE.as_secs());

#[derive(Clone, Copy)]
enum MakeHelper<'a> {
    NewProject,
    PromoteScratch(&'a Dir),
}

impl MakeHelper<'_> {
    fn action(self) -> &'static str {
        match self {
            MakeHelper::NewProject => "wt new",
            MakeHelper::PromoteScratch(_) => "promote scratch to",
        }
    }

    fn apply_args(self, command: &mut Command, folder: &NewFolder) {
        match self {
            MakeHelper::NewProject => {
                command.args(["new-project", "--", folder.as_str()]);
            }
            MakeHelper::PromoteScratch(scratch) => {
                command.args(["promote-scratch", "--", scratch.as_str(), folder.as_str()]);
            }
        }
    }
}

pub(crate) fn new_project(folder: &NewFolder) -> Result<Dir, Unmade> {
    run_helper(MakeHelper::NewProject, folder)
}

pub(crate) fn make_project(folder: &NewFolder) -> ExitCode {
    report_make(make(folder))
}

pub(crate) fn promote_scratch(scratch: &Dir, folder: &NewFolder) -> Result<Dir, Unmade> {
    run_helper(MakeHelper::PromoteScratch(scratch), folder)
}

pub(crate) fn make_promoted_scratch(scratch: &Dir, folder: &NewFolder) -> ExitCode {
    report_make(promote(scratch, folder))
}

fn run_helper(which: MakeHelper<'_>, folder: &NewFolder) -> Result<Dir, Unmade> {
    let mut helper = Command::new(program::luned().map_err(Unmade::Failed)?);
    which.apply_args(&mut helper, folder);
    let uncertain = |why: String| {
        Unmade::InDoubt(format!(
            "{} {}: {why}, check the folder before retrying",
            which.action(),
            folder.target()
        ))
    };
    let ran =
        program::run_alone(&mut helper, MAKING).map_err(|error| uncertain(error.to_string()))?;
    let Ran::Ended {
        status,
        stdout,
        stderr,
    } = ran
    else {
        return Err(uncertain(format!("timed out after {MAKING:?}")));
    };
    if !status.success() {
        let why =
            links::failure(&String::from_utf8_lossy(&stderr)).unwrap_or_else(|| status.to_string());
        return Err(match status.code() {
            Some(code) if code == i32::from(PRESENT) => Unmade::Present(why),
            Some(code) if code == i32::from(FAILED) => Unmade::Failed(why),
            _ => uncertain(why),
        });
    }
    let path = std::str::from_utf8(&stdout).map_err(|error| uncertain(error.to_string()))?;
    let path = path
        .strip_suffix('\n')
        .ok_or_else(|| uncertain("missing worktree".to_owned()))?;
    Dir::parse(path).map_err(uncertain)
}

fn report_make(result: Result<Dir, Unmade>) -> ExitCode {
    match result {
        Ok(worktree) => {
            println!("{worktree}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{}{error}", links::WHY);
            match error {
                Unmade::Present(_) => ExitCode::from(PRESENT),
                Unmade::Failed(_) => ExitCode::from(FAILED),
                Unmade::InDoubt(_) => ExitCode::FAILURE,
            }
        }
    }
}

fn promote(scratch: &Dir, folder: &NewFolder) -> Result<Dir, Unmade> {
    let scratch_dir = super::scratch::validate_scratch_dir(scratch).map_err(Unmade::Failed)?;
    let worktree = make(folder)?;
    if let Err(error) =
        super::scratch::move_scratch_contents_to_worktree(scratch_dir.as_path(), worktree.as_path())
    {
        return match error {
            super::scratch::MoveError::RolledBack(why) => {
                if let Some(container) = worktree.as_path().parent() {
                    let _ = fs::remove_dir_all(container);
                }
                Err(Unmade::Failed(why))
            }
            super::scratch::MoveError::Partial(why) => Err(Unmade::InDoubt(why)),
        };
    }
    Ok(worktree)
}

fn make(folder: &NewFolder) -> Result<Dir, Unmade> {
    let named = folder.target();
    if let Some(var) = repository_var_set() {
        return Err(Unmade::Failed(format!(
            "{var} is set in luned's environment, so lune makes no repository at {named}"
        )));
    }
    let Some(owned_root) = owned_root_dir() else {
        return Err(Unmade::Failed(format!(
            "HOME is not set to an absolute path, so lune cannot make {named}"
        )));
    };
    let container = claim(&owned_root, folder)?;
    let made = wt::hook::install_target()
        .map_err(|_| {
            format!(
                "lune makes {named} with wt new, and no wt is installed where its hook runs it: \
                 ~/.local/bin/wt, ~/.nix-profile/bin/wt or /run/current-system/sw/bin/wt"
            )
        })
        .and_then(|_| {
            wt::cmd::new::run(container.as_path())
                .map_err(|error| format!("wt new {named}: {error:#}"))
        });
    let worktree = made.map_err(|why| match fs::remove_dir(container.as_path()) {
        Ok(()) => Unmade::Failed(why),
        Err(error) => Unmade::InDoubt(format!("{why}, could not remove {container}: {error}")),
    })?;
    let path = worktree
        .to_str()
        .ok_or_else(|| Unmade::InDoubt(format!("{} is not UTF-8", worktree.display())))?;
    let worktree = Dir::parse(path).map_err(Unmade::InDoubt)?;
    if worktree.as_path().parent() != Some(container.as_path()) {
        return Err(Unmade::InDoubt(format!(
            "{worktree} is outside {container}"
        )));
    }
    Ok(worktree)
}

fn claim(owned_root: &Dir, folder: &NewFolder) -> Result<Dir, Unmade> {
    let cloning = owned_root.as_path().join(github::CLONING_FOLDER);
    fs::create_dir_all(&cloning)
        .map_err(|error| Unmade::Failed(format!("{}: {error}", cloning.display())))?;
    let root = projects::found(owned_root.as_str()).map_err(Unmade::Failed)?;
    let container = root
        .try_at(&folder.0.to_subfolder())
        .map_err(Unmade::Failed)?;
    assert_eq!(container.as_path().parent(), Some(root.as_path()));
    assert_eq!(container.last(), folder.as_str());
    let _lock = github::lock_cloning_dir(&cloning).map_err(Unmade::Failed)?;
    match fs::create_dir(container.as_path()) {
        Ok(()) => Ok(container),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(Unmade::Present(
            format!("{} is already present", folder.target()),
        )),
        Err(error) => Err(Unmade::Failed(format!("{container}: {error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_project_s_folder_is_one_plain_name_in_lune() {
        let notes = NewFolder::parse("notes").unwrap();
        assert_eq!(notes.target(), "~/lune/notes");
        assert_eq!(notes.as_str(), "notes");
        for refused in [
            "", ".hidden", ".bare", ".GIT", "-flag", "~", "~x", "a/b", " notes", "notes ", "..",
        ] {
            assert!(NewFolder::parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn report_make_maps_outcomes_to_helper_exit_codes() {
        let worktree = Dir::parse("/tmp/project").unwrap();
        assert_eq!(report_make(Ok(worktree)), ExitCode::SUCCESS);
        assert_eq!(
            report_make(Err(Unmade::Present("already present".to_owned()))),
            ExitCode::from(PRESENT)
        );
        assert_eq!(
            report_make(Err(Unmade::Failed("failed".to_owned()))),
            ExitCode::from(FAILED)
        );
        assert_eq!(
            report_make(Err(Unmade::InDoubt("uncertain".to_owned()))),
            ExitCode::FAILURE
        );
    }

    #[test]
    fn make_helper_args_round_trip_through_helper_subcommands() {
        use clap::Parser as _;

        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            helper: crate::helper::Helper,
        }

        let folder = NewFolder::parse("notes").unwrap();
        let scratch = Dir::parse("/tmp/scratch").unwrap();

        let mut new_cmd = Command::new("luned");
        MakeHelper::NewProject.apply_args(&mut new_cmd, &folder);
        let parsed =
            Cli::try_parse_from(std::iter::once("luned".as_ref()).chain(new_cmd.get_args()))
                .unwrap();
        assert!(matches!(
            parsed.helper,
            crate::helper::Helper::NewProject { name } if name == folder
        ));
        assert_eq!(MakeHelper::NewProject.action(), "wt new");

        let mut promote_cmd = Command::new("luned");
        MakeHelper::PromoteScratch(&scratch).apply_args(&mut promote_cmd, &folder);
        let parsed =
            Cli::try_parse_from(std::iter::once("luned".as_ref()).chain(promote_cmd.get_args()))
                .unwrap();
        assert!(matches!(
            parsed.helper,
            crate::helper::Helper::PromoteScratch {
                scratch: parsed_scratch,
                name,
            } if parsed_scratch == scratch.as_str() && name == folder
        ));
        assert_eq!(
            MakeHelper::PromoteScratch(&scratch).action(),
            "promote scratch to"
        );
    }
}

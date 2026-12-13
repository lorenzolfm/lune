use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use lune_domain::projects::Dir;

use super::OWNED_FOLDER;
use super::github::{CloneFolder, owned_root_dir, repository_var_set};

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
        if text.trim() != text {
            return Err(format!(
                "{text:?} starts or ends in a space, and a new project's folder does not"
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
}

impl fmt::Display for Unmade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unmade::Present(why) | Unmade::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Unmade {}

pub(crate) fn new_project(folder: &NewFolder) -> Result<Dir, Unmade> {
    let named = folder.target();
    if let Some(var) = repository_var_set() {
        return Err(Unmade::Failed(format!(
            "{var} is set in luned's environment, so lune makes no repository at {named}"
        )));
    }
    if wt::hook::install_target().is_err() {
        return Err(Unmade::Failed(format!(
            "lune makes {named} with wt new, and no wt is installed where its hook runs it: \
             ~/.local/bin/wt, ~/.nix-profile/bin/wt or /run/current-system/sw/bin/wt"
        )));
    }
    let Some(owned_root) = owned_root_dir() else {
        return Err(Unmade::Failed(format!(
            "HOME is not set to an absolute path, so lune cannot make {named}"
        )));
    };
    fs::create_dir_all(owned_root.as_path())
        .map_err(|error| Unmade::Failed(format!("{owned_root}: {error}")))?;
    let container = owned_root
        .try_at(&folder.0.to_subfolder())
        .map_err(Unmade::Failed)?;
    assert!(
        container.as_path().starts_with(owned_root.as_path()),
        "a new project's folder is in ~/lune"
    );
    match fs::symlink_metadata(container.as_path()) {
        Ok(_) => return Err(Unmade::Present(format!("{named} is already present"))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(Unmade::Failed(format!("{container}: {error}"))),
    }
    let worktree = wt::cmd::new::run(container.as_path())
        .map_err(|error| Unmade::Failed(format!("wt new {named}: {error:#}")))?;
    let (container, worktree) = (canonical(container.as_path())?, canonical(&worktree)?);
    assert!(
        container
            .below(&worktree)
            .is_some_and(|below| !below.is_own()),
        "wt new makes the first worktree inside the project's folder"
    );
    Ok(worktree)
}

fn canonical(path: &Path) -> Result<Dir, Unmade> {
    let canonical = fs::canonicalize(path)
        .map_err(|error| Unmade::Failed(format!("{}: {error}", path.display())))?;
    let text = canonical
        .to_str()
        .ok_or_else(|| Unmade::Failed(format!("{} is no UTF-8 path", canonical.display())))?;
    Dir::parse(text).map_err(Unmade::Failed)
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
}

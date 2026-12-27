use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lune_domain::projects::{Dir, OwnedFolder, ProjectName};

use crate::projects::spot;
use crate::zoxide;

mod github;
mod made;
pub mod scratch;

pub use github::{
    CLONE_PATIENCE, CloneFolder, DESCRIPTION_CHARS_MAX, FoundGitHub, GITHUB_LIST_PATIENCE,
    GITHUB_REPOSITORIES_MAX, GitHubRepository,
};
pub(crate) use github::{
    CloneError, clone_github, found_github, is_cloning_folder, is_reserved_owned_entry,
};
pub use made::NewFolder;
pub(crate) use made::{Unmade, make_project, make_promoted_scratch, new_project, promote_scratch};
pub use scratch::{SCRATCH_FOLDER, ScratchFolder};

pub const OWNED_FOLDER: &str = "lune";

pub const REPOSITORIES_MAX: usize = 512;

pub(crate) const OWNED_ENTRIES_MAX: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    path: Dir,
    name: ProjectName,
}

impl Repository {
    pub fn at(path: Dir) -> Result<Repository, String> {
        let name = ProjectName::of_folder(&path)?;
        Ok(Repository { path, name })
    }

    #[must_use]
    pub fn path(&self) -> &Dir {
        &self.path
    }

    #[must_use]
    pub fn name(&self) -> &ProjectName {
        &self.name
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub repositories: Vec<Repository>,
    pub owned: Option<OwnedFolder>,
    pub unread: Vec<String>,
}

#[must_use]
pub fn owned_folder() -> Option<OwnedFolder> {
    let home = env::var_os("HOME").and_then(|home| fs::canonicalize(home).ok());
    let home = home
        .as_deref()
        .and_then(Path::to_str)
        .map(|home| home.trim_end_matches('/'));
    let named = home.and_then(|home| Dir::parse(&format!("{home}/{OWNED_FOLDER}")).ok())?;
    let led = fs::canonicalize(named.as_str()).ok();
    let led = led
        .as_deref()
        .and_then(Path::to_str)
        .and_then(|led| Dir::parse(led).ok());
    Some(OwnedFolder::of(named, led))
}

pub(crate) fn found() -> Found {
    let mut unread = Vec::new();
    let owned = match owned() {
        Ok(Owned {
            folders,
            left_out,
            reserved,
        }) => {
            for name in reserved {
                unread.push(format!(
                    "~/{OWNED_FOLDER}: skipping reserved directory {name}"
                ));
            }
            if left_out > 0 {
                let left = format!("~/{OWNED_FOLDER}: left out {left_out} folders lune can't name");
                unread.push(left);
            }
            folders
        }
        Err(why) => {
            unread.push(why);
            Vec::new()
        }
    };
    let visited = match zoxide::visited() {
        Ok(visited) => visited,
        Err(why) => {
            unread.push(format!(
                "{why}, so only the clones in ~/{OWNED_FOLDER} are listed"
            ));
            Vec::new()
        }
    };
    let folders = owned.into_iter().chain(visited);
    let Roots {
        repositories,
        unnamed,
        cut,
    } = roots(folders, spot::bare_in);
    if unnamed > 0 {
        unread.push(format!(
            "left out {unnamed} clones whose folder names no project"
        ));
    }
    if cut {
        unread.push(format!(
            "listed the first {REPOSITORIES_MAX} clones, and no more"
        ));
    }
    assert!(
        repositories.len() <= REPOSITORIES_MAX,
        "roots stops at REPOSITORIES_MAX"
    );
    Found {
        repositories,
        owned: owned_folder(),
        unread,
    }
}

struct Owned {
    folders: Vec<Dir>,
    left_out: usize,
    reserved: Vec<String>,
}

fn owned() -> Result<Owned, String> {
    let Some(home) = env::var_os("HOME").filter(|home| Path::new(home).is_absolute()) else {
        return Err(format!(
            "HOME is not set to an absolute path, so no clone in ~/{OWNED_FOLDER} is listed"
        ));
    };
    let folder = Path::new(&home).join(OWNED_FOLDER);
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Owned {
                folders: Vec::new(),
                left_out: 0,
                reserved: Vec::new(),
            });
        }
        Err(error) => return Err(format!("{}: {error}", folder.display())),
    };
    let (mut folders, mut left_out, mut reserved) = (Vec::new(), 0, Vec::new());
    for entry in entries {
        let Ok(entry) = entry else {
            left_out += 1;
            continue;
        };
        if let Some(name) = entry.file_name().to_str() {
            if is_cloning_folder(name) || scratch::is_scratch_folder(name) {
                continue;
            }
            if is_reserved_owned_entry(name) {
                reserved.push(name.to_owned());
                continue;
            }
        }
        let named = entry.path();
        let named = named.to_str();
        let Some(path) = named.and_then(|path| Dir::parse(path).ok()) else {
            left_out += 1;
            continue;
        };
        if !spot::bare_in(Path::new(path.as_str())) {
            continue;
        }
        if folders.len() == OWNED_ENTRIES_MAX {
            left_out += 1;
            continue;
        }
        folders.push(path);
    }
    folders.sort_by(|one, other| one.as_str().cmp(other.as_str()));
    reserved.sort();
    assert!(
        folders.len() <= OWNED_ENTRIES_MAX,
        "~/lune's folders stop at OWNED_ENTRIES_MAX"
    );
    Ok(Owned {
        folders,
        left_out,
        reserved,
    })
}

struct Roots {
    repositories: Vec<Repository>,
    unnamed: usize,
    cut: bool,
}

fn roots(folders: impl IntoIterator<Item = Dir>, bare: fn(&Path) -> bool) -> Roots {
    let mut rooted: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut seen = BTreeSet::new();
    let (mut repositories, mut unnamed) = (Vec::new(), 0);
    for folder in folders {
        let Some(root) = root_of(Path::new(folder.as_str()), bare, &mut rooted) else {
            continue;
        };
        let root = fs::canonicalize(&root).unwrap_or(root);
        let path = root.to_str().map(Dir::parse_normalized);
        let Some(Ok(repository)) = path.map(|path| path.and_then(Repository::at)) else {
            unnamed += 1;
            continue;
        };
        if !seen.insert(repository.path.clone()) {
            continue;
        }
        if repositories.len() == REPOSITORIES_MAX {
            return Roots {
                repositories,
                unnamed,
                cut: true,
            };
        }
        repositories.push(repository);
    }
    assert_eq!(repositories.len(), seen.len(), "each root is listed once");
    Roots {
        repositories,
        unnamed,
        cut: false,
    }
}

fn root_of(
    folder: &Path,
    bare: fn(&Path) -> bool,
    rooted: &mut HashMap<PathBuf, Option<PathBuf>>,
) -> Option<PathBuf> {
    let mut walked = Vec::new();
    let mut root = None;
    for above in folder.ancestors() {
        if let Some(known) = rooted.get(above) {
            root.clone_from(known);
            break;
        }
        walked.push(above.to_path_buf());
        if bare(above) {
            root = Some(above.to_path_buf());
            break;
        }
    }
    for walked in walked {
        rooted.insert(walked, root.clone());
    }
    if let Some(root) = &root {
        assert!(
            folder.starts_with(root),
            "{} is in its root {}",
            folder.display(),
            root.display()
        );
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory(path: &str) -> Dir {
        Dir::parse(path).unwrap()
    }

    fn repository(path: &str) -> Repository {
        Repository::at(Dir::parse(path).unwrap()).unwrap()
    }

    fn bare(folder: &Path) -> bool {
        let roots = [
            "/home/you/lune/app",
            "/home/you/Work/api",
            "/srv/cdk",
            "/srv/-dash",
        ];
        roots
            .into_iter()
            .chain(["/srv/odd "])
            .any(|root| Path::new(root) == folder)
    }

    #[test]
    fn a_folder_in_a_clone_wt_made_stands_for_its_root_listed_once_in_the_order_seen() {
        let folders = [
            "/home/you/lune/app",
            "/home/you/Work/api/main/src",
            "/home/you/notes",
            "/home/you/Work/api",
            "/srv/cdk",
            "/home/you/Work/api/fix",
            "/srv/-dash/main",
            "/srv/odd /main",
        ];
        let Roots {
            repositories,
            unnamed,
            cut,
        } = roots(folders.map(directory), bare);
        let listed = [
            repository("/home/you/lune/app"),
            repository("/home/you/Work/api"),
            repository("/srv/cdk"),
            repository("/srv/-dash"),
        ];
        assert_eq!(repositories, listed);
        assert_eq!(
            repositories[3].name().as_str(),
            "-dash",
            "a project may start with -"
        );
        assert_eq!(
            (unnamed, cut),
            (1, false),
            "a name ending in a space names no project"
        );
    }

    #[test]
    fn a_clone_reached_through_a_link_is_listed_where_it_is() {
        let scratch = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(scratch.path()).unwrap().join("real");
        fs::create_dir_all(real.join("app").join(".bare")).unwrap();
        fs::create_dir_all(real.join("app").join("main")).unwrap();
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let through = [link.join("app").join("main"), real.join("app")];
        let through = through.map(|it| directory(it.to_str().unwrap()));
        let Roots { repositories, .. } = roots(through, spot::bare_in);
        assert_eq!(
            repositories,
            [repository(real.join("app").to_str().unwrap())]
        );
    }

    #[test]
    fn the_clones_listed_stop_at_their_most() {
        let every = |_: &Path| true;
        let folders = (0..=REPOSITORIES_MAX).map(|at| directory(&format!("/w/c{at}")));
        let Roots {
            repositories,
            unnamed,
            cut,
        } = roots(folders, every);
        assert_eq!(
            (repositories.len(), unnamed, cut),
            (REPOSITORIES_MAX, 0, true)
        );
    }
}

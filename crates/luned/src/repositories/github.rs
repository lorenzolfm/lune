use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::projects::{Dir, NAME_CHARS_MAX, PROJECTS_MAX, ProjectName};
use lune_protocol::github::{NameWithOwner, OWNER_BYTES_MAX, is_owner};
use serde::Deserialize;
use wt::repo::Repo;

use crate::git::{self, Git, NamedBranch, Symbolic};
use crate::repositories::OWNED_FOLDER;
use crate::{Directory, links, program};

pub const GITHUB_REPOSITORIES_MAX: usize = 1024;

pub const DESCRIPTION_CHARS_MAX: usize = 200;

pub const GITHUB_LIST_PATIENCE: Duration = Duration::from_secs(30);

pub const CLONE_PATIENCE: Duration = Duration::from_secs(200);

const GITHUB_LIST_DEADLINE_MAX: Duration = Duration::from_secs(25);

const GH_STEP_MAX: Duration = Duration::from_secs(15);

const CLONE_DURATION_MAX: Duration = Duration::from_secs(180);

const GIT_STEP_MAX: Duration = Duration::from_secs(60);

const ORGS_MAX: usize = 64;

const ORGS_LINES_MAX: usize = 1024;

const PER_OWNER_REPOSITORIES_MAX: usize = 200;

const DESCRIPTION_INPUT_CHARS_MAX: usize = 4096;

const LOCAL_DIRS_MAX: usize = PROJECTS_MAX + super::REPOSITORIES_MAX + super::OWNED_ENTRIES_MAX;

const REMOTE_LINES_MAX: usize = 256;

const SSH_HOSTS_MAX: usize = 256;

const WORKERS_MAX: usize = 4;

const _: () = assert!(GITHUB_REPOSITORIES_MAX > 0);
const _: () = assert!(DESCRIPTION_CHARS_MAX > 0);
const _: () = assert!(DESCRIPTION_INPUT_CHARS_MAX >= DESCRIPTION_CHARS_MAX);
const _: () = assert!(ORGS_MAX > 0);
const _: () = assert!(ORGS_LINES_MAX >= ORGS_MAX);
const _: () = assert!(PER_OWNER_REPOSITORIES_MAX > 0);
const _: () = assert!(PER_OWNER_REPOSITORIES_MAX <= GITHUB_REPOSITORIES_MAX);
const _: () = assert!(LOCAL_DIRS_MAX > 0);
const _: () = assert!(REMOTE_LINES_MAX > 0);
const _: () = assert!(SSH_HOSTS_MAX > 0);
const _: () = assert!(WORKERS_MAX >= 1);
const _: () = assert!(WORKERS_MAX <= 8);
const _: () = assert!(NAME_CHARS_MAX > OWNER_BYTES_MAX + 1);
const _: () = assert!(GITHUB_LIST_DEADLINE_MAX.as_secs() < GITHUB_LIST_PATIENCE.as_secs());
const _: () = assert!(CLONE_DURATION_MAX.as_secs() < CLONE_PATIENCE.as_secs());
const _: () = assert!(GIT_STEP_MAX.as_secs() <= CLONE_DURATION_MAX.as_secs());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubRepository {
    repository: NameWithOwner,
    folder: ProjectName,
    description: String,
}

impl GitHubRepository {
    #[must_use]
    pub fn new(
        repository: NameWithOwner,
        folder: ProjectName,
        description: &str,
    ) -> GitHubRepository {
        assert!(
            !repository.owner().starts_with('-'),
            "a GitHub repository owner never starts with a dash"
        );
        let cleaned = clean_description(description);
        assert!(
            cleaned.chars().count() <= DESCRIPTION_CHARS_MAX,
            "a GitHub repository description stops at DESCRIPTION_CHARS_MAX"
        );
        GitHubRepository {
            repository,
            folder,
            description: cleaned,
        }
    }

    #[must_use]
    pub fn name_with_owner(&self) -> &NameWithOwner {
        &self.repository
    }

    #[must_use]
    pub fn folder(&self) -> &ProjectName {
        &self.folder
    }

    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    #[must_use]
    pub fn target(&self) -> String {
        format!("~/{OWNED_FOLDER}/{}", self.folder)
    }

    #[must_use]
    pub fn clone_into(&self) -> String {
        format!("clone into ~/{OWNED_FOLDER}/{}", self.folder)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundGitHub {
    pub repositories: Vec<GitHubRepository>,
    pub unread: Vec<String>,
}

#[derive(Deserialize)]
struct RawRepository {
    #[serde(rename = "nameWithOwner")]
    name_with_owner: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ListedRepository {
    repository: NameWithOwner,
    description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedRepositories {
    repositories: Vec<ListedRepository>,
    skipped: usize,
}

struct LocalClones {
    cloned: HashSet<String>,
    unread: Vec<String>,
}

enum GhError {
    NotFound,
    Failed(String),
}

impl GhError {
    fn from_spawn(error: &io::Error) -> GhError {
        if error.kind() == io::ErrorKind::NotFound {
            return GhError::NotFound;
        }
        GhError::Failed(format!("gh: {error}"))
    }

    fn into_string(self) -> String {
        match self {
            GhError::NotFound => "gh is not on the PATH".to_owned(),
            GhError::Failed(why) => why,
        }
    }
}

pub(crate) fn found_github(kept_dirs: &[Dir]) -> Result<FoundGitHub, String> {
    assert!(
        kept_dirs.len() <= PROJECTS_MAX,
        "kept project directories stop at PROJECTS_MAX"
    );
    let deadline = Instant::now() + GITHUB_LIST_DEADLINE_MAX;
    let (user_listed, orgs_listed, local_clones) = thread::scope(|scope| {
        let user = scope.spawn(|| list_repos(None, deadline));
        let orgs = scope.spawn(|| list_orgs(deadline));
        let local = scope.spawn(|| cloned_on_machine(kept_dirs, deadline));
        let user = user
            .join()
            .unwrap_or_else(|_| Err(GhError::Failed("gh repo list did not finish".to_owned())));
        let orgs = orgs
            .join()
            .unwrap_or_else(|_| Err(GhError::Failed("gh org list did not finish".to_owned())));
        let local = local.join().unwrap_or_else(|_| LocalClones {
            cloned: HashSet::new(),
            unread: vec!["reading local clones did not finish".to_owned()],
        });
        (user, orgs, local)
    });

    if matches!(user_listed, Err(GhError::NotFound))
        || matches!(orgs_listed, Err(GhError::NotFound))
    {
        return Err(GhError::NotFound.into_string());
    }

    let LocalClones { cloned, mut unread } = local_clones;
    let mut batches: Vec<Vec<ListedRepository>> = Vec::new();
    let mut first_error: Option<String> = None;
    let mut succeeded = 0_usize;
    let mut skipped = 0_usize;

    match user_listed {
        Ok(parsed) => {
            succeeded += 1;
            skipped += parsed.skipped;
            batches.push(parsed.repositories);
        }
        Err(error) => {
            let why = error.into_string();
            first_error.get_or_insert_with(|| why.clone());
            unread.push(why);
        }
    }

    let orgs = match orgs_listed {
        Ok(orgs) => orgs,
        Err(error) => {
            let why = error.into_string();
            first_error.get_or_insert_with(|| why.clone());
            unread.push(why);
            Vec::new()
        }
    };
    assert!(orgs.len() <= ORGS_MAX, "organizations stop at ORGS_MAX");

    if !orgs.is_empty() {
        let org_results = list_org_repos(&orgs, deadline);
        assert_eq!(
            org_results.len(),
            orgs.len(),
            "each organization yields one listing result"
        );
        for (org, result) in orgs.iter().zip(org_results) {
            match result {
                Ok(parsed) => {
                    succeeded += 1;
                    skipped += parsed.skipped;
                    batches.push(parsed.repositories);
                }
                Err(error) => {
                    let why = format!("gh repo list {org}: {}", error.into_string());
                    first_error.get_or_insert_with(|| why.clone());
                    unread.push(why);
                }
            }
        }
    }

    if succeeded == 0
        && let Some(why) = first_error
    {
        return Err(why);
    }

    let owned_root = owned_root_path();
    let MergedRepositories {
        repositories,
        unnamed,
        cut,
    } = merge_listed(
        batches.into_iter().flatten(),
        &cloned,
        owned_root.as_deref(),
    );
    if skipped > 0 {
        unread.push(format!(
            "left out {skipped} GitHub repositories lune can't read"
        ));
    }
    if unnamed > 0 {
        unread.push(format!(
            "left out {unnamed} GitHub repositories lune can't name a folder for"
        ));
    }
    if cut {
        unread.push(format!(
            "listed the first {GITHUB_REPOSITORIES_MAX} GitHub repositories, and no more"
        ));
    }
    assert!(
        repositories.len() <= GITHUB_REPOSITORIES_MAX,
        "GitHub repositories stop at GITHUB_REPOSITORIES_MAX"
    );
    Ok(FoundGitHub {
        repositories,
        unread,
    })
}

pub(crate) fn clone_github(repository: &NameWithOwner) -> Result<Directory, String> {
    assert!(
        !repository.owner().starts_with('-'),
        "a repository owner never starts with a dash"
    );
    let Some(owned_root) = owned_root_path() else {
        return Err(format!(
            "HOME is not set, so lune cannot clone into ~/{OWNED_FOLDER}"
        ));
    };
    fs::create_dir_all(&owned_root)
        .map_err(|error| format!("{}: {error}", owned_root.display()))?;
    let primary = primary_folder(repository)
        .ok_or_else(|| format!("{repository} names no folder lune can keep"))?;
    let with_owner = owner_folder(repository)
        .ok_or_else(|| format!("{repository} names no folder lune can keep"))?;

    let deadline = Instant::now() + CLONE_DURATION_MAX;
    let container = claim_container(&owned_root, &primary, &with_owner)?;
    match populate_clone(&container, repository, deadline) {
        Ok(worktree) => Ok(worktree),
        Err(why) => match fs::remove_dir_all(&container) {
            Ok(()) => Err(why),
            Err(cleanup) => Err(format!(
                "{why}; cleanup of {} failed: {cleanup}",
                container.display()
            )),
        },
    }
}

fn claim_container(
    owned_root: &Path,
    primary: &ProjectName,
    with_owner: &ProjectName,
) -> Result<PathBuf, String> {
    assert!(owned_root.is_dir(), "owned root exists before claiming");
    assert!(
        !primary.as_str().contains('/'),
        "primary folder name has no path separator"
    );
    assert!(
        !with_owner.as_str().contains('/'),
        "owner-qualified folder name has no path separator"
    );
    let first = owned_root.join(primary.as_str());
    match fs::create_dir(&first) {
        Ok(()) => {
            assert!(
                first.starts_with(owned_root),
                "claimed container stays under owned root"
            );
            assert!(first.is_dir(), "claimed container exists as a directory");
            return Ok(first);
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{}: {error}", first.display())),
    }
    let second = owned_root.join(with_owner.as_str());
    match fs::create_dir(&second) {
        Ok(()) => {
            assert!(
                second.starts_with(owned_root),
                "claimed fallback container stays under owned root"
            );
            assert!(
                second.is_dir(),
                "claimed fallback container exists as a directory"
            );
            Ok(second)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(format!("~/{OWNED_FOLDER}/{with_owner} is already present"))
        }
        Err(error) => Err(format!("{}: {error}", second.display())),
    }
}

fn populate_clone(
    container: &Path,
    repository: &NameWithOwner,
    deadline: Instant,
) -> Result<Directory, String> {
    assert!(container.is_dir(), "clone container exists as a directory");
    assert!(
        !repository.owner().starts_with('-'),
        "a cloned repository owner never starts with a dash"
    );
    let container =
        fs::canonicalize(container).map_err(|error| format!("{}: {error}", container.display()))?;
    assert!(
        container.is_absolute(),
        "canonicalized clone container is absolute"
    );
    let bare_path = container.join(".bare");
    let bare_str = bare_path
        .to_str()
        .ok_or_else(|| format!("{} is no UTF-8 path", bare_path.display()))?
        .to_owned();
    assert!(
        !bare_str.starts_with('-'),
        "bare path never starts with a dash"
    );
    let bare_dir = Directory::parse(bare_str.clone())?;

    let clone_step = remaining_within(deadline, CLONE_DURATION_MAX, "gh repo clone")?;
    let mut gh = Command::new("gh");
    gh.args([
        "repo",
        "clone",
        &repository.to_string(),
        &bare_str,
        "--",
        "--bare",
    ]);
    git::local(&mut gh);
    gh.env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1");
    let ran = program::run_alone(&mut gh, clone_step)
        .map_err(|error| GhError::from_spawn(&error).into_string())?;
    ran.answer()
        .map_err(|why| format!("gh repo clone {repository}: {why}"))?;
    assert!(bare_path.is_dir(), "gh repo clone created .bare directory");

    fs::write(container.join(".git"), "gitdir: ./.bare\n")
        .map_err(|error| format!("{}: {error}", container.join(".git").display()))?;

    let config_step = remaining_within(deadline, GIT_STEP_MAX, "git config")?;
    let mut config = Git::of(&bare_dir, "config");
    config.args(["remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
    config
        .named(std::iter::empty::<&str>())
        .run_alone(config_step)
        .map_err(|error| format!("git config could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git config remote.origin.fetch: {why}"))?;

    let fetch_step = remaining_within(deadline, CLONE_DURATION_MAX, "git fetch origin")?;
    let mut fetch = Git::of(&bare_dir, "fetch");
    fetch.args(["origin", "--prune"]);
    fetch
        .named(std::iter::empty::<&str>())
        .run_alone(fetch_step)
        .map_err(|error| format!("git fetch could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git fetch origin: {why}"))?;

    let head_step = remaining_within(deadline, GIT_STEP_MAX, "reading HEAD")?;
    let default = git::pointed(
        |command| Git::of(&bare_dir, command),
        Symbolic::Head,
        head_step,
    )?
    .unwrap_or_else(|| "main".to_owned());
    let branch_step = remaining_within(deadline, GIT_STEP_MAX, "git check-ref-format")?;
    let branch = NamedBranch::parse_of(&bare_dir, &default, branch_step)?.ok_or_else(|| {
        format!("the HEAD of origin is {default}, and it is not a valid branch name")
    })?;
    let point_step = remaining_within(deadline, GIT_STEP_MAX, "pointing origin/HEAD")?;
    git::point(
        |command| Git::of(&bare_dir, command),
        Symbolic::RemoteHead("origin"),
        &branch,
        point_step,
    )?;

    let repo =
        Repo::discover(Some(&container)).map_err(|error| format!("wt discover: {error:#}"))?;
    wt::cmd::init::run(&repo).map_err(|error| format!("wt init: {error:#}"))?;

    let refs_step = remaining_within(deadline, GIT_STEP_MAX, "git for-each-ref")?;
    let mut refs = Git::of(&bare_dir, "for-each-ref");
    refs.arg("--count=1");
    let empty = refs
        .run(refs_step)
        .map_err(|error| format!("git for-each-ref could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git for-each-ref: {why}"))?
        .is_empty();

    let subfolder = branch.as_str().replace('/', "-");
    assert!(!subfolder.is_empty(), "worktree subfolder is non-empty");
    assert!(
        !subfolder.starts_with('-'),
        "worktree subfolder never starts with a dash"
    );
    assert_ne!(
        subfolder, ".bare",
        "worktree subfolder never collides with .bare"
    );
    assert_ne!(
        subfolder, ".git",
        "worktree subfolder never collides with .git"
    );
    let worktree_path = container.join(&subfolder);
    let worktree_dir = worktree_path
        .to_str()
        .ok_or_else(|| format!("{} is no UTF-8 path", worktree_path.display()))?
        .to_owned();

    let worktree_step = remaining_within(deadline, GIT_STEP_MAX, "git worktree add")?;
    let mut worktree = Git::of(&bare_dir, "worktree");
    worktree.arg("add");
    let ran = if empty {
        worktree.orphan_branch(&branch);
        worktree
            .named([worktree_dir.as_str()])
            .run_alone(worktree_step)
    } else {
        worktree
            .named([worktree_dir.as_str(), branch.as_str()])
            .run_alone(worktree_step)
    };
    ran.map_err(|error| format!("git worktree add could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git worktree add: {why}"))?;
    assert!(
        worktree_path.is_dir(),
        "git worktree add created the target worktree directory"
    );

    Directory::parse(worktree_dir)
}

type OrgRepositories = Result<ParsedRepositories, GhError>;

fn list_org_repos(orgs: &[String], deadline: Instant) -> Vec<OrgRepositories> {
    assert!(orgs.len() <= ORGS_MAX, "organizations stop at ORGS_MAX");
    let workers = orgs.len().min(WORKERS_MAX);
    assert!(workers <= WORKERS_MAX, "workers stop at WORKERS_MAX");
    let next = Mutex::new(0_usize);
    let results: Mutex<Vec<Option<OrgRepositories>>> =
        Mutex::new((0..orgs.len()).map(|_| None).collect());

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                for _ in 0..orgs.len() {
                    let index = {
                        let mut guard = next.lock().unwrap_or_else(PoisonError::into_inner);
                        let at = *guard;
                        if at < orgs.len() {
                            *guard = at + 1;
                            at
                        } else {
                            return;
                        }
                    };
                    let listed = list_repos(Some(&orgs[index]), deadline);
                    let mut out = results.lock().unwrap_or_else(PoisonError::into_inner);
                    out[index] = Some(listed);
                }
            });
        }
    });

    let results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    let listed: Vec<OrgRepositories> = results
        .into_iter()
        .map(|slot| {
            slot.unwrap_or_else(|| Err(GhError::Failed("gh repo list did not finish".to_owned())))
        })
        .collect();
    assert_eq!(
        listed.len(),
        orgs.len(),
        "org listing results match the org count"
    );
    listed
}

fn remaining_within(
    deadline: Instant,
    step_max: Duration,
    label: &str,
) -> Result<Duration, String> {
    assert!(!step_max.is_zero(), "step duration limit must be positive");
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(format!("{label} did not answer in time"));
    }
    let limit = left.min(step_max);
    assert!(!limit.is_zero(), "remaining duration is positive");
    assert!(limit <= step_max, "remaining duration stops at step_max");
    Ok(limit)
}

fn remaining(deadline: Instant) -> Result<Duration, GhError> {
    remaining_within(deadline, GH_STEP_MAX, "gh").map_err(GhError::Failed)
}

fn list_orgs(deadline: Instant) -> Result<Vec<String>, GhError> {
    let limit = remaining(deadline)?;
    let max_arg = ORGS_MAX.to_string();
    let mut gh = Command::new("gh");
    gh.args(["org", "list", "--limit", &max_arg]);
    git::local(&mut gh);
    gh.env("GH_PROMPT_DISABLED", "1");
    let ran = program::run(&mut gh, limit).map_err(|error| GhError::from_spawn(&error))?;
    let said = ran
        .answer()
        .map_err(|why| GhError::Failed(format!("gh org list: {why}")))?;
    let orgs = parse_orgs(&said);
    assert!(orgs.len() <= ORGS_MAX, "organizations stop at ORGS_MAX");
    Ok(orgs)
}

fn list_repos(owner: Option<&str>, deadline: Instant) -> Result<ParsedRepositories, GhError> {
    let limit = remaining(deadline)?;
    let max_arg = PER_OWNER_REPOSITORIES_MAX.to_string();
    let mut gh = Command::new("gh");
    gh.args(["repo", "list"]);
    if let Some(owner) = owner {
        assert!(
            !owner.starts_with('-'),
            "an organization name never starts with a dash"
        );
        gh.arg(owner);
    }
    gh.args(["--limit", &max_arg, "--json", "nameWithOwner,description"]);
    git::local(&mut gh);
    gh.env("GH_PROMPT_DISABLED", "1");
    let ran = program::run(&mut gh, limit).map_err(|error| GhError::from_spawn(&error))?;
    let said = ran
        .answer()
        .map_err(|why| GhError::Failed(format!("gh repo list: {why}")))?;
    parse_repos(&said).map_err(GhError::Failed)
}

fn parse_orgs(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut seen = HashSet::new();
    let mut orgs = Vec::new();
    for line in text.lines().take(ORGS_LINES_MAX) {
        let org = line.trim();
        if !is_owner(org) {
            continue;
        }
        if !seen.insert(org.to_ascii_lowercase()) {
            continue;
        }
        if orgs.len() < ORGS_MAX {
            orgs.push(org.to_owned());
        } else {
            break;
        }
    }
    assert!(orgs.len() <= ORGS_MAX, "organizations stop at ORGS_MAX");
    assert!(
        orgs.len() <= seen.len(),
        "parsed organizations never outnumber unique seen keys"
    );
    orgs
}

fn parse_repos(bytes: &[u8]) -> Result<ParsedRepositories, String> {
    let raw: Vec<RawRepository> =
        serde_json::from_slice(bytes).map_err(|error| format!("gh repo list: {error}"))?;
    let mut repositories = Vec::with_capacity(raw.len().min(PER_OWNER_REPOSITORIES_MAX));
    let mut skipped = 0_usize;
    for entry in raw.into_iter().take(PER_OWNER_REPOSITORIES_MAX) {
        let Some((owner, name)) = entry.name_with_owner.split_once('/') else {
            skipped += 1;
            continue;
        };
        let Ok(repository) = NameWithOwner::parse(owner, name) else {
            skipped += 1;
            continue;
        };
        let description = entry
            .description
            .as_deref()
            .map(clean_description)
            .unwrap_or_default();
        repositories.push(ListedRepository {
            repository,
            description,
        });
    }
    assert!(
        repositories.len() <= PER_OWNER_REPOSITORIES_MAX,
        "parsed repositories per owner stop at PER_OWNER_REPOSITORIES_MAX"
    );
    assert!(
        repositories.len() + skipped <= PER_OWNER_REPOSITORIES_MAX,
        "accounted entries stop at PER_OWNER_REPOSITORIES_MAX"
    );
    Ok(ParsedRepositories {
        repositories,
        skipped,
    })
}

fn clean_description(text: &str) -> String {
    let mut out = String::new();
    let mut chars = 0_usize;
    let mut space = false;
    for c in text.chars().take(DESCRIPTION_INPUT_CHARS_MAX) {
        if c.is_whitespace() || c.is_control() {
            if !out.is_empty() {
                space = true;
            }
            continue;
        }
        if space {
            if chars + 1 < DESCRIPTION_CHARS_MAX {
                out.push(' ');
                chars += 1;
                space = false;
            } else {
                break;
            }
        }
        if chars < DESCRIPTION_CHARS_MAX {
            out.push(c);
            chars += 1;
        } else {
            break;
        }
    }
    assert_eq!(
        out.chars().count(),
        chars,
        "cleaned description char counter matches output"
    );
    assert!(
        chars <= DESCRIPTION_CHARS_MAX,
        "cleaned description stops at DESCRIPTION_CHARS_MAX"
    );
    assert!(
        !out.starts_with(' '),
        "cleaned description has no leading space"
    );
    assert!(
        !out.ends_with(' '),
        "cleaned description has no trailing space"
    );
    out
}

fn cloned_on_machine(kept_dirs: &[Dir], deadline: Instant) -> LocalClones {
    assert!(
        kept_dirs.len() <= PROJECTS_MAX,
        "kept project directories stop at PROJECTS_MAX"
    );
    let mut dirs = BTreeSet::new();
    let mut unread = Vec::new();
    for dir in kept_dirs {
        dirs.insert(dir.as_str().to_owned());
    }
    for repository in super::found().repositories {
        dirs.insert(repository.path().as_str().to_owned());
    }
    if let Some(owned) = owned_root_path() {
        match fs::read_dir(&owned) {
            Ok(entries) => {
                let mut unreadable_entries = 0_usize;
                for entry in entries.take(super::OWNED_ENTRIES_MAX) {
                    let Ok(entry) = entry else {
                        unreadable_entries += 1;
                        continue;
                    };
                    match entry.file_type() {
                        Ok(kind) if kind.is_dir() => {
                            if let Some(path) = entry.path().to_str() {
                                dirs.insert(path.to_owned());
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            unreadable_entries += 1;
                        }
                    }
                }
                if unreadable_entries > 0 {
                    unread.push(format!(
                        "~/{OWNED_FOLDER}: could not read {unreadable_entries} entries while checking local clones"
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => unread.push(format!("{}: {error}", owned.display())),
        }
    }
    let mut ssh_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut cloned = HashSet::new();
    let mut unreadable_remotes = 0_usize;
    let mut timed_out = false;
    for dir in dirs.into_iter().take(LOCAL_DIRS_MAX) {
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        match links::remotes(&dir) {
            Ok(Some(listed)) => {
                collect_remote_repos(&listed, &mut cloned, |host| {
                    if let Some(cached) = ssh_cache.get(host) {
                        return cached.clone();
                    }
                    let resolved = links::ssh_host(host);
                    if ssh_cache.len() < SSH_HOSTS_MAX {
                        ssh_cache.insert(host.to_owned(), resolved.clone());
                    }
                    resolved
                });
            }
            Ok(None) => {}
            Err(_) => {
                unreadable_remotes += 1;
            }
        }
    }
    assert!(
        ssh_cache.len() <= SSH_HOSTS_MAX,
        "cached SSH hosts stop at SSH_HOSTS_MAX"
    );
    if unreadable_remotes > 0 {
        unread.push(format!(
            "could not read remotes of {unreadable_remotes} local clones"
        ));
    }
    if timed_out {
        unread.push(
            "checking local clones hit the deadline, so some already-cloned repositories may appear"
                .to_owned(),
        );
    }
    LocalClones { cloned, unread }
}

fn collect_remote_repos(
    listed: &str,
    into: &mut HashSet<String>,
    mut ssh_host: impl FnMut(&str) -> Option<String>,
) {
    let before = into.len();
    for line in listed.lines().take(REMOTE_LINES_MAX) {
        let Some((key, url)) = line.split_once(' ') else {
            continue;
        };
        if key
            .strip_prefix("remote.")
            .and_then(|rest| rest.strip_suffix(".url"))
            .is_none()
        {
            continue;
        }
        if let Some(repository) = links::github_repository_of(url.trim(), &mut ssh_host) {
            into.insert(repo_key(&repository));
        }
    }
    assert!(
        into.len() >= before,
        "collecting remotes never removes previously found repositories"
    );
}

fn repo_key(repository: &NameWithOwner) -> String {
    format!("{}/{}", repository.owner(), repository.name()).to_ascii_lowercase()
}

struct MergedRepositories {
    repositories: Vec<GitHubRepository>,
    unnamed: usize,
    cut: bool,
}

fn merge_listed(
    listed: impl IntoIterator<Item = ListedRepository>,
    cloned: &HashSet<String>,
    owned_root: Option<&Path>,
) -> MergedRepositories {
    let mut seen = HashSet::new();
    let mut repositories = Vec::new();
    let mut unnamed = 0_usize;
    let mut cut = false;
    for entry in listed {
        let key = repo_key(&entry.repository);
        if cloned.contains(&key) || !seen.insert(key) {
            continue;
        }
        let Some(folder) = target_folder(&entry.repository, owned_root) else {
            unnamed += 1;
            continue;
        };
        if repositories.len() < GITHUB_REPOSITORIES_MAX {
            repositories.push(GitHubRepository::new(
                entry.repository,
                folder,
                &entry.description,
            ));
        } else {
            cut = true;
            break;
        }
    }
    assert!(
        repositories.len() <= GITHUB_REPOSITORIES_MAX,
        "merged GitHub repositories stop at GITHUB_REPOSITORIES_MAX"
    );
    assert!(
        repositories.len() <= seen.len(),
        "merged GitHub repositories never outnumber deduplicated keys"
    );
    MergedRepositories {
        repositories,
        unnamed,
        cut,
    }
}

fn target_folder(repository: &NameWithOwner, owned_root: Option<&Path>) -> Option<ProjectName> {
    let primary = primary_folder(repository)?;
    let taken = owned_root.is_some_and(|root| root.join(primary.as_str()).exists());
    if taken {
        owner_folder(repository)
    } else {
        Some(primary)
    }
}

fn primary_folder(repository: &NameWithOwner) -> Option<ProjectName> {
    let name = repository.name();
    assert!(name.is_ascii(), "a GitHub repository name is ASCII");
    let end = name.len().min(NAME_CHARS_MAX);
    assert!(end <= name.len(), "primary folder slice stays in bounds");
    ProjectName::parse(&name[..end]).ok()
}

fn owner_folder(repository: &NameWithOwner) -> Option<ProjectName> {
    let owner = repository.owner();
    let name = repository.name();
    assert!(owner.is_ascii(), "a GitHub owner is ASCII");
    assert!(name.is_ascii(), "a GitHub repository name is ASCII");
    let suffix = format!("-{owner}");
    assert!(
        suffix.len() < NAME_CHARS_MAX,
        "owner suffix leaves room for at least one character of the repository name"
    );
    let head_max = NAME_CHARS_MAX - suffix.len();
    assert!(
        head_max > 0,
        "owner-qualified folder keeps a non-empty head"
    );
    let head = &name[..name.len().min(head_max)];
    assert!(
        head.len() + suffix.len() <= NAME_CHARS_MAX,
        "owner-qualified folder fits within NAME_CHARS_MAX"
    );
    ProjectName::parse(&format!("{head}{suffix}")).ok()
}

fn owned_root_path() -> Option<PathBuf> {
    let home = env::var_os("HOME")?;
    Some(Path::new(&home).join(OWNED_FOLDER))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    fn nwo(owner: &str, name: &str) -> NameWithOwner {
        NameWithOwner::parse(owner, name).unwrap()
    }

    #[test]
    fn orgs_are_parsed_deduplicated_and_bounded() {
        let raw = b"cashubtc\n\n-bad\nCashuBTC\nfloripasat\nbad/org\n...\nvalid.org\n";
        assert_eq!(parse_orgs(raw), ["cashubtc", "floripasat", "valid.org"]);

        let mut many = String::new();
        for i in 0..=ORGS_MAX {
            writeln!(many, "org-{i}").unwrap();
        }
        assert_eq!(parse_orgs(many.as_bytes()).len(), ORGS_MAX);
    }

    #[test]
    fn repos_json_filters_invalid_counts_skipped_and_cleans_descriptions() {
        let json = br#"[
            {"nameWithOwner": "cashubtc/cdk", "description": "  Cashu\n\tDev   Kit  "},
            {"nameWithOwner": "lorenzolfm/lune", "description": null},
            {"nameWithOwner": "-flag/bad", "description": "nope"},
            {"nameWithOwner": "not-a-repo", "description": "nope"}
        ]"#;
        let parsed = parse_repos(json).unwrap();
        assert_eq!(
            parsed,
            ParsedRepositories {
                repositories: vec![
                    ListedRepository {
                        repository: nwo("cashubtc", "cdk"),
                        description: "Cashu Dev Kit".to_owned(),
                    },
                    ListedRepository {
                        repository: nwo("lorenzolfm", "lune"),
                        description: String::new(),
                    },
                ],
                skipped: 2,
            }
        );

        let many: Vec<String> = (0..=PER_OWNER_REPOSITORIES_MAX)
            .map(|i| format!(r#"{{"nameWithOwner":"o/r{i}","description":null}}"#))
            .collect();
        let json = format!("[{}]", many.join(","));
        let parsed = parse_repos(json.as_bytes()).unwrap();
        assert_eq!(parsed.repositories.len(), PER_OWNER_REPOSITORIES_MAX);
        assert_eq!(parsed.skipped, 0);
    }

    #[test]
    fn clean_description_bounds_long_whitespace_and_content() {
        let padded = format!("{}hello", " ".repeat(DESCRIPTION_INPUT_CHARS_MAX + 50));
        assert_eq!(clean_description(&padded), "");

        let long = format!("{} world", "a".repeat(DESCRIPTION_CHARS_MAX - 1));
        let cleaned = clean_description(&long);
        assert_eq!(cleaned.chars().count(), DESCRIPTION_CHARS_MAX - 1);
        assert!(!cleaned.ends_with(' '));
    }

    #[test]
    fn merge_skips_cloned_deduplicates_and_picks_owner_suffix_on_collision() {
        let owned = tempfile::tempdir().unwrap();
        fs::create_dir(owned.path().join("cdk")).unwrap();

        let listed = [
            ListedRepository {
                repository: nwo("lorenzolfm", "lune"),
                description: "already cloned".to_owned(),
            },
            ListedRepository {
                repository: nwo("cashubtc", "cdk"),
                description: "Cashu".to_owned(),
            },
            ListedRepository {
                repository: nwo("CashuBTC", "CDK"),
                description: "duplicate".to_owned(),
            },
            ListedRepository {
                repository: nwo("getfloresta", "Floresta"),
                description: "Bitcoin".to_owned(),
            },
        ];
        let cloned = HashSet::from(["lorenzolfm/lune".to_owned()]);
        let merged = merge_listed(listed, &cloned, Some(owned.path()));
        assert_eq!((merged.unnamed, merged.cut), (0, false));
        assert_eq!(merged.repositories.len(), 2);
        assert_eq!(
            merged.repositories[0].name_with_owner(),
            &nwo("cashubtc", "cdk")
        );
        assert_eq!(merged.repositories[0].folder().as_str(), "cdk-cashubtc");
        assert_eq!(
            merged.repositories[0].clone_into(),
            "clone into ~/lune/cdk-cashubtc"
        );
        assert_eq!(
            merged.repositories[1].name_with_owner(),
            &nwo("getfloresta", "Floresta")
        );
        assert_eq!(merged.repositories[1].folder().as_str(), "Floresta");
        assert_eq!(
            merged.repositories[1].clone_into(),
            "clone into ~/lune/Floresta"
        );
    }

    #[test]
    fn long_repo_and_owner_names_fit_within_project_name_limit() {
        let long_name = "a".repeat(80);
        let long_owner = "o".repeat(OWNER_BYTES_MAX);
        let repo = nwo(&long_owner, &long_name);
        let primary = primary_folder(&repo).unwrap();
        assert_eq!(primary.as_str().len(), NAME_CHARS_MAX);
        let with_owner = owner_folder(&repo).unwrap();
        assert_eq!(with_owner.as_str().len(), NAME_CHARS_MAX);
        assert!(with_owner.as_str().ends_with(&format!("-{long_owner}")));
    }

    #[test]
    fn remote_urls_mark_github_repositories_as_cloned() {
        let listed = "remote.origin.url git@github.com:lorenzolfm/cdk.git\n\
                      remote.upstream.url https://github.com/CashuBTC/CDK\n\
                      remote.lab.url git@gitlab.com:o/other.git\n";
        let mut cloned = HashSet::new();
        collect_remote_repos(listed, &mut cloned, |_| None);
        assert!(cloned.contains("lorenzolfm/cdk"));
        assert!(cloned.contains("cashubtc/cdk"));
        assert_eq!(cloned.len(), 2);
    }

    #[test]
    fn merge_caps_at_github_repositories_max() {
        let many = (0..=GITHUB_REPOSITORIES_MAX).map(|i| ListedRepository {
            repository: nwo("o", &format!("r{i}")),
            description: String::new(),
        });
        let merged = merge_listed(many, &HashSet::new(), None);
        assert_eq!(
            (merged.repositories.len(), merged.unnamed, merged.cut),
            (GITHUB_REPOSITORIES_MAX, 0, true)
        );
    }

    #[test]
    fn claim_container_falls_back_to_owner_folder_and_refuses_when_both_exist() {
        let owned = tempfile::tempdir().unwrap();
        let primary = ProjectName::parse("cdk").unwrap();
        let with_owner = ProjectName::parse("cdk-cashubtc").unwrap();

        let first = claim_container(owned.path(), &primary, &with_owner).unwrap();
        assert_eq!(first, owned.path().join("cdk"));
        let second = claim_container(owned.path(), &primary, &with_owner).unwrap();
        assert_eq!(second, owned.path().join("cdk-cashubtc"));
        let refused = claim_container(owned.path(), &primary, &with_owner).unwrap_err();
        assert!(refused.contains("already present"), "{refused}");
    }

    #[test]
    fn expired_deadline_stops_local_clone_scan_and_reports_unread() {
        let kept = [Dir::parse("/tmp").unwrap()];
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let result = cloned_on_machine(&kept, expired);
        assert!(
            result.unread.iter().any(|note| note.contains("deadline")),
            "{:?}",
            result.unread
        );
    }
}

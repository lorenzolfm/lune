use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::projects::{Dir, NAME_CHARS_MAX, ProjectName};
use lune_protocol::github::NameWithOwner;
use serde::Deserialize;
use wt::repo::Repo;

use crate::git::{self, Git, NamedBranch, Symbolic};
use crate::repositories::OWNED_FOLDER;
use crate::{Directory, links, program};

pub const GITHUB_REPOSITORIES_MAX: usize = 1024;

pub const DESCRIPTION_CHARS_MAX: usize = 200;

pub const GITHUB_LIST_PATIENCE: Duration = Duration::from_secs(30);

pub const CLONE_PATIENCE: Duration = Duration::from_secs(200);

const GITHUB_LIST_DEADLINE: Duration = Duration::from_secs(25);

const GH_STEP_LIMIT: Duration = Duration::from_secs(15);

const CLONE_LIMIT: Duration = Duration::from_secs(180);

const GIT_STEP_LIMIT: Duration = Duration::from_secs(60);

const ORGS_MAX: usize = 64;

const PER_OWNER_LIMIT: &str = "200";

const ORGS_LIMIT: &str = "100";

const WORKERS_MAX: usize = 4;

const OWNER_BYTES_MAX: usize = 39;

const _: () = assert!(GITHUB_REPOSITORIES_MAX > 0);
const _: () = assert!(DESCRIPTION_CHARS_MAX > 0);
const _: () = assert!(ORGS_MAX > 0);
const _: () = assert!(WORKERS_MAX >= 1 && WORKERS_MAX <= 8);
const _: () = assert!(NAME_CHARS_MAX > OWNER_BYTES_MAX + 1);
const _: () = assert!(GITHUB_LIST_DEADLINE.as_secs() < GITHUB_LIST_PATIENCE.as_secs());
const _: () = assert!(CLONE_LIMIT.as_secs() < CLONE_PATIENCE.as_secs());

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
        GitHubRepository {
            repository,
            folder,
            description: clean_description(description),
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
struct Listed {
    repository: NameWithOwner,
    description: String,
}

enum GhError {
    NotFound,
    Failed(String),
}

impl GhError {
    fn into_string(self) -> String {
        match self {
            GhError::NotFound => "gh is not on the PATH".to_owned(),
            GhError::Failed(why) => why,
        }
    }
}

pub(crate) fn found_github(kept_dirs: &[Dir]) -> Result<FoundGitHub, String> {
    let deadline = Instant::now() + GITHUB_LIST_DEADLINE;
    let (user_listed, orgs_listed, cloned) = thread::scope(|scope| {
        let user = scope.spawn(|| list_repos(None, deadline));
        let orgs = scope.spawn(|| list_orgs(deadline));
        let local = scope.spawn(|| cloned_on_machine(kept_dirs));
        let user = user
            .join()
            .unwrap_or_else(|_| Err(GhError::Failed("gh repo list did not finish".to_owned())));
        let orgs = orgs
            .join()
            .unwrap_or_else(|_| Err(GhError::Failed("gh org list did not finish".to_owned())));
        let local = local.join().unwrap_or_default();
        (user, orgs, local)
    });

    if matches!(user_listed, Err(GhError::NotFound))
        || matches!(orgs_listed, Err(GhError::NotFound))
    {
        return Err(GhError::NotFound.into_string());
    }

    let mut unread = Vec::new();
    let mut batches: Vec<Vec<Listed>> = Vec::new();
    let mut first_error: Option<String> = None;
    let mut succeeded = 0_usize;

    match user_listed {
        Ok(repos) => {
            succeeded += 1;
            batches.push(repos);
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

    if !orgs.is_empty() {
        let org_results = list_org_repos(&orgs, deadline);
        for (org, result) in orgs.iter().zip(org_results) {
            match result {
                Ok(repos) => {
                    succeeded += 1;
                    batches.push(repos);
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
    let Merged {
        repositories,
        unnamed,
        cut,
    } = merge_listed(
        batches.into_iter().flatten(),
        &cloned,
        owned_root.as_deref(),
    );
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
    if repository.owner().starts_with('-') {
        return Err(format!("{repository} names no repository lune can clone"));
    }
    let Some(owned_root) = owned_root_path() else {
        return Err(format!(
            "HOME is not set, so lune cannot clone into ~/{OWNED_FOLDER}"
        ));
    };
    fs::create_dir_all(&owned_root)
        .map_err(|error| format!("{}: {error}", owned_root.display()))?;
    let primary = primary_folder(repository.name())
        .ok_or_else(|| format!("{repository} names no folder lune can keep"))?;
    let with_owner = owner_folder(repository)
        .ok_or_else(|| format!("{repository} names no folder lune can keep"))?;

    let container = claim_container(&owned_root, &primary, &with_owner)?;
    match populate_clone(&container, repository) {
        Ok(worktree) => Ok(worktree),
        Err(why) => {
            let _ = fs::remove_dir_all(&container);
            Err(why)
        }
    }
}

fn claim_container(
    owned_root: &Path,
    primary: &ProjectName,
    with_owner: &ProjectName,
) -> Result<PathBuf, String> {
    let first = owned_root.join(primary.as_str());
    match fs::create_dir(&first) {
        Ok(()) => return Ok(first),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{}: {error}", first.display())),
    }
    let second = owned_root.join(with_owner.as_str());
    match fs::create_dir(&second) {
        Ok(()) => Ok(second),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(format!("~/{OWNED_FOLDER}/{with_owner} is already present"))
        }
        Err(error) => Err(format!("{}: {error}", second.display())),
    }
}

fn populate_clone(container: &Path, repository: &NameWithOwner) -> Result<Directory, String> {
    let container =
        fs::canonicalize(container).map_err(|error| format!("{}: {error}", container.display()))?;
    let bare_path = container.join(".bare");
    let bare_str = bare_path
        .to_str()
        .ok_or_else(|| format!("{} is no UTF-8 path", bare_path.display()))?
        .to_owned();
    let bare_dir = Directory::parse(bare_str.clone())?;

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
    let ran =
        program::run_alone(&mut gh, CLONE_LIMIT).map_err(|error| unrun(&error).into_string())?;
    ran.answer()
        .map_err(|why| format!("gh repo clone {repository}: {why}"))?;

    fs::write(container.join(".git"), "gitdir: ./.bare\n")
        .map_err(|error| format!("{}: {error}", container.join(".git").display()))?;

    let mut config = Git::of(&bare_dir, "config");
    config.args(["remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
    config
        .named(std::iter::empty::<&str>())
        .run_alone(GIT_STEP_LIMIT)
        .map_err(|error| format!("git config could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git config remote.origin.fetch: {why}"))?;

    let mut fetch = Git::of(&bare_dir, "fetch");
    fetch.args(["origin", "--prune"]);
    fetch
        .named(std::iter::empty::<&str>())
        .run_alone(CLONE_LIMIT)
        .map_err(|error| format!("git fetch could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git fetch origin: {why}"))?;

    let default = git::pointed(
        |command| Git::of(&bare_dir, command),
        Symbolic::Head,
        GIT_STEP_LIMIT,
    )?
    .unwrap_or_else(|| "main".to_owned());
    let branch = NamedBranch::parse_of(&bare_dir, &default, GIT_STEP_LIMIT)?.ok_or_else(|| {
        format!("the HEAD of origin is {default}, and it is not a valid branch name")
    })?;
    let _ = git::point(
        |command| Git::of(&bare_dir, command),
        Symbolic::RemoteHead("origin"),
        &branch,
        GIT_STEP_LIMIT,
    );

    let repo =
        Repo::discover(Some(&container)).map_err(|error| format!("wt discover: {error:#}"))?;
    wt::cmd::init::run(&repo).map_err(|error| format!("wt init: {error:#}"))?;

    let mut refs = Git::of(&bare_dir, "for-each-ref");
    refs.arg("--count=1");
    let empty = refs
        .run(GIT_STEP_LIMIT)
        .map_err(|error| format!("git for-each-ref could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git for-each-ref: {why}"))?
        .is_empty();

    let subfolder = branch.as_str().replace('/', "-");
    let dest = container.join(&subfolder);
    let dest_str = dest
        .to_str()
        .ok_or_else(|| format!("{} is no UTF-8 path", dest.display()))?
        .to_owned();

    let mut worktree = Git::of(&bare_dir, "worktree");
    worktree.arg("add");
    let ran = if empty {
        worktree.orphan_branch(&branch);
        worktree
            .named([dest_str.as_str()])
            .run_alone(GIT_STEP_LIMIT)
    } else {
        worktree
            .named([dest_str.as_str(), branch.as_str()])
            .run_alone(GIT_STEP_LIMIT)
    };
    ran.map_err(|error| format!("git worktree add could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git worktree add: {why}"))?;

    Directory::parse(dest_str)
}

type OrgListed = Result<Vec<Listed>, GhError>;

fn list_org_repos(orgs: &[String], deadline: Instant) -> Vec<OrgListed> {
    let workers = orgs.len().min(WORKERS_MAX);
    let next = Mutex::new(0_usize);
    let results: Mutex<Vec<Option<OrgListed>>> =
        Mutex::new((0..orgs.len()).map(|_| None).collect());

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = {
                        let Ok(mut guard) = next.lock() else {
                            return;
                        };
                        let at = *guard;
                        if at >= orgs.len() {
                            return;
                        }
                        *guard = at + 1;
                        at
                    };
                    let listed = list_repos(Some(&orgs[index]), deadline);
                    if let Ok(mut out) = results.lock() {
                        out[index] = Some(listed);
                    }
                }
            });
        }
    });

    let results = results.into_inner().unwrap_or_default();
    results
        .into_iter()
        .map(|slot| {
            slot.unwrap_or_else(|| Err(GhError::Failed("gh repo list did not finish".to_owned())))
        })
        .collect()
}

fn remaining(deadline: Instant) -> Result<Duration, GhError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(GhError::Failed("gh did not answer in time".to_owned()));
    }
    Ok(left.min(GH_STEP_LIMIT))
}

fn list_orgs(deadline: Instant) -> Result<Vec<String>, GhError> {
    let limit = remaining(deadline)?;
    let mut gh = Command::new("gh");
    gh.args(["org", "list", "--limit", ORGS_LIMIT]);
    git::local(&mut gh);
    gh.env("GH_PROMPT_DISABLED", "1");
    let ran = program::run(&mut gh, limit).map_err(|error| unrun(&error))?;
    let said = ran
        .answer()
        .map_err(|why| GhError::Failed(format!("gh org list: {why}")))?;
    Ok(parse_orgs(&said))
}

fn list_repos(owner: Option<&str>, deadline: Instant) -> Result<Vec<Listed>, GhError> {
    let limit = remaining(deadline)?;
    let mut gh = Command::new("gh");
    gh.args(["repo", "list"]);
    if let Some(owner) = owner {
        assert!(
            !owner.starts_with('-'),
            "an organization name never starts with a dash"
        );
        gh.arg(owner);
    }
    gh.args([
        "--limit",
        PER_OWNER_LIMIT,
        "--json",
        "nameWithOwner,description",
    ]);
    git::local(&mut gh);
    gh.env("GH_PROMPT_DISABLED", "1");
    let ran = program::run(&mut gh, limit).map_err(|error| unrun(&error))?;
    let said = ran
        .answer()
        .map_err(|why| GhError::Failed(format!("gh repo list: {why}")))?;
    parse_repos(&said).map_err(GhError::Failed)
}

fn parse_orgs(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut seen = HashSet::new();
    let mut orgs = Vec::new();
    for line in text.lines() {
        let org = line.trim();
        if !valid_org(org) {
            continue;
        }
        if !seen.insert(org.to_ascii_lowercase()) {
            continue;
        }
        if orgs.len() == ORGS_MAX {
            break;
        }
        orgs.push(org.to_owned());
    }
    assert!(orgs.len() <= ORGS_MAX, "organizations stop at ORGS_MAX");
    orgs
}

fn valid_org(org: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    !org.is_empty()
        && org.len() <= OWNER_BYTES_MAX
        && !org.starts_with('-')
        && org.chars().all(allowed)
        && org.chars().any(|c| c != '.')
}

fn parse_repos(bytes: &[u8]) -> Result<Vec<Listed>, String> {
    let raw: Vec<RawRepository> =
        serde_json::from_slice(bytes).map_err(|error| format!("gh repo list: {error}"))?;
    let mut listed = Vec::with_capacity(raw.len());
    for entry in raw {
        let Some((owner, name)) = entry.name_with_owner.split_once('/') else {
            continue;
        };
        if owner.starts_with('-') {
            continue;
        }
        let Ok(repository) = NameWithOwner::parse(owner, name) else {
            continue;
        };
        let description = entry
            .description
            .as_deref()
            .map(clean_description)
            .unwrap_or_default();
        listed.push(Listed {
            repository,
            description,
        });
    }
    Ok(listed)
}

fn clean_description(text: &str) -> String {
    let mut out = String::new();
    let mut chars = 0_usize;
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            if !out.is_empty() {
                space = true;
            }
            continue;
        }
        if space {
            if chars + 1 >= DESCRIPTION_CHARS_MAX {
                break;
            }
            out.push(' ');
            chars += 1;
            space = false;
        }
        if chars >= DESCRIPTION_CHARS_MAX {
            break;
        }
        out.push(c);
        chars += 1;
    }
    out
}

fn cloned_on_machine(kept_dirs: &[Dir]) -> HashSet<String> {
    let mut dirs = BTreeSet::new();
    for dir in kept_dirs {
        dirs.insert(dir.as_str().to_owned());
    }
    for repository in super::found().repositories {
        dirs.insert(repository.path().as_str().to_owned());
    }
    if let Some(owned) = owned_root_path()
        && let Ok(entries) = fs::read_dir(&owned)
    {
        for entry in entries.flatten().take(super::OWNED_ENTRIES_MAX) {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && let Some(path) = entry.path().to_str()
            {
                dirs.insert(path.to_owned());
            }
        }
    }
    let mut ssh_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut cloned = HashSet::new();
    for dir in dirs {
        let Ok(Some(listed)) = links::remotes(&dir) else {
            continue;
        };
        collect_remote_repos(&listed, &mut cloned, |host| {
            ssh_cache
                .entry(host.to_owned())
                .or_insert_with(|| links::ssh_host(host))
                .clone()
        });
    }
    cloned
}

fn collect_remote_repos(
    listed: &str,
    into: &mut HashSet<String>,
    mut ssh_host: impl FnMut(&str) -> Option<String>,
) {
    for line in listed.lines() {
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
}

fn repo_key(repository: &NameWithOwner) -> String {
    format!("{}/{}", repository.owner(), repository.name()).to_ascii_lowercase()
}

struct Merged {
    repositories: Vec<GitHubRepository>,
    unnamed: usize,
    cut: bool,
}

fn merge_listed(
    listed: impl IntoIterator<Item = Listed>,
    cloned: &HashSet<String>,
    owned_root: Option<&Path>,
) -> Merged {
    let mut seen = HashSet::new();
    let mut repositories = Vec::new();
    let mut unnamed = 0_usize;
    for entry in listed {
        let key = repo_key(&entry.repository);
        if cloned.contains(&key) || !seen.insert(key) {
            continue;
        }
        let Some(folder) = target_folder(&entry.repository, owned_root) else {
            unnamed += 1;
            continue;
        };
        if repositories.len() == GITHUB_REPOSITORIES_MAX {
            return Merged {
                repositories,
                unnamed,
                cut: true,
            };
        }
        repositories.push(GitHubRepository::new(
            entry.repository,
            folder,
            &entry.description,
        ));
    }
    Merged {
        repositories,
        unnamed,
        cut: false,
    }
}

fn target_folder(repository: &NameWithOwner, owned_root: Option<&Path>) -> Option<ProjectName> {
    let primary = primary_folder(repository.name())?;
    let taken = owned_root.is_some_and(|root| root.join(primary.as_str()).exists());
    if taken {
        owner_folder(repository)
    } else {
        Some(primary)
    }
}

fn primary_folder(name: &str) -> Option<ProjectName> {
    let end = name.len().min(NAME_CHARS_MAX);
    ProjectName::parse(&name[..end]).ok()
}

fn owner_folder(repository: &NameWithOwner) -> Option<ProjectName> {
    let suffix = format!("-{}", repository.owner());
    let head_max = NAME_CHARS_MAX.checked_sub(suffix.len())?;
    let name = repository.name();
    let head = &name[..name.len().min(head_max)];
    ProjectName::parse(&format!("{head}{suffix}")).ok()
}

fn owned_root_path() -> Option<PathBuf> {
    let home = env::var_os("HOME")?;
    Some(Path::new(&home).join(OWNED_FOLDER))
}

fn unrun(error: &io::Error) -> GhError {
    if error.kind() == io::ErrorKind::NotFound {
        return GhError::NotFound;
    }
    GhError::Failed(format!("gh: {error}"))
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
    fn repos_json_filters_invalid_and_cleans_descriptions() {
        let json = br#"[
            {"nameWithOwner": "cashubtc/cdk", "description": "  Cashu\n\tDev   Kit  "},
            {"nameWithOwner": "lorenzolfm/lune", "description": null},
            {"nameWithOwner": "-flag/bad", "description": "nope"},
            {"nameWithOwner": "not-a-repo", "description": "nope"}
        ]"#;
        let parsed = parse_repos(json).unwrap();
        assert_eq!(
            parsed,
            [
                Listed {
                    repository: nwo("cashubtc", "cdk"),
                    description: "Cashu Dev Kit".to_owned(),
                },
                Listed {
                    repository: nwo("lorenzolfm", "lune"),
                    description: String::new(),
                },
            ]
        );
    }

    #[test]
    fn merge_skips_cloned_deduplicates_and_picks_owner_suffix_on_collision() {
        let owned = tempfile::tempdir().unwrap();
        fs::create_dir(owned.path().join("cdk")).unwrap();

        let listed = [
            Listed {
                repository: nwo("lorenzolfm", "lune"),
                description: "already cloned".to_owned(),
            },
            Listed {
                repository: nwo("cashubtc", "cdk"),
                description: "Cashu".to_owned(),
            },
            Listed {
                repository: nwo("CashuBTC", "CDK"),
                description: "duplicate".to_owned(),
            },
            Listed {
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
        let primary = primary_folder(repo.name()).unwrap();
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
        let many = (0..=GITHUB_REPOSITORIES_MAX).map(|i| Listed {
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
}

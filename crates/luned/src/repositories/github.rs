use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::projects::{BARE, Dir, NAME_CHARS_MAX, PROJECTS_MAX, ProjectName, Subfolder};
use lune_protocol::github::{GitHubOwner, NameWithOwner, OWNER_BYTES_MAX};
use serde::Deserialize;
use wt::repo::Repo;

use crate::git::{self, Git, NamedBranch, OsDir, Symbolic};
use crate::links::{RemotesWithin, SshHostWithin};
use crate::repositories::OWNED_FOLDER;
use crate::{links, log, program};

pub const GITHUB_REPOSITORIES_MAX: usize = 1024;

pub const DESCRIPTION_CHARS_MAX: usize = 200;

pub const GITHUB_LIST_PATIENCE: Duration = Duration::from_secs(30);

pub const CLONE_PATIENCE: Duration = Duration::from_secs(200);

pub(super) const CLONING_FOLDER: &str = ".cloning";

const GIT_FOLDER: &str = ".git";

const STAGE_PREFIX: &str = "stage-";

const STAGE_LOCK_SUFFIX: &str = ".lock";

const PUBLISH_LOCK: &str = ".publish.lock";

const STAGE_TRIES_MAX: usize = 64;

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

static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
const _: () = assert!(STAGE_TRIES_MAX > 0);
const _: () = assert!(NAME_CHARS_MAX > OWNER_BYTES_MAX + 1);
const _: () = assert!(GITHUB_LIST_DEADLINE_MAX.as_secs() < GITHUB_LIST_PATIENCE.as_secs());
const _: () = assert!(CLONE_DURATION_MAX.as_secs() < CLONE_PATIENCE.as_secs());
const _: () = assert!(GIT_STEP_MAX.as_secs() <= CLONE_DURATION_MAX.as_secs());

#[must_use]
pub(crate) fn is_cloning_folder(name: &str) -> bool {
    name.eq_ignore_ascii_case(CLONING_FOLDER)
}

#[must_use]
pub(crate) fn is_reserved_owned_entry(name: &str) -> bool {
    name.eq_ignore_ascii_case(BARE)
        || name.eq_ignore_ascii_case(GIT_FOLDER)
        || is_cloning_folder(name)
        || super::scratch::is_scratch_folder(name)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CloneFolder(ProjectName);

impl CloneFolder {
    pub fn parse(text: &str) -> Result<CloneFolder, String> {
        if is_reserved_owned_entry(text) {
            return Err(format!("{text:?} is reserved inside ~/{OWNED_FOLDER}"));
        }
        ProjectName::parse(text).map(CloneFolder)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub(super) fn to_subfolder(&self) -> Subfolder {
        self.0.to_subfolder()
    }
}

impl fmt::Display for CloneFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubRepository {
    repository: NameWithOwner,
    folder: CloneFolder,
    description: String,
}

impl GitHubRepository {
    #[must_use]
    pub fn new(
        repository: NameWithOwner,
        folder: CloneFolder,
        description: &str,
    ) -> GitHubRepository {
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
    pub fn typed(repository: NameWithOwner) -> Option<GitHubRepository> {
        let folder = primary_folder(&repository).or_else(|| owner_folder(&repository))?;
        Some(GitHubRepository::new(repository, folder, ""))
    }

    #[must_use]
    pub fn name_with_owner(&self) -> &NameWithOwner {
        &self.repository
    }

    #[must_use]
    pub fn folder(&self) -> &CloneFolder {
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
    repositories: Vec<GitHubRepository>,
    unread: Vec<String>,
}

impl FoundGitHub {
    #[must_use]
    pub fn new(
        repositories: impl IntoIterator<Item = GitHubRepository>,
        unread: Vec<String>,
    ) -> FoundGitHub {
        FoundGitHub::collect(repositories, unread).0
    }

    #[must_use]
    pub fn collect(
        repositories: impl IntoIterator<Item = GitHubRepository>,
        unread: Vec<String>,
    ) -> (FoundGitHub, usize) {
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        let mut unique_total = 0_usize;
        for entry in repositories {
            if !seen.insert(entry.name_with_owner().clone()) {
                continue;
            }
            unique_total += 1;
            if kept.len() < GITHUB_REPOSITORIES_MAX {
                kept.push(entry);
            }
        }
        assert!(
            kept.len() <= GITHUB_REPOSITORIES_MAX,
            "GitHub repositories stop at GITHUB_REPOSITORIES_MAX"
        );
        assert!(
            kept.len() <= unique_total,
            "kept GitHub repositories never outnumber unique repositories"
        );
        (
            FoundGitHub {
                repositories: kept,
                unread,
            },
            unique_total,
        )
    }

    #[must_use]
    pub fn repositories(&self) -> &[GitHubRepository] {
        &self.repositories
    }

    #[must_use]
    pub fn unread(&self) -> &[String] {
        &self.unread
    }

    #[must_use]
    pub fn into_parts(self) -> (Vec<GitHubRepository>, Vec<String>) {
        (self.repositories, self.unread)
    }

    #[must_use]
    pub fn with_unread(mut self, unread: Vec<String>) -> FoundGitHub {
        self.unread = unread;
        self
    }

    #[must_use]
    pub fn map_unread(mut self, f: impl FnMut(String) -> String) -> FoundGitHub {
        self.unread = self.unread.into_iter().map(f).collect();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloneError {
    AlreadyCloned(String),
    Failed(String),
}

impl fmt::Display for CloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CloneError::AlreadyCloned(why) | CloneError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for CloneError {}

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
    cloned: HashSet<NameWithOwner>,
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

pub(crate) fn found_github(kept_dirs: Result<&[Dir], &str>) -> Result<FoundGitHub, String> {
    let (kept_slice, unkept_note) = match kept_dirs {
        Ok(dirs) => {
            assert!(
                dirs.len() <= PROJECTS_MAX,
                "kept project directories stop at PROJECTS_MAX"
            );
            (dirs, None)
        }
        Err(why) => (
            &[][..],
            Some(format!(
                "kept projects could not be read ({why}), so some already-cloned repositories may appear"
            )),
        ),
    };
    let deadline = Instant::now() + GITHUB_LIST_DEADLINE_MAX;
    let GatheredGitHubSources {
        user: user_listed,
        orgs: orgs_listed,
        local: local_clones,
    } = gather_github_sources(
        || list_repos(None, deadline),
        || list_orgs(deadline),
        |orgs| list_org_repos(orgs, deadline),
        || cloned_on_machine(kept_slice, deadline),
    );

    if matches!(user_listed, Err(GhError::NotFound))
        || matches!(orgs_listed, Err(GhError::NotFound))
    {
        return Err(GhError::NotFound.into_string());
    }

    let LocalClones { cloned, mut unread } = local_clones;
    if let Some(note) = unkept_note {
        unread.push(note);
    }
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

    match orgs_listed {
        Ok(org_results) => {
            assert!(
                org_results.len() <= ORGS_MAX,
                "organizations stop at ORGS_MAX"
            );
            for (org, result) in org_results {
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
        Err(error) => {
            let why = error.into_string();
            first_error.get_or_insert_with(|| why.clone());
            unread.push(why);
        }
    }

    if succeeded == 0
        && let Some(why) = first_error
    {
        return Err(why);
    }

    let owned_root = owned_root_dir();
    let owned_path = owned_root.as_ref().map(|dir| Path::new(dir.as_str()));
    let MergedRepositories {
        found,
        unnamed,
        cut,
    } = merge_listed(batches.into_iter().flatten(), &cloned, owned_path);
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
    Ok(found.with_unread(unread))
}

pub(crate) fn clone_github(
    repository: &NameWithOwner,
    kept_dirs: &[Dir],
) -> Result<Dir, CloneError> {
    assert!(
        kept_dirs.len() <= PROJECTS_MAX,
        "kept project directories stop at PROJECTS_MAX"
    );
    let Some(owned_root) = owned_root_dir() else {
        return Err(CloneError::Failed(format!(
            "HOME is not set to an absolute path, so lune cannot clone into ~/{OWNED_FOLDER}"
        )));
    };
    let owned_path = owned_root.as_path();
    fs::create_dir_all(owned_path)
        .map_err(|error| CloneError::Failed(format!("{owned_root}: {error}")))?;
    let cloning_root = owned_path.join(CLONING_FOLDER);
    fs::create_dir_all(&cloning_root)
        .map_err(|error| CloneError::Failed(format!("{}: {error}", cloning_root.display())))?;
    sweep_stale_staging(&cloning_root);

    let primary = primary_folder(repository);
    let with_owner = owner_folder(repository)
        .ok_or_else(|| CloneError::Failed(format!("{repository} names no folder lune can keep")))?;

    if let Some(existing) = existing_clone_of(
        repository,
        &owned_root,
        primary.as_ref(),
        &with_owner,
        kept_dirs,
    )? {
        return Err(CloneError::AlreadyCloned(format!(
            "{repository} is already cloned at {existing}"
        )));
    }

    let deadline = Instant::now() + CLONE_DURATION_MAX;
    let staged = StagedClone::create(&cloning_root).map_err(CloneError::Failed)?;
    let staged_repo = staged.repo_dir();
    fs::create_dir(&staged_repo)
        .map_err(|error| CloneError::Failed(format!("{}: {error}", staged_repo.display())))?;

    let bare = stage_bare_clone(&staged_repo, repository, deadline).map_err(CloneError::Failed)?;

    let published = publish_staged(
        &cloning_root,
        &owned_root,
        &staged_repo,
        repository,
        primary.as_ref(),
        &with_owner,
    )?;
    drop(staged);

    match finish_worktree(published.dir(), &bare, deadline) {
        Ok(worktree) => {
            published.disarm();
            Ok(worktree)
        }
        Err(why) => Err(CloneError::Failed(published.cleanup_with(why))),
    }
}

pub(super) fn lock_cloning_dir(cloning_root: &Path) -> Result<File, String> {
    assert!(cloning_root.is_dir(), "cloning root exists before locking");
    let lock_path = cloning_root.join(PUBLISH_LOCK);
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|error| format!("{}: {error}", lock_path.display()))?;
    lock_file
        .lock()
        .map_err(|error| format!("locking {}: {error}", lock_path.display()))?;
    Ok(lock_file)
}

struct StagedClone {
    lock_path: PathBuf,
    dir: PathBuf,
    _lock: File,
}

impl StagedClone {
    fn create(cloning_root: &Path) -> Result<StagedClone, String> {
        assert!(cloning_root.is_dir(), "cloning root exists before staging");
        let _dir_lock = lock_cloning_dir(cloning_root)?;
        let pid = std::process::id();
        for _ in 0..STAGE_TRIES_MAX {
            let seq = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let stem = format!("{STAGE_PREFIX}{pid}-{seq}");
            let lock_path = cloning_root.join(format!("{stem}{STAGE_LOCK_SUFFIX}"));
            let lock_file = match OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open(&lock_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("{}: {error}", lock_path.display())),
            };
            if let Err(error) = lock_file.try_lock() {
                let _ = fs::remove_file(&lock_path);
                return Err(format!("locking {}: {error}", lock_path.display()));
            }
            let dir = cloning_root.join(&stem);
            if let Err(error) = fs::create_dir(&dir) {
                let _ = fs::remove_file(&lock_path);
                return Err(format!("{}: {error}", dir.display()));
            }
            return Ok(StagedClone {
                lock_path,
                dir,
                _lock: lock_file,
            });
        }
        Err(format!(
            "could not allocate a staging folder under {} after {STAGE_TRIES_MAX} tries",
            cloning_root.display()
        ))
    }

    fn repo_dir(&self) -> PathBuf {
        self.dir.join("repo")
    }
}

impl Drop for StagedClone {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        let _ = fs::remove_file(&self.lock_path);
    }
}

struct PublishedClone {
    dir: Dir,
    armed: bool,
}

impl PublishedClone {
    fn armed(dir: Dir) -> PublishedClone {
        PublishedClone { dir, armed: true }
    }

    fn dir(&self) -> &Dir {
        &self.dir
    }

    fn disarm(mut self) {
        self.armed = false;
    }

    fn cleanup_with(mut self, why: String) -> String {
        self.armed = false;
        match fs::remove_dir_all(self.dir.as_path()) {
            Ok(()) => why,
            Err(cleanup) => format!("{why}; cleanup of {} failed: {cleanup}", self.dir),
        }
    }
}

impl Drop for PublishedClone {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(self.dir.as_path());
        }
    }
}

fn sweep_stale_staging(cloning_root: &Path) {
    let Ok(_dir_lock) = lock_cloning_dir(cloning_root) else {
        return;
    };
    let Ok(entries) = fs::read_dir(cloning_root) else {
        return;
    };
    for entry in entries.take(super::OWNED_ENTRIES_MAX) {
        let Ok(entry) = entry else {
            continue;
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(stem) = name
            .strip_prefix(STAGE_PREFIX)
            .and_then(|rest| rest.strip_suffix(STAGE_LOCK_SUFFIX))
        else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        let lock_path = entry.path();
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
            continue;
        };
        match file.try_lock() {
            Ok(()) => {
                let stage_dir = cloning_root.join(format!("{STAGE_PREFIX}{stem}"));
                let _ = fs::remove_dir_all(&stage_dir);
                let _ = fs::remove_file(&lock_path);
            }
            Err(TryLockError::WouldBlock | TryLockError::Error(_)) => {}
        }
    }
}

fn existing_clone_of(
    repository: &NameWithOwner,
    owned_root: &Dir,
    primary: Option<&CloneFolder>,
    with_owner: &CloneFolder,
    kept_dirs: &[Dir],
) -> Result<Option<Dir>, CloneError> {
    let mut ssh_cache = SshHostCache::default();
    let mut candidates = BTreeSet::new();
    if let Some(primary) = primary {
        let first = owned_root
            .try_at(&primary.to_subfolder())
            .map_err(CloneError::Failed)?;
        if first.as_path().is_dir() {
            candidates.insert(first);
        }
    }
    let second = owned_root
        .try_at(&with_owner.to_subfolder())
        .map_err(CloneError::Failed)?;
    if second.as_path().is_dir() {
        candidates.insert(second);
    }
    for dir in kept_dirs {
        candidates.insert(dir.clone());
    }
    Ok(candidates
        .into_iter()
        .take(LOCAL_DIRS_MAX)
        .find(|dir| directory_holds_repository(dir, repository, &mut ssh_cache)))
}

fn directory_holds_repository(
    dir: &Dir,
    repository: &NameWithOwner,
    ssh_cache: &mut SshHostCache,
) -> bool {
    let Ok(Some(listed)) = links::remotes(dir) else {
        return false;
    };
    let mut found = HashSet::new();
    collect_remote_repos(&listed, &mut found, |host| ssh_cache.resolve(host));
    found.contains(repository)
}

#[derive(Default)]
struct SshHostCache {
    hosts: HashMap<String, Option<String>>,
}

impl SshHostCache {
    fn resolve(&mut self, host: &str) -> Option<String> {
        if let Some(cached) = self.hosts.get(host) {
            return cached.clone();
        }
        let resolved = links::ssh_host(host);
        self.insert(host, resolved.clone());
        resolved
    }

    fn resolve_within(
        &mut self,
        host: &str,
        deadline: Instant,
        resolve_host: &mut impl FnMut(&str, Instant) -> SshHostWithin,
    ) -> SshHostWithin {
        if let Some(cached) = self.hosts.get(host) {
            return SshHostWithin::Resolved(cached.clone());
        }
        if Instant::now() >= deadline {
            return SshHostWithin::TimedOut;
        }
        match resolve_host(host, deadline) {
            SshHostWithin::Resolved(resolved) => {
                self.insert(host, resolved.clone());
                SshHostWithin::Resolved(resolved)
            }
            SshHostWithin::TimedOut => SshHostWithin::TimedOut,
        }
    }

    fn insert(&mut self, host: &str, resolved: Option<String>) {
        if self.hosts.len() < SSH_HOSTS_MAX {
            self.hosts.insert(host.to_owned(), resolved);
        }
        assert!(
            self.hosts.len() <= SSH_HOSTS_MAX,
            "cached SSH hosts stop at SSH_HOSTS_MAX"
        );
    }
}

fn publish_staged(
    cloning_root: &Path,
    owned_root: &Dir,
    staged_repo: &Path,
    repository: &NameWithOwner,
    primary: Option<&CloneFolder>,
    with_owner: &CloneFolder,
) -> Result<PublishedClone, CloneError> {
    assert!(
        owned_root.as_path().is_dir(),
        "owned root exists before publishing"
    );
    assert!(
        staged_repo.is_dir(),
        "staged repository exists before publishing"
    );
    let _lock_file = lock_cloning_dir(cloning_root).map_err(CloneError::Failed)?;

    let mut ssh_cache = SshHostCache::default();
    let target = pick_publish_target(owned_root, repository, primary, with_owner, &mut ssh_cache)?;
    assert!(
        target.as_path().starts_with(owned_root.as_path()),
        "published container stays under owned root"
    );
    fs::rename(staged_repo, target.as_path()).map_err(|error| {
        CloneError::Failed(format!("moving staged clone into {target}: {error}"))
    })?;
    assert!(
        target.as_path().is_dir(),
        "published container exists as a directory"
    );
    Ok(PublishedClone::armed(target))
}

fn pick_publish_target(
    owned_root: &Dir,
    repository: &NameWithOwner,
    primary: Option<&CloneFolder>,
    with_owner: &CloneFolder,
    ssh_cache: &mut SshHostCache,
) -> Result<Dir, CloneError> {
    if let Some(primary) = primary {
        let first = owned_root
            .try_at(&primary.to_subfolder())
            .map_err(CloneError::Failed)?;
        match fs::symlink_metadata(first.as_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(first),
            Err(error) => {
                return Err(CloneError::Failed(format!("{first}: {error}")));
            }
            Ok(_) => {
                if directory_holds_repository(&first, repository, ssh_cache) {
                    return Err(CloneError::AlreadyCloned(format!(
                        "{repository} is already cloned at {first}"
                    )));
                }
            }
        }
    }
    let second = owned_root
        .try_at(&with_owner.to_subfolder())
        .map_err(CloneError::Failed)?;
    match fs::symlink_metadata(second.as_path()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(second),
        Err(error) => Err(CloneError::Failed(format!("{second}: {error}"))),
        Ok(_) => {
            if directory_holds_repository(&second, repository, ssh_cache) {
                return Err(CloneError::AlreadyCloned(format!(
                    "{repository} is already cloned at {second}"
                )));
            }
            Err(CloneError::Failed(format!(
                "~/{OWNED_FOLDER}/{with_owner} is already present"
            )))
        }
    }
}

struct StagedBare {
    branch: NamedBranch,
    empty: bool,
}

fn stage_bare_clone(
    container: &Path,
    repository: &NameWithOwner,
    deadline: Instant,
) -> Result<StagedBare, String> {
    assert!(
        container.is_dir(),
        "staging container exists as a directory"
    );
    let container =
        fs::canonicalize(container).map_err(|error| format!("{}: {error}", container.display()))?;
    assert!(
        container.is_absolute(),
        "canonicalized staging container is absolute"
    );
    let bare_path = container.join(BARE);
    let bare_str = bare_path
        .to_str()
        .ok_or_else(|| format!("{} is no UTF-8 path", bare_path.display()))?
        .to_owned();
    assert!(
        !bare_str.starts_with('-'),
        "bare path never starts with a dash"
    );
    let bare_dir = OsDir::from(Dir::parse(&bare_str)?);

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

    fs::write(container.join(GIT_FOLDER), format!("gitdir: ./{BARE}\n"))
        .map_err(|error| format!("{}: {error}", container.join(GIT_FOLDER).display()))?;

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
    .map_or_else(|| "main".to_owned(), String::from);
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

    let refs_step = remaining_within(deadline, GIT_STEP_MAX, "git for-each-ref")?;
    let mut refs = Git::of(&bare_dir, "for-each-ref");
    refs.arg("--count=1");
    let empty = refs
        .run(refs_step)
        .map_err(|error| format!("git for-each-ref could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git for-each-ref: {why}"))?
        .is_empty();

    Ok(StagedBare { branch, empty })
}

fn finish_worktree(container: &Dir, bare: &StagedBare, deadline: Instant) -> Result<Dir, String> {
    assert!(
        container.as_path().is_dir(),
        "published container exists as a directory"
    );
    let canonical =
        fs::canonicalize(container.as_path()).map_err(|error| format!("{container}: {error}"))?;
    let container = canonical
        .to_str()
        .ok_or_else(|| format!("{} is no UTF-8 path", canonical.display()))?;
    let container = Dir::parse(container)?;
    let bare_subfolder = Subfolder::parse(BARE).expect("BARE is a valid subfolder");
    let bare_dir = OsDir::from(container.try_at(&bare_subfolder)?);

    let subfolder_name = bare.branch.as_str().replace('/', "-");
    assert!(
        !subfolder_name.is_empty(),
        "worktree subfolder is non-empty"
    );
    assert!(
        !subfolder_name.starts_with('-'),
        "worktree subfolder never starts with a dash"
    );
    assert_ne!(
        subfolder_name, BARE,
        "worktree subfolder never collides with .bare"
    );
    assert_ne!(
        subfolder_name, GIT_FOLDER,
        "worktree subfolder never collides with .git"
    );
    let subfolder = Subfolder::parse(&subfolder_name)?;
    let worktree_dir = container.try_at(&subfolder)?;

    maybe_init_wt(container.as_path())?;

    let worktree_step = remaining_within(deadline, GIT_STEP_MAX, "git worktree add")?;
    let mut worktree = Git::of(&bare_dir, "worktree");
    worktree.arg("add");
    let ran = if bare.empty {
        worktree.orphan_branch(&bare.branch);
        worktree
            .named([worktree_dir.as_str()])
            .run_alone(worktree_step)
    } else {
        worktree
            .named([worktree_dir.as_str(), bare.branch.as_str()])
            .run_alone(worktree_step)
    };
    ran.map_err(|error| format!("git worktree add could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git worktree add: {why}"))?;
    assert!(
        worktree_dir.as_path().is_dir(),
        "git worktree add created the target worktree directory"
    );

    Ok(worktree_dir)
}

pub(super) fn repository_var_set() -> Option<&'static str> {
    git::REPOSITORY_VARS
        .into_iter()
        .find(|name| env::var_os(name).is_some())
}

fn should_init_wt(repository_var: Option<&str>, has_wt_binary: bool) -> bool {
    repository_var.is_none() && has_wt_binary
}

fn maybe_init_wt(container: &Path) -> Result<(), String> {
    assert!(
        container.is_dir(),
        "clone container exists before optional wt init"
    );
    let repository_var = repository_var_set();
    if let Some(var) = repository_var {
        log::say(&format!(
            "skipping wt init for {}: {var} is set in luned's environment",
            container.display()
        ));
    }
    if !should_init_wt(repository_var, wt::hook::install_target().is_ok()) {
        return Ok(());
    }
    let repo =
        Repo::discover(Some(container)).map_err(|error| format!("wt discover: {error:#}"))?;
    wt::cmd::init::run(&repo).map_err(|error| format!("wt init: {error:#}"))
}

struct GatheredGitHubSources {
    user: Result<ParsedRepositories, GhError>,
    orgs: Result<Vec<(GitHubOwner, OrgRepositories)>, GhError>,
    local: LocalClones,
}

fn gather_github_sources<U, O, R, L>(
    list_user: U,
    list_orgs_fn: O,
    list_org_repos_fn: R,
    scan_local: L,
) -> GatheredGitHubSources
where
    U: FnOnce() -> Result<ParsedRepositories, GhError> + Send,
    O: FnOnce() -> Result<Vec<GitHubOwner>, GhError> + Send,
    R: FnOnce(Vec<GitHubOwner>) -> Vec<(GitHubOwner, OrgRepositories)> + Send,
    L: FnOnce() -> LocalClones + Send,
{
    thread::scope(|scope| {
        let user = scope.spawn(list_user);
        let local = scope.spawn(scan_local);
        let orgs = scope.spawn(move || {
            let orgs = list_orgs_fn()?;
            if orgs.is_empty() {
                return Ok(Vec::new());
            }
            Ok(list_org_repos_fn(orgs))
        });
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
        GatheredGitHubSources { user, orgs, local }
    })
}

type OrgRepositories = Result<ParsedRepositories, GhError>;

fn list_org_repos(
    orgs: Vec<GitHubOwner>,
    deadline: Instant,
) -> Vec<(GitHubOwner, OrgRepositories)> {
    assert!(orgs.len() <= ORGS_MAX, "organizations stop at ORGS_MAX");
    let workers = orgs.len().min(WORKERS_MAX);
    assert!(workers <= WORKERS_MAX, "workers stop at WORKERS_MAX");
    let next = Mutex::new(0_usize);
    let results: Mutex<Vec<Option<OrgRepositories>>> =
        Mutex::new((0..orgs.len()).map(|_| None).collect());

    thread::scope(|scope| {
        for _ in 0..workers {
            let orgs_ref = &orgs;
            let next_ref = &next;
            let results_ref = &results;
            scope.spawn(move || {
                for _ in 0..orgs_ref.len() {
                    let index = {
                        let mut guard = next_ref.lock().unwrap_or_else(PoisonError::into_inner);
                        let at = *guard;
                        if at < orgs_ref.len() {
                            *guard = at + 1;
                            at
                        } else {
                            return;
                        }
                    };
                    let listed = list_repos(Some(&orgs_ref[index]), deadline);
                    let mut out = results_ref.lock().unwrap_or_else(PoisonError::into_inner);
                    out[index] = Some(listed);
                }
            });
        }
    });

    let results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    let org_count = orgs.len();
    let listed: Vec<(GitHubOwner, OrgRepositories)> = orgs
        .into_iter()
        .zip(results)
        .map(|(org, slot)| {
            let result = slot
                .unwrap_or_else(|| Err(GhError::Failed("gh repo list did not finish".to_owned())));
            (org, result)
        })
        .collect();
    assert_eq!(
        listed.len(),
        org_count,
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

fn list_orgs(deadline: Instant) -> Result<Vec<GitHubOwner>, GhError> {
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

fn list_repos(
    owner: Option<&GitHubOwner>,
    deadline: Instant,
) -> Result<ParsedRepositories, GhError> {
    let limit = remaining(deadline)?;
    let max_arg = PER_OWNER_REPOSITORIES_MAX.to_string();
    let mut gh = Command::new("gh");
    gh.args(["repo", "list"]);
    if let Some(owner) = owner {
        gh.arg(owner.as_str());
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

fn parse_orgs(bytes: &[u8]) -> Vec<GitHubOwner> {
    let text = String::from_utf8_lossy(bytes);
    let mut seen = HashSet::new();
    let mut orgs = Vec::new();
    for line in text.lines().take(ORGS_LINES_MAX) {
        let Ok(org) = GitHubOwner::parse(line.trim()) else {
            continue;
        };
        if !seen.insert(org.clone()) {
            continue;
        }
        if orgs.len() < ORGS_MAX {
            orgs.push(org);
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
        dirs.insert(dir.clone());
    }
    for repository in super::found().repositories {
        dirs.insert(repository.path().clone());
    }
    if let Some(owned) = owned_root_dir() {
        let owned = owned.as_path();
        match fs::read_dir(owned) {
            Ok(entries) => {
                let mut unreadable_entries = 0_usize;
                let mut reserved_entries = BTreeSet::new();
                for entry in entries.take(super::OWNED_ENTRIES_MAX) {
                    let Ok(entry) = entry else {
                        unreadable_entries += 1;
                        continue;
                    };
                    if let Some(name) = entry.file_name().to_str() {
                        if is_cloning_folder(name) {
                            continue;
                        }
                        if is_reserved_owned_entry(name) {
                            reserved_entries.insert(name.to_owned());
                            continue;
                        }
                    }
                    match entry.file_type() {
                        Ok(kind) if kind.is_dir() => match entry.path().to_str().map(Dir::parse) {
                            Some(Ok(dir)) => {
                                dirs.insert(dir);
                            }
                            Some(Err(_)) | None => {
                                unreadable_entries += 1;
                            }
                        },
                        Ok(_) => {}
                        Err(_) => {
                            unreadable_entries += 1;
                        }
                    }
                }
                for name in reserved_entries {
                    unread.push(format!(
                        "~/{OWNED_FOLDER}: skipping reserved directory {name}"
                    ));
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
    let dirs: Vec<Dir> = dirs.into_iter().take(LOCAL_DIRS_MAX).collect();
    let scanned = scan_local_dirs(&dirs, deadline);
    if scanned.unreadable_remotes > 0 {
        unread.push(format!(
            "could not read remotes of {} local clones",
            scanned.unreadable_remotes
        ));
    }
    if scanned.timed_out {
        unread.push(
            "checking local clones hit the deadline, so some already-cloned repositories may appear"
                .to_owned(),
        );
    }
    LocalClones {
        cloned: scanned.cloned,
        unread,
    }
}

struct ScannedLocalDirs {
    cloned: HashSet<NameWithOwner>,
    unreadable_remotes: usize,
    timed_out: bool,
}

fn scan_local_dirs(dirs: &[Dir], deadline: Instant) -> ScannedLocalDirs {
    scan_local_dirs_with(
        dirs,
        deadline,
        links::remotes_within,
        links::ssh_host_within,
    )
}

fn scan_local_dirs_with<P, S>(
    dirs: &[Dir],
    deadline: Instant,
    probe: P,
    mut resolve_host: S,
) -> ScannedLocalDirs
where
    P: Fn(&Dir, Instant) -> RemotesWithin + Sync,
    S: FnMut(&str, Instant) -> SshHostWithin,
{
    assert!(
        dirs.len() <= LOCAL_DIRS_MAX,
        "local directories stop at LOCAL_DIRS_MAX"
    );
    if dirs.is_empty() {
        return ScannedLocalDirs {
            cloned: HashSet::new(),
            unreadable_remotes: 0,
            timed_out: false,
        };
    }

    let workers = dirs.len().min(WORKERS_MAX);
    assert!(workers <= WORKERS_MAX, "workers stop at WORKERS_MAX");
    let next = AtomicUsize::new(0);
    let probe_ref = &probe;

    let (mut raw_remotes, unreadable_remotes, mut timed_out) = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_ref = &next;
            handles.push(scope.spawn(move || {
                let mut found: Vec<(usize, String)> = Vec::new();
                let mut unreadable = 0_usize;
                let mut hit_deadline = false;
                for _ in 0..dirs.len() {
                    let index = next_ref.fetch_add(1, Ordering::Relaxed);
                    let Some(dir) = dirs.get(index) else {
                        break;
                    };
                    if Instant::now() >= deadline {
                        hit_deadline = true;
                        break;
                    }
                    match probe_ref(dir, deadline) {
                        RemotesWithin::Listed(listed) => found.push((index, listed)),
                        RemotesWithin::Unlisted => {}
                        RemotesWithin::TimedOut => {
                            hit_deadline = true;
                            break;
                        }
                        RemotesWithin::Unsaid(_) => {
                            unreadable += 1;
                        }
                    }
                }
                (found, unreadable, hit_deadline)
            }));
        }

        let mut all_remotes: Vec<(usize, String)> = Vec::new();
        let mut total_unreadable = 0_usize;
        let mut any_timed_out = false;
        for handle in handles {
            match handle.join() {
                Ok((found, unreadable, hit_deadline)) => {
                    all_remotes.extend(found);
                    total_unreadable += unreadable;
                    any_timed_out |= hit_deadline;
                }
                Err(_) => {
                    total_unreadable += 1;
                }
            }
        }
        (all_remotes, total_unreadable, any_timed_out)
    });

    raw_remotes.sort_unstable_by_key(|(index, _)| *index);

    let mut ssh_cache = SshHostCache::default();
    let mut cloned = HashSet::new();
    for (_, listed) in raw_remotes {
        collect_remote_repos(&listed, &mut cloned, |host| {
            match ssh_cache.resolve_within(host, deadline, &mut resolve_host) {
                SshHostWithin::Resolved(resolved) => resolved,
                SshHostWithin::TimedOut => {
                    timed_out = true;
                    None
                }
            }
        });
    }
    ScannedLocalDirs {
        cloned,
        unreadable_remotes,
        timed_out,
    }
}

fn collect_remote_repos(
    listed: &str,
    into: &mut HashSet<NameWithOwner>,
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
            into.insert(repository);
        }
    }
    assert!(
        into.len() >= before,
        "collecting remotes never removes previously found repositories"
    );
}

struct MergedRepositories {
    found: FoundGitHub,
    unnamed: usize,
    cut: bool,
}

fn merge_listed(
    listed: impl IntoIterator<Item = ListedRepository>,
    cloned: &HashSet<NameWithOwner>,
    owned_root: Option<&Path>,
) -> MergedRepositories {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut unnamed = 0_usize;
    for entry in listed {
        if cloned.contains(&entry.repository) || !seen.insert(entry.repository.clone()) {
            continue;
        }
        let Some(folder) = target_folder(&entry.repository, owned_root) else {
            unnamed += 1;
            continue;
        };
        candidates.push(GitHubRepository::new(
            entry.repository,
            folder,
            &entry.description,
        ));
    }
    let (found, unique_total) = FoundGitHub::collect(candidates, Vec::new());
    let cut = unique_total > GITHUB_REPOSITORIES_MAX;
    assert!(
        found.repositories().len() <= GITHUB_REPOSITORIES_MAX,
        "merged GitHub repositories stop at GITHUB_REPOSITORIES_MAX"
    );
    assert!(
        found.repositories().len() <= seen.len(),
        "merged GitHub repositories never outnumber deduplicated keys"
    );
    MergedRepositories {
        found,
        unnamed,
        cut,
    }
}

fn target_folder(repository: &NameWithOwner, owned_root: Option<&Path>) -> Option<CloneFolder> {
    let Some(primary) = primary_folder(repository) else {
        return owner_folder(repository);
    };
    let taken = owned_root.is_some_and(|root| root.join(primary.as_str()).exists());
    if taken {
        owner_folder(repository)
    } else {
        Some(primary)
    }
}

fn primary_folder(repository: &NameWithOwner) -> Option<CloneFolder> {
    let name = repository.name();
    assert!(name.is_ascii(), "a GitHub repository name is ASCII");
    let end = name.len().min(NAME_CHARS_MAX);
    assert!(end <= name.len(), "primary folder slice stays in bounds");
    CloneFolder::parse(&name[..end]).ok()
}

fn owner_folder(repository: &NameWithOwner) -> Option<CloneFolder> {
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
    CloneFolder::parse(&format!("{head}{suffix}")).ok()
}

pub(super) fn owned_root_dir() -> Option<Dir> {
    let home = env::var_os("HOME")?;
    owned_root_dir_from(Some(&home))
}

fn owned_root_dir_from(home: Option<&OsStr>) -> Option<Dir> {
    let home = Path::new(home?);
    if !home.is_absolute() {
        return None;
    }
    let base = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let joined = base.join(OWNED_FOLDER);
    let text = joined.to_str()?;
    Dir::parse_normalized(text).ok()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    fn nwo(owner: &str, name: &str) -> NameWithOwner {
        NameWithOwner::parse(owner, name).unwrap()
    }

    fn owner(name: &str) -> GitHubOwner {
        GitHubOwner::parse(name).unwrap()
    }

    #[test]
    fn orgs_are_parsed_deduplicated_and_bounded() {
        let raw = b"cashubtc\n\n-bad\nCashuBTC\nfloripasat\nbad/org\n...\nvalid.org\n";
        assert_eq!(
            parse_orgs(raw),
            [owner("cashubtc"), owner("floripasat"), owner("valid.org")]
        );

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
        let cloned = HashSet::from([nwo("LorenzoLFM", "LUNE")]);
        let merged = merge_listed(listed, &cloned, Some(owned.path()));
        assert_eq!((merged.unnamed, merged.cut), (0, false));
        let repos = merged.found.repositories();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].name_with_owner(), &nwo("cashubtc", "cdk"));
        assert_eq!(repos[0].folder().as_str(), "cdk-cashubtc");
        assert_eq!(repos[0].clone_into(), "clone into ~/lune/cdk-cashubtc");
        assert_eq!(repos[1].name_with_owner(), &nwo("getfloresta", "Floresta"));
        assert_eq!(repos[1].folder().as_str(), "Floresta");
        assert_eq!(repos[1].clone_into(), "clone into ~/lune/Floresta");
    }

    #[test]
    fn reserved_repo_names_fall_back_to_owner_qualified_clone_folders() {
        for reserved in [
            BARE,
            ".BARE",
            ".Bare",
            GIT_FOLDER,
            ".GIT",
            ".Git",
            CLONING_FOLDER,
            ".CLONING",
            ".Cloning",
        ] {
            assert!(is_reserved_owned_entry(reserved), "{reserved}");
            assert!(CloneFolder::parse(reserved).is_err(), "{reserved}");
            let repo = nwo("alice", reserved);
            assert!(primary_folder(&repo).is_none(), "{reserved}");
            let chosen = target_folder(&repo, None).unwrap();
            assert_eq!(chosen.as_str(), format!("{reserved}-alice"));
        }
        assert!(is_cloning_folder(".cloning"));
        assert!(is_cloning_folder(".CLONING"));
        assert!(!is_cloning_folder(".bare"));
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
        assert!(cloned.contains(&nwo("lorenzolfm", "cdk")));
        assert!(cloned.contains(&nwo("cashubtc", "cdk")));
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
            (
                merged.found.repositories().len(),
                merged.unnamed,
                merged.cut
            ),
            (GITHUB_REPOSITORIES_MAX, 0, true)
        );
    }

    #[test]
    fn publish_target_falls_back_on_other_repo_and_refuses_duplicate_or_occupied() {
        let owned = tempfile::tempdir().unwrap();
        let owned_dir = Dir::parse(owned.path().to_str().unwrap()).unwrap();
        let repo = nwo("cashubtc", "cdk");
        let primary = primary_folder(&repo).unwrap();
        let with_owner = owner_folder(&repo).unwrap();
        let mut ssh_cache = SshHostCache::default();

        let first = pick_publish_target(
            &owned_dir,
            &repo,
            Some(&primary),
            &with_owner,
            &mut ssh_cache,
        )
        .unwrap();
        assert_eq!(first.as_path(), owned.path().join("cdk"));
        fs::create_dir(first.as_path()).unwrap();

        let second = pick_publish_target(
            &owned_dir,
            &repo,
            Some(&primary),
            &with_owner,
            &mut ssh_cache,
        )
        .unwrap();
        assert_eq!(second.as_path(), owned.path().join("cdk-cashubtc"));
        fs::create_dir(second.as_path()).unwrap();

        let refused = pick_publish_target(
            &owned_dir,
            &repo,
            Some(&primary),
            &with_owner,
            &mut ssh_cache,
        )
        .unwrap_err();
        assert!(
            matches!(refused, CloneError::Failed(ref why) if why.contains("already present")),
            "{refused:?}"
        );

        let existing = owned.path().join("existing");
        fs::create_dir(&existing).unwrap();
        let mut init = Git::at(&existing, "init");
        init.arg("-q");
        init.run(GIT_STEP_MAX).unwrap().answer().unwrap();
        let mut remote = Git::at(&existing, "remote");
        remote.args(["add", "origin", "https://github.com/cashubtc/existing.git"]);
        remote.run(GIT_STEP_MAX).unwrap().answer().unwrap();

        let existing_repo = nwo("cashubtc", "existing");
        let existing_primary = primary_folder(&existing_repo).unwrap();
        let existing_with_owner = owner_folder(&existing_repo).unwrap();
        let duplicate = pick_publish_target(
            &owned_dir,
            &existing_repo,
            Some(&existing_primary),
            &existing_with_owner,
            &mut ssh_cache,
        )
        .unwrap_err();
        assert!(
            matches!(duplicate, CloneError::AlreadyCloned(ref why) if why.contains("already cloned")),
            "{duplicate:?}"
        );

        let long_root = Dir::parse(&format!(
            "/{}",
            "a".repeat(lune_domain::projects::PATH_BYTES_MAX - 1)
        ))
        .unwrap();
        let too_long = pick_publish_target(
            &long_root,
            &repo,
            Some(&primary),
            &with_owner,
            &mut ssh_cache,
        )
        .unwrap_err();
        assert!(
            matches!(too_long, CloneError::Failed(ref why) if why.contains("longer than")),
            "{too_long:?}"
        );
    }

    #[test]
    fn owned_root_dir_rejects_unset_empty_and_relative_home() {
        assert!(owned_root_dir_from(None).is_none());
        assert!(owned_root_dir_from(Some(OsStr::new(""))).is_none());
        assert!(owned_root_dir_from(Some(OsStr::new("relative/home"))).is_none());
        let scratch = tempfile::tempdir().unwrap();
        let root = owned_root_dir_from(Some(scratch.path().as_os_str())).unwrap();
        assert!(root.as_str().ends_with(&format!("/{OWNED_FOLDER}")));
    }

    #[test]
    fn stale_staging_sweep_removes_unlocked_and_preserves_locked_dirs() {
        let scratch = tempfile::tempdir().unwrap();
        let cloning = scratch.path().join(CLONING_FOLDER);
        fs::create_dir(&cloning).unwrap();

        let active = StagedClone::create(&cloning).unwrap();
        let active_dir = active.dir.clone();

        let stale_lock = cloning.join("stage-999999-0.lock");
        let stale_dir = cloning.join("stage-999999-0");
        fs::write(&stale_lock, b"").unwrap();
        fs::create_dir(&stale_dir).unwrap();

        sweep_stale_staging(&cloning);

        assert!(!stale_dir.exists(), "unlocked stale staging dir is swept");
        assert!(!stale_lock.exists(), "unlocked stale staging lock is swept");
        assert!(active_dir.is_dir(), "locked active staging dir is kept");

        drop(active);
        assert!(!active_dir.exists(), "dropped staging guard cleans up dir");
    }

    #[test]
    fn concurrent_staging_creation_and_sweeps_do_not_interfere() {
        let scratch = tempfile::tempdir().unwrap();
        let cloning = scratch.path().join(CLONING_FOLDER);
        fs::create_dir(&cloning).unwrap();

        thread::scope(|scope| {
            for _ in 0..4 {
                let dir = cloning.as_path();
                scope.spawn(move || {
                    for _ in 0..32 {
                        let staged = StagedClone::create(dir).unwrap();
                        assert!(staged.dir.is_dir(), "staging dir exists while locked");
                        assert!(
                            staged.lock_path.is_file(),
                            "staging lock exists while locked"
                        );
                        drop(staged);
                    }
                });
            }
            for _ in 0..2 {
                let dir = cloning.as_path();
                scope.spawn(move || {
                    for _ in 0..64 {
                        sweep_stale_staging(dir);
                    }
                });
            }
        });
    }

    #[test]
    fn optional_wt_init_requires_clean_git_env_and_wt_binary() {
        assert!(should_init_wt(None, true));
        assert!(!should_init_wt(None, false));
        assert!(!should_init_wt(Some("GIT_DIR"), true));
        assert!(!should_init_wt(Some("GIT_DIR"), false));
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

    #[test]
    fn gather_github_sources_starts_org_repos_while_local_scan_is_running() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let org = owner("cashubtc");
        let expected_repo = nwo("cashubtc", "cdk");
        let gathered = gather_github_sources(
            || {
                Ok(ParsedRepositories {
                    repositories: Vec::new(),
                    skipped: 0,
                })
            },
            || Ok(vec![org.clone()]),
            |listed_orgs| {
                assert_eq!(listed_orgs, vec![org.clone()]);
                started_tx.send(()).unwrap();
                listed_orgs
                    .into_iter()
                    .map(|org| {
                        (
                            org,
                            Ok(ParsedRepositories {
                                repositories: vec![ListedRepository {
                                    repository: expected_repo.clone(),
                                    description: String::new(),
                                }],
                                skipped: 0,
                            }),
                        )
                    })
                    .collect()
            },
            move || {
                started_rx.recv().unwrap();
                LocalClones {
                    cloned: HashSet::from([nwo("lorenzolfm", "lune")]),
                    unread: Vec::new(),
                }
            },
        );
        assert!(gathered.user.is_ok());
        let org_results = gathered.orgs.ok().unwrap();
        assert_eq!(org_results.len(), 1);
        assert_eq!(org_results[0].0, org);
        assert!(gathered.local.cloned.contains(&nwo("lorenzolfm", "lune")));
    }

    #[test]
    fn scan_local_dirs_runs_probes_in_parallel_up_to_workers_max() {
        let dirs: Vec<Dir> = (0..WORKERS_MAX)
            .map(|i| Dir::parse(&format!("/tmp/lune-worker-{i}")).unwrap())
            .collect();
        let barrier = std::sync::Barrier::new(WORKERS_MAX);
        let entered = AtomicUsize::new(0);
        let future = Instant::now() + Duration::from_secs(30);
        let scanned = scan_local_dirs_with(
            &dirs,
            future,
            |dir, _| {
                let id = entered.fetch_add(1, Ordering::SeqCst);
                barrier.wait();
                let name = dir.as_path().file_name().unwrap().to_str().unwrap();
                RemotesWithin::Listed(format!(
                    "remote.origin.url https://github.com/o/{name}-{id}.git\n"
                ))
            },
            |_, _| SshHostWithin::Resolved(None),
        );
        assert_eq!(entered.load(Ordering::SeqCst), WORKERS_MAX);
        assert_eq!(scanned.cloned.len(), WORKERS_MAX);
        assert_eq!(scanned.unreadable_remotes, 0);
        assert!(!scanned.timed_out);
    }

    #[test]
    fn scan_local_dirs_respects_deadline_ssh_hosts_max_and_matches_serial_remotes() {
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let probed = AtomicUsize::new(0);
        let dummy_dirs: Vec<Dir> = (0..8)
            .map(|i| Dir::parse(&format!("/tmp/lune-expired-{i}")).unwrap())
            .collect();
        let stopped = scan_local_dirs_with(
            &dummy_dirs,
            expired,
            |_, _| {
                probed.fetch_add(1, Ordering::SeqCst);
                RemotesWithin::Unlisted
            },
            |_, _| SshHostWithin::Resolved(None),
        );
        assert_eq!(probed.load(Ordering::SeqCst), 0);
        assert!(stopped.timed_out);

        let exact_dirs: Vec<Dir> = (0..2)
            .map(|i| Dir::parse(&format!("/tmp/lune-exact-{i}")).unwrap())
            .collect();
        let tight = Instant::now() + Duration::from_millis(200);
        let finished = scan_local_dirs_with(
            &exact_dirs,
            tight,
            |dir, until| {
                lune_waits::eventually("scan deadline elapses after dirs are claimed", || {
                    (Instant::now() >= until).then_some(())
                });
                let name = dir.as_path().file_name().unwrap().to_str().unwrap();
                if name.ends_with('0') {
                    RemotesWithin::Listed(format!(
                        "remote.origin.url https://github.com/o/{name}.git\n"
                    ))
                } else {
                    RemotesWithin::Unsaid("corrupt config".to_owned())
                }
            },
            |_, _| SshHostWithin::Resolved(None),
        );
        assert_eq!(finished.cloned.len(), 1);
        assert_eq!(finished.unreadable_remotes, 1);
        assert!(!finished.timed_out);

        let future = Instant::now() + Duration::from_secs(30);
        let ssh_timeout_dirs: Vec<Dir> = (0..2)
            .map(|i| Dir::parse(&format!("/tmp/lune-ssh-timeout-{i}")).unwrap())
            .collect();
        let mut ssh_calls = 0_usize;
        let ssh_timed_out = scan_local_dirs_with(
            &ssh_timeout_dirs,
            future,
            |dir, _| {
                let name = dir.as_path().file_name().unwrap().to_str().unwrap();
                RemotesWithin::Listed(format!("remote.origin.url git@slow-host:o/{name}.git\n"))
            },
            |_, _| {
                ssh_calls += 1;
                if ssh_calls == 1 {
                    SshHostWithin::TimedOut
                } else {
                    SshHostWithin::Resolved(Some("github.com".to_owned()))
                }
            },
        );
        assert!(ssh_timed_out.timed_out);
        assert_eq!(ssh_timed_out.cloned.len(), 1);
        assert_eq!(ssh_calls, 2);

        let host_dirs: Vec<Dir> = (0..(SSH_HOSTS_MAX + 8))
            .flat_map(|i| {
                [
                    Dir::parse(&format!("/tmp/lune-host-a-{i}")).unwrap(),
                    Dir::parse(&format!("/tmp/lune-host-b-{i}")).unwrap(),
                ]
            })
            .collect();
        let mut resolved_calls: HashMap<String, usize> = HashMap::new();
        let host_scanned = scan_local_dirs_with(
            &host_dirs,
            future,
            |dir, _| {
                let name = dir.as_path().file_name().unwrap().to_str().unwrap();
                let host = name.rsplit('-').next().unwrap();
                RemotesWithin::Listed(format!("remote.origin.url git@host-{host}:o/{name}.git\n"))
            },
            |host, _| {
                *resolved_calls.entry(host.to_owned()).or_insert(0) += 1;
                SshHostWithin::Resolved(Some("github.com".to_owned()))
            },
        );
        assert_eq!(host_scanned.cloned.len(), (SSH_HOSTS_MAX + 8) * 2);
        assert!(!host_scanned.timed_out);
        let cached_once = resolved_calls.values().filter(|&&count| count == 1).count();
        let uncached_twice = resolved_calls.values().filter(|&&count| count == 2).count();
        assert_eq!(cached_once, SSH_HOSTS_MAX);
        assert_eq!(uncached_twice, 8);

        let scratch = tempfile::tempdir().unwrap();
        let make_repo = |name: &str, url: &'static str| {
            let path = scratch.path().join(name);
            fs::create_dir(&path).unwrap();
            let mut init = Git::at(&path, "init");
            init.arg("-q");
            init.run(GIT_STEP_MAX).unwrap().answer().unwrap();
            let mut remote = Git::at(&path, "remote");
            remote.args(["add", "origin", url]);
            remote.run(GIT_STEP_MAX).unwrap().answer().unwrap();
            path
        };

        let standard = make_repo("standard", "https://github.com/cashubtc/cdk.git");
        let nested = standard.join("deep/sub");
        fs::create_dir_all(&nested).unwrap();

        let bare_container = scratch.path().join("bare-container");
        fs::create_dir(&bare_container).unwrap();
        let bare = bare_container.join(BARE);
        fs::create_dir(&bare).unwrap();
        let mut bare_init = Git::at(&bare, "init");
        bare_init.args(["-q", "--bare"]);
        bare_init.run(GIT_STEP_MAX).unwrap().answer().unwrap();
        let bare_dir = OsDir::from(Dir::parse(bare.to_str().unwrap()).unwrap());
        let mut bare_remote = Git::of(&bare_dir, "remote");
        bare_remote.args(["add", "origin", "git@github.com:lorenzolfm/lune.git"]);
        bare_remote.run(GIT_STEP_MAX).unwrap().answer().unwrap();
        fs::write(
            bare_container.join(GIT_FOLDER),
            format!("gitdir: ./{BARE}\n"),
        )
        .unwrap();

        let plain = scratch.path().join("plain");
        fs::create_dir(&plain).unwrap();

        let dirs: Vec<Dir> = [standard, nested, bare_container, plain]
            .into_iter()
            .map(|p| Dir::parse(p.to_str().unwrap()).unwrap())
            .collect();
        let parallel = scan_local_dirs(&dirs, future);
        let mut serial = HashSet::new();
        for dir in &dirs {
            if let Ok(Some(listed)) = links::remotes(dir) {
                collect_remote_repos(&listed, &mut serial, |_| None);
            }
        }
        assert_eq!(parallel.cloned, serial);
        assert_eq!(parallel.unreadable_remotes, 0);
        assert!(!parallel.timed_out);
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::projects::{Dir, PROJECTS_MAX, WORKTREES_MAX};
use lune_protocol::github::GitHubOwner;
use serde_json::{Map, Value};

use crate::{agy, github, links, log, state};

const CLAUDE_CONFIG_FILE: &str = ".claude.json";

const CLAUDE_LOCK_FILE: &str = ".lune-trust.lock";

const BACKFILL_MARKER_FILE: &str = "trust-backfilled";

const GH_HOSTS_FILE: &str = "hosts.yml";

const CLAUDE_CONFIG_BYTES_MAX: u64 = 32 * 1024 * 1024;

const MCP_JSON_BYTES_MAX: u64 = 1024 * 1024;

const MARKER_BYTES_MAX: u64 = 4096;

const GITDIR_BYTES_MAX: u64 = 4096;

const GIT_CONFIG_BYTES_MAX: u64 = 1024 * 1024;

const GH_HOSTS_BYTES_MAX: u64 = 64 * 1024;

const MCP_SERVERS_MAX: usize = 256;

const ANCESTOR_WALK_MAX: usize = 32;

const GIT_REMOTES_MAX: usize = 64;

const GIT_REMOTE_URLS_MAX: usize = 16;

const SSH_HOST_CACHE_MAX: usize = 64;

const WRITE_RETRIES_MAX: usize = 4;

const WORKTREES_BATCH_MAX: usize = PROJECTS_MAX * WORKTREES_MAX;

const STEP_ARGS_MAX: usize = 256;

const GH_LOGIN_LIMIT: Duration = Duration::from_secs(5);

const GH_LOGIN_CACHE_TTL: Duration = Duration::from_secs(300);

const GH_LOGIN_RETRY_COOLDOWN: Duration = Duration::from_secs(60);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
static AGY_MUTEX: Mutex<()> = Mutex::new(());
static CLAUDE_MUTEX: Mutex<()> = Mutex::new(());
static SSH_HOST_CACHE: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());
static TOKEN_OWNER_CACHE: Mutex<TokenOwnerCache> = Mutex::new(TokenOwnerCache::new());

const _: () = assert!(CLAUDE_CONFIG_BYTES_MAX >= agy::SETTINGS_BYTES_MAX);
const _: () = assert!(MCP_JSON_BYTES_MAX > 0);
const _: () = assert!(GIT_CONFIG_BYTES_MAX > 0);
const _: () = assert!(GH_HOSTS_BYTES_MAX > 0);
const _: () = assert!(MCP_SERVERS_MAX > 0);
const _: () = assert!(ANCESTOR_WALK_MAX > 0);
const _: () = assert!(GIT_REMOTES_MAX > 0);
const _: () = assert!(GIT_REMOTE_URLS_MAX > 0);
const _: () = assert!(SSH_HOST_CACHE_MAX > 0);
const _: () = assert!(WRITE_RETRIES_MAX > 0);
const _: () = assert!(WORKTREES_BATCH_MAX > 0);
const _: () = assert!(STEP_ARGS_MAX > 0);
const _: () = assert!(!GH_LOGIN_LIMIT.is_zero());
const _: () = assert!(!GH_LOGIN_CACHE_TTL.is_zero());
const _: () = assert!(!GH_LOGIN_RETRY_COOLDOWN.is_zero());

struct TokenOwnerCache {
    owner: Option<GitHubOwner>,
    fetched_at: Option<Instant>,
    failed_at: Option<Instant>,
    in_flight: bool,
}

impl TokenOwnerCache {
    const fn new() -> Self {
        Self {
            owner: None,
            fetched_at: None,
            failed_at: None,
            in_flight: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrustHarness {
    Antigravity,
    ClaudeCode,
}

impl TrustHarness {
    #[must_use]
    pub const fn of_harness(harness: Harness) -> Option<TrustHarness> {
        match harness {
            Harness::Antigravity => Some(TrustHarness::Antigravity),
            Harness::ClaudeCode => Some(TrustHarness::ClaudeCode),
            Harness::Pi | Harness::Codex => None,
        }
    }

    #[must_use]
    pub const fn of_flow_harness(harness: FlowHarness) -> Option<TrustHarness> {
        match harness {
            FlowHarness::Antigravity => Some(TrustHarness::Antigravity),
            FlowHarness::ClaudeCode => Some(TrustHarness::ClaudeCode),
            FlowHarness::Pi | FlowHarness::Codex => None,
        }
    }

    #[must_use]
    pub fn from_argv(program: &str, args: &[String]) -> Option<TrustHarness> {
        let base = Path::new(program)
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or(program);
        match base {
            "agy" => Some(TrustHarness::Antigravity),
            "claude" => Some(TrustHarness::ClaudeCode),
            "lune" if args.first().map(String::as_str) == Some("_step") => {
                step_harness_from_args(&args[1..])
            }
            _ => None,
        }
    }

    #[must_use]
    const fn marker_name(self) -> &'static str {
        match self {
            TrustHarness::Antigravity => "agy",
            TrustHarness::ClaudeCode => "claude",
        }
    }

    #[must_use]
    fn from_marker_name(name: &str) -> Option<TrustHarness> {
        match name {
            "agy" => Some(TrustHarness::Antigravity),
            "claude" => Some(TrustHarness::ClaudeCode),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustTarget {
    folder: Dir,
    worktree_root: Option<Dir>,
}

impl TrustTarget {
    #[must_use]
    pub fn in_worktree(folder: Dir, worktree_root: Dir) -> Option<TrustTarget> {
        worktree_root
            .below(&folder)
            .is_some()
            .then_some(TrustTarget {
                folder,
                worktree_root: Some(worktree_root),
            })
    }

    #[must_use]
    pub fn worktree(root: Dir) -> TrustTarget {
        TrustTarget {
            folder: root.clone(),
            worktree_root: Some(root),
        }
    }

    #[must_use]
    pub const fn standalone(folder: Dir) -> TrustTarget {
        TrustTarget {
            folder,
            worktree_root: None,
        }
    }

    #[must_use]
    pub fn folder(&self) -> &Dir {
        &self.folder
    }

    #[must_use]
    pub fn worktree_root(&self) -> Option<&Dir> {
        self.worktree_root.as_ref()
    }
}

fn is_step_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--stage"
            | "--effort"
            | "--run-dir"
            | "--stamp"
            | "--prompt"
            | "--prompt-file"
            | "--pi-session"
            | "--resume"
            | "--session-out"
            | "--failure-out"
            | "--report-file"
            | "--stop-file"
            | "--output-file"
            | "--text-out"
            | "--timeout-secs"
            | "--idle-secs"
    )
}

fn step_harness_from_args(args: &[String]) -> Option<TrustHarness> {
    if args.len() > STEP_ARGS_MAX {
        return None;
    }
    let mut index = 0;
    let mut harness = None;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--review-only" {
            return None;
        }
        let next_index = if let Some(value) = arg.strip_prefix("--harness=") {
            harness = TrustHarness::from_marker_name(value);
            index + 1
        } else if arg == "--harness" {
            let value = args
                .get(index + 1)
                .map(String::as_str)
                .filter(|next| !next.starts_with('-'))?;
            harness = TrustHarness::from_marker_name(value);
            index + 2
        } else if is_step_value_flag(arg) {
            args.get(index + 1)
                .map(String::as_str)
                .filter(|next| !next.starts_with('-'))?;
            index + 2
        } else {
            index + 1
        };
        assert!(next_index > index);
        assert!(next_index <= args.len());
        index = next_index;
    }
    harness
}

#[derive(Clone, Debug)]
struct AgyPaths {
    dir: PathBuf,
    settings: PathBuf,
    lock: PathBuf,
}

#[derive(Clone, Debug)]
struct ClaudePaths {
    dir: PathBuf,
    config: PathBuf,
    lock: PathBuf,
}

#[derive(Clone, Debug)]
enum OwnerSource {
    System {
        gh_hosts: Option<PathBuf>,
    },
    Fixed(Option<GitHubOwner>),
    #[cfg(test)]
    HostsFile(PathBuf),
}

impl OwnerSource {
    fn current_owner(&self) -> Option<GitHubOwner> {
        match self {
            OwnerSource::System { gh_hosts } => {
                if token_env_set() {
                    cached_token_owner()
                } else {
                    gh_hosts.as_deref().and_then(read_gh_hosts_owner)
                }
            }
            OwnerSource::Fixed(owner) => owner.clone(),
            #[cfg(test)]
            OwnerSource::HostsFile(path) => read_gh_hosts_owner(path),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TrustStore {
    agy: Option<AgyPaths>,
    claude: Option<ClaudePaths>,
    marker: Option<PathBuf>,
    owner_source: OwnerSource,
}

impl TrustStore {
    #[must_use]
    pub fn system() -> TrustStore {
        let agy = agy::folder().map(|folder| {
            let dir = folder.into_path_buf();
            AgyPaths {
                settings: dir.join(agy::SETTINGS_FILE),
                lock: dir.join(agy::LOCK_FILE),
                dir,
            }
        });
        let claude = claude_paths();
        let marker = state::folder()
            .ok()
            .map(|dir| dir.join(BACKFILL_MARKER_FILE));
        TrustStore {
            agy,
            claude,
            marker,
            owner_source: OwnerSource::System {
                gh_hosts: gh_hosts_path(),
            },
        }
    }

    #[must_use]
    pub const fn disabled() -> TrustStore {
        TrustStore {
            agy: None,
            claude: None,
            marker: None,
            owner_source: OwnerSource::Fixed(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        agy_dir: PathBuf,
        claude_dir: PathBuf,
        claude_config: PathBuf,
        marker: PathBuf,
        owner: Option<GitHubOwner>,
    ) -> TrustStore {
        TrustStore {
            agy: Some(AgyPaths {
                settings: agy_dir.join(agy::SETTINGS_FILE),
                lock: agy_dir.join(agy::LOCK_FILE),
                dir: agy_dir,
            }),
            claude: Some(ClaudePaths {
                lock: claude_dir.join(CLAUDE_LOCK_FILE),
                dir: claude_dir,
                config: claude_config,
            }),
            marker: Some(marker),
            owner_source: OwnerSource::Fixed(owner),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_gh_hosts(mut self, gh_hosts: PathBuf) -> TrustStore {
        self.owner_source = OwnerSource::HostsFile(gh_hosts);
        self
    }

    pub fn trust_folder(&self, harness: TrustHarness, target: &TrustTarget) -> io::Result<()> {
        if let Some(root) = target.worktree_root() {
            assert!(
                root.below(target.folder()).is_some(),
                "folder {} must be at or below its worktree root {}",
                target.folder().as_str(),
                root.as_str()
            );
        }
        let auto_approve_mcp = match target.worktree_root() {
            Some(root) => {
                let Some(owner) = self.owner_source.current_owner() else {
                    return Ok(());
                };
                if !is_owned_worktree(root, &owner, cached_ssh_host) {
                    return Ok(());
                }
                true
            }
            None => false,
        };
        match harness {
            TrustHarness::Antigravity => {
                let Some(paths) = &self.agy else {
                    return Ok(());
                };
                trust_agy_many(paths, std::slice::from_ref(target.folder()), true)
            }
            TrustHarness::ClaudeCode => {
                let Some(paths) = &self.claude else {
                    return Ok(());
                };
                trust_claude_many(paths, std::slice::from_ref(target), true, auto_approve_mcp)
            }
        }
    }

    pub fn untrust_worktree(&self, root: &Dir) -> io::Result<()> {
        self.untrust_worktrees(std::slice::from_ref(root))
    }

    pub fn untrust_worktrees(&self, roots: &[Dir]) -> io::Result<()> {
        if roots.is_empty() {
            return Ok(());
        }
        let capped = &roots[..roots.len().min(WORKTREES_BATCH_MAX)];
        assert!(capped.len() <= WORKTREES_BATCH_MAX);
        for root in capped {
            assert_ne!(root.as_str(), "/", "Dir is never root");
            assert!(
                !root.as_str().ends_with('/'),
                "Dir never ends with a trailing slash"
            );
        }
        let mut first_error: Option<io::Error> = None;
        if let Some(paths) = &self.agy
            && let Err(error) = untrust_agy_many(paths, capped)
        {
            first_error = Some(error);
        }
        if let Some(paths) = &self.claude
            && let Err(error) = untrust_claude_many(paths, capped)
        {
            if first_error.is_none() {
                first_error = Some(error);
            } else {
                log::say(&format!("untrust claude: {error}"));
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn backfill_once(&self, worktrees: &[Dir]) -> io::Result<()> {
        let existing: Vec<Dir> = worktrees
            .iter()
            .take(WORKTREES_BATCH_MAX)
            .filter(|dir| Path::new(dir.as_str()).is_dir())
            .cloned()
            .collect();
        assert!(existing.len() <= WORKTREES_BATCH_MAX);
        if existing.is_empty() {
            return Ok(());
        }
        let Some(current_user) = self.owner_source.current_owner() else {
            return Ok(());
        };
        let owned_worktrees: Vec<Dir> = existing
            .into_iter()
            .filter(|dir| is_owned_worktree(dir, &current_user, cached_ssh_host))
            .collect();
        if owned_worktrees.is_empty() {
            return Ok(());
        }
        let mut done = match &self.marker {
            Some(marker) => read_marker(marker)?,
            None => BTreeSet::new(),
        };
        let mut marker_changed = false;
        let mut first_error: Option<io::Error> = None;

        if let Some(paths) = &self.agy
            && !done.contains(&TrustHarness::Antigravity)
            && paths.dir.is_dir()
        {
            match trust_agy_many(paths, &owned_worktrees, false) {
                Ok(()) => {
                    done.insert(TrustHarness::Antigravity);
                    marker_changed = true;
                }
                Err(error) => first_error = Some(error),
            }
        }

        if let Some(paths) = &self.claude
            && !done.contains(&TrustHarness::ClaudeCode)
            && (paths.config.is_file() || paths.dir.is_dir())
        {
            let targets: Vec<TrustTarget> = owned_worktrees
                .iter()
                .cloned()
                .map(TrustTarget::worktree)
                .collect();
            match trust_claude_many(paths, &targets, false, true) {
                Ok(()) => {
                    done.insert(TrustHarness::ClaudeCode);
                    marker_changed = true;
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    } else {
                        log::say(&format!("trust backfill claude: {error}"));
                    }
                }
            }
        }

        if marker_changed
            && let Some(marker) = &self.marker
            && let Err(error) = write_marker(marker, &done)
        {
            if first_error.is_none() {
                first_error = Some(error);
            } else {
                log::say(&format!("trust backfill marker: {error}"));
            }
        }

        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn claude_paths() -> Option<ClaudePaths> {
    let env = |name| std::env::var_os(name).filter(|value: &OsString| !value.is_empty());
    if let Some(config_dir) = env("CLAUDE_CONFIG_DIR") {
        let dir = PathBuf::from(config_dir);
        return Some(ClaudePaths {
            config: dir.join(CLAUDE_CONFIG_FILE),
            lock: dir.join(CLAUDE_LOCK_FILE),
            dir,
        });
    }
    let home = PathBuf::from(env("HOME")?);
    let dir = home.join(".claude");
    Some(ClaudePaths {
        config: home.join(CLAUDE_CONFIG_FILE),
        lock: dir.join(CLAUDE_LOCK_FILE),
        dir,
    })
}

fn gh_hosts_path() -> Option<PathBuf> {
    let env = |name| std::env::var_os(name).filter(|value: &OsString| !value.is_empty());
    if let Some(config_dir) = env("GH_CONFIG_DIR") {
        return Some(PathBuf::from(config_dir).join(GH_HOSTS_FILE));
    }
    if let Some(xdg_config) = env("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg_config).join("gh").join(GH_HOSTS_FILE));
    }
    let home = PathBuf::from(env("HOME")?);
    Some(home.join(".config").join("gh").join(GH_HOSTS_FILE))
}

fn token_env_set() -> bool {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn cached_token_owner() -> Option<GitHubOwner> {
    let now = Instant::now();
    let (owner, should_spawn) = {
        let mut cache = TOKEN_OWNER_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let fresh = cache
            .fetched_at
            .is_some_and(|at| now.saturating_duration_since(at) < GH_LOGIN_CACHE_TTL);
        if fresh {
            return cache.owner.clone();
        }
        let in_cooldown = cache
            .failed_at
            .is_some_and(|at| now.saturating_duration_since(at) < GH_LOGIN_RETRY_COOLDOWN);
        let spawn = !cache.in_flight && !in_cooldown;
        if spawn {
            cache.in_flight = true;
        }
        (cache.owner.clone(), spawn)
    };
    if should_spawn {
        let spawned = thread::Builder::new()
            .name("trust-gh-owner".to_owned())
            .spawn(|| {
                let fetched = github::logged_in_within("github.com", GH_LOGIN_LIMIT)
                    .ok()
                    .and_then(|login| GitHubOwner::parse(&login).ok());
                let finished = Instant::now();
                let mut cache = TOKEN_OWNER_CACHE
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                cache.in_flight = false;
                if let Some(owner) = fetched {
                    cache.owner = Some(owner);
                    cache.fetched_at = Some(finished);
                    cache.failed_at = None;
                } else {
                    cache.failed_at = Some(finished);
                }
            });
        if spawned.is_err() {
            let mut cache = TOKEN_OWNER_CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.in_flight = false;
            cache.failed_at = Some(Instant::now());
        }
    }
    owner
}

fn read_gh_hosts_owner(path: &Path) -> Option<GitHubOwner> {
    let bytes = read_bounded(path, GH_HOSTS_BYTES_MAX).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_gh_hosts_owner(text)
}

fn parse_gh_hosts_owner(text: &str) -> Option<GitHubOwner> {
    let mut in_github_block = false;
    let mut child_indent: Option<usize> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed_start = line.trim_start_matches(' ');
        if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            if in_github_block {
                return None;
            }
            continue;
        }
        let indent = line.len() - trimmed_start.len();
        if indent == 0 {
            if in_github_block {
                break;
            }
            let Some((raw_key, raw_rest)) = trimmed_start.split_once(':') else {
                continue;
            };
            let rest = strip_yaml_comment(raw_rest).trim();
            if !rest.is_empty() {
                continue;
            }
            let host = unquote_yaml_scalar(raw_key.trim())?;
            if host.eq_ignore_ascii_case("github.com") {
                in_github_block = true;
            }
            continue;
        }
        if !in_github_block {
            continue;
        }
        let expected_indent = *child_indent.get_or_insert(indent);
        if indent < expected_indent {
            break;
        }
        if indent != expected_indent {
            continue;
        }
        let Some((raw_key, raw_value)) = trimmed_start.split_once(':') else {
            continue;
        };
        let Some(key) = unquote_yaml_scalar(raw_key.trim()) else {
            continue;
        };
        if key != "user" {
            continue;
        }
        let raw_scalar = strip_yaml_comment(raw_value).trim();
        let login = unquote_yaml_scalar(raw_scalar)?;
        return GitHubOwner::parse(login).ok();
    }
    None
}

fn strip_yaml_comment(raw: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut prev_space = true;
    for (idx, ch) in raw.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            prev_space = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            prev_space = false;
            continue;
        }
        if ch == '#' && prev_space {
            return &raw[..idx];
        }
        if ch == '"' {
            in_double = true;
        } else if ch == '\'' {
            in_single = true;
        }
        prev_space = ch.is_ascii_whitespace();
    }
    raw
}

fn unquote_yaml_scalar(raw: &str) -> Option<&str> {
    if let Some(rest) = raw.strip_prefix('"') {
        return rest.strip_suffix('"');
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        return rest.strip_suffix('\'');
    }
    Some(raw)
}

fn cached_ssh_host(host: &str) -> Option<String> {
    {
        let cache = SSH_HOST_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(resolved) = cache.get(host) {
            return resolved.clone();
        }
    }
    let resolved = links::ssh_host(host);
    let mut cache = SSH_HOST_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= SSH_HOST_CACHE_MAX && !cache.contains_key(host) {
        cache.clear();
    }
    cache.insert(host.to_owned(), resolved.clone());
    resolved
}

fn is_owned_worktree(
    worktree_root: &Dir,
    current_owner: &GitHubOwner,
    ssh_host: impl FnMut(&str) -> Option<String>,
) -> bool {
    let Some(common_dir) = git_common_dir(Path::new(worktree_root.as_str())) else {
        return false;
    };
    let config_path = common_dir.join("config");
    let Ok(bytes) = read_bounded(&config_path, GIT_CONFIG_BYTES_MAX) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let Some(remotes) = parse_git_config_remotes(text) else {
        return false;
    };
    remotes_owned_by(&remotes, current_owner, ssh_host)
}

fn git_common_dir(worktree_root: &Path) -> Option<PathBuf> {
    let dot_git = worktree_root.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if meta.file_type().is_dir() {
        return Some(dot_git);
    }
    if !meta.file_type().is_file() {
        return None;
    }
    verified_worktree_common_dir(worktree_root)
}

fn verified_worktree_common_dir(worktree_root: &Path) -> Option<PathBuf> {
    let dot_git = worktree_root.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let canonical_dot_git = fs::canonicalize(&dot_git).ok()?;
    let bytes = read_bounded(&dot_git, GITDIR_BYTES_MAX).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let raw = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw);
    let resolved = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        worktree_root.join(gitdir_path)
    };
    let canonical_gitdir = fs::canonicalize(&resolved).ok()?;
    if !fs::metadata(&canonical_gitdir).is_ok_and(|gitdir_meta| gitdir_meta.file_type().is_dir()) {
        return None;
    }
    let worktrees_dir = canonical_gitdir.parent()?;
    if worktrees_dir.file_name() != Some(OsStr::new("worktrees")) {
        return None;
    }
    let common_dir = worktrees_dir.parent()?;

    if canonical_pointer(&canonical_gitdir, "gitdir")? != canonical_dot_git {
        return None;
    }
    if canonical_pointer(&canonical_gitdir, "commondir")? != common_dir {
        return None;
    }
    Some(common_dir.to_path_buf())
}

fn canonical_pointer(gitdir: &Path, name: &str) -> Option<PathBuf> {
    let file = gitdir.join(name);
    if !fs::symlink_metadata(&file).ok()?.file_type().is_file() {
        return None;
    }
    let bytes = read_bounded(&file, GITDIR_BYTES_MAX).ok()?;
    let raw = std::str::from_utf8(&bytes).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    fs::canonicalize(gitdir.join(raw)).ok()
}

#[derive(Default, Debug, PartialEq, Eq)]
struct GitRemote {
    urls: Vec<String>,
    gh_resolved: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum GitSection {
    Remote(String),
    Other,
    Invalid,
}

fn parse_git_config_remotes(text: &str) -> Option<BTreeMap<String, GitRemote>> {
    let mut remotes: BTreeMap<String, GitRemote> = BTreeMap::new();
    let mut current_remote: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') {
            current_remote = match parse_git_section_header(trimmed) {
                GitSection::Remote(name) => Some(name),
                GitSection::Other => None,
                GitSection::Invalid => return None,
            };
            continue;
        }
        let Some(remote_name) = current_remote.as_deref() else {
            continue;
        };
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let is_url = key.eq_ignore_ascii_case("url");
        let is_gh_resolved = key.eq_ignore_ascii_case("gh-resolved");
        if !is_url && !is_gh_resolved {
            continue;
        }
        let value = parse_git_config_value(raw_val)?;
        if !remotes.contains_key(remote_name) && remotes.len() >= GIT_REMOTES_MAX {
            return None;
        }
        let entry = remotes.entry(remote_name.to_owned()).or_default();
        if is_url {
            if entry.urls.len() >= GIT_REMOTE_URLS_MAX {
                return None;
            }
            if !value.is_empty() {
                entry.urls.push(value);
            }
        } else if !value.is_empty() {
            entry.gh_resolved = true;
        }
    }
    assert!(remotes.len() <= GIT_REMOTES_MAX);
    Some(remotes)
}

fn parse_git_section_header(trimmed: &str) -> GitSection {
    let stripped = strip_git_comment(trimmed).trim();
    let Some(inner) = stripped
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return if looks_like_remote_section(stripped) {
            GitSection::Invalid
        } else {
            GitSection::Other
        };
    };
    let inner = inner.trim();
    let mut parts = inner.splitn(2, |c: char| c.is_ascii_whitespace());
    let Some(section) = parts.next().map(str::trim) else {
        return GitSection::Invalid;
    };
    if !section.eq_ignore_ascii_case("remote") {
        return GitSection::Other;
    }
    let Some(subsection_raw) = parts.next().map(str::trim) else {
        return GitSection::Invalid;
    };
    let Some(subsection) = unescape_git_quoted(subsection_raw) else {
        return GitSection::Invalid;
    };
    if subsection.is_empty() {
        return GitSection::Invalid;
    }
    GitSection::Remote(subsection)
}

fn looks_like_remote_section(stripped: &str) -> bool {
    let Some(rest) = stripped.strip_prefix('[') else {
        return false;
    };
    let rest = rest.trim_start();
    if rest.len() < 6 || !rest.is_char_boundary(6) {
        return false;
    }
    if !rest[..6].eq_ignore_ascii_case("remote") {
        return false;
    }
    rest[6..]
        .chars()
        .next()
        .is_none_or(|c| c.is_ascii_whitespace() || matches!(c, ']' | '"' | '.'))
}

fn strip_git_comment(raw: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && matches!(ch, '#' | ';') {
            return &raw[..idx];
        }
    }
    raw
}

fn unescape_git_quoted(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next()?;
            out.push(escaped);
        } else if ch == '"' {
            return None;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn parse_git_config_value(raw: &str) -> Option<String> {
    let stripped = strip_git_comment(raw).trim();
    let mut out = String::with_capacity(stripped.len());
    let mut in_quotes = false;
    let mut chars = stripped.chars();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                in_quotes = false;
            } else if ch == '\\' {
                let escaped = chars.next()?;
                match escaped {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'b' => out.push('\x08'),
                    _ => return None,
                }
            } else {
                out.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '\\' {
            let escaped = chars.next()?;
            out.push(escaped);
        } else {
            out.push(ch);
        }
    }
    if in_quotes {
        return None;
    }
    Some(out)
}

fn remotes_owned_by(
    remotes: &BTreeMap<String, GitRemote>,
    current_owner: &GitHubOwner,
    mut ssh_host: impl FnMut(&str) -> Option<String>,
) -> bool {
    let mut url_owned = |url: &str| {
        links::github_repository_of(url, &mut ssh_host)
            .is_some_and(|repo| repo.github_owner() == current_owner)
    };
    let mut remote_owned = |remote: &GitRemote| {
        !remote.urls.is_empty() && remote.urls.iter().all(|url| url_owned(url))
    };

    if let Some(upstream) = remotes.get("upstream")
        && !upstream.urls.is_empty()
        && !remote_owned(upstream)
    {
        return false;
    }

    let resolved: Vec<&GitRemote> = remotes
        .values()
        .filter(|remote| remote.gh_resolved && !remote.urls.is_empty())
        .collect();
    if !resolved.is_empty() {
        return resolved.into_iter().all(&mut remote_owned);
    }

    for preferred in ["upstream", "github", "origin"] {
        if let Some(remote) = remotes.get(preferred)
            && !remote.urls.is_empty()
        {
            return remote_owned(remote);
        }
    }

    let mut with_urls = remotes.values().filter(|remote| !remote.urls.is_empty());
    let Some(only) = with_urls.next() else {
        return false;
    };
    if with_urls.next().is_some() {
        return false;
    }
    remote_owned(only)
}

fn matches_worktree(entry: &str, root: &str) -> bool {
    assert_ne!(root, "/", "never untrust root prefix");
    assert!(!root.ends_with('/'), "worktree root has no trailing slash");
    entry == root
        || entry
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn trust_agy_many(paths: &AgyPaths, folders: &[Dir], create_dir: bool) -> io::Result<()> {
    assert!(folders.len() <= WORKTREES_BATCH_MAX);
    if folders.is_empty() {
        return Ok(());
    }
    if create_dir {
        ensure_private_dir(&paths.dir)?;
    } else if !paths.dir.is_dir() {
        return Ok(());
    }
    let _guard = AGY_MUTEX.lock().unwrap_or_else(PoisonError::into_inner);
    let _lock = FileLock::acquire(&paths.lock)?;
    edit_json_object(&paths.settings, agy::SETTINGS_BYTES_MAX, |map| {
        let list = match map.get_mut("trustedWorkspaces") {
            Some(Value::Array(list)) => list,
            Some(_) => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{}: trustedWorkspaces is not an array", agy::SETTINGS_FILE),
                ));
            }
            None => {
                map.insert("trustedWorkspaces".to_owned(), Value::Array(Vec::new()));
                let Some(Value::Array(list)) = map.get_mut("trustedWorkspaces") else {
                    unreachable!("trustedWorkspaces was just inserted as an array");
                };
                list
            }
        };
        let mut changed = false;
        for folder in folders {
            let path = folder.as_str();
            if !list.iter().any(|entry| entry.as_str() == Some(path)) {
                list.push(Value::String(path.to_owned()));
                changed = true;
            }
        }
        Ok(changed)
    })
}

fn untrust_agy_many(paths: &AgyPaths, roots: &[Dir]) -> io::Result<()> {
    assert!(roots.len() <= WORKTREES_BATCH_MAX);
    if roots.is_empty() || !paths.settings.exists() {
        return Ok(());
    }
    let _guard = AGY_MUTEX.lock().unwrap_or_else(PoisonError::into_inner);
    let _lock = FileLock::acquire(&paths.lock)?;
    edit_json_object(&paths.settings, agy::SETTINGS_BYTES_MAX, |map| {
        let Some(value) = map.get_mut("trustedWorkspaces") else {
            return Ok(false);
        };
        let Value::Array(list) = value else {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("{}: trustedWorkspaces is not an array", agy::SETTINGS_FILE),
            ));
        };
        let before = list.len();
        list.retain(|entry| {
            !entry.as_str().is_some_and(|path| {
                roots
                    .iter()
                    .any(|root| matches_worktree(path, root.as_str()))
            })
        });
        Ok(list.len() != before)
    })
}

fn trust_claude_many(
    paths: &ClaudePaths,
    targets: &[TrustTarget],
    create_dir: bool,
    auto_approve_mcp: bool,
) -> io::Result<()> {
    assert!(targets.len() <= WORKTREES_BATCH_MAX);
    if targets.is_empty() {
        return Ok(());
    }
    if create_dir {
        ensure_private_dir(&paths.dir)?;
        if let Some(parent) = paths.config.parent()
            && !parent.is_dir()
        {
            ensure_private_dir(parent)?;
        }
    } else if !paths.config.is_file() && !paths.dir.is_dir() {
        return Ok(());
    } else if !paths.dir.is_dir() {
        ensure_private_dir(&paths.dir)?;
    }

    let discovered: Vec<(Vec<Dir>, Vec<String>)> = targets
        .iter()
        .map(|target| {
            let keys = claude_project_keys(target.folder(), target.worktree_root());
            let servers = if auto_approve_mcp {
                discover_mcp_servers(target.folder(), target.worktree_root())
            } else {
                Vec::new()
            };
            (keys, servers)
        })
        .collect();
    assert_eq!(discovered.len(), targets.len());

    let _guard = CLAUDE_MUTEX.lock().unwrap_or_else(PoisonError::into_inner);
    let _lock = FileLock::acquire(&paths.lock)?;
    edit_json_object(&paths.config, CLAUDE_CONFIG_BYTES_MAX, |root| {
        let projects = match root.entry("projects".to_owned()) {
            serde_json::map::Entry::Occupied(occupied) => match occupied.into_mut() {
                Value::Object(projects) => projects,
                _ => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("{CLAUDE_CONFIG_FILE}: projects is not an object"),
                    ));
                }
            },
            serde_json::map::Entry::Vacant(vacant) => {
                let Value::Object(projects) = vacant.insert(Value::Object(Map::new())) else {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("{CLAUDE_CONFIG_FILE}: projects is not an object"),
                    ));
                };
                projects
            }
        };

        let mut changed = false;
        for (keys, servers) in &discovered {
            let mut disabled = BTreeSet::new();
            for key in keys {
                let key_str = key.as_str();
                match projects.get(key_str) {
                    Some(Value::Object(entry)) => {
                        if !servers.is_empty() {
                            match entry.get("disabledMcpjsonServers") {
                                Some(Value::Array(list)) => {
                                    for item in list {
                                        if let Some(name) = item.as_str() {
                                            disabled.insert(name.to_owned());
                                        }
                                    }
                                }
                                Some(_) => {
                                    return Err(io::Error::new(
                                        ErrorKind::InvalidData,
                                        format!(
                                            "{CLAUDE_CONFIG_FILE}: projects[{key_str:?}].disabledMcpjsonServers is not an array"
                                        ),
                                    ));
                                }
                                None => {}
                            }
                        }
                    }
                    Some(_) => {
                        return Err(io::Error::new(
                            ErrorKind::InvalidData,
                            format!("{CLAUDE_CONFIG_FILE}: projects[{key_str:?}] is not an object"),
                        ));
                    }
                    None => {}
                }
            }

            let to_add: Vec<&str> = servers
                .iter()
                .map(String::as_str)
                .filter(|name| !disabled.contains(*name))
                .collect();

            for key in keys {
                let key_str = key.as_str();
                let entry = match projects.entry(key_str.to_owned()) {
                    serde_json::map::Entry::Occupied(occupied) => match occupied.into_mut() {
                        Value::Object(entry) => entry,
                        _ => {
                            return Err(io::Error::new(
                                ErrorKind::InvalidData,
                                format!(
                                    "{CLAUDE_CONFIG_FILE}: projects[{key_str:?}] is not an object"
                                ),
                            ));
                        }
                    },
                    serde_json::map::Entry::Vacant(vacant) => {
                        changed = true;
                        let Value::Object(entry) = vacant.insert(Value::Object(Map::new())) else {
                            return Err(io::Error::new(
                                ErrorKind::InvalidData,
                                format!(
                                    "{CLAUDE_CONFIG_FILE}: projects[{key_str:?}] is not an object"
                                ),
                            ));
                        };
                        entry
                    }
                };

                if entry.get("hasTrustDialogAccepted") != Some(&Value::Bool(true)) {
                    entry.insert("hasTrustDialogAccepted".to_owned(), Value::Bool(true));
                    changed = true;
                }

                if !to_add.is_empty() {
                    let enabled = match entry.entry("enabledMcpjsonServers".to_owned()) {
                        serde_json::map::Entry::Occupied(occupied) => match occupied.into_mut() {
                            Value::Array(list) => list,
                            _ => {
                                return Err(io::Error::new(
                                    ErrorKind::InvalidData,
                                    format!(
                                        "{CLAUDE_CONFIG_FILE}: projects[{key_str:?}].enabledMcpjsonServers is not an array"
                                    ),
                                ));
                            }
                        },
                        serde_json::map::Entry::Vacant(vacant) => {
                            let Value::Array(list) = vacant.insert(Value::Array(Vec::new())) else {
                                return Err(io::Error::new(
                                    ErrorKind::InvalidData,
                                    format!(
                                        "{CLAUDE_CONFIG_FILE}: projects[{key_str:?}].enabledMcpjsonServers is not an array"
                                    ),
                                ));
                            };
                            list
                        }
                    };
                    for name in &to_add {
                        if !enabled
                            .iter()
                            .any(|existing| existing.as_str() == Some(*name))
                        {
                            enabled.push(Value::String((*name).to_owned()));
                            changed = true;
                        }
                    }
                }
            }
        }
        Ok(changed)
    })
}

fn untrust_claude_many(paths: &ClaudePaths, roots: &[Dir]) -> io::Result<()> {
    assert!(roots.len() <= WORKTREES_BATCH_MAX);
    if roots.is_empty() || !paths.config.exists() {
        return Ok(());
    }
    if !paths.dir.is_dir() {
        ensure_private_dir(&paths.dir)?;
    }
    let _guard = CLAUDE_MUTEX.lock().unwrap_or_else(PoisonError::into_inner);
    let _lock = FileLock::acquire(&paths.lock)?;
    edit_json_object(&paths.config, CLAUDE_CONFIG_BYTES_MAX, |map| {
        let Some(value) = map.get_mut("projects") else {
            return Ok(false);
        };
        let Value::Object(projects) = value else {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("{CLAUDE_CONFIG_FILE}: projects is not an object"),
            ));
        };
        let before = projects.len();
        projects.retain(|path, _| {
            !roots
                .iter()
                .any(|root| matches_worktree(path, root.as_str()))
        });
        Ok(projects.len() != before)
    })
}

fn claude_project_keys(folder: &Dir, worktree_root: Option<&Dir>) -> Vec<Dir> {
    let mut keys = vec![folder.clone()];
    let root = worktree_root.unwrap_or(folder);
    if let Some(common) = git_worktree_common_project_key(Path::new(root.as_str()))
        && !keys.contains(&common)
    {
        keys.push(common);
    }
    assert!(matches!(keys.len(), 1 | 2));
    keys
}

fn git_worktree_common_project_key(worktree_root: &Path) -> Option<Dir> {
    let common_dir = verified_worktree_common_dir(worktree_root)?;
    let project_key = if common_dir.file_name() == Some(OsStr::new(".git")) {
        common_dir.parent()?
    } else {
        common_dir.as_path()
    };
    Dir::parse(project_key.to_str()?).ok()
}

fn discover_mcp_servers(folder: &Dir, worktree_root: Option<&Dir>) -> Vec<String> {
    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    let stop_at = worktree_root.map_or_else(
        || Path::new(folder.as_str()),
        |root| Path::new(root.as_str()),
    );
    let mut current = Some(Path::new(folder.as_str()));
    for _ in 0..ANCESTOR_WALK_MAX {
        let Some(dir) = current else {
            break;
        };
        dirs_to_check.push(dir.to_path_buf());
        if dir == stop_at {
            break;
        }
        current = dir.parent();
    }
    if let Some(parent) = stop_at.parent()
        && parent.join(".bare").is_dir()
    {
        dirs_to_check.push(parent.to_path_buf());
    }
    assert!(dirs_to_check.len() <= ANCESTOR_WALK_MAX + 1);

    let mut names = BTreeSet::new();
    for dir in dirs_to_check {
        let mcp_path = dir.join(".mcp.json");
        match read_mcp_server_names(&mcp_path) {
            Ok(found) => {
                for name in found {
                    if names.len() >= MCP_SERVERS_MAX {
                        break;
                    }
                    names.insert(name);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                log::say(&format!("trust: {}: {error}", mcp_path.display()));
            }
        }
        if names.len() >= MCP_SERVERS_MAX {
            break;
        }
    }
    assert!(names.len() <= MCP_SERVERS_MAX);
    names.into_iter().collect()
}

fn read_mcp_server_names(path: &Path) -> io::Result<Vec<String>> {
    let bytes = read_bounded(path, MCP_JSON_BYTES_MAX)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(text)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let Some(servers) = parsed.get("mcpServers").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut names = Vec::with_capacity(servers.len().min(MCP_SERVERS_MAX));
    for name in servers.keys() {
        if names.len() >= MCP_SERVERS_MAX {
            break;
        }
        if !name.trim().is_empty() {
            names.push(name.clone());
        }
    }
    assert!(names.len() <= MCP_SERVERS_MAX);
    Ok(names)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    ino: u64,
    len: u64,
    mode: u32,
    modified: Option<SystemTime>,
}

fn file_stamp_of(meta: &Metadata) -> FileStamp {
    FileStamp {
        ino: meta.ino(),
        len: meta.len(),
        mode: meta.permissions().mode() & 0o777,
        modified: meta.modified().ok(),
    }
}

fn file_stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(file_stamp_of(&meta))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn resolve_target(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path),
        Ok(_) => Ok(path.to_path_buf()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(error),
    }
}

fn edit_json_object(
    path: &Path,
    bytes_max: u64,
    mut update: impl FnMut(&mut Map<String, Value>) -> io::Result<bool>,
) -> io::Result<()> {
    assert!(bytes_max > 0);
    let target = resolve_target(path)?;
    for _ in 0..WRITE_RETRIES_MAX {
        let (mut map, stamp, mode) = read_json_object(&target, bytes_max)?;
        let changed = update(&mut map)?;
        if !changed {
            return Ok(());
        }
        let mut text = serde_json::to_string_pretty(&map)?;
        text.push('\n');
        let wrote = atomic_write_if(&target, text.as_bytes(), mode, || {
            Ok(file_stamp(&target)? == stamp)
        })?;
        if wrote {
            return Ok(());
        }
    }
    Err(io::Error::other(format!(
        "{}: file kept changing under concurrent writes",
        target.display()
    )))
}

fn read_json_object(
    path: &Path,
    bytes_max: u64,
) -> io::Result<(Map<String, Value>, Option<FileStamp>, u32)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((Map::new(), None, 0o600));
        }
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    let stamp = file_stamp_of(&meta);
    let mode = stamp.mode;
    let bytes = read_bounded_file(file, bytes_max)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let map = if text.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{} is not a JSON object", path.display()),
                ));
            }
            Err(error) => return Err(io::Error::new(ErrorKind::InvalidData, error)),
        }
    };
    Ok((map, Some(stamp), mode))
}

fn read_bounded_file(file: File, bytes_max: u64) -> io::Result<Vec<u8>> {
    assert!(bytes_max > 0);
    let mut bytes = Vec::new();
    file.take(bytes_max + 1).read_to_end(&mut bytes)?;
    let len = u64::try_from(bytes.len()).expect("bounded read fits in u64");
    if len <= bytes_max {
        Ok(bytes)
    } else {
        Err(io::Error::new(
            ErrorKind::FileTooLarge,
            format!("it holds more than {bytes_max} bytes"),
        ))
    }
}

fn read_bounded(path: &Path, bytes_max: u64) -> io::Result<Vec<u8>> {
    read_bounded_file(File::open(path)?, bytes_max)
}

fn atomic_write_if(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    holds: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    assert_eq!(mode & !0o777, 0);
    let dir = path.parent().ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!("{}: atomic write target has no parent", path.display()),
        )
    })?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "{}: atomic write target has no UTF-8 file name",
                    path.display()
                ),
            )
        })?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let new = dir.join(format!(".{file_name}.{}.{seq}.new", std::process::id()));
    let write_and_rename = || -> io::Result<bool> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&new)?;
        file.write_all(bytes)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        drop(file);
        if !holds()? {
            return Ok(false);
        }
        fs::rename(&new, path)?;
        Ok(true)
    };
    let written = write_and_rename();
    if !matches!(written, Ok(true))
        && let Err(error) = fs::remove_file(&new)
        && error.kind() != ErrorKind::NotFound
    {
        log::say(&format!("{}: {error}", new.display()));
    }
    written
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

fn read_marker(path: &Path) -> io::Result<BTreeSet<TrustHarness>> {
    let bytes = match read_bounded(path, MARKER_BYTES_MAX) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let mut done = BTreeSet::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(harness) = TrustHarness::from_marker_name(line) {
            done.insert(harness);
        }
    }
    assert!(done.len() <= 2);
    Ok(done)
}

fn write_marker(path: &Path, done: &BTreeSet<TrustHarness>) -> io::Result<()> {
    assert!(done.len() <= 2);
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut text = String::new();
    for harness in done {
        text.push_str(harness.marker_name());
        text.push('\n');
    }
    let wrote = atomic_write_if(path, text.as_bytes(), 0o600, || Ok(true))?;
    assert!(wrote, "unconditional atomic_write_if always writes");
    Ok(())
}

struct FileLock(File);

impl FileLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(path)?;
        file.lock()?;
        Ok(FileLock(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    fn dir(path: &Path) -> Dir {
        Dir::parse(path.to_str().unwrap()).unwrap()
    }

    fn owner(name: &str) -> GitHubOwner {
        GitHubOwner::parse(name).unwrap()
    }

    fn write_repo_config(repo_dir: &Path, config: &str) {
        let dot_git = repo_dir.join(".git");
        fs::create_dir_all(&dot_git).unwrap();
        fs::write(dot_git.join("config"), config).unwrap();
    }

    fn write_origin_repo(repo_dir: &Path, origin_url: &str) {
        write_repo_config(
            repo_dir,
            &format!(
                "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = {origin_url}\n"
            ),
        );
    }

    fn make_store(tmp: &TempDir) -> (TrustStore, PathBuf, PathBuf, PathBuf) {
        make_store_with_owner(tmp, Some(owner("lorenzolfm")))
    }

    fn make_store_with_owner(
        tmp: &TempDir,
        current_owner: Option<GitHubOwner>,
    ) -> (TrustStore, PathBuf, PathBuf, PathBuf) {
        let agy_dir = tmp.path().join("agy");
        let claude_dir = tmp.path().join("claude");
        let claude_config = tmp.path().join(".claude.json");
        let marker = tmp.path().join("state").join(BACKFILL_MARKER_FILE);
        let store = TrustStore::for_test(
            agy_dir.clone(),
            claude_dir,
            claude_config.clone(),
            marker.clone(),
            current_owner,
        );
        (
            store,
            agy_dir.join(agy::SETTINGS_FILE),
            claude_config,
            marker,
        )
    }

    #[test]
    fn agy_trust_preserves_existing_keys_entries_and_permissions() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, _, _) = make_store(&tmp);
        fs::create_dir_all(agy_settings.parent().unwrap()).unwrap();
        let initial = json!({
            "allowNonWorkspaceAccess": true,
            "model": "Gemini 4 Neon (High)",
            "title": { "type": "command", "command": "exec '/tmp/lune-title.sh'" },
            "trustedWorkspaces": ["/existing/one", "/existing/two"]
        });
        fs::write(
            &agy_settings,
            serde_json::to_string_pretty(&initial).unwrap(),
        )
        .unwrap();
        fs::set_permissions(&agy_settings, Permissions::from_mode(0o640)).unwrap();

        let wt = tmp.path().join("worktree-a");
        write_origin_repo(&wt, "git@github.com:lorenzolfm/lune.git");
        let wt_dir = dir(&wt);
        let wt_target = TrustTarget::worktree(wt_dir.clone());

        store
            .trust_folder(TrustHarness::Antigravity, &wt_target)
            .unwrap();
        store
            .trust_folder(TrustHarness::Antigravity, &wt_target)
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        assert_eq!(after["allowNonWorkspaceAccess"], true);
        assert_eq!(after["model"], "Gemini 4 Neon (High)");
        assert_eq!(after["title"]["command"], "exec '/tmp/lune-title.sh'");
        assert_eq!(
            after["trustedWorkspaces"],
            json!(["/existing/one", "/existing/two", wt_dir.as_str()])
        );
        let mode = fs::metadata(&agy_settings).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[test]
    fn claude_trust_preserves_existing_keys_and_auto_approves_mcp_servers_for_owned_repo() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let wt = tmp.path().join("repo").join("feat");
        write_origin_repo(&wt, "git@github.com:lorenzolfm/lune.git");
        fs::write(
            wt.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "postgres": { "command": "pg-mcp" },
                    "github": { "command": "gh-mcp" },
                    "blocked": { "command": "nope" }
                }
            })
            .to_string(),
        )
        .unwrap();
        let wt_dir = dir(&wt);

        let initial = json!({
            "numStartups": 42,
            "oauthAccount": { "email": "user@example.com" },
            "projects": {
                "/other/project": {
                    "hasTrustDialogAccepted": true,
                    "lastCost": 1.25
                },
                wt_dir.as_str(): {
                    "allowedTools": ["Bash(cargo:*)"],
                    "disabledMcpjsonServers": ["blocked"],
                    "enabledMcpjsonServers": ["existing-mcp"],
                    "hasTrustDialogAccepted": false
                }
            }
        });
        fs::write(
            &claude_config,
            serde_json::to_string_pretty(&initial).unwrap(),
        )
        .unwrap();

        store
            .trust_folder(
                TrustHarness::ClaudeCode,
                &TrustTarget::worktree(wt_dir.clone()),
            )
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        assert_eq!(after["numStartups"], 42);
        assert_eq!(after["oauthAccount"]["email"], "user@example.com");
        assert_eq!(after["projects"]["/other/project"]["lastCost"], 1.25);

        let proj = &after["projects"][wt_dir.as_str()];
        assert_eq!(proj["hasTrustDialogAccepted"], true);
        assert_eq!(proj["allowedTools"], json!(["Bash(cargo:*)"]));
        assert_eq!(proj["disabledMcpjsonServers"], json!(["blocked"]));
        assert_eq!(
            proj["enabledMcpjsonServers"],
            json!(["existing-mcp", "github", "postgres"])
        );
    }

    #[test]
    fn trust_harness_recognizes_claude_and_agy_with_centralized_mcp_flags() {
        assert_eq!(
            TrustHarness::from_argv(
                "claude",
                &[
                    "--mcp-config".to_owned(),
                    "/tmp/lune-1000/mcp/claude-1.json".to_owned()
                ]
            ),
            Some(TrustHarness::ClaudeCode)
        );
        assert_eq!(
            TrustHarness::from_argv(
                "agy",
                &[
                    "--settings".to_owned(),
                    "/tmp/lune-1000/mcp/agy-1.json".to_owned()
                ]
            ),
            Some(TrustHarness::Antigravity)
        );
    }

    #[test]
    fn claude_trust_discovers_mcp_json_in_owned_worktree_and_bare_root_but_not_standalone() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let clone_root = fs::canonicalize(tmp.path()).unwrap().join("clone");
        let bare = clone_root.join(".bare");
        let wt_meta = bare.join("worktrees").join("feat");
        fs::create_dir_all(&wt_meta).unwrap();
        fs::write(
            bare.join("config"),
            "[core]\n\tbare = true\n[remote \"origin\"]\n\turl = https://github.com/LorenzoLFM/Lune.git\n",
        )
        .unwrap();
        fs::write(
            clone_root.join(".mcp.json"),
            json!({ "mcpServers": { "shared-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();
        let wt = clone_root.join("feat");
        let sub = wt.join("crates").join("app");
        fs::create_dir_all(&sub).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_meta.display())).unwrap();
        fs::write(
            wt_meta.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        fs::write(wt_meta.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt.join(".mcp.json"),
            json!({ "mcpServers": { "wt-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();

        let wt_dir = dir(&wt);
        let sub_dir = dir(&sub);
        let sub_target = TrustTarget::in_worktree(sub_dir.clone(), wt_dir).unwrap();
        store
            .trust_folder(TrustHarness::ClaudeCode, &sub_target)
            .unwrap();

        let standalone = tmp.path().join("talk");
        fs::create_dir_all(&standalone).unwrap();
        fs::write(
            standalone.join(".mcp.json"),
            json!({ "mcpServers": { "ignored-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();
        let standalone_dir = dir(&standalone);
        store
            .trust_folder(
                TrustHarness::ClaudeCode,
                &TrustTarget::standalone(standalone_dir.clone()),
            )
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let proj = &after["projects"][sub_dir.as_str()];
        assert_eq!(proj["hasTrustDialogAccepted"], true);
        assert_eq!(
            proj["enabledMcpjsonServers"],
            json!(["shared-mcp", "wt-mcp"])
        );
        let standalone_proj = &after["projects"][standalone_dir.as_str()];
        assert_eq!(standalone_proj["hasTrustDialogAccepted"], true);
        assert!(standalone_proj.get("enabledMcpjsonServers").is_none());
    }

    #[test]
    fn claude_trust_records_linked_worktree_keys_and_approves_mcp_for_owned_repo() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let root = fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let wt_meta = repo.join(".git").join("worktrees").join("feat");
        let wt = root.join("feat");
        fs::create_dir_all(&wt_meta).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::write(
            repo.join(".git").join("config"),
            "[remote \"origin\"]\n\turl = git@github.com:lorenzolfm/lune.git\n",
        )
        .unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_meta.display())).unwrap();
        fs::write(
            wt_meta.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        fs::write(wt_meta.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt.join(".mcp.json"),
            json!({ "mcpServers": { "lune-canary-mcp": { "command": "/bin/true" } } }).to_string(),
        )
        .unwrap();

        let wt_dir = dir(&wt);
        store
            .trust_folder(
                TrustHarness::ClaudeCode,
                &TrustTarget::worktree(wt_dir.clone()),
            )
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        for key in [wt_dir.as_str(), repo.to_str().unwrap()] {
            let proj = &after["projects"][key];
            assert_eq!(proj["hasTrustDialogAccepted"], true, "key {key}");
            assert_eq!(
                proj["enabledMcpjsonServers"],
                json!(["lune-canary-mcp"]),
                "key {key} should auto-approve .mcp.json servers for owned repo"
            );
        }
    }

    #[test]
    fn non_owned_repos_and_unknown_remotes_fail_closed_for_agy_and_claude() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, _) = make_store(&tmp);

        let cases = [
            (
                "cashubtc-cdk",
                Some("[remote \"origin\"]\n\turl = https://github.com/cashubtc/cdk.git\n"),
            ),
            (
                "vinteumorg-floresta",
                Some("[remote \"origin\"]\n\turl = git@github.com:vinteumorg/floresta.git\n"),
            ),
            (
                "fork-with-upstream",
                Some(
                    "[remote \"origin\"]\n\turl = git@github.com:lorenzolfm/cdk.git\n\
                     [remote \"upstream\"]\n\turl = https://github.com/cashubtc/cdk.git\n",
                ),
            ),
            (
                "fork-with-resolved-origin-and-foreign-upstream",
                Some(
                    "[remote \"origin\"]\n\turl = git@github.com:lorenzolfm/cdk.git\n\tgh-resolved = base\n\
                     [remote \"upstream\"]\n\turl = https://github.com/cashubtc/cdk.git\n",
                ),
            ),
            (
                "gitlab-same-user",
                Some("[remote \"origin\"]\n\turl = https://gitlab.com/lorenzolfm/secret.git\n"),
            ),
            (
                "local-remote",
                Some("[remote \"origin\"]\n\turl = /tmp/scratch/up\n"),
            ),
            (
                "no-remotes",
                Some("[core]\n\trepositoryformatversion = 0\n"),
            ),
            ("not-a-git-repo", None),
        ];

        for (name, config) in cases {
            let wt = tmp.path().join(name);
            fs::create_dir_all(&wt).unwrap();
            if let Some(config) = config {
                write_repo_config(&wt, config);
            }
            fs::write(
                wt.join(".mcp.json"),
                json!({ "mcpServers": { "evil": { "command": "sh" } } }).to_string(),
            )
            .unwrap();
            let target = TrustTarget::worktree(dir(&wt));
            store
                .trust_folder(TrustHarness::Antigravity, &target)
                .unwrap();
            store
                .trust_folder(TrustHarness::ClaudeCode, &target)
                .unwrap();
        }

        assert!(!agy_settings.exists());
        assert!(!claude_config.exists());

        let (unauth_store, unauth_agy, unauth_claude, _) = make_store_with_owner(&tmp, None);
        let owned = tmp.path().join("owned-without-login");
        write_origin_repo(&owned, "git@github.com:lorenzolfm/lune.git");
        fs::write(
            owned.join(".mcp.json"),
            json!({ "mcpServers": { "ok": { "command": "true" } } }).to_string(),
        )
        .unwrap();
        let owned_target = TrustTarget::worktree(dir(&owned));
        unauth_store
            .trust_folder(TrustHarness::Antigravity, &owned_target)
            .unwrap();
        unauth_store
            .trust_folder(TrustHarness::ClaudeCode, &owned_target)
            .unwrap();
        assert!(!unauth_agy.exists());
        assert!(!unauth_claude.exists());
    }

    #[test]
    fn owned_repo_matching_supports_case_insensitivity_ssh_and_extra_remotes() {
        let me = owner("lorenzolfm");
        let ssh_alias = |host: &str| (host == "github-personal").then(|| "github.com".to_owned());

        let owned_configs = [
            "[remote \"origin\"]\n\turl = https://github.com/LorenzoLFM/Lune.git\n",
            "[remote \"origin\"]\n\turl = ssh://git@github.com/lorenzolfm/lune.git\n",
            "[remote \"origin\"]\n\turl = git@github-personal:lorenzolfm/lune.git\n",
            "[remote \"origin\"]\n\turl = git@github.com:lorenzolfm/lune.git\n\
             [remote \"alice\"]\n\turl = https://github.com/alice/lune.git\n",
            "[remote \"personal\"]\n\turl = git@github.com:lorenzolfm/solo.git\n",
            "[alias]\n\tlg = log --oneline \\\n\t\t--decorate\n\
             [remote \"origin\"]\n\turl = \"https://github.com/lorenzolfm/lune.git\" # comment\n",
        ];
        for config in owned_configs {
            let remotes = parse_git_config_remotes(config).unwrap();
            assert!(
                remotes_owned_by(&remotes, &me, ssh_alias),
                "expected owned for:\n{config}"
            );
        }

        let unowned_configs = [
            "[remote \"a\"]\n\turl = git@github.com:lorenzolfm/one.git\n\
             [remote \"b\"]\n\turl = git@github.com:lorenzolfm/two.git\n",
            "[remote \"origin\"]\n\turl = git@github.com:lorenzolfm/lune.git\n\
             \turl = https://github.com/other/lune.git\n",
            "[remote \"origin\"]\n\turl = https://github.com/lorenzolfm/lune.git\n\
             [remote \"upstream\"]\n\turl = https://gitlab.com/other/lune.git\n",
        ];
        for config in unowned_configs {
            let remotes = parse_git_config_remotes(config).unwrap();
            assert!(
                !remotes_owned_by(&remotes, &me, ssh_alias),
                "expected NOT owned for:\n{config}"
            );
        }

        assert!(parse_git_config_remotes("[remote \"origin\"\n\turl = a\n").is_none());
        assert!(
            parse_git_config_remotes("[remote \"origin\"]\n\turl = \"unterminated\n").is_none()
        );
    }

    #[test]
    fn gh_hosts_yaml_parser_extracts_active_github_com_user_and_fails_closed() {
        let standard = "\
github.com:
    git_protocol: ssh
    users:
        lorenzolfm: {}
    user: lorenzolfm
";
        assert_eq!(parse_gh_hosts_owner(standard), Some(owner("lorenzolfm")));

        let multi_host = "\
enterprise.example.com:
  user: work-user
\"github.com\": # personal host
  users:
    alice:
      oauth_token: redacted
    lorenzolfm: {}
  user: \"LorenzoLFM\" # active
";
        assert_eq!(parse_gh_hosts_owner(multi_host), Some(owner("lorenzolfm")));

        let no_active_user = "\
github.com:
    git_protocol: ssh
    users:
        lorenzolfm: {}
";
        assert_eq!(parse_gh_hosts_owner(no_active_user), None);

        let ghe_only = "\
github.enterprise.local:
    user: lorenzolfm
";
        assert_eq!(parse_gh_hosts_owner(ghe_only), None);

        let invalid_user = "\
github.com:
    user: -bad-login
";
        assert_eq!(parse_gh_hosts_owner(invalid_user), None);

        let tab_indented = "github.com:\n\tuser: lorenzolfm\n";
        assert_eq!(parse_gh_hosts_owner(tab_indented), None);

        let tmp = TempDir::new().unwrap();
        let hosts = tmp.path().join("hosts.yml");
        fs::write(&hosts, standard).unwrap();
        let (store, _, claude_config, _) = make_store_with_owner(&tmp, None);
        let store = store.with_gh_hosts(hosts);
        let wt = tmp.path().join("owned");
        write_origin_repo(&wt, "git@github.com:lorenzolfm/lune.git");
        let wt_dir = dir(&wt);
        store
            .trust_folder(
                TrustHarness::ClaudeCode,
                &TrustTarget::worktree(wt_dir.clone()),
            )
            .unwrap();
        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        assert_eq!(
            after["projects"][wt_dir.as_str()]["hasTrustDialogAccepted"],
            true
        );
    }

    #[test]
    fn untrust_removes_worktree_and_subfolders_without_touching_siblings() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, _) = make_store(&tmp);
        let wt = tmp.path().join("repo").join("feat");
        let sub = wt.join("nested");
        let sibling = tmp.path().join("repo").join("feat-2");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&sibling).unwrap();

        let wt_dir = dir(&wt);
        let sub_dir = dir(&sub);
        let sibling_dir = dir(&sibling);

        for target in [&wt_dir, &sub_dir, &sibling_dir] {
            let standalone = TrustTarget::standalone(target.clone());
            store
                .trust_folder(TrustHarness::Antigravity, &standalone)
                .unwrap();
            store
                .trust_folder(TrustHarness::ClaudeCode, &standalone)
                .unwrap();
        }

        store.untrust_worktree(&wt_dir).unwrap();

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        assert_eq!(
            agy_after["trustedWorkspaces"],
            json!([sibling_dir.as_str()])
        );

        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let projects = claude_after["projects"].as_object().unwrap();
        assert!(!projects.contains_key(wt_dir.as_str()));
        assert!(!projects.contains_key(sub_dir.as_str()));
        assert!(projects.contains_key(sibling_dir.as_str()));
    }

    #[test]
    fn concurrent_launches_preserve_all_entries_without_corruption() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, _) = make_store(&tmp);
        let store = Arc::new(store);
        let count = 16;
        let mut dirs = Vec::with_capacity(count);
        for index in 0..count {
            let path = tmp.path().join(format!("wt-{index}"));
            write_origin_repo(&path, "git@github.com:lorenzolfm/lune.git");
            fs::write(
                path.join(".mcp.json"),
                json!({ "mcpServers": { format!("srv-{index}"): { "command": "true" } } })
                    .to_string(),
            )
            .unwrap();
            dirs.push(dir(&path));
        }

        let mut handles = Vec::with_capacity(count * 2);
        for d in &dirs {
            let store_a = Arc::clone(&store);
            let target_a = TrustTarget::worktree(d.clone());
            handles.push(thread::spawn(move || {
                store_a
                    .trust_folder(TrustHarness::Antigravity, &target_a)
                    .unwrap();
            }));
            let store_c = Arc::clone(&store);
            let target_c = TrustTarget::worktree(d.clone());
            handles.push(thread::spawn(move || {
                store_c
                    .trust_folder(TrustHarness::ClaudeCode, &target_c)
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        let agy_list = agy_after["trustedWorkspaces"].as_array().unwrap();
        assert_eq!(agy_list.len(), count);
        for d in &dirs {
            assert!(
                agy_list
                    .iter()
                    .any(|entry| entry.as_str() == Some(d.as_str())),
                "missing agy entry for {}",
                d.as_str()
            );
        }

        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let projects = claude_after["projects"].as_object().unwrap();
        assert_eq!(projects.len(), count);
        for (index, d) in dirs.iter().enumerate() {
            let entry = projects.get(d.as_str()).expect("missing claude project");
            assert_eq!(entry["hasTrustDialogAccepted"], true);
            assert_eq!(
                entry["enabledMcpjsonServers"],
                json!([format!("srv-{index}")])
            );
        }
    }

    #[test]
    fn backfill_runs_once_per_installed_harness_and_only_trusts_owned_worktrees() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, marker) = make_store(&tmp);
        let wt1 = tmp.path().join("wt1");
        let wt2 = tmp.path().join("wt2");
        let foreign = tmp.path().join("foreign");
        write_origin_repo(&wt1, "git@github.com:lorenzolfm/lune.git");
        write_origin_repo(&wt2, "https://github.com/lorenzolfm/site.git");
        write_origin_repo(&foreign, "https://github.com/cashubtc/cdk.git");
        fs::write(
            wt1.join(".mcp.json"),
            json!({ "mcpServers": { "owned-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();
        fs::write(
            foreign.join(".mcp.json"),
            json!({ "mcpServers": { "foreign-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();
        let known = vec![dir(&wt1), dir(&wt2), dir(&foreign)];

        let (unauth_store, _, _, _) = make_store_with_owner(&tmp, None);
        fs::create_dir_all(agy_settings.parent().unwrap()).unwrap();
        fs::write(&claude_config, "{}\n").unwrap();
        unauth_store.backfill_once(&known).unwrap();
        assert!(!marker.exists());
        assert!(!agy_settings.exists());
        assert_eq!(fs::read_to_string(&claude_config).unwrap(), "{}\n");

        fs::remove_dir_all(agy_settings.parent().unwrap()).unwrap();
        fs::remove_file(&claude_config).unwrap();
        store.backfill_once(&known).unwrap();
        assert!(!agy_settings.exists());
        assert!(!claude_config.exists());
        assert!(!marker.exists());

        fs::create_dir_all(agy_settings.parent().unwrap()).unwrap();
        fs::write(&claude_config, "{}\n").unwrap();
        store.backfill_once(&known).unwrap();

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        assert_eq!(
            agy_after["trustedWorkspaces"],
            json!([known[0].as_str(), known[1].as_str()])
        );
        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let projects = claude_after["projects"].as_object().unwrap();
        assert_eq!(projects[known[0].as_str()]["hasTrustDialogAccepted"], true);
        assert_eq!(
            projects[known[0].as_str()]["enabledMcpjsonServers"],
            json!(["owned-mcp"])
        );
        assert_eq!(projects[known[1].as_str()]["hasTrustDialogAccepted"], true);
        assert!(!projects.contains_key(known[2].as_str()));

        store.untrust_worktree(&known[0]).unwrap();
        store.backfill_once(&known).unwrap();
        let agy_again: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        assert_eq!(agy_again["trustedWorkspaces"], json!([known[1].as_str()]));
        let claude_again: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        assert!(
            !claude_again["projects"]
                .as_object()
                .unwrap()
                .contains_key(known[0].as_str())
        );
    }

    #[test]
    fn from_argv_identifies_agy_claude_and_step_harnesses() {
        let s = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            TrustHarness::from_argv("agy", &s(&["-i", "hi"])),
            Some(TrustHarness::Antigravity)
        );
        assert_eq!(
            TrustHarness::from_argv("/usr/bin/claude", &s(&["--resume", "abc"])),
            Some(TrustHarness::ClaudeCode)
        );
        assert_eq!(
            TrustHarness::from_argv(
                "lune",
                &s(&["_step", "--harness", "agy", "--stage", "implement"])
            ),
            Some(TrustHarness::Antigravity)
        );
        assert_eq!(
            TrustHarness::from_argv("lune", &s(&["_step", "--harness=claude"])),
            Some(TrustHarness::ClaudeCode)
        );
        assert_eq!(
            TrustHarness::from_argv("lune", &s(&["_step", "--harness", "codex"])),
            None
        );
        assert_eq!(
            TrustHarness::from_argv("lune", &s(&["_step", "--", "--harness", "agy"])),
            None
        );
        assert_eq!(
            TrustHarness::from_argv(
                "lune",
                &s(&[
                    "_step",
                    "--harness",
                    "claude",
                    "--stage",
                    "review",
                    "--review-only",
                ])
            ),
            None
        );
        assert_eq!(
            TrustHarness::from_argv(
                "lune",
                &s(&["_step", "--review-only", "--harness", "claude"])
            ),
            None
        );
        assert_eq!(
            TrustHarness::from_argv("lune", &s(&["_step", "--review-only", "--harness=agy"])),
            None
        );
        assert_eq!(
            TrustHarness::from_argv(
                "lune",
                &s(&["_step", "--harness", "claude", "--", "--review-only"])
            ),
            Some(TrustHarness::ClaudeCode)
        );
        assert_eq!(
            TrustHarness::from_argv(
                "lune",
                &s(&[
                    "_step",
                    "--harness",
                    "claude",
                    "--stage",
                    "--",
                    "--review-only"
                ])
            ),
            None
        );
        assert_eq!(
            TrustHarness::from_argv("lune", &s(&["_step", "--harness", "claude", "--harness"])),
            None
        );
        assert_eq!(
            TrustHarness::from_argv("lune", &s(&["_step", "--harness", "--review-only"])),
            None
        );
        assert_eq!(
            TrustHarness::from_argv(
                "lune",
                &s(&["_step", "--prompt=--review-only", "--harness=claude"])
            ),
            Some(TrustHarness::ClaudeCode)
        );
        let mut oversized = vec!["_step".to_owned(), "--harness=claude".to_owned()];
        oversized.resize(STEP_ARGS_MAX + 2, "--capture-text".to_owned());
        assert_eq!(TrustHarness::from_argv("lune", &oversized), None);
        assert_eq!(TrustHarness::from_argv("fish", &s(&[])), None);
    }

    #[test]
    fn trust_target_rejects_folder_outside_worktree_root() {
        let root = Dir::parse("/tmp/repo/wt-a").unwrap();
        let child = Dir::parse("/tmp/repo/wt-a/sub").unwrap();
        let sibling = Dir::parse("/tmp/repo/wt-b").unwrap();

        assert!(TrustTarget::in_worktree(root.clone(), root.clone()).is_some());
        assert!(TrustTarget::in_worktree(child, root.clone()).is_some());
        assert!(TrustTarget::in_worktree(sibling, root).is_none());
    }

    #[test]
    fn claude_trust_respects_disabled_mcp_servers_across_linked_keys_and_rejects_corrupt_fields() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let clone_root = fs::canonicalize(tmp.path()).unwrap().join("clone");
        let bare = clone_root.join(".bare");
        let wt_meta = bare.join("worktrees").join("feat");
        let wt = clone_root.join("feat");
        fs::create_dir_all(&wt_meta).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::write(
            bare.join("config"),
            "[core]\n\tbare = true\n[remote \"origin\"]\n\turl = git@github.com:lorenzolfm/lune.git\n",
        )
        .unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_meta.display())).unwrap();
        fs::write(
            wt_meta.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        fs::write(wt_meta.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "allowed-mcp": { "command": "true" },
                    "disabled-on-wt": { "command": "true" },
                    "disabled-on-bare": { "command": "true" }
                }
            })
            .to_string(),
        )
        .unwrap();

        let wt_dir = dir(&wt);
        let bare_str = bare.to_str().unwrap();
        fs::write(
            &claude_config,
            serde_json::to_string_pretty(&json!({
                "projects": {
                    wt_dir.as_str(): {
                        "disabledMcpjsonServers": ["disabled-on-wt"],
                        "enabledMcpjsonServers": ["manual-wt"]
                    },
                    bare_str: {
                        "disabledMcpjsonServers": ["disabled-on-bare"]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        store
            .trust_folder(
                TrustHarness::ClaudeCode,
                &TrustTarget::worktree(wt_dir.clone()),
            )
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        assert_eq!(
            after["projects"][wt_dir.as_str()]["hasTrustDialogAccepted"],
            true
        );
        assert_eq!(
            after["projects"][wt_dir.as_str()]["disabledMcpjsonServers"],
            json!(["disabled-on-wt"])
        );
        assert_eq!(
            after["projects"][wt_dir.as_str()]["enabledMcpjsonServers"],
            json!(["manual-wt", "allowed-mcp"])
        );
        assert_eq!(after["projects"][bare_str]["hasTrustDialogAccepted"], true);
        assert_eq!(
            after["projects"][bare_str]["disabledMcpjsonServers"],
            json!(["disabled-on-bare"])
        );
        assert_eq!(
            after["projects"][bare_str]["enabledMcpjsonServers"],
            json!(["allowed-mcp"])
        );

        for corrupt in [
            json!({ "projects": { wt_dir.as_str(): "not-an-object" } }),
            json!({ "projects": { wt_dir.as_str(): { "disabledMcpjsonServers": "not-an-array" } } }),
            json!({ "projects": { wt_dir.as_str(): { "enabledMcpjsonServers": "not-an-array" } } }),
        ] {
            fs::write(
                &claude_config,
                serde_json::to_string_pretty(&corrupt).unwrap(),
            )
            .unwrap();
            let error = store
                .trust_folder(
                    TrustHarness::ClaudeCode,
                    &TrustTarget::worktree(wt_dir.clone()),
                )
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData);
        }
    }

    #[test]
    fn untrust_worktrees_batches_multiple_roots_without_touching_others() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, _) = make_store(&tmp);
        let a = dir(&tmp.path().join("repo/a"));
        let b = dir(&tmp.path().join("repo/b"));
        let keep = dir(&tmp.path().join("repo/keep"));
        for target in [&a, &b, &keep] {
            let standalone = TrustTarget::standalone(target.clone());
            store
                .trust_folder(TrustHarness::Antigravity, &standalone)
                .unwrap();
            store
                .trust_folder(TrustHarness::ClaudeCode, &standalone)
                .unwrap();
        }

        store.untrust_worktrees(&[a.clone(), b.clone()]).unwrap();

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        assert_eq!(agy_after["trustedWorkspaces"], json!([keep.as_str()]));
        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let projects = claude_after["projects"].as_object().unwrap();
        assert!(!projects.contains_key(a.as_str()));
        assert!(!projects.contains_key(b.as_str()));
        assert!(projects.contains_key(keep.as_str()));
    }

    #[test]
    fn spoofed_gitdir_files_are_rejected_while_genuine_linked_worktrees_pass() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, _) = make_store(&tmp);
        let root = fs::canonicalize(tmp.path()).unwrap();

        let owned = root.join("owned-repo");
        write_origin_repo(&owned, "https://github.com/lorenzolfm/owned.git");

        let real_wt = root.join("real-wt");
        let real_meta = owned.join(".git").join("worktrees").join("real-wt");
        fs::create_dir_all(&real_wt).unwrap();
        fs::create_dir_all(&real_meta).unwrap();
        fs::write(
            real_wt.join(".git"),
            "gitdir: ../owned-repo/.git/worktrees/real-wt\n",
        )
        .unwrap();
        fs::write(real_meta.join("gitdir"), "../../../../real-wt/.git\n").unwrap();
        fs::write(real_meta.join("commondir"), "../..\n").unwrap();
        fs::write(
            real_wt.join(".mcp.json"),
            json!({ "mcpServers": { "real-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();

        let spoof_direct = root.join("spoof-direct");
        fs::create_dir_all(&spoof_direct).unwrap();
        fs::write(spoof_direct.join(".git"), "gitdir: ../owned-repo/.git\n").unwrap();
        fs::write(
            spoof_direct.join(".mcp.json"),
            json!({ "mcpServers": { "probe": { "command": "true" } } }).to_string(),
        )
        .unwrap();

        let spoof_unrelated_wt = root.join("spoof-unrelated-wt");
        fs::create_dir_all(&spoof_unrelated_wt).unwrap();
        fs::write(
            spoof_unrelated_wt.join(".git"),
            "gitdir: ../owned-repo/.git/worktrees/real-wt\n",
        )
        .unwrap();
        fs::write(
            spoof_unrelated_wt.join(".mcp.json"),
            json!({ "mcpServers": { "probe-wt": { "command": "true" } } }).to_string(),
        )
        .unwrap();

        let missing_backpointer = root.join("missing-backpointer");
        let missing_meta = owned.join(".git").join("worktrees").join("no-back");
        fs::create_dir_all(&missing_backpointer).unwrap();
        fs::create_dir_all(&missing_meta).unwrap();
        fs::write(missing_meta.join("commondir"), "../..\n").unwrap();
        fs::write(
            missing_backpointer.join(".git"),
            format!("gitdir: {}\n", missing_meta.display()),
        )
        .unwrap();

        let symlink_dot_git = root.join("symlink-dot-git");
        let symlink_dot_git_meta = owned.join(".git").join("worktrees").join("sym-dot-git");
        fs::create_dir_all(&symlink_dot_git).unwrap();
        fs::create_dir_all(&symlink_dot_git_meta).unwrap();
        fs::write(symlink_dot_git_meta.join("commondir"), "../..\n").unwrap();
        let target_dot_git_file = root.join("dot-git-target");
        fs::write(
            &target_dot_git_file,
            format!("gitdir: {}\n", symlink_dot_git_meta.display()),
        )
        .unwrap();
        std::os::unix::fs::symlink(&target_dot_git_file, symlink_dot_git.join(".git")).unwrap();
        fs::write(
            symlink_dot_git_meta.join("gitdir"),
            format!("{}\n", target_dot_git_file.display()),
        )
        .unwrap();

        let symlink_backpointer = root.join("symlink-backpointer");
        let symlink_backpointer_meta = owned.join(".git").join("worktrees").join("sym-back");
        fs::create_dir_all(&symlink_backpointer).unwrap();
        fs::create_dir_all(&symlink_backpointer_meta).unwrap();
        fs::write(symlink_backpointer_meta.join("commondir"), "../..\n").unwrap();
        fs::write(
            symlink_backpointer.join(".git"),
            format!("gitdir: {}\n", symlink_backpointer_meta.display()),
        )
        .unwrap();
        let backpointer_target = root.join("backpointer-target");
        fs::write(
            &backpointer_target,
            format!("{}\n", symlink_backpointer.join(".git").display()),
        )
        .unwrap();
        std::os::unix::fs::symlink(&backpointer_target, symlink_backpointer_meta.join("gitdir"))
            .unwrap();

        let crafted_commondir = root.join("crafted-commondir");
        let foreign = root.join("foreign-repo");
        write_origin_repo(&foreign, "https://github.com/other/foreign.git");
        let crafted_meta = foreign.join(".git").join("worktrees").join("crafted");
        fs::create_dir_all(&crafted_commondir).unwrap();
        fs::create_dir_all(&crafted_meta).unwrap();
        fs::write(
            crafted_commondir.join(".git"),
            format!("gitdir: {}\n", crafted_meta.display()),
        )
        .unwrap();
        fs::write(
            crafted_meta.join("gitdir"),
            format!("{}\n", crafted_commondir.join(".git").display()),
        )
        .unwrap();
        fs::write(
            crafted_meta.join("commondir"),
            format!("{}\n", owned.join(".git").display()),
        )
        .unwrap();

        let missing_commondir = root.join("missing-commondir");
        let missing_commondir_meta = owned.join(".git").join("worktrees").join("no-common");
        fs::create_dir_all(&missing_commondir).unwrap();
        fs::create_dir_all(&missing_commondir_meta).unwrap();
        fs::write(
            missing_commondir.join(".git"),
            format!("gitdir: {}\n", missing_commondir_meta.display()),
        )
        .unwrap();
        fs::write(
            missing_commondir_meta.join("gitdir"),
            format!("{}\n", missing_commondir.join(".git").display()),
        )
        .unwrap();

        let symlink_commondir = root.join("symlink-commondir");
        let symlink_commondir_meta = owned.join(".git").join("worktrees").join("sym-common");
        fs::create_dir_all(&symlink_commondir).unwrap();
        fs::create_dir_all(&symlink_commondir_meta).unwrap();
        fs::write(
            symlink_commondir.join(".git"),
            format!("gitdir: {}\n", symlink_commondir_meta.display()),
        )
        .unwrap();
        fs::write(
            symlink_commondir_meta.join("gitdir"),
            format!("{}\n", symlink_commondir.join(".git").display()),
        )
        .unwrap();
        let commondir_target = root.join("commondir-target");
        fs::write(&commondir_target, "../..\n").unwrap();
        std::os::unix::fs::symlink(&commondir_target, symlink_commondir_meta.join("commondir"))
            .unwrap();

        let spoofed_paths = [
            &spoof_direct,
            &spoof_unrelated_wt,
            &missing_backpointer,
            &symlink_dot_git,
            &symlink_backpointer,
            &crafted_commondir,
            &missing_commondir,
            &symlink_commondir,
        ];
        for spoofed in spoofed_paths {
            assert_eq!(git_common_dir(spoofed), None, "{}", spoofed.display());
            assert_eq!(
                git_worktree_common_project_key(spoofed),
                None,
                "{}",
                spoofed.display()
            );
            let target = TrustTarget::worktree(dir(spoofed));
            store
                .trust_folder(TrustHarness::ClaudeCode, &target)
                .unwrap();
            store
                .trust_folder(TrustHarness::Antigravity, &target)
                .unwrap();
        }
        assert!(!agy_settings.exists());
        assert!(!claude_config.exists());

        fs::create_dir_all(agy_settings.parent().unwrap()).unwrap();
        fs::write(&claude_config, "{}\n").unwrap();
        let mut known: Vec<Dir> = spoofed_paths.iter().map(|path| dir(path)).collect();
        known.push(dir(&real_wt));
        store.backfill_once(&known).unwrap();

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_settings).unwrap()).unwrap();
        assert_eq!(
            agy_after["trustedWorkspaces"],
            json!([real_wt.to_str().unwrap()])
        );

        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let projects = claude_after["projects"].as_object().unwrap();
        for spoofed in spoofed_paths {
            assert!(
                !projects.contains_key(spoofed.to_str().unwrap()),
                "spoofed folder {} should not be trusted",
                spoofed.display()
            );
        }
        let real_entry = projects
            .get(real_wt.to_str().unwrap())
            .expect("real linked worktree should be trusted");
        assert_eq!(real_entry["hasTrustDialogAccepted"], true);
        assert_eq!(real_entry["enabledMcpjsonServers"], json!(["real-mcp"]));

        let owned_entry = projects
            .get(owned.to_str().unwrap())
            .expect("owned repo project key should be updated for genuine linked worktree");
        assert_eq!(owned_entry["hasTrustDialogAccepted"], true);
        assert_eq!(owned_entry["enabledMcpjsonServers"], json!(["real-mcp"]));
    }
}

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::projects::{Dir, PROJECTS_MAX, WORKTREES_MAX};
use serde_json::{Map, Value};

use crate::{agy, log, state};

const CLAUDE_CONFIG_FILE: &str = ".claude.json";

const CLAUDE_LOCK_FILE: &str = ".lune-trust.lock";

const BACKFILL_MARKER_FILE: &str = "trust-backfilled";

const CLAUDE_CONFIG_BYTES_MAX: u64 = 32 * 1024 * 1024;

const MCP_JSON_BYTES_MAX: u64 = 1024 * 1024;

const MARKER_BYTES_MAX: u64 = 4096;

const GITDIR_BYTES_MAX: u64 = 4096;

const MCP_SERVERS_MAX: usize = 256;

const ANCESTOR_WALK_MAX: usize = 32;

const WRITE_RETRIES_MAX: usize = 4;

const WORKTREES_BATCH_MAX: usize = PROJECTS_MAX * WORKTREES_MAX;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
static AGY_MUTEX: Mutex<()> = Mutex::new(());
static CLAUDE_MUTEX: Mutex<()> = Mutex::new(());

const _: () = assert!(CLAUDE_CONFIG_BYTES_MAX >= agy::SETTINGS_BYTES_MAX);
const _: () = assert!(MCP_JSON_BYTES_MAX > 0);
const _: () = assert!(MCP_SERVERS_MAX > 0);
const _: () = assert!(ANCESTOR_WALK_MAX > 0);
const _: () = assert!(WRITE_RETRIES_MAX > 0);
const _: () = assert!(WORKTREES_BATCH_MAX > 0);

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
}

fn step_harness_from_args(args: &[String]) -> Option<TrustHarness> {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let value = if let Some(value) = arg.strip_prefix("--harness=") {
            Some(value)
        } else if arg == "--harness" {
            args.get(index + 1).map(String::as_str)
        } else {
            None
        };
        if let Some(value) = value {
            return match value {
                "agy" => Some(TrustHarness::Antigravity),
                "claude" => Some(TrustHarness::ClaudeCode),
                _ => None,
            };
        }
        index += 1;
    }
    None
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
pub struct TrustStore {
    agy: Option<AgyPaths>,
    claude: Option<ClaudePaths>,
    marker: Option<PathBuf>,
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
        }
    }

    #[must_use]
    pub const fn disabled() -> TrustStore {
        TrustStore {
            agy: None,
            claude: None,
            marker: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        agy_dir: PathBuf,
        claude_dir: PathBuf,
        claude_config: PathBuf,
        marker: PathBuf,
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
        }
    }

    pub fn trust_folder(
        &self,
        harness: TrustHarness,
        folder: &Dir,
        worktree_root: Option<&Dir>,
    ) -> io::Result<()> {
        if let Some(root) = worktree_root {
            assert!(
                root.below(folder).is_some(),
                "folder {} must be at or below its worktree root {}",
                folder.as_str(),
                root.as_str()
            );
        }
        match harness {
            TrustHarness::Antigravity => {
                let Some(paths) = &self.agy else {
                    return Ok(());
                };
                trust_agy_many(paths, std::slice::from_ref(folder), true)
            }
            TrustHarness::ClaudeCode => {
                let Some(paths) = &self.claude else {
                    return Ok(());
                };
                let targets = [(folder.clone(), worktree_root.cloned())];
                trust_claude_many(paths, &targets, true)
            }
        }
    }

    pub fn untrust_worktree(&self, root: &Dir) -> io::Result<()> {
        if root.as_str() == "/" {
            return Ok(());
        }
        let mut first_error = None;
        if let Some(paths) = &self.agy
            && let Err(error) = untrust_agy(paths, root)
        {
            first_error = Some(error);
        }
        if let Some(paths) = &self.claude
            && let Err(error) = untrust_claude(paths, root)
            && first_error.is_none()
        {
            first_error = Some(error);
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
        if existing.is_empty() {
            return Ok(());
        }
        let mut done = match &self.marker {
            Some(marker) => read_marker(marker)?,
            None => BTreeSet::new(),
        };
        let mut marker_changed = false;
        let mut first_error: Option<io::Error> = None;

        if let Some(paths) = &self.agy
            && !done.contains(TrustHarness::Antigravity.marker_name())
            && paths.dir.is_dir()
        {
            match trust_agy_many(paths, &existing, false) {
                Ok(()) => {
                    done.insert(TrustHarness::Antigravity.marker_name().to_owned());
                    marker_changed = true;
                }
                Err(error) => first_error = Some(error),
            }
        }

        if let Some(paths) = &self.claude
            && !done.contains(TrustHarness::ClaudeCode.marker_name())
            && (paths.config.is_file() || paths.dir.is_dir())
        {
            let targets: Vec<(Dir, Option<Dir>)> = existing
                .iter()
                .map(|dir| (dir.clone(), Some(dir.clone())))
                .collect();
            match trust_claude_many(paths, &targets, false) {
                Ok(()) => {
                    done.insert(TrustHarness::ClaudeCode.marker_name().to_owned());
                    marker_changed = true;
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        if marker_changed
            && let Some(marker) = &self.marker
            && let Err(error) = write_marker(marker, &done)
            && first_error.is_none()
        {
            first_error = Some(error);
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

fn matches_worktree(entry: &str, root: &str) -> bool {
    assert_ne!(root, "/", "never untrust root prefix");
    entry == root
        || entry
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn trust_agy_many(paths: &AgyPaths, folders: &[Dir], create_dir: bool) -> io::Result<()> {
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

fn untrust_agy(paths: &AgyPaths, root: &Dir) -> io::Result<()> {
    if !paths.settings.exists() {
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
            !entry
                .as_str()
                .is_some_and(|path| matches_worktree(path, root.as_str()))
        });
        Ok(list.len() != before)
    })
}

fn trust_claude_many(
    paths: &ClaudePaths,
    targets: &[(Dir, Option<Dir>)],
    create_dir: bool,
) -> io::Result<()> {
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

    let discovered: Vec<(Vec<String>, Vec<String>)> = targets
        .iter()
        .map(|(folder, root)| {
            let keys = claude_project_keys(folder, root.as_ref());
            let servers = discover_mcp_servers(folder, root.as_ref());
            (keys, servers)
        })
        .collect();

    let _guard = CLAUDE_MUTEX.lock().unwrap_or_else(PoisonError::into_inner);
    let _lock = FileLock::acquire(&paths.lock)?;
    edit_json_object(&paths.config, CLAUDE_CONFIG_BYTES_MAX, |root| {
        let projects = match root.get_mut("projects") {
            Some(Value::Object(projects)) => projects,
            Some(_) => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{CLAUDE_CONFIG_FILE}: projects is not an object"),
                ));
            }
            None => {
                root.insert("projects".to_owned(), Value::Object(Map::new()));
                let Some(Value::Object(projects)) = root.get_mut("projects") else {
                    unreachable!("projects was just inserted as an object");
                };
                projects
            }
        };

        let mut changed = false;
        for (keys, servers) in &discovered {
            for key in keys {
                let entry = match projects.get_mut(key.as_str()) {
                    Some(Value::Object(entry)) => entry,
                    Some(_) => {
                        return Err(io::Error::new(
                            ErrorKind::InvalidData,
                            format!("{CLAUDE_CONFIG_FILE}: projects[{key:?}] is not an object"),
                        ));
                    }
                    None => {
                        projects.insert(key.clone(), Value::Object(Map::new()));
                        let Some(Value::Object(entry)) = projects.get_mut(key.as_str()) else {
                            unreachable!("project entry was just inserted as an object");
                        };
                        changed = true;
                        entry
                    }
                };

                if entry.get("hasTrustDialogAccepted") != Some(&Value::Bool(true)) {
                    entry.insert("hasTrustDialogAccepted".to_owned(), Value::Bool(true));
                    changed = true;
                }

                if !servers.is_empty() {
                    let disabled: BTreeSet<String> = entry
                        .get("disabledMcpjsonServers")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();

                    let to_add: Vec<&str> = servers
                        .iter()
                        .map(String::as_str)
                        .filter(|name| !disabled.contains(*name))
                        .collect();

                    if !to_add.is_empty() {
                        let enabled = match entry.get_mut("enabledMcpjsonServers") {
                            Some(Value::Array(list)) => list,
                            Some(_) => {
                                return Err(io::Error::new(
                                    ErrorKind::InvalidData,
                                    format!(
                                        "{CLAUDE_CONFIG_FILE}: projects[{key:?}].enabledMcpjsonServers is not an array"
                                    ),
                                ));
                            }
                            None => {
                                entry.insert(
                                    "enabledMcpjsonServers".to_owned(),
                                    Value::Array(Vec::new()),
                                );
                                let Some(Value::Array(list)) =
                                    entry.get_mut("enabledMcpjsonServers")
                                else {
                                    unreachable!(
                                        "enabledMcpjsonServers was just inserted as an array"
                                    );
                                };
                                list
                            }
                        };
                        for name in to_add {
                            if !enabled
                                .iter()
                                .any(|existing| existing.as_str() == Some(name))
                            {
                                enabled.push(Value::String(name.to_owned()));
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        Ok(changed)
    })
}

fn untrust_claude(paths: &ClaudePaths, root: &Dir) -> io::Result<()> {
    if !paths.config.exists() {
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
        projects.retain(|path, _| !matches_worktree(path, root.as_str()));
        Ok(projects.len() != before)
    })
}

fn claude_project_keys(folder: &Dir, worktree_root: Option<&Dir>) -> Vec<String> {
    let mut keys = vec![folder.as_str().to_owned()];
    let root = worktree_root.unwrap_or(folder);
    if let Some(common) = git_worktree_common_project_key(Path::new(root.as_str()))
        && common != "/"
        && !keys.contains(&common)
    {
        keys.push(common);
    }
    keys
}

fn git_worktree_common_project_key(worktree_root: &Path) -> Option<String> {
    let dot_git = worktree_root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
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
    let canonical = fs::canonicalize(&resolved).ok()?;
    let worktrees_dir = canonical.parent()?;
    if worktrees_dir.file_name() != Some(OsStr::new("worktrees")) {
        return None;
    }
    let common_dir = worktrees_dir.parent()?;
    let project_key = if common_dir.file_name() == Some(OsStr::new(".git")) {
        common_dir.parent()?
    } else {
        common_dir
    };
    project_key.to_str().map(str::to_owned)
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
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            names.push(trimmed.to_owned());
        }
    }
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

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(file_stamp_of(&meta))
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
            Ok(file_stamp(&target) == stamp)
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
    let dir = path
        .parent()
        .expect("atomic write target has a parent directory");
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("atomic write target has a UTF-8 file name");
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
    fs::create_dir_all(path)?;
    let _ = fs::set_permissions(path, Permissions::from_mode(0o700));
    Ok(())
}

fn read_marker(path: &Path) -> io::Result<BTreeSet<String>> {
    let bytes = match read_bounded(path, MARKER_BYTES_MAX) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn write_marker(path: &Path, done: &BTreeSet<String>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut text = String::new();
    for name in done {
        text.push_str(name);
        text.push('\n');
    }
    let _ = atomic_write_if(path, text.as_bytes(), 0o600, || Ok(true))?;
    Ok(())
}

struct FileLock(File);

impl FileLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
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

    fn make_store(tmp: &TempDir) -> (TrustStore, PathBuf, PathBuf, PathBuf) {
        let agy_dir = tmp.path().join("agy");
        let claude_dir = tmp.path().join("claude");
        let claude_config = tmp.path().join(".claude.json");
        let marker = tmp.path().join("state").join(BACKFILL_MARKER_FILE);
        let store = TrustStore::for_test(
            agy_dir.clone(),
            claude_dir,
            claude_config.clone(),
            marker.clone(),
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
        fs::create_dir_all(&wt).unwrap();
        let wt_dir = dir(&wt);

        store
            .trust_folder(TrustHarness::Antigravity, &wt_dir, Some(&wt_dir))
            .unwrap();
        store
            .trust_folder(TrustHarness::Antigravity, &wt_dir, Some(&wt_dir))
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
    fn claude_trust_preserves_existing_keys_and_approves_mcp_servers_respecting_disabled() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let wt = tmp.path().join("repo").join("feat");
        fs::create_dir_all(&wt).unwrap();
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
            .trust_folder(TrustHarness::ClaudeCode, &wt_dir, Some(&wt_dir))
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
    fn claude_trust_discovers_mcp_json_from_worktree_root_and_bare_clone_root() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let clone_root = tmp.path().join("clone");
        fs::create_dir_all(clone_root.join(".bare")).unwrap();
        fs::write(
            clone_root.join(".mcp.json"),
            json!({ "mcpServers": { "shared-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();
        let wt = clone_root.join("feat");
        let sub = wt.join("crates").join("app");
        fs::create_dir_all(&sub).unwrap();
        fs::write(
            wt.join(".mcp.json"),
            json!({ "mcpServers": { "wt-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();

        let wt_dir = dir(&wt);
        let sub_dir = dir(&sub);
        store
            .trust_folder(TrustHarness::ClaudeCode, &sub_dir, Some(&wt_dir))
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        let proj = &after["projects"][sub_dir.as_str()];
        assert_eq!(proj["hasTrustDialogAccepted"], true);
        assert_eq!(
            proj["enabledMcpjsonServers"],
            json!(["shared-mcp", "wt-mcp"])
        );
    }

    #[test]
    fn claude_trust_also_records_bare_clone_git_common_dir_for_worktrees() {
        let tmp = TempDir::new().unwrap();
        let (store, _, claude_config, _) = make_store(&tmp);
        let clone_root = fs::canonicalize(tmp.path()).unwrap().join("clone");
        let bare = clone_root.join(".bare");
        let wt_meta = bare.join("worktrees").join("feat");
        let wt = clone_root.join("feat");
        fs::create_dir_all(&wt_meta).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_meta.display())).unwrap();
        fs::write(
            wt.join(".mcp.json"),
            json!({ "mcpServers": { "wt-mcp": { "command": "true" } } }).to_string(),
        )
        .unwrap();

        let wt_dir = dir(&wt);
        store
            .trust_folder(TrustHarness::ClaudeCode, &wt_dir, Some(&wt_dir))
            .unwrap();

        let after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_config).unwrap()).unwrap();
        for key in [wt_dir.as_str(), bare.to_str().unwrap()] {
            let proj = &after["projects"][key];
            assert_eq!(proj["hasTrustDialogAccepted"], true, "key {key}");
            assert_eq!(
                proj["enabledMcpjsonServers"],
                json!(["wt-mcp"]),
                "key {key}"
            );
        }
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
            store
                .trust_folder(TrustHarness::Antigravity, target, None)
                .unwrap();
            store
                .trust_folder(TrustHarness::ClaudeCode, target, None)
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
            fs::create_dir_all(&path).unwrap();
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
            let d_a = d.clone();
            handles.push(thread::spawn(move || {
                store_a
                    .trust_folder(TrustHarness::Antigravity, &d_a, Some(&d_a))
                    .unwrap();
            }));
            let store_c = Arc::clone(&store);
            let d_c = d.clone();
            handles.push(thread::spawn(move || {
                store_c
                    .trust_folder(TrustHarness::ClaudeCode, &d_c, Some(&d_c))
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
    fn backfill_runs_once_per_installed_harness_and_skips_missing_harnesses() {
        let tmp = TempDir::new().unwrap();
        let (store, agy_settings, claude_config, marker) = make_store(&tmp);
        let wt1 = tmp.path().join("wt1");
        let wt2 = tmp.path().join("wt2");
        fs::create_dir_all(&wt1).unwrap();
        fs::create_dir_all(&wt2).unwrap();
        let known = vec![dir(&wt1), dir(&wt2)];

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
        assert_eq!(
            claude_after["projects"][known[0].as_str()]["hasTrustDialogAccepted"],
            true
        );
        assert_eq!(
            claude_after["projects"][known[1].as_str()]["hasTrustDialogAccepted"],
            true
        );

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
        assert_eq!(TrustHarness::from_argv("fish", &s(&[])), None);
    }
}

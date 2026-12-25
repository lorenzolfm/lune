use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use lune_domain::projects::Dir;

use crate::api::{
    self, GitFileState, ListWorktreeFilesResponse, ReadWorktreeFileResponse,
    WorktreeFileEntry as ApiWorktreeFileEntry,
};
use crate::git::{self, FileState, Git};

pub const WORKTREE_FILES_MAX: usize = 10_000;

pub const FILE_READ_BYTES_MAX: u32 = 512 * 1024;

pub const FILE_PREVIEW_BYTES_MAX: u32 = 16 * 1024;

const BINARY_SNIFF_BYTES: usize = 8 * 1024;

const GIT_LS_FILES_LIMIT: Duration = Duration::from_secs(5);

const WALK_DIRECTORIES_MAX: usize = 16_384;

pub const SKIP_DIRECTORIES: [&str; 9] = [
    ".git",
    "target",
    "node_modules",
    ".direnv",
    "build",
    "dist",
    ".next",
    ".cache",
    "vendor",
];

const _: () = assert!(WORKTREE_FILES_MAX > 0);
const _: () = assert!(FILE_READ_BYTES_MAX >= FILE_PREVIEW_BYTES_MAX);
const _: () = assert!(FILE_PREVIEW_BYTES_MAX >= 1024);
const _: () = assert!(BINARY_SNIFF_BYTES > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeFileEntry {
    pub path: String,
    pub status: Option<FileState>,
}

impl WorktreeFileEntry {
    #[must_use]
    pub fn into_api(self) -> ApiWorktreeFileEntry {
        ApiWorktreeFileEntry {
            path: self.path,
            status: self.status.map(|state| file_state_to_api(state).into()),
        }
    }

    pub fn of_api(entry: ApiWorktreeFileEntry) -> Result<Self, String> {
        let status = entry.status.map(file_state_of_api).transpose()?;
        Ok(Self {
            path: entry.path,
            status,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedWorktreeFiles {
    pub files: Vec<WorktreeFileEntry>,
    pub truncated: bool,
}

impl ListedWorktreeFiles {
    #[must_use]
    pub fn into_api(self) -> ListWorktreeFilesResponse {
        ListWorktreeFilesResponse {
            files: self
                .files
                .into_iter()
                .map(WorktreeFileEntry::into_api)
                .collect(),
            truncated: self.truncated,
        }
    }

    pub fn of_api(response: ListWorktreeFilesResponse) -> Result<Self, String> {
        let files = response
            .files
            .into_iter()
            .map(WorktreeFileEntry::of_api)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            files,
            truncated: response.truncated,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadFileContent {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    pub binary: bool,
    pub total_bytes: u64,
}

impl ReadFileContent {
    #[must_use]
    pub fn into_api(self) -> ReadWorktreeFileResponse {
        ReadWorktreeFileResponse {
            path: self.path,
            content: self.content,
            truncated: self.truncated,
            binary: self.binary,
            total_bytes: self.total_bytes,
        }
    }

    #[must_use]
    pub fn of_api(response: ReadWorktreeFileResponse) -> Self {
        Self {
            path: response.path,
            content: response.content,
            truncated: response.truncated,
            binary: response.binary,
            total_bytes: response.total_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileReadError {
    InvalidPath(String),
    OutsideRoot(String),
    NotFound(String),
    NotAFile(String),
    Io(String),
}

const fn file_state_to_api(state: FileState) -> GitFileState {
    match state {
        FileState::Untracked => GitFileState::Untracked,
        FileState::Unstaged => GitFileState::Unstaged,
        FileState::Staged => GitFileState::Staged,
        FileState::PartlyStaged => GitFileState::PartlyStaged,
    }
}

fn file_state_of_api(raw: i32) -> Result<FileState, String> {
    match GitFileState::try_from(raw) {
        Ok(GitFileState::Untracked) => Ok(FileState::Untracked),
        Ok(GitFileState::Unstaged) => Ok(FileState::Unstaged),
        Ok(GitFileState::Staged) => Ok(FileState::Staged),
        Ok(GitFileState::PartlyStaged) => Ok(FileState::PartlyStaged),
        Ok(GitFileState::Unspecified) | Err(_) => {
            Err(format!("luned sent {raw}, no git status of a file"))
        }
    }
}

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRECTORIES.contains(&name)
}

fn has_skipped_directory(path: &str) -> bool {
    path.split('/').any(should_skip_dir)
}

pub fn list_worktree_files(root: &Dir) -> Result<ListedWorktreeFiles, String> {
    let root_path = Path::new(root.as_str());
    if !root_path.is_dir() {
        return Err(format!("worktree folder {} does not exist", root.as_str()));
    }
    if let Some(listed) = list_git_files(root) {
        return Ok(listed);
    }
    Ok(list_folder_files(root_path))
}

fn list_git_files(root: &Dir) -> Option<ListedWorktreeFiles> {
    let mut cmd = Git::at(root.as_str(), "ls-files");
    cmd.args(["--cached", "--others", "--exclude-standard", "-z"]);
    let stdout = cmd.run(GIT_LS_FILES_LIMIT).ok()?.answer().ok()?;
    let statuses: HashMap<String, FileState> = git::worktree_status(root)
        .map(|status| {
            status
                .files
                .into_iter()
                .map(|file| (file.path, file.state))
                .collect()
        })
        .unwrap_or_default();

    let root_path = Path::new(root.as_str());
    let mut paths: Vec<String> = Vec::new();
    let mut truncated = false;
    for raw in stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(path) = std::str::from_utf8(raw) else {
            continue;
        };
        if has_skipped_directory(path) {
            continue;
        }
        if !root_path.join(path).is_file() {
            continue;
        }
        paths.push(path.to_owned());
    }
    paths.sort();
    paths.dedup();
    if paths.len() > WORKTREE_FILES_MAX {
        paths.truncate(WORKTREE_FILES_MAX);
        truncated = true;
    }
    let files = paths
        .into_iter()
        .map(|path| {
            let status = statuses.get(&path).copied();
            WorktreeFileEntry { path, status }
        })
        .collect();
    Some(ListedWorktreeFiles { files, truncated })
}

fn list_folder_files(root: &Path) -> ListedWorktreeFiles {
    let mut queue = VecDeque::new();
    queue.push_back(PathBuf::new());
    let mut paths = Vec::new();
    let mut truncated = false;
    let mut visited_dirs = 0usize;

    while let Some(rel_dir) = queue.pop_front() {
        if visited_dirs >= WALK_DIRECTORIES_MAX {
            truncated = true;
            break;
        }
        visited_dirs += 1;
        let abs_dir = if rel_dir.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel_dir)
        };
        let Ok(entries) = fs::read_dir(&abs_dir) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);
        for entry in children {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if file_type.is_dir() {
                if !should_skip_dir(name_str) {
                    queue.push_back(rel_dir.join(name_str));
                }
            } else if file_type.is_file() {
                if paths.len() >= WORKTREE_FILES_MAX {
                    truncated = true;
                    break;
                }
                let rel = rel_dir.join(name_str);
                let normalized = rel.to_string_lossy().replace('\\', "/");
                paths.push(normalized);
            }
        }
        if truncated {
            break;
        }
    }
    paths.sort();
    let files = paths
        .into_iter()
        .map(|path| WorktreeFileEntry { path, status: None })
        .collect();
    ListedWorktreeFiles { files, truncated }
}

fn validate_relative_path(raw: &str) -> Result<PathBuf, FileReadError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(FileReadError::InvalidPath(
            "file path must be a non-empty relative path".to_owned(),
        ));
    }
    let path = Path::new(raw);
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => cleaned.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(FileReadError::InvalidPath(format!(
                    "file path must stay inside the worktree: {raw}"
                )));
            }
        }
    }
    if cleaned.as_os_str().is_empty() {
        return Err(FileReadError::InvalidPath(
            "file path must name a file inside the worktree".to_owned(),
        ));
    }
    Ok(cleaned)
}

pub fn read_worktree_file(
    root: &Dir,
    raw_path: &str,
    max_bytes: Option<u32>,
) -> Result<ReadFileContent, FileReadError> {
    let rel = validate_relative_path(raw_path)?;
    let canonical_root = fs::canonicalize(root.as_str()).map_err(|err| {
        FileReadError::Io(format!(
            "could not resolve worktree {}: {err}",
            root.as_str()
        ))
    })?;
    let candidate = canonical_root.join(&rel);
    let canonical_file = fs::canonicalize(&candidate).map_err(|err| match err.kind() {
        ErrorKind::NotFound => FileReadError::NotFound(format!("file not found: {raw_path}")),
        ErrorKind::PermissionDenied => {
            FileReadError::OutsideRoot(format!("permission denied: {raw_path}"))
        }
        _ => FileReadError::Io(format!("could not access {raw_path}: {err}")),
    })?;
    if !canonical_file.starts_with(&canonical_root) {
        return Err(FileReadError::OutsideRoot(format!(
            "path resolves outside the worktree root: {raw_path}"
        )));
    }
    let metadata = fs::metadata(&canonical_file)
        .map_err(|err| FileReadError::Io(format!("could not stat {raw_path}: {err}")))?;
    if !metadata.is_file() {
        return Err(FileReadError::NotAFile(format!(
            "path is not a regular file: {raw_path}"
        )));
    }
    let total_bytes = metadata.len();
    let requested = max_bytes.unwrap_or(FILE_READ_BYTES_MAX);
    let limit = usize::try_from(requested.clamp(1, FILE_READ_BYTES_MAX))
        .unwrap_or(FILE_READ_BYTES_MAX as usize);
    let read_cap = u64::try_from(limit.saturating_add(1)).unwrap_or(u64::MAX);

    let file = File::open(&canonical_file)
        .map_err(|err| FileReadError::Io(format!("could not open {raw_path}: {err}")))?;
    let mut buf = Vec::new();
    file.take(read_cap)
        .read_to_end(&mut buf)
        .map_err(|err| FileReadError::Io(format!("could not read {raw_path}: {err}")))?;

    let exceeded = buf.len() > limit;
    if exceeded {
        buf.truncate(limit);
    }

    let display_path = rel.to_string_lossy().replace('\\', "/");
    let sniff = &buf[..buf.len().min(BINARY_SNIFF_BYTES)];
    if sniff.contains(&0) {
        return Ok(ReadFileContent {
            path: display_path,
            content: String::new(),
            truncated: false,
            binary: true,
            total_bytes,
        });
    }

    let content = match std::str::from_utf8(&buf) {
        Ok(text) => text.to_owned(),
        Err(err) => {
            if exceeded && err.error_len().is_none() {
                let valid = err.valid_up_to();
                std::str::from_utf8(&buf[..valid])
                    .map(str::to_owned)
                    .unwrap_or_default()
            } else {
                return Ok(ReadFileContent {
                    path: display_path,
                    content: String::new(),
                    truncated: false,
                    binary: true,
                    total_bytes,
                });
            }
        }
    };

    Ok(ReadFileContent {
        path: display_path,
        content,
        truncated: exceeded,
        binary: false,
        total_bytes,
    })
}

pub fn of_list_response(
    response: api::ListWorktreeFilesResponse,
) -> Result<ListedWorktreeFiles, String> {
    ListedWorktreeFiles::of_api(response)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use lune_domain::projects::Dir;
    use tempfile::TempDir;

    use super::{FILE_READ_BYTES_MAX, FileReadError, list_worktree_files, read_worktree_file};
    use crate::git::FileState;

    fn dir_of(temp: &TempDir) -> Dir {
        Dir::parse(temp.path().to_str().unwrap()).unwrap()
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn list_worktree_files_respects_gitignore_skips_build_dirs_and_attaches_status() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        git(root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(root.join("tracked.rs"), "fn main() {}\n").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/artifact.bin"), b"123").unwrap();
        git(root, &["add", ".gitignore", "tracked.rs"]);
        git(root, &["commit", "-q", "-m", "init"]);

        fs::write(root.join("tracked.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
        fs::write(root.join("untracked.md"), "# hello\n").unwrap();
        fs::write(root.join("ignored.txt"), "secret\n").unwrap();

        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert!(!listed.truncated);
        let paths: Vec<&str> = listed.files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"tracked.rs"));
        assert!(paths.contains(&"untracked.md"));
        assert!(!paths.contains(&"ignored.txt"));
        assert!(!paths.iter().any(|p| p.starts_with("target/")));

        let tracked = listed
            .files
            .iter()
            .find(|f| f.path == "tracked.rs")
            .unwrap();
        assert_eq!(tracked.status, Some(FileState::Unstaged));
        let untracked = listed
            .files
            .iter()
            .find(|f| f.path == "untracked.md")
            .unwrap();
        assert_eq!(untracked.status, Some(FileState::Untracked));
    }

    #[test]
    fn read_worktree_file_rejects_traversal_and_escaping_symlink() {
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "top secret").unwrap();

        let worktree = TempDir::new().unwrap();
        let link = worktree.path().join("escape.txt");
        symlink(&secret, &link).unwrap();

        let dir = dir_of(&worktree);
        assert!(matches!(
            read_worktree_file(&dir, "../secret.txt", None),
            Err(FileReadError::InvalidPath(_))
        ));
        assert!(matches!(
            read_worktree_file(&dir, "/etc/passwd", None),
            Err(FileReadError::InvalidPath(_))
        ));
        assert!(matches!(
            read_worktree_file(&dir, "escape.txt", None),
            Err(FileReadError::OutsideRoot(_))
        ));
    }

    #[test]
    fn read_worktree_file_detects_binary_and_enforces_byte_limit() {
        let worktree = TempDir::new().unwrap();
        fs::write(worktree.path().join("bin.dat"), b"hello\x00world").unwrap();
        fs::write(worktree.path().join("long.txt"), "a".repeat(2048)).unwrap();
        let dir = dir_of(&worktree);

        let bin = read_worktree_file(&dir, "bin.dat", None).unwrap();
        assert!(bin.binary);
        assert_eq!(bin.content, "");

        let limited = read_worktree_file(&dir, "long.txt", Some(100)).unwrap();
        assert!(!limited.binary);
        assert!(limited.truncated);
        assert_eq!(limited.content.len(), 100);
        assert_eq!(limited.total_bytes, 2048);

        let capped = read_worktree_file(&dir, "long.txt", Some(FILE_READ_BYTES_MAX + 100)).unwrap();
        assert!(!capped.truncated);
        assert_eq!(capped.content.len(), 2048);
    }
}

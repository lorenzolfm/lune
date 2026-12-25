use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lune_domain::projects::Dir;
use lune_protocol::diff::RelativePath;
use rustix::fs::OFlags;

use crate::api::{
    ListWorktreeFilesResponse, ReadWorktreeFileResponse, WorktreeFileEntry as ApiWorktreeFileEntry,
    read_worktree_file_response,
};
use crate::git::{self, FileState, Git};
use crate::program::SAID_MAX;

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
    pub path: RelativePath,
    pub status: Option<FileState>,
}

impl WorktreeFileEntry {
    #[must_use]
    pub fn into_api(self) -> ApiWorktreeFileEntry {
        ApiWorktreeFileEntry {
            path: self.path.into(),
            status: self.status.map(|state| state.to_api().into()),
        }
    }

    pub fn of_api(entry: ApiWorktreeFileEntry) -> Result<Self, String> {
        Ok(Self {
            path: RelativePath::parse(entry.path)?,
            status: entry.status.map(FileState::of_api).transpose()?,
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
pub enum FileBody {
    Text { content: String, truncated: bool },
    Binary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadFileContent {
    pub total_bytes: u64,
    pub body: FileBody,
}

impl ReadFileContent {
    #[must_use]
    pub fn into_api(self) -> ReadWorktreeFileResponse {
        use read_worktree_file_response::{Body, Text};
        ReadWorktreeFileResponse {
            total_bytes: self.total_bytes,
            body: Some(match self.body {
                FileBody::Text { content, truncated } => Body::Text(Text { content, truncated }),
                FileBody::Binary => Body::Binary(()),
            }),
        }
    }

    pub fn of_api(response: ReadWorktreeFileResponse) -> Result<Self, String> {
        use read_worktree_file_response::{Body, Text};
        let body = match response.body {
            Some(Body::Text(Text { content, truncated })) => FileBody::Text { content, truncated },
            Some(Body::Binary(())) => FileBody::Binary,
            None => return Err("luned read a file as neither text nor binary".to_owned()),
        };
        Ok(Self {
            total_bytes: response.total_bytes,
            body,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileReadError {
    OutsideRoot(String),
    Denied(String),
    NotFound(String),
    NotAFile(String),
    Io(String),
}

impl FileReadError {
    fn of(path: &RelativePath, error: &io::Error) -> Self {
        match error.kind() {
            ErrorKind::NotFound => FileReadError::NotFound(format!("file not found: {path}")),
            ErrorKind::PermissionDenied => {
                FileReadError::Denied(format!("permission denied: {path}"))
            }
            _ => FileReadError::Io(format!("could not read {path}: {error}")),
        }
    }
}

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRECTORIES.contains(&name)
}

fn in_skipped_directory(path: &RelativePath) -> bool {
    path.as_str()
        .rsplit_once('/')
        .is_some_and(|(folders, _)| folders.split('/').any(should_skip_dir))
}

pub fn list_worktree_files(root: &Dir) -> Result<ListedWorktreeFiles, String> {
    if !root.as_path().is_dir() {
        return Err(format!("worktree folder {root} does not exist"));
    }
    let mut git = Git::at(root, "ls-files");
    git.args(["--cached", "--others", "--exclude-standard", "-z"]);
    let (ran, unread_bytes) = git
        .named(std::iter::empty::<&str>())
        .run_prefix(GIT_LS_FILES_LIMIT, SAID_MAX)
        .map_err(|error| format!("git ls-files in {root} could not be run: {error}"))?;
    match ran.answer() {
        Ok(mut listed) => {
            let cut = unread_bytes > 0;
            if cut {
                let whole = listed.iter().rposition(|&byte| byte == 0);
                listed.truncate(whole.map_or(0, |last| last + 1));
            }
            Ok(git_files(root, &listed, cut))
        }
        Err(why) if git::outside_place(why.as_bytes()) => Ok(list_folder_files(root.as_path())),
        Err(why) => Err(format!("git ls-files in {root}: {why}")),
    }
}

fn git_files(root: &Dir, listed: &[u8], cut: bool) -> ListedWorktreeFiles {
    let states: HashMap<String, FileState> = git::worktree_files(root)
        .unwrap_or_default()
        .into_iter()
        .map(|file| (file.path, file.state))
        .collect();
    let mut paths: Vec<RelativePath> = listed
        .split(|&byte| byte == 0)
        .filter_map(|raw| RelativePath::parse(str::from_utf8(raw).ok()?.to_owned()).ok())
        .filter(|path| !in_skipped_directory(path))
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let mut found = paths
        .into_iter()
        .filter(|path| root.as_path().join(path).is_file());
    let files = found
        .by_ref()
        .take(WORKTREE_FILES_MAX)
        .map(|path| WorktreeFileEntry {
            status: state_of(&states, &path),
            path,
        })
        .collect();
    ListedWorktreeFiles {
        files,
        truncated: cut || found.next().is_some(),
    }
}

fn state_of(states: &HashMap<String, FileState>, path: &RelativePath) -> Option<FileState> {
    let path = path.as_str();
    let untracked_folders = path.match_indices('/').map(|(slash, _)| &path[..=slash]);
    std::iter::once(path)
        .chain(untracked_folders)
        .find_map(|listed| states.get(listed).copied())
}

fn list_folder_files(root: &Path) -> ListedWorktreeFiles {
    let mut queue = VecDeque::from([PathBuf::new()]);
    let mut paths: Vec<RelativePath> = Vec::new();
    let mut truncated = false;
    let mut visited_dirs = 0usize;

    'walk: while let Some(folder) = queue.pop_front() {
        if visited_dirs >= WALK_DIRECTORIES_MAX {
            truncated = true;
            break;
        }
        visited_dirs += 1;
        let Ok(entries) = fs::read_dir(root.join(&folder)) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);
        for entry in children {
            let (Ok(file_type), Ok(name)) = (entry.file_type(), entry.file_name().into_string())
            else {
                continue;
            };
            let path = folder.join(&name);
            if file_type.is_dir() {
                if !should_skip_dir(&name) {
                    queue.push_back(path);
                }
            } else if file_type.is_file()
                && let Ok(path) = path.into_os_string().into_string()
                && let Ok(path) = RelativePath::parse(path)
            {
                if paths.len() == WORKTREE_FILES_MAX {
                    truncated = true;
                    break 'walk;
                }
                paths.push(path);
            }
        }
    }
    paths.sort_unstable();
    let files = paths
        .into_iter()
        .map(|path| WorktreeFileEntry { path, status: None })
        .collect();
    ListedWorktreeFiles { files, truncated }
}

fn open_resolved(file: &Path) -> io::Result<File> {
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(file)
}

pub fn read_worktree_file(
    root: &Dir,
    path: &RelativePath,
    bytes_max: Option<u32>,
) -> Result<ReadFileContent, FileReadError> {
    let refused = |error: io::Error| FileReadError::of(path, &error);
    let real_root = fs::canonicalize(root).map_err(|error| {
        FileReadError::Io(format!("could not resolve worktree {root}: {error}"))
    })?;
    let real_file = fs::canonicalize(real_root.join(path)).map_err(refused)?;
    if !real_file.starts_with(&real_root) {
        return Err(FileReadError::OutsideRoot(format!(
            "path resolves outside the worktree root: {path}"
        )));
    }
    let file = open_resolved(&real_file).map_err(refused)?;
    let metadata = file.metadata().map_err(refused)?;
    if !metadata.is_file() {
        return Err(FileReadError::NotAFile(format!(
            "path is not a regular file: {path}"
        )));
    }
    let limit = bytes_max.map_or(FILE_READ_BYTES_MAX, |most| most.min(FILE_READ_BYTES_MAX));
    let mut bytes = Vec::new();
    file.take(u64::from(limit) + 1)
        .read_to_end(&mut bytes)
        .map_err(refused)?;
    Ok(ReadFileContent {
        total_bytes: metadata.len(),
        body: body_within(bytes, usize::try_from(limit).expect("a u32 fits a usize")),
    })
}

fn body_within(mut bytes: Vec<u8>, limit: usize) -> FileBody {
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return FileBody::Binary;
    }
    match String::from_utf8(bytes) {
        Ok(content) => FileBody::Text { content, truncated },
        Err(error) if truncated && error.utf8_error().error_len().is_none() => {
            let whole = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(whole);
            FileBody::Text {
                content: String::from_utf8(bytes).expect("the valid prefix of UTF-8 is UTF-8"),
                truncated,
            }
        }
        Err(_) => FileBody::Binary,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use lune_domain::projects::Dir;
    use lune_protocol::diff::RelativePath;
    use tempfile::TempDir;

    use super::{
        FILE_READ_BYTES_MAX, FileBody, FileReadError, ListedWorktreeFiles, ReadFileContent,
        WORKTREE_FILES_MAX, list_worktree_files, read_worktree_file,
    };
    use crate::git::{self, FileState};

    fn dir_of(temp: &TempDir) -> Dir {
        Dir::parse(temp.path().to_str().unwrap()).unwrap()
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let said = git::scratch(dir, args);
        assert!(said.is_ok(), "git {args:?} in {}: {said:?}", dir.display());
    }

    fn listed_in(listed: &ListedWorktreeFiles) -> Vec<(&str, Option<FileState>)> {
        let files = listed.files.iter();
        files
            .map(|file| (file.path.as_str(), file.status))
            .collect()
    }

    fn read(dir: &Dir, path: &str, most: Option<u32>) -> Result<ReadFileContent, FileReadError> {
        read_worktree_file(dir, &RelativePath::parse(path.to_owned()).unwrap(), most)
    }

    fn text(content: &str, truncated: bool, total_bytes: u64) -> ReadFileContent {
        ReadFileContent {
            total_bytes,
            body: FileBody::Text {
                content: content.to_owned(),
                truncated,
            },
        }
    }

    #[test]
    fn list_worktree_files_respects_gitignore_skips_build_dirs_and_attaches_status() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        git(root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(root.join("tracked.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join("build"), "#!/bin/sh\n").unwrap();
        fs::write(root.join("gone.rs"), "\n").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/artifact.bin"), b"123").unwrap();
        git(
            root,
            &["add", ".gitignore", "tracked.rs", "build", "gone.rs"],
        );
        git(root, &["commit", "-q", "-m", "init"]);

        fs::write(root.join("tracked.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
        fs::write(root.join("untracked.md"), "# hello\n").unwrap();
        fs::write(root.join("ignored.txt"), "secret\n").unwrap();
        fs::remove_file(root.join("gone.rs")).unwrap();
        fs::create_dir_all(root.join("fresh/deep")).unwrap();
        fs::write(root.join("fresh/deep/new.rs"), "\n").unwrap();

        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert!(!listed.truncated);
        assert_eq!(
            listed_in(&listed),
            [
                (".gitignore", None),
                ("build", None),
                ("fresh/deep/new.rs", Some(FileState::Untracked)),
                ("tracked.rs", Some(FileState::Unstaged)),
                ("untracked.md", Some(FileState::Untracked)),
            ]
        );
    }

    #[test]
    fn a_folder_outside_git_is_walked_and_a_broken_repository_is_an_error() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "\n").unwrap();
        fs::write(root.join("notes/today.md"), "\n").unwrap();
        fs::write(root.join("a\\b.txt"), "\n").unwrap();
        fs::write(root.join("bell\u{7}.txt"), "\n").unwrap();

        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert!(!listed.truncated);
        assert_eq!(
            listed_in(&listed),
            [("a\\b.txt", None), ("notes/today.md", None)]
        );
        for file in &listed.files {
            read_worktree_file(&dir_of(&temp), &file.path, None).unwrap();
        }

        fs::write(root.join(".git"), "gitdir: /gone/worktrees/x\n").unwrap();
        let refused = list_worktree_files(&dir_of(&temp)).unwrap_err();
        assert!(refused.contains("git ls-files"), "{refused}");
    }

    #[test]
    fn a_listing_over_its_bound_is_cut_and_says_so() {
        let temp = TempDir::new().unwrap();
        for at in 0..=WORKTREE_FILES_MAX {
            fs::File::create(temp.path().join(format!("{at:05}"))).unwrap();
        }
        let walked = list_worktree_files(&dir_of(&temp)).unwrap();
        assert_eq!(
            (walked.files.len(), walked.truncated),
            (WORKTREE_FILES_MAX, true)
        );
        git(temp.path(), &["init", "-q"]);
        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert_eq!(
            (listed.files.len(), listed.truncated),
            (WORKTREE_FILES_MAX, true)
        );
        fs::remove_file(temp.path().join("00000")).unwrap();
        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert_eq!(
            (listed.files.len(), listed.truncated),
            (WORKTREE_FILES_MAX, false)
        );
    }

    #[test]
    fn read_worktree_file_reads_only_regular_files_inside_the_worktree() {
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "top secret").unwrap();

        let worktree = TempDir::new().unwrap();
        let root = worktree.path();
        symlink(&secret, root.join("escape.txt")).unwrap();
        symlink(outside.path(), root.join("escape")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub mod a;\n").unwrap();
        symlink("src/lib.rs", root.join("link.rs")).unwrap();
        let made = Command::new("mkfifo").arg(root.join("pipe")).status();
        assert!(made.unwrap().success());

        let dir = dir_of(&worktree);
        for escaping in ["escape.txt", "escape/secret.txt"] {
            assert!(matches!(
                read(&dir, escaping, None),
                Err(FileReadError::OutsideRoot(_))
            ));
        }
        for unread in ["src", "pipe"] {
            assert!(matches!(
                read(&dir, unread, None),
                Err(FileReadError::NotAFile(_))
            ));
        }
        assert!(matches!(
            read(&dir, "src/gone.rs", None),
            Err(FileReadError::NotFound(_))
        ));
        assert_eq!(
            read(&dir, "link.rs", None),
            Ok(text("pub mod a;\n", false, 11))
        );
    }

    #[test]
    fn read_worktree_file_detects_binary_and_enforces_byte_limit() {
        let worktree = TempDir::new().unwrap();
        let root = worktree.path();
        fs::write(root.join("nul.dat"), b"hello\x00world").unwrap();
        fs::write(root.join("latin.txt"), b"caf\xe9").unwrap();
        fs::write(root.join("long.txt"), "a".repeat(2048)).unwrap();
        fs::write(root.join("wide.txt"), "é".repeat(4)).unwrap();
        let huge = vec![b'a'; FILE_READ_BYTES_MAX as usize + 1];
        fs::write(root.join("huge.txt"), &huge).unwrap();
        let dir = dir_of(&worktree);

        for (binary, total_bytes) in [("nul.dat", 11), ("latin.txt", 4)] {
            assert_eq!(
                read(&dir, binary, None),
                Ok(ReadFileContent {
                    total_bytes,
                    body: FileBody::Binary,
                })
            );
        }
        assert_eq!(
            read(&dir, "long.txt", Some(100)),
            Ok(text(&"a".repeat(100), true, 2048))
        );
        assert_eq!(
            read(&dir, "long.txt", Some(2048)),
            Ok(text(&"a".repeat(2048), false, 2048))
        );
        assert_eq!(read(&dir, "wide.txt", Some(3)), Ok(text("é", true, 8)));
        assert_eq!(
            read(&dir, "huge.txt", Some(u32::MAX)),
            Ok(text(
                &"a".repeat(FILE_READ_BYTES_MAX as usize),
                true,
                u64::from(FILE_READ_BYTES_MAX) + 1
            ))
        );
    }
}

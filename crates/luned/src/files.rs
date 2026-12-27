use std::collections::VecDeque;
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
use crate::git::{self, FileState, Git, WorktreeListingStatus, WorktreePresence};
use crate::program::{self, Ran, SAID_MAX};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListedKind {
    Regular,
    Submodule,
    AlwaysStat,
}

impl ListedKind {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Regular, Self::Regular) => Self::Regular,
            (Self::Submodule, Self::Submodule) => Self::Submodule,
            _ => Self::AlwaysStat,
        }
    }
}

fn cached_entry_kind(tag: u8, header: &[u8]) -> Option<ListedKind> {
    let mut parts = header.split(|&byte| byte == b' ');
    let mode = parts.next()?;
    let oid = parts.next()?;
    let stage = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if mode.len() != 6 || !mode.iter().all(|byte| matches!(byte, b'0'..=b'7')) {
        return None;
    }
    if oid.is_empty() || !oid.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    if !matches!(stage, [b'0'..=b'3']) {
        return None;
    }
    if tag != b'H' || stage != b"0" {
        return Some(ListedKind::AlwaysStat);
    }
    Some(match mode {
        b"160000" => ListedKind::Submodule,
        b"100644" | b"100755" => ListedKind::Regular,
        _ => ListedKind::AlwaysStat,
    })
}

fn parse_ls_files_record(raw: &[u8]) -> Option<(RelativePath, ListedKind)> {
    let [tag, b' ', rest @ ..] = raw else {
        return None;
    };
    let (path, kind) = if *tag == b'?' {
        (rest, ListedKind::AlwaysStat)
    } else {
        let tab = rest.iter().position(|&byte| byte == b'\t')?;
        let kind = cached_entry_kind(*tag, &rest[..tab])?;
        (&rest[tab + 1..], kind)
    };
    let path = RelativePath::parse(str::from_utf8(path).ok()?.to_owned()).ok()?;
    Some((path, kind))
}

fn is_git_root(root: &Path) -> bool {
    let dot_git = root.join(".git");
    dot_git.is_file() || (dot_git.join("HEAD").is_file() && dot_git.join("objects").is_dir())
}

fn run_git_ls_files(root: &Dir) -> Result<(Ran, u64), String> {
    let mut git = Git::at(root, "ls-files");
    git.args([
        "--cached",
        "--others",
        "--exclude-standard",
        "-v",
        "-s",
        "-z",
    ]);
    git.named(std::iter::empty::<&str>())
        .run_prefix(GIT_LS_FILES_LIMIT, SAID_MAX)
        .map_err(|error| format!("git ls-files in {root} could not be run: {error}"))
}

fn finish_git_ls_files(
    root: &Dir,
    answer: Result<Vec<u8>, String>,
    unread_bytes: u64,
    listing: Option<&WorktreeListingStatus>,
) -> Result<ListedWorktreeFiles, String> {
    match answer {
        Ok(mut listed) => {
            let cut = unread_bytes > 0;
            if cut {
                let whole = listed.iter().rposition(|&byte| byte == 0);
                listed.truncate(whole.map_or(0, |last| last + 1));
            }
            Ok(git_files(root, &listed, cut, listing))
        }
        Err(why) if git::outside_place(why.as_bytes()) => Ok(list_folder_files(root.as_path())),
        Err(why) => Err(format!("git ls-files in {root}: {why}")),
    }
}

pub fn list_worktree_files(root: &Dir) -> Result<ListedWorktreeFiles, String> {
    if !root.as_path().is_dir() {
        return Err(format!("worktree folder {root} does not exist"));
    }
    if !is_git_root(root.as_path()) {
        let (ran, unread_bytes) = run_git_ls_files(root)?;
        return finish_git_ls_files(root, ran.answer(), unread_bytes, None);
    }
    let (cancel, wanted) = program::cancel();
    let (listed, status) = std::thread::scope(|scope| {
        let status = scope.spawn(|| git::worktree_listing_status(root, &wanted));
        let listed = run_git_ls_files(root).map(|(ran, unread_bytes)| (ran.answer(), unread_bytes));
        if !matches!(listed, Ok((Ok(_), _))) {
            cancel.give_up();
        }
        let status = status
            .join()
            .unwrap_or_else(|_| Err(format!("git status in {root} panicked")));
        (listed, status)
    });
    let (answer, unread_bytes) = listed?;
    finish_git_ls_files(root, answer, unread_bytes, status.ok().as_ref())
}

fn should_keep(
    root: &Dir,
    path: &RelativePath,
    kind: ListedKind,
    listing: Option<&WorktreeListingStatus>,
) -> bool {
    match (kind, listing) {
        (ListedKind::Regular, Some(listing)) => match listing.presence(path.as_str()) {
            None | Some(WorktreePresence::RegularFile) => true,
            Some(WorktreePresence::NotRegularFile) => false,
            Some(WorktreePresence::NeedsStat) => root.as_path().join(path).is_file(),
        },
        (ListedKind::Submodule, Some(listing)) => match listing.presence(path.as_str()) {
            None | Some(WorktreePresence::NotRegularFile) => false,
            Some(WorktreePresence::RegularFile) => true,
            Some(WorktreePresence::NeedsStat) => root.as_path().join(path).is_file(),
        },
        (ListedKind::AlwaysStat, _) | (ListedKind::Regular | ListedKind::Submodule, None) => {
            root.as_path().join(path).is_file()
        }
    }
}

fn git_files(
    root: &Dir,
    listed: &[u8],
    cut: bool,
    listing: Option<&WorktreeListingStatus>,
) -> ListedWorktreeFiles {
    let mut entries: Vec<(RelativePath, ListedKind)> = listed
        .split(|&byte| byte == 0)
        .filter_map(parse_ls_files_record)
        .filter(|(path, _)| !in_skipped_directory(path))
        .collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|later, kept| {
        if later.0 == kept.0 {
            kept.1 = kept.1.merge(later.1);
            true
        } else {
            false
        }
    });
    let mut found = entries
        .into_iter()
        .filter_map(|(path, kind)| should_keep(root, &path, kind, listing).then_some(path));
    let files = found
        .by_ref()
        .take(WORKTREE_FILES_MAX)
        .map(|path| WorktreeFileEntry {
            status: listing.and_then(|listing| state_of(listing, &path)),
            path,
        })
        .collect();
    ListedWorktreeFiles {
        files,
        truncated: cut || found.next().is_some(),
    }
}

fn state_of(listing: &WorktreeListingStatus, path: &RelativePath) -> Option<FileState> {
    let path = path.as_str();
    let untracked_folders = path.match_indices('/').map(|(slash, _)| &path[..=slash]);
    std::iter::once(path)
        .chain(untracked_folders)
        .find_map(|listed| listing.state(listed))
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
        WORKTREE_FILES_MAX, git_files, list_worktree_files, read_worktree_file,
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
    fn list_worktree_files_handles_deletions_submodules_symlinks_and_typechanges() {
        let sub_temp = TempDir::new().unwrap();
        let sub_root = sub_temp.path();
        git(sub_root, &["init", "-q", "-b", "main"]);
        fs::write(sub_root.join("sub.txt"), "sub\n").unwrap();
        git(sub_root, &["add", "sub.txt"]);
        git(sub_root, &["commit", "-q", "-m", "sub init"]);

        let temp = TempDir::new().unwrap();
        let root = temp.path();
        git(root, &["init", "-q", "-b", "main"]);
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/inside.txt"), "inside\n").unwrap();
        fs::write(root.join("kept.rs"), "kept\n").unwrap();
        fs::write(root.join("deleted.rs"), "deleted\n").unwrap();
        fs::write(root.join("conflict_deleted.rs"), "base\n").unwrap();
        fs::write(root.join("conflict_kept.rs"), "base\n").unwrap();
        fs::write(root.join("typechange_to_file_link.rs"), "base\n").unwrap();
        fs::write(root.join("typechange_to_broken_link.rs"), "base\n").unwrap();
        fs::write(root.join("typechange_to_dir_link.rs"), "base\n").unwrap();
        symlink("kept.rs", root.join("link_to_file.rs")).unwrap();
        symlink("missing.rs", root.join("link_broken.rs")).unwrap();
        symlink("dir", root.join("link_to_dir")).unwrap();
        symlink("kept.rs", root.join("link_to_regular.rs")).unwrap();
        git(
            root,
            &[
                "add",
                "dir/inside.txt",
                "kept.rs",
                "deleted.rs",
                "conflict_deleted.rs",
                "conflict_kept.rs",
                "typechange_to_file_link.rs",
                "typechange_to_broken_link.rs",
                "typechange_to_dir_link.rs",
                "link_to_file.rs",
                "link_broken.rs",
                "link_to_dir",
                "link_to_regular.rs",
            ],
        );
        git(
            root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_root.to_str().unwrap(),
                "submod",
            ],
        );
        git(root, &["commit", "-q", "-m", "init"]);

        git(root, &["checkout", "-q", "-b", "side"]);
        git(root, &["rm", "-q", "conflict_deleted.rs"]);
        fs::write(root.join("conflict_kept.rs"), "side\n").unwrap();
        git(root, &["commit", "-q", "-a", "-m", "side"]);

        git(root, &["checkout", "-q", "main"]);
        fs::write(root.join("conflict_deleted.rs"), "main\n").unwrap();
        fs::write(root.join("conflict_kept.rs"), "main\n").unwrap();
        git(root, &["commit", "-q", "-a", "-m", "main"]);
        assert!(git::scratch(root, &["merge", "-q", "side"]).is_err());
        fs::remove_file(root.join("conflict_deleted.rs")).unwrap();

        fs::remove_file(root.join("deleted.rs")).unwrap();
        fs::write(root.join("staged_then_deleted.rs"), "new\n").unwrap();
        git(root, &["add", "staged_then_deleted.rs"]);
        fs::remove_file(root.join("staged_then_deleted.rs")).unwrap();

        fs::remove_file(root.join("typechange_to_file_link.rs")).unwrap();
        symlink("kept.rs", root.join("typechange_to_file_link.rs")).unwrap();
        fs::remove_file(root.join("typechange_to_broken_link.rs")).unwrap();
        symlink("nowhere.rs", root.join("typechange_to_broken_link.rs")).unwrap();
        fs::remove_file(root.join("typechange_to_dir_link.rs")).unwrap();
        symlink("dir", root.join("typechange_to_dir_link.rs")).unwrap();
        fs::remove_file(root.join("link_to_regular.rs")).unwrap();
        fs::write(root.join("link_to_regular.rs"), "now regular\n").unwrap();

        fs::write(root.join("untracked.rs"), "untracked\n").unwrap();
        symlink("kept.rs", root.join("untracked_link_ok.rs")).unwrap();
        symlink("missing.rs", root.join("untracked_link_broken.rs")).unwrap();
        symlink("dir", root.join("untracked_link_dir")).unwrap();

        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert!(!listed.truncated);
        assert_eq!(
            listed_in(&listed),
            [
                (".gitmodules", None),
                ("conflict_kept.rs", Some(FileState::PartlyStaged)),
                ("dir/inside.txt", None),
                ("kept.rs", None),
                ("link_to_file.rs", None),
                ("link_to_regular.rs", Some(FileState::Unstaged)),
                ("typechange_to_file_link.rs", Some(FileState::Unstaged)),
                ("untracked.rs", Some(FileState::Untracked)),
                ("untracked_link_ok.rs", Some(FileState::Untracked)),
            ]
        );
    }

    #[test]
    fn list_worktree_files_handles_rm_cached_index_flags_special_files_and_subdirectories() {
        let sub_temp = TempDir::new().unwrap();
        let sub_root = sub_temp.path();
        git(sub_root, &["init", "-q", "-b", "main"]);
        fs::write(sub_root.join("sub.txt"), "sub\n").unwrap();
        git(sub_root, &["add", "sub.txt"]);
        git(sub_root, &["commit", "-q", "-m", "sub init"]);

        let temp = TempDir::new().unwrap();
        let root = temp.path();
        git(root, &["init", "-q", "-b", "main"]);
        fs::create_dir(root.join("onlydir")).unwrap();
        fs::create_dir(root.join("subpkg")).unwrap();
        fs::write(root.join("kept.rs"), "kept\n").unwrap();
        fs::write(root.join("rm_cached.rs"), "rm_cached\n").unwrap();
        fs::write(root.join("onlydir/inner.rs"), "inner\n").unwrap();
        fs::write(root.join("skip_worktree_gone.rs"), "skip\n").unwrap();
        fs::write(root.join("assume_unchanged_gone.rs"), "assume\n").unwrap();
        fs::write(root.join("staged_assume_gone.rs"), "base\n").unwrap();
        fs::write(root.join("file_to_fifo.rs"), "fifo\n").unwrap();
        fs::write(root.join("file_to_dir.rs"), "dir\n").unwrap();
        fs::write(root.join("subpkg/kept.rs"), "sub kept\n").unwrap();
        fs::write(root.join("subpkg/gone.rs"), "sub gone\n").unwrap();
        fs::write(root.join("subpkg/broken_link.rs"), "sub link\n").unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_root.to_str().unwrap(),
                "sub_to_file",
            ],
        );
        git(root, &["commit", "-q", "-m", "init"]);

        git(root, &["rm", "-q", "--cached", "rm_cached.rs"]);
        git(root, &["rm", "-q", "--cached", "onlydir/inner.rs"]);

        git(
            root,
            &["update-index", "--skip-worktree", "skip_worktree_gone.rs"],
        );
        fs::remove_file(root.join("skip_worktree_gone.rs")).unwrap();

        git(
            root,
            &[
                "update-index",
                "--assume-unchanged",
                "assume_unchanged_gone.rs",
            ],
        );
        fs::remove_file(root.join("assume_unchanged_gone.rs")).unwrap();

        fs::write(root.join("staged_assume_gone.rs"), "staged\n").unwrap();
        git(root, &["add", "staged_assume_gone.rs"]);
        git(
            root,
            &[
                "update-index",
                "--assume-unchanged",
                "staged_assume_gone.rs",
            ],
        );
        fs::remove_file(root.join("staged_assume_gone.rs")).unwrap();

        fs::remove_file(root.join("file_to_fifo.rs")).unwrap();
        let made = Command::new("mkfifo")
            .arg(root.join("file_to_fifo.rs"))
            .status();
        assert!(made.unwrap().success());

        fs::remove_file(root.join("file_to_dir.rs")).unwrap();
        fs::create_dir(root.join("file_to_dir.rs")).unwrap();

        fs::remove_dir_all(root.join("sub_to_file")).unwrap();
        fs::write(root.join("sub_to_file"), "regular now\n").unwrap();

        fs::write(
            root.join("100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tspoofed.rs"),
            "spoof\n",
        )
        .unwrap();

        fs::remove_file(root.join("subpkg/gone.rs")).unwrap();
        fs::remove_file(root.join("subpkg/broken_link.rs")).unwrap();
        symlink("nowhere.rs", root.join("subpkg/broken_link.rs")).unwrap();

        let listed = list_worktree_files(&dir_of(&temp)).unwrap();
        assert!(!listed.truncated);
        assert_eq!(
            listed_in(&listed),
            [
                (".gitmodules", None),
                ("kept.rs", None),
                ("onlydir/inner.rs", Some(FileState::Staged)),
                ("rm_cached.rs", Some(FileState::Untracked)),
                ("sub_to_file", Some(FileState::Unstaged)),
                ("subpkg/kept.rs", None),
            ]
        );

        let subpkg_dir = Dir::parse(root.join("subpkg").to_str().unwrap()).unwrap();
        let sub_listed = list_worktree_files(&subpkg_dir).unwrap();
        assert!(!sub_listed.truncated);
        assert_eq!(listed_in(&sub_listed), [("kept.rs", None)]);
    }

    #[test]
    fn git_files_falls_back_to_is_file_when_status_is_unavailable() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::write(root.join("present.rs"), "ok\n").unwrap();
        fs::write(root.join("untracked.rs"), "new\n").unwrap();
        fs::create_dir(root.join("submod")).unwrap();
        symlink("present.rs", root.join("good_link.rs")).unwrap();
        symlink("missing.rs", root.join("bad_link.rs")).unwrap();

        let raw = concat!(
            "H 100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tpresent.rs\0",
            "H 100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tdeleted.rs\0",
            "H 160000 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tsubmod\0",
            "H 120000 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tgood_link.rs\0",
            "H 120000 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tbad_link.rs\0",
            "? untracked.rs\0",
            "? untracked\twith_tab.rs\0",
            "? 100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tspoofed.rs\0",
        );

        let listed = git_files(&dir_of(&temp), raw.as_bytes(), false, None);
        assert!(!listed.truncated);
        assert_eq!(
            listed_in(&listed),
            [
                ("good_link.rs", None),
                ("present.rs", None),
                ("untracked.rs", None),
            ]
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

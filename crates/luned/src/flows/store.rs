use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};

use lune_domain::flows::{
    FLOWS_MAX, FlowRegistry, GitOid, SESSION_ID_BYTES_MAX, STEP_FAILURE_BYTES_MAX, SessionId,
    StepFailure,
};
use lune_domain::projects::WorktreeId;
use lune_domain::reviews;
use lune_protocol::github::GitHubPullPage;
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use tempfile::Builder as TempFileBuilder;

use crate::log;
use crate::state;

pub const FILE: &str = "flows.json";

pub const RUN_DIR: &str = "flows-run";

pub const PI_DIR: &str = "flows-pi";

const PI_PREFIX: &str = "pi-";

const PI_SUFFIX: &str = ".jsonl";

pub const UNREADABLE_SUFFIX: &str = "unreadable";

const FILE_BYTES_MAX: usize = 4 * 1024 * 1024;

const RUN_FILES_MAX: usize = 4096;

const _: () = assert!(FILE_BYTES_MAX > 0);
const _: () =
    assert!(RUN_FILES_MAX >= FLOWS_MAX * (crate::flows::ops::STEP_FILES_TRANSIENT_MAX + 1));
const _: () = assert!(SESSION_ID_BYTES_MAX > 0);

struct StoreDirs {
    state_dir: PathBuf,
    file: PathBuf,
    run_dir: PathBuf,
    pi_dir: PathBuf,
}

impl StoreDirs {
    fn at(folder: PathBuf) -> StoreDirs {
        StoreDirs {
            file: folder.join(FILE),
            run_dir: folder.join(RUN_DIR),
            pi_dir: folder.join(PI_DIR),
            state_dir: folder,
        }
    }
}

pub struct FlowStore {
    dirs: Option<StoreDirs>,
}

impl FlowStore {
    #[must_use]
    pub fn open() -> (FlowStore, Option<String>) {
        match state::folder() {
            Ok(folder) => (
                FlowStore {
                    dirs: Some(StoreDirs::at(folder)),
                },
                None,
            ),
            Err(unset) => (
                FlowStore { dirs: None },
                Some(format!("flows are kept nowhere: {unset}")),
            ),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn at(folder: &Path) -> FlowStore {
        FlowStore {
            dirs: Some(StoreDirs::at(folder.to_path_buf())),
        }
    }

    pub fn load(&self) -> Result<FlowRegistry, String> {
        let Some(dirs) = &self.dirs else {
            return Ok(FlowRegistry::default());
        };
        let path = &dirs.file;
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(FlowRegistry::default());
            }
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let limit = u64::try_from(FILE_BYTES_MAX).expect("usize fits u64");
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if bytes.len() > FILE_BYTES_MAX {
            return Err(format!(
                "{}: exceeds {FILE_BYTES_MAX} bytes",
                path.display()
            ));
        }
        let registry: FlowRegistry = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: does not read as flows: {error}", path.display()))?;
        registry
            .validate()
            .map_err(|why| format!("{}: {why}", path.display()))?;
        assert!(registry.len() <= FLOWS_MAX);
        Ok(registry)
    }

    pub fn save(&self, registry: &FlowRegistry) -> Result<(), String> {
        assert_eq!(
            registry.validate(),
            Ok(()),
            "flow registry invariants hold before save"
        );
        let Some(dirs) = &self.dirs else {
            return Ok(());
        };
        let path = &dirs.file;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let encoded = serde_json::to_vec_pretty(registry)
            .map_err(|error| format!("flows did not encode: {error}"))?;
        if encoded.len() > FILE_BYTES_MAX {
            return Err(format!(
                "{}: encoded flows ({} bytes) exceed {FILE_BYTES_MAX} bytes",
                path.display(),
                encoded.len()
            ));
        }
        assert!(encoded.len() <= FILE_BYTES_MAX);
        write_file_atomic(path, &encoded)
    }

    pub fn set_aside(&self) -> Result<Option<PathBuf>, String> {
        let Some(dirs) = &self.dirs else {
            return Ok(None);
        };
        let path = &dirs.file;
        let aside = path.with_extension(format!("json.{UNREADABLE_SUFFIX}"));
        match fs::rename(path, &aside) {
            Ok(()) => Ok(Some(aside)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!(
                "{} could not be set aside as {}: {error}",
                path.display(),
                aside.display()
            )),
        }
    }

    pub fn run_dir(&self) -> Result<PathBuf, String> {
        let Some(dirs) = &self.dirs else {
            return Err("flow steps have no state folder to keep their files in".to_owned());
        };
        let dir = &dirs.run_dir;
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        Ok(dir.clone())
    }

    pub fn review_dir_path(
        &self,
        pr: &GitHubPullPage,
        head_sha: &GitOid,
    ) -> Result<PathBuf, String> {
        let Some(dirs) = &self.dirs else {
            return Err("reviews have no state folder to keep their files in".to_owned());
        };
        let dir = reviews::review_dir(&dirs.state_dir, pr, head_sha)?;
        assert!(dir.starts_with(&dirs.state_dir));
        Ok(dir)
    }

    pub fn clear_run_dir(&self) -> Result<usize, String> {
        let Some(dirs) = &self.dirs else {
            return Ok(0);
        };
        let stale = listed(&dirs.run_dir)?;
        remove_run_files(&stale);
        Ok(stale.len())
    }

    pub fn pi_session_file(&self, stamp: &str) -> Result<PathBuf, String> {
        assert!(!stamp.is_empty(), "a step stamp is non-empty");
        let Some(dirs) = &self.dirs else {
            return Err("pi sessions have no state folder to be kept in".to_owned());
        };
        let dir = &dirs.pi_dir;
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        Ok(dir.join(format!("{PI_PREFIX}{stamp}{PI_SUFFIX}")))
    }

    pub fn clear_pi_sessions_except(&self, kept: &[PathBuf]) -> Result<usize, String> {
        let Some(dirs) = &self.dirs else {
            return Ok(0);
        };
        let mut stale = listed(&dirs.pi_dir)?;
        stale.retain(|path| !kept.contains(path));
        remove_run_files(&stale);
        Ok(stale.len())
    }

    pub fn remove_pi_sessions_of(&self, worktree: WorktreeId) -> Result<usize, String> {
        let Some(dirs) = &self.dirs else {
            return Ok(0);
        };
        let mut owned = listed(&dirs.pi_dir)?;
        owned.retain(|path| pi_session_worktree(path) == Some(worktree.get()));
        remove_run_files(&owned);
        Ok(owned.len())
    }
}

#[must_use]
pub fn step_stamp(pid: u32, worktree: WorktreeId, opened: u64) -> String {
    format!("{pid}-{}-{opened}", worktree.get())
}

fn pi_session_worktree(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let stamp = name.strip_prefix(PI_PREFIX)?.strip_suffix(PI_SUFFIX)?;
    let mut parts = stamp.split('-');
    let (_pid, worktree, _opened) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    worktree.parse().ok()
}

fn listed(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    };
    let mut paths = Vec::new();
    for entry in entries.take(RUN_FILES_MAX) {
        let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
        paths.push(entry.path());
    }
    assert!(paths.len() <= RUN_FILES_MAX);
    Ok(paths)
}

pub fn forget_in(folder: &Path) -> Result<(), String> {
    let file = folder.join(FILE);
    match fs::remove_file(&file) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", file.display())),
    }
    for dir in [RUN_DIR, PI_DIR] {
        let dir = folder.join(dir);
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        }
    }
    Ok(())
}

pub fn forget() -> Result<(), String> {
    let Ok(folder) = state::folder() else {
        return Ok(());
    };
    forget_in(&folder)
}

pub fn read_session_out(path: &Path) -> Result<Option<SessionId>, String> {
    let Some(text) = read_bounded(path, SESSION_ID_BYTES_MAX)? else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    SessionId::parse(trimmed)
        .map(Some)
        .map_err(|why| format!("{}: {why}", path.display()))
}

pub fn read_step_failure(path: &Path) -> Result<Option<StepFailure>, String> {
    let Some(text) = read_bounded(path, STEP_FAILURE_BYTES_MAX)? else {
        return Ok(None);
    };
    StepFailure::decode(&text)
        .map(Some)
        .map_err(|why| format!("{}: {why}", path.display()))
}

pub(crate) fn check_dir_no_symlink(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("{}: must not be a symlink", dir.display()));
            }
            if !meta.file_type().is_dir() {
                return Err(format!("{}: is not a directory", dir.display()));
            }
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", dir.display())),
    }
}

pub(crate) fn open_regular_nofollow(
    path: &Path,
    write: bool,
    create: bool,
) -> Result<Option<File>, String> {
    let mut flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    if write {
        flags |= OFlags::RDWR;
    } else {
        flags |= OFlags::RDONLY;
    }
    if create {
        flags |= OFlags::CREATE;
    }
    let mode = if create {
        Mode::RUSR | Mode::WUSR
    } else {
        Mode::empty()
    };
    let fd = match rustix::fs::open(path, flags, mode) {
        Ok(fd) => fd,
        Err(Errno::NOENT) if !create => return Ok(None),
        Err(Errno::LOOP) => {
            return Err(format!("{}: must not be a symlink", path.display()));
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let file = File::from(fd);
    let meta = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{}: is not a regular file", path.display()));
    }
    Ok(Some(file))
}

pub(crate) fn write_file_atomic(path: &Path, contents: &[u8]) -> Result<(), String> {
    assert!(
        path.file_name().is_some(),
        "atomic write target has a file name: {}",
        path.display()
    );
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    check_dir_no_symlink(parent)?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    check_dir_no_symlink(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    temp.write_all(contents)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    temp.persist(path)
        .map_err(|error| format!("{}: {}", path.display(), error.error))?;
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| format!("{}: {error}", parent.display()))?;
    Ok(())
}

fn read_bounded_file(file: File, path: &Path, bytes_max: usize) -> Result<String, String> {
    assert!(bytes_max > 0);
    let limit = u64::try_from(bytes_max).expect("usize fits u64");
    let read_limit = limit
        .checked_add(1)
        .expect("bytes_max + 1 fits u64 without overflow");
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > bytes_max {
        return Err(format!("{}: exceeds {bytes_max} bytes", path.display()));
    }
    let text = String::from_utf8(bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    assert!(text.len() <= bytes_max);
    Ok(text)
}

pub(crate) fn read_bounded(path: &Path, bytes_max: usize) -> Result<Option<String>, String> {
    assert!(bytes_max > 0);
    let Some(file) = open_regular_nofollow(path, false, false)? else {
        return Ok(None);
    };
    read_bounded_file(file, path, bytes_max).map(Some)
}

pub(crate) fn read_bounded_nofollow(
    path: &Path,
    bytes_max: usize,
) -> Result<Option<String>, String> {
    assert!(bytes_max > 0);
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} has no file name", path.display()))?;
    let dir_fd = match rustix::fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => return Ok(None),
        Err(rustix::io::Errno::LOOP) => {
            return Err(format!("{}: symlinks are not allowed", parent.display()));
        }
        Err(error) => return Err(format!("{}: {error}", parent.display())),
    };
    let fd = match rustix::fs::openat(
        &dir_fd,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(rustix::io::Errno::LOOP) => {
            return Err(format!("{}: symlinks are not allowed", path.display()));
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let file = File::from(fd);
    let metadata = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    read_bounded_file(file, path, bytes_max).map(Some)
}

pub(crate) enum ReviewLockError {
    MissingDir(String),
    Busy,
    Io(String),
}

pub(crate) fn lock_review_dir(review_folder: &Path) -> Result<File, ReviewLockError> {
    let dir_fd = match rustix::fs::open(
        review_folder,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => {
            return Err(ReviewLockError::MissingDir(format!(
                "{}: review folder not found",
                review_folder.display()
            )));
        }
        Err(rustix::io::Errno::LOOP) => {
            return Err(ReviewLockError::Io(format!(
                "{}: symlinks are not allowed",
                review_folder.display()
            )));
        }
        Err(error) => {
            return Err(ReviewLockError::Io(format!(
                "{}: {error}",
                review_folder.display()
            )));
        }
    };
    let lock_path = review_folder.join(reviews::REVIEW_LOCK_FILE);
    let lock_fd = match rustix::fs::openat(
        &dir_fd,
        reviews::REVIEW_LOCK_FILE,
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::LOOP) => {
            return Err(ReviewLockError::Io(format!(
                "{}: symlinks are not allowed",
                lock_path.display()
            )));
        }
        Err(error) => {
            return Err(ReviewLockError::Io(format!(
                "{}: {error}",
                lock_path.display()
            )));
        }
    };
    let file = File::from(lock_fd);
    let metadata = file
        .metadata()
        .map_err(|error| ReviewLockError::Io(format!("{}: {error}", lock_path.display())))?;
    if !metadata.is_file() {
        return Err(ReviewLockError::Io(format!(
            "{}: not a regular file",
            lock_path.display()
        )));
    }
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(ReviewLockError::Busy),
        Err(TryLockError::Error(error)) => Err(ReviewLockError::Io(format!(
            "{}: {error}",
            lock_path.display()
        ))),
    }
}

pub(crate) fn write_atomic(
    path: &Path,
    bytes: &[u8],
    bytes_max: usize,
    temp_prefix: &str,
) -> Result<(), String> {
    assert!(bytes_max > 0);
    if bytes.len() > bytes_max {
        return Err(format!(
            "{}: {} bytes exceed limit of {bytes_max} bytes",
            path.display(),
            bytes.len()
        ));
    }
    assert!(bytes.len() <= bytes_max);
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let tmp = TempFileBuilder::new()
        .prefix(temp_prefix)
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|error| format!("{}: {error}", parent.display()))?;
    let write_result: std::io::Result<()> = (|| {
        let mut file: &File = tmp.as_file();
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        return Err(format!("{}: {error}", path.display()));
    }
    tmp.persist(path)
        .map_err(|error| format!("{}: {}", path.display(), error.error))?;
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| format!("{}: {error}", parent.display()))?;
    Ok(())
}

pub fn remove_run_files(paths: &[PathBuf]) {
    for path in paths {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                log::say(&format!("flows cleanup {}: {error}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use lune_domain::agent::FlowHarness;
    use lune_domain::flows::{FlowEntry, FlowMode, FlowSpec};
    use lune_domain::projects::WorktreeId;

    use super::*;

    #[test]
    fn round_trips_flow_registry_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlowStore::at(dir.path());
        assert!(store.load().unwrap().is_empty());

        let mut registry = FlowRegistry::default();
        registry
            .start(
                WorktreeId::of(42).unwrap(),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        store.save(&registry).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, registry);
    }

    #[test]
    fn read_session_out_handles_missing_valid_invalid_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.id");
        assert_eq!(read_session_out(&missing), Ok(None));

        let valid = dir.path().join("valid.id");
        fs::write(&valid, "sess-42\n").unwrap();
        assert_eq!(
            read_session_out(&valid),
            Ok(Some(SessionId::parse("sess-42").unwrap()))
        );

        let flag_like = dir.path().join("flag.id");
        fs::write(&flag_like, "-bad\n").unwrap();
        assert!(read_session_out(&flag_like).is_err());

        let oversized = dir.path().join("oversized.id");
        fs::write(&oversized, "a".repeat(SESSION_ID_BYTES_MAX + 1)).unwrap();
        assert!(read_session_out(&oversized).is_err());
    }

    #[test]
    fn pi_sessions_outlive_the_run_folder_until_their_flow_ends() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlowStore::at(dir.path());
        let (one, two) = (WorktreeId::of(1).unwrap(), WorktreeId::of(2).unwrap());
        let paused = store.pi_session_file(&step_stamp(7, one, 1)).unwrap();
        let unkept = store.pi_session_file(&step_stamp(7, one, 2)).unwrap();
        let other = store.pi_session_file(&step_stamp(7, two, 3)).unwrap();
        for path in [&paused, &unkept, &other] {
            fs::write(path, b"{}\n").unwrap();
        }
        fs::create_dir_all(store.run_dir().unwrap()).unwrap();
        store.clear_run_dir().unwrap();
        assert!(paused.exists(), "a daemon start keeps the pi sessions");

        assert_eq!(
            store
                .clear_pi_sessions_except(&[paused.clone(), other.clone()])
                .unwrap(),
            1
        );
        assert!(paused.exists() && other.exists() && !unkept.exists());

        assert_eq!(store.remove_pi_sessions_of(one).unwrap(), 1);
        assert!(!paused.exists(), "an ended flow's pi sessions go");
        assert!(other.exists(), "another worktree's pi sessions stay");
    }
}

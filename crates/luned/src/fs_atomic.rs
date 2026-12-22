use std::fs::{self, File, Metadata, OpenOptions, Permissions, TryLockError};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::log;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) ino: u64,
    pub(crate) len: u64,
    pub(crate) mode: u32,
    pub(crate) modified: Option<SystemTime>,
}

pub(crate) fn file_stamp_of(meta: &Metadata) -> FileStamp {
    FileStamp {
        ino: meta.ino(),
        len: meta.len(),
        mode: meta.permissions().mode() & 0o777,
        modified: meta.modified().ok(),
    }
}

pub(crate) fn try_file_stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(file_stamp_of(&meta))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    try_file_stamp(path).ok().flatten()
}

pub(crate) struct FileLock(File);

impl FileLock {
    pub(crate) fn acquire(path: &Path) -> io::Result<Self> {
        let file = open_lock_file(path)?;
        file.lock()?;
        Ok(FileLock(file))
    }

    pub(crate) fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = open_lock_file(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(FileLock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn read_bounded_file(file: File, bytes_max: u64) -> io::Result<Vec<u8>> {
    assert!(bytes_max > 0);
    let mut bytes = Vec::new();
    file.take(bytes_max + 1).read_to_end(&mut bytes)?;
    let len = u64::try_from(bytes.len()).expect("a length under a u64 limit fits a u64");
    if len <= bytes_max {
        Ok(bytes)
    } else {
        let why = format!("it holds more than {bytes_max} bytes");
        Err(io::Error::new(ErrorKind::FileTooLarge, why))
    }
}

pub(crate) fn read_bounded(path: &Path, bytes_max: u64) -> io::Result<Vec<u8>> {
    read_bounded_file(File::open(path)?, bytes_max)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<FileStamp> {
    let written = atomic_write_if(path, bytes, mode, || Ok(true))?;
    Ok(written.expect("a write that waits on nothing is made"))
}

pub(crate) fn atomic_write_if(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    holds: impl FnOnce() -> io::Result<bool>,
) -> io::Result<Option<FileStamp>> {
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
    let write_and_rename = || -> io::Result<Option<FileStamp>> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&new)?;
        file.write_all(bytes)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        let stamp = file_stamp_of(&file.metadata()?);
        drop(file);
        if !holds()? {
            return Ok(None);
        }
        fs::rename(&new, path)?;
        Ok(Some(stamp))
    };
    let written = write_and_rename();
    if !matches!(written, Ok(Some(_)))
        && let Err(error) = fs::remove_file(&new)
        && error.kind() != ErrorKind::NotFound
    {
        log::say(&format!("{}: {error}", new.display()));
    }
    written
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn try_file_stamp_distinguishes_missing_from_other_errors() {
        let scratch = TempDir::new().unwrap();
        let missing = scratch.path().join("missing.json");
        assert_eq!(try_file_stamp(&missing).unwrap(), None);
        assert_eq!(file_stamp(&missing), None);

        let regular = scratch.path().join("file");
        fs::write(&regular, b"x").unwrap();
        let invalid_child = regular.join("child");
        let error = try_file_stamp(&invalid_child).unwrap_err();
        assert_ne!(error.kind(), ErrorKind::NotFound);
        assert_eq!(file_stamp(&invalid_child), None);
    }

    #[test]
    fn atomic_write_if_rejects_paths_without_parent_or_utf8_name() {
        let root_err = atomic_write_if(Path::new("/"), b"x", 0o600, || Ok(true)).unwrap_err();
        assert_eq!(root_err.kind(), ErrorKind::InvalidInput);

        let scratch = TempDir::new().unwrap();
        let non_utf8 = scratch.path().join(OsStr::from_bytes(b"bad-\xff-name"));
        let name_err = atomic_write_if(&non_utf8, b"x", 0o600, || Ok(true)).unwrap_err();
        assert_eq!(name_err.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn either_way_to_lock_creates_a_private_file_and_excludes_the_other() {
        let scratch = TempDir::new().unwrap();
        let mode_of = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let waited = scratch.path().join(".waited.lock");
        let lock = FileLock::acquire(&waited).unwrap();
        assert_eq!(mode_of(&waited), 0o600);
        assert!(FileLock::try_acquire(&waited).unwrap().is_none());
        drop(lock);
        assert!(FileLock::try_acquire(&waited).unwrap().is_some());

        let tried = scratch.path().join(".tried.lock");
        let lock = FileLock::try_acquire(&tried).unwrap();
        assert!(lock.is_some());
        assert_eq!(mode_of(&tried), 0o600);
    }
}

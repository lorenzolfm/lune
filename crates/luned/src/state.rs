use std::env;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{FileType, Mode, OFlags};

use crate::log;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub(crate) struct PrivateFileSpec {
    pub(crate) label: &'static str,
    pub(crate) temp_prefix: &'static str,
    pub(crate) max_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrivateFileError {
    Changed(String),
    Io(String),
}

impl PrivateFileError {
    pub(crate) fn into_string(self) -> String {
        match self {
            Self::Changed(why) | Self::Io(why) => why,
        }
    }
}

pub fn path(name: &str) -> Result<PathBuf, Unset> {
    Ok(folder()?.join(name))
}

pub fn folder() -> Result<PathBuf, Unset> {
    let set = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|value| value.is_absolute())
    };
    let state = set("XDG_STATE_HOME")
        .or_else(|| set("HOME").map(|home| home.join(".local").join("state")))
        .ok_or(Unset)?;
    Ok(state.join("lune"))
}

#[derive(Clone, Copy, Debug)]
pub struct Unset;

impl fmt::Display for Unset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("neither XDG_STATE_HOME nor HOME is set to an absolute path")
    }
}

pub(crate) fn remove_private(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn left(file: &Path, why: &str) -> String {
    format!("{}: {why}, and so it is left as it is", file.display())
}

pub(crate) fn check_unchanged(
    path: &Path,
    written: Option<&[u8]>,
    spec: PrivateFileSpec,
) -> Result<(), PrivateFileError> {
    assert!(spec.max_bytes > 0);
    let our_uid = rustix::process::getuid().as_raw();
    let dir = path
        .parent()
        .ok_or_else(|| PrivateFileError::Io(format!("{} has no parent", spec.label)))?;
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() || meta.uid() != our_uid || meta.mode() & 0o077 != 0 {
                return Err(PrivateFileError::Io(format!(
                    "{}: {} is not a private 0700 directory owned by this user",
                    path.display(),
                    dir.display()
                )));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return match written {
                None => Ok(()),
                Some(_) => Err(PrivateFileError::Changed(left(
                    path,
                    "it changed since luned read it",
                ))),
            };
        }
        Err(error) => {
            return Err(PrivateFileError::Io(format!("{}: {error}", dir.display())));
        }
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => {
            return match written {
                None => Ok(()),
                Some(_) => Err(PrivateFileError::Changed(left(
                    path,
                    "it changed since luned read it",
                ))),
            };
        }
        Err(rustix::io::Errno::LOOP) => {
            return Err(PrivateFileError::Changed(left(
                path,
                "it is not a regular file",
            )));
        }
        Err(error) => {
            return Err(PrivateFileError::Io(format!("{}: {error}", path.display())));
        }
    };
    let Some(expected) = written else {
        return Err(PrivateFileError::Changed(left(
            path,
            "it changed since luned read it",
        )));
    };
    assert!(expected.len() <= spec.max_bytes);
    let stat = rustix::fs::fstat(&fd)
        .map_err(|error| PrivateFileError::Io(format!("{}: {error}", path.display())))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(PrivateFileError::Changed(left(
            path,
            "it is not a regular file",
        )));
    }
    if stat.st_uid != our_uid {
        return Err(PrivateFileError::Changed(left(
            path,
            "it is owned by another user",
        )));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(PrivateFileError::Changed(left(
            path,
            "it is accessible to other users",
        )));
    }
    let limit = u64::try_from(spec.max_bytes).expect("store limit fits u64");
    let mut raw = Vec::new();
    File::from(fd)
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(|error| PrivateFileError::Io(format!("{}: {error}", path.display())))?;
    if raw != expected {
        return Err(PrivateFileError::Changed(left(
            path,
            "it changed since luned read it",
        )));
    }
    Ok(())
}

pub(crate) fn read_private(
    path: &Path,
    our_uid: u32,
    spec: PrivateFileSpec,
) -> Result<Option<Vec<u8>>, String> {
    assert!(spec.max_bytes > 0);
    let Some(dir) = path.parent() else {
        return Err(format!("{} path has no parent directory", spec.label));
    };
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() || meta.uid() != our_uid || meta.mode() & 0o077 != 0 {
                return Err(format!(
                    "{} is not a private 0700 directory owned by this user",
                    dir.display()
                ));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|error| format!("{}: {error}", path.display()))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if stat.st_uid != our_uid {
        return Err(format!("{} is owned by another user", path.display()));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(format!("{} is accessible to other users", path.display()));
    }
    let limit = u64::try_from(spec.max_bytes).expect("store limit fits u64");
    let mut raw = Vec::new();
    File::from(fd)
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if raw.len() > spec.max_bytes {
        return Err(format!(
            "{} exceeds {} bytes",
            path.display(),
            spec.max_bytes
        ));
    }
    assert!(raw.len() <= spec.max_bytes);
    Ok(Some(raw))
}

pub(crate) fn write_private(path: &Path, payload: &[u8], spec: PrivateFileSpec) -> io::Result<()> {
    assert!(spec.max_bytes > 0);
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other(format!("{} has no parent", spec.label)))?;
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let our_uid = rustix::process::getuid().as_raw();
    let dir_meta = fs::symlink_metadata(dir)?;
    if !dir_meta.is_dir() || dir_meta.uid() != our_uid || dir_meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "{} is not a private 0700 directory owned by this user",
                dir.display()
            ),
        ));
    }
    if payload.len() > spec.max_bytes {
        return Err(io::Error::other(format!(
            "{} payload is {} bytes, over {}",
            spec.label,
            payload.len(),
            spec.max_bytes
        )));
    }
    assert!(payload.len() <= spec.max_bytes);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "{}.{}.{seq}.tmp",
        spec.temp_prefix,
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let wrote = file.write_all(payload).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = wrote {
        remove_temp_file(&tmp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&tmp, path) {
        remove_temp_file(&tmp);
        return Err(error);
    }
    if let Err(error) = File::open(dir).and_then(|d| d.sync_all()) {
        log::say(&format!(
            "{}: {error}, and so a crash may take back the change kept",
            dir.display()
        ));
    }
    Ok(())
}

fn remove_temp_file(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => log::say(&format!("{}: cleanup failed: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    const SPEC: PrivateFileSpec = PrivateFileSpec {
        label: "test store",
        temp_prefix: ".test",
        max_bytes: 32,
    };

    #[test]
    fn write_read_check_and_remove_private_round_trip() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("private").join("data.json");
        let uid = rustix::process::getuid().as_raw();

        assert_eq!(read_private(&file, uid, SPEC).unwrap(), None);
        assert_eq!(check_unchanged(&file, None, SPEC), Ok(()));
        assert_eq!(remove_private(&file), Ok(()));

        let payload = br#"{"ok":true}"#;
        write_private(&file, payload, SPEC).unwrap();

        let dir_mode = fs::metadata(file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        assert_eq!(
            read_private(&file, uid, SPEC).unwrap(),
            Some(payload.to_vec())
        );
        assert_eq!(check_unchanged(&file, Some(payload), SPEC), Ok(()));

        let err = check_unchanged(&file, Some(b"other"), SPEC).unwrap_err();
        assert!(
            matches!(err, PrivateFileError::Changed(why) if why.contains("changed since luned read it"))
        );

        assert_eq!(remove_private(&file), Ok(()));
        assert_eq!(read_private(&file, uid, SPEC).unwrap(), None);
    }

    #[test]
    fn private_file_enforces_size_limit_and_permissions() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("private").join("data.json");
        let uid = rustix::process::getuid().as_raw();

        let oversized = vec![b'x'; SPEC.max_bytes + 1];
        let err = write_private(&file, &oversized, SPEC).unwrap_err();
        assert!(
            err.to_string()
                .contains("test store payload is 33 bytes, over 32")
        );

        fs::write(&file, &oversized).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let err = read_private(&file, uid, SPEC).unwrap_err();
        assert!(err.contains("exceeds 32 bytes"), "{err}");

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let err = read_private(&file, uid, SPEC).unwrap_err();
        assert!(err.contains("accessible to other users"), "{err}");
    }
}

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use crate::log;

const _: () = assert!(usize::BITS <= u64::BITS);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub(crate) struct PrivateFileSpec {
    label: &'static str,
    temp_prefix: &'static str,
    bytes_max: usize,
}

impl PrivateFileSpec {
    pub(crate) const fn new(
        label: &'static str,
        temp_prefix: &'static str,
        bytes_max: usize,
    ) -> Self {
        assert!(matches!(label.as_bytes(), [_, ..]));
        assert!(is_single_file_name_prefix(temp_prefix));
        assert!(bytes_max > 0);
        assert!(bytes_max < usize::MAX);
        Self {
            label,
            temp_prefix,
            bytes_max,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        self.label
    }

    pub(crate) const fn temp_prefix(self) -> &'static str {
        self.temp_prefix
    }

    pub(crate) const fn bytes_max(self) -> usize {
        self.bytes_max
    }

    fn read_limit(self) -> u64 {
        let limit = u64::try_from(self.bytes_max).expect("store limit fits u64");
        limit.checked_add(1).expect("store limit + 1 fits u64")
    }
}

const fn is_single_file_name_prefix(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'/' || bytes[index] == b'\0' {
            return false;
        }
        index += 1;
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteDurability {
    Durable,
    Ephemeral,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentDirPolicy {
    Private0700,
    Standard,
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

pub fn worktrees_folder() -> Result<PathBuf, DataUnset> {
    worktrees_folder_in(env::var_os("XDG_DATA_HOME"), env::var_os("HOME"))
}

fn worktrees_folder_in(
    xdg_data_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Result<PathBuf, DataUnset> {
    let absolute = |value: Option<std::ffi::OsString>| {
        value.map(PathBuf::from).filter(|path| path.is_absolute())
    };
    let data = absolute(xdg_data_home)
        .or_else(|| absolute(home).map(|home| home.join(".local").join("share")))
        .ok_or(DataUnset)?;
    Ok(data.join("lune").join("worktrees"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unset;

impl fmt::Display for Unset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("neither XDG_STATE_HOME nor HOME is set to an absolute path")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataUnset;

impl fmt::Display for DataUnset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("neither XDG_DATA_HOME nor HOME is set to an absolute path")
    }
}

struct PrivatePath<'a> {
    dir: &'a Path,
    file_name: &'a OsStr,
}

fn split_private_path<'a>(path: &'a Path, label: &str) -> Result<PrivatePath<'a>, String> {
    assert_ne!(label, "");
    let Some(dir) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Err(format!("{label} path has no parent directory"));
    };
    let Some(file_name) = path.file_name().filter(|name| !name.is_empty()) else {
        return Err(format!("{label} path has no file name"));
    };
    Ok(PrivatePath { dir, file_name })
}

enum OpenDirError {
    NotFound,
    NotPrivate,
    Io(rustix::io::Errno),
}

fn open_dir(dir: &Path, policy: ParentDirPolicy, our_uid: u32) -> Result<OwnedFd, OpenDirError> {
    assert!(!dir.as_os_str().is_empty());
    let links = match policy {
        ParentDirPolicy::Private0700 => OFlags::NOFOLLOW,
        ParentDirPolicy::Standard => OFlags::empty(),
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | links;
    let fd = match rustix::fs::open(dir, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Err(OpenDirError::NotFound),
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR)
            if policy == ParentDirPolicy::Private0700 =>
        {
            return Err(OpenDirError::NotPrivate);
        }
        Err(error) => return Err(OpenDirError::Io(error)),
    };
    let stat = rustix::fs::fstat(&fd).map_err(OpenDirError::Io)?;
    assert_eq!(FileType::from_raw_mode(stat.st_mode), FileType::Directory);
    if policy == ParentDirPolicy::Private0700
        && (stat.st_uid != our_uid || stat.st_mode & 0o077 != 0)
    {
        return Err(OpenDirError::NotPrivate);
    }
    Ok(fd)
}

enum ReadAtError {
    NotFound,
    NotRegularFile,
    WrongOwner,
    AccessibleToOthers,
    Io(io::Error),
}

fn read_private_at(
    dir_fd: &OwnedFd,
    file_name: &OsStr,
    our_uid: u32,
    spec: PrivateFileSpec,
) -> Result<Vec<u8>, ReadAtError> {
    assert!(!file_name.is_empty());
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::openat(dir_fd, file_name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Err(ReadAtError::NotFound),
        Err(rustix::io::Errno::LOOP) => return Err(ReadAtError::NotRegularFile),
        Err(error) => return Err(ReadAtError::Io(io::Error::from(error))),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|error| ReadAtError::Io(io::Error::from(error)))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(ReadAtError::NotRegularFile);
    }
    if stat.st_uid != our_uid {
        return Err(ReadAtError::WrongOwner);
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(ReadAtError::AccessibleToOthers);
    }
    let limit = spec.read_limit();
    let mut raw = Vec::new();
    File::from(fd)
        .take(limit)
        .read_to_end(&mut raw)
        .map_err(ReadAtError::Io)?;
    assert!(u64::try_from(raw.len()).expect("read len fits u64") <= limit);
    Ok(raw)
}

pub(crate) fn remove_private(path: &Path) -> Result<(), String> {
    let parts = split_private_path(path, "private file")?;
    let our_uid = rustix::process::getuid().as_raw();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir_fd = match rustix::fs::open(parts.dir, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
            return Err(format!(
                "{} is not a directory owned by this user",
                parts.dir.display()
            ));
        }
        Err(error) => {
            return Err(format!(
                "{}: {}",
                parts.dir.display(),
                io::Error::from(error)
            ));
        }
    };
    let stat = rustix::fs::fstat(&dir_fd)
        .map_err(|error| format!("{}: {}", parts.dir.display(), io::Error::from(error)))?;
    assert_eq!(FileType::from_raw_mode(stat.st_mode), FileType::Directory);
    if stat.st_uid != our_uid {
        return Err(format!(
            "{} is not a directory owned by this user",
            parts.dir.display()
        ));
    }
    match rustix::fs::unlinkat(&dir_fd, parts.file_name, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(format!("{}: {}", path.display(), io::Error::from(error))),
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
    if let Some(expected) = written {
        assert!(expected.len() <= spec.bytes_max());
    }
    let parts = split_private_path(path, spec.label()).map_err(PrivateFileError::Io)?;
    let our_uid = rustix::process::getuid().as_raw();
    let dir_fd = match open_dir(parts.dir, ParentDirPolicy::Private0700, our_uid) {
        Ok(fd) => fd,
        Err(OpenDirError::NotFound) => {
            return match written {
                None => Ok(()),
                Some(_) => Err(PrivateFileError::Changed(left(
                    path,
                    "it changed since luned read it",
                ))),
            };
        }
        Err(OpenDirError::NotPrivate) => {
            return Err(PrivateFileError::Io(format!(
                "{}: {} is not a private 0700 directory owned by this user",
                path.display(),
                parts.dir.display()
            )));
        }
        Err(OpenDirError::Io(error)) => {
            return Err(PrivateFileError::Io(format!(
                "{}: {}",
                parts.dir.display(),
                io::Error::from(error)
            )));
        }
    };
    let raw = match read_private_at(&dir_fd, parts.file_name, our_uid, spec) {
        Ok(raw) => raw,
        Err(ReadAtError::NotFound) => {
            return match written {
                None => Ok(()),
                Some(_) => Err(PrivateFileError::Changed(left(
                    path,
                    "it changed since luned read it",
                ))),
            };
        }
        Err(ReadAtError::NotRegularFile) => {
            return Err(PrivateFileError::Changed(left(
                path,
                "it is not a regular file",
            )));
        }
        Err(ReadAtError::WrongOwner) => {
            return Err(PrivateFileError::Changed(left(
                path,
                "it is owned by another user",
            )));
        }
        Err(ReadAtError::AccessibleToOthers) => {
            return Err(PrivateFileError::Changed(left(
                path,
                "it is accessible to other users",
            )));
        }
        Err(ReadAtError::Io(error)) => {
            return Err(PrivateFileError::Io(format!("{}: {error}", path.display())));
        }
    };
    let Some(expected) = written else {
        return Err(PrivateFileError::Changed(left(
            path,
            "it changed since luned read it",
        )));
    };
    if raw != expected {
        return Err(PrivateFileError::Changed(left(
            path,
            "it changed since luned read it",
        )));
    }
    Ok(())
}

pub(crate) fn read_private(path: &Path, spec: PrivateFileSpec) -> Result<Option<Vec<u8>>, String> {
    read_private_with_policy_for_uid(
        path,
        spec,
        ParentDirPolicy::Private0700,
        rustix::process::getuid().as_raw(),
    )
}

pub(crate) fn read_private_in_standard_dir(
    path: &Path,
    spec: PrivateFileSpec,
) -> Result<Option<Vec<u8>>, String> {
    read_private_with_policy_for_uid(
        path,
        spec,
        ParentDirPolicy::Standard,
        rustix::process::getuid().as_raw(),
    )
}

fn read_private_with_policy_for_uid(
    path: &Path,
    spec: PrivateFileSpec,
    policy: ParentDirPolicy,
    our_uid: u32,
) -> Result<Option<Vec<u8>>, String> {
    let parts = split_private_path(path, spec.label())?;
    let dir_fd = match open_dir(parts.dir, policy, our_uid) {
        Ok(fd) => fd,
        Err(OpenDirError::NotFound) => return Ok(None),
        Err(OpenDirError::NotPrivate) => {
            return Err(format!(
                "{} is not a private 0700 directory owned by this user",
                parts.dir.display()
            ));
        }
        Err(OpenDirError::Io(error)) => {
            return Err(format!(
                "{}: {}",
                parts.dir.display(),
                io::Error::from(error)
            ));
        }
    };
    let raw = match read_private_at(&dir_fd, parts.file_name, our_uid, spec) {
        Ok(raw) => raw,
        Err(ReadAtError::NotFound) => return Ok(None),
        Err(ReadAtError::NotRegularFile) => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Err(ReadAtError::WrongOwner) => {
            return Err(format!("{} is owned by another user", path.display()));
        }
        Err(ReadAtError::AccessibleToOthers) => {
            return Err(format!("{} is accessible to other users", path.display()));
        }
        Err(ReadAtError::Io(error)) => {
            return Err(format!("{}: {error}", path.display()));
        }
    };
    if raw.len() > spec.bytes_max() {
        return Err(format!(
            "{} exceeds {} bytes",
            path.display(),
            spec.bytes_max()
        ));
    }
    assert!(raw.len() <= spec.bytes_max());
    Ok(Some(raw))
}

pub(crate) fn write_private(path: &Path, payload: &[u8], spec: PrivateFileSpec) -> io::Result<()> {
    write_private_with_policy(
        path,
        payload,
        spec,
        ParentDirPolicy::Private0700,
        WriteDurability::Durable,
    )
}

pub(crate) fn write_private_in_standard_dir(
    path: &Path,
    payload: &[u8],
    spec: PrivateFileSpec,
    durability: WriteDurability,
) -> io::Result<()> {
    write_private_with_policy(path, payload, spec, ParentDirPolicy::Standard, durability)
}

fn write_private_with_policy(
    path: &Path,
    payload: &[u8],
    spec: PrivateFileSpec,
    policy: ParentDirPolicy,
    durability: WriteDurability,
) -> io::Result<()> {
    let parts = split_private_path(path, spec.label()).map_err(io::Error::other)?;
    if payload.len() > spec.bytes_max() {
        return Err(io::Error::other(format!(
            "{} payload is {} bytes, over {}",
            spec.label(),
            payload.len(),
            spec.bytes_max()
        )));
    }
    assert!(payload.len() <= spec.bytes_max());
    match policy {
        ParentDirPolicy::Private0700 => {
            if let Some(parent) = parts
                .dir
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::create_dir_all(parent)?;
            }
            match DirBuilder::new().mode(0o700).create(parts.dir) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        ParentDirPolicy::Standard => {
            fs::create_dir_all(parts.dir)?;
        }
    }
    let our_uid = rustix::process::getuid().as_raw();
    let dir_fd = match open_dir(parts.dir, policy, our_uid) {
        Ok(fd) => fd,
        Err(OpenDirError::NotFound) => return Err(io::Error::from(ErrorKind::NotFound)),
        Err(OpenDirError::NotPrivate) => {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "{} is not a private 0700 directory owned by this user",
                    parts.dir.display()
                ),
            ));
        }
        Err(OpenDirError::Io(error)) => return Err(io::Error::from(error)),
    };
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{}.{}.{seq}.tmp", spec.temp_prefix(), std::process::id());
    assert_ne!(OsStr::new(&tmp_name), parts.file_name);
    let tmp_fd = rustix::fs::openat(
        &dir_fd,
        &tmp_name,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(io::Error::from)?;
    let mut file = File::from(tmp_fd);
    let wrote = match durability {
        WriteDurability::Durable => file.write_all(payload).and_then(|()| file.sync_all()),
        WriteDurability::Ephemeral => file.write_all(payload).and_then(|()| file.flush()),
    };
    drop(file);
    if let Err(error) = wrote {
        remove_temp_file(&dir_fd, parts.dir, &tmp_name);
        return Err(error);
    }
    if let Err(error) = rustix::fs::renameat(&dir_fd, &tmp_name, &dir_fd, parts.file_name) {
        remove_temp_file(&dir_fd, parts.dir, &tmp_name);
        return Err(io::Error::from(error));
    }
    if durability == WriteDurability::Durable
        && let Err(error) = rustix::fs::fsync(&dir_fd)
    {
        log::say(&format!(
            "{}: {}, and so a crash may take back the change kept",
            parts.dir.display(),
            io::Error::from(error)
        ));
    }
    Ok(())
}

fn remove_temp_file(dir_fd: &OwnedFd, dir: &Path, tmp_name: &str) {
    assert_ne!(tmp_name, "");
    match rustix::fs::unlinkat(dir_fd, tmp_name, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => {}
        Err(error) => log::say(&format!(
            "{}: cleanup failed: {}",
            dir.join(tmp_name).display(),
            io::Error::from(error)
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    const SPEC: PrivateFileSpec = PrivateFileSpec::new("test store", ".test", 32);

    #[test]
    fn worktrees_folder_uses_xdg_data_home_or_home_and_refuses_relative() {
        assert_eq!(
            worktrees_folder_in(
                Some(OsString::from("/data/home")),
                Some(OsString::from("/home/user")),
            ),
            Ok(PathBuf::from("/data/home/lune/worktrees"))
        );
        assert_eq!(
            worktrees_folder_in(None, Some(OsString::from("/home/user"))),
            Ok(PathBuf::from("/home/user/.local/share/lune/worktrees"))
        );
        assert_eq!(
            worktrees_folder_in(
                Some(OsString::from("relative/data")),
                Some(OsString::from("/home/user")),
            ),
            Ok(PathBuf::from("/home/user/.local/share/lune/worktrees"))
        );
        assert_eq!(
            worktrees_folder_in(
                Some(OsString::from("relative/data")),
                Some(OsString::from("relative/home")),
            ),
            Err(DataUnset)
        );
        assert_eq!(worktrees_folder_in(None, None), Err(DataUnset));
    }

    #[test]
    fn write_read_check_and_remove_private_round_trip() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("private").join("data.json");

        assert_eq!(read_private(&file, SPEC).unwrap(), None);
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

        assert_eq!(read_private(&file, SPEC).unwrap(), Some(payload.to_vec()));
        assert_eq!(check_unchanged(&file, Some(payload), SPEC), Ok(()));

        let err = check_unchanged(&file, Some(b"other"), SPEC).unwrap_err();
        assert!(
            matches!(err, PrivateFileError::Changed(why) if why.contains("changed since luned read it"))
        );

        assert_eq!(remove_private(&file), Ok(()));
        assert_eq!(read_private(&file, SPEC).unwrap(), None);
    }

    #[test]
    fn private_file_enforces_size_limit_and_permissions() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("private").join("data.json");

        let oversized = vec![b'x'; SPEC.bytes_max() + 1];
        let err = write_private(&file, &oversized, SPEC).unwrap_err();
        assert!(
            err.to_string()
                .contains("test store payload is 33 bytes, over 32")
        );
        assert!(
            !file.parent().unwrap().exists(),
            "rejected oversized write must not create parent directory"
        );

        DirBuilder::new()
            .mode(0o700)
            .create(file.parent().unwrap())
            .unwrap();
        fs::write(&file, &oversized).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let err = read_private(&file, SPEC).unwrap_err();
        assert!(err.contains("exceeds 32 bytes"), "{err}");

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let err = read_private(&file, SPEC).unwrap_err();
        assert!(err.contains("accessible to other users"), "{err}");
    }

    #[test]
    fn private_file_refuses_symlinks_and_fifos_without_blocking() {
        let scratch = tempfile::tempdir().unwrap();
        let real_dir = scratch.path().join("real");
        DirBuilder::new().mode(0o700).create(&real_dir).unwrap();
        let real_file = real_dir.join("data.json");
        write_private(&real_file, b"kept", SPEC).unwrap();

        let link_dir = scratch.path().join("link_dir");
        symlink(&real_dir, &link_dir).unwrap();
        let through_link_dir = link_dir.join("data.json");

        assert!(
            read_private(&through_link_dir, SPEC)
                .unwrap_err()
                .contains("not a private 0700 directory")
        );
        assert!(matches!(
            check_unchanged(&through_link_dir, Some(b"kept"), SPEC),
            Err(PrivateFileError::Io(why)) if why.contains("not a private 0700 directory")
        ));
        assert_eq!(
            write_private(&through_link_dir, b"new", SPEC)
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
        assert!(
            remove_private(&through_link_dir)
                .unwrap_err()
                .contains("is not a directory owned by this user")
        );
        assert_eq!(fs::read(&real_file).unwrap(), b"kept");

        let dangling_dir = scratch.path().join("dangling_dir");
        symlink(scratch.path().join("missing"), &dangling_dir).unwrap();
        let through_dangling = dangling_dir.join("data.json");
        assert!(
            read_private(&through_dangling, SPEC)
                .unwrap_err()
                .contains("not a private 0700 directory")
        );
        assert!(matches!(
            check_unchanged(&through_dangling, None, SPEC),
            Err(PrivateFileError::Io(why)) if why.contains("not a private 0700 directory")
        ));
        assert!(
            remove_private(&through_dangling)
                .unwrap_err()
                .contains("is not a directory owned by this user")
        );

        let link_file = real_dir.join("link.json");
        symlink(&real_file, &link_file).unwrap();
        assert!(
            read_private(&link_file, SPEC)
                .unwrap_err()
                .contains("is not a regular file")
        );
        assert!(matches!(
            check_unchanged(&link_file, Some(b"kept"), SPEC),
            Err(PrivateFileError::Changed(why)) if why.contains("is not a regular file")
        ));

        let fifo = real_dir.join("pipe.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            read_private(&fifo, SPEC)
                .unwrap_err()
                .contains("is not a regular file")
        );
        assert!(matches!(
            check_unchanged(&fifo, Some(b"kept"), SPEC),
            Err(PrivateFileError::Changed(why)) if why.contains("is not a regular file")
        ));
    }

    #[test]
    fn private_file_rejects_paths_without_parent_or_file_name() {
        for bad in [Path::new("data.json"), Path::new("/tmp/dir/..")] {
            assert!(read_private(bad, SPEC).is_err(), "{}", bad.display());
            assert!(
                matches!(
                    check_unchanged(bad, None, SPEC),
                    Err(PrivateFileError::Io(_))
                ),
                "{}",
                bad.display()
            );
            assert!(
                write_private(bad, b"ok", SPEC).is_err(),
                "{}",
                bad.display()
            );
            assert!(remove_private(bad).is_err(), "{}", bad.display());
        }
    }

    #[test]
    fn private_file_spec_rejects_illegal_configurations() {
        let cases = [
            ("", ".test", 32),
            ("test store", "", 32),
            ("test store", "../escape", 32),
            ("test store", "a/b", 32),
            ("test store", "bad\0prefix", 32),
            ("test store", ".test", 0),
            ("test store", ".test", usize::MAX),
        ];
        for (label, prefix, bytes_max) in cases {
            assert!(
                std::panic::catch_unwind(|| PrivateFileSpec::new(label, prefix, bytes_max))
                    .is_err(),
                "expected panic for ({label:?}, {prefix:?}, {bytes_max})"
            );
        }
    }

    #[test]
    fn standard_dir_supports_0755_parent_with_durable_and_ephemeral_0600_writes() {
        let scratch = tempfile::tempdir().unwrap();
        let standard_dir = scratch.path().join("state");
        fs::create_dir(&standard_dir).unwrap();
        fs::set_permissions(&standard_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let durable_file = standard_dir.join("durable.json");
        assert_eq!(
            read_private_in_standard_dir(&durable_file, SPEC).unwrap(),
            None
        );

        write_private_in_standard_dir(
            &durable_file,
            br#"{"durable":true}"#,
            SPEC,
            WriteDurability::Durable,
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&standard_dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(&durable_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            read_private_in_standard_dir(&durable_file, SPEC).unwrap(),
            Some(br#"{"durable":true}"#.to_vec())
        );

        let ephemeral_file = standard_dir.join("ephemeral.json");
        write_private_in_standard_dir(
            &ephemeral_file,
            br#"{"ephemeral":true}"#,
            SPEC,
            WriteDurability::Ephemeral,
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&ephemeral_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            read_private_in_standard_dir(&ephemeral_file, SPEC).unwrap(),
            Some(br#"{"ephemeral":true}"#.to_vec())
        );
    }

    #[test]
    fn standard_dir_rejects_symlinks_fifos_wrong_owner_wide_modes_and_oversized_files() {
        let scratch = tempfile::tempdir().unwrap();
        let standard_dir = scratch.path().join("state");
        fs::create_dir(&standard_dir).unwrap();
        fs::set_permissions(&standard_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let file = standard_dir.join("data.json");
        write_private_in_standard_dir(&file, b"kept", SPEC, WriteDurability::Durable).unwrap();

        let wrong_uid = rustix::process::getuid().as_raw().wrapping_add(1);
        let err =
            read_private_with_policy_for_uid(&file, SPEC, ParentDirPolicy::Standard, wrong_uid)
                .unwrap_err();
        assert!(err.contains("owned by another user"), "{err}");

        let wide_file = standard_dir.join("wide.json");
        fs::write(&wide_file, b"wide").unwrap();
        fs::set_permissions(&wide_file, fs::Permissions::from_mode(0o644)).unwrap();
        let err = read_private_in_standard_dir(&wide_file, SPEC).unwrap_err();
        assert!(err.contains("accessible to other users"), "{err}");

        let oversized = vec![b'x'; SPEC.bytes_max() + 1];
        let oversized_file = standard_dir.join("oversized.json");
        fs::write(&oversized_file, &oversized).unwrap();
        fs::set_permissions(&oversized_file, fs::Permissions::from_mode(0o600)).unwrap();
        let err = read_private_in_standard_dir(&oversized_file, SPEC).unwrap_err();
        assert!(err.contains("exceeds 32 bytes"), "{err}");
        let err = write_private_in_standard_dir(
            &oversized_file,
            &oversized,
            SPEC,
            WriteDurability::Durable,
        )
        .unwrap_err();
        assert!(err.to_string().contains("over 32"), "{err}");

        let link_file = standard_dir.join("link.json");
        symlink(&file, &link_file).unwrap();
        let err = read_private_in_standard_dir(&link_file, SPEC).unwrap_err();
        assert!(err.contains("is not a regular file"), "{err}");

        let fifo = standard_dir.join("pipe.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let err = read_private_in_standard_dir(&fifo, SPEC).unwrap_err();
        assert!(err.contains("is not a regular file"), "{err}");
    }

    #[test]
    fn standard_dir_follows_a_symlinked_parent_and_keeps_the_link() {
        let scratch = tempfile::tempdir().unwrap();
        let real_dir = scratch.path().join("dotfiles");
        fs::create_dir(&real_dir).unwrap();
        fs::set_permissions(&real_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let link_dir = scratch.path().join("lune");
        symlink(&real_dir, &link_dir).unwrap();
        let through_link = link_dir.join("data.json");

        for durability in [WriteDurability::Durable, WriteDurability::Ephemeral] {
            let payload = format!("{durability:?}");
            write_private_in_standard_dir(&through_link, payload.as_bytes(), SPEC, durability)
                .unwrap();
            assert_eq!(
                fs::read(real_dir.join("data.json")).unwrap(),
                payload.as_bytes()
            );
            assert_eq!(
                read_private_in_standard_dir(&through_link, SPEC).unwrap(),
                Some(payload.into_bytes())
            );
        }
        assert!(fs::symlink_metadata(&link_dir).unwrap().is_symlink());
    }
}

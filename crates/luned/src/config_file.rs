use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use rustix::fs::OFlags;

pub(crate) const CONFIG_BYTES_MAX: usize = 1024 * 1024;

const _: () = assert!(CONFIG_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigStamp {
    dev: u64,
    ino: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
    len: u64,
    mode: u32,
    uid: u32,
}

impl ConfigStamp {
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
            len: meta.len(),
            mode: meta.mode(),
            uid: meta.uid(),
        }
    }
}

#[must_use]
pub(crate) fn stamp_of(path: &Path) -> Option<ConfigStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(ConfigStamp::from_metadata(&meta))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerPolicy {
    CurrentUserOrRoot,
    CurrentUserOnly,
}

impl OwnerPolicy {
    pub(crate) const fn allows(self, owner: u32, current_uid: u32) -> bool {
        match self {
            Self::CurrentUserOrRoot => owner == current_uid || owner == 0,
            Self::CurrentUserOnly => owner == current_uid,
        }
    }
}

#[derive(Debug)]
pub(crate) enum ReadError {
    Open(io::Error),
    Stat(io::Error),
    NotRegularFile,
    WrongOwner { owner: u32 },
    WritableByOthers,
    Read(io::Error),
    TooLarge { limit: usize },
    InvalidUtf8(FromUtf8Error),
}

impl ReadError {
    pub(crate) fn format_with_path(&self, path: &Path) -> String {
        match self {
            Self::Open(error) | Self::Stat(error) | Self::Read(error) => {
                format!("{}: {error}", path.display())
            }
            Self::NotRegularFile => format!("{} is not a regular file", path.display()),
            Self::WrongOwner { owner } => {
                format!("{} is owned by another user (uid {owner})", path.display())
            }
            Self::WritableByOthers => {
                format!("{} is writable by group or others", path.display())
            }
            Self::TooLarge { limit } => format!("{} exceeds {limit} bytes", path.display()),
            Self::InvalidUtf8(_) => format!("{} is not valid UTF-8", path.display()),
        }
    }

    pub(crate) fn format_reason(&self) -> String {
        match self {
            Self::Open(error) => format!("could not open: {error}"),
            Self::Stat(error) => format!("could not stat: {error}"),
            Self::NotRegularFile => "config path is not a regular file".to_owned(),
            Self::WrongOwner { .. } => "config file is not owned by the current user".to_owned(),
            Self::WritableByOthers => "config file must not be group- or world-writable".to_owned(),
            Self::Read(error) => format!("could not read: {error}"),
            Self::TooLarge { limit } => format!("exceeds {limit} bytes"),
            Self::InvalidUtf8(error) => format!("not valid UTF-8: {error}"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct StampedRead {
    pub(crate) content: String,
    pub(crate) stamp: ConfigStamp,
}

#[derive(Debug)]
pub(crate) struct StampedReadError {
    pub(crate) error: ReadError,
    pub(crate) stamp: Option<ConfigStamp>,
}

#[must_use]
pub(crate) fn config_root() -> Option<PathBuf> {
    let xdg = env::var_os("XDG_CONFIG_HOME");
    let home = env::var_os("HOME");
    config_root_from(xdg.as_deref(), home.as_deref())
}

fn config_root_from(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    let abs = |value: Option<&OsStr>| value.map(PathBuf::from).filter(|path| path.is_absolute());
    let dir = abs(xdg).or_else(|| abs(home).map(|home_dir| home_dir.join(".config")))?;
    Some(dir.join("lune"))
}

#[must_use]
pub(crate) fn config_path() -> Option<PathBuf> {
    Some(config_root()?.join("config.toml"))
}

#[cfg(test)]
fn config_path_from(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    Some(config_root_from(xdg, home)?.join("config.toml"))
}

pub(crate) fn read_bounded_file(
    path: &Path,
    policy: OwnerPolicy,
    bytes_max: usize,
) -> Result<Option<String>, ReadError> {
    let uid = rustix::process::getuid().as_raw();
    read_file_with_stamp_for_uid(path, policy, bytes_max, uid)
        .map(|found| found.map(|read| read.content))
        .map_err(|failed| failed.error)
}

pub(crate) fn read_config_file(
    path: &Path,
    policy: OwnerPolicy,
) -> Result<Option<String>, ReadError> {
    read_bounded_file(path, policy, CONFIG_BYTES_MAX)
}

pub(crate) fn read_config_file_with_stamp(
    path: &Path,
    policy: OwnerPolicy,
) -> Result<Option<StampedRead>, StampedReadError> {
    let uid = rustix::process::getuid().as_raw();
    read_file_with_stamp_for_uid(path, policy, CONFIG_BYTES_MAX, uid)
}

#[cfg(test)]
fn read_config_file_for_uid(
    path: &Path,
    policy: OwnerPolicy,
    current_uid: u32,
) -> Result<Option<String>, ReadError> {
    read_file_with_stamp_for_uid(path, policy, CONFIG_BYTES_MAX, current_uid)
        .map(|found| found.map(|read| read.content))
        .map_err(|failed| failed.error)
}

fn open_without_waiting(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NONBLOCK.bits().cast_signed())
        .open(path)
}

fn read_file_with_stamp_for_uid(
    path: &Path,
    policy: OwnerPolicy,
    bytes_max: usize,
    current_uid: u32,
) -> Result<Option<StampedRead>, StampedReadError> {
    assert!(bytes_max > 0);
    let file = match open_without_waiting(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(StampedReadError {
                error: ReadError::Open(error),
                stamp: stamp_of(path),
            });
        }
    };
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(error) => {
            return Err(StampedReadError {
                error: ReadError::Stat(error),
                stamp: None,
            });
        }
    };
    let stamp = ConfigStamp::from_metadata(&meta);
    if !meta.is_file() {
        return Err(StampedReadError {
            error: ReadError::NotRegularFile,
            stamp: Some(stamp),
        });
    }
    let owner = meta.uid();
    if !policy.allows(owner, current_uid) {
        return Err(StampedReadError {
            error: ReadError::WrongOwner { owner },
            stamp: Some(stamp),
        });
    }
    if meta.mode() & 0o022 != 0 {
        return Err(StampedReadError {
            error: ReadError::WritableByOthers,
            stamp: Some(stamp),
        });
    }
    let limit = u64::try_from(bytes_max)
        .expect("byte limit fits u64")
        .checked_add(1)
        .expect("byte limit + 1 fits u64");
    let mut bytes = Vec::new();
    if let Err(error) = file.take(limit).read_to_end(&mut bytes) {
        return Err(StampedReadError {
            error: ReadError::Read(error),
            stamp: Some(stamp),
        });
    }
    if bytes.len() > bytes_max {
        return Err(StampedReadError {
            error: ReadError::TooLarge { limit: bytes_max },
            stamp: Some(stamp),
        });
    }
    assert!(bytes.len() <= bytes_max);
    match String::from_utf8(bytes) {
        Ok(content) => Ok(Some(StampedRead { content, stamp })),
        Err(error) => Err(StampedReadError {
            error: ReadError::InvalidUtf8(error),
            stamp: Some(stamp),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn config_root_prefers_absolute_xdg_and_falls_back_to_absolute_home() {
        assert_eq!(
            config_root_from(Some(OsStr::new("/xdg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/xdg/lune"))
        );
        assert_eq!(
            config_root_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/lune"))
        );
        assert_eq!(
            config_root_from(None, Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/lune"))
        );
        assert_eq!(config_root_from(None, Some(OsStr::new("relative"))), None);
        assert_eq!(config_root_from(None, None), None);
    }

    #[test]
    fn config_path_prefers_absolute_xdg_and_falls_back_to_absolute_home() {
        assert_eq!(
            config_path_from(Some(OsStr::new("/xdg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/xdg/lune/config.toml"))
        );
        assert_eq!(
            config_path_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/lune/config.toml"))
        );
        assert_eq!(
            config_path_from(None, Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/lune/config.toml"))
        );
        assert_eq!(config_path_from(None, Some(OsStr::new("relative"))), None);
        assert_eq!(config_path_from(None, None), None);
    }

    #[test]
    fn missing_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.toml");
        assert!(
            read_config_file(&path, OwnerPolicy::CurrentUserOrRoot)
                .unwrap()
                .is_none()
        );
        assert!(
            read_config_file(&path, OwnerPolicy::CurrentUserOnly)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn non_regular_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_config_file(dir.path(), OwnerPolicy::CurrentUserOrRoot).unwrap_err();
        assert!(matches!(err, ReadError::NotRegularFile));
        assert_eq!(
            err.format_with_path(dir.path()),
            format!("{} is not a regular file", dir.path().display())
        );
        assert_eq!(err.format_reason(), "config path is not a regular file");
    }

    #[test]
    fn a_pipe_with_no_writer_is_rejected_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());

        let failed = read_config_file_with_stamp(&path, OwnerPolicy::CurrentUserOnly).unwrap_err();
        assert!(matches!(failed.error, ReadError::NotRegularFile));
        assert_eq!(failed.stamp, stamp_of(&path));
        assert!(failed.stamp.is_some());
    }

    #[test]
    fn rejects_group_or_world_writable_and_accepts_private_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "theme = \"dark\"\n").unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        let err = read_config_file(&path, OwnerPolicy::CurrentUserOrRoot).unwrap_err();
        assert!(matches!(err, ReadError::WritableByOthers));
        assert_eq!(
            err.format_with_path(&path),
            format!("{} is writable by group or others", path.display())
        );
        assert_eq!(
            err.format_reason(),
            "config file must not be group- or world-writable"
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_config_file(&path, OwnerPolicy::CurrentUserOnly).unwrap(),
            Some("theme = \"dark\"\n".to_owned())
        );
    }

    #[test]
    fn enforces_one_mib_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let exact = "a".repeat(CONFIG_BYTES_MAX);
        fs::write(&path, &exact).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_config_file(&path, OwnerPolicy::CurrentUserOrRoot).unwrap(),
            Some(exact)
        );

        let oversized = vec![b'a'; CONFIG_BYTES_MAX + 1];
        fs::write(&path, oversized).unwrap();
        let err = read_config_file(&path, OwnerPolicy::CurrentUserOnly).unwrap_err();
        assert!(matches!(
            err,
            ReadError::TooLarge {
                limit: CONFIG_BYTES_MAX
            }
        ));
        assert_eq!(
            err.format_with_path(&path),
            format!("{} exceeds {CONFIG_BYTES_MAX} bytes", path.display())
        );
        assert_eq!(
            err.format_reason(),
            format!("exceeds {CONFIG_BYTES_MAX} bytes")
        );
    }

    #[test]
    fn enforces_custom_byte_limit_on_bounded_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brief.md");
        let custom_limit = 16;

        let exact = "b".repeat(custom_limit);
        fs::write(&path, &exact).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_bounded_file(&path, OwnerPolicy::CurrentUserOrRoot, custom_limit).unwrap(),
            Some(exact)
        );

        let oversized = vec![b'b'; custom_limit + 1];
        fs::write(&path, oversized).unwrap();
        let err =
            read_bounded_file(&path, OwnerPolicy::CurrentUserOrRoot, custom_limit).unwrap_err();
        assert!(matches!(err, ReadError::TooLarge { limit } if limit == custom_limit));
        assert_eq!(
            err.format_with_path(&path),
            format!("{} exceeds {custom_limit} bytes", path.display())
        );
        assert_eq!(err.format_reason(), format!("exceeds {custom_limit} bytes"));
    }

    #[test]
    fn rejects_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, [0xff, 0xfe, 0xfd]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let err = read_config_file(&path, OwnerPolicy::CurrentUserOrRoot).unwrap_err();
        assert!(matches!(err, ReadError::InvalidUtf8(_)));
        assert_eq!(
            err.format_with_path(&path),
            format!("{} is not valid UTF-8", path.display())
        );
        assert!(err.format_reason().starts_with("not valid UTF-8: "));
    }

    #[test]
    fn ownership_policies_enforce_root_and_other_user_rules() {
        assert!(OwnerPolicy::CurrentUserOrRoot.allows(1000, 1000));
        assert!(OwnerPolicy::CurrentUserOrRoot.allows(0, 1000));
        assert!(!OwnerPolicy::CurrentUserOrRoot.allows(2000, 1000));

        assert!(OwnerPolicy::CurrentUserOnly.allows(1000, 1000));
        assert!(!OwnerPolicy::CurrentUserOnly.allows(0, 1000));
        assert!(!OwnerPolicy::CurrentUserOnly.allows(2000, 1000));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "ok = true\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let owner = fs::metadata(&path).unwrap().uid();
        let other_uid = owner.wrapping_add(1).max(1);

        assert_eq!(
            read_config_file_for_uid(&path, OwnerPolicy::CurrentUserOnly, owner).unwrap(),
            Some("ok = true\n".to_owned())
        );
        assert_eq!(
            read_config_file_for_uid(&path, OwnerPolicy::CurrentUserOrRoot, owner).unwrap(),
            Some("ok = true\n".to_owned())
        );

        let err =
            read_config_file_for_uid(&path, OwnerPolicy::CurrentUserOnly, other_uid).unwrap_err();
        assert!(matches!(err, ReadError::WrongOwner { owner: seen } if seen == owner));
        assert_eq!(
            err.format_with_path(&path),
            format!("{} is owned by another user (uid {owner})", path.display())
        );
        assert_eq!(
            err.format_reason(),
            "config file is not owned by the current user"
        );

        if owner != 0 {
            let err = read_config_file_for_uid(&path, OwnerPolicy::CurrentUserOrRoot, other_uid)
                .unwrap_err();
            assert!(matches!(err, ReadError::WrongOwner { owner: seen } if seen == owner));
        }

        let root_file = Path::new("/etc/hosts");
        if let Ok(meta) = fs::metadata(root_file)
            && meta.is_file()
            && meta.uid() == 0
            && meta.mode() & 0o022 == 0
            && usize::try_from(meta.len()).is_ok_and(|len| len <= CONFIG_BYTES_MAX)
        {
            assert!(
                read_config_file_for_uid(root_file, OwnerPolicy::CurrentUserOrRoot, 1000)
                    .unwrap()
                    .is_some()
            );
            let err = read_config_file_for_uid(root_file, OwnerPolicy::CurrentUserOnly, 1000)
                .unwrap_err();
            assert!(matches!(err, ReadError::WrongOwner { owner: 0 }));
        }
    }
}

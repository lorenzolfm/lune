use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::socket::{self, Bound};

pub const ANOTHER_RUNS: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claimant {
    Luned,
    LuneMux,
}

impl Claimant {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Claimant::Luned => "luned",
            Claimant::LuneMux => "lune-mux",
        }
    }

    #[must_use]
    pub const fn socket(self) -> &'static str {
        match self {
            Claimant::Luned => "luned.sock",
            Claimant::LuneMux => "mux.sock",
        }
    }

    #[must_use]
    pub const fn lock(self) -> &'static str {
        match self {
            Claimant::Luned => "luned.lock",
            Claimant::LuneMux => "mux.lock",
        }
    }
}

#[derive(Debug)]
pub enum Refusal {
    NotYours(PathBuf),
    Open(PathBuf),
    Running { claimant: Claimant, folder: PathBuf },
    Io(PathBuf, io::Error),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotYours(folder) => {
                write!(f, "{} is not a folder of yours alone", folder.display())
            }
            Refusal::Open(folder) => write!(f, "{} is open to other users", folder.display()),
            Refusal::Running { claimant, folder } => {
                let (claimant, folder) = (claimant.name(), folder.display());
                write!(f, "another {claimant} already runs in {folder}")
            }
            Refusal::Io(path, error) => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for Refusal {}

pub struct Claim {
    folder: PathBuf,
    socket: PathBuf,
    _lock: File,
}

impl Claim {
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn bind(&self) -> io::Result<(UnixListener, Bound)> {
        socket::bind(&self.socket)
    }
}

pub fn make(path: &Path, uid: u32) -> Result<PathBuf, Refusal> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Refusal::Io(path.to_owned(), error)),
    }
    check(path, uid)
}

pub fn check(folder: &Path, uid: u32) -> Result<PathBuf, Refusal> {
    let found = fs::symlink_metadata(folder);
    let found = found.map_err(|error| Refusal::Io(folder.to_owned(), error))?;
    if !found.is_dir() {
        return Err(Refusal::NotYours(folder.to_owned()));
    }
    if found.uid() != uid {
        return Err(Refusal::NotYours(folder.to_owned()));
    }
    if found.mode() & 0o077 != 0 {
        return Err(Refusal::Open(folder.to_owned()));
    }
    let real = fs::canonicalize(folder).map_err(|error| Refusal::Io(folder.to_owned(), error))?;
    let checked = fs::symlink_metadata(&real).map_err(|error| Refusal::Io(real.clone(), error))?;
    if !checked.is_dir()
        || checked.dev() != found.dev()
        || checked.ino() != found.ino()
        || checked.uid() != uid
        || checked.mode() & 0o077 != 0
    {
        return Err(Refusal::NotYours(folder.to_owned()));
    }
    assert!(
        real.is_absolute(),
        "a checked folder is absolute: {}",
        real.display()
    );
    Ok(real)
}

pub fn claim(path: &Path, uid: u32, claimant: Claimant) -> Result<Claim, Refusal> {
    let folder = make(path, uid)?;
    let lock_path = folder.join(claimant.lock());
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|error| Refusal::Io(lock_path.clone(), error))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(Refusal::Running { claimant, folder });
        }
        Err(TryLockError::Error(error)) => return Err(Refusal::Io(lock_path, error)),
    }
    let socket = folder.join(claimant.socket());
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Refusal::Io(socket, error)),
    }
    Ok(Claim {
        folder,
        socket,
        _lock: lock,
    })
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("lune-protocol-folder-{label}-{pid}-{n}"));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn uid(&self) -> u32 {
            fs::metadata(&self.path).expect("temp dir metadata").uid()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn make_and_check_create_private_canonical_folder() {
        let root = TempDir::new("make");
        let uid = root.uid();
        let target = root.path().join("runtime");

        let made = make(&target, uid).expect("make creates folder");
        assert!(made.is_absolute());
        assert_eq!(made, fs::canonicalize(&target).expect("canonical path"));

        let meta = fs::symlink_metadata(&made).expect("folder metadata");
        assert_eq!(meta.mode() & 0o777, 0o700);
        assert_eq!(check(&target, uid).expect("check succeeds"), made);
    }

    #[test]
    fn check_refuses_symlink_file_wrong_uid_and_open_permissions() {
        let root = TempDir::new("refuse");
        let uid = root.uid();

        let target = root.path().join("real");
        make(&target, uid).expect("make target");
        let linked = root.path().join("linked");
        symlink(&target, &linked).expect("create symlink");
        assert!(matches!(
            check(&linked, uid),
            Err(Refusal::NotYours(path)) if path == linked
        ));

        let file = root.path().join("regular");
        fs::write(&file, b"x").expect("write regular file");
        assert!(matches!(
            check(&file, uid),
            Err(Refusal::NotYours(path)) if path == file
        ));

        let other_uid = uid.wrapping_add(1);
        assert!(matches!(
            check(&target, other_uid),
            Err(Refusal::NotYours(path)) if path == target
        ));

        let open = root.path().join("open");
        fs::create_dir(&open).expect("create open dir");
        fs::set_permissions(&open, Permissions::from_mode(0o755)).expect("chmod 0o755");
        assert!(matches!(
            check(&open, uid),
            Err(Refusal::Open(path)) if path == open
        ));
    }

    #[test]
    fn claim_sets_lock_mode_removes_stale_socket_and_detects_running_daemon() {
        let root = TempDir::new("claim");
        let uid = root.uid();
        let dir = root.path().join("lune");
        let made = make(&dir, uid).expect("make folder");

        let stale = made.join("mux.sock");
        fs::write(&stale, b"stale").expect("create stale socket placeholder");
        assert!(stale.exists());

        let held = claim(&dir, uid, Claimant::LuneMux).expect("first claim");
        assert_eq!(held.folder(), made.as_path());
        assert_eq!(held.socket(), made.join("mux.sock").as_path());
        assert!(!stale.exists(), "stale socket removed on claim");

        let lock_meta = fs::symlink_metadata(made.join("mux.lock")).expect("lock metadata");
        assert_eq!(lock_meta.mode() & 0o777, 0o600);

        let second = claim(&dir, uid, Claimant::LuneMux);
        let refusal = second.err().expect("second claim refused");
        assert_eq!(
            refusal.to_string(),
            format!("another lune-mux already runs in {}", made.display())
        );
        assert!(matches!(
            refusal,
            Refusal::Running {
                claimant: Claimant::LuneMux,
                ref folder,
            } if folder == &made
        ));

        let luned = claim(&dir, uid, Claimant::Luned).expect("luned claims beside lune-mux");
        assert_eq!(luned.socket(), made.join("luned.sock").as_path());
        assert!(made.join("luned.lock").exists());
        let refusal = claim(&dir, uid, Claimant::Luned).err();
        assert_eq!(
            refusal.expect("second luned refused").to_string(),
            format!("another luned already runs in {}", made.display())
        );

        let (_listener, bound) = held.bind().expect("bind claimed socket");
        assert_eq!(bound.socket(), held.socket());
        bound.unbind().expect("unbind socket");
        drop(held);

        let reclaimed = claim(&dir, uid, Claimant::LuneMux).expect("reclaim");
        assert_eq!(reclaimed.folder(), made.as_path());
    }
}

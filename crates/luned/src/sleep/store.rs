use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::agent::Harness;
use lune_domain::projects::{Id, VIEWS_MAX, ViewId};
use lune_protocol::said::Said;
use rustix::fs::{FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};

use crate::{log, state};

const DIR_NAME: &str = "sleep";

const FILE_NAME: &str = "views.json";

const STORE_VERSION: u32 = 1;

const STORE_BYTES_MAX: usize = 1024 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(STORE_BYTES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asleep {
    pub harness: Harness,
    pub topic: Option<Said>,
    pub since: SystemTime,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DiskHarness {
    ClaudeCode,
    Pi,
    Antigravity,
    Codex,
}

impl From<Harness> for DiskHarness {
    fn from(harness: Harness) -> Self {
        match harness {
            Harness::ClaudeCode => DiskHarness::ClaudeCode,
            Harness::Pi => DiskHarness::Pi,
            Harness::Antigravity => DiskHarness::Antigravity,
            Harness::Codex => DiskHarness::Codex,
        }
    }
}

impl From<DiskHarness> for Harness {
    fn from(harness: DiskHarness) -> Self {
        match harness {
            DiskHarness::ClaudeCode => Harness::ClaudeCode,
            DiskHarness::Pi => Harness::Pi,
            DiskHarness::Antigravity => Harness::Antigravity,
            DiskHarness::Codex => Harness::Codex,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskFile {
    version: u32,
    views: BTreeMap<String, DiskEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskEntry {
    harness: DiskHarness,
    topic: Option<String>,
    since_secs: u64,
    since_nanos: u32,
}

enum StoreState {
    #[cfg(test)]
    Memory(BTreeMap<ViewId, Asleep>),
    Kept {
        file: PathBuf,
        views: BTreeMap<ViewId, Asleep>,
        written: Option<Vec<u8>>,
    },
    Unkept(String),
}

enum PersistError {
    Changed(String),
    Io(String),
}

impl PersistError {
    fn into_string(self) -> String {
        match self {
            PersistError::Changed(why) | PersistError::Io(why) => why,
        }
    }
}

pub struct SleepStore {
    state: StoreState,
}

impl SleepStore {
    #[must_use]
    pub fn open(projects_kept: bool) -> (Self, Option<String>) {
        if !projects_kept {
            let why = "sleep store disabled: projects are unkept".to_owned();
            return (
                Self {
                    state: StoreState::Unkept(why.clone()),
                },
                Some(why),
            );
        }
        match state::folder() {
            Ok(dir) => Self::open_at(dir.join(DIR_NAME).join(FILE_NAME)),
            Err(unset) => {
                let why = format!("sleep store disabled: {unset}");
                (
                    Self {
                        state: StoreState::Unkept(why.clone()),
                    },
                    Some(why),
                )
            }
        }
    }

    #[must_use]
    pub fn open_at(path: PathBuf) -> (Self, Option<String>) {
        let uid = rustix::process::getuid().as_raw();
        match load_file(&path, uid) {
            Ok((views, warning, written)) => (
                Self {
                    state: StoreState::Kept {
                        file: path,
                        views,
                        written,
                    },
                },
                warning,
            ),
            Err(why) => (
                Self {
                    state: StoreState::Unkept(why.clone()),
                },
                Some(why),
            ),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            state: StoreState::Memory(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn unkept(&self) -> Option<&str> {
        match &self.state {
            StoreState::Unkept(why) => Some(why),
            StoreState::Kept { .. } => None,
            #[cfg(test)]
            StoreState::Memory(_) => None,
        }
    }

    #[must_use]
    pub fn get(&self, view: ViewId) -> Option<&Asleep> {
        self.views().and_then(|views| views.get(&view))
    }

    #[must_use]
    pub fn contains(&self, view: ViewId) -> bool {
        self.get(view).is_some()
    }

    fn views(&self) -> Option<&BTreeMap<ViewId, Asleep>> {
        match &self.state {
            StoreState::Kept { views, .. } => Some(views),
            #[cfg(test)]
            StoreState::Memory(views) => Some(views),
            StoreState::Unkept(_) => None,
        }
    }

    fn persist(&mut self, next: BTreeMap<ViewId, Asleep>) -> Result<(), PersistError> {
        assert!(next.len() <= VIEWS_MAX);
        let StoreState::Kept {
            file,
            views,
            written,
        } = &mut self.state
        else {
            unreachable!("only kept sleep stores persist");
        };
        assert!(views.len() <= VIEWS_MAX);
        match check_unchanged(file, written.as_deref()) {
            Ok(()) => {}
            Err(PersistError::Changed(why)) => {
                log::say(&why);
                self.state = StoreState::Unkept(why.clone());
                return Err(PersistError::Changed(why));
            }
            Err(PersistError::Io(why)) => return Err(PersistError::Io(why)),
        }
        let payload = write_file(file, &next)
            .map_err(|error| PersistError::Io(format!("{}: {error}", file.display())))?;
        assert!(payload.len() <= STORE_BYTES_MAX);
        *views = next;
        *written = Some(payload);
        assert!(views.len() <= VIEWS_MAX);
        assert!(written.is_some());
        Ok(())
    }

    pub fn insert(&mut self, view: ViewId, asleep: Asleep) -> Result<(), String> {
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(views) => {
                if views.get(&view) == Some(&asleep) {
                    return Ok(());
                }
                insert_bounded(views, view, asleep);
                return Ok(());
            }
            StoreState::Kept { views, .. } => {
                if views.get(&view) == Some(&asleep) {
                    return Ok(());
                }
                let mut next = views.clone();
                insert_bounded(&mut next, view, asleep);
                next
            }
        };
        self.persist(next).map_err(PersistError::into_string)
    }

    pub fn remove(&mut self, view: ViewId) -> Result<(), String> {
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(views) => {
                views.remove(&view);
                return Ok(());
            }
            StoreState::Kept { views, .. } => {
                if !views.contains_key(&view) {
                    return Ok(());
                }
                let mut next = views.clone();
                let removed = next.remove(&view);
                assert!(removed.is_some());
                next
            }
        };
        self.persist(next).map_err(PersistError::into_string)
    }

    pub fn remove_many(&mut self, target: &[ViewId]) -> Result<(), String> {
        assert!(target.len() <= VIEWS_MAX);
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(views) => {
                assert!(views.len() <= VIEWS_MAX);
                for view in target {
                    views.remove(view);
                }
                return Ok(());
            }
            StoreState::Kept { views, .. } => {
                assert!(views.len() <= VIEWS_MAX);
                if !target.iter().any(|view| views.contains_key(view)) {
                    return Ok(());
                }
                let mut next = views.clone();
                for view in target {
                    next.remove(view);
                }
                assert!(next.len() < views.len());
                next
            }
        };
        self.persist(next).map_err(PersistError::into_string)
    }

    pub fn retain_views(&mut self, live: &BTreeSet<ViewId>) -> Result<usize, String> {
        assert!(live.len() <= VIEWS_MAX);
        let (next, removed) = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(views) => {
                assert!(views.len() <= VIEWS_MAX);
                let before = views.len();
                views.retain(|id, _| live.contains(id));
                let removed = before - views.len();
                assert_eq!(views.len() + removed, before);
                return Ok(removed);
            }
            StoreState::Kept { views, .. } => {
                assert!(views.len() <= VIEWS_MAX);
                let removed = views.keys().filter(|id| !live.contains(id)).count();
                if removed == 0 {
                    return Ok(0);
                }
                let mut next = views.clone();
                next.retain(|id, _| live.contains(id));
                assert_eq!(next.len() + removed, views.len());
                (next, removed)
            }
        };
        self.persist(next).map_err(PersistError::into_string)?;
        Ok(removed)
    }
}

fn insert_bounded(views: &mut BTreeMap<ViewId, Asleep>, view: ViewId, asleep: Asleep) {
    assert!(views.len() <= VIEWS_MAX);
    let is_new = !views.contains_key(&view);
    if is_new && views.len() >= VIEWS_MAX {
        let oldest = views
            .iter()
            .min_by_key(|(id, entry)| (entry.since, *id))
            .map(|(&id, _)| id);
        if let Some(oldest) = oldest {
            let evicted = views.remove(&oldest);
            assert!(evicted.is_some());
            log::say(&format!(
                "sleep records: evicted oldest sleeping view {oldest} at cap {VIEWS_MAX}"
            ));
        }
    }
    if is_new {
        assert!(views.len() < VIEWS_MAX);
    }
    views.insert(view, asleep);
    assert!(views.len() <= VIEWS_MAX);
}

pub fn forget_in(state_dir: &Path) -> Result<(), String> {
    let file = state_dir.join(DIR_NAME).join(FILE_NAME);
    match fs::remove_file(&file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", file.display())),
    }
}

fn left(file: &Path, why: &str) -> String {
    format!("{}: {why}, and so it is left as it is", file.display())
}

fn check_unchanged(path: &Path, written: Option<&[u8]>) -> Result<(), PersistError> {
    let our_uid = rustix::process::getuid().as_raw();
    let dir = path
        .parent()
        .ok_or_else(|| PersistError::Io("sleep store has no parent".to_owned()))?;
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() || meta.uid() != our_uid || meta.mode() & 0o077 != 0 {
                return Err(PersistError::Io(format!(
                    "{}: {} is not a private 0700 directory owned by this user",
                    path.display(),
                    dir.display()
                )));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return match written {
                None => Ok(()),
                Some(_) => Err(PersistError::Changed(left(
                    path,
                    "it changed since luned read it",
                ))),
            };
        }
        Err(error) => {
            return Err(PersistError::Io(format!("{}: {error}", dir.display())));
        }
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => {
            return match written {
                None => Ok(()),
                Some(_) => Err(PersistError::Changed(left(
                    path,
                    "it changed since luned read it",
                ))),
            };
        }
        Err(rustix::io::Errno::LOOP) => {
            return Err(PersistError::Changed(left(
                path,
                "it is not a regular file",
            )));
        }
        Err(error) => {
            return Err(PersistError::Io(format!("{}: {error}", path.display())));
        }
    };
    let Some(expected) = written else {
        return Err(PersistError::Changed(left(
            path,
            "it changed since luned read it",
        )));
    };
    assert!(expected.len() <= STORE_BYTES_MAX);
    let stat = rustix::fs::fstat(&fd)
        .map_err(|error| PersistError::Io(format!("{}: {error}", path.display())))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(PersistError::Changed(left(
            path,
            "it is not a regular file",
        )));
    }
    if stat.st_uid != our_uid {
        return Err(PersistError::Changed(left(
            path,
            "it is owned by another user",
        )));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(PersistError::Changed(left(
            path,
            "it is accessible to other users",
        )));
    }
    let limit = u64::try_from(STORE_BYTES_MAX).expect("store limit fits u64");
    let mut raw = Vec::new();
    File::from(fd)
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(|error| PersistError::Io(format!("{}: {error}", path.display())))?;
    if raw != expected {
        return Err(PersistError::Changed(left(
            path,
            "it changed since luned read it",
        )));
    }
    Ok(())
}

type LoadedFile = (BTreeMap<ViewId, Asleep>, Option<String>, Option<Vec<u8>>);

fn load_file(path: &Path, our_uid: u32) -> Result<LoadedFile, String> {
    let Some(dir) = path.parent() else {
        return Err("sleep store path has no parent directory".to_owned());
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
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((BTreeMap::new(), None, None));
        }
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok((BTreeMap::new(), None, None)),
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
    let limit = u64::try_from(STORE_BYTES_MAX).expect("store limit fits u64");
    let mut raw = Vec::new();
    File::from(fd)
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if raw.len() > STORE_BYTES_MAX {
        return Err(format!(
            "{} exceeds {STORE_BYTES_MAX} bytes",
            path.display()
        ));
    }
    assert!(raw.len() <= STORE_BYTES_MAX);
    let disk: DiskFile =
        serde_json::from_slice(&raw).map_err(|error| format!("{}: {error}", path.display()))?;
    if disk.version != STORE_VERSION {
        return Err(format!(
            "{}: unsupported version {}",
            path.display(),
            disk.version
        ));
    }
    let mut views = BTreeMap::new();
    let mut discarded: usize = 0;
    for (id_str, entry) in disk.views {
        if views.len() >= VIEWS_MAX {
            discarded += 1;
            continue;
        }
        let Ok(id) = id_str.parse::<Id>() else {
            discarded += 1;
            continue;
        };
        let Some(asleep) = parse_disk_entry(entry) else {
            discarded += 1;
            continue;
        };
        views.insert(ViewId::new(id), asleep);
    }
    assert!(views.len() <= VIEWS_MAX);
    let warning = (discarded > 0).then(|| format!("discarded {discarded} invalid sleep record(s)"));
    Ok((views, warning, Some(raw)))
}

fn parse_disk_entry(entry: DiskEntry) -> Option<Asleep> {
    if entry.since_nanos >= 1_000_000_000 {
        return None;
    }
    assert!(entry.since_nanos < 1_000_000_000);
    let since = UNIX_EPOCH.checked_add(Duration::new(entry.since_secs, entry.since_nanos))?;
    assert!(since.duration_since(UNIX_EPOCH).is_ok());
    let topic = match entry.topic {
        None => None,
        Some(raw) => Some(Said::new(raw)?),
    };
    Some(Asleep {
        harness: entry.harness.into(),
        topic,
        since,
    })
}

fn write_file(path: &Path, views: &BTreeMap<ViewId, Asleep>) -> io::Result<Vec<u8>> {
    assert!(views.len() <= VIEWS_MAX);
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("sleep store has no parent"))?;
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

    let mut disk_views = BTreeMap::new();
    for (&view, asleep) in views {
        let elapsed = asleep.since.duration_since(UNIX_EPOCH).map_err(|_| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("sleeping view {view} has a timestamp before UNIX_EPOCH"),
            )
        })?;
        let since_nanos = elapsed.subsec_nanos();
        assert!(since_nanos < 1_000_000_000);
        disk_views.insert(
            view.to_string(),
            DiskEntry {
                harness: asleep.harness.into(),
                topic: asleep.topic.as_ref().map(|topic| topic.as_str().to_owned()),
                since_secs: elapsed.as_secs(),
                since_nanos,
            },
        );
    }
    let payload = serde_json::to_vec(&DiskFile {
        version: STORE_VERSION,
        views: disk_views,
    })
    .map_err(io::Error::other)?;
    if payload.len() > STORE_BYTES_MAX {
        return Err(io::Error::other(format!(
            "sleep store payload is {} bytes, over {STORE_BYTES_MAX}",
            payload.len()
        )));
    }
    assert!(payload.len() <= STORE_BYTES_MAX);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".views.{}.{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let wrote = file.write_all(&payload).and_then(|()| file.sync_all());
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
    Ok(payload)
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
    use super::*;

    fn view_id(raw: u64) -> ViewId {
        ViewId::new(Id::of(raw).unwrap())
    }

    fn sample(harness: Harness, topic: Option<&str>, secs: u64) -> Asleep {
        Asleep {
            harness,
            topic: topic.map(|t| Said::new(t.to_owned()).unwrap()),
            since: UNIX_EPOCH + Duration::from_secs(secs),
        }
    }

    #[test]
    fn persists_reloads_and_retains_all_four_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DIR_NAME).join(FILE_NAME);
        let (mut store, warn) = SleepStore::open_at(path.clone());
        assert!(warn.is_none());
        for (index, harness) in Harness::ALL.into_iter().enumerate() {
            let id = view_id(index as u64 + 1);
            store
                .insert(id, sample(harness, Some("topic"), 100 + index as u64))
                .unwrap();
        }
        let (mut reopened, warn) = SleepStore::open_at(path);
        assert!(warn.is_none());
        for (index, harness) in Harness::ALL.into_iter().enumerate() {
            let id = view_id(index as u64 + 1);
            let loaded = reopened.get(id).unwrap();
            assert_eq!(loaded.harness, harness);
            assert_eq!(loaded.topic.as_ref().map(Said::as_str), Some("topic"));
        }
        let keep = BTreeSet::from([view_id(1), view_id(3)]);
        assert_eq!(reopened.retain_views(&keep).unwrap(), 2);
        assert!(reopened.contains(view_id(1)));
        assert!(!reopened.contains(view_id(2)));
        assert!(reopened.contains(view_id(3)));
        assert!(!reopened.contains(view_id(4)));
    }

    #[test]
    fn rejects_pre_epoch_timestamp_instead_of_clamping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DIR_NAME).join(FILE_NAME);
        let (mut store, warn) = SleepStore::open_at(path);
        assert!(warn.is_none());
        let pre_epoch = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: UNIX_EPOCH - Duration::from_secs(1),
        };
        let err = store.insert(view_id(1), pre_epoch).unwrap_err();
        assert!(err.contains("UNIX_EPOCH"), "unexpected error: {err}");
        assert!(!store.contains(view_id(1)));
    }
}

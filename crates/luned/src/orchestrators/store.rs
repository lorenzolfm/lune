use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::projects::{VIEWS_MAX, ViewId};
use rustix::fs::{FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};

use crate::state;

const FILE_NAME: &str = "orchestrators.json";

const STORE_VERSION: u32 = 1;

const STORE_BYTES_MAX: usize = 512 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(STORE_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BriefState {
    Pending,
    Sent { last_pass: SystemTime },
}

impl BriefState {
    #[must_use]
    pub const fn last_pass(self) -> Option<SystemTime> {
        match self {
            BriefState::Pending => None,
            BriefState::Sent { last_pass } => Some(last_pass),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredOrchestrator {
    pub pacing: bool,
    pub brief: BriefState,
}

impl Default for StoredOrchestrator {
    fn default() -> Self {
        StoredOrchestrator {
            pacing: true,
            brief: BriefState::Pending,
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
    pacing: bool,
    brief_sent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_pass_millis: Option<u64>,
}

enum StoreBacking {
    #[cfg(test)]
    Memory(BTreeMap<ViewId, StoredOrchestrator>),
    Disk {
        path: PathBuf,
        entries: BTreeMap<ViewId, StoredOrchestrator>,
        written: Option<Vec<u8>>,
    },
    Unopened(BTreeMap<ViewId, StoredOrchestrator>),
}

pub struct OrchestratorStore {
    backing: StoreBacking,
}

impl OrchestratorStore {
    #[must_use]
    pub fn open(projects_kept: bool) -> (Self, Option<String>) {
        if !projects_kept {
            return (
                Self {
                    backing: StoreBacking::Unopened(BTreeMap::new()),
                },
                None,
            );
        }
        match state::path(FILE_NAME) {
            Ok(path) => Self::open_at(path),
            Err(unset) => (
                Self {
                    backing: StoreBacking::Unopened(BTreeMap::new()),
                },
                Some(format!("orchestrator store disabled: {unset}")),
            ),
        }
    }

    #[must_use]
    pub fn open_at(path: PathBuf) -> (Self, Option<String>) {
        match load_file(&path) {
            Ok((entries, written)) => (
                Self {
                    backing: StoreBacking::Disk {
                        path,
                        entries,
                        written,
                    },
                },
                None,
            ),
            Err(why) => (
                Self {
                    backing: StoreBacking::Unopened(BTreeMap::new()),
                },
                Some(why),
            ),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            backing: StoreBacking::Memory(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn entries(&self) -> &BTreeMap<ViewId, StoredOrchestrator> {
        match &self.backing {
            #[cfg(test)]
            StoreBacking::Memory(entries) => entries,
            StoreBacking::Disk { entries, .. } | StoreBacking::Unopened(entries) => entries,
        }
    }

    pub fn save(&mut self, next: BTreeMap<ViewId, StoredOrchestrator>) -> Result<(), String> {
        assert!(next.len() <= VIEWS_MAX);
        match &mut self.backing {
            #[cfg(test)]
            StoreBacking::Memory(entries) => {
                *entries = next;
                Ok(())
            }
            StoreBacking::Unopened(entries) => {
                *entries = next;
                Ok(())
            }
            StoreBacking::Disk {
                path,
                entries,
                written,
            } => {
                let bytes = encode(&next)?;
                if written.as_deref() == Some(bytes.as_slice()) {
                    *entries = next;
                    return Ok(());
                }
                write_atomic(path, &bytes)?;
                *entries = next;
                *written = Some(bytes);
                Ok(())
            }
        }
    }
}

fn encode(entries: &BTreeMap<ViewId, StoredOrchestrator>) -> Result<Vec<u8>, String> {
    assert!(entries.len() <= VIEWS_MAX);
    let mut views = BTreeMap::new();
    for (&view, entry) in entries {
        let (brief_sent, last_pass_millis) = match entry.brief {
            BriefState::Pending => (false, None),
            BriefState::Sent { last_pass } => {
                let dur = last_pass.duration_since(UNIX_EPOCH).map_err(|_| {
                    format!("orchestrator view {view} last_pass is before UNIX_EPOCH")
                })?;
                let millis = u64::try_from(dur.as_millis()).map_err(|_| {
                    format!("orchestrator view {view} last_pass exceeds u64 millis")
                })?;
                (true, Some(millis))
            }
        };
        views.insert(
            view.to_string(),
            DiskEntry {
                pacing: entry.pacing,
                brief_sent,
                last_pass_millis,
            },
        );
    }
    let file = DiskFile {
        version: STORE_VERSION,
        views,
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > STORE_BYTES_MAX {
        return Err(format!(
            "orchestrator store exceeds {STORE_BYTES_MAX} bytes"
        ));
    }
    assert!(bytes.len() <= STORE_BYTES_MAX);
    Ok(bytes)
}

type LoadedEntries = (BTreeMap<ViewId, StoredOrchestrator>, Option<Vec<u8>>);

fn load_file(path: &Path) -> Result<LoadedEntries, String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => {
            return Ok((BTreeMap::new(), None));
        }
        Err(rustix::io::Errno::LOOP) => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|error| format!("{}: {error}", path.display()))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let our_uid = rustix::process::getuid().as_raw();
    if stat.st_uid != our_uid {
        return Err(format!("{} is owned by another user", path.display()));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(format!("{} is accessible to other users", path.display()));
    }
    let file = File::from(fd);
    let limit = u64::try_from(STORE_BYTES_MAX).expect("STORE_BYTES_MAX fits u64") + 1;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > STORE_BYTES_MAX {
        return Err(format!(
            "{} exceeds {STORE_BYTES_MAX} bytes",
            path.display()
        ));
    }
    assert!(bytes.len() <= STORE_BYTES_MAX);
    let parsed: DiskFile =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    if parsed.version != STORE_VERSION {
        return Err(format!(
            "{} has version {}, expected {STORE_VERSION}",
            path.display(),
            parsed.version
        ));
    }
    if parsed.views.len() > VIEWS_MAX {
        return Err(format!(
            "{} holds more than {VIEWS_MAX} views",
            path.display()
        ));
    }
    let mut entries = BTreeMap::new();
    for (raw_id, entry) in parsed.views {
        let view: ViewId = raw_id
            .parse()
            .map_err(|why| format!("{}: view {raw_id:?}: {why}", path.display()))?;
        let brief = match (entry.brief_sent, entry.last_pass_millis) {
            (false, None) => BriefState::Pending,
            (true, Some(millis)) => {
                let last_pass = UNIX_EPOCH
                    .checked_add(Duration::from_millis(millis))
                    .ok_or_else(|| {
                        format!(
                            "{}: view {raw_id:?}: last_pass_millis {millis} overflows SystemTime",
                            path.display()
                        )
                    })?;
                BriefState::Sent { last_pass }
            }
            (false, Some(_)) => {
                return Err(format!(
                    "{}: view {raw_id:?} has last_pass_millis without brief_sent",
                    path.display()
                ));
            }
            (true, None) => {
                return Err(format!(
                    "{}: view {raw_id:?} has brief_sent without last_pass_millis",
                    path.display()
                ));
            }
        };
        entries.insert(
            view,
            StoredOrchestrator {
                pacing: entry.pacing,
                brief,
            },
        );
    }
    assert!(entries.len() <= VIEWS_MAX);
    Ok((entries, Some(bytes)))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp = parent.join(format!(".{FILE_NAME}.{pid}.{seq}.tmp"));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|error| format!("{}: {error}", temp.display()))?;
    let wrote = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(error) = wrote {
        let _ = fs::remove_file(&temp);
        return Err(format!("{}: {error}", temp.display()));
    }
    drop(file);
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("{} -> {}: {error}", temp.display(), path.display())
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn round_trips_orchestrator_store_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchestrators.json");
        let (mut store, warning) = OrchestratorStore::open_at(path.clone());
        assert!(warning.is_none());
        assert!(store.entries().is_empty());

        let view = ViewId::of(42).unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(1_765_000_123);
        let mut entries = BTreeMap::new();
        entries.insert(
            view,
            StoredOrchestrator {
                pacing: false,
                brief: BriefState::Sent { last_pass: at },
            },
        );
        store.save(entries.clone()).unwrap();

        let (reopened, warning) = OrchestratorStore::open_at(path);
        assert!(warning.is_none());
        assert_eq!(reopened.entries(), &entries);
    }

    #[test]
    fn unreadable_or_newer_version_store_is_not_overwritten_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchestrators.json");
        let future = r#"{"version": 2, "views": {}}"#;
        fs::write(&path, future).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let (mut store, warning) = OrchestratorStore::open_at(path.clone());
        assert!(warning.is_some());
        assert!(store.entries().is_empty());

        store.save(BTreeMap::new()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            future,
            "unreadable store file is left untouched on disk"
        );
    }

    #[test]
    fn rejects_inconsistent_brief_sent_and_last_pass_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchestrators.json");
        for bad in [
            r#"{"version": 1, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "last_pass_millis": 1000}}}"#,
            r#"{"version": 1, "views": {"000000000000002a": {"pacing": true, "brief_sent": true}}}"#,
        ] {
            fs::write(&path, bad).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let (_, warning) = OrchestratorStore::open_at(path.clone());
            assert!(warning.is_some(), "should reject {bad}");
        }
    }
}

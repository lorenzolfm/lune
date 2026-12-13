use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::projects::{VIEWS_MAX, ViewId};
use serde::{Deserialize, Serialize};

use crate::state;

const FILE_NAME: &str = "orchestrators.json";

const STORE_VERSION: u32 = 1;

const STORE_BYTES_MAX: usize = 512 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(STORE_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredOrchestrator {
    pub pacing: bool,
    pub brief_sent: bool,
    pub last_pass: Option<SystemTime>,
}

impl Default for StoredOrchestrator {
    fn default() -> Self {
        StoredOrchestrator {
            pacing: true,
            brief_sent: false,
            last_pass: None,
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
                    backing: StoreBacking::Disk {
                        path,
                        entries: BTreeMap::new(),
                        written: None,
                    },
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
    let mut views = BTreeMap::new();
    for (&view, entry) in entries {
        let last_pass_millis = entry.last_pass.and_then(|at| {
            at.duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        });
        views.insert(
            view.to_string(),
            DiskEntry {
                pacing: entry.pacing,
                brief_sent: entry.brief_sent,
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
    Ok(bytes)
}

type LoadedEntries = (BTreeMap<ViewId, StoredOrchestrator>, Option<Vec<u8>>);

fn load_file(path: &Path) -> Result<LoadedEntries, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((BTreeMap::new(), None));
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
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
        let last_pass = entry
            .last_pass_millis
            .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)));
        entries.insert(
            view,
            StoredOrchestrator {
                pacing: entry.pacing,
                brief_sent: entry.brief_sent,
                last_pass,
            },
        );
    }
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
                brief_sent: true,
                last_pass: Some(at),
            },
        );
        store.save(entries.clone()).unwrap();

        let (reopened, warning) = OrchestratorStore::open_at(path);
        assert!(warning.is_none());
        assert_eq!(reopened.entries(), &entries);
    }
}

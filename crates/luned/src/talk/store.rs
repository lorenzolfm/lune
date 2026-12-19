use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};

use super::Session;
use super::push::{CAUSES_MAX, CauseKey};
use super::schedule::SchedulerState;
use super::tz::LocalDate;

const PROACTIVE_FILE: &str = "proactive.json";
const BRIEF_FILE: &str = "brief.json";

const STORE_VERSION: u32 = 1;
const STORE_BYTES_MAX: usize = 512 * 1024;
pub const BRIEF_BYTES_MAX: usize = 64 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const JSON_ESCAPE_EXPANSION_MAX: usize = 6;

const _: () = assert!(STORE_BYTES_MAX > 0);
const _: () = assert!(BRIEF_BYTES_MAX > 0);
const _: () = assert!(BRIEF_BYTES_MAX * JSON_ESCAPE_EXPANSION_MAX + 1024 <= STORE_BYTES_MAX);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredProactive {
    pub scheduler: SchedulerState,
    pub notified_causes: BTreeSet<CauseKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedBrief {
    pub session: Session,
    pub at: SystemTime,
    pub text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskProactive {
    version: u32,
    #[serde(default)]
    last_scheduled_day: Option<LocalDate>,
    #[serde(default)]
    last_input_millis: Option<u64>,
    #[serde(default)]
    last_briefed_millis: Option<u64>,
    #[serde(default)]
    notified_causes: BTreeSet<CauseKey>,
}

#[derive(Serialize)]
struct DiskProactiveRef<'a> {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_scheduled_day: Option<LocalDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_input_millis: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_briefed_millis: Option<u64>,
    notified_causes: &'a BTreeSet<CauseKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SaveOutcome {
    pub(super) serialized: bool,
    pub(super) wrote_disk: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskBrief {
    version: u32,
    session: String,
    at_millis: u64,
    text: String,
}

enum Backing {
    Disk {
        path: PathBuf,
        state: StoredProactive,
        written: Option<Vec<u8>>,
    },
    Unopened(StoredProactive),
}

pub struct ProactiveStore {
    backing: Backing,
}

impl ProactiveStore {
    #[must_use]
    pub fn open(talk_root: Option<&Path>, projects_kept: bool) -> (ProactiveStore, Option<String>) {
        if !projects_kept {
            return (
                ProactiveStore {
                    backing: Backing::Unopened(StoredProactive::default()),
                },
                None,
            );
        }
        let Some(root) = talk_root else {
            return (
                ProactiveStore {
                    backing: Backing::Unopened(StoredProactive::default()),
                },
                Some("talk proactive store disabled: no Talk folder".to_owned()),
            );
        };
        Self::open_at(root.join(PROACTIVE_FILE))
    }

    #[must_use]
    pub fn open_at(path: PathBuf) -> (ProactiveStore, Option<String>) {
        match load_proactive(&path) {
            Ok((state, written)) => (
                ProactiveStore {
                    backing: Backing::Disk {
                        path,
                        state,
                        written,
                    },
                },
                None,
            ),
            Err(why) => (
                ProactiveStore {
                    backing: Backing::Unopened(StoredProactive::default()),
                },
                Some(why),
            ),
        }
    }

    #[must_use]
    pub fn state(&self) -> &StoredProactive {
        match &self.backing {
            Backing::Disk { state, .. } | Backing::Unopened(state) => state,
        }
    }

    pub fn save(
        &mut self,
        scheduler: &SchedulerState,
        notified_causes: &BTreeSet<CauseKey>,
    ) -> Result<(), String> {
        self.save_with_outcome(scheduler, notified_causes)
            .map(|_| ())
    }

    pub(super) fn save_with_outcome(
        &mut self,
        scheduler: &SchedulerState,
        notified_causes: &BTreeSet<CauseKey>,
    ) -> Result<SaveOutcome, String> {
        assert!(notified_causes.len() <= CAUSES_MAX);
        match &mut self.backing {
            Backing::Unopened(state) => {
                if state.scheduler != *scheduler {
                    state.scheduler = scheduler.clone();
                }
                if state.notified_causes != *notified_causes {
                    state.notified_causes.clone_from(notified_causes);
                }
                Ok(SaveOutcome {
                    serialized: false,
                    wrote_disk: false,
                })
            }
            Backing::Disk {
                path,
                state,
                written,
            } => {
                if written.is_some()
                    && state.scheduler == *scheduler
                    && state.notified_causes == *notified_causes
                {
                    return Ok(SaveOutcome {
                        serialized: false,
                        wrote_disk: false,
                    });
                }
                let disk = DiskProactiveRef {
                    version: STORE_VERSION,
                    last_scheduled_day: scheduler.last_scheduled_day,
                    last_input_millis: scheduler.last_input_at.map(system_time_to_millis),
                    last_briefed_millis: scheduler.last_briefed_at.map(system_time_to_millis),
                    notified_causes,
                };
                let bytes = serde_json::to_vec_pretty(&disk)
                    .map_err(|error| format!("talk proactive state did not serialize: {error}"))?;
                if bytes.len() > STORE_BYTES_MAX {
                    return Err(format!(
                        "talk proactive state exceeds {STORE_BYTES_MAX} bytes"
                    ));
                }
                if written.as_deref() == Some(bytes.as_slice()) {
                    if state.scheduler != *scheduler {
                        state.scheduler = scheduler.clone();
                    }
                    if state.notified_causes != *notified_causes {
                        state.notified_causes.clone_from(notified_causes);
                    }
                    return Ok(SaveOutcome {
                        serialized: true,
                        wrote_disk: false,
                    });
                }
                write_private_atomic(path, &bytes)?;
                *written = Some(bytes);
                if state.scheduler != *scheduler {
                    state.scheduler = scheduler.clone();
                }
                if state.notified_causes != *notified_causes {
                    state.notified_causes.clone_from(notified_causes);
                }
                Ok(SaveOutcome {
                    serialized: true,
                    wrote_disk: true,
                })
            }
        }
    }
}

pub fn load_brief(talk_root: &Path) -> Result<Option<PreparedBrief>, String> {
    let path = talk_root.join(BRIEF_FILE);
    let Some(bytes) = read_private_file(&path, STORE_BYTES_MAX)? else {
        return Ok(None);
    };
    let disk: DiskBrief =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    if disk.version != STORE_VERSION {
        return Err(format!(
            "{}: unsupported talk brief version {}",
            path.display(),
            disk.version
        ));
    }
    if disk.text.len() > BRIEF_BYTES_MAX {
        return Err(format!(
            "{}: brief exceeds {BRIEF_BYTES_MAX} bytes",
            path.display()
        ));
    }
    let session = Session::parse(&disk.session).ok_or_else(|| {
        format!(
            "{}: invalid Talk session {:?}",
            path.display(),
            disk.session
        )
    })?;
    let at = millis_to_system_time(disk.at_millis)
        .ok_or_else(|| format!("{}: brief timestamp out of range", path.display()))?;
    Ok(Some(PreparedBrief {
        session,
        at,
        text: disk.text,
    }))
}

pub fn save_brief(talk_root: &Path, brief: &PreparedBrief) -> Result<(), String> {
    let clamped = clamp_utf8(&brief.text, BRIEF_BYTES_MAX);
    let disk = DiskBrief {
        version: STORE_VERSION,
        session: brief.session.as_str().to_owned(),
        at_millis: system_time_to_millis(brief.at),
        text: clamped,
    };
    let bytes = serde_json::to_vec_pretty(&disk)
        .map_err(|error| format!("talk brief did not serialize: {error}"))?;
    assert!(bytes.len() <= STORE_BYTES_MAX);
    write_private_atomic(&talk_root.join(BRIEF_FILE), &bytes)
}

fn load_proactive(path: &Path) -> Result<(StoredProactive, Option<Vec<u8>>), String> {
    let Some(bytes) = read_private_file(path, STORE_BYTES_MAX)? else {
        return Ok((StoredProactive::default(), None));
    };
    let disk: DiskProactive =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    if disk.version != STORE_VERSION {
        return Err(format!(
            "{}: unsupported talk proactive state version {}",
            path.display(),
            disk.version
        ));
    }
    let mut causes = disk.notified_causes;
    while causes.len() > CAUSES_MAX {
        let _ = causes.pop_first();
    }
    let last_input_at = match disk.last_input_millis {
        Some(millis) => Some(
            millis_to_system_time(millis)
                .ok_or_else(|| format!("{}: last_input_millis out of range", path.display()))?,
        ),
        None => None,
    };
    let last_briefed_at = match disk.last_briefed_millis {
        Some(millis) => Some(
            millis_to_system_time(millis)
                .ok_or_else(|| format!("{}: last_briefed_millis out of range", path.display()))?,
        ),
        None => None,
    };
    let state = StoredProactive {
        scheduler: SchedulerState {
            last_scheduled_day: disk.last_scheduled_day,
            last_input_at,
            last_briefed_at,
        },
        notified_causes: causes,
    };
    Ok((state, Some(bytes)))
}

pub(super) fn read_private_file(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    assert!(max_bytes > 0);
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|error| format!("{}: {error}", path.display()))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let uid = rustix::process::getuid().as_raw();
    if stat.st_uid != uid {
        return Err(format!(
            "{} is owned by uid {}, not {uid}",
            path.display(),
            stat.st_uid
        ));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(format!(
            "{} is accessible to group or others",
            path.display()
        ));
    }
    let file = File::from(fd);
    let limit = u64::try_from(max_bytes).expect("max_bytes fits u64") + 1;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > max_bytes {
        return Err(format!("{} exceeds {max_bytes} bytes", path.display()));
    }
    Ok(Some(bytes))
}

pub(super) fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err(format!("{} has no parent directory", path.display()));
    };
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".talk.{}.{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|error| format!("{}: {error}", tmp.display()))?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {error}", tmp.display()));
    }
    drop(file);
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(())
}

fn system_time_to_millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn millis_to_system_time(millis: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(millis))
}

fn clamp_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let end = (0..=max_bytes)
        .rfind(|&at| text.is_char_boundary(at))
        .unwrap_or(0);
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn round_trips_proactive_state_and_brief_with_0600_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, warning) = ProactiveStore::open(Some(dir.path()), true);
        assert_eq!(warning, None);

        let mut causes = BTreeSet::new();
        causes.insert(CauseKey::Worktree {
            worktree: "/w/lune/feat".to_owned(),
            reason: "uncommitted changes".to_owned(),
        });
        let at = UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let saved = StoredProactive {
            scheduler: SchedulerState {
                last_scheduled_day: Some(LocalDate::new(2026, 12, 15).unwrap()),
                last_input_at: Some(at),
                last_briefed_at: Some(at),
            },
            notified_causes: causes,
        };
        store
            .save(&saved.scheduler, &saved.notified_causes)
            .unwrap();

        let (reloaded, warning) = ProactiveStore::open(Some(dir.path()), true);
        assert_eq!(warning, None);
        assert_eq!(reloaded.state(), &saved);

        let brief = PreparedBrief {
            session: Session::parse("abababab-abab-4bab-abab-abababababab").unwrap(),
            at,
            text: "Done: 3 PRs merged.".to_owned(),
        };
        save_brief(dir.path(), &brief).unwrap();
        assert_eq!(load_brief(dir.path()).unwrap(), Some(brief));
    }

    #[test]
    fn rejects_brief_with_invalid_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(BRIEF_FILE);
        fs::write(
            &path,
            r#"{"version":1,"session":"not-a-uuid","at_millis":1000,"text":"hi"}"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_brief(dir.path()).is_err());
    }

    #[test]
    fn leaves_unreadable_or_newer_version_proactive_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROACTIVE_FILE);
        fs::write(&path, r#"{"version":99}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let (mut store, warning) = ProactiveStore::open_at(path.clone());
        assert!(warning.is_some());
        store
            .save(&SchedulerState::default(), &BTreeSet::new())
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"version":99}"#);
    }

    #[test]
    fn save_skips_serialization_and_disk_write_when_state_is_unchanged_with_512_causes() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let (mut store, warning) = ProactiveStore::open(Some(dir.path()), true);
        assert_eq!(warning, None);

        let mut causes = BTreeSet::new();
        for i in 0..CAUSES_MAX {
            causes.insert(CauseKey::Worktree {
                worktree: format!("/w/lune/feat-{i:03}"),
                reason: "uncommitted changes".to_owned(),
            });
        }
        let mut scheduler = SchedulerState {
            last_scheduled_day: Some(LocalDate::new(2026, 12, 15).unwrap()),
            last_input_at: Some(UNIX_EPOCH + Duration::from_secs(1_765_000_000)),
            last_briefed_at: Some(UNIX_EPOCH + Duration::from_secs(1_765_000_000)),
        };

        let first = store.save_with_outcome(&scheduler, &causes).unwrap();
        assert_eq!(
            first,
            SaveOutcome {
                serialized: true,
                wrote_disk: true,
            }
        );

        let path = dir.path().join(PROACTIVE_FILE);
        let initial_meta = fs::metadata(&path).unwrap();
        for _ in 0..64 {
            let outcome = store.save_with_outcome(&scheduler, &causes).unwrap();
            assert_eq!(
                outcome,
                SaveOutcome {
                    serialized: false,
                    wrote_disk: false,
                }
            );
        }
        let after_meta = fs::metadata(&path).unwrap();
        assert_eq!(after_meta.ino(), initial_meta.ino());

        scheduler.last_input_at = Some(UNIX_EPOCH + Duration::from_secs(1_765_000_123));
        let updated = store.save_with_outcome(&scheduler, &causes).unwrap();
        assert_eq!(
            updated,
            SaveOutcome {
                serialized: true,
                wrote_disk: true,
            }
        );

        let (reloaded, warning) = ProactiveStore::open(Some(dir.path()), true);
        assert_eq!(warning, None);
        assert_eq!(reloaded.state().scheduler, scheduler);
        assert_eq!(reloaded.state().notified_causes, causes);
    }
}

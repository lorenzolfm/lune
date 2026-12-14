use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use lune_domain::agent::Harness;
use lune_domain::projects::{Id, VIEWS_MAX, ViewId};
use lune_protocol::program_resume::ReportedAt;
use lune_protocol::said::Said;
use serde::{Deserialize, Serialize};

use crate::log;
use crate::state::{self, PrivateFileError, PrivateFileSpec};

const DIR_NAME: &str = "sleep";

const FILE_NAME: &str = "views.json";

const STORE_VERSION: u32 = 1;

const STORE_BYTES_MAX: usize = 1024 * 1024;

const PRIVATE_FILE: PrivateFileSpec = PrivateFileSpec {
    label: "sleep store",
    temp_prefix: ".views",
    max_bytes: STORE_BYTES_MAX,
};

const _: () = assert!(STORE_BYTES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asleep {
    pub harness: Harness,
    pub topic: Option<Said>,
    pub since: ReportedAt,
}

#[must_use]
pub fn clean_topic(raw: &str) -> Option<Said> {
    let trimmed = raw.trim();
    Said::new(trimmed.to_owned())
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
    ReadOnly {
        views: BTreeMap<ViewId, Asleep>,
        why: String,
    },
    Unopened(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removed {
    Persisted,
    InMemoryOnly(String),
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
                    state: StoreState::Unopened(why.clone()),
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
                        state: StoreState::Unopened(why.clone()),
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
                    state: StoreState::Unopened(why.clone()),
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
            StoreState::ReadOnly { why, .. } | StoreState::Unopened(why) => Some(why),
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
            StoreState::Kept { views, .. } | StoreState::ReadOnly { views, .. } => Some(views),
            #[cfg(test)]
            StoreState::Memory(views) => Some(views),
            StoreState::Unopened(_) => None,
        }
    }

    fn persist(&mut self, next: BTreeMap<ViewId, Asleep>) -> Result<(), PrivateFileError> {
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
        match state::check_unchanged(file, written.as_deref(), PRIVATE_FILE) {
            Ok(()) => {}
            Err(PrivateFileError::Changed(why)) => {
                log::say(&why);
                let kept_views = std::mem::take(views);
                self.state = StoreState::ReadOnly {
                    views: kept_views,
                    why: why.clone(),
                };
                return Err(PrivateFileError::Changed(why));
            }
            Err(PrivateFileError::Io(why)) => return Err(PrivateFileError::Io(why)),
        }
        let payload = write_file(file, &next)
            .map_err(|error| PrivateFileError::Io(format!("{}: {error}", file.display())))?;
        assert!(payload.len() <= STORE_BYTES_MAX);
        *views = next;
        *written = Some(payload);
        assert!(views.len() <= VIEWS_MAX);
        assert!(written.is_some());
        Ok(())
    }

    pub fn insert(&mut self, view: ViewId, asleep: Asleep) -> Result<(), String> {
        let next = match &mut self.state {
            StoreState::ReadOnly { why, .. } | StoreState::Unopened(why) => {
                return Err(why.clone());
            }
            #[cfg(test)]
            StoreState::Memory(views) => {
                if views.get(&view) == Some(&asleep) {
                    return Ok(());
                }
                insert_checked(views, view, asleep)?;
                return Ok(());
            }
            StoreState::Kept { views, .. } => {
                if views.get(&view) == Some(&asleep) {
                    return Ok(());
                }
                let mut next = views.clone();
                insert_checked(&mut next, view, asleep)?;
                next
            }
        };
        self.persist(next).map_err(PrivateFileError::into_string)
    }

    pub fn remove(&mut self, view: ViewId) -> Result<Removed, String> {
        let next = match &mut self.state {
            StoreState::Unopened(why) => {
                return Err(why.clone());
            }
            StoreState::ReadOnly { views, why } => {
                return if views.remove(&view).is_some() {
                    Ok(Removed::InMemoryOnly(why.clone()))
                } else {
                    Ok(Removed::Persisted)
                };
            }
            #[cfg(test)]
            StoreState::Memory(views) => {
                views.remove(&view);
                return Ok(Removed::Persisted);
            }
            StoreState::Kept { views, .. } => {
                if !views.contains_key(&view) {
                    return Ok(Removed::Persisted);
                }
                let mut next = views.clone();
                let removed = next.remove(&view);
                assert!(removed.is_some());
                next
            }
        };
        match self.persist(next) {
            Ok(()) => Ok(Removed::Persisted),
            Err(PrivateFileError::Changed(why)) => {
                if let StoreState::ReadOnly { views, .. } = &mut self.state {
                    let removed = views.remove(&view);
                    assert!(removed.is_some());
                }
                Ok(Removed::InMemoryOnly(why))
            }
            Err(PrivateFileError::Io(why)) => Err(why),
        }
    }

    pub fn remove_many(&mut self, target: &[ViewId]) -> Result<Removed, String> {
        assert!(target.len() <= VIEWS_MAX);
        let next = match &mut self.state {
            StoreState::Unopened(why) => {
                return Err(why.clone());
            }
            StoreState::ReadOnly { views, why } => {
                assert!(views.len() <= VIEWS_MAX);
                let mut removed_any = false;
                for view in target {
                    removed_any |= views.remove(view).is_some();
                }
                return if removed_any {
                    Ok(Removed::InMemoryOnly(why.clone()))
                } else {
                    Ok(Removed::Persisted)
                };
            }
            #[cfg(test)]
            StoreState::Memory(views) => {
                assert!(views.len() <= VIEWS_MAX);
                for view in target {
                    views.remove(view);
                }
                return Ok(Removed::Persisted);
            }
            StoreState::Kept { views, .. } => {
                assert!(views.len() <= VIEWS_MAX);
                if !target.iter().any(|view| views.contains_key(view)) {
                    return Ok(Removed::Persisted);
                }
                let mut next = views.clone();
                for view in target {
                    next.remove(view);
                }
                assert!(next.len() < views.len());
                next
            }
        };
        match self.persist(next) {
            Ok(()) => Ok(Removed::Persisted),
            Err(PrivateFileError::Changed(why)) => {
                if let StoreState::ReadOnly { views, .. } = &mut self.state {
                    for view in target {
                        views.remove(view);
                    }
                }
                Ok(Removed::InMemoryOnly(why))
            }
            Err(PrivateFileError::Io(why)) => Err(why),
        }
    }

    pub fn retain_views(&mut self, live: &BTreeSet<ViewId>) -> Result<usize, String> {
        assert!(live.len() <= VIEWS_MAX);
        let (next, removed) = match &mut self.state {
            StoreState::ReadOnly { why, .. } | StoreState::Unopened(why) => {
                return Err(why.clone());
            }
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
        self.persist(next).map_err(PrivateFileError::into_string)?;
        Ok(removed)
    }
}

fn insert_checked(
    views: &mut BTreeMap<ViewId, Asleep>,
    view: ViewId,
    asleep: Asleep,
) -> Result<(), String> {
    assert!(views.len() <= VIEWS_MAX);
    if !views.contains_key(&view) && views.len() >= VIEWS_MAX {
        return Err(format!("sleep store is full ({VIEWS_MAX} views)"));
    }
    views.insert(view, asleep);
    assert!(views.len() <= VIEWS_MAX);
    Ok(())
}

pub fn forget_in(state_dir: &Path) -> Result<(), String> {
    state::remove_private(&state_dir.join(DIR_NAME).join(FILE_NAME))
}

type LoadedFile = (BTreeMap<ViewId, Asleep>, Option<String>, Option<Vec<u8>>);

fn load_file(path: &Path, our_uid: u32) -> Result<LoadedFile, String> {
    let Some(raw) = state::read_private(path, our_uid, PRIVATE_FILE)? else {
        return Ok((BTreeMap::new(), None, None));
    };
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
    let since = ReportedAt::from_parts(entry.since_secs, entry.since_nanos).ok()?;
    let topic = match entry.topic {
        None => None,
        Some(raw) => Some(clean_topic(&raw)?),
    };
    Some(Asleep {
        harness: entry.harness.into(),
        topic,
        since,
    })
}

fn write_file(path: &Path, views: &BTreeMap<ViewId, Asleep>) -> io::Result<Vec<u8>> {
    assert!(views.len() <= VIEWS_MAX);
    let mut disk_views = BTreeMap::new();
    for (&view, asleep) in views {
        disk_views.insert(
            view.to_string(),
            DiskEntry {
                harness: asleep.harness.into(),
                topic: asleep.topic.as_ref().map(|topic| topic.as_str().to_owned()),
                since_secs: asleep.since.secs(),
                since_nanos: asleep.since.nanos(),
            },
        );
    }
    let payload = serde_json::to_vec(&DiskFile {
        version: STORE_VERSION,
        views: disk_views,
    })
    .map_err(io::Error::other)?;
    state::write_private(path, &payload, PRIVATE_FILE)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn view_id(raw: u64) -> ViewId {
        ViewId::new(Id::of(raw).unwrap())
    }

    fn sample(harness: Harness, topic: Option<&str>, secs: u64) -> Asleep {
        Asleep {
            harness,
            topic: topic.map(|t| clean_topic(t).unwrap()),
            since: ReportedAt::from_parts(secs, 0).unwrap(),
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
    fn external_modification_degrades_to_read_only_without_forgetting_sleeping_views() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DIR_NAME).join(FILE_NAME);
        let (mut store, warn) = SleepStore::open_at(path.clone());
        assert!(warn.is_none());
        let first = view_id(1);
        let second = view_id(2);
        store
            .insert(first, sample(Harness::ClaudeCode, Some("topic"), 100))
            .unwrap();

        fs::write(&path, br#"{"version":1,"views":{}}"#).unwrap();

        let err = store
            .insert(second, sample(Harness::Codex, None, 200))
            .unwrap_err();
        assert!(err.contains("changed since luned read it"), "{err}");
        assert!(store.unkept().is_some());
        assert!(
            store.contains(first),
            "previously sleeping view must remain visible in read-only mode so it is not mass-woken"
        );
        assert!(!store.contains(second));

        let removed = store.remove(first).unwrap();
        assert!(
            matches!(removed, Removed::InMemoryOnly(ref why) if why.contains("changed since luned read it")),
            "waking/removing from a read-only store must succeed in memory: {removed:?}"
        );
        assert!(!store.contains(first));
        assert_eq!(
            fs::read(&path).unwrap(),
            br#"{"version":1,"views":{}}"#,
            "read-only removal must not overwrite externally modified file"
        );
    }

    #[test]
    fn discards_whitespace_only_topics_and_out_of_range_seconds_on_load() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DIR_NAME).join(FILE_NAME);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        let json = serde_json::json!({
            "version": 1,
            "views": {
                view_id(1).to_string(): {
                    "harness": "claude_code",
                    "topic": "   ",
                    "since_secs": 100,
                    "since_nanos": 0
                },
                view_id(2).to_string(): {
                    "harness": "codex",
                    "topic": null,
                    "since_secs": u64::MAX,
                    "since_nanos": 0
                }
            }
        });
        fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (store, warn) = SleepStore::open_at(path);
        assert!(warn.is_some());
        assert!(!store.contains(view_id(1)));
        assert!(!store.contains(view_id(2)));
    }
}

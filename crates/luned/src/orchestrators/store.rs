use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::agent::Harness;
use lune_domain::projects::{VIEWS_MAX, ViewId};
use serde::{Deserialize, Serialize};

use crate::journal::Kind;
use crate::sleep::store::DiskHarness;
use crate::state::{self, PrivateFileSpec, WriteDurability};

const FILE_NAME: &str = "orchestrators.json";

const STORE_VERSION: u32 = 3;

const STORE_VERSION_MIN: u32 = 1;

const STORE_BYTES_MAX: usize = 512 * 1024;

pub const PENDING_EVENTS_MAX: usize = 20;

pub const EVENT_FIELD_BYTES_MAX: usize = 512;

pub const RESTART_TRIES_MAX: u32 = 3;

const PRIVATE_FILE: PrivateFileSpec =
    PrivateFileSpec::new("orchestrator store", ".orchestrators", STORE_BYTES_MAX);

const _: () = assert!(STORE_BYTES_MAX > 0);
const _: () = assert!(STORE_VERSION_MIN <= STORE_VERSION);
const _: () = assert!(PENDING_EVENTS_MAX > 0);
const _: () = assert!(EVENT_FIELD_BYTES_MAX > 0);
const _: () = assert!(RESTART_TRIES_MAX > 0);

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEvent {
    pub at: SystemTime,
    pub kind: Kind,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub pr: Option<String>,
    pub author: Option<String>,
    pub link: Option<String>,
    pub reason: Option<String>,
    pub need: Option<String>,
    pub what: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingEvents {
    pub events: Vec<PendingEvent>,
    pub omitted: u32,
    pub omitted_since: Option<SystemTime>,
}

impl PendingEvents {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.omitted == 0
    }

    pub fn push(&mut self, event: PendingEvent) {
        if self.events.len() < PENDING_EVENTS_MAX {
            self.events.push(event);
        } else {
            self.omitted = self.omitted.saturating_add(1);
            self.omitted_since = Some(
                self.omitted_since
                    .map_or(event.at, |since| since.min(event.at)),
            );
        }
        assert!(self.events.len() <= PENDING_EVENTS_MAX);
        assert_eq!(self.omitted > 0, self.omitted_since.is_some());
    }

    pub fn extend_from(&mut self, other: PendingEvents) {
        for event in other.events {
            self.push(event);
        }
        if other.omitted > 0 {
            self.omitted = self.omitted.saturating_add(other.omitted);
            if let Some(other_since) = other.omitted_since {
                self.omitted_since = Some(
                    self.omitted_since
                        .map_or(other_since, |since| since.min(other_since)),
                );
            }
        }
        assert!(self.events.len() <= PENDING_EVENTS_MAX);
        assert_eq!(self.omitted > 0, self.omitted_since.is_some());
    }

    #[must_use]
    pub fn merged(&self, later: &PendingEvents) -> PendingEvents {
        let mut combined = self.clone();
        combined.extend_from(later.clone());
        combined
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredOrchestrator {
    pub pacing: bool,
    pub brief: BriefState,
    pub harness: Option<Harness>,
    pub end_noted_at: Option<SystemTime>,
    pub pending: PendingEvents,
    pub restart_attempts: u32,
}

impl Default for StoredOrchestrator {
    fn default() -> Self {
        StoredOrchestrator {
            pacing: true,
            brief: BriefState::Pending,
            harness: None,
            end_noted_at: None,
            pending: PendingEvents::default(),
            restart_attempts: 0,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskFile {
    version: u32,
    views: BTreeMap<String, DiskEntry>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes fields by reference"
)]
const fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskEntry {
    pacing: bool,
    brief_sent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_pass_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness: Option<DiskHarness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end_noted_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_events: Vec<DiskPendingEvent>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pending_omitted: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_omitted_since_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    restart_attempts: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskPendingEvent {
    at_millis: u64,
    kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    need: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    what: Option<String>,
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

    #[must_use]
    pub fn has_persisted(&self) -> bool {
        match &self.backing {
            #[cfg(test)]
            StoreBacking::Memory(_) => true,
            StoreBacking::Unopened(_) => true,
            StoreBacking::Disk { written, .. } => written.is_some(),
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
                if written.is_some() && *entries == next {
                    return Ok(());
                }
                let bytes = encode(&next)?;
                if written.as_deref() == Some(bytes.as_slice()) {
                    *entries = next;
                    return Ok(());
                }
                state::write_private_in_standard_dir(
                    path,
                    &bytes,
                    PRIVATE_FILE,
                    WriteDurability::Durable,
                )
                .map_err(|error| format!("{}: {error}", path.display()))?;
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
        assert!(entry.pending.events.len() <= PENDING_EVENTS_MAX);
        assert!(entry.restart_attempts <= RESTART_TRIES_MAX);
        let (brief_sent, last_pass_millis) = match entry.brief {
            BriefState::Pending => (false, None),
            BriefState::Sent { last_pass } => {
                (true, Some(to_millis(view, "last_pass", last_pass)?))
            }
        };
        let end_noted_millis = entry
            .end_noted_at
            .map(|at| to_millis(view, "end_noted_at", at))
            .transpose()?;
        let mut pending_events = Vec::with_capacity(entry.pending.events.len());
        for event in &entry.pending.events {
            pending_events.push(DiskPendingEvent {
                at_millis: to_millis(view, "pending_event.at", event.at)?,
                kind: event.kind,
                project: event.project.clone(),
                worktree: event.worktree.clone(),
                pr: event.pr.clone(),
                author: event.author.clone(),
                link: event.link.clone(),
                reason: event.reason.clone(),
                need: event.need.clone(),
                what: event.what.clone(),
            });
        }
        let pending_omitted_since_millis = entry
            .pending
            .omitted_since
            .map(|at| to_millis(view, "pending_omitted_since", at))
            .transpose()?;
        views.insert(
            view.to_string(),
            DiskEntry {
                pacing: entry.pacing,
                brief_sent,
                last_pass_millis,
                harness: entry.harness.map(DiskHarness::from),
                end_noted_millis,
                pending_events,
                pending_omitted: entry.pending.omitted,
                pending_omitted_since_millis,
                restart_attempts: entry.restart_attempts,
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

fn to_millis(view: ViewId, what: &str, at: SystemTime) -> Result<u64, String> {
    let since = at
        .duration_since(UNIX_EPOCH)
        .map_err(|_| format!("orchestrator view {view} {what} is before UNIX_EPOCH"))?;
    u64::try_from(since.as_millis())
        .map_err(|_| format!("orchestrator view {view} {what} exceeds u64 millis"))
}

fn checked_stored_field(
    path: &Path,
    raw_id: &str,
    field: &str,
    value: Option<String>,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.len() > EVENT_FIELD_BYTES_MAX {
        return Err(format!(
            "{}: view {raw_id:?}: {field} exceeds {EVENT_FIELD_BYTES_MAX} bytes",
            path.display()
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!(
            "{}: view {raw_id:?}: {field} holds control characters",
            path.display()
        ));
    }
    Ok(Some(value))
}

type LoadedEntries = (BTreeMap<ViewId, StoredOrchestrator>, Option<Vec<u8>>);

fn load_file(path: &Path) -> Result<LoadedEntries, String> {
    let Some(bytes) = state::read_private_in_standard_dir(path, PRIVATE_FILE)? else {
        return Ok((BTreeMap::new(), None));
    };
    assert!(bytes.len() <= STORE_BYTES_MAX);
    let parsed: DiskFile =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    if !(STORE_VERSION_MIN..=STORE_VERSION).contains(&parsed.version) {
        return Err(format!(
            "{} has version {}, expected {STORE_VERSION_MIN} to {STORE_VERSION}",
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
        let at = |what: &str, millis: u64| {
            UNIX_EPOCH
                .checked_add(Duration::from_millis(millis))
                .ok_or_else(|| {
                    format!(
                        "{}: view {raw_id:?}: {what} {millis} overflows SystemTime",
                        path.display()
                    )
                })
        };
        let brief = match (entry.brief_sent, entry.last_pass_millis) {
            (false, None) => BriefState::Pending,
            (true, Some(millis)) => BriefState::Sent {
                last_pass: at("last_pass_millis", millis)?,
            },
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
        if entry.pending_events.len() > PENDING_EVENTS_MAX {
            return Err(format!(
                "{}: view {raw_id:?} holds more than {PENDING_EVENTS_MAX} pending events",
                path.display()
            ));
        }
        if (entry.pending_omitted > 0) != entry.pending_omitted_since_millis.is_some() {
            return Err(format!(
                "{}: view {raw_id:?} has inconsistent pending_omitted and pending_omitted_since_millis",
                path.display()
            ));
        }
        if entry.restart_attempts > RESTART_TRIES_MAX {
            return Err(format!(
                "{}: view {raw_id:?} has restart_attempts {} over {RESTART_TRIES_MAX}",
                path.display(),
                entry.restart_attempts
            ));
        }
        let mut events = Vec::with_capacity(entry.pending_events.len());
        for raw_event in entry.pending_events {
            events.push(PendingEvent {
                at: at("pending_events.at_millis", raw_event.at_millis)?,
                kind: raw_event.kind,
                project: checked_stored_field(path, &raw_id, "project", raw_event.project)?,
                worktree: checked_stored_field(path, &raw_id, "worktree", raw_event.worktree)?,
                pr: checked_stored_field(path, &raw_id, "pr", raw_event.pr)?,
                author: checked_stored_field(path, &raw_id, "author", raw_event.author)?,
                link: checked_stored_field(path, &raw_id, "link", raw_event.link)?,
                reason: checked_stored_field(path, &raw_id, "reason", raw_event.reason)?,
                need: checked_stored_field(path, &raw_id, "need", raw_event.need)?,
                what: checked_stored_field(path, &raw_id, "what", raw_event.what)?,
            });
        }
        let omitted_since = entry
            .pending_omitted_since_millis
            .map(|millis| at("pending_omitted_since_millis", millis))
            .transpose()?;
        entries.insert(
            view,
            StoredOrchestrator {
                pacing: entry.pacing,
                brief,
                harness: entry.harness.map(Harness::from),
                end_noted_at: entry
                    .end_noted_millis
                    .map(|millis| at("end_noted_millis", millis))
                    .transpose()?,
                pending: PendingEvents {
                    events,
                    omitted: entry.pending_omitted,
                    omitted_since,
                },
                restart_attempts: entry.restart_attempts,
            },
        );
    }
    assert!(entries.len() <= VIEWS_MAX);
    Ok((entries, Some(bytes)))
}

#[cfg(test)]
mod tests {
    use std::fs;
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
        let mut pending = PendingEvents::default();
        pending.push(PendingEvent {
            at: at + Duration::from_secs(2),
            kind: Kind::FlowPaused,
            project: Some("lune".to_owned()),
            worktree: Some("/home/me/lune/issue-1712".to_owned()),
            pr: None,
            author: None,
            link: None,
            reason: Some("step timed out".to_owned()),
            need: None,
            what: None,
        });
        pending.omitted = 2;
        pending.omitted_since = Some(at + Duration::from_secs(5));
        let mut entries = BTreeMap::new();
        entries.insert(
            view,
            StoredOrchestrator {
                pacing: false,
                brief: BriefState::Sent { last_pass: at },
                harness: Some(Harness::Antigravity),
                end_noted_at: Some(at + Duration::from_secs(9)),
                pending,
                restart_attempts: 2,
            },
        );
        store.save(entries.clone()).unwrap();

        let (reopened, warning) = OrchestratorStore::open_at(path);
        assert!(warning.is_none());
        assert_eq!(reopened.entries(), &entries);
    }

    #[test]
    fn old_v1_and_v2_stores_load_with_empty_pending_events_and_zero_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchestrators.json");
        let first = r#"{"version": 1, "views": {"000000000000002a": {"pacing": true, "brief_sent": true, "last_pass_millis": 1000}}}"#;
        fs::write(&path, first).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let (store, warning) = OrchestratorStore::open_at(path.clone());
        assert_eq!(warning, None);
        let last_pass = UNIX_EPOCH + Duration::from_secs(1);
        let expected_v1 = StoredOrchestrator {
            pacing: true,
            brief: BriefState::Sent { last_pass },
            harness: None,
            end_noted_at: None,
            pending: PendingEvents::default(),
            restart_attempts: 0,
        };
        assert_eq!(
            store.entries(),
            &BTreeMap::from([(ViewId::of(42).unwrap(), expected_v1)])
        );

        let second = r#"{"version": 2, "views": {"000000000000002a": {"pacing": true, "brief_sent": true, "last_pass_millis": 2000, "harness": "claude_code", "end_noted_millis": 5000}}}"#;
        fs::write(&path, second).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let (store, warning) = OrchestratorStore::open_at(path);
        assert_eq!(warning, None);
        let expected_v2 = StoredOrchestrator {
            pacing: true,
            brief: BriefState::Sent {
                last_pass: UNIX_EPOCH + Duration::from_secs(2),
            },
            harness: Some(Harness::ClaudeCode),
            end_noted_at: Some(UNIX_EPOCH + Duration::from_secs(5)),
            pending: PendingEvents::default(),
            restart_attempts: 0,
        };
        assert_eq!(
            store.entries(),
            &BTreeMap::from([(ViewId::of(42).unwrap(), expected_v2)])
        );
    }

    #[test]
    fn unreadable_or_newer_version_store_is_not_overwritten_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchestrators.json");
        let future = r#"{"version": 4, "views": {}}"#;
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
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "pending_omitted": 1}}}"#,
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "pending_omitted_since_millis": 1000}}}"#,
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "restart_attempts": 99}}}"#,
        ] {
            fs::write(&path, bad).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let (_, warning) = OrchestratorStore::open_at(path.clone());
            assert!(warning.is_some(), "should reject {bad}");
        }
    }

    #[test]
    fn unchanged_and_sub_millisecond_saves_skip_encode_and_disk_rewrite() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchestrators.json");
        let (mut store, warning) = OrchestratorStore::open_at(path.clone());
        assert!(warning.is_none());
        assert!(!store.has_persisted());
        assert!(!path.exists());

        store.save(BTreeMap::new()).unwrap();
        assert!(store.has_persisted());
        assert!(path.exists());
        let empty_ino = fs::metadata(&path).unwrap().ino();

        store.save(BTreeMap::new()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), empty_ino);

        let view = ViewId::of(7).unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(1_765_000_123);
        let entries = BTreeMap::from([(
            view,
            StoredOrchestrator {
                pacing: true,
                brief: BriefState::Sent { last_pass: at },
                harness: Some(Harness::ClaudeCode),
                end_noted_at: None,
                pending: PendingEvents::default(),
                restart_attempts: 0,
            },
        )]);
        store.save(entries.clone()).unwrap();
        let written_ino = fs::metadata(&path).unwrap().ino();
        assert_ne!(written_ino, empty_ino);

        store.save(entries).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), written_ino);

        let sub_ms = BTreeMap::from([(
            view,
            StoredOrchestrator {
                pacing: true,
                brief: BriefState::Sent {
                    last_pass: at + Duration::from_nanos(500),
                },
                harness: Some(Harness::ClaudeCode),
                end_noted_at: None,
                pending: PendingEvents::default(),
                restart_attempts: 0,
            },
        )]);
        store.save(sub_ms.clone()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), written_ino);
        store.save(sub_ms).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), written_ino);

        let pre_epoch = BTreeMap::from([(
            view,
            StoredOrchestrator {
                pacing: true,
                brief: BriefState::Sent {
                    last_pass: UNIX_EPOCH - Duration::from_secs(1),
                },
                harness: None,
                end_noted_at: None,
                pending: PendingEvents::default(),
                restart_attempts: 0,
            },
        )]);
        assert!(encode(&pre_epoch).is_err());
        let mut guarded = OrchestratorStore {
            backing: StoreBacking::Disk {
                path,
                entries: pre_epoch.clone(),
                written: Some(Vec::new()),
            },
        };
        assert_eq!(guarded.save(pre_epoch), Ok(()));
    }
}

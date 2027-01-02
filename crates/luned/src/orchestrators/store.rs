use std::collections::BTreeMap;
use std::num::NonZeroU32;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OmittedEvents {
    count: NonZeroU32,
    since: SystemTime,
}

impl OmittedEvents {
    #[must_use]
    pub const fn new(count: NonZeroU32, since: SystemTime) -> OmittedEvents {
        OmittedEvents { count, since }
    }

    #[must_use]
    pub const fn count(self) -> NonZeroU32 {
        self.count
    }

    #[must_use]
    pub const fn since(self) -> SystemTime {
        self.since
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingDetail {
    FlowPaused {
        worktree: Option<String>,
        pr: Option<String>,
        reason: Option<String>,
    },
    FlowLanded {
        worktree: Option<String>,
        pr: Option<String>,
    },
    FlowDone {
        worktree: Option<String>,
        pr: Option<String>,
    },
    FlowAborted {
        worktree: Option<String>,
        pr: Option<String>,
    },
    ChecksFailing {
        worktree: Option<String>,
        pr: Option<String>,
    },
    NeedsYouDone {
        need: Option<String>,
        what: Option<String>,
    },
    PrCommented {
        author: Option<String>,
        link: Option<String>,
        pr: Option<String>,
    },
    PrReviewed {
        author: Option<String>,
        link: Option<String>,
        pr: Option<String>,
    },
}

impl PendingDetail {
    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self {
            PendingDetail::FlowPaused { .. } => Kind::FlowPaused,
            PendingDetail::FlowLanded { .. } => Kind::FlowLanded,
            PendingDetail::FlowDone { .. } => Kind::FlowDone,
            PendingDetail::FlowAborted { .. } => Kind::FlowAborted,
            PendingDetail::ChecksFailing { .. } => Kind::ChecksFailing,
            PendingDetail::NeedsYouDone { .. } => Kind::NeedsYouDone,
            PendingDetail::PrCommented { .. } => Kind::PrCommented,
            PendingDetail::PrReviewed { .. } => Kind::PrReviewed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEvent {
    pub at: SystemTime,
    pub project: Option<String>,
    pub detail: PendingDetail,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingEvents {
    events: Vec<PendingEvent>,
    omitted: Option<OmittedEvents>,
}

impl PendingEvents {
    pub fn from_parts(
        events: Vec<PendingEvent>,
        omitted: Option<OmittedEvents>,
    ) -> Result<PendingEvents, String> {
        if events.len() > PENDING_EVENTS_MAX {
            return Err(format!(
                "holds {} pending events, over {PENDING_EVENTS_MAX}",
                events.len()
            ));
        }
        if omitted.is_some() && events.len() != PENDING_EVENTS_MAX {
            return Err(format!(
                "has omitted pending events while holding only {} of {PENDING_EVENTS_MAX}",
                events.len()
            ));
        }
        Ok(PendingEvents { events, omitted })
    }

    #[must_use]
    pub fn events(&self) -> &[PendingEvent] {
        &self.events
    }

    #[must_use]
    pub const fn omitted(&self) -> Option<OmittedEvents> {
        self.omitted
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.omitted.is_none()
    }

    pub fn push(&mut self, event: PendingEvent) {
        if self.events.len() < PENDING_EVENTS_MAX {
            self.events.push(event);
        } else {
            self.omitted = Some(match self.omitted {
                Some(prev) => OmittedEvents {
                    count: prev.count.saturating_add(1),
                    since: prev.since.min(event.at),
                },
                None => OmittedEvents {
                    count: NonZeroU32::MIN,
                    since: event.at,
                },
            });
        }
        assert!(self.events.len() <= PENDING_EVENTS_MAX);
        if self.omitted.is_some() {
            assert_eq!(self.events.len(), PENDING_EVENTS_MAX);
        }
    }

    pub fn extend_from(&mut self, other: PendingEvents) {
        for event in other.events {
            self.push(event);
        }
        if let Some(other_omitted) = other.omitted {
            assert_eq!(self.events.len(), PENDING_EVENTS_MAX);
            self.omitted = Some(match self.omitted {
                Some(prev) => OmittedEvents {
                    count: prev.count.saturating_add(other_omitted.count.get()),
                    since: prev.since.min(other_omitted.since),
                },
                None => other_omitted,
            });
        }
        assert!(self.events.len() <= PENDING_EVENTS_MAX);
        if self.omitted.is_some() {
            assert_eq!(self.events.len(), PENDING_EVENTS_MAX);
        }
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

fn assert_valid_field(value: Option<&str>) {
    if let Some(value) = value {
        assert_ne!(value.trim(), "");
        assert!(value.len() <= EVENT_FIELD_BYTES_MAX);
        assert!(!value.chars().any(char::is_control));
    }
}

fn encode_pending_event(view: ViewId, event: &PendingEvent) -> Result<DiskPendingEvent, String> {
    assert_valid_field(event.project.as_deref());
    let mut disk = DiskPendingEvent {
        at_millis: to_millis(view, "pending_event.at", event.at)?,
        kind: event.detail.kind(),
        project: event.project.clone(),
        worktree: None,
        pr: None,
        author: None,
        link: None,
        reason: None,
        need: None,
        what: None,
    };
    match &event.detail {
        PendingDetail::FlowPaused {
            worktree,
            pr,
            reason,
        } => {
            assert_valid_field(worktree.as_deref());
            assert_valid_field(pr.as_deref());
            assert_valid_field(reason.as_deref());
            disk.worktree.clone_from(worktree);
            disk.pr.clone_from(pr);
            disk.reason.clone_from(reason);
        }
        PendingDetail::FlowLanded { worktree, pr }
        | PendingDetail::FlowDone { worktree, pr }
        | PendingDetail::FlowAborted { worktree, pr }
        | PendingDetail::ChecksFailing { worktree, pr } => {
            assert_valid_field(worktree.as_deref());
            assert_valid_field(pr.as_deref());
            disk.worktree.clone_from(worktree);
            disk.pr.clone_from(pr);
        }
        PendingDetail::NeedsYouDone { need, what } => {
            assert_valid_field(need.as_deref());
            assert_valid_field(what.as_deref());
            disk.need.clone_from(need);
            disk.what.clone_from(what);
        }
        PendingDetail::PrCommented { author, link, pr }
        | PendingDetail::PrReviewed { author, link, pr } => {
            assert_valid_field(author.as_deref());
            assert_valid_field(link.as_deref());
            assert_valid_field(pr.as_deref());
            disk.author.clone_from(author);
            disk.link.clone_from(link);
            disk.pr.clone_from(pr);
        }
    }
    Ok(disk)
}

fn encode(entries: &BTreeMap<ViewId, StoredOrchestrator>) -> Result<Vec<u8>, String> {
    assert!(entries.len() <= VIEWS_MAX);
    let mut views = BTreeMap::new();
    for (&view, entry) in entries {
        assert!(entry.pending.events().len() <= PENDING_EVENTS_MAX);
        if entry.pending.omitted().is_some() {
            assert_eq!(entry.pending.events().len(), PENDING_EVENTS_MAX);
        }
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
        let mut pending_events = Vec::with_capacity(entry.pending.events().len());
        for event in entry.pending.events() {
            pending_events.push(encode_pending_event(view, event)?);
        }
        let (pending_omitted, pending_omitted_since_millis) = match entry.pending.omitted() {
            Some(omitted) => (
                omitted.count().get(),
                Some(to_millis(view, "pending_omitted_since", omitted.since())?),
            ),
            None => (0, None),
        };
        views.insert(
            view.to_string(),
            DiskEntry {
                pacing: entry.pacing,
                brief_sent,
                last_pass_millis,
                harness: entry.harness.map(DiskHarness::from),
                end_noted_millis,
                pending_events,
                pending_omitted,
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
    if value.trim().is_empty() {
        return Err(format!(
            "{}: view {raw_id:?}: {field} is blank",
            path.display()
        ));
    }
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

fn reject_unexpected_field(
    path: &Path,
    raw_id: &str,
    kind: Kind,
    field: &str,
    value: Option<&str>,
) -> Result<(), String> {
    if value.is_some() {
        return Err(format!(
            "{}: view {raw_id:?}: pending event {} cannot carry {field}",
            path.display(),
            kind.name()
        ));
    }
    Ok(())
}

fn decode_pending_event(
    path: &Path,
    raw_id: &str,
    raw_event: DiskPendingEvent,
    at: impl Fn(&str, u64) -> Result<SystemTime, String>,
) -> Result<PendingEvent, String> {
    let kind = raw_event.kind;
    let at_time = at("pending_events.at_millis", raw_event.at_millis)?;
    let project = checked_stored_field(path, raw_id, "project", raw_event.project)?;
    let worktree = checked_stored_field(path, raw_id, "worktree", raw_event.worktree)?;
    let pr = checked_stored_field(path, raw_id, "pr", raw_event.pr)?;
    let author = checked_stored_field(path, raw_id, "author", raw_event.author)?;
    let link = checked_stored_field(path, raw_id, "link", raw_event.link)?;
    let reason = checked_stored_field(path, raw_id, "reason", raw_event.reason)?;
    let need = checked_stored_field(path, raw_id, "need", raw_event.need)?;
    let what = checked_stored_field(path, raw_id, "what", raw_event.what)?;
    let detail = match kind {
        Kind::FlowPaused => {
            reject_unexpected_field(path, raw_id, kind, "author", author.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "link", link.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::FlowPaused {
                worktree,
                pr,
                reason,
            }
        }
        Kind::FlowLanded => {
            reject_unexpected_field(path, raw_id, kind, "author", author.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "link", link.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::FlowLanded { worktree, pr }
        }
        Kind::FlowDone => {
            reject_unexpected_field(path, raw_id, kind, "author", author.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "link", link.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::FlowDone { worktree, pr }
        }
        Kind::FlowAborted => {
            reject_unexpected_field(path, raw_id, kind, "author", author.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "link", link.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::FlowAborted { worktree, pr }
        }
        Kind::ChecksFailing => {
            reject_unexpected_field(path, raw_id, kind, "author", author.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "link", link.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::ChecksFailing { worktree, pr }
        }
        Kind::NeedsYouDone => {
            reject_unexpected_field(path, raw_id, kind, "worktree", worktree.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "pr", pr.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "author", author.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "link", link.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            PendingDetail::NeedsYouDone { need, what }
        }
        Kind::PrCommented => {
            reject_unexpected_field(path, raw_id, kind, "worktree", worktree.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::PrCommented { author, link, pr }
        }
        Kind::PrReviewed => {
            reject_unexpected_field(path, raw_id, kind, "worktree", worktree.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "reason", reason.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "need", need.as_deref())?;
            reject_unexpected_field(path, raw_id, kind, "what", what.as_deref())?;
            PendingDetail::PrReviewed { author, link, pr }
        }
        other => {
            return Err(format!(
                "{}: view {raw_id:?}: unsupported pending event kind {}",
                path.display(),
                other.name()
            ));
        }
    };
    Ok(PendingEvent {
        at: at_time,
        project,
        detail,
    })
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
        let omitted = match (
            NonZeroU32::new(entry.pending_omitted),
            entry.pending_omitted_since_millis,
        ) {
            (None, None) => None,
            (Some(count), Some(millis)) => Some(OmittedEvents::new(
                count,
                at("pending_omitted_since_millis", millis)?,
            )),
            _ => {
                return Err(format!(
                    "{}: view {raw_id:?} has inconsistent pending_omitted and pending_omitted_since_millis",
                    path.display()
                ));
            }
        };
        if entry.restart_attempts > RESTART_TRIES_MAX {
            return Err(format!(
                "{}: view {raw_id:?} has restart_attempts {} over {RESTART_TRIES_MAX}",
                path.display(),
                entry.restart_attempts
            ));
        }
        let mut events = Vec::with_capacity(entry.pending_events.len());
        for raw_event in entry.pending_events {
            events.push(decode_pending_event(path, &raw_id, raw_event, at)?);
        }
        let pending = PendingEvents::from_parts(events, omitted)
            .map_err(|why| format!("{}: view {raw_id:?} {why}", path.display()))?;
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
                pending,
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
        for idx in 0..(PENDING_EVENTS_MAX + 2) {
            pending.push(PendingEvent {
                at: at + Duration::from_secs(u64::try_from(idx + 2).unwrap()),
                project: Some("lune".to_owned()),
                detail: PendingDetail::FlowPaused {
                    worktree: Some(format!("/home/me/lune/issue-{idx}")),
                    pr: None,
                    reason: Some("step timed out".to_owned()),
                },
            });
        }
        assert_eq!(pending.events().len(), PENDING_EVENTS_MAX);
        assert_eq!(
            pending.omitted(),
            Some(OmittedEvents::new(
                NonZeroU32::new(2).unwrap(),
                at + Duration::from_secs(u64::try_from(PENDING_EVENTS_MAX + 2).unwrap())
            ))
        );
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
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "pending_omitted": 1, "pending_omitted_since_millis": 1000}}}"#,
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "pending_events": [{"at_millis": 1000, "kind": "agent_waiting"}]}}}"#,
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "pending_events": [{"at_millis": 1000, "kind": "flow_paused", "author": "alice"}]}}}"#,
            r#"{"version": 3, "views": {"000000000000002a": {"pacing": true, "brief_sent": false, "pending_events": [{"at_millis": 1000, "kind": "flow_paused", "project": "   "}]}}}"#,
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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use lune_domain::projects::{Id, VIEWS_MAX, ViewId};
use lune_protocol::program_resume::{
    ProcStart, ProcessArgv, ProcessExe, ProcessName, ProcessPid, ProcessPlacement, ReportedAt,
    ResumeArgv, ResumeCwd, ResumeCwdSource, ResumeRecord,
};
use serde::{Deserialize, Serialize};

use crate::log;
use crate::state::{self, PrivateFileError, PrivateFileSpec};

const DIR_NAME: &str = "resume";

const FILE_NAME: &str = "records.json";

const STORE_VERSION: u32 = 1;

const STORE_BYTES_MAX: usize = 4 * 1024 * 1024;

const PRIVATE_FILE: PrivateFileSpec =
    PrivateFileSpec::new("resume store", ".records", STORE_BYTES_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordSource {
    Osc7577,
    Synthesized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeAttempt {
    Pending,
    Tried,
}

impl ResumeAttempt {
    #[must_use]
    pub const fn is_tried(self) -> bool {
        matches!(self, ResumeAttempt::Tried)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedResumeRecord(ResumeRecord);

impl OwnedResumeRecord {
    #[must_use]
    pub fn try_for_current_user(record: ResumeRecord) -> Option<Self> {
        let our_uid = rustix::process::getuid().as_raw();
        (record.uid() == our_uid).then_some(Self(record))
    }

    #[must_use]
    pub fn as_record(&self) -> &ResumeRecord {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredResume {
    pub source: RecordSource,
    pub record: OwnedResumeRecord,
    pub attempt: ResumeAttempt,
    pub was_working: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkTriedError {
    Unkept(String),
    Missing,
    AlreadyTried,
    Io(String),
}

impl fmt::Display for MarkTriedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MarkTriedError::Missing => f.write_str("no saved resume record for terminal"),
            MarkTriedError::AlreadyTried => f.write_str("saved resume record was already tried"),
            MarkTriedError::Unkept(why) | MarkTriedError::Io(why) => f.write_str(why),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DiskPlacement {
    Root,
    ShellHosted,
    Wrapped,
}

impl From<ProcessPlacement> for DiskPlacement {
    fn from(placement: ProcessPlacement) -> Self {
        match placement {
            ProcessPlacement::Root => DiskPlacement::Root,
            ProcessPlacement::ShellHosted => DiskPlacement::ShellHosted,
            ProcessPlacement::Wrapped => DiskPlacement::Wrapped,
        }
    }
}

impl From<DiskPlacement> for ProcessPlacement {
    fn from(placement: DiskPlacement) -> Self {
        match placement {
            DiskPlacement::Root => ProcessPlacement::Root,
            DiskPlacement::ShellHosted => ProcessPlacement::ShellHosted,
            DiskPlacement::Wrapped => ProcessPlacement::Wrapped,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
enum DiskCwd {
    Explicit(String),
    Inferred(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskFile {
    version: u32,
    records: BTreeMap<String, DiskEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskEntry {
    source: RecordSource,
    pid: u32,
    proc_start: String,
    uid: u32,
    process_name: String,
    process_exe: Option<String>,
    process_argv: Option<Vec<String>>,
    placement: DiskPlacement,
    argv: Vec<String>,
    cwd: Option<DiskCwd>,
    reported_at_secs: u64,
    reported_at_nanos: u32,
    attempt: ResumeAttempt,
    #[serde(default, skip_serializing_if = "is_false")]
    was_working: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

enum StoreState {
    #[cfg(test)]
    Memory(BTreeMap<ViewId, StoredResume>),
    Kept {
        file: PathBuf,
        records: BTreeMap<ViewId, StoredResume>,
        written: Option<Vec<u8>>,
    },
    Unkept(String),
}

impl From<PrivateFileError> for MarkTriedError {
    fn from(error: PrivateFileError) -> Self {
        match error {
            PrivateFileError::Changed(why) => MarkTriedError::Unkept(why),
            PrivateFileError::Io(why) => MarkTriedError::Io(why),
        }
    }
}

pub struct ResumeStore {
    state: StoreState,
}

impl ResumeStore {
    #[must_use]
    pub fn open(projects_kept: bool) -> (Self, Option<String>) {
        if !projects_kept {
            let why = "resume store disabled: projects are unkept".to_owned();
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
                let why = format!("resume store disabled: {unset}");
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
        match load_file(&path) {
            Ok((records, warning, written)) => (
                Self {
                    state: StoreState::Kept {
                        file: path,
                        records,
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
    pub fn get(&self, terminal: ViewId) -> Option<&StoredResume> {
        self.records().and_then(|records| records.get(&terminal))
    }

    #[must_use]
    pub fn matches_pending(
        &self,
        terminal: ViewId,
        source: RecordSource,
        record: &ResumeRecord,
        was_working: bool,
    ) -> bool {
        is_same_pending(self.get(terminal), source, record, was_working)
    }

    #[must_use]
    pub fn has_working_pending(&self) -> bool {
        self.records().is_some_and(|records| {
            records
                .values()
                .any(|stored| !stored.attempt.is_tried() && stored.was_working)
        })
    }

    #[must_use]
    pub fn working_pending_views(&self) -> BTreeSet<ViewId> {
        self.records()
            .map(|records| {
                records
                    .iter()
                    .filter(|(_, stored)| !stored.attempt.is_tried() && stored.was_working)
                    .map(|(&view, _)| view)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    #[must_use]
    pub fn all(&self) -> Option<&BTreeMap<ViewId, StoredResume>> {
        self.records()
    }

    fn records(&self) -> Option<&BTreeMap<ViewId, StoredResume>> {
        match &self.state {
            StoreState::Kept { records, .. } => Some(records),
            #[cfg(test)]
            StoreState::Memory(records) => Some(records),
            StoreState::Unkept(_) => None,
        }
    }

    fn persist(&mut self, next: BTreeMap<ViewId, StoredResume>) -> Result<(), PrivateFileError> {
        assert!(next.len() <= VIEWS_MAX);
        let StoreState::Kept {
            file,
            records,
            written,
        } = &mut self.state
        else {
            unreachable!("only kept resume stores persist");
        };
        assert!(records.len() <= VIEWS_MAX);
        match state::check_unchanged(file, written.as_deref(), PRIVATE_FILE) {
            Ok(()) => {}
            Err(PrivateFileError::Changed(why)) => {
                log::say(&why);
                self.state = StoreState::Unkept(why.clone());
                return Err(PrivateFileError::Changed(why));
            }
            Err(PrivateFileError::Io(why)) => return Err(PrivateFileError::Io(why)),
        }
        let payload = write_file(file, &next)
            .map_err(|error| PrivateFileError::Io(format!("{}: {error}", file.display())))?;
        assert!(payload.len() <= STORE_BYTES_MAX);
        *records = next;
        *written = Some(payload);
        assert!(records.len() <= VIEWS_MAX);
        assert!(written.is_some());
        Ok(())
    }

    pub fn upsert(
        &mut self,
        terminal: ViewId,
        source: RecordSource,
        record: OwnedResumeRecord,
    ) -> Result<(), String> {
        self.upsert_working(terminal, source, record, false)
    }

    pub fn upsert_working(
        &mut self,
        terminal: ViewId,
        source: RecordSource,
        record: OwnedResumeRecord,
        was_working: bool,
    ) -> Result<(), String> {
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(records) => {
                if is_same_pending(
                    records.get(&terminal),
                    source,
                    record.as_record(),
                    was_working,
                ) {
                    return Ok(());
                }
                insert_bounded(records, terminal, source, record, was_working);
                return Ok(());
            }
            StoreState::Kept { records, .. } => {
                if is_same_pending(
                    records.get(&terminal),
                    source,
                    record.as_record(),
                    was_working,
                ) {
                    return Ok(());
                }
                let mut next = records.clone();
                insert_bounded(&mut next, terminal, source, record, was_working);
                next
            }
        };
        self.persist(next).map_err(PrivateFileError::into_string)
    }

    pub fn mark_tried(&mut self, terminal: ViewId) -> Result<(), MarkTriedError> {
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(MarkTriedError::Unkept(why.clone())),
            #[cfg(test)]
            StoreState::Memory(records) => {
                let entry = records.get_mut(&terminal).ok_or(MarkTriedError::Missing)?;
                if entry.attempt.is_tried() {
                    return Err(MarkTriedError::AlreadyTried);
                }
                entry.attempt = ResumeAttempt::Tried;
                entry.was_working = false;
                return Ok(());
            }
            StoreState::Kept { records, .. } => {
                let entry = records.get(&terminal).ok_or(MarkTriedError::Missing)?;
                if entry.attempt.is_tried() {
                    return Err(MarkTriedError::AlreadyTried);
                }
                let mut next = records.clone();
                let next_entry = next.get_mut(&terminal).expect("checked entry exists");
                next_entry.attempt = ResumeAttempt::Tried;
                next_entry.was_working = false;
                next
            }
        };
        self.persist(next).map_err(MarkTriedError::from)
    }

    pub fn remove(&mut self, terminal: ViewId) -> Result<(), String> {
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(records) => {
                records.remove(&terminal);
                return Ok(());
            }
            StoreState::Kept { records, .. } => {
                if !records.contains_key(&terminal) {
                    return Ok(());
                }
                let mut next = records.clone();
                let removed = next.remove(&terminal);
                assert!(removed.is_some());
                next
            }
        };
        self.persist(next).map_err(PrivateFileError::into_string)
    }

    pub fn remove_many(&mut self, terminals: &[ViewId]) -> Result<(), String> {
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(records) => {
                for terminal in terminals {
                    records.remove(terminal);
                }
                return Ok(());
            }
            StoreState::Kept { records, .. } => {
                if !terminals
                    .iter()
                    .any(|terminal| records.contains_key(terminal))
                {
                    return Ok(());
                }
                let mut next = records.clone();
                for terminal in terminals {
                    next.remove(terminal);
                }
                next
            }
        };
        self.persist(next).map_err(PrivateFileError::into_string)
    }

    pub fn apply_batch(&mut self, changes: BTreeMap<ViewId, BatchChange>) -> Result<(), String> {
        assert!(changes.len() <= VIEWS_MAX);
        if changes.is_empty() {
            return Ok(());
        }
        let next = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(records) => {
                assert!(records.len() <= VIEWS_MAX);
                let mut upserts = Vec::new();
                for (terminal, change) in changes {
                    match change {
                        BatchChange::Remove => {
                            records.remove(&terminal);
                        }
                        BatchChange::Upsert {
                            source,
                            record,
                            was_working,
                        } => upserts.push((terminal, source, record, was_working)),
                    }
                }
                for (terminal, source, record, was_working) in upserts {
                    if is_same_pending(
                        records.get(&terminal),
                        source,
                        record.as_record(),
                        was_working,
                    ) {
                        continue;
                    }
                    insert_bounded(records, terminal, source, record, was_working);
                }
                assert!(records.len() <= VIEWS_MAX);
                return Ok(());
            }
            StoreState::Kept { records, .. } => {
                assert!(records.len() <= VIEWS_MAX);
                let mut next: Option<BTreeMap<ViewId, StoredResume>> = None;
                let mut upserts = Vec::new();
                for (terminal, change) in changes {
                    match change {
                        BatchChange::Remove => {
                            let current = next.as_ref().unwrap_or(records);
                            if !current.contains_key(&terminal) {
                                continue;
                            }
                            let target = next.get_or_insert_with(|| records.clone());
                            let removed = target.remove(&terminal);
                            assert!(removed.is_some());
                        }
                        BatchChange::Upsert {
                            source,
                            record,
                            was_working,
                        } => upserts.push((terminal, source, record, was_working)),
                    }
                }
                for (terminal, source, record, was_working) in upserts {
                    let current = next.as_ref().unwrap_or(records);
                    if is_same_pending(
                        current.get(&terminal),
                        source,
                        record.as_record(),
                        was_working,
                    ) {
                        continue;
                    }
                    let target = next.get_or_insert_with(|| records.clone());
                    insert_bounded(target, terminal, source, record, was_working);
                }
                let Some(next) = next else {
                    return Ok(());
                };
                next
            }
        };
        self.persist(next).map_err(PrivateFileError::into_string)
    }

    pub fn retain_views(&mut self, live: &BTreeSet<ViewId>) -> Result<usize, String> {
        let (next, removed) = match &mut self.state {
            StoreState::Unkept(why) => return Err(why.clone()),
            #[cfg(test)]
            StoreState::Memory(records) => {
                let before = records.len();
                records.retain(|id, _| live.contains(id));
                return Ok(before - records.len());
            }
            StoreState::Kept { records, .. } => {
                let removed = records.keys().filter(|id| !live.contains(id)).count();
                if removed == 0 {
                    return Ok(0);
                }
                let mut next = records.clone();
                next.retain(|id, _| live.contains(id));
                (next, removed)
            }
        };
        self.persist(next).map_err(PrivateFileError::into_string)?;
        Ok(removed)
    }
}

pub enum BatchChange {
    Upsert {
        source: RecordSource,
        record: OwnedResumeRecord,
        was_working: bool,
    },
    Remove,
}

fn is_same_pending(
    existing: Option<&StoredResume>,
    source: RecordSource,
    candidate: &ResumeRecord,
    was_working: bool,
) -> bool {
    existing.is_some_and(|existing| {
        let kept = existing.record.as_record();
        existing.attempt == ResumeAttempt::Pending
            && existing.source == source
            && existing.was_working == was_working
            && kept.uid() == candidate.uid()
            && kept.pid() == candidate.pid()
            && kept.proc_start() == candidate.proc_start()
            && kept.argv() == candidate.argv()
            && kept.cwd() == candidate.cwd()
            && kept.placement() == candidate.placement()
            && kept.process_argv() == candidate.process_argv()
    })
}

fn insert_bounded(
    records: &mut BTreeMap<ViewId, StoredResume>,
    terminal: ViewId,
    source: RecordSource,
    record: OwnedResumeRecord,
    was_working: bool,
) {
    let is_new = !records.contains_key(&terminal);
    if is_new && records.len() >= VIEWS_MAX {
        let oldest = records
            .iter()
            .min_by_key(|(id, entry)| (entry.record.as_record().reported_at(), *id))
            .map(|(&id, _)| id);
        if let Some(oldest) = oldest {
            let evicted = records.remove(&oldest);
            assert!(evicted.is_some());
        }
    }
    if is_new {
        assert!(records.len() < VIEWS_MAX);
    }
    records.insert(
        terminal,
        StoredResume {
            source,
            record,
            attempt: ResumeAttempt::Pending,
            was_working,
        },
    );
    assert!(records.len() <= VIEWS_MAX);
}

pub fn forget_in(state_dir: &Path) -> Result<(), String> {
    state::remove_private(&state_dir.join(DIR_NAME).join(FILE_NAME))
}

type LoadedFile = (
    BTreeMap<ViewId, StoredResume>,
    Option<String>,
    Option<Vec<u8>>,
);

fn load_file(path: &Path) -> Result<LoadedFile, String> {
    let our_uid = rustix::process::getuid().as_raw();
    let Some(raw) = state::read_private(path, PRIVATE_FILE)? else {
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
    let mut records = BTreeMap::new();
    let mut discarded: usize = 0;
    for (id_str, entry) in disk.records {
        if records.len() >= VIEWS_MAX {
            discarded += 1;
            continue;
        }
        let Ok(id) = id_str.parse::<Id>() else {
            discarded += 1;
            continue;
        };
        if entry.uid != our_uid {
            discarded += 1;
            continue;
        }
        let Some(stored) = parse_disk_entry(entry) else {
            discarded += 1;
            continue;
        };
        records.insert(ViewId::new(id), stored);
    }
    assert!(records.len() <= VIEWS_MAX);
    let warning = (discarded > 0)
        .then(|| format!("discarded {discarded} invalid or cross-user resume record(s)"));
    Ok((records, warning, Some(raw)))
}

fn parse_disk_entry(entry: DiskEntry) -> Option<StoredResume> {
    if entry.attempt.is_tried() && entry.was_working {
        return None;
    }
    let pid = ProcessPid::parse(entry.pid).ok()?;
    let proc_start = ProcStart::parse(entry.proc_start).ok()?;
    let process_name = ProcessName::parse(entry.process_name).ok()?;
    let process_exe = entry.process_exe.map(ProcessExe::parse).transpose().ok()?;
    let process_argv = entry
        .process_argv
        .map(ProcessArgv::parse)
        .transpose()
        .ok()?;
    let argv = ResumeArgv::parse(entry.argv).ok()?;
    let cwd = match entry.cwd {
        Some(DiskCwd::Explicit(dir)) => {
            Some(ResumeCwdSource::Explicit(ResumeCwd::parse(&dir).ok()?))
        }
        Some(DiskCwd::Inferred(dir)) => {
            Some(ResumeCwdSource::Inferred(ResumeCwd::parse(&dir).ok()?))
        }
        None => None,
    };
    let reported_at =
        ReportedAt::from_parts(entry.reported_at_secs, entry.reported_at_nanos).ok()?;
    let record = OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
        pid,
        proc_start,
        entry.uid,
        process_name,
        process_exe,
        process_argv,
        entry.placement.into(),
        argv,
        cwd,
        reported_at,
    ))?;
    Some(StoredResume {
        source: entry.source,
        record,
        attempt: entry.attempt,
        was_working: entry.was_working,
    })
}

fn write_file(path: &Path, records: &BTreeMap<ViewId, StoredResume>) -> io::Result<Vec<u8>> {
    assert!(records.len() <= VIEWS_MAX);
    let mut disk_records = BTreeMap::new();
    for (&terminal, stored) in records {
        assert!(
            !stored.attempt.is_tried() || !stored.was_working,
            "a tried resume record is never marked working"
        );
        let record = stored.record.as_record();
        let cwd = record.cwd().map(|source| match source {
            ResumeCwdSource::Explicit(dir) => DiskCwd::Explicit(dir.as_str().to_owned()),
            ResumeCwdSource::Inferred(dir) => DiskCwd::Inferred(dir.as_str().to_owned()),
        });
        let reported_at = record.reported_at();
        disk_records.insert(
            terminal.to_string(),
            DiskEntry {
                source: stored.source,
                pid: record.pid().get(),
                proc_start: record.proc_start().as_str().to_owned(),
                uid: record.uid(),
                process_name: record.process_name().as_str().to_owned(),
                process_exe: record.process_exe().map(|exe| exe.as_str().to_owned()),
                process_argv: record.process_argv().map(|argv| argv.words().to_vec()),
                placement: record.placement().into(),
                argv: record.argv().words().to_vec(),
                cwd,
                reported_at_secs: reported_at.secs(),
                reported_at_nanos: reported_at.nanos(),
                attempt: stored.attempt,
                was_working: stored.was_working,
            },
        );
    }
    let payload = serde_json::to_vec(&DiskFile {
        version: STORE_VERSION,
        records: disk_records,
    })
    .map_err(io::Error::other)?;
    state::write_private(path, &payload, PRIVATE_FILE)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

    use super::*;

    fn terminal_id(raw: u64) -> ViewId {
        ViewId::of(raw).unwrap()
    }

    fn record_at(uid: u32, program: &str, secs: u64) -> ResumeRecord {
        ResumeRecord::new(
            ProcessPid::new(55).unwrap(),
            ProcStart::parse("99".to_owned()).unwrap(),
            uid,
            ProcessName::from_os(program),
            Some(ProcessExe::parse(format!("/usr/bin/{program}")).unwrap()),
            Some(ProcessArgv::bounded(vec![program.to_owned()])),
            ProcessPlacement::ShellHosted,
            ResumeArgv::parse(vec![program.to_owned()]).unwrap(),
            Some(ResumeCwdSource::Explicit(ResumeCwd::parse("/tmp").unwrap())),
            ReportedAt::from_parts(secs, 0).unwrap(),
        )
    }

    fn record(uid: u32, program: &str) -> ResumeRecord {
        record_at(uid, program, 1_800_000_000)
    }

    fn owned_record_at(program: &str, secs: u64) -> OwnedResumeRecord {
        let uid = rustix::process::getuid().as_raw();
        OwnedResumeRecord::try_for_current_user(record_at(uid, program, secs)).unwrap()
    }

    fn owned_record(program: &str) -> OwnedResumeRecord {
        owned_record_at(program, 1_800_000_000)
    }

    #[test]
    fn store_persists_with_0700_dir_and_0600_file_and_tracks_tried() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let id = terminal_id(7);

        let (mut store, warning) = ResumeStore::open_at(file.clone());
        assert_eq!(warning, None);
        assert_eq!(store.unkept(), None);
        store
            .upsert(id, RecordSource::Osc7577, owned_record("nvim"))
            .unwrap();

        let dir_mode = fs::metadata(file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        assert_eq!(
            store.mark_tried(terminal_id(99)),
            Err(MarkTriedError::Missing)
        );
        store.mark_tried(id).unwrap();
        assert_eq!(store.mark_tried(id), Err(MarkTriedError::AlreadyTried));

        let (reloaded, warning) = ResumeStore::open_at(file);
        assert_eq!(warning, None);
        let entry = reloaded.get(id).unwrap();
        assert_eq!(entry.attempt, ResumeAttempt::Tried);
        assert_eq!(entry.record.as_record().argv().program(), "nvim");
    }

    #[test]
    fn store_rejects_foreign_uid_and_preserves_unreadable_file_without_overwriting() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let uid = rustix::process::getuid().as_raw();
        let id = terminal_id(9);

        assert!(OwnedResumeRecord::try_for_current_user(record(uid + 1, "nvim")).is_none());

        let (mut store, _) = ResumeStore::open_at(file.clone());
        assert!(store.all().unwrap().is_empty());

        store
            .upsert(id, RecordSource::Osc7577, owned_record("nvim"))
            .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let (mut rejected, warning) = ResumeStore::open_at(file.clone());
        assert!(rejected.unkept().is_some());
        assert!(warning.unwrap().contains("other users"));
        assert!(
            rejected
                .upsert(id, RecordSource::Osc7577, owned_record("vim"))
                .is_err()
        );

        let newer = r#"{"version": 99, "records": {}}"#;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&file, newer).unwrap();
        let (mut future, warning) = ResumeStore::open_at(file.clone());
        assert!(future.unkept().is_some());
        assert!(warning.unwrap().contains("unsupported version 99"));
        assert!(
            future
                .upsert(id, RecordSource::Osc7577, owned_record("vim"))
                .is_err()
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), newer);

        let unknown_field = r#"{"version": 1, "records": {}, "extra": true}"#;
        fs::write(&file, unknown_field).unwrap();
        let (unknown, warning) = ResumeStore::open_at(file.clone());
        assert!(unknown.unkept().is_some());
        assert!(warning.unwrap().contains("unknown field"));
        assert_eq!(fs::read_to_string(&file).unwrap(), unknown_field);
    }

    #[test]
    fn failed_persist_leaves_in_memory_state_unchanged() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let id1 = terminal_id(1);
        let id2 = terminal_id(2);

        let (mut store, _) = ResumeStore::open_at(file.clone());
        store
            .upsert(id1, RecordSource::Osc7577, owned_record("nvim"))
            .unwrap();
        fs::set_permissions(file.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            store
                .upsert(id2, RecordSource::Osc7577, owned_record("vim"))
                .is_err()
        );
        assert!(store.get(id2).is_none());
        assert!(matches!(store.mark_tried(id1), Err(MarkTriedError::Io(_))));
        assert_eq!(store.get(id1).unwrap().attempt, ResumeAttempt::Pending);
        assert!(store.remove(id1).is_err());
        assert!(store.get(id1).is_some());

        fs::set_permissions(file.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn external_edit_transitions_store_to_unkept_without_overwriting() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let id1 = terminal_id(1);
        let id2 = terminal_id(2);

        let (mut store, _) = ResumeStore::open_at(file.clone());
        store
            .upsert(id1, RecordSource::Osc7577, owned_record("nvim"))
            .unwrap();
        let edited = r#"{"version": 99, "records": {}}"#;
        fs::write(&file, edited).unwrap();

        let err = store
            .upsert(id2, RecordSource::Osc7577, owned_record("vim"))
            .unwrap_err();
        assert!(err.contains("it changed since luned read it"), "{err}");
        assert!(store.unkept().is_some());
        assert_eq!(fs::read_to_string(&file).unwrap(), edited);
        assert!(matches!(
            store.mark_tried(id1),
            Err(MarkTriedError::Unkept(_))
        ));
    }

    #[test]
    fn retain_views_prunes_orphans_without_touching_live_records() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let live_id = terminal_id(1);
        let orphan_id = terminal_id(2);

        let (mut store, _) = ResumeStore::open_at(file.clone());
        let live = BTreeSet::from([live_id]);
        assert_eq!(store.retain_views(&live).unwrap(), 0);
        assert!(!file.exists(), "pruning with no orphans does not write");

        store
            .upsert(live_id, RecordSource::Osc7577, owned_record("nvim"))
            .unwrap();
        store
            .upsert(orphan_id, RecordSource::Synthesized, owned_record("claude"))
            .unwrap();
        assert_eq!(store.retain_views(&live).unwrap(), 1);
        assert!(store.get(live_id).is_some());
        assert!(store.get(orphan_id).is_none());

        let (reloaded, warning) = ResumeStore::open_at(file);
        assert_eq!(warning, None);
        assert!(reloaded.get(live_id).is_some());
        assert!(reloaded.get(orphan_id).is_none());
    }

    #[test]
    fn store_evicts_oldest_at_views_max_and_discards_corrupt_disk_entries() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let uid = rustix::process::getuid().as_raw();

        let mut store = ResumeStore::in_memory();
        for raw_id in 1..=u64::try_from(VIEWS_MAX + 2).unwrap() {
            let rec = owned_record_at("nvim", 1_800_000_000 + raw_id);
            store
                .upsert(terminal_id(raw_id), RecordSource::Osc7577, rec)
                .unwrap();
        }
        assert_eq!(store.all().unwrap().len(), VIEWS_MAX);
        assert!(store.get(terminal_id(1)).is_none());
        assert!(store.get(terminal_id(2)).is_none());
        assert!(
            store
                .get(terminal_id(u64::try_from(VIEWS_MAX + 2).unwrap()))
                .is_some()
        );

        let dir = file.parent().unwrap();
        DirBuilder::new().mode(0o700).create(dir).unwrap();
        let corrupt = serde_json::json!({
            "version": 1,
            "records": {
                "1": {
                    "source": "osc7577",
                    "pid": 0,
                    "proc_start": "99",
                    "uid": uid,
                    "process_name": "nvim",
                    "process_exe": null,
                    "process_argv": null,
                    "placement": "shell_hosted",
                    "argv": ["nvim"],
                    "cwd": { "kind": "explicit", "path": "/tmp" },
                    "reported_at_secs": 1800000000u64,
                    "reported_at_nanos": 0u32,
                    "attempt": "pending"
                },
                "2": {
                    "source": "osc7577",
                    "pid": 42,
                    "proc_start": "99",
                    "uid": uid,
                    "process_name": "nvim",
                    "process_exe": null,
                    "process_argv": null,
                    "placement": "shell_hosted",
                    "argv": ["nvim"],
                    "cwd": { "kind": "explicit", "path": "/tmp" },
                    "reported_at_secs": u64::MAX,
                    "reported_at_nanos": 0u32,
                    "attempt": "pending"
                },
                "3": {
                    "source": "osc7577",
                    "pid": 43,
                    "proc_start": "99",
                    "uid": uid,
                    "process_name": "claude",
                    "process_exe": null,
                    "process_argv": null,
                    "placement": "shell_hosted",
                    "argv": ["claude", "--resume", "abc"],
                    "cwd": { "kind": "explicit", "path": "/tmp" },
                    "reported_at_secs": 1800000000u64,
                    "reported_at_nanos": 0u32,
                    "attempt": "tried",
                    "was_working": true
                }
            }
        });
        let mut handle = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&file)
            .unwrap();
        handle.write_all(corrupt.to_string().as_bytes()).unwrap();
        drop(handle);

        let (loaded, warning) = ResumeStore::open_at(file);
        assert!(loaded.all().unwrap().is_empty());
        assert!(warning.unwrap().contains("discarded 3"));
    }

    #[test]
    fn apply_batch_persists_mixed_upserts_and_removals_and_skips_noop_batches() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("resume").join("records.json");
        let (mut store, warning) = ResumeStore::open_at(file.clone());
        assert_eq!(warning, None);

        let initial: BTreeMap<ViewId, BatchChange> = (1..=32)
            .map(|raw_id| {
                (
                    terminal_id(raw_id),
                    BatchChange::Upsert {
                        source: RecordSource::Osc7577,
                        record: owned_record_at("claude", 1_800_000_000 + raw_id),
                        was_working: raw_id % 2 == 0,
                    },
                )
            })
            .collect();
        store.apply_batch(initial).unwrap();
        assert_eq!(store.all().unwrap().len(), 32);

        let mixed = BTreeMap::from([
            (
                terminal_id(1),
                BatchChange::Upsert {
                    source: RecordSource::Osc7577,
                    record: owned_record_at("codex", 1_800_000_500),
                    was_working: true,
                },
            ),
            (terminal_id(2), BatchChange::Remove),
            (terminal_id(999), BatchChange::Remove),
            (
                terminal_id(33),
                BatchChange::Upsert {
                    source: RecordSource::Synthesized,
                    record: owned_record_at("claude", 1_800_000_501),
                    was_working: false,
                },
            ),
        ]);
        store.apply_batch(mixed).unwrap();
        assert_eq!(store.all().unwrap().len(), 32);
        assert_eq!(
            store
                .get(terminal_id(1))
                .unwrap()
                .record
                .as_record()
                .argv()
                .program(),
            "codex"
        );
        assert!(store.get(terminal_id(1)).unwrap().was_working);
        assert!(store.get(terminal_id(2)).is_none());
        assert_eq!(
            store.get(terminal_id(33)).unwrap().source,
            RecordSource::Synthesized
        );

        let external = br#"{"version":1,"records":{}}"#;
        fs::write(&file, external).unwrap();
        let noop = BTreeMap::from([
            (
                terminal_id(1),
                BatchChange::Upsert {
                    source: RecordSource::Osc7577,
                    record: owned_record_at("codex", 1_800_000_500),
                    was_working: true,
                },
            ),
            (terminal_id(2), BatchChange::Remove),
        ]);
        store.apply_batch(noop).unwrap();
        assert_eq!(store.unkept(), None);

        let err = store
            .apply_batch(BTreeMap::from([(
                terminal_id(34),
                BatchChange::Upsert {
                    source: RecordSource::Osc7577,
                    record: owned_record_at("nvim", 1_800_000_600),
                    was_working: false,
                },
            )]))
            .unwrap_err();
        assert!(err.contains("changed"));
        assert!(store.unkept().is_some());
        assert_eq!(fs::read(&file).unwrap(), external);
    }

    #[test]
    fn apply_batch_applies_removals_before_upserts_at_capacity() {
        let mut store = ResumeStore::in_memory();
        let cap = u64::try_from(VIEWS_MAX).unwrap();
        let initial: BTreeMap<ViewId, BatchChange> = (2..=(cap + 1))
            .map(|raw_id| {
                (
                    terminal_id(raw_id),
                    BatchChange::Upsert {
                        source: RecordSource::Osc7577,
                        record: owned_record_at("claude", 1_800_000_000 + raw_id),
                        was_working: false,
                    },
                )
            })
            .collect();
        store.apply_batch(initial).unwrap();
        assert_eq!(store.all().unwrap().len(), VIEWS_MAX);

        let batch = BTreeMap::from([
            (
                terminal_id(1),
                BatchChange::Upsert {
                    source: RecordSource::Osc7577,
                    record: owned_record_at("codex", 1_800_010_000),
                    was_working: true,
                },
            ),
            (terminal_id(cap + 1), BatchChange::Remove),
        ]);
        store.apply_batch(batch).unwrap();
        assert_eq!(store.all().unwrap().len(), VIEWS_MAX);
        assert!(store.get(terminal_id(1)).is_some());
        assert!(store.get(terminal_id(2)).is_some());
        assert!(store.get(terminal_id(cap + 1)).is_none());
    }
}

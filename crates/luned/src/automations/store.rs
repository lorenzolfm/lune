use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::agent::{Harness, LaunchOptions};
use serde::{Deserialize, Serialize};

use crate::api;
use crate::state::{self, PrivateFileSpec, WriteDurability};
use crate::tz;

use super::schedule::{MISSED_RUN_GRACE_MINUTES_MAX, Schedule};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredHarness {
    Claude,
    Pi,
    Antigravity,
    Codex,
}

impl From<Harness> for StoredHarness {
    fn from(harness: Harness) -> StoredHarness {
        match harness {
            Harness::ClaudeCode => StoredHarness::Claude,
            Harness::Pi => StoredHarness::Pi,
            Harness::Antigravity => StoredHarness::Antigravity,
            Harness::Codex => StoredHarness::Codex,
        }
    }
}

impl From<StoredHarness> for Harness {
    fn from(harness: StoredHarness) -> Harness {
        match harness {
            StoredHarness::Claude => Harness::ClaudeCode,
            StoredHarness::Pi => Harness::Pi,
            StoredHarness::Antigravity => Harness::Antigravity,
            StoredHarness::Codex => Harness::Codex,
        }
    }
}

pub const JOBS_FILE_NAME: &str = "automations.json";
pub const RUNS_FILE_NAME: &str = "automation_runs.json";

pub const JOBS_MAX: usize = 256;
pub const RUNS_PER_JOB_MAX: usize = 200;
pub const SUMMARY_BYTES_MAX: usize = 4 * 1024;
pub const ERROR_BYTES_MAX: usize = 1024;
pub const JOBS_BYTES_MAX: usize = 512 * 1024;
pub const RUNS_BYTES_MAX: usize = 4 * 1024 * 1024;
pub const NAME_BYTES_MAX: usize = 128;
pub const PROJECT_BYTES_MAX: usize = 1024;
pub const PROMPT_BYTES_MAX: usize = 32 * 1024;
pub const PRECHECK_BYTES_MAX: usize = 4 * 1024;
pub const EXTRA_ARGS_MAX: usize = 32;
pub const EXTRA_ARG_BYTES_MAX: usize = 512;
pub const DEFAULT_PRECHECK_TIMEOUT_SECS: u32 = 30;
pub const PRECHECK_TIMEOUT_SECS_MAX: u32 = 300;

const STORE_VERSION: u32 = 1;
const RUN_EVICTIONS_MAX: usize = JOBS_MAX * RUNS_PER_JOB_MAX;

const JOBS_FILE_SPEC: PrivateFileSpec =
    PrivateFileSpec::new("automations store", ".automations", JOBS_BYTES_MAX);
const RUNS_FILE_SPEC: PrivateFileSpec =
    PrivateFileSpec::new("automation runs store", ".automation_runs", RUNS_BYTES_MAX);

const _: () = assert!(JOBS_MAX > 0);
const _: () = assert!(RUNS_PER_JOB_MAX > 0);
const _: () = assert!(JOBS_BYTES_MAX > 0);
const _: () = assert!(RUNS_BYTES_MAX > 0);
const _: () = assert!(DEFAULT_PRECHECK_TIMEOUT_SECS > 0);
const _: () = assert!(DEFAULT_PRECHECK_TIMEOUT_SECS <= PRECHECK_TIMEOUT_SECS_MAX);
const _: () = assert!(EXTRA_ARGS_MAX > 0);
const _: () = assert!(EXTRA_ARG_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    #[default]
    Fresh,
    Reuse,
}

impl SessionMode {
    pub fn of_api(raw: i32) -> Result<SessionMode, String> {
        match api::AutomationSessionMode::try_from(raw) {
            Ok(api::AutomationSessionMode::Unspecified | api::AutomationSessionMode::Fresh) => {
                Ok(SessionMode::Fresh)
            }
            Ok(api::AutomationSessionMode::Reuse) => Ok(SessionMode::Reuse),
            Err(_) => Err("unknown session_mode".to_owned()),
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::AutomationSessionMode {
        match self {
            SessionMode::Fresh => api::AutomationSessionMode::Fresh,
            SessionMode::Reuse => api::AutomationSessionMode::Reuse,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTrigger {
    Scheduled,
    Manual,
}

impl RunTrigger {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RunTrigger::Scheduled => "scheduled",
            RunTrigger::Manual => "manual",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Unspecified,
    Running,
    Succeeded,
    Failed,
    SkippedPrecheck,
    SkippedMissed,
    Quiet,
}

impl RunStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RunStatus::Unspecified => "never",
            RunStatus::Running => "running",
            RunStatus::Succeeded => "succeeded",
            RunStatus::Failed => "failed",
            RunStatus::SkippedPrecheck => "skipped_precheck",
            RunStatus::SkippedMissed => "skipped_missed",
            RunStatus::Quiet => "quiet",
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::AutomationRunStatus {
        match self {
            RunStatus::Unspecified => api::AutomationRunStatus::Unspecified,
            RunStatus::Running => api::AutomationRunStatus::Running,
            RunStatus::Succeeded => api::AutomationRunStatus::Succeeded,
            RunStatus::Failed => api::AutomationRunStatus::Failed,
            RunStatus::SkippedPrecheck => api::AutomationRunStatus::SkippedPrecheck,
            RunStatus::SkippedMissed => api::AutomationRunStatus::SkippedMissed,
            RunStatus::Quiet => api::AutomationRunStatus::Quiet,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredJob {
    pub id: String,
    pub name: String,
    pub project: String,
    pub prompt: String,
    pub schedule: Schedule,
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precheck: Option<String>,
    pub precheck_timeout_secs: u32,
    #[serde(default)]
    pub session_mode: SessionMode,
    pub missed_run_grace_minutes: u32,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub quiet: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<StoredHarness>,
    #[serde(default)]
    pub launch_options: LaunchOptions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_agent_args: Vec<String>,
    pub created_at_millis: u64,
    pub updated_at_millis: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_millis: Option<u64>,
    #[serde(default)]
    pub last_run_status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl StoredJob {
    #[must_use]
    pub fn harness(&self) -> Option<Harness> {
        self.harness.map(Harness::from)
    }

    #[must_use]
    pub fn effective_harness(&self) -> Harness {
        self.harness().unwrap_or(Harness::ClaudeCode)
    }

    #[must_use]
    pub fn next_run_at(&self) -> Option<SystemTime> {
        self.next_run_at_millis.map(millis_to_time)
    }

    #[must_use]
    pub fn last_run_at(&self) -> Option<SystemTime> {
        self.last_run_at_millis.map(millis_to_time)
    }

    pub fn validate_invariants(&self) -> Result<(), String> {
        if self.id.trim().is_empty() || self.id.trim() != self.id {
            return Err("automation id is invalid".to_owned());
        }
        if self.name.trim().is_empty()
            || self.name.trim() != self.name
            || self.name.len() > NAME_BYTES_MAX
            || self.name.chars().any(char::is_control)
        {
            return Err(format!("automation `{}` has invalid name", self.id));
        }
        if self.project.trim().is_empty() || self.project.len() > PROJECT_BYTES_MAX {
            return Err(format!("automation `{}` has invalid project", self.id));
        }
        if self.prompt.trim().is_empty() || self.prompt.len() > PROMPT_BYTES_MAX {
            return Err(format!("automation `{}` has invalid prompt", self.id));
        }
        tz::validate_zone(&self.timezone)?;
        if let Some(precheck) = &self.precheck
            && (precheck.trim().is_empty() || precheck.len() > PRECHECK_BYTES_MAX)
        {
            return Err(format!("automation `{}` has invalid precheck", self.id));
        }
        if self.precheck_timeout_secs == 0 || self.precheck_timeout_secs > PRECHECK_TIMEOUT_SECS_MAX
        {
            return Err(format!(
                "automation `{}` has invalid precheck_timeout_secs",
                self.id
            ));
        }
        if self.missed_run_grace_minutes > MISSED_RUN_GRACE_MINUTES_MAX {
            return Err(format!(
                "automation `{}` has invalid missed_run_grace_minutes",
                self.id
            ));
        }
        validate_extra_agent_args(&self.extra_agent_args)?;
        self.launch_options
            .validate(self.effective_harness())
            .map_err(|why| format!("automation `{}` launch_options: {why}", self.id))?;
        if self.paused && self.next_run_at_millis.is_some() {
            return Err(format!(
                "paused automation `{}` must not have next_run_at_millis",
                self.id
            ));
        }
        if self.session_mode == SessionMode::Fresh && self.session_id.is_some() {
            return Err(format!(
                "fresh-session automation `{}` must not carry session_id",
                self.id
            ));
        }
        if self.updated_at_millis < self.created_at_millis {
            return Err(format!(
                "automation `{}` updated_at precedes created_at",
                self.id
            ));
        }
        if self.last_run_status == RunStatus::Running {
            return Err(format!(
                "stored automation `{}` must not persist running status",
                self.id
            ));
        }
        if self.last_run_at_millis.is_some() != (self.last_run_status != RunStatus::Unspecified) {
            return Err(format!(
                "automation `{}` last_run_at and last_run_status disagree",
                self.id
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn to_api(&self) -> api::AutomationJob {
        self.to_api_with_running(false)
    }

    #[must_use]
    pub fn to_api_with_running(&self, in_flight: bool) -> api::AutomationJob {
        let status = if in_flight {
            RunStatus::Running
        } else {
            self.last_run_status
        };
        api::AutomationJob {
            id: self.id.clone(),
            name: self.name.clone(),
            project: self.project.clone(),
            prompt: self.prompt.clone(),
            schedule: Some(self.schedule.to_api()),
            timezone: self.timezone.clone(),
            precheck: self.precheck.clone(),
            precheck_timeout_secs: self.precheck_timeout_secs,
            session_mode: self.session_mode.to_api().into(),
            missed_run_grace_minutes: self.missed_run_grace_minutes,
            paused: self.paused,
            quiet: self.quiet,
            harness: self.harness().map(|h| h.to_api().into()),
            launch_options: self.launch_options.to_api(),
            extra_agent_args: self.extra_agent_args.clone(),
            created_at: Some(prost_types::Timestamp::from(millis_to_time(
                self.created_at_millis,
            ))),
            updated_at: Some(prost_types::Timestamp::from(millis_to_time(
                self.updated_at_millis,
            ))),
            next_run_at: self.next_run_at().map(prost_types::Timestamp::from),
            last_run_at: self.last_run_at().map(prost_types::Timestamp::from),
            last_run_status: status.to_api().into(),
            session_id: self.session_id.clone(),
        }
    }
}

pub fn validate_extra_agent_args(args: &[String]) -> Result<(), String> {
    if args.len() > EXTRA_ARGS_MAX {
        return Err(format!(
            "extra_agent_args may have at most {EXTRA_ARGS_MAX} entries"
        ));
    }
    for arg in args {
        if arg.is_empty() {
            return Err("extra_agent_args entries must not be empty".to_owned());
        }
        if arg.len() > EXTRA_ARG_BYTES_MAX {
            return Err(format!(
                "extra_agent_args entry exceeds {EXTRA_ARG_BYTES_MAX} bytes"
            ));
        }
        if arg.contains('\0') {
            return Err("extra_agent_args entries must not contain NUL bytes".to_owned());
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredRun {
    pub id: String,
    pub job_id: String,
    pub job_name: String,
    pub trigger: RunTrigger,
    pub status: RunStatus,
    pub started_at_millis: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precheck_exit_code: Option<i32>,
}

impl StoredRun {
    pub fn validate_invariants(&self) -> Result<(), String> {
        if self.id.trim().is_empty()
            || self.job_id.trim().is_empty()
            || self.job_name.trim().is_empty()
        {
            return Err("stored run has blank identifier".to_owned());
        }
        if self.status == RunStatus::Unspecified || self.status == RunStatus::Running {
            return Err(format!(
                "stored run `{}` has non-terminal status `{}`",
                self.id,
                self.status.as_str()
            ));
        }
        let Some(finished_at_millis) = self.finished_at_millis else {
            return Err(format!("stored run `{}` is missing finished_at", self.id));
        };
        if finished_at_millis < self.started_at_millis {
            return Err(format!(
                "stored run `{}` finished_at precedes started_at",
                self.id
            ));
        }
        if self.precheck_exit_code.is_some() && self.status != RunStatus::SkippedPrecheck {
            return Err(format!(
                "stored run `{}` carries precheck_exit_code without skipped_precheck status",
                self.id
            ));
        }
        if let Some(summary) = &self.summary
            && summary.len() > SUMMARY_BYTES_MAX
        {
            return Err(format!("stored run `{}` summary exceeds cap", self.id));
        }
        if let Some(error) = &self.error
            && error.len() > ERROR_BYTES_MAX
        {
            return Err(format!("stored run `{}` error exceeds cap", self.id));
        }
        Ok(())
    }

    #[must_use]
    pub fn to_api(&self) -> api::AutomationRun {
        api::AutomationRun {
            id: self.id.clone(),
            job_id: self.job_id.clone(),
            job_name: self.job_name.clone(),
            trigger: self.trigger.as_str().to_owned(),
            status: self.status.to_api().into(),
            started_at: Some(prost_types::Timestamp::from(millis_to_time(
                self.started_at_millis,
            ))),
            finished_at: self
                .finished_at_millis
                .map(|m| prost_types::Timestamp::from(millis_to_time(m))),
            summary: self.summary.clone(),
            error: self.error.clone(),
            precheck_exit_code: self.precheck_exit_code,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobsDiskFile {
    version: u32,
    jobs: BTreeMap<String, StoredJob>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsDiskFile {
    version: u32,
    runs: BTreeMap<String, VecDeque<StoredRun>>,
}

enum StoreBacking {
    #[cfg(test)]
    Memory,
    Disk {
        jobs: StoreFile,
        runs: StoreFile,
    },
    Unopened,
}

enum StoreFile {
    Loaded(PathBuf),
    Unread { path: PathBuf, why: String },
}

impl StoreFile {
    fn load<T: Default>(path: PathBuf, load: impl FnOnce(&Path) -> Result<T, String>) -> (Self, T) {
        match load(&path) {
            Ok(found) => (Self::Loaded(path), found),
            Err(why) => (Self::Unread { path, why }, T::default()),
        }
    }

    fn unread(&self) -> Option<&str> {
        match self {
            Self::Loaded(_) => None,
            Self::Unread { why, .. } => Some(why),
        }
    }

    fn writable(&self) -> Result<&Path, String> {
        match self {
            Self::Loaded(path) => Ok(path),
            Self::Unread { path, why } => Err(format!(
                "{} did not load, and so it is left as it is: {why}",
                path.display()
            )),
        }
    }
}

pub struct AutomationStore {
    backing: StoreBacking,
    jobs: BTreeMap<String, StoredJob>,
    runs: BTreeMap<String, VecDeque<StoredRun>>,
}

impl AutomationStore {
    #[must_use]
    pub fn open(projects_kept: bool) -> (Self, Option<String>) {
        if !projects_kept {
            return (
                Self {
                    backing: StoreBacking::Unopened,
                    jobs: BTreeMap::new(),
                    runs: BTreeMap::new(),
                },
                None,
            );
        }
        let jobs_path = match state::path(JOBS_FILE_NAME) {
            Ok(path) => path,
            Err(unset) => {
                return (
                    Self {
                        backing: StoreBacking::Unopened,
                        jobs: BTreeMap::new(),
                        runs: BTreeMap::new(),
                    },
                    Some(format!("automations store disabled: {unset}")),
                );
            }
        };
        let runs_path = match state::path(RUNS_FILE_NAME) {
            Ok(path) => path,
            Err(unset) => {
                return (
                    Self {
                        backing: StoreBacking::Unopened,
                        jobs: BTreeMap::new(),
                        runs: BTreeMap::new(),
                    },
                    Some(format!("automations run store disabled: {unset}")),
                );
            }
        };
        Self::open_at(jobs_path, runs_path)
    }

    #[must_use]
    pub fn open_at(jobs_path: PathBuf, runs_path: PathBuf) -> (Self, Option<String>) {
        let (jobs_file, jobs) = StoreFile::load(jobs_path, load_jobs);
        let (runs_file, mut runs) = StoreFile::load(runs_path, load_runs);
        runs.retain(|job_id, queue| jobs.contains_key(job_id) && !queue.is_empty());
        assert!(jobs.len() <= JOBS_MAX);
        assert!(runs.len() <= JOBS_MAX);
        let warnings: Vec<&str> = [&jobs_file, &runs_file]
            .into_iter()
            .filter_map(StoreFile::unread)
            .collect();
        let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
        (
            Self {
                backing: StoreBacking::Disk {
                    jobs: jobs_file,
                    runs: runs_file,
                },
                jobs,
                runs,
            },
            warning,
        )
    }

    #[cfg(test)]
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            backing: StoreBacking::Memory,
            jobs: BTreeMap::new(),
            runs: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn jobs(&self) -> &BTreeMap<String, StoredJob> {
        &self.jobs
    }

    pub fn jobs_mut(&mut self) -> &mut BTreeMap<String, StoredJob> {
        &mut self.jobs
    }

    #[must_use]
    pub fn runs_for(&self, job_id: &str) -> Option<&VecDeque<StoredRun>> {
        self.runs.get(job_id)
    }

    #[must_use]
    pub fn all_runs(&self) -> &BTreeMap<String, VecDeque<StoredRun>> {
        &self.runs
    }

    pub fn push_run(&mut self, run: StoredRun) {
        assert_eq!(run.validate_invariants(), Ok(()));
        assert!(self.jobs.contains_key(&run.job_id));
        let queue = self.runs.entry(run.job_id.clone()).or_default();
        queue.push_front(run);
        while queue.len() > RUNS_PER_JOB_MAX {
            let _ = queue.pop_back();
        }
        assert!(queue.len() <= RUNS_PER_JOB_MAX);
        assert!(self.runs.len() <= JOBS_MAX);
    }

    pub fn remove_runs(&mut self, job_id: &str) {
        self.runs.remove(job_id);
    }

    pub fn save_jobs(&self) -> Result<(), String> {
        assert!(self.jobs.len() <= JOBS_MAX);
        for (key, job) in &self.jobs {
            assert_eq!(key, &job.id);
            assert_eq!(job.validate_invariants(), Ok(()));
        }
        let StoreBacking::Disk { jobs, .. } = &self.backing else {
            return Ok(());
        };
        let jobs_path = jobs.writable()?;
        let file = JobsDiskFile {
            version: STORE_VERSION,
            jobs: self.jobs.clone(),
        };
        let mut bytes = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        if bytes.len() > JOBS_BYTES_MAX {
            return Err(format!("automations store exceeds {JOBS_BYTES_MAX} bytes"));
        }
        state::write_private_in_standard_dir(
            jobs_path,
            &bytes,
            JOBS_FILE_SPEC,
            WriteDurability::Durable,
        )
        .map_err(|error| format!("could not write {}: {error}", jobs_path.display()))
    }

    pub fn save_runs(&mut self) -> Result<(), String> {
        assert!(self.runs.len() <= JOBS_MAX);
        for (key, queue) in &self.runs {
            assert!(queue.len() <= RUNS_PER_JOB_MAX);
            for run in queue {
                assert_eq!(key, &run.job_id);
                assert_eq!(run.validate_invariants(), Ok(()));
            }
        }
        let StoreBacking::Disk { runs, .. } = &self.backing else {
            return Ok(());
        };
        let runs_path = runs.writable()?.to_owned();
        let mut bytes = self.serialize_runs()?;
        if bytes.len() > RUNS_BYTES_MAX {
            for _ in 0..RUN_EVICTIONS_MAX {
                if !self.evict_oldest_run() {
                    break;
                }
                bytes = self.serialize_runs()?;
                if bytes.len() <= RUNS_BYTES_MAX {
                    break;
                }
            }
        }
        if bytes.len() > RUNS_BYTES_MAX {
            return Err(format!(
                "automations run history exceeds {RUNS_BYTES_MAX} bytes"
            ));
        }
        state::write_private_in_standard_dir(
            &runs_path,
            &bytes,
            RUNS_FILE_SPEC,
            WriteDurability::Durable,
        )
        .map_err(|error| format!("could not write {}: {error}", runs_path.display()))
    }

    fn serialize_runs(&self) -> Result<Vec<u8>, String> {
        let file = RunsDiskFile {
            version: STORE_VERSION,
            runs: self.runs.clone(),
        };
        let mut bytes = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    fn evict_oldest_run(&mut self) -> bool {
        let oldest_key = self
            .runs
            .iter()
            .filter_map(|(key, queue)| queue.back().map(|run| (run.started_at_millis, key.clone())))
            .min_by(|(a_ts, a_key), (b_ts, b_key)| a_ts.cmp(b_ts).then_with(|| a_key.cmp(b_key)))
            .map(|(_, key)| key);
        let Some(key) = oldest_key else {
            return false;
        };
        if let Some(queue) = self.runs.get_mut(&key) {
            let _ = queue.pop_back();
            if queue.is_empty() {
                self.runs.remove(&key);
            }
            return true;
        }
        false
    }
}

#[must_use]
pub fn time_to_millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

#[must_use]
pub fn millis_to_time(millis: u64) -> SystemTime {
    UNIX_EPOCH
        .checked_add(Duration::from_millis(millis))
        .unwrap_or(UNIX_EPOCH)
}

#[must_use]
pub fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let end = (0..=max_bytes)
        .rfind(|&idx| text.is_char_boundary(idx))
        .unwrap_or(0);
    let out = text[..end].to_owned();
    assert!(out.len() <= max_bytes);
    out
}

fn load_jobs(path: &Path) -> Result<BTreeMap<String, StoredJob>, String> {
    let Some(bytes) = state::read_private_in_standard_dir(path, JOBS_FILE_SPEC)? else {
        return Ok(BTreeMap::new());
    };
    let parsed: JobsDiskFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid automations store {}: {error}", path.display()))?;
    if parsed.version != STORE_VERSION {
        return Err(format!(
            "unsupported automations store version {} in {}",
            parsed.version,
            path.display()
        ));
    }
    if parsed.jobs.len() > JOBS_MAX {
        return Err(format!(
            "automations store {} exceeds {JOBS_MAX} jobs",
            path.display()
        ));
    }
    let mut seen_names = HashSet::with_capacity(parsed.jobs.len());
    for (key, job) in &parsed.jobs {
        if key != &job.id {
            return Err(format!(
                "automations store {} key `{key}` disagrees with job id `{}`",
                path.display(),
                job.id
            ));
        }
        job.validate_invariants()?;
        let lower = job.name.to_ascii_lowercase();
        if !seen_names.insert(lower) {
            return Err(format!(
                "automations store {} contains duplicate name `{}`",
                path.display(),
                job.name
            ));
        }
    }
    Ok(parsed.jobs)
}

fn load_runs(path: &Path) -> Result<BTreeMap<String, VecDeque<StoredRun>>, String> {
    let Some(bytes) = state::read_private_in_standard_dir(path, RUNS_FILE_SPEC)? else {
        return Ok(BTreeMap::new());
    };
    let mut parsed: RunsDiskFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid automation runs store {}: {error}", path.display()))?;
    if parsed.version != STORE_VERSION {
        return Err(format!(
            "unsupported automation runs version {} in {}",
            parsed.version,
            path.display()
        ));
    }
    if parsed.runs.len() > JOBS_MAX {
        return Err(format!(
            "automation runs store {} exceeds {JOBS_MAX} job buckets",
            path.display()
        ));
    }
    for (key, queue) in &mut parsed.runs {
        while queue.len() > RUNS_PER_JOB_MAX {
            let _ = queue.pop_back();
        }
        for run in queue.iter() {
            if key != &run.job_id {
                return Err(format!(
                    "automation runs store {} key `{key}` disagrees with run job_id `{}`",
                    path.display(),
                    run.job_id
                ));
            }
            run.validate_invariants()?;
        }
    }
    Ok(parsed.runs)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    use crate::automations::schedule::Preset;
    use crate::tz::TimeOfDay;

    fn sample_job(id: &str, name: &str) -> StoredJob {
        StoredJob {
            id: id.to_owned(),
            name: name.to_owned(),
            project: "/tmp/demo".to_owned(),
            prompt: "check prs".to_owned(),
            schedule: Schedule::Preset {
                preset: Preset::Weekdays,
                at_time: Some(TimeOfDay::new(9, 0).unwrap()),
            },
            timezone: "UTC".to_owned(),
            precheck: Some("git status --short".to_owned()),
            precheck_timeout_secs: 30,
            session_mode: SessionMode::Fresh,
            missed_run_grace_minutes: 15,
            paused: false,
            quiet: false,
            harness: Some(StoredHarness::from(Harness::ClaudeCode)),
            launch_options: LaunchOptions::default(),
            extra_agent_args: vec!["--verbose".to_owned()],
            created_at_millis: 1_700_000_000_000,
            updated_at_millis: 1_700_000_000_000,
            next_run_at_millis: Some(1_700_003_600_000),
            last_run_at_millis: None,
            last_run_status: RunStatus::Unspecified,
            session_id: None,
        }
    }

    #[test]
    fn atomic_private_persistence_reloads_jobs_and_bounded_runs() {
        let dir = tempfile::tempdir().unwrap();
        let jobs_path = dir.path().join(JOBS_FILE_NAME);
        let runs_path = dir.path().join(RUNS_FILE_NAME);

        let (mut store, warning) = AutomationStore::open_at(jobs_path.clone(), runs_path.clone());
        assert_eq!(warning, None);
        let job = sample_job("auto-1", "morning-triage");
        store.jobs_mut().insert(job.id.clone(), job.clone());
        store.save_jobs().unwrap();

        for idx in 0..(RUNS_PER_JOB_MAX + 25) {
            store.push_run(StoredRun {
                id: format!("run-{idx}"),
                job_id: job.id.clone(),
                job_name: job.name.clone(),
                trigger: RunTrigger::Scheduled,
                status: RunStatus::SkippedPrecheck,
                started_at_millis: 1_700_000_000_000 + u64::try_from(idx).unwrap() * 1000,
                finished_at_millis: Some(1_700_000_000_500 + u64::try_from(idx).unwrap() * 1000),
                summary: None,
                error: Some("precheck exited 1".to_owned()),
                precheck_exit_code: Some(1),
            });
        }
        store.save_runs().unwrap();

        let jobs_mode = fs::metadata(&jobs_path).unwrap().permissions().mode() & 0o777;
        let runs_mode = fs::metadata(&runs_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(jobs_mode, 0o600);
        assert_eq!(runs_mode, 0o600);

        let (reloaded, reload_warning) = AutomationStore::open_at(jobs_path, runs_path);
        assert_eq!(reload_warning, None);
        assert_eq!(reloaded.jobs().get("auto-1"), Some(&job));
        let reloaded_runs = reloaded.runs_for("auto-1").unwrap();
        assert_eq!(reloaded_runs.len(), RUNS_PER_JOB_MAX);
        assert_eq!(
            reloaded_runs.front().unwrap().id,
            format!("run-{}", RUNS_PER_JOB_MAX + 24)
        );
    }

    #[test]
    fn load_rejects_corrupt_invariants_in_persisted_store() {
        let dir = tempfile::tempdir().unwrap();
        let jobs_path = dir.path().join(JOBS_FILE_NAME);
        let runs_path = dir.path().join(RUNS_FILE_NAME);

        let mut bad = sample_job("auto-1", "broken");
        bad.paused = true;
        bad.next_run_at_millis = Some(1_700_003_600_000);
        let payload = serde_json::json!({
            "version": 1,
            "jobs": {
                "auto-1": bad,
            }
        });
        fs::write(&jobs_path, serde_json::to_vec(&payload).unwrap()).unwrap();
        fs::set_permissions(&jobs_path, fs::Permissions::from_mode(0o600)).unwrap();

        let (reloaded, warning) = AutomationStore::open_at(jobs_path, runs_path);
        assert!(reloaded.jobs().is_empty());
        let warning = warning.expect("expected invariant rejection warning");
        assert!(
            warning.contains("paused automation `auto-1` must not have next_run_at_millis"),
            "{warning}"
        );
    }

    #[test]
    fn load_rejects_symlinks_fifos_and_world_readable_files() {
        let dir = tempfile::tempdir().unwrap();
        let runs_path = dir.path().join(RUNS_FILE_NAME);

        let wide_jobs = dir.path().join("wide.json");
        let payload = serde_json::json!({
            "version": 1,
            "jobs": {},
        });
        fs::write(&wide_jobs, serde_json::to_vec(&payload).unwrap()).unwrap();
        fs::set_permissions(&wide_jobs, fs::Permissions::from_mode(0o644)).unwrap();
        let (reloaded, warning) = AutomationStore::open_at(wide_jobs.clone(), runs_path.clone());
        assert!(reloaded.jobs().is_empty());
        assert!(
            warning
                .as_deref()
                .is_some_and(|why| why.contains("accessible to other users")),
            "{warning:?}"
        );

        fs::set_permissions(&wide_jobs, fs::Permissions::from_mode(0o600)).unwrap();
        let link_jobs = dir.path().join("link.json");
        symlink(&wide_jobs, &link_jobs).unwrap();
        let (reloaded, warning) = AutomationStore::open_at(link_jobs, runs_path.clone());
        assert!(reloaded.jobs().is_empty());
        assert!(
            warning
                .as_deref()
                .is_some_and(|why| why.contains("is not a regular file")),
            "{warning:?}"
        );

        let fifo_jobs = dir.path().join("fifo.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_jobs)
            .status()
            .unwrap();
        assert!(status.success());
        let (reloaded, warning) = AutomationStore::open_at(fifo_jobs, runs_path);
        assert!(reloaded.jobs().is_empty());
        assert!(
            warning
                .as_deref()
                .is_some_and(|why| why.contains("is not a regular file")),
            "{warning:?}"
        );
    }

    #[test]
    fn a_store_that_does_not_load_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let jobs_path = dir.path().join(JOBS_FILE_NAME);
        let runs_path = dir.path().join(RUNS_FILE_NAME);
        let job = sample_job("auto-1", "morning-triage");
        let (mut store, _) = AutomationStore::open_at(jobs_path.clone(), runs_path.clone());
        store.jobs_mut().insert(job.id.clone(), job.clone());
        store.save_jobs().unwrap();
        store.save_runs().unwrap();

        for path in [&jobs_path, &runs_path] {
            let kept = fs::read(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
            let (mut store, warning) =
                AutomationStore::open_at(jobs_path.clone(), runs_path.clone());
            assert!(warning.is_some());
            store.jobs_mut().insert(job.id.clone(), job.clone());

            let (refused, saved) = if path == &jobs_path {
                (store.save_jobs(), store.save_runs())
            } else {
                (store.save_runs(), store.save_jobs())
            };
            let why = refused.unwrap_err();
            assert!(why.contains("accessible to other users"), "{why}");
            assert!(why.contains("left as it is"), "{why}");
            assert_eq!(saved, Ok(()));
            assert_eq!(fs::read(path).unwrap(), kept);
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let (reloaded, warning) = AutomationStore::open_at(jobs_path, runs_path);
        assert_eq!(warning, None);
        assert_eq!(reloaded.jobs().get("auto-1"), Some(&job));
    }
}

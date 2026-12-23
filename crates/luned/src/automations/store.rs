use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashSet, VecDeque};
use std::io;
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
        self.to_api_in_zone("")
    }

    #[must_use]
    pub fn to_api_in_zone(&self, timezone: &str) -> api::AutomationRun {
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
            timezone: timezone.to_owned(),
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
struct RunsDiskFile<'a> {
    version: u32,
    runs: Cow<'a, BTreeMap<String, VecDeque<StoredRun>>>,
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
        self.save_runs_with(Self::serialize_runs)
    }

    fn save_runs_with(
        &mut self,
        mut serialize: impl FnMut(&Self) -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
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
        let mut bytes = serialize(self)?;
        let mut remaining_budget = RUN_EVICTIONS_MAX;
        while bytes.len() > RUNS_BYTES_MAX && remaining_budget > 0 {
            let overflow = bytes.len() - RUNS_BYTES_MAX;
            let evicted = self.evict_runs_for_bytes(overflow, remaining_budget)?;
            if evicted == 0 {
                break;
            }
            remaining_budget = remaining_budget.saturating_sub(evicted);
            bytes = serialize(self)?;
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
            runs: Cow::Borrowed(&self.runs),
        };
        let mut bytes = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    fn evict_runs_for_bytes(
        &mut self,
        target_bytes: usize,
        budget: usize,
    ) -> Result<usize, String> {
        let mut heap: BinaryHeap<Reverse<(u64, String)>> = self
            .runs
            .iter()
            .filter_map(|(key, queue)| {
                queue
                    .back()
                    .map(|run| Reverse((run.started_at_millis, key.clone())))
            })
            .collect();
        let mut freed = 0usize;
        let mut evicted = 0usize;
        while freed < target_bytes && evicted < budget {
            let Some(Reverse((_, job_id))) = heap.pop() else {
                break;
            };
            let (run, next_ts) = {
                let Some(queue) = self.runs.get_mut(&job_id) else {
                    continue;
                };
                let Some(run) = queue.pop_back() else {
                    self.runs.remove(&job_id);
                    continue;
                };
                let next_ts = queue.back().map(|next| next.started_at_millis);
                (run, next_ts)
            };
            let emptied = if next_ts.is_some() {
                Emptied::Nothing
            } else {
                self.runs.remove(&job_id);
                if self.runs.is_empty() {
                    Emptied::Store
                } else {
                    Emptied::Bucket
                }
            };
            let delta = evicted_run_bytes(&job_id, &run, emptied)?;
            freed = freed.saturating_add(delta);
            evicted += 1;
            if let Some(ts) = next_ts {
                heap.push(Reverse((ts, job_id)));
            }
        }
        Ok(evicted)
    }
}

#[derive(Clone, Copy)]
enum Emptied {
    Nothing,
    Bucket,
    Store,
}

struct PrettyMeasure {
    bytes: usize,
    newlines: usize,
}

impl io::Write for PrettyMeasure {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes = self.bytes.saturating_add(buf.len());
        for &byte in buf {
            if byte == b'\n' {
                self.newlines = self.newlines.saturating_add(1);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn evicted_run_bytes(job_id: &str, run: &StoredRun, emptied: Emptied) -> Result<usize, String> {
    let mut run_measure = PrettyMeasure {
        bytes: 0,
        newlines: 0,
    };
    serde_json::to_writer_pretty(&mut run_measure, run).map_err(|error| error.to_string())?;
    let indented_run = run_measure
        .bytes
        .saturating_add(6usize.saturating_mul(run_measure.newlines.saturating_add(1)));
    let wrapper = match emptied {
        Emptied::Nothing => return Ok(indented_run.saturating_add(2)),
        Emptied::Bucket => 16,
        Emptied::Store => 18,
    };
    let mut key_measure = PrettyMeasure {
        bytes: 0,
        newlines: 0,
    };
    serde_json::to_writer(&mut key_measure, job_id).map_err(|error| error.to_string())?;
    Ok(indented_run
        .saturating_add(key_measure.bytes)
        .saturating_add(wrapper))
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
    let parsed: RunsDiskFile<'_> = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid automation runs store {}: {error}", path.display()))?;
    if parsed.version != STORE_VERSION {
        return Err(format!(
            "unsupported automation runs version {} in {}",
            parsed.version,
            path.display()
        ));
    }
    let mut runs = parsed.runs.into_owned();
    if runs.len() > JOBS_MAX {
        return Err(format!(
            "automation runs store {} exceeds {JOBS_MAX} job buckets",
            path.display()
        ));
    }
    for (key, queue) in &mut runs {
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
    Ok(runs)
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

    fn sample_run(
        id: &str,
        job_id: &str,
        job_name: &str,
        started_at_millis: u64,
        summary: Option<String>,
        error: Option<String>,
    ) -> StoredRun {
        StoredRun {
            id: id.to_owned(),
            job_id: job_id.to_owned(),
            job_name: job_name.to_owned(),
            trigger: RunTrigger::Scheduled,
            status: RunStatus::Succeeded,
            started_at_millis,
            finished_at_millis: Some(started_at_millis + 100),
            summary,
            error,
            precheck_exit_code: None,
        }
    }

    #[test]
    fn evicted_run_bytes_matches_pretty_json_diff_across_bucket_states() {
        let mut store = AutomationStore::in_memory();
        let job_a = sample_job("job-\"a\"\\1", "job-a");
        let job_b = sample_job("job-b", "job-b");
        store.jobs_mut().insert(job_a.id.clone(), job_a.clone());
        store.jobs_mut().insert(job_b.id.clone(), job_b.clone());

        store.push_run(sample_run(
            "run-1",
            &job_a.id,
            &job_a.name,
            1_700_000_001_000,
            Some("line1\n\"quoted\"\t\\slash".to_owned()),
            None,
        ));
        store.push_run(sample_run(
            "run-2",
            &job_a.id,
            &job_a.name,
            1_700_000_002_000,
            Some("second".to_owned()),
            None,
        ));
        store.push_run(sample_run(
            "run-3",
            &job_b.id,
            &job_b.name,
            1_700_000_003_000,
            Some("other bucket".to_owned()),
            None,
        ));

        let before = store.serialize_runs().unwrap().len();
        let popped = store.runs.get_mut(&job_a.id).unwrap().pop_back().unwrap();
        let delta = evicted_run_bytes(&job_a.id, &popped, Emptied::Nothing).unwrap();
        let after = store.serialize_runs().unwrap().len();
        assert_eq!(before - after, delta);

        let before = after;
        let popped = store.runs.get_mut(&job_a.id).unwrap().pop_back().unwrap();
        store.runs.remove(&job_a.id);
        let delta = evicted_run_bytes(&job_a.id, &popped, Emptied::Bucket).unwrap();
        let after = store.serialize_runs().unwrap().len();
        assert_eq!(before - after, delta);

        let before = after;
        let popped = store.runs.get_mut(&job_b.id).unwrap().pop_back().unwrap();
        store.runs.remove(&job_b.id);
        let delta = evicted_run_bytes(&job_b.id, &popped, Emptied::Store).unwrap();
        let after = store.serialize_runs().unwrap().len();
        assert_eq!(before - after, delta);
    }

    #[test]
    fn overflow_evicts_oldest_runs_in_batch_with_minimal_reserialization() {
        let dir = tempfile::tempdir().unwrap();
        let jobs_path = dir.path().join(JOBS_FILE_NAME);
        let runs_path = dir.path().join(RUNS_FILE_NAME);
        let (mut store, warning) = AutomationStore::open_at(jobs_path.clone(), runs_path.clone());
        assert_eq!(warning, None);

        let bucket_ids: Vec<String> = (0..8).map(|idx| format!("job-{idx:02}")).collect();
        for (idx, job_id) in bucket_ids.iter().enumerate() {
            let job = sample_job(job_id, &format!("job-name-{idx:02}"));
            store.jobs_mut().insert(job.id.clone(), job);
        }
        let solo_job = sample_job("job-solo", "job-solo");
        store
            .jobs_mut()
            .insert(solo_job.id.clone(), solo_job.clone());
        store.save_jobs().unwrap();

        let mut expected_order: Vec<(u64, String, String)> = Vec::new();
        let solo_ts = 1_700_000_000_000;
        store.push_run(sample_run(
            "old-solo",
            &solo_job.id,
            &solo_job.name,
            solo_ts,
            Some("s".to_owned()),
            None,
        ));
        expected_order.push((solo_ts, solo_job.id.clone(), "old-solo".to_owned()));

        for idx in 0..24usize {
            let job_idx = idx % bucket_ids.len();
            let job_id = &bucket_ids[job_idx];
            let ts = 1_700_000_001_000 + u64::try_from(idx / 4).unwrap() * 1000;
            let run_id = format!("old-{idx:04}");
            store.push_run(sample_run(
                &run_id,
                job_id,
                &format!("job-name-{job_idx:02}"),
                ts,
                Some("ok".to_owned()),
                None,
            ));
            expected_order.push((ts, job_id.clone(), run_id));
        }

        let big_summary = "x".repeat(SUMMARY_BYTES_MAX);
        let mut fill_idx = 0usize;
        let fill_probe_run = sample_run(
            "fill-0000",
            &bucket_ids[0],
            "job-name-00",
            1_700_100_000_000,
            Some(big_summary.clone()),
            None,
        );
        let per_fill_bytes = evicted_run_bytes(&bucket_ids[0], &fill_probe_run, Emptied::Nothing)
            .unwrap()
            .max(1);
        let base_bytes = store.serialize_runs().unwrap().len();
        let target_fill_runs = (RUNS_BYTES_MAX.saturating_sub(base_bytes + 8_192)) / per_fill_bytes;
        for _ in 0..target_fill_runs {
            let job_idx = fill_idx % bucket_ids.len();
            let job_id = &bucket_ids[job_idx];
            let ts = 1_700_100_000_000 + u64::try_from(fill_idx).unwrap() * 1000;
            let run_id = format!("fill-{fill_idx:04}");
            store.push_run(sample_run(
                &run_id,
                job_id,
                &format!("job-name-{job_idx:02}"),
                ts,
                Some(big_summary.clone()),
                None,
            ));
            expected_order.push((ts, job_id.clone(), run_id));
            fill_idx += 1;
        }
        while store.serialize_runs().unwrap().len() + 6_500 <= RUNS_BYTES_MAX {
            let job_idx = fill_idx % bucket_ids.len();
            let job_id = &bucket_ids[job_idx];
            let ts = 1_700_100_000_000 + u64::try_from(fill_idx).unwrap() * 1000;
            let run_id = format!("fill-{fill_idx:04}");
            store.push_run(sample_run(
                &run_id,
                job_id,
                &format!("job-name-{job_idx:02}"),
                ts,
                Some(big_summary.clone()),
                None,
            ));
            expected_order.push((ts, job_id.clone(), run_id));
            fill_idx += 1;
        }

        for (extra, job_id) in bucket_ids.iter().enumerate().take(2) {
            let ts = 1_700_999_000_000 + u64::try_from(extra).unwrap() * 1000;
            let run_id = format!("trigger-big-{extra}");
            store.push_run(sample_run(
                &run_id,
                job_id,
                &format!("job-name-{extra:02}"),
                ts,
                Some(big_summary.clone()),
                Some("e".repeat(ERROR_BYTES_MAX)),
            ));
            expected_order.push((ts, job_id.clone(), run_id));
        }

        assert!(store.serialize_runs().unwrap().len() > RUNS_BYTES_MAX);
        let total_before = expected_order.len();
        expected_order.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut serialize_calls = 0usize;
        store
            .save_runs_with(|this| {
                serialize_calls += 1;
                this.serialize_runs()
            })
            .unwrap();

        let total_after: usize = store.all_runs().values().map(VecDeque::len).sum();
        let evicted = total_before - total_after;
        assert!(evicted >= 20, "expected >=20 evictions, got {evicted}");
        assert_eq!(serialize_calls, 2);
        assert!(store.runs_for(&solo_job.id).is_none());

        let remaining_ids: HashSet<String> = store
            .all_runs()
            .values()
            .flat_map(|queue| queue.iter().map(|run| run.id.clone()))
            .collect();
        for (_, _, evicted_id) in &expected_order[..evicted] {
            assert!(
                !remaining_ids.contains(evicted_id),
                "expected {evicted_id} to be evicted"
            );
        }
        for (_, _, kept_id) in &expected_order[evicted..] {
            assert!(
                remaining_ids.contains(kept_id),
                "expected {kept_id} to remain"
            );
        }

        let file_len = usize::try_from(fs::metadata(&runs_path).unwrap().len()).unwrap();
        assert!(file_len <= RUNS_BYTES_MAX);

        let (reloaded, reload_warning) = AutomationStore::open_at(jobs_path, runs_path);
        assert_eq!(reload_warning, None);
        assert_eq!(reloaded.all_runs(), store.all_runs());
    }
}

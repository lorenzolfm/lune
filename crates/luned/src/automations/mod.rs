pub mod runner;
pub mod schedule;
pub mod store;

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::agent::{Effort, Harness, LaunchOptions, ModelName, PermissionMode};
use lune_domain::projects::Dir;
use tokio::sync::oneshot;

use crate::api;
use crate::core;
use crate::journal::{self, Kind, Noted};
use crate::log;
use crate::projects;
use crate::tasks;
use crate::tz;
use crate::watch::Troubles;

use runner::RunOutcome;
use schedule::{
    DEFAULT_MISSED_RUN_GRACE_MINUTES, DueDecision, MISSED_RUN_GRACE_MINUTES_MAX, Schedule,
};
use store::{
    AutomationStore, DEFAULT_PRECHECK_TIMEOUT_SECS, JOBS_MAX, NAME_BYTES_MAX, PRECHECK_BYTES_MAX,
    PRECHECK_TIMEOUT_SECS_MAX, PROJECT_BYTES_MAX, PROMPT_BYTES_MAX, RUNS_PER_JOB_MAX, RunStatus,
    RunTrigger, SessionMode, StoredHarness, StoredJob, StoredRun, time_to_millis,
    validate_extra_agent_args,
};

const CHANNEL_CAP: usize = 128;
const DRAIN_MAX: usize = 64;
const TICK: Duration = Duration::from_secs(1);
const SHOW_RECENT_RUNS_MAX: usize = 20;
const SUMMARY_RECENT_STATUSES_MAX: usize = 5;
const DEFAULT_LIST_RUNS_LIMIT: usize = 50;

const _: () = assert!(CHANNEL_CAP > 0);
const _: () = assert!(DRAIN_MAX > 0);
const _: () = assert!(!TICK.is_zero());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldPatch<T> {
    Keep,
    Set(T),
    Clear,
}

impl<T> FieldPatch<T> {
    fn apply(self, field: &mut Option<T>) {
        match self {
            FieldPatch::Keep => {}
            FieldPatch::Set(value) => *field = Some(value),
            FieldPatch::Clear => *field = None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId(String);

impl RunId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("automation run_id is blank".to_owned());
        }
        let id = Self(trimmed.to_owned());
        assert_ne!(id.0, "");
        assert_eq!(id.0.trim(), id.0);
        Ok(id)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationError {
    Invalid(String),
    Precondition(String),
}

#[derive(Clone, Debug)]
pub struct CreateSpec {
    pub name: String,
    pub project: Dir,
    pub prompt: String,
    pub schedule: Schedule,
    pub timezone: String,
    pub precheck: Option<String>,
    pub precheck_timeout_secs: Option<u32>,
    pub session_mode: SessionMode,
    pub missed_run_grace_minutes: Option<u32>,
    pub paused: bool,
    pub quiet: bool,
    pub harness: Option<Harness>,
    pub launch_options: LaunchOptions,
    pub extra_agent_args: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct UpdateSpec {
    pub target: String,
    pub name: Option<String>,
    pub project: Option<Dir>,
    pub prompt: Option<String>,
    pub schedule: Option<Schedule>,
    pub timezone: Option<String>,
    pub precheck: FieldPatch<String>,
    pub precheck_timeout_secs: Option<u32>,
    pub session_mode: Option<SessionMode>,
    pub missed_run_grace_minutes: Option<u32>,
    pub paused: Option<bool>,
    pub quiet: Option<bool>,
    pub harness: FieldPatch<Harness>,
    pub model: FieldPatch<ModelName>,
    pub effort: FieldPatch<Effort>,
    pub permission_mode: FieldPatch<PermissionMode>,
    pub extra_agent_args: Option<Vec<String>>,
}

pub enum Command {
    Create {
        spec: Box<CreateSpec>,
        answer: oneshot::Sender<Result<api::CreateAutomationResponse, AutomationError>>,
    },
    List {
        answer: oneshot::Sender<Result<api::ListAutomationsResponse, AutomationError>>,
    },
    Show {
        target: String,
        answer: oneshot::Sender<Result<api::ShowAutomationResponse, AutomationError>>,
    },
    Update {
        spec: Box<UpdateSpec>,
        answer: oneshot::Sender<Result<api::UpdateAutomationResponse, AutomationError>>,
    },
    Remove {
        target: String,
        answer: oneshot::Sender<Result<api::RemoveAutomationResponse, AutomationError>>,
    },
    RunNow {
        target: String,
        answer: oneshot::Sender<Result<api::RunAutomationNowResponse, AutomationError>>,
    },
    ListRuns {
        target: Option<String>,
        limit: u32,
        answer: oneshot::Sender<Result<api::ListAutomationRunsResponse, AutomationError>>,
    },
    ShowRun {
        run_id: RunId,
        answer: oneshot::Sender<Result<api::ShowAutomationRunResponse, AutomationError>>,
    },
    RunFinished {
        outcome: Box<RunOutcome>,
    },
    RunAborted {
        job_id: String,
    },
}

pub fn ask<T>(
    automations: &SyncSender<Command>,
    build: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    automations.send(build(tx)).ok()?;
    rx.blocking_recv().ok()
}

pub fn start(
    core: SyncSender<core::Command>,
    projects_kept: bool,
) -> io::Result<SyncSender<Command>> {
    let (tx, rx) = mpsc::sync_channel(CHANNEL_CAP);
    let self_tx = tx.clone();
    thread::Builder::new()
        .name("automations".to_owned())
        .spawn(move || {
            let (store, warning) = AutomationStore::open(projects_kept);
            if let Some(why) = warning {
                log::say(&format!("automations: {why}"));
            }
            let mut actor = Actor::new(core, self_tx, store);
            actor.run(&rx);
        })?;
    Ok(tx)
}

struct InFlightGuard {
    reply: SyncSender<Command>,
    job_id: Option<String>,
}

impl InFlightGuard {
    fn disarm(&mut self) {
        self.job_id = None;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Some(job_id) = self.job_id.take() {
            let _ = self.reply.send(Command::RunAborted { job_id });
        }
    }
}

struct Actor {
    core: SyncSender<core::Command>,
    self_tx: SyncSender<Command>,
    store: AutomationStore,
    in_flight: BTreeMap<String, StoredRun>,
    next_seq: u64,
    summaries_dirty: bool,
    troubles: Troubles,
}

impl Actor {
    fn new(
        core: SyncSender<core::Command>,
        self_tx: SyncSender<Command>,
        store: AutomationStore,
    ) -> Self {
        let next_seq = u64::try_from(store.jobs().len()).unwrap_or(0) + 1;
        Self {
            core,
            self_tx,
            store,
            in_flight: BTreeMap::new(),
            next_seq,
            summaries_dirty: true,
            troubles: Troubles::default(),
        }
    }

    fn run(&mut self, rx: &Receiver<Command>) {
        self.push_summaries();
        self.tick_at(SystemTime::now(), true);
        loop {
            match rx.recv_timeout(TICK) {
                Ok(command) => {
                    self.handle(command);
                    for _ in 0..DRAIN_MAX {
                        let Ok(next) = rx.try_recv() else {
                            break;
                        };
                        self.handle(next);
                    }
                    self.tick_at(SystemTime::now(), true);
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.tick_at(SystemTime::now(), true);
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Create { spec, answer } => {
                let result = self.create(*spec, SystemTime::now());
                let _ = answer.send(result);
            }
            Command::List { answer } => {
                let _ = answer.send(Ok(self.list()));
            }
            Command::Show { target, answer } => {
                let _ = answer.send(self.show(&target));
            }
            Command::Update { spec, answer } => {
                let result = self.update(*spec, SystemTime::now());
                let _ = answer.send(result);
            }
            Command::Remove { target, answer } => {
                let _ = answer.send(self.remove(&target));
            }
            Command::RunNow { target, answer } => {
                let result = self.run_now(&target, SystemTime::now(), true);
                let _ = answer.send(result);
            }
            Command::ListRuns {
                target,
                limit,
                answer,
            } => {
                let _ = answer.send(self.list_runs(target.as_deref(), limit));
            }
            Command::ShowRun { run_id, answer } => {
                let _ = answer.send(Ok(self.show_run(&run_id)));
            }
            Command::RunFinished { outcome } => {
                self.finish_run(*outcome);
            }
            Command::RunAborted { job_id } => {
                if self.in_flight.remove(&job_id).is_some() {
                    self.push_summaries();
                }
            }
        }
    }

    fn create(
        &mut self,
        spec: CreateSpec,
        now: SystemTime,
    ) -> Result<api::CreateAutomationResponse, AutomationError> {
        if self.store.jobs().len() >= JOBS_MAX {
            return Err(AutomationError::Precondition(format!(
                "automation limit of {JOBS_MAX} reached"
            )));
        }
        let name = validate_name(&spec.name).map_err(AutomationError::Invalid)?;
        if self
            .store
            .jobs()
            .values()
            .any(|job| job.name.eq_ignore_ascii_case(&name))
        {
            return Err(AutomationError::Precondition(format!(
                "an automation named `{name}` already exists"
            )));
        }
        let project = project_text(spec.project)?;
        let prompt = validate_non_empty("prompt", &spec.prompt, PROMPT_BYTES_MAX)
            .map_err(AutomationError::Invalid)?;
        let timezone = normalize_timezone(&spec.timezone).map_err(AutomationError::Invalid)?;
        let precheck =
            validate_optional_precheck(spec.precheck).map_err(AutomationError::Invalid)?;
        let precheck_timeout_secs = spec
            .precheck_timeout_secs
            .unwrap_or(DEFAULT_PRECHECK_TIMEOUT_SECS);
        if precheck_timeout_secs == 0 || precheck_timeout_secs > PRECHECK_TIMEOUT_SECS_MAX {
            return Err(AutomationError::Invalid(format!(
                "precheck_timeout_secs must be between 1 and {PRECHECK_TIMEOUT_SECS_MAX}"
            )));
        }
        let grace = spec
            .missed_run_grace_minutes
            .unwrap_or(DEFAULT_MISSED_RUN_GRACE_MINUTES);
        if grace > MISSED_RUN_GRACE_MINUTES_MAX {
            return Err(AutomationError::Invalid(format!(
                "missed_run_grace_minutes must be at most {MISSED_RUN_GRACE_MINUTES_MAX}"
            )));
        }
        validate_extra_agent_args(&spec.extra_agent_args).map_err(AutomationError::Invalid)?;
        let effective_harness = spec.harness.unwrap_or(Harness::ClaudeCode);
        spec.launch_options
            .validate(effective_harness)
            .map_err(|why| AutomationError::Invalid(format!("launch_options: {why}")))?;

        let now_millis = time_to_millis(now);
        let id = self.next_job_id(now_millis);
        let next_run_at = if spec.paused {
            None
        } else {
            let next = spec.schedule.next_run_after(&timezone, now);
            if next.is_none() {
                return Err(AutomationError::Invalid(
                    "schedule has no future run time".to_owned(),
                ));
            }
            next
        };
        let job = StoredJob {
            id: id.clone(),
            name: name.clone(),
            project: project.clone(),
            prompt,
            schedule: spec.schedule,
            timezone,
            precheck,
            precheck_timeout_secs,
            session_mode: spec.session_mode,
            missed_run_grace_minutes: grace,
            paused: spec.paused,
            quiet: spec.quiet,
            harness: spec.harness.map(StoredHarness::from),
            launch_options: spec.launch_options,
            extra_agent_args: spec.extra_agent_args,
            created_at_millis: now_millis,
            updated_at_millis: now_millis,
            next_run_at_millis: next_run_at.map(time_to_millis),
            last_run_at_millis: None,
            last_run_status: RunStatus::Unspecified,
            session_id: None,
        };
        assert_eq!(job.validate_invariants(), Ok(()));
        self.store.jobs_mut().insert(id.clone(), job.clone());
        if let Err(why) = self.store.save_jobs() {
            self.store.jobs_mut().remove(&id);
            return Err(AutomationError::Precondition(format!(
                "automations store not saved: {why}"
            )));
        }
        self.push_summaries();
        note_event(
            Kind::AutomationCreated,
            &job.project,
            &job.name,
            &job.schedule.label(),
        );
        Ok(api::CreateAutomationResponse {
            job: Some(job.to_api()),
        })
    }

    fn list(&self) -> api::ListAutomationsResponse {
        let mut jobs: Vec<api::AutomationJob> = self
            .store
            .jobs()
            .values()
            .map(|job| job.to_api_with_running(self.in_flight.contains_key(&job.id)))
            .collect();
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        api::ListAutomationsResponse { jobs }
    }

    fn show(&self, target: &str) -> Result<api::ShowAutomationResponse, AutomationError> {
        let id = self.resolve_job_id(target)?;
        let job = self.store.jobs().get(&id).ok_or_else(|| {
            AutomationError::Precondition(format!("automation `{target}` not found"))
        })?;
        let recent_runs = self
            .runs_of([job])
            .into_iter()
            .take(SHOW_RECENT_RUNS_MAX)
            .map(|(job, run)| run.to_api(&job.timezone))
            .collect();
        let stored_runs = self.store.runs_for(&id).map_or(0, VecDeque::len);
        Ok(api::ShowAutomationResponse {
            job: Some(job.to_api_with_running(self.in_flight.contains_key(&id))),
            recent_runs,
            total_runs: Some(u32::try_from(stored_runs).unwrap_or(u32::MAX)),
        })
    }

    fn update(
        &mut self,
        spec: UpdateSpec,
        now: SystemTime,
    ) -> Result<api::UpdateAutomationResponse, AutomationError> {
        let id = self.resolve_job_id(&spec.target)?;
        let previous = self.store.jobs().get(&id).cloned().ok_or_else(|| {
            AutomationError::Precondition(format!("automation `{}` not found", spec.target))
        })?;
        let mut job = previous.clone();

        if let Some(raw_name) = spec.name {
            let name = validate_name(&raw_name).map_err(AutomationError::Invalid)?;
            if self
                .store
                .jobs()
                .values()
                .any(|other| other.id != id && other.name.eq_ignore_ascii_case(&name))
            {
                return Err(AutomationError::Precondition(format!(
                    "an automation named `{name}` already exists"
                )));
            }
            job.name = name;
        }
        if let Some(dir) = spec.project {
            job.project = project_text(dir)?;
        }
        if let Some(raw_prompt) = spec.prompt {
            job.prompt = validate_non_empty("prompt", &raw_prompt, PROMPT_BYTES_MAX)
                .map_err(AutomationError::Invalid)?;
        }
        let mut reschedule = false;
        let mut schedule_changed = false;
        if let Some(schedule) = spec.schedule {
            job.schedule = schedule;
            reschedule = true;
            schedule_changed = true;
        }
        if let Some(raw_tz) = spec.timezone {
            job.timezone = normalize_timezone(&raw_tz).map_err(AutomationError::Invalid)?;
            reschedule = true;
        }
        match spec.precheck {
            FieldPatch::Keep => {}
            FieldPatch::Clear => job.precheck = None,
            FieldPatch::Set(raw) => {
                job.precheck =
                    validate_optional_precheck(Some(raw)).map_err(AutomationError::Invalid)?;
            }
        }
        if let Some(timeout) = spec.precheck_timeout_secs {
            if timeout == 0 || timeout > PRECHECK_TIMEOUT_SECS_MAX {
                return Err(AutomationError::Invalid(format!(
                    "precheck_timeout_secs must be between 1 and {PRECHECK_TIMEOUT_SECS_MAX}"
                )));
            }
            job.precheck_timeout_secs = timeout;
        }
        if let Some(mode) = spec.session_mode {
            if mode == SessionMode::Fresh {
                job.session_id = None;
            }
            job.session_mode = mode;
        }
        if let Some(grace) = spec.missed_run_grace_minutes {
            if grace > MISSED_RUN_GRACE_MINUTES_MAX {
                return Err(AutomationError::Invalid(format!(
                    "missed_run_grace_minutes must be at most {MISSED_RUN_GRACE_MINUTES_MAX}"
                )));
            }
            job.missed_run_grace_minutes = grace;
        }
        if let Some(paused) = spec.paused
            && job.paused != paused
        {
            job.paused = paused;
            reschedule = true;
        }
        if let Some(quiet) = spec.quiet {
            job.quiet = quiet;
        }
        let previous_harness = job.effective_harness();
        match spec.harness {
            FieldPatch::Keep => {}
            FieldPatch::Clear => job.harness = None,
            FieldPatch::Set(harness) => job.harness = Some(StoredHarness::from(harness)),
        }
        if job.effective_harness() != previous_harness {
            job.session_id = None;
        }
        spec.model.apply(&mut job.launch_options.model);
        spec.effort.apply(&mut job.launch_options.effort);
        spec.permission_mode
            .apply(&mut job.launch_options.permission_mode);
        job.launch_options
            .validate(job.effective_harness())
            .map_err(|why| AutomationError::Invalid(format!("launch_options: {why}")))?;
        if let Some(args) = spec.extra_agent_args {
            validate_extra_agent_args(&args).map_err(AutomationError::Invalid)?;
            job.extra_agent_args = args;
        }

        if reschedule {
            job.next_run_at_millis = if job.paused {
                None
            } else {
                let next = job.schedule.next_run_after(&job.timezone, now);
                if next.is_none()
                    && (schedule_changed || !matches!(job.schedule, Schedule::Once { .. }))
                {
                    return Err(AutomationError::Invalid(
                        "schedule has no future run time".to_owned(),
                    ));
                }
                next.map(time_to_millis)
            };
        }
        job.updated_at_millis = time_to_millis(now).max(job.updated_at_millis);
        assert_eq!(job.validate_invariants(), Ok(()));
        self.store.jobs_mut().insert(id.clone(), job.clone());
        if let Err(why) = self.store.save_jobs() {
            self.store.jobs_mut().insert(id, previous);
            return Err(AutomationError::Precondition(format!(
                "automations store not saved: {why}"
            )));
        }
        self.push_summaries();
        note_event(
            Kind::AutomationUpdated,
            &job.project,
            &job.name,
            if job.paused { "paused" } else { "updated" },
        );
        Ok(api::UpdateAutomationResponse {
            job: Some(job.to_api_with_running(self.in_flight.contains_key(&job.id))),
        })
    }

    fn remove(&mut self, target: &str) -> Result<api::RemoveAutomationResponse, AutomationError> {
        let id = self.resolve_job_id(target)?;
        let job = self.store.jobs_mut().remove(&id).ok_or_else(|| {
            AutomationError::Precondition(format!("automation `{target}` not found"))
        })?;
        if let Err(why) = self.store.save_jobs() {
            self.store.jobs_mut().insert(id, job);
            return Err(AutomationError::Precondition(format!(
                "automations store not saved: {why}"
            )));
        }
        self.in_flight.remove(&id);
        self.store.remove_runs(&id);
        self.persist_runs();
        self.push_summaries();
        note_event(Kind::AutomationRemoved, &job.project, &job.name, "removed");
        Ok(api::RemoveAutomationResponse {
            job: Some(job.to_api()),
        })
    }

    fn run_now(
        &mut self,
        target: &str,
        now: SystemTime,
        spawn_async: bool,
    ) -> Result<api::RunAutomationNowResponse, AutomationError> {
        let id = self.resolve_job_id(target)?;
        if self.in_flight.contains_key(&id) {
            return Err(AutomationError::Precondition(format!(
                "automation `{target}` is already running"
            )));
        }
        let job = self.store.jobs().get(&id).cloned().ok_or_else(|| {
            AutomationError::Precondition(format!("automation `{target}` not found"))
        })?;
        let run_id = next_run_id(&mut self.next_seq, time_to_millis(now));
        if spawn_async {
            let running = running(&job, RunTrigger::Manual, run_id.clone(), now);
            let run = running.to_api(&job.timezone);
            self.in_flight.insert(job.id.clone(), running);
            self.push_summaries();
            note_event(
                Kind::AutomationRunStarted,
                &job.project,
                &job.name,
                RunTrigger::Manual.as_str(),
            );
            self.spawn_execution(job.clone(), RunTrigger::Manual, run_id, now);
            Ok(api::RunAutomationNowResponse {
                job: Some(job.to_api_with_running(true)),
                run: Some(run),
            })
        } else {
            note_event(
                Kind::AutomationRunStarted,
                &job.project,
                &job.name,
                RunTrigger::Manual.as_str(),
            );
            let outcome = runner::execute_job(&job, RunTrigger::Manual, run_id, now, &self.core);
            let run_api = outcome.run.to_api(&job.timezone);
            self.finish_run(outcome);
            let updated = self
                .store
                .jobs()
                .get(&id)
                .map_or_else(|| job.to_api(), StoredJob::to_api);
            Ok(api::RunAutomationNowResponse {
                job: Some(updated),
                run: Some(run_api),
            })
        }
    }

    fn list_runs(
        &self,
        target: Option<&str>,
        limit: u32,
    ) -> Result<api::ListAutomationRunsResponse, AutomationError> {
        let cap = if limit == 0 {
            DEFAULT_LIST_RUNS_LIMIT
        } else {
            usize::try_from(limit)
                .unwrap_or(RUNS_PER_JOB_MAX)
                .min(RUNS_PER_JOB_MAX)
        };
        let runs = if let Some(target) = target {
            let id = self.resolve_job_id(target)?;
            let mut runs = self.runs_of(self.store.jobs().get(&id));
            runs.truncate(cap);
            runs
        } else {
            let mut all = self.runs_of(self.store.jobs().values());
            all.sort_by_key(|(_, run)| std::cmp::Reverse(run.started_at_millis));
            all.truncate(cap);
            all
        };
        Ok(api::ListAutomationRunsResponse {
            runs: runs
                .into_iter()
                .map(|(job, run)| run.to_api(&job.timezone))
                .collect(),
        })
    }

    fn show_run(&self, run_id: &RunId) -> api::ShowAutomationRunResponse {
        assert!(self.in_flight.len() <= JOBS_MAX);
        assert!(self.store.all_runs().len() <= JOBS_MAX);
        let target = run_id.as_str();
        for (job_id, run) in &self.in_flight {
            assert_eq!(run.job_id, *job_id);
            if run.id == target {
                let job = self
                    .store
                    .jobs()
                    .get(job_id)
                    .expect("in-flight run belongs to an existing automation");
                let found = run.to_api(&job.timezone);
                assert_eq!(found.id, target);
                return api::ShowAutomationRunResponse { run: Some(found) };
            }
        }
        for (job_id, runs) in self.store.all_runs() {
            assert!(runs.len() <= RUNS_PER_JOB_MAX);
            if let Some(run) = runs.iter().find(|run| run.id == target) {
                assert_eq!(run.job_id, *job_id);
                let job = self
                    .store
                    .jobs()
                    .get(job_id)
                    .expect("stored run belongs to an existing automation");
                let found = run.to_api(&job.timezone);
                assert_eq!(found.id, target);
                return api::ShowAutomationRunResponse { run: Some(found) };
            }
        }
        api::ShowAutomationRunResponse { run: None }
    }

    fn runs_of<'a>(
        &'a self,
        jobs: impl IntoIterator<Item = &'a StoredJob>,
    ) -> Vec<(&'a StoredJob, &'a StoredRun)> {
        jobs.into_iter()
            .flat_map(|job| {
                let ended = self.store.runs_for(&job.id).into_iter().flatten();
                let runs = self.in_flight.get(&job.id).into_iter().chain(ended);
                runs.map(move |run| (job, run))
            })
            .collect()
    }

    fn tick_at(&mut self, now: SystemTime, spawn_async: bool) {
        if self.summaries_dirty {
            self.push_summaries();
        }
        assert!(self.store.jobs().len() <= JOBS_MAX);
        let mut to_spawn = Vec::new();
        let mut missed_runs = Vec::new();
        let now_millis = time_to_millis(now);

        for (id, job) in self.store.jobs_mut() {
            if job.paused || self.in_flight.contains_key(id) {
                continue;
            }
            match schedule::evaluate_due(
                &job.schedule,
                &job.timezone,
                job.next_run_at(),
                job.missed_run_grace_minutes,
                now,
            ) {
                DueDecision::NotDue => {}
                DueDecision::RunNow { next_run, .. } => {
                    let run_id = next_run_id(&mut self.next_seq, now_millis);
                    to_spawn.push((job.clone(), run_id));
                    job.next_run_at_millis = next_run.map(time_to_millis);
                    job.updated_at_millis = now_millis.max(job.updated_at_millis);
                }
                DueDecision::Missed {
                    scheduled_for,
                    next_run,
                } => {
                    let started_millis = time_to_millis(scheduled_for);
                    let finished_millis = now_millis.max(started_millis);
                    missed_runs.push(StoredRun {
                        id: next_run_id(&mut self.next_seq, now_millis),
                        job_id: job.id.clone(),
                        job_name: job.name.clone(),
                        trigger: RunTrigger::Scheduled,
                        status: RunStatus::SkippedMissed,
                        started_at_millis: started_millis,
                        finished_at_millis: Some(finished_millis),
                        summary: None,
                        error: Some(format!(
                            "missed scheduled slot outside {}m grace window",
                            job.missed_run_grace_minutes
                        )),
                        precheck_exit_code: None,
                    });
                    job.next_run_at_millis = next_run.map(time_to_millis);
                    job.last_run_at_millis = Some(finished_millis);
                    job.last_run_status = RunStatus::SkippedMissed;
                    job.updated_at_millis = finished_millis.max(job.updated_at_millis);
                    note_event(
                        Kind::AutomationRunFinished,
                        &job.project,
                        &job.name,
                        RunStatus::SkippedMissed.as_str(),
                    );
                }
            }
        }

        let any_missed = !missed_runs.is_empty();
        let any_due = any_missed || !to_spawn.is_empty();
        for run in missed_runs {
            self.store.push_run(run);
        }
        if any_due {
            self.persist_jobs();
        }
        if any_missed {
            self.persist_runs();
        }

        for (job, run_id) in to_spawn {
            note_event(
                Kind::AutomationRunStarted,
                &job.project,
                &job.name,
                RunTrigger::Scheduled.as_str(),
            );
            if spawn_async {
                let running = running(&job, RunTrigger::Scheduled, run_id.clone(), now);
                self.in_flight.insert(job.id.clone(), running);
                self.spawn_execution(job, RunTrigger::Scheduled, run_id, now);
            } else {
                let outcome =
                    runner::execute_job(&job, RunTrigger::Scheduled, run_id, now, &self.core);
                self.finish_run(outcome);
            }
        }
        if any_due {
            self.push_summaries();
        }
        self.troubles.done();
    }

    fn spawn_execution(
        &self,
        job: StoredJob,
        trigger: RunTrigger,
        run_id: String,
        started_at: SystemTime,
    ) {
        let core = self.core.clone();
        let reply = self.self_tx.clone();
        let job_id = job.id.clone();
        tasks::shared().spawn_blocking(move || {
            let mut guard = InFlightGuard {
                reply: reply.clone(),
                job_id: Some(job_id),
            };
            let outcome = runner::execute_job(&job, trigger, run_id, started_at, &core);
            guard.disarm();
            let _ = reply.send(Command::RunFinished {
                outcome: Box::new(outcome),
            });
        });
    }

    fn finish_run(&mut self, outcome: RunOutcome) {
        let job_id = outcome.run.job_id.clone();
        self.in_flight.remove(&job_id);
        assert!(!self.in_flight.contains_key(&job_id));
        let status = outcome.run.status;
        let finished_millis = outcome
            .run
            .finished_at_millis
            .unwrap_or(outcome.run.started_at_millis);
        let Some(job) = self.store.jobs_mut().get_mut(&job_id) else {
            return;
        };
        job.last_run_at_millis = Some(finished_millis);
        job.last_run_status = status;
        if job.session_mode == SessionMode::Reuse
            && job.effective_harness() == outcome.harness
            && let Some(session_id) = outcome.session_id
        {
            job.session_id = Some(session_id);
        }
        job.updated_at_millis = finished_millis.max(job.updated_at_millis);
        note_event(
            Kind::AutomationRunFinished,
            &job.project,
            &job.name,
            status.as_str(),
        );
        self.store.push_run(outcome.run);
        self.persist_jobs();
        self.persist_runs();
        self.push_summaries();
    }

    fn resolve_job_id(&self, target: &str) -> Result<String, AutomationError> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err(AutomationError::Invalid(
                "automation target is blank".to_owned(),
            ));
        }
        if self.store.jobs().contains_key(trimmed) {
            return Ok(trimmed.to_owned());
        }
        self.store
            .jobs()
            .values()
            .find(|job| job.name.eq_ignore_ascii_case(trimmed))
            .map(|job| job.id.clone())
            .ok_or_else(|| {
                AutomationError::Precondition(format!("automation `{trimmed}` not found"))
            })
    }

    fn next_job_id(&mut self, now_millis: u64) -> String {
        for _ in 0..=JOBS_MAX {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.saturating_add(1);
            let candidate = format!("auto-{now_millis:x}-{seq}");
            if !self.store.jobs().contains_key(&candidate) {
                return candidate;
            }
        }
        unreachable!("job count is strictly less than JOBS_MAX before creating a job");
    }

    fn persist_jobs(&mut self) {
        if let Err(why) = self.store.save_jobs() {
            self.troubles
                .say(format!("automations store not saved: {why}"));
        }
    }

    fn persist_runs(&mut self) {
        if let Err(why) = self.store.save_runs() {
            self.troubles
                .say(format!("automations runs not saved: {why}"));
        }
    }

    fn push_summaries(&mut self) {
        let mut summaries: Vec<api::AutomationSummary> = self
            .store
            .jobs()
            .values()
            .map(|job| {
                let running = self.in_flight.contains_key(&job.id);
                let mut recent_statuses = Vec::with_capacity(SUMMARY_RECENT_STATUSES_MAX);
                if running {
                    recent_statuses.push(i32::from(RunStatus::Running.to_api()));
                }
                if let Some(runs) = self.store.runs_for(&job.id) {
                    let take = SUMMARY_RECENT_STATUSES_MAX.saturating_sub(recent_statuses.len());
                    recent_statuses.extend(
                        runs.iter()
                            .take(take)
                            .map(|run| i32::from(run.status.to_api())),
                    );
                }
                let last_run_status = if running {
                    RunStatus::Running
                } else {
                    job.last_run_status
                };
                api::AutomationSummary {
                    id: job.id.clone(),
                    name: job.name.clone(),
                    project: job.project.clone(),
                    schedule_label: job.schedule.label(),
                    timezone: job.timezone.clone(),
                    paused: job.paused,
                    next_run_at: job.next_run_at().map(prost_types::Timestamp::from),
                    last_run_at: job.last_run_at().map(prost_types::Timestamp::from),
                    last_run_status: last_run_status.to_api().into(),
                    recent_statuses,
                }
            })
            .collect();
        summaries.sort_by(|a, b| a.name.cmp(&b.name));
        match self.core.try_send(core::Command::Automations(summaries)) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {
                self.summaries_dirty = false;
            }
            Err(TrySendError::Full(_)) => {
                self.summaries_dirty = true;
            }
        }
    }
}

fn next_run_id(next_seq: &mut u64, now_millis: u64) -> String {
    let seq = *next_seq;
    *next_seq = seq.saturating_add(1);
    format!("run-{now_millis:x}-{seq}")
}

fn running(job: &StoredJob, trigger: RunTrigger, id: String, started_at: SystemTime) -> StoredRun {
    StoredRun {
        id,
        job_id: job.id.clone(),
        job_name: job.name.clone(),
        trigger,
        status: RunStatus::Running,
        started_at_millis: time_to_millis(started_at),
        finished_at_millis: None,
        summary: None,
        error: None,
        precheck_exit_code: None,
    }
}

fn validate_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("automation name is blank".to_owned());
    }
    if trimmed.len() > NAME_BYTES_MAX {
        return Err(format!("automation name exceeds {NAME_BYTES_MAX} bytes"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("automation name may not contain control characters".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn validate_non_empty(field: &str, raw: &str, max_bytes: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} is blank"));
    }
    if trimmed.len() > max_bytes {
        return Err(format!("{field} exceeds {max_bytes} bytes"));
    }
    Ok(trimmed.to_owned())
}

pub fn find_project(
    asked: &str,
    registered: Result<Option<Dir>, String>,
) -> Result<Dir, AutomationError> {
    let asked = validate_non_empty("project", asked, PROJECT_BYTES_MAX)
        .map_err(AutomationError::Invalid)?;
    match registered {
        Ok(Some(dir)) => projects::found(dir.as_str()).map_err(|why| {
            AutomationError::Precondition(format!(
                "the directory of registered project `{asked}` cannot be used: {why}"
            ))
        }),
        Ok(None) => projects::found(&asked).map_err(|why| {
            AutomationError::Invalid(format!(
                "project `{asked}` is neither a registered Lune project nor an existing \
                 directory: {why}"
            ))
        }),
        Err(unread) => projects::found(&asked).map_err(|why| {
            AutomationError::Precondition(format!(
                "project `{asked}` is not an existing directory ({why}), and the registered \
                 projects cannot be read: {unread}"
            ))
        }),
    }
}

fn project_text(dir: Dir) -> Result<String, AutomationError> {
    let text = String::from(dir);
    if text.len() > PROJECT_BYTES_MAX {
        return Err(AutomationError::Invalid(format!(
            "project exceeds {PROJECT_BYTES_MAX} bytes"
        )));
    }
    Ok(text)
}

fn normalize_timezone(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok("local".to_owned());
    }
    tz::validate_zone(trimmed)?;
    Ok(trimmed.to_owned())
}

fn validate_optional_precheck(raw: Option<String>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > PRECHECK_BYTES_MAX {
        return Err(format!("precheck exceeds {PRECHECK_BYTES_MAX} bytes"));
    }
    Ok(Some(trimmed.to_owned()))
}

fn note_event(kind: Kind, project: &str, name: &str, detail: &str) {
    journal::note(Noted::of(kind).project(project).flow(name).detail(detail));
}

#[cfg(test)]
mod tests {
    use lune_domain::agent::{Effort, ModelName, PermissionMode};

    use super::*;
    use crate::automations::schedule::{CronExpr, PositiveUnixSecs, Preset};
    use crate::tz::{LocalDate, TimeOfDay};

    fn utc_time(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> SystemTime {
        let date = LocalDate::new(year, month, day).unwrap();
        let time = TimeOfDay::new(hour, minute).unwrap();
        let secs =
            date.days_since_epoch() * 86_400 + time.seconds_since_midnight() + i64::from(second);
        tz::unix_secs_to_system_time(secs)
    }

    fn test_actor() -> (Actor, mpsc::Receiver<core::Command>) {
        let (core_tx, core_rx) = mpsc::sync_channel(16);
        let (self_tx, _self_rx) = mpsc::sync_channel(16);
        let actor = Actor::new(core_tx, self_tx, AutomationStore::in_memory());
        (actor, core_rx)
    }

    fn found(folder: &std::path::Path) -> Dir {
        projects::found(folder.to_str().unwrap()).unwrap()
    }

    fn empty_update(target: &str) -> UpdateSpec {
        UpdateSpec {
            target: target.to_owned(),
            name: None,
            project: None,
            prompt: None,
            schedule: None,
            timezone: None,
            precheck: FieldPatch::Keep,
            precheck_timeout_secs: None,
            session_mode: None,
            missed_run_grace_minutes: None,
            paused: None,
            quiet: None,
            harness: FieldPatch::Keep,
            model: FieldPatch::Keep,
            effort: FieldPatch::Keep,
            permission_mode: FieldPatch::Keep,
            extra_agent_args: None,
        }
    }

    #[test]
    fn crud_lifecycle_and_failing_precheck_run_now() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let created = actor
            .create(
                CreateSpec {
                    name: "pr-triage".to_owned(),
                    project: found(dir.path()),
                    prompt: "triage open prs".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Weekdays,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 2".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(15),
                    paused: false,
                    quiet: false,
                    harness: Some(Harness::ClaudeCode),
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                utc_time(2026, 3, 6, 8, 0, 0),
            )
            .unwrap();
        let job = created.job.unwrap();
        assert_eq!(job.name, "pr-triage");
        assert!(!job.paused);

        let ran = actor
            .run_now("pr-triage", utc_time(2026, 3, 6, 8, 5, 0), false)
            .unwrap();
        let run = ran.run.unwrap();
        assert_eq!(
            run.status,
            i32::from(api::AutomationRunStatus::SkippedPrecheck)
        );
        assert_eq!(run.precheck_exit_code, Some(2));

        let listed_runs = actor.list_runs(Some("pr-triage"), 10).unwrap();
        assert_eq!(listed_runs.runs.len(), 1);
        assert_eq!(
            listed_runs.runs[0].status,
            i32::from(api::AutomationRunStatus::SkippedPrecheck)
        );

        let mut pause_spec = empty_update("pr-triage");
        pause_spec.paused = Some(true);
        let paused = actor
            .update(pause_spec, utc_time(2026, 3, 6, 8, 10, 0))
            .unwrap();
        assert!(paused.job.unwrap().paused);

        let removed = actor.remove("pr-triage").unwrap();
        assert_eq!(removed.job.unwrap().name, "pr-triage");
        assert_eq!(actor.list().jobs.len(), 0);
    }

    #[test]
    fn a_run_is_listed_and_shown_as_running_until_it_finishes() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let now = utc_time(2026, 3, 6, 8, 0, 0);
        let spec = CreateSpec {
            name: "pr-triage".to_owned(),
            project: found(dir.path()),
            prompt: "triage open prs".to_owned(),
            schedule: Schedule::Preset {
                preset: Preset::Daily,
                at_time: Some(TimeOfDay::new(9, 0).unwrap()),
            },
            timezone: "UTC".to_owned(),
            precheck: Some("exit 2".to_owned()),
            precheck_timeout_secs: Some(5),
            session_mode: SessionMode::Fresh,
            missed_run_grace_minutes: Some(15),
            paused: false,
            quiet: false,
            harness: Some(Harness::ClaudeCode),
            launch_options: LaunchOptions::default(),
            extra_agent_args: Vec::new(),
        };
        let _ = actor.create(spec, now).unwrap();
        let _ = actor.run_now("pr-triage", now, false).unwrap();

        let later = now + Duration::from_mins(5);
        let started = actor.run_now("pr-triage", later, true).unwrap();
        let started = started.run.unwrap();
        assert_eq!(started.status, i32::from(api::AutomationRunStatus::Running));
        let seen = |actor: &Actor| {
            [
                actor.list_runs(Some("pr-triage"), 10).unwrap().runs,
                actor.list_runs(None, 10).unwrap().runs,
                actor.show("pr-triage").unwrap().recent_runs,
            ]
        };
        for runs in seen(&actor) {
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[0], started);
        }
        assert_eq!(
            actor.list_runs(None, 1).unwrap().runs,
            std::slice::from_ref(&started)
        );

        let job = actor.store.jobs()[&started.job_id].clone();
        let outcome = runner::execute_job(
            &job,
            RunTrigger::Manual,
            started.id.clone(),
            later,
            &actor.core,
        );
        let ended = outcome.run.to_api(&job.timezone);
        actor.finish_run(outcome);
        for runs in seen(&actor) {
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[0], ended);
        }
    }

    #[test]
    fn tick_records_missed_run_outside_grace_window_and_advances() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let _ = actor
            .create(
                CreateSpec {
                    name: "daily-brief".to_owned(),
                    project: found(dir.path()),
                    prompt: "summarize".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 1".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(10),
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                utc_time(2026, 3, 10, 8, 0, 0),
            )
            .unwrap();

        actor.tick_at(utc_time(2026, 3, 10, 9, 30, 0), false);
        let runs = actor.list_runs(Some("daily-brief"), 10).unwrap().runs;
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0].status,
            i32::from(api::AutomationRunStatus::SkippedMissed)
        );

        let shown = actor.show("daily-brief").unwrap().job.unwrap();
        let next = SystemTime::try_from(shown.next_run_at.unwrap()).unwrap();
        assert_eq!(next, utc_time(2026, 3, 11, 9, 0, 0));
    }

    #[test]
    fn update_merges_launch_options_and_validates_effort_against_harness() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let now = utc_time(2026, 3, 10, 8, 0, 0);

        let codex_only_effort = "ultra".parse::<Effort>().unwrap();
        let invalid = actor.create(
            CreateSpec {
                name: "bad-default".to_owned(),
                project: found(dir.path()),
                prompt: "check".to_owned(),
                schedule: Schedule::Preset {
                    preset: Preset::Daily,
                    at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                },
                timezone: "UTC".to_owned(),
                precheck: None,
                precheck_timeout_secs: None,
                session_mode: SessionMode::Fresh,
                missed_run_grace_minutes: None,
                paused: false,
                quiet: false,
                harness: None,
                launch_options: LaunchOptions {
                    model: None,
                    effort: Some(codex_only_effort),
                    permission_mode: None,
                },
                extra_agent_args: Vec::new(),
            },
            now,
        );
        assert!(matches!(invalid, Err(AutomationError::Invalid(_))));

        let _ = actor
            .create(
                CreateSpec {
                    name: "codex-job".to_owned(),
                    project: found(dir.path()),
                    prompt: "check".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: None,
                    precheck_timeout_secs: None,
                    session_mode: SessionMode::Reuse,
                    missed_run_grace_minutes: None,
                    paused: false,
                    quiet: false,
                    harness: Some(Harness::Codex),
                    launch_options: LaunchOptions {
                        model: Some("gpt-5.4".parse::<ModelName>().unwrap()),
                        effort: Some(codex_only_effort),
                        permission_mode: None,
                    },
                    extra_agent_args: Vec::new(),
                },
                now,
            )
            .unwrap();

        let mut edit_perm = empty_update("codex-job");
        edit_perm.permission_mode = FieldPatch::Set(PermissionMode::Auto);
        let updated = actor.update(edit_perm, now).unwrap().job.unwrap();
        let launch = LaunchOptions::of_api(updated.launch_options).unwrap();
        assert_eq!(
            launch.model.as_ref().map(ModelName::as_str),
            Some("gpt-5.4")
        );
        assert_eq!(launch.effort, Some(codex_only_effort));
        assert_eq!(launch.permission_mode, Some(PermissionMode::Auto));

        let mut switch_to_claude = empty_update("codex-job");
        switch_to_claude.harness = FieldPatch::Set(Harness::ClaudeCode);
        assert!(matches!(
            actor.update(switch_to_claude, now),
            Err(AutomationError::Invalid(_))
        ));

        let mut clear_effort_and_switch = empty_update("codex-job");
        clear_effort_and_switch.harness = FieldPatch::Set(Harness::ClaudeCode);
        clear_effort_and_switch.effort = FieldPatch::Clear;
        let cleared_effort = actor
            .update(clear_effort_and_switch, now)
            .unwrap()
            .job
            .unwrap();
        let launch = LaunchOptions::of_api(cleared_effort.launch_options).unwrap();
        assert_eq!(
            launch.model.as_ref().map(ModelName::as_str),
            Some("gpt-5.4")
        );
        assert_eq!(launch.effort, None);
        assert_eq!(launch.permission_mode, Some(PermissionMode::Auto));

        let mut clear_model_only = empty_update("codex-job");
        clear_model_only.model = FieldPatch::Clear;
        let cleared_model = actor.update(clear_model_only, now).unwrap().job.unwrap();
        let launch = LaunchOptions::of_api(cleared_model.launch_options).unwrap();
        assert_eq!(launch.model, None);
        assert_eq!(launch.permission_mode, Some(PermissionMode::Auto));

        let mut clear_perm_only = empty_update("codex-job");
        clear_perm_only.permission_mode = FieldPatch::Clear;
        let cleared_perm = actor.update(clear_perm_only, now).unwrap().job.unwrap();
        let launch = LaunchOptions::of_api(cleared_perm.launch_options).unwrap();
        assert_eq!(launch.model, None);
        assert_eq!(launch.effort, None);
        assert_eq!(launch.permission_mode, None);
    }

    #[test]
    fn a_project_is_found_by_its_registered_name_or_as_a_directory() {
        let scratch = tempfile::tempdir().unwrap();
        let registered = scratch.path().join("registered ");
        std::fs::create_dir(&registered).unwrap();
        let registered = found(&registered);
        let other = found(scratch.path());

        assert_eq!(
            find_project(" work ", Ok(Some(registered.clone()))),
            Ok(registered)
        );
        assert_eq!(find_project(other.as_str(), Ok(None)), Ok(other.clone()));
        assert_eq!(
            find_project(other.as_str(), Err("torn".to_owned())),
            Ok(other.clone())
        );

        assert!(matches!(
            find_project(" ", Ok(None)),
            Err(AutomationError::Invalid(why)) if why == "project is blank"
        ));
        assert!(matches!(
            find_project(&"a".repeat(PROJECT_BYTES_MAX + 1), Ok(None)),
            Err(AutomationError::Invalid(why)) if why.contains("project exceeds")
        ));
        assert!(matches!(
            find_project("work", Ok(None)),
            Err(AutomationError::Invalid(why))
                if why.contains("`work` is neither a registered Lune project")
        ));
        assert!(matches!(
            find_project("work", Err("torn".to_owned())),
            Err(AutomationError::Precondition(why)) if why.contains("cannot be read: torn")
        ));
        let gone = Dir::parse(&format!("{other}/gone")).unwrap();
        assert!(matches!(
            find_project("work", Ok(Some(gone))),
            Err(AutomationError::Precondition(why))
                if why.contains("registered project `work`") && why.contains("/gone")
        ));
    }

    #[test]
    fn a_project_past_the_stored_limit_is_refused_and_runs_carry_their_zone() {
        let ny = "EST5EDT,M3.2.0,M11.1.0";
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let now = utc_time(2026, 3, 10, 8, 0, 0);

        let _ = actor
            .create(
                CreateSpec {
                    name: "valid-job".to_owned(),
                    project: found(dir.path()),
                    prompt: "check".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: ny.to_owned(),
                    precheck: Some("exit 1".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: None,
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                now,
            )
            .unwrap();

        let mut long_edit = empty_update("valid-job");
        long_edit.project =
            Some(Dir::parse(&format!("/{}", "a".repeat(PROJECT_BYTES_MAX))).unwrap());
        assert!(matches!(
            actor.update(long_edit, now),
            Err(AutomationError::Invalid(why)) if why.contains("project exceeds")
        ));

        let ran = actor.run_now("valid-job", now, false).unwrap();
        assert_eq!(ran.run.unwrap().timezone.as_deref(), Some(ny));

        let shown = actor.show("valid-job").unwrap();
        assert_eq!(shown.total_runs, Some(1));
        assert_eq!(shown.recent_runs[0].timezone.as_deref(), Some(ny));

        let listed = actor.list_runs(Some("valid-job"), 10).unwrap();
        assert_eq!(listed.runs[0].timezone.as_deref(), Some(ny));
        assert_eq!(actor.list_runs(None, 10).unwrap(), listed);
    }

    #[test]
    fn finish_run_ignores_deleted_job_and_respects_fresh_session_mode() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let now = utc_time(2026, 3, 10, 8, 0, 0);
        let created = actor
            .create(
                CreateSpec {
                    name: "ephemeral".to_owned(),
                    project: found(dir.path()),
                    prompt: "check".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: None,
                    precheck_timeout_secs: None,
                    session_mode: SessionMode::Reuse,
                    missed_run_grace_minutes: None,
                    paused: false,
                    quiet: false,
                    harness: Some(Harness::ClaudeCode),
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                now,
            )
            .unwrap()
            .job
            .unwrap();

        let mut to_fresh = empty_update("ephemeral");
        to_fresh.session_mode = Some(SessionMode::Fresh);
        let _ = actor.update(to_fresh, now).unwrap();

        let outcome = RunOutcome {
            run: StoredRun {
                id: "run-in-flight".to_owned(),
                job_id: created.id.clone(),
                job_name: created.name.clone(),
                trigger: RunTrigger::Manual,
                status: RunStatus::Succeeded,
                started_at_millis: time_to_millis(now),
                finished_at_millis: Some(time_to_millis(now) + 1000),
                summary: Some("ok".to_owned()),
                error: None,
                precheck_exit_code: None,
            },
            harness: Harness::ClaudeCode,
            session_id: Some("stale-session".to_owned()),
        };
        actor.finish_run(outcome);
        assert_eq!(
            actor.store.jobs().get(&created.id).unwrap().session_id,
            None
        );

        let _ = actor.remove("ephemeral").unwrap();
        let orphan_outcome = RunOutcome {
            run: StoredRun {
                id: "run-orphan".to_owned(),
                job_id: created.id.clone(),
                job_name: created.name,
                trigger: RunTrigger::Manual,
                status: RunStatus::Succeeded,
                started_at_millis: time_to_millis(now),
                finished_at_millis: Some(time_to_millis(now) + 2000),
                summary: Some("ok".to_owned()),
                error: None,
                precheck_exit_code: None,
            },
            harness: Harness::ClaudeCode,
            session_id: None,
        };
        actor.finish_run(orphan_outcome);
        assert!(actor.store.runs_for(&created.id).is_none());
    }

    #[test]
    fn create_rejects_past_once_and_impossible_cron() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let now = utc_time(2026, 3, 10, 8, 0, 0);

        let past_once = actor.create(
            CreateSpec {
                name: "past".to_owned(),
                project: found(dir.path()),
                prompt: "check".to_owned(),
                schedule: Schedule::Once {
                    at_unix_secs: PositiveUnixSecs::new(1_000_000).unwrap(),
                },
                timezone: "UTC".to_owned(),
                precheck: None,
                precheck_timeout_secs: None,
                session_mode: SessionMode::Fresh,
                missed_run_grace_minutes: None,
                paused: false,
                quiet: false,
                harness: None,
                launch_options: LaunchOptions::default(),
                extra_agent_args: Vec::new(),
            },
            now,
        );
        assert!(matches!(past_once, Err(AutomationError::Invalid(_))));

        let feb31 = actor.create(
            CreateSpec {
                name: "feb31".to_owned(),
                project: found(dir.path()),
                prompt: "check".to_owned(),
                schedule: Schedule::Cron {
                    expression: CronExpr::parse("0 9 31 2 *").unwrap(),
                },
                timezone: "UTC".to_owned(),
                precheck: None,
                precheck_timeout_secs: None,
                session_mode: SessionMode::Fresh,
                missed_run_grace_minutes: None,
                paused: false,
                quiet: false,
                harness: None,
                launch_options: LaunchOptions::default(),
                extra_agent_args: Vec::new(),
            },
            now,
        );
        assert!(matches!(feb31, Err(AutomationError::Invalid(_))));
    }

    #[test]
    fn tick_idle_leaves_jobs_runs_and_sequence_unchanged() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let created_at = utc_time(2026, 3, 10, 8, 0, 0);
        let _ = actor
            .create(
                CreateSpec {
                    name: "idle-job".to_owned(),
                    project: found(dir.path()),
                    prompt: "check".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 1".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(15),
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                created_at,
            )
            .unwrap();

        let seq_before = actor.next_seq;
        let jobs_before = actor.store.jobs().clone();

        actor.tick_at(utc_time(2026, 3, 10, 8, 59, 59), false);

        assert_eq!(actor.next_seq, seq_before);
        assert!(actor.in_flight.is_empty());
        assert!(actor.store.all_runs().is_empty());
        assert_eq!(actor.store.jobs(), &jobs_before);
    }

    #[test]
    fn tick_skips_paused_and_in_flight_jobs() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let created_at = utc_time(2026, 3, 10, 8, 0, 0);

        let _ = actor
            .create(
                CreateSpec {
                    name: "paused-job".to_owned(),
                    project: found(dir.path()),
                    prompt: "check".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 1".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(15),
                    paused: true,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                created_at,
            )
            .unwrap();

        let in_flight_job = actor
            .create(
                CreateSpec {
                    name: "in-flight-job".to_owned(),
                    project: found(dir.path()),
                    prompt: "check".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 1".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(10),
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                created_at,
            )
            .unwrap()
            .job
            .unwrap();

        let in_flight_stored = actor.store.jobs().get(&in_flight_job.id).unwrap();
        let in_flight_run = running(
            in_flight_stored,
            RunTrigger::Scheduled,
            "run-in-flight".to_owned(),
            created_at,
        );
        actor
            .in_flight
            .insert(in_flight_job.id.clone(), in_flight_run);
        let seq_before = actor.next_seq;
        let jobs_before = actor.store.jobs().clone();

        actor.tick_at(utc_time(2026, 3, 10, 9, 30, 0), false);

        assert_eq!(actor.next_seq, seq_before);
        assert!(actor.store.all_runs().is_empty());
        assert_eq!(actor.store.jobs(), &jobs_before);
    }

    #[test]
    fn tick_mixed_run_now_and_missed_preserves_key_order_and_once_clearing() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let created_at = utc_time(2026, 3, 10, 8, 0, 0);
        let once_at_secs = utc_time(2026, 3, 10, 9, 0, 0)
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let once_job = actor
            .create(
                CreateSpec {
                    name: "job-once".to_owned(),
                    project: found(dir.path()),
                    prompt: "one-shot".to_owned(),
                    schedule: Schedule::Once {
                        at_unix_secs: PositiveUnixSecs::new(once_at_secs as i64).unwrap(),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 2".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(15),
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                created_at,
            )
            .unwrap()
            .job
            .unwrap();

        let missed_job = actor
            .create(
                CreateSpec {
                    name: "job-missed".to_owned(),
                    project: found(dir.path()),
                    prompt: "missed".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(8, 30).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 1".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(10),
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                created_at,
            )
            .unwrap()
            .job
            .unwrap();

        let daily_due_job = actor
            .create(
                CreateSpec {
                    name: "job-daily-due".to_owned(),
                    project: found(dir.path()),
                    prompt: "due".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                    },
                    timezone: "UTC".to_owned(),
                    precheck: Some("exit 3".to_owned()),
                    precheck_timeout_secs: Some(5),
                    session_mode: SessionMode::Fresh,
                    missed_run_grace_minutes: Some(15),
                    paused: false,
                    quiet: false,
                    harness: None,
                    launch_options: LaunchOptions::default(),
                    extra_agent_args: Vec::new(),
                },
                created_at,
            )
            .unwrap()
            .job
            .unwrap();

        assert!(once_job.id < missed_job.id && missed_job.id < daily_due_job.id);

        let tick_now = utc_time(2026, 3, 10, 9, 5, 0);
        let tick_millis = time_to_millis(tick_now);
        let seq_start = actor.next_seq;

        actor.tick_at(tick_now, false);

        assert_eq!(actor.next_seq, seq_start + 3);

        let once_runs = actor.list_runs(Some("job-once"), 10).unwrap().runs;
        let missed_runs = actor.list_runs(Some("job-missed"), 10).unwrap().runs;
        let daily_runs = actor.list_runs(Some("job-daily-due"), 10).unwrap().runs;
        assert_eq!(once_runs.len(), 1);
        assert_eq!(missed_runs.len(), 1);
        assert_eq!(daily_runs.len(), 1);

        assert_eq!(once_runs[0].id, format!("run-{tick_millis:x}-{seq_start}"));
        assert_eq!(
            missed_runs[0].id,
            format!("run-{tick_millis:x}-{}", seq_start + 1)
        );
        assert_eq!(
            daily_runs[0].id,
            format!("run-{tick_millis:x}-{}", seq_start + 2)
        );

        assert_eq!(
            once_runs[0].status,
            i32::from(api::AutomationRunStatus::SkippedPrecheck)
        );
        assert_eq!(once_runs[0].precheck_exit_code, Some(2));
        assert_eq!(
            missed_runs[0].status,
            i32::from(api::AutomationRunStatus::SkippedMissed)
        );
        assert_eq!(
            daily_runs[0].status,
            i32::from(api::AutomationRunStatus::SkippedPrecheck)
        );
        assert_eq!(daily_runs[0].precheck_exit_code, Some(3));

        let once_stored = actor.store.jobs().get(&once_job.id).unwrap();
        assert_eq!(once_stored.next_run_at_millis, None);

        let missed_stored = actor.store.jobs().get(&missed_job.id).unwrap();
        assert_eq!(
            missed_stored.next_run_at(),
            Some(utc_time(2026, 3, 11, 8, 30, 0))
        );
        assert_eq!(missed_stored.last_run_status, RunStatus::SkippedMissed);

        let daily_stored = actor.store.jobs().get(&daily_due_job.id).unwrap();
        assert_eq!(
            daily_stored.next_run_at(),
            Some(utc_time(2026, 3, 11, 9, 0, 0))
        );
        assert_eq!(daily_stored.last_run_status, RunStatus::SkippedPrecheck);
    }

    #[test]
    fn show_run_finds_in_flight_newest_older_beyond_200_and_missing_and_rejects_blank() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let created_at = utc_time(2026, 3, 10, 8, 0, 0);
        let specs = [
            ("job-ny", "America/New_York"),
            ("job-berlin", "Europe/Berlin"),
            ("job-tokyo", "Asia/Tokyo"),
        ];
        let mut jobs = Vec::new();
        for (name, timezone) in specs {
            let created = actor
                .create(
                    CreateSpec {
                        name: name.to_owned(),
                        project: found(dir.path()),
                        prompt: "check".to_owned(),
                        schedule: Schedule::Preset {
                            preset: Preset::Daily,
                            at_time: Some(TimeOfDay::new(9, 0).unwrap()),
                        },
                        timezone: timezone.to_owned(),
                        precheck: None,
                        precheck_timeout_secs: None,
                        session_mode: SessionMode::Fresh,
                        missed_run_grace_minutes: None,
                        paused: true,
                        quiet: false,
                        harness: None,
                        launch_options: LaunchOptions::default(),
                        extra_agent_args: Vec::new(),
                    },
                    created_at,
                )
                .unwrap()
                .job
                .unwrap();
            jobs.push((created.id, name.to_owned(), timezone.to_owned()));
        }

        let mut base_millis = time_to_millis(created_at);
        let mut oldest_id = String::new();
        let mut newest_id = String::new();
        for (job_idx, (job_id, job_name, _)) in jobs.iter().enumerate() {
            for run_idx in 0..100_u64 {
                base_millis += 1_000;
                let id = format!("run-j{job_idx}-{run_idx}");
                if job_idx == 0 && run_idx == 0 {
                    oldest_id.clone_from(&id);
                }
                if job_idx == 2 && run_idx == 99 {
                    newest_id.clone_from(&id);
                }
                actor.store.push_run(StoredRun {
                    id,
                    job_id: job_id.clone(),
                    job_name: job_name.clone(),
                    trigger: RunTrigger::Scheduled,
                    status: RunStatus::Succeeded,
                    started_at_millis: base_millis,
                    finished_at_millis: Some(base_millis + 500),
                    summary: Some(format!("summary {job_idx}-{run_idx}")),
                    error: None,
                    precheck_exit_code: None,
                });
            }
        }

        let in_flight_id = "run-in-flight-0".to_owned();
        let ny_job = actor.store.jobs().get(&jobs[0].0).unwrap().clone();
        actor.in_flight.insert(
            ny_job.id.clone(),
            running(
                &ny_job,
                RunTrigger::Manual,
                in_flight_id.clone(),
                created_at,
            ),
        );

        let global = actor.list_runs(None, u32::MAX).unwrap().runs;
        assert_eq!(global.len(), RUNS_PER_JOB_MAX);
        assert!(!global.iter().any(|run| run.id == oldest_id));

        let found_in_flight = actor
            .show_run(&RunId::parse(&format!("  {in_flight_id}  ")).unwrap())
            .run
            .unwrap();
        assert_eq!(found_in_flight.id, in_flight_id);
        assert_eq!(
            found_in_flight.status,
            i32::from(api::AutomationRunStatus::Running)
        );
        assert_eq!(
            found_in_flight.timezone.as_deref(),
            Some("America/New_York")
        );

        let found_newest = actor
            .show_run(&RunId::parse(&newest_id).unwrap())
            .run
            .unwrap();
        assert_eq!(found_newest.id, newest_id);
        assert_eq!(found_newest.timezone.as_deref(), Some("Asia/Tokyo"));

        let found_oldest = actor
            .show_run(&RunId::parse(&oldest_id).unwrap())
            .run
            .unwrap();
        assert_eq!(found_oldest.id, oldest_id);
        assert_eq!(found_oldest.timezone.as_deref(), Some("America/New_York"));
        assert_eq!(found_oldest.summary.as_deref(), Some("summary 0-0"));

        let missing = actor.show_run(&RunId::parse("run-does-not-exist").unwrap());
        assert_eq!(missing.run, None);

        assert!(RunId::parse("").is_err());
        assert!(RunId::parse("   ").is_err());
    }
}

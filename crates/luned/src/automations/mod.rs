pub mod runner;
pub mod schedule;
pub mod store;

use std::collections::HashSet;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::agent::{Harness, LaunchOptions};
use tokio::sync::oneshot;

use crate::api;
use crate::core;
use crate::journal::{self, Kind, Noted};
use crate::log;
use crate::tasks;
use crate::tz;
use crate::watch::Troubles;

use runner::{DEFAULT_PRECHECK_TIMEOUT_SECS, PRECHECK_TIMEOUT_SECS_MAX, RunOutcome};
use schedule::{
    DEFAULT_MISSED_RUN_GRACE_MINUTES, DueDecision, MISSED_RUN_GRACE_MINUTES_MAX, Schedule,
};
use store::{
    AutomationStore, JOBS_MAX, RUNS_PER_JOB_MAX, RunStatus, SessionMode, StoredHarness, StoredJob,
    StoredLaunchOptions, StoredRun, time_to_millis,
};

const CHANNEL_CAP: usize = 128;
const DRAIN_MAX: usize = 64;
const TICK: Duration = Duration::from_secs(1);
const SHOW_RECENT_RUNS_MAX: usize = 20;
const SUMMARY_RECENT_STATUSES_MAX: usize = 5;
const DEFAULT_LIST_RUNS_LIMIT: usize = 50;
const NAME_BYTES_MAX: usize = 128;
const PROMPT_BYTES_MAX: usize = 32 * 1024;
const PRECHECK_BYTES_MAX: usize = 4 * 1024;
const EXTRA_ARGS_MAX: usize = 32;

const _: () = assert!(CHANNEL_CAP > 0);
const _: () = assert!(DRAIN_MAX > 0);
const _: () = assert!(!TICK.is_zero());

#[derive(Clone, Debug)]
pub struct CreateSpec {
    pub name: String,
    pub project: String,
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
    pub project: Option<String>,
    pub prompt: Option<String>,
    pub schedule: Option<Schedule>,
    pub timezone: Option<String>,
    pub precheck: Option<String>,
    pub clear_precheck: bool,
    pub precheck_timeout_secs: Option<u32>,
    pub session_mode: Option<SessionMode>,
    pub missed_run_grace_minutes: Option<u32>,
    pub paused: Option<bool>,
    pub quiet: Option<bool>,
    pub harness: Option<Harness>,
    pub clear_harness: bool,
    pub launch_options: Option<LaunchOptions>,
    pub extra_agent_args: Vec<String>,
    pub replace_extra_agent_args: bool,
}

pub enum Command {
    Create {
        spec: Box<CreateSpec>,
        answer: oneshot::Sender<Result<api::CreateAutomationResponse, String>>,
    },
    List {
        answer: oneshot::Sender<Result<api::ListAutomationsResponse, String>>,
    },
    Show {
        target: String,
        answer: oneshot::Sender<Result<api::ShowAutomationResponse, String>>,
    },
    Update {
        spec: Box<UpdateSpec>,
        answer: oneshot::Sender<Result<api::UpdateAutomationResponse, String>>,
    },
    Remove {
        target: String,
        answer: oneshot::Sender<Result<api::RemoveAutomationResponse, String>>,
    },
    RunNow {
        target: String,
        answer: oneshot::Sender<Result<api::RunAutomationNowResponse, String>>,
    },
    ListRuns {
        target: Option<String>,
        limit: u32,
        answer: oneshot::Sender<Result<api::ListAutomationRunsResponse, String>>,
    },
    RunFinished {
        outcome: Box<RunOutcome>,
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

struct Actor {
    core: SyncSender<core::Command>,
    self_tx: SyncSender<Command>,
    store: AutomationStore,
    in_flight: HashSet<String>,
    next_seq: u64,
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
            in_flight: HashSet::new(),
            next_seq,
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
            Command::RunFinished { outcome } => {
                self.finish_run(*outcome);
            }
        }
    }

    fn create(
        &mut self,
        spec: CreateSpec,
        now: SystemTime,
    ) -> Result<api::CreateAutomationResponse, String> {
        if self.store.jobs().len() >= JOBS_MAX {
            return Err(format!("automation limit of {JOBS_MAX} reached"));
        }
        let name = validate_name(&spec.name)?;
        if self
            .store
            .jobs()
            .values()
            .any(|job| job.name.eq_ignore_ascii_case(&name))
        {
            return Err(format!("an automation named `{name}` already exists"));
        }
        let project = validate_non_empty("project", &spec.project, 1024)?;
        let prompt = validate_non_empty("prompt", &spec.prompt, PROMPT_BYTES_MAX)?;
        spec.schedule.validate()?;
        let timezone = normalize_timezone(&spec.timezone)?;
        let precheck = validate_optional_precheck(spec.precheck)?;
        let precheck_timeout_secs = spec
            .precheck_timeout_secs
            .unwrap_or(DEFAULT_PRECHECK_TIMEOUT_SECS);
        if precheck_timeout_secs == 0 || precheck_timeout_secs > PRECHECK_TIMEOUT_SECS_MAX {
            return Err(format!(
                "precheck_timeout_secs must be between 1 and {PRECHECK_TIMEOUT_SECS_MAX}"
            ));
        }
        let grace = spec
            .missed_run_grace_minutes
            .unwrap_or(DEFAULT_MISSED_RUN_GRACE_MINUTES);
        if grace > MISSED_RUN_GRACE_MINUTES_MAX {
            return Err(format!(
                "missed_run_grace_minutes must be at most {MISSED_RUN_GRACE_MINUTES_MAX}"
            ));
        }
        if spec.extra_agent_args.len() > EXTRA_ARGS_MAX {
            return Err(format!(
                "extra_agent_args may have at most {EXTRA_ARGS_MAX} entries"
            ));
        }
        if let Some(harness) = spec.harness {
            spec.launch_options
                .validate(harness)
                .map_err(|why| format!("launch_options: {why}"))?;
        }

        let now_millis = time_to_millis(now);
        let id = self.next_id("auto", now_millis);
        let next_run_at = if spec.paused {
            None
        } else {
            spec.schedule.next_run_after(&timezone, now)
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
            launch_options: StoredLaunchOptions::of_domain(&spec.launch_options),
            extra_agent_args: spec.extra_agent_args,
            created_at_millis: now_millis,
            updated_at_millis: now_millis,
            next_run_at_millis: next_run_at.map(time_to_millis),
            last_run_at_millis: None,
            last_run_status: RunStatus::Unspecified,
            session_id: None,
        };
        self.store.jobs_mut().insert(id, job.clone());
        self.persist_jobs();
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
        let mut jobs: Vec<api::AutomationJob> =
            self.store.jobs().values().map(StoredJob::to_api).collect();
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        api::ListAutomationsResponse { jobs }
    }

    fn show(&self, target: &str) -> Result<api::ShowAutomationResponse, String> {
        let id = self.resolve_job_id(target)?;
        let job = self
            .store
            .jobs()
            .get(&id)
            .ok_or_else(|| format!("automation `{target}` not found"))?;
        let recent_runs = self
            .store
            .runs_for(&id)
            .map(|runs| {
                runs.iter()
                    .take(SHOW_RECENT_RUNS_MAX)
                    .map(StoredRun::to_api)
                    .collect()
            })
            .unwrap_or_default();
        Ok(api::ShowAutomationResponse {
            job: Some(job.to_api()),
            recent_runs,
        })
    }

    fn update(
        &mut self,
        spec: UpdateSpec,
        now: SystemTime,
    ) -> Result<api::UpdateAutomationResponse, String> {
        let id = self.resolve_job_id(&spec.target)?;
        let mut job = self
            .store
            .jobs()
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("automation `{}` not found", spec.target))?;

        if let Some(raw_name) = spec.name {
            let name = validate_name(&raw_name)?;
            if self
                .store
                .jobs()
                .values()
                .any(|other| other.id != id && other.name.eq_ignore_ascii_case(&name))
            {
                return Err(format!("an automation named `{name}` already exists"));
            }
            job.name = name;
        }
        if let Some(raw_project) = spec.project {
            job.project = validate_non_empty("project", &raw_project, 1024)?;
        }
        if let Some(raw_prompt) = spec.prompt {
            job.prompt = validate_non_empty("prompt", &raw_prompt, PROMPT_BYTES_MAX)?;
        }
        let mut reschedule = false;
        if let Some(schedule) = spec.schedule {
            schedule.validate()?;
            job.schedule = schedule;
            reschedule = true;
        }
        if let Some(raw_tz) = spec.timezone {
            job.timezone = normalize_timezone(&raw_tz)?;
            reschedule = true;
        }
        if spec.clear_precheck {
            job.precheck = None;
        } else if let Some(precheck) = spec.precheck {
            job.precheck = validate_optional_precheck(Some(precheck))?;
        }
        if let Some(timeout) = spec.precheck_timeout_secs {
            if timeout == 0 || timeout > PRECHECK_TIMEOUT_SECS_MAX {
                return Err(format!(
                    "precheck_timeout_secs must be between 1 and {PRECHECK_TIMEOUT_SECS_MAX}"
                ));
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
                return Err(format!(
                    "missed_run_grace_minutes must be at most {MISSED_RUN_GRACE_MINUTES_MAX}"
                ));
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
        if spec.clear_harness {
            job.harness = None;
        } else if let Some(harness) = spec.harness {
            job.harness = Some(StoredHarness::from(harness));
        }
        if let Some(launch) = spec.launch_options {
            if let Some(harness) = job.harness() {
                launch
                    .validate(harness)
                    .map_err(|why| format!("launch_options: {why}"))?;
            }
            job.launch_options = StoredLaunchOptions::of_domain(&launch);
        }
        if spec.replace_extra_agent_args {
            if spec.extra_agent_args.len() > EXTRA_ARGS_MAX {
                return Err(format!(
                    "extra_agent_args may have at most {EXTRA_ARGS_MAX} entries"
                ));
            }
            job.extra_agent_args = spec.extra_agent_args;
        }

        if reschedule {
            job.next_run_at_millis = if job.paused {
                None
            } else {
                job.schedule
                    .next_run_after(&job.timezone, now)
                    .map(time_to_millis)
            };
        }
        job.updated_at_millis = time_to_millis(now);
        self.store.jobs_mut().insert(id, job.clone());
        self.persist_jobs();
        self.push_summaries();
        note_event(
            Kind::AutomationUpdated,
            &job.project,
            &job.name,
            if job.paused { "paused" } else { "updated" },
        );
        Ok(api::UpdateAutomationResponse {
            job: Some(job.to_api()),
        })
    }

    fn remove(&mut self, target: &str) -> Result<api::RemoveAutomationResponse, String> {
        let id = self.resolve_job_id(target)?;
        let job = self
            .store
            .jobs_mut()
            .remove(&id)
            .ok_or_else(|| format!("automation `{target}` not found"))?;
        self.in_flight.remove(&id);
        self.store.remove_runs(&id);
        self.persist_jobs();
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
    ) -> Result<api::RunAutomationNowResponse, String> {
        let id = self.resolve_job_id(target)?;
        if self.in_flight.contains(&id) {
            return Err(format!("automation `{target}` is already running"));
        }
        let job = self
            .store
            .jobs()
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("automation `{target}` not found"))?;
        let run_id = self.next_id("run", time_to_millis(now));
        let running = StoredRun {
            id: run_id.clone(),
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            trigger: "manual".to_owned(),
            status: RunStatus::Running,
            started_at_millis: time_to_millis(now),
            finished_at_millis: None,
            summary: None,
            error: None,
            precheck_exit_code: None,
        };
        if spawn_async {
            self.in_flight.insert(job.id.clone());
            note_event(
                Kind::AutomationRunStarted,
                &job.project,
                &job.name,
                "manual",
            );
            self.spawn_execution(job.clone(), "manual".to_owned(), run_id, now);
            Ok(api::RunAutomationNowResponse {
                job: Some(job.to_api()),
                run: Some(running.to_api()),
            })
        } else {
            note_event(
                Kind::AutomationRunStarted,
                &job.project,
                &job.name,
                "manual",
            );
            let outcome = runner::execute_job(&job, "manual", run_id, now);
            let run_api = outcome.run.to_api();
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
    ) -> Result<api::ListAutomationRunsResponse, String> {
        let cap = if limit == 0 {
            DEFAULT_LIST_RUNS_LIMIT
        } else {
            usize::try_from(limit)
                .unwrap_or(RUNS_PER_JOB_MAX)
                .min(RUNS_PER_JOB_MAX)
        };
        let mut runs: Vec<StoredRun> = if let Some(target) = target {
            let id = self.resolve_job_id(target)?;
            self.store
                .runs_for(&id)
                .map(|q| q.iter().take(cap).cloned().collect())
                .unwrap_or_default()
        } else {
            let mut all: Vec<StoredRun> = self
                .store
                .all_runs()
                .values()
                .flat_map(|q| q.iter().cloned())
                .collect();
            all.sort_by_key(|run| std::cmp::Reverse(run.started_at_millis));
            all.truncate(cap);
            all
        };
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at_millis));
        Ok(api::ListAutomationRunsResponse {
            runs: runs.iter().map(StoredRun::to_api).collect(),
        })
    }

    fn tick_at(&mut self, now: SystemTime, spawn_async: bool) {
        let ids: Vec<String> = self.store.jobs().keys().cloned().collect();
        let mut jobs_dirty = false;
        let mut runs_dirty = false;
        let mut to_spawn: Vec<(StoredJob, String)> = Vec::new();

        for id in ids {
            if self.in_flight.contains(&id) {
                continue;
            }
            let Some(job) = self.store.jobs().get(&id).cloned() else {
                continue;
            };
            if job.paused {
                continue;
            }
            let decision = schedule::evaluate_due(
                &job.schedule,
                &job.timezone,
                job.next_run_at(),
                job.missed_run_grace_minutes,
                now,
            );
            match decision {
                DueDecision::NotDue => {}
                DueDecision::RunNow { next_run, .. } => {
                    let run_id = self.next_id("run", time_to_millis(now));
                    if let Some(stored) = self.store.jobs_mut().get_mut(&id) {
                        stored.next_run_at_millis = next_run.map(time_to_millis);
                        stored.updated_at_millis = time_to_millis(now);
                    }
                    jobs_dirty = true;
                    to_spawn.push((job, run_id));
                }
                DueDecision::Missed {
                    scheduled_for,
                    next_run,
                } => {
                    let run_id = self.next_id("run", time_to_millis(now));
                    let missed_run = StoredRun {
                        id: run_id,
                        job_id: job.id.clone(),
                        job_name: job.name.clone(),
                        trigger: "scheduled".to_owned(),
                        status: RunStatus::SkippedMissed,
                        started_at_millis: time_to_millis(scheduled_for),
                        finished_at_millis: Some(time_to_millis(now)),
                        summary: None,
                        error: Some(format!(
                            "missed scheduled slot outside {}m grace window",
                            job.missed_run_grace_minutes
                        )),
                        precheck_exit_code: None,
                    };
                    if let Some(stored) = self.store.jobs_mut().get_mut(&id) {
                        stored.next_run_at_millis = next_run.map(time_to_millis);
                        stored.last_run_at_millis = Some(time_to_millis(now));
                        stored.last_run_status = RunStatus::SkippedMissed;
                        stored.updated_at_millis = time_to_millis(now);
                    }
                    self.store.push_run(missed_run);
                    jobs_dirty = true;
                    runs_dirty = true;
                    note_event(
                        Kind::AutomationRunFinished,
                        &job.project,
                        &job.name,
                        RunStatus::SkippedMissed.as_str(),
                    );
                }
            }
        }

        if jobs_dirty {
            self.persist_jobs();
        }
        if runs_dirty {
            self.persist_runs();
        }
        if jobs_dirty || runs_dirty {
            self.push_summaries();
        }

        for (job, run_id) in to_spawn {
            note_event(
                Kind::AutomationRunStarted,
                &job.project,
                &job.name,
                "scheduled",
            );
            if spawn_async {
                self.in_flight.insert(job.id.clone());
                self.spawn_execution(job, "scheduled".to_owned(), run_id, now);
            } else {
                let outcome = runner::execute_job(&job, "scheduled", run_id, now);
                self.finish_run(outcome);
            }
        }
        self.troubles.done();
    }

    fn spawn_execution(
        &self,
        job: StoredJob,
        trigger: String,
        run_id: String,
        started_at: SystemTime,
    ) {
        let reply = self.self_tx.clone();
        tasks::shared().spawn_blocking(move || {
            let outcome = runner::execute_job(&job, &trigger, run_id, started_at);
            let _ = reply.send(Command::RunFinished {
                outcome: Box::new(outcome),
            });
        });
    }

    fn finish_run(&mut self, outcome: RunOutcome) {
        let job_id = outcome.run.job_id.clone();
        self.in_flight.remove(&job_id);
        let status = outcome.run.status;
        let finished_millis = outcome
            .run
            .finished_at_millis
            .unwrap_or(outcome.run.started_at_millis);
        if let Some(job) = self.store.jobs_mut().get_mut(&job_id) {
            job.last_run_at_millis = Some(finished_millis);
            job.last_run_status = status;
            if let Some(session_id) = outcome.session_id {
                job.session_id = Some(session_id);
            }
            job.updated_at_millis = finished_millis;
            note_event(
                Kind::AutomationRunFinished,
                &job.project,
                &job.name,
                status.as_str(),
            );
        }
        self.store.push_run(outcome.run);
        self.persist_jobs();
        self.persist_runs();
        self.push_summaries();
    }

    fn resolve_job_id(&self, target: &str) -> Result<String, String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err("automation target is blank".to_owned());
        }
        if self.store.jobs().contains_key(trimmed) {
            return Ok(trimmed.to_owned());
        }
        self.store
            .jobs()
            .values()
            .find(|job| job.name.eq_ignore_ascii_case(trimmed))
            .map(|job| job.id.clone())
            .ok_or_else(|| format!("automation `{trimmed}` not found"))
    }

    fn next_id(&mut self, prefix: &str, now_millis: u64) -> String {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        format!("{prefix}-{now_millis:x}-{seq}")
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

    fn push_summaries(&self) {
        let mut summaries: Vec<api::AutomationSummary> = self
            .store
            .jobs()
            .values()
            .map(|job| {
                let recent_statuses = self
                    .store
                    .runs_for(&job.id)
                    .map(|runs| {
                        runs.iter()
                            .take(SUMMARY_RECENT_STATUSES_MAX)
                            .map(|run| i32::from(run.status.to_api()))
                            .collect()
                    })
                    .unwrap_or_default();
                api::AutomationSummary {
                    id: job.id.clone(),
                    name: job.name.clone(),
                    project: job.project.clone(),
                    schedule_label: job.schedule.label(),
                    timezone: job.timezone.clone(),
                    paused: job.paused,
                    next_run_at: job.next_run_at().map(prost_types::Timestamp::from),
                    last_run_at: job.last_run_at().map(prost_types::Timestamp::from),
                    last_run_status: job.last_run_status.to_api().into(),
                    recent_statuses,
                }
            })
            .collect();
        summaries.sort_by(|a, b| a.name.cmp(&b.name));
        let _ = self.core.try_send(core::Command::Automations(summaries));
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
    use super::*;
    use crate::automations::schedule::Preset;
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

    #[test]
    fn crud_lifecycle_and_failing_precheck_run_now() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let created = actor
            .create(
                CreateSpec {
                    name: "pr-triage".to_owned(),
                    project: dir.path().display().to_string(),
                    prompt: "triage open prs".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Weekdays,
                        at_time: Some("09:00".to_owned()),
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

        let paused = actor
            .update(
                UpdateSpec {
                    target: "pr-triage".to_owned(),
                    name: None,
                    project: None,
                    prompt: None,
                    schedule: None,
                    timezone: None,
                    precheck: None,
                    clear_precheck: false,
                    precheck_timeout_secs: None,
                    session_mode: None,
                    missed_run_grace_minutes: None,
                    paused: Some(true),
                    quiet: None,
                    harness: None,
                    clear_harness: false,
                    launch_options: None,
                    extra_agent_args: Vec::new(),
                    replace_extra_agent_args: false,
                },
                utc_time(2026, 3, 6, 8, 10, 0),
            )
            .unwrap();
        assert!(paused.job.unwrap().paused);

        let removed = actor.remove("pr-triage").unwrap();
        assert_eq!(removed.job.unwrap().name, "pr-triage");
        assert_eq!(actor.list().jobs.len(), 0);
    }

    #[test]
    fn tick_records_missed_run_outside_grace_window_and_advances() {
        let (mut actor, _core_rx) = test_actor();
        let dir = tempfile::tempdir().unwrap();
        let _ = actor
            .create(
                CreateSpec {
                    name: "daily-brief".to_owned(),
                    project: dir.path().display().to_string(),
                    prompt: "summarize".to_owned(),
                    schedule: Schedule::Preset {
                        preset: Preset::Daily,
                        at_time: Some("09:00".to_owned()),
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
}

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::{Subcommand, ValueEnum};
use lune_domain::agent::{Effort, LaunchOptions, ModelName};
use luned::api::{
    AutomationJob, AutomationRun, AutomationRunStatus, AutomationSchedule, AutomationSessionMode,
    CreateAutomationRequest, ListAutomationRunsRequest, ListAutomationsRequest, On,
    RemoveAutomationRequest, RunAutomationNowRequest, ShowAutomationRequest,
    UpdateAutomationRequest,
};
use luned::automations::schedule::{
    CronExpr, PositiveUnixSecs, Preset, Schedule, parse_rfc3339_timestamp,
};
use luned::{Answer, Destination, log, tz};

use crate::daemon;
use crate::start::{StartHarness, StartPermissionMode};

pub const ASKING: Answer = Answer::of(Duration::from_secs(30));

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliPreset {
    Hourly,
    Daily,
    Weekdays,
    Weekly,
}

impl CliPreset {
    #[must_use]
    pub const fn into_preset(self) -> Preset {
        match self {
            CliPreset::Hourly => Preset::Hourly,
            CliPreset::Daily => Preset::Daily,
            CliPreset::Weekdays => Preset::Weekdays,
            CliPreset::Weekly => Preset::Weekly,
        }
    }
}

#[derive(Clone, Subcommand)]
pub enum Action {
    #[command(about = "Create a scheduled automation")]
    Create {
        #[arg(long, value_name = "NAME", help = "Unique automation name")]
        name: String,
        #[arg(long, value_name = "DIR", help = "Target project directory or label")]
        project: String,
        #[arg(long, value_name = "PROMPT", help = "Prompt to send to the agent")]
        prompt: String,
        #[arg(
            long,
            value_enum,
            conflicts_with_all = ["cron", "once"],
            help = "Schedule preset: hourly, daily, weekdays, or weekly"
        )]
        preset: Option<CliPreset>,
        #[arg(
            long,
            value_name = "EXPR",
            conflicts_with_all = ["preset", "once"],
            help = "Standard 5-field cron expression (minute hour dom month dow)"
        )]
        cron: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            conflicts_with_all = ["preset", "cron"],
            help = "One-shot RFC 3339 timestamp"
        )]
        once: Option<String>,
        #[arg(
            long,
            value_name = "HH:MM",
            help = "Time of day for preset schedules (default 09:00)"
        )]
        at: Option<String>,
        #[arg(
            long,
            value_name = "IANA",
            default_value = "local",
            help = "IANA timezone name (for example America/New_York or UTC)"
        )]
        timezone: String,
        #[arg(
            long,
            value_name = "CMD",
            help = "Shell precheck command; non-zero exit skips the run"
        )]
        precheck: Option<String>,
        #[arg(
            long,
            value_name = "SECS",
            help = "Shell precheck timeout in seconds (1..=300)"
        )]
        precheck_timeout: Option<u32>,
        #[arg(
            long,
            conflicts_with = "fresh_session",
            help = "Reuse the automation's agent session across runs"
        )]
        reuse_session: bool,
        #[arg(
            long,
            conflicts_with = "reuse_session",
            help = "Run each invocation in a fresh headless session"
        )]
        fresh_session: bool,
        #[arg(
            long,
            value_name = "MINS",
            help = "Grace window in minutes for running missed slots after wake"
        )]
        missed_run_grace_minutes: Option<u32>,
        #[arg(long, help = "Record empty or NO_ACTION replies as quiet runs")]
        quiet: bool,
        #[arg(long, help = "Create the automation in a paused state")]
        paused: bool,
        #[arg(long, value_enum, help = "Agent harness for this automation")]
        harness: Option<StartHarness>,
        #[arg(
            long,
            value_name = "MODEL",
            help = "Override model for this automation"
        )]
        model: Option<ModelName>,
        #[arg(
            long,
            value_name = "LEVEL",
            help = "Override reasoning effort for this automation"
        )]
        effort: Option<Effort>,
        #[arg(
            long,
            value_enum,
            value_name = "MODE",
            help = "Override permission mode for this automation"
        )]
        permission_mode: Option<StartPermissionMode>,
        #[arg(
            long = "extra-agent-arg",
            value_name = "ARG",
            help = "Extra argument passed to the agent harness (repeatable)"
        )]
        extra_agent_args: Vec<String>,
        #[arg(long, value_name = "MACHINE", help = "Manage on a remote watched host")]
        on: Option<Destination>,
    },
    #[command(about = "List scheduled automations")]
    List {
        #[arg(long, value_name = "MACHINE", help = "List on a remote watched host")]
        on: Option<Destination>,
    },
    #[command(about = "Show details and recent runs for an automation")]
    Show {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(
            long,
            value_name = "MACHINE",
            help = "Inspect on a remote watched host"
        )]
        on: Option<Destination>,
    },
    #[command(about = "Edit an existing automation")]
    Edit {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(long, value_name = "NAME", help = "New automation name")]
        name: Option<String>,
        #[arg(long, value_name = "DIR", help = "New target project directory")]
        project: Option<String>,
        #[arg(long, value_name = "PROMPT", help = "New prompt")]
        prompt: Option<String>,
        #[arg(
            long,
            value_enum,
            conflicts_with_all = ["cron", "once"],
            help = "New schedule preset"
        )]
        preset: Option<CliPreset>,
        #[arg(
            long,
            value_name = "EXPR",
            conflicts_with_all = ["preset", "once"],
            help = "New 5-field cron expression"
        )]
        cron: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            conflicts_with_all = ["preset", "cron"],
            help = "New one-shot RFC 3339 timestamp"
        )]
        once: Option<String>,
        #[arg(long, value_name = "HH:MM", help = "New time of day for preset")]
        at: Option<String>,
        #[arg(long, value_name = "IANA", help = "New IANA timezone")]
        timezone: Option<String>,
        #[arg(
            long,
            value_name = "CMD",
            conflicts_with = "clear_precheck",
            help = "New shell precheck command"
        )]
        precheck: Option<String>,
        #[arg(long, help = "Remove the shell precheck command")]
        clear_precheck: bool,
        #[arg(
            long,
            value_name = "SECS",
            help = "New shell precheck timeout in seconds"
        )]
        precheck_timeout: Option<u32>,
        #[arg(
            long,
            conflicts_with = "fresh_session",
            help = "Switch to reusable session mode"
        )]
        reuse_session: bool,
        #[arg(
            long,
            conflicts_with = "reuse_session",
            help = "Switch to fresh session mode"
        )]
        fresh_session: bool,
        #[arg(
            long,
            value_name = "MINS",
            help = "New missed-run grace window in minutes"
        )]
        missed_run_grace_minutes: Option<u32>,
        #[arg(long, value_name = "BOOL", help = "Enable or disable quiet run mode")]
        quiet: Option<bool>,
        #[arg(
            long,
            value_enum,
            conflicts_with = "clear_harness",
            help = "New agent harness"
        )]
        harness: Option<StartHarness>,
        #[arg(long, help = "Reset agent harness to default")]
        clear_harness: bool,
        #[arg(long, value_name = "MODEL", help = "New model override")]
        model: Option<ModelName>,
        #[arg(long, value_name = "LEVEL", help = "New reasoning effort override")]
        effort: Option<Effort>,
        #[arg(
            long,
            value_enum,
            value_name = "MODE",
            help = "New permission mode override"
        )]
        permission_mode: Option<StartPermissionMode>,
        #[arg(
            long = "extra-agent-arg",
            value_name = "ARG",
            conflicts_with = "clear_extra_agent_args",
            help = "Replace extra agent arguments (repeatable)"
        )]
        extra_agent_args: Vec<String>,
        #[arg(long, help = "Clear extra agent arguments")]
        clear_extra_agent_args: bool,
        #[arg(long, value_name = "MACHINE", help = "Edit on a remote watched host")]
        on: Option<Destination>,
    },
    #[command(about = "Pause an automation")]
    Pause {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(long, value_name = "MACHINE", help = "Pause on a remote watched host")]
        on: Option<Destination>,
    },
    #[command(about = "Resume a paused automation")]
    Resume {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(long, value_name = "MACHINE", help = "Resume on a remote watched host")]
        on: Option<Destination>,
    },
    #[command(about = "Trigger an automation immediately")]
    Run {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(
            long,
            value_name = "MACHINE",
            help = "Trigger on a remote watched host"
        )]
        on: Option<Destination>,
    },
    #[command(about = "List recent automation runs")]
    Runs {
        #[arg(value_name = "TARGET", help = "Optional automation name or ID")]
        target: Option<String>,
        #[arg(
            long,
            default_value_t = 20,
            value_name = "N",
            help = "Maximum runs to display"
        )]
        limit: u32,
        #[arg(
            long,
            value_name = "MACHINE",
            help = "Inspect on a remote watched host"
        )]
        on: Option<Destination>,
    },
    #[command(about = "Remove an automation and its run history")]
    Remove {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(long, value_name = "MACHINE", help = "Remove on a remote watched host")]
        on: Option<Destination>,
    },
}

pub fn run(action: &Action, folder: &Path) -> ExitCode {
    match action.clone() {
        Action::Create {
            name,
            project,
            prompt,
            preset,
            cron,
            once,
            at,
            timezone,
            precheck,
            precheck_timeout,
            reuse_session,
            fresh_session: _,
            missed_run_grace_minutes,
            quiet,
            paused,
            harness,
            model,
            effort,
            permission_mode,
            extra_agent_args,
            on,
        } => {
            let schedule =
                match build_schedule(preset, cron.as_deref(), once.as_deref(), at.as_deref()) {
                    Ok(Some(schedule)) => schedule,
                    Ok(None) => {
                        eprintln!(
                            "lune: automations create: specify one of --preset, --cron, or --once"
                        );
                        return ExitCode::FAILURE;
                    }
                    Err(why) => {
                        eprintln!("lune: automations create: {why}");
                        return ExitCode::FAILURE;
                    }
                };
            let launch = LaunchOptions {
                effort,
                model,
                permission_mode: permission_mode.map(StartPermissionMode::into_mode),
            };
            let project = resolve_local_project(&project, on.as_ref(), folder);
            let request = CreateAutomationRequest {
                on: on_of(on),
                name,
                project,
                prompt,
                schedule: Some(schedule),
                timezone,
                precheck,
                precheck_timeout_secs: precheck_timeout,
                session_mode: if reuse_session {
                    AutomationSessionMode::Reuse.into()
                } else {
                    AutomationSessionMode::Fresh.into()
                },
                missed_run_grace_minutes,
                paused,
                quiet,
                harness: harness.map(|h| h.into_harness().to_api().into()),
                launch_options: launch.to_api(),
                extra_agent_args,
            };
            let tasks = luned::tasks::shared();
            let daemon = match tasks.block_on(daemon::current(folder)) {
                Ok(current) => current.daemon,
                Err(why) => {
                    eprintln!("lune: automations create: {why}");
                    return ExitCode::FAILURE;
                }
            };
            match tasks.block_on(daemon.create_automation(ASKING, request)) {
                Ok(response) => {
                    if let Some(job) = response.job {
                        println!("{}", format_job_line(&job));
                    }
                    ExitCode::SUCCESS
                }
                Err(unasked) => {
                    eprintln!("lune: automations create: {}", unasked.said(None));
                    ExitCode::FAILURE
                }
            }
        }
        Action::List { on } => {
            let tasks = luned::tasks::shared();
            let daemon = match tasks.block_on(daemon::running(folder)) {
                Ok(daemon) => daemon,
                Err(unreached) => {
                    eprintln!("lune: {unreached}");
                    return unreached.exit_code();
                }
            };
            let request = ListAutomationsRequest { on: on_of(on) };
            match tasks.block_on(daemon.list_automations(ASKING, request)) {
                Ok(response) => {
                    if response.jobs.is_empty() {
                        println!("no automations");
                    } else {
                        for job in &response.jobs {
                            println!("{}", format_job_line(job));
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(unasked) => {
                    eprintln!("lune: automations list: {}", unasked.said(None));
                    ExitCode::FAILURE
                }
            }
        }
        Action::Show { target, on } => {
            let tasks = luned::tasks::shared();
            let daemon = match tasks.block_on(daemon::running(folder)) {
                Ok(daemon) => daemon,
                Err(unreached) => {
                    eprintln!("lune: {unreached}");
                    return unreached.exit_code();
                }
            };
            let request = ShowAutomationRequest {
                on: on_of(on),
                target,
            };
            match tasks.block_on(daemon.show_automation(ASKING, request)) {
                Ok(response) => {
                    if let Some(job) = response.job {
                        print_job_details(&job, &response.recent_runs);
                    }
                    ExitCode::SUCCESS
                }
                Err(unasked) => {
                    eprintln!("lune: automations show: {}", unasked.said(None));
                    ExitCode::FAILURE
                }
            }
        }
        Action::Edit {
            target,
            name,
            project,
            prompt,
            preset,
            cron,
            once,
            at,
            timezone,
            precheck,
            clear_precheck,
            precheck_timeout,
            reuse_session,
            fresh_session,
            missed_run_grace_minutes,
            quiet,
            harness,
            clear_harness,
            model,
            effort,
            permission_mode,
            extra_agent_args,
            clear_extra_agent_args,
            on,
        } => {
            let schedule =
                match build_schedule(preset, cron.as_deref(), once.as_deref(), at.as_deref()) {
                    Ok(schedule) => schedule,
                    Err(why) => {
                        eprintln!("lune: automations edit: {why}");
                        return ExitCode::FAILURE;
                    }
                };
            let session_mode = if reuse_session {
                Some(AutomationSessionMode::Reuse.into())
            } else if fresh_session {
                Some(AutomationSessionMode::Fresh.into())
            } else {
                None
            };
            let launch_options = if model.is_some() || effort.is_some() || permission_mode.is_some()
            {
                LaunchOptions {
                    effort,
                    model,
                    permission_mode: permission_mode.map(StartPermissionMode::into_mode),
                }
                .to_api()
            } else {
                None
            };
            let replace_extra_agent_args = clear_extra_agent_args || !extra_agent_args.is_empty();
            let project = project.map(|raw| resolve_local_project(&raw, on.as_ref(), folder));
            let request = UpdateAutomationRequest {
                on: on_of(on),
                target,
                name,
                project,
                prompt,
                schedule,
                timezone,
                precheck,
                clear_precheck,
                precheck_timeout_secs: precheck_timeout,
                session_mode,
                missed_run_grace_minutes,
                paused: None,
                quiet,
                harness: harness.map(|h| h.into_harness().to_api().into()),
                clear_harness,
                launch_options,
                extra_agent_args: if clear_extra_agent_args {
                    Vec::new()
                } else {
                    extra_agent_args
                },
                replace_extra_agent_args,
            };
            run_update("edit", request, folder)
        }
        Action::Pause { target, on } => run_update(
            "pause",
            UpdateAutomationRequest {
                on: on_of(on),
                target,
                paused: Some(true),
                ..UpdateAutomationRequest::default()
            },
            folder,
        ),
        Action::Resume { target, on } => run_update(
            "resume",
            UpdateAutomationRequest {
                on: on_of(on),
                target,
                paused: Some(false),
                ..UpdateAutomationRequest::default()
            },
            folder,
        ),
        Action::Run { target, on } => {
            let tasks = luned::tasks::shared();
            let daemon = match tasks.block_on(daemon::current(folder)) {
                Ok(current) => current.daemon,
                Err(why) => {
                    eprintln!("lune: automations run: {why}");
                    return ExitCode::FAILURE;
                }
            };
            let request = RunAutomationNowRequest {
                on: on_of(on),
                target,
            };
            match tasks.block_on(daemon.run_automation_now(ASKING, request)) {
                Ok(response) => {
                    if let Some(run) = response.run {
                        println!("{}", format_run_line(&run));
                    }
                    ExitCode::SUCCESS
                }
                Err(unasked) => {
                    eprintln!("lune: automations run: {}", unasked.said(None));
                    ExitCode::FAILURE
                }
            }
        }
        Action::Runs { target, limit, on } => {
            let tasks = luned::tasks::shared();
            let daemon = match tasks.block_on(daemon::running(folder)) {
                Ok(daemon) => daemon,
                Err(unreached) => {
                    eprintln!("lune: {unreached}");
                    return unreached.exit_code();
                }
            };
            let request = ListAutomationRunsRequest {
                on: on_of(on),
                target,
                limit,
            };
            match tasks.block_on(daemon.list_automation_runs(ASKING, request)) {
                Ok(response) => {
                    if response.runs.is_empty() {
                        println!("no automation runs");
                    } else {
                        for run in &response.runs {
                            println!("{}", format_run_line(run));
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(unasked) => {
                    eprintln!("lune: automations runs: {}", unasked.said(None));
                    ExitCode::FAILURE
                }
            }
        }
        Action::Remove { target, on } => {
            let tasks = luned::tasks::shared();
            let daemon = match tasks.block_on(daemon::running(folder)) {
                Ok(daemon) => daemon,
                Err(unreached) => {
                    eprintln!("lune: {unreached}");
                    return unreached.exit_code();
                }
            };
            let request = RemoveAutomationRequest {
                on: on_of(on),
                target,
            };
            match tasks.block_on(daemon.remove_automation(ASKING, request)) {
                Ok(response) => {
                    if let Some(job) = response.job {
                        println!("removed automation {} ({})", job.name, job.id);
                    }
                    ExitCode::SUCCESS
                }
                Err(unasked) => {
                    eprintln!("lune: automations remove: {}", unasked.said(None));
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn run_update(verb: &str, request: UpdateAutomationRequest, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    match tasks.block_on(daemon.update_automation(ASKING, request)) {
        Ok(response) => {
            if let Some(job) = response.job {
                println!("{}", format_job_line(&job));
            }
            ExitCode::SUCCESS
        }
        Err(unasked) => {
            eprintln!("lune: automations {verb}: {}", unasked.said(None));
            ExitCode::FAILURE
        }
    }
}

fn on_of(destination: Option<Destination>) -> Option<On> {
    destination.map(|dest| On {
        destination: dest.to_string(),
    })
}

fn resolve_local_project(raw: &str, on: Option<&Destination>, folder: &Path) -> String {
    if on.is_some() {
        return raw.to_owned();
    }
    let trimmed = raw.trim();
    let looks_relative = trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with("./")
        || trimmed.starts_with("../");
    if !looks_relative {
        return raw.to_owned();
    }
    let joined = folder.join(trimmed);
    let resolved = std::fs::canonicalize(&joined).unwrap_or(joined);
    resolved.display().to_string()
}

pub fn build_schedule(
    preset: Option<CliPreset>,
    cron: Option<&str>,
    once: Option<&str>,
    at: Option<&str>,
) -> Result<Option<AutomationSchedule>, String> {
    if let Some(preset) = preset {
        let at_time = at.map(Schedule::parse_at_time).transpose()?;
        let schedule = Schedule::Preset {
            preset: preset.into_preset(),
            at_time,
        };
        return Ok(Some(schedule.to_api()));
    }
    if let Some(expression) = cron {
        let schedule = Schedule::Cron {
            expression: CronExpr::parse(expression)?,
        };
        return Ok(Some(schedule.to_api()));
    }
    if let Some(raw) = once {
        let at = parse_rfc3339_timestamp(raw)?;
        let at_unix_secs = PositiveUnixSecs::new(tz::system_time_to_unix_secs(at))?;
        let schedule = Schedule::Once { at_unix_secs };
        return Ok(Some(schedule.to_api()));
    }
    if at.is_some() {
        return Err("--at requires --preset".to_owned());
    }
    Ok(None)
}

#[must_use]
pub fn format_job_line(job: &AutomationJob) -> String {
    let state = if job.paused { "paused" } else { "active" };
    let schedule =
        Schedule::of_api(job.schedule.clone()).map_or_else(|_| "-".to_owned(), |s| s.label());
    let next = job
        .next_run_at
        .and_then(|ts| SystemTime::try_from(ts).ok())
        .map_or_else(|| "-".to_owned(), log::utc);
    let last_status = run_status_label(job.last_run_status);
    format!(
        "{}  {}  {} ({})  next: {}  last: {}",
        job.name, state, schedule, job.timezone, next, last_status
    )
}

#[must_use]
pub fn format_run_line(run: &AutomationRun) -> String {
    let started = run
        .started_at
        .and_then(|ts| SystemTime::try_from(ts).ok())
        .map_or_else(|| "-".to_owned(), log::utc);
    let status = run_status_label(run.status);
    let detail = run
        .error
        .as_deref()
        .or(run.summary.as_deref())
        .map(|s| s.lines().next().unwrap_or_default().trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("-");
    format!(
        "{}  {}  {}  {}  {}",
        started, run.job_name, run.trigger, status, detail
    )
}

fn print_job_details(job: &AutomationJob, runs: &[AutomationRun]) {
    println!("id: {}", job.id);
    println!("name: {}", job.name);
    println!("state: {}", if job.paused { "paused" } else { "active" });
    println!("project: {}", job.project);
    let schedule =
        Schedule::of_api(job.schedule.clone()).map_or_else(|_| "-".to_owned(), |s| s.label());
    println!("schedule: {} ({})", schedule, job.timezone);
    println!(
        "next run: {}",
        job.next_run_at
            .and_then(|ts| SystemTime::try_from(ts).ok())
            .map_or_else(|| "-".to_owned(), log::utc)
    );
    println!(
        "last run: {} ({})",
        job.last_run_at
            .and_then(|ts| SystemTime::try_from(ts).ok())
            .map_or_else(|| "never".to_owned(), log::utc),
        run_status_label(job.last_run_status)
    );
    println!(
        "session mode: {}",
        match AutomationSessionMode::try_from(job.session_mode) {
            Ok(AutomationSessionMode::Reuse) => "reuse",
            _ => "fresh",
        }
    );
    println!("missed-run grace: {}m", job.missed_run_grace_minutes);
    println!("quiet: {}", job.quiet);
    if let Some(precheck) = &job.precheck {
        println!(
            "precheck: {} (timeout {}s)",
            precheck, job.precheck_timeout_secs
        );
    }
    println!("prompt: {}", job.prompt);
    if !runs.is_empty() {
        println!("recent runs:");
        for run in runs {
            println!("  {}", format_run_line(run));
        }
    }
}

#[must_use]
pub fn run_status_label(raw: i32) -> &'static str {
    match AutomationRunStatus::try_from(raw) {
        Ok(AutomationRunStatus::Running) => "running",
        Ok(AutomationRunStatus::Succeeded) => "succeeded",
        Ok(AutomationRunStatus::Failed) => "failed",
        Ok(AutomationRunStatus::SkippedPrecheck) => "skipped_precheck",
        Ok(AutomationRunStatus::SkippedMissed) => "skipped_missed",
        Ok(AutomationRunStatus::Quiet) => "quiet",
        Ok(AutomationRunStatus::Unspecified) | Err(_) => "never",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luned::api;

    #[test]
    fn builds_preset_cron_and_once_schedules() {
        let preset = build_schedule(Some(CliPreset::Weekdays), None, None, Some("09:00"))
            .unwrap()
            .unwrap();
        assert_eq!(preset.at_time.as_deref(), Some("09:00"));

        let cron = build_schedule(None, Some("*/15 * * * *"), None, None)
            .unwrap()
            .unwrap();
        assert!(matches!(
            cron.kind,
            Some(api::automation_schedule::Kind::Cron(_))
        ));

        let once = build_schedule(None, None, Some("2026-07-01T10:00:00Z"), None)
            .unwrap()
            .unwrap();
        assert!(matches!(
            once.kind,
            Some(api::automation_schedule::Kind::Once(_))
        ));

        assert!(build_schedule(None, None, None, Some("09:00")).is_err());
    }
}

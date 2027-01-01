use std::borrow::Cow;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::{Args, Subcommand, ValueEnum};
use lune_domain::agent::{Effort, Harness, LaunchOptions, ModelName};
use luned::api::{
    AutomationJob, AutomationRun, AutomationRunStatus, AutomationSchedule, AutomationSessionMode,
    CreateAutomationRequest, ListAutomationRunsRequest, ListAutomationsRequest, On,
    RemoveAutomationRequest, RunAutomationNowRequest, ShowAutomationRequest,
    ShowAutomationResponse, ShowAutomationRunRequest, ShowAutomationRunResponse,
    UpdateAutomationRequest,
};
use luned::automations::RunId;
use luned::automations::schedule::{
    CronExpr, PositiveUnixSecs, Preset, Schedule, parse_rfc3339_timestamp,
};
use luned::automations::store::JOBS_MAX;
use luned::{Destination, Unasked, log, tz};
use serde::Serialize;
use tonic::Code;

use crate::agreed;
use crate::daemon;
use crate::start::{StartHarness, StartPermissionMode};
use crate::step::printable;

const WAIT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const EVERY_KEPT_RUN: u32 = u32::MAX;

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

#[derive(Clone, Args)]
pub struct RemoteArg {
    #[arg(long, value_name = "MACHINE", help = "Manage on a remote watched host")]
    on: Option<Destination>,
}

#[derive(Clone, Args)]
pub struct OutputArgs {
    #[arg(
        long,
        conflicts_with = "json",
        help = "Show full multi-line run summaries and errors"
    )]
    full: bool,
    #[arg(long, help = "Print output as JSON")]
    json: bool,
}

#[derive(Clone, Args)]
pub struct ScheduleAndSessionArgs {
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
        help = "Time for --preset (default 09:00). Hourly uses only the minute (default 00)"
    )]
    at: Option<String>,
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
}

#[derive(Clone, Subcommand)]
pub enum Action {
    #[command(about = "Create a scheduled automation")]
    Create {
        #[arg(long, value_name = "NAME", help = "Unique automation name")]
        name: String,
        #[arg(
            long,
            value_name = "PROJECT",
            help = "Registered Lune project name or existing directory path"
        )]
        project: String,
        #[arg(long, value_name = "PROMPT", help = "Prompt to send to the agent")]
        prompt: String,
        #[command(flatten)]
        schedule: ScheduleAndSessionArgs,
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
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "List scheduled automations")]
    List {
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Show details and recent runs for an automation")]
    Show {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[command(flatten)]
        output: OutputArgs,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Edit an existing automation")]
    Edit {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(long, value_name = "NAME", help = "New automation name")]
        name: Option<String>,
        #[arg(
            long,
            value_name = "PROJECT",
            help = "New registered Lune project name or existing directory path"
        )]
        project: Option<String>,
        #[arg(long, value_name = "PROMPT", help = "New prompt")]
        prompt: Option<String>,
        #[command(flatten)]
        schedule: ScheduleAndSessionArgs,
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
        #[arg(
            long,
            value_name = "MODEL",
            conflicts_with = "clear_model",
            help = "New model override"
        )]
        model: Option<ModelName>,
        #[arg(long, help = "Reset model override to harness default")]
        clear_model: bool,
        #[arg(
            long,
            value_name = "LEVEL",
            conflicts_with = "clear_effort",
            help = "New reasoning effort override"
        )]
        effort: Option<Effort>,
        #[arg(long, help = "Reset reasoning effort override to harness default")]
        clear_effort: bool,
        #[arg(
            long,
            value_enum,
            value_name = "MODE",
            conflicts_with = "clear_permission_mode",
            help = "New permission mode override"
        )]
        permission_mode: Option<StartPermissionMode>,
        #[arg(long, help = "Reset permission mode override to harness default")]
        clear_permission_mode: bool,
        #[arg(
            long = "extra-agent-arg",
            value_name = "ARG",
            conflicts_with = "clear_extra_agent_args",
            help = "Replace extra agent arguments (repeatable)"
        )]
        extra_agent_args: Vec<String>,
        #[arg(long, help = "Clear extra agent arguments")]
        clear_extra_agent_args: bool,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Pause an automation")]
    Pause {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Resume a paused automation")]
    Resume {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Trigger an automation immediately")]
    Run {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(
            long,
            help = "Wait for the triggered run to finish and print its full output"
        )]
        wait: bool,
        #[arg(long, help = "Print run result as JSON")]
        json: bool,
        #[command(flatten)]
        remote: RemoteArg,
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
        #[command(flatten)]
        output: OutputArgs,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(
        name = "run-show",
        about = "Show full details and output for a single automation run"
    )]
    RunShow {
        #[arg(value_name = "RUN_ID", help = "Automation run ID")]
        run_id: String,
        #[arg(long, help = "Print run details as JSON")]
        json: bool,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Remove an automation and its run history")]
    Remove {
        #[arg(value_name = "TARGET", help = "Automation name or ID")]
        target: String,
        #[arg(long, help = "Confirm removing the automation and its run history")]
        yes: bool,
        #[command(flatten)]
        remote: RemoteArg,
    },
}

pub fn run(action: &Action, folder: &Path) -> ExitCode {
    match action.clone() {
        Action::Create {
            name,
            project,
            prompt,
            schedule:
                ScheduleAndSessionArgs {
                    preset,
                    cron,
                    once,
                    at,
                    precheck_timeout,
                    reuse_session,
                    fresh_session: _,
                    missed_run_grace_minutes,
                },
            timezone,
            precheck,
            quiet,
            paused,
            harness,
            model,
            effort,
            permission_mode,
            extra_agent_args,
            remote: RemoteArg { on },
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
            let (tasks, daemon) = match connect_current("create", folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            match tasks.block_on(daemon.create_automation(daemon::ASKING, request)) {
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
        Action::List {
            remote: RemoteArg { on },
        } => {
            let (tasks, daemon) = match connect_running(folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            let request = ListAutomationsRequest { on: on_of(on) };
            match tasks.block_on(daemon.list_automations(daemon::ASKING, request)) {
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
        Action::Show {
            target,
            output: OutputArgs { full, json },
            remote: RemoteArg { on },
        } => {
            let (tasks, daemon) = match connect_running(folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            let request = ShowAutomationRequest {
                on: on_of(on),
                target,
            };
            match tasks.block_on(daemon.show_automation(daemon::ASKING, request)) {
                Ok(response) => {
                    if let Some(job) = response.job {
                        if json {
                            println!("{}", format_show_json(&job, &response.recent_runs));
                        } else {
                            print!("{}", format_job_details(&job, &response.recent_runs, full));
                        }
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
            schedule:
                ScheduleAndSessionArgs {
                    preset,
                    cron,
                    once,
                    at,
                    precheck_timeout,
                    reuse_session,
                    fresh_session,
                    missed_run_grace_minutes,
                },
            timezone,
            precheck,
            clear_precheck,
            quiet,
            harness,
            clear_harness,
            model,
            clear_model,
            effort,
            clear_effort,
            permission_mode,
            clear_permission_mode,
            extra_agent_args,
            clear_extra_agent_args,
            remote: RemoteArg { on },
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
                clear_model,
                clear_effort,
                clear_permission_mode,
            };
            run_update("edit", request, folder)
        }
        Action::Pause {
            target,
            remote: RemoteArg { on },
        } => run_update(
            "pause",
            UpdateAutomationRequest {
                on: on_of(on),
                target,
                paused: Some(true),
                ..UpdateAutomationRequest::default()
            },
            folder,
        ),
        Action::Resume {
            target,
            remote: RemoteArg { on },
        } => run_update(
            "resume",
            UpdateAutomationRequest {
                on: on_of(on),
                target,
                paused: Some(false),
                ..UpdateAutomationRequest::default()
            },
            folder,
        ),
        Action::Run {
            target,
            wait,
            json,
            remote: RemoteArg { on },
        } => {
            let (tasks, daemon) = match connect_current("run", folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            let request = RunAutomationNowRequest {
                on: on_of(on.clone()),
                target,
            };
            let started = match tasks.block_on(daemon.run_automation_now(daemon::ASKING, request)) {
                Ok(response) => response.run,
                Err(unasked) => {
                    eprintln!("lune: automations run: {}", unasked.said(None));
                    return ExitCode::FAILURE;
                }
            };
            let Some(run) = started else {
                eprintln!("lune: automations run: the answer names no run");
                return ExitCode::FAILURE;
            };
            if !wait {
                if json {
                    println!("{}", format_run_json(&run));
                } else {
                    println!("{}", format_run_started(&run, on.as_ref()));
                }
                return ExitCode::SUCCESS;
            }
            let run_id = run.id.clone();
            let finished = match tasks.block_on(wait_for_run(&daemon, run, on.as_ref())) {
                Ok(run) => run,
                Err(why) => {
                    eprintln!("lune: automations run --wait: run {run_id}: {why}");
                    return ExitCode::FAILURE;
                }
            };
            if json {
                println!("{}", format_run_json(&finished));
            } else {
                println!("{}", format_run_full(&finished));
            }
            if finished.status == AutomationRunStatus::Failed as i32 {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Action::Runs {
            target,
            limit,
            output: OutputArgs { full, json },
            remote: RemoteArg { on },
        } => {
            let (tasks, daemon) = match connect_running(folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            let request = ListAutomationRunsRequest {
                on: on_of(on),
                target,
                limit,
            };
            match tasks.block_on(daemon.list_automation_runs(daemon::ASKING, request)) {
                Ok(response) => {
                    if json {
                        println!("{}", format_runs_json(&response.runs));
                    } else if response.runs.is_empty() {
                        println!("no automation runs");
                    } else if full {
                        for (idx, run) in response.runs.iter().enumerate() {
                            if idx > 0 {
                                println!();
                            }
                            println!("{}", format_run_full(run));
                        }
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
        Action::RunShow {
            run_id,
            json,
            remote: RemoteArg { on },
        } => {
            let run_id = match RunId::parse(&run_id) {
                Ok(run_id) => run_id,
                Err(why) => {
                    eprintln!("lune: automations run-show: {why}");
                    return ExitCode::FAILURE;
                }
            };
            let (tasks, daemon) = match connect_running(folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            match find_run_by_id(&tasks, &daemon, &run_id, on.as_ref()) {
                Ok(Some(run)) => {
                    if json {
                        println!("{}", format_run_json(&run));
                    } else {
                        println!("{}", format_run_full(&run));
                    }
                    ExitCode::SUCCESS
                }
                Ok(None) => {
                    eprintln!(
                        "lune: automations run-show: run `{}` not found",
                        run_id.as_str()
                    );
                    ExitCode::FAILURE
                }
                Err(why) => {
                    eprintln!("lune: automations run-show: {why}");
                    ExitCode::FAILURE
                }
            }
        }
        Action::Remove {
            target,
            yes,
            remote: RemoteArg { on },
        } => {
            let (tasks, daemon) = match connect_running(folder) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
            if !yes {
                let show_request = ShowAutomationRequest {
                    on: on_of(on),
                    target,
                };
                return match tasks.block_on(daemon.show_automation(daemon::ASKING, show_request)) {
                    Ok(response) => {
                        if let Some(job) = &response.job {
                            print!("{}", format_remove_preview(job, &stored_runs(&response)));
                        }
                        eprintln!(
                            "lune: automations remove: deleted nothing; run it again with --yes to remove this automation and its run history"
                        );
                        ExitCode::from(agreed::PLANNED)
                    }
                    Err(unasked) => {
                        eprintln!("lune: automations remove: {}", unasked.said(None));
                        ExitCode::FAILURE
                    }
                };
            }
            let request = RemoveAutomationRequest {
                on: on_of(on),
                target,
            };
            match tasks.block_on(daemon.remove_automation(daemon::ASKING, request)) {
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

fn connect_running(folder: &Path) -> Result<(tokio::runtime::Handle, luned::Shared), ExitCode> {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return Err(unreached.exit_code());
        }
    };
    Ok((tasks, daemon))
}

fn connect_current(
    verb: &str,
    folder: &Path,
) -> Result<(tokio::runtime::Handle, luned::Shared), ExitCode> {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::current(folder)) {
        Ok(current) => current.daemon,
        Err(why) => {
            eprintln!("lune: automations {verb}: {why}");
            return Err(ExitCode::FAILURE);
        }
    };
    Ok((tasks, daemon))
}

fn run_update(verb: &str, request: UpdateAutomationRequest, folder: &Path) -> ExitCode {
    let (tasks, daemon) = match connect_running(folder) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let clears = Clears::of(&request);
    match tasks.block_on(daemon.update_automation(daemon::ASKING, request)) {
        Ok(response) => {
            let Some(job) = response.job else {
                return ExitCode::SUCCESS;
            };
            println!("{}", format_job_line(&job));
            let kept = clears.kept_by(&job);
            if kept.is_empty() {
                return ExitCode::SUCCESS;
            }
            eprintln!(
                "lune: automations {verb}: the luned that holds it is older and can't clear {} yet: update it",
                kept.join(", ")
            );
            ExitCode::FAILURE
        }
        Err(unasked) => {
            eprintln!("lune: automations {verb}: {}", unasked.said(None));
            ExitCode::FAILURE
        }
    }
}

struct Clears {
    model: bool,
    effort: bool,
    permission_mode: bool,
}

impl Clears {
    fn of(request: &UpdateAutomationRequest) -> Clears {
        Clears {
            model: request.clear_model,
            effort: request.clear_effort,
            permission_mode: request.clear_permission_mode,
        }
    }

    fn kept_by(&self, job: &AutomationJob) -> Vec<&'static str> {
        let Some(launch) = &job.launch_options else {
            return Vec::new();
        };
        [
            ("model", self.model && launch.model.is_some()),
            ("effort", self.effort && launch.effort.is_some()),
            (
                "permission mode",
                self.permission_mode && launch.permission_mode.is_some(),
            ),
        ]
        .into_iter()
        .filter_map(|(field, kept)| kept.then_some(field))
        .collect()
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
        .map_or_else(
            || "-".to_owned(),
            |at| tz::format_in_zone(at, &job.timezone),
        );
    let last_status = run_status_label(job.last_run_status);
    format!(
        "{}  {}  {}  {} ({})  next: {}  last: {}",
        job.name, state, job.project, schedule, job.timezone, next, last_status
    )
}

#[must_use]
pub fn format_run_line(run: &AutomationRun) -> String {
    format_run_line_in_zone(run, run.timezone.as_deref().unwrap_or("local"))
}

#[must_use]
fn format_run_line_in_zone(run: &AutomationRun, zone: &str) -> String {
    let started = run
        .started_at
        .and_then(|ts| SystemTime::try_from(ts).ok())
        .map_or_else(|| "-".to_owned(), |at| tz::format_in_zone(at, zone));
    let status = run_status_label(run.status);
    let detail = run
        .error
        .as_deref()
        .or(run.summary.as_deref())
        .map(|s| s.lines().next().unwrap_or_default().trim())
        .filter(|s| !s.is_empty())
        .map_or(Cow::Borrowed("-"), printable);
    format!(
        "{}  {}  {}  {}  {}",
        started, run.job_name, run.trigger, status, detail
    )
}

#[must_use]
fn stored_runs(shown: &ShowAutomationResponse) -> String {
    shown.total_runs.map_or_else(
        || format!("at least {}", shown.recent_runs.len()),
        |total| total.to_string(),
    )
}

#[must_use]
fn format_remove_preview(job: &AutomationJob, stored_runs: &str) -> String {
    format!(
        "automation: {} ({})\nproject: {}\nstored runs: {}\n",
        job.name, job.id, job.project, stored_runs
    )
}

async fn wait_for_run(
    daemon: &luned::Shared,
    initial: AutomationRun,
    on: Option<&Destination>,
) -> Result<AutomationRun, String> {
    if initial.status != AutomationRunStatus::Running as i32 {
        return Ok(initial);
    }
    loop {
        tokio::time::sleep(WAIT_POLL_INTERVAL).await;
        let request = ShowAutomationRequest {
            on: on_of(on.cloned()),
            target: initial.job_id.clone(),
        };
        let shown = daemon
            .show_automation(daemon::ASKING, request)
            .await
            .map_err(|unasked| unasked.said(None))?;
        match progress_of(&initial.id, shown) {
            RunProgress::Running => {}
            RunProgress::Ended(run) => return Ok(*run),
            RunProgress::Lost => {
                return Err(
                    "it ended without a result, as the background service may have restarted"
                        .to_owned(),
                );
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum RunProgress {
    Running,
    Ended(Box<AutomationRun>),
    Lost,
}

fn progress_of(run_id: &str, shown: ShowAutomationResponse) -> RunProgress {
    let running = AutomationRunStatus::Running as i32;
    match shown.recent_runs.into_iter().find(|run| run.id == run_id) {
        Some(run) if run.status == running => RunProgress::Running,
        Some(run) => RunProgress::Ended(Box::new(run)),
        None if shown.job.is_some_and(|job| job.last_run_status == running) => RunProgress::Running,
        None => RunProgress::Lost,
    }
}

trait RunLookup {
    fn show_automation_run(
        &self,
        request: ShowAutomationRunRequest,
    ) -> Result<ShowAutomationRunResponse, Unasked>;

    fn list_automation_runs(
        &self,
        request: ListAutomationRunsRequest,
    ) -> Result<luned::api::ListAutomationRunsResponse, Unasked>;

    fn list_automations(
        &self,
        request: ListAutomationsRequest,
    ) -> Result<luned::api::ListAutomationsResponse, Unasked>;
}

struct SharedRunLookup<'a> {
    tasks: &'a tokio::runtime::Handle,
    daemon: &'a luned::Shared,
}

impl RunLookup for SharedRunLookup<'_> {
    fn show_automation_run(
        &self,
        request: ShowAutomationRunRequest,
    ) -> Result<ShowAutomationRunResponse, Unasked> {
        self.tasks.block_on(luned::Shared::show_automation_run(
            self.daemon,
            daemon::ASKING,
            request,
        ))
    }

    fn list_automation_runs(
        &self,
        request: ListAutomationRunsRequest,
    ) -> Result<luned::api::ListAutomationRunsResponse, Unasked> {
        self.tasks.block_on(luned::Shared::list_automation_runs(
            self.daemon,
            daemon::ASKING,
            request,
        ))
    }

    fn list_automations(
        &self,
        request: ListAutomationsRequest,
    ) -> Result<luned::api::ListAutomationsResponse, Unasked> {
        self.tasks.block_on(luned::Shared::list_automations(
            self.daemon,
            daemon::ASKING,
            request,
        ))
    }
}

fn find_run_by_id(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    run_id: &RunId,
    on: Option<&Destination>,
) -> Result<Option<AutomationRun>, String> {
    let lookup = SharedRunLookup { tasks, daemon };
    find_run_by_id_with(&lookup, run_id, on)
}

fn find_run_by_id_with<D: RunLookup>(
    daemon: &D,
    run_id: &RunId,
    on: Option<&Destination>,
) -> Result<Option<AutomationRun>, String> {
    let target = run_id.as_str();
    assert_ne!(target, "");
    let on_target = on_of(on.cloned());
    let direct = ShowAutomationRunRequest {
        on: on_target.clone(),
        run_id: target.to_owned(),
    };
    match daemon.show_automation_run(direct) {
        Ok(response) => return Ok(response.run),
        Err(Unasked::Asked(status)) if status.code() == Code::Unimplemented => {}
        Err(unasked) => return Err(unasked.said(None)),
    }
    let request = ListAutomationRunsRequest {
        on: on_target.clone(),
        target: None,
        limit: EVERY_KEPT_RUN,
    };
    let response = daemon
        .list_automation_runs(request)
        .map_err(|unasked| unasked.said(None))?;
    if let Some(found) = response.runs.into_iter().find(|run| run.id == target) {
        assert_eq!(found.id, target);
        return Ok(Some(found));
    }
    let jobs = daemon
        .list_automations(ListAutomationsRequest {
            on: on_target.clone(),
        })
        .map_err(|unasked| unasked.said(None))?
        .jobs;
    for job in jobs.into_iter().take(JOBS_MAX) {
        let request = ListAutomationRunsRequest {
            on: on_target.clone(),
            target: Some(job.id),
            limit: EVERY_KEPT_RUN,
        };
        let runs = daemon
            .list_automation_runs(request)
            .map_err(|unasked| unasked.said(None))?
            .runs;
        if let Some(found) = runs.into_iter().find(|run| run.id == target) {
            assert_eq!(found.id, target);
            return Ok(Some(found));
        }
    }
    Ok(None)
}

#[must_use]
pub fn format_run_started(run: &AutomationRun, on: Option<&Destination>) -> String {
    let status = run_status_label(run.status);
    let on_flag = on.map_or_else(String::new, |dest| format!(" --on {dest}"));
    format!(
        "started run {} for {} ({status})\ninspect with: lune automations run-show {}{on_flag}",
        run.id, run.job_name, run.id
    )
}

#[must_use]
pub fn format_run_full(run: &AutomationRun) -> String {
    format_run_full_in_zone(run, run.timezone.as_deref().unwrap_or("local"))
}

#[must_use]
fn format_run_full_in_zone(run: &AutomationRun, zone: &str) -> String {
    use std::fmt::Write as _;

    let started = run
        .started_at
        .and_then(|ts| SystemTime::try_from(ts).ok())
        .map_or_else(|| "-".to_owned(), |at| tz::format_in_zone(at, zone));
    let status = run_status_label(run.status);
    let mut out = String::new();
    let _ = writeln!(out, "id: {}", run.id);
    let _ = writeln!(out, "job: {} ({})", run.job_name, run.job_id);
    let _ = writeln!(out, "trigger: {}", run.trigger);
    let _ = writeln!(out, "status: {status}");
    let _ = writeln!(out, "started: {started}");
    if let Some(finished) = run.finished_at.and_then(|ts| SystemTime::try_from(ts).ok()) {
        let _ = writeln!(out, "finished: {}", tz::format_in_zone(finished, zone));
    }
    if let Some(code) = run.precheck_exit_code {
        let _ = writeln!(out, "precheck exit: {code}");
    }
    for (label, text) in [("error", &run.error), ("summary", &run.summary)] {
        let Some(text) = text.as_deref().filter(|text| !text.is_empty()) else {
            continue;
        };
        let _ = writeln!(out, "{label}:");
        for line in text.lines() {
            let _ = writeln!(out, "{}", printable(line));
        }
    }
    out.trim_end_matches('\n').to_owned()
}

#[must_use]
fn format_job_details(job: &AutomationJob, runs: &[AutomationRun], full: bool) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "id: {}", job.id);
    let _ = writeln!(out, "name: {}", job.name);
    let _ = writeln!(
        out,
        "state: {}",
        if job.paused { "paused" } else { "active" }
    );
    let _ = writeln!(out, "project: {}", job.project);
    let schedule =
        Schedule::of_api(job.schedule.clone()).map_or_else(|_| "-".to_owned(), |s| s.label());
    let _ = writeln!(out, "schedule: {} ({})", schedule, job.timezone);
    let _ = writeln!(
        out,
        "next run: {}",
        job.next_run_at
            .and_then(|ts| SystemTime::try_from(ts).ok())
            .map_or_else(
                || "-".to_owned(),
                |at| tz::format_in_zone(at, &job.timezone)
            )
    );
    let _ = writeln!(
        out,
        "last run: {} ({})",
        job.last_run_at
            .and_then(|ts| SystemTime::try_from(ts).ok())
            .map_or_else(
                || "never".to_owned(),
                |at| tz::format_in_zone(at, &job.timezone),
            ),
        run_status_label(job.last_run_status)
    );
    let _ = writeln!(
        out,
        "session mode: {}",
        match AutomationSessionMode::try_from(job.session_mode) {
            Ok(AutomationSessionMode::Reuse) => "reuse",
            _ => "fresh",
        }
    );
    let _ = writeln!(out, "missed-run grace: {}m", job.missed_run_grace_minutes);
    let _ = writeln!(out, "quiet: {}", job.quiet);
    if let Some(harness) = job.harness.and_then(|raw| Harness::said(Some(raw)).ok()) {
        let _ = writeln!(out, "harness: {}", harness.program());
    }
    if let Ok(launch) = LaunchOptions::of_api(job.launch_options.clone()) {
        if let Some(model) = launch.model {
            let _ = writeln!(out, "model: {model}");
        }
        if let Some(effort) = launch.effort {
            let _ = writeln!(out, "effort: {effort}");
        }
        if let Some(mode) = launch.permission_mode {
            let _ = writeln!(out, "permission mode: {mode}");
        }
    }
    if !job.extra_agent_args.is_empty() {
        let _ = writeln!(out, "extra agent args: {}", job.extra_agent_args.join(" "));
    }
    if let Some(precheck) = &job.precheck {
        let _ = writeln!(
            out,
            "precheck: {} (timeout {}s)",
            precheck, job.precheck_timeout_secs
        );
    }
    let _ = writeln!(out, "prompt: {}", job.prompt);
    if !runs.is_empty() {
        let _ = writeln!(out, "recent runs:");
        for (idx, run) in runs.iter().enumerate() {
            if full {
                if idx > 0 {
                    let _ = writeln!(out);
                }
                for line in format_run_full_in_zone(run, &job.timezone).split('\n') {
                    let _ = writeln!(out, "  {line}");
                }
            } else {
                let _ = writeln!(out, "  {}", format_run_line_in_zone(run, &job.timezone));
            }
        }
    }
    out
}

#[derive(Serialize)]
struct JsonJob {
    id: String,
    name: String,
    state: &'static str,
    paused: bool,
    project: String,
    prompt: String,
    schedule: String,
    timezone: String,
    next_run_at: Option<String>,
    last_run_at: Option<String>,
    last_run_status: &'static str,
    session_mode: &'static str,
    missed_run_grace_minutes: u32,
    quiet: bool,
    precheck: Option<String>,
    precheck_timeout_secs: u32,
}

impl JsonJob {
    fn of(job: &AutomationJob) -> JsonJob {
        let schedule =
            Schedule::of_api(job.schedule.clone()).map_or_else(|_| "-".to_owned(), |s| s.label());
        JsonJob {
            id: job.id.clone(),
            name: job.name.clone(),
            state: if job.paused { "paused" } else { "active" },
            paused: job.paused,
            project: job.project.clone(),
            prompt: job.prompt.clone(),
            schedule,
            timezone: job.timezone.clone(),
            next_run_at: job
                .next_run_at
                .and_then(|ts| SystemTime::try_from(ts).ok())
                .map(log::utc),
            last_run_at: job
                .last_run_at
                .and_then(|ts| SystemTime::try_from(ts).ok())
                .map(log::utc),
            last_run_status: run_status_label(job.last_run_status),
            session_mode: match AutomationSessionMode::try_from(job.session_mode) {
                Ok(AutomationSessionMode::Reuse) => "reuse",
                _ => "fresh",
            },
            missed_run_grace_minutes: job.missed_run_grace_minutes,
            quiet: job.quiet,
            precheck: job.precheck.clone(),
            precheck_timeout_secs: job.precheck_timeout_secs,
        }
    }
}

#[derive(Serialize)]
struct JsonRun {
    id: String,
    job_id: String,
    job_name: String,
    trigger: String,
    status: &'static str,
    started_at: Option<String>,
    finished_at: Option<String>,
    summary: Option<String>,
    error: Option<String>,
    precheck_exit_code: Option<i32>,
}

impl JsonRun {
    fn of(run: &AutomationRun) -> JsonRun {
        JsonRun {
            id: run.id.clone(),
            job_id: run.job_id.clone(),
            job_name: run.job_name.clone(),
            trigger: run.trigger.clone(),
            status: run_status_label(run.status),
            started_at: run
                .started_at
                .and_then(|ts| SystemTime::try_from(ts).ok())
                .map(log::utc),
            finished_at: run
                .finished_at
                .and_then(|ts| SystemTime::try_from(ts).ok())
                .map(log::utc),
            summary: run.summary.clone(),
            error: run.error.clone(),
            precheck_exit_code: run.precheck_exit_code,
        }
    }
}

#[derive(Serialize)]
struct JsonShow {
    job: JsonJob,
    recent_runs: Vec<JsonRun>,
}

#[must_use]
pub fn format_show_json(job: &AutomationJob, runs: &[AutomationRun]) -> String {
    let payload = JsonShow {
        job: JsonJob::of(job),
        recent_runs: runs.iter().map(JsonRun::of).collect(),
    };
    serde_json::to_string_pretty(&payload).expect("JsonShow serializes")
}

#[must_use]
pub fn format_runs_json(runs: &[AutomationRun]) -> String {
    let payload: Vec<JsonRun> = runs.iter().map(JsonRun::of).collect();
    serde_json::to_string_pretty(&payload).expect("JsonRun list serializes")
}

#[must_use]
pub fn format_run_json(run: &AutomationRun) -> String {
    serde_json::to_string_pretty(&JsonRun::of(run)).expect("JsonRun serializes")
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
    use clap::Parser;
    use clap::error::ErrorKind;
    use luned::api;

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        action: Action,
    }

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

    #[test]
    fn formats_job_and_run_timestamps_in_job_timezone_with_explicit_offset() {
        let ny = "EST5EDT,M3.2.0,M11.1.0";
        let at = tz::unix_secs_to_system_time(1_768_485_600);
        let ts = prost_types::Timestamp::from(at);
        let job = AutomationJob {
            id: "auto-1".to_owned(),
            name: "morning-check".to_owned(),
            project: "/repos/lune".to_owned(),
            prompt: "check".to_owned(),
            schedule: build_schedule(Some(CliPreset::Daily), None, None, Some("09:00")).unwrap(),
            timezone: ny.to_owned(),
            precheck: None,
            precheck_timeout_secs: 30,
            session_mode: AutomationSessionMode::Fresh.into(),
            missed_run_grace_minutes: 15,
            paused: false,
            quiet: false,
            harness: Some(Harness::Codex.to_api().into()),
            launch_options: LaunchOptions {
                model: Some("gpt-5.4".parse::<ModelName>().unwrap()),
                effort: Some("high".parse::<Effort>().unwrap()),
                permission_mode: Some(lune_domain::agent::PermissionMode::Auto),
            }
            .to_api(),
            extra_agent_args: Vec::new(),
            created_at: Some(ts),
            updated_at: Some(ts),
            next_run_at: Some(ts),
            last_run_at: Some(ts),
            last_run_status: AutomationRunStatus::Succeeded.into(),
            session_id: None,
        };
        let run = AutomationRun {
            id: "run-1".to_owned(),
            job_id: "auto-1".to_owned(),
            job_name: "morning-check".to_owned(),
            trigger: "scheduled".to_owned(),
            status: AutomationRunStatus::Succeeded.into(),
            started_at: Some(ts),
            finished_at: Some(ts),
            summary: Some("all green".to_owned()),
            error: None,
            precheck_exit_code: None,
            timezone: Some(ny.to_owned()),
        };

        let expected_local = tz::format_in_zone(at, ny);
        assert_eq!(expected_local, "2026-01-15T09:00:00-05:00");

        let job_line = format_job_line(&job);
        assert!(job_line.contains("/repos/lune"));
        assert!(job_line.contains(&expected_local));
        assert!(!job_line.contains("14:00:00"));

        let run_line = format_run_line(&run);
        assert!(run_line.contains(&expected_local));
        assert!(!run_line.contains("14:00:00"));

        let run_full = format_run_full(&run);
        assert!(run_full.contains("started: 2026-01-15T09:00:00-05:00"));
        assert!(run_full.contains("finished: 2026-01-15T09:00:00-05:00"));

        let zoneless = AutomationRun {
            timezone: None,
            ..run.clone()
        };
        let details_full = format_job_details(&job, &[zoneless], true);
        assert!(details_full.contains("  started: 2026-01-15T09:00:00-05:00"));

        let details = format_job_details(&job, &[run], false);
        assert!(details.contains("next run: 2026-01-15T09:00:00-05:00"));
        assert!(details.contains("last run: 2026-01-15T09:00:00-05:00 (succeeded)"));
        assert!(details.contains("model: gpt-5.4"));
        assert!(details.contains("effort: high"));
        assert!(details.contains("permission mode: auto"));

        let preview = format_remove_preview(&job, "42");
        assert!(preview.contains("automation: morning-check (auto-1)"));
        assert!(preview.contains("project: /repos/lune"));
        assert!(preview.contains("stored runs: 42"));

        let clears = Clears::of(&UpdateAutomationRequest {
            clear_model: true,
            clear_permission_mode: true,
            ..UpdateAutomationRequest::default()
        });
        assert_eq!(clears.kept_by(&job), ["model", "permission mode"]);
        let cleared = AutomationJob {
            launch_options: LaunchOptions {
                effort: Some("high".parse::<Effort>().unwrap()),
                ..LaunchOptions::default()
            }
            .to_api(),
            ..job
        };
        assert_eq!(clears.kept_by(&cleared), [] as [&str; 0]);
    }

    #[test]
    fn an_older_luned_that_counts_no_runs_gets_a_lower_bound() {
        let shown = ShowAutomationResponse {
            job: None,
            recent_runs: vec![AutomationRun::default(); 20],
            total_runs: None,
        };
        assert_eq!(stored_runs(&shown), "at least 20");
        let counted = ShowAutomationResponse {
            total_runs: Some(0),
            recent_runs: Vec::new(),
            ..shown
        };
        assert_eq!(stored_runs(&counted), "0");
    }

    #[test]
    fn edit_clear_flags_conflict_with_set_flags_and_remove_accepts_yes() {
        let parsed = TestCli::try_parse_from([
            "automations",
            "edit",
            "daily",
            "--clear-model",
            "--clear-effort",
            "--clear-permission-mode",
        ])
        .unwrap();
        assert!(matches!(
            parsed.action,
            Action::Edit {
                clear_model: true,
                clear_effort: true,
                clear_permission_mode: true,
                ..
            }
        ));

        assert!(
            TestCli::try_parse_from([
                "automations",
                "edit",
                "daily",
                "--model",
                "gpt-5.4",
                "--clear-model",
            ])
            .is_err()
        );
        assert!(
            TestCli::try_parse_from([
                "automations",
                "edit",
                "daily",
                "--effort",
                "high",
                "--clear-effort",
            ])
            .is_err()
        );
        assert!(
            TestCli::try_parse_from([
                "automations",
                "edit",
                "daily",
                "--permission-mode",
                "auto",
                "--clear-permission-mode",
            ])
            .is_err()
        );

        let unconfirmed = TestCli::try_parse_from(["automations", "remove", "daily"]).unwrap();
        assert!(matches!(
            unconfirmed.action,
            Action::Remove { yes: false, .. }
        ));

        let confirmed =
            TestCli::try_parse_from(["automations", "remove", "daily", "--yes"]).unwrap();
        assert!(matches!(confirmed.action, Action::Remove { yes: true, .. }));
    }

    #[test]
    fn parses_full_json_wait_and_run_show_cli_flags() {
        lune_protocol::stamp!();

        let show_full =
            crate::Cli::try_parse_from(["lune", "automations", "show", "daily", "--full"]).unwrap();
        assert!(matches!(
            show_full.command,
            Some(crate::Command::Asked(crate::commands::Command::Automations {
                action: Action::Show {
                    ref target,
                    output: OutputArgs {
                        full: true,
                        json: false,
                    },
                    ..
                }
            })) if target == "daily"
        ));

        let runs_json =
            crate::Cli::try_parse_from(["lune", "automations", "runs", "daily", "--json"]).unwrap();
        assert!(matches!(
            runs_json.command,
            Some(crate::Command::Asked(crate::commands::Command::Automations {
                action: Action::Runs {
                    target: Some(ref target),
                    output: OutputArgs {
                        full: false,
                        json: true,
                    },
                    ..
                }
            })) if target == "daily"
        ));

        let run_show =
            crate::Cli::try_parse_from(["lune", "automations", "run-show", "run-42", "--json"])
                .unwrap();
        assert!(matches!(
            run_show.command,
            Some(crate::Command::Asked(crate::commands::Command::Automations {
                action: Action::RunShow {
                    ref run_id,
                    json: true,
                    ..
                }
            })) if run_id == "run-42"
        ));

        let run_wait =
            crate::Cli::try_parse_from(["lune", "automations", "run", "daily", "--wait"]).unwrap();
        assert!(matches!(
            run_wait.command,
            Some(crate::Command::Asked(crate::commands::Command::Automations {
                action: Action::Run {
                    ref target,
                    wait: true,
                    json: false,
                    ..
                }
            })) if target == "daily"
        ));

        for action in ["show", "runs"] {
            let args = ["lune", "automations", action, "daily", "--full", "--json"];
            let error = crate::Cli::try_parse_from(args)
                .err()
                .expect("--full conflicts with --json");
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{args:?}");
        }
    }

    const CREATE: &[&str] = &[
        "automations",
        "create",
        "--name",
        "daily",
        "--project",
        "/repo",
        "--prompt",
        "check",
    ];
    const EDIT: &[&str] = &["automations", "edit", "daily"];

    #[test]
    fn create_and_edit_parse_schedule_and_session_flags() {
        let created = TestCli::try_parse_from(CREATE.iter().copied().chain([
            "--preset",
            "daily",
            "--at",
            "09:00",
            "--precheck-timeout",
            "45",
            "--reuse-session",
            "--missed-run-grace-minutes",
            "20",
        ]))
        .unwrap();
        assert!(matches!(
            created.action,
            Action::Create {
                schedule: ScheduleAndSessionArgs {
                    preset: Some(CliPreset::Daily),
                    cron: None,
                    once: None,
                    at: Some(ref at),
                    precheck_timeout: Some(45),
                    reuse_session: true,
                    fresh_session: false,
                    missed_run_grace_minutes: Some(20),
                },
                ..
            } if at == "09:00"
        ));

        let edited = TestCli::try_parse_from(EDIT.iter().copied().chain([
            "--cron",
            "*/15 * * * *",
            "--fresh-session",
        ]))
        .unwrap();
        assert!(matches!(
            edited.action,
            Action::Edit {
                schedule: ScheduleAndSessionArgs {
                    preset: None,
                    cron: Some(ref cron),
                    once: None,
                    at: None,
                    precheck_timeout: None,
                    reuse_session: false,
                    fresh_session: true,
                    missed_run_grace_minutes: None,
                },
                ..
            } if cron == "*/15 * * * *"
        ));
    }

    #[test]
    fn create_and_edit_accept_once_and_reject_conflicting_flags() {
        const ONCE: &str = "2026-07-01T10:00:00Z";
        for base in [CREATE, EDIT] {
            let parsed =
                TestCli::try_parse_from(base.iter().copied().chain(["--once", ONCE])).unwrap();
            let (Action::Create { schedule, .. } | Action::Edit { schedule, .. }) = parsed.action
            else {
                panic!("expected create or edit for {base:?}");
            };
            assert_eq!(schedule.once.as_deref(), Some(ONCE));
            assert!(schedule.preset.is_none());
            assert!(schedule.cron.is_none());
            assert!(!schedule.reuse_session);
            assert!(!schedule.fresh_session);

            for conflict in [
                &["--preset", "daily", "--cron", "0 9 * * *"][..],
                &["--preset", "daily", "--once", ONCE],
                &["--cron", "0 9 * * *", "--once", ONCE],
                &["--reuse-session", "--fresh-session"],
            ] {
                let error = TestCli::try_parse_from(base.iter().chain(conflict))
                    .err()
                    .expect("mutually exclusive flags");
                assert_eq!(
                    error.kind(),
                    ErrorKind::ArgumentConflict,
                    "{base:?} {conflict:?}"
                );
            }
        }
    }

    #[test]
    fn every_action_defaults_to_local_and_accepts_a_remote_host() {
        let destination = |action| match action {
            Action::List { remote }
            | Action::Show { remote, .. }
            | Action::Pause { remote, .. }
            | Action::Resume { remote, .. }
            | Action::Run { remote, .. }
            | Action::Runs { remote, .. }
            | Action::RunShow { remote, .. }
            | Action::Remove { remote, .. }
            | Action::Create { remote, .. }
            | Action::Edit { remote, .. } => remote.on,
        };
        let create = [CREATE, &["--preset", "daily"]].concat();
        for args in [
            create.as_slice(),
            &["automations", "edit", "daily", "--fresh-session"],
            &["automations", "list"],
            &["automations", "show", "daily"],
            &["automations", "pause", "daily"],
            &["automations", "resume", "daily"],
            &["automations", "run", "daily"],
            &["automations", "runs"],
            &["automations", "run-show", "run-1"],
            &["automations", "remove", "daily"],
        ] {
            let local = TestCli::try_parse_from(args).unwrap();
            assert!(destination(local.action).is_none(), "{args:?}");
            let remote =
                TestCli::try_parse_from(args.iter().copied().chain(["--on", "build-box"])).unwrap();
            assert_eq!(
                destination(remote.action).as_ref().map(Destination::as_str),
                Some("build-box"),
                "{args:?}"
            );
        }
    }

    #[test]
    fn full_and_json_formatters_preserve_multiline_summary_and_error() {
        let mut summary = String::from("line 1: triage summary\nline 2: details\n");
        while summary.len() < 3800 {
            summary.push_str("line N: extended report item for full output check\n");
        }
        summary.push_str("FINAL_SUMMARY_MARKER");

        let mut error = String::from("err line 1: command failed\n");
        while error.len() < 900 {
            error.push_str("err line N: stack frame detail\n");
        }
        error.push_str("FINAL_ERROR_MARKER");

        let run = AutomationRun {
            id: "run-99".to_owned(),
            job_id: "job-1".to_owned(),
            job_name: "daily-triage".to_owned(),
            trigger: "manual".to_owned(),
            status: AutomationRunStatus::Failed as i32,
            started_at: Some(SystemTime::UNIX_EPOCH.into()),
            finished_at: Some(SystemTime::UNIX_EPOCH.into()),
            summary: Some(summary.clone()),
            error: Some(error.clone()),
            precheck_exit_code: Some(0),
            timezone: None,
        };

        let compact = format_run_line(&run);
        assert!(compact.contains("err line 1: command failed"));
        assert!(!compact.contains("FINAL_ERROR_MARKER"));
        assert!(!compact.contains("FINAL_SUMMARY_MARKER"));

        let full = format_run_full(&run);
        assert!(full.contains("id: run-99"));
        assert!(full.contains("FINAL_ERROR_MARKER"));
        assert!(full.contains("FINAL_SUMMARY_MARKER"));

        let job = AutomationJob {
            id: "job-1".to_owned(),
            name: "daily-triage".to_owned(),
            project: "/repo".to_owned(),
            prompt: "check everything".to_owned(),
            timezone: "UTC".to_owned(),
            ..AutomationJob::default()
        };

        let show_compact = format_job_details(&job, std::slice::from_ref(&run), false);
        assert!(!show_compact.contains("FINAL_SUMMARY_MARKER"));

        let show_full = format_job_details(&job, std::slice::from_ref(&run), true);
        assert!(show_full.contains("FINAL_SUMMARY_MARKER"));
        assert!(show_full.contains("FINAL_ERROR_MARKER"));

        let json_show: serde_json::Value =
            serde_json::from_str(&format_show_json(&job, std::slice::from_ref(&run))).unwrap();
        assert_eq!(json_show["recent_runs"][0]["summary"], summary);
        assert_eq!(json_show["recent_runs"][0]["error"], error);

        let json_runs: serde_json::Value =
            serde_json::from_str(&format_runs_json(std::slice::from_ref(&run))).unwrap();
        assert_eq!(json_runs[0]["id"], "run-99");
        assert_eq!(json_runs[0]["summary"], summary);

        let json_run: serde_json::Value = serde_json::from_str(&format_run_json(&run)).unwrap();
        assert_eq!(json_run["error"], error);
    }

    #[test]
    fn a_waited_run_ends_with_its_result_or_as_lost_and_never_waits_for_nothing() {
        let run = |id: &str, status: AutomationRunStatus| AutomationRun {
            id: id.to_owned(),
            status: status.into(),
            ..AutomationRun::default()
        };
        let shown = |job: AutomationRunStatus, recent_runs: Vec<AutomationRun>| {
            let job = AutomationJob {
                last_run_status: job.into(),
                ..AutomationJob::default()
            };
            let response = ShowAutomationResponse {
                job: Some(job),
                recent_runs,
                total_runs: None,
            };
            progress_of("run-1", response)
        };
        let failed = run("run-1", AutomationRunStatus::Failed);
        let other = run("run-0", AutomationRunStatus::Succeeded);

        assert_eq!(
            shown(
                AutomationRunStatus::Running,
                vec![run("run-1", AutomationRunStatus::Running), other.clone()]
            ),
            RunProgress::Running
        );
        assert_eq!(
            shown(AutomationRunStatus::Running, vec![other.clone()]),
            RunProgress::Running,
            "an older service lists a run only once it ends"
        );
        assert_eq!(
            shown(
                AutomationRunStatus::Failed,
                vec![failed.clone(), other.clone()]
            ),
            RunProgress::Ended(Box::new(failed))
        );
        assert_eq!(
            shown(AutomationRunStatus::Succeeded, vec![other]),
            RunProgress::Lost
        );
    }

    #[test]
    fn printed_runs_carry_no_terminal_control_codes() {
        let run = AutomationRun {
            summary: Some("first \u{1b}]52;c;cHduZWQ=\u{7} line\r\n\tsecond line\r\n".to_owned()),
            ..AutomationRun::default()
        };
        let full = format_run_full(&run);
        assert!(full.ends_with("line\n\tsecond line"), "{full:?}");
        for printed in [full, format_run_line(&run)] {
            let code = |ch: char| ch.is_control() && ch != '\n' && ch != '\t';
            assert!(!printed.contains(code), "{printed:?}");
        }
    }

    #[test]
    fn format_run_started_prints_run_id_and_run_show_hint() {
        let running = AutomationRun {
            id: "run-async-7".to_owned(),
            job_id: "job-1".to_owned(),
            job_name: "daily-triage".to_owned(),
            trigger: "manual".to_owned(),
            status: AutomationRunStatus::Running as i32,
            ..AutomationRun::default()
        };
        let local = format_run_started(&running, None);
        assert!(local.contains("run-async-7"));
        assert!(local.contains("lune automations run-show run-async-7"));
        assert!(!local.ends_with("  -"));

        let remote_dest: Destination = "build-box".parse().unwrap();
        let remote = format_run_started(&running, Some(&remote_dest));
        assert!(remote.contains("lune automations run-show run-async-7 --on build-box"));
    }

    struct MockRunLookup {
        jobs: Vec<AutomationJob>,
        runs_by_job: std::collections::BTreeMap<String, Vec<AutomationRun>>,
        show_behavior: MockShowBehavior,
        show_calls: std::cell::Cell<usize>,
        list_runs_calls: std::cell::Cell<usize>,
        list_jobs_calls: std::cell::Cell<usize>,
        transferred_runs: std::cell::Cell<usize>,
        last_on: std::cell::RefCell<Option<String>>,
    }

    enum MockShowBehavior {
        Direct,
        Unimplemented,
        Error(Code, &'static str),
    }

    impl MockRunLookup {
        fn with_jobs_and_runs(
            job_count: usize,
            runs_per_job: usize,
            show_behavior: MockShowBehavior,
        ) -> Self {
            let mut jobs = Vec::with_capacity(job_count);
            let mut runs_by_job = std::collections::BTreeMap::new();
            let mut seconds = 1_770_000_000_i64;
            for job_idx in 0..job_count {
                let job_id = format!("job-{job_idx:03}");
                let job_name = format!("auto-{job_idx:03}");
                let timezone = if job_idx % 2 == 0 {
                    "America/New_York"
                } else {
                    "Europe/Berlin"
                };
                jobs.push(AutomationJob {
                    id: job_id.clone(),
                    name: job_name.clone(),
                    timezone: timezone.to_owned(),
                    ..AutomationJob::default()
                });
                let mut runs = Vec::with_capacity(runs_per_job);
                for run_idx in 0..runs_per_job {
                    seconds += 1;
                    runs.push(AutomationRun {
                        id: format!("run-{job_idx:03}-{run_idx:03}"),
                        job_id: job_id.clone(),
                        job_name: job_name.clone(),
                        trigger: "scheduled".to_owned(),
                        status: AutomationRunStatus::Succeeded as i32,
                        started_at: Some(prost_types::Timestamp { seconds, nanos: 0 }),
                        timezone: Some(timezone.to_owned()),
                        ..AutomationRun::default()
                    });
                }
                runs.reverse();
                runs_by_job.insert(job_id, runs);
            }
            Self {
                jobs,
                runs_by_job,
                show_behavior,
                show_calls: std::cell::Cell::new(0),
                list_runs_calls: std::cell::Cell::new(0),
                list_jobs_calls: std::cell::Cell::new(0),
                transferred_runs: std::cell::Cell::new(0),
                last_on: std::cell::RefCell::new(None),
            }
        }

        fn reset_counts(&self) {
            self.show_calls.set(0);
            self.list_runs_calls.set(0);
            self.list_jobs_calls.set(0);
            self.transferred_runs.set(0);
        }

        fn total_rpcs(&self) -> usize {
            self.show_calls.get() + self.list_runs_calls.get() + self.list_jobs_calls.get()
        }
    }

    impl RunLookup for MockRunLookup {
        fn show_automation_run(
            &self,
            request: ShowAutomationRunRequest,
        ) -> Result<ShowAutomationRunResponse, Unasked> {
            self.show_calls.set(self.show_calls.get() + 1);
            *self.last_on.borrow_mut() = request.on.map(|on| on.destination);
            match self.show_behavior {
                MockShowBehavior::Direct => {
                    let run = self
                        .runs_by_job
                        .values()
                        .flatten()
                        .find(|run| run.id == request.run_id)
                        .cloned();
                    if run.is_some() {
                        self.transferred_runs.set(self.transferred_runs.get() + 1);
                    }
                    Ok(ShowAutomationRunResponse { run })
                }
                MockShowBehavior::Unimplemented => Err(Unasked::Asked(
                    tonic::Status::unimplemented("ShowAutomationRun is not implemented"),
                )),
                MockShowBehavior::Error(code, message) => {
                    Err(Unasked::Asked(tonic::Status::new(code, message)))
                }
            }
        }

        fn list_automation_runs(
            &self,
            request: ListAutomationRunsRequest,
        ) -> Result<luned::api::ListAutomationRunsResponse, Unasked> {
            self.list_runs_calls.set(self.list_runs_calls.get() + 1);
            let cap = usize::try_from(request.limit).unwrap_or(200).min(200);
            let runs = if let Some(target) = request.target {
                self.runs_by_job
                    .get(&target)
                    .map(|runs| runs.iter().take(cap).cloned().collect())
                    .unwrap_or_default()
            } else {
                let mut all: Vec<AutomationRun> =
                    self.runs_by_job.values().flatten().cloned().collect();
                all.sort_by_key(|run| {
                    std::cmp::Reverse(run.started_at.as_ref().map_or(0, |ts| ts.seconds))
                });
                all.truncate(cap);
                all
            };
            self.transferred_runs
                .set(self.transferred_runs.get() + runs.len());
            Ok(luned::api::ListAutomationRunsResponse { runs })
        }

        fn list_automations(
            &self,
            _request: ListAutomationsRequest,
        ) -> Result<luned::api::ListAutomationsResponse, Unasked> {
            self.list_jobs_calls.set(self.list_jobs_calls.get() + 1);
            Ok(luned::api::ListAutomationsResponse {
                jobs: self.jobs.clone(),
            })
        }
    }

    #[test]
    fn find_run_by_id_uses_single_show_automation_run_rpc_for_older_and_missing_runs() {
        let daemon = MockRunLookup::with_jobs_and_runs(3, 100, MockShowBehavior::Direct);
        let remote: Destination = "build-box".parse().unwrap();

        let older_id = RunId::parse("  run-000-000  ").unwrap();
        let older = find_run_by_id_with(&daemon, &older_id, Some(&remote))
            .unwrap()
            .unwrap();
        assert_eq!(older.id, "run-000-000");
        assert_eq!(older.timezone.as_deref(), Some("America/New_York"));
        assert_eq!(daemon.last_on.borrow().as_deref(), Some("build-box"));
        assert_eq!(daemon.show_calls.get(), 1);
        assert_eq!(daemon.list_runs_calls.get(), 0);
        assert_eq!(daemon.list_jobs_calls.get(), 0);
        assert_eq!(daemon.total_rpcs(), 1);

        let missing_id = RunId::parse("run-missing-999").unwrap();
        let missing = find_run_by_id_with(&daemon, &missing_id, None).unwrap();
        assert_eq!(missing, None);
        assert_eq!(daemon.show_calls.get(), 2);
        assert_eq!(daemon.list_runs_calls.get(), 0);
        assert_eq!(daemon.list_jobs_calls.get(), 0);
    }

    #[test]
    fn find_run_by_id_falls_back_to_legacy_scan_on_unimplemented() {
        let daemon = MockRunLookup::with_jobs_and_runs(3, 100, MockShowBehavior::Unimplemented);

        let older_id = RunId::parse("  run-000-000  ").unwrap();
        let older = find_run_by_id_with(&daemon, &older_id, None)
            .unwrap()
            .unwrap();
        assert_eq!(older.id, "run-000-000");
        assert_eq!(older.timezone.as_deref(), Some("America/New_York"));
        assert_eq!(daemon.show_calls.get(), 1);
        assert_eq!(daemon.list_jobs_calls.get(), 1);
        assert_eq!(daemon.list_runs_calls.get(), 2);
    }

    #[test]
    fn find_run_by_id_does_not_fall_back_on_non_unimplemented_errors() {
        let daemon = MockRunLookup::with_jobs_and_runs(
            3,
            100,
            MockShowBehavior::Error(Code::FailedPrecondition, "automations actor stopped"),
        );

        let run_id = RunId::parse("run-000-000").unwrap();
        let err = find_run_by_id_with(&daemon, &run_id, None).unwrap_err();
        assert!(err.contains("automations actor stopped"), "{err}");
        assert_eq!(daemon.show_calls.get(), 1);
        assert_eq!(daemon.list_runs_calls.get(), 0);
        assert_eq!(daemon.list_jobs_calls.get(), 0);
    }

    #[test]
    fn find_run_by_id_full_capacity_256_jobs_by_200_runs_direct_vs_legacy() {
        let direct = MockRunLookup::with_jobs_and_runs(256, 200, MockShowBehavior::Direct);
        let legacy = MockRunLookup::with_jobs_and_runs(256, 200, MockShowBehavior::Unimplemented);

        let older_id = RunId::parse("run-254-000").unwrap();
        let missing_id = RunId::parse("run-missing-never").unwrap();

        let found_direct = find_run_by_id_with(&direct, &older_id, None)
            .unwrap()
            .unwrap();
        assert_eq!(found_direct.id, older_id.as_str());
        assert_eq!(direct.total_rpcs(), 1);
        assert_eq!(direct.transferred_runs.get(), 1);

        direct.reset_counts();
        let missing_direct = find_run_by_id_with(&direct, &missing_id, None).unwrap();
        assert_eq!(missing_direct, None);
        assert_eq!(direct.total_rpcs(), 1);
        assert_eq!(direct.transferred_runs.get(), 0);

        let found_legacy = find_run_by_id_with(&legacy, &older_id, None)
            .unwrap()
            .unwrap();
        assert_eq!(found_legacy.id, older_id.as_str());
        let legacy_older_scan_rpcs = legacy.list_runs_calls.get() + legacy.list_jobs_calls.get();
        let legacy_older_runs = legacy.transferred_runs.get();
        assert_eq!(legacy_older_scan_rpcs, 257);
        assert_eq!(legacy_older_runs, 51_200);

        legacy.reset_counts();
        let missing_legacy = find_run_by_id_with(&legacy, &missing_id, None).unwrap();
        assert_eq!(missing_legacy, None);
        let legacy_missing_scan_rpcs = legacy.list_runs_calls.get() + legacy.list_jobs_calls.get();
        let legacy_missing_runs = legacy.transferred_runs.get();
        assert_eq!(legacy_missing_scan_rpcs, 258);
        assert_eq!(legacy_missing_runs, 51_400);
    }
}

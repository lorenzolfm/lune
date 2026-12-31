use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, SystemTime};

use lune_domain::agent::{Harness, LaunchOptions};
use lune_domain::projects::Dir;

use crate::core;
use crate::headless::{self, AgyAnswer};
use crate::mcp::{EphemeralFile, LaunchInjection, LoadedMcp, PreparedMcp, ProjectName};
use crate::mux;
use crate::program::{self, Ran};
use crate::projects;

use super::store::{
    ERROR_BYTES_MAX, PRECHECK_TIMEOUT_SECS_MAX, RunStatus, RunTrigger, SUMMARY_BYTES_MAX,
    SessionMode, StoredJob, StoredRun, time_to_millis, truncate_utf8,
};

const PRECHECK_OUTPUT_MAX: u64 = 16 * 1024;
const AGENT_TIMEOUT: Duration = Duration::from_mins(10);

static AUTOMATION_MCP_SEQ: AtomicU64 = AtomicU64::new(1);

const _: () = assert!(PRECHECK_OUTPUT_MAX > 0);
const _: () = assert!(!AGENT_TIMEOUT.is_zero());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrecheckResult {
    Passed,
    Skipped {
        exit_code: Option<i32>,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcome {
    pub run: StoredRun,
    pub harness: Harness,
    pub session_id: Option<String>,
}

enum RunEnding {
    Succeeded {
        summary: Option<String>,
        session_id: Option<String>,
    },
    Quiet {
        session_id: Option<String>,
    },
    Failed {
        error: String,
    },
    SkippedPrecheck {
        exit_code: Option<i32>,
        reason: String,
    },
}

struct OutcomeBuilder<'a> {
    job: &'a StoredJob,
    trigger: RunTrigger,
    run_id: String,
    started_at_millis: u64,
}

impl OutcomeBuilder<'_> {
    fn build(self, ending: RunEnding, finished_at: SystemTime) -> RunOutcome {
        let finished_at_millis = time_to_millis(finished_at).max(self.started_at_millis);
        let kept_session = self.job.session_id.clone();
        let (status, summary, error, precheck_exit_code, session_id) = match ending {
            RunEnding::Succeeded {
                summary,
                session_id,
            } => (RunStatus::Succeeded, summary, None, None, session_id),
            RunEnding::Quiet { session_id } => (RunStatus::Quiet, None, None, None, session_id),
            RunEnding::Failed { error } => {
                (RunStatus::Failed, None, Some(error), None, kept_session)
            }
            RunEnding::SkippedPrecheck { exit_code, reason } => (
                RunStatus::SkippedPrecheck,
                None,
                Some(reason),
                exit_code,
                kept_session,
            ),
        };
        let outcome = RunOutcome {
            run: StoredRun {
                id: self.run_id,
                job_id: self.job.id.clone(),
                job_name: self.job.name.clone(),
                trigger: self.trigger,
                status,
                started_at_millis: self.started_at_millis,
                finished_at_millis: Some(finished_at_millis),
                summary,
                error,
                precheck_exit_code,
            },
            harness: self.job.effective_harness(),
            session_id,
        };
        assert_eq!(outcome.run.job_id, self.job.id);
        assert_eq!(outcome.run.validate_invariants(), Ok(()));
        outcome
    }
}

#[must_use]
pub fn is_quiet_reply(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("NO_ACTION")
        || trimmed.eq_ignore_ascii_case("HEARTBEAT_OK")
}

#[must_use]
pub fn run_precheck(script: &str, cwd: &Path, timeout: Duration) -> PrecheckResult {
    assert_ne!(script.trim(), "");
    assert!(!timeout.is_zero());
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]);
    assert!(cwd.is_dir());
    cmd.current_dir(cwd);
    mux::own::in_no_terminal(&mut cmd);
    match program::run_alone_prefix(&mut cmd, timeout, PRECHECK_OUTPUT_MAX) {
        Ok(Ran::Ended { status, .. }) if status.success() => PrecheckResult::Passed,
        Ok(Ran::Ended {
            status,
            stdout,
            stderr,
        }) => {
            let exit_code = status.code();
            let detail = first_non_empty_line(&stderr)
                .or_else(|| first_non_empty_line(&stdout))
                .unwrap_or_else(|| format!("precheck exited with {status}"));
            PrecheckResult::Skipped {
                exit_code,
                reason: truncate_utf8(&detail, ERROR_BYTES_MAX),
            }
        }
        Ok(Ran::Stuck) => PrecheckResult::Skipped {
            exit_code: None,
            reason: format!("precheck timed out after {}s", timeout.as_secs()),
        },
        Err(error) => PrecheckResult::Skipped {
            exit_code: None,
            reason: truncate_utf8(
                &format!("precheck failed to start: {error}"),
                ERROR_BYTES_MAX,
            ),
        },
    }
}

pub fn execute_job(
    job: &StoredJob,
    trigger: RunTrigger,
    run_id: String,
    started_at: SystemTime,
    core: &SyncSender<core::Command>,
) -> RunOutcome {
    assert_ne!(run_id.trim(), "");
    let harness = job.effective_harness();
    let started_at_millis = time_to_millis(started_at);
    let outcome_builder = OutcomeBuilder {
        job,
        trigger,
        run_id,
        started_at_millis,
    };
    let cwd = match resolve_cwd(&job.project) {
        Ok(cwd) => cwd,
        Err(reason) => {
            return outcome_builder.build(
                RunEnding::Failed {
                    error: truncate_utf8(&reason, ERROR_BYTES_MAX),
                },
                SystemTime::now(),
            );
        }
    };
    if let Some(precheck) = job
        .precheck
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let timeout_secs = job
            .precheck_timeout_secs
            .clamp(1, PRECHECK_TIMEOUT_SECS_MAX);
        let timeout = Duration::from_secs(u64::from(timeout_secs));
        if let PrecheckResult::Skipped { exit_code, reason } =
            run_precheck(precheck, cwd.as_path(), timeout)
        {
            return outcome_builder.build(
                RunEnding::SkippedPrecheck { exit_code, reason },
                SystemTime::now(),
            );
        }
    }

    let session_id = match job.session_mode {
        SessionMode::Fresh => None,
        SessionMode::Reuse => Some(
            job.session_id
                .clone()
                .unwrap_or_else(|| make_session_id(&job.id, started_at_millis)),
        ),
    };
    let resuming = job.session_mode == SessionMode::Reuse && job.session_id.is_some();

    let (mcp_args, _mcp_guard) =
        prepare_automation_mcp(harness, job, &outcome_builder.run_id, &cwd, core);

    let (mut cmd, stdin) = match build_agent_command(
        harness,
        cwd.as_path(),
        &job.prompt,
        &job.launch_options,
        &job.extra_agent_args,
        &mcp_args,
        job.session_mode,
        session_id.as_deref(),
        resuming,
    ) {
        Ok(built) => built,
        Err(error) => {
            return outcome_builder.build(
                RunEnding::Failed {
                    error: truncate_utf8(&error.to_string(), ERROR_BYTES_MAX),
                },
                SystemTime::now(),
            );
        }
    };

    let ran = program::run_alone_reading(&mut cmd, AGENT_TIMEOUT, stdin);
    let finished_at = SystemTime::now();

    let ending = match ran {
        Ok(Ran::Ended { status, stdout, .. }) if status.success() => {
            match parse_agent_stdout(harness, &stdout) {
                Ok(reply) => {
                    if job.quiet && is_quiet_reply(&reply) {
                        RunEnding::Quiet { session_id }
                    } else {
                        let trimmed = reply.trim();
                        let summary = if trimmed.is_empty() {
                            None
                        } else {
                            Some(truncate_utf8(trimmed, SUMMARY_BYTES_MAX))
                        };
                        RunEnding::Succeeded {
                            summary,
                            session_id,
                        }
                    }
                }
                Err(why) => RunEnding::Failed {
                    error: truncate_utf8(&why, ERROR_BYTES_MAX),
                },
            }
        }
        Ok(Ran::Ended {
            status,
            stdout,
            stderr,
        }) => {
            let why = if harness == Harness::Codex {
                headless::codex_failure(&stderr, status)
            } else {
                first_non_empty_line(&stderr)
                    .or_else(|| first_non_empty_line(&stdout))
                    .unwrap_or_else(|| format!("agent exited with {status}"))
            };
            RunEnding::Failed {
                error: truncate_utf8(&why, ERROR_BYTES_MAX),
            }
        }
        Ok(Ran::Stuck) => RunEnding::Failed {
            error: format!("agent timed out after {}s", AGENT_TIMEOUT.as_secs()),
        },
        Err(error) => RunEnding::Failed {
            error: truncate_utf8(&format!("agent failed to start: {error}"), ERROR_BYTES_MAX),
        },
    };

    outcome_builder.build(ending, finished_at)
}

#[expect(
    clippy::too_many_arguments,
    reason = "agent command builder takes per-job launch fields plus prepared MCP args"
)]
pub fn build_agent_command(
    harness: Harness,
    cwd: &Path,
    prompt: &str,
    launch_options: &LaunchOptions,
    extra_agent_args: &[String],
    mcp_args: &[String],
    session_mode: SessionMode,
    session_id: Option<&str>,
    resuming: bool,
) -> io::Result<(Command, Stdio)> {
    assert!(cwd.is_dir());
    assert_eq!(launch_options.validate(harness), Ok(()));
    assert!(
        mcp_args.is_empty() || crate::mcp::launch_injection(harness) == LaunchInjection::Supported,
        "no MCP args are prepared for a harness that takes none"
    );
    let (mut cmd, stdin) = match harness {
        Harness::ClaudeCode => {
            let mut claude = Command::new(Harness::ClaudeCode.program());
            let mut args = vec!["-p".to_owned()];
            if let Some(model) = launch_options.model.as_ref() {
                args.push("--model".to_owned());
                args.push(model.as_str().to_owned());
            }
            if let Some(effort) = launch_options.effort {
                args.extend(effort.args_for_harness(Harness::ClaudeCode));
            }
            if let Some(mode) = launch_options.permission_mode {
                args.extend(
                    mode.args_for_harness(Harness::ClaudeCode)
                        .iter()
                        .copied()
                        .map(str::to_owned),
                );
            }
            match (session_mode, session_id) {
                (SessionMode::Fresh, _) => {
                    args.push("--no-session-persistence".to_owned());
                }
                (SessionMode::Reuse, Some(id)) if resuming => {
                    args.push("--resume".to_owned());
                    args.push(id.to_owned());
                }
                (SessionMode::Reuse, Some(id)) => {
                    args.push("--session-id".to_owned());
                    args.push(id.to_owned());
                }
                (SessionMode::Reuse, None) => {}
            }
            args.extend(extra_agent_args.iter().cloned());
            lune_domain::projects::insert_harness_args(Harness::ClaudeCode, &mut args, mcp_args);
            claude.args(&args);
            (claude, program::saying(prompt)?)
        }
        Harness::Pi => {
            let mut pi = Command::new(Harness::Pi.program());
            pi.arg("-p");
            if let Some(model) = launch_options.model.as_ref() {
                pi.args(["--model", model.as_str()]);
            }
            if let Some(effort) = launch_options.effort {
                pi.args(effort.args_for_harness(Harness::Pi));
            }
            if let Some(mode) = launch_options.permission_mode {
                pi.args(mode.args_for_harness(Harness::Pi));
            }
            match (session_mode, session_id) {
                (SessionMode::Fresh, _) => {
                    pi.arg("--no-session");
                }
                (SessionMode::Reuse, Some(id)) => {
                    pi.args(["--session", id]);
                }
                (SessionMode::Reuse, None) => {}
            }
            pi.args(extra_agent_args);
            (pi, program::saying(prompt)?)
        }
        Harness::Antigravity => {
            let mut agy = Command::new(Harness::Antigravity.program());
            agy.args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ]);
            if let Some(model) = launch_options.model.as_ref() {
                agy.args(["--model", model.as_str()]);
            }
            if let Some(effort) = launch_options.effort {
                agy.args(effort.args_for_harness(Harness::Antigravity));
            }
            if let Some(mode) = launch_options.permission_mode {
                agy.args(mode.args_for_harness(Harness::Antigravity));
            }
            agy.args(extra_agent_args);
            let message = headless::agy_message(prompt);
            (agy, program::saying(&message)?)
        }
        Harness::Codex => {
            let mut codex = Command::new(Harness::Codex.program());
            let mut args = Vec::new();
            if let Some(mode) = launch_options.permission_mode {
                args.extend(
                    mode.args_for_harness(Harness::Codex)
                        .iter()
                        .copied()
                        .map(str::to_owned),
                );
            }
            args.push("exec".to_owned());
            if session_mode == SessionMode::Fresh {
                args.push("--ephemeral".to_owned());
            }
            args.push("--skip-git-repo-check".to_owned());
            args.push("--color".to_owned());
            args.push("never".to_owned());
            if let Some(model) = launch_options.model.as_ref() {
                args.push("-m".to_owned());
                args.push(model.as_str().to_owned());
            }
            if let Some(effort) = launch_options.effort {
                args.extend(effort.args_for_harness(Harness::Codex));
            }
            args.extend(extra_agent_args.iter().cloned());
            lune_domain::projects::insert_harness_args(Harness::Codex, &mut args, mcp_args);
            args.push(headless::CODEX_TOLD_ON_STDIN.to_owned());
            codex.args(&args);
            (codex, program::saying(prompt)?)
        }
    };
    cmd.current_dir(cwd);
    mux::own::in_no_terminal(&mut cmd);
    Ok((cmd, stdin))
}

fn project_name(
    cwd: &Dir,
    core: &SyncSender<core::Command>,
) -> Result<Option<ProjectName>, String> {
    let spot = projects::spot(cwd.as_str())?;
    let unkept = spot.dir().last().to_owned();
    let kept = core::ask(core, |answer| core::Command::ProjectHolding {
        spot,
        answer,
    })
    .ok_or_else(|| "luned's core has stopped".to_owned())??;
    let name = kept.map_or(unkept, |name| name.as_str().to_owned());
    Ok(ProjectName::parse(&name).ok())
}

fn automation_mcp_warnings(
    harness: Harness,
    job_name: &str,
    run_id: &str,
    prepared: &PreparedMcp,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(unsupported) = &prepared.unsupported {
        warnings.push(format!("automation {job_name} ({run_id}): {unsupported}"));
    }
    if let Some(skipped) = crate::mcp::skipped_warning(harness, &prepared.skipped) {
        warnings.push(format!("automation {job_name} ({run_id}): {skipped}"));
    }
    warnings
}

fn prepare_automation_mcp(
    harness: Harness,
    job: &StoredJob,
    run_id: &str,
    cwd: &Dir,
    core: &SyncSender<core::Command>,
) -> (Vec<String>, Option<EphemeralFile>) {
    if crate::mcp::should_skip_injection(harness, &job.extra_agent_args) {
        return (Vec::new(), None);
    }
    let loaded = crate::mcp::default_config_path()
        .map_or_else(LoadedMcp::default, |path| crate::mcp::load_from(&path));
    for warning in &loaded.warnings {
        crate::log::say(&format!("config.toml: {warning}"));
    }
    let registry = &loaded.registry;
    let project = if registry.projects.is_empty() {
        Ok(None)
    } else {
        project_name(cwd, core)
            .map_err(|why| format!("the project whose MCP rules apply is unknown: {why}"))
    };
    let launch_id = AUTOMATION_MCP_SEQ.fetch_add(1, Ordering::Relaxed);
    let lookup = |name: &str| std::env::var(name).ok();
    let prepared = project.and_then(|project| {
        let runtime_dir = crate::folder::find().map_err(|error| error.to_string())?;
        crate::mcp::prepare_from_registry(
            registry,
            harness,
            project.as_ref(),
            &runtime_dir,
            launch_id,
            &lookup,
        )
    });
    match prepared {
        Ok(prepared) => {
            for warning in automation_mcp_warnings(harness, &job.name, run_id, &prepared) {
                crate::log::say(&warning);
            }
            (prepared.args, prepared.artifact)
        }
        Err(error) => {
            crate::log::say(&format!(
                "automation {} ({run_id}): {} runs without its MCP servers: {error}",
                job.name,
                harness.program()
            ));
            (Vec::new(), None)
        }
    }
}

fn parse_agent_stdout(harness: Harness, stdout: &[u8]) -> Result<String, String> {
    if harness == Harness::Antigravity {
        return match headless::agy_stream_answer(stdout) {
            Ok(AgyAnswer::Said(text)) => Ok(text),
            Ok(AgyAnswer::StoppedAtTool) => Ok(String::new()),
            Ok(AgyAnswer::Failed(why)) => Err(why),
            Err(error) => Err(format!("invalid agy stream output: {error:?}")),
        };
    }
    Ok(String::from_utf8_lossy(stdout).into_owned())
}

fn resolve_cwd(project: &str) -> Result<Dir, String> {
    projects::found(project).map_err(|why| format!("project directory cannot be used: {why}"))
}

fn first_non_empty_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn make_session_id(job_id: &str, millis: u64) -> String {
    assert_ne!(job_id, "");
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in job_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let part1 = u32::try_from((hash >> 32) & 0xffff_ffff).unwrap_or(0);
    let part2 = u16::try_from((hash >> 16) & 0xffff).unwrap_or(0);
    let part3 = u16::try_from((hash & 0x0fff) | 0x4000).unwrap_or(0x4000);
    let part4 = u16::try_from(((millis >> 48) & 0x3fff) | 0x8000).unwrap_or(0x8000);
    let part5 = millis & 0xffff_ffff_ffff;
    format!("{part1:08x}-{part2:04x}-{part3:04x}-{part4:04x}-{part5:012x}")
}

#[cfg(test)]
mod tests {
    use lune_domain::agent::{Effort, PermissionMode};

    use super::*;
    use crate::automations::schedule::{Preset, Schedule};
    use crate::automations::store::StoredHarness;
    use crate::tz::TimeOfDay;

    fn sample_job(project: String, precheck: Option<String>) -> StoredJob {
        StoredJob {
            id: "auto-precheck".to_owned(),
            name: "guarded".to_owned(),
            project,
            prompt: "check".to_owned(),
            schedule: Schedule::Preset {
                preset: Preset::Daily,
                at_time: Some(TimeOfDay::new(9, 0).unwrap()),
            },
            timezone: "UTC".to_owned(),
            precheck,
            precheck_timeout_secs: 5,
            session_mode: SessionMode::Fresh,
            missed_run_grace_minutes: 15,
            paused: false,
            quiet: false,
            harness: Some(StoredHarness::from(Harness::ClaudeCode)),
            launch_options: LaunchOptions::default(),
            extra_agent_args: Vec::new(),
            created_at_millis: 1_700_000_000_000,
            updated_at_millis: 1_700_000_000_000,
            next_run_at_millis: None,
            last_run_at_millis: None,
            last_run_status: RunStatus::Unspecified,
            session_id: None,
        }
    }

    fn unasked_core() -> SyncSender<core::Command> {
        std::sync::mpsc::sync_channel(1).0
    }

    #[test]
    fn failing_precheck_skips_run_without_spawning_agent() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("agent-ran");
        let mut job = sample_job(
            dir.path().display().to_string(),
            Some("echo nothing-to-do >&2; exit 3".to_owned()),
        );
        job.prompt = format!("touch {}", marker.display());

        let outcome = execute_job(
            &job,
            RunTrigger::Manual,
            "run-1".to_owned(),
            SystemTime::UNIX_EPOCH,
            &unasked_core(),
        );
        assert_eq!(outcome.run.status, RunStatus::SkippedPrecheck);
        assert_eq!(outcome.run.precheck_exit_code, Some(3));
        assert_eq!(outcome.run.error.as_deref(), Some("nothing-to-do"));
        assert_eq!(outcome.run.validate_invariants(), Ok(()));
        assert!(!marker.exists());
    }

    #[test]
    fn missing_explicit_project_directory_fails_without_running_precheck() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let job = sample_job(missing.display().to_string(), Some("exit 0".to_owned()));

        let outcome = execute_job(
            &job,
            RunTrigger::Manual,
            "run-missing".to_owned(),
            SystemTime::UNIX_EPOCH,
            &unasked_core(),
        );
        assert_eq!(outcome.run.status, RunStatus::Failed);
        assert_eq!(outcome.run.validate_invariants(), Ok(()));
        assert!(
            outcome
                .run
                .error
                .as_deref()
                .is_some_and(|e| e.contains("project directory cannot be used"))
        );
    }

    #[test]
    fn early_exit_clamps_finished_at_when_started_at_is_in_the_future() {
        let dir = tempfile::tempdir().unwrap();
        let future_started_at = SystemTime::now() + Duration::from_secs(3600);
        let started_at_millis = time_to_millis(future_started_at);

        let missing = dir.path().join("does-not-exist");
        let missing_job = sample_job(missing.display().to_string(), Some("exit 0".to_owned()));
        let missing_outcome = execute_job(
            &missing_job,
            RunTrigger::Manual,
            "run-future-missing".to_owned(),
            future_started_at,
            &unasked_core(),
        );
        assert_eq!(missing_outcome.run.status, RunStatus::Failed);
        assert_eq!(missing_outcome.run.validate_invariants(), Ok(()));
        assert_eq!(missing_outcome.run.started_at_millis, started_at_millis);
        assert_eq!(
            missing_outcome.run.finished_at_millis,
            Some(started_at_millis)
        );

        let precheck_job = sample_job(
            dir.path().display().to_string(),
            Some("echo skip >&2; exit 2".to_owned()),
        );
        let precheck_outcome = execute_job(
            &precheck_job,
            RunTrigger::Scheduled,
            "run-future-precheck".to_owned(),
            future_started_at,
            &unasked_core(),
        );
        assert_eq!(precheck_outcome.run.status, RunStatus::SkippedPrecheck);
        assert_eq!(precheck_outcome.run.precheck_exit_code, Some(2));
        assert_eq!(precheck_outcome.run.validate_invariants(), Ok(()));
        assert_eq!(precheck_outcome.run.started_at_millis, started_at_millis);
        assert_eq!(
            precheck_outcome.run.finished_at_millis,
            Some(started_at_millis)
        );
    }

    #[test]
    fn only_a_run_whose_agent_answered_replaces_the_job_session() {
        let mut job = sample_job("/project".to_owned(), None);
        job.session_mode = SessionMode::Reuse;
        job.session_id = Some("kept".to_owned());
        let answered = || Some("answered".to_owned());

        for (ending, status, session_id) in [
            (
                RunEnding::Succeeded {
                    summary: None,
                    session_id: answered(),
                },
                RunStatus::Succeeded,
                "answered",
            ),
            (
                RunEnding::Quiet {
                    session_id: answered(),
                },
                RunStatus::Quiet,
                "answered",
            ),
            (
                RunEnding::Failed {
                    error: "broken".to_owned(),
                },
                RunStatus::Failed,
                "kept",
            ),
            (
                RunEnding::SkippedPrecheck {
                    exit_code: Some(1),
                    reason: "nothing-to-do".to_owned(),
                },
                RunStatus::SkippedPrecheck,
                "kept",
            ),
        ] {
            let outcome = OutcomeBuilder {
                job: &job,
                trigger: RunTrigger::Manual,
                run_id: "run-session".to_owned(),
                started_at_millis: 0,
            }
            .build(ending, SystemTime::UNIX_EPOCH);
            assert_eq!(outcome.run.status, status);
            assert_eq!(outcome.session_id.as_deref(), Some(session_id));
        }
    }

    #[test]
    fn a_project_that_is_no_absolute_path_fails_even_where_luned_s_own_folder_holds_it() {
        assert!(Path::new("src").is_dir());
        for project in ["unregistered-project-label", "src"] {
            let job = sample_job(project.to_owned(), Some("exit 0".to_owned()));

            let outcome = execute_job(
                &job,
                RunTrigger::Manual,
                "run-unresolved".to_owned(),
                SystemTime::UNIX_EPOCH,
                &unasked_core(),
            );
            assert_eq!(outcome.run.status, RunStatus::Failed);
            assert!(outcome.run.error.as_deref().is_some_and(|e| {
                e.contains("project directory cannot be used") && e.contains(project)
            }));
        }
    }

    #[test]
    fn verbose_passing_precheck_does_not_fail_output_cap() {
        let dir = tempfile::tempdir().unwrap();
        let result = run_precheck(
            "head -c 32768 /dev/zero",
            dir.path(),
            Duration::from_secs(5),
        );
        assert_eq!(result, PrecheckResult::Passed);
    }

    #[test]
    fn quiet_reply_detection_matches_empty_and_sentinels() {
        assert!(is_quiet_reply(""));
        assert!(is_quiet_reply("   \n\t "));
        assert!(is_quiet_reply("NO_ACTION"));
        assert!(is_quiet_reply("no_action\n"));
        assert!(is_quiet_reply("HEARTBEAT_OK"));
        assert!(!is_quiet_reply("Opened PR #42"));
    }

    #[test]
    fn builds_fresh_reuse_and_permission_commands_across_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let options = LaunchOptions {
            model: None,
            effort: Some("high".parse::<Effort>().unwrap()),
            permission_mode: Some(PermissionMode::FullAccess),
        };
        let (fresh_claude, _) = build_agent_command(
            Harness::ClaudeCode,
            dir.path(),
            "check",
            &options,
            &["--verbose".to_owned()],
            &[],
            SessionMode::Fresh,
            None,
            false,
        )
        .unwrap();
        let fresh_args: Vec<String> = fresh_claude
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(fresh_args.contains(&"--no-session-persistence".to_owned()));
        assert!(fresh_args.contains(&"--dangerously-skip-permissions".to_owned()));
        assert!(!fresh_args.contains(&"full-access".to_owned()));
        assert!(fresh_args.contains(&"--verbose".to_owned()));

        let (reuse_claude, _) = build_agent_command(
            Harness::ClaudeCode,
            dir.path(),
            "check",
            &LaunchOptions {
                model: None,
                effort: None,
                permission_mode: Some(PermissionMode::AutoAcceptEdits),
            },
            &[],
            &[],
            SessionMode::Reuse,
            Some("sess-123"),
            true,
        )
        .unwrap();
        let reuse_args: Vec<String> = reuse_claude
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(reuse_args.contains(&"--resume".to_owned()));
        assert!(reuse_args.contains(&"sess-123".to_owned()));
        assert!(reuse_args.contains(&"acceptEdits".to_owned()));

        let (agy, _) = build_agent_command(
            Harness::Antigravity,
            dir.path(),
            "check",
            &options,
            &[],
            &[],
            SessionMode::Fresh,
            None,
            false,
        )
        .unwrap();
        let agy_args: Vec<String> = agy
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(agy_args.contains(&"--effort".to_owned()));
        assert!(agy_args.contains(&"high".to_owned()));
        assert!(agy_args.contains(&"--dangerously-skip-permissions".to_owned()));

        let (codex, _) = build_agent_command(
            Harness::Codex,
            dir.path(),
            "check",
            &options,
            &[],
            &[],
            SessionMode::Fresh,
            None,
            false,
        )
        .unwrap();
        let codex_args: Vec<String> = codex
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            codex_args.first().map(String::as_str),
            Some("--dangerously-bypass-approvals-and-sandbox")
        );
        assert!(codex_args.contains(&"model_reasoning_effort=high".to_owned()));
    }

    #[test]
    fn injects_mcp_args_for_claude_and_codex_and_cleans_ephemeral_file_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_root = tempfile::tempdir().unwrap();
        let runtime_dir = runtime_root.path().join("run");
        let loaded = crate::mcp::parse(
            r#"
[mcp.servers.good]
command = "npx"
args = ["-y", "good-mcp"]

[mcp.servers.broken]
command = "npx"
env = { MISSING_VAR = "${MISSING_VAR}" }
"#,
        );
        let lookup = |_: &str| None;

        let prepared_claude = crate::mcp::prepare_from_registry(
            &loaded.registry,
            Harness::ClaudeCode,
            None,
            &runtime_dir,
            7,
            &lookup,
        )
        .unwrap();
        let artifact_path = prepared_claude
            .artifact
            .as_ref()
            .unwrap()
            .path()
            .to_path_buf();
        assert!(artifact_path.exists());
        let warnings =
            automation_mcp_warnings(Harness::ClaudeCode, "nightly", "run-7", &prepared_claude);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken"), "{warnings:?}");

        {
            let _guard = prepared_claude.artifact;
            let (claude_cmd, _) = build_agent_command(
                Harness::ClaudeCode,
                dir.path(),
                "check",
                &LaunchOptions::default(),
                &[],
                &prepared_claude.args,
                SessionMode::Fresh,
                None,
                false,
            )
            .unwrap();
            let args: Vec<String> = claude_cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let flag_pos = args.iter().position(|a| a == "--mcp-config").unwrap();
            assert_eq!(
                args.get(flag_pos + 1).map(String::as_str),
                artifact_path.to_str()
            );
            assert!(artifact_path.exists());
        }
        assert!(
            !artifact_path.exists(),
            "ephemeral claude-*.json must be deleted when guard drops"
        );

        let prepared_codex = crate::mcp::prepare_from_registry(
            &loaded.registry,
            Harness::Codex,
            None,
            &runtime_dir,
            8,
            &lookup,
        )
        .unwrap();
        assert!(prepared_codex.artifact.is_none());
        let (codex_cmd, _) = build_agent_command(
            Harness::Codex,
            dir.path(),
            "check",
            &LaunchOptions::default(),
            &[],
            &prepared_codex.args,
            SessionMode::Fresh,
            None,
            false,
        )
        .unwrap();
        let codex_args: Vec<String> = codex_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let config_pos = codex_args
            .iter()
            .position(|a| a.starts_with("mcp_servers.good="))
            .unwrap();
        let stdin_pos = codex_args
            .iter()
            .position(|a| a == headless::CODEX_TOLD_ON_STDIN)
            .unwrap();
        assert!(
            config_pos < stdin_pos,
            "codex MCP --config must precede stdin marker '-': {codex_args:?}"
        );
    }
}

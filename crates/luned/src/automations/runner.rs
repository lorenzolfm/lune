use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use lune_domain::agent::{Harness, LaunchOptions};

use crate::headless::{self, AgyAnswer};
use crate::mux;
use crate::program::{self, Ran};

use super::store::{
    ERROR_BYTES_MAX, RunStatus, SUMMARY_BYTES_MAX, SessionMode, StoredJob, StoredRun,
    time_to_millis, truncate_utf8,
};

pub const DEFAULT_PRECHECK_TIMEOUT_SECS: u32 = 30;
pub const PRECHECK_TIMEOUT_SECS_MAX: u32 = 300;
const PRECHECK_OUTPUT_MAX: u64 = 16 * 1024;
const AGENT_TIMEOUT: Duration = Duration::from_mins(10);

const _: () = assert!(DEFAULT_PRECHECK_TIMEOUT_SECS > 0);
const _: () = assert!(DEFAULT_PRECHECK_TIMEOUT_SECS <= PRECHECK_TIMEOUT_SECS_MAX);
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
    pub session_id: Option<String>,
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
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    mux::own::in_no_terminal(&mut cmd);
    match program::run_alone_up_to(&mut cmd, timeout, PRECHECK_OUTPUT_MAX) {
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
    trigger: &str,
    run_id: String,
    started_at: SystemTime,
) -> RunOutcome {
    let cwd = resolve_cwd(&job.project);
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
        if let PrecheckResult::Skipped { exit_code, reason } = run_precheck(precheck, &cwd, timeout)
        {
            let finished_at = SystemTime::now();
            return RunOutcome {
                run: StoredRun {
                    id: run_id,
                    job_id: job.id.clone(),
                    job_name: job.name.clone(),
                    trigger: trigger.to_owned(),
                    status: RunStatus::SkippedPrecheck,
                    started_at_millis: time_to_millis(started_at),
                    finished_at_millis: Some(time_to_millis(finished_at)),
                    summary: None,
                    error: Some(reason),
                    precheck_exit_code: exit_code,
                },
                session_id: job.session_id.clone(),
            };
        }
    }

    let harness = job.harness().unwrap_or(Harness::ClaudeCode);
    let session_id = match job.session_mode {
        SessionMode::Fresh => None,
        SessionMode::Reuse => Some(
            job.session_id
                .clone()
                .unwrap_or_else(|| make_session_id(&job.id, time_to_millis(started_at))),
        ),
    };
    let resuming = job.session_mode == SessionMode::Reuse && job.session_id.is_some();
    let launch_options = job.launch_options.to_domain();

    let (mut cmd, stdin) = match build_agent_command(
        harness,
        &cwd,
        &job.prompt,
        &launch_options,
        &job.extra_agent_args,
        job.session_mode,
        session_id.as_deref(),
        resuming,
    ) {
        Ok(built) => built,
        Err(error) => {
            let finished_at = SystemTime::now();
            return RunOutcome {
                run: StoredRun {
                    id: run_id,
                    job_id: job.id.clone(),
                    job_name: job.name.clone(),
                    trigger: trigger.to_owned(),
                    status: RunStatus::Failed,
                    started_at_millis: time_to_millis(started_at),
                    finished_at_millis: Some(time_to_millis(finished_at)),
                    summary: None,
                    error: Some(truncate_utf8(&error.to_string(), ERROR_BYTES_MAX)),
                    precheck_exit_code: None,
                },
                session_id,
            };
        }
    };

    let ran = program::run_reading(&mut cmd, AGENT_TIMEOUT, stdin);
    let finished_at = SystemTime::now();

    let (status, summary, error) = match ran {
        Ok(Ran::Ended { status, stdout, .. }) if status.success() => {
            match parse_agent_stdout(harness, &stdout) {
                Ok(reply) => {
                    if job.quiet && is_quiet_reply(&reply) {
                        (RunStatus::Quiet, None, None)
                    } else {
                        let trimmed = reply.trim();
                        let summary = if trimmed.is_empty() {
                            None
                        } else {
                            Some(truncate_utf8(trimmed, SUMMARY_BYTES_MAX))
                        };
                        (RunStatus::Succeeded, summary, None)
                    }
                }
                Err(why) => (
                    RunStatus::Failed,
                    None,
                    Some(truncate_utf8(&why, ERROR_BYTES_MAX)),
                ),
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
            (
                RunStatus::Failed,
                None,
                Some(truncate_utf8(&why, ERROR_BYTES_MAX)),
            )
        }
        Ok(Ran::Stuck) => (
            RunStatus::Failed,
            None,
            Some(format!(
                "agent timed out after {}s",
                AGENT_TIMEOUT.as_secs()
            )),
        ),
        Err(error) => (
            RunStatus::Failed,
            None,
            Some(truncate_utf8(
                &format!("agent failed to start: {error}"),
                ERROR_BYTES_MAX,
            )),
        ),
    };

    let next_session = if status == RunStatus::Succeeded || status == RunStatus::Quiet {
        session_id
    } else {
        job.session_id.clone()
    };

    RunOutcome {
        run: StoredRun {
            id: run_id,
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            trigger: trigger.to_owned(),
            status,
            started_at_millis: time_to_millis(started_at),
            finished_at_millis: Some(time_to_millis(finished_at)),
            summary,
            error,
            precheck_exit_code: None,
        },
        session_id: next_session,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "agent command builder takes per-job launch fields"
)]
pub fn build_agent_command(
    harness: Harness,
    cwd: &Path,
    prompt: &str,
    launch_options: &LaunchOptions,
    extra_agent_args: &[String],
    session_mode: SessionMode,
    session_id: Option<&str>,
    resuming: bool,
) -> io::Result<(Command, Stdio)> {
    let (mut cmd, stdin) = match harness {
        Harness::ClaudeCode => {
            let mut claude = Command::new(Harness::ClaudeCode.program());
            claude.arg("-p");
            if let Some(model) = launch_options.model.as_ref() {
                claude.args(["--model", model.as_str()]);
            }
            if let Some(effort) = launch_options.effort {
                claude.args(["--effort", effort.as_str()]);
            }
            if let Some(mode) = launch_options.permission_mode {
                claude.args(["--permission-mode", mode.as_str()]);
            }
            match (session_mode, session_id) {
                (SessionMode::Fresh, _) => {
                    claude.arg("--no-session-persistence");
                }
                (SessionMode::Reuse, Some(id)) if resuming => {
                    claude.args(["--resume", id]);
                }
                (SessionMode::Reuse, Some(id)) => {
                    claude.args(["--session-id", id]);
                }
                (SessionMode::Reuse, None) => {}
            }
            claude.args(extra_agent_args);
            (claude, program::saying(prompt)?)
        }
        Harness::Pi => {
            let mut pi = Command::new(Harness::Pi.program());
            pi.arg("-p");
            if let Some(model) = launch_options.model.as_ref() {
                pi.args(["--model", model.as_str()]);
            }
            if let Some(effort) = launch_options.effort {
                pi.args(["--thinking", effort.as_str()]);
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
            agy.args(extra_agent_args);
            let message = headless::agy_message(prompt);
            (agy, program::saying(&message)?)
        }
        Harness::Codex => {
            let mut codex = Command::new(Harness::Codex.program());
            codex.arg("exec");
            if session_mode == SessionMode::Fresh {
                codex.arg("--ephemeral");
            }
            codex.args(["--skip-git-repo-check", "--color", "never"]);
            if let Some(model) = launch_options.model.as_ref() {
                codex.args(["-m", model.as_str()]);
            }
            codex.args(extra_agent_args);
            codex.arg(headless::CODEX_TOLD_ON_STDIN);
            (codex, program::saying(prompt)?)
        }
    };
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    } else if let Ok(bare) = headless::bare_folder() {
        cmd.current_dir(bare);
    }
    mux::own::in_no_terminal(&mut cmd);
    Ok((cmd, stdin))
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

fn resolve_cwd(project: &str) -> PathBuf {
    let candidate = PathBuf::from(project);
    if candidate.is_dir() {
        return candidate;
    }
    headless::bare_folder().unwrap_or_else(|_| PathBuf::from("/"))
}

fn first_non_empty_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn make_session_id(job_id: &str, millis: u64) -> String {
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
    use super::*;
    use crate::automations::schedule::{Preset, Schedule};
    use crate::automations::store::{StoredHarness, StoredLaunchOptions};

    #[test]
    fn failing_precheck_skips_run_without_spawning_agent() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("agent-ran");
        let job = StoredJob {
            id: "auto-precheck".to_owned(),
            name: "guarded".to_owned(),
            project: dir.path().display().to_string(),
            prompt: format!("touch {}", marker.display()),
            schedule: Schedule::Preset {
                preset: Preset::Daily,
                at_time: Some("09:00".to_owned()),
            },
            timezone: "UTC".to_owned(),
            precheck: Some("echo nothing-to-do >&2; exit 3".to_owned()),
            precheck_timeout_secs: 5,
            session_mode: SessionMode::Fresh,
            missed_run_grace_minutes: 15,
            paused: false,
            quiet: false,
            harness: Some(StoredHarness::from(Harness::ClaudeCode)),
            launch_options: StoredLaunchOptions::default(),
            extra_agent_args: Vec::new(),
            created_at_millis: 1_700_000_000_000,
            updated_at_millis: 1_700_000_000_000,
            next_run_at_millis: None,
            last_run_at_millis: None,
            last_run_status: RunStatus::Unspecified,
            session_id: None,
        };

        let outcome = execute_job(&job, "manual", "run-1".to_owned(), SystemTime::UNIX_EPOCH);
        assert_eq!(outcome.run.status, RunStatus::SkippedPrecheck);
        assert_eq!(outcome.run.precheck_exit_code, Some(3));
        assert_eq!(outcome.run.error.as_deref(), Some("nothing-to-do"));
        assert!(!marker.exists());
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
    fn builds_fresh_and_reuse_commands_across_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let options = LaunchOptions::default();
        let (fresh_claude, _) = build_agent_command(
            Harness::ClaudeCode,
            dir.path(),
            "check",
            &options,
            &["--verbose".to_owned()],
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
        assert!(fresh_args.contains(&"--verbose".to_owned()));

        let (reuse_claude, _) = build_agent_command(
            Harness::ClaudeCode,
            dir.path(),
            "check",
            &options,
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
    }
}

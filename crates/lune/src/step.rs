use std::borrow::Cow;
use std::fmt;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clap::{ArgGroup, Args, ValueEnum};
use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{
    STEP_FAILURE_BYTES_MAX, STEP_IDLE_SECS_DEFAULT, STEP_IDLE_SECS_MAX, STEP_IDLE_SECS_MIN,
    STEP_PROMPT_BYTES_MAX, STEP_SAID_NOTHING, STEP_TIMEOUT_SECS_DEFAULT, STEP_TIMEOUT_SECS_MAX,
    STEP_TIMEOUT_SECS_MIN, SessionId, StepFailure, StepFiles, StepReport, StepSaid, StepStamp,
};
use lune_protocol::TERMINAL_END_GRACE;
use luned::AgentPid;
use luned::program::Alone;
use rustix::process::Signal;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::review_guard::ReviewGuard;

pub const TIMEOUT_SECS_DEFAULT: u64 = STEP_TIMEOUT_SECS_DEFAULT;

pub const TIMEOUT_SECS_MIN: u64 = 1;

pub const TIMEOUT_SECS_MAX: u64 = STEP_TIMEOUT_SECS_MAX;

pub const IDLE_SECS_DEFAULT: u64 = STEP_IDLE_SECS_DEFAULT;

pub const IDLE_SECS_MIN: u64 = 1;

pub const IDLE_SECS_MAX: u64 = TIMEOUT_SECS_MAX;

const LINE_BYTES_MAX: usize = 8 * 1024 * 1024;

const LINE_QUEUE_MAX: usize = 32;

const QUEUED_BYTES_MAX: usize = 256 * 1024 * 1024;

const TURN_BYTES_MAX: u64 = 1024 * 1024 * 1024;

const LINES_PER_TURN_MAX: usize = 4 * 1024 * 1024;

const AGY_TOOL_STEPS_MAX: usize = 65_536;

const CONTENT_BLOCKS_MAX: usize = 1024;

const EVENTS_PER_LINE_MAX: usize = CONTENT_BLOCKS_MAX + 1;

const AGY_EVENTS_PER_LINE_MAX: usize = 3;

const STDERR_BYTES_MAX: usize = 64 * 1024;

const STDERR_DRAIN_CHUNK_BYTES: usize = 4096;

const STDERR_DRAIN_CHUNKS_MAX: u64 = TURN_BYTES_MAX / STDERR_DRAIN_CHUNK_BYTES as u64;

const DETAIL_CHARS_MAX: usize = 120;

pub const OUTPUT_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const OUTPUT_CUT: &str = "\n─── lune keeps no more of this step's output ───\n";

const OSC_TITLE_BYTES_MAX: usize = 128;

const OSC_MESSAGE_BYTES_MAX: usize = 256;

const CHILD_WAIT_POLL_MS: u64 = 50;

const CHILD_WAIT_MAX_MS: u64 = 5_000;

const CHILD_WAIT_POLL: Duration = Duration::from_millis(CHILD_WAIT_POLL_MS);

const CHILD_WAIT_MAX: Duration = Duration::from_millis(CHILD_WAIT_MAX_MS);

const CHILD_WAIT_POLLS_MAX: u64 = CHILD_WAIT_MAX_MS.div_ceil(CHILD_WAIT_POLL_MS) + 1;

const SIGNAL_PERM_RETRIES_MAX: u32 = 10;

const SIGNAL_PERM_RETRY_WAIT_MS: u64 = 10;

const SIGNAL_PERM_RETRY_WAIT: Duration = Duration::from_millis(SIGNAL_PERM_RETRY_WAIT_MS);

const WAITID_INTR_RETRIES_MAX: u32 = 8;

const STOP_POLL_MS: u64 = 250;

const STOP_POLL: Duration = Duration::from_millis(STOP_POLL_MS);

const STOP_POLLS_PER_STEP_MAX: usize =
    (TIMEOUT_SECS_MAX * 1000).div_ceil(STOP_POLL_MS) as usize + 1;

const CHILDREN_LOOKS_PER_IDLE: u32 = 4;

const CHILDREN_LOOK_MAX: Duration = Duration::from_secs(10);

const CHILDREN_BUSY_SHARE_INVERSE: u32 = 100;

const SIGNALLED_WAIT_MS: u64 = 500;

const SIGNALLED_WAIT: Duration = Duration::from_millis(SIGNALLED_WAIT_MS);

const SIGNALLED_END_MS: u64 = STOP_POLL_MS
    + SIGNALLED_WAIT_MS
    + CHILD_WAIT_POLL_MS
    + 2 * SIGNAL_PERM_RETRIES_MAX as u64 * SIGNAL_PERM_RETRY_WAIT_MS;

const _: () = assert!(
    Duration::from_millis(SIGNALLED_END_MS * 2).as_millis() <= TERMINAL_END_GRACE.as_millis(),
    "a signalled step kills its agent's group in half the grace lune-mux gives the step"
);

const _: () = assert!(
    STOP_POLL_MS * CHILDREN_LOOKS_PER_IDLE as u64 <= IDLE_SECS_MIN * 1000,
    "an agent's busy commands are looked at more than once in its shortest idle limit"
);
const _: () = assert!(CHILDREN_LOOK_MAX.as_millis() >= STOP_POLL_MS as u128);
const _: () = assert!(CHILDREN_BUSY_SHARE_INVERSE > 1);
const _: () = assert!(TIMEOUT_SECS_MIN > 0);
const _: () = assert!(TIMEOUT_SECS_MIN <= TIMEOUT_SECS_DEFAULT);
const _: () = assert!(TIMEOUT_SECS_DEFAULT <= TIMEOUT_SECS_MAX);
const _: () = assert!(IDLE_SECS_MIN <= IDLE_SECS_DEFAULT);
const _: () = assert!(IDLE_SECS_DEFAULT <= IDLE_SECS_MAX);
const _: () = assert!(
    TIMEOUT_SECS_MIN <= STEP_TIMEOUT_SECS_MIN,
    "_step accepts every step_timeout_secs a flow policy accepts"
);
const _: () = assert!(
    IDLE_SECS_MIN <= STEP_IDLE_SECS_MIN,
    "_step accepts every step_idle_secs a flow policy accepts"
);
const _: () = assert!(
    STEP_IDLE_SECS_MAX <= IDLE_SECS_MAX,
    "_step accepts every step_idle_secs a flow policy accepts"
);
const _: () = assert!(LINE_BYTES_MAX > 0);
const _: () = assert!(LINE_QUEUE_MAX > 0);
const _: () = assert!(LINE_QUEUE_MAX * LINE_BYTES_MAX <= QUEUED_BYTES_MAX);
const _: () = assert!(LINE_BYTES_MAX as u64 <= TURN_BYTES_MAX);
const _: () = assert!(LINES_PER_TURN_MAX > 0);
const _: () = assert!(AGY_TOOL_STEPS_MAX > 0);
const _: () = assert!(AGY_TOOL_STEPS_MAX <= LINES_PER_TURN_MAX);
const _: () = assert!(CONTENT_BLOCKS_MAX > 0);
const _: () = assert!(EVENTS_PER_LINE_MAX > CONTENT_BLOCKS_MAX);
const _: () = assert!(AGY_EVENTS_PER_LINE_MAX > 0);
const _: () = assert!(AGY_EVENTS_PER_LINE_MAX <= EVENTS_PER_LINE_MAX);
const _: () = assert!(STEP_PROMPT_BYTES_MAX > 0);
const _: () = assert!(STDERR_BYTES_MAX > 0);
const _: () = assert!(STDERR_DRAIN_CHUNK_BYTES > 0);
const _: () = assert!(STDERR_DRAIN_CHUNKS_MAX > 0);
const _: () = assert!(TURN_BYTES_MAX.is_multiple_of(STDERR_DRAIN_CHUNK_BYTES as u64));
const _: () = assert!(DETAIL_CHARS_MAX > 0);
const _: () = assert!(OUTPUT_BYTES_MAX > OUTPUT_CUT.len());
const _: () = assert!(OSC_TITLE_BYTES_MAX > 0);
const _: () = assert!(OSC_MESSAGE_BYTES_MAX > 0);
const _: () = assert!(CHILD_WAIT_POLL_MS > 0);
const _: () = assert!(CHILD_WAIT_POLLS_MAX > 0);
const _: () = assert!(SIGNAL_PERM_RETRIES_MAX > 0);
const _: () = assert!(SIGNAL_PERM_RETRY_WAIT_MS > 0);
const _: () = assert!(WAITID_INTR_RETRIES_MAX > 0);
const _: () = assert!(STOP_POLL_MS > 0);
const _: () = assert!(STOP_POLLS_PER_STEP_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StepHarness {
    Claude,
    Pi,
    Agy,
    Codex,
}

impl StepHarness {
    #[must_use]
    pub const fn flow(self) -> FlowHarness {
        match self {
            StepHarness::Claude => FlowHarness::ClaudeCode,
            StepHarness::Pi => FlowHarness::Pi,
            StepHarness::Agy => FlowHarness::Antigravity,
            StepHarness::Codex => FlowHarness::Codex,
        }
    }

    #[must_use]
    pub const fn into_harness(self) -> Harness {
        self.flow().harness()
    }
}

#[derive(Debug)]
pub enum StepTarget {
    Standard(StepHarness),
    ReviewOnly(ReviewGuard),
}

impl StepTarget {
    #[must_use]
    pub const fn harness(&self) -> StepHarness {
        match self {
            Self::Standard(harness) => *harness,
            Self::ReviewOnly(guard) => guard.harness(),
        }
    }

    #[must_use]
    pub const fn as_ref(&self) -> StepTargetRef<'_> {
        match self {
            Self::Standard(harness) => StepTargetRef::Standard(*harness),
            Self::ReviewOnly(guard) => StepTargetRef::ReviewOnly(guard),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum StepTargetRef<'a> {
    Standard(StepHarness),
    ReviewOnly(&'a ReviewGuard),
}

impl<'a> StepTargetRef<'a> {
    #[must_use]
    pub const fn harness(self) -> StepHarness {
        match self {
            Self::Standard(harness) => harness,
            Self::ReviewOnly(guard) => guard.harness(),
        }
    }

    #[must_use]
    pub const fn review_guard(self) -> Option<&'a ReviewGuard> {
        match self {
            Self::Standard(_) => None,
            Self::ReviewOnly(guard) => Some(guard),
        }
    }
}

#[derive(Args, Clone, Debug)]
#[command(group(
    ArgGroup::new("prompt_source")
        .required(true)
        .args(["prompt", "prompt_file", "run_dir"])
))]
pub(crate) struct StepArgs {
    #[arg(long, value_enum)]
    harness: StepHarness,
    #[arg(long)]
    stage: String,
    #[arg(
        long,
        value_name = "DIR",
        requires = "stamp",
        conflicts_with_all = [
            "prompt",
            "prompt_file",
            "session_out",
            "failure_out",
            "report_file",
            "stop_file",
            "output_file",
            "text_out",
        ]
    )]
    run_dir: Option<PathBuf>,
    #[arg(long, value_name = "STAMP", requires = "run_dir")]
    stamp: Option<String>,
    #[arg(long, requires = "run_dir")]
    capture_text: bool,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long, value_name = "PATH")]
    prompt_file: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    pi_session: Option<PathBuf>,
    #[arg(
        long = "resume",
        value_name = "SESSION_ID",
        conflicts_with = "pi_session"
    )]
    resume_session: Option<String>,
    #[arg(long, value_name = "PATH")]
    session_out: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    failure_out: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    report_file: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    stop_file: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    output_file: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    text_out: Option<PathBuf>,
    #[arg(long)]
    review_only: bool,
    #[arg(
        long,
        default_value_t = TIMEOUT_SECS_DEFAULT,
        value_parser = clap::value_parser!(u64).range(TIMEOUT_SECS_MIN..=TIMEOUT_SECS_MAX)
    )]
    timeout_secs: u64,
    #[arg(
        long,
        default_value_t = IDLE_SECS_DEFAULT,
        value_parser = clap::value_parser!(u64).range(IDLE_SECS_MIN..=IDLE_SECS_MAX)
    )]
    idle_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Succeeded(Option<String>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    SessionId(String),
    TextDelta(String),
    TextBlock(String),
    ToolUse {
        name: String,
        detail: Option<String>,
    },
    ToolResult {
        name: Option<String>,
        is_error: bool,
    },
    TurnFinished(Verdict),
    Retried,
}

pub use lune_domain::flows::StepPromptText as Prompt;

enum LineItem {
    Line(String),
    StderrTrustPrompt(luned::choices::TrustPrompt),
    Eof,
    Error(io::Error),
}

struct Stopping {
    file: Option<PathBuf>,
    signalled: Arc<AtomicBool>,
}

impl Stopping {
    fn signalled(&self) -> bool {
        self.signalled.load(Ordering::SeqCst)
    }

    fn requested(&self) -> Option<Unfinished> {
        if self.signalled() {
            return Some(Unfinished::Said(
                "the step was interrupted by a signal".to_owned(),
            ));
        }
        let file = self.file.as_ref()?;
        if !file.exists() {
            return None;
        }
        if let Err(error) = fs::remove_file(file)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Some(Unfinished::StoppedByFlow(format!(
                "the flow stopped the step, and {} stays: {error}",
                file.display()
            )));
        }
        Some(Unfinished::StoppedByFlow(
            "the flow stopped the step".to_owned(),
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Unfinished {
    StoppedByFlow(String),
    TimedOut(NonZeroU64),
    Idle {
        harness: Harness,
        limit_secs: NonZeroU64,
    },
    Auth(String),
    TrustPrompt(String),
    Said(String),
    Reported(StepSaid),
    UnreadableReport(String),
}

impl Unfinished {
    fn failure(&self) -> Option<StepFailure> {
        match self {
            Unfinished::StoppedByFlow(_) => None,
            Unfinished::TimedOut(limit_secs) => Some(StepFailure::TimedOut {
                limit_secs: *limit_secs,
            }),
            Unfinished::Idle { limit_secs, .. } => Some(StepFailure::Idle {
                limit_secs: *limit_secs,
            }),
            Unfinished::Auth(why) => Some(StepFailure::auth(why)),
            Unfinished::TrustPrompt(why) => Some(StepFailure::trust_prompt(why)),
            Unfinished::Said(why) | Unfinished::UnreadableReport(why) => {
                Some(StepFailure::said(why))
            }
            Unfinished::Reported(why) => Some(StepFailure::Reported(why.clone())),
        }
    }
}

impl fmt::Display for Unfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unfinished::Auth(why)
            | Unfinished::TrustPrompt(why)
            | Unfinished::Said(why)
            | Unfinished::UnreadableReport(why)
                if why.trim().is_empty() =>
            {
                f.write_str(STEP_SAID_NOTHING)
            }
            Unfinished::StoppedByFlow(why)
            | Unfinished::Auth(why)
            | Unfinished::TrustPrompt(why)
            | Unfinished::Said(why)
            | Unfinished::UnreadableReport(why) => f.write_str(why),
            Unfinished::Reported(why) => f.write_str(why.as_str()),
            Unfinished::TimedOut(limit_secs) => StepFailure::TimedOut {
                limit_secs: *limit_secs,
            }
            .fmt(f),
            Unfinished::Idle {
                harness,
                limit_secs,
            } => write!(
                f,
                "{} was idle: it printed nothing, and its commands used no CPU, for {}s",
                harness.program(),
                limit_secs.get()
            ),
        }
    }
}

#[must_use]
pub(crate) fn run(args: &StepArgs) -> ExitCode {
    let files = match ResolvedStepFiles::from_args(args) {
        Ok(files) => files,
        Err(why) => {
            eprintln!("lune _step: {why}");
            leave_failure(args.failure_out.as_deref(), &StepFailure::said(why));
            return ExitCode::FAILURE;
        }
    };
    let (stopping, step) = match started(args, &files) {
        Ok(started) => started,
        Err(why) => {
            eprintln!("lune _step: {why}");
            leave_failure(files.failure_out.as_deref(), &StepFailure::said(why));
            return ExitCode::FAILURE;
        }
    };
    let mut renderer = Renderer::new(io::stdout().lock());
    if let Some(path) = &files.output_file {
        renderer.keep_in(path);
    }
    if let Some(path) = &files.text_out {
        renderer.keep_text_in(path);
    }
    let result = execute(&step, &stopping, &mut renderer);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(mut unfinished) => {
            match unfinished {
                Unfinished::StoppedByFlow(_)
                | Unfinished::Reported(_)
                | Unfinished::UnreadableReport(_) => {}
                _ => match read_reported(step.report_file) {
                    Ok(Some(reported)) => unfinished = Unfinished::Reported(reported),
                    Ok(None) => {}
                    Err(why) => eprintln!("lune _step: {why}"),
                },
            }
            let failure = unfinished.failure();
            if let Some(failure) = &failure {
                leave_failure(files.failure_out.as_deref(), failure);
            }
            let label = if matches!(unfinished, Unfinished::Reported(_)) {
                "reported"
            } else {
                "error"
            };
            renderer.note(&format!("\n{label}: {unfinished}"));
            let status =
                failure.map_or_else(|| unfinished.to_string(), |failure| failure.to_string());
            renderer.raw(&osc_7501_error(
                args.harness.into_harness(),
                step.stage,
                &status,
            ));
            ExitCode::FAILURE
        }
    }
}

enum ResolvedPrompt {
    Inline(String),
    File(PathBuf),
}

struct ResolvedStepFiles {
    prompt: ResolvedPrompt,
    session_out: Option<PathBuf>,
    failure_out: Option<PathBuf>,
    report_file: Option<PathBuf>,
    stop_file: Option<PathBuf>,
    output_file: Option<PathBuf>,
    text_out: Option<PathBuf>,
}

impl ResolvedStepFiles {
    fn from_args(args: &StepArgs) -> Result<ResolvedStepFiles, String> {
        if let Some(run_dir) = &args.run_dir {
            if run_dir.as_os_str().is_empty() {
                return Err("--run-dir must not be empty".to_owned());
            }
            if args.prompt.is_some()
                || args.prompt_file.is_some()
                || args.session_out.is_some()
                || args.failure_out.is_some()
                || args.report_file.is_some()
                || args.stop_file.is_some()
                || args.output_file.is_some()
                || args.text_out.is_some()
            {
                return Err(
                    "--run-dir cannot be combined with explicit prompt or file flags".to_owned(),
                );
            }
            let raw_stamp = args
                .stamp
                .as_deref()
                .ok_or_else(|| "--run-dir requires --stamp".to_owned())?;
            let stamp = StepStamp::parse(raw_stamp).map_err(|why| format!("--stamp: {why}"))?;
            let files = StepFiles::in_run_dir(run_dir, &stamp, args.capture_text);
            return Ok(ResolvedStepFiles {
                prompt: ResolvedPrompt::File(files.prompt),
                session_out: Some(files.session_out),
                failure_out: Some(files.failure_out),
                report_file: Some(files.report_file),
                stop_file: Some(files.stop),
                output_file: Some(files.output),
                text_out: files.text_out,
            });
        }
        if args.stamp.is_some() {
            return Err("--stamp requires --run-dir".to_owned());
        }
        if args.capture_text {
            return Err("--capture-text requires --run-dir".to_owned());
        }
        let prompt = match PromptSource::parse(args.prompt.as_deref(), args.prompt_file.as_deref())?
        {
            PromptSource::Inline(text) => ResolvedPrompt::Inline(text.to_owned()),
            PromptSource::File(path) => ResolvedPrompt::File(path.to_path_buf()),
        };
        Ok(ResolvedStepFiles {
            prompt,
            session_out: args.session_out.clone(),
            failure_out: args.failure_out.clone(),
            report_file: args.report_file.clone(),
            stop_file: args.stop_file.clone(),
            output_file: args.output_file.clone(),
            text_out: args.text_out.clone(),
        })
    }

    fn prompt_source(&self) -> PromptSource<'_> {
        match &self.prompt {
            ResolvedPrompt::Inline(text) => PromptSource::Inline(text),
            ResolvedPrompt::File(path) => PromptSource::File(path),
        }
    }
}

fn parse_secs_bounded(flag: &str, raw: u64, min: u64, max: u64) -> Result<NonZeroU64, String> {
    if !(min..=max).contains(&raw) {
        return Err(format!("{flag} {raw} must be in {min}..={max}"));
    }
    NonZeroU64::new(raw).ok_or_else(|| format!("{flag} must be above zero"))
}

fn started<'a>(
    args: &'a StepArgs,
    files: &'a ResolvedStepFiles,
) -> Result<(Stopping, StepPlan<'a>), String> {
    let stage = args.stage.trim();
    if stage.is_empty() {
        return Err("stage name must not be empty".to_owned());
    }
    let timeout_secs = parse_secs_bounded(
        "timeout_secs",
        args.timeout_secs,
        TIMEOUT_SECS_MIN,
        TIMEOUT_SECS_MAX,
    )?;
    let idle_secs = parse_secs_bounded("idle_secs", args.idle_secs, IDLE_SECS_MIN, IDLE_SECS_MAX)?;
    let prompt = read_prompt(files.prompt_source())?;
    let pi_session = parse_pi_session(args.harness, args.pi_session.as_deref())?;
    let resume_session = args
        .resume_session
        .as_deref()
        .map(|raw| SessionId::parse(raw).map_err(|why| format!("--resume: {why}")))
        .transpose()?;
    let session = parse_step_session(
        args.harness,
        pi_session,
        resume_session,
        files.session_out.as_deref(),
    )?;
    if let (Some(output_path), Some(text_path)) = (&files.output_file, &files.text_out) {
        let same_raw = output_path == text_path;
        let same_canon = match (fs::canonicalize(output_path), fs::canonicalize(text_path)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if same_raw || same_canon {
            return Err("--output-file and --text-out must not target the same file".to_owned());
        }
    }
    let signalled = Arc::new(AtomicBool::new(false));
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&signalled))
            .map_err(|error| format!("signal {signal} could not be handled: {error}"))?;
    }
    let stopping = Stopping {
        file: files.stop_file.clone(),
        signalled,
    };
    let target = if args.review_only {
        let worktree = std::env::current_dir()
            .map_err(|error| format!("review-only step could not read cwd: {error}"))?;
        StepTarget::ReviewOnly(ReviewGuard::prepare(args.harness, &worktree)?)
    } else {
        StepTarget::Standard(args.harness)
    };
    let step = StepPlan {
        target,
        stage,
        prompt,
        session,
        report_file: files.report_file.as_deref(),
        timeout_secs,
        deadline: Instant::now() + Duration::from_secs(timeout_secs.get()),
        idle_secs,
    };
    assert!(!step.stage.is_empty(), "stage label is non-empty");
    Ok((stopping, step))
}

fn leave_failure(path: Option<&Path>, failure: &StepFailure) {
    let Some(path) = path else {
        return;
    };
    if let Err(why) = write_atomically(path, &failure.encoded()) {
        eprintln!("lune _step: luned will not hear why the step failed: {why}");
    }
}

fn parse_pi_session(
    harness: StepHarness,
    path: Option<&Path>,
) -> Result<Option<SessionId>, String> {
    match (harness, path) {
        (StepHarness::Pi, Some(path)) => {
            let raw = path
                .to_str()
                .ok_or_else(|| format!("--pi-session {} is not UTF-8", path.display()))?;
            SessionId::parse(raw)
                .map(Some)
                .map_err(|why| format!("--pi-session: {why}"))
        }
        (_, Some(_)) => Err("--pi-session is only valid with --harness pi".to_owned()),
        (_, None) => Ok(None),
    }
}

#[derive(Clone, Copy)]
enum PromptSource<'a> {
    Inline(&'a str),
    File(&'a Path),
}

impl<'a> PromptSource<'a> {
    fn parse(inline: Option<&'a str>, file: Option<&'a Path>) -> Result<PromptSource<'a>, String> {
        match (inline, file) {
            (Some(text), None) => Ok(PromptSource::Inline(text)),
            (None, Some(path)) => Ok(PromptSource::File(path)),
            (None, None) => Err("prompt must not be empty".to_owned()),
            (Some(_), Some(_)) => {
                Err("--prompt and --prompt-file cannot be used together".to_owned())
            }
        }
    }
}

fn read_prompt(source: PromptSource<'_>) -> Result<Prompt, String> {
    match source {
        PromptSource::Inline(text) => {
            Prompt::parse(text.to_owned()).map_err(|why| format!("--prompt: {why}"))
        }
        PromptSource::File(path) => {
            let raw = read_file_bounded(path, STEP_PROMPT_BYTES_MAX)?;
            Prompt::parse(raw).map_err(|why| format!("{}: {why}", path.display()))
        }
    }
}

fn read_file_bounded(path: &Path, bytes_max: usize) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    read_opened_bounded(file, path, bytes_max)
}

fn read_optional_bounded(path: &Path, bytes_max: usize) -> Result<Option<String>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    read_opened_bounded(file, path, bytes_max).map(Some)
}

fn read_opened_bounded(file: fs::File, path: &Path, bytes_max: usize) -> Result<String, String> {
    assert!(bytes_max > 0, "bounded file read requires a positive limit");
    assert!(
        bytes_max < usize::MAX,
        "bounded file read needs room for the overflow sentinel byte"
    );
    let cap = u64::try_from(bytes_max).expect("usize fits u64");
    let mut bytes = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > bytes_max {
        return Err(format!("{}: exceeds {bytes_max} bytes", path.display()));
    }
    let text = String::from_utf8(bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    assert!(text.len() <= bytes_max);
    Ok(text)
}

enum InitialSessionOut<'a> {
    None,
    Fixed(&'a Path),
    UpdateFromStream(&'a Path),
}

enum StepSession<'a> {
    Fresh {
        stream_out: Option<&'a Path>,
    },
    Initial {
        id: SessionId,
        out: InitialSessionOut<'a>,
    },
}

enum StreamSessionCapture<'a> {
    Done,
    Waiting(&'a Path),
}

impl<'a> StepSession<'a> {
    const fn resume_handle(&self) -> Option<&SessionId> {
        match self {
            StepSession::Fresh { .. } => None,
            StepSession::Initial { id, .. } => Some(id),
        }
    }

    const fn prewrite(&self) -> Option<(&'a Path, &SessionId)> {
        match self {
            StepSession::Fresh { .. }
            | StepSession::Initial {
                out: InitialSessionOut::None,
                ..
            } => None,
            StepSession::Initial {
                id,
                out: InitialSessionOut::Fixed(path) | InitialSessionOut::UpdateFromStream(path),
            } => Some((path, id)),
        }
    }

    const fn stream_capture(&self) -> StreamSessionCapture<'a> {
        match self {
            StepSession::Fresh {
                stream_out: Some(path),
            }
            | StepSession::Initial {
                out: InitialSessionOut::UpdateFromStream(path),
                ..
            } => StreamSessionCapture::Waiting(path),
            StepSession::Fresh { stream_out: None }
            | StepSession::Initial {
                out: InitialSessionOut::None | InitialSessionOut::Fixed(_),
                ..
            } => StreamSessionCapture::Done,
        }
    }
}

fn parse_step_session(
    harness: StepHarness,
    pi_session: Option<SessionId>,
    resume_session: Option<SessionId>,
    session_out: Option<&Path>,
) -> Result<StepSession<'_>, String> {
    let initial = match (pi_session, resume_session) {
        (Some(_), Some(_)) => {
            return Err("--pi-session and --resume cannot be used together".to_owned());
        }
        (Some(session), None) | (None, Some(session)) => Some(session),
        (None, None) => None,
    };
    Ok(match initial {
        None => StepSession::Fresh {
            stream_out: session_out,
        },
        Some(id) => {
            let out = match (harness, session_out) {
                (_, None) => InitialSessionOut::None,
                (StepHarness::Pi, Some(path)) => InitialSessionOut::Fixed(path),
                (StepHarness::Claude | StepHarness::Agy | StepHarness::Codex, Some(path)) => {
                    InitialSessionOut::UpdateFromStream(path)
                }
            };
            StepSession::Initial { id, out }
        }
    })
}

fn read_reported(path: Option<&Path>) -> Result<Option<StepSaid>, String> {
    let Some(path) = path else {
        return Ok(None);
    };
    let Some(text) = read_optional_bounded(path, STEP_FAILURE_BYTES_MAX)
        .map_err(|why| format!("unreadable step report: {why}"))?
    else {
        return Ok(None);
    };
    StepReport::decode(&text)
        .map(|report| Some(report.into_said()))
        .map_err(|why| format!("unreadable step report {}: {why}", path.display()))
}

struct StepPlan<'a> {
    target: StepTarget,
    stage: &'a str,
    prompt: Prompt,
    session: StepSession<'a>,
    report_file: Option<&'a Path>,
    timeout_secs: NonZeroU64,
    deadline: Instant,
    idle_secs: NonZeroU64,
}

fn execute(
    step: &StepPlan<'_>,
    stopping: &Stopping,
    renderer: &mut Renderer<impl Write>,
) -> Result<(), Unfinished> {
    let step_harness = step.target.harness();
    let harness = step_harness.into_harness();
    assert!(!step.stage.is_empty(), "stage label is non-empty");
    if let Some((out_path, session)) = step.session.prewrite() {
        write_session_id(out_path, session).map_err(Unfinished::Said)?;
    }
    renderer.note(&format!("═══ {} ({}) ═══", step.stage, harness.program()));
    renderer.raw(&osc_7501_working(harness, step.stage));
    renderer.failure().map_err(Unfinished::Said)?;

    let summary = run_turn(step, stopping, renderer)?;
    if let StepTarget::ReviewOnly(guard) = &step.target {
        guard
            .verify_worktree_unchanged()
            .map_err(Unfinished::Said)?;
    }
    match read_reported(step.report_file) {
        Ok(Some(reported)) => return Err(Unfinished::Reported(reported)),
        Ok(None) => {}
        Err(why) => return Err(Unfinished::UnreadableReport(why)),
    }
    let summary = summary.unwrap_or_else(|| format!("{} completed", step.stage));
    renderer.raw(&osc_7501_done(harness, step.stage, &summary));
    renderer.failure().map_err(Unfinished::Said)
}

#[must_use]
pub fn build_command(
    target: StepTargetRef<'_>,
    prompt: &Prompt,
    resume_handle: Option<&SessionId>,
) -> Command {
    let harness = target.harness();
    let review_guard = target.review_guard();
    let mut command = Command::new(harness.into_harness().program());
    match harness {
        StepHarness::Claude => {
            command.args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--dangerously-skip-permissions",
            ]);
            if let Some(guard) = review_guard {
                guard.apply_harness_args(&mut command);
            }
            if let Some(id) = resume_handle {
                command.args(["--resume", id.as_str()]);
            }
            command.args(["--", prompt.as_str()]);
        }
        StepHarness::Agy => {
            command.args([
                "--output-format",
                "stream-json",
                "--dangerously-skip-permissions",
            ]);
            if let Some(guard) = review_guard {
                guard.apply_harness_args(&mut command);
            }
            if let Some(id) = resume_handle {
                command.args(["--resume", id.as_str()]);
            }
            command.arg(format!("-p={}", prompt.as_str()));
        }
        StepHarness::Pi => {
            command.args(["--mode", "json"]);
            if let Some(guard) = review_guard {
                guard.apply_harness_args(&mut command);
            }
            if let Some(session) = resume_handle {
                command.args(["--session", session.as_str()]);
            }
            command.args(["-p", "--", prompt.as_str()]);
        }
        StepHarness::Codex => {
            command.args(["exec", "--json", "--color", "never"]);
            if let Some(guard) = review_guard {
                guard.apply_harness_args(&mut command);
            } else {
                command.arg("--dangerously-bypass-approvals-and-sandbox");
            }
            if let Some(id) = resume_handle {
                command.args(["resume", id.as_str()]);
            }
            command.args(["--", prompt.as_str()]);
        }
    }
    if let Some(guard) = review_guard {
        guard.apply_env(&mut command);
    }
    luned::local_git(&mut command);
    command
        .env_remove("LUNE_MUX_TERMINAL")
        .env_remove("LUNE_MUX_TERMINAL_MADE")
        .env_remove("OSC7577_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

mod agy_tools {
    use std::collections::BTreeMap;

    use super::AGY_TOOL_STEPS_MAX;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Progress {
        Announced,
        Finished,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum FinishTransition {
        AnnouncedAndFinished,
        FinishedOnly,
        AlreadyFinished,
    }

    #[derive(Default)]
    pub(super) struct AgyToolSteps {
        steps: BTreeMap<u64, Progress>,
    }

    impl AgyToolSteps {
        pub(super) fn announce(&mut self, index: u64) -> Result<bool, String> {
            if self.steps.contains_key(&index) {
                return Ok(false);
            }
            if self.steps.len() >= AGY_TOOL_STEPS_MAX {
                return Err(format!("agy exceeded {AGY_TOOL_STEPS_MAX} tool steps"));
            }
            self.steps.insert(index, Progress::Announced);
            Ok(true)
        }

        pub(super) fn finish(&mut self, index: u64) -> Result<FinishTransition, String> {
            match self.steps.get_mut(&index) {
                Some(Progress::Finished) => Ok(FinishTransition::AlreadyFinished),
                Some(slot @ Progress::Announced) => {
                    *slot = Progress::Finished;
                    Ok(FinishTransition::FinishedOnly)
                }
                None => {
                    if self.steps.len() >= AGY_TOOL_STEPS_MAX {
                        return Err(format!("agy exceeded {AGY_TOOL_STEPS_MAX} tool steps"));
                    }
                    self.steps.insert(index, Progress::Finished);
                    Ok(FinishTransition::AnnouncedAndFinished)
                }
            }
        }

        #[cfg(test)]
        pub(super) fn is_empty(&self) -> bool {
            self.steps.is_empty()
        }

        #[cfg(test)]
        pub(super) fn saturated_announced() -> AgyToolSteps {
            AgyToolSteps {
                steps: (0..AGY_TOOL_STEPS_MAX as u64)
                    .map(|index| (index, Progress::Announced))
                    .collect(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgyToolState {
    InProgress,
    Done,
    Error,
    Unknown,
}

enum TurnParser {
    ClaudeCode,
    Antigravity(agy_tools::AgyToolSteps),
    Pi,
    Codex { saw_error: bool },
}

impl TurnParser {
    fn new(harness: StepHarness) -> TurnParser {
        match harness {
            StepHarness::Claude => TurnParser::ClaudeCode,
            StepHarness::Agy => TurnParser::Antigravity(agy_tools::AgyToolSteps::default()),
            StepHarness::Pi => TurnParser::Pi,
            StepHarness::Codex => TurnParser::Codex { saw_error: false },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedLine<'a> {
    Events(Vec<StreamEvent>),
    Ignored,
    MalformedJson,
    PlainText(&'a str),
}

struct Heard<'a> {
    session_capture: StreamSessionCapture<'a>,
    verdict: Option<Verdict>,
    unparsed_lines: u64,
    parser: TurnParser,
}

fn run_turn(
    step: &StepPlan<'_>,
    stopping: &Stopping,
    renderer: &mut Renderer<impl Write>,
) -> Result<Option<String>, Unfinished> {
    if let Some(stopped) = stopping.requested() {
        return Err(stopped);
    }
    let step_harness = step.target.harness();
    let harness = step_harness.into_harness();
    let mut command = build_command(
        step.target.as_ref(),
        &step.prompt,
        step.session.resume_handle(),
    );
    if step_harness == StepHarness::Agy {
        let extra_env = luned::agy_auth::resolve_for_step().map_err(Unfinished::Auth)?;
        for entry in extra_env {
            command.env(entry.name(), entry.value());
        }
    }
    #[cfg(target_os = "linux")]
    luned::program::ends_with_its_starter(&mut command);
    let mut agent = Alone::started(&mut command).map_err(|error| {
        Unfinished::Said(format!(
            "{} could not be started: {error}",
            harness.program()
        ))
    })?;
    let child = agent.child();
    let mut children = ChildrenCpu::started(
        AgentPid::new(child.id()).expect("a spawned agent has a pid above init"),
        step.idle_secs,
    );
    let stdout = child.stdout.take().expect("spawned child has piped stdout");
    let stderr = child.stderr.take().expect("spawned child has piped stderr");

    let (line_tx, line_rx) = mpsc::sync_channel::<LineItem>(LINE_QUEUE_MAX);
    let stderr_line_tx = line_tx.clone();
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout.take(TURN_BYTES_MAX));
        for _ in 0..LINES_PER_TURN_MAX {
            let item = match read_line_bounded(&mut reader, LINE_BYTES_MAX) {
                Ok(Some(line)) => LineItem::Line(line),
                Ok(None) if reader.get_ref().limit() == 0 => LineItem::Error(io::Error::other(
                    format!("output exceeded {TURN_BYTES_MAX} bytes"),
                )),
                Ok(None) => LineItem::Eof,
                Err(error) => LineItem::Error(error),
            };
            let last = !matches!(item, LineItem::Line(_));
            if line_tx.send(item).is_err() || last {
                return;
            }
        }
        let exceeded = io::Error::other(format!("output exceeded {LINES_PER_TURN_MAX} lines"));
        let _receiver_left = line_tx.send(LineItem::Error(exceeded));
    });

    let (stderr_tx, stderr_rx) = mpsc::sync_channel::<io::Result<String>>(1);
    thread::spawn(move || {
        let drained = drain_stderr(stderr, Some(&stderr_line_tx));
        let _receiver_left = stderr_tx.send(drained);
    });

    let mut heard = Heard {
        session_capture: step.session.stream_capture(),
        verdict: None,
        unparsed_lines: 0,
        parser: TurnParser::new(step_harness),
    };
    let mut ended = false;
    let mut exited_at: Option<Instant> = None;
    let mut failure: Option<Unfinished> = None;
    let mut last_heard = Instant::now();
    let idle_max = Duration::from_secs(step.idle_secs.get());
    for _ in 0..LINES_PER_TURN_MAX + STOP_POLLS_PER_STEP_MAX {
        if let Some(stopped) = stopping.requested() {
            failure = Some(stopped);
            break;
        }
        let now = Instant::now();
        let Some(deadline_remaining) = step.deadline.checked_duration_since(now) else {
            failure = Some(Unfinished::TimedOut(step.timeout_secs));
            break;
        };
        if children.busy_since_last_look(now) {
            last_heard = now;
        }
        let Some(idle_remaining) = (last_heard + idle_max).checked_duration_since(now) else {
            failure = Some(Unfinished::Idle {
                harness,
                limit_secs: step.idle_secs,
            });
            break;
        };
        match line_rx.recv_timeout(deadline_remaining.min(idle_remaining).min(STOP_POLL)) {
            Ok(LineItem::Line(line)) => {
                last_heard = Instant::now();
                failure = heard_line(step, &line, &mut heard, renderer).err();
                if failure.is_some() {
                    break;
                }
            }
            Ok(LineItem::StderrTrustPrompt(prompt)) => {
                failure = Some(Unfinished::TrustPrompt(prompt.describe(harness.program())));
                break;
            }
            Ok(LineItem::Eof) | Err(RecvTimeoutError::Disconnected) => {
                ended = true;
                break;
            }
            Ok(LineItem::Error(error)) => {
                failure = Some(Unfinished::Said(format!(
                    "{} stream error: {error}",
                    harness.program()
                )));
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if exited_at.is_none() {
                    match poll_ended(&agent) {
                        Ok(true) => exited_at = Some(Instant::now()),
                        Ok(false) => {}
                        Err(error) => {
                            failure = Some(Unfinished::Said(error));
                            break;
                        }
                    }
                }
                if exited_at.is_some_and(|at| at.elapsed() >= CHILD_WAIT_MAX) {
                    signal_group(&agent, Signal::KILL).map_err(Unfinished::Said)?;
                }
            }
        }
    }
    if failure.is_none() && !ended {
        failure = Some(Unfinished::Said(format!(
            "{} streamed past the turn's bound",
            harness.program()
        )));
    }
    if let Some(why) = failure {
        drop(line_rx);
        renderer.finish();
        end_group(&mut agent, stopping).map_err(Unfinished::Said)?;
        return Err(why);
    }

    renderer.finish();
    stdout_thread
        .join()
        .map_err(|_| Unfinished::Said(format!("{} stdout reader panicked", harness.program())))?;
    let status = wait_child(&mut agent, step.deadline, stopping).map_err(Unfinished::Said)?;
    let stderr_text = match stderr_rx.recv_timeout(CHILD_WAIT_MAX) {
        Ok(Ok(text)) => text,
        Ok(Err(error)) => {
            return Err(Unfinished::Said(format!(
                "{} stderr read error: {error}",
                harness.program()
            )));
        }
        Err(_) => String::new(),
    };
    renderer.failure().map_err(Unfinished::Said)?;
    let summary = interpret_turn(
        harness,
        status,
        heard.verdict,
        &stderr_text,
        heard.unparsed_lines,
    )
    .map_err(|why| {
        if step_harness == StepHarness::Agy && luned::agy_auth::is_auth_error(&why) {
            Unfinished::Auth(why)
        } else if let Some(prompt) = luned::choices::detect_trust_prompt_text(&why) {
            Unfinished::TrustPrompt(prompt.describe(harness.program()))
        } else {
            Unfinished::Said(why)
        }
    })?;
    Ok(summary)
}

struct ChildrenCpu {
    agent: AgentPid,
    every: Duration,
    spent: Duration,
    looked_at: Instant,
}

impl ChildrenCpu {
    fn started(agent: AgentPid, idle_secs: NonZeroU64) -> ChildrenCpu {
        let every = (Duration::from_secs(idle_secs.get()) / CHILDREN_LOOKS_PER_IDLE)
            .clamp(STOP_POLL, CHILDREN_LOOK_MAX);
        assert!(every <= Duration::from_secs(idle_secs.get()));
        ChildrenCpu {
            agent,
            every,
            spent: luned::cpu_spent_below(agent),
            looked_at: Instant::now(),
        }
    }

    fn busy_since_last_look(&mut self, now: Instant) -> bool {
        let window = now.saturating_duration_since(self.looked_at);
        if window < self.every {
            return false;
        }
        let spent = luned::cpu_spent_below(self.agent);
        let used = spent.saturating_sub(self.spent);
        self.spent = spent;
        self.looked_at = now;
        used.saturating_mul(CHILDREN_BUSY_SHARE_INVERSE) >= window
    }
}

fn heard_line(
    step: &StepPlan<'_>,
    line: &str,
    heard: &mut Heard<'_>,
    renderer: &mut Renderer<impl Write>,
) -> Result<(), Unfinished> {
    match heard.parser.parse_line(line).map_err(Unfinished::Said)? {
        ParsedLine::Ignored => {}
        ParsedLine::MalformedJson => heard.unparsed_lines += 1,
        ParsedLine::PlainText(text) => {
            renderer.block(text);
            if let Some(prompt) = luned::choices::detect_trust_prompt_text(text) {
                return Err(Unfinished::TrustPrompt(
                    prompt.describe(step.target.harness().into_harness().program()),
                ));
            }
        }
        ParsedLine::Events(events) => {
            assert!(events.len() <= EVENTS_PER_LINE_MAX);
            for event in events {
                match event {
                    StreamEvent::SessionId(raw) => {
                        if let StreamSessionCapture::Waiting(path) = heard.session_capture {
                            let id = SessionId::parse(&raw).map_err(|why| {
                                Unfinished::Said(format!(
                                    "{} reported an unusable session id: {why}",
                                    step.target.harness().into_harness().program()
                                ))
                            })?;
                            write_session_id(path, &id).map_err(Unfinished::Said)?;
                            heard.session_capture = StreamSessionCapture::Done;
                        }
                    }
                    StreamEvent::TextDelta(delta) => renderer.delta(&delta),
                    StreamEvent::TextBlock(text) => renderer.block(&text),
                    StreamEvent::ToolUse { name, detail } => {
                        renderer.tool(&name, detail.as_deref());
                    }
                    StreamEvent::ToolResult { name, is_error } => {
                        if is_error {
                            let label = name.as_deref().unwrap_or("tool");
                            renderer.note(&format!("✗ {label} failed"));
                        }
                    }
                    StreamEvent::TurnFinished(verdict) => {
                        heard.verdict = match (heard.verdict.take(), verdict) {
                            (Some(Verdict::Failed(why)), Verdict::Succeeded(_)) => {
                                Some(Verdict::Failed(why))
                            }
                            (_, verdict) => Some(verdict),
                        };
                    }
                    StreamEvent::Retried => {
                        if matches!(heard.verdict, Some(Verdict::Failed(_))) {
                            heard.verdict = None;
                        }
                    }
                }
            }
        }
    }
    renderer.failure().map_err(Unfinished::Said)
}

fn drain_stderr(
    mut stderr: impl io::Read,
    notify: Option<&mpsc::SyncSender<LineItem>>,
) -> io::Result<String> {
    let mut captured = Vec::new();
    let mut scratch = [0u8; STDERR_DRAIN_CHUNK_BYTES];
    let mut ended = false;
    let mut notified = false;
    let mut pending_prompt: Option<luned::choices::TrustPrompt> = None;
    for _ in 0..STDERR_DRAIN_CHUNKS_MAX {
        let read = stderr.read(&mut scratch)?;
        if read == 0 {
            ended = true;
            break;
        }
        let room = STDERR_BYTES_MAX.saturating_sub(captured.len());
        let added = read.min(room);
        captured.extend_from_slice(&scratch[..added]);
        if let Some(tx) = notify
            && !notified
        {
            if pending_prompt.is_none() && added > 0 {
                let text = String::from_utf8_lossy(&captured);
                pending_prompt = luned::choices::detect_trust_prompt_text(&text);
            }
            if let Some(prompt) = pending_prompt {
                match tx.try_send(LineItem::StderrTrustPrompt(prompt)) {
                    Ok(()) | Err(mpsc::TrySendError::Disconnected(_)) => {
                        notified = true;
                        pending_prompt = None;
                    }
                    Err(mpsc::TrySendError::Full(_)) => {}
                }
            }
        }
    }
    if let (Some(tx), Some(prompt)) = (notify, pending_prompt)
        && !notified
    {
        let _closed_or_full = tx.try_send(LineItem::StderrTrustPrompt(prompt));
    }
    assert!(captured.len() <= STDERR_BYTES_MAX);
    if !ended {
        return Err(io::Error::other(format!(
            "stderr exceeded {TURN_BYTES_MAX} bytes"
        )));
    }
    Ok(String::from_utf8_lossy(&captured).trim().to_owned())
}

fn interpret_turn(
    harness: Harness,
    status: ExitStatus,
    verdict: Option<Verdict>,
    stderr_text: &str,
    unparsed_lines: u64,
) -> Result<Option<String>, String> {
    let program = harness.program();
    let exited = || {
        if stderr_text.trim().is_empty() {
            format!("{program} exited with {status}")
        } else {
            stderr_text.to_owned()
        }
    };
    match (status.success(), verdict) {
        (true, Some(Verdict::Succeeded(summary))) => Ok(summary),
        (true, None) if harness == Harness::Pi => Ok(None),
        (true, None) => Err(format!(
            "{program} ended without a result record ({unparsed_lines} lines did not parse)"
        )),
        (_, Some(Verdict::Failed(why))) => Err(why),
        (false, Some(Verdict::Succeeded(_)) | None) => Err(exited()),
    }
}

fn poll_ended(agent: &Alone) -> Result<bool, String> {
    for _ in 0..WAITID_INTR_RETRIES_MAX {
        match agent.ended() {
            Ok(ended) => return Ok(ended),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("failed to poll child status: {error}")),
        }
    }
    Ok(false)
}

fn wait_child(
    agent: &mut Alone,
    deadline: Instant,
    stopping: &Stopping,
) -> Result<ExitStatus, String> {
    let wait_until = deadline.min(Instant::now() + CHILD_WAIT_MAX);
    for _ in 0..CHILD_WAIT_POLLS_MAX {
        if poll_ended(agent)? {
            signal_group(agent, Signal::KILL)?;
            return agent
                .child()
                .wait()
                .map_err(|error| format!("failed to wait on child: {error}"));
        }
        if stopping.signalled() || Instant::now() >= wait_until {
            break;
        }
        thread::sleep(CHILD_WAIT_POLL);
    }
    end_group(agent, stopping)
}

fn signal_group(agent: &Alone, signal: Signal) -> Result<(), String> {
    for attempt in 0..SIGNAL_PERM_RETRIES_MAX {
        match agent.signal(signal) {
            Ok(()) => return Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && attempt + 1 < SIGNAL_PERM_RETRIES_MAX =>
            {
                thread::sleep(SIGNAL_PERM_RETRY_WAIT);
            }
            Err(error) => {
                return Err(format!(
                    "the agent's process group could not be signalled: {error}"
                ));
            }
        }
    }
    unreachable!("bounded retry loop returns on the final attempt")
}

fn end_group(agent: &mut Alone, stopping: &Stopping) -> Result<ExitStatus, String> {
    signal_group(agent, Signal::TERM)?;
    let termed = Instant::now();
    for _ in 0..CHILD_WAIT_POLLS_MAX {
        if poll_ended(agent)? {
            break;
        }
        if stopping.signalled() && termed.elapsed() >= SIGNALLED_WAIT {
            break;
        }
        thread::sleep(CHILD_WAIT_POLL);
    }
    signal_group(agent, Signal::KILL)?;
    agent
        .child()
        .wait()
        .map_err(|error| format!("failed to wait on child: {error}"))
}

fn write_session_id(path: &Path, id: &SessionId) -> Result<(), String> {
    write_atomically(path, &format!("{}\n", id.as_str()))
}

fn write_atomically(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let staged = path.with_extension(format!("tmp.{}", std::process::id()));
    let written = fs::write(&staged, contents).and_then(|()| fs::rename(&staged, path));
    if written.is_err()
        && let Err(error) = fs::remove_file(&staged)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(format!("{}: {error}", staged.display()));
    }
    written.map_err(|error| format!("{}: {error}", path.display()))
}

fn read_line_bounded(
    reader: &mut impl io::BufRead,
    bytes_max: usize,
) -> io::Result<Option<String>> {
    assert!(bytes_max > 0, "line bound holds at least one byte");
    let limit = u64::try_from(bytes_max).expect("usize fits u64") + 1;
    let mut raw = Vec::new();
    let read = reader.by_ref().take(limit).read_until(b'\n', &mut raw)?;
    if read == 0 {
        return Ok(None);
    }
    if raw.len() > bytes_max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("stream line exceeded {bytes_max} bytes"),
        ));
    }
    if raw.ends_with(b"\n") {
        raw.pop();
        if raw.ends_with(b"\r") {
            raw.pop();
        }
    }
    String::from_utf8(raw)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn printable(text: &str) -> Cow<'_, str> {
    let unprintable = |c: char| c.is_control() && c != '\n' && c != '\t';
    if !text.chars().any(unprintable) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|c| if unprintable(c) { '\u{FFFD}' } else { c })
            .collect(),
    )
}

struct KeptOutput {
    file: fs::File,
    path: PathBuf,
    room_bytes: usize,
}

enum Room {
    Left,
    Full,
}

impl KeptOutput {
    fn create(path: &Path) -> io::Result<KeptOutput> {
        Ok(KeptOutput {
            file: fs::File::create(path)?,
            path: path.to_path_buf(),
            room_bytes: OUTPUT_BYTES_MAX - OUTPUT_CUT.len(),
        })
    }

    fn keep(&mut self, text: &str) -> io::Result<Room> {
        assert!(self.room_bytes <= OUTPUT_BYTES_MAX - OUTPUT_CUT.len());
        assert!(
            !text.contains('\x1b'),
            "the kept output holds no escapes, as the terminal's text does not"
        );
        if text.len() <= self.room_bytes {
            self.file.write_all(text.as_bytes())?;
            self.room_bytes -= text.len();
            return Ok(Room::Left);
        }
        let fits = truncate_utf8(text, self.room_bytes);
        self.file.write_all(fits.as_bytes())?;
        self.file.write_all(OUTPUT_CUT.as_bytes())?;
        self.room_bytes = 0;
        Ok(Room::Full)
    }
}

struct KeptText {
    output: KeptOutput,
    mid_line: bool,
}

struct Renderer<W: Write> {
    out: W,
    kept: Option<KeptOutput>,
    kept_text: Option<KeptText>,
    mid_line: bool,
    streamed_delta: bool,
    failed: Option<io::Error>,
}

impl<W: Write> Renderer<W> {
    fn new(out: W) -> Renderer<W> {
        Renderer {
            out,
            kept: None,
            kept_text: None,
            mid_line: false,
            streamed_delta: false,
            failed: None,
        }
    }

    fn keep_in(&mut self, path: &Path) {
        assert!(self.kept.is_none(), "a step keeps its output in one file");
        match KeptOutput::create(path) {
            Ok(kept) => self.kept = Some(kept),
            Err(error) => self.note(&format!(
                "lune _step: the output is not kept in {}: {error}",
                path.display()
            )),
        }
    }

    fn keep_text_in(&mut self, path: &Path) {
        assert!(
            self.kept_text.is_none(),
            "a step keeps its text output in one file"
        );
        if let Some(kept) = &self.kept {
            assert_ne!(
                kept.path, path,
                "output_file and text_out must not target the same file"
            );
        }
        match KeptOutput::create(path) {
            Ok(output) => {
                self.kept_text = Some(KeptText {
                    output,
                    mid_line: false,
                });
            }
            Err(error) => self.note(&format!(
                "lune _step: the text output is not kept in {}: {error}",
                path.display()
            )),
        }
    }

    fn discard_kept_text(&mut self, why: &str) {
        let Some(kept) = self.kept_text.take() else {
            return;
        };
        let path = kept.output.path;
        let remove_note = match fs::remove_file(&path) {
            Ok(()) => String::new(),
            Err(remove_error) if remove_error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(remove_error) => format!(" (cleanup failed: {remove_error})"),
        };
        let start = if self.mid_line { "\n" } else { "" };
        self.show(&format!(
            "{start}lune _step: {} {why}{remove_note}\n",
            path.display()
        ));
    }

    fn keep_text(&mut self, text: &str) {
        if self.kept_text.is_none() {
            return;
        }
        let shown = printable(text);
        assert!(
            !shown.contains('\x1b'),
            "kept text holds no terminal escapes"
        );
        let outcome = self
            .kept_text
            .as_mut()
            .expect("kept_text checked present")
            .output
            .keep(&shown);
        match outcome {
            Ok(Room::Left) => {
                if let Some(last) = shown.chars().next_back()
                    && let Some(kept) = self.kept_text.as_mut()
                {
                    kept.mid_line = last != '\n';
                }
            }
            Ok(Room::Full) => {
                self.discard_kept_text("reached the output limit; discarding truncated text");
            }
            Err(error) => {
                self.discard_kept_text(&format!("keeps no more text output: {error}"));
            }
        }
    }

    fn end_kept_text_line(&mut self) {
        if self.kept_text.as_ref().is_some_and(|kept| kept.mid_line) {
            self.keep_text("\n");
        }
        assert!(self.kept_text.as_ref().is_none_or(|kept| !kept.mid_line));
    }

    fn keep(&mut self, shown: &str) -> Option<String> {
        let kept = self.kept.as_mut()?;
        match kept.keep(shown) {
            Ok(Room::Left) => None,
            Ok(Room::Full) => {
                self.kept = None;
                None
            }
            Err(error) => {
                let lost = format!(
                    "lune _step: {} keeps no more of the output: {error}",
                    kept.path.display()
                );
                self.kept = None;
                Some(lost)
            }
        }
    }

    fn failure(&mut self) -> Result<(), String> {
        match self.failed.take() {
            Some(error) => Err(format!("the step's terminal could not be written: {error}")),
            None => Ok(()),
        }
    }

    fn written(&mut self, written: io::Result<()>) {
        if let Err(error) = written
            && self.failed.is_none()
        {
            self.failed = Some(error);
        }
    }

    fn raw(&mut self, sequence: &str) {
        let written = self
            .out
            .write_all(sequence.as_bytes())
            .and_then(|()| self.out.flush());
        self.written(written);
    }

    fn text(&mut self, text: &str) {
        let shown = printable(text);
        assert!(
            !shown.contains('\x1b'),
            "agent text reaches the terminal without escapes"
        );
        self.show(&shown);
        if let Some(lost) = self.keep(&shown) {
            assert!(self.kept.is_none(), "a lost file is let go");
            let start = if self.mid_line { "\n" } else { "" };
            self.show(&format!("{start}{lost}\n"));
            assert!(!self.mid_line);
        }
    }

    fn show(&mut self, shown: &str) {
        let written = self
            .out
            .write_all(shown.as_bytes())
            .and_then(|()| self.out.flush());
        self.written(written);
        if let Some(last) = shown.chars().next_back() {
            self.mid_line = last != '\n';
        }
    }

    fn end_line(&mut self) {
        if self.mid_line {
            self.text("\n");
        }
        assert!(!self.mid_line);
    }

    fn delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.text(delta);
        self.keep_text(delta);
        self.streamed_delta = true;
    }

    fn block(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.streamed_delta {
            self.streamed_delta = false;
            self.end_line();
            self.end_kept_text_line();
            return;
        }
        self.end_line();
        self.end_kept_text_line();
        let line = format!("{text}\n");
        self.text(&line);
        self.keep_text(&line);
    }

    fn tool(&mut self, name: &str, detail: Option<&str>) {
        self.streamed_delta = false;
        self.end_line();
        self.end_kept_text_line();
        match detail {
            Some(detail) if !detail.is_empty() => self.text(&format!("▸ {name}: {detail}\n")),
            _ => self.text(&format!("▸ {name}\n")),
        }
    }

    fn note(&mut self, note: &str) {
        self.streamed_delta = false;
        self.end_line();
        self.end_kept_text_line();
        self.text(&format!("{note}\n"));
    }

    fn finish(&mut self) {
        self.end_line();
        self.end_kept_text_line();
    }
}

fn finished(ok: bool, summary: Option<String>, fallback: &str) -> StreamEvent {
    if ok {
        return StreamEvent::TurnFinished(Verdict::Succeeded(summary));
    }
    StreamEvent::TurnFinished(Verdict::Failed(
        summary.unwrap_or_else(|| fallback.to_owned()),
    ))
}

#[must_use]
pub fn parse_line(harness: StepHarness, line: &str) -> Vec<StreamEvent> {
    let mut parser = TurnParser::new(harness);
    match parser
        .parse_line(line)
        .expect("a single line never exceeds AGY_TOOL_STEPS_MAX")
    {
        ParsedLine::Events(events) => events,
        ParsedLine::Ignored | ParsedLine::MalformedJson | ParsedLine::PlainText(_) => Vec::new(),
    }
}

impl TurnParser {
    fn parse_line<'a>(&mut self, line: &'a str) -> Result<ParsedLine<'a>, String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(ParsedLine::Ignored);
        }
        if !trimmed.starts_with('{') {
            return Ok(ParsedLine::PlainText(trimmed));
        }
        let events = match self {
            TurnParser::ClaudeCode => {
                let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
                    return Ok(ParsedLine::MalformedJson);
                };
                parse_claude(&record)
            }
            TurnParser::Antigravity(tool_steps) => {
                let Ok(record) = serde_json::from_str::<AgyEnvelope>(trimmed) else {
                    return Ok(ParsedLine::MalformedJson);
                };
                parse_agy(&record, tool_steps)?
            }
            TurnParser::Pi => {
                let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
                    return Ok(ParsedLine::MalformedJson);
                };
                parse_pi(&record)
            }
            TurnParser::Codex { saw_error } => {
                let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
                    return Ok(ParsedLine::MalformedJson);
                };
                parse_codex(&record, saw_error)
            }
        };
        assert!(events.len() <= EVENTS_PER_LINE_MAX);
        if events.is_empty() {
            Ok(ParsedLine::Ignored)
        } else {
            Ok(ParsedLine::Events(events))
        }
    }
}

fn parse_codex(record: &Value, saw_error: &mut bool) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    match record["type"].as_str() {
        Some("thread.started") => {
            if let Some(id) = nonempty_str(&record["thread_id"]) {
                events.push(StreamEvent::SessionId(id.to_owned()));
            }
        }
        Some("turn.started") => {
            if *saw_error {
                *saw_error = false;
                events.push(StreamEvent::Retried);
            }
        }
        Some("item.started") => {
            if *saw_error {
                *saw_error = false;
                events.push(StreamEvent::Retried);
            }
            let item = &record["item"];
            match item["type"].as_str() {
                Some("command_execution") => {
                    let detail = nonempty_str(&item["command"])
                        .map(|cmd| single_line_preview(cmd, DETAIL_CHARS_MAX));
                    events.push(StreamEvent::ToolUse {
                        name: "bash".to_owned(),
                        detail,
                    });
                }
                Some("file_change") => {
                    let detail = item["changes"]
                        .as_array()
                        .and_then(|changes| changes.first())
                        .and_then(|change| nonempty_str(&change["path"]))
                        .map(|path| single_line_preview(path, DETAIL_CHARS_MAX));
                    events.push(StreamEvent::ToolUse {
                        name: "edit".to_owned(),
                        detail,
                    });
                }
                Some("mcp_tool_call") => {
                    let name = nonempty_str(&item["tool"]).unwrap_or("mcp").to_owned();
                    events.push(StreamEvent::ToolUse { name, detail: None });
                }
                Some("web_search") => {
                    let detail = nonempty_str(&item["query"])
                        .map(|query| single_line_preview(query, DETAIL_CHARS_MAX));
                    events.push(StreamEvent::ToolUse {
                        name: "web_search".to_owned(),
                        detail,
                    });
                }
                _ => {}
            }
        }
        Some("item.completed") => {
            let item = &record["item"];
            match item["type"].as_str() {
                Some("agent_message") => {
                    if let Some(text) = nonempty_str(&item["text"]) {
                        if *saw_error {
                            *saw_error = false;
                            events.push(StreamEvent::Retried);
                        }
                        events.push(StreamEvent::TextBlock(text.to_owned()));
                    }
                }
                Some("command_execution") => {
                    let failed = item["exit_code"].as_i64().is_some_and(|code| code != 0)
                        || item["status"].as_str() == Some("failed");
                    if failed {
                        events.push(StreamEvent::ToolResult {
                            name: Some("bash".to_owned()),
                            is_error: true,
                        });
                    }
                }
                Some("file_change") if item["status"].as_str() == Some("failed") => {
                    events.push(StreamEvent::ToolResult {
                        name: Some("edit".to_owned()),
                        is_error: true,
                    });
                }
                Some("mcp_tool_call") if item["status"].as_str() == Some("failed") => {
                    let name = nonempty_str(&item["tool"]).unwrap_or("mcp").to_owned();
                    events.push(StreamEvent::ToolResult {
                        name: Some(name),
                        is_error: true,
                    });
                }
                _ => {}
            }
        }
        Some("turn.completed") => {
            if *saw_error {
                *saw_error = false;
                events.push(StreamEvent::Retried);
            }
            events.push(StreamEvent::TurnFinished(Verdict::Succeeded(None)));
        }
        Some("turn.failed") => {
            *saw_error = false;
            let why = nonempty_str(&record["error"]["message"])
                .or_else(|| nonempty_str(&record["message"]))
                .map(str::to_owned);
            events.push(finished(false, why, "codex reported a turn failure"));
        }
        Some("error") => {
            *saw_error = true;
            let why = nonempty_str(&record["message"])
                .or_else(|| nonempty_str(&record["error"]["message"]))
                .map(str::to_owned);
            events.push(finished(false, why, "codex reported an error"));
        }
        _ => {}
    }
    events
}

fn parse_claude(record: &Value) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    if let Some(id) = nonempty_str(&record["session_id"]) {
        events.push(StreamEvent::SessionId(id.to_owned()));
    }
    match record["type"].as_str() {
        Some("assistant") if record["parent_tool_use_id"].is_null() => {
            let blocks = record["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .take(CONTENT_BLOCKS_MAX);
            for block in blocks {
                push_content_block(&mut events, block);
            }
        }
        Some("stream_event") => {
            if record["event"]["type"].as_str() == Some("content_block_delta")
                && record["event"]["delta"]["type"].as_str() == Some("text_delta")
                && let Some(text) = record["event"]["delta"]["text"].as_str()
                && !text.is_empty()
            {
                events.push(StreamEvent::TextDelta(text.to_owned()));
            }
        }
        Some("result") => {
            let subtype = record["subtype"].as_str();
            let is_error = record["is_error"].as_bool() == Some(true)
                || subtype.is_some_and(|s| s != "success");
            let summary = nonempty_str(&record["result"])
                .or_else(|| nonempty_str(&record["error"]))
                .or(subtype)
                .map(str::to_owned);
            events.push(finished(!is_error, summary, "claude reported an error"));
        }
        _ => {}
    }
    events
}

fn ok_or_none<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Deserialize)]
struct AgyEnvelope {
    #[serde(default, deserialize_with = "ok_or_none")]
    event: Option<AgyEventKind>,
    #[serde(default, deserialize_with = "ok_or_none")]
    conversation_id: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    step_update: Option<AgyStepUpdate>,
    #[serde(default, deserialize_with = "ok_or_none")]
    result: Option<AgyResultRecord>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum AgyEventKind {
    Init,
    StepUpdate,
    Result,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
struct AgyStepUpdate {
    #[serde(default, deserialize_with = "ok_or_none")]
    conversation_id: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    step_index: Option<u64>,
    #[serde(default, deserialize_with = "ok_or_none")]
    state: Option<AgyWireToolState>,
    #[serde(default, deserialize_with = "ok_or_none")]
    step_type: Option<AgyStepType>,
    #[serde(default, deserialize_with = "ok_or_none")]
    text_delta: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    tool_name: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    tool_info: Option<AgyToolInfo>,
    #[serde(default, deserialize_with = "ok_or_none")]
    subagent_info: Option<AgySubagentInfo>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum AgyStepType {
    AgentResponse,
    Tool,
    UserInput,
    Thinking,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum AgyWireToolState {
    Pending,
    Active,
    Done,
    Error,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
struct AgyToolInfo {
    #[serde(default, deserialize_with = "ok_or_none")]
    name: Option<String>,
    #[serde(default)]
    parameters: Option<Value>,
    #[serde(default)]
    error: Option<AgyWireError>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct AgySubagentInfo {
    #[serde(default, deserialize_with = "ok_or_none")]
    subagents: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
struct AgyResultRecord {
    #[serde(default, deserialize_with = "ok_or_none")]
    conversation_id: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    status: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    finished_reason: Option<String>,
    #[serde(default, deserialize_with = "ok_or_none")]
    response: Option<String>,
    #[serde(default)]
    error: Option<AgyWireError>,
    #[serde(default, deserialize_with = "ok_or_none")]
    denied_actions: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AgyWireError {
    Text(String),
    Object(Map<String, Value>),
    Other(Value),
}

impl AgyWireError {
    fn summary(&self) -> Option<&str> {
        match self {
            AgyWireError::Text(text) => nonempty_trimmed(text),
            AgyWireError::Object(fields) => fields
                .get("message")
                .and_then(nonempty_str)
                .or_else(|| fields.get("type").and_then(nonempty_str))
                .or_else(|| (!fields.is_empty()).then_some("agy reported an error")),
            AgyWireError::Other(value) => match value {
                Value::Null | Value::Bool(false) => None,
                _ => Some("agy reported an error"),
            },
        }
    }
}

fn parse_agy(
    record: &AgyEnvelope,
    tool_steps: &mut agy_tools::AgyToolSteps,
) -> Result<Vec<StreamEvent>, String> {
    let mut events = Vec::new();
    let conversation_id = record
        .conversation_id
        .as_deref()
        .and_then(nonempty_trimmed)
        .or_else(|| {
            record
                .step_update
                .as_ref()
                .and_then(|update| update.conversation_id.as_deref())
                .and_then(nonempty_trimmed)
        })
        .or_else(|| {
            record
                .result
                .as_ref()
                .and_then(|result| result.conversation_id.as_deref())
                .and_then(nonempty_trimmed)
        });
    if let Some(id) = conversation_id {
        events.push(StreamEvent::SessionId(id.to_owned()));
    }
    match record.event {
        Some(AgyEventKind::StepUpdate) => {
            if let Some(update) = &record.step_update {
                match update.step_type {
                    Some(AgyStepType::AgentResponse) => {
                        if let Some(delta) = update.text_delta.as_deref().filter(|s| !s.is_empty())
                        {
                            events.push(StreamEvent::TextDelta(delta.to_owned()));
                        }
                    }
                    Some(AgyStepType::Tool) => parse_agy_tool(update, tool_steps, &mut events)?,
                    Some(AgyStepType::UserInput | AgyStepType::Thinking | AgyStepType::Unknown)
                    | None => {}
                }
            }
        }
        Some(AgyEventKind::Result) => {
            events.push(StreamEvent::TurnFinished(parse_agy_result(
                record.result.as_ref(),
            )));
        }
        Some(AgyEventKind::Init | AgyEventKind::Unknown) | None => {}
    }
    assert!(events.len() <= AGY_EVENTS_PER_LINE_MAX);
    Ok(events)
}

fn agy_finished_reason_ok(reason: &str) -> bool {
    ["normal", "stop", "complete", "success"]
        .iter()
        .any(|ok| reason.eq_ignore_ascii_case(ok))
}

fn parse_agy_result(result: Option<&AgyResultRecord>) -> Verdict {
    let Some(result) = result else {
        return Verdict::Failed("agy reported an error".to_owned());
    };
    let error = result.error.as_ref().and_then(AgyWireError::summary);
    let status = result.status.as_deref().and_then(nonempty_trimmed);
    let status_ok = status == Some("SUCCESS");
    let finished_reason = result.finished_reason.as_deref().and_then(nonempty_trimmed);
    let finished_reason_ok = finished_reason.is_none_or(agy_finished_reason_ok);
    let response = result.response.as_deref().and_then(nonempty_trimmed);

    if error.is_none() && status_ok && finished_reason_ok {
        let has_denied_actions = result
            .denied_actions
            .as_deref()
            .is_some_and(|denied| !denied.is_empty());
        if response.is_none() && has_denied_actions {
            Verdict::Failed("agy stopped because a tool action was denied".to_owned())
        } else {
            Verdict::Succeeded(response.map(str::to_owned))
        }
    } else {
        let failed_reason = finished_reason.filter(|_| !finished_reason_ok);
        let summary = error
            .or(failed_reason)
            .or(response)
            .or(status)
            .unwrap_or("agy reported an error");
        Verdict::Failed(summary.to_owned())
    }
}

fn agy_tool_state(update: &AgyStepUpdate) -> AgyToolState {
    let has_error = update
        .tool_info
        .as_ref()
        .and_then(|info| info.error.as_ref())
        .and_then(AgyWireError::summary)
        .is_some();
    if has_error {
        return AgyToolState::Error;
    }
    match update.state {
        Some(AgyWireToolState::Error) => AgyToolState::Error,
        Some(AgyWireToolState::Done) => AgyToolState::Done,
        Some(AgyWireToolState::Pending | AgyWireToolState::Active) => AgyToolState::InProgress,
        Some(AgyWireToolState::Unknown) | None => AgyToolState::Unknown,
    }
}

fn agy_tool_use_event(update: &AgyStepUpdate, name: &str) -> StreamEvent {
    let detail = update
        .tool_info
        .as_ref()
        .and_then(|info| {
            info.parameters
                .as_ref()
                .and_then(extract_tool_detail)
                .or_else(|| extract_tool_detail_from_map(&info.fields))
        })
        .or_else(|| {
            update
                .subagent_info
                .as_ref()
                .and_then(parse_agy_subagent_detail)
        });
    StreamEvent::ToolUse {
        name: name.to_owned(),
        detail,
    }
}

fn parse_agy_tool(
    update: &AgyStepUpdate,
    tool_steps: &mut agy_tools::AgyToolSteps,
    events: &mut Vec<StreamEvent>,
) -> Result<(), String> {
    let state = agy_tool_state(update);
    let tool_name = update
        .tool_name
        .as_deref()
        .and_then(nonempty_trimmed)
        .or_else(|| {
            update
                .tool_info
                .as_ref()
                .and_then(|info| info.name.as_deref())
                .and_then(nonempty_trimmed)
        });

    match (state, update.step_index) {
        (AgyToolState::Unknown, _) => {}
        (AgyToolState::InProgress, Some(index)) => {
            if let Some(name) = tool_name
                && tool_steps.announce(index)?
            {
                events.push(agy_tool_use_event(update, name));
            }
        }
        (AgyToolState::InProgress, None) => {
            if let Some(name) = tool_name {
                events.push(agy_tool_use_event(update, name));
            }
        }
        (AgyToolState::Done | AgyToolState::Error, Some(index)) => {
            let is_error = state == AgyToolState::Error;
            match tool_steps.finish(index)? {
                agy_tools::FinishTransition::AnnouncedAndFinished => {
                    if let Some(name) = tool_name {
                        events.push(agy_tool_use_event(update, name));
                    }
                    events.push(StreamEvent::ToolResult {
                        name: tool_name.map(str::to_owned),
                        is_error,
                    });
                }
                agy_tools::FinishTransition::FinishedOnly => {
                    events.push(StreamEvent::ToolResult {
                        name: tool_name.map(str::to_owned),
                        is_error,
                    });
                }
                agy_tools::FinishTransition::AlreadyFinished => {}
            }
        }
        (AgyToolState::Done | AgyToolState::Error, None) => {
            events.push(StreamEvent::ToolResult {
                name: tool_name.map(str::to_owned),
                is_error: state == AgyToolState::Error,
            });
        }
    }
    Ok(())
}

fn parse_pi(record: &Value) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    match record["type"].as_str() {
        Some("session") => {
            if let Some(id) = nonempty_str(&record["id"]) {
                events.push(StreamEvent::SessionId(id.to_owned()));
            }
        }
        Some("message_update") => {
            let nested = &record["assistantMessageEvent"];
            match nested["type"].as_str() {
                Some("text_delta") => {
                    if let Some(delta) = nested["delta"].as_str()
                        && !delta.is_empty()
                    {
                        events.push(StreamEvent::TextDelta(delta.to_owned()));
                    }
                }
                Some("error") => {
                    let summary = nonempty_str(&nested["error"])
                        .or_else(|| nonempty_str(&nested["reason"]))
                        .map(str::to_owned);
                    events.push(finished(false, summary, "pi reported an error"));
                }
                _ => {}
            }
        }
        Some("message_end") => {
            let message = &record["message"];
            if message["role"].as_str() == Some("assistant") {
                if let Some(reason) = message["stopReason"].as_str()
                    && matches!(reason, "error" | "aborted")
                {
                    let summary = nonempty_str(&message["errorMessage"])
                        .or(Some(reason))
                        .map(str::to_owned);
                    events.push(finished(false, summary, "pi reported an error"));
                } else if let Some(blocks) = message["content"].as_array() {
                    for block in blocks.iter().take(CONTENT_BLOCKS_MAX) {
                        if block["type"].as_str() == Some("text")
                            && let Some(text) = nonempty_str(&block["text"])
                        {
                            events.push(StreamEvent::TextBlock(text.to_owned()));
                        }
                    }
                }
            }
        }
        Some("tool_execution_start") => {
            if let Some(name) = nonempty_str(&record["toolName"]) {
                let detail = extract_tool_detail(&record["args"]);
                events.push(StreamEvent::ToolUse {
                    name: name.to_owned(),
                    detail,
                });
            }
        }
        Some("tool_execution_end") => {
            let name = nonempty_str(&record["toolName"]).map(str::to_owned);
            let is_error = record["isError"].as_bool() == Some(true);
            events.push(StreamEvent::ToolResult { name, is_error });
        }
        Some("auto_retry_end") => match record["success"].as_bool() {
            Some(true) => events.push(StreamEvent::Retried),
            Some(false) => {
                let summary = nonempty_str(&record["finalError"]).map(str::to_owned);
                events.push(finished(false, summary, "pi gave up retrying"));
            }
            None => {}
        },
        Some("agent_settled") => {
            let aborted = record["aborted"].as_bool() == Some(true);
            events.push(finished(!aborted, None, "pi aborted the turn"));
        }
        _ => {}
    }
    events
}

fn push_content_block(events: &mut Vec<StreamEvent>, block: &Value) {
    match block["type"].as_str() {
        Some("text") => {
            if let Some(text) = nonempty_str(&block["text"]) {
                events.push(StreamEvent::TextBlock(text.to_owned()));
            }
        }
        Some("tool_use") => {
            if let Some(name) = nonempty_str(&block["name"]) {
                let detail = extract_tool_detail(&block["input"]);
                events.push(StreamEvent::ToolUse {
                    name: name.to_owned(),
                    detail,
                });
            }
        }
        _ => {}
    }
}

const TOOL_DETAIL_KEYS: [&str; 15] = [
    "command",
    "command_line",
    "CommandLine",
    "file_path",
    "FilePath",
    "path",
    "Path",
    "TargetFile",
    "AbsolutePath",
    "pattern",
    "Pattern",
    "query",
    "Query",
    "url",
    "Url",
];

fn extract_tool_detail(value: &Value) -> Option<String> {
    extract_tool_detail_from_map(value.as_object()?)
}

fn extract_tool_detail_from_map(map: &Map<String, Value>) -> Option<String> {
    let raw = TOOL_DETAIL_KEYS
        .iter()
        .find_map(|key| map.get(*key).and_then(nonempty_str))?;
    Some(single_line_preview(raw, DETAIL_CHARS_MAX))
}

fn parse_agy_subagent_detail(info: &AgySubagentInfo) -> Option<String> {
    let first = info.subagents.as_deref()?.first()?;
    let raw = nonempty_str(&first["role"]).or_else(|| nonempty_str(&first["type_name"]))?;
    Some(single_line_preview(raw, DETAIL_CHARS_MAX))
}

fn nonempty_trimmed(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn nonempty_str(value: &Value) -> Option<&str> {
    nonempty_trimmed(value.as_str()?)
}

fn single_line_preview(text: &str, chars_max: usize) -> String {
    assert!(chars_max > 0, "preview cap holds at least one char");
    let first_line = text.lines().next().unwrap_or(text).trim();
    let mut out = String::new();
    for (index, ch) in first_line.chars().enumerate() {
        if index >= chars_max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn truncate_utf8(text: &str, bytes_max: usize) -> &str {
    if text.len() <= bytes_max {
        return text;
    }
    let end = text.floor_char_boundary(bytes_max);
    assert!(end <= bytes_max);
    assert!(text.is_char_boundary(end));
    &text[..end]
}

#[must_use]
pub fn osc_7501_working(harness: Harness, stage: &str) -> String {
    let app = harness
        .osc_7501_app()
        .expect("every flow harness declares an OSC 7501 app");
    let title = STANDARD.encode(truncate_utf8(stage, OSC_TITLE_BYTES_MAX));
    format!("\x1b]7501;state=working:app={app}:title={title}\x07")
}

#[must_use]
pub fn osc_7501_done(harness: Harness, stage: &str, message: &str) -> String {
    let app = harness
        .osc_7501_app()
        .expect("every flow harness declares an OSC 7501 app");
    let title = STANDARD.encode(truncate_utf8(stage, OSC_TITLE_BYTES_MAX));
    let msg = STANDARD.encode(truncate_utf8(message, OSC_MESSAGE_BYTES_MAX));
    format!("\x1b]7501;state=done:app={app}:title={title}:msg={msg}\x07")
}

#[must_use]
pub fn osc_7501_error(harness: Harness, stage: &str, message: &str) -> String {
    let app = harness
        .osc_7501_app()
        .expect("every flow harness declares an OSC 7501 app");
    let title = STANDARD.encode(truncate_utf8(stage, OSC_TITLE_BYTES_MAX));
    let msg = STANDARD.encode(truncate_utf8(message, OSC_MESSAGE_BYTES_MAX));
    format!("\x1b]7501;state=error:app={app}:title={title}:msg={msg}\x07")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn prompt(raw: &str) -> Prompt {
        Prompt::parse(raw.to_owned()).unwrap()
    }

    fn session(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    #[test]
    fn the_word_luned_starts_a_step_with_names_the_harness_the_flow_runs_on() {
        for flow in FlowHarness::ALL {
            let word = flow.program();
            let told = StepHarness::from_str(word, false);
            assert_eq!(told.map(StepHarness::flow), Ok(flow), "--harness {word}");
        }
        assert!(StepHarness::from_str("unknown", false).is_err());
    }

    #[test]
    fn codex_step_builds_expected_command_and_parses_exec_json_stream() {
        let worktree = tempfile::tempdir().unwrap();
        let standard = build_command(
            StepTargetRef::Standard(StepHarness::Codex),
            &prompt("$tigerstyle PR #1"),
            None,
        );
        let args: Vec<&OsStr> = standard.get_args().collect();
        assert_eq!(standard.get_program(), OsStr::new("codex"));
        assert_eq!(
            args,
            [
                "exec",
                "--json",
                "--color",
                "never",
                "--dangerously-bypass-approvals-and-sandbox",
                "--",
                "$tigerstyle PR #1",
            ]
            .map(OsStr::new)
        );

        let guard = ReviewGuard::prepare(StepHarness::Codex, worktree.path()).unwrap();
        let review = build_command(
            StepTargetRef::ReviewOnly(&guard),
            &prompt("$thermo-nuclear-review"),
            Some(&session("019a0000-0000-7000-8000-000000000001")),
        );
        let review_args: Vec<&OsStr> = review.get_args().collect();
        assert_eq!(
            review_args,
            [
                "exec",
                "--json",
                "--color",
                "never",
                "--sandbox",
                "read-only",
                "resume",
                "019a0000-0000-7000-8000-000000000001",
                "--",
                "$thermo-nuclear-review",
            ]
            .map(OsStr::new)
        );

        assert_eq!(
            parse_line(
                StepHarness::Codex,
                r#"{"type":"thread.started","thread_id":"019a0000-0000-7000-8000-000000000001"}"#
            ),
            vec![StreamEvent::SessionId(
                "019a0000-0000-7000-8000-000000000001".to_owned()
            )]
        );
        assert_eq!(
            parse_line(
                StepHarness::Codex,
                r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"cargo test"}}"#
            ),
            vec![StreamEvent::ToolUse {
                name: "bash".to_owned(),
                detail: Some("cargo test".to_owned()),
            }]
        );
        assert_eq!(
            parse_line(
                StepHarness::Codex,
                r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"All clear."}}"#
            ),
            vec![StreamEvent::TextBlock("All clear.".to_owned())]
        );
        assert_eq!(
            parse_line(StepHarness::Codex, r#"{"type":"turn.completed"}"#),
            vec![StreamEvent::TurnFinished(Verdict::Succeeded(None))]
        );
        assert_eq!(
            parse_line(
                StepHarness::Codex,
                r#"{"type":"turn.failed","error":{"message":"rate limit"}}"#
            ),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "rate limit".to_owned()
            ))]
        );

        let mut parser = TurnParser::new(StepHarness::Codex);
        let err = parser
            .parse_line(r#"{"type":"error","message":"Reconnecting... 1/5"}"#)
            .unwrap();
        assert_eq!(
            err,
            ParsedLine::Events(vec![StreamEvent::TurnFinished(Verdict::Failed(
                "Reconnecting... 1/5".to_owned()
            ))])
        );
        let recovered = parser
            .parse_line(
                r#"{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"Done."}}"#,
            )
            .unwrap();
        assert_eq!(
            recovered,
            ParsedLine::Events(vec![
                StreamEvent::Retried,
                StreamEvent::TextBlock("Done.".to_owned()),
            ])
        );

        let mut parser = TurnParser::new(StepHarness::Codex);
        let err = parser
            .parse_line(r#"{"type":"error","message":"Reconnecting... 1/5"}"#)
            .unwrap();
        assert_eq!(
            err,
            ParsedLine::Events(vec![StreamEvent::TurnFinished(Verdict::Failed(
                "Reconnecting... 1/5".to_owned()
            ))])
        );
        let completed = parser.parse_line(r#"{"type":"turn.completed"}"#).unwrap();
        assert_eq!(
            completed,
            ParsedLine::Events(vec![
                StreamEvent::Retried,
                StreamEvent::TurnFinished(Verdict::Succeeded(None)),
            ])
        );
    }

    #[test]
    fn build_command_matches_each_harness_cli_contract() {
        let worktree = tempfile::tempdir().unwrap();
        let claude1 = build_command(
            StepTargetRef::Standard(StepHarness::Claude),
            &prompt("/tigerstyle PR #1"),
            None,
        );
        let args: Vec<&OsStr> = claude1.get_args().collect();
        assert_eq!(claude1.get_program(), OsStr::new("claude"));
        assert_eq!(
            args,
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--dangerously-skip-permissions",
                "--",
                "/tigerstyle PR #1"
            ]
            .map(OsStr::new)
        );

        let claude_guard = ReviewGuard::prepare(StepHarness::Claude, worktree.path()).unwrap();
        let claude_review = build_command(
            StepTargetRef::ReviewOnly(&claude_guard),
            &prompt("/thermo-nuclear-review"),
            None,
        );
        let review_args: Vec<&OsStr> = claude_review.get_args().collect();
        let expected_claude_rules =
            crate::review_guard::claude_disallowed_tools(worktree.path()).unwrap();
        assert!(
            review_args.windows(2).any(|w| {
                w == [
                    OsStr::new("--disallowedTools"),
                    OsStr::new(&expected_claude_rules),
                ]
            }),
            "{review_args:?}"
        );

        let claude2 = build_command(
            StepTargetRef::Standard(StepHarness::Claude),
            &prompt("act now"),
            Some(&session("sess-123")),
        );
        let args: Vec<&OsStr> = claude2.get_args().collect();
        assert_eq!(
            args,
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--dangerously-skip-permissions",
                "--resume",
                "sess-123",
                "--",
                "act now"
            ]
            .map(OsStr::new)
        );

        let agy1 = build_command(
            StepTargetRef::Standard(StepHarness::Agy),
            &prompt("/tigerstyle"),
            None,
        );
        let args: Vec<&OsStr> = agy1.get_args().collect();
        assert_eq!(agy1.get_program(), OsStr::new("agy"));
        assert!(!args.contains(&OsStr::new("--verbose")));
        assert_eq!(
            args,
            [
                "--output-format",
                "stream-json",
                "--dangerously-skip-permissions",
                "-p=/tigerstyle",
            ]
            .map(OsStr::new)
        );

        let agy_guard = ReviewGuard::prepare(StepHarness::Agy, worktree.path()).unwrap();
        let agy_review = build_command(
            StepTargetRef::ReviewOnly(&agy_guard),
            &prompt("/thermo-nuclear-review"),
            None,
        );
        let agy_review_args: Vec<&OsStr> = agy_review.get_args().collect();
        let expected_agy_settings =
            crate::review_guard::agy_review_settings(worktree.path()).unwrap();
        assert!(
            agy_review_args
                .windows(2)
                .any(|w| { w == [OsStr::new("--settings"), OsStr::new(&expected_agy_settings),] }),
            "{agy_review_args:?}"
        );

        let agy2 = build_command(
            StepTargetRef::Standard(StepHarness::Agy),
            &prompt("fix"),
            Some(&session("conv-9")),
        );
        let args: Vec<&OsStr> = agy2.get_args().collect();
        assert_eq!(
            args,
            [
                "--output-format",
                "stream-json",
                "--dangerously-skip-permissions",
                "--resume",
                "conv-9",
                "-p=fix",
            ]
            .map(OsStr::new)
        );

        let agy_dash = build_command(
            StepTargetRef::Standard(StepHarness::Agy),
            &prompt("--help"),
            None,
        );
        let args: Vec<&OsStr> = agy_dash.get_args().collect();
        assert_eq!(
            args,
            [
                "--output-format",
                "stream-json",
                "--dangerously-skip-permissions",
                "-p=--help",
            ]
            .map(OsStr::new)
        );

        let pi = build_command(
            StepTargetRef::Standard(StepHarness::Pi),
            &prompt("/skill:tigerstyle"),
            Some(&session("/tmp/pi-session.jsonl")),
        );
        let args: Vec<&OsStr> = pi.get_args().collect();
        assert_eq!(pi.get_program(), OsStr::new("pi"));
        assert_eq!(
            args,
            [
                "--mode",
                "json",
                "--session",
                "/tmp/pi-session.jsonl",
                "-p",
                "--",
                "/skill:tigerstyle"
            ]
            .map(OsStr::new)
        );

        let pi_guard = ReviewGuard::prepare(StepHarness::Pi, worktree.path()).unwrap();
        let pi_review = build_command(
            StepTargetRef::ReviewOnly(&pi_guard),
            &prompt("/skill:thermo-nuclear-review"),
            None,
        );
        let pi_review_args: Vec<&OsStr> = pi_review.get_args().collect();
        assert!(
            pi_review_args
                .windows(2)
                .any(|w| w == [OsStr::new("--exclude-tools"), OsStr::new("edit")]),
            "{pi_review_args:?}"
        );
        assert!(
            pi_review_args.windows(2).any(|w| {
                w[0] == OsStr::new("--extension")
                    && Path::new(w[1]).is_file()
                    && Path::new(w[1]).starts_with(pi_guard.shim_dir())
            }),
            "{pi_review_args:?}"
        );
    }

    #[test]
    fn parses_claude_stream_json_events() {
        let init = r#"{"type":"system","subtype":"init","session_id":"abc-123"}"#;
        assert_eq!(
            parse_line(StepHarness::Claude, init),
            vec![StreamEvent::SessionId("abc-123".to_owned())]
        );

        let assistant = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Auditing PR."},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#;
        assert_eq!(
            parse_line(StepHarness::Claude, assistant),
            vec![
                StreamEvent::TextBlock("Auditing PR.".to_owned()),
                StreamEvent::ToolUse {
                    name: "Bash".to_owned(),
                    detail: Some("cargo test".to_owned()),
                },
            ]
        );

        let result_ok =
            r#"{"type":"result","subtype":"success","is_error":false,"result":"All clean"}"#;
        assert_eq!(
            parse_line(StepHarness::Claude, result_ok),
            vec![StreamEvent::TurnFinished(Verdict::Succeeded(Some(
                "All clean".to_owned()
            )))]
        );

        let result_err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"boom"}"#;
        assert_eq!(
            parse_line(StepHarness::Claude, result_err),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "boom".to_owned()
            ))]
        );
    }

    #[test]
    fn parses_agy_stream_json_events() {
        let init = r#"{"event":"init","conversation_id":"conv-42","init":{"cwd":"/w","permission_mode":"always-proceed"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, init),
            vec![StreamEvent::SessionId("conv-42".to_owned())]
        );

        let user_input = r#"{"event":"step_update","step_update":{"conversation_id":"conv-42","step_index":0,"state":"DONE","step_type":"user_input"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, user_input),
            vec![StreamEvent::SessionId("conv-42".to_owned())]
        );

        let update_text = r#"{"event":"step_update","step_update":{"conversation_id":"conv-42","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Finding 1"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, update_text),
            vec![
                StreamEvent::SessionId("conv-42".to_owned()),
                StreamEvent::TextDelta("Finding 1".to_owned()),
            ]
        );

        let update_tool = r#"{"event":"step_update","step_update":{"conversation_id":"conv-42","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo clippy"}}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, update_tool),
            vec![
                StreamEvent::SessionId("conv-42".to_owned()),
                StreamEvent::ToolUse {
                    name: "run_command".to_owned(),
                    detail: Some("cargo clippy".to_owned()),
                },
            ]
        );

        let update_tool_error = r#"{"event":"step_update","step_update":{"step_index":3,"state":"ERROR","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/missing.rs"},"error":{"type":"TOOL_ERROR","message":"file does not exist"}}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, update_tool_error),
            vec![
                StreamEvent::ToolUse {
                    name: "read_file".to_owned(),
                    detail: Some("/w/missing.rs".to_owned()),
                },
                StreamEvent::ToolResult {
                    name: Some("read_file".to_owned()),
                    is_error: true,
                },
            ]
        );

        let result_ok = r#"{"event":"result","result":{"conversation_id":"conv-42","status":"SUCCESS","response":"Done\n"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_ok),
            vec![
                StreamEvent::SessionId("conv-42".to_owned()),
                StreamEvent::TurnFinished(Verdict::Succeeded(Some("Done".to_owned()))),
            ]
        );

        let result_timeout = r#"{"event":"result","result":{"conversation_id":"","status":"ERROR","finished_reason":"print_timeout","error":"timed out"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_timeout),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "timed out".to_owned()
            ))]
        );

        let result_waiting = r#"{"event":"result","result":{"status":"WAITING"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_waiting),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "WAITING".to_owned()
            ))]
        );

        let result_denied = r#"{"event":"result","result":{"status":"SUCCESS","response":"","denied_actions":[{"action":"run_command"}]}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_denied),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "agy stopped because a tool action was denied".to_owned()
            ))]
        );

        let result_whitespace_reason = r#"{"event":"result","result":{"status":"SUCCESS","finished_reason":"   ","response":"Clean"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_whitespace_reason),
            vec![StreamEvent::TurnFinished(Verdict::Succeeded(Some(
                "Clean".to_owned()
            )))]
        );

        let result_denied_with_response = r#"{"event":"result","result":{"status":"SUCCESS","finished_reason":"NORMAL","response":"Answered anyway","denied_actions":[{"action":"run_command"}]}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_denied_with_response),
            vec![StreamEvent::TurnFinished(Verdict::Succeeded(Some(
                "Answered anyway".to_owned()
            )))]
        );

        let subagent_role = r#"{"event":"step_update","step_update":{"step_index":7,"state":"ACTIVE","step_type":"tool","tool_name":"invoke_subagent","subagent_info":{"subagents":[{"role":"Codebase Researcher","type_name":"research"}]}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, subagent_role),
            vec![StreamEvent::ToolUse {
                name: "invoke_subagent".to_owned(),
                detail: Some("Codebase Researcher".to_owned()),
            }]
        );

        let subagent_type_fallback = r#"{"event":"step_update","step_update":{"step_index":8,"state":"ACTIVE","step_type":"tool","tool_name":"invoke_subagent","subagent_info":{"subagents":[{"type_name":"research"}]}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, subagent_type_fallback),
            vec![StreamEvent::ToolUse {
                name: "invoke_subagent".to_owned(),
                detail: Some("research".to_owned()),
            }]
        );

        let result_success_with_error = r#"{"event":"result","result":{"status":"SUCCESS","error":"backend failure","response":"partial"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_success_with_error),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "backend failure".to_owned()
            ))]
        );

        let result_object_error = r#"{"event":"result","result":{"status":"ERROR","error":{"type":"RATE_LIMIT","message":"quota exceeded"}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_object_error),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "quota exceeded".to_owned()
            ))]
        );

        let result_opaque_object_error = r#"{"event":"result","result":{"status":"SUCCESS","error":{"code":500,"detail":"backend crash"},"response":"partial"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_opaque_object_error),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "agy reported an error".to_owned()
            ))]
        );

        let result_error_status_with_normal_reason =
            r#"{"event":"result","result":{"status":"ERROR","finished_reason":"NORMAL"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_error_status_with_normal_reason),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "ERROR".to_owned()
            ))]
        );

        let result_unexpected_secondary_field = r#"{"event":"result","result":{"conversation_id":"conv-99","status":"SUCCESS","response":"Done","denied_actions":"none"}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, result_unexpected_secondary_field),
            vec![
                StreamEvent::SessionId("conv-99".to_owned()),
                StreamEvent::TurnFinished(Verdict::Succeeded(Some("Done".to_owned()))),
            ]
        );

        let tool_empty_error_is_not_failure = r#"{"event":"step_update","step_update":{"step_index":11,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/ok.rs"},"error":""}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, tool_empty_error_is_not_failure),
            vec![StreamEvent::ToolUse {
                name: "read_file".to_owned(),
                detail: Some("/w/ok.rs".to_owned()),
            }]
        );

        let tool_negative_step_index_still_parses = r#"{"event":"step_update","conversation_id":"conv-55","step_update":{"step_index":-1,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":123,"Path":"/w/a.rs"}}}"#;
        assert_eq!(
            parse_line(StepHarness::Agy, tool_negative_step_index_still_parses),
            vec![
                StreamEvent::SessionId("conv-55".to_owned()),
                StreamEvent::ToolUse {
                    name: "read_file".to_owned(),
                    detail: Some("/w/a.rs".to_owned()),
                },
            ]
        );

        let unknown_tool_state = r#"{"event":"step_update","step_update":{"step_index":9,"state":"CANCELLED","step_type":"tool","tool_name":"run_command"}}"#;
        assert_eq!(parse_line(StepHarness::Agy, unknown_tool_state), vec![]);

        let missing_tool_state = r#"{"event":"step_update","step_update":{"step_index":10,"step_type":"tool","tool_name":"run_command"}}"#;
        assert_eq!(parse_line(StepHarness::Agy, missing_tool_state), vec![]);
    }

    #[test]
    fn agy_tool_steps_deduplicate_without_dropping_nameless_updates_and_fail_at_bound() {
        let mut parser = TurnParser::new(StepHarness::Agy);

        let pending_without_name = r#"{"event":"step_update","step_update":{"step_index":5,"state":"PENDING","step_type":"tool"}}"#;
        assert_eq!(
            parser.parse_line(pending_without_name).unwrap(),
            ParsedLine::Ignored
        );
        let TurnParser::Antigravity(steps) = &parser else {
            unreachable!("antigravity parser holds agy tool steps");
        };
        assert!(steps.is_empty());

        let unknown_state = r#"{"event":"step_update","step_update":{"step_index":5,"state":"CANCELLED","step_type":"tool","tool_name":"read_file"}}"#;
        assert_eq!(
            parser.parse_line(unknown_state).unwrap(),
            ParsedLine::Ignored
        );

        let active_named = r#"{"event":"step_update","step_update":{"step_index":5,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"parameters":{"Path":"/w/a.rs"}}}}"#;
        assert_eq!(
            parser.parse_line(active_named).unwrap(),
            ParsedLine::Events(vec![StreamEvent::ToolUse {
                name: "read_file".to_owned(),
                detail: Some("/w/a.rs".to_owned()),
            }])
        );
        assert_eq!(
            parser.parse_line(active_named).unwrap(),
            ParsedLine::Ignored
        );

        let error_update = r#"{"event":"step_update","step_update":{"step_index":5,"state":"ERROR","step_type":"tool","tool_name":"read_file","tool_info":{"error":{"message":"missing"}}}}"#;
        assert_eq!(
            parser.parse_line(error_update).unwrap(),
            ParsedLine::Events(vec![StreamEvent::ToolResult {
                name: Some("read_file".to_owned()),
                is_error: true,
            }])
        );
        assert_eq!(
            parser.parse_line(error_update).unwrap(),
            ParsedLine::Ignored
        );
        assert_eq!(
            parser.parse_line(active_named).unwrap(),
            ParsedLine::Ignored
        );

        let unindexed_active = r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"bash"}}"#;
        assert_eq!(
            parser.parse_line(unindexed_active).unwrap(),
            ParsedLine::Events(vec![StreamEvent::ToolUse {
                name: "bash".to_owned(),
                detail: None,
            }])
        );
        let unindexed_done = r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_name":"bash"}}"#;
        assert_eq!(
            parser.parse_line(unindexed_done).unwrap(),
            ParsedLine::Events(vec![StreamEvent::ToolResult {
                name: Some("bash".to_owned()),
                is_error: false,
            }])
        );

        let mut saturated = TurnParser::Antigravity(agy_tools::AgyToolSteps::saturated_announced());
        let existing_done = r#"{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"tool","tool_name":"read_file"}}"#;
        assert_eq!(
            saturated.parse_line(existing_done).unwrap(),
            ParsedLine::Events(vec![StreamEvent::ToolResult {
                name: Some("read_file".to_owned()),
                is_error: false,
            }])
        );

        let overflow = format!(
            r#"{{"event":"step_update","step_update":{{"step_index":{AGY_TOOL_STEPS_MAX},"state":"ACTIVE","step_type":"tool","tool_name":"read_file"}}}}"#
        );
        let error = saturated.parse_line(&overflow).unwrap_err();
        assert!(error.contains("tool steps"), "{error}");
    }

    #[test]
    fn parsed_line_distinguishes_ignored_json_from_malformed_json_and_plain_text() {
        let mut parser = TurnParser::new(StepHarness::Agy);
        assert_eq!(parser.parse_line("   ").unwrap(), ParsedLine::Ignored);
        assert_eq!(
            parser.parse_line("hello world").unwrap(),
            ParsedLine::PlainText("hello world")
        );
        assert_eq!(
            parser
                .parse_line(r#"{"event":"result","truncated"#)
                .unwrap(),
            ParsedLine::MalformedJson
        );
        assert_eq!(
            parser
                .parse_line(
                    r#"{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"user_input"}}"#
                )
                .unwrap(),
            ParsedLine::Ignored
        );
    }

    #[test]
    fn parses_pi_json_mode_events() {
        let session = r#"{"type":"session","version":3,"id":"pi-uuid-7","cwd":"/w"}"#;
        assert_eq!(
            parse_line(StepHarness::Pi, session),
            vec![StreamEvent::SessionId("pi-uuid-7".to_owned())]
        );

        let delta = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Reviewing "}}"#;
        assert_eq!(
            parse_line(StepHarness::Pi, delta),
            vec![StreamEvent::TextDelta("Reviewing ".to_owned())]
        );

        let tool = r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"dev test"}}"#;
        assert_eq!(
            parse_line(StepHarness::Pi, tool),
            vec![StreamEvent::ToolUse {
                name: "bash".to_owned(),
                detail: Some("dev test".to_owned()),
            }]
        );

        let settled = r#"{"type":"agent_settled","aborted":false}"#;
        assert_eq!(
            parse_line(StepHarness::Pi, settled),
            vec![StreamEvent::TurnFinished(Verdict::Succeeded(None))]
        );

        let aborted = r#"{"type":"agent_settled","aborted":true}"#;
        assert_eq!(
            parse_line(StepHarness::Pi, aborted),
            vec![StreamEvent::TurnFinished(Verdict::Failed(
                "pi aborted the turn".to_owned()
            ))]
        );
    }

    #[test]
    fn the_kept_output_stops_at_its_bound_on_a_char_boundary_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output.txt");
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&path);
        let chunk = "é".repeat(1000);
        let chunks = OUTPUT_BYTES_MAX / chunk.len() + 2;
        for _ in 0..chunks {
            renderer.text(&chunk);
        }
        renderer.note("after the bound");
        assert!(renderer.kept.is_none(), "a full file is let go");
        assert_eq!(renderer.failure(), Ok(()));

        let kept = fs::read_to_string(&path).unwrap();
        assert!(kept.len() <= OUTPUT_BYTES_MAX, "{}", kept.len());
        assert!(kept.len() > OUTPUT_BYTES_MAX - OUTPUT_CUT.len() - "é".len());
        assert!(kept.ends_with(OUTPUT_CUT));
        let shown = String::from_utf8(renderer.out).unwrap();
        assert!(
            shown.ends_with("after the bound\n"),
            "the terminal is not bounded"
        );
        assert_eq!(
            shown.len(),
            chunks * chunk.len() + "\nafter the bound\n".len()
        );
    }

    #[test]
    fn an_output_file_that_cannot_be_made_is_said_and_the_step_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("output.txt");
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&path);
        assert!(renderer.kept.is_none());
        renderer.delta("after\n");
        assert_eq!(renderer.failure(), Ok(()));

        let shown = String::from_utf8(renderer.out).unwrap();
        let said = format!("lune _step: the output is not kept in {}: ", path.display());
        assert!(shown.starts_with(&said), "{shown}");
        assert!(shown.ends_with("\nafter\n"), "{shown}");
        assert!(!path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_output_file_that_stops_taking_writes_is_said_on_its_own_line() {
        let path = Path::new("/dev/full");
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(path);
        assert!(renderer.kept.is_some());
        renderer.delta("abc");
        assert!(renderer.kept.is_none(), "a file that failed is let go");
        renderer.delta("def\n");
        assert_eq!(renderer.failure(), Ok(()));

        let shown = String::from_utf8(renderer.out).unwrap();
        let lines: Vec<&str> = shown.lines().collect();
        let [before, lost, after] = lines.as_slice() else {
            panic!("three lines: {shown:?}");
        };
        assert_eq!(*before, "abc");
        assert!(
            lost.starts_with("lune _step: /dev/full keeps no more of the output: "),
            "{lost}"
        );
        assert_eq!(*after, "def");
        assert!(shown.ends_with('\n'));
    }

    #[test]
    fn osc_7501_encodes_app_title_and_message() {
        let working = osc_7501_working(Harness::ClaudeCode, "tigerstyle");
        assert!(working.starts_with("\x1b]7501;state=working:app=claude-code:title="));
        assert!(working.ends_with('\x07'));

        let done = osc_7501_done(Harness::Pi, "illegal-states", "clean");
        assert!(done.starts_with("\x1b]7501;state=done:app=pi:title="));
        assert!(done.contains(":msg="));
        assert!(done.ends_with('\x07'));

        let err = osc_7501_error(Harness::Antigravity, "thermo-nuclear", "dirty tree");
        assert!(err.starts_with("\x1b]7501;state=error:app=antigravity:title="));
        assert!(err.contains(":msg="));
        assert!(err.ends_with('\x07'));
    }

    #[test]
    fn parse_claude_bounds_content_blocks_and_truncate_utf8_respects_boundaries() {
        let blocks: Vec<serde_json::Value> = (0..CONTENT_BLOCKS_MAX + 50)
            .map(|idx| serde_json::json!({"type": "text", "text": format!("b{idx}")}))
            .collect();
        let line = serde_json::json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "message": { "content": blocks }
        })
        .to_string();
        let events = parse_line(StepHarness::Claude, &line);
        assert_eq!(events.len(), CONTENT_BLOCKS_MAX);
        assert_eq!(truncate_utf8("héllo", 2), "h");
        assert_eq!(truncate_utf8("héllo", 3), "hé");
    }

    #[test]
    fn end_group_and_wait_child_handle_already_exited_zombie_leaders() {
        let spawn_exited = || {
            let mut command = Command::new("sh");
            command
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let agent = Alone::started(&mut command).unwrap();
            lune_waits::eventually("child becomes an unreaped zombie", || {
                poll_ended(&agent).unwrap().then_some(())
            });
            agent
        };
        let stopping = Stopping {
            file: None,
            signalled: Arc::new(AtomicBool::new(false)),
        };

        let mut agent = spawn_exited();
        assert!(signal_group(&agent, Signal::TERM).is_ok());
        assert!(signal_group(&agent, Signal::KILL).is_ok());
        let status = end_group(&mut agent, &stopping).unwrap();
        assert!(status.success());

        let mut agent = spawn_exited();
        let deadline = Instant::now() + CHILD_WAIT_MAX;
        let status = wait_child(&mut agent, deadline, &stopping).unwrap();
        assert!(status.success());
    }

    #[test]
    fn started_rejects_conflicting_session_flags_and_out_of_range_timers() {
        let base = StepArgs {
            harness: StepHarness::Pi,
            stage: "review".to_owned(),
            run_dir: None,
            stamp: None,
            capture_text: false,
            prompt: Some("check it".to_owned()),
            prompt_file: None,
            pi_session: None,
            resume_session: None,
            session_out: None,
            failure_out: None,
            report_file: None,
            stop_file: None,
            output_file: None,
            text_out: None,
            review_only: false,
            timeout_secs: TIMEOUT_SECS_DEFAULT,
            idle_secs: IDLE_SECS_DEFAULT,
        };
        let files = ResolvedStepFiles::from_args(&base).unwrap();

        let mut both_sessions = base.clone();
        both_sessions.pi_session = Some(PathBuf::from("/tmp/pi.jsonl"));
        both_sessions.resume_session = Some("existing-session".to_owned());
        let err = started(&both_sessions, &files).err().unwrap();
        assert!(err.contains("--pi-session"), "{err}");
        assert!(err.contains("--resume"), "{err}");

        let mut same_path = base.clone();
        same_path.output_file = Some(PathBuf::from("/tmp/same.txt"));
        same_path.text_out = Some(PathBuf::from("/tmp/same.txt"));
        let same_files = ResolvedStepFiles::from_args(&same_path).unwrap();
        let same_err = started(&same_path, &same_files).err().unwrap();
        assert!(same_err.contains("--output-file"), "{same_err}");
        assert!(same_err.contains("--text-out"), "{same_err}");

        let mut over_timeout = base.clone();
        over_timeout.timeout_secs = u64::MAX;
        let err = started(&over_timeout, &files).err().unwrap();
        assert!(err.contains("timeout_secs"), "{err}");

        let mut over_idle = base.clone();
        over_idle.idle_secs = IDLE_SECS_MAX + 1;
        let err = started(&over_idle, &files).err().unwrap();
        assert!(err.contains("idle_secs"), "{err}");

        let mut with_run_dir = base.clone();
        with_run_dir.run_dir = Some(PathBuf::from("/tmp/flows-run"));
        with_run_dir.stamp = Some("123-4-5".to_owned());
        with_run_dir.prompt = None;
        with_run_dir.capture_text = true;
        let resolved = ResolvedStepFiles::from_args(&with_run_dir).unwrap();
        let expected = StepFiles::in_run_dir(
            Path::new("/tmp/flows-run"),
            &StepStamp::parse("123-4-5").unwrap(),
            true,
        );
        assert_eq!(resolved.session_out, Some(expected.session_out));
        assert_eq!(resolved.failure_out, Some(expected.failure_out));
        assert_eq!(resolved.report_file, Some(expected.report_file));
        assert_eq!(resolved.stop_file, Some(expected.stop));
        assert_eq!(resolved.output_file, Some(expected.output));
        assert_eq!(resolved.text_out, expected.text_out);

        let mut mixed = with_run_dir.clone();
        mixed.prompt = Some("conflict".to_owned());
        assert!(ResolvedStepFiles::from_args(&mixed).is_err());

        let mut bad_stamp = with_run_dir;
        bad_stamp.stamp = Some("not-a-stamp".to_owned());
        assert!(ResolvedStepFiles::from_args(&bad_stamp).is_err());

        let mut stray_capture = base;
        stray_capture.capture_text = true;
        assert!(ResolvedStepFiles::from_args(&stray_capture).is_err());
    }

    #[test]
    fn prompt_source_and_read_prompt_reject_missing_conflicting_empty_oversized_and_nul() {
        let missing = PromptSource::parse(None, None).err().unwrap();
        assert!(missing.contains("prompt must not be empty"), "{missing}");

        let conflicting = PromptSource::parse(Some("hi"), Some(Path::new("/tmp/p.txt")))
            .err()
            .unwrap();
        assert!(conflicting.contains("--prompt"), "{conflicting}");
        assert!(conflicting.contains("--prompt-file"), "{conflicting}");

        let whitespace = read_prompt(PromptSource::Inline("   \n\t ")).err().unwrap();
        assert!(
            whitespace.contains("prompt must not be empty"),
            "{whitespace}"
        );

        let huge = "x".repeat(STEP_PROMPT_BYTES_MAX + 1);
        let oversized = read_prompt(PromptSource::Inline(&huge)).err().unwrap();
        assert!(oversized.contains("exceeds"), "{oversized}");

        let nul = read_prompt(PromptSource::Inline("hello\0world"))
            .err()
            .unwrap();
        assert!(nul.contains("NUL"), "{nul}");

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prompt.txt");
        fs::write(&file, "from\0file").unwrap();
        let file_nul = read_prompt(PromptSource::File(&file)).err().unwrap();
        assert!(file_nul.contains("NUL"), "{file_nul}");
    }

    #[test]
    fn fixed_pi_session_ignores_unusable_stream_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let session_out = dir.path().join("session.id");
        let pi_path = dir.path().join("pi.jsonl");
        let pi_id = SessionId::parse(pi_path.to_str().unwrap()).unwrap();
        let step = StepPlan {
            target: StepTarget::Standard(StepHarness::Pi),
            stage: "review",
            prompt: Prompt::parse("check it".to_owned()).unwrap(),
            session: StepSession::Initial {
                id: pi_id,
                out: InitialSessionOut::Fixed(&session_out),
            },
            report_file: None,
            timeout_secs: NonZeroU64::new(TIMEOUT_SECS_DEFAULT).unwrap(),
            deadline: Instant::now() + Duration::from_secs(TIMEOUT_SECS_DEFAULT),
            idle_secs: NonZeroU64::new(IDLE_SECS_DEFAULT).unwrap(),
        };
        let mut heard = Heard {
            session_capture: step.session.stream_capture(),
            verdict: None,
            unparsed_lines: 0,
            parser: TurnParser::new(step.target.harness()),
        };
        let mut terminal = Vec::new();
        let mut renderer = Renderer::new(&mut terminal);
        let bad_id_line = r#"{"type":"session","version":3,"id":"-unusable-flag","cwd":"/w"}"#;
        assert_eq!(
            heard_line(&step, bad_id_line, &mut heard, &mut renderer),
            Ok(())
        );
        assert!(!session_out.exists());
    }

    #[test]
    fn text_out_keeps_assistant_markdown_without_tool_or_note_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("output.txt");
        let text_path = dir.path().join("text.md");
        let mut terminal = Vec::new();
        {
            let mut renderer = Renderer::new(&mut terminal);
            renderer.keep_in(&out_path);
            renderer.keep_text_in(&text_path);
            renderer.note("═══ illegal-states (claude) ═══");
            renderer.tool("Read", Some("src/lib.rs"));
            renderer.delta("## Findings\n\n");
            renderer.delta("- `src/lib.rs:12`: missing invariant");
            renderer.block("## Findings\n\n- `src/lib.rs:12`: missing invariant");
            renderer.tool("Bash", Some("cargo test"));
            renderer.block("All checked.");
            renderer.finish();
        }
        let kept_all = fs::read_to_string(&out_path).unwrap();
        assert!(kept_all.contains("▸ Read: src/lib.rs"), "{kept_all}");
        let kept_text = fs::read_to_string(&text_path).unwrap();
        assert_eq!(
            kept_text,
            "## Findings\n\n- `src/lib.rs:12`: missing invariant\nAll checked.\n"
        );
    }

    #[test]
    fn text_out_is_discarded_when_output_exceeds_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let text_path = dir.path().join("text.md");
        let mut terminal = Vec::new();
        {
            let mut renderer = Renderer::new(&mut terminal);
            renderer.keep_text_in(&text_path);
            let big = "a".repeat(OUTPUT_BYTES_MAX + 16);
            renderer.block(&big);
            renderer.finish();
        }
        assert!(
            !text_path.exists(),
            "truncated text_out must be discarded so it is not promoted as a complete report"
        );
    }

    #[test]
    fn heard_line_stops_immediately_on_plain_text_trust_prompt() {
        let step = StepPlan {
            target: StepTarget::Standard(StepHarness::Agy),
            stage: "implement",
            prompt: Prompt::parse("do work".to_owned()).unwrap(),
            session: StepSession::Fresh { stream_out: None },
            report_file: None,
            deadline: Instant::now() + Duration::from_secs(60),
            timeout_secs: NonZeroU64::new(60).unwrap(),
            idle_secs: NonZeroU64::new(IDLE_SECS_DEFAULT).unwrap(),
        };
        let mut heard = Heard {
            session_capture: step.session.stream_capture(),
            verdict: None,
            unparsed_lines: 0,
            parser: TurnParser::new(step.target.harness()),
        };
        let mut terminal = Vec::new();
        let mut renderer = Renderer::new(&mut terminal);
        let outcome = heard_line(&step, "Trust this folder?", &mut heard, &mut renderer);
        assert_eq!(
            outcome,
            Err(Unfinished::TrustPrompt(
                "agy stopped at a folder trust prompt".to_owned()
            ))
        );
        assert_eq!(
            outcome.unwrap_err().failure(),
            Some(StepFailure::trust_prompt(
                "agy stopped at a folder trust prompt"
            ))
        );
    }

    #[test]
    fn drain_stderr_retries_trust_prompt_notification_when_channel_is_full() {
        struct ChunkedReader<'a> {
            chunks: &'a [&'a [u8]],
            index: usize,
            rx: &'a mpsc::Receiver<LineItem>,
        }
        impl io::Read for ChunkedReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.index == 1 {
                    assert!(matches!(self.rx.try_recv(), Ok(LineItem::Line(_))));
                }
                let Some(chunk) = self.chunks.get(self.index) else {
                    return Ok(0);
                };
                self.index += 1;
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                Ok(n)
            }
        }

        let (tx, rx) = mpsc::sync_channel::<LineItem>(1);
        tx.send(LineItem::Line("queued".to_owned())).unwrap();
        let reader = ChunkedReader {
            chunks: &[b"Trust this folder?\n", b"waiting...\n"],
            index: 0,
            rx: &rx,
        };
        let drained = drain_stderr(reader, Some(&tx)).unwrap();
        assert!(drained.contains("Trust this folder?"));
        assert!(matches!(
            rx.try_recv(),
            Ok(LineItem::StderrTrustPrompt(
                luned::choices::TrustPrompt::FolderTrust
            ))
        ));
    }
}

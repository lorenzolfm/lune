use std::cell::OnceCell;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::copy::{CatalogEntry, ServiceState, format as copy_format};
use lune_protocol::said::Said;
use luned::api::{BuildsRequest, BuildsResponse, InfoResponse, UpdateMuxRequest};
use luned::builds::Installed;
use luned::folder::{self, ANOTHER_RUNS, Claimed, Folder, LOCK, LOG, SOCKET};
use luned::release::{self, Build, Side};
use luned::terminate::LUNED;
use luned::{
    Answer, FolderMark, FolderNames, FolderWatch, LISTENING, PeerPid, ProcessExit, ReadyLine,
    Shared, log, program,
};
use rustix::process::{Pid, Signal};

use crate::commands::causes;
use crate::update::MuxUpdated;

pub const ASKING: Answer = Answer::of(Duration::from_secs(30));

const _: () = assert!(luned::ANSWER.waits().as_millis() < ASKING.waits().as_millis());
const _: () = assert!(luned::projects::CHANGE_MAX.as_millis() < ASKING.waits().as_millis());
const _: () = assert!(
    luned::mux::own::server::MADE_MAX.as_millis() < ASKING.waits().as_millis(),
    "a lune-mux that never listens is told of within the time lune waits"
);

pub const START: Duration = Duration::from_secs(15);

const HOLD_FALLBACK: Duration = Duration::from_millis(100);

const BIND_RETRY: Duration = Duration::from_millis(5);

const BIND_RETRIES_MAX: u8 = 2;

const REACH_ATTEMPTS_MAX: usize = 512;

const START_SPAWNS_MAX: u8 = 32;

const STOPPER_STARTS: Duration = Duration::from_millis(100);

const REACH_ATTEMPTS_PER_SPAWN: u128 = 4;

const FOLDER_NAMES: FolderNames =
    FolderNames::try_new(SOCKET, LOCK).expect("luned socket and lock names are valid");

const _: () = assert!(
    REACH_ATTEMPTS_MAX as u128
        > START.as_millis() / HOLD_FALLBACK.as_millis()
            + START_SPAWNS_MAX as u128 * REACH_ATTEMPTS_PER_SPAWN
);
const _: () = assert!(START_SPAWNS_MAX > 0);
const _: () = assert!(STOPPER_STARTS.as_millis() < START.as_millis());

const _: () = assert!(
    luned::DRAIN.as_millis() + luned::LISTENS_WITHIN.as_millis() <= START.as_millis(),
    "a luned that unbinds its socket as it ends lets go of its folder while a lune still has \
     time to start the next"
);

const LOG_MAX: u64 = 1024 * 1024;

const SAID_MAX: u64 = 4096;

pub const VERSION_LIMIT: Duration = Duration::from_secs(5);

pub const NONE_RUNS: u8 = 5;

static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn set_verbose(verbose: bool) {
    VERBOSE.store(verbose, Ordering::Relaxed);
}

#[must_use]
pub fn is_verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

static DIAGNOSED: Mutex<Option<String>> = Mutex::new(None);

fn is_news(diagnosed: &mut Option<String>, diagnostic: &str) -> bool {
    if diagnosed.as_deref() == Some(diagnostic) {
        return false;
    }
    *diagnosed = Some(diagnostic.to_owned());
    true
}

fn log_diagnostic(diagnostic: &str) {
    let mut diagnosed = DIAGNOSED.lock().unwrap_or_else(PoisonError::into_inner);
    if is_news(&mut diagnosed, diagnostic) {
        log::say(diagnostic);
    }
}

fn incompatible_state(incompatible: &luned::Incompatible) -> ServiceState {
    match incompatible.build().side() {
        Side::Behind => ServiceState::VersionMismatch,
        Side::Ahead => ServiceState::VersionAhead,
    }
}

fn format_daemon_error(state: ServiceState, diagnostic: &str) -> String {
    log_diagnostic(diagnostic);
    format_daemon_error_with_verbosity(state, diagnostic, is_verbose())
}

fn format_daemon_error_with_verbosity(
    state: ServiceState,
    diagnostic: &str,
    verbose: bool,
) -> String {
    let plain = copy_format(CatalogEntry::Service(state)).render();
    if verbose && !diagnostic.trim().is_empty() {
        format!("{plain} ({diagnostic})")
    } else {
        plain
    }
}

pub struct Current {
    pub folder: Folder,
    pub daemon: Shared,
}

pub enum Unreached {
    NoneRuns(PathBuf),
    Failed(String),
}

impl Unreached {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Unreached::NoneRuns(_) => ExitCode::from(NONE_RUNS),
            Unreached::Failed(_) => ExitCode::FAILURE,
        }
    }
}

impl fmt::Display for Unreached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unreached::NoneRuns(path) => {
                let diagnostic = format!("no luned runs in {}", path.display());
                f.write_str(&format_daemon_error_with_verbosity(
                    ServiceState::NotRunning,
                    &diagnostic,
                    is_verbose(),
                ))
            }
            Unreached::Failed(why) => f.write_str(why),
        }
    }
}

impl From<Unreached> for String {
    fn from(unreached: Unreached) -> String {
        unreached.to_string()
    }
}

pub fn folder() -> Result<PathBuf, Said> {
    folder::find().map_err(|unfound| {
        Said::new(format!("{unfound}, to find luned in")).expect("an unfound folder says why")
    })
}

pub async fn running(path: &Path) -> Result<Shared, Unreached> {
    let refused = |refusal: folder::Refusal| Unreached::Failed(refusal.to_string());
    let folder = folder::open(path).map_err(refused)?;
    let folder = folder.ok_or_else(|| Unreached::NoneRuns(path.to_owned()))?;
    match luned::reach(&folder).await {
        Ok(luned::Reached::Matched(daemon)) => Ok(daemon),
        Ok(luned::Reached::Incompatible(incompatible)) => Err(Unreached::Failed(
            format_daemon_error(incompatible_state(&incompatible), &incompatible.to_string()),
        )),
        Err(luned::Unreached::Busy) => Err(Unreached::Failed(format_daemon_error(
            ServiceState::Unreachable,
            &luned::Unreached::Busy.to_string(),
        ))),
        Err(luned::Unreached::Changed) => {
            if folder::claimed(&folder).map_err(refused)? == Claimed::Held {
                Err(Unreached::Failed(format_daemon_error(
                    ServiceState::Unreachable,
                    &luned::Unreached::Changed.to_string(),
                )))
            } else {
                Err(Unreached::NoneRuns(path.to_owned()))
            }
        }
        Err(luned::Unreached::Connect(error)) => {
            if folder::claimed(&folder).map_err(refused)? == Claimed::Held {
                let diagnostic = format!("{}: {}", folder.socket().display(), causes(&error));
                Err(Unreached::Failed(format_daemon_error(
                    ServiceState::Unreachable,
                    &diagnostic,
                )))
            } else {
                Err(Unreached::NoneRuns(path.to_owned()))
            }
        }
        Err(luned::Unreached::Asked(status)) => Err(Unreached::Failed(format_daemon_error(
            ServiceState::Unreachable,
            &causes(&status),
        ))),
    }
}

pub async fn info(path: &Path) -> Result<InfoResponse, Unreached> {
    let refused = |refusal: folder::Refusal| Unreached::Failed(refusal.to_string());
    let folder = folder::open(path).map_err(refused)?;
    let folder = folder.ok_or_else(|| Unreached::NoneRuns(path.to_owned()))?;
    match luned::info_of_any_build(&folder, ASKING).await {
        Ok(info) => Ok(info),
        Err(luned::Unreached::Connect(error)) => {
            if folder::claimed(&folder).map_err(refused)? == Claimed::Held {
                let diagnostic = format!("{}: {}", folder.socket().display(), causes(&error));
                Err(Unreached::Failed(format_daemon_error(
                    ServiceState::Unreachable,
                    &diagnostic,
                )))
            } else {
                Err(Unreached::NoneRuns(path.to_owned()))
            }
        }
        Err(error) => Err(Unreached::Failed(format_daemon_error(
            ServiceState::Unreachable,
            &causes(&error),
        ))),
    }
}

pub async fn builds(path: &Path) -> Result<Option<BuildsResponse>, String> {
    let folder = folder::open(path).map_err(|refusal| refusal.to_string())?;
    let folder = folder.ok_or_else(|| Unreached::NoneRuns(path.to_owned()).to_string())?;
    let mut daemon = luned::connect(&folder, ASKING).await.map_err(|error| {
        let diagnostic = format!("{}: {}", folder.socket().display(), causes(&error));
        format_daemon_error(ServiceState::Unreachable, &diagnostic)
    })?;
    let wait = ASKING.waits();
    let asked = tokio::time::timeout(wait, daemon.builds(BuildsRequest::default())).await;
    let answered = asked.map_err(|_| {
        format_daemon_error(
            ServiceState::TimedOut {
                secs: wait.as_secs(),
            },
            &luned::unanswered(wait),
        )
    })?;
    match answered {
        Ok(said) => Ok(Some(said.into_inner())),
        Err(status) if status.code() == tonic::Code::Unimplemented => Ok(None),
        Err(status) => Err(format_daemon_error(
            ServiceState::Unreachable,
            &causes(&status),
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreUpdateMux {
    Updated(MuxUpdated),
    NotRunning,
    Unimplemented,
}

fn classify_update_mux_status(
    status: &tonic::Status,
    wait: Duration,
) -> Result<PreUpdateMux, String> {
    assert!(!wait.is_zero(), "update_mux waits a positive duration");
    assert_ne!(status.code(), tonic::Code::Ok);
    match status.code() {
        tonic::Code::Unimplemented => Ok(PreUpdateMux::Unimplemented),
        tonic::Code::DeadlineExceeded => Err(format_daemon_error(
            ServiceState::TimedOut {
                secs: wait.as_secs(),
            },
            &causes(status),
        )),
        tonic::Code::Unavailable => Err(format_daemon_error(
            ServiceState::Unreachable,
            &causes(status),
        )),
        _ => Err(luned::Unasked::Asked(status.clone()).said(None)),
    }
}

pub async fn update_mux(path: &Path) -> Result<PreUpdateMux, String> {
    assert!(
        !path.as_os_str().is_empty(),
        "daemon folder path is not empty"
    );
    let refused = |refusal: folder::Refusal| refusal.to_string();
    let Some(folder) = folder::open(path).map_err(refused)? else {
        return Ok(PreUpdateMux::NotRunning);
    };
    let mut daemon = match luned::connect(&folder, ASKING).await {
        Ok(daemon) => daemon,
        Err(error) => {
            if folder::claimed(&folder).map_err(refused)? == Claimed::Held {
                let diagnostic = format!("{}: {}", folder.socket().display(), causes(&error));
                return Err(format_daemon_error(ServiceState::Unreachable, &diagnostic));
            }
            return Ok(PreUpdateMux::NotRunning);
        }
    };
    let wait = ASKING.waits();
    assert!(!wait.is_zero(), "update_mux waits a positive duration");
    let asked = tokio::time::timeout(wait, daemon.update_mux(UpdateMuxRequest::default())).await;
    let answered = asked.map_err(|_| {
        format_daemon_error(
            ServiceState::TimedOut {
                secs: wait.as_secs(),
            },
            &luned::unanswered(wait),
        )
    })?;
    match answered {
        Ok(said) => MuxUpdated::parse(&said.into_inner()).map(PreUpdateMux::Updated),
        Err(status) => classify_update_mux_status(&status, wait),
    }
}

pub async fn start_and_update_mux(path: &Path) -> Result<Option<MuxUpdated>, String> {
    assert!(
        !path.as_os_str().is_empty(),
        "daemon folder path is not empty"
    );
    match current(path).await {
        Ok(current) => {
            let response = current
                .daemon
                .update_mux(ASKING, UpdateMuxRequest::default())
                .await
                .map_err(|error| error.said(None))?;
            MuxUpdated::parse(&response).map(Some)
        }
        Err(why) => {
            let ahead = match info(path).await {
                Ok(info) => matches!(
                    release::of(&info.version, info.built, info.protocol, info.protocol_min),
                    release::Of::Incompatible(incompatible) if incompatible.side() == Side::Ahead
                ),
                Err(_) => false,
            };
            if !ahead {
                return Err(why);
            }
            match update_mux(path).await? {
                PreUpdateMux::Updated(updated) => Ok(Some(updated)),
                PreUpdateMux::NotRunning | PreUpdateMux::Unimplemented => Ok(None),
            }
        }
    }
}

pub async fn current(path: &Path) -> Result<Current, String> {
    match folder::open(path) {
        Ok(Some(folder)) => {
            if let Some(daemon) = luned::kept(&folder) {
                return Ok(Current { folder, daemon });
            }
        }
        Ok(None) => {}
        Err(refusal) => return Err(refusal.to_string()),
    }
    let (path, tasks) = (path.to_owned(), luned::tasks::shared());
    let reaching = tasks.clone();
    let reached = tasks.spawn_blocking(move || reaching.block_on(reach(&path)));
    reached.await.unwrap_or_else(|ended| {
        assert!(ended.is_panic(), "a daemon reach task is never cancelled");
        std::panic::resume_unwind(ended.into_panic())
    })
}

type ReadyWake = Pin<Box<dyn Future<Output = io::Result<ReadyLine>> + Send>>;

type ExitWake = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

enum ExitWait {
    Watching(ExitWake),
    Exited,
    Unavailable,
}

enum StopOutcome {
    Exited,
    Stopping(Stopped),
}

struct Stopped {
    pid: PeerPid,
    exit: ExitWait,
}

#[derive(Clone, Copy)]
enum Woke {
    Folder,
    Process,
    TimedOut,
}

enum Probe {
    Reached(Shared),
    Waiting { why: String, recheck: bool },
}

async fn probe(
    folder: &Folder,
    socket: &Path,
    stopped: &mut Option<Stopped>,
    doubted: &mut Option<PeerPid>,
    starting: &OnceCell<Option<Build>>,
) -> Result<Probe, String> {
    let why = match luned::reach(folder).await {
        Ok(luned::Reached::Matched(daemon)) => return Ok(Probe::Reached(daemon)),
        Ok(luned::Reached::Incompatible(incompatible)) => {
            let (other, pid) = (incompatible.build().peer(), incompatible.pid());
            if let Some(pid) = pid
                && stopped.as_ref().is_some_and(|stopped| stopped.pid == pid)
            {
                format!("luned {other} (pid {pid}) was stopped, and has not ended")
            } else if incompatible.build().side() == Side::Ahead
                || !makes_way(other.build(), release::own(), || {
                    *starting.get_or_init(build)
                })
            {
                return Err(kept(&incompatible, starting.get().copied().flatten()));
            } else if let Some(pid) = pid {
                match listener(folder, pid).await {
                    Listener::Other if *doubted == Some(pid) => {
                        let diagnostic = format!(
                            "{}, kernel reports another process listens on its socket",
                            incompatible.said()
                        );
                        return Err(format_daemon_error(
                            ServiceState::VersionMismatch,
                            &diagnostic,
                        ));
                    }
                    Listener::Other => {
                        *doubted = Some(pid);
                        let why = format!("luned {other} (pid {pid}) is not the one that listens");
                        return Ok(Probe::Waiting { why, recheck: true });
                    }
                    Listener::Gone => {
                        let why = format!("luned {other} (pid {pid}) has ended since it answered");
                        return Ok(Probe::Waiting { why, recheck: true });
                    }
                    Listener::It => match stop(pid)? {
                        StopOutcome::Exited => {
                            let why =
                                format!("luned {other} (pid {pid}) has ended since it answered");
                            return Ok(Probe::Waiting { why, recheck: true });
                        }
                        StopOutcome::Stopping(stopping) => {
                            *stopped = Some(stopping);
                            let older = format!("luned {other} (pid {pid})");
                            format!("{older} is too old for this lune, and ends")
                        }
                    },
                }
            } else {
                let diagnostic = format!("{}, reported no valid pid", incompatible.said());
                return Err(format_daemon_error(
                    ServiceState::VersionMismatch,
                    &diagnostic,
                ));
            }
        }
        Err(luned::Unreached::Busy) => {
            return Err(format_daemon_error(
                ServiceState::Unreachable,
                &luned::Unreached::Busy.to_string(),
            ));
        }
        Err(luned::Unreached::Changed) => luned::Unreached::Changed.to_string(),
        Err(luned::Unreached::Asked(status)) => {
            format!("{}: {}", socket.display(), causes(&status))
        }
        Err(luned::Unreached::Connect(error)) => {
            format!("{}: {}", socket.display(), causes(&error))
        }
    };
    Ok(Probe::Waiting {
        why,
        recheck: false,
    })
}

async fn reach(path: &Path) -> Result<Current, String> {
    let folder = match folder::open(path).map_err(|refusal| refusal.to_string())? {
        Some(folder) => folder,
        None => folder::make(path).map_err(|refusal| refusal.to_string())?,
    };
    let socket = folder.socket();
    let deadline = Instant::now() + START;
    let mut started = Starting::NotYet;
    let mut stopped: Option<Stopped> = None;
    let mut doubted: Option<PeerPid> = None;
    let mut bind_retries = 0_u8;
    let mut spawns = 0_u8;
    let mut stops = 0_u8;
    let starting = OnceCell::new();
    let mut last_why = format!("{}: no answer yet", socket.display());
    let first = match probe(&folder, &socket, &mut stopped, &mut doubted, &starting).await? {
        Probe::Reached(daemon) => return Ok(Current { folder, daemon }),
        Probe::Waiting { why, recheck } => (why, recheck),
    };
    let mut watch = FolderWatch::on(folder.path(), FOLDER_NAMES);
    let mut initial = Some(first);
    for _ in 0..REACH_ATTEMPTS_MAX {
        let mark = watch.mark();
        let (why, recheck, from_initial) = match initial.take() {
            Some((why, recheck)) => (why, recheck, true),
            None => match probe(&folder, &socket, &mut stopped, &mut doubted, &starting).await {
                Ok(Probe::Reached(daemon)) => {
                    reap(started);
                    return Ok(Current { folder, daemon });
                }
                Ok(Probe::Waiting { why, recheck }) => (why, recheck, false),
                Err(why) => {
                    reap(started);
                    return Err(why);
                }
            },
        };
        last_why.clone_from(&why);
        let mut held = false;
        let mut try_now = false;
        if let Some(at) = started.restart_at()
            && Instant::now() >= at
        {
            started = Starting::NotYet;
        }
        match &mut started {
            Starting::NotYet => {
                held = folder::claimed(&folder).map_err(|refusal| refusal.to_string())?
                    == Claimed::Held;
                if !held {
                    if spawns >= START_SPAWNS_MAX {
                        break;
                    }
                    spawns += 1;
                    started = Starting::Started(start(&folder)?);
                }
            }
            Starting::Started(daemon) => match daemon.child.try_wait() {
                Ok(None) => {}
                Ok(Some(ended)) if ended.code() == Some(ANOTHER_RUNS.into()) => {
                    started = Starting::NotYet;
                    try_now = true;
                }
                Ok(Some(ended)) if ended.signal() == Some(Signal::TERM.as_raw()) => {
                    assert!(spawns > 0, "lune started the luned that was stopped");
                    stops += 1;
                    assert!(stops <= spawns);
                    started = if spawns < START_SPAWNS_MAX {
                        Starting::Replacing(Instant::now() + STOPPER_STARTS)
                    } else {
                        Starting::Stopped
                    };
                    try_now = true;
                }
                Ok(Some(ended)) => return Err(daemon.failed(ended)),
                Err(error) => return Err(format!("{LUNED}: {error}")),
            },
            Starting::Replacing(_) | Starting::Stopped => {}
        }
        if Instant::now() >= deadline {
            break;
        }
        if try_now || (from_initial && mark.is_some() && held) {
            continue;
        }
        let child_exited = matches!(
            &started,
            Starting::Started(daemon) if matches!(daemon.exit, ExitWait::Exited)
        );
        let child_exit_unavailable = matches!(
            &started,
            Starting::Started(daemon) if matches!(daemon.exit, ExitWait::Unavailable)
        );
        let stopped_exit_watching = matches!(
            &stopped,
            Some(Stopped {
                exit: ExitWait::Watching(_),
                ..
            })
        );
        let retry_bind = !recheck
            && !child_exited
            && !stopped_exit_watching
            && socket.exists()
            && bind_retries < BIND_RETRIES_MAX;
        if retry_bind {
            bind_retries += 1;
        }
        let use_bind_retry = recheck || child_exited || retry_bind;
        let use_hold_fallback =
            mark.is_none() || child_exit_unavailable || (held && !stopped_exit_watching);
        let until = if use_bind_retry {
            (Instant::now() + BIND_RETRY).min(deadline)
        } else if use_hold_fallback {
            (Instant::now() + HOLD_FALLBACK).min(deadline)
        } else {
            deadline
        };
        let until = started.restart_at().map_or(until, |at| until.min(at));
        let woke = wait_for_event(&mut started, &mut stopped, mark, until).await;
        if matches!(woke, Woke::Folder) {
            bind_retries = 0;
        }
    }
    let secs = START.as_secs();
    if matches!(started, Starting::Replacing(_) | Starting::Stopped) {
        assert!(stops > 0);
    }
    let diagnostic = match &started {
        Starting::Started(daemon) if stops == 0 => format!(
            "the luned lune started did not answer in {secs}s, log {}: {last_why}",
            daemon.log.display()
        ),
        Starting::Started(daemon) => format!(
            "the luned lune started was stopped, and replacement did not answer in {secs}s, log {}: {last_why}",
            daemon.log.display()
        ),
        Starting::NotYet if stops == 0 => format!("no luned answered in {secs}s: {last_why}"),
        Starting::NotYet | Starting::Replacing(_) | Starting::Stopped => format!(
            "the luned lune started was stopped, and no other answered in {secs}s: {last_why}"
        ),
    };
    let why = format_daemon_error(ServiceState::TimedOut { secs }, &diagnostic);
    reap(started);
    Err(why)
}

fn log_ready_outcome(outcome: io::Result<ReadyLine>) {
    match outcome {
        Ok(ReadyLine::Matched | ReadyLine::Ended) => {}
        Ok(ReadyLine::Overflow) => {
            log::say(&format!("{LUNED} stdout passed its readiness byte limit"));
        }
        Err(error) => log::say(&format!("{LUNED} stdout readiness read failed: {error}")),
    }
}

async fn wait_for_event(
    started: &mut Starting,
    stopped: &mut Option<Stopped>,
    mark: Option<FolderMark<'_>>,
    until: Instant,
) -> Woke {
    let mut changed = pin!(async {
        match mark {
            Some(mark) => mark.changed().await,
            None => std::future::pending().await,
        }
    });
    let wait = std::future::poll_fn(|cx| {
        if let Starting::Started(daemon) = started {
            if let Some(ready) = daemon.ready.as_mut()
                && let Poll::Ready(outcome) = ready.as_mut().poll(cx)
            {
                daemon.ready = None;
                log_ready_outcome(outcome);
                return Poll::Ready(Woke::Process);
            }
            if let ExitWait::Watching(exit) = &mut daemon.exit
                && let Poll::Ready(outcome) = exit.as_mut().poll(cx)
            {
                daemon.exit = match outcome {
                    Ok(()) => ExitWait::Exited,
                    Err(error) => {
                        log::say(&format!("{LUNED} exit wait failed: {error}"));
                        ExitWait::Unavailable
                    }
                };
                return Poll::Ready(Woke::Process);
            }
        }
        if let Some(stopped) = stopped.as_mut()
            && let ExitWait::Watching(exit) = &mut stopped.exit
            && let Poll::Ready(outcome) = exit.as_mut().poll(cx)
        {
            let pid = stopped.pid;
            stopped.exit = match outcome {
                Ok(()) => ExitWait::Exited,
                Err(error) => {
                    log::say(&format!("{LUNED} (pid {pid}) exit wait failed: {error}"));
                    ExitWait::Unavailable
                }
            };
            return Poll::Ready(Woke::Process);
        }
        if changed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Woke::Folder);
        }
        Poll::Pending
    });
    tokio::time::timeout_at(until.into(), wait)
        .await
        .unwrap_or(Woke::TimedOut)
}

fn kept(incompatible: &luned::Incompatible, starting: Option<Build>) -> String {
    kept_with_verbosity(incompatible, starting, is_verbose())
}

fn kept_with_verbosity(
    incompatible: &luned::Incompatible,
    starting: Option<Build>,
    verbose: bool,
) -> String {
    let pid = incompatible.pid();
    if incompatible.build().side() == Side::Ahead {
        let end = pid.map_or_else(
            || "end it".to_owned(),
            |pid| format!("end it (`kill {pid}`)"),
        );
        let diagnostic = format!("{incompatible}, or {end} for this one to start its own");
        log_diagnostic(&diagnostic);
        return format_daemon_error_with_verbosity(
            ServiceState::VersionAhead,
            &diagnostic,
            verbose,
        );
    }
    let program = luned();
    let says = starting.map_or_else(|| "says no build".to_owned(), |it| format!("is {it}"));
    let diagnostic = format!(
        "{}, {} {says}, not newer",
        incompatible.said(),
        program.display()
    );
    log_diagnostic(&diagnostic);
    format_daemon_error_with_verbosity(ServiceState::VersionMismatch, &diagnostic, verbose)
}

fn reap(started: Starting) {
    if let Starting::Started(Started { mut child, .. }) = started {
        let _ = thread::Builder::new()
            .name(LUNED.to_owned())
            .spawn(move || child.wait());
    }
}

enum Starting {
    NotYet,
    Started(Started),
    Replacing(Instant),
    Stopped,
}

impl Starting {
    fn restart_at(&self) -> Option<Instant> {
        match self {
            Starting::Replacing(at) => Some(*at),
            Starting::NotYet | Starting::Started(_) | Starting::Stopped => None,
        }
    }
}

struct Started {
    child: Child,
    log: PathBuf,
    from: u64,
    ready: Option<ReadyWake>,
    exit: ExitWait,
}

impl Started {
    fn failed(&self, ended: ExitStatus) -> String {
        let said = self.said().unwrap_or_default();
        let diagnostic = match said.lines().map(str::trim).find(|line| !line.is_empty()) {
            Some(line) => format!("{LUNED} did not start: {line}"),
            None => format!(
                "{LUNED} did not start ({ended}), and wrote nothing in {}",
                self.log.display()
            ),
        };
        format_daemon_error(ServiceState::StartFailed, &diagnostic)
    }

    fn said(&self) -> io::Result<String> {
        let mut log = File::open(&self.log)?;
        log.seek(SeekFrom::Start(self.from))?;
        let mut said = Vec::new();
        log.take(SAID_MAX).read_to_end(&mut said)?;
        Ok(String::from_utf8_lossy(&said).into_owned())
    }
}

fn start(folder: &Folder) -> Result<Started, String> {
    let path = folder.path().join(LOG);
    let opened = || {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        let mut from = log.metadata()?.len();
        if from > LOG_MAX {
            log.set_len(0)?;
            from = 0;
        }
        io::Result::Ok((log, from))
    };
    let (log, from) = opened().map_err(|error| format!("{}: {error}", path.display()))?;
    let program = luned();
    let mut command = Command::new(&program);
    command
        .arg("--detached")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log);
    let mut child = luned::program::spawn(&mut command)
        .map_err(|error| format!("{} could not be started: {error}", program.display()))?;
    let stdout = child.stdout.take().expect("its stdout is piped");
    let ready: Option<ReadyWake> = Some(Box::pin(luned::read_ready_line(stdout, LISTENING)));
    let exit = match ProcessExit::watch(Pid::from_child(&child)) {
        Ok(Some(exit)) => ExitWait::Watching(Box::pin(exit.wait())),
        Ok(None) => ExitWait::Exited,
        Err(error) => {
            log::say(&format!("{LUNED} exit watch failed: {error}"));
            ExitWait::Unavailable
        }
    };
    Ok(Started {
        child,
        log: path,
        from,
        ready,
        exit,
    })
}

static INSTALLED: Mutex<Option<PathBuf>> = Mutex::new(None);

fn luned() -> PathBuf {
    let installed = INSTALLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(installed) = installed.filter(|installed| installed.is_file()) {
        return installed;
    }
    program::luned().unwrap_or_else(|_| PathBuf::from(LUNED))
}

pub fn start_from(installed: &Path) {
    assert!(
        installed.is_absolute(),
        "an installed luned has a full path"
    );
    INSTALLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(installed.to_owned());
}

pub async fn update_luned(path: &Path, installed: &Installed) -> Result<String, String> {
    start_from(&installed.path);
    let info = match info(path).await {
        Ok(info) => info,
        Err(Unreached::NoneRuns(_)) => {
            return Ok(format!("{LUNED} {} starts, as none ran", installed.build));
        }
        Err(Unreached::Failed(why)) => return Err(why),
    };
    let spelled = release::spelled(&info.version, info.built);
    let running = Build::of(&info.version, info.built);
    if running.is_some_and(|running| running >= installed.build) {
        return Ok(format!(
            "{LUNED} runs {spelled}, no older than the {} installed",
            installed.build
        ));
    }
    stopped(&installed.path, info.pid).await?;
    Ok(format!("{LUNED} {spelled} → {}", installed.build))
}

async fn stopped(installed: &Path, pid: u32) -> Result<(), String> {
    let pid = PeerPid::new(pid).ok_or_else(|| format!("{LUNED} says no valid pid"))?;
    log::say(&format!(
        "{LUNED} (pid {pid}) is stopped as asked, for one from {} to take its place",
        installed.display()
    ));
    let stopped = match stop(pid)? {
        StopOutcome::Exited => return Ok(()),
        StopOutcome::Stopping(stopped) => stopped,
    };
    match stopped.exit {
        ExitWait::Watching(exit) => match tokio::time::timeout(START, exit).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(format!("{LUNED} (pid {pid}) exit wait failed: {error}")),
            Err(_) => Err(format!(
                "{LUNED} (pid {pid}) did not end in {}s",
                START.as_secs()
            )),
        },
        ExitWait::Exited | ExitWait::Unavailable => Ok(()),
    }
}

pub async fn not_installed(path: &Path, installed: Build) -> Option<String> {
    let info = info(path).await.ok()?;
    let running = Build::of(&info.version, info.built);
    (running != Some(installed)).then(|| {
        format!(
            "{LUNED} runs {}, not the {installed} installed: another lune may have started it \
             again from beside itself, so update or quit that one",
            release::spelled(&info.version, info.built)
        )
    })
}

fn makes_way(running: Option<Build>, own: Build, starting: impl FnOnce() -> Option<Build>) -> bool {
    let older = |than: Build| running.is_none_or(|running| running < than);
    older(own) && starting().is_some_and(older)
}

fn build() -> Option<Build> {
    let mut luned = Command::new(luned());
    luned.arg("--version");
    let said = program::run(&mut luned, VERSION_LIMIT)
        .ok()?
        .answer()
        .ok()?;
    let said = String::from_utf8_lossy(&said);
    Build::parse(said.trim().strip_prefix(LUNED)?.strip_prefix(' ')?)
}

enum Listener {
    It,
    Other,
    Gone,
}

async fn listener(folder: &Folder, pid: PeerPid) -> Listener {
    match luned::listening(folder).await {
        Ok(listening) if listening == Some(pid) => Listener::It,
        Ok(_) => Listener::Other,
        Err(_) => Listener::Gone,
    }
}

fn stop(pid: PeerPid) -> Result<StopOutcome, String> {
    match ProcessExit::watch(pid.as_pid()) {
        Ok(Some(exit)) => match exit.signal(Signal::TERM) {
            Ok(()) => Ok(StopOutcome::Stopping(Stopped {
                pid,
                exit: ExitWait::Watching(Box::pin(exit.wait())),
            })),
            Err(rustix::io::Errno::SRCH) => Ok(StopOutcome::Exited),
            Err(error) => Err(format!("{LUNED} (pid {pid}) could not be stopped: {error}")),
        },
        Ok(None) => Ok(StopOutcome::Exited),
        Err(error) => {
            log::say(&format!("{LUNED} (pid {pid}) exit watch failed: {error}"));
            match rustix::process::kill_process(pid.as_pid(), Signal::TERM) {
                Ok(()) => Ok(StopOutcome::Stopping(Stopped {
                    pid,
                    exit: ExitWait::Unavailable,
                })),
                Err(rustix::io::Errno::SRCH) => Ok(StopOutcome::Exited),
                Err(error) => Err(format!("{LUNED} (pid {pid}) could not be stopped: {error}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_daemon_makes_way_for_a_newer_build_alone() {
        let way = |running, own, starting| {
            makes_way(Build::parse(running), Build::parse(own).unwrap(), || {
                Build::parse(starting)
            })
        };
        assert!(way("0.2.2", "0.2.2+2", "0.2.2+2"));
        assert!(way("0.2.2+1", "0.2.2+2", "0.2.2+2"));
        assert!(way("0.2.1+3", "0.2.2+2", "0.2.2+2"));
        assert!(way("0.0", "0.2.2", "0.2.2"));
        assert!(!way("0.2.2+2", "0.2.2+2", "0.2.2+2"));
        assert!(!way("0.2.2+2", "0.2.2", "0.2.2"));
        assert!(!way("0.2.3+1", "0.2.2+2", "0.2.2+2"));
        assert!(!way("0.2.2+1", "0.2.2+2", "0.2.2+1"));
        assert!(!way("0.2.2+1", "0.2.2+2", "0.0"));
    }

    #[test]
    fn a_task_on_lune_s_tasks_reaches_luned_as_a_thread_does() {
        use std::os::unix::fs::PermissionsExt as _;

        let open = tempfile::tempdir().unwrap();
        std::fs::set_permissions(open.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = open.path().to_owned();
        let tasks = luned::tasks::shared();
        let reaching = tasks.spawn(async move { current(&path).await.map(|_| ()) });
        let reached = tasks.block_on(reaching).unwrap();
        let refused = folder::Refusal::Open(open.path().to_owned()).to_string();
        assert_eq!(
            reached,
            Err(refused),
            "an open folder is refused without blocking"
        );

        let blocked = tempfile::tempdir().unwrap();
        std::fs::set_permissions(blocked.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let missing = blocked.path().join("lune");
        let path = missing.clone();
        let reaching = tasks.spawn(async move { current(&path).await.map(|_| ()) });
        let reached = tasks.block_on(reaching).unwrap();
        std::fs::set_permissions(blocked.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let Err(why) = reached else {
            panic!("a missing folder in a read-only parent was made");
        };
        assert!(
            why.contains(&missing.display().to_string()),
            "a worker hands the reach to a thread that may block: {why}"
        );
    }

    #[test]
    fn a_newer_daemon_with_no_valid_pid_suggests_no_kill_command() {
        use lune_protocol::copy::{has_banned_term, has_debug_braces};

        lune_protocol::stamp!();
        let ahead = Some(lune_protocol::PROTOCOL + 1);
        let release::Of::Incompatible(newer) = release::of("99.0.0", None, ahead, ahead) else {
            panic!("a build of a newer protocol is incompatible");
        };
        let default_without_pid =
            kept_with_verbosity(&luned::Incompatible::of(newer.clone(), None), None, false);
        assert_eq!(has_banned_term(&default_without_pid), None);
        assert!(!has_debug_braces(&default_without_pid));
        assert!(
            !default_without_pid.contains("kill "),
            "{default_without_pid}"
        );
        let default_with_pid = kept_with_verbosity(
            &luned::Incompatible::of(newer.clone(), PeerPid::new(4242)),
            None,
            false,
        );
        assert_eq!(has_banned_term(&default_with_pid), None);
        assert!(!default_with_pid.contains("4242"), "{default_with_pid}");

        let verbose_without_pid =
            kept_with_verbosity(&luned::Incompatible::of(newer.clone(), None), None, true);
        assert!(
            !verbose_without_pid.contains("kill "),
            "{verbose_without_pid}"
        );
        let verbose_with_pid = kept_with_verbosity(
            &luned::Incompatible::of(newer, PeerPid::new(4242)),
            None,
            true,
        );
        assert!(
            verbose_with_pid.contains("`kill 4242`"),
            "{verbose_with_pid}"
        );
    }

    #[test]
    fn a_diagnostic_that_repeats_is_news_once_so_a_retrying_window_does_not_fill_the_log() {
        let mut diagnosed = None;
        assert!(is_news(&mut diagnosed, "connection refused"));
        assert!(!is_news(&mut diagnosed, "connection refused"));
        assert!(is_news(&mut diagnosed, "no answer in 5s"));
        assert!(is_news(&mut diagnosed, "connection refused"));
    }

    #[test]
    fn default_daemon_errors_hide_paths_pids_and_jargon_while_verbose_shows_diagnostics() {
        use lune_protocol::copy::{has_banned_term, has_debug_braces};

        let diagnostic = "/tmp/lune.sock: Connection refused (pid 9999)";
        let plain =
            format_daemon_error_with_verbosity(ServiceState::Unreachable, diagnostic, false);
        assert_eq!(has_banned_term(&plain), None, "{plain}");
        assert!(!has_debug_braces(&plain), "{plain}");
        assert!(!plain.contains("/tmp/lune.sock"), "{plain}");
        assert!(!plain.contains("9999"), "{plain}");

        let verbose =
            format_daemon_error_with_verbosity(ServiceState::Unreachable, diagnostic, true);
        assert!(verbose.contains("/tmp/lune.sock"), "{verbose}");
        assert!(verbose.contains("9999"), "{verbose}");

        let none_runs = Unreached::NoneRuns(PathBuf::from("/tmp/lune-dir"));
        assert_eq!(none_runs.exit_code(), ExitCode::from(NONE_RUNS));
        let failed = Unreached::Failed(plain);
        assert_eq!(failed.exit_code(), ExitCode::FAILURE);
    }

    #[test]
    fn update_mux_returns_not_running_when_no_daemon_runs() {
        use std::os::unix::fs::PermissionsExt as _;

        let missing = tempfile::tempdir().unwrap();
        let path = missing.path().join("absent");
        let tasks = luned::tasks::shared();
        assert_eq!(
            tasks.block_on(update_mux(&path)),
            Ok(PreUpdateMux::NotRunning)
        );

        let empty = tempfile::tempdir().unwrap();
        std::fs::set_permissions(empty.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            tasks.block_on(update_mux(empty.path())),
            Ok(PreUpdateMux::NotRunning)
        );
    }

    #[test]
    fn update_mux_reports_unreachable_when_lock_is_held_without_socket() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let lock = File::create(dir.path().join(LOCK)).unwrap();
        lock.try_lock().unwrap();
        let tasks = luned::tasks::shared();
        let error = tasks.block_on(update_mux(dir.path())).unwrap_err();
        let expected = copy_format(CatalogEntry::Service(ServiceState::Unreachable));
        assert!(error.contains(expected.summary()), "{error}");
    }

    #[test]
    fn classify_update_mux_status_preserves_daemon_errors_and_timeouts() {
        let wait = Duration::from_secs(30);
        assert_eq!(
            classify_update_mux_status(&tonic::Status::unimplemented("old"), wait),
            Ok(PreUpdateMux::Unimplemented)
        );

        let precondition = classify_update_mux_status(
            &tonic::Status::failed_precondition(
                "no lune-mux on luned's PATH says its build, so none is there to update to",
            ),
            wait,
        )
        .unwrap_err();
        assert!(
            precondition.contains("no lune-mux on luned's PATH"),
            "{precondition}"
        );

        let internal = classify_update_mux_status(
            &tonic::Status::internal("lune-mux (pid 42) is not stopped: EPERM"),
            wait,
        )
        .unwrap_err();
        assert!(internal.contains("lune-mux (pid 42)"), "{internal}");

        let timed_out = classify_update_mux_status(
            &tonic::Status::deadline_exceeded("did not answer in 30s"),
            wait,
        )
        .unwrap_err();
        assert!(timed_out.contains("30s"), "{timed_out}");

        let unavailable =
            classify_update_mux_status(&tonic::Status::unavailable("transport closed"), wait)
                .unwrap_err();
        let expected = copy_format(CatalogEntry::Service(ServiceState::Unreachable));
        assert!(unavailable.contains(expected.summary()), "{unavailable}");
    }
}

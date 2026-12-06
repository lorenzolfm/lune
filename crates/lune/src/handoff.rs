use std::fs;
use std::io::{self, IsTerminal as _, Read as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use lune_domain::flows::{STEP_TIMEOUT_SECS_DEFAULT, STEP_TIMEOUT_SECS_MAX};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Argv, Opens, ViewId, WorktreeId};
use lune_domain::rows::{self, Project};
use lune_protocol::agent_status::AgentStatus;
use luned::api::projects::Held;
use luned::api::{self, AnswerRequest, WaitingRequest, answer_request, waiting_response};
use luned::mux::own::terminal_here;
use luned::transcripts::{self, SessionId};
use luned::{LocalWatch, Shared, Unasked};
use tokio::time::timeout_at;
use tonic::Code;

use crate::daemon;
use crate::worktrees;

pub const WAITS_ON_YOU: u8 = 6;

pub const FAILED: u8 = 7;

pub const LIMIT: u8 = 8;

pub const TIMEOUT_SECS_DEFAULT: u64 = STEP_TIMEOUT_SECS_DEFAULT;

pub const TIMEOUT_SECS_MIN: u64 = 1;

pub const TIMEOUT_SECS_MAX: u64 = STEP_TIMEOUT_SECS_MAX;

pub const BRIEF_BYTES_MAX: usize = luned::ANSWER_BYTES_MAX - TOLD.len();

const TOLD: &str = "\n\n---\nAnother agent asked you this through `lune ask`, and it reads \
    only the last message of your turn, as its answer. Put everything it needs in that \
    message: the answer itself, the link of each artifact you published, and the path of each \
    file you wrote. If you cannot go on without the user, say what you need from them there.";

const READY: Duration = Duration::from_secs(60);

const STARTING: Duration = Duration::from_secs(60);

const WATCHES_MAX: usize = 1 << 20;

const TYPINGS_MAX: usize = 8;

const TYPING_PAUSE: Duration = Duration::from_millis(250);

const SETTLE_READS_MAX: usize = 30;

const SETTLE_READ_PAUSE: Duration = Duration::from_millis(100);

const SAID_CHARS_MAX: usize = 1 << 20;

const _: () = assert!(WAITS_ON_YOU != FAILED);
const _: () = assert!(FAILED != LIMIT);
const _: () = assert!(LIMIT != WAITS_ON_YOU);
const _: () = assert!(WAITS_ON_YOU > daemon::NONE_RUNS);
const _: () = assert!(TIMEOUT_SECS_MIN > 0);
const _: () = assert!(TIMEOUT_SECS_MIN <= TIMEOUT_SECS_DEFAULT);
const _: () = assert!(TIMEOUT_SECS_DEFAULT <= TIMEOUT_SECS_MAX);
const _: () = assert!(TOLD.len() < luned::ANSWER_BYTES_MAX / 4);
const _: () = assert!(BRIEF_BYTES_MAX > 0);
const _: () = assert!(TYPINGS_MAX > 0);
const _: () = assert!(SETTLE_READS_MAX > 0);
const _: () = assert!(WATCHES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AskHarness {
    Claude,
}

impl AskHarness {
    const fn program(self) -> &'static str {
        match self {
            AskHarness::Claude => "claude",
        }
    }

    const fn runs_as(self) -> api::Harness {
        match self {
            AskHarness::Claude => api::Harness::ClaudeCode,
        }
    }

    fn argv(self, chrome: bool) -> Result<Argv, String> {
        let mut words = vec![self.program().to_owned()];
        if chrome {
            words.push("--chrome".to_owned());
        }
        Argv::parse(words)
    }

    fn of_api(harness: api::Harness) -> Option<AskHarness> {
        AskHarness::value_variants()
            .iter()
            .copied()
            .find(|ask| ask.runs_as() == harness)
    }
}

pub struct Args {
    pub words: Vec<String>,
    pub to: Option<NonZeroU32>,
    pub chrome: bool,
    pub wait: bool,
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ask {
    New {
        harness: AskHarness,
        chrome: bool,
        brief: Brief,
    },
    More {
        to: NonZeroU32,
        brief: Brief,
    },
    Wait {
        to: NonZeroU32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Brief(String);

impl Brief {
    fn parse(text: String) -> Result<Brief, String> {
        if text.trim().is_empty() {
            return Err("the brief is blank".to_owned());
        }
        if text.len() > BRIEF_BYTES_MAX {
            return Err(format!(
                "the brief is {} bytes, over the {BRIEF_BYTES_MAX} lune types",
                text.len()
            ));
        }
        Ok(Brief(text))
    }

    fn told(&self) -> String {
        let told = format!("{}{TOLD}", self.0.trim_end());
        assert!(told.len() <= luned::ANSWER_BYTES_MAX);
        told
    }
}

impl Ask {
    fn read(args: &Args, stdin: impl FnOnce() -> Result<String, String>) -> Result<Ask, String> {
        let brief = |word: Option<&String>| match word {
            Some(word) => Brief::parse(word.clone()),
            None => Brief::parse(stdin()?),
        };
        match (args.to, args.words.as_slice()) {
            (None, []) => Err("say which harness to ask: claude".to_owned()),
            (None, [harness, rest @ ..]) => {
                let harness = AskHarness::from_str(harness, false)
                    .map_err(|_| format!("lune asks claude alone, not {harness:?}"))?;
                let brief = match rest {
                    [] => brief(None)?,
                    [said] => brief(Some(said))?,
                    _ => return Err("quote the brief as one word".to_owned()),
                };
                Ok(Ask::New {
                    harness,
                    chrome: args.chrome,
                    brief,
                })
            }
            (Some(to), []) if args.wait => Ok(Ask::Wait { to }),
            (Some(_), [_, ..]) if args.wait => {
                Err("--wait sends nothing: give it no brief".to_owned())
            }
            (Some(to), []) => Ok(Ask::More {
                to,
                brief: brief(None)?,
            }),
            (Some(to), [said]) => Ok(Ask::More {
                to,
                brief: brief(Some(said))?,
            }),
            (Some(_), _) => Err("with --to, give the brief alone, quoted as one word".to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Began {
    Typed,
    Waited,
}

#[derive(Clone, Copy, Debug)]
struct Turn {
    began: Began,
    worked: bool,
}

#[derive(Clone, Debug)]
enum Seen {
    Agent(AgentStatus),
    NoAgent,
    NoTerminal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Verdict {
    Going,
    Answered,
    WaitsOnYou(Option<String>),
    Failed(String),
}

impl Turn {
    const fn new(began: Began) -> Turn {
        Turn {
            began,
            worked: false,
        }
    }

    const fn started(self) -> bool {
        self.worked || matches!(self.began, Began::Waited)
    }

    fn worked(&mut self) {
        self.worked = true;
    }

    fn read(self, verdict: &Verdict) -> Read {
        match (verdict, self.worked, self.began) {
            (Verdict::Going, _, _) => unreachable!("a turn that goes on is not read"),
            (Verdict::Answered, true, _) => Read::Settled,
            (Verdict::Answered, false, Began::Waited) => Read::Last,
            (Verdict::Answered, false, Began::Typed) => {
                unreachable!("a typed turn answers only once it worked")
            }
            (Verdict::WaitsOnYou(_) | Verdict::Failed(_), _, _) => Read::Past,
        }
    }

    fn saw(&mut self, seen: Seen) -> Verdict {
        let status = match seen {
            Seen::NoTerminal => return Verdict::Failed("its terminal is gone".to_owned()),
            Seen::NoAgent if self.started() => {
                return Verdict::Failed("no agent runs in its terminal any more".to_owned());
            }
            Seen::NoAgent => return Verdict::Going,
            Seen::Agent(status) => status,
        };
        let said = |message: Option<lune_protocol::program_status::Message>| {
            message.map(|message| message.as_str().to_owned())
        };
        let started = self.started();
        match status {
            AgentStatus::Working => {
                self.worked();
                Verdict::Going
            }
            AgentStatus::Blocked { message, .. } if self.worked => {
                Verdict::WaitsOnYou(said(message))
            }
            AgentStatus::Stopped if self.worked => {
                Verdict::Failed("its turn was stopped before it was done".to_owned())
            }
            AgentStatus::Idle | AgentStatus::Done { .. } | AgentStatus::Stopped if started => {
                Verdict::Answered
            }
            AgentStatus::Error { message } if started => Verdict::Failed(
                said(message).unwrap_or_else(|| "it says its turn failed".to_owned()),
            ),
            AgentStatus::Shell if started => {
                Verdict::Failed("its agent ended, and a shell runs there".to_owned())
            }
            AgentStatus::Blocked { .. }
            | AgentStatus::Idle
            | AgentStatus::Done { .. }
            | AgentStatus::Error { .. }
            | AgentStatus::Stopped
            | AgentStatus::Shell
            | AgentStatus::Other(_)
            | AgentStatus::Unreported => Verdict::Going,
        }
    }
}

#[derive(Clone, Debug)]
struct Asked {
    harness: AskHarness,
    key: TerminalKey,
    session: Option<SessionId>,
    from: u64,
}

enum Ended {
    Verdict { verdict: Verdict, read: Read },
    Limit,
}

enum Untyped {
    Refused(String),
    WaitsOnYou(String),
}

impl From<String> for Untyped {
    fn from(why: String) -> Self {
        Untyped::Refused(why)
    }
}

impl From<&str> for Untyped {
    fn from(why: &str) -> Self {
        Untyped::Refused(why.to_owned())
    }
}

pub fn run(args: &Args, folder: &Path) -> ExitCode {
    let ask = match Ask::read(args, read_stdin) {
        Ok(ask) => ask,
        Err(why) => return refused(&why),
    };
    let limit = Duration::from_secs(args.timeout_secs);
    let until = Instant::now() + limit;
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let asked = match ask {
        Ask::New {
            harness,
            chrome,
            brief,
        } => asked_anew(folder, &daemon, harness, chrome, &brief, until),
        Ask::More { to, brief } => tasks.block_on(asked_more(&daemon, to, &brief.0)),
        Ask::Wait { to } => tasks.block_on(waited_on(&daemon, to)),
    };
    let (asked, began) = match asked {
        Ok(asked) => asked,
        Err(Untyped::Refused(why)) => return refused(&why),
        Err(Untyped::WaitsOnYou(why)) => {
            eprintln!("lune: {why}");
            return ExitCode::from(WAITS_ON_YOU);
        }
    };
    let ended = tasks.block_on(turn_end(&daemon, &asked, Turn::new(began), until));
    let ended = match ended {
        Ok(ended) => ended,
        Err(why) => {
            let id = asked.key.id;
            return refused(&format!("lost track of terminal {id}: {why}"));
        }
    };
    said_back(&daemon, &asked, ended, limit)
}

fn read_stdin() -> Result<String, String> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err("give the brief as a word, or on stdin".to_owned());
    }
    let limit = u64::try_from(BRIEF_BYTES_MAX).expect("the brief's limit is a u64") + 1;
    let mut read = Vec::new();
    let got = stdin.take(limit).read_to_end(&mut read);
    got.map_err(|error| format!("stdin does not read: {error}"))?;
    if read.len() > BRIEF_BYTES_MAX {
        return Err(format!(
            "the brief on stdin is over the {BRIEF_BYTES_MAX} bytes lune types"
        ));
    }
    String::from_utf8(read).map_err(|_| "the brief on stdin is not UTF-8".to_owned())
}

fn refused(why: &str) -> ExitCode {
    eprintln!("lune: {why}");
    ExitCode::FAILURE
}

fn asked_anew(
    folder: &Path,
    daemon: &Shared,
    harness: AskHarness,
    chrome: bool,
    brief: &Brief,
    until: Instant,
) -> Result<(Asked, Began), Untyped> {
    let tasks = luned::tasks::shared();
    let here = terminal_here()?.ok_or(
        "lune ask runs in a terminal of lune's, and opens its view in that terminal's worktree",
    )?;
    let projects = tasks.block_on(projects_of(daemon))?;
    let worktree = worktree_of(&projects, here)?;
    let argv = harness.argv(chrome)?;
    let view = worktrees::opened_beside(folder, worktree, Opens::Command(argv))
        .map_err(|why| format!("no view opened for {}: {why}", harness.program()))?;
    let within = READY.min(until.saturating_duration_since(Instant::now()));
    let (agent, key) = tasks.block_on(ready_in(daemon, worktree, view, harness, within))?;
    eprintln!(
        "lune: {} opened in terminal {}, beside this one",
        harness.program(),
        key.id
    );
    tasks.block_on(typed(daemon, &agent, harness, key, &brief.told()))
}

async fn asked_more(
    daemon: &Shared,
    to: NonZeroU32,
    brief: &str,
) -> Result<(Asked, Began), Untyped> {
    let agent = agent_in(daemon, to).await?;
    let harness = harness_of(&agent, to)?;
    let key = keyed(&agent).ok_or("luned lists the agent in no terminal it can read")?;
    if AgentStatus::of_api(&agent) == AgentStatus::Working {
        return Err(Untyped::Refused(format!(
            "terminal {to} is busy: `lune ask --to {to} --wait` waits for its turn to end"
        )));
    }
    typed(daemon, &agent, harness, key, brief).await
}

async fn waited_on(daemon: &Shared, to: NonZeroU32) -> Result<(Asked, Began), Untyped> {
    let agent = agent_in(daemon, to).await?;
    let harness = harness_of(&agent, to)?;
    let key = keyed(&agent).ok_or("luned lists the agent in no terminal it can read")?;
    let session = session_of(&agent);
    let from = length_of(session.as_ref())?;
    let asked = Asked {
        harness,
        key,
        session,
        from,
    };
    Ok((asked, Began::Waited))
}

fn length_of(session: Option<&SessionId>) -> Result<u64, String> {
    let Some(path) = session.and_then(transcript_of) else {
        return Ok(0);
    };
    let metadata = fs::metadata(&path);
    let metadata = metadata.map_err(|error| format!("{} is unread: {error}", path.display()))?;
    Ok(metadata.len())
}

fn harness_of(agent: &api::Agent, to: NonZeroU32) -> Result<AskHarness, String> {
    let runs = agent.runs_in();
    AskHarness::of_api(runs).ok_or_else(|| {
        format!(
            "terminal {to} runs {}, which lune ask does not type into",
            runs.as_str_name()
        )
    })
}

async fn agent_in(daemon: &Shared, to: NonZeroU32) -> Result<api::Agent, Untyped> {
    let listed = daemon
        .list_agents(luned::ANSWER)
        .await
        .map_err(|error| error.said(None))?;
    let agent = listed
        .agents
        .into_iter()
        .find(|agent| agent.terminal.as_ref().map(|key| key.id) == Some(to.get()));
    agent.ok_or_else(|| Untyped::Refused(format!("terminal {to} runs no agent luned knows")))
}

async fn projects_of(daemon: &Shared) -> Result<Vec<Project>, String> {
    let host = daemon
        .snapshot(luned::ANSWER, LocalWatch::Client)
        .await
        .map_err(|error| error.said(None))?
        .into_host();
    kept(&host)?.ok_or_else(|| "luned keeps no projects".to_owned())
}

fn kept(host: &api::Host) -> Result<Option<Vec<Project>>, String> {
    match host
        .projects
        .as_ref()
        .and_then(|projects| projects.held.as_ref())
    {
        Some(Held::Kept(kept)) => rows::listed(&kept.projects).map(Some),
        Some(Held::Unkept(_)) | None => Ok(None),
    }
}

fn worktree_of(projects: &[Project], here: TerminalKey) -> Result<WorktreeId, String> {
    let held = projects.iter().find_map(|project| project.view_of(here));
    let (worktree, _) = held.ok_or_else(|| {
        format!(
            "terminal {} is in no worktree luned keeps, so lune ask has nowhere to open its view",
            here.id
        )
    })?;
    Ok(worktree)
}

fn session_of(agent: &api::Agent) -> Option<SessionId> {
    agent.session_id.as_deref().and_then(SessionId::parse)
}

fn keyed(agent: &api::Agent) -> Option<TerminalKey> {
    let said = agent.terminal.as_ref()?;
    TerminalKey::of(said).ok()
}

fn agent_of(host: &api::Host, key: TerminalKey) -> Option<&api::Agent> {
    host.agents.iter().find(|agent| keyed(agent) == Some(key))
}

async fn ready_in(
    daemon: &Shared,
    worktree: WorktreeId,
    view: ViewId,
    harness: AskHarness,
    within: Duration,
) -> Result<(api::Agent, TerminalKey), Untyped> {
    let program = harness.program();
    let until = Instant::now() + within;
    let mut watching = daemon
        .watching(luned::ANSWER, LocalWatch::Client)
        .map_err(|unsent| unsent.to_string())?;
    let mut seated = None;
    for _ in 0..WATCHES_MAX {
        let Ok(watched) = timeout_at(until.into(), watching.next()).await else {
            let secs = within.as_secs();
            return Err(match seated {
                Some(id) => Untyped::WaitsOnYou(format!(
                    "{program} in terminal {id} was not at its prompt within {secs}s, and may \
                     wait on the user there, as on a first-run dialog: once it is at its \
                     prompt, `lune ask --to {id}` gives it the brief"
                )),
                None => {
                    Untyped::Refused(format!("{program}'s view had no terminal within {secs}s"))
                }
            });
        };
        let host = watched
            .map_err(|error| format!("luned's host is unread: {error}"))?
            .host;
        let Some(projects) = kept(&host)? else {
            continue;
        };
        let opened = projects
            .iter()
            .flat_map(Project::worktrees)
            .find(|it| it.id == worktree);
        let Some(opened) = opened else {
            return Err(Untyped::Refused(format!(
                "the worktree closed before {program} was asked"
            )));
        };
        let Some(terminal) = opened.terminal(view) else {
            return Err(Untyped::Refused(format!(
                "the view of {program} closed before it was asked"
            )));
        };
        let Some(key) = terminal.key() else {
            continue;
        };
        seated = Some(key.id);
        let Some(agent) = agent_of(&host, key) else {
            continue;
        };
        match AgentStatus::of_api(agent) {
            AgentStatus::Idle
            | AgentStatus::Stopped
            | AgentStatus::Done { .. }
            | AgentStatus::Other(_)
            | AgentStatus::Unreported => return Ok((agent.clone(), key)),
            AgentStatus::Blocked { .. } | AgentStatus::Working => {}
            AgentStatus::Error { message } => {
                let said = message.map_or_else(String::new, |it| format!(": {}", it.as_str()));
                return Err(Untyped::Refused(format!(
                    "{program} in terminal {} failed before it was asked{said}",
                    key.id
                )));
            }
            AgentStatus::Shell => {
                return Err(Untyped::Refused(format!(
                    "{program} in terminal {} ended before it was asked",
                    key.id
                )));
            }
        }
    }
    Err(Untyped::Refused(format!(
        "luned's host changed {WATCHES_MAX} times before {program} was ready"
    )))
}

async fn typed(
    daemon: &Shared,
    agent: &api::Agent,
    harness: AskHarness,
    key: TerminalKey,
    text: &str,
) -> Result<(Asked, Began), Untyped> {
    assert!(!text.trim().is_empty(), "lune types no blank brief");
    assert!(
        text.len() <= luned::ANSWER_BYTES_MAX,
        "lune types no brief over what luned takes"
    );
    let session = session_of(agent);
    let from = length_of(session.as_ref())?;
    let id = key.id;
    for _ in 0..TYPINGS_MAX {
        let terminal = Some(api::TerminalKey::from(key));
        let waiting = daemon
            .waiting(luned::ANSWER, WaitingRequest { on: None, terminal })
            .await
            .map_err(|error| error.said(None))?;
        match waiting.asks {
            Some(waiting_response::Asks::Words(())) => {}
            Some(waiting_response::Asks::Menu(menu)) => {
                let choices = menu.choices.join(", ");
                return Err(Untyped::WaitsOnYou(format!(
                    "terminal {id} shows a menu ({choices}), so the brief was not typed: \
                     once the user is past it, `lune ask --to {id}` gives it the brief"
                )));
            }
            Some(waiting_response::Asks::Unread(why)) => {
                return Err(Untyped::Refused(format!(
                    "terminal {id} was not typed into: {why}"
                )));
            }
            None => return Err(Untyped::Refused("luned said nothing of the screen".into())),
        }
        let request = AnswerRequest {
            on: None,
            terminal: Some(api::TerminalKey::from(key)),
            shown: Some(waiting.shown),
            answer: Some(answer_request::Answer::Text(text.to_owned())),
        };
        match daemon.answer(luned::ANSWER, request).await {
            Ok(()) => {
                let asked = Asked {
                    harness,
                    key,
                    session,
                    from,
                };
                return Ok((asked, Began::Typed));
            }
            Err(Unasked::Asked(status)) if status.code() == Code::Aborted => {
                tokio::time::sleep(TYPING_PAUSE).await;
            }
            Err(Unasked::Asked(status)) if status.code() == Code::FailedPrecondition => {
                let why = status.message();
                return Err(Untyped::Refused(format!(
                    "terminal {id} refused the brief: {why}"
                )));
            }
            Err(error) => {
                return Err(Untyped::Refused(format!(
                    "terminal {id} may have been typed into: {}",
                    error.said(None)
                )));
            }
        }
    }
    Err(Untyped::Refused(format!(
        "terminal {id}'s screen changed each of {TYPINGS_MAX} times lune went to type"
    )))
}

async fn turn_end(
    daemon: &Shared,
    asked: &Asked,
    mut turn: Turn,
    until: Instant,
) -> Result<Ended, String> {
    let starting = Instant::now() + STARTING;
    let mut found = Found::default();
    let mut watching = daemon
        .watching(luned::ANSWER, LocalWatch::Client)
        .map_err(|unsent| unsent.to_string())?;
    for _ in 0..WATCHES_MAX {
        let deadline = if turn.started() {
            until
        } else {
            starting.min(until)
        };
        let Ok(watched) = timeout_at(deadline.into(), watching.next()).await else {
            if Instant::now() >= until {
                return Ok(Ended::Limit);
            }
            assert!(!turn.started(), "a started turn waits for the limit alone");
            let verdict = Verdict::Failed(format!(
                "it did not start on the brief within {}s",
                STARTING.as_secs()
            ));
            let read = turn.read(&verdict);
            return Ok(Ended::Verdict { verdict, read });
        };
        let host = watched
            .map_err(|error| format!("luned's host is unread: {error}"))?
            .host;
        let seen = seen_in(&host, asked.key)?;
        if !turn.started() && answered_past(&host, asked, &mut found) {
            turn.worked();
        }
        match turn.saw(seen) {
            Verdict::Going => {}
            verdict => {
                let read = turn.read(&verdict);
                return Ok(Ended::Verdict { verdict, read });
            }
        }
    }
    Err(format!(
        "luned's host changed {WATCHES_MAX} times in one turn"
    ))
}

fn answered_past(host: &api::Host, asked: &Asked, found: &mut Found) -> bool {
    let transcript = asked.transcript(agent_of(host, asked.key), found);
    transcript.is_some_and(|transcript| matches!(transcript.said(), Ok(Some(_))))
}

fn seen_in(host: &api::Host, key: TerminalKey) -> Result<Seen, String> {
    if let Some(agent) = agent_of(host, key) {
        return Ok(Seen::Agent(AgentStatus::of_api(agent)));
    }
    let Some(projects) = kept(host)? else {
        return Ok(Seen::NoAgent);
    };
    let held = projects
        .iter()
        .any(|project| project.view_of(key).is_some());
    Ok(if held {
        Seen::NoAgent
    } else {
        Seen::NoTerminal
    })
}

fn transcript_of(session: &SessionId) -> Option<PathBuf> {
    let projects = luned::claude_folder()?.join("projects");
    transcripts::find(&projects, session)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Settled,
    Past,
    Last,
}

struct Transcript {
    path: PathBuf,
    from: u64,
}

#[derive(Default)]
struct Found {
    known: Option<(SessionId, PathBuf)>,
}

impl Found {
    fn path(&mut self, session: &SessionId) -> Option<PathBuf> {
        if let Some((known, path)) = &self.known
            && known == session
        {
            return Some(path.clone());
        }
        let path = transcript_of(session)?;
        self.known = Some((session.clone(), path.clone()));
        Some(path)
    }
}

impl Asked {
    fn transcript(&self, agent: Option<&api::Agent>, found: &mut Found) -> Option<Transcript> {
        if self.from > 0 {
            assert!(
                self.session.is_some(),
                "an ask reads past an offset only in a session it knew"
            );
        }
        let session = agent
            .and_then(session_of)
            .or_else(|| self.session.clone())?;
        let from = if Some(&session) == self.session.as_ref() {
            self.from
        } else {
            0
        };
        let path = found.path(&session)?;
        Some(Transcript { path, from })
    }
}

impl Transcript {
    fn said(&self) -> Result<Option<String>, String> {
        transcripts::said_after(&self.path, self.from, SAID_CHARS_MAX)
            .map_err(|error| format!("{} is unread: {error}", self.path.display()))
    }

    fn settled(&self) -> Result<bool, String> {
        for _ in 0..SETTLE_READS_MAX {
            let ended = transcripts::claude_turn_ended_after(&self.path, self.from);
            let ended =
                ended.map_err(|error| format!("{} is unread: {error}", self.path.display()))?;
            if ended {
                return Ok(true);
            }
            thread::sleep(SETTLE_READ_PAUSE);
        }
        Ok(false)
    }
}

fn said_in(daemon: &Shared, asked: &Asked, read: Read) -> Option<String> {
    let tasks = luned::tasks::shared();
    let listed = match tasks.block_on(daemon.list_agents(luned::ANSWER)) {
        Ok(listed) => Some(listed),
        Err(error) => {
            eprintln!(
                "lune: luned did not list its agents, so the answer is read in the session the \
                 ask began in: {}",
                error.said(None)
            );
            None
        }
    };
    let agent = listed.as_ref().and_then(|listed| {
        let mut agents = listed.agents.iter();
        agents.find(|agent| keyed(agent) == Some(asked.key))
    });
    let mut transcript = asked.transcript(agent, &mut Found::default())?;
    match read {
        Read::Settled => match transcript.settled() {
            Ok(true) => {}
            Ok(false) => {
                let path = transcript.path.display();
                eprintln!("lune: {path} holds no end of the turn yet, so its answer may be cut");
            }
            Err(why) => eprintln!("lune: {why}, so the answer may be cut"),
        },
        Read::Past => {}
        Read::Last => transcript.from = 0,
    }
    transcript.said().unwrap_or_else(|why| {
        eprintln!("lune: {why}");
        None
    })
}

fn said_back(daemon: &Shared, asked: &Asked, ended: Ended, limit: Duration) -> ExitCode {
    let program = asked.harness.program();
    let id = asked.key.id;
    let (verdict, read) = match ended {
        Ended::Verdict { verdict, read } => (verdict, read),
        Ended::Limit => {
            eprintln!(
                "lune: no answer within {}s, and {program} still works in terminal {id}: \
                 `lune ask --to {id} --wait` waits on for it",
                limit.as_secs()
            );
            return ExitCode::from(LIMIT);
        }
    };
    let said = said_in(daemon, asked, read);
    if let Some(said) = &said {
        println!("{said}");
    }
    match verdict {
        Verdict::Going => unreachable!("a turn that goes on has not ended"),
        Verdict::Answered => {
            if said.is_none() {
                eprintln!("lune: {program} in terminal {id} ended its turn, and said nothing");
            }
            eprintln!(
                "lune: {program} answered in terminal {id}; `lune ask --to {id} \"…\"` asks it more"
            );
            ExitCode::SUCCESS
        }
        Verdict::WaitsOnYou(message) => {
            let message = message.map_or_else(String::new, |it| format!(": {it}"));
            eprintln!(
                "lune: {program} in terminal {id} waits on the user{message}; once they are \
                 past that, `lune ask --to {id} --wait` waits for its answer"
            );
            ExitCode::from(WAITS_ON_YOU)
        }
        Verdict::Failed(why) => {
            eprintln!("lune: {program} in terminal {id} failed: {why}");
            ExitCode::from(FAILED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str], to: Option<u32>, wait: bool) -> Args {
        Args {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            to: to.and_then(NonZeroU32::new),
            chrome: false,
            wait,
            timeout_secs: TIMEOUT_SECS_DEFAULT,
        }
    }

    fn read(words: &[&str], to: Option<u32>, wait: bool) -> Result<Ask, String> {
        Ask::read(&args(words, to, wait), || Ok("from stdin".to_owned()))
    }

    fn brief(text: &str) -> Brief {
        Brief(text.to_owned())
    }

    #[test]
    fn an_ask_names_its_harness_and_takes_its_brief_from_a_word_or_stdin() {
        let new = |text: &str| Ask::New {
            harness: AskHarness::Claude,
            chrome: false,
            brief: brief(text),
        };
        assert_eq!(read(&["claude", "look"], None, false), Ok(new("look")));
        assert_eq!(read(&["claude"], None, false), Ok(new("from stdin")));
        assert!(read(&[], None, false).is_err());
        assert!(read(&["agy", "look"], None, false).is_err());
        assert!(read(&["claude", "a", "b"], None, false).is_err());
        assert!(read(&["claude", "  \n"], None, false).is_err());
    }

    #[test]
    fn a_follow_up_names_a_terminal_and_a_wait_sends_nothing() {
        let to = NonZeroU32::new(7).unwrap();
        assert_eq!(
            read(&["more"], Some(7), false),
            Ok(Ask::More {
                to,
                brief: brief("more")
            })
        );
        assert_eq!(
            read(&[], Some(7), false),
            Ok(Ask::More {
                to,
                brief: brief("from stdin")
            })
        );
        assert_eq!(read(&[], Some(7), true), Ok(Ask::Wait { to }));
        assert!(read(&["more"], Some(7), true).is_err());
        assert!(read(&["claude", "more"], Some(7), false).is_err());
    }

    #[test]
    fn a_brief_over_what_luned_types_is_refused() {
        assert!(Brief::parse("a".repeat(BRIEF_BYTES_MAX)).is_ok());
        assert!(Brief::parse("a".repeat(BRIEF_BYTES_MAX + 1)).is_err());
        let told = Brief::parse("a".repeat(BRIEF_BYTES_MAX)).unwrap().told();
        assert!(told.len() <= luned::ANSWER_BYTES_MAX);
        assert!(told.ends_with(TOLD));
    }

    fn agent(status: AgentStatus) -> Seen {
        Seen::Agent(status)
    }

    fn blocked() -> AgentStatus {
        AgentStatus::Blocked {
            reason: lune_protocol::agent_status::BlockedReason::Permission,
            message: None,
        }
    }

    #[test]
    fn a_typed_turn_ends_only_once_it_worked() {
        let mut turn = Turn::new(Began::Typed);
        assert_eq!(turn.saw(Seen::NoAgent), Verdict::Going);
        assert_eq!(turn.saw(agent(AgentStatus::Idle)), Verdict::Going);
        assert_eq!(turn.saw(agent(AgentStatus::Stopped)), Verdict::Going);
        let error = AgentStatus::Error { message: None };
        assert_eq!(turn.saw(agent(error)), Verdict::Going);
        assert_eq!(turn.saw(agent(blocked())), Verdict::Going);
        assert_eq!(turn.saw(agent(AgentStatus::Working)), Verdict::Going);
        let done = AgentStatus::Done { message: None };
        assert_eq!(turn.saw(agent(done.clone())), Verdict::Answered);
        let mut quick = Turn::new(Began::Typed);
        quick.worked();
        assert_eq!(quick.saw(agent(done)), Verdict::Answered);
    }

    #[test]
    fn a_turn_that_asks_the_user_is_stopped_or_fails_says_so() {
        let worked = || {
            let mut turn = Turn::new(Began::Typed);
            assert_eq!(turn.saw(agent(AgentStatus::Working)), Verdict::Going);
            turn
        };
        assert_eq!(worked().saw(agent(blocked())), Verdict::WaitsOnYou(None));
        assert_eq!(
            worked().saw(agent(AgentStatus::Error { message: None })),
            Verdict::Failed("it says its turn failed".to_owned())
        );
        assert!(matches!(
            worked().saw(agent(AgentStatus::Stopped)),
            Verdict::Failed(_)
        ));
        assert!(matches!(worked().saw(Seen::NoAgent), Verdict::Failed(_)));
        assert!(matches!(
            Turn::new(Began::Typed).saw(Seen::NoTerminal),
            Verdict::Failed(_)
        ));
    }

    #[test]
    fn a_wait_ends_at_once_on_an_agent_at_its_prompt_and_waits_past_an_old_question() {
        let mut idle = Turn::new(Began::Waited);
        assert_eq!(idle.saw(agent(AgentStatus::Idle)), Verdict::Answered);
        let mut stopped = Turn::new(Began::Waited);
        assert_eq!(stopped.saw(agent(AgentStatus::Stopped)), Verdict::Answered);
        let mut asking = Turn::new(Began::Waited);
        assert_eq!(asking.saw(agent(blocked())), Verdict::Going);
        assert_eq!(asking.saw(agent(AgentStatus::Working)), Verdict::Going);
        let done = AgentStatus::Done { message: None };
        assert_eq!(asking.saw(agent(done)), Verdict::Answered);
        assert!(matches!(
            Turn::new(Began::Waited).saw(Seen::NoAgent),
            Verdict::Failed(_)
        ));
    }

    #[test]
    fn an_answer_is_read_past_the_ask_and_an_earlier_one_only_by_a_wait_on_an_idle_agent() {
        let worked = {
            let mut turn = Turn::new(Began::Typed);
            turn.worked();
            turn
        };
        assert_eq!(worked.read(&Verdict::Answered), Read::Settled);
        assert_eq!(worked.read(&Verdict::WaitsOnYou(None)), Read::Past);
        let unstarted = Turn::new(Began::Typed);
        assert_eq!(unstarted.read(&Verdict::Failed(String::new())), Read::Past);
        let waited = Turn::new(Began::Waited);
        assert_eq!(waited.read(&Verdict::Answered), Read::Last);
        let gone = Verdict::Failed("no agent runs in its terminal any more".to_owned());
        assert_eq!(waited.read(&gone), Read::Past);
    }
}

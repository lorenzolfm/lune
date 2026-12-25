use std::fmt;
use std::fs;
use std::io::{self, IsTerminal as _, Read as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use lune_domain::flows::{STEP_TIMEOUT_SECS_DEFAULT, STEP_TIMEOUT_SECS_MAX};
use lune_domain::mux::{OwnMade, TerminalKey};
use lune_domain::projects::{
    ASK_WHY_BYTES_MAX, Argv, AskOutcome, AskState, AskView, Opens, ViewId, WorktreeId,
};
use lune_domain::rows::{self, Project};
use lune_protocol::agent_status::AgentStatus;
use lune_protocol::status::RefusalScope;
use luned::api::open_terminal_request::{AskOpen, Placement};
use luned::api::projects::Held;
use luned::api::update_ask_view_request::{self, FinishTurn, StartTurn};
use luned::api::{
    self, AnswerRequest, OpenTerminalRequest, UpdateAskViewRequest, WaitingRequest, answer_request,
    waiting_response,
};
use luned::mux::own::terminal_here;
use luned::transcripts::{self, LastTurn, SessionId};
use luned::{LocalWatch, Shared, Unasked};
use tokio::time::timeout_at;
use tonic::Code;

use crate::daemon;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Exit {
    WaitsOnYou = 6,
    Failed = 7,
    Unanswered = 8,
}

impl Exit {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        ExitCode::from(exit.code())
    }
}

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

const NO_TRANSCRIPT: &str = "lune finds no transcript of its session, so its answer is unread";

const _: () = assert!(Exit::WaitsOnYou.code() > daemon::NONE_RUNS);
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
    Codex,
}

impl AskHarness {
    const fn program(self) -> &'static str {
        match self {
            AskHarness::Claude => "claude",
            AskHarness::Codex => "codex",
        }
    }

    const fn runs_as(self) -> api::Harness {
        match self {
            AskHarness::Claude => api::Harness::ClaudeCode,
            AskHarness::Codex => api::Harness::Codex,
        }
    }

    fn of_api(harness: api::Harness) -> Option<AskHarness> {
        AskHarness::value_variants()
            .iter()
            .copied()
            .find(|ask| ask.runs_as() == harness)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewHarness {
    Claude { chrome: bool },
    Codex,
}

impl NewHarness {
    fn parse(harness: AskHarness, chrome: bool) -> Result<NewHarness, String> {
        match (harness, chrome) {
            (AskHarness::Claude, chrome) => Ok(NewHarness::Claude { chrome }),
            (AskHarness::Codex, false) => Ok(NewHarness::Codex),
            (AskHarness::Codex, true) => Err("--chrome is only supported with claude".to_owned()),
        }
    }

    const fn harness(self) -> AskHarness {
        match self {
            NewHarness::Claude { .. } => AskHarness::Claude,
            NewHarness::Codex => AskHarness::Codex,
        }
    }

    fn argv(self) -> Result<Argv, String> {
        let mut words = vec![self.harness().program().to_owned()];
        if let NewHarness::Claude { chrome: true } = self {
            words.push("--chrome".to_owned());
        }
        Argv::parse(words)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    Id(NonZeroU32),
    Key(TerminalKey),
}

impl FromStr for Named {
    type Err = String;

    fn from_str(said: &str) -> Result<Named, String> {
        let unread = || {
            format!(
                "{said:?} names no terminal: give the key an ask named it by, as `12@1765000000`, \
                 or its number, as `12`"
            )
        };
        let id = |id: &str| id.parse::<NonZeroU32>().map_err(|_| unread());
        match said.split_once('@') {
            None => id(said).map(Named::Id),
            Some((number, made)) => {
                let made = made.parse::<u64>().map_err(|_| unread())?;
                let made = OwnMade::from_nanos(made);
                Ok(Named::Key(TerminalKey {
                    id: id(number)?,
                    made,
                }))
            }
        }
    }
}

impl Named {
    pub(crate) const fn id(self) -> NonZeroU32 {
        match self {
            Named::Id(id) => id,
            Named::Key(key) => key.id,
        }
    }

    pub(crate) fn names(self, key: TerminalKey) -> bool {
        match self {
            Named::Id(id) => key.id == id,
            Named::Key(named) => key == named,
        }
    }
}

struct KeySaid(TerminalKey);

impl fmt::Display for KeySaid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.0.id, self.0.made.nanos())
    }
}

pub struct Args {
    pub words: Vec<String>,
    pub to: Option<Named>,
    pub chrome: bool,
    pub wait: bool,
    pub keep: bool,
    pub close: Option<Named>,
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ask {
    New {
        target: NewHarness,
        brief: Brief,
        keep: bool,
    },
    More {
        to: Named,
        brief: Brief,
        keep: bool,
    },
    Wait {
        to: Named,
        keep: bool,
    },
    Close {
        to: Named,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Brief(String);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Typing(String);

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

    fn told(&self) -> Typing {
        let told = format!("{}{TOLD}", self.0.trim_end());
        assert!(told.len() <= luned::ANSWER_BYTES_MAX);
        Typing(told)
    }

    fn bare(&self) -> Typing {
        Typing(self.0.clone())
    }

    fn summary(&self) -> String {
        AskView::sanitize_field(&self.0, ASK_WHY_BYTES_MAX, "ask")
    }
}

impl Ask {
    fn read(args: &Args, stdin: impl FnOnce() -> Result<String, String>) -> Result<Ask, String> {
        if let Some(close) = args.close {
            if !args.words.is_empty() {
                return Err("--close takes no brief or harness".to_owned());
            }
            if args.to.is_some() || args.chrome || args.wait || args.keep {
                return Err(
                    "--close cannot be combined with --to, --chrome, --wait, or --keep".to_owned(),
                );
            }
            return Ok(Ask::Close { to: close });
        }
        let brief = |word: Option<&String>| match word {
            Some(word) => Brief::parse(word.clone()),
            None => Brief::parse(stdin()?),
        };
        match (args.to, args.words.as_slice()) {
            (None, []) => Err("say which harness to ask: claude or codex".to_owned()),
            (None, [harness, rest @ ..]) => {
                let harness = AskHarness::from_str(harness, false)
                    .map_err(|_| format!("lune asks claude or codex, not {harness:?}"))?;
                let target = NewHarness::parse(harness, args.chrome)?;
                let brief = match rest {
                    [] => brief(None)?,
                    [said] => brief(Some(said))?,
                    _ => return Err("quote the brief as one word".to_owned()),
                };
                Ok(Ask::New {
                    target,
                    brief,
                    keep: args.keep,
                })
            }
            (Some(to), []) if args.wait => Ok(Ask::Wait {
                to,
                keep: args.keep,
            }),
            (Some(_), [_, ..]) if args.wait => {
                Err("--wait sends nothing: give it no brief".to_owned())
            }
            (Some(to), []) => Ok(Ask::More {
                to,
                brief: brief(None)?,
                keep: args.keep,
            }),
            (Some(to), [said]) => Ok(Ask::More {
                to,
                brief: brief(Some(said))?,
                keep: args.keep,
            }),
            (Some(_), _) => Err("with --to, give the brief alone, quoted as one word".to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Typed,
    Waited,
    Worked,
}

#[derive(Clone, Debug)]
enum Seen {
    Agent(AgentStatus),
    NoAgent,
    NoTerminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Settled,
    Last,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Verdict {
    Answered(Read),
    WaitsOnYou(Option<String>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Going,
    Ended(Verdict),
}

impl Turn {
    const fn started(self) -> bool {
        !matches!(self, Turn::Typed)
    }

    fn saw(&mut self, seen: Seen) -> Step {
        let failed = |why: &str| Step::Ended(Verdict::Failed(why.to_owned()));
        let status = match seen {
            Seen::NoTerminal => return failed("its terminal is gone"),
            Seen::NoAgent if self.started() => {
                return failed("no agent runs in its terminal any more");
            }
            Seen::NoAgent => return Step::Going,
            Seen::Agent(status) => status,
        };
        let said = |message: Option<lune_protocol::program_status::Message>| {
            message.map(|message| message.as_str().to_owned())
        };
        let verdict = match (status, *self) {
            (AgentStatus::Working, _) => {
                *self = Turn::Worked;
                return Step::Going;
            }
            (AgentStatus::Blocked { message, .. }, Turn::Worked) => {
                Verdict::WaitsOnYou(said(message))
            }
            (AgentStatus::Stopped, Turn::Worked) => {
                Verdict::Failed("its turn was stopped before it was done".to_owned())
            }
            (AgentStatus::Idle | AgentStatus::Done { .. }, Turn::Worked) => {
                Verdict::Answered(Read::Settled)
            }
            (AgentStatus::Idle | AgentStatus::Done { .. } | AgentStatus::Stopped, Turn::Waited) => {
                Verdict::Answered(Read::Last)
            }
            (AgentStatus::Error { message }, Turn::Worked | Turn::Waited) => Verdict::Failed(
                said(message).unwrap_or_else(|| "it says its turn failed".to_owned()),
            ),
            (AgentStatus::Shell, Turn::Worked | Turn::Waited) => {
                Verdict::Failed("its agent ended, and a shell runs there".to_owned())
            }
            (AgentStatus::Blocked { .. }, Turn::Typed | Turn::Waited)
            | (
                AgentStatus::Idle
                | AgentStatus::Done { .. }
                | AgentStatus::Error { .. }
                | AgentStatus::Stopped
                | AgentStatus::Shell,
                Turn::Typed,
            )
            | (AgentStatus::Other(_) | AgentStatus::Unreported, _) => return Step::Going,
        };
        Step::Ended(verdict)
    }
}

#[derive(Clone, Debug)]
enum Since {
    Unknown,
    In { session: SessionId, from: u64 },
}

#[derive(Clone, Debug)]
struct Asked {
    harness: AskHarness,
    key: TerminalKey,
    since: Since,
}

enum Unanswered {
    Limit,
    Unstarted(Duration),
    Open(PathBuf),
    LostTrack(String),
}

enum Ended {
    Verdict(Verdict),
    Unanswered(Unanswered),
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
            target,
            brief,
            keep,
        } => asked_anew(&daemon, target, &brief, keep, until),
        Ask::More { to, brief, keep } => tasks.block_on(asked_more(
            &daemon,
            to,
            &brief.bare(),
            brief.summary(),
            keep,
        )),
        Ask::Wait { to, keep } => tasks.block_on(waited_on(&daemon, to, keep)),
        Ask::Close { to } => return tasks.block_on(closed_ask(&daemon, to)),
    };
    let (asked, turn) = match asked {
        Ok(asked) => asked,
        Err(Untyped::Refused(why)) => return refused(&why),
        Err(Untyped::WaitsOnYou(why)) => {
            eprintln!("lune: {why}");
            return Exit::WaitsOnYou.into();
        }
    };
    let ended = tasks.block_on(turn_end(&daemon, &asked, turn, until));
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
    daemon: &Shared,
    target: NewHarness,
    brief: &Brief,
    keep: bool,
    until: Instant,
) -> Result<(Asked, Turn), Untyped> {
    let harness = target.harness();
    let tasks = luned::tasks::shared();
    let here = terminal_here()?.ok_or(
        "lune ask runs in a terminal of lune's, and opens its view in that terminal's worktree",
    )?;
    let projects = tasks.block_on(projects_of(daemon))?;
    let worktree = worktree_of(&projects, here)?;
    let argv = target.argv()?;
    let request = OpenTerminalRequest {
        on: None,
        worktree: worktree.get(),
        placement: Placement::Tab.into(),
        beside_terminal: None,
        opens: Some(Opens::Command(argv).to_api()),
        name: None,
        ask: Some(AskOpen {
            caller: Some(here.into()),
            why: brief.summary(),
            keep,
        }),
    };
    let opened = tasks
        .block_on(daemon.open_terminal(daemon::ASKING, request))
        .map_err(|error| {
            format!(
                "no view opened for {}: {}",
                harness.program(),
                error.said(None)
            )
        })?;
    let view = ViewId::of(opened.view).ok_or_else(|| {
        format!(
            "no view opened for {}: luned returned view 0",
            harness.program()
        )
    })?;
    let opened_key = opened
        .terminal
        .as_ref()
        .ok_or_else(|| {
            format!(
                "no view opened for {}: luned returned no terminal key",
                harness.program()
            )
        })
        .and_then(|key| {
            TerminalKey::of(key)
                .map_err(|why| format!("no view opened for {}: {why}", harness.program()))
        })?;
    let within = READY.min(until.saturating_duration_since(Instant::now()));
    let (agent, key) = match tasks.block_on(ready_in(
        daemon,
        worktree,
        view,
        Some(opened_key),
        harness,
        within,
    )) {
        Ok(ready) => ready,
        Err(error @ Untyped::WaitsOnYou(_)) => {
            let _ = tasks.block_on(finish_ask(daemon, opened_key, AskOutcome::WaitingOnUser));
            return Err(error);
        }
        Err(error @ Untyped::Refused(_)) => {
            let _ = tasks.block_on(finish_ask(daemon, opened_key, AskOutcome::Failed));
            return Err(error);
        }
    };
    if keep {
        eprintln!(
            "lune: {} opened in terminal {}, kept for follow-ups; `--to {}` asks it again, \
             `--close {}` closes it",
            harness.program(),
            key.id,
            KeySaid(key),
            KeySaid(key)
        );
    } else {
        eprintln!(
            "lune: {} opened in terminal {} (`--to {}`); closes once answered unless kept or \
             focused",
            harness.program(),
            key.id,
            KeySaid(key)
        );
    }
    match tasks.block_on(typed(daemon, &agent, harness, key, &brief.told())) {
        Ok(sent) => Ok(sent),
        Err(error @ Untyped::WaitsOnYou(_)) => {
            let _ = tasks.block_on(finish_ask(daemon, key, AskOutcome::WaitingOnUser));
            Err(error)
        }
        Err(error @ Untyped::Refused(_)) => {
            let _ = tasks.block_on(finish_ask(daemon, key, AskOutcome::Failed));
            Err(error)
        }
    }
}

async fn asked_more(
    daemon: &Shared,
    to: Named,
    typing: &Typing,
    why: String,
    keep: bool,
) -> Result<(Asked, Turn), Untyped> {
    let (agent, key) = agent_in(daemon, to).await?;
    let harness = harness_of(&agent, key)?;
    if AgentStatus::of_api(&agent) == AgentStatus::Working {
        return Err(Untyped::Refused(format!(
            "terminal {} is busy: `lune ask --to {} --wait` waits for its turn to end",
            key.id,
            KeySaid(key)
        )));
    }
    start_ask_turn(daemon, key, keep, Some(why)).await;
    match typed(daemon, &agent, harness, key, typing).await {
        Ok(sent) => Ok(sent),
        Err(error @ Untyped::WaitsOnYou(_)) => {
            let _ = finish_ask(daemon, key, AskOutcome::WaitingOnUser).await;
            Err(error)
        }
        Err(error @ Untyped::Refused(_)) => {
            let _ = finish_ask(daemon, key, AskOutcome::Failed).await;
            Err(error)
        }
    }
}

async fn waited_on(daemon: &Shared, to: Named, keep: bool) -> Result<(Asked, Turn), Untyped> {
    let (agent, key) = agent_in(daemon, to).await?;
    let harness = harness_of(&agent, key)?;
    let since = since_of(harness, session_of(&agent))?;
    start_ask_turn(daemon, key, keep, None).await;
    let asked = Asked {
        harness,
        key,
        since,
    };
    Ok((asked, Turn::Waited))
}

async fn closed_ask(daemon: &Shared, to: Named) -> ExitCode {
    let projects = match projects_of(daemon).await {
        Ok(projects) => projects,
        Err(why) => return refused(&why),
    };
    let key = match terminal_in(&projects, to) {
        Ok(key) => key,
        Err(why) => return refused(&why),
    };
    let request = UpdateAskViewRequest {
        on: None,
        terminal: Some(key.into()),
        action: Some(update_ask_view_request::Action::Close(())),
    };
    match daemon.update_ask_view(daemon::ASKING, request).await {
        Ok(response) => {
            if response.closed {
                eprintln!("lune: closed ask view in terminal {}", key.id);
            } else {
                eprintln!(
                    "lune: terminal {} was taken over by the user, so it stays open",
                    key.id
                );
            }
            ExitCode::SUCCESS
        }
        Err(Unasked::Asked(status)) if status.code() == Code::Unimplemented => {
            refused("luned is older than `lune ask --close`; run `lune update`")
        }
        Err(error) => refused(&error.said(None)),
    }
}

fn terminal_in(projects: &[Project], to: Named) -> Result<TerminalKey, String> {
    let mut same_id = false;
    for key in projects
        .iter()
        .flat_map(Project::worktrees)
        .flat_map(rows::Worktree::terminals)
        .filter_map(rows::Terminal::key)
    {
        if to.names(key) {
            return Ok(key);
        }
        same_id |= key.id == to.id();
    }
    let id = to.id();
    Err(if same_id {
        format!("terminal {id} was made again since that ask, so lune does not close it")
    } else {
        format!("terminal {id} is not open")
    })
}

async fn start_ask_turn(daemon: &Shared, key: TerminalKey, keep: bool, why: Option<String>) {
    let request = UpdateAskViewRequest {
        on: None,
        terminal: Some(key.into()),
        action: Some(update_ask_view_request::Action::StartTurn(StartTurn {
            keep,
            why,
        })),
    };
    match daemon.update_ask_view(daemon::ASKING, request).await {
        Ok(_) => {}
        Err(Unasked::Asked(status)) if status.code() == Code::Unimplemented => {}
        Err(error) => {
            eprintln!(
                "lune: could not update ask view state for terminal {}: {}",
                key.id,
                error.said(None)
            );
        }
    }
}

async fn mark_prompt_sent(daemon: &Shared, key: TerminalKey) {
    let request = UpdateAskViewRequest {
        on: None,
        terminal: Some(key.into()),
        action: Some(update_ask_view_request::Action::PromptSent(())),
    };
    match daemon.update_ask_view(daemon::ASKING, request).await {
        Ok(_) => {}
        Err(Unasked::Asked(status)) if status.code() == Code::Unimplemented => {}
        Err(error) => {
            eprintln!(
                "lune: could not record ask prompt for terminal {}: {}",
                key.id,
                error.said(None)
            );
        }
    }
}

enum AskFinish {
    Closing { secs: u32 },
    Kept,
    TakenOver,
    Other,
    NotAnAsk,
    Unsupported,
}

async fn finish_ask(daemon: &Shared, key: TerminalKey, outcome: AskOutcome) -> AskFinish {
    let request = UpdateAskViewRequest {
        on: None,
        terminal: Some(key.into()),
        action: Some(update_ask_view_request::Action::FinishTurn(FinishTurn {
            outcome: outcome.to_api().into(),
        })),
    };
    let response = match daemon.update_ask_view(daemon::ASKING, request).await {
        Ok(response) => response,
        Err(Unasked::Asked(status)) if status.code() == Code::Unimplemented => {
            return AskFinish::Unsupported;
        }
        Err(Unasked::Asked(status))
            if status.code() == Code::FailedPrecondition && outcome != AskOutcome::Answered =>
        {
            return AskFinish::Other;
        }
        Err(error) => {
            eprintln!(
                "lune: could not update ask view state for terminal {}: {}",
                key.id,
                error.said(None)
            );
            return AskFinish::Other;
        }
    };
    let Some(info) = response.ask else {
        return AskFinish::NotAnAsk;
    };
    let ask = match AskView::of_api(&info) {
        Ok(ask) => ask,
        Err(why) => {
            eprintln!(
                "lune: luned returned invalid ask view state for terminal {}: {why}",
                key.id
            );
            return AskFinish::Other;
        }
    };
    match ask.state() {
        AskState::Closing => AskFinish::Closing {
            secs: response.close_in_secs.unwrap_or(5),
        },
        AskState::Kept => AskFinish::Kept,
        AskState::TakenOver => AskFinish::TakenOver,
        AskState::Running { .. }
        | AskState::WaitingOnUser { .. }
        | AskState::Failed { .. }
        | AskState::Unanswered { .. } => AskFinish::Other,
    }
}

fn since_of(harness: AskHarness, session: Option<SessionId>) -> Result<Since, String> {
    let Some(session) = session else {
        return Ok(Since::Unknown);
    };
    let Some(path) = transcript_of(harness, &session) else {
        return Ok(Since::In { session, from: 0 });
    };
    let metadata = fs::metadata(&path);
    let metadata = metadata.map_err(|error| format!("{} is unread: {error}", path.display()))?;
    Ok(Since::In {
        session,
        from: metadata.len(),
    })
}

fn harness_of(agent: &api::Agent, key: TerminalKey) -> Result<AskHarness, String> {
    let runs = agent.runs_in();
    AskHarness::of_api(runs).ok_or_else(|| {
        let name = agent.custom_harness_name().unwrap_or(runs.as_str_name());
        format!(
            "terminal {} runs {name}, which lune ask does not type into",
            key.id,
        )
    })
}

async fn agent_in(daemon: &Shared, to: Named) -> Result<(api::Agent, TerminalKey), Untyped> {
    let listed = daemon
        .list_agents(daemon::ASKING)
        .await
        .map_err(|error| error.said(None))?;
    let mut same_id = false;
    for agent in listed.agents {
        let Some(key) = keyed(&agent) else {
            continue;
        };
        if to.names(key) {
            return Ok((agent, key));
        }
        same_id |= key.id == to.id();
    }
    let id = to.id();
    Err(Untyped::Refused(if same_id {
        format!(
            "terminal {id} was made again since that ask, and runs another agent: lune does not \
             type into it"
        )
    } else {
        format!("terminal {id} runs no agent luned knows")
    }))
}

async fn projects_of(daemon: &Shared) -> Result<Vec<Project>, String> {
    let host = daemon
        .snapshot(daemon::ASKING, LocalWatch::Client)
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
    initial_key: Option<TerminalKey>,
    harness: AskHarness,
    within: Duration,
) -> Result<(api::Agent, TerminalKey), Untyped> {
    let program = harness.program();
    let until = Instant::now() + within;
    let mut watching = daemon
        .watching(daemon::ASKING, LocalWatch::Client)
        .map_err(|unsent| unsent.to_string())?;
    let mut seated: Option<TerminalKey> = initial_key;
    for _ in 0..WATCHES_MAX {
        let Ok(watched) = timeout_at(until.into(), watching.next()).await else {
            let secs = within.as_secs();
            return Err(match seated {
                Some(key) if within < READY => Untyped::WaitsOnYou(format!(
                    "{program} in terminal {} was not at its prompt within the {secs}s \
                     --timeout-secs left it: once it is at its prompt, `lune ask --to {}` gives \
                     it the brief",
                    key.id,
                    KeySaid(key)
                )),
                Some(key) => Untyped::WaitsOnYou(format!(
                    "{program} in terminal {} was not at its prompt within {secs}s, and may \
                     wait on the user there, as on a first-run dialog: once it is at its \
                     prompt, `lune ask --to {}` gives it the brief",
                    key.id,
                    KeySaid(key)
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
        seated = Some(key);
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
    typing: &Typing,
) -> Result<(Asked, Turn), Untyped> {
    let since = since_of(harness, session_of(agent))?;
    let id = key.id;
    let to = KeySaid(key);
    for _ in 0..TYPINGS_MAX {
        let terminal = Some(api::TerminalKey::from(key));
        let waiting = daemon
            .waiting(daemon::ASKING, WaitingRequest { on: None, terminal })
            .await
            .map_err(|error| error.said(None))?;
        match waiting.asks {
            Some(waiting_response::Asks::Words(())) => {}
            Some(waiting_response::Asks::Menu(menu)) => {
                let choices = menu.choices.join(", ");
                return Err(Untyped::WaitsOnYou(format!(
                    "terminal {id} shows a menu ({choices}), so the brief was not typed: \
                     once the user is past it, `lune ask --to {to}` gives it the brief"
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
            answer: Some(answer_request::Answer::Text(typing.0.clone())),
        };
        match daemon.answer(daemon::ASKING, request).await {
            Ok(()) => {
                mark_prompt_sent(daemon, key).await;
                let asked = Asked {
                    harness,
                    key,
                    since,
                };
                return Ok((asked, Turn::Typed));
            }
            Err(Unasked::Asked(status)) if status.code() == Code::Aborted => {
                tokio::time::sleep(TYPING_PAUSE).await;
            }
            Err(Unasked::Asked(status))
                if RefusalScope::Changes.is_refusal_i32(status.code() as i32) =>
            {
                let why = status.message();
                return Err(Untyped::Refused(format!(
                    "terminal {id} refused the brief: {why}"
                )));
            }
            Err(error @ Unasked::Unsent(_)) => {
                return Err(Untyped::Refused(format!(
                    "the brief was not sent to terminal {id}: {}",
                    error.said(None)
                )));
            }
            Err(error @ Unasked::Asked(_)) => {
                return Err(Untyped::WaitsOnYou(format!(
                    "terminal {id} may hold the brief, typed and left unsent, or be at work on \
                     it: {}. Once the user has seen to it, `lune ask --to {to} --wait` waits \
                     for its answer",
                    error.said(None)
                )));
            }
        }
    }
    Err(Untyped::Refused(format!(
        "terminal {id}'s screen changed each of {TYPINGS_MAX} times lune went to type"
    )))
}

async fn turn_end(daemon: &Shared, asked: &Asked, mut turn: Turn, until: Instant) -> Ended {
    let lost = |why: String| Ended::Unanswered(Unanswered::LostTrack(why));
    let began = Instant::now();
    let starting = began + STARTING;
    let mut found = Found::default();
    let mut watching = match daemon.watching(daemon::ASKING, LocalWatch::Client) {
        Ok(watching) => watching,
        Err(unsent) => return lost(unsent.to_string()),
    };
    for _ in 0..WATCHES_MAX {
        let deadline = if turn.started() {
            until
        } else {
            starting.min(until)
        };
        let Ok(watched) = timeout_at(deadline.into(), watching.next()).await else {
            return Ended::Unanswered(if turn.started() {
                Unanswered::Limit
            } else {
                Unanswered::Unstarted(deadline.saturating_duration_since(began))
            });
        };
        let host = match watched {
            Ok(watched) => watched.host,
            Err(error) => return lost(format!("luned's host is unread: {error}")),
        };
        let seen = match seen_in(&host, asked.key) {
            Ok(seen) => seen,
            Err(why) => return lost(why),
        };
        if turn == Turn::Typed && answered_past(&host, asked, &mut found) {
            turn = Turn::Worked;
        }
        match turn.saw(seen) {
            Step::Going => {}
            Step::Ended(verdict) => return Ended::Verdict(verdict),
        }
    }
    lost(format!(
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

fn transcript_of(harness: AskHarness, session: &SessionId) -> Option<PathBuf> {
    match harness {
        AskHarness::Claude => {
            let projects = luned::claude_folder()?.join("projects");
            transcripts::find(&projects, session)
        }
        AskHarness::Codex => {
            let codex = luned::codex_folder()?;
            transcripts::find_codex(&codex, session)
        }
    }
}

struct Transcript {
    harness: AskHarness,
    path: PathBuf,
    from: u64,
}

#[derive(Default)]
struct Found {
    known: Option<(SessionId, PathBuf)>,
}

impl Found {
    fn path(&mut self, harness: AskHarness, session: &SessionId) -> Option<PathBuf> {
        if let Some((known, path)) = &self.known
            && known == session
        {
            return Some(path.clone());
        }
        let path = transcript_of(harness, session)?;
        self.known = Some((session.clone(), path.clone()));
        Some(path)
    }
}

impl Since {
    fn session(&self) -> Option<&SessionId> {
        match self {
            Since::Unknown => None,
            Since::In { session, .. } => Some(session),
        }
    }

    fn offset_in(&self, session: &SessionId) -> u64 {
        match self {
            Since::In {
                session: known,
                from,
            } if known == session => *from,
            Since::In { .. } | Since::Unknown => 0,
        }
    }
}

impl Asked {
    fn transcript(&self, agent: Option<&api::Agent>, found: &mut Found) -> Option<Transcript> {
        let session = agent
            .and_then(session_of)
            .or_else(|| self.since.session().cloned())?;
        let from = self.since.offset_in(&session);
        let path = found.path(self.harness, &session)?;
        Some(Transcript {
            harness: self.harness,
            path,
            from,
        })
    }
}

impl Transcript {
    fn unread(&self, error: &io::Error) -> String {
        format!("{} is unread: {error}", self.path.display())
    }

    fn said(&self) -> Result<Option<String>, String> {
        match self.harness {
            AskHarness::Claude => transcripts::said_after(&self.path, self.from, SAID_CHARS_MAX),
            AskHarness::Codex => {
                transcripts::codex_said_after(&self.path, self.from, SAID_CHARS_MAX)
            }
        }
        .map_err(|error| self.unread(&error))
    }

    fn settled(&self) -> Result<bool, String> {
        for _ in 0..SETTLE_READS_MAX {
            let ended = match self.harness {
                AskHarness::Claude => transcripts::claude_turn_ended_after(&self.path, self.from),
                AskHarness::Codex => transcripts::codex_turn_ended_after(&self.path, self.from),
            };
            if ended.map_err(|error| self.unread(&error))? {
                return Ok(true);
            }
            thread::sleep(SETTLE_READ_PAUSE);
        }
        Ok(false)
    }

    fn last_turn(&self) -> Result<LastTurn, String> {
        for _ in 0..SETTLE_READS_MAX {
            let last = match self.harness {
                AskHarness::Claude => transcripts::claude_last_turn(&self.path, SAID_CHARS_MAX),
                AskHarness::Codex => transcripts::codex_last_turn(&self.path, SAID_CHARS_MAX),
            };
            match last.map_err(|error| self.unread(&error))? {
                LastTurn::Open => thread::sleep(SETTLE_READ_PAUSE),
                last @ (LastTurn::Ended(_) | LastTurn::Interrupted | LastTurn::Unasked) => {
                    return Ok(last);
                }
            }
        }
        Ok(LastTurn::Open)
    }
}

fn transcript_now(daemon: &Shared, asked: &Asked) -> Option<Transcript> {
    let tasks = luned::tasks::shared();
    let listed = match tasks.block_on(daemon.list_agents(daemon::ASKING)) {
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
    asked.transcript(agent, &mut Found::default())
}

fn said_past(transcript: &Transcript) -> Option<String> {
    transcript.said().unwrap_or_else(|why| {
        eprintln!("lune: {why}");
        None
    })
}

fn said_settled(transcript: &Transcript) -> Option<String> {
    match transcript.settled() {
        Ok(true) => {}
        Ok(false) => {
            let path = transcript.path.display();
            eprintln!("lune: {path} holds no end of the turn yet, so its answer may be cut");
        }
        Err(why) => eprintln!("lune: {why}, so the answer may be cut"),
    }
    said_past(transcript)
}

fn unread() -> (Option<String>, Ended) {
    (
        None,
        Ended::Verdict(Verdict::Failed(NO_TRANSCRIPT.to_owned())),
    )
}

fn said_last(transcript: Option<&Transcript>) -> (Option<String>, Ended) {
    let failed = |why: String| (None, Ended::Verdict(Verdict::Failed(why)));
    let Some(transcript) = transcript else {
        return unread();
    };
    match transcript.last_turn() {
        Ok(LastTurn::Ended(said)) => (said, Ended::Verdict(Verdict::Answered(Read::Last))),
        Ok(LastTurn::Interrupted) => failed("its last turn was stopped before it was done".into()),
        Ok(LastTurn::Open) => (
            None,
            Ended::Unanswered(Unanswered::Open(transcript.path.clone())),
        ),
        Ok(LastTurn::Unasked) => failed("it was asked nothing yet".into()),
        Err(why) => failed(why),
    }
}

fn said_in(transcript: Option<&Transcript>, ended: Ended) -> (Option<String>, Ended) {
    match ended {
        Ended::Verdict(Verdict::Answered(Read::Settled)) => match transcript {
            Some(transcript) => (
                said_settled(transcript),
                Ended::Verdict(Verdict::Answered(Read::Settled)),
            ),
            None => unread(),
        },
        Ended::Verdict(Verdict::Answered(Read::Last)) => said_last(transcript),
        Ended::Verdict(verdict @ (Verdict::WaitsOnYou(_) | Verdict::Failed(_))) => {
            (transcript.and_then(said_past), Ended::Verdict(verdict))
        }
        ended @ Ended::Unanswered(_) => (None, ended),
    }
}

fn said_back(daemon: &Shared, asked: &Asked, ended: Ended, limit: Duration) -> ExitCode {
    let program = asked.harness.program();
    let id = asked.key.id;
    let to = KeySaid(asked.key);
    let tasks = luned::tasks::shared();
    let transcript = match &ended {
        Ended::Verdict(_) => transcript_now(daemon, asked),
        Ended::Unanswered(_) => None,
    };
    let (said, ended) = said_in(transcript.as_ref(), ended);
    if let Some(said) = &said {
        println!("{said}");
    }
    let verdict = match ended {
        Ended::Verdict(verdict) => verdict,
        Ended::Unanswered(unanswered) => {
            let _ = tasks.block_on(finish_ask(daemon, asked.key, AskOutcome::Unanswered));
            let why = match unanswered {
                Unanswered::Limit => format!(
                    "no answer within {}s, and {program} still works in terminal {id}",
                    limit.as_secs()
                ),
                Unanswered::Unstarted(within) => format!(
                    "{program} in terminal {id} was not seen to start on the brief within {}s, \
                     and may yet",
                    within.as_secs()
                ),
                Unanswered::Open(path) => format!(
                    "{program} in terminal {id} rests, and its last turn has no end in {} yet",
                    path.display()
                ),
                Unanswered::LostTrack(why) => {
                    format!("lune lost track of {program} in terminal {id}: {why}")
                }
            };
            eprintln!("lune: {why}: `lune ask --to {to} --wait` waits on for its answer");
            return Exit::Unanswered.into();
        }
    };
    match verdict {
        Verdict::Answered(_) => {
            if said.is_none() {
                eprintln!("lune: {program} in terminal {id} ended its turn, and said nothing");
            }
            let finished = tasks.block_on(finish_ask(daemon, asked.key, AskOutcome::Answered));
            match finished {
                AskFinish::Closing { secs } => {
                    let trace = transcript.as_ref().map_or_else(String::new, |t| {
                        format!("; transcript stays at {}", t.path.display())
                    });
                    eprintln!(
                        "lune: {program} answered in terminal {id}; closing view in {secs}s{trace}"
                    );
                }
                AskFinish::Kept => {
                    eprintln!(
                        "lune: {program} answered in terminal {id} (kept); `lune ask --to {to} \
                         \"…\"` asks it more, `lune ask --close {to}` closes it"
                    );
                }
                AskFinish::TakenOver => {
                    eprintln!(
                        "lune: {program} answered in terminal {id}; view stays open because the \
                         user took it over"
                    );
                }
                AskFinish::Other | AskFinish::NotAnAsk | AskFinish::Unsupported => {
                    eprintln!(
                        "lune: {program} answered in terminal {id}; `lune ask --to {to} \"…\"` \
                         asks it more"
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Verdict::WaitsOnYou(message) => {
            let _ = tasks.block_on(finish_ask(daemon, asked.key, AskOutcome::WaitingOnUser));
            let message = message.map_or_else(String::new, |it| format!(": {it}"));
            eprintln!(
                "lune: {program} in terminal {id} waits on the user{message}; once they are \
                 past that, `lune ask --to {to} --wait` waits for its answer"
            );
            Exit::WaitsOnYou.into()
        }
        Verdict::Failed(why) => {
            let _ = tasks.block_on(finish_ask(daemon, asked.key, AskOutcome::Failed));
            eprintln!("lune: {program} in terminal {id} failed: {why}");
            Exit::Failed.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str], to: Option<u32>, wait: bool) -> Args {
        Args {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            to: to.and_then(NonZeroU32::new).map(Named::Id),
            chrome: false,
            wait,
            keep: false,
            close: None,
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
        let new = |target: NewHarness, text: &str, keep: bool| Ask::New {
            target,
            brief: brief(text),
            keep,
        };
        assert_eq!(
            read(&["claude", "look"], None, false),
            Ok(new(NewHarness::Claude { chrome: false }, "look", false))
        );
        assert_eq!(
            read(&["codex", "look"], None, false),
            Ok(new(NewHarness::Codex, "look", false))
        );
        assert_eq!(
            read(&["claude"], None, false),
            Ok(new(
                NewHarness::Claude { chrome: false },
                "from stdin",
                false
            ))
        );
        assert_eq!(
            read(&["codex"], None, false),
            Ok(new(NewHarness::Codex, "from stdin", false))
        );
        let mut claude_chrome = args(&["claude", "look"], None, false);
        claude_chrome.chrome = true;
        claude_chrome.keep = true;
        assert_eq!(
            Ask::read(&claude_chrome, || Ok("from stdin".to_owned())),
            Ok(new(NewHarness::Claude { chrome: true }, "look", true))
        );
        let mut codex_chrome = args(&["codex", "look"], None, false);
        codex_chrome.chrome = true;
        assert!(Ask::read(&codex_chrome, || Ok("from stdin".to_owned())).is_err());
        assert!(NewHarness::Claude { chrome: true }.argv().is_ok());
        assert!(NewHarness::Codex.argv().is_ok());
        assert_eq!(
            AskHarness::of_api(api::Harness::Codex),
            Some(AskHarness::Codex)
        );
        assert!(read(&[], None, false).is_err());
        assert!(read(&["agy", "look"], None, false).is_err());
        assert!(read(&["claude", "a", "b"], None, false).is_err());
        assert!(read(&["claude", "  \n"], None, false).is_err());
    }

    #[test]
    fn a_follow_up_names_a_terminal_and_a_wait_sends_nothing() {
        let to = Named::Id(NonZeroU32::new(7).unwrap());
        assert_eq!(
            read(&["more"], Some(7), false),
            Ok(Ask::More {
                to,
                brief: brief("more"),
                keep: false,
            })
        );
        assert_eq!(
            read(&[], Some(7), false),
            Ok(Ask::More {
                to,
                brief: brief("from stdin"),
                keep: false,
            })
        );
        assert_eq!(read(&[], Some(7), true), Ok(Ask::Wait { to, keep: false }));
        let mut wait_keep = args(&[], Some(7), true);
        wait_keep.keep = true;
        assert_eq!(
            Ask::read(&wait_keep, || Ok("from stdin".to_owned())),
            Ok(Ask::Wait { to, keep: true })
        );
        assert!(read(&["more"], Some(7), true).is_err());
        assert!(read(&["claude", "more"], Some(7), false).is_err());
    }

    #[test]
    fn close_takes_only_a_terminal_key_and_refuses_other_flags_or_words() {
        let to = Named::Id(NonZeroU32::new(9).unwrap());
        let mut close_args = args(&[], None, false);
        close_args.close = Some(to);
        assert_eq!(
            Ask::read(&close_args, || Ok("ignored".to_owned())),
            Ok(Ask::Close { to })
        );
        let mut with_words = args(&["claude"], None, false);
        with_words.close = Some(to);
        assert!(Ask::read(&with_words, || Ok("ignored".to_owned())).is_err());
        let mut with_keep = args(&[], None, false);
        with_keep.close = Some(to);
        with_keep.keep = true;
        assert!(Ask::read(&with_keep, || Ok("ignored".to_owned())).is_err());
        let mut with_to = args(&[], Some(9), false);
        with_to.close = Some(to);
        assert!(Ask::read(&with_to, || Ok("ignored".to_owned())).is_err());
    }

    #[test]
    fn brief_summary_takes_the_first_non_empty_line_and_bounds_it() {
        let multi = Brief("\n  Open pricing page  \nSecond line".to_owned());
        assert_eq!(multi.summary(), "Open pricing page");
        let long = Brief("x".repeat(ASK_WHY_BYTES_MAX + 40));
        assert!(long.summary().len() <= ASK_WHY_BYTES_MAX);
        assert!(long.summary().ends_with('…'));
    }

    #[test]
    fn a_terminal_is_named_by_the_key_an_ask_says_or_by_its_number() {
        let key = TerminalKey {
            id: NonZeroU32::new(12).unwrap(),
            made: OwnMade::from_nanos(1_765_000_000_123),
        };
        let said = KeySaid(key).to_string();
        assert_eq!(said, "12@1765000000123");
        assert_eq!(said.parse(), Ok(Named::Key(key)));
        assert_eq!("12".parse(), Ok(Named::Id(key.id)));
        let remade = TerminalKey {
            made: OwnMade::from_nanos(1_765_000_000_124),
            ..key
        };
        assert!(Named::Key(key).names(key));
        assert!(!Named::Key(key).names(remade));
        assert!(Named::Id(key.id).names(remade));
        for unread in ["", "0", "x", "12@", "@5", "12@x", "0@5", "-1"] {
            assert!(unread.parse::<Named>().is_err(), "{unread:?}");
        }
    }

    #[test]
    fn a_brief_over_what_luned_types_is_refused() {
        assert!(Brief::parse("a".repeat(BRIEF_BYTES_MAX)).is_ok());
        assert!(Brief::parse("a".repeat(BRIEF_BYTES_MAX + 1)).is_err());
        let Typing(told) = Brief::parse("a".repeat(BRIEF_BYTES_MAX)).unwrap().told();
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

    fn ended(verdict: Verdict) -> Step {
        Step::Ended(verdict)
    }

    #[test]
    fn a_typed_turn_ends_only_once_it_worked() {
        let mut turn = Turn::Typed;
        assert_eq!(turn.saw(Seen::NoAgent), Step::Going);
        assert_eq!(turn.saw(agent(AgentStatus::Idle)), Step::Going);
        assert_eq!(turn.saw(agent(AgentStatus::Stopped)), Step::Going);
        let error = AgentStatus::Error { message: None };
        assert_eq!(turn.saw(agent(error)), Step::Going);
        assert_eq!(turn.saw(agent(blocked())), Step::Going);
        assert_eq!(turn.saw(agent(AgentStatus::Working)), Step::Going);
        assert_eq!(turn, Turn::Worked);
        let done = AgentStatus::Done { message: None };
        assert_eq!(
            turn.saw(agent(done)),
            ended(Verdict::Answered(Read::Settled))
        );
    }

    #[test]
    fn a_turn_that_asks_the_user_is_stopped_or_fails_says_so() {
        let worked = || {
            let mut turn = Turn::Typed;
            assert_eq!(turn.saw(agent(AgentStatus::Working)), Step::Going);
            turn
        };
        assert_eq!(
            worked().saw(agent(blocked())),
            ended(Verdict::WaitsOnYou(None))
        );
        assert_eq!(
            worked().saw(agent(AgentStatus::Error { message: None })),
            ended(Verdict::Failed("it says its turn failed".to_owned()))
        );
        assert!(matches!(
            worked().saw(agent(AgentStatus::Stopped)),
            Step::Ended(Verdict::Failed(_))
        ));
        assert!(matches!(
            worked().saw(Seen::NoAgent),
            Step::Ended(Verdict::Failed(_))
        ));
        assert!(matches!(
            Turn::Typed.saw(Seen::NoTerminal),
            Step::Ended(Verdict::Failed(_))
        ));
    }

    #[test]
    fn a_wait_on_an_agent_at_rest_reads_its_last_turn_and_waits_past_an_old_question() {
        let last = ended(Verdict::Answered(Read::Last));
        assert_eq!(Turn::Waited.saw(agent(AgentStatus::Idle)), last);
        assert_eq!(Turn::Waited.saw(agent(AgentStatus::Stopped)), last);
        let mut asking = Turn::Waited;
        assert_eq!(asking.saw(agent(blocked())), Step::Going);
        assert_eq!(asking.saw(agent(AgentStatus::Working)), Step::Going);
        let done = AgentStatus::Done { message: None };
        assert_eq!(
            asking.saw(agent(done)),
            ended(Verdict::Answered(Read::Settled))
        );
        assert!(matches!(
            Turn::Waited.saw(Seen::NoAgent),
            Step::Ended(Verdict::Failed(_))
        ));
    }

    #[test]
    fn an_answer_with_no_transcript_to_read_it_from_fails() {
        for read in [Read::Settled, Read::Last] {
            let (said, ended) = said_in(None, Ended::Verdict(Verdict::Answered(read)));
            assert_eq!(said, None);
            assert!(matches!(
                ended,
                Ended::Verdict(Verdict::Failed(why)) if why == NO_TRANSCRIPT
            ));
        }
    }

    #[test]
    fn a_session_known_at_the_ask_is_read_past_its_offset_and_another_from_its_start() {
        let session = SessionId::parse("5f0c5a3e-1b2d-4c6e-9f00-0123456789ab").unwrap();
        let other = SessionId::parse("6f0c5a3e-1b2d-4c6e-9f00-0123456789ab").unwrap();
        let since = Since::In {
            session: session.clone(),
            from: 40,
        };
        assert_eq!(since.offset_in(&session), 40);
        assert_eq!(since.offset_in(&other), 0);
        assert_eq!(Since::Unknown.offset_in(&session), 0);
        assert_eq!(since.session(), Some(&session));
        assert_eq!(Since::Unknown.session(), None);
    }
}

use std::future::Future;
use std::num::NonZeroUsize;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use luned::api::{
    JournalEvent, JournalRequest, JournalResponse, ListNeedsRequest, ListNeedsResponse, Need,
    NeedDoneRequest, NeedYouRequest, NoteJournalRequest, On,
};
use luned::journal::{Kind, READ_MAX};
use luned::{ASKED_MAX, Destination, Shared};
use serde::Serialize;
use tokio::task::JoinSet;

use crate::commands::causes;
use crate::daemon;
use crate::forward_cli;

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: u64 = 24 * SECONDS_PER_HOUR;
const SECONDS_PER_WEEK: u64 = 7 * SECONDS_PER_DAY;
const SINCE_SECS_MAX: u64 = 100 * 366 * SECONDS_PER_DAY;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    Ago(Duration),
    At(SystemTime),
}

impl Since {
    fn at(self, now: SystemTime) -> SystemTime {
        match self {
            Since::Ago(ago) => now
                .checked_sub(ago)
                .filter(|at| *at >= SystemTime::UNIX_EPOCH)
                .unwrap_or(SystemTime::UNIX_EPOCH),
            Since::At(at) => at,
        }
    }
}

pub fn since(spelled: &str) -> Result<Since, String> {
    let spelled = spelled.trim();
    if let Some(ago) = duration(spelled) {
        return Ok(Since::Ago(ago));
    }
    let at = luned::journal::parse_at(spelled)
        .or_else(|| lune_protocol::telemetry::parse_rfc3339_utc(spelled))
        .or_else(|| luned::checks::parse_rfc3339_offset(spelled));
    at.map(Since::At).ok_or_else(|| {
        format!(
            "{spelled:?} is neither a span like 30m, 2h, 1d or 1h30m, nor a time like \
             2026-12-13T01:00:00Z"
        )
    })
}

fn duration(spelled: &str) -> Option<Duration> {
    if spelled.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    let mut number: Option<u64> = None;
    for character in spelled.chars() {
        if let Some(digit) = character.to_digit(10) {
            let so_far = number.unwrap_or(0);
            number = Some(so_far.checked_mul(10)?.checked_add(u64::from(digit))?);
            continue;
        }
        let unit = match character {
            's' => 1,
            'm' => SECONDS_PER_MINUTE,
            'h' => SECONDS_PER_HOUR,
            'd' => SECONDS_PER_DAY,
            'w' => SECONDS_PER_WEEK,
            _ => return None,
        };
        total = total.checked_add(number.take()?.checked_mul(unit)?)?;
    }
    if number.is_some() || total > SINCE_SECS_MAX {
        return None;
    }
    Some(Duration::from_secs(total))
}

#[derive(clap::Subcommand)]
pub enum Write {
    #[command(
        about = "Write an orchestrator_note event for the project of the folder this runs in \
                 (main elsewhere): what a pass started, resumed, filed, landed and is blocked on"
    )]
    Note {
        #[arg(allow_hyphen_values = true, help = "The note, at most 1024 bytes")]
        text: String,
    },
}

pub enum Needs {
    Open { what: String, action: String },
    Done { id: u32, on: Option<Destination> },
    List { json: bool, on: Option<Destination> },
}

fn here() -> Result<String, String> {
    let here = std::env::current_dir().map_err(|error| format!("no folder to run in: {error}"))?;
    here.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{} is not UTF-8", here.display()))
}

fn reached<T>(
    folder: &Path,
    asking: impl AsyncFnOnce(Shared) -> Result<T, String>,
) -> Result<T, ExitCode> {
    let tasks = luned::tasks::shared();
    let daemon = tasks
        .block_on(daemon::running(folder))
        .map_err(|unreached| {
            eprintln!("lune: {unreached}");
            unreached.exit_code()
        })?;
    tasks.block_on(asking(daemon)).map_err(|why| {
        eprintln!("lune: {why}");
        ExitCode::FAILURE
    })
}

pub fn note(text: &str, folder: &Path) -> ExitCode {
    let here = match here() {
        Ok(here) => here,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let request = NoteJournalRequest {
        folder: here,
        text: text.to_owned(),
    };
    let noted = reached(folder, async |daemon: Shared| {
        let answer = daemon.note_journal(daemon::ASKING, request).await;
        answer.map_err(|error| causes(&error))
    });
    match noted {
        Ok(answer) => {
            println!("noted for {}", answer.project);
            ExitCode::SUCCESS
        }
        Err(code) => code,
    }
}

pub fn needs(asked: &Needs, folder: &Path) -> ExitCode {
    match asked {
        Needs::Open { what, action } => {
            let here = match here() {
                Ok(here) => here,
                Err(why) => {
                    eprintln!("lune: {why}");
                    return ExitCode::FAILURE;
                }
            };
            let request = NeedYouRequest {
                folder: here,
                what: what.clone(),
                action: action.clone(),
            };
            let opened = reached(folder, async |daemon: Shared| {
                let answer = daemon.need_you(daemon::ASKING, request).await;
                answer.map_err(|error| causes(&error))
            });
            match opened {
                Ok(answer) => {
                    let need = answer.need.unwrap_or_default();
                    let said = if answer.opened {
                        "opened and said aloud"
                    } else {
                        "already open: not said again"
                    };
                    println!("need {} ({}): {said}", need.id, need.project);
                    ExitCode::SUCCESS
                }
                Err(code) => code,
            }
        }
        Needs::Done { id, on } => {
            let request = NeedDoneRequest {
                id: *id,
                on: on.as_ref().map(|destination| On {
                    destination: destination.as_str().to_owned(),
                }),
            };
            let done = reached(folder, async |daemon: Shared| {
                let answer = daemon.need_done(daemon::ASKING, request).await;
                answer.map_err(|error| causes(&error))
            });
            match done {
                Ok(answer) => {
                    let need = answer.need.unwrap_or_default();
                    let on = on.as_ref().map_or("here", Destination::as_str);
                    println!(
                        "need {} ({}) on {on} is done: {}",
                        need.id, need.project, need.what
                    );
                    ExitCode::SUCCESS
                }
                Err(code) => code,
            }
        }
        Needs::List { json, on } => {
            let listed = reached(folder, async |daemon: Shared| {
                Ok(listed_needs(&daemon, on.as_ref()).await)
            });
            match listed {
                Ok(Ok(told)) => {
                    print_needs(&told, *json);
                    ExitCode::SUCCESS
                }
                Ok(Err(why)) => {
                    eprintln!("lune: {why}");
                    ExitCode::FAILURE
                }
                Err(code) => code,
            }
        }
    }
}

struct ToldNeed {
    on: Option<Destination>,
    need: Need,
}

const ASKED_LIMIT: NonZeroUsize = NonZeroUsize::new(ASKED_MAX).expect("ASKED_MAX is positive");

enum Target {
    On(Destination),
    All { remotes: Vec<Destination> },
}

enum Machine {
    Local,
    Remote(Destination),
}

impl Machine {
    fn on(&self) -> Option<On> {
        match self {
            Machine::Local => None,
            Machine::Remote(destination) => Some(On {
                destination: destination.as_str().to_owned(),
            }),
        }
    }
}

#[derive(Clone, Copy)]
enum TaskSlot {
    Local,
    Remote(usize),
}

#[derive(Debug, PartialEq, Eq)]
enum Asked<T> {
    On {
        destination: Destination,
        answer: T,
    },
    All {
        local: T,
        remotes: Vec<(Destination, Result<T, String>)>,
    },
}

async fn target_machines(daemon: &Shared, on: Option<&Destination>) -> Target {
    if let Some(on) = on {
        Target::On(on.clone())
    } else {
        let remotes = match forward_cli::reached_remotes(daemon).await {
            Ok(remotes) => remotes,
            Err(why) => {
                eprintln!("lune: other machines are not read: {why}");
                Vec::new()
            }
        };
        Target::All { remotes }
    }
}

async fn ask_machines<T, F>(
    target: Target,
    in_flight_max: NonZeroUsize,
    mut ask: impl FnMut(Machine) -> F,
) -> Result<Asked<T>, String>
where
    T: Send + 'static,
    F: Future<Output = Result<T, String>> + Send + 'static,
{
    match target {
        Target::On(destination) => {
            let answer = ask(Machine::Remote(destination.clone()))
                .await
                .map_err(|why| format!("{destination}: {why}"))?;
            Ok(Asked::On {
                destination,
                answer,
            })
        }
        Target::All { remotes } if remotes.is_empty() => {
            let local = ask(Machine::Local).await?;
            Ok(Asked::All {
                local,
                remotes: Vec::new(),
            })
        }
        Target::All { remotes } => {
            let limit = in_flight_max.get();
            let mut local = None;
            let mut remote_answers: Vec<Option<Result<T, String>>> =
                std::iter::repeat_with(|| None)
                    .take(remotes.len())
                    .collect();
            let mut pending = std::iter::once((TaskSlot::Local, Machine::Local)).chain(
                remotes
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(index, destination)| {
                        (TaskSlot::Remote(index), Machine::Remote(destination))
                    }),
            );
            let mut in_flight = JoinSet::new();

            for (slot, machine) in pending.by_ref().take(limit) {
                let future = ask(machine);
                in_flight.spawn(async move { (slot, future.await) });
            }

            while let Some(joined) = in_flight.join_next().await {
                let (slot, answer) = joined.unwrap_or_else(|ended| {
                    assert!(ended.is_panic(), "a machine query task is never cancelled");
                    std::panic::resume_unwind(ended.into_panic())
                });
                match slot {
                    TaskSlot::Local => {
                        let previous = local.replace(answer?);
                        assert!(previous.is_none(), "local machine is queried once");
                    }
                    TaskSlot::Remote(index) => {
                        let previous = remote_answers[index].replace(answer);
                        assert!(previous.is_none(), "each remote machine is queried once");
                    }
                }
                if let Some((next_slot, next_machine)) = pending.next() {
                    let future = ask(next_machine);
                    in_flight.spawn(async move { (next_slot, future.await) });
                }
                assert!(in_flight.len() <= limit);
            }

            let local = local.expect("local query finished with an answer");
            let remotes = remotes
                .into_iter()
                .zip(remote_answers)
                .map(|(destination, answer)| {
                    (
                        destination,
                        answer.expect("remote query finished with an answer"),
                    )
                })
                .collect();
            Ok(Asked::All { local, remotes })
        }
    }
}

fn collect_needs(answered: Asked<ListNeedsResponse>, warnings: &mut Vec<String>) -> Vec<ToldNeed> {
    let mut told = Vec::new();
    match answered {
        Asked::On {
            destination,
            answer,
        } => {
            told.extend(answer.needs.into_iter().map(|need| ToldNeed {
                on: Some(destination.clone()),
                need,
            }));
        }
        Asked::All { local, remotes } => {
            told.extend(
                local
                    .needs
                    .into_iter()
                    .map(|need| ToldNeed { on: None, need }),
            );
            for (destination, answered) in remotes {
                let answer = match answered {
                    Ok(answer) => answer,
                    Err(why) => {
                        warnings.push(format!("lune: {destination}: {why}"));
                        continue;
                    }
                };
                told.extend(answer.needs.into_iter().map(|need| ToldNeed {
                    on: Some(destination.clone()),
                    need,
                }));
            }
        }
    }
    told.sort_by_key(|told| told.need.since.map(|since| (since.seconds, since.nanos)));
    told
}

async fn listed_needs(daemon: &Shared, on: Option<&Destination>) -> Result<Vec<ToldNeed>, String> {
    let target = target_machines(daemon, on).await;
    let answered = ask_machines(target, ASKED_LIMIT, |machine| {
        let daemon = daemon.clone();
        async move {
            let request = ListNeedsRequest { on: machine.on() };
            daemon
                .list_needs(daemon::ASKING, request)
                .await
                .map_err(|error| causes(&error))
        }
    })
    .await?;
    let mut warnings = Vec::new();
    let told = collect_needs(answered, &mut warnings);
    for warning in warnings {
        eprintln!("{warning}");
    }
    Ok(told)
}

#[derive(Serialize)]
struct NeedLine<'a> {
    id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<&'a str>,
    project: &'a str,
    since: String,
    what: &'a str,
    action: &'a str,
}

impl<'a> NeedLine<'a> {
    fn of(told: &'a ToldNeed) -> NeedLine<'a> {
        let need = &told.need;
        let since = need
            .since
            .and_then(|since| SystemTime::try_from(since).ok())
            .map_or_else(String::new, luned::log::utc);
        NeedLine {
            id: need.id,
            on: told.on.as_ref().map(Destination::as_str),
            project: &need.project,
            since,
            what: &need.what,
            action: &need.action,
        }
    }

    fn readable(&self) -> String {
        format!(
            "{}  {}  need {}  {}  {} — do: {}",
            self.since,
            self.on.unwrap_or("here"),
            self.id,
            self.project,
            self.what,
            self.action
        )
    }
}

fn print_needs(told: &[ToldNeed], json: bool) {
    if told.is_empty() && !json {
        println!("nothing needs you");
        return;
    }
    for told in told {
        let line = NeedLine::of(told);
        if json {
            let json = serde_json::to_string(&line).expect("a need serializes");
            println!("{json}");
        } else {
            println!("{}", line.readable());
        }
    }
}

pub struct Args {
    pub since: Option<Since>,
    pub kinds: Vec<Kind>,
    pub json: bool,
    pub on: Option<Destination>,
}

pub fn run(args: &Args, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    match tasks.block_on(read(&daemon, args)) {
        Ok(read) => {
            print(&read, args.json);
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

struct Read {
    events: Vec<Told>,
}

struct Told {
    on: Option<Destination>,
    at: Option<SystemTime>,
    event: JournalEvent,
}

fn push_events(
    events: &mut Vec<Told>,
    warnings: &mut Vec<String>,
    on: Option<&Destination>,
    answer: JournalResponse,
) {
    let named = on.map_or_else(|| "this machine".to_owned(), ToString::to_string);
    if answer.cut {
        warnings.push(format!(
            "lune: {named}: only the newest {READ_MAX} events are told"
        ));
    }
    if answer.unread > 0 {
        warnings.push(format!(
            "lune: {named}: {} lines of the journal do not read",
            answer.unread
        ));
    }
    events.extend(answer.events.into_iter().map(|event| Told {
        on: on.cloned(),
        at: event.at.and_then(|at| SystemTime::try_from(at).ok()),
        event,
    }));
}

fn collect_events(answered: Asked<JournalResponse>, warnings: &mut Vec<String>) -> Read {
    let mut events = Vec::new();
    match answered {
        Asked::On {
            destination,
            answer,
        } => push_events(&mut events, warnings, Some(&destination), answer),
        Asked::All { local, remotes } => {
            push_events(&mut events, warnings, None, local);
            for (destination, answered) in remotes {
                let answer = match answered {
                    Ok(answer) => answer,
                    Err(why) => {
                        warnings.push(format!("lune: {destination}: {why}"));
                        continue;
                    }
                };
                push_events(&mut events, warnings, Some(&destination), answer);
            }
        }
    }
    events.sort_by_key(|told| told.at);
    Read { events }
}

async fn read(daemon: &Shared, args: &Args) -> Result<Read, String> {
    let target = target_machines(daemon, args.on.as_ref()).await;
    let since = args.since.map(|since| since.at(SystemTime::now()));
    let kinds: Vec<String> = args
        .kinds
        .iter()
        .map(|kind| kind.name().to_owned())
        .collect();
    let answered = ask_machines(target, ASKED_LIMIT, |machine| {
        let daemon = daemon.clone();
        let kinds = kinds.clone();
        async move {
            let request = JournalRequest {
                on: machine.on(),
                since: since.map(prost_types::Timestamp::from),
                kinds,
            };
            daemon
                .journal(daemon::ASKING, request)
                .await
                .map_err(|error| causes(&error))
        }
    })
    .await?;
    let mut warnings = Vec::new();
    let read = collect_events(answered, &mut warnings);
    for warning in warnings {
        eprintln!("{warning}");
    }
    Ok(read)
}

#[derive(Serialize)]
struct Line<'a> {
    at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<&'a str>,
    machine: &'a str,
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    flow: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    need: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<&'a str>,
}

impl<'a> Line<'a> {
    fn of(told: &'a Told) -> Line<'a> {
        let event = &told.event;
        Line {
            at: told.at.map_or_else(String::new, luned::log::utc),
            on: told.on.as_ref().map(Destination::as_str),
            machine: &event.machine,
            kind: &event.kind,
            project: event.project.as_deref(),
            worktree: event.worktree.as_deref(),
            flow: event.flow.as_deref(),
            step: event.step.as_deref(),
            agent: event.agent.as_deref(),
            issue: event.issue.as_deref(),
            pr: event.pr.as_deref(),
            title: event.title.as_deref(),
            reason: event.reason.as_deref(),
            detail: event.detail.as_deref(),
            need: event.need.as_deref(),
            action: event.action.as_deref(),
        }
    }

    fn readable(&self) -> String {
        let mut said = vec![self.at.clone(), self.on.unwrap_or("here").to_owned()];
        said.push(self.kind.to_owned());
        let named = [
            ("", self.project),
            ("", self.worktree),
            ("flow ", self.flow),
            ("step ", self.step),
            ("agent ", self.agent),
            ("", self.pr),
            ("", self.title),
            ("", self.issue),
            ("need ", self.need),
        ];
        for (prefix, field) in named {
            if let Some(field) = field {
                said.push(format!("{prefix}{field}"));
            }
        }
        let mut line = said.join("  ");
        let told = match (self.reason, self.detail) {
            (Some(reason), Some(detail)) => Some(format!("{reason}: {detail}")),
            (Some(told), None) | (None, Some(told)) => Some(told.to_owned()),
            (None, None) => None,
        };
        if let Some(told) = told {
            line.push_str(" — ");
            line.push_str(&told);
        }
        if let Some(action) = self.action {
            line.push_str(" — do: ");
            line.push_str(action);
        }
        line
    }
}

fn print(read: &Read, json: bool) {
    for told in &read.events {
        let line = Line::of(told);
        if json {
            let json = serde_json::to_string(&line).expect("a journal line serializes");
            println!("{json}");
        } else {
            println!("{}", line.readable());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use luned::api::{JournalEvent, JournalResponse, ListNeedsResponse, Need};
    use luned::journal::READ_MAX;
    use luned::{ASKED_MAX, Destination};
    use tokio::sync::{Barrier, Notify};

    use super::{
        ASKED_LIMIT, Asked, Line, Machine, Since, Target, Told, ask_machines, collect_events,
        collect_needs, since,
    };

    #[test]
    fn since_takes_a_span_or_a_time() {
        let minutes = |minutes: u64| Ok(Since::Ago(Duration::from_secs(minutes * 60)));
        assert_eq!(since("30m"), minutes(30));
        assert_eq!(since("2h"), minutes(120));
        assert_eq!(since("1h30m"), minutes(90));
        assert_eq!(since("1d"), minutes(24 * 60));
        assert_eq!(since("1w"), minutes(7 * 24 * 60));
        assert_eq!(since("45s"), Ok(Since::Ago(Duration::from_secs(45))));
        let at = UNIX_EPOCH + Duration::from_secs(1_793_282_592);
        assert_eq!(since("2026-10-29T14:03:12Z"), Ok(Since::At(at)));
        assert_eq!(since("2026-10-29T15:03:12+01:00"), Ok(Since::At(at)));
        assert_eq!(
            since("2026-10-29T14:03:12.481Z"),
            Ok(Since::At(at + Duration::from_millis(481)))
        );
        for unread in [
            "",
            "m",
            "30",
            "30x",
            "-1h",
            "yesterday",
            "999999999999999999999d",
        ] {
            assert!(since(unread).is_err(), "{unread}");
        }
    }

    #[test]
    fn a_span_counts_back_from_now() {
        let now = UNIX_EPOCH + Duration::from_secs(10_000);
        let ago = Since::Ago(Duration::from_secs(600)).at(now);
        assert_eq!(ago, UNIX_EPOCH + Duration::from_secs(9_400));
        assert_eq!(Since::Ago(Duration::from_secs(20_000)).at(now), UNIX_EPOCH);
    }

    #[test]
    fn a_readable_line_says_when_where_what_and_why() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_282_592);
        let told = Told {
            on: Some("far".parse().unwrap()),
            at: Some(at),
            event: JournalEvent {
                machine: "0000000000000abc".to_owned(),
                kind: "flow_paused".to_owned(),
                worktree: Some("/w/feat".to_owned()),
                flow: Some("default".to_owned()),
                step: Some("implement".to_owned()),
                pr: Some("https://github.com/o/n/pull/1".to_owned()),
                reason: Some("step failed".to_owned()),
                detail: Some("it ended".to_owned()),
                ..JournalEvent::default()
            },
        };
        assert_eq!(
            Line::of(&told).readable(),
            "2026-10-29T14:03:12.000Z  far  flow_paused  /w/feat  flow default  step implement  \
             https://github.com/o/n/pull/1 — step failed: it ended"
        );
        let json = serde_json::to_string(&Line::of(&told)).unwrap();
        assert_eq!(
            json,
            "{\"at\":\"2026-10-29T14:03:12.000Z\",\"on\":\"far\",\"machine\":\"0000000000000abc\",\
             \"kind\":\"flow_paused\",\"worktree\":\"/w/feat\",\"flow\":\"default\",\
             \"step\":\"implement\",\"pr\":\"https://github.com/o/n/pull/1\",\
             \"reason\":\"step failed\",\"detail\":\"it ended\"}"
        );
    }

    fn destination(name: &str) -> Destination {
        name.parse().unwrap()
    }

    #[test]
    fn ask_machines_fans_out_concurrently_up_to_limit() {
        luned::tasks::shared().block_on(async {
            let remotes: Vec<Destination> = (1..=(ASKED_MAX * 2))
                .map(|index| destination(&format!("host{index}")))
                .collect();
            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let first_wave = Arc::new(Barrier::new(ASKED_MAX));

            let answered = lune_waits::awaited(
                "bounded fan-out runs ASKED_MAX tasks together",
                ask_machines(
                    Target::All {
                        remotes: remotes.clone(),
                    },
                    ASKED_LIMIT,
                    |machine| {
                        let active = Arc::clone(&active);
                        let peak = Arc::clone(&peak);
                        let first_wave = Arc::clone(&first_wave);
                        async move {
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            assert!(now <= ASKED_MAX, "concurrency {now} exceeded {ASKED_MAX}");
                            peak.fetch_max(now, Ordering::SeqCst);
                            let is_first_wave = match &machine {
                                Machine::Local => true,
                                Machine::Remote(name) => name
                                    .as_str()
                                    .strip_prefix("host")
                                    .and_then(|rest| rest.parse::<usize>().ok())
                                    .is_some_and(|index| index < ASKED_MAX),
                            };
                            if is_first_wave {
                                first_wave.wait().await;
                            } else {
                                tokio::task::yield_now().await;
                            }
                            active.fetch_sub(1, Ordering::SeqCst);
                            Ok(match machine {
                                Machine::Local => "here".to_owned(),
                                Machine::Remote(name) => name.to_string(),
                            })
                        }
                    },
                ),
            )
            .await
            .unwrap();

            assert_eq!(peak.load(Ordering::SeqCst), ASKED_MAX);
            let Asked::All {
                local,
                remotes: answered_remotes,
            } = answered
            else {
                unreachable!("all-machines query returns Asked::All");
            };
            assert_eq!(local, "here");
            let expected: Vec<(Destination, Result<String, String>)> = remotes
                .into_iter()
                .map(|remote| {
                    let name = remote.to_string();
                    (remote, Ok(name))
                })
                .collect();
            assert_eq!(answered_remotes, expected);
        });
    }

    #[test]
    fn ask_machines_cancels_remotes_when_local_fails() {
        struct DropCount(Arc<AtomicUsize>);

        impl Drop for DropCount {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        luned::tasks::shared().block_on(async {
            let first_wave_remotes = ASKED_MAX - 1;
            let remotes: Vec<Destination> = (1..=ASKED_MAX)
                .map(|index| destination(&format!("slow-{index}")))
                .collect();
            let first_wave = Arc::new(Barrier::new(ASKED_MAX));
            let dropped = Arc::new(AtomicUsize::new(0));
            let queued_started = Arc::new(AtomicBool::new(false));
            let queued_name = format!("slow-{ASKED_MAX}");
            let began = lune_waits::Began::now();

            let result = lune_waits::awaited(
                "local failure cancels in-flight remotes",
                ask_machines(Target::All { remotes }, ASKED_LIMIT, |machine| {
                    let first_wave = Arc::clone(&first_wave);
                    let dropped = Arc::clone(&dropped);
                    let queued_started = Arc::clone(&queued_started);
                    let queued_name = queued_name.clone();
                    async move {
                        match machine {
                            Machine::Local => {
                                first_wave.wait().await;
                                Err("local daemon down".to_owned())
                            }
                            Machine::Remote(name) if name.as_str() == queued_name => {
                                queued_started.store(true, Ordering::SeqCst);
                                Ok(())
                            }
                            Machine::Remote(_) => {
                                let _guard = DropCount(dropped);
                                first_wave.wait().await;
                                std::future::pending::<Result<(), String>>().await
                            }
                        }
                    }
                }),
            )
            .await;

            assert_eq!(result.unwrap_err(), "local daemon down");
            lune_waits::eventually_async("all in-flight remote tasks are dropped", async || {
                (dropped.load(Ordering::SeqCst) == first_wave_remotes).then_some(())
            })
            .await;
            assert!(
                !queued_started.load(Ordering::SeqCst),
                "queued remotes beyond the first wave must not start after local fails"
            );
            assert!(
                began.lasted().is_under(lune_waits::OUTLASTING),
                "local failure should not wait for hung remotes"
            );
        });
    }

    #[test]
    fn ask_machines_handles_single_machine_directly() {
        luned::tasks::shared().block_on(async {
            let local_ok = ask_machines(
                Target::All {
                    remotes: Vec::new(),
                },
                ASKED_LIMIT,
                |_| async { Ok::<_, String>(7_u32) },
            )
            .await
            .unwrap();
            assert_eq!(
                local_ok,
                Asked::All {
                    local: 7_u32,
                    remotes: Vec::new(),
                }
            );

            let local_err = ask_machines(
                Target::All {
                    remotes: Vec::new(),
                },
                ASKED_LIMIT,
                |_| async { Err::<u32, String>("local failed".to_owned()) },
            )
            .await;
            assert_eq!(local_err.unwrap_err(), "local failed");

            let remote = destination("alpha");
            let remote_ok = ask_machines(Target::On(remote.clone()), ASKED_LIMIT, |_| async {
                Ok::<_, String>(9_u32)
            })
            .await
            .unwrap();
            assert_eq!(
                remote_ok,
                Asked::On {
                    destination: remote.clone(),
                    answer: 9_u32,
                }
            );

            let remote_err = ask_machines(Target::On(remote), ASKED_LIMIT, |_| async {
                Err::<u32, String>("unreachable".to_owned())
            })
            .await;
            assert_eq!(remote_err.unwrap_err(), "alpha: unreachable");
        });
    }

    #[test]
    fn needs_collection_keeps_machine_order_for_ties_warnings_and_on_errors() {
        luned::tasks::shared().block_on(async {
            let shared_ts = prost_types::Timestamp {
                seconds: 1_793_282_592,
                nanos: 0,
            };
            let remotes = vec![
                destination("alpha"),
                destination("beta"),
                destination("gamma"),
            ];
            let release_alpha = Arc::new(Notify::new());
            let release_local = Arc::new(Notify::new());

            let answered = lune_waits::awaited(
                "needs fan-out finishes out of order",
                ask_machines(Target::All { remotes }, ASKED_LIMIT, |machine| {
                    let release_alpha = Arc::clone(&release_alpha);
                    let release_local = Arc::clone(&release_local);
                    async move {
                        match machine {
                            Machine::Local => {
                                release_local.notified().await;
                                Ok(ListNeedsResponse {
                                    needs: vec![Need {
                                        id: 1,
                                        project: "local-proj".to_owned(),
                                        since: Some(shared_ts),
                                        ..Need::default()
                                    }],
                                })
                            }
                            Machine::Remote(name) if name.as_str() == "alpha" => {
                                release_alpha.notified().await;
                                release_local.notify_one();
                                Err("alpha timed out".to_owned())
                            }
                            Machine::Remote(name) if name.as_str() == "beta" => {
                                release_alpha.notify_one();
                                Ok(ListNeedsResponse {
                                    needs: vec![Need {
                                        id: 2,
                                        project: "beta-proj".to_owned(),
                                        since: Some(shared_ts),
                                        ..Need::default()
                                    }],
                                })
                            }
                            Machine::Remote(name) if name.as_str() == "gamma" => {
                                Err("gamma refused".to_owned())
                            }
                            Machine::Remote(other) => Err(format!("unexpected host {other}")),
                        }
                    }
                }),
            )
            .await
            .unwrap();

            let mut warnings = Vec::new();
            let told = collect_needs(answered, &mut warnings);
            let ordered: Vec<(Option<&str>, u32)> = told
                .iter()
                .map(|entry| (entry.on.as_ref().map(Destination::as_str), entry.need.id))
                .collect();
            assert_eq!(ordered, vec![(None, 1), (Some("beta"), 2)]);
            assert_eq!(
                warnings,
                vec![
                    "lune: alpha: alpha timed out".to_owned(),
                    "lune: gamma: gamma refused".to_owned(),
                ]
            );

            let on_err = ask_machines(Target::On(destination("alpha")), ASKED_LIMIT, |_| async {
                Err::<ListNeedsResponse, String>("down".to_owned())
            })
            .await
            .unwrap_err();
            assert_eq!(on_err, "alpha: down");
        });
    }

    #[test]
    fn journal_collection_keeps_machine_order_for_ties_warnings_and_on_errors() {
        luned::tasks::shared().block_on(async {
            let shared_ts = prost_types::Timestamp {
                seconds: 1_793_282_592,
                nanos: 0,
            };
            let remotes = vec![
                destination("alpha"),
                destination("beta"),
                destination("gamma"),
            ];
            let release_local = Arc::new(Notify::new());

            let answered = lune_waits::awaited(
                "journal fan-out finishes out of order",
                ask_machines(Target::All { remotes }, ASKED_LIMIT, |machine| {
                    let release_local = Arc::clone(&release_local);
                    async move {
                        match machine {
                            Machine::Local => {
                                release_local.notified().await;
                                Ok(JournalResponse {
                                    events: vec![JournalEvent {
                                        at: Some(shared_ts),
                                        machine: "local".to_owned(),
                                        kind: "note".to_owned(),
                                        ..JournalEvent::default()
                                    }],
                                    cut: true,
                                    unread: 0,
                                })
                            }
                            Machine::Remote(name) if name.as_str() == "alpha" => {
                                Err("alpha down".to_owned())
                            }
                            Machine::Remote(name) if name.as_str() == "beta" => {
                                release_local.notify_one();
                                Ok(JournalResponse {
                                    events: vec![JournalEvent {
                                        at: Some(shared_ts),
                                        machine: "beta".to_owned(),
                                        kind: "note".to_owned(),
                                        ..JournalEvent::default()
                                    }],
                                    cut: false,
                                    unread: 2,
                                })
                            }
                            Machine::Remote(name) if name.as_str() == "gamma" => {
                                Err("gamma down".to_owned())
                            }
                            Machine::Remote(other) => Err(format!("unexpected host {other}")),
                        }
                    }
                }),
            )
            .await
            .unwrap();

            let mut warnings = Vec::new();
            let read = collect_events(answered, &mut warnings);
            let ordered: Vec<(Option<&str>, &str)> = read
                .events
                .iter()
                .map(|entry| {
                    (
                        entry.on.as_ref().map(Destination::as_str),
                        entry.event.machine.as_str(),
                    )
                })
                .collect();
            assert_eq!(ordered, vec![(None, "local"), (Some("beta"), "beta")]);
            assert_eq!(
                warnings,
                vec![
                    format!("lune: this machine: only the newest {READ_MAX} events are told"),
                    "lune: alpha: alpha down".to_owned(),
                    "lune: beta: 2 lines of the journal do not read".to_owned(),
                    "lune: gamma: gamma down".to_owned(),
                ]
            );

            let mut on_warnings = Vec::new();
            let on_read = collect_events(
                Asked::On {
                    destination: destination("beta"),
                    answer: JournalResponse {
                        events: vec![JournalEvent {
                            at: Some(shared_ts),
                            machine: "beta".to_owned(),
                            kind: "note".to_owned(),
                            ..JournalEvent::default()
                        }],
                        cut: true,
                        unread: 1,
                    },
                },
                &mut on_warnings,
            );
            assert_eq!(on_read.events.len(), 1);
            assert_eq!(
                on_read.events[0].on.as_ref().map(Destination::as_str),
                Some("beta")
            );
            assert_eq!(
                on_warnings,
                vec![
                    format!("lune: beta: only the newest {READ_MAX} events are told"),
                    "lune: beta: 1 lines of the journal do not read".to_owned(),
                ]
            );

            let on_err = ask_machines(Target::On(destination("beta")), ASKED_LIMIT, |_| async {
                Err::<JournalResponse, String>("refused".to_owned())
            })
            .await
            .unwrap_err();
            assert_eq!(on_err, "beta: refused");
        });
    }
}

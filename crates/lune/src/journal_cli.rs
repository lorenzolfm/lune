use std::future::Future;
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

type MachineAnswers<T> = Vec<(Option<Destination>, Result<T, String>)>;

async fn target_machines(daemon: &Shared, on: Option<&Destination>) -> Vec<Option<Destination>> {
    if let Some(on) = on {
        vec![Some(on.clone())]
    } else {
        let mut machines = vec![None];
        match forward_cli::reached_remotes(daemon).await {
            Ok(remotes) => machines.extend(remotes.into_iter().map(Some)),
            Err(why) => eprintln!("lune: other machines are not read: {why}"),
        }
        machines
    }
}

async fn ask_machines<T, F>(
    machines: Vec<Option<Destination>>,
    in_flight_max: usize,
    mut ask: impl FnMut(Option<Destination>) -> F,
) -> Result<MachineAnswers<T>, String>
where
    T: Send + 'static,
    F: Future<Output = Result<T, String>> + Send + 'static,
{
    if machines.len() <= 1 {
        let Some(machine) = machines.into_iter().next() else {
            return Ok(Vec::new());
        };
        let answer = ask(machine.clone()).await;
        if machine.is_none()
            && let Err(why) = answer
        {
            return Err(why);
        }
        return Ok(vec![(machine, answer)]);
    }

    let limit = in_flight_max.max(1);
    let total = machines.len();
    let mut answers: Vec<Option<Result<T, String>>> =
        std::iter::repeat_with(|| None).take(total).collect();
    let mut pending = machines.iter().cloned().enumerate();
    let mut in_flight = JoinSet::new();

    for (index, machine) in pending.by_ref().take(limit) {
        let future = ask(machine);
        in_flight.spawn(async move { (index, future.await) });
    }

    while let Some(joined) = in_flight.join_next().await {
        let (index, answer) = match joined {
            Ok(pair) => pair,
            Err(error) => return Err(format!("machine query task failed: {error}")),
        };
        if machines.get(index).is_some_and(Option::is_none)
            && let Err(why) = answer
        {
            return Err(why);
        }
        if let Some(slot) = answers.get_mut(index) {
            *slot = Some(answer);
        }
        if let Some((next_index, next_machine)) = pending.next() {
            let future = ask(next_machine);
            in_flight.spawn(async move { (next_index, future.await) });
        }
    }

    let mut ordered = Vec::with_capacity(total);
    for (machine, answer) in machines.into_iter().zip(answers) {
        let Some(answer) = answer else {
            return Err("machine query finished without an answer".to_owned());
        };
        ordered.push((machine, answer));
    }
    Ok(ordered)
}

fn collect_needs(
    answered: MachineAnswers<ListNeedsResponse>,
    on_requested: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<ToldNeed>, String> {
    let mut told = Vec::new();
    for (machine, answered) in answered {
        let answer = match (answered, &machine) {
            (Ok(answer), _) => answer,
            (Err(why), None) => return Err(why),
            (Err(why), Some(destination)) if on_requested => {
                return Err(format!("{destination}: {why}"));
            }
            (Err(why), Some(destination)) => {
                warnings.push(format!("lune: {destination}: {why}"));
                continue;
            }
        };
        told.extend(answer.needs.into_iter().map(|need| ToldNeed {
            on: machine.clone(),
            need,
        }));
    }
    told.sort_by_key(|told| told.need.since.map(|since| (since.seconds, since.nanos)));
    Ok(told)
}

async fn listed_needs(daemon: &Shared, on: Option<&Destination>) -> Result<Vec<ToldNeed>, String> {
    let machines = target_machines(daemon, on).await;
    let answered = ask_machines(machines, ASKED_MAX, |machine| {
        let daemon = daemon.clone();
        async move {
            let request = ListNeedsRequest {
                on: machine.as_ref().map(|destination| On {
                    destination: destination.as_str().to_owned(),
                }),
            };
            daemon
                .list_needs(daemon::ASKING, request)
                .await
                .map_err(|error| causes(&error))
        }
    })
    .await?;
    let mut warnings = Vec::new();
    let told = collect_needs(answered, on.is_some(), &mut warnings)?;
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

fn collect_events(
    answered: MachineAnswers<JournalResponse>,
    on_requested: bool,
    warnings: &mut Vec<String>,
) -> Result<Read, String> {
    let mut events = Vec::new();
    for (machine, answered) in answered {
        let answer = match (answered, &machine) {
            (Ok(answer), _) => answer,
            (Err(why), None) => return Err(why),
            (Err(why), Some(destination)) if on_requested => {
                return Err(format!("{destination}: {why}"));
            }
            (Err(why), Some(destination)) => {
                warnings.push(format!("lune: {destination}: {why}"));
                continue;
            }
        };
        let named = machine
            .as_ref()
            .map_or_else(|| "this machine".to_owned(), ToString::to_string);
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
            on: machine.clone(),
            at: event.at.and_then(|at| SystemTime::try_from(at).ok()),
            event,
        }));
    }
    events.sort_by_key(|told| told.at);
    Ok(Read { events })
}

async fn read(daemon: &Shared, args: &Args) -> Result<Read, String> {
    let machines = target_machines(daemon, args.on.as_ref()).await;
    let since = args.since.map(|since| since.at(SystemTime::now()));
    let kinds: Vec<String> = args
        .kinds
        .iter()
        .map(|kind| kind.name().to_owned())
        .collect();
    let answered = ask_machines(machines, ASKED_MAX, |machine| {
        let daemon = daemon.clone();
        let kinds = kinds.clone();
        async move {
            let request = JournalRequest {
                on: machine.as_ref().map(|destination| On {
                    destination: destination.as_str().to_owned(),
                }),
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
    let read = collect_events(answered, args.on.is_some(), &mut warnings)?;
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

    use super::{Line, Since, Told, ask_machines, collect_events, collect_needs, since};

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
            let machines: Vec<Option<Destination>> = std::iter::once(None)
                .chain(
                    (1..=(ASKED_MAX * 2)).map(|index| Some(destination(&format!("host{index}")))),
                )
                .collect();
            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let first_wave = Arc::new(Barrier::new(ASKED_MAX));

            let answered = lune_waits::awaited(
                "bounded fan-out runs ASKED_MAX tasks together",
                ask_machines(machines.clone(), ASKED_MAX, |machine| {
                    let active = Arc::clone(&active);
                    let peak = Arc::clone(&peak);
                    let first_wave = Arc::clone(&first_wave);
                    async move {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        let is_first_wave = match machine.as_ref().map(Destination::as_str) {
                            None => true,
                            Some(name) => name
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
                        Ok(machine
                            .as_ref()
                            .map_or_else(|| "here".to_owned(), ToString::to_string))
                    }
                }),
            )
            .await
            .unwrap();

            assert_eq!(peak.load(Ordering::SeqCst), ASKED_MAX);
            let names: Vec<String> = answered
                .into_iter()
                .map(|(_, answer)| answer.unwrap())
                .collect();
            let expected: Vec<String> = machines
                .into_iter()
                .map(|machine| {
                    machine
                        .as_ref()
                        .map_or_else(|| "here".to_owned(), ToString::to_string)
                })
                .collect();
            assert_eq!(names, expected);
        });
    }

    #[test]
    fn ask_machines_cancels_remotes_when_local_fails() {
        struct DropFlag(Arc<AtomicBool>);

        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        luned::tasks::shared().block_on(async {
            let machines = vec![
                None,
                Some(destination("slow-a")),
                Some(destination("slow-b")),
            ];
            let remote_started = Arc::new(Notify::new());
            let remote_dropped = Arc::new(AtomicBool::new(false));
            let began = lune_waits::Began::now();

            let result = lune_waits::awaited(
                "local failure cancels in-flight remotes",
                ask_machines(machines, ASKED_MAX, |machine| {
                    let remote_started = Arc::clone(&remote_started);
                    let remote_dropped = Arc::clone(&remote_dropped);
                    async move {
                        if machine.is_none() {
                            remote_started.notified().await;
                            Err("local daemon down".to_owned())
                        } else {
                            let _guard = DropFlag(remote_dropped);
                            remote_started.notify_one();
                            std::future::pending::<Result<(), String>>().await
                        }
                    }
                }),
            )
            .await;

            assert_eq!(result.unwrap_err(), "local daemon down");
            lune_waits::eventually_async("in-flight remote task is dropped", async || {
                remote_dropped.load(Ordering::SeqCst).then_some(())
            })
            .await;
            assert!(
                began.lasted().is_under(lune_waits::OUTLASTING),
                "local failure should not wait for hung remotes"
            );
        });
    }

    #[test]
    fn ask_machines_handles_single_machine_directly() {
        luned::tasks::shared().block_on(async {
            let local_ok =
                ask_machines(vec![None], ASKED_MAX, |_| async { Ok::<_, String>(7_u32) })
                    .await
                    .unwrap();
            assert_eq!(local_ok, vec![(None, Ok(7_u32))]);

            let local_err = ask_machines(vec![None], ASKED_MAX, |_| async {
                Err::<u32, String>("local failed".to_owned())
            })
            .await;
            assert_eq!(local_err.unwrap_err(), "local failed");

            let remote = destination("alpha");
            let remote_err = ask_machines(vec![Some(remote.clone())], ASKED_MAX, |_| async {
                Err::<u32, String>("unreachable".to_owned())
            })
            .await
            .unwrap();
            assert_eq!(
                remote_err,
                vec![(Some(remote), Err("unreachable".to_owned()))]
            );
        });
    }

    #[test]
    fn needs_collection_keeps_machine_order_for_ties_warnings_and_on_errors() {
        luned::tasks::shared().block_on(async {
            let shared_ts = prost_types::Timestamp {
                seconds: 1_793_282_592,
                nanos: 0,
            };
            let machines = vec![
                None,
                Some(destination("alpha")),
                Some(destination("beta")),
                Some(destination("gamma")),
            ];
            let release_alpha = Arc::new(Notify::new());
            let release_local = Arc::new(Notify::new());

            let answered = lune_waits::awaited(
                "needs fan-out finishes out of order",
                ask_machines(machines, ASKED_MAX, |machine| {
                    let release_alpha = Arc::clone(&release_alpha);
                    let release_local = Arc::clone(&release_local);
                    async move {
                        match machine.as_ref().map(Destination::as_str) {
                            None => {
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
                            Some("alpha") => {
                                release_alpha.notified().await;
                                release_local.notify_one();
                                Err("alpha timed out".to_owned())
                            }
                            Some("beta") => {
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
                            Some("gamma") => Err("gamma refused".to_owned()),
                            Some(other) => Err(format!("unexpected host {other}")),
                        }
                    }
                }),
            )
            .await
            .unwrap();

            let mut warnings = Vec::new();
            let told = collect_needs(answered, false, &mut warnings).unwrap();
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

            let on_err = collect_needs(
                vec![(Some(destination("alpha")), Err("down".to_owned()))],
                true,
                &mut Vec::new(),
            )
            .err()
            .unwrap();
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
            let machines = vec![
                None,
                Some(destination("alpha")),
                Some(destination("beta")),
                Some(destination("gamma")),
            ];
            let release_local = Arc::new(Notify::new());

            let answered = lune_waits::awaited(
                "journal fan-out finishes out of order",
                ask_machines(machines, ASKED_MAX, |machine| {
                    let release_local = Arc::clone(&release_local);
                    async move {
                        match machine.as_ref().map(Destination::as_str) {
                            None => {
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
                            Some("alpha") => Err("alpha down".to_owned()),
                            Some("beta") => {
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
                            Some("gamma") => Err("gamma down".to_owned()),
                            Some(other) => Err(format!("unexpected host {other}")),
                        }
                    }
                }),
            )
            .await
            .unwrap();

            let mut warnings = Vec::new();
            let read = collect_events(answered, false, &mut warnings).unwrap();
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

            let on_err = collect_events(
                vec![(Some(destination("beta")), Err("refused".to_owned()))],
                true,
                &mut Vec::new(),
            )
            .err()
            .unwrap();
            assert_eq!(on_err, "beta: refused");
        });
    }

    #[test]
    fn ask_machines_timing_regression_runs_hosts_in_parallel() {
        luned::tasks::shared().block_on(async {
            let host_delay = const { lune_waits::Gap::of(Duration::from_millis(150)) };
            let machines: Vec<Option<Destination>> = std::iter::once(None)
                .chain((1..ASKED_MAX).map(|index| Some(destination(&format!("host{index}")))))
                .collect();
            let began = lune_waits::Began::now();

            let answered = lune_waits::awaited(
                "delayed hosts complete in parallel",
                ask_machines(machines, ASKED_MAX, |machine| async move {
                    lune_waits::apart_since(host_delay, lune_waits::Began::now()).await;
                    Ok::<_, String>(machine)
                }),
            )
            .await
            .unwrap();

            let lasted = began.lasted();
            assert_eq!(answered.len(), ASKED_MAX);
            assert!(
                lasted.is_under(Duration::from_millis(450)),
                "expected {ASKED_MAX} hosts with 150ms delay to run in parallel, lasted {lasted:?}"
            );
        });
    }
}

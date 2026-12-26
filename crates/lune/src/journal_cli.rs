use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use luned::api::{
    JournalEvent, JournalRequest, ListNeedsRequest, Need, NeedDoneRequest, NeedYouRequest,
    NoteJournalRequest, On,
};
use luned::journal::{Kind, READ_MAX};
use luned::{Destination, Shared};
use serde::Serialize;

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

async fn listed_needs(daemon: &Shared, on: Option<&Destination>) -> Result<Vec<ToldNeed>, String> {
    let machines: Vec<Option<Destination>> = if let Some(on) = on {
        vec![Some(on.clone())]
    } else {
        let mut machines = vec![None];
        match forward_cli::reached_remotes(daemon).await {
            Ok(remotes) => machines.extend(remotes.into_iter().map(Some)),
            Err(why) => eprintln!("lune: other machines are not read: {why}"),
        }
        machines
    };
    let mut told = Vec::new();
    for machine in machines {
        let request = ListNeedsRequest {
            on: machine.as_ref().map(|destination| On {
                destination: destination.as_str().to_owned(),
            }),
        };
        let answer = match (daemon.list_needs(daemon::ASKING, request).await, &machine) {
            (Ok(answer), _) => answer,
            (Err(error), None) => return Err(causes(&error)),
            (Err(error), Some(destination)) if on.is_some() => {
                return Err(format!("{destination}: {}", causes(&error)));
            }
            (Err(error), Some(destination)) => {
                eprintln!("lune: {destination}: {}", causes(&error));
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

async fn read(daemon: &Shared, args: &Args) -> Result<Read, String> {
    let machines: Vec<Option<Destination>> = if let Some(on) = &args.on {
        vec![Some(on.clone())]
    } else {
        let mut machines = vec![None];
        match forward_cli::reached_remotes(daemon).await {
            Ok(remotes) => machines.extend(remotes.into_iter().map(Some)),
            Err(why) => eprintln!("lune: other machines are not read: {why}"),
        }
        machines
    };
    let since = args.since.map(|since| since.at(SystemTime::now()));
    let mut events = Vec::new();
    for machine in machines {
        let request = JournalRequest {
            on: machine.as_ref().map(|destination| On {
                destination: destination.as_str().to_owned(),
            }),
            since: since.map(prost_types::Timestamp::from),
            kinds: args
                .kinds
                .iter()
                .map(|kind| kind.name().to_owned())
                .collect(),
        };
        let answered = daemon.journal(daemon::ASKING, request).await;
        let answer = match (answered, &machine) {
            (Ok(answer), _) => answer,
            (Err(error), None) => return Err(causes(&error)),
            (Err(error), Some(destination)) if args.on.is_some() => {
                return Err(format!("{destination}: {}", causes(&error)));
            }
            (Err(error), Some(destination)) => {
                eprintln!("lune: {destination}: {}", causes(&error));
                continue;
            }
        };
        let named = machine
            .as_ref()
            .map_or_else(|| "this machine".to_owned(), ToString::to_string);
        if answer.cut {
            eprintln!("lune: {named}: only the newest {READ_MAX} events are told");
        }
        if answer.unread > 0 {
            eprintln!(
                "lune: {named}: {} lines of the journal do not read",
                answer.unread
            );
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
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use luned::api::JournalEvent;

    use super::{Line, Since, Told, since};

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
}

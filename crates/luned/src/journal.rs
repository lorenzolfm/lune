use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::num::NonZeroU32;
use std::path::Path;
use std::str::FromStr;
use std::sync::{OnceLock, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use lune_domain::projects::Dir;
use lune_protocol::machine::MachineId;
use lune_protocol::made::Made;
use lune_protocol::telemetry::parse_rfc3339_utc;
use lune_protocol::v1 as api;
use serde::{Deserialize, Serialize};

use crate::log::{self, Rotated};
use crate::state;

pub const NAME: &str = "journal.jsonl";

pub const MAX: u64 = 1024 * 1024;

pub const TEXT_MAX: usize = 1024;

pub const LINE_MAX: usize = 16 * 1024;

pub const READ_MAX: usize = 8192;

pub const KINDS_MAX: usize = Kind::ALL.len();

const PLACES_MAX: usize =
    lune_domain::projects::PROJECTS_MAX * lune_domain::projects::WORKTREES_MAX;

const _: () = assert!(TEXT_MAX * 15 < LINE_MAX);

static STARTED: OnceLock<Journal> = OnceLock::new();

static PLACES: RwLock<BTreeMap<Dir, String>> = RwLock::new(BTreeMap::new());

type Subscriber = Box<dyn Fn(&Noted, SystemTime) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriberId {
    Orchestrators,
    Talk,
}

impl SubscriberId {
    const COUNT: usize = 2;

    const fn index(self) -> usize {
        match self {
            SubscriberId::Orchestrators => 0,
            SubscriberId::Talk => 1,
        }
    }
}

const SUBSCRIBERS_MAX: usize = SubscriberId::COUNT;

const _: () = assert!(SUBSCRIBERS_MAX == SubscriberId::COUNT);

static SUBSCRIBERS: RwLock<[Option<Subscriber>; SUBSCRIBERS_MAX]> = RwLock::new([None, None]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    FlowStarted,
    FlowNotStarted,
    StepStarted,
    FlowPaused,
    FlowResumed,
    FlowRetried,
    FlowSwitched,
    FlowTakenOver,
    FlowAborted,
    FlowLanded,
    FlowDone,
    StepReported,
    PrOpened,
    ChecksFailing,
    ChecksPassing,
    PrMerged,
    PrClosed,
    PrCommented,
    PrReviewed,
    AgentWaiting,
    AgentStoppedWaiting,
    AgentEnded,
    ReviewPosted,
    AckPosted,
    IssueFiled,
    OrchestratorNote,
    OrchestratorEnded,
    NeedsYou,
    NeedsYouDone,
    RestartResumed,
    TalkQueue,
    AutomationCreated,
    AutomationUpdated,
    AutomationRemoved,
    AutomationRunStarted,
    AutomationRunFinished,
}

impl Kind {
    pub const ALL: [Kind; 36] = [
        Kind::FlowStarted,
        Kind::FlowNotStarted,
        Kind::StepStarted,
        Kind::FlowPaused,
        Kind::FlowResumed,
        Kind::FlowRetried,
        Kind::FlowSwitched,
        Kind::FlowTakenOver,
        Kind::FlowAborted,
        Kind::FlowLanded,
        Kind::FlowDone,
        Kind::StepReported,
        Kind::PrOpened,
        Kind::ChecksFailing,
        Kind::ChecksPassing,
        Kind::PrMerged,
        Kind::PrClosed,
        Kind::PrCommented,
        Kind::PrReviewed,
        Kind::AgentWaiting,
        Kind::AgentStoppedWaiting,
        Kind::AgentEnded,
        Kind::ReviewPosted,
        Kind::AckPosted,
        Kind::IssueFiled,
        Kind::OrchestratorNote,
        Kind::OrchestratorEnded,
        Kind::NeedsYou,
        Kind::NeedsYouDone,
        Kind::RestartResumed,
        Kind::TalkQueue,
        Kind::AutomationCreated,
        Kind::AutomationUpdated,
        Kind::AutomationRemoved,
        Kind::AutomationRunStarted,
        Kind::AutomationRunFinished,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Kind::FlowStarted => "flow_started",
            Kind::FlowNotStarted => "flow_not_started",
            Kind::StepStarted => "step_started",
            Kind::FlowPaused => "flow_paused",
            Kind::FlowResumed => "flow_resumed",
            Kind::FlowRetried => "flow_retried",
            Kind::FlowSwitched => "flow_switched",
            Kind::FlowTakenOver => "flow_taken_over",
            Kind::FlowAborted => "flow_aborted",
            Kind::FlowLanded => "flow_landed",
            Kind::FlowDone => "flow_done",
            Kind::StepReported => "step_reported",
            Kind::PrOpened => "pr_opened",
            Kind::ChecksFailing => "checks_failing",
            Kind::ChecksPassing => "checks_passing",
            Kind::PrMerged => "pr_merged",
            Kind::PrClosed => "pr_closed",
            Kind::PrCommented => "pr_commented",
            Kind::PrReviewed => "pr_reviewed",
            Kind::AgentWaiting => "agent_waiting",
            Kind::AgentStoppedWaiting => "agent_stopped_waiting",
            Kind::AgentEnded => "agent_ended",
            Kind::ReviewPosted => "review_posted",
            Kind::AckPosted => "ack_posted",
            Kind::IssueFiled => "issue_filed",
            Kind::OrchestratorNote => "orchestrator_note",
            Kind::OrchestratorEnded => "orchestrator_ended",
            Kind::NeedsYou => "needs_you",
            Kind::NeedsYouDone => "needs_you_done",
            Kind::RestartResumed => "restart_resumed",
            Kind::TalkQueue => "talk_queue",
            Kind::AutomationCreated => "automation_created",
            Kind::AutomationUpdated => "automation_updated",
            Kind::AutomationRemoved => "automation_removed",
            Kind::AutomationRunStarted => "automation_run_started",
            Kind::AutomationRunFinished => "automation_run_finished",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(text: &str) -> Result<Kind, String> {
        Kind::ALL
            .into_iter()
            .find(|kind| kind.name() == text)
            .ok_or_else(|| {
                let names: Vec<&str> = Kind::ALL.iter().map(|kind| kind.name()).collect();
                format!("{text:?} is no kind of event; one of {}", names.join(", "))
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawNotedTerminal", into = "RawNotedTerminal")]
pub struct NotedTerminal {
    pub id: NonZeroU32,
    pub made: Made,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNotedTerminal {
    id: NonZeroU32,
    made: String,
}

impl TryFrom<RawNotedTerminal> for NotedTerminal {
    type Error = String;

    fn try_from(raw: RawNotedTerminal) -> Result<Self, Self::Error> {
        let nanos = raw
            .made
            .trim()
            .parse::<u64>()
            .map_err(|_| "terminal made must be an unsigned integer".to_owned())?;
        Ok(Self {
            id: raw.id,
            made: Made::from_nanos(nanos),
        })
    }
}

impl From<NotedTerminal> for RawNotedTerminal {
    fn from(terminal: NotedTerminal) -> Self {
        Self {
            id: terminal.id,
            made: terminal.made.nanos().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noted {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<NotedTerminal>,
}

impl Noted {
    #[must_use]
    pub fn of(kind: Kind) -> Noted {
        Noted {
            kind,
            project: None,
            worktree: None,
            flow: None,
            step: None,
            agent: None,
            issue: None,
            pr: None,
            reason: None,
            detail: None,
            need: None,
            action: None,
            title: None,
            terminal: None,
        }
    }

    #[must_use]
    pub fn project(mut self, project: &str) -> Noted {
        self.project = Some(project.to_owned());
        self
    }

    #[must_use]
    pub fn worktree(mut self, worktree: &str) -> Noted {
        self.worktree = Some(worktree.to_owned());
        self
    }

    #[must_use]
    pub fn flow(mut self, flow: &str) -> Noted {
        self.flow = Some(flow.to_owned());
        self
    }

    #[must_use]
    pub fn step(mut self, step: &str) -> Noted {
        self.step = Some(step.to_owned());
        self
    }

    #[must_use]
    pub fn agent(mut self, agent: &str) -> Noted {
        self.agent = Some(agent.to_owned());
        self
    }

    #[must_use]
    pub fn issue(mut self, issue: &str) -> Noted {
        self.issue = Some(issue.to_owned());
        self
    }

    #[must_use]
    pub fn pr(mut self, pr: &str) -> Noted {
        self.pr = Some(pr.to_owned());
        self
    }

    #[must_use]
    pub fn reason(mut self, reason: &str) -> Noted {
        self.reason = Some(reason.to_owned());
        self
    }

    #[must_use]
    pub fn detail(mut self, detail: &str) -> Noted {
        self.detail = Some(detail.to_owned());
        self
    }

    #[must_use]
    pub fn need(mut self, need: u32) -> Noted {
        self.need = Some(need.to_string());
        self
    }

    #[must_use]
    pub fn action(mut self, action: &str) -> Noted {
        self.action = Some(action.to_owned());
        self
    }

    #[must_use]
    pub fn title(mut self, title: &str) -> Noted {
        self.title = Some(title.to_owned());
        self
    }

    #[must_use]
    pub fn terminal(mut self, id: NonZeroU32, made: Made) -> Noted {
        self.terminal = Some(NotedTerminal { id, made });
        self
    }

    fn placed(mut self, places: &BTreeMap<Dir, String>) -> Noted {
        if self.project.is_some() {
            return self;
        }
        let Some(worktree) = self.worktree.as_deref() else {
            return self;
        };
        let Ok(dir) = Dir::parse(worktree) else {
            return self;
        };
        self.project = places.get(&dir).cloned();
        self
    }

    fn clamped(self) -> Noted {
        let text = |field: Option<String>| field.map(|text| clamped(&text));
        Noted {
            kind: self.kind,
            project: text(self.project),
            worktree: text(self.worktree),
            flow: text(self.flow),
            step: text(self.step),
            agent: text(self.agent),
            issue: text(self.issue),
            pr: text(self.pr),
            reason: text(self.reason),
            detail: text(self.detail),
            need: text(self.need),
            action: text(self.action),
            title: text(self.title),
            terminal: self.terminal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub at: String,
    pub machine: String,
    #[serde(flatten)]
    pub noted: Noted,
}

impl Event {
    #[must_use]
    pub fn at(&self) -> Option<SystemTime> {
        parse_at(&self.at)
    }

    #[must_use]
    pub fn to_api(&self) -> api::JournalEvent {
        let noted = &self.noted;
        api::JournalEvent {
            at: self.at().map(prost_types::Timestamp::from),
            machine: self.machine.clone(),
            kind: noted.kind.name().to_owned(),
            project: noted.project.clone(),
            worktree: noted.worktree.clone(),
            flow: noted.flow.clone(),
            step: noted.step.clone(),
            agent: noted.agent.clone(),
            issue: noted.issue.clone(),
            pr: noted.pr.clone(),
            reason: noted.reason.clone(),
            detail: noted.detail.clone(),
            need: noted.need.clone(),
            action: noted.action.clone(),
            title: noted.title.clone(),
        }
    }
}

struct Journal {
    file: Rotated,
    machine: MachineId,
}

impl Journal {
    fn write(&self, noted: Noted, at: SystemTime) -> io::Result<()> {
        let event = Event {
            at: log::utc(at),
            machine: self.machine.to_string(),
            noted: noted.clamped(),
        };
        let mut line = serde_json::to_string(&event).map_err(io::Error::other)?;
        assert!(!line.contains('\n'), "a journal line is one line");
        assert!(line.len() < LINE_MAX, "a journal line is bounded");
        line.push('\n');
        let (mut file, unmoved) = self.file.appended()?;
        if let Some(error) = unmoved {
            log::say(&format!("{NAME} does not move to {NAME}.1: {error}"));
        }
        file.write_all(line.as_bytes())
    }
}

pub fn start(machine: MachineId) -> Result<(), String> {
    let path = state::path(NAME).map_err(|unset| unset.to_string())?;
    let file =
        Rotated::open(path.clone(), MAX).map_err(|error| format!("{}: {error}", path.display()))?;
    let _ = STARTED.set(Journal { file, machine });
    Ok(())
}

pub fn subscribe(slot: SubscriberId, on_note: impl Fn(&Noted, SystemTime) + Send + Sync + 'static) {
    let mut subscribers = SUBSCRIBERS.write().unwrap_or_else(PoisonError::into_inner);
    let index = slot.index();
    assert!(index < subscribers.len());
    subscribers[index] = Some(Box::new(on_note));
}

pub fn note(noted: Noted) {
    note_at(noted, SystemTime::now());
}

pub fn note_by_lune(noted: Noted) -> Result<(), String> {
    if STARTED.get().is_none() {
        start(crate::machine::kept()?)?;
    }
    note(noted);
    Ok(())
}

pub fn note_at(noted: Noted, at: SystemTime) {
    let noted = {
        let places = PLACES.read().unwrap_or_else(PoisonError::into_inner);
        noted.placed(&places)
    };
    let notified = noted.clone();
    if let Some(journal) = STARTED.get()
        && let Err(error) = journal.write(noted, at)
    {
        log::say(&format!("{NAME} is not written: {error}"));
    }
    let subscribers = SUBSCRIBERS.read().unwrap_or_else(PoisonError::into_inner);
    for on_note in subscribers.iter().flatten() {
        on_note(&notified, at);
    }
}

pub fn say(line: &str, noted: Noted) {
    log::say(line);
    note(noted);
}

pub fn places(projects: BTreeMap<Dir, String>) {
    assert!(projects.len() <= PLACES_MAX);
    *PLACES.write().unwrap_or_else(PoisonError::into_inner) = projects;
}

#[must_use]
pub fn project_of(folder: &Path) -> Option<String> {
    let places = PLACES.read().unwrap_or_else(PoisonError::into_inner);
    project_in(&places, folder)
}

fn project_in(places: &BTreeMap<Dir, String>, folder: &Path) -> Option<String> {
    folder.ancestors().find_map(|above| {
        let dir = Dir::parse(above.to_str()?).ok()?;
        places.get(&dir).cloned()
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub since: Option<SystemTime>,
    pub kinds: Vec<Kind>,
}

impl Asked {
    pub fn of(request: &api::JournalRequest) -> Result<Asked, String> {
        if request.kinds.len() > KINDS_MAX {
            return Err(format!("at most {KINDS_MAX} kinds are asked for"));
        }
        let kinds = request
            .kinds
            .iter()
            .map(|kind| kind.parse())
            .collect::<Result<Vec<Kind>, String>>()?;
        let since = match request.since {
            Some(since) => {
                Some(SystemTime::try_from(since).map_err(|error| format!("since: {error}"))?)
            }
            None => None,
        };
        Ok(Asked { since, kinds })
    }

    #[must_use]
    pub fn asked(&self, on: Option<api::On>) -> api::JournalRequest {
        api::JournalRequest {
            on,
            since: self.since.map(prost_types::Timestamp::from),
            kinds: self
                .kinds
                .iter()
                .map(|kind| kind.name().to_owned())
                .collect(),
        }
    }

    fn wants(&self, event: &Event) -> bool {
        let kind = self.kinds.is_empty() || self.kinds.contains(&event.noted.kind);
        let since = match self.since {
            None => true,
            Some(since) => event.at().is_some_and(|at| at >= since),
        };
        kind && since
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Read {
    pub events: Vec<Event>,
    pub cut: bool,
    pub unread: u32,
}

impl Read {
    #[must_use]
    pub fn answer(self) -> api::JournalResponse {
        api::JournalResponse {
            events: self.events.iter().map(Event::to_api).collect(),
            cut: self.cut,
            unread: self.unread,
        }
    }
}

pub fn read(asked: &Asked) -> Result<Read, String> {
    let path = state::path(NAME).map_err(|unset| unset.to_string())?;
    read_at(&path, asked).map_err(|error| format!("{}: {error}", path.display()))
}

fn read_at(path: &Path, asked: &Asked) -> io::Result<Read> {
    let moved = log::before(path);
    let (now, before) = opened_pair(path, &moved)?;
    let mut read = Read::default();
    let mut kept = VecDeque::new();
    for file in [before, now].into_iter().flatten() {
        read_lines(file, asked, &mut kept, &mut read)?;
    }
    read.events = kept.into();
    assert!(read.events.len() <= READ_MAX);
    Ok(read)
}

fn opened_pair(path: &Path, moved: &Path) -> io::Result<(Option<File>, Option<File>)> {
    let now = opened_if_there(path)?;
    let before = opened_if_there(moved)?;
    let rotated = match (&now, &before) {
        (Some(now), Some(_)) => !log::same_file(now, path)?,
        _ => false,
    };
    if rotated {
        return Ok((opened_if_there(path)?, before));
    }
    Ok((now, before))
}

fn opened_if_there(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_lines(
    file: File,
    asked: &Asked,
    kept: &mut VecDeque<Event>,
    read: &mut Read,
) -> io::Result<()> {
    let mut lines = BufReader::new(file.take(MAX * 2));
    let mut line = Vec::new();
    loop {
        line.clear();
        let taken = (&mut lines)
            .take(u64::try_from(LINE_MAX).expect("LINE_MAX fits u64"))
            .read_until(b'\n', &mut line)?;
        if taken == 0 {
            return Ok(());
        }
        if line.last() != Some(&b'\n') {
            read.unread = read.unread.saturating_add(1);
            if taken == LINE_MAX {
                skip_line(&mut lines)?;
            }
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Event>(&line) else {
            read.unread = read.unread.saturating_add(1);
            continue;
        };
        if !asked.wants(&event) {
            continue;
        }
        if kept.len() == READ_MAX {
            kept.pop_front();
            read.cut = true;
        }
        kept.push_back(event);
    }
}

fn skip_line(lines: &mut impl io::BufRead) -> io::Result<()> {
    let mut skipped = Vec::new();
    loop {
        skipped.clear();
        let taken = lines
            .take(u64::try_from(LINE_MAX).expect("LINE_MAX fits u64"))
            .read_until(b'\n', &mut skipped)?;
        if taken == 0 || skipped.last() == Some(&b'\n') {
            return Ok(());
        }
    }
}

#[must_use]
pub fn parse_at(text: &str) -> Option<SystemTime> {
    let (whole, millis) = match text.strip_suffix('Z')?.split_once('.') {
        Some((whole, fraction)) => {
            if fraction.len() != 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            (whole, fraction.parse::<u64>().ok()?)
        }
        None => (text.strip_suffix('Z')?, 0),
    };
    assert!(millis < 1000);
    let seconds = parse_rfc3339_utc(&format!("{whole}Z"))?;
    seconds.checked_add(Duration::from_millis(millis))
}

#[must_use]
pub fn clamped(text: &str) -> String {
    let mut kept = String::new();
    for character in text.trim().chars() {
        if kept.len() + character.len_utf8() > TEXT_MAX {
            kept.push('…');
            break;
        }
        if character.is_control() {
            kept.push(' ');
        } else {
            kept.push(character);
        }
    }
    assert!(kept.len() <= TEXT_MAX + '…'.len_utf8());
    kept
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    use lune_protocol::machine::MachineId;

    use super::{
        Asked, Event, Journal, Kind, LINE_MAX, MAX, NAME, Noted, READ_MAX, TEXT_MAX, parse_at,
        read_at,
    };
    use crate::log::{self, Rotated};

    fn journal(path: &std::path::Path) -> Journal {
        Journal {
            file: Rotated::open(path.to_path_buf(), MAX).unwrap(),
            machine: MachineId::of(0xabc).unwrap(),
        }
    }

    fn at(seconds: u64) -> std::time::SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn an_event_is_one_json_line_with_only_the_fields_it_has() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        let paused = Noted::of(Kind::FlowPaused)
            .worktree("/w/feat")
            .flow("default")
            .step("implement")
            .reason("step_failed")
            .detail("it said:\nno");
        journal.write(paused, at(1_793_282_592)).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(
            written,
            "{\"at\":\"2026-10-29T14:03:12.000Z\",\"machine\":\"0000000000000abc\",\
             \"kind\":\"flow_paused\",\"worktree\":\"/w/feat\",\"flow\":\"default\",\
             \"step\":\"implement\",\"reason\":\"step_failed\",\"detail\":\"it said: no\"}\n"
        );
        let read = read_at(&path, &Asked::default()).unwrap();
        let [event] = read.events.as_slice() else {
            panic!("{read:?}");
        };
        assert_eq!(event.at(), Some(at(1_793_282_592)));
        assert_eq!(event.noted.kind, Kind::FlowPaused);
        assert_eq!(event.noted.detail.as_deref(), Some("it said: no"));
    }

    #[test]
    fn text_is_bounded() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        let long = "é".repeat(TEXT_MAX);
        let mut noted = Noted::of(Kind::IssueFiled);
        noted.detail = Some(long.clone());
        noted.worktree = Some(long.clone());
        journal.write(noted, at(0)).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.len() < LINE_MAX);
        let read = read_at(&path, &Asked::default()).unwrap();
        let detail = read.events[0].noted.detail.clone().unwrap();
        assert!(detail.ends_with('…'), "{detail}");
        assert!(detail.len() <= TEXT_MAX + '…'.len_utf8());
    }

    #[test]
    fn events_read_oldest_first_by_time_and_kind() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        let kinds = [
            Kind::FlowStarted,
            Kind::PrOpened,
            Kind::FlowPaused,
            Kind::PrMerged,
        ];
        for (second, kind) in kinds.into_iter().enumerate() {
            let second = u64::try_from(second).unwrap();
            journal.write(Noted::of(kind), at(100 + second)).unwrap();
        }
        let kinds_of = |asked: &Asked| -> Vec<Kind> {
            let read = read_at(&path, asked).unwrap();
            read.events.iter().map(|event| event.noted.kind).collect()
        };
        assert_eq!(kinds_of(&Asked::default()), kinds);
        let since = Asked {
            since: Some(at(102)),
            kinds: Vec::new(),
        };
        assert_eq!(kinds_of(&since), [Kind::FlowPaused, Kind::PrMerged]);
        let pulls = Asked {
            since: None,
            kinds: vec![Kind::PrOpened, Kind::PrMerged],
        };
        assert_eq!(kinds_of(&pulls), [Kind::PrOpened, Kind::PrMerged]);
        let both = Asked {
            since: Some(at(102)),
            kinds: vec![Kind::PrOpened, Kind::PrMerged],
        };
        assert_eq!(kinds_of(&both), [Kind::PrMerged]);
    }

    #[test]
    fn rotation_keeps_the_journal_to_two_bounded_files_and_reads_across_them() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let moved = log::before(&path);
        let journal = journal(&path);
        let detail = "x".repeat(TEXT_MAX);
        let mut written = 0_u64;
        let mut count = 0_u64;
        while written < MAX * 5 {
            let noted = Noted::of(Kind::StepReported).detail(&format!("{count} {detail}"));
            journal.write(noted, at(count)).unwrap();
            count += 1;
            written += u64::try_from(TEXT_MAX).unwrap();
        }
        let line_max = u64::try_from(LINE_MAX).unwrap();
        let now = fs::metadata(&path).unwrap().len();
        let before = fs::metadata(&moved).unwrap().len();
        assert!(now < MAX + line_max, "{now}");
        assert!(before < MAX + line_max, "{before}");
        let entries = fs::read_dir(state.path()).unwrap().count();
        assert_eq!(
            entries, 2,
            "only the journal and the one before it are kept"
        );

        let read = read_at(&path, &Asked::default()).unwrap();
        assert_ne!(read.events, Vec::new());
        assert_eq!(read.unread, 0);
        let numbers: Vec<u64> = read
            .events
            .iter()
            .map(|event| {
                let detail = event.noted.detail.as_deref().unwrap();
                detail.split_once(' ').unwrap().0.parse().unwrap()
            })
            .collect();
        assert!(numbers.is_sorted(), "{numbers:?}");
        assert_eq!(numbers.last(), Some(&(count - 1)));
        assert!(numbers.windows(2).all(|pair| pair[1] == pair[0] + 1));
    }

    #[test]
    fn a_read_keeps_the_newest_events_and_says_it_was_cut() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        let extra = 5;
        for second in 0..(READ_MAX + extra) {
            let second = u64::try_from(second).unwrap();
            journal
                .write(Noted::of(Kind::AgentEnded), at(second))
                .unwrap();
        }
        let read = read_at(&path, &Asked::default()).unwrap();
        assert!(read.cut);
        assert_eq!(read.events.len(), READ_MAX);
        let first = u64::try_from(extra).unwrap();
        assert_eq!(read.events[0].at(), Some(at(first)));
    }

    #[test]
    fn lines_that_do_not_read_are_counted_and_skipped() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        journal.write(Noted::of(Kind::PrClosed), at(1)).unwrap();
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("not json\n");
        text.push_str(
            "{\"at\":\"2026-10-29T14:03:12.000Z\",\"machine\":\"m\",\"kind\":\"from_later\"}\n",
        );
        text.push_str(&"y".repeat(LINE_MAX * 2));
        text.push('\n');
        fs::write(&path, text).unwrap();
        journal.write(Noted::of(Kind::PrOpened), at(2)).unwrap();
        let read = read_at(&path, &Asked::default()).unwrap();
        let kinds: Vec<Kind> = read.events.iter().map(|event| event.noted.kind).collect();
        assert_eq!(kinds, [Kind::PrClosed, Kind::PrOpened]);
        assert_eq!(read.unread, 3);
    }

    #[test]
    fn an_absent_journal_reads_as_none() {
        let state = tempfile::tempdir().unwrap();
        let read = read_at(&state.path().join(NAME), &Asked::default()).unwrap();
        assert_eq!(read.events, Vec::<Event>::new());
    }

    #[test]
    fn the_time_of_an_event_reads_back_to_the_millisecond() {
        let then = at(1_793_282_592) + Duration::from_millis(481);
        assert_eq!(parse_at(&log::utc(then)), Some(then));
        assert_eq!(parse_at("2026-10-29T14:03:12Z"), Some(at(1_793_282_592)));
        for unread in [
            "",
            "2026-10-29T14:03:12.4Z",
            "2026-10-29 14:03:12.481Z",
            "x",
        ] {
            assert_eq!(parse_at(unread), None, "{unread}");
        }
    }

    #[test]
    fn every_kind_reads_back_from_its_name() {
        for kind in Kind::ALL {
            assert_eq!(kind.name().parse::<Kind>(), Ok(kind));
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(json, format!("\"{}\"", kind.name()));
        }
        assert!("flow".parse::<Kind>().is_err());
    }

    #[test]
    fn a_worktree_s_project_is_filled_in_from_where_projects_are() {
        let dir = lune_domain::projects::Dir::parse("/w/lune/feat").unwrap();
        let places = std::collections::BTreeMap::from([(dir, "lune".to_owned())]);
        let noted = Noted::of(Kind::FlowStarted).worktree("/w/lune/feat");
        assert_eq!(noted.placed(&places).project.as_deref(), Some("lune"));
        let elsewhere = Noted::of(Kind::FlowStarted).worktree("/w/other");
        assert_eq!(elsewhere.placed(&places).project, None);
        let named = Noted::of(Kind::FlowStarted)
            .worktree("/w/lune/feat")
            .project("kept");
        assert_eq!(named.placed(&places).project.as_deref(), Some("kept"));
    }

    #[test]
    fn a_folder_s_project_is_the_one_of_the_worktree_it_is_in() {
        let dir = lune_domain::projects::Dir::parse("/w/lune/main").unwrap();
        let places = std::collections::BTreeMap::from([(dir, "lune".to_owned())]);
        let project = |folder: &str| super::project_in(&places, std::path::Path::new(folder));
        assert_eq!(project("/w/lune/main").as_deref(), Some("lune"));
        assert_eq!(
            project("/w/lune/main/crates/luned").as_deref(),
            Some("lune")
        );
        assert_eq!(project("/w/lune"), None);
        assert_eq!(project("/w/lune/mainly"), None);
    }

    #[test]
    fn a_need_s_id_and_action_are_kept_on_its_line() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        let needed = Noted::of(Kind::NeedsYou)
            .project("elo")
            .need(7)
            .detail("gh's token lacks the workflow scope")
            .action("gh auth refresh -s workflow");
        journal.write(needed.clone(), at(5)).unwrap();
        let read = read_at(&path, &Asked::default()).unwrap();
        let [event] = read.events.as_slice() else {
            panic!("{read:?}");
        };
        assert_eq!(event.noted, needed);
        let api = event.to_api();
        assert_eq!(api.kind, "needs_you");
        assert_eq!(api.need.as_deref(), Some("7"));
        assert_eq!(api.action.as_deref(), Some("gh auth refresh -s workflow"));
    }

    #[test]
    fn an_agent_waiting_terminal_round_trips_through_journal_jsonl() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let journal = journal(&path);
        let waiting = Noted::of(Kind::AgentWaiting)
            .project("lune")
            .agent("claude")
            .reason("permission")
            .detail("a permission prompt")
            .terminal(
                std::num::NonZeroU32::new(7).unwrap(),
                lune_protocol::made::Made::from_nanos(123_456_789),
            );
        journal.write(waiting.clone(), at(10)).unwrap();
        let read = read_at(&path, &Asked::default()).unwrap();
        assert_eq!(read.unread, 0);
        let [event] = read.events.as_slice() else {
            panic!("{read:?}");
        };
        assert_eq!(event.noted, waiting);
    }
}

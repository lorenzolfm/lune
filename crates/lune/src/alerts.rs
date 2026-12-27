use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::projects::ProjectId;
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::program_status::Message;
use lune_protocol::said::Said;
use luned::api::Agent;
use luned::log;
use luned::notifications::{CategoryMode, NotificationCategory, NotificationsConfig};
use luned::transcripts::{Reading, SessionId, TAILS_BYTES, TranscriptEnd, Turn, one_line};

use crate::brief;
use crate::host::{Event, Events, no_service};
use crate::jobs;
use crate::machines::Machine;
use crate::mutes::{Mutes, Toggled, Within};
use crate::picker::{Here, Seated};
use crate::scopes;
use crate::sidebar::{TerminalPlace, ViewPlace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Silenced {
    Off,
    MachineInConfig,
    Muted(Within),
}

impl fmt::Display for Silenced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Silenced::Off => "config.toml turns notifications off",
            Silenced::MachineInConfig => "config.toml mutes the machine",
            Silenced::Muted(Within::Machine) => "its machine is muted",
            Silenced::Muted(Within::Project(_)) => "its project is muted",
            Silenced::Muted(Within::Worktree(..)) => "its worktree is muted",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MuteState {
    #[default]
    Unmuted,
    Muted,
    Silenced,
    MutedAndSilenced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MuteNow {
    Muted,
    Unmuted,
    StillSilent(Silenced),
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct MuteToggled {
    pub now: MuteNow,
    pub lost: Option<String>,
    pub acts: Vec<Act>,
}

fn silenced(
    config: &NotificationsConfig,
    mutes: &Mutes,
    on: &Machine,
    within: Within,
) -> Option<Silenced> {
    if !config.enabled {
        return Some(Silenced::Off);
    }
    let in_config = match on {
        Machine::Local => config.muted_machines.here,
        Machine::Remote(destination) => config.muted_machines.remotes.contains(destination),
    };
    if in_config {
        return Some(Silenced::MachineInConfig);
    }
    mutes.silencing(on, within).map(Silenced::Muted)
}

fn posts(config: &NotificationsConfig, want: &Want, has_message: bool) -> bool {
    let on = |category| config.mode_for(category) != CategoryMode::Off;
    match want {
        Want::Done => on(NotificationCategory::Done),
        Want::Error => on(NotificationCategory::Error),
        Want::Wait(Wait::Input) => on(NotificationCategory::Asked),
        Want::Wait(Wait::Auth) => on(NotificationCategory::Auth),
        Want::Wait(Wait::Other(_) | Wait::Unsaid) => on(NotificationCategory::Wants),
        Want::Wait(Wait::Permission) => {
            on(NotificationCategory::Permission) || (!has_message && on(NotificationCategory::Plan))
        }
    }
}

pub const HELD: Duration = Duration::from_secs(6);

const SHARE_BYTES: usize = 256 * 1024;

const _: () = assert!(SHARE_BYTES > 0);
const _: () = assert!(SHARE_BYTES <= TAILS_BYTES);

const BODY_CHARS: usize = 150;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub on: Machine,
    pub pid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    Permission,
    Input,
    Auth,
    Other(Said),
    Unsaid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Doing {
    Busy,
    Idle,
    Stopped,
    Done {
        message: Option<Message>,
    },
    Error {
        message: Option<Message>,
    },
    Waiting {
        wait: Wait,
        message: Option<Message>,
        since: Option<SystemTime>,
    },
    Quiet,
}

impl Doing {
    pub fn of(agent: &Agent) -> Doing {
        match AgentStatus::of_api(agent) {
            AgentStatus::Working => Doing::Busy,
            AgentStatus::Idle => Doing::Idle,
            AgentStatus::Stopped => Doing::Stopped,
            AgentStatus::Done { message } => Doing::Done { message },
            AgentStatus::Error { message } => Doing::Error { message },
            AgentStatus::Blocked { reason, message } => {
                let wait = match reason {
                    BlockedReason::Permission => Wait::Permission,
                    BlockedReason::Question => Wait::Input,
                    BlockedReason::Auth => Wait::Auth,
                    BlockedReason::Dialog => return Doing::Quiet,
                    BlockedReason::Other(word) => Wait::Other(word),
                    BlockedReason::Unspecified => Wait::Unsaid,
                };
                let since = agent.status_since.and_then(|at| at.try_into().ok());
                Doing::Waiting {
                    wait,
                    message,
                    since,
                }
            }
            AgentStatus::Shell | AgentStatus::Other(_) | AgentStatus::Unreported => Doing::Quiet,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    Wait(Wait),
    Done,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub number: u64,
    pub key: Key,
    pub want: Want,
    pub message: Option<Message>,
    pub label: String,
    pub transcript: Option<SessionId>,
    pub again: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Read(Due),
    Close(Key),
}

#[derive(Debug)]
pub enum Reach {
    Heard {
        agents: Vec<Seated>,
        listed: Vec<ProjectId>,
        unlisted: Vec<ProjectId>,
    },
    Away,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Told {
    Not,
    Reading(u64),
    Shown,
}

impl Told {
    fn is_up(self) -> bool {
        match self {
            Told::Reading(_) | Told::Shown => true,
            Told::Not => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    Held(Instant),
    Told(Told),
}

#[derive(Debug)]
enum State {
    Busy,
    Idle(Told),
    Stopped,
    Done {
        message: Option<Message>,
        told: Told,
    },
    Error {
        message: Option<Message>,
        told: Told,
    },
    Waiting {
        wait: Wait,
        message: Option<Message>,
        since: Option<SystemTime>,
        hold: Hold,
    },
    Quiet,
}

impl State {
    fn new(doing: Doing, now: Instant, as_is: bool) -> State {
        match doing {
            Doing::Busy => State::Busy,
            Doing::Idle => State::Idle(Told::Not),
            Doing::Stopped => State::Stopped,
            Doing::Done { message } => State::Done {
                message,
                told: Told::Not,
            },
            Doing::Error { message } => State::Error {
                message,
                told: Told::Not,
            },
            Doing::Waiting {
                wait,
                message,
                since,
            } => {
                let hold = if as_is {
                    Hold::Told(Told::Not)
                } else {
                    Hold::Held(now)
                };
                State::Waiting {
                    wait,
                    message,
                    since,
                    hold,
                }
            }
            Doing::Quiet => State::Quiet,
        }
    }

    fn is(&self, doing: &Doing) -> bool {
        match (self, doing) {
            (State::Busy, Doing::Busy)
            | (State::Idle(_), Doing::Idle)
            | (State::Stopped, Doing::Stopped)
            | (State::Quiet, Doing::Quiet) => true,
            (State::Done { message, .. }, Doing::Done { message: now })
            | (State::Error { message, .. }, Doing::Error { message: now }) => message == now,
            (
                State::Waiting {
                    wait,
                    message,
                    since,
                    ..
                },
                Doing::Waiting {
                    wait: now,
                    message: now_message,
                    since: from,
                },
            ) => wait == now && message == now_message && since == from,
            _ => false,
        }
    }

    fn told(&mut self) -> Option<&mut Told> {
        match self {
            State::Idle(told)
            | State::Done { told, .. }
            | State::Error { told, .. }
            | State::Waiting {
                hold: Hold::Told(told),
                ..
            } => Some(told),
            State::Busy
            | State::Stopped
            | State::Waiting {
                hold: Hold::Held(_),
                ..
            }
            | State::Quiet => None,
        }
    }

    fn is_up(&self) -> bool {
        match self {
            State::Idle(told)
            | State::Done { told, .. }
            | State::Error { told, .. }
            | State::Waiting {
                hold: Hold::Told(told),
                ..
            } => told.is_up(),
            State::Busy
            | State::Stopped
            | State::Waiting {
                hold: Hold::Held(_),
                ..
            }
            | State::Quiet => false,
        }
    }

    fn down(&mut self) {
        match self {
            State::Idle(told) | State::Done { told, .. } | State::Error { told, .. } => {
                *told = Told::Not;
            }
            State::Waiting { hold, .. } => *hold = Hold::Told(Told::Not),
            State::Busy | State::Stopped | State::Quiet => {}
        }
    }
}

#[derive(Debug)]
struct Followed {
    state: State,
    place: TerminalPlace,
    label: String,
    transcript: Option<SessionId>,
}

impl Followed {
    fn within(&self) -> Within {
        Within::Worktree(self.place.listed().project(), self.place.worktree())
    }

    fn does(
        &mut self,
        key: &Key,
        doing: Doing,
        now: Instant,
        numbered: &mut u64,
        quiet: bool,
        config: &NotificationsConfig,
    ) -> Vec<Act> {
        if self.state.is(&doing) {
            return Vec::new();
        }
        let mut acts = Vec::new();
        if self.state.is_up() {
            acts.push(Act::Close(key.clone()));
        }
        self.state = match (&self.state, doing) {
            (State::Busy, Doing::Idle) if !quiet && posts(config, &Want::Done, false) => {
                *numbered += 1;
                acts.push(Act::Read(self.due(key, *numbered, Want::Done, None, false)));
                State::Idle(Told::Reading(*numbered))
            }
            (State::Busy, Doing::Done { message })
                if !quiet && posts(config, &Want::Done, message.is_some()) =>
            {
                *numbered += 1;
                acts.push(Act::Read(self.due(
                    key,
                    *numbered,
                    Want::Done,
                    message.clone(),
                    false,
                )));
                State::Done {
                    message,
                    told: Told::Reading(*numbered),
                }
            }
            (_, Doing::Error { message })
                if !quiet && posts(config, &Want::Error, message.is_some()) =>
            {
                *numbered += 1;
                acts.push(Act::Read(self.due(
                    key,
                    *numbered,
                    Want::Error,
                    message.clone(),
                    false,
                )));
                State::Error {
                    message,
                    told: Told::Reading(*numbered),
                }
            }
            (_, doing) => State::new(doing, now, false),
        };
        acts
    }

    fn due(
        &self,
        key: &Key,
        number: u64,
        want: Want,
        message: Option<Message>,
        again: bool,
    ) -> Due {
        let (key, label, transcript) = (key.clone(), self.label.clone(), self.transcript.clone());
        Due {
            number,
            key,
            want,
            message,
            label,
            transcript,
            again,
        }
    }
}

#[derive(Default)]
pub struct Alerts {
    followed: HashMap<Key, Followed>,
    listed: HashMap<Machine, HashSet<ProjectId>>,
    numbered: u64,
    focused: bool,
    config: NotificationsConfig,
    mutes: Mutes,
}

impl Alerts {
    pub fn new(focused: bool) -> Alerts {
        Alerts {
            focused,
            ..Alerts::default()
        }
    }

    pub fn with_config(focused: bool, config: NotificationsConfig, mutes: Mutes) -> Alerts {
        Alerts {
            focused,
            config,
            mutes,
            ..Alerts::default()
        }
    }

    #[must_use]
    pub fn config(&self) -> &NotificationsConfig {
        &self.config
    }

    #[must_use]
    pub fn silenced(&self, on: &Machine, within: Within) -> Option<Silenced> {
        silenced(&self.config, &self.mutes, on, within)
    }

    #[must_use]
    pub fn mute_state(&self, on: &Machine, within: Within) -> MuteState {
        let direct = self.mutes.is_muted(on, within);
        let externally_silenced = self
            .silenced(on, within)
            .is_some_and(|why| why != Silenced::Muted(within));
        match (direct, externally_silenced) {
            (false, false) => MuteState::Unmuted,
            (true, false) => MuteState::Muted,
            (false, true) => MuteState::Silenced,
            (true, true) => MuteState::MutedAndSilenced,
        }
    }

    pub fn toggle_mute(&mut self, on: &Machine, within: Within) -> MuteToggled {
        let Toggled {
            muted,
            sharing_lost,
        } = self.mutes.toggle(on, within);
        let lost = if sharing_lost {
            self.mutes.lost().map(str::to_owned)
        } else {
            None
        };
        let now = match (muted, self.silenced(on, within)) {
            (true, _) => MuteNow::Muted,
            (false, None) => MuteNow::Unmuted,
            (false, Some(still)) => MuteNow::StillSilent(still),
        };
        MuteToggled {
            now,
            lost,
            acts: self.close_silenced(),
        }
    }

    pub fn apply_mutes(&mut self, update: scopes::Update) -> Vec<Act> {
        if !self.mutes.apply(update) {
            return Vec::new();
        }
        self.close_silenced()
    }

    fn close_silenced(&mut self) -> Vec<Act> {
        let mut acts = Vec::new();
        for (key, followed) in &mut self.followed {
            if silenced(&self.config, &self.mutes, &key.on, followed.within()).is_none() {
                continue;
            }
            if followed.state.is_up() {
                acts.push(Act::Close(key.clone()));
            }
            followed.state.down();
        }
        acts
    }

    pub fn focus(&mut self, focused: bool) -> Vec<Act> {
        let took = focused && !self.focused;
        self.focused = focused;
        let mut acts = Vec::new();
        if !took {
            return acts;
        }
        for (key, followed) in &mut self.followed {
            if let State::Idle(told) | State::Done { told, .. } | State::Error { told, .. } =
                &mut followed.state
                && told.is_up()
            {
                acts.push(Act::Close(key.clone()));
                *told = Told::Not;
            }
        }
        acts
    }

    pub fn heard(&mut self, machines: Vec<(Machine, Reach)>, now: Instant) -> Vec<Act> {
        let mut acts = Vec::new();
        let watched: HashSet<Machine> = machines.iter().map(|(on, _)| on.clone()).collect();
        self.followed.retain(|key, followed| {
            let kept = watched.contains(&key.on);
            if !kept && followed.state.is_up() {
                acts.push(Act::Close(key.clone()));
            }
            kept
        });
        self.listed.retain(|on, _| watched.contains(on));
        for (on, reach) in machines {
            let Reach::Heard {
                agents,
                listed,
                unlisted,
            } = reach
            else {
                continue;
            };
            let before = self.listed.insert(on.clone(), listed.into_iter().collect());
            let mut running = HashSet::with_capacity(agents.len());
            for seated in agents {
                let Seated {
                    pid,
                    place,
                    label,
                    transcript,
                    doing,
                    ..
                } = seated;
                let key = Key {
                    on: on.clone(),
                    pid,
                };
                if let Some(followed) = self.followed.get_mut(&key) {
                    followed.place = place;
                    followed.label = label;
                    followed.transcript = transcript;
                    let quiet = self.focused
                        || silenced(&self.config, &self.mutes, &key.on, followed.within())
                            .is_some();
                    acts.extend(followed.does(
                        &key,
                        doing,
                        now,
                        &mut self.numbered,
                        quiet,
                        &self.config,
                    ));
                } else {
                    let placed = before
                        .as_ref()
                        .is_some_and(|was| was.contains(&place.listed().project()));
                    let state = State::new(doing, now, !placed);
                    self.followed.insert(
                        key.clone(),
                        Followed {
                            state,
                            place,
                            label,
                            transcript,
                        },
                    );
                }
                running.insert(key);
            }
            self.followed.retain(|key, followed| {
                let ended = key.on == on
                    && !running.contains(key)
                    && !unlisted.contains(&followed.place.listed().project());
                if ended && followed.state.is_up() {
                    acts.push(Act::Close(key.clone()));
                }
                !ended
            });
        }
        acts
    }

    pub fn at(&self, here: Option<&Here>) -> Vec<Key> {
        let Some(Here::View { on, place }) = here else {
            return Vec::new();
        };
        let mut keys: Vec<Key> = (self.followed.iter())
            .filter(|(key, followed)| key.on == *on && followed.place.matches_view(place))
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort_by_key(|key| key.pid);
        keys
    }

    pub fn looked(&mut self, keys: &[Key]) -> Vec<Act> {
        let mut acts = Vec::new();
        for key in keys {
            let Some(followed) = self.followed.get_mut(key) else {
                continue;
            };
            if followed.state.is_up() {
                acts.push(Act::Close(key.clone()));
            }
            followed.state.down();
        }
        acts
    }

    pub fn due(&self) -> Option<Instant> {
        let held = self
            .followed
            .values()
            .filter_map(|followed| match followed.state {
                State::Waiting {
                    hold: Hold::Held(at),
                    ..
                } => Some(at + HELD),
                State::Busy
                | State::Idle(_)
                | State::Stopped
                | State::Done { .. }
                | State::Error { .. }
                | State::Waiting {
                    hold: Hold::Told(_),
                    ..
                }
                | State::Quiet => None,
            });
        held.min()
    }

    pub fn ticked(&mut self, now: Instant) -> Vec<Act> {
        let mut acts = Vec::new();
        for (key, followed) in &mut self.followed {
            let within = followed.within();
            let State::Waiting {
                wait,
                message,
                hold,
                ..
            } = &mut followed.state
            else {
                continue;
            };
            let Hold::Held(at) = *hold else {
                continue;
            };
            if now < at + HELD {
                continue;
            }
            let want = Want::Wait(wait.clone());
            if silenced(&self.config, &self.mutes, &key.on, within).is_some()
                || !posts(&self.config, &want, message.is_some())
            {
                *hold = Hold::Told(Told::Not);
                continue;
            }
            self.numbered += 1;
            *hold = Hold::Told(Told::Reading(self.numbered));
            let message = message.clone();
            acts.push(Act::Read(followed.due(
                key,
                self.numbered,
                want,
                message,
                false,
            )));
        }
        acts
    }

    pub fn again(&mut self) -> Vec<Act> {
        let mut acts = Vec::new();
        for (key, followed) in &mut self.followed {
            let within = followed.within();
            let (wait, message) = match &mut followed.state {
                State::Idle(told) | State::Done { told, .. } | State::Error { told, .. } => {
                    *told = Told::Not;
                    continue;
                }
                State::Waiting {
                    wait,
                    message,
                    hold: Hold::Told(told),
                    ..
                } if *told == Told::Shown => {
                    let want = Want::Wait(wait.clone());
                    if silenced(&self.config, &self.mutes, &key.on, within).is_some()
                        || !posts(&self.config, &want, message.is_some())
                    {
                        *told = Told::Not;
                        continue;
                    }
                    self.numbered += 1;
                    *told = Told::Reading(self.numbered);
                    (wait.clone(), message.clone())
                }
                State::Busy | State::Stopped | State::Waiting { .. } | State::Quiet => continue,
            };
            acts.push(Act::Read(followed.due(
                key,
                self.numbered,
                Want::Wait(wait),
                message,
                true,
            )));
        }
        acts
    }

    pub fn read(&mut self, read: &Read) -> bool {
        let Some(followed) = self.followed.get_mut(&read.alert.key) else {
            return false;
        };
        let on = &read.alert.key.on;
        let blocked = silenced(&self.config, &self.mutes, on, followed.within()).is_some()
            || self.config.mode_for(read.alert.kind.category()) == CategoryMode::Off;
        match followed.state.told() {
            Some(told) if *told == Told::Reading(read.number) => {
                if blocked {
                    *told = Told::Not;
                    false
                } else {
                    *told = Told::Shown;
                    true
                }
            }
            Some(_) | None => false,
        }
    }

    pub fn clicked(&mut self, key: &Key) -> Option<ViewPlace> {
        let followed = self.followed.get_mut(key)?;
        followed.state.down();
        Some(followed.place.view_place())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Asked,
    Plan,
    Permission,
    Auth,
    Wants,
    Done,
    Error,
}

impl Kind {
    #[must_use]
    pub const fn category(self) -> NotificationCategory {
        match self {
            Kind::Asked => NotificationCategory::Asked,
            Kind::Plan => NotificationCategory::Plan,
            Kind::Permission => NotificationCategory::Permission,
            Kind::Auth => NotificationCategory::Auth,
            Kind::Wants => NotificationCategory::Wants,
            Kind::Done => NotificationCategory::Done,
            Kind::Error => NotificationCategory::Error,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sound {
    Question,
    Bell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub key: Key,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    pub sound: Option<Sound>,
}

impl Alert {
    pub fn of(due: &Due, end: Option<&TranscriptEnd>, config: &NotificationsConfig) -> Alert {
        let turn = end.map_or_default(Turn::of);
        let tool = turn.tool.as_ref();
        let message = due.message.as_ref().map(Message::as_str);
        let (kind, body) = match (&due.want, message, tool) {
            (Want::Done, Some(message), _) => (Kind::Done, message.to_owned()),
            (Want::Done, None, _) => (
                Kind::Done,
                turn.said.map_or_else(
                    || "Its turn is over".to_owned(),
                    |said| said.as_str().to_owned(),
                ),
            ),
            (Want::Error, Some(message), _) => (Kind::Error, message.to_owned()),
            (Want::Error, None, _) => (Kind::Error, "Its turn failed".to_owned()),
            (Want::Wait(Wait::Permission), None, Some(tool)) if tool.name() == "ExitPlanMode" => {
                (Kind::Plan, "Waiting on your review".to_owned())
            }
            (Want::Wait(Wait::Permission), Some(message), _) => {
                (Kind::Permission, message.to_owned())
            }
            (Want::Wait(Wait::Permission), None, tool) => {
                let body = match tool {
                    Some(tool) => match tool.what() {
                        Some(what) => format!("{}: {what}", tool.name()),
                        None => tool.name().to_owned(),
                    },
                    None => "Waiting on your permission".to_owned(),
                };
                (Kind::Permission, body)
            }
            (Want::Wait(Wait::Input), Some(message), _) => (Kind::Asked, message.to_owned()),
            (Want::Wait(Wait::Input), None, tool) => {
                let asked = tool.filter(|tool| {
                    matches!(
                        tool.name(),
                        "AskUserQuestion"
                            | "ask_question"
                            | "request_user_input"
                            | "request_user_input_async"
                    )
                });
                let question = asked.and_then(|tool| tool.what());
                (
                    Kind::Asked,
                    question.unwrap_or("Waiting on your answer").to_owned(),
                )
            }
            (Want::Wait(Wait::Auth), Some(message), _) => (Kind::Auth, message.to_owned()),
            (Want::Wait(Wait::Auth), None, _) => {
                (Kind::Auth, "Waiting for you to sign in".to_owned())
            }
            (Want::Wait(Wait::Other(_) | Wait::Unsaid), Some(message), _) => {
                (Kind::Wants, message.to_owned())
            }
            (Want::Wait(Wait::Other(word)), None, _) => (Kind::Wants, word.as_str().to_owned()),
            (Want::Wait(Wait::Unsaid), None, _) => (Kind::Wants, "Waiting on you".to_owned()),
        };
        let headline = match kind {
            Kind::Asked => "asked you something",
            Kind::Plan => "has a plan for you",
            Kind::Permission => "needs permission",
            Kind::Auth => "needs sign-in",
            Kind::Wants => "needs you",
            Kind::Done => "done",
            Kind::Error => "failed",
        };
        let title = match &due.key.on {
            Machine::Local => format!("{} — {headline}", due.label),
            Machine::Remote(destination) => format!("{} on {destination} — {headline}", due.label),
        };
        let sound = match config.mode_for(kind.category()) {
            CategoryMode::System => match kind {
                Kind::Asked | Kind::Plan => Some(Sound::Question),
                Kind::Permission | Kind::Auth | Kind::Wants | Kind::Error | Kind::Done => {
                    Some(Sound::Bell)
                }
            },
            CategoryMode::Silent | CategoryMode::Off => None,
        };
        let (key, body) = (due.key.clone(), one_line(&body, BODY_CHARS));
        assert_ne!(title, "");
        assert_ne!(body, "");
        Alert {
            key,
            kind,
            title,
            body,
            sound: sound.filter(|_| !due.again),
        }
    }
}

#[derive(Debug)]
pub struct Read {
    pub number: u64,
    pub alert: Alert,
}

#[must_use]
pub fn unread(due: &Due, why: &str, config: &NotificationsConfig) -> Read {
    log::say(&format!("an alert's transcript was not read: {why}"));
    Read {
        number: due.number,
        alert: Alert::of(due, None, config),
    }
}

pub fn read(
    due: Due,
    luned: Option<&Path>,
    events: &Events,
    config: &NotificationsConfig,
) -> Option<Read> {
    if due.transcript.is_some() && luned.is_none() {
        return Some(unread(&due, &no_service(), config));
    }
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Some(unread(&due, &busy.to_string(), config)),
    };
    let luned = luned.map(Path::to_owned);
    let config = config.clone();
    let fallback = Alert::of(&due, None, &config);
    let number = due.number;
    slot.run_due(
        events,
        move |alert: Result<Alert, String>| {
            let alert = alert.unwrap_or_else(|why| {
                log::say(&format!("an alert's transcript was not read: {why}"));
                fallback
            });
            Event::Alerted(Read { number, alert })
        },
        move |reply| {
            let end = due.transcript.clone().and_then(|id| {
                let luned = luned.as_deref()?;
                let reading =
                    Reading::new(vec![id], SHARE_BYTES).expect("one share fits the tails");
                let unread = |why: String| {
                    log::say(&format!("an alert's transcript was not read: {why}"));
                    None
                };
                match brief::read(luned, &due.key.on, &reading) {
                    Ok(ends) => match ends.into_values().next()? {
                        Ok(end) => Some(end),
                        Err(why) => unread(why),
                    },
                    Err(why) => unread(why),
                }
            });
            reply.pay(Ok(Alert::of(&due, end.as_ref(), &config)));
        },
    );
    None
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use serde_json::{Value, json};

    use lune_domain::projects::WorktreeId;
    use luned::Destination;
    use luned::api::agent::ReportedStatus;
    use luned::api::blocked_status::Reason as ApiBlockedReason;
    use luned::api::{BlockedStatus, DoneStatus, ErrorStatus, WaitingFor};

    use super::*;
    use crate::sidebar::Mark;

    fn work() -> ProjectId {
        ProjectId::of(10).expect("non-zero project id")
    }

    fn place(view: u32) -> TerminalPlace {
        TerminalPlace::new_in("work", 10, 1, view)
    }

    fn seated(pid: u32, doing: Doing) -> Seated {
        Seated {
            place: place(pid),
            label: format!("agent {pid}"),
            mark: Mark::Unreported,
            status: String::new(),
            since: None,
            dir: "lune/main".to_owned(),
            pid,
            transcript: SessionId::parse(&format!("{pid:08x}-0000-0000-0000-000000000000")),
            doing,
        }
    }

    fn waits(wait: Wait, since: u64) -> Doing {
        Doing::Waiting {
            wait,
            message: None,
            since: Some(UNIX_EPOCH + Duration::from_secs(since)),
        }
    }

    fn heard(agents: Vec<Seated>) -> Reach {
        Reach::Heard {
            agents,
            listed: vec![work()],
            unlisted: Vec::new(),
        }
    }

    fn here(agents: Vec<Seated>) -> Vec<(Machine, Reach)> {
        vec![(Machine::Local, heard(agents))]
    }

    fn nixos() -> Destination {
        "nixos".parse().expect("a destination")
    }

    fn key(pid: u32) -> Key {
        Key {
            on: Machine::Local,
            pid,
        }
    }

    fn reads(acts: &[Act]) -> Vec<(u32, Want)> {
        let read = |act: &Act| match act {
            Act::Read(due) => Some((due.key.pid, due.want.clone())),
            Act::Close(_) => None,
        };
        acts.iter().filter_map(read).collect()
    }

    fn closes(acts: &[Act]) -> Vec<Key> {
        let closed = |act: &Act| match act {
            Act::Close(key) => Some(key.clone()),
            Act::Read(_) => None,
        };
        acts.iter().filter_map(closed).collect()
    }

    fn alert_of(due: &Due, end: Option<&TranscriptEnd>) -> Alert {
        Alert::of(due, end, &NotificationsConfig::default())
    }

    fn read(due: &Due) -> Read {
        Read {
            number: due.number,
            alert: alert_of(due, None),
        }
    }

    fn shown(alerts: &mut Alerts, acts: &[Act]) {
        for act in acts {
            if let Act::Read(due) = act {
                assert!(alerts.read(&read(due)), "{due:?} goes up");
            }
        }
    }

    #[test]
    fn what_agents_did_before_lune_heard_of_them_says_nothing() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let first = here(vec![seated(1, waits(Wait::Permission, 5))]);
        assert_eq!(alerts.heard(first, now), []);
        assert_eq!(alerts.due(), None);
        assert_eq!(alerts.ticked(now + HELD), []);
    }

    #[test]
    fn an_agent_placed_late_is_taken_as_it_is_and_one_unplaced_for_a_while_is_kept() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let unlisted = || {
            let (agents, listed, unlisted) = (Vec::new(), Vec::new(), vec![work()]);
            vec![(
                Machine::Local,
                Reach::Heard {
                    agents,
                    listed,
                    unlisted,
                },
            )]
        };
        assert_eq!(alerts.heard(unlisted(), now), []);
        let placed = here(vec![
            seated(1, waits(Wait::Permission, 5)),
            seated(2, Doing::Busy),
        ]);
        assert_eq!(alerts.heard(placed, now), []);
        assert_eq!(
            alerts.ticked(now + HELD),
            [],
            "it waited before lune could place it"
        );

        let acts = alerts.heard(here(vec![seated(2, Doing::Idle)]), now);
        assert_eq!(reads(&acts), [(2, Want::Done)]);
        shown(&mut alerts, &acts);
        assert_eq!(
            alerts.heard(unlisted(), now),
            [],
            "its daemon has not placed it yet"
        );
        let again = here(vec![seated(2, Doing::Idle)]);
        assert_eq!(alerts.heard(again, now), [], "it is as it was");
        assert_eq!(closes(&alerts.heard(here(Vec::new()), now)), [key(2)]);
    }

    #[test]
    fn renaming_a_project_keeps_alert_placement_and_unlisted_tracking_by_project_id() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let renamed_agent = |pid: u32, name: &str, doing: Doing| Seated {
            place: TerminalPlace::new_in(name, 10, 1, pid),
            ..seated(pid, doing)
        };

        assert_eq!(alerts.heard(here(Vec::new()), now), []);
        let acts = alerts.heard(
            here(vec![renamed_agent(
                1,
                "renamed",
                waits(Wait::Permission, 5),
            )]),
            now,
        );
        assert_eq!(acts, []);
        let due = alerts
            .due()
            .expect("renamed project stays seen so a new wait arms");
        let acts = alerts.ticked(due);
        assert_eq!(reads(&acts), [(1, Want::Wait(Wait::Permission))]);
        shown(&mut alerts, &acts);

        let unlisted = vec![(
            Machine::Local,
            Reach::Heard {
                agents: Vec::new(),
                listed: Vec::new(),
                unlisted: vec![work()],
            },
        )];
        assert_eq!(
            alerts.heard(unlisted, now),
            [],
            "an unlisted project keeps its followed alert across rename"
        );
    }

    #[test]
    fn a_wait_goes_up_once_it_has_lasted_and_down_once_it_ends() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        alerts.heard(here(vec![seated(1, Doing::Busy)]), now);

        assert_eq!(
            alerts.heard(here(vec![seated(1, waits(Wait::Permission, 2))]), now),
            []
        );
        assert_eq!(alerts.due(), Some(now + HELD));
        assert_eq!(
            alerts.ticked(now + HELD.saturating_sub(Duration::from_millis(1))),
            []
        );
        assert_eq!(alerts.heard(here(vec![seated(1, Doing::Busy)]), now), []);
        assert_eq!(alerts.due(), None);

        let later = now + Duration::from_secs(2);
        alerts.heard(here(vec![seated(1, waits(Wait::Input, 4))]), later);
        let acts = alerts.ticked(later + HELD);
        assert_eq!(reads(&acts), [(1, Want::Wait(Wait::Input))]);
        shown(&mut alerts, &acts);
        assert_eq!(alerts.ticked(later + HELD * 2), [], "it goes up once");
        let acts = alerts.heard(here(vec![seated(1, Doing::Busy)]), later + HELD * 2);
        assert_eq!(closes(&acts), [key(1)]);
    }

    #[test]
    fn a_turn_that_ends_is_said_at_once_and_goes_once_the_agent_works_again() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let two = |one: Doing, two: Doing| here(vec![seated(1, one), seated(2, two)]);
        alerts.heard(two(Doing::Busy, waits(Wait::Permission, 1)), now);
        let acts = alerts.heard(two(Doing::Idle, Doing::Idle), now);
        assert_eq!(reads(&acts), [(1, Want::Done)]);
        shown(&mut alerts, &acts);
        assert_eq!(alerts.heard(two(Doing::Idle, Doing::Idle), now), []);
        let acts = alerts.heard(two(Doing::Busy, Doing::Idle), now);
        assert_eq!(closes(&acts), [key(1)]);
    }

    #[test]
    fn two_agents_of_one_session_are_two() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let mut resumed = seated(2, Doing::Idle);
        resumed.transcript = seated(1, Doing::Busy).transcript;
        let both = || here(vec![seated(1, Doing::Busy), resumed.clone()]);
        alerts.heard(both(), now);
        assert_eq!(alerts.heard(both(), now), []);
        assert_eq!(alerts.heard(both(), now), [], "neither changed");
        let acts = alerts.heard(here(vec![seated(1, Doing::Idle), resumed.clone()]), now);
        assert_eq!(reads(&acts), [(1, Want::Done)]);
    }

    #[test]
    fn what_is_read_too_late_does_not_go_up() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        alerts.heard(here(vec![seated(1, Doing::Busy)]), now);
        let acts = alerts.heard(here(vec![seated(1, Doing::Idle)]), now);
        let Act::Read(done) = &acts[0] else {
            unreachable!()
        };
        let acts = alerts.heard(here(vec![seated(1, waits(Wait::Input, 3))]), now);
        assert_eq!(
            closes(&acts),
            [key(1)],
            "what is on its way up is taken down too"
        );
        assert!(!alerts.read(&read(done)));
        let acts = alerts.ticked(now + HELD);
        let Act::Read(wait) = &acts[0] else {
            unreachable!()
        };
        alerts.heard(here(vec![seated(1, Doing::Busy)]), now + HELD);
        assert!(!alerts.read(&read(wait)));
    }

    #[test]
    fn a_dialog_you_opened_says_nothing() {
        let waiting = |pid, reason| Agent {
            pid,
            reported_status: Some(ReportedStatus::Blocked(BlockedStatus {
                reason,
                message: None,
            })),
            ..Agent::default()
        };
        let known = |waits: WaitingFor| Some(ApiBlockedReason::Known(waits.into()));
        let dialog = waiting(1, known(WaitingFor::DialogOpen));
        assert_eq!(Doing::of(&dialog), Doing::Quiet);
        let newer = waiting(
            2,
            Some(ApiBlockedReason::Other("sandbox request".to_owned())),
        );
        let other = Wait::Other(Said::new("sandbox request".to_owned()).unwrap());
        assert_eq!(
            Doing::of(&newer),
            Doing::Waiting {
                wait: other.clone(),
                message: None,
                since: None
            }
        );
        let blank_other = waiting(4, Some(ApiBlockedReason::Other("   ".to_owned())));
        assert_eq!(
            Doing::of(&blank_other),
            Doing::Waiting {
                wait: Wait::Unsaid,
                message: None,
                since: None
            }
        );
        let unsaid = waiting(3, Some(ApiBlockedReason::Known(99)));
        assert_eq!(
            Doing::of(&unsaid),
            Doing::Waiting {
                wait: Wait::Unsaid,
                message: None,
                since: None
            }
        );

        let mut alerts = Alerts::default();
        let now = Instant::now();
        let busy = |pid| seated(pid, Doing::Busy);
        alerts.heard(here(vec![busy(1), busy(2), busy(3)]), now);
        let all = [(1, &dialog), (2, &newer), (3, &unsaid)];
        alerts.heard(
            here(all.map(|(pid, agent)| seated(pid, Doing::of(agent))).into()),
            now,
        );
        let mut read = reads(&alerts.ticked(now + HELD));
        read.sort_by_key(|(pid, _)| *pid);
        assert_eq!(
            read,
            [(2, Want::Wait(other)), (3, Want::Wait(Wait::Unsaid))]
        );
    }

    #[test]
    fn looking_at_an_agent_s_view_takes_its_notification_down() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let busy = |pid| seated(pid, Doing::Busy);
        alerts.heard(here(vec![busy(1), busy(2)]), now);
        let waiting = |pid, since| seated(pid, waits(Wait::Input, since));
        alerts.heard(here(vec![waiting(1, 2), waiting(2, 2)]), now);
        let on = |view| Here::View {
            on: Machine::Local,
            place: place(view).view_place(),
        };
        let elsewhere = Here::View {
            on: Machine::Remote(nixos()),
            place: place(2).view_place(),
        };
        assert_eq!(alerts.at(Some(&elsewhere)), []);
        let in_a_session = Here::Session {
            on: Machine::Local,
            session: "work".to_owned(),
        };
        assert_eq!(alerts.at(Some(&in_a_session)), []);
        let acts = alerts.ticked(now + HELD);
        let mut read = reads(&acts);
        read.sort_by_key(|(pid, _)| *pid);
        assert_eq!(read.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(), [1, 2]);
        shown(&mut alerts, &acts);
        assert_eq!(alerts.at(Some(&on(2))), [key(2)]);
        assert_eq!(closes(&alerts.looked(&alerts.at(Some(&on(2))))), [key(2)]);
        assert_eq!(alerts.looked(&[key(2)]), [], "it went once");

        let later = now + HELD * 2;
        alerts.heard(here(vec![waiting(1, 3), waiting(2, 2)]), later);
        assert_eq!(
            closes(&alerts.looked(&[key(1), key(9)])),
            [],
            "a new wait is held"
        );
        assert_eq!(alerts.ticked(later + HELD), [], "one seen as it was held");
    }

    #[test]
    fn a_turn_over_with_a_command_running_on_says_nothing_until_the_agent_is_done() {
        let shell = Agent {
            pid: 1,
            reported_status: Some(ReportedStatus::Shell(())),
            ..Agent::default()
        };
        assert_eq!(Doing::of(&shell), Doing::Quiet);
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let one = |doing| here(vec![seated(1, doing)]);
        alerts.heard(one(Doing::Busy), now);
        assert_eq!(alerts.heard(one(Doing::of(&shell)), now), []);
        assert_eq!(alerts.heard(one(Doing::Busy), now), [], "its command ended");
        let acts = alerts.heard(one(Doing::Idle), now);
        assert_eq!(reads(&acts), [(1, Want::Done)]);
        shown(&mut alerts, &acts);

        assert_eq!(closes(&alerts.heard(one(Doing::Busy), now)), [key(1)]);
        assert_eq!(alerts.heard(one(Doing::of(&shell)), now), []);
        assert_eq!(
            alerts.heard(one(Doing::Idle), now),
            [],
            "you stopped its command"
        );
    }

    #[test]
    fn no_turn_that_ends_is_said_while_a_window_of_lune_s_has_the_focus() {
        let mut alerts = Alerts::new(true);
        let now = Instant::now();
        let two = |one: Doing, two: Doing| here(vec![seated(1, one), seated(2, two)]);
        alerts.heard(two(Doing::Busy, Doing::Busy), now);
        let acts = alerts.heard(two(Doing::Idle, waits(Wait::Permission, 2)), now);
        assert_eq!(acts, []);
        let acts = alerts.ticked(now + HELD);
        assert_eq!(reads(&acts), [(2, Want::Wait(Wait::Permission))]);
        shown(&mut alerts, &acts);
        assert_eq!(alerts.focus(false), []);
        assert_eq!(
            alerts.heard(two(Doing::Idle, waits(Wait::Permission, 2)), now),
            []
        );

        alerts.heard(two(Doing::Busy, waits(Wait::Permission, 2)), now);
        let acts = alerts.heard(two(Doing::Idle, waits(Wait::Permission, 2)), now);
        assert_eq!(reads(&acts), [(1, Want::Done)]);
        shown(&mut alerts, &acts);
        assert_eq!(closes(&alerts.focus(true)), [key(1)], "the wait stays up");
        assert_eq!(alerts.focus(true), [], "it went once");
        assert_eq!(alerts.focus(false), []);
        assert_eq!(
            alerts.heard(two(Doing::Idle, waits(Wait::Permission, 2)), now),
            []
        );
    }

    #[test]
    fn only_a_wait_sounds() {
        let sound = |want, again| {
            alert_of(
                &Due {
                    again,
                    ..due(want, Machine::Local)
                },
                None,
            )
            .sound
        };
        assert_eq!(sound(Want::Wait(Wait::Input), false), Some(Sound::Question));
        assert_eq!(
            sound(Want::Wait(Wait::Permission), false),
            Some(Sound::Bell)
        );
        assert_eq!(sound(Want::Wait(Wait::Unsaid), false), Some(Sound::Bell));
        assert_eq!(sound(Want::Wait(Wait::Permission), true), None);
        assert_eq!(sound(Want::Done, false), None);
    }

    #[test]
    fn a_wait_up_goes_up_again_quietly_for_a_lune_that_takes_over() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let busy = |pid| seated(pid, Doing::Busy);
        alerts.heard(here(vec![busy(1), busy(2), busy(3), busy(4)]), now);
        let waiting = |pid| seated(pid, waits(Wait::Permission, 2));
        let four = |one| here(vec![seated(1, one), waiting(2), waiting(3), busy(4)]);
        let acts = alerts.heard(four(Doing::Idle), now);
        shown(&mut alerts, &acts);
        let ticked = alerts.ticked(now + HELD);
        let read_for = |pid| {
            let due = |act: &Act| match act {
                Act::Read(due) if due.key.pid == pid => Some(due.clone()),
                Act::Read(_) | Act::Close(_) => None,
            };
            ticked.iter().find_map(due).expect("it is read for")
        };
        let (two, three) = (read_for(2), read_for(3));
        assert!(alerts.read(&read(&two)));

        let acts = alerts.again();
        assert_eq!(reads(&acts), [(2, Want::Wait(Wait::Permission))]);
        for act in &acts {
            let Act::Read(due) = act else {
                unreachable!("it only reads")
            };
            assert!(due.again && alert_of(due, None).sound.is_none(), "{due:?}");
            assert!(alerts.read(&read(due)), "{due:?} goes up");
        }
        assert!(
            !alerts.read(&read(&two)),
            "what was read before goes up no more"
        );
        assert!(
            alerts.read(&read(&three)),
            "what was on its way up goes up as it was"
        );
        assert_eq!(alert_of(&three, None).sound, Some(Sound::Bell));
        let acts = alerts.again();
        assert_eq!(reads(&acts).len(), 2, "each wait up goes up again");
        shown(&mut alerts, &acts);

        alerts.heard(four(Doing::Busy), now);
        let acts = alerts.heard(four(Doing::Idle), now);
        assert_eq!(reads(&acts), [(1, Want::Done)]);
        let mut again = reads(&alerts.again());
        again.sort_by_key(|(pid, _)| *pid);
        let wait = Want::Wait(Wait::Permission);
        assert_eq!(
            again,
            [(2, wait.clone()), (3, wait)],
            "nor what is on its way up of a turn"
        );
        let Act::Read(done) = &acts[0] else {
            unreachable!("it reads for the turn")
        };
        assert!(!alerts.read(&read(done)));
    }

    #[test]
    fn an_agent_that_ends_takes_its_notification_down_and_one_out_of_reach_stays() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let remote = Key {
            on: Machine::Remote(nixos()),
            pid: 2,
        };
        let both = |doing: Doing, there: Reach| {
            let mut machines = here(vec![seated(1, doing)]);
            machines.push((Machine::Remote(nixos()), there));
            machines
        };
        alerts.heard(both(Doing::Busy, heard(vec![seated(2, Doing::Busy)])), now);
        let acts = alerts.heard(both(Doing::Idle, heard(vec![seated(2, Doing::Idle)])), now);
        assert_eq!(reads(&acts), [(1, Want::Done), (2, Want::Done)]);
        shown(&mut alerts, &acts);
        assert_eq!(
            closes(&alerts.heard(both(Doing::Busy, Reach::Away), now)),
            [key(1)]
        );
        let acts = alerts.heard(both(Doing::Busy, heard(vec![seated(2, Doing::Idle)])), now);
        assert_eq!(acts, [], "it is as it was");
        assert_eq!(closes(&alerts.heard(here(Vec::new()), now)), [remote]);
    }

    fn claude_end(records: &[Value]) -> TranscriptEnd {
        let lines = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        TranscriptEnd::Claude(luned::transcripts::TailLines::new(lines).unwrap())
    }

    fn agy_end(records: &[Value]) -> TranscriptEnd {
        let lines = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        TranscriptEnd::Antigravity(luned::transcripts::TailLines::new(lines).unwrap())
    }

    fn assistant(blocks: &Value) -> Value {
        json!({"type": "assistant", "message": {"content": blocks}})
    }

    fn answer(id: &str) -> Value {
        let block = json!({"type": "tool_result", "tool_use_id": id});
        json!({"type": "user", "message": {"content": [block]}})
    }

    fn call(id: &str, name: &str, input: &Value) -> Value {
        json!({"type": "tool_use", "id": id, "name": name, "input": input})
    }

    fn due(want: Want, on: Machine) -> Due {
        let (key, label) = (Key { on, pid: 2 }, "fix the sidebar".to_owned());
        Due {
            number: 1,
            key,
            want,
            message: None,
            label,
            transcript: None,
            again: false,
        }
    }

    #[test]
    fn a_notification_says_what_the_agent_wants_by_its_transcript() {
        let mut subagent = assistant(&json!([call("c", "Grep", &json!({"pattern": "x"}))]));
        subagent["isSidechain"] = json!(true);
        let calls = claude_end(&[
            assistant(&json!([
                {"type": "text", "text": "Let me look."},
                call("a", "Read", &json!({"file_path": "/w/x.rs"})),
                call("b", "Bash", &json!({"command": "cargo test"})),
            ])),
            answer("a"),
            subagent,
        ]);
        let said = |wait, end: Option<&TranscriptEnd>| {
            let alert = alert_of(&due(Want::Wait(wait), Machine::Local), end);
            (alert.kind, alert.title, alert.body)
        };
        let title = |headline| format!("fix the sidebar — {headline}");
        assert_eq!(
            said(Wait::Permission, Some(&calls)),
            (
                Kind::Permission,
                title("needs permission"),
                "Bash: cargo test".to_owned()
            )
        );
        let plan = call("p", "ExitPlanMode", &json!({"plan": "1. fix"}));
        let plan = claude_end(&[assistant(&json!([plan]))]);
        assert_eq!(
            said(Wait::Permission, Some(&plan)),
            (
                Kind::Plan,
                title("has a plan for you"),
                "Waiting on your review".to_owned()
            )
        );
        let asked = json!({"questions": [{"question": "Which   one?"}]});
        let question = claude_end(&[assistant(&json!([call("q", "AskUserQuestion", &asked)]))]);
        assert_eq!(
            said(Wait::Input, Some(&question)),
            (
                Kind::Asked,
                title("asked you something"),
                "Which one?".to_owned()
            )
        );
        assert_eq!(
            said(Wait::Permission, None),
            (
                Kind::Permission,
                title("needs permission"),
                "Waiting on your permission".to_owned()
            )
        );
        let blank = json!({"questions": [{"question": "  "}]});
        let blank = claude_end(&[assistant(&json!([call("b", "AskUserQuestion", &blank)]))]);
        assert_eq!(said(Wait::Input, Some(&blank)).2, "Waiting on your answer");
        assert_eq!(
            said(
                Wait::Other(Said::new("sandbox request".to_owned()).unwrap()),
                None
            )
            .2,
            "sandbox request"
        );
        assert_eq!(said(Wait::Unsaid, None).2, "Waiting on you");
    }

    #[test]
    fn a_turn_that_ended_says_what_the_agent_said_last() {
        let long = "word ".repeat(100);
        let said = claude_end(&[
            assistant(&json!([{"type": "text", "text": "first"}])),
            assistant(&json!([{"type": "text", "text": format!("Done:\n\n{long}")}])),
            json!({"type": "system", "subtype": "turn_duration"}),
        ]);
        let alert = alert_of(&due(Want::Done, Machine::Remote(nixos())), Some(&said));
        assert_eq!(alert.title, "fix the sidebar on nixos — done");
        assert!(alert.body.starts_with("Done: word word"), "{}", alert.body);
        assert_eq!(alert.body.chars().count(), BODY_CHARS);
        assert!(alert.body.ends_with('…'));
        assert_eq!(
            alert_of(&due(Want::Done, Machine::Local), None).body,
            "Its turn is over"
        );
    }

    #[test]
    fn an_antigravity_transcript_fills_permission_question_and_done_notifications() {
        let perm = agy_end(&[json!({
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{
                "name": "run_command",
                "args": {"CommandLine": "\"cargo test\"", "toolSummary": "\"Run tests\""}
            }]
        })]);
        let alert = alert_of(
            &due(Want::Wait(Wait::Permission), Machine::Local),
            Some(&perm),
        );
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Permission, "run_command: Run tests")
        );

        let ask = agy_end(&[json!({
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{
                "name": "ask_question",
                "args": {"questions": "[{\"question\":\"Which harness?\"}]"}
            }]
        })]);
        let alert = alert_of(&due(Want::Wait(Wait::Input), Machine::Local), Some(&ask));
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Asked, "Which harness?")
        );

        let done = agy_end(&[
            json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "<USER_REQUEST>\nhi\n</USER_REQUEST>"}),
            json!({"type": "PLANNER_RESPONSE", "content": "All tests pass."}),
        ]);
        let alert = alert_of(&due(Want::Done, Machine::Local), Some(&done));
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Done, "All tests pass.")
        );
    }

    fn pi_end(records: &[Value]) -> TranscriptEnd {
        let lines = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        TranscriptEnd::Pi(luned::transcripts::TailLines::new(lines).unwrap())
    }

    fn pi_message(message: &Value) -> Value {
        json!({"type": "message", "id": "a1", "parentId": null, "message": message})
    }

    #[test]
    fn a_pi_transcript_fills_permission_and_done_notifications() {
        let call = |id: &str, command: &str| json!({"type": "toolCall", "id": id, "name": "bash", "arguments": {"command": command}});
        let result = |id: &str| {
            pi_message(&json!({"role": "toolResult", "toolCallId": id, "toolName": "bash"}))
        };
        let perm = pi_end(&[
            pi_message(&json!({"role": "assistant", "content": [call("c1", "ls")]})),
            result("c1"),
            pi_message(&json!({"role": "assistant", "content": [call("c2", "cargo test")]})),
        ]);
        let alert = alert_of(
            &due(Want::Wait(Wait::Permission), Machine::Local),
            Some(&perm),
        );
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Permission, "bash: cargo test")
        );

        let done = pi_end(&[
            pi_message(&json!({"role": "user", "content": "run the tests"})),
            pi_message(&json!({"role": "assistant", "content": [call("c3", "cargo test")]})),
            result("c3"),
            pi_message(&json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "They pass."},
                {"type": "text", "text": "All tests pass."}
            ]})),
        ]);
        let alert = alert_of(&due(Want::Done, Machine::Local), Some(&done));
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Done, "All tests pass.")
        );
    }

    fn codex_end(records: &[Value]) -> TranscriptEnd {
        let lines = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        TranscriptEnd::Codex(luned::transcripts::TailLines::new(lines).unwrap())
    }

    #[test]
    fn a_codex_transcript_fills_permission_question_and_done_notifications() {
        let call = |id: &str, name: &str, args: &str| {
            json!({
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "call_id": id,
                    "name": name,
                    "arguments": args,
                }
            })
        };
        let output = |id: &str| {
            json!({
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": id,
                    "output": "ok",
                }
            })
        };
        let perm = codex_end(&[
            call("c1", "exec_command", r#"{"cmd":"ls"}"#),
            output("c1"),
            call("c2", "exec_command", r#"{"cmd":"cargo test"}"#),
        ]);
        let alert = alert_of(
            &due(Want::Wait(Wait::Permission), Machine::Local),
            Some(&perm),
        );
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Permission, "exec_command: cargo test")
        );

        let asked = codex_end(&[call(
            "c3",
            "request_user_input",
            r#"{"questions":[{"question":"Keep or drop?"}]}"#,
        )]);
        let alert = alert_of(&due(Want::Wait(Wait::Input), Machine::Local), Some(&asked));
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Asked, "Keep or drop?")
        );

        let done = codex_end(&[
            call("c4", "exec_command", r#"{"cmd":"cargo test"}"#),
            output("c4"),
            json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "phase": "final_answer",
                    "content": [{"type": "output_text", "text": "All tests pass."}],
                }
            }),
        ]);
        let alert = alert_of(&due(Want::Done, Machine::Local), Some(&done));
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Done, "All tests pass.")
        );

        let complete = codex_end(&[json!({
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "last_agent_message": "Finished the rollout reader.",
            }
        })]);
        let alert = alert_of(&due(Want::Done, Machine::Local), Some(&complete));
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Done, "Finished the rollout reader.")
        );

        let blank_tool = codex_end(&[call("c5", "   ", "{}")]);
        let alert = alert_of(
            &due(Want::Wait(Wait::Permission), Machine::Local),
            Some(&blank_tool),
        );
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Permission, "Waiting on your permission")
        );

        let blank_claude = claude_end(&[json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "   ", "input": {}}]}
        })]);
        let blank_pi = pi_end(&[json!({
            "type": "message",
            "message": {"role": "assistant", "content": [{"type": "toolCall", "id": "t1", "name": "", "arguments": {}}]}
        })]);
        let blank_agy = agy_end(&[json!({
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{"name": "   ", "args": {}}]
        })]);
        for blank in [&blank_claude, &blank_pi, &blank_agy] {
            let alert = alert_of(
                &due(Want::Wait(Wait::Permission), Machine::Local),
                Some(blank),
            );
            assert_eq!(
                (alert.kind, alert.body.as_str()),
                (Kind::Permission, "Waiting on your permission")
            );
        }
    }

    #[test]
    fn osc_7501_done_error_auth_and_interrupted_idle_behave_distinctly() {
        use luned::api::StatusRung;

        let osc_agent = |reported_status: ReportedStatus| Agent {
            pid: 1,
            reported_status: Some(reported_status),
            status_rung: Some(StatusRung::Osc7501.into()),
            ..Agent::default()
        };

        let stopped = osc_agent(ReportedStatus::Stopped(()));
        assert_eq!(Doing::of(&stopped), Doing::Stopped);
        let mut alerts = Alerts::default();
        let now = Instant::now();
        alerts.heard(here(vec![seated(1, Doing::Busy)]), now);
        assert_eq!(
            alerts.heard(here(vec![seated(1, Doing::of(&stopped))]), now),
            []
        );

        let done = osc_agent(ReportedStatus::Done(DoneStatus {
            message: Some("Fixed the bug.".to_owned()),
        }));
        alerts.heard(here(vec![seated(1, Doing::Busy)]), now);
        let acts = alerts.heard(here(vec![seated(1, Doing::of(&done))]), now);
        assert_eq!(reads(&acts), [(1, Want::Done)]);
        let Act::Read(due_done) = &acts[0] else {
            unreachable!()
        };
        let alert = alert_of(due_done, None);
        assert_eq!(
            (alert.kind, alert.body.as_str()),
            (Kind::Done, "Fixed the bug.")
        );

        let err = osc_agent(ReportedStatus::Error(ErrorStatus {
            message: Some("API rate limit".to_owned()),
        }));
        let acts = alerts.heard(here(vec![seated(1, Doing::of(&err))]), now);
        assert_eq!(reads(&acts), [(1, Want::Error)]);
        let [Act::Close(_), Act::Read(due_err)] = acts.as_slice() else {
            unreachable!()
        };
        let alert = alert_of(due_err, None);
        assert_eq!(
            (
                alert.kind,
                alert.title.as_str(),
                alert.body.as_str(),
                alert.sound
            ),
            (
                Kind::Error,
                "agent 1 — failed",
                "API rate limit",
                Some(Sound::Bell)
            )
        );

        let auth = osc_agent(ReportedStatus::Blocked(BlockedStatus {
            reason: Some(ApiBlockedReason::Known(WaitingFor::Auth.into())),
            message: Some("Sign in to GitHub".to_owned()),
        }));
        alerts.heard(here(vec![seated(1, Doing::of(&auth))]), now);
        let acts = alerts.ticked(now + HELD);
        assert_eq!(reads(&acts), [(1, Want::Wait(Wait::Auth))]);
        let Act::Read(due_auth) = &acts[0] else {
            unreachable!()
        };
        let alert = alert_of(due_auth, None);
        assert_eq!(
            (
                alert.kind,
                alert.title.as_str(),
                alert.body.as_str(),
                alert.sound
            ),
            (
                Kind::Auth,
                "agent 1 — needs sign-in",
                "Sign in to GitHub",
                Some(Sound::Bell)
            )
        );
    }

    fn seated_in(worktree: u64, pid: u32, doing: Doing) -> Seated {
        Seated {
            place: TerminalPlace::new_in("work", 10, worktree, pid),
            ..seated(pid, doing)
        }
    }

    fn in_worktree(worktree: u64) -> Within {
        Within::Worktree(
            work(),
            WorktreeId::of(worktree).expect("non-zero worktree id"),
        )
    }

    #[test]
    fn a_mute_closes_what_is_up_and_holds_back_what_comes_only_where_it_reaches() {
        let now = Instant::now();
        let mut alerts = Alerts::default();
        let both = |doing: fn() -> Doing| here(vec![seated(1, doing()), seated_in(2, 2, doing())]);
        let failed = || Doing::Error { message: None };
        let ended = || Doing::Done { message: None };
        assert_eq!(alerts.heard(both(|| Doing::Busy), now), []);
        let acts = alerts.heard(both(ended), now);
        assert_eq!(reads(&acts).len(), 2);
        shown(&mut alerts, &acts);

        let toggled = alerts.toggle_mute(&Machine::Local, in_worktree(1));
        assert_eq!((toggled.now, &toggled.lost), (MuteNow::Muted, &None));
        assert_eq!(toggled.acts, [Act::Close(key(1))]);

        let acts = alerts.heard(both(failed), now);
        assert_eq!(reads(&acts), [(2, Want::Error)]);
        shown(&mut alerts, &acts);

        let project = Within::Project(work());
        let toggled = alerts.toggle_mute(&Machine::Local, project);
        assert_eq!(toggled.now, MuteNow::Muted);
        assert_eq!(toggled.acts, [Act::Close(key(2))]);
    }

    #[test]
    fn an_unmute_says_what_silences_it_still() {
        let mut alerts = Alerts::default();
        let (on, one) = (Machine::Local, in_worktree(1));
        let mut toggled = |within| alerts.toggle_mute(&on, within).now;
        assert_eq!(toggled(one), MuteNow::Muted);
        assert_eq!(toggled(one), MuteNow::Unmuted);
        assert_eq!(toggled(Within::Machine), MuteNow::Muted);
        assert_eq!(toggled(one), MuteNow::Muted);
        assert_eq!(
            toggled(one),
            MuteNow::StillSilent(Silenced::Muted(Within::Machine))
        );

        let mut in_config = NotificationsConfig::default();
        in_config.muted_machines.here = true;
        let mut alerts = Alerts::with_config(false, in_config, Mutes::default());
        assert_eq!(alerts.toggle_mute(&on, one).now, MuteNow::Muted);
        assert_eq!(
            alerts.toggle_mute(&on, one).now,
            MuteNow::StillSilent(Silenced::MachineInConfig)
        );
    }

    #[test]
    fn an_alert_whose_transcript_is_read_as_its_worktree_is_muted_stays_down() {
        let now = Instant::now();
        let mut alerts = Alerts::default();
        let _ = alerts.heard(here(vec![seated(1, Doing::Busy)]), now);
        let acts = alerts.heard(here(vec![seated(1, Doing::Done { message: None })]), now);
        let [Act::Read(due)] = acts.as_slice() else {
            panic!("one alert is due: {acts:?}");
        };
        let _ = alerts.toggle_mute(&Machine::Local, in_worktree(1));
        assert!(!alerts.read(&read(due)));
    }

    #[test]
    fn config_enabled_muted_machines_and_category_modes_filter_and_override_sounds() {
        let now = Instant::now();
        let disabled = NotificationsConfig {
            enabled: false,
            ..NotificationsConfig::default()
        };
        let mut alerts = Alerts::with_config(false, disabled, Mutes::default());
        assert_eq!(alerts.heard(here(vec![seated(1, Doing::Busy)]), now), []);
        assert_eq!(
            alerts.heard(here(vec![seated(1, Doing::Error { message: None })]), now),
            []
        );

        let mut muted_remote = NotificationsConfig::default();
        muted_remote.muted_machines.remotes.insert(nixos());
        let mut remote_alerts = Alerts::with_config(false, muted_remote, Mutes::default());
        let remote = Machine::Remote(nixos());
        assert_eq!(
            remote_alerts.heard(
                vec![(remote.clone(), heard(vec![seated(1, Doing::Busy)]))],
                now
            ),
            []
        );
        assert_eq!(
            remote_alerts.heard(
                vec![(
                    remote,
                    heard(vec![seated(1, Doing::Error { message: None })])
                )],
                now
            ),
            []
        );

        let custom = NotificationsConfig {
            done: CategoryMode::System,
            permission: CategoryMode::Silent,
            error: CategoryMode::Off,
            ..NotificationsConfig::default()
        };
        let mut cat_alerts = Alerts::with_config(false, custom.clone(), Mutes::default());
        assert_eq!(
            cat_alerts.heard(here(vec![seated(1, Doing::Busy)]), now),
            []
        );
        assert_eq!(
            cat_alerts.heard(here(vec![seated(1, Doing::Error { message: None })]), now),
            []
        );
        assert_eq!(
            cat_alerts.heard(here(vec![seated(1, Doing::Busy)]), now),
            []
        );
        let done_acts = cat_alerts.heard(here(vec![seated(1, Doing::Done { message: None })]), now);
        assert_eq!(reads(&done_acts), [(1, Want::Done)]);
        let Act::Read(due_done) = &done_acts[0] else {
            unreachable!()
        };
        let done_alert = Alert::of(due_done, None, &custom);
        assert_eq!(done_alert.sound, Some(Sound::Bell));

        let perm_heard = cat_alerts.heard(here(vec![seated(1, waits(Wait::Permission, 10))]), now);
        assert_eq!(closes(&perm_heard), [key(1)]);
        assert_eq!(reads(&perm_heard), []);
        let perm_acts = cat_alerts.ticked(now + HELD);
        assert_eq!(reads(&perm_acts), [(1, Want::Wait(Wait::Permission))]);
        let Act::Read(due_perm) = &perm_acts[0] else {
            unreachable!()
        };
        let perm_alert = Alert::of(due_perm, None, &custom);
        assert_eq!(perm_alert.kind, Kind::Permission);
        assert_eq!(perm_alert.sound, None);
    }

    #[test]
    fn mute_state_distinguishes_direct_inherited_and_config_silence() {
        let project = ProjectId::of(1).unwrap();
        let worktree = lune_domain::projects::WorktreeId::of(2).unwrap();
        let within_project = Within::Project(project);
        let within_worktree = Within::Worktree(project, worktree);

        let mut alerts = Alerts::new(false);
        assert_eq!(
            alerts.mute_state(&Machine::Local, within_worktree),
            MuteState::Unmuted
        );

        let _ = alerts.toggle_mute(&Machine::Local, within_worktree);
        assert_eq!(
            alerts.mute_state(&Machine::Local, within_worktree),
            MuteState::Muted
        );
        assert_eq!(
            alerts.mute_state(&Machine::Local, within_project),
            MuteState::Unmuted
        );

        let _ = alerts.toggle_mute(&Machine::Local, within_project);
        assert_eq!(
            alerts.mute_state(&Machine::Local, within_project),
            MuteState::Muted
        );
        assert_eq!(
            alerts.mute_state(&Machine::Local, within_worktree),
            MuteState::MutedAndSilenced
        );

        let _ = alerts.toggle_mute(&Machine::Local, within_worktree);
        assert_eq!(
            alerts.mute_state(&Machine::Local, within_worktree),
            MuteState::Silenced
        );

        let off_config = NotificationsConfig {
            enabled: false,
            ..NotificationsConfig::default()
        };
        let mut off_alerts = Alerts::with_config(false, off_config, Mutes::default());
        assert_eq!(
            off_alerts.mute_state(&Machine::Local, Within::Machine),
            MuteState::Silenced
        );
        let _ = off_alerts.toggle_mute(&Machine::Local, Within::Machine);
        assert_eq!(
            off_alerts.mute_state(&Machine::Local, Within::Machine),
            MuteState::MutedAndSilenced
        );

        let mut machine_config = NotificationsConfig::default();
        machine_config.muted_machines.here = true;
        let mut machine_alerts = Alerts::with_config(false, machine_config, Mutes::default());
        assert_eq!(
            machine_alerts.mute_state(&Machine::Local, Within::Machine),
            MuteState::Silenced
        );
        let _ = machine_alerts.toggle_mute(&Machine::Local, Within::Machine);
        assert_eq!(
            machine_alerts.mute_state(&Machine::Local, Within::Machine),
            MuteState::MutedAndSilenced
        );
    }
}

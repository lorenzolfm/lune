use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc::{self as channel, UnboundedReceiver, UnboundedSender};

use lune_protocol::said::Said;
use luned::folder;
use luned::issues::{Filed, Unfiled};
use luned::links::Link;
use luned::notifications::{CustomSound, NotificationVolume, NotificationsConfig};

use crate::alerts::{Alert, Key, Sound};
use crate::host::{Event, Events, ToLoop};
use crate::notices::Level;
use crate::peers::{self, Heard, Held, Peers, Reaching, VoiceHeard, VoicePeers, VoiceReaching};
use crate::voiced::{self, Voiced};

pub fn elsewhere() -> bool {
    ["SSH_CONNECTION", "SSH_TTY"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

#[derive(Debug)]
enum Order {
    Post(Alert),
    Close(Key),
    Tell(Told),
    Hold(Option<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    title: String,
    body: String,
    delivery: Delivery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Delivery {
    Local(Came),
    Shared,
}

impl Delivery {
    const UNFILED: Came = Came::Unfiled;

    const fn deliverable(&self, holding: bool) -> bool {
        match self {
            Delivery::Local(_) => true,
            Delivery::Shared => holding,
        }
    }

    fn came(&self) -> &Came {
        match self {
            Delivery::Local(came) => came,
            Delivery::Shared => &Self::UNFILED,
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn into_came(self) -> Came {
        match self {
            Delivery::Local(came) => came,
            Delivery::Shared => Came::Unfiled,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Came {
    Filed(Link),
    Unfiled,
}

impl Came {
    fn sound(&self) -> Option<Sound> {
        match self {
            Came::Filed(_) => None,
            Came::Unfiled => Some(Sound::Bell),
        }
    }
}

impl Told {
    pub fn issue(repository: &str, filed: &Result<Filed, Unfiled>) -> Told {
        Told::issue_with(repository, None, filed)
    }

    pub fn followup_issue(
        repository: &str,
        finding_id: &lune_domain::reviews::FindingId,
        filed: &Result<Filed, Unfiled>,
    ) -> Told {
        Told::issue_with(repository, Some(finding_id), filed)
    }

    fn issue_with(
        repository: &str,
        followup: Option<&lune_domain::reviews::FindingId>,
        filed: &Result<Filed, Unfiled>,
    ) -> Told {
        let unfiled = |title: String, why: &str, then: String| Told {
            title,
            body: format!("{why}; {then}"),
            delivery: Delivery::Local(Came::Unfiled),
        };
        match filed {
            Ok(filed) => Told {
                title: format!("Filed {} in {repository}", filed.number()),
                body: filed.title().to_owned(),
                delivery: Delivery::Local(Came::Filed(filed.link())),
            },
            Err(Unfiled::Refused(why)) => unfiled(
                format!("No issue filed in {repository}"),
                why,
                match followup {
                    Some(id) => format!("press f on {id} to try again"),
                    None => "i has your words again".to_owned(),
                },
            ),
            Err(Unfiled::InDoubt(why)) => unfiled(
                format!("An issue in {repository} may be filed"),
                why,
                match followup {
                    Some(id) => format!("check GitHub before re-filing {id}"),
                    None => "i has your words, look first".to_owned(),
                },
            ),
        }
    }

    pub fn flow(title: String, body: String) -> Told {
        assert!(!title.is_empty(), "a desktop notification needs a title");
        Told {
            title,
            body,
            delivery: Delivery::Shared,
        }
    }

    const fn deliverable(&self, holding: bool) -> bool {
        self.delivery.deliverable(holding)
    }

    fn came(&self) -> &Came {
        self.delivery.came()
    }

    #[cfg(not(target_os = "macos"))]
    fn into_came(self) -> Came {
        self.delivery.into_came()
    }
}

pub struct Desktop {
    serving: Option<(UnboundedSender<Order>, JoinHandle<()>)>,
    role: Role,
    voice: Voice,
    events: Events,
}

enum Listening<P> {
    Bound {
        _lock: File,
        socket: PathBuf,
        peers: P,
    },
    Unbound {
        _lock: Option<File>,
    },
}

enum Role {
    Undecided,
    Elsewhere,
    Peer(Reaching),
    Holder(Listening<Peers>),
}

enum Voice {
    Unavailable(Unavailable),
    Undecided(Voiced),
    Peer(VoiceReaching),
    Holder {
        voiced: Voiced,
        listening: Listening<VoicePeers>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    NoVoice,
    NoSpeakers,
}

impl Unavailable {
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Unavailable::NoVoice => voiced::NoVoice::TEXT,
            Unavailable::NoSpeakers => "this lune reads nothing aloud: it has no speakers of yours",
        }
    }
}

#[derive(Debug)]
pub enum SocketLost {
    Folder(folder::Refusal),
    Bind(PathBuf, io::Error),
}

impl fmt::Display for SocketLost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SocketLost::Folder(refusal) => refusal.fmt(f),
            SocketLost::Bind(socket, error) => write!(f, "{}: {error}", socket.display()),
        }
    }
}

impl std::error::Error for SocketLost {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SocketLost::Folder(refusal) => Some(refusal),
            SocketLost::Bind(_, error) => Some(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtherFocus {
    Focused,
    Unfocused,
    Unknown,
}

#[derive(Debug)]
#[must_use]
pub enum Taken {
    Unchanged,
    Holding { clicks: Result<(), SocketLost> },
}

#[derive(Debug)]
#[must_use]
pub enum VoiceTaken {
    Unchanged,
    Peering,
    Holding { peers: Result<(), SocketLost> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nobody {
    Unreached,
    Unavailable(Unavailable),
}

pub enum Reader<'a> {
    This(Voiced),
    Another(&'a VoiceReaching),
    Nobody(Nobody),
}

impl Desktop {
    pub fn start(events: &Events, luned: PathBuf, notifications: NotificationsConfig) -> Desktop {
        let events = events.clone();
        if elsewhere() {
            let why = match voiced::VOICE {
                Ok(_) => Unavailable::NoSpeakers,
                Err(voiced::NoVoice) => Unavailable::NoVoice,
            };
            return Desktop {
                serving: None,
                role: Role::Elsewhere,
                voice: Voice::Unavailable(why),
                events,
            };
        }
        let (orders, taken) = channel::unbounded_channel();
        let serving = events.to_loop();
        let worker = thread::spawn(move || serve(taken, &serving, &notifications));
        let voice = match voiced::VOICE {
            Ok(voiced) => {
                peers::wait_voice(voiced, events.to_loop(), luned.clone());
                Voice::Undecided(voiced)
            }
            Err(voiced::NoVoice) => Voice::Unavailable(Unavailable::NoVoice),
        };
        peers::wait(events.to_loop(), luned);
        Desktop {
            serving: Some((orders, worker)),
            role: Role::Undecided,
            voice,
            events,
        }
    }

    pub fn unserved(events: &Events) -> Desktop {
        let voice = match voiced::VOICE {
            Ok(voiced) => Voice::Undecided(voiced),
            Err(voiced::NoVoice) => Voice::Unavailable(Unavailable::NoVoice),
        };
        Desktop {
            serving: None,
            role: Role::Undecided,
            voice,
            events: events.clone(),
        }
    }

    pub fn post(&self, alert: Alert) {
        self.order(Order::Post(alert));
    }

    pub fn close(&self, key: Key) {
        self.order(Order::Close(key));
    }

    pub fn tell(&self, told: Told) {
        assert!(
            !told.title.is_empty(),
            "a desktop notification needs a title"
        );
        if matches!(self.role, Role::Elsewhere) {
            assert!(
                self.serving.is_none(),
                "an elsewhere desktop has no notification worker"
            );
        }
        if told.deliverable(self.holds_lock()) {
            self.order(Order::Tell(told));
        }
    }

    fn order(&self, order: Order) {
        if let Some((orders, _)) = &self.serving {
            let _ = orders.send(order);
        }
    }

    pub fn heard(&mut self, heard: Heard, focused: bool) -> Taken {
        match heard {
            Heard::Holding(held) => {
                assert!(
                    !matches!(self.role, Role::Elsewhere),
                    "an elsewhere desktop never holds the lock"
                );
                assert!(
                    !matches!(self.role, Role::Holder(_)),
                    "a desktop takes the lock once"
                );
                self.role = Role::Undecided;
                let (listening, order, clicks) = match held {
                    Held::Folder(lock, folder) => {
                        let socket = folder.path().join(peers::SOCKET);
                        match peers::listening(&socket, &self.events) {
                            Ok(()) => (
                                Listening::Bound {
                                    _lock: lock,
                                    socket: socket.clone(),
                                    peers: Peers::default(),
                                },
                                Some(socket),
                                Ok(()),
                            ),
                            Err(error) => (
                                Listening::Unbound { _lock: Some(lock) },
                                None,
                                Err(SocketLost::Bind(socket, error)),
                            ),
                        }
                    }
                    Held::Refused { lock, refusal } => (
                        Listening::Unbound { _lock: lock },
                        None,
                        Err(SocketLost::Folder(refusal)),
                    ),
                };
                self.order(Order::Hold(order));
                self.role = Role::Holder(listening);
                Taken::Holding { clicks }
            }
            Heard::Peering(socket) => {
                if matches!(self.role, Role::Undecided) {
                    self.role = Role::Peer(Reaching::to(socket, focused, self.events.to_loop()));
                }
                Taken::Unchanged
            }
            Heard::Peer(number, peered) => {
                if let Role::Holder(Listening::Bound { peers, .. }) = &mut self.role {
                    peers.heard(number, peered);
                }
                Taken::Unchanged
            }
        }
    }

    pub fn heard_voice(&mut self, heard: VoiceHeard) -> VoiceTaken {
        match heard {
            VoiceHeard::Holding(voiced, held) => {
                if matches!(self.voice, Voice::Unavailable(_)) {
                    return VoiceTaken::Unchanged;
                }
                assert!(
                    !matches!(self.voice, Voice::Holder { .. }),
                    "a desktop takes the voice lock once"
                );
                self.voice = Voice::Undecided(voiced);
                let (listening, peers) = match held {
                    Held::Folder(lock, folder) => {
                        let socket = folder.path().join(peers::VOICE_SOCKET);
                        match peers::listening_voice(voiced, &socket, &self.events) {
                            Ok(()) => (
                                Listening::Bound {
                                    _lock: lock,
                                    socket,
                                    peers: VoicePeers::default(),
                                },
                                Ok(()),
                            ),
                            Err(error) => (
                                Listening::Unbound { _lock: Some(lock) },
                                Err(SocketLost::Bind(socket, error)),
                            ),
                        }
                    }
                    Held::Refused { lock, refusal } => (
                        Listening::Unbound { _lock: lock },
                        Err(SocketLost::Folder(refusal)),
                    ),
                };
                self.voice = Voice::Holder { voiced, listening };
                VoiceTaken::Holding { peers }
            }
            VoiceHeard::Peering(voiced, socket) => {
                if matches!(self.voice, Voice::Undecided(_)) {
                    self.voice =
                        Voice::Peer(VoiceReaching::to(voiced, socket, self.events.to_loop()));
                    VoiceTaken::Peering
                } else {
                    VoiceTaken::Unchanged
                }
            }
            VoiceHeard::Peer(_, number, peered) => {
                if let Voice::Holder {
                    listening: Listening::Bound { peers, .. },
                    ..
                } = &mut self.voice
                {
                    peers.heard(number, peered);
                }
                VoiceTaken::Unchanged
            }
        }
    }

    pub fn focus(&mut self, focused: bool) {
        match &mut self.role {
            Role::Peer(reaching) => reaching.focus(focused),
            Role::Holder(Listening::Bound { peers, .. }) if focused => peers.here(),
            Role::Holder(_) | Role::Undecided | Role::Elsewhere => {}
        }
    }

    pub fn holds_lock(&self) -> bool {
        matches!(self.role, Role::Holder(_))
    }

    pub fn reads_aloud(&self) -> bool {
        matches!(self.reader(), Reader::This(_))
    }

    pub fn reader(&self) -> Reader<'_> {
        match &self.voice {
            Voice::Holder { voiced, .. } => Reader::This(*voiced),
            Voice::Peer(reaching) => Reader::Another(reaching),
            Voice::Undecided(_) => Reader::Nobody(Nobody::Unreached),
            Voice::Unavailable(why) => Reader::Nobody(Nobody::Unavailable(*why)),
        }
    }

    pub fn reads(&self) -> bool {
        match self.reader() {
            Reader::This(_) | Reader::Another(_) => true,
            Reader::Nobody(_) => false,
        }
    }

    pub fn dictating(&mut self, dictating: bool) {
        if let Voice::Peer(reaching) = &mut self.voice {
            reaching.dictating(dictating);
        }
    }

    pub fn another_dictates(&self) -> bool {
        match &self.voice {
            Voice::Holder {
                listening: Listening::Bound { peers, .. },
                ..
            } => peers.dictating(),
            Voice::Holder {
                listening: Listening::Unbound { .. },
                ..
            }
            | Voice::Peer(_)
            | Voice::Undecided(_)
            | Voice::Unavailable(_) => false,
        }
    }

    pub fn looking(&mut self, keys: &[Key]) {
        if let Role::Peer(reaching) = &mut self.role {
            reaching.looks(keys);
        }
    }

    pub fn other_focus(&self) -> OtherFocus {
        match &self.role {
            Role::Holder(Listening::Bound { peers, .. }) if peers.focused() => OtherFocus::Focused,
            Role::Holder(_) => OtherFocus::Unfocused,
            Role::Peer(_) | Role::Undecided | Role::Elsewhere => OtherFocus::Unknown,
        }
    }

    pub fn looks(&self) -> Vec<Key> {
        match &self.role {
            Role::Holder(Listening::Bound { peers, .. }) => peers.looks(),
            Role::Holder(Listening::Unbound { .. })
            | Role::Peer(_)
            | Role::Undecided
            | Role::Elsewhere => Vec::new(),
        }
    }

    pub fn hand(&mut self, key: &Key) -> bool {
        match &mut self.role {
            Role::Holder(Listening::Bound { peers, .. }) => peers.hand(key),
            Role::Holder(Listening::Unbound { .. })
            | Role::Peer(_)
            | Role::Undecided
            | Role::Elsewhere => false,
        }
    }

    pub fn hand_goes(&mut self, going: &peers::Goes) -> bool {
        match &mut self.role {
            Role::Holder(Listening::Bound { peers, .. }) => peers.hand_goes(going),
            Role::Holder(Listening::Unbound { .. })
            | Role::Peer(_)
            | Role::Undecided
            | Role::Elsewhere => false,
        }
    }

    pub fn voice_reply(&mut self, number: u64, reply: peers::FromVoiceHolder) {
        match &mut self.voice {
            Voice::Holder {
                listening: Listening::Bound { peers, .. },
                ..
            } => peers.reply(number, reply),
            Voice::Holder {
                listening: Listening::Unbound { .. },
                ..
            }
            | Voice::Peer(_)
            | Voice::Undecided(_)
            | Voice::Unavailable(_) => {
                unreachable!("only a voice holder with a bound socket hears another window's keys")
            }
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if let Some((orders, worker)) = self.serving.take() {
            drop(orders);
            let _ = worker.join();
        }
        if let Role::Holder(Listening::Bound { socket, .. }) = &self.role {
            let _ = fs::remove_file(socket);
        }
        if let Voice::Holder {
            listening: Listening::Bound { socket, .. },
            ..
        } = &self.voice
        {
            let _ = fs::remove_file(socket);
        }
    }
}

fn say(events: &ToLoop, said: &mut bool, why: &str) {
    if !*said {
        *said = true;
        let notice =
            Said::new(format!("no notifications: {why}")).expect("a notification error says why");
        let _ = events.send(Event::Notice(Level::Warn, notice));
    }
}

fn warn_audio(events: &ToLoop, message: String) {
    let notice = Said::new(message).expect("a notification sound warning says why");
    if let Err(error) = events.send(Event::Notice(Level::Warn, notice)) {
        let Event::Notice(_, notice) = error.0 else {
            unreachable!("warn_audio only sends Event::Notice");
        };
        luned::log::say(notice.as_str());
    }
}

#[derive(Clone)]
struct AudioWarn {
    said: Arc<AtomicBool>,
}

impl AudioWarn {
    fn new() -> Self {
        Self {
            said: Arc::new(AtomicBool::new(false)),
        }
    }

    fn say(&self, events: &ToLoop, why: &str) {
        if !self.said.swap(true, Ordering::AcqRel) {
            warn_audio(events, format!("no notification sound: {why}"));
        }
    }

    fn say_exit(&self, events: &ToLoop, program: &'static str, waited: io::Result<ExitStatus>) {
        match waited {
            Ok(status) if status.success() => {}
            Ok(status) => self.say(events, &format!("{program} {status}")),
            Err(error) => self.say(events, &format!("{program}: {error}")),
        }
    }
}

struct SoundTheme {
    question: &'static str,
    bell: &'static str,
    extensions: &'static [&'static str],
    dirs: Vec<PathBuf>,
}

struct Sounds {
    question: CustomSound,
    bell: CustomSound,
    volume: NotificationVolume,
    extensions: &'static [&'static str],
    dirs: Vec<PathBuf>,
    home: Option<PathBuf>,
    said_missing: HashSet<Sound>,
}

impl Sounds {
    fn new(config: &NotificationsConfig, theme: SoundTheme, home: Option<PathBuf>) -> Sounds {
        let named = |name: &str| {
            CustomSound::Named(Said::new(name.to_owned()).expect("a theme names its sounds"))
        };
        let chosen = |custom: &Option<CustomSound>, name: &str| {
            custom.clone().unwrap_or_else(|| named(name))
        };
        Sounds {
            question: chosen(&config.question_sound, theme.question),
            bell: chosen(&config.bell_sound, theme.bell),
            volume: config.volume,
            extensions: theme.extensions,
            dirs: theme.dirs,
            home,
            said_missing: HashSet::new(),
        }
    }

    fn chosen(&self, sound: Sound) -> &CustomSound {
        match sound {
            Sound::Question => &self.question,
            Sound::Bell => &self.bell,
        }
    }

    fn find(&self, sound: Sound) -> Option<PathBuf> {
        let file = match self.chosen(sound) {
            CustomSound::File(path) => path.clone(),
            CustomSound::InHome(rest) => self.home.as_ref()?.join(rest),
            CustomSound::Named(name) => {
                let mut components = Path::new(name.as_str()).components();
                if !matches!(
                    (components.next(), components.next()),
                    (Some(Component::Normal(_)), None)
                ) {
                    return None;
                }
                return self
                    .dirs
                    .iter()
                    .flat_map(|dir| {
                        std::iter::once(dir.join(name.as_str())).chain(
                            self.extensions
                                .iter()
                                .map(move |extension| dir.join(format!("{name}.{extension}"))),
                        )
                    })
                    .find(|file| file.is_file());
            }
        };
        file.is_file().then_some(file)
    }

    fn file(&mut self, sound: Sound, events: &ToLoop) -> Option<PathBuf> {
        if self.volume.is_zero() {
            return None;
        }
        let found = self.find(sound);
        if found.is_none() && self.said_missing.insert(sound) {
            warn_audio(
                events,
                format!("notification sound not found: {}", self.chosen(sound)),
            );
        }
        found
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

#[cfg(not(target_os = "macos"))]
fn serve(orders: UnboundedReceiver<Order>, events: &ToLoop, notifications: &NotificationsConfig) {
    luned::tasks::shared().block_on(freedesktop::serve(orders, events, notifications));
}

#[cfg(target_os = "macos")]
fn serve(orders: UnboundedReceiver<Order>, events: &ToLoop, notifications: &NotificationsConfig) {
    notifier::serve(orders, events, notifications);
}

#[cfg(not(target_os = "macos"))]
mod freedesktop {
    use std::collections::HashMap;
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::num::NonZeroU32;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio_stream::wrappers::UnboundedReceiverStream;
    use tokio_stream::{self as stream, StreamExt as _};
    use zbus::connection::Builder;
    use zbus::names::UniqueName;
    use zbus::{Connection, Proxy, Variant};

    use luned::notifications::{NotificationVolume, NotificationsConfig};

    use super::{AudioWarn, Came, Order, SoundTheme, Sounds, Told, home_dir, say};
    use crate::alerts::{Alert, Key, Kind, Sound};
    use crate::host::{Event, ToLoop};

    const SERVER: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    const ANSWER: Duration = Duration::from_secs(5);

    const CLOSING: Duration = Duration::from_secs(1);

    const DATA_DIRS: [&str; 2] = ["/usr/share", "/run/current-system/sw/share"];
    const THEME: &str = "sounds/freedesktop/stereo";

    const CLICK: &str = "default";

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Posted {
        by: UniqueName<'static>,
        id: NonZeroU32,
    }

    enum Heard {
        Order(Order),
        Clicked(Posted, String),
        Closed(Posted),
        Ended,
    }

    pub async fn serve(
        orders: UnboundedReceiver<Order>,
        events: &ToLoop,
        notifications: &NotificationsConfig,
    ) {
        let mut said = false;
        let audio_warn = AudioWarn::new();
        let theme = sound_theme(std::env::var_os("XDG_DATA_DIRS").as_deref());
        let mut sounds = Sounds::new(notifications, theme, home_dir());
        let (proxy, signals) = match connect().await {
            Ok(connected) => connected,
            Err(error) => return say(events, &mut said, &why(&error)),
        };
        let orders = UnboundedReceiverStream::new(orders).map(Heard::Order);
        let mut heard = orders.chain(stream::once(Heard::Ended)).merge(signals);
        let (mut up, mut holding) = (HashMap::<Key, Posted>::new(), false);
        let mut told: Vec<(Posted, Came)> = Vec::new();
        while let Some(heard) = heard.next().await {
            match heard {
                Heard::Order(Order::Hold(_socket)) => holding = true,
                Heard::Order(Order::Post(alert)) => {
                    if !holding {
                        continue;
                    }
                    match notify(&proxy, &alert).await {
                        Ok(posted) => {
                            up.retain(|_, was| was.by == posted.by);
                            up.insert(alert.key.clone(), posted);
                            if let Some(sound) = alert.sound {
                                play(sound, &mut sounds, events, &audio_warn);
                            }
                        }
                        Err(error) => say(events, &mut said, &why(&error)),
                    }
                }
                Heard::Order(Order::Tell(telling)) => {
                    if !telling.deliverable(holding) {
                        continue;
                    }
                    match tell(&proxy, &telling).await {
                        Ok(posted) => {
                            told.retain(|(was, _)| was.by == posted.by);
                            if let Some(sound) = telling.came().sound() {
                                play(sound, &mut sounds, events, &audio_warn);
                            }
                            told.push((posted, telling.into_came()));
                        }
                        Err(error) => say(events, &mut said, &why(&error)),
                    }
                }
                Heard::Order(Order::Close(key)) => {
                    if let Some(posted) = up.remove(&key) {
                        let _ = close(proxy.connection(), &posted).await;
                    }
                }
                Heard::Clicked(posted, action) => {
                    if action != CLICK {
                        continue;
                    }
                    let clicked = up.iter().find(|(_, up)| **up == posted).map(|(key, _)| key);
                    if let Some(key) = clicked {
                        let _ = events.send(Event::Clicked(key.clone()));
                    } else if let Some(at) = told.iter().position(|(up, _)| *up == posted) {
                        let _ = events.send(Event::IssueClicked(told.swap_remove(at).1));
                    }
                }
                Heard::Closed(posted) => {
                    up.retain(|_, up| *up != posted);
                    told.retain(|(up, _)| *up != posted);
                }
                Heard::Ended => break,
            }
        }
        let told = told.into_iter().map(|(posted, _)| posted);
        for posted in up.into_values().chain(told) {
            let _ = tokio::time::timeout(CLOSING, close(proxy.connection(), &posted)).await;
        }
    }

    type Signals = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Heard> + Send>>;

    async fn connect() -> zbus::Result<(Proxy<'static>, Signals)> {
        let connection = Builder::session().method_timeout(ANSWER).build().await?;
        let proxy = Proxy::new(&connection, SERVER, PATH, SERVER).await?;
        let signals = proxy.receive_all_signals().await?.filter_map(|signal| {
            let (header, body) = (signal.header(), signal.body());
            let by = header.sender()?.to_owned();
            match header.member()?.as_str() {
                "ActionInvoked" => {
                    let (id, action) = body.deserialize::<(u32, String)>().ok()?;
                    Some(Heard::Clicked(
                        Posted {
                            by,
                            id: NonZeroU32::new(id)?,
                        },
                        action,
                    ))
                }
                "NotificationClosed" => {
                    let (id, _why) = body.deserialize::<(u32, u32)>().ok()?;
                    Some(Heard::Closed(Posted {
                        by,
                        id: NonZeroU32::new(id)?,
                    }))
                }
                _ => None,
            }
        });
        Ok((proxy, Box::pin(signals)))
    }

    async fn notify(proxy: &Proxy<'_>, alert: &Alert) -> zbus::Result<Posted> {
        let urgency: u8 = match alert.kind {
            Kind::Done => 1,
            Kind::Asked
            | Kind::Plan
            | Kind::Permission
            | Kind::Auth
            | Kind::Wants
            | Kind::Error => 2,
        };
        post(proxy, &alert.title, &alert.body, "Go to the view", urgency).await
    }

    async fn tell(proxy: &Proxy<'_>, told: &Told) -> zbus::Result<Posted> {
        let (click, urgency) = match told.came() {
            Came::Filed(_) => ("Open the issue", 1),
            Came::Unfiled => ("Go to lune", 2),
        };
        post(proxy, &told.title, &told.body, click, urgency).await
    }

    async fn post(
        proxy: &Proxy<'_>,
        title: &str,
        body: &str,
        click: &str,
        urgency: u8,
    ) -> zbus::Result<Posted> {
        let hints = HashMap::from([("urgency", Variant::from(urgency))]);
        let icon = icon();
        let body = escaped(body);
        let actions = [CLICK, click];
        let asked = ("lune", 0_u32, icon.as_str(), title, body.as_str());
        let told = (
            asked.0,
            asked.1,
            asked.2,
            asked.3,
            asked.4,
            &actions[..],
            hints,
            -1_i32,
        );
        let answer = proxy.call_method("Notify", &told).await?;
        let unsaid = |what: &str| zbus::Error::Failure(format!("the server's answer {what}"));
        let by = answer
            .header()
            .sender()
            .ok_or_else(|| unsaid("names no sender"))?
            .to_owned();
        let id = answer.body().deserialize::<u32>()?;
        let id = NonZeroU32::new(id).ok_or_else(|| unsaid("gives the notification no id"))?;
        Ok(Posted { by, id })
    }

    fn why(error: &zbus::Error) -> String {
        match error {
            zbus::Error::InputOutput(error) if error.kind() == io::ErrorKind::TimedOut => {
                format!(
                    "the notification server did not answer in {}s",
                    ANSWER.as_secs()
                )
            }
            error => error.to_string(),
        }
    }

    async fn close(connection: &Connection, posted: &Posted) -> zbus::Result<()> {
        let (to, id) = (Some(&posted.by), (posted.id.get(),));
        connection
            .call_method(to, PATH, Some(SERVER), "CloseNotification", &id)
            .await?;
        Ok(())
    }

    fn icon() -> String {
        let home = std::env::var_os("HOME").unwrap_or_default();
        let icon = Path::new(&home).join(".local/share/icons/notifications/claude.png");
        if icon.is_file() {
            icon.to_string_lossy().into_owned()
        } else {
            String::new()
        }
    }

    fn escaped(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    pub(super) fn sound_theme(xdg_data_dirs: Option<&OsStr>) -> SoundTheme {
        let named = xdg_data_dirs
            .into_iter()
            .flat_map(std::env::split_paths)
            .filter(|dir| dir.is_absolute());
        SoundTheme {
            question: "window-question",
            bell: "bell",
            extensions: &["oga", "ogg", "wav"],
            dirs: named
                .chain(DATA_DIRS.map(PathBuf::from))
                .map(|dir| dir.join(THEME))
                .collect(),
        }
    }

    pub(super) fn pw_play_args(file: &Path, volume: NotificationVolume) -> Vec<OsString> {
        vec![
            OsString::from("--volume"),
            OsString::from(volume.format_decimal()),
            file.as_os_str().to_os_string(),
        ]
    }

    pub(super) fn paplay_args(file: &Path, volume: NotificationVolume) -> Vec<OsString> {
        vec![
            OsString::from(format!("--volume={}", volume.as_pulseaudio())),
            file.as_os_str().to_os_string(),
        ]
    }

    pub(super) fn watch_player(
        program: &'static str,
        mut child: tokio::process::Child,
        events: ToLoop,
        audio_warn: AudioWarn,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            audio_warn.say_exit(&events, program, child.wait().await);
        })
    }

    fn play(sound: Sound, sounds: &mut Sounds, events: &ToLoop, audio_warn: &AudioWarn) {
        let Some(file) = sounds.file(sound, events) else {
            return;
        };
        let mut pw = tokio::process::Command::new("pw-play");
        pw.args(pw_play_args(&file, sounds.volume))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match luned::program::spawn_tokio(&mut pw) {
            Ok(child) => {
                drop(watch_player(
                    "pw-play",
                    child,
                    events.clone(),
                    audio_warn.clone(),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut pa = tokio::process::Command::new("paplay");
                pa.args(paplay_args(&file, sounds.volume))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                match luned::program::spawn_tokio(&mut pa) {
                    Ok(child) => {
                        drop(watch_player(
                            "paplay",
                            child,
                            events.clone(),
                            audio_warn.clone(),
                        ));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        audio_warn.say(events, "neither pw-play nor paplay is on the PATH");
                    }
                    Err(error) => audio_warn.say(events, &format!("paplay: {error}")),
                }
            }
            Err(error) => audio_warn.say(events, &format!("pw-play: {error}")),
        }
    }

    pub async fn post_one_shot(title: &str, body: &str) -> zbus::Result<()> {
        let connection = Builder::session().method_timeout(ANSWER).build().await?;
        let proxy = Proxy::new(&connection, SERVER, PATH, SERVER).await?;
        let hints = HashMap::from([("urgency", Variant::from(2_u8))]);
        let icon = icon();
        let body = escaped(body);
        let actions: [&str; 0] = [];
        let payload = (
            "lune",
            0_u32,
            icon.as_str(),
            title,
            body.as_str(),
            &actions[..],
            hints,
            -1_i32,
        );
        let _ = proxy.call_method("Notify", &payload).await?;
        Ok(())
    }
}

pub fn notify_tray_error(title: &str, body: &str) {
    let title = title.to_owned();
    let body = body.to_owned();
    #[cfg(not(target_os = "macos"))]
    {
        luned::tasks::shared().spawn(async move {
            if let Err(error) = freedesktop::post_one_shot(&title, &body).await {
                luned::log::say(&format!("tray error notification failed: {error}"));
            }
        });
    }
    #[cfg(target_os = "macos")]
    {
        let post = move || {
            let bundle = crate::terminal::macos_bundle_id();
            let args = notifier::error_notice(&title, &body, &bundle);
            if let Err(why) = notifier::run(&args) {
                luned::log::say(&format!("tray error notification failed: {why}"));
            }
        };
        match crate::jobs::try_slot() {
            Ok(slot) => {
                slot.run(post);
            }
            Err(busy) => {
                luned::log::say(&format!("tray error notification skipped: {busy}"));
            }
        }
    }
}

#[cfg(test)]
pub const TERMINAL: &str = crate::terminal::DEFAULT_MACOS_BUNDLE_ID;

#[cfg(not(target_os = "macos"))]
pub const HYPRLAND_SIGNATURE: &str = "HYPRLAND_INSTANCE_SIGNATURE";

#[cfg(not(target_os = "macos"))]
pub const WAYLAND_DISPLAY: &str = "WAYLAND_DISPLAY";

#[cfg(not(target_os = "macos"))]
pub const SWAY_SOCKET: &str = "SWAYSOCK";

#[cfg(not(target_os = "macos"))]
pub const NIRI_SOCKET: &str = "NIRI_SOCKET";

#[cfg(not(target_os = "macos"))]
const RUNTIME_ENTRIES_MAX: usize = 1024;

#[cfg(not(target_os = "macos"))]
const _: () = assert!(RUNTIME_ENTRIES_MAX > 0);

#[cfg(not(target_os = "macos"))]
fn runtime_dir() -> Option<PathBuf> {
    let value = std::env::var_os("XDG_RUNTIME_DIR")?;
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

#[cfg(not(target_os = "macos"))]
fn single_name(value: std::ffi::OsString) -> Option<std::ffi::OsString> {
    let mut components = std::path::Path::new(&value).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Some(value),
        _ => None,
    }
}

#[cfg(not(target_os = "macos"))]
fn socket_listens(path: &std::path::Path) -> bool {
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => true,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            false
        }
        Err(error) => {
            luned::log::say(&format!("cannot connect runtime socket: {error}"));
            false
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn is_live_socket(path: &std::path::Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;

    match fs::metadata(path) {
        Ok(meta) => meta.file_type().is_socket() && socket_listens(path),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            false
        }
        Err(error) => {
            luned::log::say(&format!("cannot stat runtime socket: {error}"));
            false
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn resolve_hypr_signature(
    env: Option<std::ffi::OsString>,
    runtime: Option<&std::path::Path>,
) -> Option<std::ffi::OsString> {
    let env = env.and_then(single_name);
    let Some(runtime) = runtime else {
        return env;
    };
    let hypr = runtime.join("hypr");
    if let Some(signature) = env
        && is_live_socket(&hypr.join(&signature).join(".socket.sock"))
    {
        return Some(signature);
    }
    live_hypr_signature(&hypr)
}

#[cfg(not(target_os = "macos"))]
fn resolve_wayland_display(
    env: Option<std::ffi::OsString>,
    runtime: Option<&std::path::Path>,
) -> Option<std::ffi::OsString> {
    if let Some(display) = env {
        let path = std::path::Path::new(&display);
        if path.is_absolute() {
            if is_live_socket(path) {
                return Some(display);
            }
        } else if let Some(display) = single_name(display) {
            let Some(runtime) = runtime else {
                return Some(display);
            };
            if is_live_socket(&runtime.join(&display)) {
                return Some(display);
            }
        }
    }
    runtime.and_then(live_wayland_display)
}

#[cfg(not(target_os = "macos"))]
pub fn hypr_signature() -> Option<std::ffi::OsString> {
    let runtime = runtime_dir();
    resolve_hypr_signature(std::env::var_os(HYPRLAND_SIGNATURE), runtime.as_deref())
}

#[cfg(not(target_os = "macos"))]
pub fn wayland_display() -> Option<std::ffi::OsString> {
    let runtime = runtime_dir();
    resolve_wayland_display(std::env::var_os(WAYLAND_DISPLAY), runtime.as_deref())
}

#[cfg(not(target_os = "macos"))]
pub fn sway_socket() -> Option<std::ffi::OsString> {
    let runtime = runtime_dir();
    resolve_ipc_socket(
        std::env::var_os(SWAY_SOCKET),
        runtime.as_deref(),
        "sway-ipc.",
    )
}

#[cfg(not(target_os = "macos"))]
pub fn niri_socket() -> Option<std::ffi::OsString> {
    let runtime = runtime_dir();
    resolve_ipc_socket(std::env::var_os(NIRI_SOCKET), runtime.as_deref(), "niri.")
}

#[cfg(not(target_os = "macos"))]
fn resolve_ipc_socket(
    env: Option<std::ffi::OsString>,
    runtime: Option<&std::path::Path>,
    prefix: &str,
) -> Option<std::ffi::OsString> {
    if let Some(socket) = env {
        let path = std::path::Path::new(&socket);
        if path.is_absolute() && is_live_socket(path) {
            return Some(socket);
        }
    }
    runtime.and_then(|dir| live_ipc_socket(dir, prefix))
}

#[cfg(not(target_os = "macos"))]
fn live_ipc_socket(runtime: &std::path::Path, prefix: &str) -> Option<std::ffi::OsString> {
    use std::os::unix::fs::FileTypeExt as _;

    assert!(runtime.is_absolute(), "runtime folder must be absolute");
    assert!(!prefix.is_empty(), "ipc socket prefix must be non-empty");
    let entries = match fs::read_dir(runtime) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            luned::log::say(&format!("cannot read runtime folder for {prefix}: {error}"));
            return None;
        }
    };

    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut scanned = 0_usize;
    for entry in entries.take(RUNTIME_ENTRIES_MAX) {
        scanned += 1;
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                luned::log::say(&format!("cannot read runtime entry for {prefix}: {error}"));
                continue;
            }
        };
        let name = entry.file_name();
        let named = name.to_string_lossy();
        if !named.starts_with(prefix) || !named.ends_with(".sock") {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                luned::log::say(&format!(
                    "cannot read runtime entry type for {prefix}: {error}"
                ));
                continue;
            }
        };
        let path = entry.path();
        if !file_type.is_socket() || !socket_listens(&path) {
            continue;
        }
        let modified = match entry.metadata().and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                luned::log::say(&format!(
                    "cannot read runtime socket timestamp for {prefix}: {error}"
                ));
                continue;
            }
        };
        let is_newer = newest.as_ref().is_none_or(|(best_time, best_path)| {
            (modified, path.as_path()) > (*best_time, best_path.as_path())
        });
        if is_newer {
            newest = Some((modified, path));
        }
    }
    assert!(scanned <= RUNTIME_ENTRIES_MAX);
    newest.map(|(_, path)| path.into_os_string())
}

#[cfg(not(target_os = "macos"))]
fn live_hypr_signature(hypr: &std::path::Path) -> Option<std::ffi::OsString> {
    use std::os::unix::fs::FileTypeExt as _;

    assert!(hypr.is_absolute(), "hypr runtime folder must be absolute");
    let entries = match fs::read_dir(hypr) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            luned::log::say(&format!("cannot read hypr runtime folder: {error}"));
            return None;
        }
    };

    let mut newest: Option<(std::time::SystemTime, std::ffi::OsString)> = None;
    let mut scanned = 0_usize;
    for entry in entries.take(RUNTIME_ENTRIES_MAX) {
        scanned += 1;
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                luned::log::say(&format!("cannot read hypr runtime entry: {error}"));
                continue;
            }
        };
        let socket = entry.path().join(".socket.sock");
        let meta = match fs::metadata(&socket) {
            Ok(meta) => meta,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => {
                luned::log::say(&format!("cannot stat hypr socket: {error}"));
                continue;
            }
        };
        if !meta.file_type().is_socket() || !socket_listens(&socket) {
            continue;
        }
        let modified = match meta
            .modified()
            .or_else(|_| entry.metadata().and_then(|dir| dir.modified()))
        {
            Ok(modified) => modified,
            Err(error) => {
                luned::log::say(&format!("cannot read hypr socket timestamp: {error}"));
                continue;
            }
        };
        let name = entry.file_name();
        let is_newer = newest.as_ref().is_none_or(|(best_time, best_name)| {
            (modified, name.as_os_str()) > (*best_time, best_name.as_os_str())
        });
        if is_newer {
            newest = Some((modified, name));
        }
    }
    assert!(scanned <= RUNTIME_ENTRIES_MAX);
    newest.map(|(_, name)| {
        assert!(!name.is_empty(), "hypr signature directory name is empty");
        name
    })
}

#[cfg(not(target_os = "macos"))]
fn live_wayland_display(runtime: &std::path::Path) -> Option<std::ffi::OsString> {
    use std::os::unix::fs::FileTypeExt as _;

    assert!(
        runtime.is_absolute(),
        "wayland runtime folder must be absolute"
    );
    let entries = match fs::read_dir(runtime) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            luned::log::say(&format!("cannot read wayland runtime folder: {error}"));
            return None;
        }
    };

    let mut newest: Option<(std::time::SystemTime, std::ffi::OsString)> = None;
    let mut scanned = 0_usize;
    for entry in entries.take(RUNTIME_ENTRIES_MAX) {
        scanned += 1;
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                luned::log::say(&format!("cannot read wayland runtime entry: {error}"));
                continue;
            }
        };
        let name = entry.file_name();
        let named = name.to_string_lossy();
        let Some(suffix) = named.strip_prefix("wayland-") else {
            continue;
        };
        if suffix.is_empty()
            || std::path::Path::new(suffix)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                luned::log::say(&format!("cannot read wayland entry type: {error}"));
                continue;
            }
        };
        if !file_type.is_socket() || !socket_listens(&entry.path()) {
            continue;
        }
        let modified = match entry.metadata().and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                luned::log::say(&format!("cannot read wayland socket timestamp: {error}"));
                continue;
            }
        };
        let is_newer = newest.as_ref().is_none_or(|(best_time, best_name)| {
            (modified, name.as_os_str()) > (*best_time, best_name.as_os_str())
        });
        if is_newer {
            newest = Some((modified, name));
        }
    }
    assert!(scanned <= RUNTIME_ENTRIES_MAX);
    newest.map(|(_, name)| {
        assert!(!name.is_empty(), "wayland display name is empty");
        name
    })
}

#[cfg(not(target_os = "macos"))]
#[derive(Debug, PartialEq, Eq)]
struct HyprAddress(String);

#[cfg(not(target_os = "macos"))]
impl HyprAddress {
    fn parse(raw: String) -> Result<Self, &'static str> {
        let hex = raw
            .strip_prefix("0x")
            .ok_or("hyprland window address must start with 0x")?;
        if hex.is_empty() || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("hyprland window address must carry non-empty hex digits");
        }
        Ok(Self(raw))
    }

    fn dispatch_target(&self) -> String {
        format!("address:{}", self.0)
    }
}

#[cfg(not(target_os = "macos"))]
impl<'de> serde::Deserialize<'de> for HyprAddress {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(not(target_os = "macos"))]
#[derive(serde::Deserialize)]
struct HyprClient {
    title: String,
    address: HyprAddress,
}

#[cfg(not(target_os = "macos"))]
const SWAY_NODES_MAX: usize = 8192;

#[cfg(not(target_os = "macos"))]
const _: () = assert!(SWAY_NODES_MAX > 0);

#[cfg(not(target_os = "macos"))]
fn window_title_matches(candidate: &str, wanted: Option<&str>) -> bool {
    match wanted {
        Some(exact) => candidate == exact,
        None => {
            candidate == "lune"
                || candidate.starts_with("lune ")
                || candidate.starts_with("lune —")
                || candidate.starts_with("lune-")
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn hypr_window_target_matching(
    clients_json: &[u8],
    title: Option<&str>,
) -> Result<Option<String>, serde_json::Error> {
    let clients: Vec<HyprClient> = serde_json::from_slice(clients_json)?;
    Ok(clients
        .iter()
        .find(|client| window_title_matches(&client.title, title))
        .map(|window| window.address.dispatch_target()))
}

#[cfg(all(not(target_os = "macos"), test))]
fn hypr_window_target(
    clients_json: &[u8],
    title: &str,
) -> Result<Option<String>, serde_json::Error> {
    hypr_window_target_matching(clients_json, Some(title))
}

#[cfg(not(target_os = "macos"))]
#[derive(serde::Deserialize)]
struct SwayNode {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    nodes: Vec<SwayNode>,
    #[serde(default)]
    floating_nodes: Vec<SwayNode>,
}

#[cfg(not(target_os = "macos"))]
fn sway_window_target(
    tree_json: &[u8],
    title: Option<&str>,
) -> Result<Option<u64>, serde_json::Error> {
    let root: SwayNode = serde_json::from_slice(tree_json)?;
    let mut stack = vec![root];
    let mut visited = 0_usize;
    while let Some(node) = stack.pop() {
        if visited >= SWAY_NODES_MAX {
            break;
        }
        visited += 1;
        let is_leaf = node.nodes.is_empty() && node.floating_nodes.is_empty();
        if is_leaf
            && let Some(name) = node.name.as_deref()
            && window_title_matches(name, title)
        {
            return Ok(Some(node.id));
        }
        for child in node.floating_nodes.into_iter().rev() {
            stack.push(child);
        }
        for child in node.nodes.into_iter().rev() {
            stack.push(child);
        }
    }
    assert!(visited <= SWAY_NODES_MAX);
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
#[derive(serde::Deserialize)]
struct NiriWindow {
    id: u64,
    #[serde(default)]
    title: Option<String>,
}

#[cfg(not(target_os = "macos"))]
fn niri_window_target(
    windows_json: &[u8],
    title: Option<&str>,
) -> Result<Option<u64>, serde_json::Error> {
    let windows: Vec<NiriWindow> = serde_json::from_slice(windows_json)?;
    Ok(windows
        .into_iter()
        .find(|window| {
            window
                .title
                .as_deref()
                .is_some_and(|candidate| window_title_matches(candidate, title))
        })
        .map(|window| window.id))
}

#[cfg(not(target_os = "macos"))]
fn split_token(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(end) => Some((&trimmed[..end], &trimmed[end..])),
        None => Some((trimmed, "")),
    }
}

#[cfg(not(target_os = "macos"))]
fn wmctrl_window_target(stdout: &str, title: Option<&str>) -> Option<String> {
    for line in stdout.lines().take(RUNTIME_ENTRIES_MAX) {
        let Some((id, rest)) = split_token(line) else {
            continue;
        };
        let Some(hex) = id.strip_prefix("0x") else {
            continue;
        };
        if hex.is_empty() || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let Some((_desktop, rest)) = split_token(rest) else {
            continue;
        };
        let Some((_host, rest)) = split_token(rest) else {
            continue;
        };
        let candidate = rest.trim_start();
        if window_title_matches(candidate, title) {
            return Some(id.to_owned());
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn xdotool_name_pattern(title: Option<&str>) -> String {
    let Some(exact) = title else {
        return "^lune($|[ —-])".to_owned();
    };
    let mut escaped = String::with_capacity(exact.len() + 2);
    escaped.push('^');
    for character in exact.chars() {
        if matches!(
            character,
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped.push('$');
    assert!(escaped.starts_with('^'));
    assert!(escaped.ends_with('$'));
    escaped
}

#[cfg(not(target_os = "macos"))]
fn xdotool_window_target(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .take(RUNTIME_ENTRIES_MAX)
        .map(str::trim)
        .find(|line| !line.is_empty() && line.bytes().all(|byte| byte.is_ascii_digit()))
        .map(str::to_owned)
}

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum LinuxCompositor {
    Hyprland(std::ffi::OsString),
    Sway(std::ffi::OsString),
    Niri(std::ffi::OsString),
    X11Wmctrl,
    X11Xdotool,
}

#[cfg(not(target_os = "macos"))]
fn select_linux_compositor(
    hypr: Option<std::ffi::OsString>,
    sway: Option<std::ffi::OsString>,
    niri: Option<std::ffi::OsString>,
    has_x11: bool,
    has_wmctrl: bool,
    has_xdotool: bool,
) -> Option<LinuxCompositor> {
    if let Some(sig) = hypr {
        return Some(LinuxCompositor::Hyprland(sig));
    }
    if let Some(sock) = sway {
        return Some(LinuxCompositor::Sway(sock));
    }
    if let Some(sock) = niri {
        return Some(LinuxCompositor::Niri(sock));
    }
    if has_x11 {
        if has_wmctrl {
            return Some(LinuxCompositor::X11Wmctrl);
        }
        if has_xdotool {
            return Some(LinuxCompositor::X11Xdotool);
        }
    }
    None
}

fn run_focus_hook(hook: &str, title: Option<&str>) -> Result<(), String> {
    assert!(!hook.trim().is_empty(), "focus hook must be non-empty");
    let shell = std::env::var_os("SHELL")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let mut command = std::process::Command::new(&shell);
    command.args(["-c", hook]);
    if let Some(title) = title {
        command.env("LUNE_WINDOW_TITLE", title);
    } else {
        command.env_remove("LUNE_WINDOW_TITLE");
    }
    let status = luned::program::status(
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|error| format!("tray.focus_command failed to start: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("tray.focus_command exited with {status}"))
    }
}

pub fn raise_window(title: Option<&str>) -> Result<(), String> {
    let config = crate::terminal::load_config();
    if let Some(hook) = config.focus_command.as_deref() {
        return run_focus_hook(hook, title);
    }

    #[cfg(target_os = "macos")]
    {
        let _ = title;
        let bundle = crate::terminal::macos_bundle_id();
        let status = luned::program::status(
            std::process::Command::new("open")
                .args(["-b", &bundle])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .map_err(|error| {
            format!(
                "could not activate {bundle} via open: {error}; check [tray].macos_bundle_id in config.toml"
            )
        })?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "could not activate {bundle} (open exited with {status}); check [tray].macos_bundle_id in config.toml"
            ))
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty());
        let compositor = select_linux_compositor(
            hypr_signature(),
            sway_socket(),
            niri_socket(),
            has_x11,
            crate::terminal::find_on_path("wmctrl").is_some(),
            crate::terminal::find_on_path("xdotool").is_some(),
        );
        let Some(compositor) = compositor else {
            return Err(
                "could not focus lune: no supported window manager found (Hyprland, Sway, Niri, or X11 with wmctrl/xdotool); set [tray].focus_command in config.toml"
                    .to_owned(),
            );
        };
        match compositor {
            LinuxCompositor::Hyprland(signature) => raise_hyprland(&signature, title),
            LinuxCompositor::Sway(socket) => raise_sway(&socket, title),
            LinuxCompositor::Niri(socket) => raise_niri(&socket, title),
            LinuxCompositor::X11Wmctrl => raise_wmctrl(title),
            LinuxCompositor::X11Xdotool => raise_xdotool(title),
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_hyprland(signature: &std::ffi::OsStr, title: Option<&str>) -> Result<(), String> {
    let clients = luned::program::output(
        std::process::Command::new("hyprctl")
            .env(HYPRLAND_SIGNATURE, signature)
            .args(["clients", "-j"])
            .stdin(std::process::Stdio::null()),
    )
    .map_err(|error| format!("hyprctl clients failed: {error}"))?;
    if !clients.status.success() {
        return Err(format!("hyprctl clients exited with {}", clients.status));
    }
    let at = hypr_window_target_matching(&clients.stdout, title)
        .map_err(|error| format!("hyprctl clients json invalid: {error}"))?
        .ok_or_else(|| {
            "could not find an open lune window in Hyprland; set [tray].focus_command if your terminal overrides window titles"
                .to_owned()
        })?;
    let status = luned::program::status(
        std::process::Command::new("hyprctl")
            .env(HYPRLAND_SIGNATURE, signature)
            .args(["dispatch", "focuswindow", &at])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|error| format!("hyprctl focuswindow failed: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("hyprctl focuswindow exited with {status}"))
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_sway(socket: &std::ffi::OsStr, title: Option<&str>) -> Result<(), String> {
    let tree = luned::program::output(
        std::process::Command::new("swaymsg")
            .env(SWAY_SOCKET, socket)
            .args(["-t", "get_tree"])
            .stdin(std::process::Stdio::null()),
    )
    .map_err(|error| format!("swaymsg get_tree failed: {error}"))?;
    if !tree.status.success() {
        return Err(format!("swaymsg get_tree exited with {}", tree.status));
    }
    let id = sway_window_target(&tree.stdout, title)
        .map_err(|error| format!("swaymsg get_tree json invalid: {error}"))?
        .ok_or_else(|| {
            "could not find an open lune window in Sway; set [tray].focus_command if your terminal overrides window titles"
                .to_owned()
        })?;
    let criteria = format!("[con_id={id}] focus");
    let status = luned::program::status(
        std::process::Command::new("swaymsg")
            .env(SWAY_SOCKET, socket)
            .arg(&criteria)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|error| format!("swaymsg focus failed: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("swaymsg focus exited with {status}"))
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_niri(socket: &std::ffi::OsStr, title: Option<&str>) -> Result<(), String> {
    let windows = luned::program::output(
        std::process::Command::new("niri")
            .env(NIRI_SOCKET, socket)
            .args(["msg", "--json", "windows"])
            .stdin(std::process::Stdio::null()),
    )
    .map_err(|error| format!("niri msg windows failed: {error}"))?;
    if !windows.status.success() {
        return Err(format!("niri msg windows exited with {}", windows.status));
    }
    let id = niri_window_target(&windows.stdout, title)
        .map_err(|error| format!("niri msg windows json invalid: {error}"))?
        .ok_or_else(|| {
            "could not find an open lune window in Niri; set [tray].focus_command if your terminal overrides window titles"
                .to_owned()
        })?;
    let id_str = id.to_string();
    let status = luned::program::status(
        std::process::Command::new("niri")
            .env(NIRI_SOCKET, socket)
            .args(["msg", "action", "focus-window", "--id", &id_str])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|error| format!("niri msg focus-window failed: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("niri msg focus-window exited with {status}"))
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_wmctrl(title: Option<&str>) -> Result<(), String> {
    let listed = luned::program::output(
        std::process::Command::new("wmctrl")
            .arg("-l")
            .stdin(std::process::Stdio::null()),
    )
    .map_err(|error| format!("wmctrl -l failed: {error}"))?;
    if !listed.status.success() {
        return Err(format!("wmctrl -l exited with {}", listed.status));
    }
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let id = wmctrl_window_target(&stdout, title).ok_or_else(|| {
        "could not find an open lune window via wmctrl; set [tray].focus_command if your terminal overrides window titles"
            .to_owned()
    })?;
    let status = luned::program::status(
        std::process::Command::new("wmctrl")
            .args(["-i", "-a", &id])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|error| format!("wmctrl focus failed: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wmctrl focus exited with {status}"))
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_xdotool(title: Option<&str>) -> Result<(), String> {
    let pattern = xdotool_name_pattern(title);
    let listed = luned::program::output(
        std::process::Command::new("xdotool")
            .args(["search", "--name", &pattern])
            .stdin(std::process::Stdio::null()),
    )
    .map_err(|error| format!("xdotool search failed: {error}"))?;
    if !listed.status.success() {
        return Err(format!("xdotool search exited with {}", listed.status));
    }
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let id = xdotool_window_target(&stdout).ok_or_else(|| {
        "could not find an open lune window via xdotool; set [tray].focus_command if your terminal overrides window titles"
            .to_owned()
    })?;
    let status = luned::program::status(
        std::process::Command::new("xdotool")
            .args(["windowactivate", &id])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|error| format!("xdotool windowactivate failed: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("xdotool windowactivate exited with {status}"))
    }
}

pub fn raise(title: Option<&str>) {
    #[cfg(target_os = "macos")]
    {
        let _ = title;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Some(title) = title.map(str::to_owned) else {
            return;
        };
        let slot = match crate::jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                luned::log::say(&format!("lune did not raise its window: {busy}"));
                return;
            }
        };
        slot.run(move || {
            if let Err(why) = raise_window(Some(&title)) {
                luned::log::say(&format!("lune did not raise its window: {why}"));
            }
        });
    }
}

#[cfg(any(target_os = "macos", test))]
mod notifier {
    #[cfg(target_os = "macos")]
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    #[cfg(target_os = "macos")]
    use std::process::{Child, Command, Stdio};

    use luned::notifications::{CustomSound, NotificationVolume, NotificationsConfig};

    #[cfg(target_os = "macos")]
    use super::{AudioWarn, home_dir};
    use super::{Came, SoundTheme, Sounds, Told};
    #[cfg(target_os = "macos")]
    use crate::alerts::Key;
    use crate::alerts::{Alert, Sound};
    use crate::host::ToLoop;
    #[cfg(target_os = "macos")]
    use crate::peers::group;

    #[cfg(test)]
    use super::TERMINAL;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Sounding {
        Silent,
        Notifier(String),
        Afplay(PathBuf),
    }

    impl Sounding {
        fn of(sound: Option<Sound>, sounds: &mut Sounds, events: &ToLoop) -> Sounding {
            let Some(sound) = sound else {
                return Sounding::Silent;
            };
            if sounds.volume.is_full()
                && let CustomSound::Named(name) = sounds.chosen(sound)
            {
                return Sounding::Notifier(name.to_string());
            }
            sounds
                .file(sound, events)
                .map_or(Sounding::Silent, Sounding::Afplay)
        }

        fn notifier(&self) -> Option<&str> {
            match self {
                Sounding::Notifier(name) => Some(name),
                Sounding::Silent | Sounding::Afplay(_) => None,
            }
        }
    }

    fn sound_theme(home: Option<&Path>) -> SoundTheme {
        let of_system = ["/Library/Sounds", "/System/Library/Sounds"].map(PathBuf::from);
        SoundTheme {
            question: "Glass",
            bell: "Ping",
            extensions: &["aiff", "aif", "caf", "wav", "m4a"],
            dirs: home
                .map(|home| home.join("Library/Sounds"))
                .into_iter()
                .chain(of_system)
                .collect(),
        }
    }

    fn sounds(config: &NotificationsConfig, home: Option<PathBuf>) -> Sounds {
        let theme = sound_theme(home.as_deref());
        Sounds::new(config, theme, home)
    }

    fn afplay_args(file: &Path, volume: NotificationVolume) -> Vec<OsString> {
        vec![
            OsString::from("-v"),
            OsString::from(volume.format_decimal()),
            file.as_os_str().to_os_string(),
        ]
    }

    pub fn posting(
        alert: &Alert,
        group: &str,
        clicked: Option<&str>,
        terminal_bundle: &str,
        sound: Option<&str>,
    ) -> Vec<String> {
        let mut args = vec![
            ("-group", group.to_owned()),
            ("-title", guarded(&alert.title)),
            ("-message", guarded(&alert.body)),
            ("-activate", terminal_bundle.to_owned()),
        ];
        args.extend(sound.map(|name| ("-sound", name.to_owned())));
        args.extend(clicked.map(|clicked| ("-execute", clicked.to_owned())));
        args.into_iter()
            .flat_map(|(flag, value)| [flag.to_owned(), value])
            .collect()
    }

    pub fn telling(told: &Told, terminal_bundle: &str, sound: Option<&str>) -> Vec<String> {
        let mut args = vec![
            ("-title", guarded(&told.title)),
            ("-message", guarded(&told.body)),
        ];
        args.push(match told.came() {
            Came::Filed(link) => ("-open", link.url()),
            Came::Unfiled => ("-activate", terminal_bundle.to_owned()),
        });
        args.extend(sound.map(|name| ("-sound", name.to_owned())));
        args.into_iter()
            .flat_map(|(flag, value)| [flag.to_owned(), value])
            .collect()
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn error_notice(title: &str, body: &str, terminal_bundle: &str) -> Vec<String> {
        vec![
            "-group".to_owned(),
            "lune-tray-error".to_owned(),
            "-title".to_owned(),
            guarded(title),
            "-message".to_owned(),
            guarded(body),
            "-activate".to_owned(),
            terminal_bundle.to_owned(),
        ]
    }

    fn guarded(text: &str) -> String {
        format!("\\{text}")
    }

    pub fn clicked(lune: &Path, socket: &Path, group: &str) -> String {
        let quoted = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
        let (lune, socket) = (lune.to_string_lossy(), socket.to_string_lossy());
        format!(
            "{} clicked --socket {} {}",
            quoted(&lune),
            quoted(&socket),
            quoted(group)
        )
    }

    #[cfg(target_os = "macos")]
    pub(super) fn run(args: &[String]) -> Result<(), String> {
        let mut notifier = Command::new("terminal-notifier");
        notifier.args(args).stdin(Stdio::null());
        match luned::program::output(&mut notifier) {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => {
                let said = String::from_utf8_lossy(&output.stderr);
                match said
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                {
                    Some(line) => Err(format!("terminal-notifier: {line}")),
                    None => Err(format!("terminal-notifier {}", output.status)),
                }
            }
            Err(error) => Err(format!("terminal-notifier: {error}")),
        }
    }

    #[cfg(target_os = "macos")]
    fn remove(key: &Key) {
        let _ = run(&["-remove".to_owned(), group(key)]);
    }

    #[cfg(target_os = "macos")]
    fn put_up(
        args: &[String],
        sounding: &Sounding,
        volume: NotificationVolume,
        events: &ToLoop,
        audio_warn: &AudioWarn,
    ) -> Result<(), String> {
        run(args)?;
        if let Sounding::Afplay(file) = sounding {
            afplay(file, volume, events, audio_warn);
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn watch_player(
        mut playing: Child,
        events: ToLoop,
        audio_warn: AudioWarn,
    ) -> tokio::task::JoinHandle<()> {
        luned::tasks::shared().spawn_blocking(move || {
            audio_warn.say_exit(&events, "afplay", playing.wait());
        })
    }

    #[cfg(target_os = "macos")]
    fn afplay(file: &Path, volume: NotificationVolume, events: &ToLoop, audio_warn: &AudioWarn) {
        let mut command = Command::new("afplay");
        command
            .args(afplay_args(file, volume))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match luned::program::spawn(&mut command) {
            Ok(playing) => {
                drop(watch_player(playing, events.clone(), audio_warn.clone()));
            }
            Err(error) => audio_warn.say(events, &format!("afplay: {error}")),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn serve(
        mut orders: tokio::sync::mpsc::UnboundedReceiver<super::Order>,
        events: &ToLoop,
        notifications: &NotificationsConfig,
    ) {
        use super::{Order, say};

        let mut said = false;
        let audio_warn = AudioWarn::new();
        let mut sounds = sounds(notifications, home_dir());
        let mut held: Option<Option<PathBuf>> = None;
        let mut posted: HashSet<Key> = HashSet::new();
        let lune = std::env::current_exe();
        while let Some(order) = orders.blocking_recv() {
            match order {
                Order::Hold(socket) => held = Some(socket),
                Order::Post(alert) => {
                    let Some(socket) = &held else {
                        continue;
                    };
                    let group = group(&alert.key);
                    let clicked = match (socket, &lune) {
                        (Some(at), Ok(lune)) => Some(clicked(lune, at, &group)),
                        (None, _) | (_, Err(_)) => None,
                    };
                    posted.insert(alert.key.clone());
                    let bundle = crate::terminal::macos_bundle_id();
                    let sounding = Sounding::of(alert.sound, &mut sounds, events);
                    let clicked = clicked.as_deref();
                    let args = posting(&alert, &group, clicked, &bundle, sounding.notifier());
                    if let Err(why) = put_up(&args, &sounding, sounds.volume, events, &audio_warn) {
                        say(events, &mut said, &why);
                    }
                }
                Order::Tell(told) => {
                    if !told.deliverable(held.is_some()) {
                        continue;
                    }
                    let bundle = crate::terminal::macos_bundle_id();
                    let sounding = Sounding::of(told.came().sound(), &mut sounds, events);
                    let args = telling(&told, &bundle, sounding.notifier());
                    if let Err(why) = put_up(&args, &sounding, sounds.volume, events, &audio_warn) {
                        say(events, &mut said, &why);
                    }
                }
                Order::Close(key) => {
                    if held.is_some() {
                        posted.remove(&key);
                        remove(&key);
                    }
                }
            }
        }
        for key in &posted {
            remove(key);
        }
    }

    #[cfg(test)]
    mod tests {
        use lune_protocol::said::Said;
        use luned::links::Link;

        use super::*;
        use crate::alerts::{Key, Kind};
        use crate::machines::Machine;

        fn alert(kind: Kind, body: &str, sound: Option<Sound>) -> Alert {
            let (key, title) = (
                Key {
                    on: Machine::Local,
                    pid: 41,
                },
                "fix — needs permission",
            );
            Alert {
                key,
                kind,
                title: title.to_owned(),
                body: body.to_owned(),
                sound,
            }
        }

        #[test]
        fn a_notification_goes_up_by_its_group_and_runs_lune_on_a_click() {
            let lune = Path::new("/nix/x/bin/lune");
            let clicked = clicked(lune, Path::new("/var/it's/alerts.sock"), "lune-41");
            let socket = r"'/var/it'\''s/alerts.sock'";
            let said = format!("'/nix/x/bin/lune' clicked --socket {socket} 'lune-41'");
            assert_eq!(clicked, said);
            let rm = alert(Kind::Permission, "-rf: rm", Some(Sound::Bell));
            let (events, _heard) = crate::host::events();
            let sounding = Sounding::of(
                rm.sound,
                &mut sounds(&NotificationsConfig::default(), None),
                &events.to_loop(),
            );
            let args = posting(
                &rm,
                "lune-41",
                Some(&clicked),
                TERMINAL,
                sounding.notifier(),
            );
            let value = |args: &[String], flag: &str| {
                let at = args.iter().position(|arg| arg == flag)?;
                Some(args[at + 1].clone())
            };
            let said = |flag| value(&args, flag).expect("the flag is there");
            assert_eq!(said("-group"), "lune-41");
            assert_eq!(said("-message"), r"\-rf: rm");
            assert_eq!(said("-title"), r"\fix — needs permission");
            assert_eq!(
                (said("-sound").as_str(), said("-activate").as_str()),
                ("Ping", TERMINAL)
            );
            assert_eq!(said("-execute"), clicked);
            for text in [
                "[x] done",
                "(wip) fix",
                "{a = b;}",
                "<b>it</b>",
                "\"Done\" said",
                r"\n",
            ] {
                assert_eq!(guarded(text), format!("\\{text}"));
            }
            let done = alert(Kind::Done, "All done.", None);
            let again = posting(&done, "lune-41", None, TERMINAL, None);
            assert_eq!(
                (value(&again, "-sound"), value(&again, "-execute")),
                (None, None)
            );
        }

        #[test]
        fn an_issue_notification_opens_its_page_or_brings_the_terminal_forward() {
            let url = "https://github.com/owner/repo/issues/362";
            let link = Link::parse(url).expect("a link");
            let filed = Told {
                title: "Filed #362 in owner/repo".to_owned(),
                body: "[wip] a red button".to_owned(),
                delivery: super::super::Delivery::Local(Came::Filed(link)),
            };
            let pairs = |told: &Told, sound: Option<&str>| -> Vec<(String, String)> {
                let args = telling(told, TERMINAL, sound);
                args.chunks(2)
                    .map(|pair| (pair[0].clone(), pair[1].clone()))
                    .collect()
            };
            let owned = |said: &[(&str, &str)]| -> Vec<(String, String)> {
                said.iter()
                    .map(|(flag, value)| ((*flag).to_owned(), (*value).to_owned()))
                    .collect()
            };
            let said = [
                ("-title", r"\Filed #362 in owner/repo"),
                ("-message", r"\[wip] a red button"),
                ("-open", url),
            ];
            assert_eq!(pairs(&filed, None), owned(&said));
            let refused = Told {
                delivery: super::super::Delivery::Local(Came::Unfiled),
                ..filed
            };
            let said = [("-activate", TERMINAL), ("-sound", "Ping")];
            assert_eq!(pairs(&refused, Some("Ping"))[2..], owned(&said));

            let flow = Told::flow(
                "Flow ready to merge — main".to_owned(),
                "All checks passed".to_owned(),
            );
            let flow_said = [
                ("-title", r"\Flow ready to merge — main"),
                ("-message", r"\All checks passed"),
                ("-activate", TERMINAL),
                ("-sound", "Ping"),
            ];
            assert_eq!(pairs(&flow, Some("Ping")), owned(&flow_said));

            let custom_bundle = "com.googlecode.iterm2";
            let custom_post = posting(
                &alert(Kind::Done, "Ready", None),
                "lune-99",
                None,
                custom_bundle,
                None,
            );
            assert!(
                custom_post
                    .windows(2)
                    .any(|pair| pair == ["-activate", custom_bundle]),
                "{custom_post:?}"
            );
            let custom_tell = telling(&refused, custom_bundle, None);
            assert!(
                custom_tell
                    .windows(2)
                    .any(|pair| pair == ["-activate", custom_bundle]),
                "{custom_tell:?}"
            );
            let err_args = error_notice("lune tray", "launch failed", custom_bundle);
            assert!(
                err_args
                    .windows(2)
                    .any(|pair| pair == ["-activate", custom_bundle]),
                "{err_args:?}"
            );
        }

        #[test]
        fn a_mac_s_own_sounds_go_by_name_and_quieter_ones_or_files_by_afplay() {
            let home = tempfile::tempdir().expect("tempdir");
            let kept = home.path().join("Library/Sounds");
            std::fs::create_dir_all(&kept).expect("mkdir");
            let chime = kept.join("Chime.caf");
            std::fs::write(&chime, b"caf").expect("write");
            let custom = |bell_sound: CustomSound, volume: f64| NotificationsConfig {
                bell_sound: Some(bell_sound),
                volume: NotificationVolume::from_f64(volume).expect("a volume"),
                ..NotificationsConfig::default()
            };
            let named = || CustomSound::Named(Said::new("Chime".to_owned()).expect("a name"));
            let in_home = |rest: &str| CustomSound::InHome(rest.into());
            let (events, _heard) = crate::host::events();
            let to_loop = events.to_loop();
            let sounding = |config: &NotificationsConfig, sound| {
                let mut sounds = sounds(config, Some(home.path().to_owned()));
                Sounding::of(sound, &mut sounds, &to_loop)
            };
            let by_name = |name: &str| Sounding::Notifier(name.to_owned());

            let plain = NotificationsConfig::default();
            assert_eq!(sounding(&plain, None), Sounding::Silent);
            assert_eq!(sounding(&plain, Some(Sound::Question)), by_name("Glass"));
            assert_eq!(sounding(&plain, Some(Sound::Bell)), by_name("Ping"));
            for (config, wanted) in [
                (custom(named(), 1.0), by_name("Chime")),
                (custom(named(), 0.4), Sounding::Afplay(chime.clone())),
                (custom(named(), 0.0), Sounding::Silent),
                (
                    custom(in_home("Library/Sounds/Chime.caf"), 1.0),
                    Sounding::Afplay(chime.clone()),
                ),
                (custom(in_home("gone.wav"), 1.0), Sounding::Silent),
            ] {
                assert_eq!(sounding(&config, Some(Sound::Bell)), wanted, "{config:?}");
            }

            let quiet = NotificationVolume::from_f64(0.4).expect("a volume");
            assert_eq!(
                afplay_args(Path::new("/tmp/a.wav"), quiet),
                ["-v", "0.4", "/tmp/a.wav"]
            );
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[cfg(feature = "voice")]
    fn voiced() -> Voiced {
        voiced::VOICE.expect("voice feature is enabled")
    }

    #[cfg(feature = "voice")]
    #[test]
    fn the_keys_of_what_is_read_aloud_go_to_the_reader_and_only_ssh_blames_the_speakers() {
        let folder = tempfile::tempdir().expect("a folder");
        let (events, _heard) = crate::host::events();
        let desktop = |voice| Desktop {
            serving: None,
            role: Role::Undecided,
            voice,
            events: events.clone(),
        };

        let lock = File::create(folder.path().join("voice.lock")).expect("a lock");
        let holder = desktop(Voice::Holder {
            voiced: voiced(),
            listening: Listening::Unbound { _lock: Some(lock) },
        });
        assert!(matches!(holder.reader(), Reader::This(_)));
        assert!(holder.reads());
        assert!(!desktop(Voice::Undecided(voiced())).reads());
        let socket = folder.path().join("nobody-hears.sock");
        let reaching = VoiceReaching::to(voiced(), socket, events.to_loop());
        assert!(matches!(
            desktop(Voice::Peer(reaching)).reader(),
            Reader::Another(_)
        ));

        assert!(matches!(
            desktop(Voice::Unavailable(Unavailable::NoSpeakers)).reader(),
            Reader::Nobody(Nobody::Unavailable(Unavailable::NoSpeakers))
        ));
        assert!(matches!(
            desktop(Voice::Undecided(voiced())).reader(),
            Reader::Nobody(Nobody::Unreached)
        ));
    }

    #[cfg(feature = "voice")]
    #[test]
    fn what_came_of_the_voice_lock_says_which_lune_the_keys_are_for() {
        let folder = tempfile::tempdir().expect("a folder");
        let runtime = luned::folder::make(&folder.path().join("lune")).expect("a folder");
        let socket = runtime.path().join("voice.sock");
        let (events, _heard) = crate::host::events();

        let mut desktop = Desktop {
            serving: None,
            role: Role::Peer(Reaching::to(
                runtime.path().join("alerts.sock"),
                false,
                events.to_loop(),
            )),
            voice: Voice::Undecided(voiced()),
            events: events.clone(),
        };
        assert!(matches!(
            desktop.heard_voice(VoiceHeard::Peering(voiced(), socket.clone())),
            VoiceTaken::Peering
        ));
        assert!(matches!(desktop.reader(), Reader::Another(_)));
        let lock = File::create(runtime.path().join("voice.lock")).expect("a lock");
        assert!(matches!(
            desktop.heard_voice(VoiceHeard::Holding(voiced(), Held::Folder(lock, runtime))),
            VoiceTaken::Holding { peers: Ok(()) }
        ));
        assert!(
            matches!(desktop.reader(), Reader::This(_)),
            "a voiced peer on alerts.sock still reads aloud when it holds voice.lock"
        );

        let mut over_ssh = Desktop {
            serving: None,
            role: Role::Elsewhere,
            voice: Voice::Unavailable(Unavailable::NoSpeakers),
            events,
        };
        assert!(matches!(
            over_ssh.heard_voice(VoiceHeard::Peering(voiced(), socket)),
            VoiceTaken::Unchanged
        ));
        assert!(matches!(
            over_ssh.reader(),
            Reader::Nobody(Nobody::Unavailable(Unavailable::NoSpeakers))
        ));
    }

    #[test]
    fn an_issue_notification_says_what_came_of_it() {
        let url = "https://github.com/owner/repo/issues/362";
        let filed = Filed::page(url, "A red button").expect("an issue");
        let told = Told::issue("owner/repo", &Ok(filed));
        let open = Came::Filed(Link::parse(url).expect("a link"));
        let said = Told {
            title: "Filed #362 in owner/repo".to_owned(),
            body: "A red button".to_owned(),
            delivery: Delivery::Local(open),
        };
        assert_eq!(told, said);

        let refused = Told::issue("lune", &Err(Unfiled::Refused("gh: no labels".to_owned())));
        let said = Told {
            title: "No issue filed in lune".to_owned(),
            body: "gh: no labels; i has your words again".to_owned(),
            delivery: Delivery::Local(Came::Unfiled),
        };
        assert_eq!(refused, said);

        let doubt = Unfiled::InDoubt("gh: it did not answer in time".to_owned());
        let doubted = Told::issue("lune", &Err(doubt));
        assert_eq!(doubted.title, "An issue in lune may be filed");
        assert_eq!(
            doubted.body,
            "gh: it did not answer in time; i has your words, look first"
        );
        assert_eq!(doubted.came(), &Came::Unfiled);
        assert!(doubted.deliverable(false));
    }

    #[test]
    fn shared_desktop_tells_wait_for_the_lock_holder_while_local_issues_go_through() {
        let folder = tempfile::tempdir().expect("a folder");
        let (events, _heard) = crate::host::events();
        let (orders, mut taken) = channel::unbounded_channel();
        let mut desktop = Desktop {
            serving: Some((orders, thread::spawn(|| {}))),
            role: Role::Undecided,
            voice: Voice::Unavailable(Unavailable::NoVoice),
            events: events.clone(),
        };

        let flow = Told::flow(
            "Flow ready to merge — main".to_owned(),
            "All checks passed".to_owned(),
        );
        assert!(!flow.deliverable(false));
        assert!(flow.deliverable(true));
        assert_eq!(flow.came(), &Came::Unfiled);

        let url = "https://github.com/owner/repo/issues/362";
        let filed = Filed::page(url, "A red button").expect("an issue");
        let issue = Told::issue("owner/repo", &Ok(filed.clone()));
        assert!(issue.deliverable(false));
        assert!(issue.deliverable(true));

        let refused_issue =
            Told::issue("owner/repo", &Err(Unfiled::Refused("no labels".to_owned())));
        assert!(refused_issue.deliverable(false));

        let finding = lune_domain::reviews::FindingId::parse("f1").expect("a finding id");
        let followup = Told::followup_issue("owner/repo", &finding, &Ok(filed));
        assert!(followup.deliverable(false));
        assert!(followup.deliverable(true));

        let refused_followup = Told::followup_issue(
            "owner/repo",
            &finding,
            &Err(Unfiled::InDoubt("timed out".to_owned())),
        );
        assert!(refused_followup.deliverable(false));

        desktop.tell(flow.clone());
        assert!(taken.try_recv().is_err());

        desktop.tell(issue.clone());
        assert!(matches!(taken.try_recv(), Ok(Order::Tell(told)) if told == issue));
        desktop.tell(followup.clone());
        assert!(matches!(taken.try_recv(), Ok(Order::Tell(told)) if told == followup));

        let peer_socket = folder.path().join("peer.sock");
        assert!(matches!(
            desktop.heard(Heard::Peering(peer_socket), false),
            Taken::Unchanged
        ));
        assert!(matches!(desktop.role, Role::Peer(_)));
        assert!(!desktop.holds_lock());

        desktop.tell(flow.clone());
        assert!(taken.try_recv().is_err());

        desktop.tell(issue.clone());
        assert!(matches!(taken.try_recv(), Ok(Order::Tell(told)) if told == issue));
        desktop.tell(followup.clone());
        assert!(matches!(taken.try_recv(), Ok(Order::Tell(told)) if told == followup));

        let lock = File::create(folder.path().join("alerts.lock")).expect("a lock");
        let refusal = luned::folder::Refusal::Open(folder.path().to_owned());
        assert!(matches!(
            desktop.heard(
                Heard::Holding(Held::Refused {
                    lock: Some(lock),
                    refusal,
                }),
                false,
            ),
            Taken::Holding { clicks: Err(_) }
        ));
        assert!(desktop.holds_lock());
        assert!(matches!(taken.try_recv(), Ok(Order::Hold(None))));

        desktop.tell(flow.clone());
        assert!(matches!(taken.try_recv(), Ok(Order::Tell(told)) if told == flow));

        let (bound_orders, mut bound_taken) = channel::unbounded_channel();
        let mut bound = Desktop {
            serving: Some((bound_orders, thread::spawn(|| {}))),
            role: Role::Undecided,
            voice: Voice::Unavailable(Unavailable::NoVoice),
            events: events.clone(),
        };
        let runtime = luned::folder::make(&folder.path().join("lune")).expect("a runtime folder");
        let bound_lock = File::create(runtime.path().join("alerts.lock")).expect("a lock");
        let expected_socket = runtime.path().join(peers::SOCKET);
        assert!(matches!(
            bound.heard(Heard::Holding(Held::Folder(bound_lock, runtime)), false),
            Taken::Holding { clicks: Ok(()) }
        ));
        assert!(bound.holds_lock());
        assert!(matches!(
            bound_taken.try_recv(),
            Ok(Order::Hold(Some(socket))) if socket == expected_socket
        ));
        bound.tell(flow.clone());
        assert!(matches!(bound_taken.try_recv(), Ok(Order::Tell(told)) if told == flow));
        bound.tell(issue.clone());
        assert!(matches!(bound_taken.try_recv(), Ok(Order::Tell(told)) if told == issue));

        let elsewhere = Desktop {
            serving: None,
            role: Role::Elsewhere,
            voice: Voice::Unavailable(Unavailable::NoSpeakers),
            events,
        };
        assert!(!elsewhere.holds_lock());
        elsewhere.tell(flow);
        elsewhere.tell(issue);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_lune_that_may_not_hear_in_the_folder_still_reads_aloud_and_says_why() {
        let folder = tempfile::tempdir().expect("a folder");
        let (events, _heard) = crate::host::events();
        let mut desktop = Desktop {
            serving: None,
            role: Role::Undecided,
            voice: Voice::Undecided(voiced()),
            events,
        };

        let lock = File::create(folder.path().join("voice.lock")).expect("a lock");
        let refusal = luned::folder::Refusal::Open(folder.path().to_owned());
        let taken = desktop.heard_voice(VoiceHeard::Holding(
            voiced(),
            Held::Refused {
                lock: Some(lock),
                refusal,
            },
        ));
        assert!(
            matches!(
                &taken,
                VoiceTaken::Holding {
                    peers: Err(SocketLost::Folder(folder::Refusal::Open(path)))
                } if path == folder.path()
            ),
            "{taken:?}"
        );
        assert!(desktop.reads_aloud());
        assert!(matches!(
            desktop.voice,
            Voice::Holder {
                listening: Listening::Unbound { _lock: Some(_) },
                ..
            }
        ));

        let (events, _heard) = crate::host::events();
        let socket = folder.path().join("voice.sock");
        let mut peered = Desktop {
            serving: None,
            role: Role::Undecided,
            voice: Voice::Peer(VoiceReaching::to(voiced(), socket, events.to_loop())),
            events,
        };
        let refusal = luned::folder::Refusal::Io(
            folder.path().join("voice.lock"),
            io::Error::other("lock unavailable"),
        );
        let taken = peered.heard_voice(VoiceHeard::Holding(
            voiced(),
            Held::Refused {
                lock: None,
                refusal,
            },
        ));
        assert!(
            matches!(
                &taken,
                VoiceTaken::Holding {
                    peers: Err(SocketLost::Folder(folder::Refusal::Io(path, _)))
                } if path.ends_with("voice.lock")
            ),
            "{taken:?}"
        );
        assert!(peered.reads_aloud());
        assert!(matches!(
            peered.voice,
            Voice::Holder {
                listening: Listening::Unbound { _lock: None },
                ..
            }
        ));
    }

    #[cfg(not(feature = "voice"))]
    #[test]
    fn a_lune_without_a_voice_reads_nothing_aloud_whatever_it_holds() {
        let folder = tempfile::tempdir().expect("a folder");
        let (events, _heard) = crate::host::events();
        let desktop = |role| Desktop {
            serving: None,
            role,
            voice: Voice::Unavailable(Unavailable::NoVoice),
            events: events.clone(),
        };

        let lock = File::create(folder.path().join("lock")).expect("a lock");
        let socket = folder.path().join("nobody-hears.sock");
        let roles = [
            Role::Holder(Listening::Unbound { _lock: Some(lock) }),
            Role::Peer(Reaching::to(socket, false, events.to_loop())),
            Role::Undecided,
            Role::Elsewhere,
        ];
        for role in roles {
            let desktop = desktop(role);
            assert!(matches!(
                desktop.reader(),
                Reader::Nobody(Nobody::Unavailable(Unavailable::NoVoice))
            ));
            assert!(!desktop.reads());
        }
    }

    #[test]
    fn other_focus_distinguishes_peer_focus_from_unknown_roles() {
        let folder = tempfile::tempdir().expect("a folder");
        let (events, _heard) = crate::host::events();
        let desktop = |role| Desktop {
            serving: None,
            role,
            voice: Voice::Unavailable(Unavailable::NoVoice),
            events: events.clone(),
        };
        let lock = File::create(folder.path().join("alerts.lock")).expect("a lock");
        let mut holder = desktop(Role::Holder(Listening::Bound {
            _lock: lock,
            socket: folder.path().join("alerts.sock"),
            peers: Peers::default(),
        }));
        assert_eq!(holder.other_focus(), OtherFocus::Unfocused);

        let (peer_stream, _other) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
        assert!(matches!(
            holder.heard(Heard::Peer(1, peers::Peered::Came(peer_stream)), false),
            Taken::Unchanged
        ));
        assert!(matches!(
            holder.heard(Heard::Peer(1, peers::Peered::Unfocuses), false),
            Taken::Unchanged
        ));
        assert!(matches!(
            holder.heard(Heard::Peer(1, peers::Peered::Focused), false),
            Taken::Unchanged
        ));
        assert_eq!(holder.other_focus(), OtherFocus::Focused);

        let socket = folder.path().join("nobody-hears.sock");
        for role in [
            Role::Peer(Reaching::to(socket, false, events.to_loop())),
            Role::Undecided,
            Role::Elsewhere,
        ] {
            assert_eq!(desktop(role).other_focus(), OtherFocus::Unknown);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn a_socket_nobody_listens_on(path: &std::path::Path) {
        use rustix::net::{
            AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, socket_with,
        };

        let socket = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("a socket");
        let address = SocketAddrUnix::new(path).expect("a socket path");
        bind(&socket, &address).expect("a socket bound and never listening");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn live_hypr_signature_picks_the_newest_instance_with_a_socket() {
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
        use std::os::unix::net::UnixListener;

        let root = tempfile::tempdir().expect("a folder");
        let instance = |name: &str| {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).expect("instance dir");
            dir.join(".socket.sock")
        };
        let modified_at = |socket: &std::path::Path, socket_secs: i64| {
            let at = Timespec {
                tv_sec: socket_secs,
                tv_nsec: 0,
            };
            utimensat(
                CWD,
                socket,
                &Timestamps {
                    last_access: at,
                    last_modification: at,
                },
                AtFlags::empty(),
            )
            .expect("set socket modified time");
        };
        let older_live = instance("older_live");
        let _older_live = UnixListener::bind(&older_live).expect("socket");
        modified_at(&older_live, 10);
        let live = instance("live");
        let _live = UnixListener::bind(&live).expect("socket");
        modified_at(&live, 20);
        let dead_newer = instance("dead_newer");
        a_socket_nobody_listens_on(&dead_newer);
        modified_at(&dead_newer, 40);
        File::create(root.path().join("stray_file")).expect("stray file");
        fs::create_dir_all(root.path().join("logs_only")).expect("logs_only dir");
        let plain_dir = root.path().join("plain_file");
        fs::create_dir_all(&plain_dir).expect("plain_file dir");
        let plain_file = File::create(plain_dir.join(".socket.sock")).expect("plain file");
        plain_file
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(30))
            .expect("set plain file time");

        assert_eq!(
            live_hypr_signature(root.path()).as_deref(),
            Some(std::ffi::OsStr::new("live"))
        );
        let empty = tempfile::tempdir().expect("empty folder");
        assert_eq!(live_hypr_signature(empty.path()), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn live_wayland_display_picks_only_a_wayland_socket() {
        let root = tempfile::tempdir().expect("a folder");
        File::create(root.path().join("wayland-1.lock")).expect("lock file");
        File::create(root.path().join("wayland-2")).expect("plain file");
        let _bare =
            std::os::unix::net::UnixListener::bind(root.path().join("wayland-")).expect("socket");
        a_socket_nobody_listens_on(&root.path().join("wayland-9"));
        assert_eq!(live_wayland_display(root.path()), None);
        let _listener =
            std::os::unix::net::UnixListener::bind(root.path().join("wayland-1")).expect("socket");
        assert_eq!(
            live_wayland_display(root.path()).as_deref(),
            Some(std::ffi::OsStr::new("wayland-1"))
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn compositor_discovery_falls_back_when_env_points_to_stale_or_invalid_name() {
        use std::ffi::{OsStr, OsString};
        use std::os::unix::net::UnixListener;

        let root = tempfile::tempdir().expect("a folder");
        let live_hypr = root.path().join("hypr/live_sig");
        fs::create_dir_all(&live_hypr).expect("hypr dir");
        let _hypr_sock = UnixListener::bind(live_hypr.join(".socket.sock")).expect("hypr socket");
        let dead_hypr = root.path().join("hypr/dead_sig");
        fs::create_dir_all(&dead_hypr).expect("dead hypr dir");
        a_socket_nobody_listens_on(&dead_hypr.join(".socket.sock"));
        let _wayland_sock =
            UnixListener::bind(root.path().join("wayland-1")).expect("wayland socket");
        a_socket_nobody_listens_on(&root.path().join("wayland-dead"));

        assert_eq!(
            resolve_hypr_signature(Some(OsString::from("stale_sig")), Some(root.path())).as_deref(),
            Some(OsStr::new("live_sig"))
        );
        assert_eq!(
            resolve_hypr_signature(Some(OsString::from("dead_sig")), Some(root.path())).as_deref(),
            Some(OsStr::new("live_sig"))
        );
        assert_eq!(
            resolve_hypr_signature(Some(OsString::from("../escape")), Some(root.path())).as_deref(),
            Some(OsStr::new("live_sig"))
        );
        assert_eq!(
            resolve_hypr_signature(Some(OsString::from("live_sig")), Some(root.path())).as_deref(),
            Some(OsStr::new("live_sig"))
        );
        assert_eq!(
            resolve_hypr_signature(Some(OsString::from("only_env")), None).as_deref(),
            Some(OsStr::new("only_env"))
        );
        assert_eq!(
            resolve_hypr_signature(Some(OsString::from("../escape")), None),
            None
        );

        assert_eq!(
            resolve_wayland_display(Some(OsString::from("wayland-9")), Some(root.path()))
                .as_deref(),
            Some(OsStr::new("wayland-1"))
        );
        assert_eq!(
            resolve_wayland_display(Some(OsString::from("wayland-dead")), Some(root.path()))
                .as_deref(),
            Some(OsStr::new("wayland-1"))
        );
        assert_eq!(
            resolve_wayland_display(Some(OsString::from("wayland-1")), Some(root.path()))
                .as_deref(),
            Some(OsStr::new("wayland-1"))
        );

        let nested = tempfile::tempdir().expect("nested folder");
        let abs_socket = nested.path().join("wayland-nested");
        let abs_listener = UnixListener::bind(&abs_socket).expect("absolute wayland socket");
        assert_eq!(
            resolve_wayland_display(Some(abs_socket.as_os_str().to_owned()), Some(root.path()))
                .as_deref(),
            Some(abs_socket.as_os_str())
        );
        assert_eq!(
            resolve_wayland_display(Some(abs_socket.as_os_str().to_owned()), None).as_deref(),
            Some(abs_socket.as_os_str())
        );
        drop(abs_listener);
        fs::remove_file(&abs_socket).expect("the absolute socket goes");
        a_socket_nobody_listens_on(&abs_socket);
        assert_eq!(
            resolve_wayland_display(Some(abs_socket.as_os_str().to_owned()), Some(root.path()))
                .as_deref(),
            Some(OsStr::new("wayland-1"))
        );
        assert_eq!(
            resolve_wayland_display(Some(abs_socket.as_os_str().to_owned()), None),
            None
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn hypr_window_target_parses_typed_clients_and_rejects_malformed_addresses() {
        let valid = r#"[
            {"title": "other", "address": "0x10aB", "workspace": {"id": 1}},
            {"title": "lune — main", "address": "0x55a1b2c3d4e0", "floating": false}
        ]"#
        .as_bytes();
        assert_eq!(
            hypr_window_target(valid, "lune — main").expect("valid json"),
            Some("address:0x55a1b2c3d4e0".to_owned())
        );
        assert_eq!(
            hypr_window_target(valid, "missing").expect("valid json"),
            None
        );

        for invalid in [
            br#"[{"title": "lune", "address": ""}]"#.as_slice(),
            br#"[{"title": "lune", "address": "0x"}]"#.as_slice(),
            br#"[{"title": "lune", "address": "0x123,floating"}]"#.as_slice(),
            br#"[{"title": "lune", "address": "deadbeef"}]"#.as_slice(),
            br#"[{"title": "lune"}]"#.as_slice(),
            b"[null]".as_slice(),
        ] {
            assert!(
                hypr_window_target(invalid, "lune").is_err(),
                "expected parse failure for {}",
                String::from_utf8_lossy(invalid)
            );
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn compositor_selection_prefers_hyprland_then_sway_then_niri_then_x11() {
        use std::ffi::OsString;

        assert_eq!(
            select_linux_compositor(
                Some(OsString::from("sig")),
                Some(OsString::from("/run/sway.sock")),
                Some(OsString::from("/run/niri.sock")),
                true,
                true,
                true,
            ),
            Some(LinuxCompositor::Hyprland(OsString::from("sig")))
        );
        assert_eq!(
            select_linux_compositor(
                None,
                Some(OsString::from("/run/sway.sock")),
                Some(OsString::from("/run/niri.sock")),
                true,
                true,
                true,
            ),
            Some(LinuxCompositor::Sway(OsString::from("/run/sway.sock")))
        );
        assert_eq!(
            select_linux_compositor(
                None,
                None,
                Some(OsString::from("/run/niri.sock")),
                true,
                true,
                true,
            ),
            Some(LinuxCompositor::Niri(OsString::from("/run/niri.sock")))
        );
        assert_eq!(
            select_linux_compositor(None, None, None, true, true, true),
            Some(LinuxCompositor::X11Wmctrl)
        );
        assert_eq!(
            select_linux_compositor(None, None, None, true, false, true),
            Some(LinuxCompositor::X11Xdotool)
        );
        assert_eq!(
            select_linux_compositor(None, None, None, false, true, true),
            None
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn sway_niri_and_x11_window_parsers_locate_lune_windows() {
        let sway_tree = r#"{
            "id": 1,
            "name": "root",
            "nodes": [
                {"id": 10, "name": "browser", "nodes": []},
                {"id": 20, "name": "lune", "floating_nodes": [
                    {"id": 42, "name": "lune — main", "nodes": []}
                ]}
            ]
        }"#
        .as_bytes();
        assert_eq!(
            sway_window_target(sway_tree, Some("lune — main")).expect("valid sway tree"),
            Some(42)
        );
        assert_eq!(
            sway_window_target(sway_tree, None).expect("valid sway tree"),
            Some(42)
        );
        assert_eq!(
            sway_window_target(sway_tree, Some("lune")).expect("valid sway tree"),
            None
        );

        let niri_windows = r#"[
            {"id": 7, "title": "Firefox"},
            {"id": 99, "title": "lune — feature"}
        ]"#
        .as_bytes();
        assert_eq!(
            niri_window_target(niri_windows, Some("lune — feature")).expect("valid niri json"),
            Some(99)
        );
        assert_eq!(
            niri_window_target(niri_windows, None).expect("valid niri json"),
            Some(99)
        );

        let wmctrl_out = "\
0x01200003  0 devbox Firefox\n\
0x0240000a  0 0a lune — main\n";
        assert_eq!(
            wmctrl_window_target(wmctrl_out, Some("lune — main")).as_deref(),
            Some("0x0240000a")
        );
        assert_eq!(
            wmctrl_window_target(wmctrl_out, None).as_deref(),
            Some("0x0240000a")
        );

        assert_eq!(
            xdotool_window_target("not-a-number\n37748739\n37748740\n").as_deref(),
            Some("37748739")
        );
        assert_eq!(xdotool_name_pattern(None), "^lune($|[ —-])");
        assert_eq!(
            xdotool_name_pattern(Some("-app (v1.2) [ok]+?")),
            r"^-app \(v1\.2\) \[ok\]\+\?$"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_linux_sound_is_a_file_or_a_name_in_the_first_theme_folder_that_has_it() {
        use std::path::Path;

        let dir = tempfile::tempdir().expect("tempdir");
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        let sound = |data: &Path, name: &str| {
            let theme = data.join("sounds/freedesktop/stereo");
            std::fs::create_dir_all(&theme).expect("mkdir");
            let file = theme.join(name);
            std::fs::write(&file, b"ogg").expect("write");
            file
        };
        let question = sound(&first, "window-question.oga");
        let _ = sound(&second, "window-question.oga");
        let ding = sound(&second, "ding.wav");
        let dirs = std::env::join_paths([Path::new("relative"), &first, &second]).expect("join");
        let (events, _heard) = crate::host::events();
        let to_loop = events.to_loop();
        let found = |config: &NotificationsConfig, sound| {
            let theme = freedesktop::sound_theme(Some(&dirs));
            Sounds::new(config, theme, Some(second.clone())).file(sound, &to_loop)
        };
        let custom = |bell_sound| NotificationsConfig {
            bell_sound: Some(bell_sound),
            ..NotificationsConfig::default()
        };

        let plain = NotificationsConfig::default();
        assert_eq!(found(&plain, Sound::Question), Some(question.clone()));
        for (bell, wanted) in [
            (
                CustomSound::Named(Said::new("ding".to_owned()).expect("a name")),
                Some(ding.clone()),
            ),
            (
                CustomSound::Named(Said::new("ding.wav".to_owned()).expect("a name")),
                Some(ding.clone()),
            ),
            (CustomSound::File(ding.clone()), Some(ding.clone())),
            (
                CustomSound::InHome("sounds/freedesktop/stereo/ding.wav".into()),
                Some(ding.clone()),
            ),
            (CustomSound::File("/no/such/sound.oga".into()), None),
        ] {
            assert_eq!(found(&custom(bell.clone()), Sound::Bell), wanted, "{bell}");
        }
        let silent = NotificationsConfig {
            volume: NotificationVolume::ZERO,
            ..plain
        };
        assert_eq!(found(&silent, Sound::Question), None);

        let half = NotificationVolume::from_f64(0.5).expect("half");
        assert_eq!(
            freedesktop::pw_play_args(Path::new("/a.oga"), half),
            ["--volume", "0.5", "/a.oga"]
        );
        assert_eq!(
            freedesktop::paplay_args(Path::new("/a.oga"), half),
            ["--volume=32768", "/a.oga"]
        );
    }

    #[test]
    fn missing_notification_sound_warns_once_and_zero_volume_stays_silent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theme = SoundTheme {
            question: "missing-question",
            bell: "missing-bell",
            extensions: &["oga", "wav"],
            dirs: vec![dir.path().to_owned()],
        };
        let config = NotificationsConfig {
            bell_sound: Some(CustomSound::File(PathBuf::from("/no/such/bell.wav"))),
            ..NotificationsConfig::default()
        };
        let (events, heard) = crate::host::events();
        let to_loop = events.to_loop();
        let mut sounds = Sounds::new(&config, theme, None);

        assert_eq!(sounds.file(Sound::Bell, &to_loop), None);
        assert_eq!(sounds.file(Sound::Bell, &to_loop), None);
        let first = heard.try_recv().expect("a missing bell warning");
        let Event::Notice(Level::Warn, note) = first else {
            panic!("expected a warning notice for missing bell");
        };
        assert!(note.as_str().contains("/no/such/bell.wav"), "{note}");
        assert!(heard.try_recv().is_err());

        assert_eq!(sounds.file(Sound::Question, &to_loop), None);
        assert_eq!(sounds.file(Sound::Question, &to_loop), None);
        let second = heard.try_recv().expect("a missing question warning");
        let Event::Notice(Level::Warn, note) = second else {
            panic!("expected a warning notice for missing question");
        };
        assert!(note.as_str().contains("missing-question"), "{note}");
        assert!(heard.try_recv().is_err());

        let silent_theme = SoundTheme {
            question: "missing-question",
            bell: "missing-bell",
            extensions: &["oga", "wav"],
            dirs: vec![dir.path().to_owned()],
        };
        let silent_config = NotificationsConfig {
            volume: NotificationVolume::ZERO,
            bell_sound: Some(CustomSound::File(PathBuf::from("/no/such/bell.wav"))),
            ..NotificationsConfig::default()
        };
        let mut silent = Sounds::new(&silent_config, silent_theme, None);
        assert_eq!(silent.file(Sound::Bell, &to_loop), None);
        assert!(heard.try_recv().is_err());
    }

    #[test]
    fn named_sound_with_extension_resolves_before_appending_theme_extensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theme_dir = dir.path().join("theme");
        fs::create_dir_all(&theme_dir).expect("mkdir");
        let wav = theme_dir.join("chime.wav");
        fs::write(&wav, b"wav").expect("write");
        let outside = dir.path().join("escape.wav");
        fs::write(&outside, b"wav").expect("write");
        let theme = SoundTheme {
            question: "chime",
            bell: "chime.wav",
            extensions: &["oga", "wav"],
            dirs: vec![theme_dir.clone()],
        };
        let (events, heard) = crate::host::events();
        let to_loop = events.to_loop();
        let mut sounds = Sounds::new(&NotificationsConfig::default(), theme, None);

        assert_eq!(sounds.file(Sound::Bell, &to_loop), Some(wav.clone()));
        assert_eq!(sounds.file(Sound::Question, &to_loop), Some(wav));
        assert!(heard.try_recv().is_err());

        for escaped in [
            outside.to_string_lossy().into_owned(),
            "../escape.wav".to_owned(),
        ] {
            let escaped_theme = SoundTheme {
                question: "chime",
                bell: "chime",
                extensions: &["oga", "wav"],
                dirs: vec![theme_dir.clone()],
            };
            let escaped_config = NotificationsConfig {
                bell_sound: Some(CustomSound::Named(Said::new(escaped).expect("a name"))),
                ..NotificationsConfig::default()
            };
            let mut escaped_sounds = Sounds::new(&escaped_config, escaped_theme, None);
            assert_eq!(escaped_sounds.file(Sound::Bell, &to_loop), None);
            let _ = heard
                .try_recv()
                .expect("a missing warning for rejected name");
        }
    }

    #[test]
    fn audio_playback_failure_warns_once_and_handles_closed_channel() {
        let (events, heard) = crate::host::events();
        let to_loop = events.to_loop();
        let audio_warn = AudioWarn::new();

        audio_warn.say(&to_loop, "pw-play: permission denied");
        audio_warn.say(&to_loop, "paplay: not found");
        let notice = heard.try_recv().expect("a playback warning");
        let Event::Notice(Level::Warn, note) = notice else {
            panic!("expected a playback warning notice");
        };
        assert!(
            note.as_str().contains("pw-play: permission denied"),
            "{note}"
        );
        assert!(heard.try_recv().is_err());

        drop(heard);
        let fresh = AudioWarn::new();
        fresh.say(&to_loop, "closed channel");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn freedesktop_player_exit_failure_warns_once() {
        use std::process::Stdio;

        let (events, heard) = crate::host::events();
        let to_loop = events.to_loop();
        let audio_warn = AudioWarn::new();
        luned::tasks::shared().block_on(async {
            let mut watchers = Vec::with_capacity(2);
            for _ in 0..2 {
                let mut cmd = tokio::process::Command::new("sh");
                cmd.args(["-c", "exit 1"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let child = luned::program::spawn_tokio(&mut cmd).expect("spawn sh");
                watchers.push(freedesktop::watch_player(
                    "pw-play",
                    child,
                    to_loop.clone(),
                    audio_warn.clone(),
                ));
            }
            for watcher in watchers {
                watcher.await.expect("player watcher completed");
            }
        });
        let notice = heard.try_recv().expect("a player failure warning");
        let Event::Notice(Level::Warn, note) = notice else {
            panic!("expected a player failure warning notice");
        };
        assert!(note.as_str().contains("pw-play"), "{note}");
        assert!(heard.try_recv().is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_player_exit_failure_warns_once() {
        use std::process::{Command, Stdio};

        let (events, heard) = crate::host::events();
        let to_loop = events.to_loop();
        let audio_warn = AudioWarn::new();
        let mut watchers = Vec::with_capacity(2);
        for _ in 0..2 {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "exit 1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = luned::program::spawn(&mut cmd).expect("spawn sh");
            watchers.push(notifier::watch_player(
                child,
                to_loop.clone(),
                audio_warn.clone(),
            ));
        }
        luned::tasks::shared().block_on(async {
            for watcher in watchers {
                watcher.await.expect("player watcher completed");
            }
        });
        let notice = heard.try_recv().expect("a player failure warning");
        let Event::Notice(Level::Warn, note) = notice else {
            panic!("expected a player failure warning notice");
        };
        assert!(note.as_str().contains("afplay"), "{note}");
        assert!(heard.try_recv().is_err());
    }
}

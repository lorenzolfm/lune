use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc::{self as channel, UnboundedReceiver, UnboundedSender};

use lune_protocol::said::Said;
use luned::folder;
use luned::issues::{Filed, Unfiled};
use luned::links::Link;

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
    pub title: String,
    pub body: String,
    pub came: Came,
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
            came: Came::Unfiled,
        };
        match filed {
            Ok(filed) => Told {
                title: format!("Filed {} in {repository}", filed.number()),
                body: filed.title().to_owned(),
                came: Came::Filed(filed.link()),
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
        Told {
            title,
            body,
            came: Came::Unfiled,
        }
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
    pub fn start(events: &Events, luned: PathBuf) -> Desktop {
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
        let worker = thread::spawn(move || serve(taken, &serving));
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
        self.order(Order::Tell(told));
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

    #[cfg(all(test, not(feature = "voice")))]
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

#[cfg(not(target_os = "macos"))]
fn serve(orders: UnboundedReceiver<Order>, events: &ToLoop) {
    luned::tasks::shared().block_on(freedesktop::serve(orders, events));
}

#[cfg(target_os = "macos")]
fn serve(orders: UnboundedReceiver<Order>, events: &ToLoop) {
    notifier::serve(orders, events);
}

#[cfg(not(target_os = "macos"))]
mod freedesktop {
    use std::collections::HashMap;
    use std::io;
    use std::num::NonZeroU32;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio_stream::wrappers::UnboundedReceiverStream;
    use tokio_stream::{self as stream, StreamExt as _};
    use zbus::connection::Builder;
    use zbus::names::UniqueName;
    use zbus::{Connection, Proxy, Variant};

    use super::{Came, Order, Told, say};
    use crate::alerts::{Alert, Key, Kind, Sound};
    use crate::host::{Event, ToLoop};

    const SERVER: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    const ANSWER: Duration = Duration::from_secs(5);

    const CLOSING: Duration = Duration::from_secs(1);

    const SOUNDS: &str = "/run/current-system/sw/share/sounds/freedesktop/stereo";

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

    pub async fn serve(orders: UnboundedReceiver<Order>, events: &ToLoop) {
        let mut said = false;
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
                                play(sound);
                            }
                        }
                        Err(error) => say(events, &mut said, &why(&error)),
                    }
                }
                Heard::Order(Order::Tell(telling)) => match tell(&proxy, &telling).await {
                    Ok(posted) => {
                        told.retain(|(was, _)| was.by == posted.by);
                        if let Some(sound) = telling.came.sound() {
                            play(sound);
                        }
                        told.push((posted, telling.came));
                    }
                    Err(error) => say(events, &mut said, &why(&error)),
                },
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
        let (click, urgency) = match told.came {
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

    fn play(sound: Sound) {
        let name = match sound {
            Sound::Question => "window-question",
            Sound::Bell => "bell",
        };
        let file = Path::new(SOUNDS).join(format!("{name}.oga"));
        if !file.is_file() {
            return;
        }
        let mut play = tokio::process::Command::new("pw-play");
        play.arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = play.spawn();
    }
}

#[cfg(any(target_os = "macos", test))]
pub const TERMINAL: &str = "com.mitchellh.ghostty";

#[cfg(not(target_os = "macos"))]
pub const HYPRLAND_SIGNATURE: &str = "HYPRLAND_INSTANCE_SIGNATURE";

#[cfg(not(target_os = "macos"))]
pub const WAYLAND_DISPLAY: &str = "WAYLAND_DISPLAY";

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
fn hypr_window_target(
    clients_json: &[u8],
    title: &str,
) -> Result<Option<String>, serde_json::Error> {
    let clients: Vec<HyprClient> = serde_json::from_slice(clients_json)?;
    Ok(clients
        .iter()
        .find(|client| client.title == title)
        .map(|window| window.address.dispatch_target()))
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
            let Some(signature) = hypr_signature() else {
                return;
            };
            let clients = match std::process::Command::new("hyprctl")
                .env(HYPRLAND_SIGNATURE, &signature)
                .args(["clients", "-j"])
                .stdin(std::process::Stdio::null())
                .output()
            {
                Ok(clients) => clients,
                Err(error) => {
                    luned::log::say(&format!("hyprctl clients failed: {error}"));
                    return;
                }
            };
            if !clients.status.success() {
                luned::log::say(&format!("hyprctl clients exited with {}", clients.status));
                return;
            }
            let at = match hypr_window_target(&clients.stdout, &title) {
                Ok(Some(at)) => at,
                Ok(None) => return,
                Err(error) => {
                    luned::log::say(&format!("hyprctl clients json invalid: {error}"));
                    return;
                }
            };
            match std::process::Command::new("hyprctl")
                .env(HYPRLAND_SIGNATURE, &signature)
                .args(["dispatch", "focuswindow", &at])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    luned::log::say(&format!("hyprctl focuswindow exited with {status}"));
                }
                Err(error) => {
                    luned::log::say(&format!("hyprctl focuswindow failed: {error}"));
                }
            }
        });
    }
}

#[cfg(any(target_os = "macos", test))]
mod notifier {
    #[cfg(target_os = "macos")]
    use std::collections::HashSet;
    use std::path::Path;
    #[cfg(target_os = "macos")]
    use std::path::PathBuf;
    #[cfg(target_os = "macos")]
    use std::process::{Command, Stdio};

    use super::{Came, Told};
    #[cfg(target_os = "macos")]
    use crate::alerts::Key;
    use crate::alerts::{Alert, Sound};
    #[cfg(target_os = "macos")]
    use crate::host::ToLoop;
    #[cfg(target_os = "macos")]
    use crate::peers::group;

    use super::TERMINAL;

    pub fn posting(alert: &Alert, group: &str, clicked: Option<&str>) -> Vec<String> {
        let mut args = vec![
            ("-group", group.to_owned()),
            ("-title", guarded(&alert.title)),
            ("-message", guarded(&alert.body)),
            ("-activate", TERMINAL.to_owned()),
        ];
        args.extend(
            alert
                .sound
                .map(|sound| ("-sound", sounded(sound).to_owned())),
        );
        args.extend(clicked.map(|clicked| ("-execute", clicked.to_owned())));
        args.into_iter()
            .flat_map(|(flag, value)| [flag.to_owned(), value])
            .collect()
    }

    pub fn telling(told: &Told) -> Vec<String> {
        let mut args = vec![
            ("-title", guarded(&told.title)),
            ("-message", guarded(&told.body)),
        ];
        args.push(match &told.came {
            Came::Filed(link) => ("-open", link.url()),
            Came::Unfiled => ("-activate", TERMINAL.to_owned()),
        });
        args.extend(
            told.came
                .sound()
                .map(|sound| ("-sound", sounded(sound).to_owned())),
        );
        args.into_iter()
            .flat_map(|(flag, value)| [flag.to_owned(), value])
            .collect()
    }

    fn sounded(sound: Sound) -> &'static str {
        match sound {
            Sound::Question => "Glass",
            Sound::Bell => "Ping",
        }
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
    fn run(args: &[String]) -> Result<(), String> {
        let mut notifier = Command::new("terminal-notifier");
        notifier.args(args).stdin(Stdio::null());
        match notifier.output() {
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
    pub(super) fn serve(
        mut orders: tokio::sync::mpsc::UnboundedReceiver<super::Order>,
        events: &ToLoop,
    ) {
        use super::{Order, say};

        let mut said = false;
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
                    if let Err(why) = run(&posting(&alert, &group, clicked.as_deref())) {
                        say(events, &mut said, &why);
                    }
                }
                Order::Tell(told) => {
                    if let Err(why) = run(&telling(&told)) {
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
            let args = posting(&rm, "lune-41", Some(&clicked));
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
            let again = posting(&alert(Kind::Done, "All done.", None), "lune-41", None);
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
                came: Came::Filed(link),
            };
            let pairs = |told: &Told| -> Vec<(String, String)> {
                let args = telling(told);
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
            assert_eq!(pairs(&filed), owned(&said));
            let refused = Told {
                came: Came::Unfiled,
                ..filed
            };
            let said = [("-activate", TERMINAL), ("-sound", "Ping")];
            assert_eq!(pairs(&refused)[2..], owned(&said));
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
            came: open,
        };
        assert_eq!(told, said);

        let refused = Told::issue("lune", &Err(Unfiled::Refused("gh: no labels".to_owned())));
        let said = Told {
            title: "No issue filed in lune".to_owned(),
            body: "gh: no labels; i has your words again".to_owned(),
            came: Came::Unfiled,
        };
        assert_eq!(refused, said);

        let doubt = Unfiled::InDoubt("gh: it did not answer in time".to_owned());
        let doubted = Told::issue("lune", &Err(doubt));
        assert_eq!(doubted.title, "An issue in lune may be filed");
        assert_eq!(
            doubted.body,
            "gh: it did not answer in time; i has your words, look first"
        );
        assert_eq!(doubted.came, Came::Unfiled);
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
}

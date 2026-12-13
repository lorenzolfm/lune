use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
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

    pub fn nothing_to_read(&mut self, number: u64) {
        match &mut self.voice {
            Voice::Holder {
                listening: Listening::Bound { peers, .. },
                ..
            } => peers.nothing_to_read(number),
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

const DESKTOP_CONFIG_BYTES_MAX: usize = 1024 * 1024;

const _: () = assert!(DESKTOP_CONFIG_BYTES_MAX > 0);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DesktopConfig {
    terminal: Option<String>,
    terminal_args: Vec<String>,
    #[cfg(any(not(target_os = "macos"), test))]
    window_manager: Option<String>,
    #[cfg(any(not(target_os = "macos"), test))]
    raise_command: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ParsedDesktopConfig {
    config: DesktopConfig,
    warnings: Vec<String>,
}

fn desktop_config_path() -> Option<PathBuf> {
    let abs = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let dir = abs("XDG_CONFIG_HOME").or_else(|| abs("HOME").map(|home| home.join(".config")))?;
    Some(dir.join("lune").join("config.toml"))
}

fn read_desktop_config_file(path: &Path) -> Result<Option<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let uid = rustix::process::getuid().as_raw();
    let owner = meta.uid();
    if owner != uid && owner != 0 {
        return Err(format!(
            "{} is owned by another user (uid {owner})",
            path.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", path.display()));
    }
    let limit = u64::try_from(DESKTOP_CONFIG_BYTES_MAX).expect("config byte limit fits u64");
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > DESKTOP_CONFIG_BYTES_MAX {
        return Err(format!(
            "{} exceeds {DESKTOP_CONFIG_BYTES_MAX} bytes",
            path.display()
        ));
    }
    assert!(bytes.len() <= DESKTOP_CONFIG_BYTES_MAX);
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{} is not valid UTF-8", path.display()))
}

fn parse_non_empty_string(value: &toml::Value, setting: &str) -> Result<String, String> {
    let Some(raw) = value.as_str() else {
        return Err(format!("{setting} must be a string"));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{setting} must not be empty"));
    }
    Ok(trimmed.to_owned())
}

fn parse_string_list(value: &toml::Value, setting: &str) -> Result<Vec<String>, String> {
    let Some(items) = value.as_array() else {
        return Err(format!("{setting} must be an array of strings"));
    };
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let Some(entry) = item.as_str() else {
            return Err(format!("{setting} must be an array of strings"));
        };
        parsed.push(entry.to_owned());
    }
    Ok(parsed)
}

fn parse_raise_command(value: &toml::Value) -> Result<Vec<String>, String> {
    if let Some(raw) = value.as_str() {
        let parts: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
        if parts.is_empty() {
            return Err("desktop.raise_command must not be empty".to_owned());
        }
        return Ok(parts);
    }
    if let Some(items) = value.as_array() {
        if items.is_empty() {
            return Err("desktop.raise_command must not be empty".to_owned());
        }
        let mut parts = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let Some(entry) = item.as_str() else {
                return Err(
                    "desktop.raise_command must be a string or an array of strings".to_owned(),
                );
            };
            if index == 0 && entry.trim().is_empty() {
                return Err("desktop.raise_command program must not be empty".to_owned());
            }
            parts.push(entry.to_owned());
        }
        return Ok(parts);
    }
    Err("desktop.raise_command must be a string or an array of strings".to_owned())
}

fn parse_desktop_config_toml(text: &str) -> ParsedDesktopConfig {
    let root = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            return ParsedDesktopConfig {
                config: DesktopConfig::default(),
                warnings: vec![format!("config.toml did not parse: {error}")],
            };
        }
    };
    let Some(desktop_val) = root.get("desktop") else {
        return ParsedDesktopConfig::default();
    };
    let Some(desktop) = desktop_val.as_table() else {
        return ParsedDesktopConfig {
            config: DesktopConfig::default(),
            warnings: vec!["[desktop] must be a table".to_owned()],
        };
    };

    let mut config = DesktopConfig::default();
    let mut warnings = Vec::new();

    for (key, value) in desktop {
        match key.as_str() {
            "terminal" => match parse_non_empty_string(value, "desktop.terminal") {
                Ok(terminal) => config.terminal = Some(terminal),
                Err(warning) => warnings.push(warning),
            },
            "terminal_args" => match parse_string_list(value, "desktop.terminal_args") {
                Ok(args) => config.terminal_args = args,
                Err(warning) => warnings.push(warning),
            },
            "window_manager" => match parse_non_empty_string(value, "desktop.window_manager") {
                Ok(wm) => {
                    #[cfg(any(not(target_os = "macos"), test))]
                    {
                        config.window_manager = Some(wm);
                    }
                    #[cfg(all(target_os = "macos", not(test)))]
                    {
                        let _ = wm;
                    }
                }
                Err(warning) => warnings.push(warning),
            },
            "raise_command" => match parse_raise_command(value) {
                Ok(command) => {
                    #[cfg(any(not(target_os = "macos"), test))]
                    {
                        config.raise_command = Some(command);
                    }
                    #[cfg(all(target_os = "macos", not(test)))]
                    {
                        let _ = command;
                    }
                }
                Err(warning) => warnings.push(warning),
            },
            other => {
                warnings.push(format!("unknown setting desktop.{other}"));
            }
        }
    }

    ParsedDesktopConfig { config, warnings }
}

fn load_desktop_config_from(path: Option<PathBuf>) -> DesktopConfig {
    let Some(path) = path else {
        return DesktopConfig::default();
    };
    let text = match read_desktop_config_file(&path) {
        Ok(Some(text)) => text,
        Ok(None) => return DesktopConfig::default(),
        Err(warning) => {
            luned::log::say(&format!("ignoring [desktop] config: {warning}"));
            return DesktopConfig::default();
        }
    };
    let parsed = parse_desktop_config_toml(&text);
    for warning in &parsed.warnings {
        luned::log::say(&format!("ignoring malformed [desktop] config: {warning}"));
    }
    parsed.config
}

fn load_desktop_config() -> DesktopConfig {
    load_desktop_config_from(desktop_config_path())
}

#[cfg(any(target_os = "macos", test))]
pub const TERMINAL: &str = "com.mitchellh.ghostty";

#[cfg(any(target_os = "macos", test))]
fn map_macos_terminal(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "ghostty" | "com.mitchellh.ghostty" => Some("com.mitchellh.ghostty".to_owned()),
        "iterm" | "iterm2" | "iterm.app" | "com.googlecode.iterm2" => {
            Some("com.googlecode.iterm2".to_owned())
        }
        "wezterm" | "org.wezfurlong.wezterm" | "com.github.wez.wezterm" => {
            Some("com.github.wez.wezterm".to_owned())
        }
        "alacritty" | "org.alacritty" => Some("org.alacritty".to_owned()),
        "kitty" | "net.kovidgoyal.kitty" => Some("net.kovidgoyal.kitty".to_owned()),
        "terminal" | "apple_terminal" | "terminal.app" | "com.apple.terminal" => {
            Some("com.apple.Terminal".to_owned())
        }
        other
            if other.contains('.')
                && !other.contains('/')
                && !other.chars().any(char::is_whitespace) =>
        {
            Some(trimmed.to_owned())
        }
        _ => None,
    }
}

#[cfg(any(target_os = "macos", test))]
fn resolve_macos_bundle_id(
    configured: Option<&str>,
    lune_terminal: Option<&str>,
    term_program: Option<&str>,
) -> String {
    for candidate in [configured, lune_terminal, term_program]
        .into_iter()
        .flatten()
    {
        if let Some(bundle_id) = map_macos_terminal(candidate) {
            return bundle_id;
        }
    }
    TERMINAL.to_owned()
}

#[cfg(target_os = "macos")]
#[must_use]
pub fn macos_terminal_bundle_id() -> String {
    let config = load_desktop_config();
    let lune_terminal = std::env::var("LUNE_TERMINAL").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    resolve_macos_bundle_id(
        config.terminal.as_deref(),
        lune_terminal.as_deref(),
        term_program.as_deref(),
    )
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_open_args(
    bundle_id: &str,
    terminal_args: &[String],
    lune: &Path,
    shell: &OsStr,
    folder: Option<&Path>,
) -> Vec<OsString> {
    let quoted = format!("exec '{}'", lune.to_string_lossy().replace('\'', r"'\''"));
    match bundle_id {
        "com.googlecode.iterm2" | "com.apple.Terminal" => {
            let mut args = Vec::new();
            if terminal_args.is_empty() {
                args.push(OsString::from("-b"));
                args.push(OsString::from(bundle_id));
                if let Some(folder) = folder {
                    args.push(folder.as_os_str().to_owned());
                }
            } else {
                args.push(OsString::from("-n"));
                args.push(OsString::from("-b"));
                args.push(OsString::from(bundle_id));
                args.push(OsString::from("--args"));
                args.extend(terminal_args.iter().map(OsString::from));
            }
            args
        }
        "org.alacritty" => {
            let mut args = vec![
                OsString::from("-n"),
                OsString::from("-b"),
                OsString::from(bundle_id),
                OsString::from("--args"),
            ];
            args.extend(terminal_args.iter().map(OsString::from));
            if let Some(folder) = folder {
                args.push(OsString::from("--working-directory"));
                args.push(folder.as_os_str().to_owned());
            }
            args.extend([
                OsString::from("-e"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
            args
        }
        "net.kovidgoyal.kitty" => {
            let mut args = vec![
                OsString::from("-n"),
                OsString::from("-b"),
                OsString::from(bundle_id),
                OsString::from("--args"),
            ];
            args.extend(terminal_args.iter().map(OsString::from));
            if let Some(folder) = folder {
                args.push(OsString::from("--directory"));
                args.push(folder.as_os_str().to_owned());
            }
            args.extend([
                OsString::from("--"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
            args
        }
        "com.github.wez.wezterm" => {
            let mut args = vec![
                OsString::from("-n"),
                OsString::from("-b"),
                OsString::from(bundle_id),
                OsString::from("--args"),
            ];
            args.extend(terminal_args.iter().map(OsString::from));
            args.push(OsString::from("start"));
            if let Some(folder) = folder {
                args.push(OsString::from("--cwd"));
                args.push(folder.as_os_str().to_owned());
            }
            args.extend([
                OsString::from("--"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
            args
        }
        _ => {
            let mut args = vec![
                OsString::from("-n"),
                OsString::from("-b"),
                OsString::from(bundle_id),
                OsString::from("--args"),
            ];
            args.extend(terminal_args.iter().map(OsString::from));
            if let Some(folder) = folder {
                args.push(OsString::from(format!(
                    "--working-directory={}",
                    folder.display()
                )));
            }
            args.extend([
                OsString::from("-e"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
            args
        }
    }
}

#[cfg(target_os = "macos")]
#[must_use]
pub fn macos_open_args(lune: &Path, shell: &OsStr, folder: Option<&Path>) -> Vec<OsString> {
    let config = load_desktop_config();
    let lune_terminal = std::env::var("LUNE_TERMINAL").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let bundle_id = resolve_macos_bundle_id(
        config.terminal.as_deref(),
        lune_terminal.as_deref(),
        term_program.as_deref(),
    );
    build_macos_open_args(&bundle_id, &config.terminal_args, lune, shell, folder)
}

#[cfg(not(target_os = "macos"))]
pub const HYPRLAND_SIGNATURE: &str = "HYPRLAND_INSTANCE_SIGNATURE";

#[cfg(not(target_os = "macos"))]
pub const WAYLAND_DISPLAY: &str = "WAYLAND_DISPLAY";

#[cfg(not(target_os = "macos"))]
pub const SWAY_SOCKET: &str = "SWAYSOCK";

#[cfg(not(target_os = "macos"))]
pub const X11_DISPLAY: &str = "DISPLAY";

#[cfg(not(target_os = "macos"))]
const LINUX_TERMINAL_CANDIDATES: &[&str] = &[
    "ghostty",
    "kitty",
    "alacritty",
    "wezterm",
    "foot",
    "x-terminal-emulator",
];

#[cfg(not(target_os = "macos"))]
const DEFAULT_LINUX_TERMINAL: &str = "ghostty";

#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn sway_socket() -> Option<OsString> {
    std::env::var_os(SWAY_SOCKET).filter(|value| !value.is_empty())
}

#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn x11_display() -> Option<OsString> {
    std::env::var_os(X11_DISPLAY).filter(|value| !value.is_empty())
}

#[cfg(not(target_os = "macos"))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.mode() & 0o111 != 0))
}

#[cfg(not(target_os = "macos"))]
fn find_on_path_in(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    if program.contains('/') {
        let candidate = PathBuf::from(program);
        return is_executable_file(&candidate).then_some(candidate);
    }
    let path_env = path_env?;
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn find_on_path(program: &str) -> Option<PathBuf> {
    find_on_path_in(program, std::env::var_os("PATH").as_deref())
}

#[cfg(not(target_os = "macos"))]
fn resolve_linux_terminal_name(
    configured: Option<&str>,
    lune_terminal: Option<&str>,
    env_terminal: Option<&str>,
    path_env: Option<&OsStr>,
) -> String {
    for candidate in [configured, lune_terminal, env_terminal]
        .into_iter()
        .flatten()
    {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    for candidate in LINUX_TERMINAL_CANDIDATES {
        if find_on_path_in(candidate, path_env).is_some() {
            return (*candidate).to_owned();
        }
    }
    DEFAULT_LINUX_TERMINAL.to_owned()
}

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxTerminalLaunch {
    pub program: String,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
}

#[cfg(not(target_os = "macos"))]
fn build_linux_terminal_launch(
    program: String,
    terminal_args: &[String],
    lune: &Path,
    shell: &OsStr,
    folder: Option<&Path>,
) -> LinuxTerminalLaunch {
    let quoted = format!("exec '{}'", lune.to_string_lossy().replace('\'', r"'\''"));
    let basename = Path::new(&program)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(&program)
        .to_ascii_lowercase();
    let mut args: Vec<OsString> = terminal_args.iter().map(OsString::from).collect();
    match basename.as_str() {
        "ghostty" => {
            if let Some(folder) = folder {
                args.push(OsString::from(format!(
                    "--working-directory={}",
                    folder.display()
                )));
            }
            args.extend([
                OsString::from("-e"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
        }
        "kitty" => {
            if let Some(folder) = folder {
                args.push(OsString::from("--directory"));
                args.push(folder.as_os_str().to_owned());
            }
            args.extend([
                OsString::from("--"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
        }
        "alacritty" => {
            if let Some(folder) = folder {
                args.push(OsString::from("--working-directory"));
                args.push(folder.as_os_str().to_owned());
            }
            args.extend([
                OsString::from("-e"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
        }
        "wezterm" => {
            args.push(OsString::from("start"));
            if let Some(folder) = folder {
                args.push(OsString::from("--cwd"));
                args.push(folder.as_os_str().to_owned());
            }
            args.extend([
                OsString::from("--"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
        }
        "foot" => {
            if let Some(folder) = folder {
                args.push(OsString::from(format!(
                    "--working-directory={}",
                    folder.display()
                )));
            }
            args.extend([
                OsString::from("--"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
        }
        _ => {
            args.extend([
                OsString::from("-e"),
                shell.to_owned(),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from(quoted),
            ]);
        }
    }
    LinuxTerminalLaunch {
        program,
        args,
        cwd: folder.map(Path::to_path_buf),
    }
}

#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn linux_terminal_launch(
    lune: &Path,
    shell: &OsStr,
    folder: Option<&Path>,
) -> LinuxTerminalLaunch {
    let config = load_desktop_config();
    let lune_terminal = std::env::var("LUNE_TERMINAL").ok();
    let env_terminal = std::env::var("TERMINAL").ok();
    let path_env = std::env::var_os("PATH");
    let program = resolve_linux_terminal_name(
        config.terminal.as_deref(),
        lune_terminal.as_deref(),
        env_terminal.as_deref(),
        path_env.as_deref(),
    );
    build_linux_terminal_launch(program, &config.terminal_args, lune, shell, folder)
}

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

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum X11Tool {
    Wmctrl,
    Xdotool,
}

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum RaiseBackend {
    Custom(Vec<String>),
    Hyprland,
    Sway,
    I3,
    X11(X11Tool),
    None,
}

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default)]
struct RaiseSignals<'a> {
    hypr_socket_live: bool,
    xdg_current_desktop: Option<&'a str>,
    swaysock: Option<&'a str>,
    i3sock: Option<&'a str>,
    display: Option<&'a str>,
    has_wmctrl: bool,
    has_xdotool: bool,
}

#[cfg(not(target_os = "macos"))]
fn desktop_list_contains(xdg_current_desktop: Option<&str>, target: &str) -> bool {
    xdg_current_desktop.is_some_and(|list| {
        list.split(':')
            .any(|entry| entry.trim().eq_ignore_ascii_case(target))
    })
}

#[cfg(not(target_os = "macos"))]
fn select_raise_backend(config: &DesktopConfig, signals: &RaiseSignals<'_>) -> RaiseBackend {
    if let Some(command) = &config.raise_command {
        return RaiseBackend::Custom(command.clone());
    }
    if let Some(wm) = &config.window_manager {
        match wm.to_ascii_lowercase().as_str() {
            "hyprland" => return RaiseBackend::Hyprland,
            "sway" => return RaiseBackend::Sway,
            "i3" => return RaiseBackend::I3,
            "wmctrl" => return RaiseBackend::X11(X11Tool::Wmctrl),
            "xdotool" => return RaiseBackend::X11(X11Tool::Xdotool),
            "x11" | "xorg" => {
                if signals.has_wmctrl {
                    return RaiseBackend::X11(X11Tool::Wmctrl);
                }
                if signals.has_xdotool {
                    return RaiseBackend::X11(X11Tool::Xdotool);
                }
                return RaiseBackend::None;
            }
            "none" | "off" => return RaiseBackend::None,
            other => {
                luned::log::say(&format!("unknown desktop.window_manager: {other}"));
            }
        }
    }
    if signals.hypr_socket_live || desktop_list_contains(signals.xdg_current_desktop, "hyprland") {
        return RaiseBackend::Hyprland;
    }
    if signals.swaysock.is_some_and(|value| !value.is_empty())
        || desktop_list_contains(signals.xdg_current_desktop, "sway")
    {
        return RaiseBackend::Sway;
    }
    if signals.i3sock.is_some_and(|value| !value.is_empty())
        || desktop_list_contains(signals.xdg_current_desktop, "i3")
    {
        return RaiseBackend::I3;
    }
    if signals.display.is_some_and(|value| !value.is_empty()) {
        if signals.has_wmctrl {
            return RaiseBackend::X11(X11Tool::Wmctrl);
        }
        if signals.has_xdotool {
            return RaiseBackend::X11(X11Tool::Xdotool);
        }
    }
    RaiseBackend::None
}

#[cfg(not(target_os = "macos"))]
fn sanitize_window_title(title: &str) -> String {
    title.chars().filter(|ch| !ch.is_control()).collect()
}

#[cfg(not(target_os = "macos"))]
fn escape_regex_literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(not(target_os = "macos"))]
fn sway_focus_criteria(title: &str) -> String {
    let clean = sanitize_window_title(title);
    let mut escaped = String::with_capacity(clean.len());
    for ch in clean.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\\\"),
            '"' => escaped.push_str(r#"\""#),
            '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            other => escaped.push(other),
        }
    }
    format!(r#"[title="^{escaped}$"] focus"#)
}

#[cfg(not(target_os = "macos"))]
fn xdotool_name_pattern(title: &str) -> String {
    format!("^{}$", escape_regex_literal(&sanitize_window_title(title)))
}

#[cfg(not(target_os = "macos"))]
fn wmctrl_title_arg(title: &str) -> String {
    sanitize_window_title(title)
}

#[cfg(not(target_os = "macos"))]
fn custom_raise_args(template: &[String], title: &str) -> Option<(String, Vec<String>)> {
    let (program, rest) = template.split_first()?;
    let mut replaced = false;
    let mut args = Vec::with_capacity(rest.len() + 1);
    for arg in rest {
        if arg.contains("{title}") {
            replaced = true;
            args.push(arg.replace("{title}", title));
        } else {
            args.push(arg.clone());
        }
    }
    if !replaced {
        args.push(title.to_owned());
    }
    Some((program.clone(), args))
}

#[cfg(not(target_os = "macos"))]
fn raise_hyprland(title: &str, signature: Option<OsString>) {
    let Some(signature) = signature else {
        luned::log::say("lune did not raise its window: no live Hyprland socket found");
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
    let at = match hypr_window_target(&clients.stdout, title) {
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
}

#[cfg(not(target_os = "macos"))]
fn raise_sway_or_i3(program: &str, env_key: &str, socket: Option<OsString>, title: &str) {
    let criteria = sway_focus_criteria(title);
    let mut command = std::process::Command::new(program);
    if let Some(socket) = socket {
        command.env(env_key, socket);
    }
    match command
        .arg(criteria)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            luned::log::say(&format!("{program} focus exited with {status}"));
        }
        Err(error) => {
            luned::log::say(&format!("{program} focus failed: {error}"));
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_x11(tool: X11Tool, display: Option<OsString>, title: &str) {
    let (program, args) = match tool {
        X11Tool::Wmctrl => (
            "wmctrl",
            vec!["-F".to_owned(), "-a".to_owned(), wmctrl_title_arg(title)],
        ),
        X11Tool::Xdotool => (
            "xdotool",
            vec![
                "search".to_owned(),
                "--name".to_owned(),
                xdotool_name_pattern(title),
                "windowactivate".to_owned(),
            ],
        ),
    };
    let mut command = std::process::Command::new(program);
    if let Some(display) = display {
        command.env(X11_DISPLAY, display);
    }
    match command
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            luned::log::say(&format!("{program} exited with {status}"));
        }
        Err(error) => {
            luned::log::say(&format!("{program} failed: {error}"));
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_custom(template: &[String], title: &str) {
    let Some((program, args)) = custom_raise_args(template, title) else {
        return;
    };
    match std::process::Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            luned::log::say(&format!("{program} exited with {status}"));
        }
        Err(error) => {
            luned::log::say(&format!("{program} failed: {error}"));
        }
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
            let config = load_desktop_config();
            let signature = hypr_signature();
            let xdg_current_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
            let swaysock = std::env::var("SWAYSOCK").ok();
            let i3sock = std::env::var("I3SOCK").ok();
            let display = std::env::var(X11_DISPLAY).ok();
            let signals = RaiseSignals {
                hypr_socket_live: signature.is_some(),
                xdg_current_desktop: xdg_current_desktop.as_deref(),
                swaysock: swaysock.as_deref(),
                i3sock: i3sock.as_deref(),
                display: display.as_deref(),
                has_wmctrl: find_on_path("wmctrl").is_some(),
                has_xdotool: find_on_path("xdotool").is_some(),
            };
            match select_raise_backend(&config, &signals) {
                RaiseBackend::Custom(template) => raise_custom(&template, &title),
                RaiseBackend::Hyprland => raise_hyprland(&title, signature),
                RaiseBackend::Sway => {
                    raise_sway_or_i3("swaymsg", SWAY_SOCKET, sway_socket(), &title);
                }
                RaiseBackend::I3 => {
                    let program = if find_on_path("i3-msg").is_some() {
                        "i3-msg"
                    } else {
                        "swaymsg"
                    };
                    raise_sway_or_i3(
                        program,
                        "I3SOCK",
                        std::env::var_os("I3SOCK").filter(|value| !value.is_empty()),
                        &title,
                    );
                }
                RaiseBackend::X11(tool) => raise_x11(tool, x11_display(), &title),
                RaiseBackend::None => {
                    luned::log::say("no supported compositor tool found to raise lune window");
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

    #[cfg(target_os = "macos")]
    use super::macos_terminal_bundle_id;

    pub fn posting(
        alert: &Alert,
        group: &str,
        clicked: Option<&str>,
        bundle_id: &str,
    ) -> Vec<String> {
        let mut args = vec![
            ("-group", group.to_owned()),
            ("-title", guarded(&alert.title)),
            ("-message", guarded(&alert.body)),
            ("-activate", bundle_id.to_owned()),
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

    pub fn telling(told: &Told, bundle_id: &str) -> Vec<String> {
        let mut args = vec![
            ("-title", guarded(&told.title)),
            ("-message", guarded(&told.body)),
        ];
        args.push(match &told.came {
            Came::Filed(link) => ("-open", link.url()),
            Came::Unfiled => ("-activate", bundle_id.to_owned()),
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
                    let bundle_id = macos_terminal_bundle_id();
                    if let Err(why) = run(&posting(&alert, &group, clicked.as_deref(), &bundle_id))
                    {
                        say(events, &mut said, &why);
                    }
                }
                Order::Tell(told) => {
                    let bundle_id = macos_terminal_bundle_id();
                    if let Err(why) = run(&telling(&told, &bundle_id)) {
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
            let args = posting(&rm, "lune-41", Some(&clicked), super::super::TERMINAL);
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
                ("Ping", super::super::TERMINAL)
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
            let again = posting(
                &alert(Kind::Done, "All done.", None),
                "lune-41",
                None,
                super::super::TERMINAL,
            );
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
                let args = telling(told, super::super::TERMINAL);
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
            let said = [("-activate", super::super::TERMINAL), ("-sound", "Ping")];
            assert_eq!(pairs(&refused)[2..], owned(&said));
        }

        #[test]
        fn notifications_activate_the_resolved_macos_bundle_id() {
            let rm = alert(Kind::Permission, "allow?", None);
            let args = posting(&rm, "lune-41", None, "com.googlecode.iterm2");
            let at = args
                .iter()
                .position(|arg| arg == "-activate")
                .expect("-activate flag");
            assert_eq!(args[at + 1], "com.googlecode.iterm2");

            let told = Told {
                title: "No issue filed".to_owned(),
                body: "failed".to_owned(),
                came: Came::Unfiled,
            };
            let args = telling(&told, "com.github.wez.wezterm");
            let at = args
                .iter()
                .position(|arg| arg == "-activate")
                .expect("-activate flag");
            assert_eq!(args[at + 1], "com.github.wez.wezterm");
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

    #[test]
    fn desktop_config_parses_valid_fields_and_warns_on_malformed_entries() {
        let empty = parse_desktop_config_toml("");
        assert_eq!(empty.config, DesktopConfig::default());
        assert_eq!(empty.warnings, Vec::<String>::new());

        let parsed = parse_desktop_config_toml(
            "[desktop]\nterminal = \"kitty\"\nterminal_args = [\"--single-instance\", \"--title=lune\"]\nwindow_manager = \"sway\"\nraise_command = [\"wmctrl\", \"-F\", \"-a\", \"{title}\"]\n",
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        assert_eq!(parsed.config.terminal.as_deref(), Some("kitty"));
        assert_eq!(
            parsed.config.terminal_args,
            vec!["--single-instance".to_owned(), "--title=lune".to_owned()]
        );
        assert_eq!(parsed.config.window_manager.as_deref(), Some("sway"));
        assert_eq!(
            parsed.config.raise_command,
            Some(vec![
                "wmctrl".to_owned(),
                "-F".to_owned(),
                "-a".to_owned(),
                "{title}".to_owned(),
            ])
        );

        let string_cmd =
            parse_desktop_config_toml("[desktop]\nraise_command = \"xdotool search {title}\"\n");
        assert_eq!(string_cmd.warnings, Vec::<String>::new());
        assert_eq!(
            string_cmd.config.raise_command,
            Some(vec![
                "xdotool".to_owned(),
                "search".to_owned(),
                "{title}".to_owned(),
            ])
        );

        let partial = parse_desktop_config_toml(
            "[desktop]\nterminal = \"wezterm\"\nterminal_args = \"bad\"\nwindow_manager = 42\nraise_command = []\nextra = true\n",
        );
        assert_eq!(partial.config.terminal.as_deref(), Some("wezterm"));
        assert_eq!(partial.config.terminal_args, Vec::<String>::new());
        assert_eq!(partial.config.window_manager, None);
        assert_eq!(partial.config.raise_command, None);
        assert_eq!(partial.warnings.len(), 4);

        let non_table = parse_desktop_config_toml("desktop = \"ghostty\"\n");
        assert_eq!(non_table.config, DesktopConfig::default());
        assert_eq!(non_table.warnings, vec!["[desktop] must be a table"]);

        let bad_toml = parse_desktop_config_toml("[desktop\nterminal = \"kitty\"");
        assert_eq!(bad_toml.config, DesktopConfig::default());
        assert_eq!(bad_toml.warnings.len(), 1);
    }

    #[test]
    fn desktop_config_file_loader_ignores_group_writable_and_missing_files() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.toml");
        assert_eq!(
            load_desktop_config_from(Some(missing)),
            DesktopConfig::default()
        );

        let file = dir.path().join("config.toml");
        fs::write(&file, "[desktop]\nterminal = \"alacritty\"\n").expect("write config");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).expect("chmod 664");
        assert_eq!(
            load_desktop_config_from(Some(file.clone())),
            DesktopConfig::default()
        );

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("chmod 600");
        let loaded = load_desktop_config_from(Some(file));
        assert_eq!(loaded.terminal.as_deref(), Some("alacritty"));
    }

    #[test]
    fn macos_bundle_id_resolves_priority_and_known_terminals() {
        assert_eq!(resolve_macos_bundle_id(None, None, None), TERMINAL);
        assert_eq!(
            resolve_macos_bundle_id(None, None, Some("iTerm.app")),
            "com.googlecode.iterm2"
        );
        assert_eq!(
            resolve_macos_bundle_id(None, None, Some("WezTerm")),
            "com.github.wez.wezterm"
        );
        assert_eq!(
            resolve_macos_bundle_id(None, None, Some("Alacritty")),
            "org.alacritty"
        );
        assert_eq!(
            resolve_macos_bundle_id(None, None, Some("kitty")),
            "net.kovidgoyal.kitty"
        );
        assert_eq!(
            resolve_macos_bundle_id(None, None, Some("Apple_Terminal")),
            "com.apple.Terminal"
        );
        assert_eq!(
            resolve_macos_bundle_id(Some("kitty"), Some("wezterm"), Some("iTerm.app")),
            "net.kovidgoyal.kitty"
        );
        assert_eq!(
            resolve_macos_bundle_id(None, Some("alacritty"), Some("iTerm.app")),
            "org.alacritty"
        );
        assert_eq!(
            resolve_macos_bundle_id(Some("com.example.CustomTerm"), None, None),
            "com.example.CustomTerm"
        );
        assert_eq!(
            resolve_macos_bundle_id(Some("unknown"), None, Some("WezTerm")),
            "com.github.wez.wezterm"
        );
    }

    #[test]
    fn macos_open_args_adapt_to_each_terminal() {
        let lune = Path::new("/usr/local/bin/lune");
        let shell = OsStr::new("/bin/zsh");
        let folder = Path::new("/Users/me/work");

        let ghostty =
            build_macos_open_args("com.mitchellh.ghostty", &[], lune, shell, Some(folder));
        assert_eq!(
            ghostty,
            vec![
                OsString::from("-n"),
                OsString::from("-b"),
                OsString::from("com.mitchellh.ghostty"),
                OsString::from("--args"),
                OsString::from("--working-directory=/Users/me/work"),
                OsString::from("-e"),
                OsString::from("/bin/zsh"),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from("exec '/usr/local/bin/lune'"),
            ]
        );

        let wezterm = build_macos_open_args(
            "com.github.wez.wezterm",
            &["--always-new-process".to_owned()],
            lune,
            shell,
            Some(folder),
        );
        assert_eq!(
            wezterm,
            vec![
                OsString::from("-n"),
                OsString::from("-b"),
                OsString::from("com.github.wez.wezterm"),
                OsString::from("--args"),
                OsString::from("--always-new-process"),
                OsString::from("start"),
                OsString::from("--cwd"),
                OsString::from("/Users/me/work"),
                OsString::from("--"),
                OsString::from("/bin/zsh"),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from("exec '/usr/local/bin/lune'"),
            ]
        );

        let kitty = build_macos_open_args("net.kovidgoyal.kitty", &[], lune, shell, Some(folder));
        assert_eq!(
            kitty[4..7],
            [
                OsString::from("--directory"),
                OsString::from("/Users/me/work"),
                OsString::from("--"),
            ]
        );

        let alacritty = build_macos_open_args("org.alacritty", &[], lune, shell, Some(folder));
        assert_eq!(
            alacritty[4..7],
            [
                OsString::from("--working-directory"),
                OsString::from("/Users/me/work"),
                OsString::from("-e"),
            ]
        );

        let iterm = build_macos_open_args("com.googlecode.iterm2", &[], lune, shell, Some(folder));
        assert_eq!(
            iterm,
            vec![
                OsString::from("-b"),
                OsString::from("com.googlecode.iterm2"),
                OsString::from("/Users/me/work"),
            ]
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_terminal_resolution_follows_config_env_and_path_priority() {
        use std::os::unix::fs::PermissionsExt as _;

        let bin = tempfile::tempdir().expect("tempdir");
        let kitty = bin.path().join("kitty");
        fs::write(&kitty, "#!/bin/sh\n").expect("write kitty");
        fs::set_permissions(&kitty, fs::Permissions::from_mode(0o755)).expect("chmod kitty");
        let path_env = bin.path().as_os_str();

        assert_eq!(
            resolve_linux_terminal_name(
                Some("wezterm"),
                Some("alacritty"),
                Some("foot"),
                Some(path_env)
            ),
            "wezterm"
        );
        assert_eq!(
            resolve_linux_terminal_name(None, Some("alacritty"), Some("foot"), Some(path_env)),
            "alacritty"
        );
        assert_eq!(
            resolve_linux_terminal_name(None, None, Some("foot"), Some(path_env)),
            "foot"
        );
        assert_eq!(
            resolve_linux_terminal_name(None, None, None, Some(path_env)),
            "kitty"
        );
        assert_eq!(
            resolve_linux_terminal_name(None, None, None, Some(OsStr::new(""))),
            DEFAULT_LINUX_TERMINAL
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_terminal_launch_builds_flags_for_known_terminals() {
        let lune = Path::new("/usr/bin/lune");
        let shell = OsStr::new("/bin/bash");
        let folder = Path::new("/home/me/repo");

        let ghostty =
            build_linux_terminal_launch("ghostty".to_owned(), &[], lune, shell, Some(folder));
        assert_eq!(ghostty.program, "ghostty");
        assert_eq!(
            ghostty.args,
            vec![
                OsString::from("--working-directory=/home/me/repo"),
                OsString::from("-e"),
                OsString::from("/bin/bash"),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from("exec '/usr/bin/lune'"),
            ]
        );

        let kitty = build_linux_terminal_launch(
            "kitty".to_owned(),
            &["--single-instance".to_owned()],
            lune,
            shell,
            Some(folder),
        );
        assert_eq!(
            kitty.args,
            vec![
                OsString::from("--single-instance"),
                OsString::from("--directory"),
                OsString::from("/home/me/repo"),
                OsString::from("--"),
                OsString::from("/bin/bash"),
                OsString::from("-l"),
                OsString::from("-c"),
                OsString::from("exec '/usr/bin/lune'"),
            ]
        );

        let alacritty = build_linux_terminal_launch(
            "/usr/bin/alacritty".to_owned(),
            &[],
            lune,
            shell,
            Some(folder),
        );
        assert_eq!(
            alacritty.args[0..3],
            [
                OsString::from("--working-directory"),
                OsString::from("/home/me/repo"),
                OsString::from("-e"),
            ]
        );

        let wezterm =
            build_linux_terminal_launch("wezterm".to_owned(), &[], lune, shell, Some(folder));
        assert_eq!(
            wezterm.args[0..4],
            [
                OsString::from("start"),
                OsString::from("--cwd"),
                OsString::from("/home/me/repo"),
                OsString::from("--"),
            ]
        );

        let foot = build_linux_terminal_launch("foot".to_owned(), &[], lune, shell, Some(folder));
        assert_eq!(
            foot.args[0..2],
            [
                OsString::from("--working-directory=/home/me/repo"),
                OsString::from("--"),
            ]
        );

        let generic = build_linux_terminal_launch(
            "x-terminal-emulator".to_owned(),
            &[],
            lune,
            shell,
            Some(folder),
        );
        assert_eq!(generic.cwd, Some(folder.to_path_buf()));
        assert_eq!(generic.args[0], OsString::from("-e"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn raise_backend_selection_handles_config_and_compositor_signals() {
        let empty = DesktopConfig::default();

        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    hypr_socket_live: true,
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::Hyprland
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    xdg_current_desktop: Some("Hyprland"),
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::Hyprland
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    swaysock: Some("/run/user/1000/sway-ipc.sock"),
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::Sway
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    xdg_current_desktop: Some("wlroots:sway"),
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::Sway
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    i3sock: Some("/run/user/1000/i3/ipc-socket"),
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::I3
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    display: Some(":0"),
                    has_wmctrl: true,
                    has_xdotool: true,
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::X11(X11Tool::Wmctrl)
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    display: Some(":0"),
                    has_xdotool: true,
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::X11(X11Tool::Xdotool)
        );
        assert_eq!(
            select_raise_backend(
                &empty,
                &RaiseSignals {
                    display: Some(":0"),
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::None
        );

        let sway_override = DesktopConfig {
            window_manager: Some("sway".to_owned()),
            ..DesktopConfig::default()
        };
        assert_eq!(
            select_raise_backend(
                &sway_override,
                &RaiseSignals {
                    hypr_socket_live: true,
                    ..RaiseSignals::default()
                }
            ),
            RaiseBackend::Sway
        );

        let custom_override = DesktopConfig {
            raise_command: Some(vec!["focus-win".to_owned(), "{title}".to_owned()]),
            window_manager: Some("hyprland".to_owned()),
            ..DesktopConfig::default()
        };
        assert_eq!(
            select_raise_backend(&custom_override, &RaiseSignals::default()),
            RaiseBackend::Custom(vec!["focus-win".to_owned(), "{title}".to_owned()])
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn window_title_escaping_neutralizes_metacharacters_and_controls() {
        assert_eq!(
            sway_focus_criteria(r#"lune — "fix" [1] (wip) a\b"#),
            r#"[title="^lune — \"fix\" \[1\] \(wip\) a\\\\b$"] focus"#
        );
        assert_eq!(
            sway_focus_criteria("line1\nline2\r\0"),
            r#"[title="^line1line2$"] focus"#
        );
        assert_eq!(
            xdotool_name_pattern("lune [a+b].*(1)$"),
            r"^lune \[a\+b\]\.\*\(1\)\$$"
        );
        assert_eq!(wmctrl_title_arg("lune\n\tmain\0"), "lunemain");
        assert_eq!(
            custom_raise_args(
                &["my-raise".to_owned(), "--title={title}".to_owned()],
                "lune — main"
            ),
            Some((
                "my-raise".to_owned(),
                vec!["--title=lune — main".to_owned()]
            ))
        );
        assert_eq!(
            custom_raise_args(&["my-raise".to_owned()], "lune — main"),
            Some(("my-raise".to_owned(), vec!["lune — main".to_owned()]))
        );
    }
}

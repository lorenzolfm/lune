use base64::Engine as _;
use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::Shutdown;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use lune_domain::projects::{ProjectId, ViewId, WorktreeId};
use lune_protocol::said::Said;
use luned::{FolderNames, folder};
use rustix::fs::{Mode, OFlags};

use crate::alerts::Key;
use crate::aloud::{AgentRead, Bound, Change, Control, NothingPlaying, NothingToRead, Percent};
use crate::host::{Event, Events, ToLoop};
use crate::machines::Machine;
use crate::notices::{Level, Standing};
use crate::voiced::Voiced;

const LOCK: &str = "alerts.lock";

pub const SOCKET: &str = "alerts.sock";

const VOICE_LOCK: &str = "voice.lock";

pub const VOICE_SOCKET: &str = "voice.sock";

const ALERTS: FolderNames =
    FolderNames::try_new(SOCKET, LOCK).expect("alerts socket and lock names are valid");

const VOICE: FolderNames =
    FolderNames::try_new(VOICE_SOCKET, VOICE_LOCK).expect("voice socket and lock names are valid");

const GROUPS: &str = "lune-";

const AGAIN: Duration = Duration::from_millis(500);

const WRITES: Duration = Duration::from_millis(200);

const LINE_BYTES: u64 = 64 * 1024;

const SELECTED_BYTES: usize = 40 * 1024;

const _: () =
    assert!("selected ".len() + SELECTED_BYTES.div_ceil(3) * 4 + "\n".len() <= LINE_BYTES as usize);
const _: () =
    assert!("brief ".len() + SELECTED_BYTES.div_ceil(3) * 4 + "\n".len() <= LINE_BYTES as usize);
const _: () = assert!(
    "agent-next ".len() + SELECTED_BYTES.div_ceil(3) * 4 + "\n".len() <= LINE_BYTES as usize
);
const _: () = assert!(
    "agent-key-next ".len() + SELECTED_BYTES.div_ceil(3) * 4 + "\n".len() <= LINE_BYTES as usize
);

#[derive(Debug)]
pub enum Held {
    Folder(File, folder::Folder),
    Refused {
        lock: Option<File>,
        refusal: folder::Refusal,
    },
}

pub enum Heard {
    Holding(Held),
    Peering(PathBuf),
    Peer(u64, Peered),
}

pub enum Peered {
    Came(UnixStream),
    Unfocuses,
    Focused,
    Unfocused,
    Looks(Vec<Key>),
    Gone,
}

pub enum VoiceHeard {
    Holding(Voiced, Held),
    Peering(Voiced, PathBuf),
    Peer(Voiced, u64, VoicePeered),
}

pub enum VoicePeered {
    Came(UnixStream),
    Dictating(bool),
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ToHolder {
    Unfocuses,
    Focused,
    Unfocused,
    Looks(Vec<Key>),
    Clicked(Key),
    Goes(Goes),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ToVoiceHolder {
    Selected(String),
    Brief(String),
    Ask(String),
    Agent {
        name: String,
        said: String,
        mode: AgentRead,
    },
    Control(Control),
    Dictating(bool),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum VoicePrefix {
    #[default]
    None,
    StopWithFeedback,
    AskNext,
    AgentNext(String, AgentRead),
}

impl VoicePrefix {
    fn parse(trimmed: &str) -> Self {
        match trimmed {
            "stop-with-feedback" => Self::StopWithFeedback,
            "ask-next" => Self::AskNext,
            _ => Self::parse_agent(trimmed).unwrap_or(Self::None),
        }
    }

    fn parse_agent(trimmed: &str) -> Option<Self> {
        let mut words = trimmed.split_whitespace();
        let mode = match words.next()? {
            "agent-next" => AgentRead::Queue,
            "agent-key-next" => AgentRead::OrToggle,
            _ => return None,
        };
        let encoded = words.next().unwrap_or_default();
        if words.next().is_some() {
            return None;
        }
        let name = SELECTION.decode(encoded).ok()?;
        let name = String::from_utf8(name).ok()?;
        Some(Self::AgentNext(name, mode))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goes {
    pub on: Machine,
    pub project: ProjectId,
    pub worktree: WorktreeId,
    pub view: Option<ViewId>,
}

impl Goes {
    fn parse<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<Goes> {
        let project = words.next()?.parse().ok()?;
        let worktree = words.next()?.parse().ok()?;
        let view = match words.next()? {
            WHOLE => None,
            view => Some(view.parse().ok()?),
        };
        let on = match words.next() {
            None => Machine::Local,
            Some(destination) => Machine::Remote(destination.parse().ok()?),
        };
        words.next().is_none().then_some(Goes {
            on,
            project,
            worktree,
            view,
        })
    }

    pub fn said(&self) -> String {
        let view = self
            .view
            .map_or_else(|| WHOLE.to_owned(), |view| view.to_string());
        let on = match &self.on {
            Machine::Local => String::new(),
            Machine::Remote(destination) => format!(" {destination}"),
        };
        format!("goes {} {} {view}{on}\n", self.project, self.worktree)
    }
}

const WHOLE: &str = "-";

#[derive(Clone, Debug, PartialEq, Eq)]
enum FromHolder {
    Clicked(Key),
    Goes(Goes),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FromVoiceHolder {
    NothingToRead,
    NothingPlaying,
    Speed(Percent),
    SpeedUnsaved(Percent),
    SpeedBound(Bound),
}

const SELECTION: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

impl ToHolder {
    fn parse(text: &str) -> Option<ToHolder> {
        let mut words = text.split_whitespace();
        let line = match words.next()? {
            "unfocuses" => ToHolder::Unfocuses,
            "focused" => ToHolder::Focused,
            "unfocused" => ToHolder::Unfocused,
            "looks" => ToHolder::Looks(words.by_ref().map(key_of).collect::<Option<_>>()?),
            "clicked" => ToHolder::Clicked(key_of(words.next()?)?),
            "goes" => return Goes::parse(words).map(ToHolder::Goes),
            _ => return None,
        };
        words.next().is_none().then_some(line)
    }

    fn said(&self) -> String {
        match self {
            ToHolder::Unfocuses => "unfocuses\n".to_owned(),
            ToHolder::Focused => "focused\n".to_owned(),
            ToHolder::Unfocused => "unfocused\n".to_owned(),
            ToHolder::Looks(keys) => {
                keys.iter()
                    .fold("looks".to_owned(), |line, key| line + " " + &group(key))
                    + "\n"
            }
            ToHolder::Clicked(key) => clicked(key),
            ToHolder::Goes(going) => going.said(),
        }
    }
}

impl FromHolder {
    fn parse(text: &str) -> Option<FromHolder> {
        let mut words = text.split_whitespace();
        let line = match words.next()? {
            "clicked" => FromHolder::Clicked(key_of(words.next()?)?),
            "goes" => return Goes::parse(words).map(FromHolder::Goes),
            _ => return None,
        };
        words.next().is_none().then_some(line)
    }

    fn said(&self) -> String {
        match self {
            FromHolder::Clicked(key) => clicked(key),
            FromHolder::Goes(going) => going.said(),
        }
    }
}

impl ToVoiceHolder {
    fn decoder() -> impl FnMut(&str) -> Option<Self> {
        let mut prefix = VoicePrefix::None;
        move |text| {
            let trimmed = text.trim();
            let pending = std::mem::replace(&mut prefix, VoicePrefix::parse(trimmed));
            Self::parse(text, pending)
        }
    }

    fn parse(text: &str, prefix: VoicePrefix) -> Option<ToVoiceHolder> {
        let mut words = text.split_whitespace();
        let line = match words.next()? {
            "selected" => {
                let selected = SELECTION.decode(words.next().unwrap_or_default()).ok()?;
                ToVoiceHolder::Selected(String::from_utf8(selected).ok()?)
            }
            "brief" => {
                let written = SELECTION.decode(words.next().unwrap_or_default()).ok()?;
                let written = String::from_utf8(written).ok()?;
                match prefix {
                    VoicePrefix::AgentNext(name, mode) => ToVoiceHolder::Agent {
                        name,
                        said: written,
                        mode,
                    },
                    VoicePrefix::AskNext => ToVoiceHolder::Ask(written),
                    VoicePrefix::None | VoicePrefix::StopWithFeedback => {
                        ToVoiceHolder::Brief(written)
                    }
                }
            }
            "toggle" => ToVoiceHolder::Control(Control::Toggle),
            "stopped" => match prefix {
                VoicePrefix::StopWithFeedback => ToVoiceHolder::Control(Control::Stop),
                VoicePrefix::None | VoicePrefix::AskNext | VoicePrefix::AgentNext(..) => {
                    ToVoiceHolder::Control(Control::Hush)
                }
            },
            "faster" => ToVoiceHolder::Control(Control::Speed(Change::Faster)),
            "slower" => ToVoiceHolder::Control(Control::Speed(Change::Slower)),
            "normal" => ToVoiceHolder::Control(Control::Speed(Change::Normal)),
            "dictating" => ToVoiceHolder::Dictating(true),
            "dictated" => ToVoiceHolder::Dictating(false),
            _ => return None,
        };
        words.next().is_none().then_some(line)
    }

    fn said(&self) -> String {
        match self {
            ToVoiceHolder::Selected(selected) => {
                format!("selected {}\n", SELECTION.encode(selected))
            }
            ToVoiceHolder::Brief(brief) => format!("brief {}\n", SELECTION.encode(brief)),
            ToVoiceHolder::Ask(answer) => {
                format!("ask-next\nbrief {}\n", SELECTION.encode(answer))
            }
            ToVoiceHolder::Agent { name, said, mode } => {
                let prefix = match mode {
                    AgentRead::Queue => "agent-next",
                    AgentRead::OrToggle => "agent-key-next",
                };
                format!(
                    "{prefix} {}\nbrief {}\n",
                    SELECTION.encode(name),
                    SELECTION.encode(said)
                )
            }
            ToVoiceHolder::Control(control) => match control {
                Control::Toggle => "toggle\n",
                Control::Hush => "stopped\n",
                Control::Stop => "stop-with-feedback\nstopped\n",
                Control::Speed(Change::Faster) => "faster\n",
                Control::Speed(Change::Slower) => "slower\n",
                Control::Speed(Change::Normal) => "normal\n",
            }
            .to_owned(),
            ToVoiceHolder::Dictating(true) => "dictating\n".to_owned(),
            ToVoiceHolder::Dictating(false) => "dictated\n".to_owned(),
        }
    }
}

impl FromVoiceHolder {
    fn parse(text: &str) -> Option<FromVoiceHolder> {
        let mut words = text.split_whitespace();
        let line = match words.next()? {
            "nothing-to-read" => FromVoiceHolder::NothingToRead,
            "nothing-playing" => FromVoiceHolder::NothingPlaying,
            "speed" => FromVoiceHolder::Speed(Percent::parse(words.next()?)?),
            "speed-unsaved" => FromVoiceHolder::SpeedUnsaved(Percent::parse(words.next()?)?),
            "speed-bound" => FromVoiceHolder::SpeedBound(Bound::parse(words.next()?)?),
            _ => return None,
        };
        words.next().is_none().then_some(line)
    }

    fn said(self) -> String {
        match self {
            FromVoiceHolder::NothingToRead => "nothing-to-read\n".to_owned(),
            FromVoiceHolder::NothingPlaying => "nothing-playing\n".to_owned(),
            FromVoiceHolder::Speed(percent) => format!("speed {}\n", percent.value()),
            FromVoiceHolder::SpeedUnsaved(percent) => {
                format!("speed-unsaved {}\n", percent.value())
            }
            FromVoiceHolder::SpeedBound(bound) => {
                format!("speed-bound {}\n", bound.percent().value())
            }
        }
    }
}

fn clicked(key: &Key) -> String {
    format!("clicked {}\n", group(key))
}

pub fn group(key: &Key) -> String {
    match &key.on {
        Machine::Local => format!("{GROUPS}{}", key.pid),
        Machine::Remote(destination) => format!("{GROUPS}{}-{destination}", key.pid),
    }
}

fn key_of(group: &str) -> Option<Key> {
    let named = group.strip_prefix(GROUPS)?;
    let (pid, on) = match named.split_once('-') {
        Some((pid, destination)) => (pid, Machine::Remote(destination.parse().ok()?)),
        None => (named, Machine::Local),
    };
    Some(Key {
        on,
        pid: pid.parse().ok()?,
    })
}

pub fn wait(events: ToLoop, luned: PathBuf) {
    thread::spawn(move || {
        if let Err(why) = take(&luned, &events) {
            let why = Said::new(format!("no notifications: {why}"))
                .expect("a notification wait error says why");
            let _ = events.send(Event::Notice(Level::Warn, why));
        }
    });
}

pub fn wait_voice(voiced: Voiced, events: ToLoop, luned: PathBuf) {
    thread::spawn(move || {
        if let Err(why) = take_voice(voiced, &luned, &events) {
            let why = Said::new(format!("nothing read aloud: {why}"))
                .expect("a voice wait error says why");
            let _ = events.send(Event::Notice(Level::Warn, why));
        }
    });
}

const LOCK_ATTEMPTS_MAX: usize = 16;

fn open_lock(path: &Path) -> io::Result<File> {
    let flags = OFlags::CREATE | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::RUSR | Mode::WUSR;
    rustix::fs::open(path, flags, mode)
        .map(File::from)
        .map_err(io::Error::from)
}

fn same_file(path: &Path, held: &File) -> bool {
    let Ok(live) = fs::symlink_metadata(path) else {
        return false;
    };
    let Ok(held) = held.metadata() else {
        return false;
    };
    live.dev() == held.dev() && live.ino() == held.ino()
}

fn take_lock<P, H>(
    path: &Path,
    names: FolderNames,
    events: &ToLoop,
    peering: P,
    holding: H,
) -> Result<(), String>
where
    P: FnOnce(PathBuf) -> Event,
    H: FnOnce(Held) -> Event,
{
    let mut peering = Some(peering);
    let fail = |peering: Option<P>, holding: H, refusal: folder::Refusal| {
        if peering.is_some() {
            return Err(refusal.to_string());
        }
        let _ = events.send(holding(Held::Refused {
            lock: None,
            refusal,
        }));
        Ok(())
    };
    for _ in 0..LOCK_ATTEMPTS_MAX {
        let folder = match folder::make(path) {
            Ok(folder) => folder,
            Err(refusal) => return fail(peering, holding, refusal),
        };
        let at = folder.path().join(names.lock());
        let lock = match open_lock(&at) {
            Ok(lock) => lock,
            Err(error) => return fail(peering, holding, folder::Refusal::Io(at, error)),
        };
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                if let Some(peering) = peering.take()
                    && events
                        .send(peering(folder.path().join(names.socket())))
                        .is_err()
                {
                    return Ok(());
                }
                if let Err(error) = lock.lock() {
                    return fail(peering, holding, folder::Refusal::Io(at, error));
                }
            }
            Err(TryLockError::Error(error)) => {
                return fail(peering, holding, folder::Refusal::Io(at, error));
            }
        }
        match folder::make(path) {
            Ok(now) => {
                if !same_file(&now.path().join(names.lock()), &lock) {
                    continue;
                }
                let _ = events.send(holding(Held::Folder(lock, now)));
                return Ok(());
            }
            Err(refusal) => {
                let _ = events.send(holding(Held::Refused {
                    lock: Some(lock),
                    refusal,
                }));
                return Ok(());
            }
        }
    }
    fail(
        peering,
        holding,
        folder::Refusal::Io(
            path.join(names.lock()),
            io::Error::other("lock file kept changing"),
        ),
    )
}

fn take(path: &Path, events: &ToLoop) -> Result<(), String> {
    take_lock(
        path,
        ALERTS,
        events,
        |socket| Event::Peers(Heard::Peering(socket)),
        |held| Event::Peers(Heard::Holding(held)),
    )
}

fn take_voice(voiced: Voiced, path: &Path, events: &ToLoop) -> Result<(), String> {
    take_lock(
        path,
        VOICE,
        events,
        |socket| Event::VoicePeers(VoiceHeard::Peering(voiced, socket)),
        |held| Event::VoicePeers(VoiceHeard::Holding(voiced, held)),
    )
}

pub fn listening(socket: &Path, events: &Events) -> io::Result<()> {
    listen(socket, events.to_loop())
}

pub fn listening_voice(voiced: Voiced, socket: &Path, events: &Events) -> io::Result<()> {
    listen_voice(voiced, socket, events.to_loop())
}

fn listen(socket: &Path, events: ToLoop) -> io::Result<()> {
    let _ = fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    thread::spawn(move || {
        for (number, stream) in (0_u64..).zip(listener.incoming().flatten()) {
            let Ok(writes) = stream.try_clone() else {
                continue;
            };
            let _ = writes.set_write_timeout(Some(WRITES));
            if events
                .send(Event::Peers(Heard::Peer(number, Peered::Came(writes))))
                .is_err()
            {
                return;
            }
            let events = events.clone();
            thread::spawn(move || hear(number, stream, &events));
        }
    });
    Ok(())
}

fn listen_voice(voiced: Voiced, socket: &Path, events: ToLoop) -> io::Result<()> {
    let _ = fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    thread::spawn(move || {
        for (number, stream) in (0_u64..).zip(listener.incoming().flatten()) {
            let Ok(writes) = stream.try_clone() else {
                continue;
            };
            let _ = writes.set_write_timeout(Some(WRITES));
            if events
                .send(Event::VoicePeers(VoiceHeard::Peer(
                    voiced,
                    number,
                    VoicePeered::Came(writes),
                )))
                .is_err()
            {
                return;
            }
            let events = events.clone();
            thread::spawn(move || hear_voice(voiced, number, stream, &events));
        }
    });
    Ok(())
}

fn hear(number: u64, stream: UnixStream, events: &ToLoop) {
    for line in lines(stream, ToHolder::parse) {
        let event = match line {
            ToHolder::Clicked(key) => Event::Clicked(key),
            ToHolder::Goes(going) => Event::Goes(going),
            ToHolder::Unfocuses => Event::Peers(Heard::Peer(number, Peered::Unfocuses)),
            ToHolder::Focused => Event::Peers(Heard::Peer(number, Peered::Focused)),
            ToHolder::Unfocused => Event::Peers(Heard::Peer(number, Peered::Unfocused)),
            ToHolder::Looks(keys) => Event::Peers(Heard::Peer(number, Peered::Looks(keys))),
        };
        if events.send(event).is_err() {
            return;
        }
    }
    let _ = events.send(Event::Peers(Heard::Peer(number, Peered::Gone)));
}

fn hear_voice(voiced: Voiced, number: u64, stream: UnixStream, events: &ToLoop) {
    for line in lines(stream, ToVoiceHolder::decoder()) {
        let event = match line {
            ToVoiceHolder::Selected(selected) => Event::ReadAloud {
                voiced,
                from: number,
                selected,
            },
            ToVoiceHolder::Brief(brief) => Event::ReadBrief {
                voiced,
                from: number,
                brief,
            },
            ToVoiceHolder::Ask(answer) => Event::ReadAsk {
                voiced,
                from: number,
                answer,
            },
            ToVoiceHolder::Agent { name, said, mode } => Event::ReadAgent {
                voiced,
                from: number,
                name,
                said,
                mode,
            },
            ToVoiceHolder::Control(control) => Event::ControlAloud {
                voiced,
                from: number,
                control,
            },
            ToVoiceHolder::Dictating(now) => Event::VoicePeers(VoiceHeard::Peer(
                voiced,
                number,
                VoicePeered::Dictating(now),
            )),
        };
        if events.send(event).is_err() {
            return;
        }
    }
    let _ = events.send(Event::VoicePeers(VoiceHeard::Peer(
        voiced,
        number,
        VoicePeered::Gone,
    )));
}

fn lines<L>(
    stream: UnixStream,
    mut parse: impl FnMut(&str) -> Option<L>,
) -> impl Iterator<Item = L> {
    let mut reader = BufReader::new(stream);
    std::iter::from_fn(move || {
        loop {
            let mut text = String::new();
            match (&mut reader).take(LINE_BYTES).read_line(&mut text) {
                Ok(_) if text.ends_with('\n') => {
                    if let Some(line) = parse(&text) {
                        return Some(line);
                    }
                }
                Ok(_) | Err(_) => return None,
            }
        }
    })
}

pub fn tell(socket: &Path, group: &str) -> io::Result<()> {
    let key = key_of(group).ok_or_else(|| io::Error::other(format!("{group:?} names no agent")))?;
    UnixStream::connect(socket)?.write_all(ToHolder::Clicked(key).said().as_bytes())
}

pub fn go(folder: &Path, going: &Goes) -> io::Result<()> {
    UnixStream::connect(folder.join(SOCKET))?
        .write_all(ToHolder::Goes(going.clone()).said().as_bytes())
}

#[derive(Default)]
pub struct Peers {
    peers: HashMap<u64, Peer>,
    last: Option<Last>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Last {
    number: u64,
    focused: bool,
}

struct Peer {
    stream: UnixStream,
    looks: Vec<Key>,
    unfocuses: bool,
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Peers {
    pub fn heard(&mut self, number: u64, peered: Peered) {
        match peered {
            Peered::Came(stream) => {
                let peer = Peer {
                    stream,
                    looks: Vec::new(),
                    unfocuses: false,
                };
                let other = self.peers.insert(number, peer);
                assert!(other.is_none(), "another connection has number {number}");
            }
            Peered::Unfocuses => {
                if let Some(peer) = self.peers.get_mut(&number) {
                    peer.unfocuses = true;
                }
            }
            Peered::Focused => {
                if let Some(peer) = self.peers.get(&number) {
                    self.last = Some(Last {
                        number,
                        focused: peer.unfocuses,
                    });
                }
            }
            Peered::Unfocused => {
                if let Some(last) = &mut self.last
                    && last.number == number
                {
                    last.focused = false;
                }
            }
            Peered::Looks(looks) => {
                if let Some(peer) = self.peers.get_mut(&number) {
                    peer.looks = looks;
                }
            }
            Peered::Gone => self.gone(number),
        }
    }

    fn gone(&mut self, number: u64) {
        self.peers.remove(&number);
        if self.last.is_some_and(|last| last.number == number) {
            self.last = None;
        }
    }

    pub fn here(&mut self) {
        self.last = None;
    }

    pub fn focused(&self) -> bool {
        self.last.is_some_and(|last| last.focused)
    }

    pub fn looks(&self) -> Vec<Key> {
        self.peers
            .values()
            .flat_map(|peer| peer.looks.iter().cloned())
            .collect()
    }

    pub fn hand(&mut self, key: &Key) -> bool {
        self.hand_on(&FromHolder::Clicked(key.clone()))
    }

    pub fn hand_goes(&mut self, going: &Goes) -> bool {
        self.hand_on(&FromHolder::Goes(going.clone()))
    }

    fn hand_on(&mut self, line: &FromHolder) -> bool {
        let Some(Last { number, .. }) = self.last else {
            return false;
        };
        self.tell(number, line)
    }

    fn tell(&mut self, number: u64, line: &FromHolder) -> bool {
        let line = line.said();
        let told = (self.peers.get_mut(&number))
            .is_some_and(|peer| peer.stream.write_all(line.as_bytes()).is_ok());
        if !told {
            self.gone(number);
        }
        told
    }
}

#[derive(Default)]
pub struct VoicePeers {
    peers: HashMap<u64, VoicePeer>,
}

struct VoicePeer {
    stream: UnixStream,
    dictating: bool,
}

impl Drop for VoicePeer {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl VoicePeers {
    pub fn heard(&mut self, number: u64, peered: VoicePeered) {
        match peered {
            VoicePeered::Came(stream) => {
                let peer = VoicePeer {
                    stream,
                    dictating: false,
                };
                let other = self.peers.insert(number, peer);
                assert!(other.is_none(), "another connection has number {number}");
            }
            VoicePeered::Dictating(now) => {
                if let Some(peer) = self.peers.get_mut(&number) {
                    peer.dictating = now;
                }
            }
            VoicePeered::Gone => {
                self.peers.remove(&number);
            }
        }
    }

    pub fn dictating(&self) -> bool {
        self.peers.values().any(|peer| peer.dictating)
    }

    pub fn reply(&mut self, number: u64, reply: FromVoiceHolder) {
        let line = reply.said();
        let told = (self.peers.get_mut(&number))
            .is_some_and(|peer| peer.stream.write_all(line.as_bytes()).is_ok());
        if !told {
            self.peers.remove(&number);
        }
    }
}

pub struct Reaching {
    told: Sender<Tell>,
    looks: Vec<Key>,
}

enum Tell {
    Focus(bool),
    Looks(Vec<Key>),
}

impl Reaching {
    pub fn to(socket: PathBuf, focused: bool, events: ToLoop) -> Reaching {
        let (told, telling) = mpsc::channel();
        thread::spawn(move || reach(&socket, &telling, focused, &events));
        Reaching {
            told,
            looks: Vec::new(),
        }
    }

    pub fn focus(&mut self, focused: bool) {
        let _ = self.told.send(Tell::Focus(focused));
    }

    pub fn looks(&mut self, looks: &[Key]) {
        if self.looks != looks {
            self.looks = looks.to_vec();
            let _ = self.told.send(Tell::Looks(looks.to_vec()));
        }
    }
}

pub struct VoiceReaching {
    _voiced: Voiced,
    told: Sender<ToVoiceHolder>,
    dictating: bool,
}

impl VoiceReaching {
    pub fn to(voiced: Voiced, socket: PathBuf, events: ToLoop) -> VoiceReaching {
        let (told, telling) = mpsc::channel();
        thread::spawn(move || reach_voice(&socket, &telling, &events));
        VoiceReaching {
            _voiced: voiced,
            told,
            dictating: false,
        }
    }

    pub fn selected(&self, selected: &str) {
        let end = selected.floor_char_boundary(SELECTED_BYTES);
        let _ = self
            .told
            .send(ToVoiceHolder::Selected(selected[..end].to_owned()));
    }

    pub fn brief(&self, brief: &str) {
        let end = brief.floor_char_boundary(SELECTED_BYTES);
        let _ = self
            .told
            .send(ToVoiceHolder::Brief(brief[..end].to_owned()));
    }

    pub fn ask(&self, answer: &str) {
        let end = answer.floor_char_boundary(SELECTED_BYTES);
        let _ = self.told.send(ToVoiceHolder::Ask(answer[..end].to_owned()));
    }

    pub fn agent(&self, name: &str, said: &str, mode: AgentRead) {
        let name_end = name.floor_char_boundary(SELECTED_BYTES);
        let said_end = said.floor_char_boundary(SELECTED_BYTES);
        let _ = self.told.send(ToVoiceHolder::Agent {
            name: name[..name_end].to_owned(),
            said: said[..said_end].to_owned(),
            mode,
        });
    }

    pub fn control(&self, control: Control) {
        let _ = self.told.send(ToVoiceHolder::Control(control));
    }

    pub fn dictating(&mut self, dictating: bool) {
        if self.dictating != dictating {
            self.dictating = dictating;
            let _ = self.told.send(ToVoiceHolder::Dictating(dictating));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Talk {
    Reconnect,
    Stop,
}

fn unreached(events: &ToLoop) -> Talk {
    match events.send(Event::Standing(Standing::NoReader)) {
        Ok(()) => Talk::Reconnect,
        Err(_) => Talk::Stop,
    }
}

fn reach(socket: &Path, telling: &Receiver<Tell>, mut focused: bool, events: &ToLoop) {
    let mut looks = Vec::new();
    loop {
        if let Ok(stream) = UnixStream::connect(socket)
            && !talk(&stream, telling, &mut focused, &mut looks, events)
        {
            return;
        }
        match telling.recv_timeout(AGAIN) {
            Ok(Tell::Focus(now)) => focused = now,
            Ok(Tell::Looks(now)) => looks = now,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn talk(
    stream: &UnixStream,
    telling: &Receiver<Tell>,
    focused: &mut bool,
    looks: &mut Vec<Key>,
    events: &ToLoop,
) -> bool {
    let _ = stream.set_write_timeout(Some(WRITES));
    let gone = Arc::new(AtomicBool::new(false));
    if let Ok(reads) = stream.try_clone() {
        let (gone, events) = (Arc::clone(&gone), events.clone());
        thread::spawn(move || {
            for line in lines(reads, FromHolder::parse) {
                let event = match line {
                    FromHolder::Clicked(key) => Event::Clicked(key),
                    FromHolder::Goes(going) => Event::Goes(going),
                };
                if events.send(event).is_err() {
                    break;
                }
            }
            gone.store(true, Ordering::Relaxed);
        });
    }
    let tell = |line: ToHolder| (&*stream).write_all(line.said().as_bytes()).is_ok();
    let mut talking = tell(ToHolder::Unfocuses)
        && tell(ToHolder::Looks(looks.clone()))
        && (!*focused || tell(ToHolder::Focused));
    while talking {
        match telling.recv_timeout(AGAIN) {
            Ok(Tell::Focus(now)) => {
                *focused = now;
                talking = tell(if now {
                    ToHolder::Focused
                } else {
                    ToHolder::Unfocused
                });
            }
            Ok(Tell::Looks(now)) => {
                *looks = now;
                talking = tell(ToHolder::Looks(looks.clone()));
            }
            Err(RecvTimeoutError::Timeout) => talking = !gone.load(Ordering::Relaxed),
            Err(RecvTimeoutError::Disconnected) => {
                let _ = stream.shutdown(Shutdown::Both);
                return false;
            }
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
    true
}

fn reach_voice(socket: &Path, telling: &Receiver<ToVoiceHolder>, events: &ToLoop) {
    let mut dictating = false;
    loop {
        if let Ok(stream) = UnixStream::connect(socket)
            && talk_voice(&stream, telling, &mut dictating, events) == Talk::Stop
        {
            return;
        }
        match telling.recv_timeout(AGAIN) {
            Ok(ToVoiceHolder::Dictating(now)) => dictating = now,
            Ok(_) => {
                if unreached(events) == Talk::Stop {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn talk_voice(
    stream: &UnixStream,
    telling: &Receiver<ToVoiceHolder>,
    dictating: &mut bool,
    events: &ToLoop,
) -> Talk {
    let _ = stream.set_write_timeout(Some(WRITES));
    let gone = Arc::new(AtomicBool::new(false));
    if let Ok(reads) = stream.try_clone() {
        let (gone, events) = (Arc::clone(&gone), events.clone());
        thread::spawn(move || {
            for line in lines(reads, FromVoiceHolder::parse) {
                let (level, message) = match line {
                    FromVoiceHolder::NothingToRead => (Level::Info, NothingToRead.to_string()),
                    FromVoiceHolder::NothingPlaying => (Level::Info, NothingPlaying.to_string()),
                    FromVoiceHolder::Speed(percent) => (Level::Info, percent.notice()),
                    FromVoiceHolder::SpeedUnsaved(percent) => (
                        Level::Warn,
                        format!("{}, could not save it for next time", percent.notice()),
                    ),
                    FromVoiceHolder::SpeedBound(bound) => (Level::Info, bound.notice()),
                };
                let event = Event::Notice(
                    level,
                    Said::new(message).expect("a voice reply is non-empty"),
                );
                if events.send(event).is_err() {
                    break;
                }
            }
            gone.store(true, Ordering::Relaxed);
        });
    }
    let tell = |line: ToVoiceHolder| (&*stream).write_all(line.said().as_bytes()).is_ok();
    let outcome = if *dictating && !tell(ToVoiceHolder::Dictating(true)) {
        Talk::Reconnect
    } else {
        loop {
            match telling.recv_timeout(AGAIN) {
                Ok(ToVoiceHolder::Dictating(now)) => {
                    *dictating = now;
                    if !tell(ToVoiceHolder::Dictating(now)) {
                        break Talk::Reconnect;
                    }
                }
                Ok(line) => {
                    if !tell(line) {
                        break unreached(events);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if gone.load(Ordering::Relaxed) {
                        break Talk::Reconnect;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break Talk::Stop,
            }
        }
    };
    let _ = stream.shutdown(Shutdown::Both);
    outcome
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    use lune_waits::{Patience, never};

    use super::*;

    fn key(pid: u32) -> Key {
        Key {
            on: Machine::Local,
            pid,
        }
    }

    fn far(pid: u32) -> Key {
        Key {
            on: Machine::Remote("me@my-vps".parse().expect("a destination")),
            pid,
        }
    }

    #[test]
    fn an_agent_s_group_names_it() {
        assert_eq!(group(&key(41)), "lune-41");
        assert_eq!(group(&far(7)), "lune-7-me@my-vps");
        for key in [key(41), far(7)] {
            assert_eq!(key_of(&group(&key)), Some(key));
        }
        for named in ["lune-x", "lune-", "other-41", "lune-7--x"] {
            assert_eq!(key_of(named), None, "{named}");
        }
    }

    fn going(view: Option<u64>, on: Option<&str>) -> Goes {
        Goes {
            on: on.map_or(Machine::Local, |destination| {
                Machine::Remote(destination.parse().expect("a destination"))
            }),
            project: ProjectId::of(1).expect("a project id"),
            worktree: WorktreeId::of(2).expect("a worktree id"),
            view: view.map(|view| ViewId::of(view).expect("a view id")),
        }
    }

    #[test]
    fn a_tray_s_line_names_a_worktree_or_one_of_its_views() {
        assert_eq!(
            going(None, None).said(),
            "goes 0000000000000001 0000000000000002 -\n"
        );
        assert_eq!(
            going(Some(9), Some("me@my-vps")).said(),
            "goes 0000000000000001 0000000000000002 0000000000000009 me@my-vps\n"
        );
    }

    #[test]
    fn a_line_reads_back_as_what_it_said() {
        let lines = [
            ToHolder::Unfocuses,
            ToHolder::Focused,
            ToHolder::Unfocused,
            ToHolder::Looks(Vec::new()),
            ToHolder::Looks(vec![key(41), far(7)]),
            ToHolder::Clicked(far(7)),
            ToHolder::Goes(going(None, None)),
            ToHolder::Goes(going(Some(9), Some("me@my-vps"))),
        ];
        for line in lines {
            assert_eq!(
                ToHolder::parse(&line.said()),
                Some(line.clone()),
                "{:?}",
                line.said()
            );
        }
        assert_eq!(ToHolder::Looks(Vec::new()).said(), "looks\n");
        let unsaid = [
            "",
            "hello",
            "looks other-41",
            "clicked",
            "clicked lune-1 lune-2",
            "goes",
            "goes 1 2",
            "goes 0000000000000000 0000000000000002 -",
            "goes 0000000000000001 0000000000000002 x",
            "goes 0000000000000001 0000000000000002 - me@my-vps more",
            "focused x",
            "stopped",
            "dictating",
        ];
        for text in unsaid {
            assert_eq!(ToHolder::parse(text), None, "{text:?}");
        }
        let back = [
            FromHolder::Clicked(far(7)),
            FromHolder::Goes(going(Some(9), Some("me@my-vps"))),
        ];
        for line in back {
            assert_eq!(
                FromHolder::parse(&line.said()),
                Some(line.clone()),
                "{:?}",
                line.said()
            );
        }
        assert_eq!(
            FromHolder::Clicked(key(41)).said(),
            ToHolder::Clicked(key(41)).said()
        );
        assert_eq!(
            FromHolder::Goes(going(None, None)).said(),
            ToHolder::Goes(going(None, None)).said()
        );
        for text in ["clicked", "nothing-to-read", "voiceless"] {
            assert_eq!(FromHolder::parse(text), None, "{text:?}");
        }

        let voice_lines = [
            ToVoiceHolder::Selected(String::new()),
            ToVoiceHolder::Selected("two words\nand a line é".to_owned()),
            ToVoiceHolder::Brief(String::new()),
            ToVoiceHolder::Brief("You have 2 sessions open:\n- lune: done é".to_owned()),
            ToVoiceHolder::Ask(String::new()),
            ToVoiceHolder::Ask("Answer:\n- ready é".to_owned()),
            ToVoiceHolder::Agent {
                name: String::new(),
                said: String::new(),
                mode: AgentRead::Queue,
            },
            ToVoiceHolder::Agent {
                name: "claude · fix".to_owned(),
                said: "All tests pass é.".to_owned(),
                mode: AgentRead::Queue,
            },
            ToVoiceHolder::Agent {
                name: "codex".to_owned(),
                said: "Done.".to_owned(),
                mode: AgentRead::OrToggle,
            },
            ToVoiceHolder::Control(Control::Toggle),
            ToVoiceHolder::Control(Control::Hush),
            ToVoiceHolder::Control(Control::Stop),
            ToVoiceHolder::Control(Control::Speed(Change::Faster)),
            ToVoiceHolder::Control(Control::Speed(Change::Slower)),
            ToVoiceHolder::Control(Control::Speed(Change::Normal)),
            ToVoiceHolder::Dictating(true),
            ToVoiceHolder::Dictating(false),
        ];
        for line in voice_lines {
            let message = line.said();
            let mut decoded = message.lines().filter_map(ToVoiceHolder::decoder());
            assert_eq!(decoded.next(), Some(line), "{message:?}");
            assert_eq!(decoded.next(), None, "{message:?}");
        }
        let mut decode = ToVoiceHolder::decoder();
        assert_eq!(decode("stop-with-feedback"), None);
        assert_eq!(
            decode("stopped"),
            Some(ToVoiceHolder::Control(Control::Stop))
        );
        assert_eq!(
            decode("stopped"),
            Some(ToVoiceHolder::Control(Control::Hush))
        );
        assert_eq!(decode("stop-with-feedback"), None);
        assert_eq!(decode("invalid"), None);
        assert_eq!(
            decode("stopped"),
            Some(ToVoiceHolder::Control(Control::Hush))
        );
        let brief_line = ToVoiceHolder::Brief("summary".to_owned()).said();
        assert_eq!(decode("ask-next"), None);
        assert_eq!(
            decode(&brief_line),
            Some(ToVoiceHolder::Ask("summary".to_owned()))
        );
        assert_eq!(
            decode(&brief_line),
            Some(ToVoiceHolder::Brief("summary".to_owned()))
        );
        assert_eq!(decode("ask-next"), None);
        assert_eq!(decode("invalid"), None);
        assert_eq!(
            decode(&brief_line),
            Some(ToVoiceHolder::Brief("summary".to_owned()))
        );
        let older_lines: Vec<_> = ToVoiceHolder::Ask("fallback".to_owned())
            .said()
            .lines()
            .filter_map(|line| ToVoiceHolder::parse(line, VoicePrefix::None))
            .collect();
        assert_eq!(older_lines, [ToVoiceHolder::Brief("fallback".to_owned())]);
        for mode in [AgentRead::Queue, AgentRead::OrToggle] {
            let older_agent_lines: Vec<_> = ToVoiceHolder::Agent {
                name: "claude".to_owned(),
                said: "agent fallback".to_owned(),
                mode,
            }
            .said()
            .lines()
            .filter_map(|line| ToVoiceHolder::parse(line, VoicePrefix::None))
            .collect();
            assert_eq!(
                older_agent_lines,
                [ToVoiceHolder::Brief("agent fallback".to_owned())]
            );
        }
        let agent_prefix = format!("agent-next {}", SELECTION.encode("claude"));
        assert_eq!(decode(&agent_prefix), None);
        assert_eq!(decode("invalid"), None);
        assert_eq!(
            decode(&brief_line),
            Some(ToVoiceHolder::Brief("summary".to_owned()))
        );
        let agent_key_prefix = format!("agent-key-next {}", SELECTION.encode("claude"));
        assert_eq!(decode(&agent_key_prefix), None);
        assert_eq!(decode("invalid"), None);
        assert_eq!(
            decode(&brief_line),
            Some(ToVoiceHolder::Brief("summary".to_owned()))
        );
        for text in ["", "hello", "brief !!", "focused", "nothing-to-read"] {
            assert_eq!(ToVoiceHolder::decoder()(text), None, "{text:?}");
        }
        for reply in [
            FromVoiceHolder::NothingToRead,
            FromVoiceHolder::NothingPlaying,
            FromVoiceHolder::Speed(Percent::parse("125").unwrap()),
            FromVoiceHolder::SpeedUnsaved(Percent::parse("150").unwrap()),
            FromVoiceHolder::SpeedBound(Bound::Minimum),
            FromVoiceHolder::SpeedBound(Bound::Maximum),
        ] {
            assert_eq!(FromVoiceHolder::parse(&reply.said()), Some(reply));
        }
        for text in [
            ToVoiceHolder::Control(Control::Stop).said().as_str(),
            "nothing-to-read x",
            "nothing-playing x",
            "speed 42",
            "speed 100 125",
            "speed-unsaved 0",
            "speed-bound 100",
            "speed-bound 42",
            "voiceless",
        ] {
            assert_eq!(FromVoiceHolder::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_line_cut_short_is_never_read() {
        let (mut holder, window) = UnixStream::pair().expect("a connection");
        holder
            .write_all(b"clicked lune-41\nclicked lune-4")
            .expect("it writes");
        holder.shutdown(Shutdown::Both).expect("it ends");
        let read: Vec<_> = lines(window, FromHolder::parse).collect();
        assert_eq!(read, [FromHolder::Clicked(key(41))]);
    }

    fn next(heard: &crate::host::Heard) -> (u64, Peered) {
        next_within(Patience::begun(), heard)
    }

    fn next_within(patience: Patience, heard: &crate::host::Heard) -> (u64, Peered) {
        heard.wait_first(
            patience,
            "the lune holding the lock hears it",
            |event| match event {
                Event::Peers(Heard::Peer(number, peered)) => Some((number, peered)),
                _ => None,
            },
        )
    }

    fn a_click(event: Event) -> Option<Key> {
        match event {
            Event::Clicked(key) => Some(key),
            _ => None,
        }
    }

    fn clicked(heard: &crate::host::Heard) -> Key {
        heard.wait_first(Patience::begun(), "a click", a_click)
    }

    #[test]
    fn another_lune_tells_the_one_that_holds_the_lock_where_it_looks() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(SOCKET);
        let (clicks, heard_clicks) = crate::host::events();
        let mut reaching = Reaching::to(socket.clone(), true, clicks.to_loop());
        reaching.looks(&[key(41)]);
        let (events, heard) = crate::host::events();
        listen(&socket, events.to_loop()).expect("it listens");

        let mut peers = Peers::default();
        let (number, Peered::Came(stream)) = next(&heard) else {
            panic!("the other came first");
        };
        peers.heard(number, Peered::Came(stream));
        hear_until(&heard, &mut peers, |peers| {
            !peers.looks().is_empty() && peers.last.is_some()
        });
        assert_eq!(peers.looks(), [key(41)]);
        assert!(peers.hand(&far(7)));
        assert_eq!(clicked(&heard_clicks), far(7));
        let far_going = going(Some(9), Some("me@my-vps"));
        assert!(peers.hand_goes(&far_going));
        let gone = heard_clicks.wait_first(Patience::begun(), "where to go", |event| match event {
            Event::Goes(going) => Some(going),
            _ => None,
        });
        assert_eq!(
            gone, far_going,
            "the tray's click goes to the window seen last"
        );

        peers.here();
        assert!(
            !peers.hand(&key(41)),
            "this lune's window had the focus last"
        );
        assert!(
            !peers.hand_goes(&far_going),
            "this lune goes where the tray says itself"
        );
        reaching.looks(&[]);
        let (number, peered) = next(&heard);
        peers.heard(number, peered);
        assert_eq!(peers.looks(), []);
        reaching.focus(true);
        let (number, peered) = next(&heard);
        peers.heard(number, peered);
        assert_eq!(
            peers.last,
            Some(Last {
                number,
                focused: true
            }),
            "its window has it again"
        );
        reaching.focus(false);
        let (number, peered) = next(&heard);
        peers.heard(number, peered);
        assert!(!peers.focused(), "its window let the focus go");
        assert!(peers.hand(&key(41)), "its window had the focus last");
        assert_eq!(clicked(&heard_clicks), key(41));
        reaching.focus(true);
        let (number, peered) = next(&heard);
        peers.heard(number, peered);
        peers.here();
        assert!(!peers.focused(), "this lune's window took the focus");
        drop(reaching);
        let (number, peered) = next(&heard);
        assert!(matches!(peered, Peered::Gone));
        peers.heard(number, peered);
        assert!(!peers.hand(&key(41)), "the lune that went is told nothing");
    }

    #[test]
    fn an_older_lune_s_window_is_not_taken_to_have_the_focus() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(SOCKET);
        let (events, heard) = crate::host::events();
        listen(&socket, events.to_loop()).expect("it listens");
        let mut older = UnixStream::connect(&socket).expect("it reaches the one that listens");
        older.write_all(b"looks\nfocused\n").expect("it tells");

        let mut peers = Peers::default();
        hear_until(&heard, &mut peers, |peers| peers.last.is_some());
        assert!(!peers.focused());
        assert!(peers.hand(&key(41)), "its window had the focus last");
        assert_eq!(
            lines(older, FromHolder::parse).next(),
            Some(FromHolder::Clicked(key(41)))
        );
    }

    fn hear_until(heard: &crate::host::Heard, peers: &mut Peers, done: impl Fn(&Peers) -> bool) {
        let patience = Patience::begun();
        while !done(peers) {
            let (number, peered) = next_within(patience, heard);
            peers.heard(number, peered);
        }
    }

    #[cfg(feature = "voice")]
    fn next_voice_within(patience: Patience, heard: &crate::host::Heard) -> (u64, VoicePeered) {
        heard.wait_first(
            patience,
            "the lune holding the voice lock hears it",
            |event| match event {
                Event::VoicePeers(VoiceHeard::Peer(_, number, peered)) => Some((number, peered)),
                _ => None,
            },
        )
    }

    #[cfg(feature = "voice")]
    fn hear_voice_until(
        heard: &crate::host::Heard,
        peers: &mut VoicePeers,
        done: impl Fn(&VoicePeers) -> bool,
    ) {
        let patience = Patience::begun();
        while !done(peers) {
            let (number, peered) = next_voice_within(patience, heard);
            peers.heard(number, peered);
        }
    }

    #[cfg(feature = "voice")]
    fn voiced() -> Voiced {
        crate::voiced::VOICE.expect("voice feature is enabled")
    }

    #[cfg(feature = "voice")]
    #[test]
    fn playback_controls_reach_the_lune_that_holds_the_voice_lock() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(VOICE_SOCKET);
        let (events, heard) = crate::host::events();
        listen_voice(voiced(), &socket, events.to_loop()).expect("it listens");
        let (clicks, clicked) = crate::host::events();
        let reaching = VoiceReaching::to(voiced(), socket, clicks.to_loop());
        let mut peers = VoicePeers::default();
        let number = voice_came(&heard, &mut peers);
        let patience = Patience::begun();
        for control in [
            Control::Toggle,
            Control::Hush,
            Control::Speed(Change::Faster),
            Control::Stop,
        ] {
            reaching.control(control);
            let received = heard.wait_first(patience, "a playback command", |event| match event {
                Event::ControlAloud { from, control, .. } => Some((from, control)),
                _ => None,
            });
            assert_eq!(received, (number, control));
        }
        let percent = Percent::parse("125").unwrap();
        peers.reply(number, FromVoiceHolder::Speed(percent));
        assert_eq!(note(&clicked), "Reading speed 1.25x");
        peers.reply(number, FromVoiceHolder::SpeedUnsaved(percent));
        let warning = clicked.wait_first(patience, "speed warning", |event| match event {
            Event::Notice(Level::Warn, note) => Some(String::from(note)),
            _ => None,
        });
        assert_eq!(
            warning,
            "Reading speed 1.25x, could not save it for next time"
        );
        peers.reply(number, FromVoiceHolder::SpeedBound(Bound::Maximum));
        assert_eq!(note(&clicked), "Reading speed already at maximum (2x)");
        peers.reply(number, FromVoiceHolder::NothingPlaying);
        assert_eq!(note(&clicked), NothingPlaying.to_string());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_brief_to_read_reaches_the_lune_that_holds_the_voice_lock() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(VOICE_SOCKET);
        let (events, heard) = crate::host::events();
        listen_voice(voiced(), &socket, events.to_loop()).expect("it listens");
        let (clicks, _clicked) = crate::host::events();
        let reaching = VoiceReaching::to(voiced(), socket, clicks.to_loop());
        let brief = "You have 1 session open:\n- lune: done é";
        reaching.brief(brief);
        let briefs = |event| match event {
            Event::ReadBrief { brief, .. } => Some(brief),
            _ => None,
        };
        let read = heard.wait_first(Patience::begun(), "the brief", briefs);
        assert_eq!(read, brief);
    }

    #[cfg(feature = "voice")]
    fn note(heard: &crate::host::Heard) -> String {
        heard.wait_first(Patience::begun(), "it says why", |event| match event {
            Event::Notice(_, note) => Some(note.into()),
            _ => None,
        })
    }

    #[cfg(feature = "voice")]
    fn standing(heard: &crate::host::Heard) -> Standing {
        heard.wait_first(Patience::begun(), "it says why", |event| match event {
            Event::Standing(standing) => Some(standing),
            _ => None,
        })
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_key_of_what_is_read_aloud_that_reaches_no_lune_says_so() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(VOICE_SOCKET);
        let (events, heard) = crate::host::events();
        let reaching = VoiceReaching::to(voiced(), socket.clone(), events.to_loop());
        reaching.control(Control::Stop);
        assert_eq!(standing(&heard), Standing::NoReader);
        reaching.selected("words");
        assert_eq!(standing(&heard), Standing::NoReader);
        reaching.brief("- lune: done");
        assert_eq!(standing(&heard), Standing::NoReader);

        let listener = UnixListener::bind(&socket).expect("it listens");
        let (stream, _) = listener.accept().expect("the other comes");
        drop((stream, listener));
        reaching.control(Control::Stop);
        assert_eq!(standing(&heard), Standing::NoReader);
    }

    #[cfg(feature = "voice")]
    fn voice_came(heard: &crate::host::Heard, peers: &mut VoicePeers) -> u64 {
        let patience = Patience::begun();
        loop {
            let (number, peered) = next_voice_within(patience, heard);
            let came = matches!(peered, VoicePeered::Came(_));
            peers.heard(number, peered);
            if came {
                return number;
            }
        }
    }

    #[cfg(feature = "voice")]
    fn read_aloud(heard: &crate::host::Heard) -> (u64, String) {
        heard.wait_first(
            Patience::begun(),
            "what to read aloud",
            |event| match event {
                Event::ReadAloud { from, selected, .. } => Some((from, selected)),
                _ => None,
            },
        )
    }

    #[cfg(feature = "voice")]
    #[test]
    fn the_lune_that_holds_the_voice_lock_tells_only_the_one_that_asked_it_has_nothing_to_read() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(VOICE_SOCKET);
        let (events, heard) = crate::host::events();
        listen_voice(voiced(), &socket, events.to_loop()).expect("it listens");
        let mut peers = VoicePeers::default();
        let (asker_events, asker_heard) = crate::host::events();
        let asker = VoiceReaching::to(voiced(), socket.clone(), asker_events.to_loop());
        let asker_number = voice_came(&heard, &mut peers);
        let (other_events, other_heard) = crate::host::events();
        let _other = VoiceReaching::to(voiced(), socket, other_events.to_loop());
        assert_ne!(voice_came(&heard, &mut peers), asker_number);

        asker.selected("");
        assert_eq!(read_aloud(&heard), (asker_number, String::new()));
        peers.reply(asker_number, FromVoiceHolder::NothingToRead);
        assert_eq!(note(&asker_heard), NothingToRead.to_string());
        never("the other lune is told something", || {
            other_heard.try_recv().ok().map(drop)
        });
    }

    fn relay(at: &Path, holder: PathBuf, stopped: Receiver<()>) {
        let listener = UnixListener::bind(at).expect("it listens");
        thread::spawn(move || {
            for mut window in listener.incoming().flatten() {
                let mut to_holder = UnixStream::connect(&holder).expect("it reaches the holder");
                let mut from_window = window.try_clone().expect("a clone");
                let mut up = to_holder.try_clone().expect("a clone");
                thread::spawn(move || io::copy(&mut from_window, &mut up));
                let _ = stopped.recv();
                thread::spawn(move || {
                    let _ = io::copy(&mut to_holder, &mut window);
                    let _ = window.shutdown(Shutdown::Both);
                });
            }
        });
    }

    #[test]
    fn a_lune_that_stopped_reading_until_a_line_to_it_failed_is_heard_again() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(SOCKET);
        let (events, heard) = crate::host::events();
        listen(&socket, events.to_loop()).expect("it listens");
        let (stop, stopped) = mpsc::channel();
        let relayed = folder.path().join("relayed.sock");
        relay(&relayed, socket, stopped);
        let (clicks, _clicked) = crate::host::events();
        let mut reaching = Reaching::to(relayed, true, clicks.to_loop());
        reaching.looks(&[key(41)]);

        let mut peers = Peers::default();
        let known = |peers: &Peers| peers.focused() && peers.looks() == [key(41)];
        hear_until(&heard, &mut peers, known);
        let Some(Last { number: first, .. }) = peers.last else {
            panic!("its window has the focus");
        };
        let failed = (0..1_000_000).any(|_| !peers.hand(&key(41)));
        assert!(failed, "a line to the lune that reads nothing fails");
        assert!(!known(&peers), "the lune it failed to tell is forgotten");
        drop(stop);
        hear_until(&heard, &mut peers, |peers| {
            known(peers) && peers.last.is_some_and(|last| last.number != first)
        });
    }

    fn held_after_waiting(path: &Path, change: impl FnOnce()) -> Held {
        let another =
            File::create(folder::make(path).expect("a folder").path().join(LOCK)).expect("a lock");
        another.try_lock().expect("another holds it");
        let (events, heard) = crate::host::events();
        let taking = path.to_owned();
        thread::spawn(move || take(&taking, &events.to_loop()));
        let waits = heard.wait("it finds the lock held");
        assert!(matches!(waits, Event::Peers(Heard::Peering(_))));
        change();
        drop(another);
        match heard.wait("it comes to hold the lock") {
            Event::Peers(Heard::Holding(held)) => held,
            _ => panic!("it holds the lock"),
        }
    }

    #[test]
    fn a_lune_that_waited_for_the_lock_looks_at_the_folder_again() {
        let root = tempfile::tempdir().expect("a folder");
        let folder = root.path().join("lune");
        let real = fs::canonicalize(root.path())
            .expect("a folder")
            .join("lune");

        let gone = || fs::remove_dir_all(&folder).expect("it goes");
        let Held::Folder(held, remade) = held_after_waiting(&folder, gone) else {
            panic!("remaking the folder holds its lock");
        };
        assert_eq!(remade.path(), real);
        assert!(folder.is_dir(), "it makes the folder again");

        let (events, second_heard) = crate::host::events();
        let taking = folder.clone();
        thread::spawn(move || take(&taking, &events.to_loop()));
        assert!(
            matches!(
                second_heard.wait("a second lune waits behind the remade lock"),
                Event::Peers(Heard::Peering(_))
            ),
            "remaking the folder keeps single-holder exclusion"
        );
        drop(held);
        assert!(matches!(
            second_heard.wait("the second lune takes the lock once released"),
            Event::Peers(Heard::Holding(Held::Folder(_, _)))
        ));

        let open = || {
            fs::set_permissions(&folder, Permissions::from_mode(0o755)).expect("it opens");
        };
        let refused = held_after_waiting(&folder, open);
        assert!(
            matches!(
                &refused,
                Held::Refused {
                    lock: Some(_),
                    refusal: folder::Refusal::Open(path),
                } if path == &folder
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn a_symlink_lock_is_refused_without_following_or_spinning() {
        let root = tempfile::tempdir().expect("a folder");
        let folder = root.path().join("lune");
        let made = folder::make(&folder).expect("a folder");
        let target = root.path().join("outside");
        std::os::unix::fs::symlink(&target, made.path().join(LOCK)).expect("a symlink");

        let (events, _heard) = crate::host::events();
        let result = take(&folder, &events.to_loop());
        assert!(result.is_err(), "a symlink lock is refused");
        assert!(
            !target.exists(),
            "refusing a symlink lock does not create its target"
        );
    }

    #[test]
    fn a_retry_failure_after_peering_still_delivers_holding_refusal() {
        let root = tempfile::tempdir().expect("a folder");
        let folder = root.path().join("lune");
        let replaced_with_dir = || {
            let lock = folder.join(LOCK);
            fs::remove_file(&lock).expect("lock removed");
            fs::create_dir(&lock).expect("directory replaces lock");
        };
        let refused = held_after_waiting(&folder, replaced_with_dir);
        assert!(
            matches!(
                &refused,
                Held::Refused {
                    lock: None,
                    refusal: folder::Refusal::Io(path, _),
                } if path.ends_with(LOCK)
            ),
            "{refused:?}"
        );
    }

    #[cfg(feature = "voice")]
    #[test]
    fn the_lune_that_holds_the_voice_lock_knows_you_dictate_in_another_until_it_goes() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(VOICE_SOCKET);
        let (clicks, _clicked) = crate::host::events();
        let mut reaching = VoiceReaching::to(voiced(), socket.clone(), clicks.to_loop());
        reaching.dictating(true);
        let (events, heard) = crate::host::events();
        listen_voice(voiced(), &socket, events.to_loop()).expect("it listens");

        let mut peers = VoicePeers::default();
        assert!(!peers.dictating());
        hear_voice_until(&heard, &mut peers, VoicePeers::dictating);
        reaching.dictating(false);
        hear_voice_until(&heard, &mut peers, |peers| !peers.dictating());
        reaching.dictating(true);
        hear_voice_until(&heard, &mut peers, VoicePeers::dictating);
        drop(reaching);
        hear_voice_until(&heard, &mut peers, |peers| !peers.dictating());
        assert!(peers.peers.is_empty());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_lune_that_comes_to_hold_the_voice_lock_is_told_you_dictate_in_another() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(VOICE_SOCKET);
        let (clicks, _clicked) = crate::host::events();
        let mut reaching = VoiceReaching::to(voiced(), socket.clone(), clicks.to_loop());
        let first = UnixListener::bind(&socket).expect("it listens");
        let (stream, _) = first.accept().expect("the other comes");
        reaching.dictating(true);
        assert!(
            lines(stream, ToVoiceHolder::decoder())
                .any(|line| line == ToVoiceHolder::Dictating(true))
        );
        drop(first);

        let (events, heard) = crate::host::events();
        listen_voice(voiced(), &socket, events.to_loop()).expect("another listens");
        let mut second = VoicePeers::default();
        hear_voice_until(&heard, &mut second, VoicePeers::dictating);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn holding_the_alerts_lock_does_not_block_the_voice_lock() {
        let root = tempfile::tempdir().expect("a folder");
        let folder = root.path().join("lune");
        let alerts = File::create(folder::make(&folder).expect("a folder").path().join(LOCK))
            .expect("an alerts lock");
        alerts.try_lock().expect("alerts lock is held");

        let (events, heard) = crate::host::events();
        take_voice(voiced(), &folder, &events.to_loop()).expect("voice lock succeeds");
        let event = heard.wait("it holds the voice lock");
        assert!(
            matches!(
                event,
                Event::VoicePeers(VoiceHeard::Holding(_, Held::Folder(_, _)))
            ),
            "holding alerts.lock must not block acquiring voice.lock"
        );
    }

    #[test]
    fn the_tray_tells_the_holder_where_to_go() {
        let folder = tempfile::tempdir().expect("a folder");
        assert!(go(folder.path(), &going(None, None)).is_err());
        let (events, heard) = crate::host::events();
        listen(&folder.path().join(SOCKET), events.to_loop()).expect("it listens");
        let far = going(Some(9), Some("me@my-vps"));
        go(folder.path(), &far).expect("it is told");
        let gone = heard.wait_first(Patience::begun(), "where to go", |event| match event {
            Event::Goes(going) => Some(going),
            _ => None,
        });
        assert_eq!(gone, far);
    }

    #[test]
    fn a_click_told_on_the_socket_is_the_click_of_its_agent() {
        let folder = tempfile::tempdir().expect("a folder");
        let socket = folder.path().join(SOCKET);
        let (events, heard) = crate::host::events();
        listen(&socket, events.to_loop()).expect("it listens");
        assert!(tell(&socket, "lune-x").is_err());
        UnixStream::connect(&socket)
            .unwrap()
            .write_all(b"clicked other-41\n")
            .unwrap();
        tell(&socket, &group(&far(41))).expect("it is told");
        assert_eq!(clicked(&heard), far(41));
        never("a second click is heard", || {
            heard.try_recv().ok().and_then(a_click)
        });
    }
}

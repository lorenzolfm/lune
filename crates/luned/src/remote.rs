use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead as _, BufReader, ErrorKind, PipeWriter, Read as _};
use std::iter;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_protocol::agent_status::AgentStatus;
use lune_protocol::clock::{ClockOffset, ClockSkew};
use lune_protocol::git::ParsedGitStatuses;
use lune_protocol::github::{ParsedIssues, ParsedPullRequests};
use lune_protocol::watch::{LocalVersion, VersionedLocalHost, WatchedLocalAfter};
use tokio::sync::Semaphore;
use tokio::sync::mpsc as wakes;
use tokio::sync::oneshot;
use tokio::sync::watch::{self as latest, Receiver};
use tonic::Status;

use crate::api;
use crate::api::remote::{self, unreached};
use crate::client::{self, Unbridged};
use crate::core::Command;
use crate::log::{self, causes};
use crate::watch::{self, Troubles};
use crate::{program, release, state, tasks};

pub const FILE: &str = "hosts";

pub const HOSTS_MAX: usize = 16;

pub const THIS_MACHINE: &str = "it is this machine, which lune lists first";

pub const HELD_MAX: usize = 12;

const AGAIN_MAX: Duration = Duration::from_secs(30);

const WATCH_PACE: Duration = Duration::from_millis(250);

const _: () = assert!(WATCH_PACE.as_millis() < crate::daemon::WATCH.as_millis());

const SAID_MAX: u64 = 4096;

const SAID_LINES_MAX: usize = 1024;

const HEARD_BEFORE: Duration = Duration::from_secs(1);

const HEARD_LAST: Duration = Duration::from_secs(2);

const _: () = assert!(HOSTS_MAX > 0);
const _: () = assert!(HELD_MAX > 0);
const _: () = assert!(!AGAIN_MAX.is_zero());
const _: () = assert!(!WATCH_PACE.is_zero());
const _: () = assert!(SAID_MAX > 0);
const _: () = assert!(SAID_LINES_MAX > 0);
const _: () = assert!(HEARD_LAST.as_millis() > HEARD_BEFORE.as_millis());

const SSH_SAID_CHARS_MAX: usize = 240;

const SHARED_FOR: u32 = 60;

const CLOSE_SHARED: Duration = Duration::from_secs(2);

const ALIVE_EVERY: u32 = 5;
const ALIVE_MISSES: u32 = 2;
const CONNECT_SECS: u32 = 10;

const SSH_LIVENESS_ARGS: usize = 6;
const SSH_SHARING_ARGS: usize = 6;

const _: () = assert!(SHARED_FOR > 0);
const _: () = assert!(!CLOSE_SHARED.is_zero());
const _: () = assert!(CLOSE_SHARED.as_secs() < client::REACH.as_secs());
const _: () = assert!(ALIVE_EVERY > 0);
const _: () = assert!(ALIVE_MISSES > 0);
const _: () = assert!(CONNECT_SECS > 0);
const _: () = assert!((CONNECT_SECS as u64) < client::REACH.as_secs());
const _: () = assert!((ALIVE_EVERY as u64) * (ALIVE_MISSES as u64) < client::REACH.as_secs());

const SOCKET_PATH_MAX: usize = 103;

const SOCKET_MAKING: usize = 17;

mod sealed {
    use std::collections::HashSet;
    use std::ffi::{OsStr, OsString};
    use std::fmt;
    use std::net::IpAddr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::str::FromStr;

    use tonic::{Code, Status};

    use super::{HOSTS_MAX, Line, SOCKET_MAKING, SOCKET_PATH_MAX, misread, node};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct ControlSocket {
        path: PathBuf,
    }

    impl ControlSocket {
        pub(super) fn for_destination(folder: &Path, destination: &Destination) -> Option<Self> {
            assert_ne!(destination.as_str(), "");
            if !folder.is_absolute() {
                return None;
            }
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in destination.as_str().bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            let name = format!("/ssh-{hash:016x}");
            let folder_bytes = folder.as_os_str().as_bytes();
            let path_len = folder_bytes.len().saturating_add(name.len());
            let too_long = path_len.saturating_add(SOCKET_MAKING) > SOCKET_PATH_MAX;
            if too_long || folder_bytes.iter().copied().any(misread) {
                return None;
            }
            assert!(path_len + SOCKET_MAKING <= SOCKET_PATH_MAX);
            let mut raw = Vec::with_capacity(path_len);
            raw.extend_from_slice(folder_bytes);
            raw.extend_from_slice(name.as_bytes());
            let path = PathBuf::from(OsStr::from_bytes(&raw));
            assert!(path.is_absolute());
            assert_eq!(path.as_os_str().as_bytes().len(), path_len);
            Some(Self { path })
        }

        pub(super) fn path(&self) -> &Path {
            assert!(self.path.is_absolute());
            &self.path
        }

        pub(super) fn control_path_option(&self) -> OsString {
            let raw = self.path.as_os_str().as_bytes();
            assert!(raw.len() + SOCKET_MAKING <= SOCKET_PATH_MAX);
            let prefix = b"ControlPath=";
            let mut option = Vec::with_capacity(prefix.len() + raw.len());
            option.extend_from_slice(prefix);
            for &byte in raw {
                option.extend_from_slice(if byte == b'%' {
                    b"%%"
                } else {
                    std::slice::from_ref(&byte)
                });
            }
            assert!(option.starts_with(prefix));
            OsStr::from_bytes(&option).to_owned()
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Destination(String);

    impl Destination {
        #[must_use]
        pub fn as_str(&self) -> &str {
            &self.0
        }

        #[must_use]
        pub fn said(&self, status: &Status) -> String {
            match status.code() {
                Code::Unimplemented if status.message().is_empty() => {
                    format!("{self}: its luned, or this one, is older than what lune asked of it")
                }
                _ if status.message().is_empty() => format!("{self}: luned: {}", status.code()),
                _ => format!("{self}: {}", status.message()),
            }
        }

        #[must_use]
        pub fn is_here(&self) -> bool {
            self.is_on(&node())
        }

        pub(super) fn is_on(&self, node: &str) -> bool {
            let host = self.host();
            let host = host.strip_suffix('.').unwrap_or(host);
            let short = node.split('.').next().unwrap_or_default();
            let named = |name: &str| !name.is_empty() && host.eq_ignore_ascii_case(name);
            let last = host.rsplit('.').next().unwrap_or_default();
            let loopback = host.parse::<IpAddr>().is_ok_and(|address| {
                let address = address.to_canonical();
                address.is_loopback() || address.is_unspecified()
            });
            named(node) || named(short) || last.eq_ignore_ascii_case("localhost") || loopback
        }

        fn host(&self) -> &str {
            lune_protocol::machine::host_of(&self.0)
        }
    }

    impl FromStr for Destination {
        type Err = String;

        fn from_str(text: &str) -> Result<Destination, String> {
            let text = text.trim();
            if text.is_empty() {
                return Err("a destination is not blank".to_owned());
            }
            if text.starts_with('-') {
                return Err(format!(
                    "{text:?} is led by a '-', which ssh would take for an option"
                ));
            }
            if text
                .chars()
                .any(|char| char.is_whitespace() || char.is_control())
            {
                return Err(format!("{text:?} is more than one word"));
            }
            Ok(Destination(text.to_owned()))
        }
    }

    impl fmt::Display for Destination {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Named {
        lines: Vec<Line>,
        unread: u32,
    }

    impl Named {
        pub fn new(lines: Vec<Line>, unread: u32) -> Result<Self, &'static str> {
            if lines.len() > HOSTS_MAX {
                return Err("too many machines named");
            }
            let mut unique = HashSet::with_capacity(lines.len());
            if !lines.iter().all(|line| unique.insert(line.destination())) {
                return Err("a machine is named twice");
            }
            Ok(Self { lines, unread })
        }

        #[must_use]
        pub fn unread(unread: u32) -> Self {
            Self {
                lines: Vec::new(),
                unread,
            }
        }

        #[must_use]
        pub fn with_unread(&self, unread: u32) -> Self {
            Self {
                lines: self.lines.clone(),
                unread,
            }
        }

        #[must_use]
        pub fn lines(&self) -> &[Line] {
            &self.lines
        }

        #[cfg(test)]
        pub(super) fn unread_count(&self) -> u32 {
            self.unread
        }

        pub(crate) fn into_parts(self) -> (Vec<Line>, u32) {
            (self.lines, self.unread)
        }

        pub(super) fn far(&self) -> impl Iterator<Item = &Destination> {
            self.lines.iter().filter_map(|line| match line {
                Line::Far(destination) => Some(destination),
                Line::Here(_) => None,
            })
        }
    }
}

use sealed::ControlSocket;
pub use sealed::{Destination, Named};

#[must_use]
pub fn told_by(on: Option<&Destination>, why: &str) -> String {
    match on {
        Some(on) => format!("{on}: {why}"),
        None => why.to_owned(),
    }
}

#[must_use]
pub fn said_by(on: Option<&Destination>, status: &Status) -> String {
    match (on, status.code()) {
        (Some(on), _) => on.said(status),
        (None, code) if status.message().is_empty() => format!("luned: {code}"),
        (None, _) => status.message().to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Far(Destination),
    Here(Destination),
}

impl Line {
    fn of(destination: Destination, node: &str) -> Line {
        if destination.is_on(node) {
            Line::Here(destination)
        } else {
            Line::Far(destination)
        }
    }

    #[must_use]
    pub fn destination(&self) -> &Destination {
        match self {
            Line::Far(destination) | Line::Here(destination) => destination,
        }
    }
}

fn node() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

pub enum Reached {
    Reaching,
    Host(Box<remote::Host>),
    Unreached {
        since: SystemTime,
        failed: Failed,
        projects: Option<api::Projects>,
    },
}

impl Reached {
    pub fn into_api(self, destination: &Destination) -> api::Remote {
        let reached = match self {
            Reached::Reaching => remote::Reached::Reaching(()),
            Reached::Host(host) => remote::Reached::Host(*host),
            Reached::Unreached {
                since,
                failed,
                projects,
            } => {
                let (stopped, ssh_said) = failed.stopped.to_api();
                remote::Reached::Unreached(remote::Unreached {
                    since: Some(since.into()),
                    why: failed.why,
                    stopped: Some(stopped),
                    projects,
                    ssh_said,
                })
            }
        };
        let remote = api::Remote {
            destination: destination.as_str().to_owned(),
            reached: Some(reached),
        };
        assert!(remote.reached.is_some());
        remote
    }
}

#[derive(Default)]
pub struct Bridges(Mutex<HashMap<Destination, Bridge>>);

struct Bridge {
    watch: u64,
    daemon: latest::Sender<Kept>,
    synced: latest::Sender<Option<LocalVersion>>,
    wake: wakes::Sender<()>,
    held: Arc<Semaphore>,
}

#[expect(
    clippy::large_enum_variant,
    reason = "one is kept per machine, and the client it holds is the point of it"
)]
enum Kept {
    None,
    Coming,
    Daemon {
        daemon: client::Daemon,
        packed_frames: client::DaemonFrames,
    },
}

pub struct Bridging {
    pub daemon: client::Daemon,
    pub packed_frames: client::DaemonFrames,
    pub held: Arc<Semaphore>,
}

fn wake_bridge(wake: &wakes::Sender<()>) {
    match wake.try_send(()) {
        Ok(())
        | Err(wakes::error::TrySendError::Full(()) | wakes::error::TrySendError::Closed(())) => {}
    }
}

impl Bridges {
    #[must_use]
    pub fn has_destination(&self, destination: &Destination) -> bool {
        locked(&self.0).contains_key(destination)
    }

    pub fn retain_destinations(&self, kept: &HashSet<Destination>) {
        locked(&self.0).retain(|destination, _| kept.contains(destination));
    }

    pub async fn to(&self, destination: &Destination) -> Option<Bridging> {
        let (mut kept, held) = {
            let bridges = locked(&self.0);
            let bridge = bridges.get(destination)?;
            if matches!(*bridge.daemon.borrow(), Kept::None) {
                wake_bridge(&bridge.wake);
            }
            (bridge.daemon.subscribe(), Arc::clone(&bridge.held))
        };
        let kept = kept
            .wait_for(|kept| !matches!(kept, Kept::Coming))
            .await
            .ok()?;
        match &*kept {
            Kept::Daemon {
                daemon,
                packed_frames,
            } => Some(Bridging {
                daemon: daemon.clone(),
                packed_frames: packed_frames.clone(),
                held,
            }),
            Kept::None | Kept::Coming => None,
        }
    }

    pub async fn wait_synced(
        &self,
        destination: &Destination,
        target: LocalVersion,
        wait: Duration,
    ) -> bool {
        assert!(!wait.is_zero());
        let reached = |seen: &Option<LocalVersion>| {
            seen.is_some_and(|seen| seen.pid() == target.pid() && seen.seq() >= target.seq())
        };
        let mut synced = {
            let bridges = locked(&self.0);
            let Some(bridge) = bridges.get(destination) else {
                return false;
            };
            let synced = bridge.synced.subscribe();
            if reached(&synced.borrow()) {
                return true;
            }
            if matches!(*bridge.daemon.borrow(), Kept::None) {
                wake_bridge(&bridge.wake);
            }
            synced
        };
        tokio::time::timeout(wait, synced.wait_for(reached))
            .await
            .is_ok_and(|result| result.is_ok())
    }
}

#[cfg(test)]
pub(crate) struct TestBridge(Bridged);

#[cfg(test)]
impl TestBridge {
    pub(crate) fn new(bridges: Arc<Bridges>, destination: Destination) -> Self {
        Self(Bridged::new(bridges, destination, 1))
    }

    pub(crate) fn synced(&self, version: Option<LocalVersion>) {
        self.0.synced(version);
    }

    pub(crate) fn connected(&self, daemon: client::Daemon, packed_frames: client::DaemonFrames) {
        self.0.keep(Kept::Daemon {
            daemon,
            packed_frames,
        });
    }
}

struct Bridged {
    bridges: Arc<Bridges>,
    destination: Destination,
    watch: u64,
    woken: wakes::Receiver<()>,
}

impl Bridged {
    fn new(bridges: Arc<Bridges>, destination: Destination, watch: u64) -> Self {
        let (wake, woken) = wakes::channel(1);
        let (daemon, synced, held) = (
            latest::Sender::new(Kept::None),
            latest::Sender::new(None),
            Arc::new(Semaphore::new(HELD_MAX)),
        );
        let bridge = Bridge {
            watch,
            daemon,
            synced,
            wake,
            held,
        };
        locked(&bridges.0).insert(destination.clone(), bridge);
        Bridged {
            bridges,
            destination,
            watch,
            woken,
        }
    }

    fn own<'a>(&self, bridges: &'a mut HashMap<Destination, Bridge>) -> Option<&'a mut Bridge> {
        bridges
            .get_mut(&self.destination)
            .filter(|bridge| bridge.watch == self.watch)
    }

    fn agree(&self, seen: &Seen) {
        let kept = match seen {
            Seen::Following(FollowingSeen::Answered {
                daemon,
                packed_frames,
                ..
            }) => Kept::Daemon {
                daemon: daemon.clone(),
                packed_frames: packed_frames.clone(),
            },
            Seen::Following(FollowingSeen::Broke { .. }) | Seen::Initial(_) => Kept::None,
        };
        self.keep(kept);
    }

    fn synced(&self, version: Option<LocalVersion>) {
        if let Some(bridge) = self.own(&mut locked(&self.bridges.0)) {
            bridge.synced.send_replace(version);
        }
    }

    fn coming(&self) {
        self.keep(Kept::Coming);
    }

    fn keep(&self, kept: Kept) {
        if let Some(bridge) = self.own(&mut locked(&self.bridges.0)) {
            bridge.daemon.send_replace(kept);
        }
    }

    async fn waits(&mut self, wait: Duration) {
        let until = tokio::time::Instant::now() + wait;
        if let Ok(Some(())) = tokio::time::timeout_at(until, self.woken.recv()).await {
            return;
        }
        tokio::time::sleep_until(until).await;
    }

    fn awake(&mut self) {
        match self.woken.try_recv() {
            Ok(())
            | Err(wakes::error::TryRecvError::Empty | wakes::error::TryRecvError::Disconnected) => {
            }
        }
    }
}

impl Drop for Bridged {
    fn drop(&mut self) {
        let mut bridges = locked(&self.bridges.0);
        if self.own(&mut bridges).is_some() {
            bridges.remove(&self.destination);
        }
    }
}

#[must_use]
pub fn ssh_liveness() -> [String; SSH_LIVENESS_ARGS] {
    [
        "-o".to_owned(),
        format!("ServerAliveInterval={ALIVE_EVERY}"),
        "-o".to_owned(),
        format!("ServerAliveCountMax={ALIVE_MISSES}"),
        "-o".to_owned(),
        format!("ConnectTimeout={CONNECT_SECS}"),
    ]
}

#[must_use]
pub fn sharing(folder: &Path, destination: &Destination) -> Vec<OsString> {
    let mut args = Vec::with_capacity(SSH_LIVENESS_ARGS + SSH_SHARING_ARGS);
    args.extend(ssh_liveness().into_iter().map(OsString::from));
    let Some(socket) = ControlSocket::for_destination(folder, destination) else {
        assert_eq!(args.len(), SSH_LIVENESS_ARGS);
        return args;
    };
    let options = [
        OsString::from("ControlMaster=auto"),
        socket.control_path_option(),
        OsString::from(format!("ControlPersist={SHARED_FOR}")),
    ];
    args.extend(
        options
            .into_iter()
            .flat_map(|option| [OsString::from("-o"), option]),
    );
    assert_eq!(args.len(), SSH_LIVENESS_ARGS + SSH_SHARING_ARGS);
    args
}

async fn close_shared(folder: &Path, destination: &Destination) {
    assert_ne!(destination.as_str(), "");
    let Some(socket) = ControlSocket::for_destination(folder, destination) else {
        return;
    };
    match fs::symlink_metadata(socket.path()) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(error) => {
            log::say(&format!(
                "{destination}: could not inspect stale ssh control socket: {error}"
            ));
            return;
        }
    }
    let mut command = tokio::process::Command::new("ssh");
    command
        .args(["-F", "/dev/null", "-O", "exit", "-o", "BatchMode=yes", "-o"])
        .arg(socket.control_path_option())
        .arg(destination.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match program::spawn_tokio(&mut command) {
        Ok(mut child) => match tokio::time::timeout(CLOSE_SHARED, child.wait()).await {
            Ok(Ok(_status)) => {}
            Ok(Err(error)) => log::say(&format!(
                "{destination}: failed waiting for ssh control master exit: {error}"
            )),
            Err(_) => {
                log::say(&format!(
                    "{destination}: ssh control master did not exit within {}s, forcing socket cleanup",
                    CLOSE_SHARED.as_secs()
                ));
                if let Err(error) = child.kill().await {
                    log::say(&format!(
                        "{destination}: could not kill hung ssh control master teardown: {error}"
                    ));
                }
            }
        },
        Err(error) => log::say(&format!(
            "{destination}: could not run ssh to close stale control master: {error}"
        )),
    }
    match fs::remove_file(socket.path()) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => log::say(&format!(
            "{destination}: could not remove stale ssh control socket: {error}"
        )),
    }
    assert!(socket.path().is_absolute());
}

fn misread(byte: u8) -> bool {
    byte == b' ' || byte.is_ascii_control() || matches!(byte, b'\'' | b'"' | b'\\')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    why: String,
    stopped: Stopped,
}

impl Failed {
    fn of(why: String, stopped: Stopped) -> Self {
        Failed { why, stopped }
    }

    pub(crate) fn lost(why: String) -> Self {
        Failed::of(why, Stopped::Lost)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stopped {
    Unbridged(Ssh, Option<SshSaid>),
    Lost,
    Incompatible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ssh {
    Unstarted,
    Ended(Option<i32>),
    Said,
    Silent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SshSaid(String);

impl Stopped {
    fn of(error: &(dyn Error + 'static)) -> Stopped {
        let mut sources = iter::successors(Some(error), |&error| error.source());
        let ssh = match sources.find_map(|error| error.downcast_ref::<Unbridged>()) {
            Some(Unbridged::Io(_)) => Ssh::Unstarted,
            Some(Unbridged::Ended(ended)) => Ssh::Ended(ended.code()),
            Some(Unbridged::Said(_)) => Ssh::Said,
            Some(Unbridged::Silent) => Ssh::Silent,
            None => return Stopped::Lost,
        };
        Stopped::Unbridged(ssh, None)
    }

    fn closes_shared(&self) -> bool {
        match self {
            Stopped::Lost | Stopped::Unbridged(..) => true,
            Stopped::Incompatible => false,
        }
    }

    fn to_api(&self) -> (unreached::Stopped, Option<String>) {
        match self {
            Stopped::Unbridged(ssh, said) => {
                (ssh.to_api(), said.as_ref().map(|said| said.0.clone()))
            }
            Stopped::Lost => (unreached::Stopped::Lost(()), None),
            Stopped::Incompatible => (unreached::Stopped::Incompatible(()), None),
        }
    }
}

impl Ssh {
    fn to_api(self) -> unreached::Stopped {
        match self {
            Ssh::Unstarted => unreached::Stopped::Unstarted(()),
            Ssh::Ended(code) => unreached::Stopped::Ended(unreached::Ended { code }),
            Ssh::Said => unreached::Stopped::Said(()),
            Ssh::Silent => unreached::Stopped::Silent(()),
        }
    }
}

impl SshSaid {
    fn of(line: &str) -> Option<SshSaid> {
        let mut kept = line.chars().filter(|char| !char.is_control());
        let mut said: String = kept.by_ref().take(SSH_SAID_CHARS_MAX).collect();
        if said.is_empty() {
            return None;
        }
        if kept.next().is_some() {
            said.pop();
            said.push('…');
        }
        assert!(
            said.chars().count() <= SSH_SAID_CHARS_MAX,
            "{said:?} is past the bound"
        );
        Some(SshSaid(said))
    }
}

fn unreached(error: &(dyn Error + 'static)) -> Failed {
    Failed::of(causes(error), Stopped::of(error))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Standing {
    #[default]
    Idle,
    Kept,
    Window,
}

impl Standing {
    #[must_use]
    pub fn of(active: bool, window: bool) -> Self {
        if window {
            Standing::Window
        } else if active {
            Standing::Kept
        } else {
            Standing::Idle
        }
    }

    pub fn parse_api(said: i32) -> Result<Self, &'static str> {
        match api::DaemonStanding::try_from(said) {
            Ok(api::DaemonStanding::Idle) => Ok(Standing::Idle),
            Ok(api::DaemonStanding::Kept) => Ok(Standing::Kept),
            Ok(api::DaemonStanding::Window) => Ok(Standing::Window),
            Ok(api::DaemonStanding::Unspecified) | Err(_) => Err("unknown daemon standing"),
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::DaemonStanding {
        match self {
            Standing::Idle => api::DaemonStanding::Idle,
            Standing::Kept => api::DaemonStanding::Kept,
            Standing::Window => api::DaemonStanding::Window,
        }
    }

    #[must_use]
    pub fn question(self, after: Option<LocalVersion>) -> api::WatchLocalChangesRequest {
        api::WatchLocalChangesRequest {
            after: after.map(LocalVersion::to_api),
            standing: self.to_api().into(),
        }
    }
}

pub fn follow(
    core: SyncSender<Command>,
    standing: Receiver<Standing>,
    sweep: Duration,
    folder: PathBuf,
    bridges: Arc<Bridges>,
    forwards: Arc<crate::forwards::Forwards>,
) -> io::Result<()> {
    let file = match state::path(FILE) {
        Ok(file) => file,
        Err(unset) => {
            log::say(&format!("no other machine is watched: {unset}"));
            core.send(Command::Hosts(Named::unread(1)))
                .map_err(|_| io::Error::other("core stopped before hearing hosts"))?;
            return Ok(());
        }
    };
    let dir = file
        .parent()
        .expect("a file in lune's state folder")
        .to_owned();
    let mut troubles = Troubles::default();
    let read = move || {
        let named = named(&file, &mut troubles);
        troubles.done();
        let retry = named.is_none();
        (named, retry)
    };
    let mut told = Named::default();
    let mut watched: Vec<(Destination, tasks::AbortOnDrop<()>)> = Vec::new();
    let mut begun: u64 = 0;
    let tell = move |named: Option<Named>| {
        let named = match named {
            Some(named) => named,
            None => told.with_unread(1),
        };
        if named != told {
            if core.send(Command::Hosts(named.clone())).is_err() {
                return false;
            }
            let kept: HashSet<Destination> = named.far().cloned().collect();
            bridges.retain_destinations(&kept);
            forwards.retain_destinations(&kept);
            watched.retain(|(destination, _)| kept.contains(destination));
            told = named;
        }
        for destination in told.far() {
            if watched.iter().any(|(watched, _)| watched == destination) {
                continue;
            }
            let bridges = Arc::clone(&bridges);
            begun += 1;
            let daemon = Bridged::new(bridges, destination.clone(), begun);
            let ends = watch(daemon, core.clone(), standing.clone(), folder.clone());
            watched.push((destination.clone(), ends));
        }
        assert!(watched.len() <= HOSTS_MAX);
        true
    };
    watch::watch_ending(
        "hosts",
        watch::Target::Files {
            dir,
            names: &[FILE],
        },
        None,
        watch::Rests::sweeping(sweep),
        read,
        |_| Vec::new(),
        tell,
    )
}

fn named(path: &Path, troubles: &mut Troubles) -> Option<Named> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(Named::default()),
        Err(error) => {
            troubles.say(format!("{}: {error}", path.display()));
            return None;
        }
    };
    Some(named_by(&text, |what| {
        troubles.say(format!("{}: {what}", path.display()));
    }))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub lines: Vec<Line>,
    pub unread: Vec<String>,
}

#[must_use]
pub fn parsed(text: &str) -> Parsed {
    parsed_on(text, &node())
}

fn parsed_on(text: &str, node: &str) -> Parsed {
    let mut seen = HashSet::new();
    let mut parsed = Parsed::default();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match line.parse::<Destination>() {
            Ok(destination) if seen.insert(destination.clone()) => {
                parsed.lines.push(Line::of(destination, node));
            }
            Ok(_) => {}
            Err(why) => parsed.unread.push(why),
        }
    }
    parsed
}

pub fn named_by(text: &str, mut trouble: impl FnMut(String)) -> Named {
    let Parsed { mut lines, unread } = parsed(text);
    let mut unread_count: u32 = 0;
    for why in unread {
        trouble(format!("{why}, and is left out"));
        unread_count = unread_count.saturating_add(1);
    }
    if lines.len() > HOSTS_MAX {
        let past = lines
            .drain(HOSTS_MAX..)
            .map(|line| line.destination().to_string());
        let past: Vec<String> = past.collect();
        let many = u32::try_from(past.len()).unwrap_or(u32::MAX);
        unread_count = unread_count.saturating_add(many);
        let past = past.join(", ");
        trouble(format!(
            "{past} are left out, as the daemon watches {HOSTS_MAX} at the most"
        ));
    }
    let named = Named::new(lines, unread_count).expect("parsed lines are unique and bounded");
    for line in named.lines() {
        if let Line::Here(destination) = line {
            trouble(format!(
                "{destination}: {THIS_MACHINE}, so no ssh runs to it"
            ));
        }
    }
    named
}

fn watch(
    bridged: Bridged,
    core: SyncSender<Command>,
    standing: Receiver<Standing>,
    folder: PathBuf,
) -> tasks::AbortOnDrop<()> {
    let tasks = tasks::shared();
    tasks::AbortOnDrop::new(tasks.spawn(watched(bridged, core, standing, folder)))
}

async fn watched(
    mut bridged: Bridged,
    core: SyncSender<Command>,
    mut standing: Receiver<Standing>,
    folder: PathBuf,
) {
    let destination = bridged.destination.clone();
    let mut seen = Seen::Initial(InitialSeen::Reaching {
        since: SystemTime::now(),
    });
    let mut anomalies = Troubles::default();
    let mut clock = ClockSkew::new();
    let said = Arc::default();
    let _endless: Infallible = loop {
        let current = {
            let Ok(standing) = standing
                .wait_for(|standing| *standing != Standing::Idle)
                .await
            else {
                return;
            };
            *standing
        };
        bridged.awake();
        let asked_at = tokio::time::Instant::now();
        let (version, host) = match seen {
            before @ (Seen::Initial(_) | Seen::Following(FollowingSeen::Broke { .. })) => {
                let reconnecting = matches!(before, Seen::Following(_));
                let question = current.question(None);
                match snapshot(&bridged, reconnecting, question, &said, &folder).await {
                    Ok((daemon, packed_frames, local)) => {
                        if let Seen::Initial(InitialSeen::Unreached { since, .. }) = &before {
                            let unreached_for = since.elapsed().unwrap_or_default().as_secs();
                            log::say(&format!(
                                "{destination}: reached, after {unreached_for}s unreached"
                            ));
                        }
                        let (version, host) = received(
                            &destination,
                            local,
                            SystemTime::now(),
                            &mut clock,
                            &mut anomalies,
                        );
                        seen = Seen::Following(FollowingSeen::Answered {
                            daemon,
                            packed_frames,
                            after: version,
                            at: SystemTime::now(),
                            projects: host.projects.clone(),
                            reconnect: if reconnecting {
                                Reconnect::BacksOff
                            } else {
                                Reconnect::AtOnce
                            },
                        });
                        bridged.agree(&seen);
                        (version, host)
                    }
                    Err(failed) => {
                        let Some(next) = handle_failure(
                            &destination,
                            &folder,
                            before,
                            failed,
                            &mut bridged,
                            &core,
                        )
                        .await
                        else {
                            return;
                        };
                        seen = next;
                        continue;
                    }
                }
            }
            Seen::Following(FollowingSeen::Answered {
                mut daemon,
                packed_frames,
                after,
                at,
                projects,
                reconnect,
            }) => {
                let question = current.question(Some(after));
                match ask_watch(&mut daemon, question, |response| response.read_after(after)).await
                {
                    Ok(WatchedLocalAfter::Unchanged) => {
                        seen = Seen::Following(FollowingSeen::Answered {
                            daemon,
                            packed_frames,
                            after,
                            at: SystemTime::now(),
                            projects,
                            reconnect: Reconnect::AtOnce,
                        });
                        bridged.agree(&seen);
                        tokio::time::sleep_until(asked_at + WATCH_PACE).await;
                        continue;
                    }
                    Ok(WatchedLocalAfter::Host(local)) => {
                        let (version, host) = received(
                            &destination,
                            local,
                            SystemTime::now(),
                            &mut clock,
                            &mut anomalies,
                        );
                        let told_already = after == version;
                        seen = Seen::Following(FollowingSeen::Answered {
                            daemon,
                            packed_frames,
                            after: version,
                            at: SystemTime::now(),
                            projects: host.projects.clone(),
                            reconnect: Reconnect::AtOnce,
                        });
                        bridged.agree(&seen);
                        if told_already {
                            tokio::time::sleep_until(asked_at + WATCH_PACE).await;
                            continue;
                        }
                        (version, host)
                    }
                    Err(failed) => {
                        let before = Seen::Following(FollowingSeen::Answered {
                            daemon,
                            packed_frames,
                            after,
                            at,
                            projects,
                            reconnect,
                        });
                        let Some(next) = handle_failure(
                            &destination,
                            &folder,
                            before,
                            failed,
                            &mut bridged,
                            &core,
                        )
                        .await
                        else {
                            return;
                        };
                        seen = next;
                        continue;
                    }
                }
            }
        };
        if !told(&core, &destination, Reached::Host(Box::new(host))).await {
            return;
        }
        bridged.synced(Some(version));
    };
}

fn received(
    destination: &Destination,
    local: VersionedLocalHost,
    local_now: SystemTime,
    clock: &mut ClockSkew,
    anomalies: &mut Troubles,
) -> (LocalVersion, api::remote::Host) {
    let (version, mut host, server_now) = local.into_parts_stamped();
    let offset = clock.observe(local_now, server_now);
    lune_protocol::program_status::bound_fair(
        &mut host.agents,
        |agent| Some(&mut agent.subagents),
        |subagent| prost::Message::encoded_len(subagent).saturating_add(16),
        lune_protocol::HOST_SUBAGENTS_BYTES_MAX,
    );
    sanitize_remote_host(destination, &mut host, offset, anomalies);
    (version, host)
}

fn sanitize_remote_host(
    destination: &Destination,
    host: &mut api::remote::Host,
    offset: ClockOffset,
    anomalies: &mut Troubles,
) {
    let parsed = ParsedPullRequests::of_api(&host.pull_requests);
    if let Some(why) = parsed.anomalies() {
        anomalies.say(format!("{destination}: {why}"));
        let mut clean: Vec<_> = parsed
            .by_dir
            .iter()
            .map(|(dir, pull)| ((*dir).to_owned(), pull.to_api(dir)))
            .collect();
        clean.sort_by(|(a, _), (b, _)| a.cmp(b));
        host.pull_requests = clean.into_iter().map(|(_, pull)| pull).collect();
    } else {
        #[expect(
            deprecated,
            reason = "strip obsolete fields before relaying remote snapshots"
        )]
        for pull in &mut host.pull_requests {
            pull.state = api::PullRequestState::Unspecified.into();
            pull.checks = None;
        }
    }
    let parsed = ParsedIssues::of_api(&host.issues);
    if let Some(why) = parsed.anomalies() {
        anomalies.say(format!("{destination}: {why}"));
        let mut clean: Vec<_> = parsed
            .by_dir
            .iter()
            .map(|(dir, issue)| ((*dir).to_owned(), issue.to_api(dir)))
            .collect();
        clean.sort_by(|(a, _), (b, _)| a.cmp(b));
        host.issues = clean.into_iter().map(|(_, issue)| issue).collect();
    } else {
        #[expect(
            deprecated,
            reason = "strip obsolete fields before relaying remote snapshots"
        )]
        for issue in &mut host.issues {
            issue.url = String::new();
            issue.state = api::IssueState::Unspecified.into();
        }
    }
    let parsed = ParsedGitStatuses::of_api(&host.git_statuses);
    if let Some(why) = parsed.anomalies() {
        anomalies.say(format!("{destination}: {why}"));
        let mut clean: Vec<_> = parsed
            .by_dir
            .iter()
            .map(|(dir, status)| ((*dir).to_owned(), status.to_api(dir)))
            .collect();
        clean.sort_by(|(a, _), (b, _)| a.cmp(b));
        host.git_statuses = clean.into_iter().map(|(_, status)| status).collect();
    }
    let mut normalized_telemetry = 0usize;
    for agent in &mut host.agents {
        let clean_status = AgentStatus::of_api(agent).to_api();
        agent.reported_status = clean_status;
        agent.status = None;
        agent.waiting_for = None;
        assert_eq!(agent.status, None);
        assert_eq!(agent.waiting_for, None);
        let Some(raw) = agent.telemetry.take() else {
            continue;
        };
        let clean = lune_protocol::telemetry::AgentTelemetry::of_api(&raw)
            .map(|telemetry| telemetry.to_api());
        if clean.as_ref() != Some(&raw) {
            normalized_telemetry += 1;
        }
        agent.telemetry = clean;
    }
    if normalized_telemetry > 0 {
        anomalies.say(format!(
            "{destination}: normalized telemetry on {normalized_telemetry} remote agent(s)"
        ));
    }
    if let Some(api::projects::Held::Kept(kept)) = host
        .projects
        .as_mut()
        .and_then(|projects| projects.held.as_mut())
    {
        let refused = canonicalize_terminals(&mut kept.projects);
        if refused > 0 {
            anomalies.say(format!(
                "{destination}: refused contradictory legacy fields of {refused} remote terminal(s)"
            ));
        }
    }
    offset.rebase_remote_host(host);
    anomalies.done();
}

fn canonicalize_terminals(projects: &mut [api::Project]) -> usize {
    projects
        .iter_mut()
        .filter_map(|project| project.holds.as_mut())
        .flat_map(|holds| match holds {
            api::project::Holds::Folder(own)
            | api::project::Holds::Scratch(own)
            | api::project::Holds::Visit(own) => std::slice::from_mut(own),
            api::project::Holds::Clone(clone) => clone.worktrees.as_mut_slice(),
        })
        .flat_map(|worktree| &mut worktree.terminals)
        .filter_map(|terminal| terminal.canonicalize().err())
        .count()
}

async fn handle_failure(
    destination: &Destination,
    folder: &Path,
    seen: Seen,
    failed: Failed,
    bridged: &mut Bridged,
    core: &SyncSender<Command>,
) -> Option<Seen> {
    let teardown = failed.stopped.closes_shared();
    let logged = match &seen {
        Seen::Initial(InitialSeen::Unreached { failed: logged, .. }) => logged.why == failed.why,
        Seen::Initial(InitialSeen::Reaching { .. }) | Seen::Following(_) => false,
    };
    let next = seen.failed(failed);
    if next.unreached().is_some() {
        bridged.synced(None);
    }
    if let Seen::Initial(InitialSeen::Unreached { failed, .. }) = &next
        && !logged
    {
        log::say(&format!("{destination}: unreached: {}", failed.why));
    }
    if let Some(reached) = next.unreached()
        && !told(core, destination, reached).await
    {
        return None;
    }
    bridged.agree(&next);
    if teardown {
        close_shared(folder, destination).await;
    }
    let wait = again(next.failures());
    assert!(wait <= AGAIN_MAX);
    bridged.waits(wait).await;
    Some(next)
}

#[expect(
    clippy::large_enum_variant,
    reason = "one is seen at a time per machine, and most carry its clients"
)]
enum Seen {
    Initial(InitialSeen),
    Following(FollowingSeen),
}

enum InitialSeen {
    Reaching {
        since: SystemTime,
    },
    Unreached {
        since: SystemTime,
        failures: NonZeroU32,
        failed: Failed,
        projects: Option<api::Projects>,
    },
}

#[expect(
    clippy::large_enum_variant,
    reason = "one is seen at a time per machine, and most carry its client"
)]
enum FollowingSeen {
    Answered {
        daemon: client::Daemon,
        packed_frames: client::DaemonFrames,
        after: LocalVersion,
        at: SystemTime,
        projects: Option<api::Projects>,
        reconnect: Reconnect,
    },
    Broke {
        at: SystemTime,
        failed: Failed,
        projects: Option<api::Projects>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reconnect {
    AtOnce,
    BacksOff,
}

impl Seen {
    fn failures(&self) -> u32 {
        match self {
            Seen::Initial(InitialSeen::Reaching { .. })
            | Seen::Following(FollowingSeen::Answered { .. }) => 0,
            Seen::Following(FollowingSeen::Broke { .. }) => 1,
            Seen::Initial(InitialSeen::Unreached { failures, .. }) => failures.get(),
        }
    }

    fn failed(self, failed: Failed) -> Seen {
        match self {
            Seen::Following(FollowingSeen::Answered {
                at,
                projects,
                reconnect: Reconnect::AtOnce,
                ..
            }) => Seen::Following(FollowingSeen::Broke {
                at,
                failed,
                projects,
            }),
            Seen::Initial(InitialSeen::Reaching { since }) => {
                Seen::Initial(InitialSeen::Unreached {
                    since,
                    failures: NonZeroU32::MIN,
                    failed,
                    projects: None,
                })
            }
            Seen::Following(
                FollowingSeen::Answered {
                    at: since,
                    projects,
                    reconnect: Reconnect::BacksOff,
                    ..
                }
                | FollowingSeen::Broke {
                    at: since,
                    projects,
                    ..
                },
            ) => {
                let failures = NonZeroU32::MIN.saturating_add(1);
                Seen::Initial(InitialSeen::Unreached {
                    since,
                    failures,
                    failed,
                    projects,
                })
            }
            Seen::Initial(InitialSeen::Unreached {
                since,
                failures,
                projects,
                ..
            }) => {
                let failures = failures.saturating_add(1);
                Seen::Initial(InitialSeen::Unreached {
                    since,
                    failures,
                    failed,
                    projects,
                })
            }
        }
    }

    fn unreached(&self) -> Option<Reached> {
        let (since, failed, projects) = match self {
            Seen::Initial(InitialSeen::Unreached {
                since,
                failed,
                projects,
                ..
            })
            | Seen::Following(FollowingSeen::Broke {
                at: since,
                failed,
                projects,
            }) => (*since, failed.clone(), projects.clone()),
            Seen::Initial(InitialSeen::Reaching { .. })
            | Seen::Following(FollowingSeen::Answered { .. }) => return None,
        };
        Some(Reached::Unreached {
            since,
            failed,
            projects,
        })
    }
}

async fn told(core: &SyncSender<Command>, destination: &Destination, reached: Reached) -> bool {
    let (answer, answered) = oneshot::channel();
    let command = Command::Remote {
        destination: destination.clone(),
        reached,
        answer,
    };
    if tokio::task::block_in_place(|| core.send(command)).is_err() {
        return false;
    }
    answered.await.is_ok()
}

async fn connect(
    bridged: &Bridged,
    reconnecting: bool,
    said: &Arc<Mutex<Said>>,
    folder: &Path,
) -> Result<(client::Daemon, client::DaemonFrames), Failed> {
    if reconnecting {
        bridged.coming();
    }
    let (daemon, packed_frames) = matched(&bridged.destination, said, folder).await?;
    if reconnecting {
        bridged.keep(Kept::Daemon {
            daemon: daemon.clone(),
            packed_frames: packed_frames.clone(),
        });
    }
    Ok((daemon, packed_frames))
}

async fn snapshot(
    bridged: &Bridged,
    reconnecting: bool,
    question: api::WatchLocalChangesRequest,
    said: &Arc<Mutex<Said>>,
    folder: &Path,
) -> Result<(client::Daemon, client::DaemonFrames, VersionedLocalHost), Failed> {
    assert!(question.after.is_none());
    let (mut daemon, packed_frames) = connect(bridged, reconnecting, said, folder).await?;
    let local = ask_watch(&mut daemon, question, api::WatchLocalResponse::read_host).await?;
    Ok((daemon, packed_frames, local))
}

async fn ask_watch<T>(
    daemon: &mut client::Daemon,
    question: api::WatchLocalChangesRequest,
    read: impl FnOnce(api::WatchLocalResponse) -> Result<T, &'static str>,
) -> Result<T, Failed> {
    let response = daemon
        .watch_local_changes(question)
        .await
        .map_err(|status| unreached(&status))?;
    read(response.into_inner())
        .map_err(|why| Failed::lost(format!("{why}, which this luned does not read")))
}

async fn matched(
    destination: &Destination,
    said: &Arc<Mutex<Said>>,
    folder: &Path,
) -> Result<(client::Daemon, client::DaemonFrames), Failed> {
    let (ssh, last) = ssh(destination, said, folder);
    let (mut daemon, packed_frames) = match client::through_with_frames(ssh, client::ROUND_TRIP)
        .await
    {
        Ok(clients) => clients,
        Err(error) => {
            let mut failed = unreached(&error);
            if let Stopped::Unbridged(_, ssh_said) = &mut failed.stopped
                && let Some(last) = last
            {
                match tokio::time::timeout(HEARD_LAST, last).await {
                    Ok(said) => *ssh_said = said.ok(),
                    Err(_) => log::say(&format!(
                        "{destination}: ssh's stderr was open {}s after it failed, so what it said \
                         last is not shown",
                        HEARD_LAST.as_secs()
                    )),
                }
            }
            return Err(failed);
        }
    };
    let info = daemon
        .info(())
        .await
        .map_err(|status| unreached(&status))?
        .into_inner();
    match release::of(&info.version, info.built, info.protocol, info.protocol_min) {
        release::Of::Compatible(_) => Ok((daemon, packed_frames)),
        release::Of::Incompatible(build) => {
            let pid = client::PeerPid::new(info.pid);
            Err(Failed::of(incompatible(&build, pid), Stopped::Incompatible))
        }
    }
}

fn incompatible(build: &release::Incompatible, pid: Option<client::PeerPid>) -> String {
    let said = build.said("luned", pid, "luned");
    format!("{said}: {}", build.update("its luned", "luned"))
}

fn ssh(
    destination: &Destination,
    said: &Arc<Mutex<Said>>,
    folder: &Path,
) -> (Process, Option<oneshot::Receiver<SshSaid>>) {
    let mut ssh = Process::new("ssh");
    ssh.args(["-T", "-o", "BatchMode=yes"])
        .args(sharing(folder, destination));
    ssh.args([destination.as_str(), "lune", "bridge"]);
    let (saying, last) = match heard(destination, said) {
        Ok(heard) => heard,
        Err(error) => {
            log::say(&format!(
                "{destination}: ssh stderr is not watched: {error}"
            ));
            return (ssh, None);
        }
    };
    ssh.stderr(saying);
    (ssh, Some(last))
}

#[derive(Default)]
struct Said {
    lines: HashSet<String>,
    last: Option<mpsc::Receiver<Infallible>>,
}

fn heard(
    destination: &Destination,
    said: &Arc<Mutex<Said>>,
) -> io::Result<(PipeWriter, oneshot::Receiver<SshSaid>)> {
    let (heard, saying) = program::pipe()?;
    let (ends, ended) = mpsc::channel::<Infallible>();
    let (says_last, last) = oneshot::channel();
    let before = locked(said).last.replace(ended);
    let (destination, said) = (destination.clone(), Arc::clone(said));
    thread::Builder::new()
        .name(format!("ssh {destination}"))
        .spawn(move || {
            if let Some(before) = before {
                match before.recv_timeout(HEARD_BEFORE) {
                    Ok(never) => match never {},
                    Err(mpsc::RecvTimeoutError::Disconnected | mpsc::RecvTimeoutError::Timeout) => {
                    }
                }
            }
            let mut heard = BufReader::new(heard);
            let mut line = Vec::new();
            let mut lines = HashSet::new();
            let mut last = None;
            let mut hit_bound = false;
            loop {
                line.clear();
                let read = match (&mut heard).take(SAID_MAX).read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) => {
                        log::say(&format!("{destination}: ssh stderr read failed: {error}"));
                        break;
                    }
                };
                assert!(read > 0);
                assert!(u64::try_from(read).is_ok_and(|bytes| bytes <= SAID_MAX));
                let line = String::from_utf8_lossy(&line).trim_end().to_owned();
                if line.is_empty() {
                    continue;
                }
                if let Some(said) = SshSaid::of(&line) {
                    last = Some(said);
                }
                if lines.contains(&line) {
                    continue;
                }
                if lines.len() >= SAID_LINES_MAX {
                    if !hit_bound {
                        hit_bound = true;
                        log::say(&format!(
                            "{destination}: ssh wrote more than {SAID_LINES_MAX} distinct lines \
                             to stderr, muting further lines"
                        ));
                    }
                    continue;
                }
                lines.insert(line.clone());
                if !locked(&said).lines.contains(&line) {
                    log::say(&format!("{destination}: {line}"));
                }
            }
            assert!(lines.len() <= SAID_LINES_MAX);
            locked(&said).lines = lines;
            if let Some(last) = last {
                match says_last.send(last) {
                    Ok(()) | Err(_) => {}
                }
            }
            drop(ends);
        })?;
    Ok((saying, last))
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn again(failures: u32) -> Duration {
    let Some(doubled) = failures.checked_sub(2) else {
        return Duration::ZERO;
    };
    let secs = 1_u64.checked_shl(doubled).unwrap_or(u64::MAX);
    Duration::from_secs(secs).min(AGAIN_MAX)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::time::Duration;

    use lune_waits::OUTLASTING;
    use tonic::transport::Channel;

    use super::*;

    fn unreached_clients() -> (client::Daemon, client::DaemonFrames) {
        let channel = Channel::from_static("http://[::1]:1").connect_lazy();
        client::unwatched_pair(channel, client::ANSWER)
    }

    fn answered() -> Seen {
        answered_with(None)
    }

    fn answered_with(projects: Option<api::Projects>) -> Seen {
        answered_after(projects, Reconnect::AtOnce)
    }

    fn answered_after(projects: Option<api::Projects>, reconnect: Reconnect) -> Seen {
        let after = LocalVersion::new(NonZeroU32::new(1).unwrap(), 1);
        let (daemon, packed_frames) = unreached_clients();
        Seen::Following(FollowingSeen::Answered {
            daemon,
            packed_frames,
            after,
            at: SystemTime::now(),
            projects,
            reconnect,
        })
    }

    fn refused() -> Failed {
        let stopped = Stopped::Unbridged(Ssh::Ended(Some(255)), None);
        Failed::of("ssh: Connection refused".to_owned(), stopped)
    }

    fn lost() -> Seen {
        Seen::Initial(InitialSeen::Unreached {
            since: SystemTime::now(),
            failures: NonZeroU32::new(2).unwrap(),
            failed: refused(),
            projects: None,
        })
    }

    fn named_in(text: &str) -> (Vec<String>, u32) {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join(FILE);
        fs::write(&file, text).unwrap();
        let named = named(&file, &mut Troubles::default()).unwrap();
        (
            named
                .lines()
                .iter()
                .map(|line| line.destination().to_string())
                .collect(),
            named.unread_count(),
        )
    }

    #[test]
    fn a_line_names_a_machine_once() {
        let text = "nixos\n\n  me@vps \t\nnixos\n-oProxyCommand=sh\nmy vps\nssh://me@vps:22\n";
        let (named, unread) = named_in(text);
        assert_eq!(named, ["nixos", "me@vps", "ssh://me@vps:22"]);
        assert_eq!(unread, 2);
    }

    #[test]
    fn a_destination_names_this_machine_by_its_node_name_or_a_loopback_name() {
        let here = [
            "nixos",
            "NixOS",
            "lorenzo@nixos",
            "nixos.lan",
            "nixos.",
            "me@host@nixos",
            "ssh://lorenzo@nixos:2222",
            "ssh://nixos/",
            "localhost",
            "root@LOCALHOST",
            "box.localhost",
            "127.0.0.2",
            "lorenzo@[::1]",
            "ssh://[::ffff:127.0.0.1]:22",
            "0.0.0.0",
        ];
        for destination in here {
            let named: Destination = destination.parse().unwrap();
            assert!(named.is_on("nixos.lan"), "{destination} is this machine");
        }
        let elsewhere = [
            "nixos-2",
            "nixos.example.com",
            "me@vps",
            "ssh://nixos@vps:22",
            "localhost-box",
            "10.0.1.1",
            "[::2]",
            "lan",
        ];
        for destination in elsewhere {
            let named: Destination = destination.parse().unwrap();
            assert!(
                !named.is_on("nixos.lan"),
                "{destination} is another machine"
            );
        }
        assert!(!"x".parse::<Destination>().unwrap().is_on(""));
        for destination in ["nixos", "me@nixos", "NIXOS."] {
            let named: Destination = destination.parse().unwrap();
            assert!(named.is_on("nixos"), "{destination} is this machine");
        }
        assert!(!"nixos.lan".parse::<Destination>().unwrap().is_on("nixos"));
    }

    #[test]
    fn what_luned_says_names_its_machine_only_when_it_is_another() {
        let far: Destination = "far".parse().unwrap();
        assert_eq!(told_by(Some(&far), "no answer"), "far: no answer");
        assert_eq!(told_by(None, "no answer"), "no answer");
        let refused = Status::failed_precondition("is in no repository");
        assert_eq!(said_by(Some(&far), &refused), "far: is in no repository");
        assert_eq!(said_by(None, &refused), "is in no repository");
        let blank = said_by(None, &Status::unavailable(""));
        assert_eq!(blank, format!("luned: {}", tonic::Code::Unavailable));
    }

    #[test]
    fn a_line_naming_this_machine_is_parsed_apart_from_the_others() {
        let parsed = parsed_on(
            "me@nixos\nvps\nlocalhost\nnixos\nNIXOS\ntwo words\n",
            "nixos.lan",
        );
        let machine = |name: &str| name.parse::<Destination>().unwrap();
        let lines = [
            Line::Here(machine("me@nixos")),
            Line::Far(machine("vps")),
            Line::Here(machine("localhost")),
            Line::Here(machine("nixos")),
            Line::Here(machine("NIXOS")),
        ];
        assert_eq!(parsed.lines, lines);
        assert_eq!(parsed.unread, ["\"two words\" is more than one word"]);
    }

    #[test]
    fn a_line_naming_this_machine_is_said_and_is_no_line_left_out() {
        let mut said = Vec::new();
        let named = named_by("localhost\nvps\n", |what| said.push(what));
        assert_eq!(
            named.far().collect::<Vec<_>>(),
            [&"vps".parse::<Destination>().unwrap()]
        );
        assert_eq!(named.unread_count(), 0);
        assert_eq!(
            said,
            [format!("localhost: {THIS_MACHINE}, so no ssh runs to it")]
        );
    }

    #[test]
    fn what_ssh_says_is_shown_without_its_controls_and_up_to_a_bound() {
        let shown = |line: &str| SshSaid::of(line).map(|said| said.0);
        let colored = shown("\u{1b}[31mPermission denied\u{7}");
        assert_eq!(colored.as_deref(), Some("[31mPermission denied"));
        assert_eq!(shown("\u{1b}\u{7}"), None);
        for long in [SSH_SAID_CHARS_MAX + 1, SSH_SAID_CHARS_MAX + 9] {
            let cut = shown(&"a".repeat(long));
            assert_eq!(
                cut,
                Some(format!("{}…", "a".repeat(SSH_SAID_CHARS_MAX - 1)))
            );
        }
        let most = "é".repeat(SSH_SAID_CHARS_MAX);
        assert_eq!(shown(&most), Some(most));
    }

    #[test]
    fn the_line_ssh_said_last_is_the_last_with_something_shown_in_it() {
        let nixos: Destination = "nixos".parse().unwrap();
        let said = Arc::new(Mutex::new(Said::default()));
        let (mut saying, last) = heard(&nixos, &said).unwrap();
        saying
            .write_all(b"Warning: added\r\nPermission denied (publickey).\r\n\x1b\n\n")
            .unwrap();
        drop(saying);
        assert_eq!(
            last.blocking_recv().unwrap().0,
            "Permission denied (publickey)."
        );

        let (mut saying, last) = heard(&nixos, &said).unwrap();
        saying.write_all(b"\x07\n").unwrap();
        drop(saying);
        assert!(
            last.blocking_recv().is_err(),
            "a line of controls alone is no line"
        );
    }

    #[test]
    fn ssh_stderr_is_bounded_by_said_lines_max() {
        let nixos: Destination = "nixos".parse().unwrap();
        let said = Arc::new(Mutex::new(Said::default()));
        let (mut saying, last) = heard(&nixos, &said).unwrap();
        let writer = thread::spawn(move || {
            for index in 0..(SAID_LINES_MAX + 50) {
                writeln!(saying, "line {index}")
                    .expect("stderr pipe stays open so ssh/ProxyCommand never gets SIGPIPE");
            }
            writeln!(saying, "Permission denied (publickey).")
                .expect("stderr pipe drains through trailing error line");
        });
        let received = last.blocking_recv().unwrap().0;
        writer.join().unwrap();
        assert_eq!(received, "Permission denied (publickey).");
        assert_eq!(locked(&said).lines.len(), SAID_LINES_MAX);
    }

    #[test]
    fn no_file_names_none_and_a_file_names_a_few_at_the_most() {
        let scratch = tempfile::tempdir().unwrap();
        let none = named(&scratch.path().join(FILE), &mut Troubles::default());
        assert_eq!(none, Some(Named::default()));
        let many: Vec<String> = (0..HOSTS_MAX + 3).map(|n| format!("host-{n}")).collect();
        let (named, unread) = named_in(&many.join("\n"));
        assert_eq!(named.len(), HOSTS_MAX);
        assert_eq!(named.last().unwrap(), &format!("host-{}", HOSTS_MAX - 1));
        assert_eq!(unread, 3);
    }

    #[test]
    fn a_watch_that_ends_leaves_a_later_one_s_bridge() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "nixos".parse().unwrap();
        let of_watch = |watch| Bridged::new(Arc::clone(&bridges), destination.clone(), watch);
        let ending = of_watch(1);
        let later = of_watch(2);
        later.agree(&answered());
        ending.agree(&answered());
        ending.agree(&lost());
        drop(ending);
        let watch = locked(&bridges.0)
            .get(&destination)
            .map(|bridge| bridge.watch);
        assert_eq!(watch, Some(2));
        assert!(runtime.block_on(bridges.to(&destination)).is_some());
        drop(later);
        assert!(runtime.block_on(bridges.to(&destination)).is_none());
    }

    #[test]
    fn a_question_for_a_machine_not_reached_wakes_its_watch_once() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "nixos".parse().unwrap();
        let mut watch = Bridged::new(Arc::clone(&bridges), destination.clone(), 1);
        let wakes = |watch: &mut Bridged| {
            let waits = watch.waits(OUTLASTING);
            runtime.block_on(lune_waits::awaited("the watch wakes", waits));
        };

        assert!(runtime.block_on(bridges.to(&destination)).is_none());
        assert!(runtime.block_on(bridges.to(&destination)).is_none());
        wakes(&mut watch);
        assert!(watch.woken.is_empty(), "two questions wake it once");

        assert!(runtime.block_on(bridges.to(&destination)).is_none());
        watch.awake();
        assert!(
            watch.woken.is_empty(),
            "a watch awake takes the wake it was given"
        );

        watch.agree(&answered());
        assert!(runtime.block_on(bridges.to(&destination)).is_some());
        assert!(
            watch.woken.is_empty(),
            "a question for a machine reached wakes no watch"
        );
    }

    #[test]
    fn a_machine_lost_keeps_the_projects_last_heard_and_one_never_reached_has_none() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let shown = |seen: &Seen| {
            let reached = seen
                .unreached()?
                .into_api(&"nixos".parse().unwrap())
                .reached;
            let Some(remote::Reached::Unreached(unreached)) = reached else {
                panic!("{reached:?} is not unreached");
            };
            Some(unreached.projects)
        };
        let project = api::Project {
            id: 7,
            name: "lune".to_owned(),
            ..api::Project::default()
        };
        let kept = api::projects::Kept {
            projects: vec![project],
            version: None,
        };
        let heard = Some(api::Projects {
            held: Some(api::projects::Held::Kept(kept)),
        });

        let broke = answered_with(heard.clone()).failed(refused());
        assert_eq!(shown(&broke), Some(heard.clone()));
        assert_eq!(again(broke.failures()), Duration::ZERO);
        let unreached = broke.failed(refused());
        assert_eq!(shown(&unreached), Some(heard.clone()));
        assert_eq!(shown(&unreached.failed(refused())), Some(heard.clone()));

        let broke_again = answered_after(heard.clone(), Reconnect::BacksOff).failed(refused());
        assert_eq!(shown(&broke_again), Some(heard.clone()));
        assert!(!again(broke_again.failures()).is_zero());

        let never = Seen::Initial(InitialSeen::Reaching {
            since: SystemTime::now(),
        })
        .failed(refused());
        assert_eq!(shown(&never), Some(None));
        assert_eq!(shown(&never.failed(refused())), Some(None));
    }

    #[test]
    fn standing_of_window_is_always_window() {
        assert_eq!(Standing::of(false, false), Standing::Idle);
        assert_eq!(Standing::of(true, false), Standing::Kept);
        assert_eq!(Standing::of(false, true), Standing::Window);
        assert_eq!(Standing::of(true, true), Standing::Window);
    }

    #[test]
    fn control_socket_returns_raw_path_and_escaped_option() {
        let destination: Destination = "nixos".parse().unwrap();
        let socket =
            ControlSocket::for_destination(Path::new("/run/user/1000/50%/lune"), &destination)
                .unwrap();
        let raw = socket.path().to_str().unwrap();
        let option = socket.control_path_option().into_string().unwrap();
        let escaped = option.strip_prefix("ControlPath=").unwrap();
        assert!(raw.starts_with("/run/user/1000/50%/lune/ssh-"), "{raw}");
        assert!(
            escaped.starts_with("/run/user/1000/50%%/lune/ssh-"),
            "{escaped}"
        );
        assert_eq!(raw.replace('%', "%%"), escaped);

        let too_long = format!("/{}", "x".repeat(70));
        for rejected in [
            too_long.as_str(),
            "/run/user/1000/two words/lune",
            "",
            "relative/lune",
            "~/lune",
        ] {
            assert!(
                ControlSocket::for_destination(Path::new(rejected), &destination).is_none(),
                "{rejected:?}"
            );
        }
    }

    #[test]
    fn stopped_closes_shared_only_on_transport_failures() {
        assert!(Stopped::Lost.closes_shared());
        assert!(Stopped::Unbridged(Ssh::Unstarted, None).closes_shared());
        assert!(Stopped::Unbridged(Ssh::Ended(Some(255)), None).closes_shared());
        assert!(Stopped::Unbridged(Ssh::Said, None).closes_shared());
        assert!(Stopped::Unbridged(Ssh::Silent, None).closes_shared());
        assert!(!Stopped::Incompatible.closes_shared());
    }

    #[test]
    fn each_ssh_to_a_machine_shares_a_socket_where_there_is_room_for_one() {
        let options_of = |folder: &str, destination: &str| -> Vec<String> {
            sharing(Path::new(folder), &destination.parse().unwrap())
                .into_iter()
                .map(|it| it.into_string().unwrap())
                .collect()
        };
        let path = |folder: &str, destination: &str| -> Option<String> {
            let options = options_of(folder, destination);
            options
                .iter()
                .find_map(|it| it.strip_prefix("ControlPath=").map(str::to_owned))
        };
        let tmpdir = "/var/folders/7k/h0b8qt5x1y9b0b1k1q3j2n5h0000gn/T/lune";
        let nixos = path(tmpdir, "nixos").unwrap();
        assert!(nixos.starts_with(&format!("{tmpdir}/ssh-")), "{nixos}");
        assert_eq!(path(tmpdir, "nixos"), Some(nixos.clone()));
        assert_ne!(path(tmpdir, "me@vps"), Some(nixos));
        assert!(options_of(tmpdir, "nixos").starts_with(&ssh_liveness()));

        let max_folder_len = SOCKET_PATH_MAX - "/ssh-0123456789abcdef".len() - SOCKET_MAKING;
        let fits_exact = format!("/{}", "x".repeat(max_folder_len - 1));
        assert!(path(&fits_exact, "nixos").is_some(), "{fits_exact:?}");
        assert!(options_of(&fits_exact, "nixos").starts_with(&ssh_liveness()));

        let one_too_long = format!("/{}", "x".repeat(max_folder_len));
        let special = "/run/user/1000/two words/lune";
        for unshared in [one_too_long.as_str(), special] {
            let options = options_of(unshared, "nixos");
            assert_eq!(options, ssh_liveness(), "{unshared:?}");
            assert!(
                !options.iter().any(|it| it.starts_with("Control")),
                "{unshared:?}: {options:?}"
            );
        }
    }

    #[test]
    fn ssh_takes_what_it_is_told_to_share_on() {
        let too_long = format!("/{}", "x".repeat(70));
        let folders = [
            ("/run/user/1000/lune", true),
            ("/run/user/1000/50%/lune", true),
            ("/run/user/1000/two words/lune", false),
            ("/run/user/1000/a\ttab/lune", false),
            ("/run/user/1000/it's/lune", false),
            ("/run/user/1000/\"quoted\"/lune", false),
            (r"/run/user/1000/back\\slashes/lune", false),
            (too_long.as_str(), false),
        ];
        let destination: Destination = "nixos".parse().unwrap();
        for (folder, shares) in folders {
            let mut ssh = Process::new("ssh");
            ssh.args(["-G", "-F", "/dev/null"]);
            ssh.args(sharing(Path::new(folder), &destination))
                .arg("nixos");
            let read = match ssh.output() {
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::NotFound => return,
                Err(error) => panic!("ssh: {error}"),
            };
            let said = String::from_utf8_lossy(&read.stderr);
            assert!(read.status.success(), "{folder:?}: {said}");
            let options = String::from_utf8(read.stdout).unwrap();
            let socket = options
                .lines()
                .find_map(|line| line.strip_prefix("controlpath "));
            let ours = format!("{folder}/ssh-");
            if shares {
                let in_folder = socket.is_some_and(|socket| socket.starts_with(&ours));
                assert!(in_folder, "{folder:?}: {socket:?}");
            } else {
                assert_eq!(socket, None, "{folder:?}");
            }
            for expected in [
                format!("serveraliveinterval {ALIVE_EVERY}"),
                format!("serveralivecountmax {ALIVE_MISSES}"),
                format!("connecttimeout {CONNECT_SECS}"),
            ] {
                assert!(
                    options.lines().any(|line| line == expected),
                    "{folder:?}: missing {expected:?}"
                );
            }
        }
    }

    #[test]
    fn ssh_runs_again_after_longer_each_time_it_fails() {
        let secs: Vec<u64> = (1..=9).map(|failures| again(failures).as_secs()).collect();
        assert_eq!(secs, [0, 1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(again(u32::MAX), Duration::from_secs(30));
    }

    #[test]
    fn remote_host_sanitization_only_relays_canonical_github_fields() {
        use lune_protocol::github::{
            GitHubIssuePage, Issue, IssueState, Others, PullPage, PullRequest, State,
        };

        let pull = PullRequest {
            page: PullPage::parse("https://github.com/o/r/pull/1").unwrap(),
            state: State::Merged,
            stale: true,
        }
        .to_api("/a");
        let issue = Issue::github(
            GitHubIssuePage::parse("https://github.com/o/r/issues/2").unwrap(),
            IssueState::Open,
            Others::NONE,
        )
        .to_api("/a");
        #[expect(deprecated, reason = "a remote can still send obsolete fields")]
        let mut host = api::remote::Host {
            pull_requests: vec![api::PullRequest {
                state: api::PullRequestState::Open.into(),
                checks: Some(api::Checks::default()),
                ..pull.clone()
            }],
            issues: vec![api::Issue {
                url: "https://github.com/o/r/issues/3".to_owned(),
                state: api::IssueState::Closed.into(),
                ..issue.clone()
            }],
            ..api::remote::Host::default()
        };
        let destination: Destination = "nixos".parse().unwrap();
        sanitize_remote_host(
            &destination,
            &mut host,
            ClockOffset::ZERO,
            &mut Troubles::default(),
        );
        assert_eq!(host.pull_requests, [pull]);
        assert_eq!(host.issues, [issue]);
    }

    #[test]
    fn remote_host_sanitization_drops_invalid_and_duplicate_entries() {
        use lune_protocol::git::GitStatus;
        use lune_protocol::github::{Mergeability, PullPage, PullRequest, State};

        let destination: Destination = "nixos".parse().unwrap();
        let pull = |dir: &str, url: &str, state| {
            PullRequest {
                page: PullPage::parse(url).unwrap(),
                state,
                stale: false,
            }
            .to_api(dir)
        };
        let open = State::Open {
            draft: false,
            checks: None,
            mergeability: Some(Mergeability::Conflicting),
        };
        let first = pull("/a", "https://github.com/o/r/pull/1", open);
        let dup = pull("/a", "https://github.com/o/r/pull/2", State::Merged);
        let invalid = api::PullRequest {
            dir: "/bad".to_owned(),
            url: "https://github.com/o/r/pull/3".to_owned(),
            detail: None,
            ..api::PullRequest::default()
        };
        let empty_dir = pull("", "https://github.com/o/r/pull/4", State::Closed);
        let valid_status = GitStatus::Outside.to_api("/a");
        let dup_status = GitStatus::Outside.to_api("/a");
        let bad_status = api::GitStatus {
            dir: "/bad".to_owned(),
            stands: None,
        };
        let mut host = api::remote::Host {
            pull_requests: vec![first.clone(), dup, invalid, empty_dir],
            git_statuses: vec![valid_status.clone(), dup_status, bad_status],
            ..api::remote::Host::default()
        };
        let mut anomalies = Troubles::default();
        sanitize_remote_host(&destination, &mut host, ClockOffset::ZERO, &mut anomalies);
        assert_eq!(host.pull_requests, vec![first]);
        assert_eq!(host.git_statuses, vec![valid_status]);
    }

    #[test]
    fn remote_host_sanitization_normalizes_and_bounds_agent_telemetry() {
        use lune_protocol::telemetry::{TELEMETRY_TEXT_BYTES_MAX, USAGE_WINDOWS_MAX};

        let destination: Destination = "nixos".parse().unwrap();
        let noisy = api::Agent {
            pid: 1,
            telemetry: Some(api::AgentTelemetry {
                model: Some(format!("\x1b[31m{}\u{200b}", "a".repeat(200))),
                effort: Some("   ".to_owned()),
                context: Some(api::ContextWindow {
                    used_permille: 1500,
                    window_tokens: Some(0),
                    used_tokens: None,
                }),
                usage: Some(api::AgentUsage {
                    windows: (0..=USAGE_WINDOWS_MAX + 2)
                        .map(|idx| api::UsageWindow {
                            label: format!("w{idx}"),
                            used_permille: 250,
                            resets_at: None,
                        })
                        .collect(),
                    session_cost_micro_usd: Some(120_000),
                }),
            }),
            ..api::Agent::default()
        };
        let invalid_only = api::Agent {
            pid: 2,
            telemetry: Some(api::AgentTelemetry {
                model: Some("  \n\t ".to_owned()),
                effort: None,
                context: Some(api::ContextWindow {
                    used_permille: 9999,
                    window_tokens: None,
                    used_tokens: None,
                }),
                usage: None,
            }),
            ..api::Agent::default()
        };
        let mut host = api::remote::Host {
            agents: vec![noisy, invalid_only],
            ..api::remote::Host::default()
        };
        let mut anomalies = Troubles::default();
        sanitize_remote_host(&destination, &mut host, ClockOffset::ZERO, &mut anomalies);

        let cleaned = host.agents[0].telemetry.as_ref().unwrap();
        assert_eq!(
            cleaned.model.as_deref().unwrap().len(),
            TELEMETRY_TEXT_BYTES_MAX
        );
        assert_eq!(cleaned.effort, None);
        assert_eq!(cleaned.context, None);
        assert_eq!(
            cleaned.usage.as_ref().unwrap().windows.len(),
            USAGE_WINDOWS_MAX
        );
        assert_eq!(host.agents[1].telemetry, None);
    }

    #[test]
    fn remote_host_sanitization_canonicalizes_and_strips_legacy_agent_statuses() {
        use lune_protocol::program_status::MESSAGE_BYTES_MAX;

        let destination: Destination = "nixos".parse().unwrap();
        #[expect(
            deprecated,
            reason = "a remote PROTOCOL = 1 daemon can still send legacy status fields"
        )]
        let legacy_waiting = api::Agent {
            pid: 1,
            status: Some(api::agent::Status::KnownStatus(api::Status::Waiting.into())),
            waiting_for: Some(api::agent::WaitingFor::KnownWaitingFor(
                api::WaitingFor::PermissionPrompt.into(),
            )),
            ..api::Agent::default()
        };
        #[expect(
            deprecated,
            reason = "a remote peer can send conflicting legacy fields alongside reported_status"
        )]
        let conflicting = api::Agent {
            pid: 2,
            status: Some(api::agent::Status::KnownStatus(api::Status::Busy.into())),
            waiting_for: Some(api::agent::WaitingFor::KnownWaitingFor(
                api::WaitingFor::Auth.into(),
            )),
            reported_status: Some(api::agent::ReportedStatus::Error(api::ErrorStatus {
                message: Some(format!(
                    "  \u{202e}{}  ",
                    "x".repeat(MESSAGE_BYTES_MAX + 16)
                )),
            })),
            ..api::Agent::default()
        };
        let blank_other = api::Agent {
            pid: 3,
            reported_status: Some(api::agent::ReportedStatus::OtherReportedStatus(
                "   ".to_owned(),
            )),
            ..api::Agent::default()
        };
        let mut host = api::remote::Host {
            agents: vec![legacy_waiting, conflicting, blank_other],
            ..api::remote::Host::default()
        };
        let mut anomalies = Troubles::default();
        sanitize_remote_host(&destination, &mut host, ClockOffset::ZERO, &mut anomalies);

        for agent in &host.agents {
            assert_eq!(agent.status, None);
            assert_eq!(agent.waiting_for, None);
        }
        assert_eq!(
            host.agents[0].reported_status,
            Some(api::agent::ReportedStatus::Blocked(api::BlockedStatus {
                reason: Some(api::blocked_status::Reason::Known(
                    api::WaitingFor::PermissionPrompt.into(),
                )),
                message: None,
            }))
        );
        assert_eq!(
            host.agents[1].reported_status,
            Some(api::agent::ReportedStatus::Error(api::ErrorStatus {
                message: Some("x".repeat(MESSAGE_BYTES_MAX)),
            }))
        );
        assert_eq!(host.agents[2].reported_status, None);
    }

    #[test]
    fn remote_host_sanitization_canonicalizes_and_strips_legacy_terminals() {
        let destination: Destination = "nixos".parse().unwrap();
        let key = |id| api::TerminalKey {
            id,
            made_at: Some(prost_types::Timestamp::default()),
        };
        let titled = |topic: &str| api::Titled {
            topic: Some(topic.to_owned()),
        };
        let shell = api::Shell {
            doing: Some(api::shell::Doing::Ready(())),
        };
        #[expect(
            deprecated,
            reason = "a remote PROTOCOL = 1 daemon can still send legacy terminal fields"
        )]
        let (
            legacy_running,
            legacy_ended,
            legacy_lost,
            legacy_looking,
            conflicting,
            unfound,
            ended_running,
            lost_titled,
        ) = (
            api::Terminal {
                id: 1,
                folder: "/w/folder".to_owned(),
                found: Some(api::terminal::Found::Key(key(10))),
                command: Some("cargo test".to_owned()),
                titled: Some(titled("Running")),
                shell: Some(shell.clone()),
                held: false,
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 2,
                folder: "/w/folder".to_owned(),
                found: Some(api::terminal::Found::Key(key(11))),
                titled: Some(titled("Done")),
                held: true,
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 3,
                folder: "/w/clone".to_owned(),
                found: Some(api::terminal::Found::Lost(())),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 4,
                folder: "/w/clone".to_owned(),
                found: Some(api::terminal::Found::Looking(())),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 5,
                folder: "/w/clone".to_owned(),
                found: Some(api::terminal::Found::Key(key(99))),
                command: Some("stale".to_owned()),
                titled: Some(titled("Stale")),
                shell: Some(shell.clone()),
                held: true,
                state: Some(api::terminal::State::Unlisted(key(12))),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 6,
                folder: "/w/clone".to_owned(),
                command: Some("orphan".to_owned()),
                held: true,
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 7,
                folder: "/w/clone".to_owned(),
                found: Some(api::terminal::Found::Key(key(13))),
                command: Some("cargo test".to_owned()),
                held: true,
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 8,
                folder: "/w/clone".to_owned(),
                found: Some(api::terminal::Found::Lost(())),
                titled: Some(titled("Lost")),
                ..api::Terminal::default()
            },
        );
        let mut host = api::remote::Host {
            projects: Some(api::Projects {
                held: Some(api::projects::Held::Kept(api::projects::Kept {
                    projects: vec![
                        api::Project {
                            id: 1,
                            name: "folder".to_owned(),
                            dir: "/w/folder".to_owned(),
                            holds: Some(api::project::Holds::Folder(api::Worktree {
                                id: 10,
                                name: "folder".to_owned(),
                                folder: "/w/folder".to_owned(),
                                terminals: vec![legacy_running, legacy_ended],
                                ..api::Worktree::default()
                            })),
                            ..api::Project::default()
                        },
                        api::Project {
                            id: 2,
                            name: "clone".to_owned(),
                            dir: "/w/clone".to_owned(),
                            holds: Some(api::project::Holds::Clone(api::project::Clone {
                                worktrees: vec![api::Worktree {
                                    id: 20,
                                    name: "main".to_owned(),
                                    folder: "/w/clone".to_owned(),
                                    terminals: vec![
                                        legacy_lost,
                                        legacy_looking,
                                        conflicting,
                                        unfound,
                                        ended_running,
                                        lost_titled,
                                    ],
                                    ..api::Worktree::default()
                                }],
                                listing: None,
                            })),
                            ..api::Project::default()
                        },
                    ],
                    version: None,
                })),
            }),
            ..api::remote::Host::default()
        };
        let mut anomalies = Troubles::default();
        sanitize_remote_host(&destination, &mut host, ClockOffset::ZERO, &mut anomalies);

        let Some(api::projects::Held::Kept(kept)) =
            host.projects.as_ref().and_then(|p| p.held.as_ref())
        else {
            panic!("projects kept");
        };
        let Some(api::project::Holds::Folder(folder_wt)) = &kept.projects[0].holds else {
            panic!("folder project");
        };
        let Some(api::project::Holds::Clone(clone)) = &kept.projects[1].holds else {
            panic!("clone project");
        };
        let clone_wt = &clone.worktrees[0];

        #[expect(
            deprecated,
            reason = "verify sanitization strips all deprecated terminal fields"
        )]
        for terminal in folder_wt.terminals.iter().chain(&clone_wt.terminals) {
            assert_eq!(terminal.found, None);
            assert_eq!(terminal.command, None);
            assert_eq!(terminal.titled, None);
            assert_eq!(terminal.shell, None);
            assert!(!terminal.held);
        }

        assert_eq!(
            folder_wt.terminals[0].state,
            Some(api::terminal::State::Running(api::terminal::Running {
                key: Some(key(10)),
                command: Some("cargo test".to_owned()),
                titled: Some(titled("Running")),
                shell: Some(shell),
            }))
        );
        assert_eq!(
            folder_wt.terminals[1].state,
            Some(api::terminal::State::Ended(api::terminal::Ended {
                key: Some(key(11)),
                titled: Some(titled("Done")),
            }))
        );
        assert_eq!(
            clone_wt.terminals[0].state,
            Some(api::terminal::State::StateLost(()))
        );
        assert_eq!(
            clone_wt.terminals[1].state,
            Some(api::terminal::State::StateLooking(()))
        );
        assert_eq!(
            clone_wt.terminals[2].state,
            Some(api::terminal::State::Unlisted(key(12)))
        );
        for refused in &clone_wt.terminals[3..] {
            assert_eq!(refused.state, None, "{refused:?}");
        }
    }

    #[test]
    fn a_machine_lost_is_told_with_the_canonical_projects_it_was_last_heard_with() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let destination: Destination = "nixos".parse().unwrap();
        let key = api::TerminalKey {
            id: 10,
            made_at: Some(prost_types::Timestamp::default()),
        };
        let canonical = api::Terminal {
            id: 1,
            folder: "/w/lune".to_owned(),
            state: Some(api::terminal::State::Running(api::terminal::Running {
                key: Some(key),
                command: Some("cargo test".to_owned()),
                ..api::terminal::Running::default()
            })),
            ..api::Terminal::default()
        };
        #[expect(
            deprecated,
            reason = "a remote PROTOCOL = 1 daemon can still send legacy terminal fields"
        )]
        let said = api::Terminal {
            found: Some(api::terminal::Found::Key(key)),
            command: Some("cargo test".to_owned()),
            ..canonical.clone()
        };
        let projects = |terminal| api::Projects {
            held: Some(api::projects::Held::Kept(api::projects::Kept {
                projects: vec![api::Project {
                    id: 1,
                    holds: Some(api::project::Holds::Folder(api::Worktree {
                        terminals: vec![terminal],
                        ..api::Worktree::default()
                    })),
                    ..api::Project::default()
                }],
                version: None,
            })),
        };
        let version = LocalVersion::new(NonZeroU32::MIN, 1);
        let local = VersionedLocalHost::of_api(api::LocalHost {
            version: Some(version.to_api()),
            host: Some(api::remote::Host {
                projects: Some(projects(said)),
                ..api::remote::Host::default()
            }),
            server_now: None,
        })
        .unwrap();

        let (_, host) = received(
            &destination,
            local,
            SystemTime::UNIX_EPOCH,
            &mut ClockSkew::new(),
            &mut Troubles::default(),
        );
        let lost = answered_with(host.projects)
            .failed(refused())
            .failed(refused());
        let told = lost.unreached().unwrap().into_api(&destination).reached;
        let Some(remote::Reached::Unreached(unreached)) = told else {
            panic!("{told:?} is not unreached");
        };
        assert_eq!(unreached.projects, Some(projects(canonical)));
    }

    #[test]
    fn received_rebases_leading_and_lagging_remote_snapshots_across_reconnect_and_falls_back_without_server_now()
     {
        let destination: Destination = "nixos".parse().unwrap();
        let mut clock = ClockSkew::new();
        let mut anomalies = Troubles::default();
        let local_now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let version = |seq| LocalVersion::new(NonZeroU32::MIN, seq);

        let snapshot = |seq, server_now: Option<SystemTime>, event_at: SystemTime| {
            VersionedLocalHost::of_api(api::LocalHost {
                version: Some(version(seq).to_api()),
                host: Some(api::remote::Host {
                    agents: vec![api::Agent {
                        status_since: Some(prost_types::Timestamp::from(event_at)),
                        started_at: Some(prost_types::Timestamp::from(
                            event_at - Duration::from_secs(30),
                        )),
                        ..api::Agent::default()
                    }],
                    needs: vec![api::Need {
                        id: 1,
                        project: "lune".to_owned(),
                        what: "check".to_owned(),
                        action: "open".to_owned(),
                        since: Some(prost_types::Timestamp::from(event_at)),
                    }],
                    projects: Some(api::Projects {
                        held: Some(api::projects::Held::Kept(api::projects::Kept {
                            projects: vec![api::Project {
                                id: 1,
                                holds: Some(api::project::Holds::Folder(api::Worktree {
                                    terminals: vec![api::Terminal {
                                        orchestrator: Some(api::OrchestratorStatus {
                                            pacing: true,
                                            last_pass: Some(prost_types::Timestamp::from(event_at)),
                                            state: api::OrchestratorState::Ended.into(),
                                            end_noted_at: Some(prost_types::Timestamp::from(
                                                event_at,
                                            )),
                                        }),
                                        ..api::Terminal::default()
                                    }],
                                    ..api::Worktree::default()
                                })),
                                ..api::Project::default()
                            }],
                            version: None,
                        })),
                    }),
                    ..api::remote::Host::default()
                }),
                server_now: server_now.map(prost_types::Timestamp::from),
            })
            .unwrap()
        };

        let leading_server = local_now + Duration::from_mins(5);
        let leading_event = leading_server - Duration::from_secs(20);
        let (_, host) = received(
            &destination,
            snapshot(1, Some(leading_server), leading_event),
            local_now,
            &mut clock,
            &mut anomalies,
        );
        let expected_local = prost_types::Timestamp::from(local_now - Duration::from_secs(20));
        assert_eq!(host.agents[0].status_since, Some(expected_local));
        assert_eq!(host.needs[0].since, Some(expected_local));

        let after_reconnect = local_now + Duration::from_secs(10);
        let jittered_server = after_reconnect + Duration::from_mins(5) - Duration::from_millis(200);
        let (_, reconnected) = received(
            &destination,
            snapshot(2, Some(jittered_server), leading_event),
            after_reconnect,
            &mut clock,
            &mut anomalies,
        );
        assert_eq!(reconnected.agents[0].status_since, Some(expected_local));

        let lagging_now = after_reconnect + Duration::from_secs(5);
        let lagging_server = lagging_now - Duration::from_mins(5);
        let lagging_event = lagging_server - Duration::from_secs(15);
        let (_, lagged) = received(
            &destination,
            snapshot(3, Some(lagging_server), lagging_event),
            lagging_now,
            &mut clock,
            &mut anomalies,
        );
        let expected_lagged = prost_types::Timestamp::from(lagging_now - Duration::from_secs(15));
        assert_eq!(lagged.agents[0].status_since, Some(expected_lagged));
        let Some(api::projects::Held::Kept(kept)) = lagged.projects.as_ref().unwrap().held.as_ref()
        else {
            panic!("kept projects");
        };
        let Some(api::project::Holds::Folder(worktree)) = kept.projects[0].holds.as_ref() else {
            panic!("folder worktree");
        };
        assert_eq!(
            worktree.terminals[0]
                .orchestrator
                .as_ref()
                .unwrap()
                .end_noted_at,
            Some(expected_lagged)
        );

        let raw_event = lagging_now + Duration::from_mins(5);
        let (_, legacy) = received(
            &destination,
            snapshot(4, None, raw_event),
            lagging_now,
            &mut clock,
            &mut anomalies,
        );
        assert_eq!(
            legacy.agents[0].status_since,
            Some(prost_types::Timestamp::from(raw_event))
        );
    }

    #[test]
    fn wait_synced_wakes_unreached_watch_and_waits_for_target_version() {
        use std::future::Future as _;
        use std::task::Poll;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let bridges = Arc::new(Bridges::default());
            let destination: Destination = "nixos".parse().unwrap();
            let mut watch = Bridged::new(Arc::clone(&bridges), destination.clone(), 1);
            let pid = NonZeroU32::new(9).unwrap();
            let earlier = LocalVersion::new(pid, 1);
            let target = LocalVersion::new(pid, 2);

            let mut waiting = std::pin::pin!(bridges.wait_synced(&destination, target, OUTLASTING));
            let first = std::future::poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx))).await;
            assert!(first.is_pending());
            lune_waits::awaited(
                "wait_synced wakes backed-off watch",
                watch.waits(OUTLASTING),
            )
            .await;
            assert!(watch.woken.is_empty());

            watch.synced(Some(earlier));
            let still_waiting =
                std::future::poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx))).await;
            assert!(still_waiting.is_pending());

            watch.synced(Some(target));
            assert!(lune_waits::awaited("wait_synced resolves at target", waiting).await);

            assert!(
                bridges.wait_synced(&destination, target, OUTLASTING).await,
                "already synced bridge returns immediately"
            );
            assert!(
                watch.woken.is_empty(),
                "already synced bridge does not send a wake"
            );

            let future_target = LocalVersion::new(pid, 3);
            let mut interrupted =
                std::pin::pin!(bridges.wait_synced(&destination, future_target, OUTLASTING));
            let pending =
                std::future::poll_fn(|cx| Poll::Ready(interrupted.as_mut().poll(cx))).await;
            assert!(pending.is_pending());
            drop(watch);
            assert!(
                !lune_waits::awaited("dropped watch ends wait_synced", interrupted).await,
                "dropped watch returns false"
            );
        });
    }
}

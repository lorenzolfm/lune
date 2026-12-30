use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::io::{self, ErrorKind, IoSlice};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs};

use hyper_util::rt::TokioIo;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Cwd, Dir, Line, Size, VIEWS_MAX};
use lune_protocol::program_resume::TerminalResumes;
use lune_protocol::program_status::{EndedProgramStatuses, ProgramStatuses};
use lune_protocol::shell::Doing;
use lune_protocol::status::ErrorCode;
use lune_protocol::tag::Tag;
use rustix::process::{Pid, Signal};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio::sync::{Semaphore, SemaphorePermit, watch as tokio_watch};
use tokio_stream::Stream;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Code, Response, Status, Streaming};
use tower::service_fn;

use super::api::{self, mux_client::MuxClient, mux_frames_client::MuxFramesClient};
use super::frames::{RowsRead, colours, size_heard};
use super::in_no_terminal;
use crate::changes::Unchanged;
use crate::client::{Older, Within};
use crate::mux::{Failure, Runs};
use crate::process::{self, AgentPid, Exit, ReadyLine, ReadyPrefix};
use crate::watch::{FolderNames, FolderWatch};
use crate::{folder, log, release, tasks};

pub use lune_protocol::folder::ANOTHER_RUNS;
use lune_protocol::folder::Claimant;

pub const SOCKET: &str = Claimant::LuneMux.socket();

const LOCK: &str = Claimant::LuneMux.lock();

const FOLDER_NAMES: FolderNames =
    FolderNames::try_new(SOCKET, LOCK).expect("mux socket and lock names are valid");

const LISTENING: ReadyPrefix = lune_protocol::MUX_LISTENING;

const PROGRAM: &str = "lune-mux";

const CONNECT: Duration = Duration::from_millis(500);

pub const ANSWER: Duration = Duration::from_millis(1500);

const BUILD: Duration = Duration::from_secs(4);

const _: () = assert!(ANSWER.as_millis() < BUILD.as_millis());

const _: () = assert!(
    CONNECT.as_millis() + BUILD.as_millis() < crate::client::ANSWER.waits().as_millis(),
    "a lune-mux that never says its build is told of within the time lune waits"
);

pub(crate) const MADE: Duration = Duration::from_secs(4);

const _: () = assert!(ANSWER.as_millis() < MADE.as_millis());

const _: () = assert!(MADE.as_millis() < crate::client::ANSWER.waits().as_millis());

const WAITS_PER_ANSWER_MAX: u128 = 2;

const _: () = assert!(
    WAITS_PER_ANSWER_MAX * (CONNECT.as_millis() + ANSWER.as_millis())
        < crate::client::ANSWER.waits().as_millis(),
    "a lune-mux whose build luned knows is asked again within the time lune waits"
);

const MAKING: Duration = Duration::from_secs(20);

const _: () = assert!(MADE.as_millis() < MAKING.as_millis());

pub const MADE_MAX: Duration = MAKING.saturating_add(MADE);

const STOPPING: Duration = Duration::from_secs(2);

const BIND_RETRY: Duration = Duration::from_millis(5);

const BIND_RETRIES_MAX: u8 = 2;

const STOP_CHECKS_MAX: usize = 256;

const START_SPAWNS_MAX: usize = 256;

const START_WAITS_MAX: usize = 256;

const LISTEN_CHECKS_MAX: usize = 512;

const AGAIN: Duration = Duration::from_millis(100);

const _: () = assert!(STOP_CHECKS_MAX as u128 > STOPPING.as_millis() / AGAIN.as_millis());
const _: () = assert!(START_SPAWNS_MAX as u128 > MAKING.as_millis() / AGAIN.as_millis());
const _: () = assert!(START_WAITS_MAX > 0);
const _: () = assert!(LISTEN_CHECKS_MAX as u128 > MAKING.as_millis() / AGAIN.as_millis());

pub const PRESSES_MAX: usize = crate::choices::CHOICES_MAX - 1;

pub use lune_protocol::MUX_PRESSED_MAX as SEND_PRESSES_MAX;

const _: () = assert!(
    SEND_PRESSES_MAX >= PRESSES_MAX,
    "general terminal input allows at least as many presses as an answer"
);

const _: () = assert!(
    PRESSES_MAX + 1 == crate::choices::CHOICES_MAX,
    "an answer presses at once at most the moves from a menu's first choice to its last"
);

const _: () = assert!(
    PRESSES_MAX >= 2,
    "a text answer's paste and Enter go at once"
);

const KEPT_MAX: usize = 16;

pub const ASKED_MAX: usize = 64;

pub const RELAYED_MAX: usize = 192;

const _: () = assert!(
    RELAYED_MAX + ASKED_MAX <= lune_protocol::MUX_STREAMS_MAX as usize,
    "the one connection to lune-mux holds the viewers luned relays and the questions it asks"
);

const STREAM_WINDOW: u32 = 64 * 1024;

const CONNECTION_WINDOW: u32 = lune_protocol::MUX_STREAMS_MAX * STREAM_WINDOW;

const _: () = assert!(
    CONNECTION_WINDOW as u64 <= i32::MAX as u64,
    "a window of every stream lune does not read fits in what HTTP/2 lets a connection hold"
);

pub(super) static ASKED: Semaphore = Semaphore::const_new(ASKED_MAX);

pub(super) static RELAYED: Semaphore = Semaphore::const_new(RELAYED_MAX);

static KEPT: Mutex<BTreeMap<PathBuf, Matched>> = Mutex::new(BTreeMap::new());

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

#[derive(Clone)]
struct Running {
    said: api::InfoResponse,
    pid: Pid,
}

static STARTED: AtomicI32 = AtomicI32::new(0);

static INSTALLED: Mutex<Option<PathBuf>> = Mutex::new(None);

static RAN: Mutex<Option<Ran>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ran {
    pub pid: Option<Pid>,
    pub build: Option<release::Build>,
}

#[must_use]
pub fn ran() -> Option<Ran> {
    *RAN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn heard_ran(ran: Option<Ran>) {
    *RAN.lock().unwrap_or_else(PoisonError::into_inner) = ran;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updated {
    NoneRan,
    Kept,
    Stopped {
        pid: Pid,
        from: Option<release::Build>,
    },
}

pub async fn update(installed: &Path, build: release::Build) -> Result<Updated, String> {
    assert!(
        installed.is_absolute(),
        "an installed lune-mux has a full path"
    );
    INSTALLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(installed.to_owned());
    let (pid, from) = match reached_here().await? {
        Reached::Unreached => {
            log::say(&format!(
                "no lune-mux runs, and the next one starts from {}",
                installed.display()
            ));
            return Ok(Updated::NoneRan);
        }
        Reached::Matched(matched) => (
            matched.pid,
            ran()
                .filter(|ran| ran.pid == matched.pid)
                .and_then(|ran| ran.build),
        ),
        Reached::Incompatible(incompatible) => (
            incompatible.pid,
            incompatible
                .build
                .as_ref()
                .and_then(|build| build.peer().build()),
        ),
    };
    if from == Some(build) {
        return Ok(Updated::Kept);
    }
    let pid = pid.ok_or_else(|| "the kernel names no pid for the lune-mux that runs".to_owned())?;
    if pid == rustix::process::getpid() {
        return Err("lune-mux's socket leads back to luned itself".to_owned());
    }
    match rustix::process::kill_process(pid, Signal::TERM) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(error) => return Err(format!("lune-mux (pid {pid}) is not stopped: {error}")),
    }
    log::say(&format!(
        "lune-mux (pid {pid}) is stopped as asked, for one from {} to take its place",
        installed.display()
    ));
    Ok(Updated::Stopped { pid, from })
}

pub(super) struct Incompatible {
    pid: Option<Pid>,
    build: Option<release::Incompatible>,
}

impl Incompatible {
    fn is_ahead(&self) -> bool {
        self.build
            .as_ref()
            .is_some_and(|build| build.side() == release::Side::Ahead)
    }

    fn left_be(&self) -> String {
        let end = |pid| format!("end it (`kill {pid}`)");
        let end = self.pid.map_or_else(|| "end it".to_owned(), end);
        format!(
            "{self}, so luned leaves it be: update this luned, or {end} for this luned to start \
             its own, which ends what its terminals run"
        )
    }
}

impl fmt::Display for Incompatible {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(build) = &self.build {
            return f.write_str(&build.said(PROGRAM, self.pid, "luned"));
        }
        let pid = self.pid.map_or_default(|pid| format!(" (pid {pid})"));
        write!(
            f,
            "lune-mux{pid} says no build, as one older than {} does",
            release::said()
        )
    }
}

pub(super) enum Reached {
    Unreached,
    Matched(Matched),
    Incompatible(Incompatible),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Connection {
    Open,
    Unavailable,
    Closed,
}

#[derive(Clone)]
struct Gone {
    state: Arc<tokio_watch::Sender<Connection>>,
    heard: tokio_watch::Receiver<Connection>,
}

impl Default for Gone {
    fn default() -> Gone {
        let (state, heard) = tokio_watch::channel(Connection::Open);
        Gone {
            state: Arc::new(state),
            heard,
        }
    }
}

impl Gone {
    fn mark_unavailable(&self) {
        self.state.send_if_modified(|state| match *state {
            Connection::Open => {
                *state = Connection::Unavailable;
                true
            }
            Connection::Unavailable | Connection::Closed => false,
        });
    }

    fn mark_closed(&self) {
        self.state.send_replace(Connection::Closed);
    }

    fn is(&self) -> bool {
        *self.heard.borrow() != Connection::Open
    }

    async fn closed(&self) {
        let mut heard = self.heard.clone();
        let Ok(_) = heard.wait_for(|state| *state == Connection::Closed).await else {
            unreachable!("Gone holds its own sender");
        };
    }
}

#[derive(Clone)]
pub(super) struct Matched {
    channel: Channel,
    gone: Gone,
    pid: Option<Pid>,
}

impl Matched {
    pub(super) fn streams(self, room: Room) -> Streams {
        Streams {
            channel: self.channel,
            room,
        }
    }
}

fn kept(socket: &Path) -> Option<Matched> {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|_, matched| !matched.gone.is());
    assert!(
        kept.len() <= KEPT_MAX,
        "luned keeps at most {KEPT_MAX} channels to lune-mux"
    );
    kept.get(socket).cloned()
}

fn keep(socket: &Path, matched: &Matched) {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|_, held| !held.gone.is());
    if kept.len() == KEPT_MAX && !kept.contains_key(socket) {
        kept.pop_first();
    }
    kept.insert(socket.to_owned(), matched.clone());
    assert!(
        kept.len() <= KEPT_MAX,
        "luned keeps at most {KEPT_MAX} channels to lune-mux"
    );
}

pub(super) struct Room {
    _held: SemaphorePermit<'static>,
}

impl Room {
    pub(super) fn asked() -> Result<Room, Status> {
        let most = || format!("luned asks lune-mux at most {ASKED_MAX} questions at once");
        Room::taken(&ASKED, most)
    }

    pub(super) fn relayed() -> Option<Room> {
        let held = RELAYED.try_acquire().ok()?;
        Some(Room { _held: held })
    }

    fn taken(budget: &'static Semaphore, most: impl FnOnce() -> String) -> Result<Room, Status> {
        let held = budget
            .try_acquire()
            .map_err(|_| Status::resource_exhausted(most()))?;
        Ok(Room { _held: held })
    }
}

pub(super) struct Roomed<S> {
    heard: S,
    _room: Room,
}

impl<T> Roomed<Streaming<T>> {
    pub(super) async fn message(&mut self) -> Result<Option<T>, Status> {
        self.heard.message().await
    }
}

impl<S: Stream + Unpin> Stream for Roomed<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Pin::new(&mut self.heard).poll_next(context)
    }
}

pub(super) async fn reached_at(socket: &Path) -> io::Result<Reached> {
    reached_within(socket, ANSWER).await
}

async fn reached_within(socket: &Path, answer: Duration) -> io::Result<Reached> {
    if let Some(matched) = kept(socket) {
        return Ok(Reached::Matched(matched));
    }
    let (at, build) = (socket.to_owned(), answer.max(BUILD));
    let connected = tasks::shared().spawn(async move { connect_within(&at, build).await });
    let reached = connected.await.map_err(io::Error::other)??;
    if let Reached::Matched(matched) = &reached {
        keep(socket, matched);
    }
    Ok(reached)
}

pub enum Probed {
    NoneRuns,
    Answers(Ran),
    Incompatible { said: String, side: release::Side },
}

pub async fn probed(socket: &Path) -> io::Result<Probed> {
    Ok(match connect(socket).await? {
        Reached::Unreached => Probed::NoneRuns,
        Reached::Matched(matched) => Probed::Answers(Ran {
            pid: matched.pid,
            build: running_build(matched.pid),
        }),
        Reached::Incompatible(incompatible) => Probed::Incompatible {
            said: incompatible.to_string(),
            side: if incompatible.is_ahead() {
                release::Side::Ahead
            } else {
                release::Side::Behind
            },
        },
    })
}

struct Tracked {
    stream: UnixStream,
    gone: Gone,
}

impl Tracked {
    fn mark_closed(&self) {
        self.gone.mark_closed();
    }

    fn marked<T>(&self, polled: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if let Poll::Ready(Err(_)) = &polled {
            self.mark_closed();
        }
        polled
    }
}

impl AsyncRead for Tracked {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let (before, room) = (buf.filled().len(), buf.remaining());
        let polled = Pin::new(&mut self.stream).poll_read(cx, buf);
        let ended = matches!(polled, Poll::Ready(Ok(()))) && room > 0;
        if ended && buf.filled().len() == before {
            self.mark_closed();
        }
        self.marked(polled)
    }
}

impl AsyncWrite for Tracked {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.marked(polled)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.marked(polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.stream).poll_flush(cx);
        self.marked(polled)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.mark_closed();
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.mark_closed();
    }
}

pub(super) struct Streams {
    channel: Channel,
    room: Room,
}

impl Streams {
    pub(super) async fn show(
        self,
        words: impl tonic::IntoStreamingRequest<Message = api::FromViewer>,
    ) -> Result<Roomed<Streaming<api::ToViewer>>, Status> {
        let Streams { channel, room } = self;
        let mut client = MuxClient::new(Older::new(channel, PROGRAM))
            .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX);
        let heard = client.show(words).await?.into_inner();
        Ok(Roomed { heard, _room: room })
    }

    pub(super) async fn show_packed(
        self,
        words: impl tonic::IntoStreamingRequest<Message = api::FromViewer>,
    ) -> Result<Roomed<Streaming<api::PackedToViewer>>, (Self, Status)> {
        let Streams { channel, room } = self;
        let mut client = MuxFramesClient::new(Older::new(channel.clone(), PROGRAM))
            .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX);
        match client.show_packed(words).await {
            Ok(heard) => Ok(Roomed {
                heard: heard.into_inner(),
                _room: room,
            }),
            Err(status) => Err((Streams { channel, room }, status)),
        }
    }

    async fn watch(self) -> Result<Roomed<Streaming<api::Watched>>, Status> {
        let Streams { channel, room } = self;
        let mut client = MuxClient::new(Older::new(channel, PROGRAM))
            .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX);
        let heard = client.watch(api::WatchRequest {}).await?.into_inner();
        Ok(Roomed { heard, _room: room })
    }
}

type Asked = MuxClient<Older<Within<Channel>>>;

fn answered_within(channel: Channel, answer: Duration) -> Asked {
    let within = Within::new(channel, answer, |within| {
        Status::deadline_exceeded(unanswered(within))
    });
    MuxClient::new(Older::new(within, PROGRAM))
        .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX)
}

struct Server {
    client: Asked,
    making: Asked,
    gone: Gone,
    pid: Option<Pid>,
}

impl Server {
    fn matched(matched: Matched) -> Server {
        Server::matched_within(matched, ANSWER)
    }

    fn matched_within(matched: Matched, answer: Duration) -> Server {
        let Matched { channel, gone, pid } = matched;
        Server {
            making: answered_within(channel.clone(), MADE),
            client: answered_within(channel, answer),
            gone,
            pid,
        }
    }

    async fn here() -> Result<Option<Server>, Failure> {
        Server::here_at(&socket()?).await
    }

    async fn here_at(socket: &Path) -> Result<Option<Server>, Failure> {
        Server::here_within(socket, ANSWER).await
    }

    async fn here_within(socket: &Path, answer: Duration) -> Result<Option<Server>, Failure> {
        let reached = reached_within(socket, answer).await;
        match reached.map_err(|error| Failure::Own(unreached_at(socket, &error)))? {
            Reached::Matched(matched) => Ok(Some(Server::matched_within(matched, answer))),
            Reached::Unreached => Ok(None),
            Reached::Incompatible(incompatible) => Err(Failure::Own(incompatible.to_string())),
        }
    }

    fn here_blocking() -> Result<Option<Server>, Failure> {
        tasks::shared().block_on(Server::here())
    }

    async fn matched_or_stopped() -> Result<Option<Server>, Failure> {
        match reached_here().await? {
            Reached::Matched(matched) => Ok(Some(Server::matched(matched))),
            Reached::Unreached => Ok(None),
            Reached::Incompatible(incompatible) => {
                stop(&incompatible).await?;
                Ok(None)
            }
        }
    }

    fn matched_or_stopped_blocking() -> Result<Option<Server>, Failure> {
        tasks::shared().block_on(Server::matched_or_stopped())
    }

    async fn asked<T, F>(&self, asking: impl FnOnce(Asked) -> F) -> Result<T, Status>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        let _room = Room::asked()?;
        let answer = asking(self.client.clone()).await;
        self.went(answer).map(Response::into_inner)
    }

    fn make(&self, request: api::NewTerminalRequest) -> Result<api::NewTerminalResponse, Status> {
        tasks::shared().block_on(async {
            let _room = Room::asked()?;
            let answer = self.making.clone().new_terminal(request).await;
            self.went(answer).map(Response::into_inner)
        })
    }

    async fn shown(
        &self,
        words: impl tonic::IntoStreamingRequest<Message = api::FromViewer>,
    ) -> Result<Roomed<Streaming<api::ToViewer>>, Status> {
        let room = Room::asked()?;
        let heard = self
            .went(self.client.clone().show(words).await)?
            .into_inner();
        Ok(Roomed { heard, _room: room })
    }

    fn ask<T, F>(&self, asking: impl FnOnce(Asked) -> F) -> Result<T, Status>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        tasks::shared().block_on(self.asked(asking))
    }

    fn closed(&self, key: TerminalKey) -> Result<(), Failure> {
        let request = api::CloseTerminalRequest {
            terminal: Some(key.said()),
        };
        match self.ask(|mut client| async move { client.close_terminal(request).await }) {
            Ok(_) => Ok(()),
            Err(status) if status.code() == Code::NotFound => Ok(()),
            Err(status) => {
                let said = Reply::of(&status);
                match Unchanged::of(&status) {
                    Unchanged::Refused(_) => Err(Failure::Called(said)),
                    Unchanged::InDoubt(_) => {
                        let id = key.id;
                        let called = Failure::Called(said);
                        Err(Failure::Own(format!(
                            "{called}, and terminal {id} may close still"
                        )))
                    }
                }
            }
        }
    }

    fn goes(&self, status: &Status) -> bool {
        status.code() == Code::Unavailable || self.gone.is()
    }

    fn went<T>(&self, answer: Result<T, Status>) -> Result<T, Status> {
        let answer = answer.map_err(unavailable_if_broken);
        if let Err(status) = &answer
            && status.code() == Code::Unavailable
        {
            self.gone.mark_unavailable();
        }
        answer
    }
}

fn unavailable_if_broken(status: Status) -> Status {
    let broken = std::error::Error::source(&status)
        .is_some_and(<dyn std::error::Error>::is::<tonic::transport::Error>);
    if broken && status.code() != Code::Unavailable {
        let said = status.message();
        Status::unavailable(format!("lune-mux went while it was asked: {said}"))
    } else {
        status
    }
}

async fn reached_here() -> Result<Reached, Failure> {
    reached_by(&socket()?).await
}

async fn reached_by(socket: &Path) -> Result<Reached, Failure> {
    let reached = reached_at(socket).await;
    reached.map_err(|error| Failure::Own(unreached_at(socket, &error)))
}

fn reached_here_blocking() -> Result<Reached, Failure> {
    tasks::shared().block_on(reached_here())
}

enum WatchedExit {
    Watching(Exit),
    Gone,
    Unavailable,
}

fn watch_exit(pid: Pid) -> WatchedExit {
    match Exit::watch(pid) {
        Ok(Some(exit)) => WatchedExit::Watching(exit),
        Ok(None) => WatchedExit::Gone,
        Err(error) => {
            log::say(&format!("lune-mux (pid {pid}) exit watch failed: {error}"));
            WatchedExit::Unavailable
        }
    }
}

fn stop_blocking(incompatible: &Incompatible) -> Result<(), Failure> {
    tasks::shared().block_on(stop(incompatible))
}

enum StopWait {
    Exit(Pin<Box<dyn Future<Output = io::Result<()>> + Send>>),
    Folder(FolderWatch),
    Poll,
}

async fn stop(incompatible: &Incompatible) -> Result<(), Failure> {
    let unstopped =
        |why: String| Failure::Own(format!("{incompatible}, and is not stopped: {why}"));
    if let Some(pid) = incompatible.pid
        && Pid::from_raw(STARTED.load(Ordering::Relaxed)) == Some(pid)
    {
        let from = program();
        let from = from.display();
        return Err(Failure::Own(format!(
            "{incompatible}, though luned started it from {from}"
        )));
    }
    if incompatible.is_ahead() {
        return Err(Failure::Own(incompatible.left_be()));
    }
    let pid = incompatible
        .pid
        .ok_or_else(|| unstopped("the kernel names no pid for it".to_owned()))?;
    if pid == rustix::process::getpid() {
        return Err(unstopped(
            "its socket leads back to luned itself".to_owned(),
        ));
    }
    let socket = socket()?;
    let folder_watch = || {
        socket
            .parent()
            .map(|folder| FolderWatch::on(folder, FOLDER_NAMES))
    };
    let mut wait = match watch_exit(pid) {
        WatchedExit::Watching(exit) => match exit.signal(Signal::TERM) {
            Ok(()) => StopWait::Exit(Box::pin(exit.wait())),
            Err(rustix::io::Errno::SRCH) => StopWait::Poll,
            Err(error) => return Err(unstopped(error.to_string())),
        },
        WatchedExit::Gone => StopWait::Poll,
        WatchedExit::Unavailable => {
            let watch = folder_watch().map_or(StopWait::Poll, StopWait::Folder);
            match rustix::process::kill_process(pid, Signal::TERM) {
                Ok(()) => watch,
                Err(rustix::io::Errno::SRCH) => StopWait::Poll,
                Err(error) => return Err(unstopped(error.to_string())),
            }
        }
    };
    log::say(&format!("{incompatible}, and is stopped"));
    let stopped = Instant::now();
    let deadline = stopped + STOPPING;
    let mut answered = "it neither answers nor goes".to_owned();
    for _ in 0..STOP_CHECKS_MAX {
        wait = match wait {
            StopWait::Exit(exit_wait) => {
                match tokio::time::timeout_at(deadline.into(), exit_wait).await {
                    Ok(Err(error)) => {
                        log::say(&format!("lune-mux (pid {pid}) exit wait failed: {error}"));
                        folder_watch().map_or(StopWait::Poll, StopWait::Folder)
                    }
                    Ok(Ok(())) | Err(_) => StopWait::Poll,
                }
            }
            other => other,
        };
        let mark = match &mut wait {
            StopWait::Folder(folder_watch) => folder_watch.mark(),
            StopWait::Exit(_) | StopWait::Poll => None,
        };
        let check_until = deadline.max(Instant::now() + CONNECT);
        match tokio::time::timeout_at(check_until.into(), connect(&socket)).await {
            Ok(Ok(Reached::Incompatible(still))) if still.pid == incompatible.pid => {
                "it still answers".clone_into(&mut answered);
            }
            Ok(Ok(Reached::Unreached | Reached::Matched(_) | Reached::Incompatible(_))) => {
                return Ok(());
            }
            Ok(Err(error)) => answered = format!("its socket says {error}"),
            Err(_) => "it neither answers nor goes".clone_into(&mut answered),
        }
        if Instant::now() >= deadline {
            break;
        }
        let until = (Instant::now() + AGAIN).min(deadline);
        if let Some(mark) = mark {
            let _ = tokio::time::timeout_at(until.into(), mark.changed()).await;
        } else {
            tokio::time::sleep_until(until.into()).await;
        }
    }
    let waited = stopped.elapsed().as_millis();
    let runs = format!("{incompatible}, and {waited}ms after it was stopped {answered}");
    Err(Failure::Own(runs))
}

fn unanswered(within: Duration) -> String {
    format!("it did not answer in {}s", within.as_secs_f64())
}

pub(super) fn refused(status: &Status) -> Failure {
    Failure::Called(Reply::of(status))
}

pub(super) fn unreached_at(socket: &Path, error: &io::Error) -> String {
    assert!(
        socket.is_absolute(),
        "lune-mux's socket is found in an absolute folder"
    );
    format!("lune-mux at {}: {error}", socket.display())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    code: ErrorCode,
    said: String,
}

impl Reply {
    #[must_use]
    pub(crate) fn of(status: &Status) -> Reply {
        let code = ErrorCode::from_peer_i32(status.code() as i32);
        let said = match status.message() {
            "" => Code::from_i32(code.as_i32()).description().to_owned(),
            said => said.to_owned(),
        };
        Reply { code, said }
    }

    #[must_use]
    pub fn code(&self) -> ErrorCode {
        self.code
    }
}

impl fmt::Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.said)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown(u64);

impl Shown {
    #[must_use]
    pub fn of(shown: u64) -> Shown {
        Shown(shown)
    }

    #[must_use]
    pub fn said(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenDump {
    size: Size,
    vt: String,
}

impl ScreenDump {
    #[must_use]
    pub fn new(size: Size, vt: String) -> ScreenDump {
        ScreenDump { size, vt }
    }

    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    #[must_use]
    pub fn vt(&self) -> &str {
        &self.vt
    }
}

#[derive(Debug)]
pub struct Looked {
    pub text: String,
    pub shown: Shown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowsOutcome {
    Read(RowsRead),
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    Done,
    Changed,
}

pub fn socket() -> Result<PathBuf, Failure> {
    Ok(listened_in()?.join(SOCKET))
}

fn listened_in() -> Result<PathBuf, Failure> {
    folder::find().map_err(|unfound| Failure::Own(unfound.to_string()))
}

fn running_pid() -> Option<Pid> {
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    running.as_ref().map(|running| running.pid)
}

#[must_use]
pub fn running() -> Option<crate::api::RunningMux> {
    let running = RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()?;
    rustix::process::test_kill_process(running.pid).ok()?;
    let api::InfoResponse {
        version,
        built,
        protocol,
        protocol_min,
    } = running.said;
    Some(crate::api::RunningMux {
        version,
        built,
        protocol,
        protocol_min,
        pid: running.pid.as_raw_pid().unsigned_abs(),
    })
}

fn running_build(pid: Option<Pid>) -> Option<release::Build> {
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let running = running
        .as_ref()
        .filter(|running| Some(running.pid) == pid)?;
    release::Build::of(&running.said.version, running.said.built)
}

fn peer_gone_on_connect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
    )
}

fn peer_gone_on_cred(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotConnected | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
    )
}

pub(super) async fn connect(socket: &Path) -> io::Result<Reached> {
    connect_within(socket, BUILD).await
}

async fn connect_within(socket: &Path, answer: Duration) -> io::Result<Reached> {
    let stream = match UnixStream::connect(socket).await {
        Ok(stream) => stream,
        Err(error) if peer_gone_on_connect(&error) => {
            heard_ran(None);
            return Ok(Reached::Unreached);
        }
        Err(error) => return Err(error),
    };
    let (first, pid) = match mine(stream) {
        Ok(matched) => matched,
        Err(error) if peer_gone_on_cred(&error) => {
            heard_ran(None);
            return Ok(Reached::Unreached);
        }
        Err(error) => return Err(error),
    };
    let gone = Gone::default();
    let first = Tracked {
        stream: first,
        gone: gone.clone(),
    };
    let first = Arc::new(Mutex::new(Some(first)));
    let channel = match Endpoint::from_static("http://lune-mux")
        .connect_timeout(CONNECT)
        .initial_stream_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .connect_with_connector(service_fn(move |_: Uri| {
            let first = first.lock().unwrap_or_else(PoisonError::into_inner).take();
            async move {
                let gone = || io::Error::new(ErrorKind::NotConnected, "the server reached went");
                io::Result::Ok(TokioIo::new(first.ok_or_else(gone)?))
            }
        }))
        .await
    {
        Ok(channel) => channel,
        Err(_) if gone.is() => {
            heard_ran(None);
            return Ok(Reached::Unreached);
        }
        Err(error) => return Err(io::Error::other(error)),
    };
    if pid.is_some() && running_pid() == pid {
        heard_ran(Some(Ran {
            pid,
            build: running_build(pid),
        }));
        return Ok(Reached::Matched(Matched { channel, gone, pid }));
    }
    let mut client = MuxClient::new(channel.clone());
    let asked = tokio::time::timeout(answer, client.info(api::InfoRequest {})).await;
    let late = || {
        let late = format!("it did not say its build in {}s", answer.as_secs_f64());
        io::Error::new(ErrorKind::TimedOut, late)
    };
    let build = match asked.map_err(|_| late())? {
        Ok(info) => {
            let said = info.into_inner();
            let api::InfoResponse {
                version,
                built,
                protocol,
                protocol_min,
            } = &said;
            match release::of(version, *built, *protocol, *protocol_min) {
                release::Of::Compatible(peer) => {
                    if let Some(pid) = pid {
                        let running = Running { said, pid };
                        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = Some(running);
                    }
                    heard_ran(Some(Ran {
                        pid,
                        build: peer.build(),
                    }));
                    return Ok(Reached::Matched(Matched { channel, gone, pid }));
                }
                release::Of::Incompatible(incompatible) => Some(incompatible),
            }
        }
        Err(status) if status.code() == Code::Unimplemented => None,
        Err(status)
            if gone.is()
                && (status.code() == Code::Unavailable
                    || std::error::Error::source(&status).is_some()) =>
        {
            heard_ran(None);
            return Ok(Reached::Unreached);
        }
        Err(status) => return Err(io::Error::other(Reply::of(&status).to_string())),
    };
    heard_ran(Some(Ran {
        pid,
        build: build.as_ref().and_then(|build| build.peer().build()),
    }));
    Ok(Reached::Incompatible(Incompatible { pid, build }))
}

fn mine(stream: UnixStream) -> io::Result<(UnixStream, Option<Pid>)> {
    let peer = stream.peer_cred()?;
    if peer.uid() != rustix::process::getuid().as_raw() {
        let refusal = "another user's process listens on that socket";
        return Err(io::Error::new(ErrorKind::PermissionDenied, refusal));
    }
    Ok((stream, peer.pid().and_then(Pid::from_raw)))
}

fn opens(cwd: &Dir, runs: Runs<'_>, codex_worktree: Option<&Dir>) -> api::Opens {
    let cwd = cwd.as_str().to_owned();
    let launch = match runs {
        Runs::Shell(shell) => api::opens::Launch::Direct(api::opens::Direct {
            program: Some(api::Program {
                argv: vec![shell.as_str().to_owned()],
            }),
            ends: api::Ends::Closes.into(),
            env: Vec::new(),
        }),
        Runs::Command { program, args, env } => {
            let argv = std::iter::once(program.to_owned())
                .chain(args.iter().cloned())
                .collect();
            let env = env
                .iter()
                .map(|entry| api::EnvVar {
                    name: entry.name().to_owned(),
                    value: entry.value().to_owned(),
                })
                .collect();
            api::opens::Launch::Direct(api::opens::Direct {
                program: Some(api::Program { argv }),
                ends: api::Ends::Holds.into(),
                env,
            })
        }
        Runs::ResumeInShell { shell, argv, .. } => {
            api::opens::Launch::ResumeInShell(api::opens::ResumeInShell {
                shell: shell.as_str().to_owned(),
                argv: Some(api::Program {
                    argv: argv.words().to_vec(),
                }),
            })
        }
    };
    api::Opens {
        cwd,
        codex_worktree: codex_worktree.map(|dir| dir.as_str().to_owned()),
        launch: Some(launch),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Followed {
    Unreached { at: Instant },
    Incompatible,
    Ahead(String),
    Emptied { since: Instant },
    Lost(String),
    LetGo,
}

pub(super) enum Heard {
    Listing(api::Listing),
    Ended(Followed),
}

pub(super) fn heard(watched: Option<api::Watched>, since: Instant) -> Result<Heard, Failure> {
    use api::watched::ended::Why;
    let Some(watched) = watched else {
        return Err(Failure::Own(
            "lune-mux's watch ended with no word why".to_owned(),
        ));
    };
    let ended = match watched.is {
        Some(api::watched::Is::Listing(listing)) => return Ok(Heard::Listing(listing)),
        Some(api::watched::Is::Ended(ended)) => ended,
        None => return Err(Failure::Unread("lune-mux's watch said nothing".to_owned())),
    };
    let followed = match ended.why {
        Some(Why::Emptied(api::watched::Emptied {})) => Followed::Emptied { since },
        Some(Why::Unreached(api::watched::Unreached { why })) => Followed::Lost(why),
        None => {
            let unread = "lune-mux's watch ended, and why is unread".to_owned();
            return Err(Failure::Unread(unread));
        }
    };
    Ok(Heard::Ended(followed))
}

pub fn followed(
    mut told: impl FnMut(Vec<String>, TerminalsListed) -> bool,
) -> Result<Followed, Failure> {
    let at = Instant::now();
    let tasks = tasks::shared();
    let matched = match reached_here_blocking()? {
        Reached::Matched(matched) => matched,
        Reached::Unreached => return Ok(Followed::Unreached { at }),
        Reached::Incompatible(incompatible) if incompatible.is_ahead() => {
            return Ok(Followed::Ahead(incompatible.left_be()));
        }
        Reached::Incompatible(incompatible) => {
            stop_blocking(&incompatible)?;
            return Ok(Followed::Incompatible);
        }
    };
    let mux = matched.pid.map(MuxInstance);
    let streams = matched.streams(Room::asked().map_err(|status| refused(&status))?);
    let since = Instant::now();
    let watched = tasks.block_on(streams.watch());
    let mut stream = watched.map_err(|status| refused(&status))?;
    loop {
        let watched = tasks.block_on(stream.message());
        let listing = match heard(watched.map_err(|status| refused(&status))?, since)? {
            Heard::Listing(listing) => listing,
            Heard::Ended(followed) => return Ok(followed),
        };
        let placed_up_to = NonZeroU32::new(listing.placed_up_to);
        let (terminals, mut unread, unsaid) = terminals(listing.terminals);
        let scope = if unread.is_empty() {
            let watermark = mux
                .zip(placed_up_to)
                .map(|(mux, placed_up_to)| PlacedWatermark::new(mux, placed_up_to));
            ListingScope::Whole { watermark }
        } else {
            ListingScope::Partial
        };
        unread.extend(unsaid);
        if !told(
            unread,
            TerminalsListed {
                terminals,
                scope,
                since,
            },
        ) {
            return Ok(Followed::LetGo);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MuxInstance(Pid);

impl MuxInstance {
    #[cfg(test)]
    #[must_use]
    pub(crate) fn from_raw(pid: i32) -> MuxInstance {
        MuxInstance(Pid::from_raw(pid).expect("test mux pid is non-zero"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedWatermark {
    mux: MuxInstance,
    placed_up_to: NonZeroU32,
}

impl PlacedWatermark {
    #[must_use]
    pub fn new(mux: MuxInstance, placed_up_to: NonZeroU32) -> PlacedWatermark {
        PlacedWatermark { mux, placed_up_to }
    }

    #[must_use]
    pub fn covers(self, mux: Option<MuxInstance>, key: TerminalKey) -> bool {
        mux == Some(self.mux) && self.placed_up_to >= key.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListingScope {
    Partial,
    Whole { watermark: Option<PlacedWatermark> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalsListed {
    pub terminals: BTreeMap<TerminalKey, Terminal>,
    pub scope: ListingScope,
    pub since: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedTags {
    pub tags: Vec<(Tag, TerminalKey)>,
    pub mux: Option<MuxInstance>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    pub tag: Tag,
    pub size: Option<Size>,
    pub cwd: Option<Cwd>,
    pub title: String,
    pub is: Is,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Is {
    Ended {
        exit: lune_domain::flows::TerminalExit,
        statuses: EndedProgramStatuses,
    },
    Running {
        root: AgentPid,
        front: Option<Foreground>,
        doing: Option<Doing>,
        resumes: Option<Box<TerminalResumes>>,
        statuses: ProgramStatuses,
        viewers: u32,
        last_input_at: Option<SystemTime>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Foreground {
    pub pid: AgentPid,
    pub argv: Vec<String>,
}

pub(super) fn terminals(
    mut listed: Vec<api::Terminal>,
) -> (BTreeMap<TerminalKey, Terminal>, Vec<String>, Vec<String>) {
    let (mut unread, mut unsaid) = (Vec::new(), Vec::new());
    if listed.len() > lune_protocol::MUX_TERMINALS_MAX {
        unread.push(format!(
            "lune-mux listed {} terminals, over the limit of {}",
            listed.len(),
            lune_protocol::MUX_TERMINALS_MAX,
        ));
        listed.truncate(lune_protocol::MUX_TERMINALS_MAX);
    }
    let mut terminals: BTreeMap<TerminalKey, Terminal> = BTreeMap::new();
    let mut ids = HashSet::with_capacity(listed.len());
    for terminal in listed {
        match terminal_of(terminal) {
            Ok((key, _, _)) if !ids.insert(key.id) => {
                unread.push(format!("terminal {} is listed twice", key.id));
            }
            Ok((key, read, warnings)) => {
                unsaid.extend(warnings);
                assert!(
                    terminals.insert(key, read).is_none(),
                    "unique id implies unique key"
                );
            }
            Err(why) => unread.push(why),
        }
    }
    assert!(terminals.len() <= lune_protocol::MUX_TERMINALS_MAX);
    (terminals, unread, unsaid)
}

fn terminal_of(terminal: api::Terminal) -> Result<(TerminalKey, Terminal, Vec<String>), String> {
    let key = TerminalKey::read(terminal.key)?;
    let tag = Tag::parse(terminal.tag).map_err(|why| format!("terminal {}'s tag {why}", key.id))?;
    let size = terminal.size.map(|size| Size::of(size.columns, size.rows));
    let size = size
        .transpose()
        .map_err(|why| format!("terminal {}'s size: {why}", key.id))?;
    let mut warnings = Vec::new();
    let cwd = match Cwd::parse_normalized(&terminal.cwd) {
        Ok(cwd) => Some(cwd),
        Err(why) => {
            warnings.push(format!("terminal {}'s cwd: {why}", key.id));
            None
        }
    };
    let is = match terminal.program {
        None => return Err(format!("terminal {} runs nothing it says", key.id)),
        Some(api::terminal::Program::Ended(exit)) => {
            let ended_statuses = exit.statuses;
            let exit = match exit.how {
                Some(api::exit::How::Code(code)) => lune_domain::flows::TerminalExit::Code(code),
                Some(api::exit::How::Signal(signal)) => {
                    lune_domain::flows::TerminalExit::Signal(signal)
                }
                None => lune_domain::flows::TerminalExit::Unknown,
            };
            let (statuses, status_warnings) =
                EndedProgramStatuses::of_ended_mux(ended_statuses, key.id.get())?;
            warnings.extend(status_warnings);
            Is::Ended { exit, statuses }
        }
        Some(api::terminal::Program::Runs(runs)) => {
            let root = AgentPid::new(runs.pid)
                .ok_or_else(|| format!("terminal {}'s pid {} is invalid", key.id, runs.pid))?;
            let front = match runs.foreground {
                Some(front) => {
                    if let Some(pid) = AgentPid::new(front.pid) {
                        if front.argv.is_empty() {
                            warnings.push(format!("terminal {}'s foreground has no argv", key.id));
                            None
                        } else {
                            Some(Foreground {
                                pid,
                                argv: front.argv,
                            })
                        }
                    } else {
                        warnings.push(format!(
                            "terminal {}'s foreground pid {} is invalid",
                            key.id, front.pid
                        ));
                        None
                    }
                }
                None => None,
            };
            let doing = match runs.ran.as_ref().map(Doing::of_mux).transpose() {
                Ok(doing) => doing,
                Err(why) => {
                    warnings.push(format!("terminal {}'s shell: {why}", key.id));
                    None
                }
            };
            let (resumes, resume_warnings) = TerminalResumes::of_mux(runs.resumes, key.id.get());
            warnings.extend(resume_warnings);
            let (statuses, status_warnings) = ProgramStatuses::of_mux(runs.statuses, key.id.get())?;
            warnings.extend(status_warnings);
            let last_input_at = runs.last_input_at.and_then(|ts| {
                if let Ok(at) = SystemTime::try_from(ts) {
                    Some(at)
                } else {
                    warnings.push(format!("terminal {}'s last_input_at is invalid", key.id));
                    None
                }
            });
            Is::Running {
                root,
                front,
                doing,
                resumes: resumes.map(Box::new),
                statuses,
                viewers: runs.viewers,
                last_input_at,
            }
        }
    };
    let title = terminal.title;
    Ok((
        key,
        Terminal {
            tag,
            size,
            cwd,
            title,
            is,
        },
        warnings,
    ))
}

pub struct Terminals;

impl Terminals {
    pub fn made(
        &self,
        cwd: &Dir,
        runs: Runs<'_>,
        tag: Tag,
        size: Size,
    ) -> Result<TerminalKey, Failure> {
        Self::made_in_worktree(cwd, runs, None, tag, size).map(|(key, _)| key)
    }

    pub(crate) fn made_in_worktree(
        cwd: &Dir,
        runs: Runs<'_>,
        codex_worktree: Option<&Dir>,
        tag: Tag,
        size: Size,
    ) -> Result<(TerminalKey, Option<MuxInstance>), Failure> {
        let opens = opens(cwd, runs, codex_worktree);
        let (columns, rows) = size.get();
        let size = Some(api::Size {
            columns: columns.into(),
            rows: rows.into(),
        });
        let request = api::NewTerminalRequest {
            opens: Some(opens),
            tag: tag.into_bytes(),
            size,
        };
        let (server, made) = on_started(|server| server.make(request.clone()))?;
        let key = TerminalKey::read(made.terminal).map_err(Failure::Unread)?;
        Ok((key, server.pid.map(MuxInstance)))
    }

    pub fn tagged(&self, tag: &[u8]) -> Result<Option<TerminalKey>, Failure> {
        Ok(tags_of(listed()?)?
            .into_iter()
            .find(|(listed_tag, _)| listed_tag.as_bytes() == tag)
            .map(|(_, key)| key))
    }

    pub fn tags(&self) -> Result<Vec<(Tag, TerminalKey)>, Failure> {
        Self::tags_with_mux().map(|listed| listed.tags)
    }

    pub(crate) fn tags_with_mux() -> Result<ListedTags, Failure> {
        let (listed, mux) = listed_with_mux()?;
        let tags = tags_of(listed)?;
        Ok(ListedTags { tags, mux })
    }

    pub fn ensure_answering(&self) -> Result<(), Failure> {
        let _ = on_started(|server| {
            server.ask(|mut client| async move { client.info(api::InfoRequest {}).await })
        })?;
        Ok(())
    }

    pub fn terminal(&self, wanted: TerminalKey) -> Result<Option<Terminal>, Failure> {
        let (map, _, _) = terminals(listed()?);
        Ok(map.get(&wanted).cloned())
    }

    pub async fn typed(&self, pastes: &[(TerminalKey, &Line)]) -> Result<(), Failure> {
        use api::from_viewer::Event;
        assert!(!pastes.is_empty(), "a paste is asked for");
        assert!(pastes.len() <= VIEWS_MAX, "no more pastes than terminals");
        let said = |event| api::FromViewer { event: Some(event) };
        let hello = api::Greeting {
            colours: Some(colours(None, None)),
            runs_in: None,
            scroll_frames: false,
            client_session_id: None,
        };
        let terminals = pastes.iter().map(|(key, _)| key.said()).collect();
        let mut words = vec![
            said(Event::Hello(hello)),
            said(Event::Showing(api::Showing { terminals })),
        ];
        for (key, line) in pastes {
            assert!(
                !line.as_str().contains('\n'),
                "a pasted line holds no newline to run it"
            );
            let paste = api::typed::Event::Paste(api::Paste {
                text: line.as_str().to_owned(),
            });
            let typed = api::Typed {
                terminal: Some(key.said()),
                event: Some(paste),
                seq: None,
            };
            words.push(said(Event::Typed(typed)));
        }
        assert_eq!(
            words.len(),
            pastes.len() + 2,
            "a hello, a showing and one word per paste"
        );
        let refusals_max = 2 * pastes.len();
        let server = server().await?;
        let deadline = tokio::time::Instant::now() + ANSWER;
        let shown = server.shown(tokio_stream::iter(words)).await;
        let mut heard = shown.map_err(|status| refused(&status))?;
        let drained = async move {
            let mut reasons = Vec::new();
            while let Some(word) = heard.message().await? {
                if let Some(api::to_viewer::Event::Refused(refusal)) = word.event {
                    reasons.push(refusal.reason);
                }
                if reasons.len() >= refusals_max {
                    break;
                }
            }
            Ok::<_, Status>(reasons)
        };
        let kept = || Failure::Own("lune-mux kept showing the pastes too long".to_owned());
        let reasons = tokio::time::timeout_at(deadline, drained)
            .await
            .map_err(|_| kept())?;
        let reasons = reasons.map_err(|status| refused(&status))?;
        assert!(
            reasons.len() <= refusals_max,
            "the drain stops at its most refusals"
        );
        if reasons.is_empty() {
            Ok(())
        } else {
            Err(Failure::Called(Reply {
                code: ErrorCode::Unknown,
                said: reasons.join("; "),
            }))
        }
    }

    pub async fn sized(&self, key: TerminalKey, size: Size) -> Result<(), Failure> {
        let (columns, rows) = size.get();
        let size = Some(api::Size {
            columns: columns.into(),
            rows: rows.into(),
        });
        let request = api::SizeTerminalRequest {
            terminal: Some(key.said()),
            size,
        };
        let server = server().await?;
        let asked = server.asked(|mut client| async move { client.size_terminal(request).await });
        asked.await.map(drop).map_err(|status| refused(&status))
    }

    pub fn screen(&self, key: TerminalKey) -> Result<ScreenDump, Failure> {
        let api::DumpResponse { text, size } = Self::dump(key, api::Dumped::Screen)?;
        let size = size_heard("a dump of a screen", size).map_err(Failure::Own)?;
        Ok(ScreenDump::new(size, text))
    }

    pub fn text(&self, key: TerminalKey) -> Result<String, Failure> {
        Ok(Self::dump(key, api::Dumped::Text)?.text)
    }

    pub fn made_at(
        socket: &Path,
        cwd: &Dir,
        runs: Runs<'_>,
        tag: Tag,
        size: Size,
    ) -> Result<TerminalKey, Failure> {
        let opens = opens(cwd, runs, None);
        let (columns, rows) = size.get();
        let request = api::NewTerminalRequest {
            opens: Some(opens),
            tag: tag.into_bytes(),
            size: Some(api::Size {
                columns: columns.into(),
                rows: rows.into(),
            }),
        };
        let server = tasks::shared()
            .block_on(Server::here_at(socket))?
            .ok_or_else(|| Failure::Own("lune-mux does not run".to_owned()))?;
        let made = server.make(request).map_err(|status| refused(&status))?;
        TerminalKey::read(made.terminal).map_err(Failure::Unread)
    }

    pub fn rows_reader_at(socket: &Path) -> Result<RowsReader, Failure> {
        tasks::shared().block_on(RowsReader::connect_at(socket, ANSWER))
    }

    pub fn read_rows(
        &self,
        key: TerminalKey,
        from: u32,
        count: lune_protocol::ReadRowsCount,
        expected_epoch: Option<u64>,
    ) -> Result<RowsOutcome, Failure> {
        let server = server_blocking()?;
        read_rows_with(&server, key, from, count, expected_epoch)
    }

    pub fn read_rows_at(
        socket: &Path,
        key: TerminalKey,
        from: u32,
        count: lune_protocol::ReadRowsCount,
        expected_epoch: Option<u64>,
    ) -> Result<RowsOutcome, Failure> {
        Self::rows_reader_at(socket)?.read_rows(key, from, count, expected_epoch)
    }

    pub fn closed_at(socket: &Path, key: TerminalKey) -> Result<(), Failure> {
        let server = tasks::shared()
            .block_on(Server::here_at(socket))?
            .ok_or_else(|| Failure::Own("lune-mux does not run".to_owned()))?;
        let request = api::CloseTerminalRequest {
            terminal: Some(key.said()),
        };
        match server.ask(|mut client| async move { client.close_terminal(request).await }) {
            Ok(_) => Ok(()),
            Err(status) if status.code() == Code::NotFound => Ok(()),
            Err(status) => Err(refused(&status)),
        }
    }

    fn dump(key: TerminalKey, dumped: api::Dumped) -> Result<api::DumpResponse, Failure> {
        let request = api::DumpRequest {
            dumped: dumped.into(),
            terminal: Some(key.said()),
        };
        let asked = server_blocking()?.ask(|mut client| async move { client.dump(request).await });
        asked.map_err(|status| refused(&status))
    }

    pub fn dumped(
        &self,
        key: TerminalKey,
        dumped: api::Dumped,
    ) -> Result<api::DumpResponse, Failure> {
        Self::dump(key, dumped)
    }

    pub fn looked(&self, key: TerminalKey) -> Result<Looked, Failure> {
        let request = api::LookRequest {
            terminal: Some(key.said()),
        };
        let asked = server_blocking()?.ask(|mut client| async move { client.look(request).await });
        let api::Looked { text, shown } = asked.map_err(|status| refused(&status))?;
        Ok(Looked {
            text,
            shown: Shown(shown),
        })
    }

    pub fn pressed(
        &self,
        key: TerminalKey,
        shown: Shown,
        pressed: Vec<api::pressed::Event>,
    ) -> Result<Pressed, Failure> {
        assert!(!pressed.is_empty(), "something is pressed");
        assert!(
            pressed.len() <= PRESSES_MAX,
            "no more presses than an answer takes"
        );
        self.send_pressed(key, shown, pressed)
    }

    pub fn send_pressed(
        &self,
        key: TerminalKey,
        shown: Shown,
        pressed: Vec<api::pressed::Event>,
    ) -> Result<Pressed, Failure> {
        assert!(!pressed.is_empty(), "something is pressed");
        assert!(
            pressed.len() <= SEND_PRESSES_MAX,
            "no more presses than lune-mux takes"
        );
        let pressed = pressed
            .into_iter()
            .map(|event| api::Pressed { event: Some(event) });
        let request = api::PressRequest {
            terminal: Some(key.said()),
            shown: Some(shown.0),
            pressed: pressed.collect(),
        };
        match server_blocking()?.ask(|mut client| async move { client.press(request).await }) {
            Ok(api::PressResponse {}) => Ok(Pressed::Done),
            Err(status) if status.code() == Code::Aborted => Ok(Pressed::Changed),
            Err(status) => Err(refused(&status)),
        }
    }

    pub fn closed(&self, key: TerminalKey) -> Result<(), Failure> {
        server_blocking()?.closed(key)
    }

    pub fn stopped(&self, key: TerminalKey) -> Result<(), Failure> {
        stopped_at(&socket()?, key)
    }
}

pub struct RowsReader {
    server: Server,
}

impl RowsReader {
    pub async fn connect_at(socket: &Path, answer: Duration) -> Result<Self, Failure> {
        let server = Server::here_within(socket, answer)
            .await?
            .ok_or_else(|| Failure::Own("lune-mux does not run".to_owned()))?;
        Ok(Self { server })
    }

    pub async fn read_rows_async(
        &self,
        key: TerminalKey,
        from: u32,
        count: lune_protocol::ReadRowsCount,
        expected_epoch: Option<u64>,
    ) -> Result<RowsOutcome, Failure> {
        read_rows_with_async(&self.server, key, from, count, expected_epoch).await
    }

    pub fn read_rows(
        &self,
        key: TerminalKey,
        from: u32,
        count: lune_protocol::ReadRowsCount,
        expected_epoch: Option<u64>,
    ) -> Result<RowsOutcome, Failure> {
        read_rows_with(&self.server, key, from, count, expected_epoch)
    }
}

fn read_rows_with(
    server: &Server,
    key: TerminalKey,
    from: u32,
    count: lune_protocol::ReadRowsCount,
    expected_epoch: Option<u64>,
) -> Result<RowsOutcome, Failure> {
    tasks::shared().block_on(read_rows_with_async(
        server,
        key,
        from,
        count,
        expected_epoch,
    ))
}

async fn read_rows_with_async(
    server: &Server,
    key: TerminalKey,
    from: u32,
    count: lune_protocol::ReadRowsCount,
    expected_epoch: Option<u64>,
) -> Result<RowsOutcome, Failure> {
    let request = api::ReadRowsRequest {
        terminal: Some(key.said()),
        from: Some(from),
        count: count.get(),
        expected_epoch,
    };
    let response = match server
        .asked(|mut client| async move { client.read_rows(request).await })
        .await
    {
        Ok(response) => response,
        Err(status) if status.code() == Code::Aborted => return Ok(RowsOutcome::Changed),
        Err(status) => return Err(refused(&status)),
    };
    let read = RowsRead::heard(response).map_err(Failure::Own)?;
    if read.from() != from {
        return Err(Failure::Unread(format!(
            "read rows started at {}, expected {from}",
            read.from()
        )));
    }
    let count_max = count.as_usize();
    if read.lines().len() > count_max {
        return Err(Failure::Unread(format!(
            "read rows returned {} lines, more than the {count} requested",
            read.lines().len()
        )));
    }
    assert_eq!(read.from(), from);
    assert!(read.lines().len() <= count_max);
    Ok(RowsOutcome::Read(read))
}

pub(super) fn tags_of(listed: Vec<api::Terminal>) -> Result<Vec<(Tag, TerminalKey)>, Failure> {
    if listed.len() > lune_protocol::MUX_TERMINALS_MAX {
        return Err(Failure::Unread(format!(
            "lune-mux listed {} terminals, over the limit of {}",
            listed.len(),
            lune_protocol::MUX_TERMINALS_MAX,
        )));
    }
    let listed_count = listed.len();
    assert!(listed_count <= lune_protocol::MUX_TERMINALS_MAX);
    let mut ids = HashSet::with_capacity(listed_count);
    let mut tags = Vec::with_capacity(listed_count);
    for terminal in listed {
        let key = TerminalKey::read(terminal.key).map_err(Failure::Unread)?;
        if !ids.insert(key.id) {
            return Err(Failure::Unread(format!(
                "terminal {} is listed twice",
                key.id
            )));
        }
        let tag = Tag::parse(terminal.tag)
            .map_err(|why| Failure::Unread(format!("terminal {}'s tag {why}", key.id)))?;
        tags.push((tag, key));
    }
    assert_eq!(tags.len(), listed_count);
    assert!(tags.len() <= lune_protocol::MUX_TERMINALS_MAX);
    Ok(tags)
}

fn listed() -> Result<Vec<api::Terminal>, Failure> {
    listed_with_mux().map(|(terminals, _)| terminals)
}

fn listed_with_mux() -> Result<(Vec<api::Terminal>, Option<MuxInstance>), Failure> {
    listed_at_with_mux(&socket()?)
}

#[cfg(test)]
fn listed_at(socket: &Path) -> Result<Vec<api::Terminal>, Failure> {
    listed_at_with_mux(socket).map(|(terminals, _)| terminals)
}

fn listed_at_with_mux(socket: &Path) -> Result<(Vec<api::Terminal>, Option<MuxInstance>), Failure> {
    let deadline = Instant::now() + MAKING;
    loop {
        if Instant::now() >= deadline {
            return Err(Failure::Own(
                "no lune-mux listed its terminals in time".to_owned(),
            ));
        }
        let Some(server) = tasks::shared().block_on(Server::here_at(socket))? else {
            return Ok((Vec::new(), None));
        };
        let listed = server.ask(|mut client| async move { client.list(api::ListRequest {}).await });
        match listed {
            Ok(listed) => return Ok((listed.terminals, server.pid.map(MuxInstance))),
            Err(status) if server.goes(&status) => gone_by(&server, deadline)?,
            Err(status) => return Err(refused(&status)),
        }
    }
}

fn stopped_at(socket: &Path, key: TerminalKey) -> Result<(), Failure> {
    match tasks::shared().block_on(Server::here_at(socket))? {
        Some(server) => server.closed(key),
        None => Ok(()),
    }
}

async fn server() -> Result<Server, Failure> {
    Server::here().await?.ok_or_else(runs_no_more)
}

fn server_blocking() -> Result<Server, Failure> {
    Server::here_blocking()?.ok_or_else(runs_no_more)
}

fn runs_no_more() -> Failure {
    Failure::Own("lune-mux runs no more".to_owned())
}

fn on_started<T>(
    mut ask: impl FnMut(&Server) -> Result<T, Status>,
) -> Result<(Server, T), Failure> {
    let deadline = Instant::now() + MAKING;
    loop {
        if Instant::now() >= deadline {
            return Err(Failure::Own("no lune-mux answered in time".to_owned()));
        }
        let server = match Server::matched_or_stopped_blocking()? {
            Some(server) => server,
            None => started(deadline)?,
        };
        match ask(&server) {
            Ok(answer) => return Ok((server, answer)),
            Err(status) if server.goes(&status) => gone_by(&server, deadline)?,
            Err(status) => return Err(refused(&status)),
        }
    }
}

fn gone_by(server: &Server, deadline: Instant) -> Result<(), Failure> {
    let exit = match server.pid {
        Some(pid) => match watch_exit(pid) {
            WatchedExit::Watching(exit) => Some(exit),
            WatchedExit::Gone => return Ok(()),
            WatchedExit::Unavailable => None,
        },
        None => None,
    };
    let gone = server.gone.clone();
    let went = tasks::shared().block_on(async move {
        let mut closed = pin!(gone.closed());
        let mut exit_wait = exit.map(|exit| Box::pin(exit.wait()));
        let wait = std::future::poll_fn(|cx| {
            if closed.as_mut().poll(cx).is_ready() {
                return Poll::Ready(true);
            }
            if let Some(wait) = exit_wait.as_mut()
                && let Poll::Ready(outcome) = wait.as_mut().poll(cx)
            {
                exit_wait = None;
                match outcome {
                    Ok(()) => return Poll::Ready(true),
                    Err(error) => {
                        log::say(&format!("lune-mux exit wait failed: {error}"));
                    }
                }
            }
            Poll::Pending
        });
        tokio::time::timeout_at(deadline.into(), wait)
            .await
            .unwrap_or(false)
    });
    if went {
        Ok(())
    } else {
        Err(Failure::Own(
            "the lune-mux that ends did not go in time".to_owned(),
        ))
    }
}

fn lock_held(folder: &Path) -> Result<bool, Failure> {
    let path = folder.join(LOCK);
    let lock = match fs::File::open(&path) {
        Ok(lock) => lock,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Failure::Own(format!("{}: {error}", path.display()))),
    };
    match lock.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => {
            Err(Failure::Own(format!("{}: {error}", path.display())))
        }
    }
}

fn started(deadline: Instant) -> Result<Server, Failure> {
    let folder = listened_in()?;
    let mut watch = FolderWatch::on(&folder, FOLDER_NAMES);
    tasks::shared().block_on(async move {
        for _ in 0..START_SPAWNS_MAX {
            let (mut started, child_watch) = Started::spawned(&folder)?;
            match listened(&mut started, child_watch, &folder, &mut watch, deadline).await {
                Ok(Some(server)) => {
                    started.reaped();
                    return Ok(server);
                }
                Ok(None) => started.reaped(),
                Err(why) => return Err(started.given_up(why)),
            }
            let again = (Instant::now() + AGAIN).min(deadline);
            for _ in 0..START_WAITS_MAX {
                let mark = watch.mark();
                if let Some(server) = Server::matched_or_stopped().await? {
                    return Ok(server);
                }
                if !lock_held(&folder)? {
                    break;
                }
                if Instant::now() >= again {
                    break;
                }
                if let Some(mark) = mark {
                    if tokio::time::timeout_at(again.into(), mark.changed())
                        .await
                        .is_err()
                    {
                        break;
                    }
                } else {
                    tokio::time::sleep_until(again.into()).await;
                    break;
                }
            }
            if Instant::now() >= deadline {
                return Err(Failure::Own(
                    "another lune-mux held its folder too long".to_owned(),
                ));
            }
        }
        Err(Failure::Own(
            "another lune-mux held its folder too long".to_owned(),
        ))
    })
}

#[derive(Clone, Copy)]
enum Woke {
    Folder,
    Process,
    TimedOut,
}

enum ExitWait {
    Watching(Pin<Box<dyn Future<Output = io::Result<()>> + Send>>),
    Exited,
    Unavailable,
}

async fn listened(
    started: &mut Started,
    child_watch: ChildWatch,
    folder: &Path,
    watch: &mut FolderWatch,
    deadline: Instant,
) -> Result<Option<Server>, Failure> {
    let socket = folder.join(SOCKET);
    let mut ready_wait = Some(Box::pin(process::read_ready_line(
        child_watch.stdout,
        LISTENING,
    )));
    let mut exit_wait = match child_watch.exit {
        WatchedExit::Watching(exit) => ExitWait::Watching(Box::pin(exit.wait())),
        WatchedExit::Gone => ExitWait::Exited,
        WatchedExit::Unavailable => ExitWait::Unavailable,
    };
    let mut bind_retries = 0_u8;
    for _ in 0..LISTEN_CHECKS_MAX {
        let mark = watch.mark();
        match reached_here().await? {
            Reached::Matched(matched) => return Ok(Some(Server::matched(matched))),
            Reached::Unreached => {}
            Reached::Incompatible(incompatible) => {
                stop(&incompatible).await?;
                continue;
            }
        }
        let unread = |error| Failure::Own(format!("the lune-mux started is unread: {error}"));
        let ended = started.child.try_wait().map_err(unread)?;
        match ended {
            None => {}
            Some(status) if status.code() == Some(i32::from(ANOTHER_RUNS)) => return Ok(None),
            Some(status) => {
                return Err(Failure::Own(format!(
                    "lune-mux ended as it started, with {status}"
                )));
            }
        }
        if Instant::now() >= deadline {
            return Err(Failure::Own("lune-mux did not listen in time".to_owned()));
        }
        let child_exited = matches!(exit_wait, ExitWait::Exited);
        let child_exit_unavailable = matches!(exit_wait, ExitWait::Unavailable);
        let retry_bind = !child_exited && socket.exists() && bind_retries < BIND_RETRIES_MAX;
        if retry_bind {
            bind_retries += 1;
        }
        let until = if child_exited || retry_bind {
            (Instant::now() + BIND_RETRY).min(deadline)
        } else if mark.is_none() || child_exit_unavailable {
            (Instant::now() + AGAIN).min(deadline)
        } else {
            deadline
        };
        let mut changed = pin!(async {
            match mark {
                Some(mark) => mark.changed().await,
                None => std::future::pending().await,
            }
        });
        let wait = std::future::poll_fn(|cx| {
            if let Some(wait) = ready_wait.as_mut()
                && let Poll::Ready(outcome) = wait.as_mut().poll(cx)
            {
                ready_wait = None;
                match outcome {
                    Ok(ReadyLine::Matched | ReadyLine::Ended) => {}
                    Ok(ReadyLine::Overflow) => {
                        log::say("lune-mux stdout passed its readiness byte limit");
                    }
                    Err(error) => {
                        log::say(&format!("lune-mux stdout readiness read failed: {error}"));
                    }
                }
                return Poll::Ready(Woke::Process);
            }
            if let ExitWait::Watching(wait) = &mut exit_wait
                && let Poll::Ready(outcome) = wait.as_mut().poll(cx)
            {
                exit_wait = match outcome {
                    Ok(()) => ExitWait::Exited,
                    Err(error) => {
                        log::say(&format!("lune-mux exit wait failed: {error}"));
                        ExitWait::Unavailable
                    }
                };
                return Poll::Ready(Woke::Process);
            }
            if changed.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Woke::Folder);
            }
            Poll::Pending
        });
        let woke = tokio::time::timeout_at(until.into(), wait)
            .await
            .unwrap_or(Woke::TimedOut);
        if matches!(woke, Woke::Folder) {
            bind_retries = 0;
        }
    }
    Err(Failure::Own("lune-mux did not listen in time".to_owned()))
}

struct ChildWatch {
    stdout: ChildStdout,
    exit: WatchedExit,
}

struct Started {
    child: Child,
    reaper: SyncSender<Child>,
}

impl Started {
    fn spawned(folder: &Path) -> Result<(Started, ChildWatch), Failure> {
        let (reaper, handed) = mpsc::sync_channel::<Child>(1);
        let reaping = move || {
            if let Ok(mut child) = handed.recv()
                && let Err(error) = child.wait()
            {
                log::say(&format!("lune-mux was not reaped: {error}"));
            }
        };
        let thread = thread::Builder::new()
            .name("lune-mux".to_owned())
            .spawn(reaping);
        thread.map_err(|error| Failure::Own(format!("no thread to reap lune-mux: {error}")))?;
        let program = program();
        let mut command = Command::new(&program);
        command.arg(folder);
        in_no_terminal(&mut command);
        command
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let spawned = crate::program::spawn(&mut command);
        let unstarted = |error| Failure::Own(format!("{}: {error}", program.display()));
        let mut child = spawned.map_err(unstarted)?;
        let pid = Pid::from_child(&child);
        STARTED.store(pid.as_raw_pid(), Ordering::Relaxed);
        let stdout = child.stdout.take().expect("its stdout is piped");
        let exit = watch_exit(pid);
        Ok((Started { child, reaper }, ChildWatch { stdout, exit }))
    }

    fn reaped(self) {
        self.reaper
            .send(self.child)
            .expect("the thread waits for the server to reap");
    }

    fn given_up(mut self, why: Failure) -> Failure {
        if let Err(error) = self.child.kill() {
            log::say(&format!(
                "luned gave up, as {why}, and did not kill it: {error}"
            ));
        }
        self.reaped();
        why
    }
}

fn program() -> PathBuf {
    let installed = INSTALLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(installed) = installed.filter(|installed| installed.is_file()) {
        return installed;
    }
    let beside = env::current_exe()
        .and_then(fs::canonicalize)
        .ok()
        .and_then(|this| Some(this.parent()?.join(PROGRAM)))
        .filter(|program| Path::is_file(program));
    beside.unwrap_or_else(|| PathBuf::from(PROGRAM))
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::num::NonZeroU32;
    use std::time::SystemTime;

    use lune_domain::mux::OwnMade;
    use lune_protocol::shell::Front;

    use super::*;

    fn runs_here() {
        lune_protocol::stamp!();
        let said = api::InfoResponse {
            version: release::VERSION.to_owned(),
            built: release::built(),
            protocol: Some(lune_protocol::PROTOCOL),
            protocol_min: Some(lune_protocol::PROTOCOL_MIN),
        };
        let pid = rustix::process::getpid();
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Running { said, pid });
    }

    #[test]
    fn luned_refuses_to_stop_a_lune_mux_whose_socket_leads_back_to_it() {
        lune_protocol::stamp!();
        let itself = Incompatible {
            pid: Some(rustix::process::getpid()),
            build: None,
        };
        let refused = stop_blocking(&itself);
        let Err(Failure::Own(why)) = refused else {
            panic!("luned stops itself: {refused:?}");
        };
        assert!(
            why.ends_with("its socket leads back to luned itself"),
            "{why}"
        );
    }

    #[test]
    fn luned_keeps_one_connection_to_lune_mux_until_it_goes() {
        let tasks = crate::tasks::shared();
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        runs_here();
        let matched = || match tasks.block_on(reached_at(&socket)) {
            Ok(Reached::Matched(matched)) => matched,
            Ok(Reached::Unreached | Reached::Incompatible(_)) => panic!("lune-mux is not matched"),
            Err(error) => panic!("lune-mux is not reached: {error}"),
        };
        let first = matched();
        let (accepted, _) = lune_waits::eventually("luned connects", || listener.accept().ok());
        let _again = matched();
        let _also = matched();
        let taken = listener.accept();
        assert!(taken.is_err(), "a channel kept takes no connection more");
        drop(accepted);
        lune_waits::eventually("luned sees its connection go", || {
            first.gone.is().then_some(())
        });
        let _fresh = matched();
        lune_waits::eventually("luned connects again", || listener.accept().ok());
    }

    #[test]
    fn a_lune_mux_that_goes_as_it_is_asked_for_its_terminals_is_asked_again() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        runs_here();
        let goes = {
            let socket = socket.clone();
            thread::spawn(move || {
                let (mut accepted, _) = listener.accept().unwrap();
                let mut asked = [0; 1];
                accepted.read_exact(&mut asked).unwrap();
                fs::remove_file(&socket).unwrap();
            })
        };
        let listed = listed_at(&socket);
        goes.join().unwrap();
        let listed = listed.unwrap_or_else(|failure| panic!("no terminals listed: {failure}"));
        assert!(listed.is_empty(), "a lune-mux gone lists no terminals");
    }

    #[test]
    fn a_terminal_has_stopped_once_the_lune_mux_that_held_it_is_gone() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        runs_here();
        let key = TerminalKey {
            id: NonZeroU32::new(1).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let goes = {
            let socket = socket.clone();
            thread::spawn(move || {
                let (mut accepted, _) = listener.accept().unwrap();
                let mut asked = [0; 1];
                accepted.read_exact(&mut asked).unwrap();
                fs::remove_file(&socket).unwrap();
            })
        };
        let asked = stopped_at(&socket, key);
        goes.join().unwrap();
        assert!(
            matches!(asked, Err(Failure::Own(_))),
            "a lune-mux that goes as it is asked says nothing of the terminal: {asked:?}"
        );
        let asked = stopped_at(&socket, key);
        assert!(asked.is_ok(), "no lune-mux runs the terminal: {asked:?}");
    }

    #[test]
    fn a_lune_mux_that_closes_before_accepting_is_unreached() {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let tasks = crate::tasks::shared();
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let reached = tasks.block_on(async {
            let mut connecting = pin!(connect(&socket));
            let waker = std::task::Waker::noop();
            let mut cx = Context::from_waker(waker);
            assert!(
                connecting.as_mut().poll(&mut cx).is_pending(),
                "connect waits for the peer before returning"
            );
            drop(listener);
            connecting.await
        });
        assert!(
            matches!(reached, Ok(Reached::Unreached)),
            "a listener dropped during connect is unreached, got: {}",
            match reached {
                Ok(Reached::Unreached) => "Unreached".to_owned(),
                Ok(Reached::Matched(_)) => "Matched".to_owned(),
                Ok(Reached::Incompatible(it)) => format!("Incompatible({it})"),
                Err(error) => format!("Err({error})"),
            }
        );
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::BrokenPipe,
        ] {
            assert!(
                peer_gone_on_connect(&io::Error::from(kind)),
                "{kind:?} on connect means the peer is gone"
            );
        }
        assert!(
            !peer_gone_on_connect(&io::Error::from(ErrorKind::PermissionDenied)),
            "permission errors are not hidden as unreached"
        );
        for kind in [
            ErrorKind::NotConnected,
            ErrorKind::ConnectionReset,
            ErrorKind::BrokenPipe,
        ] {
            assert!(
                peer_gone_on_cred(&io::Error::from(kind)),
                "{kind:?} on peer_cred means the peer is gone"
            );
        }
        assert!(
            !peer_gone_on_cred(&io::Error::from(ErrorKind::PermissionDenied)),
            "foreign uid refusal is not hidden as unreached"
        );
    }

    #[test]
    fn a_connection_hyper_lets_go_of_marks_its_channel_gone() {
        let _entered = crate::tasks::shared().enter();
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let gone = Gone::default();
        let stream = UnixStream::from_std(ours).unwrap();
        let tracked = Tracked {
            stream,
            gone: gone.clone(),
        };
        assert!(!gone.is(), "a connection held is not gone");
        drop(tracked);
        assert!(gone.is(), "a connection let go of without a word is gone");
    }

    #[test]
    fn a_question_lune_mux_goes_in_the_middle_of_is_heard_as_unavailable_and_its_channel_gone() {
        const PREFACE: usize = 24;
        const FRAME_HEAD: usize = 9;
        const HEADERS: u8 = 1;
        const FRAMES_MAX: usize = 64;
        let tasks = crate::tasks::shared();
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        runs_here();
        let Ok(Reached::Matched(matched)) = tasks.block_on(reached_at(&socket)) else {
            panic!("lune-mux is not matched");
        };
        let server = Server::matched(matched);
        let goes = thread::spawn(move || {
            let (mut accepted, _) = listener.accept().unwrap();
            let mut preface = [0; PREFACE];
            accepted.read_exact(&mut preface).unwrap();
            for _ in 0..FRAMES_MAX {
                let mut head = [0; FRAME_HEAD];
                accepted.read_exact(&mut head).unwrap();
                let [high, middle, low, kind, ..] = head.map(usize::from);
                let mut body = vec![0; high << 16 | middle << 8 | low];
                accepted.read_exact(&mut body).unwrap();
                if kind == usize::from(HEADERS) {
                    return;
                }
            }
            panic!("no question is asked in {FRAMES_MAX} frames");
        });
        let asked = tasks.block_on(server.client.clone().list(api::ListRequest {}));
        goes.join().unwrap();
        let Err(went) = server.went(asked) else {
            panic!("a question lune-mux went in the middle of is answered");
        };
        assert_eq!(went.code(), Code::Unavailable, "{went:?}");
        assert!(server.gone.is(), "a channel lune-mux went from is gone");
    }

    #[test]
    fn luned_refuses_to_ask_lune_mux_past_the_most_it_asks_at_once() {
        let tasks = crate::tasks::shared();
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        runs_here();
        let Ok(Reached::Matched(matched)) = tasks.block_on(reached_at(&socket)) else {
            panic!("lune-mux is not matched");
        };
        let server = Server::matched(matched);
        let held = ASKED
            .try_acquire_many(u32::try_from(ASKED_MAX).unwrap())
            .unwrap();
        let asked = server.ask(|mut client| async move { client.list(api::ListRequest {}).await });
        let Err(refused) = asked else {
            panic!("a question past the most is asked");
        };
        assert_eq!(refused.code(), Code::ResourceExhausted, "{refused:?}");
        let said = format!("at most {ASKED_MAX} questions");
        assert!(refused.message().contains(&said), "{}", refused.message());
        assert!(
            !server.gone.is(),
            "a question refused here leaves the channel"
        );
        drop(held);
    }

    #[test]
    fn only_a_watch_that_says_it_emptied_is_heard_as_emptied() {
        use api::watched::{Emptied, Ended, Is, Unreached, ended::Why};
        let since = Instant::now();
        let ended = |why| {
            Some(api::Watched {
                is: Some(Is::Ended(Ended { why })),
            })
        };
        let emptied = heard(ended(Some(Why::Emptied(Emptied {}))), since);
        assert!(
            matches!(emptied, Ok(Heard::Ended(Followed::Emptied { since: at })) if at == since)
        );
        let why = "/run/lune/mux.sock is gone".to_owned();
        let lost = heard(
            ended(Some(Why::Unreached(Unreached { why: why.clone() }))),
            since,
        );
        assert!(matches!(lost, Ok(Heard::Ended(Followed::Lost(said))) if said == why));
        assert!(
            matches!(heard(None, since), Err(Failure::Own(_))),
            "a watch that just ends"
        );
        assert!(matches!(heard(ended(None), since), Err(Failure::Unread(_))));
        let silent = heard(Some(api::Watched { is: None }), since);
        assert!(matches!(silent, Err(Failure::Unread(_))));
    }

    #[test]
    fn a_shell_listed_that_does_not_read_is_left_out_alone() {
        use api::ran::{Going, Is as Said, Ready, Stopped};
        let since = Some(prost_types::Timestamp {
            seconds: 90,
            nanos: 0,
        });
        let working = api::Front::Working.into();
        let unsaid = Going {
            command: None,
            since,
            front: working,
        };
        let said = |is| Some(api::Ran { is: Some(is) });
        let shells = [
            said(Said::Ready(Ready {})),
            None,
            said(Said::Going(Going {
                front: api::Front::Unspecified.into(),
                ..unsaid.clone()
            })),
            said(Said::Going(Going {
                command: Some(String::new()),
                ..unsaid.clone()
            })),
            said(Said::Stopped(Stopped {
                command: Some("vim".to_owned()),
                at: None,
            })),
            Some(api::Ran { is: None }),
            said(Said::Going(unsaid)),
        ];
        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let listed = (1..).zip(shells).map(|(id, ran)| api::Terminal {
            key: Some(api::TerminalKey { id, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Runs(api::Running {
                pid: 70,
                foreground: None,
                ran,
                resumes: None,
                statuses: None,
                viewers: 0,
                last_input_at: None,
            })),
            ..api::Terminal::default()
        });
        let (terminals, unread, unsaid) = super::terminals(listed.collect());
        assert_eq!(
            (terminals.len(), unread.len(), unsaid.len()),
            (7, 0, 4),
            "{unsaid:?}"
        );
        let doings: Vec<(u32, Option<&Doing>)> = terminals
            .iter()
            .map(|(key, terminal)| match &terminal.is {
                Is::Running { doing, .. } => (key.id.get(), doing.as_ref()),
                Is::Ended { .. } => panic!("terminal {} runs", key.id),
            })
            .collect();
        let going = Doing::Going {
            command: None,
            since: SystemTime::UNIX_EPOCH + Duration::from_secs(90),
            front: Front::Working,
        };
        let unread = [(3, None), (4, None), (5, None), (6, None)];
        let read = [(1, Some(&Doing::Ready)), (2, None)];
        assert_eq!(
            doings,
            [&read[..], &unread[..], &[(7, Some(&going))]].concat()
        );
    }

    #[test]
    fn a_terminal_listed_twice_or_with_no_key_is_left_out() {
        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let ended = Some(api::terminal::Program::Ended(api::Exit::default()));
        let terminal = |id| api::Terminal {
            key: Some(api::TerminalKey { id, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: ended.clone(),
            ..api::Terminal::default()
        };
        let listed = vec![
            terminal(1),
            terminal(1),
            api::Terminal {
                key: None,
                ..terminal(2)
            },
            api::Terminal {
                program: None,
                ..terminal(3)
            },
            terminal(4),
        ];
        let (terminals, unread, unsaid) = super::terminals(listed);
        let ids: Vec<u32> = terminals.keys().map(|key| key.id.get()).collect();
        assert_eq!(ids, [1, 4]);
        assert_eq!((unread.len(), unsaid.len()), (3, 0), "{unread:?}");
    }

    #[test]
    fn malformed_cwd_warns_and_parses_to_none() {
        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let ended = Some(api::terminal::Program::Ended(api::Exit::default()));
        let terminal = |id, cwd: &str| api::Terminal {
            key: Some(api::TerminalKey { id, made_at }),
            tag: b"t".to_vec(),
            cwd: cwd.to_owned(),
            program: ended.clone(),
            ..api::Terminal::default()
        };
        let (terminals, unread, unsaid) = super::terminals(vec![
            terminal(1, "/"),
            terminal(2, ""),
            terminal(3, "relative"),
            terminal(4, "/bad\0cwd"),
            terminal(5, "/w/lune"),
            terminal(6, "/w/lune/"),
            terminal(7, "//"),
        ]);
        assert_eq!(unread, Vec::<String>::new());
        assert_eq!(unsaid.len(), 4, "{unsaid:?}");
        let cwds: Vec<(u32, Option<&str>)> = terminals
            .iter()
            .map(|(key, terminal)| (key.id.get(), terminal.cwd.as_ref().map(Cwd::as_str)))
            .collect();
        assert_eq!(
            cwds,
            [
                (1, Some("/")),
                (2, None),
                (3, None),
                (4, None),
                (5, Some("/w/lune")),
                (6, Some("/w/lune")),
                (7, None),
            ]
        );
    }

    #[test]
    fn malformed_duplicate_and_excess_program_statuses_are_reported() {
        use api::program_status::Phase;

        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let running_with = |statuses| {
            Some(api::terminal::Program::Runs(api::Running {
                pid: 70,
                foreground: None,
                ran: None,
                resumes: None,
                statuses,
                viewers: 0,
                last_input_at: None,
            }))
        };
        let working = |progress| api::ProgramStatus {
            phase: Some(Phase::Working(api::ProgramStatusWorking { progress })),
            ..api::ProgramStatus::default()
        };
        let child = |id: &str, status: api::ProgramStatus| api::ChildProgramStatus {
            id: id.to_owned(),
            status: Some(status),
        };
        let bad_terminal = api::Terminal {
            key: Some(api::TerminalKey { id: 1, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: running_with(Some(api::ProgramStatuses {
                root: Some(working(Some(50))),
                children: vec![
                    child("good", working(Some(25))),
                    child("good", working(None)),
                    child("", working(None)),
                    child("a//b", working(None)),
                    child(
                        "bad-kind",
                        api::ProgramStatus {
                            phase: Some(Phase::Blocked(api::ProgramStatusBlocked {
                                kind: Some(99),
                                message: None,
                            })),
                            ..api::ProgramStatus::default()
                        },
                    ),
                    child("bad-progress", working(Some(101))),
                    child(
                        "bad-msg",
                        api::ProgramStatus {
                            phase: Some(Phase::Done(api::ProgramStatusDone {
                                message: Some("bad\u{202e}bidi".to_owned()),
                            })),
                            ..api::ProgramStatus::default()
                        },
                    ),
                ],
            })),
            ..api::Terminal::default()
        };
        let excess_children = (0..=lune_protocol::PROGRAM_STATUS_RECORDS_MAX)
            .map(|index| child(&format!("r{index}"), working(None)))
            .collect();
        let excess_terminal = api::Terminal {
            key: Some(api::TerminalKey { id: 2, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: running_with(Some(api::ProgramStatuses {
                root: None,
                children: excess_children,
            })),
            ..api::Terminal::default()
        };
        let ended_missing_phase = api::Terminal {
            key: Some(api::TerminalKey { id: 3, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Ended(api::Exit {
                how: None,
                statuses: Some(api::EndedProgramStatuses {
                    root: Some(api::EndedProgramStatus::default()),
                    children: Vec::new(),
                }),
            })),
            ..api::Terminal::default()
        };
        let (terminals, unread, unsaid) =
            super::terminals(vec![bad_terminal, excess_terminal, ended_missing_phase]);
        let terminals: Vec<&Terminal> = terminals.values().collect();
        assert_eq!(terminals.len(), 2);
        let Is::Running { statuses, .. } = &terminals[0].is else {
            panic!("expected running terminal");
        };
        assert!(statuses.root.is_some());
        assert_eq!(statuses.children().len(), 1);
        assert_eq!(statuses.children()[0].id.as_str(), "good");
        let Is::Ended { statuses, .. } = &terminals[1].is else {
            panic!("expected ended terminal");
        };
        assert_eq!(statuses.root, None);
        assert_eq!(unread.len(), 1, "{unread:?}");
        assert_eq!(unsaid.len(), 7, "{unsaid:?}");

        let scoped_ended = api::Terminal {
            key: Some(api::TerminalKey { id: 4, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Ended(api::Exit {
                how: Some(api::exit::How::Code(0)),
                statuses: Some(api::EndedProgramStatuses {
                    root: Some(api::EndedProgramStatus {
                        phase: Some(api::ended_program_status::Phase::Done(
                            api::ProgramStatusDone {
                                message: Some("finished".to_owned()),
                            },
                        )),
                        app: Some("claude".to_owned()),
                        title: None,
                        at: None,
                    }),
                    children: Vec::new(),
                }),
            })),
            ..api::Terminal::default()
        };
        let (scoped, scoped_unread, scoped_unsaid) = super::terminals(vec![scoped_ended]);
        assert!(scoped_unread.is_empty(), "{scoped_unread:?}");
        assert!(scoped_unsaid.is_empty(), "{scoped_unsaid:?}");
        let Is::Ended { statuses, .. } = &scoped.values().next().unwrap().is else {
            panic!("expected ended terminal");
        };
        assert!(statuses.root.is_some());
    }

    #[test]
    fn malformed_terminal_resumes_warns_without_dropping_terminal() {
        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let missing_chosen = api::Terminal {
            key: Some(api::TerminalKey { id: 1, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Runs(api::Running {
                pid: 70,
                foreground: None,
                ran: None,
                resumes: Some(api::TerminalResumes {
                    chosen: None,
                    others: Vec::new(),
                }),
                statuses: None,
                viewers: 0,
                last_input_at: None,
            })),
            ..api::Terminal::default()
        };
        let (terminals, unread, unsaid) = super::terminals(vec![missing_chosen]);
        let terminals: Vec<&Terminal> = terminals.values().collect();
        assert_eq!(terminals.len(), 1);
        assert!(unread.is_empty(), "{unread:?}");
        assert_eq!(unsaid.len(), 1, "{unsaid:?}");
        let Is::Running { resumes, .. } = &terminals[0].is else {
            panic!("expected running terminal");
        };
        assert!(resumes.is_none());
    }

    #[test]
    fn a_foreground_with_invalid_pid_or_empty_argv_is_left_out_with_a_warning() {
        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let listed = [
            (
                1,
                Some(api::Foreground {
                    pid: 0,
                    argv: vec!["sh".to_owned()],
                }),
            ),
            (
                2,
                Some(api::Foreground {
                    pid: 1,
                    argv: vec!["sh".to_owned()],
                }),
            ),
            (
                3,
                Some(api::Foreground {
                    pid: 42,
                    argv: Vec::new(),
                }),
            ),
            (
                4,
                Some(api::Foreground {
                    pid: 42,
                    argv: vec!["sh".to_owned()],
                }),
            ),
        ]
        .into_iter()
        .map(|(id, foreground)| api::Terminal {
            key: Some(api::TerminalKey { id, made_at }),
            tag: b"t".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Runs(api::Running {
                pid: 70,
                foreground,
                ran: None,
                resumes: None,
                statuses: None,
                viewers: 0,
                last_input_at: None,
            })),
            ..api::Terminal::default()
        });
        let (terminals, unread, unsaid) = super::terminals(listed.collect());
        assert_eq!(
            (terminals.len(), unread.len(), unsaid.len()),
            (4, 0, 3),
            "{unsaid:?}"
        );
        let fronts: Vec<Option<u32>> = terminals
            .iter()
            .map(|(key, terminal)| match &terminal.is {
                Is::Running { front, .. } => front.as_ref().map(|front| front.pid.get()),
                Is::Ended { .. } => panic!("terminal {} runs", key.id),
            })
            .collect();
        assert_eq!(fronts, [None, None, None, Some(42)]);
    }

    #[test]
    fn tags_of_refuses_duplicate_ids_and_invalid_tags() {
        let made_at = Some(prost_types::Timestamp {
            seconds: 60,
            nanos: 0,
        });
        let terminal = |id, tag: Vec<u8>| api::Terminal {
            key: Some(api::TerminalKey { id, made_at }),
            tag,
            ..api::Terminal::default()
        };
        assert!(
            super::tags_of(vec![terminal(1, b"a".to_vec()), terminal(1, b"b".to_vec())]).is_err()
        );
        assert!(super::tags_of(vec![terminal(1, Vec::new())]).is_err());
        assert!(
            super::tags_of(vec![terminal(
                1,
                vec![b't'; lune_protocol::tag::TAG_BYTES_MAX + 1]
            )])
            .is_err()
        );
        let valid =
            super::tags_of(vec![terminal(1, b"a".to_vec()), terminal(2, b"b".to_vec())]).unwrap();
        assert_eq!(valid.len(), 2);
        assert_eq!(valid[0].0.as_bytes(), b"a");
        assert_eq!(valid[1].0.as_bytes(), b"b");
    }
}

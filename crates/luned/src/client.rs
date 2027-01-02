use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::io::{self, ErrorKind, IoSlice};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use lune_protocol::socket::SocketId;
use lune_protocol::watch::{HostVersion, VersionedHost, WatchedAfter};
use rustix::process::Pid;
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, BufReader, ReadBuf,
};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit, TryAcquireError};
use tokio::time::{Instant, timeout_at};
use tokio_stream::Stream;
use tonic::codegen::http;
use tonic::transport::{Channel, Endpoint, Error, Uri};
use tonic::{IntoStreamingRequest, Response, Status, Streaming};
use tower::{BoxError, Service, service_fn};

use crate::api;
use crate::api::daemon_client::DaemonClient;
use crate::api::daemon_frames_client::DaemonFramesClient;
use crate::daemon::{
    ANSWERING_MAX, BRIDGED_STREAM_WINDOW_BYTES, QUESTIONS_MAX, connection_window_bytes,
};
use crate::folder::{self, Claimed, Folder};
use crate::{log, program, release, remote, tasks};

const CONNECT: Duration = Duration::from_secs(5);

pub const ANSWER: Answer = Answer::of(Duration::from_secs(5));

pub const BRIDGED: &[u8] = b"luned\n";

pub const REACH: Duration = Duration::from_secs(25);

pub(crate) const ROUND_TRIP: RoundTrip = RoundTrip::of(Duration::from_secs(5));

const QUIET: Duration = Duration::from_secs(3);

const WATCH_PACE: Duration = Duration::from_millis(250);

const _: () = assert!(QUIET.as_millis() < ANSWER.waits().as_millis());
const _: () = assert!(WATCH_PACE.as_millis() < crate::WATCH.as_millis());

const KEPT_MAX: usize = 16;

const CONNECTING_MAX: usize = KEPT_MAX;

pub const HELD_MAX: usize = remote::HELD_MAX;

pub const ASKED_MAX: usize = QUESTIONS_MAX as usize - HELD_MAX;

pub const ASKED_WAITING_MAX: usize = 32;

const STREAM_WINDOW_BYTES: u32 = 64 * 1024;

const _: () = assert!(
    STREAM_WINDOW_BYTES < BRIDGED_STREAM_WINDOW_BYTES,
    "a stream over a bridge has a longer round trip to fill than one on this machine"
);

const REACH_ATTEMPTS_MAX: usize = 2;

const _: () = assert!(KEPT_MAX > 0, "lune keeps at least one channel to luned");
const _: () = assert!(
    CONNECTING_MAX > 0,
    "lune connects to at least one luned at once"
);
const _: () = assert!(REACH_ATTEMPTS_MAX > 0, "reach tries at least once");
const _: () = assert!(HELD_MAX > 0, "lune holds at least one stream to luned");
const _: () = assert!(ASKED_MAX > 0, "lune keeps room for questions to luned");
const _: () = assert!(
    ASKED_WAITING_MAX > 0,
    "short bursts of questions wait their turn"
);
const _: () = assert!(
    HELD_MAX + ASKED_MAX <= QUESTIONS_MAX as usize,
    "the one connection to luned holds every stream and question lune puts on it"
);

struct Slots<const MAX: usize>(Semaphore);

impl<const MAX: usize> Slots<MAX> {
    const fn new() -> Self {
        const { assert!(MAX > 0, "slots hold at least one place") }
        Self(Semaphore::const_new(MAX))
    }

    fn available(&self) -> usize {
        self.0.available_permits()
    }

    fn try_acquire(&self) -> Option<SemaphorePermit<'_>> {
        assert!(!self.0.is_closed(), "slots are never closed");
        assert!(
            self.0.available_permits() <= MAX,
            "slots hold at most {MAX} places"
        );
        match self.0.try_acquire() {
            Ok(permit) => {
                assert!(
                    self.0.available_permits() < MAX,
                    "an active slot occupies a place"
                );
                Some(permit)
            }
            Err(TryAcquireError::NoPermits) => None,
            Err(TryAcquireError::Closed) => unreachable!("slots are never closed"),
        }
    }
}

struct OwnedSlots<const MAX: usize>(Arc<Semaphore>);

impl<const MAX: usize> OwnedSlots<MAX> {
    fn new() -> Self {
        const { assert!(MAX > 0, "slots hold at least one place") }
        let slots = Self(Arc::new(Semaphore::new(MAX)));
        assert_eq!(slots.0.available_permits(), MAX, "slots start full");
        slots
    }

    fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        assert!(!self.0.is_closed(), "slots are never closed");
        assert!(
            self.0.available_permits() <= MAX,
            "slots hold at most {MAX} places"
        );
        match Arc::clone(&self.0).try_acquire_owned() {
            Ok(permit) => {
                assert!(
                    self.0.available_permits() < MAX,
                    "an active slot occupies a place"
                );
                Some(permit)
            }
            Err(TryAcquireError::NoPermits) => None,
            Err(TryAcquireError::Closed) => unreachable!("slots are never closed"),
        }
    }

    async fn acquire_until(&self, deadline: Instant) -> Option<OwnedSemaphorePermit> {
        assert!(!self.0.is_closed(), "slots are never closed");
        assert!(
            self.0.available_permits() <= MAX,
            "slots hold at most {MAX} places"
        );
        let acquired = timeout_at(deadline, Arc::clone(&self.0).acquire_owned())
            .await
            .ok()?;
        let permit = acquired.expect("slots are never closed");
        assert!(
            self.0.available_permits() < MAX,
            "an active slot occupies a place"
        );
        Some(permit)
    }
}

static KEPT: Mutex<BTreeMap<PathBuf, Kept>> = Mutex::new(BTreeMap::new());

static CONNECTING: LazyLock<OwnedSlots<CONNECTING_MAX>> = LazyLock::new(OwnedSlots::new);

#[derive(Clone, Copy, Debug)]
pub struct Answer(Duration);

impl Answer {
    #[must_use]
    pub const fn of(answer: Duration) -> Answer {
        assert!(!answer.is_zero(), "a call waits some time for its answer");
        assert!(
            answer.as_millis() < ANSWERING_MAX.as_millis(),
            "luned works at a question for longer than any of lune's askers waits for its answer"
        );
        Answer(answer)
    }

    #[must_use]
    pub const fn waits(self) -> Duration {
        self.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RoundTrip {
    pong: Duration,
    answer: Answer,
}

impl RoundTrip {
    #[must_use]
    pub const fn of(round_trip: Duration) -> RoundTrip {
        assert!(
            !round_trip.is_zero(),
            "a keepalive waits some time for its pong"
        );
        let answer = ANSWER.0.checked_add(round_trip);
        let answer = answer.expect("an answer through a bridge waits a finite time");
        RoundTrip {
            pong: round_trip,
            answer: Answer::of(answer),
        }
    }
}

const SAID_MAX: u64 = 4096;

pub type Daemon = DaemonClient<Older<Within<Channel>>>;

pub type DaemonFrames = DaemonFramesClient<Older<Within<Channel>>>;

#[derive(Debug, Default)]
struct GoneInner {
    marked: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

#[derive(Clone, Debug, Default)]
struct Gone(Arc<GoneInner>);

impl Gone {
    fn mark(&self) {
        if self.is() {
            return;
        }
        let waker = {
            let mut slot = self.0.waker.lock().unwrap_or_else(PoisonError::into_inner);
            self.0.marked.store(true, Ordering::Release);
            slot.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn is(&self) -> bool {
        self.0.marked.load(Ordering::Acquire)
    }

    fn register(&self, waker: &Waker) -> bool {
        let mut slot = self.0.waker.lock().unwrap_or_else(PoisonError::into_inner);
        if self.0.marked.load(Ordering::Acquire) {
            *slot = None;
            return false;
        }
        match slot.as_mut() {
            Some(existing) => existing.clone_from(waker),
            None => *slot = Some(waker.clone()),
        }
        true
    }
}

struct MarkOnDrop(Option<Gone>);

impl MarkOnDrop {
    fn arm(gone: Gone) -> MarkOnDrop {
        MarkOnDrop(Some(gone))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for MarkOnDrop {
    fn drop(&mut self) {
        if let Some(gone) = self.0.take() {
            gone.mark();
        }
    }
}

const HERE: &str = "luned on this machine";

const THERE: &str = "luned";

fn daemon(channel: Channel, gone: Option<Gone>, answer: Answer, peer: &'static str) -> Daemon {
    let within = match gone {
        Some(gone) => Within::watched(channel, answer.0, timed_out, gone),
        None => Within::new(channel, answer.0, timed_out),
    };
    DaemonClient::new(Older::new(within, peer))
        .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX)
}

fn daemon_frames(
    channel: Channel,
    gone: Option<Gone>,
    answer: Answer,
    peer: &'static str,
) -> DaemonFrames {
    let within = match gone {
        Some(gone) => Within::watched(channel, answer.0, timed_out, gone),
        None => Within::new(channel, answer.0, timed_out),
    };
    DaemonFramesClient::new(Older::new(within, peer))
        .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX)
}

#[cfg(test)]
pub(crate) fn unwatched_pair(channel: Channel, answer: Answer) -> (Daemon, DaemonFrames) {
    (
        daemon(channel.clone(), None, answer, HERE),
        daemon_frames(channel, None, answer, HERE),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsent {
    HoldsFull,
    QueueFull,
    TimedOut(Duration),
    ChannelGone,
}

impl fmt::Display for Unsent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unsent::HoldsFull => {
                write!(f, "lune holds at most {HELD_MAX} streams to luned at once")
            }
            Unsent::QueueFull => write!(
                f,
                "lune has at most {ASKED_WAITING_MAX} questions waiting on luned at once"
            ),
            Unsent::TimedOut(wait) => f.write_str(&unanswered(*wait)),
            Unsent::ChannelGone => f.write_str("luned's channel went before the call was sent"),
        }
    }
}

impl std::error::Error for Unsent {}

#[derive(Debug)]
pub enum Unasked {
    Unsent(Unsent),
    Asked(Status),
}

impl Unasked {
    #[must_use]
    pub fn said(&self, on: Option<&remote::Destination>) -> String {
        match self {
            Unasked::Unsent(unsent) => unsent.to_string(),
            Unasked::Asked(status) => remote::said_by(on, status),
        }
    }
}

impl fmt::Display for Unasked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unasked::Unsent(unsent) => unsent.fmt(f),
            Unasked::Asked(status) => status.fmt(f),
        }
    }
}

impl std::error::Error for Unasked {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Unasked::Unsent(_) => None,
            Unasked::Asked(status) => status.source(),
        }
    }
}

#[derive(Debug)]
pub enum WatchError {
    Unasked(Unasked),
    Unread(&'static str),
}

impl WatchError {
    #[must_use]
    pub fn said(&self, on: Option<&remote::Destination>) -> String {
        match self {
            WatchError::Unasked(unasked) => unasked.said(on),
            WatchError::Unread(why) => format!("{why}, which this lune does not read"),
        }
    }
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WatchError::Unasked(unasked) => unasked.fmt(f),
            WatchError::Unread(why) => write!(f, "{why}, which this lune does not read"),
        }
    }
}

impl std::error::Error for WatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WatchError::Unasked(unasked) => unasked.source(),
            WatchError::Unread(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalWatch {
    Client,
    Window,
    Stays,
}

impl LocalWatch {
    const fn waiter(self) -> api::ClientWaiter {
        match self {
            LocalWatch::Client => api::ClientWaiter::Client,
            LocalWatch::Window => api::ClientWaiter::Window,
            LocalWatch::Stays => api::ClientWaiter::Stays,
        }
    }
}

pub struct WatchedHost {
    pub version: HostVersion,
    pub host: api::Host,
}

struct Budget {
    held: OwnedSlots<HELD_MAX>,
    asked: OwnedSlots<ASKED_MAX>,
    waiting: Slots<ASKED_WAITING_MAX>,
}

impl Budget {
    fn new() -> Budget {
        let budget = Budget {
            held: OwnedSlots::new(),
            asked: OwnedSlots::new(),
            waiting: Slots::new(),
        };
        assert_eq!(
            budget.waiting.available(),
            ASKED_WAITING_MAX,
            "question wait queue starts empty"
        );
        budget
    }

    fn hold(&self) -> Result<OwnedSemaphorePermit, Unsent> {
        self.held.try_acquire().ok_or(Unsent::HoldsFull)
    }

    async fn ask(&self, deadline: Instant, answer: Answer) -> Result<OwnedSemaphorePermit, Unsent> {
        let wait = answer.waits();
        assert!(!wait.is_zero(), "a question waits some time for its answer");
        if let Some(permit) = self.asked.try_acquire() {
            return Ok(permit);
        }
        let _waiting = self.waiting.try_acquire().ok_or(Unsent::QueueFull)?;
        self.asked
            .acquire_until(deadline)
            .await
            .ok_or(Unsent::TimedOut(wait))
    }
}

pub struct Held<S> {
    heard: S,
    _permit: OwnedSemaphorePermit,
}

impl<T> Held<Streaming<T>> {
    pub async fn message(&mut self) -> Result<Option<T>, Status> {
        self.heard.message().await
    }
}

impl<S: Stream + Unpin> Stream for Held<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.heard).poll_next(context)
    }
}

pub struct Watching {
    daemon: Daemon,
    gone: Gone,
    answer: Answer,
    kind: LocalWatch,
    after: Option<HostVersion>,
    _permit: OwnedSemaphorePermit,
}

impl Watching {
    pub async fn next(&mut self) -> Result<WatchedHost, WatchError> {
        loop {
            let asked_at = Instant::now();
            let request = api::WatchChangesRequest {
                after: self.after.map(HostVersion::to_api),
                waiter: self.kind.waiter().into(),
            };
            let response = self
                .call_changes(request)
                .await
                .map_err(WatchError::Unasked)?;
            let next = match self.after {
                None => response.read_host().map(Some),
                Some(seen) => response.read_after(seen).map(|watched| match watched {
                    WatchedAfter::Host(host) => Some(host),
                    WatchedAfter::Unchanged => None,
                }),
            }
            .map_err(WatchError::Unread)?;
            match next {
                Some(host) => {
                    let (version, host) = host.into_parts();
                    self.after = Some(version);
                    return Ok(WatchedHost { version, host });
                }
                None => tokio::time::sleep_until(asked_at + WATCH_PACE).await,
            }
        }
    }

    pub async fn once_changes(mut self, after: HostVersion) -> Result<WatchedAfter, WatchError> {
        let request = api::WatchChangesRequest {
            after: Some(after.to_api()),
            waiter: self.kind.waiter().into(),
        };
        let response = self
            .call_changes(request)
            .await
            .map_err(WatchError::Unasked)?;
        response.read_after(after).map_err(WatchError::Unread)
    }

    async fn call_changes(
        &mut self,
        request: api::WatchChangesRequest,
    ) -> Result<api::WatchResponse, Unasked> {
        let wait = self.answer.waits();
        assert!(!wait.is_zero(), "a watch waits some time for its answer");
        if self.gone.is() {
            return Err(Unasked::Unsent(Unsent::ChannelGone));
        }
        match tokio::time::timeout(wait, self.daemon.watch_changes(request)).await {
            Ok(watched) => watched.map(Response::into_inner).map_err(Unasked::Asked),
            Err(_) => Err(Unasked::Asked(Status::deadline_exceeded(unanswered(wait)))),
        }
    }
}

#[derive(Clone)]
pub struct Shared {
    channel: Channel,
    gone: Gone,
    unsure_said: Arc<AtomicBool>,
    budget: Arc<Budget>,
}

impl Shared {
    fn new(channel: Channel, gone: Gone) -> Shared {
        Shared {
            channel,
            gone,
            unsure_said: Arc::new(AtomicBool::new(false)),
            budget: Arc::new(Budget::new()),
        }
    }

    fn daemon(&self, answer: Answer) -> Daemon {
        daemon(self.channel.clone(), Some(self.gone.clone()), answer, HERE)
    }

    fn daemon_frames(&self, answer: Answer) -> DaemonFrames {
        daemon_frames(self.channel.clone(), Some(self.gone.clone()), answer, HERE)
    }

    async fn ask_unary<T, F>(
        &self,
        answer: Answer,
        asking: impl FnOnce(Daemon) -> F,
    ) -> Result<T, Unasked>
    where
        T: prost::Message,
        F: Future<Output = Result<Response<T>, Status>>,
    {
        let wait = answer.waits();
        assert!(!wait.is_zero(), "a question waits some time for its answer");
        self.ask_until(Instant::now() + wait, answer, asking).await
    }

    async fn ask_until<T, F>(
        &self,
        deadline: Instant,
        answer: Answer,
        asking: impl FnOnce(Daemon) -> F,
    ) -> Result<T, Unasked>
    where
        T: prost::Message,
        F: Future<Output = Result<Response<T>, Status>>,
    {
        let wait = answer.waits();
        assert!(!wait.is_zero(), "a question waits some time for its answer");
        if self.gone.is() {
            return Err(Unasked::Unsent(Unsent::ChannelGone));
        }
        let _permit = self
            .budget
            .ask(deadline, answer)
            .await
            .map_err(Unasked::Unsent)?;
        if self.gone.is() {
            return Err(Unasked::Unsent(Unsent::ChannelGone));
        }
        if Instant::now() >= deadline {
            return Err(Unasked::Unsent(Unsent::TimedOut(wait)));
        }
        let daemon = self.daemon(answer);
        match timeout_at(deadline, asking(daemon)).await {
            Ok(answered) => answered.map(Response::into_inner).map_err(Unasked::Asked),
            Err(_) => Err(Unasked::Asked(Status::deadline_exceeded(unanswered(wait)))),
        }
    }

    async fn hold_stream<T, F>(
        &self,
        answer: Answer,
        asking: impl FnOnce(Daemon) -> F,
    ) -> Result<Held<Streaming<T>>, Unasked>
    where
        F: Future<Output = Result<Response<Streaming<T>>, Status>>,
    {
        let wait = answer.waits();
        assert!(
            !wait.is_zero(),
            "a held stream waits some time for its answer"
        );
        if self.gone.is() {
            return Err(Unasked::Unsent(Unsent::ChannelGone));
        }
        let permit = self.budget.hold().map_err(Unasked::Unsent)?;
        let daemon = self.daemon(answer);
        let heard = match tokio::time::timeout(wait, asking(daemon)).await {
            Ok(heard) => heard.map_err(Unasked::Asked)?.into_inner(),
            Err(_) => return Err(Unasked::Asked(Status::deadline_exceeded(unanswered(wait)))),
        };
        Ok(Held {
            heard,
            _permit: permit,
        })
    }

    pub fn watching(&self, answer: Answer, kind: LocalWatch) -> Result<Watching, Unsent> {
        if self.gone.is() {
            return Err(Unsent::ChannelGone);
        }
        let permit = self.budget.hold()?;
        Ok(Watching {
            daemon: self.daemon(answer),
            gone: self.gone.clone(),
            answer,
            kind,
            after: None,
            _permit: permit,
        })
    }

    pub async fn snapshot(
        &self,
        answer: Answer,
        kind: LocalWatch,
    ) -> Result<VersionedHost, WatchError> {
        let request = api::WatchChangesRequest {
            after: None,
            waiter: kind.waiter().into(),
        };
        let response = self
            .ask_unary(answer, |mut daemon| async move {
                daemon.watch_changes(request).await
            })
            .await
            .map_err(WatchError::Unasked)?;
        response.read_host().map_err(WatchError::Unread)
    }

    pub async fn list_agents(&self, answer: Answer) -> Result<api::ListAgentsResponse, Unasked> {
        self.ask_unary(
            answer,
            |mut daemon| async move { daemon.list_agents(()).await },
        )
        .await
    }

    pub async fn say(&self, answer: Answer, request: api::SayRequest) -> Result<(), Unasked> {
        self.ask_unary(
            answer,
            |mut daemon| async move { daemon.say(request).await },
        )
        .await
    }

    pub async fn waiting(
        &self,
        answer: Answer,
        request: api::WaitingRequest,
    ) -> Result<api::WaitingResponse, Unasked> {
        self.ask_unary(
            answer,
            |mut daemon| async move { daemon.waiting(request).await },
        )
        .await
    }

    pub async fn answer(&self, answer: Answer, request: api::AnswerRequest) -> Result<(), Unasked> {
        self.ask_unary(
            answer,
            |mut daemon| async move { daemon.answer(request).await },
        )
        .await
    }

    pub async fn change_projects(
        &self,
        answer: Answer,
        request: api::ChangeProjectsRequest,
    ) -> Result<api::ChangeProjectsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.change_projects(request).await
        })
        .await
    }

    pub async fn list_repositories(
        &self,
        answer: Answer,
        request: api::ListRepositoriesRequest,
    ) -> Result<api::ListRepositoriesResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_repositories(request).await
        })
        .await
    }

    pub async fn list_github_repositories(
        &self,
        answer: Answer,
        request: api::ListGithubRepositoriesRequest,
    ) -> Result<Held<Streaming<api::ListGithubRepositoriesResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.list_github_repositories(request).await
        })
        .await
    }

    pub async fn clone_repository(
        &self,
        answer: Answer,
        request: api::CloneRepositoryRequest,
    ) -> Result<Held<Streaming<api::CloneRepositoryResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.clone_repository(request).await
        })
        .await
    }

    pub async fn new_project(
        &self,
        answer: Answer,
        request: api::NewProjectRequest,
    ) -> Result<Held<Streaming<api::NewProjectResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.new_project(request).await
        })
        .await
    }

    pub async fn list_scratch(
        &self,
        answer: Answer,
        request: api::ListScratchRequest,
    ) -> Result<api::ListScratchResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_scratch(request).await
        })
        .await
    }

    pub async fn start_scratch(
        &self,
        answer: Answer,
        request: api::StartScratchRequest,
    ) -> Result<api::StartScratchResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.start_scratch(request).await
        })
        .await
    }

    pub async fn promote_scratch(
        &self,
        answer: Answer,
        request: api::PromoteScratchRequest,
    ) -> Result<Held<Streaming<api::PromoteScratchResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.promote_scratch(request).await
        })
        .await
    }

    pub async fn list_contents(
        &self,
        answer: Answer,
        request: api::ListContentsRequest,
    ) -> Result<api::ListContentsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_contents(request).await
        })
        .await
    }

    pub async fn list_worktree_files(
        &self,
        answer: Answer,
        request: api::ListWorktreeFilesRequest,
    ) -> Result<api::ListWorktreeFilesResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_worktree_files(request).await
        })
        .await
    }

    pub async fn read_worktree_file(
        &self,
        answer: Answer,
        request: api::ReadWorktreeFileRequest,
    ) -> Result<api::ReadWorktreeFileResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.read_worktree_file(request).await
        })
        .await
    }

    pub async fn hardware(
        &self,
        answer: Answer,
        request: api::HardwareRequest,
    ) -> Result<api::HardwareResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.hardware(request).await
        })
        .await
    }

    pub async fn builds(
        &self,
        answer: Answer,
        request: api::BuildsRequest,
    ) -> Result<api::BuildsResponse, Unasked> {
        self.ask_unary(
            answer,
            |mut daemon| async move { daemon.builds(request).await },
        )
        .await
    }

    pub async fn journal(
        &self,
        answer: Answer,
        request: api::JournalRequest,
    ) -> Result<api::JournalResponse, Unasked> {
        self.ask_unary(
            answer,
            |mut daemon| async move { daemon.journal(request).await },
        )
        .await
    }

    pub async fn update_mux(
        &self,
        answer: Answer,
        request: api::UpdateMuxRequest,
    ) -> Result<api::UpdateMuxResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.update_mux(request).await
        })
        .await
    }

    pub async fn list_listening_ports(
        &self,
        answer: Answer,
        request: api::ListListeningPortsRequest,
    ) -> Result<api::ListListeningPortsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_listening_ports(request).await
        })
        .await
    }

    pub async fn open_forward(
        &self,
        answer: Answer,
        request: api::OpenForwardRequest,
    ) -> Result<api::OpenForwardResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.open_forward(request).await
        })
        .await
    }

    pub async fn close_forward(
        &self,
        answer: Answer,
        request: api::CloseForwardRequest,
    ) -> Result<api::CloseForwardResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.close_forward(request).await
        })
        .await
    }

    pub async fn list_forwards(
        &self,
        answer: Answer,
        request: api::ListForwardsRequest,
    ) -> Result<api::ListForwardsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_forwards(request).await
        })
        .await
    }

    pub async fn list_skills(
        &self,
        answer: Answer,
        request: api::ListSkillsRequest,
    ) -> Result<api::ListSkillsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_skills(request).await
        })
        .await
    }

    pub async fn list_quick_commands(
        &self,
        answer: Answer,
        request: api::ListQuickCommandsRequest,
    ) -> Result<api::ListQuickCommandsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_quick_commands(request).await
        })
        .await
    }

    pub async fn transcript_ends(
        &self,
        answer: Answer,
        request: api::TranscriptEndsRequest,
    ) -> Result<api::TranscriptEndsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.transcript_ends(request).await
        })
        .await
    }

    pub async fn list_sessions(
        &self,
        answer: Answer,
        request: api::ListSessionsRequest,
    ) -> Result<api::ListSessionsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_sessions(request).await
        })
        .await
    }

    pub async fn search_sessions(
        &self,
        answer: Answer,
        request: api::SearchSessionsRequest,
    ) -> Result<api::SearchSessionsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.search_sessions(request).await
        })
        .await
    }

    pub async fn keep_printed(
        &self,
        answer: Answer,
        request: api::KeepPrintedRequest,
    ) -> Result<api::KeepPrintedResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.keep_printed(request).await
        })
        .await
    }

    pub async fn keep_handoff(
        &self,
        answer: Answer,
        request: api::KeepHandoffRequest,
    ) -> Result<api::KeepHandoffResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.keep_handoff(request).await
        })
        .await
    }

    pub async fn issue_repositories(
        &self,
        answer: Answer,
        request: api::IssueRepositoriesRequest,
    ) -> Result<api::IssueRepositoriesResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.issue_repositories(request).await
        })
        .await
    }

    pub async fn keep_checks(
        &self,
        answer: Answer,
        request: api::KeepChecksRequest,
    ) -> Result<Held<Streaming<api::KeepChecksResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.keep_checks(request).await
        })
        .await
    }

    pub async fn ask(
        &self,
        answer: Answer,
        request: api::AskRequest,
    ) -> Result<Held<Streaming<api::AskResponse>>, Unasked> {
        self.hold_stream(
            answer,
            |mut daemon| async move { daemon.ask(request).await },
        )
        .await
    }

    pub async fn ask_review(
        &self,
        answer: Answer,
        request: api::AskReviewRequest,
    ) -> Result<Held<Streaming<api::AskResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.ask_review(request).await
        })
        .await
    }

    pub async fn paste(
        &self,
        answer: Answer,
        request: api::PasteRequest,
    ) -> Result<Held<Streaming<api::PasteResponse>>, Unasked> {
        self.hold_stream(
            answer,
            |mut daemon| async move { daemon.paste(request).await },
        )
        .await
    }

    pub async fn draft_issue(
        &self,
        answer: Answer,
        request: api::DraftIssueRequest,
    ) -> Result<Held<Streaming<api::DraftIssueResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.draft_issue(request).await
        })
        .await
    }

    pub async fn create_issue(
        &self,
        answer: Answer,
        request: api::CreateIssueRequest,
    ) -> Result<Held<Streaming<api::FileIssueResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.create_issue(request).await
        })
        .await
    }

    pub async fn inspect_pull_ack(
        &self,
        answer: Answer,
        request: api::InspectPullAckRequest,
    ) -> Result<Held<Streaming<api::InspectPullAckResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.inspect_pull_ack(request).await
        })
        .await
    }

    pub async fn inspect_review_post(
        &self,
        answer: Answer,
        request: api::InspectReviewPostRequest,
    ) -> Result<Held<Streaming<api::InspectReviewPostResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.inspect_review_post(request).await
        })
        .await
    }

    pub async fn post_pull_ack(
        &self,
        answer: Answer,
        request: api::PostPullAckRequest,
    ) -> Result<Held<Streaming<api::PostPullAckResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.post_pull_ack(request).await
        })
        .await
    }

    pub async fn post_review_comments(
        &self,
        answer: Answer,
        request: api::PostReviewCommentsRequest,
    ) -> Result<Held<Streaming<api::PostReviewCommentsResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.post_review_comments(request).await
        })
        .await
    }

    pub async fn watch_review(
        &self,
        answer: Answer,
        request: api::WatchReviewRequest,
    ) -> Result<(), Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.watch_review(request).await
        })
        .await
    }

    pub async fn unwatch_review(
        &self,
        answer: Answer,
        request: api::UnwatchReviewRequest,
    ) -> Result<api::UnwatchReviewResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.unwatch_review(request).await
        })
        .await
    }

    pub async fn set_review_hidden(
        &self,
        answer: Answer,
        request: api::SetReviewHiddenRequest,
    ) -> Result<api::SetReviewHiddenResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.set_review_hidden(request).await
        })
        .await
    }

    pub async fn read_review_findings(
        &self,
        answer: Answer,
        request: api::ReadReviewFindingsRequest,
    ) -> Result<api::ReadReviewFindingsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.read_review_findings(request).await
        })
        .await
    }

    pub async fn update_review_findings(
        &self,
        answer: Answer,
        request: api::UpdateReviewFindingsRequest,
    ) -> Result<api::UpdateReviewFindingsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.update_review_findings(request).await
        })
        .await
    }

    pub async fn record_review_finding_issue(
        &self,
        answer: Answer,
        request: api::RecordReviewFindingIssueRequest,
    ) -> Result<api::RecordReviewFindingIssueResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.record_review_finding_issue(request).await
        })
        .await
    }

    pub async fn list_saved_reviews(
        &self,
        answer: Answer,
        request: api::ListSavedReviewsRequest,
    ) -> Result<api::ListSavedReviewsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_saved_reviews(request).await
        })
        .await
    }

    pub async fn start_orchestrator(
        &self,
        answer: Answer,
        request: api::StartOrchestratorRequest,
    ) -> Result<api::StartOrchestratorResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.start_orchestrator(request).await
        })
        .await
    }

    pub async fn stop_orchestrator(
        &self,
        answer: Answer,
        request: api::StopOrchestratorRequest,
    ) -> Result<api::StopOrchestratorResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.stop_orchestrator(request).await
        })
        .await
    }

    pub async fn list_orchestrators(
        &self,
        answer: Answer,
        request: api::ListOrchestratorsRequest,
    ) -> Result<api::ListOrchestratorsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_orchestrators(request).await
        })
        .await
    }

    pub async fn note_journal(
        &self,
        answer: Answer,
        request: api::NoteJournalRequest,
    ) -> Result<api::NoteJournalResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.note_journal(request).await
        })
        .await
    }

    pub async fn need_you(
        &self,
        answer: Answer,
        request: api::NeedYouRequest,
    ) -> Result<api::NeedYouResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.need_you(request).await
        })
        .await
    }

    pub async fn need_done(
        &self,
        answer: Answer,
        request: api::NeedDoneRequest,
    ) -> Result<api::NeedDoneResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.need_done(request).await
        })
        .await
    }

    pub async fn list_needs(
        &self,
        answer: Answer,
        request: api::ListNeedsRequest,
    ) -> Result<api::ListNeedsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_needs(request).await
        })
        .await
    }

    pub async fn talk_brief(
        &self,
        answer: Answer,
        request: api::TalkBriefRequest,
    ) -> Result<api::TalkBriefResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.talk_brief(request).await
        })
        .await
    }

    pub async fn list_overnight_queue(
        &self,
        answer: Answer,
        request: api::ListOvernightQueueRequest,
    ) -> Result<api::ListOvernightQueueResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_overnight_queue(request).await
        })
        .await
    }

    pub async fn remove_overnight_queue(
        &self,
        answer: Answer,
        request: api::RemoveOvernightQueueRequest,
    ) -> Result<api::RemoveOvernightQueueResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.remove_overnight_queue(request).await
        })
        .await
    }

    pub async fn prune_overnight_queue(
        &self,
        answer: Answer,
        request: api::PruneOvernightQueueRequest,
    ) -> Result<api::PruneOvernightQueueResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.prune_overnight_queue(request).await
        })
        .await
    }

    pub async fn note_input(&self, answer: Answer) -> Result<(), Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.note_input(api::NoteInputRequest {}).await
        })
        .await
    }

    pub async fn open_terminal(
        &self,
        answer: Answer,
        request: api::OpenTerminalRequest,
    ) -> Result<api::OpenTerminalResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.open_terminal(request).await
        })
        .await
    }

    pub async fn update_ask_view(
        &self,
        answer: Answer,
        request: api::UpdateAskViewRequest,
    ) -> Result<api::UpdateAskViewResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.update_ask_view(request).await
        })
        .await
    }

    pub async fn focus_view(
        &self,
        answer: Answer,
        request: api::FocusViewRequest,
    ) -> Result<(), Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.focus_view(request).await
        })
        .await
    }

    pub async fn send_input(
        &self,
        answer: Answer,
        request: api::SendInputRequest,
    ) -> Result<(), Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.send_input(request).await
        })
        .await
    }

    pub async fn dump_terminal(
        &self,
        answer: Answer,
        request: api::DumpTerminalRequest,
    ) -> Result<api::DumpTerminalResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.dump_terminal(request).await
        })
        .await
    }

    pub async fn create_automation(
        &self,
        answer: Answer,
        request: api::CreateAutomationRequest,
    ) -> Result<api::CreateAutomationResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.create_automation(request).await
        })
        .await
    }

    pub async fn list_automations(
        &self,
        answer: Answer,
        request: api::ListAutomationsRequest,
    ) -> Result<api::ListAutomationsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_automations(request).await
        })
        .await
    }

    pub async fn show_automation(
        &self,
        answer: Answer,
        request: api::ShowAutomationRequest,
    ) -> Result<api::ShowAutomationResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.show_automation(request).await
        })
        .await
    }

    pub async fn update_automation(
        &self,
        answer: Answer,
        request: api::UpdateAutomationRequest,
    ) -> Result<api::UpdateAutomationResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.update_automation(request).await
        })
        .await
    }

    pub async fn remove_automation(
        &self,
        answer: Answer,
        request: api::RemoveAutomationRequest,
    ) -> Result<api::RemoveAutomationResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.remove_automation(request).await
        })
        .await
    }

    pub async fn run_automation_now(
        &self,
        answer: Answer,
        request: api::RunAutomationNowRequest,
    ) -> Result<api::RunAutomationNowResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.run_automation_now(request).await
        })
        .await
    }

    pub async fn list_automation_runs(
        &self,
        answer: Answer,
        request: api::ListAutomationRunsRequest,
    ) -> Result<api::ListAutomationRunsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_automation_runs(request).await
        })
        .await
    }

    pub async fn show_automation_run(
        &self,
        answer: Answer,
        request: api::ShowAutomationRunRequest,
    ) -> Result<api::ShowAutomationRunResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.show_automation_run(request).await
        })
        .await
    }

    pub async fn prunes(
        &self,
        answer: Answer,
        request: api::PrunesRequest,
    ) -> Result<Held<Streaming<api::PrunesResponse>>, Unasked> {
        self.hold_stream(
            answer,
            |mut daemon| async move { daemon.prunes(request).await },
        )
        .await
    }

    pub async fn prune(
        &self,
        answer: Answer,
        request: api::PruneRequest,
    ) -> Result<Held<Streaming<api::PruneResponse>>, Unasked> {
        self.hold_stream(
            answer,
            |mut daemon| async move { daemon.prune(request).await },
        )
        .await
    }

    pub async fn rebase(
        &self,
        answer: Answer,
        request: api::RebaseRequest,
    ) -> Result<Held<Streaming<api::RebaseResponse>>, Unasked> {
        self.hold_stream(
            answer,
            |mut daemon| async move { daemon.rebase(request).await },
        )
        .await
    }

    pub async fn git_status(
        &self,
        answer: Answer,
        request: api::GitStatusRequest,
    ) -> Result<api::GitStatusResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.git_status(request).await
        })
        .await
    }

    pub async fn git_stage(
        &self,
        answer: Answer,
        request: api::GitStageRequest,
    ) -> Result<api::GitStageResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.git_stage(request).await
        })
        .await
    }

    pub async fn git_commit(
        &self,
        answer: Answer,
        request: api::GitCommitRequest,
    ) -> Result<Held<Streaming<api::GitCommitResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.git_commit(request).await
        })
        .await
    }

    pub async fn git_push(
        &self,
        answer: Answer,
        request: api::GitPushRequest,
    ) -> Result<Held<Streaming<api::GitPushResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.git_push(request).await
        })
        .await
    }

    pub async fn create_pull_request(
        &self,
        answer: Answer,
        request: api::CreatePullRequestRequest,
    ) -> Result<Held<Streaming<api::CreatePullRequestResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.create_pull_request(request).await
        })
        .await
    }

    pub async fn draft_source_control(
        &self,
        answer: Answer,
        request: api::DraftSourceControlRequest,
    ) -> Result<Held<Streaming<api::DraftSourceControlResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.draft_source_control(request).await
        })
        .await
    }

    pub async fn make_worktree(
        &self,
        answer: Answer,
        request: api::MakeWorktreeRequest,
    ) -> Result<Held<Streaming<api::MakeWorktreeResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.make_worktree(request).await
        })
        .await
    }

    pub async fn list_work(
        &self,
        answer: Answer,
        request: api::ListWorkRequest,
    ) -> Result<Held<Streaming<api::ListWorkResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.list_work(request).await
        })
        .await
    }

    pub async fn reload_resume(
        &self,
        answer: Answer,
        request: api::ReloadResumeRequest,
    ) -> Result<api::ReloadResumeResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.reload_resume(request).await
        })
        .await
    }

    pub async fn list_resume(
        &self,
        answer: Answer,
        request: api::ListResumeRequest,
    ) -> Result<api::ListResumeResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_resume(request).await
        })
        .await
    }

    pub async fn start_flow(
        &self,
        answer: Answer,
        request: api::StartFlowRequest,
    ) -> Result<api::FlowStateResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.start_flow(request).await
        })
        .await
    }

    pub async fn start_review_flow(
        &self,
        answer: Answer,
        request: api::StartReviewFlowRequest,
    ) -> Result<api::FlowStateResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.start_review_flow(request).await
        })
        .await
    }

    pub async fn start_review_fix_flow(
        &self,
        answer: Answer,
        request: api::StartReviewFixFlowRequest,
    ) -> Result<api::FlowStateResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.start_review_fix_flow(request).await
        })
        .await
    }

    pub async fn control_flow(
        &self,
        answer: Answer,
        request: api::ControlFlowRequest,
    ) -> Result<api::FlowStateResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.control_flow(request).await
        })
        .await
    }

    pub async fn set_flow_limits(
        &self,
        answer: Answer,
        request: api::SetFlowLimitsRequest,
    ) -> Result<api::SetFlowLimitsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.set_flow_limits(request).await
        })
        .await
    }

    pub async fn set_flow_hold(
        &self,
        answer: Answer,
        request: api::SetFlowHoldRequest,
    ) -> Result<api::SetFlowHoldResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.set_flow_hold(request).await
        })
        .await
    }

    pub async fn move_flow(
        &self,
        answer: Answer,
        request: api::MoveFlowRequest,
    ) -> Result<api::MoveFlowResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.move_flow(request).await
        })
        .await
    }

    pub async fn report_flow_step(
        &self,
        answer: Answer,
        request: api::ReportFlowStepRequest,
    ) -> Result<api::ReportFlowStepResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.report_flow_step(request).await
        })
        .await
    }

    pub async fn list_flows(
        &self,
        answer: Answer,
        request: api::ListFlowsRequest,
    ) -> Result<api::ListFlowsResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_flows(request).await
        })
        .await
    }

    pub async fn start_pairing(
        &self,
        answer: Answer,
        request: api::StartPairingRequest,
    ) -> Result<Held<Streaming<api::StartPairingResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.start_pairing(request).await
        })
        .await
    }

    pub async fn list_devices(
        &self,
        answer: Answer,
        request: api::ListDevicesRequest,
    ) -> Result<api::ListDevicesResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.list_devices(request).await
        })
        .await
    }

    pub async fn revoke_device(
        &self,
        answer: Answer,
        request: api::RevokeDeviceRequest,
    ) -> Result<api::RevokeDeviceResponse, Unasked> {
        self.ask_unary(answer, |mut daemon| async move {
            daemon.revoke_device(request).await
        })
        .await
    }

    pub async fn read_diff(
        &self,
        answer: Answer,
        request: api::ReadDiffRequest,
    ) -> Result<Held<Streaming<api::ReadDiffResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.read_diff(request).await
        })
        .await
    }

    pub async fn keep_image(
        &self,
        answer: Answer,
        request: impl IntoStreamingRequest<Message = api::KeepImageRequest>,
    ) -> Result<Held<Streaming<api::KeepImageResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move {
            daemon.keep_image(request).await
        })
        .await
    }

    pub async fn show(
        &self,
        answer: Answer,
        words: impl IntoStreamingRequest<Message = api::ShowRequest>,
    ) -> Result<Held<Streaming<api::ShowResponse>>, Unasked> {
        self.hold_stream(answer, |mut daemon| async move { daemon.show(words).await })
            .await
    }

    pub async fn frames(
        &self,
        answer: Answer,
        words: impl IntoStreamingRequest<Message = api::FramesRequest>,
    ) -> Result<Held<Streaming<crate::mux::own::api::ToViewer>>, Unasked> {
        self.hold_stream(
            answer,
            |mut daemon| async move { daemon.frames(words).await },
        )
        .await
    }

    pub async fn packed_frames(
        &self,
        answer: Answer,
        words: impl IntoStreamingRequest<Message = api::FramesRequest>,
    ) -> Result<Held<Streaming<crate::mux::own::api::PackedToViewer>>, Unasked> {
        let wait = answer.waits();
        assert!(
            !wait.is_zero(),
            "a held stream waits some time for its answer"
        );
        if self.gone.is() {
            return Err(Unasked::Unsent(Unsent::ChannelGone));
        }
        let permit = self.budget.hold().map_err(Unasked::Unsent)?;
        let mut frames = self.daemon_frames(answer);
        let heard = match tokio::time::timeout(wait, frames.packed_frames(words)).await {
            Ok(heard) => heard.map_err(Unasked::Asked)?.into_inner(),
            Err(_) => return Err(Unasked::Asked(Status::deadline_exceeded(unanswered(wait)))),
        };
        Ok(Held {
            heard,
            _permit: permit,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PeerPid(Pid);

impl PeerPid {
    #[must_use]
    pub fn new(pid: u32) -> Option<PeerPid> {
        if pid <= 1 {
            return None;
        }
        i32::try_from(pid).ok().and_then(Pid::from_raw).map(PeerPid)
    }

    #[must_use]
    pub fn from_raw(pid: i32) -> Option<PeerPid> {
        if pid <= 1 {
            return None;
        }
        Pid::from_raw(pid).map(PeerPid)
    }

    #[must_use]
    pub fn get(self) -> u32 {
        u32::try_from(self.0.as_raw_pid()).expect("a Unix peer pid is positive")
    }

    #[must_use]
    pub const fn as_pid(self) -> Pid {
        self.0
    }
}

impl fmt::Display for PeerPid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incompatible {
    build: release::Incompatible,
    pid: Option<PeerPid>,
}

impl Incompatible {
    #[must_use]
    pub fn of(build: release::Incompatible, pid: Option<PeerPid>) -> Incompatible {
        Incompatible { build, pid }
    }

    #[must_use]
    pub fn build(&self) -> &release::Incompatible {
        &self.build
    }

    #[must_use]
    pub fn pid(&self) -> Option<PeerPid> {
        self.pid
    }

    #[must_use]
    pub fn said(&self) -> String {
        self.build.said("luned", self.pid, "lune")
    }
}

impl fmt::Display for Incompatible {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.said(), self.build.update("luned", "lune"))
    }
}

pub enum Reached {
    Matched(Shared),
    Incompatible(Incompatible),
}

#[derive(Debug)]
pub enum Unreached {
    Busy,
    Changed,
    Connect(Error),
    Asked(Status),
}

impl fmt::Display for Unreached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unreached::Busy => write!(
                f,
                "lune connects to at most {CONNECTING_MAX} luneds at once"
            ),
            Unreached::Changed => f.write_str("luned's socket changed while lune reached it"),
            Unreached::Connect(error) => write!(f, "{error}"),
            Unreached::Asked(status) => match status.message() {
                "" => write!(f, "luned: {}", status.code().description()),
                said => f.write_str(said),
            },
        }
    }
}

impl std::error::Error for Unreached {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Unreached::Busy | Unreached::Changed => None,
            Unreached::Connect(error) => Some(error),
            Unreached::Asked(status) => status.source(),
        }
    }
}

struct Kept {
    shared: Shared,
    socket_id: SocketId,
}

fn lock_kept() -> MutexGuard<'static, BTreeMap<PathBuf, Kept>> {
    KEPT.lock()
        .expect("lune's kept channel map is never poisoned")
}

#[must_use]
pub fn kept(folder: &Folder) -> Option<Shared> {
    let shared = kept_at(&folder.socket())?;
    let unsure = match folder::claimed(folder) {
        Ok(Claimed::LetGo) => {
            shared.gone.mark();
            return None;
        }
        Ok(Claimed::Held) => {
            shared.unsure_said.store(false, Ordering::Relaxed);
            return Some(shared);
        }
        Ok(Claimed::Unmade) => format!("{} is gone", folder.path().join(folder::LOCK).display()),
        Err(refusal) => refusal.to_string(),
    };
    if !shared.unsure_said.swap(true, Ordering::Relaxed) {
        log::say(&format!(
            "lune keeps its channel to luned, unsure whether a luned holds its folder: {unsure}"
        ));
    }
    Some(shared)
}

fn kept_at(socket: &Path) -> Option<Shared> {
    let mut kept = lock_kept();
    assert!(
        kept.len() <= KEPT_MAX,
        "lune keeps at most {KEPT_MAX} channels to luned"
    );
    kept.retain(|_, entry| !entry.shared.gone.is());
    let found = if let Some(entry) = kept.get(socket) {
        if SocketId::at(socket) == Some(entry.socket_id) && !entry.shared.gone.is() {
            Some(entry.shared.clone())
        } else {
            entry.shared.gone.mark();
            let removed = kept.remove(socket);
            assert!(removed.is_some(), "the evicted channel was in the cache");
            assert!(
                !kept.contains_key(socket),
                "an evicted channel is no longer kept"
            );
            None
        }
    } else {
        None
    };
    assert!(
        kept.len() <= KEPT_MAX,
        "lune keeps at most {KEPT_MAX} channels to luned"
    );
    found
}

fn keep(socket: &Path, fresh: Kept) -> Option<Shared> {
    let mut kept = lock_kept();
    assert!(
        kept.len() <= KEPT_MAX,
        "lune keeps at most {KEPT_MAX} channels to luned"
    );
    kept.retain(|_, entry| !entry.shared.gone.is());
    let current = SocketId::at(socket);
    if fresh.shared.gone.is() || current != Some(fresh.socket_id) {
        fresh.shared.gone.mark();
        if let Some(id) = current
            && let Some(existing) = kept.get(socket)
        {
            if existing.socket_id == id && !existing.shared.gone.is() {
                return Some(existing.shared.clone());
            }
            existing.shared.gone.mark();
            let removed = kept.remove(socket);
            assert!(removed.is_some(), "the evicted channel was in the cache");
        }
        return None;
    }
    if let Some(existing) = kept.get(socket) {
        if existing.socket_id == fresh.socket_id && !existing.shared.gone.is() {
            fresh.shared.gone.mark();
            return Some(existing.shared.clone());
        }
        existing.shared.gone.mark();
    } else if kept.len() == KEPT_MAX {
        let evicted = kept.pop_first();
        assert!(
            evicted.is_some(),
            "a full channel cache drops one entry to make room"
        );
    }
    let shared = fresh.shared.clone();
    kept.insert(socket.to_owned(), fresh);
    assert!(
        kept.contains_key(socket),
        "a newly kept channel is in the cache"
    );
    assert!(
        kept.len() <= KEPT_MAX,
        "lune keeps at most {KEPT_MAX} channels to luned"
    );
    Some(shared)
}

enum Opened {
    Connected {
        channel: Channel,
        gone: Gone,
        id: SocketId,
    },
    Changed,
}

enum Connected {
    Matched {
        channel: Channel,
        gone: Gone,
        id: SocketId,
    },
    Incompatible(Incompatible),
    Changed,
}

pub async fn reach(folder: &Folder) -> Result<Reached, Unreached> {
    let socket = folder.socket();
    if let Some(shared) = kept(folder) {
        return Ok(Reached::Matched(shared));
    }
    let mut connecting = CONNECTING.try_acquire().ok_or(Unreached::Busy)?;
    for _ in 0..REACH_ATTEMPTS_MAX {
        if let Some(shared) = kept(folder) {
            return Ok(Reached::Matched(shared));
        }
        let at = socket.clone();
        let mut connected = tasks::AbortOnDrop::new(tasks::shared().spawn(async move {
            let held = connecting;
            let answered = connect_matched(at, ANSWER).await;
            (held, answered)
        }));
        let (returned, answered) = (&mut connected).await.unwrap_or_else(|ended| {
            assert!(
                ended.is_panic(),
                "a connect task spawned by reach is never cancelled"
            );
            std::panic::resume_unwind(ended.into_panic())
        });
        connecting = returned;
        match answered? {
            Connected::Matched { channel, gone, id } => {
                let kept = Kept {
                    shared: Shared::new(channel, gone),
                    socket_id: id,
                };
                if let Some(shared) = keep(&socket, kept) {
                    return Ok(Reached::Matched(shared));
                }
            }
            Connected::Incompatible(incompatible) => {
                return Ok(Reached::Incompatible(incompatible));
            }
            Connected::Changed => {}
        }
    }
    Err(Unreached::Changed)
}

async fn connect_matched(socket: PathBuf, verify: Answer) -> Result<Connected, Unreached> {
    let (channel, gone, id) = match open(socket).await.map_err(Unreached::Connect)? {
        Opened::Connected { channel, gone, id } => (channel, gone, id),
        Opened::Changed => return Ok(Connected::Changed),
    };
    let mut guard = MarkOnDrop::arm(gone.clone());
    let wait = verify.waits();
    assert!(
        !wait.is_zero(),
        "build verification waits some time for its answer"
    );
    let mut verified = daemon(channel.clone(), Some(gone.clone()), verify, HERE);
    let Ok(answered) = tokio::time::timeout(wait, verified.info(())).await else {
        return Err(Unreached::Asked(Status::deadline_exceeded(unanswered(
            wait,
        ))));
    };
    let info = answered.map_err(Unreached::Asked)?.into_inner();
    match release::of(&info.version, info.built, info.protocol, info.protocol_min) {
        release::Of::Compatible(_) => {
            guard.disarm();
            Ok(Connected::Matched { channel, gone, id })
        }
        release::Of::Incompatible(build) => Ok(Connected::Incompatible(Incompatible {
            build,
            pid: PeerPid::new(info.pid),
        })),
    }
}

fn http2_endpoint(stream_window_bytes: u32) -> Endpoint {
    Endpoint::from_static("http://luned")
        .http2_adaptive_window(false)
        .initial_stream_window_size(stream_window_bytes)
        .initial_connection_window_size(connection_window_bytes(stream_window_bytes))
}

fn endpoint() -> Endpoint {
    http2_endpoint(STREAM_WINDOW_BYTES).connect_timeout(CONNECT)
}

async fn open(socket: PathBuf) -> Result<Opened, Error> {
    let gone = Gone::default();
    let mut guard = MarkOnDrop::arm(gone.clone());
    let tracked = gone.clone();
    let verified = Arc::new(OnceLock::new());
    let recorded = Arc::clone(&verified);
    let changed = Arc::new(AtomicBool::new(false));
    let swapped = Arc::clone(&changed);
    let mut at = Some(socket);
    let connected = endpoint()
        .connect_with_connector(service_fn(move |_: Uri| {
            let at = at.take();
            let gone = tracked.clone();
            let recorded = Arc::clone(&recorded);
            let swapped = Arc::clone(&swapped);
            async move {
                let at = at.ok_or_else(went)?;
                let before = SocketId::at(&at);
                let stream = mine(UnixStream::connect(&at).await?)?;
                let after = SocketId::at(&at);
                let Some(id) = before.filter(|before| Some(*before) == after) else {
                    swapped.store(true, Ordering::Relaxed);
                    return Err(went());
                };
                let _ = recorded.set(id);
                io::Result::Ok(TokioIo::new(Tracked { stream, gone }))
            }
        }))
        .await;
    match connected {
        Ok(channel) => {
            let id = *verified
                .get()
                .expect("connect_with_connector ran the connector once");
            guard.disarm();
            Ok(Opened::Connected { channel, gone, id })
        }
        Err(_) if changed.load(Ordering::Relaxed) => Ok(Opened::Changed),
        Err(error) => Err(error),
    }
}

struct Tracked {
    stream: UnixStream,
    gone: Gone,
}

impl Tracked {
    fn marked<T>(&self, context: &Context<'_>, polled: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        match &polled {
            Poll::Ready(Err(_)) => self.gone.mark(),
            Poll::Pending if !self.gone.register(context.waker()) => {
                return Poll::Ready(Err(went()));
            }
            Poll::Ready(Ok(_)) | Poll::Pending => {}
        }
        polled
    }
}

impl AsyncRead for Tracked {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.gone.is() {
            return Poll::Ready(Err(went()));
        }
        let (before, room) = (buffer.filled().len(), buffer.remaining());
        let polled = Pin::new(&mut self.stream).poll_read(context, buffer);
        match &polled {
            Poll::Ready(Ok(())) => {
                assert!(
                    buffer.filled().len() >= before,
                    "AsyncRead never shrinks the filled region of its buffer"
                );
                if room > 0 && buffer.filled().len() == before {
                    self.gone.mark();
                }
            }
            Poll::Ready(Err(_)) => self.gone.mark(),
            Poll::Pending if !self.gone.register(context.waker()) => {
                return Poll::Ready(Err(went()));
            }
            Poll::Pending => {}
        }
        polled
    }
}

impl AsyncWrite for Tracked {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.gone.is() {
            return Poll::Ready(Err(went()));
        }
        let polled = Pin::new(&mut self.stream).poll_write(context, buffer);
        self.marked(context, polled)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        if self.gone.is() {
            return Poll::Ready(Err(went()));
        }
        let polled = Pin::new(&mut self.stream).poll_write_vectored(context, buffers);
        self.marked(context, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.gone.is() {
            return Poll::Ready(Err(went()));
        }
        let polled = Pin::new(&mut self.stream).poll_flush(context);
        self.marked(context, polled)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.gone.mark();
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.gone.mark();
    }
}

#[derive(Clone, Debug)]
pub struct Within<S> {
    inner: S,
    answer: Duration,
    on_timeout: fn(Duration) -> Status,
    gone: Option<Gone>,
}

impl<S> Within<S> {
    pub(crate) fn new(inner: S, answer: Duration, on_timeout: fn(Duration) -> Status) -> Self {
        assert!(!answer.is_zero(), "a call waits some time for its answer");
        Within {
            inner,
            answer,
            on_timeout,
            gone: None,
        }
    }

    fn watched(inner: S, answer: Duration, on_timeout: fn(Duration) -> Status, gone: Gone) -> Self {
        assert!(!answer.is_zero(), "a call waits some time for its answer");
        Within {
            inner,
            answer,
            on_timeout,
            gone: Some(gone),
        }
    }
}

impl<S: Service<R>, R> Service<R> for Within<S>
where
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        let polled = self.inner.poll_ready(context);
        if let Poll::Ready(Err(_)) = &polled
            && let Some(gone) = &self.gone
        {
            gone.mark();
        }
        polled.map_err(Into::into)
    }

    fn call(&mut self, request: R) -> Self::Future {
        let (answer, on_timeout, gone) = (self.answer, self.on_timeout, self.gone.clone());
        let asked = self.inner.call(request);
        Box::pin(async move {
            match tokio::time::timeout(answer, asked).await {
                Ok(Ok(heard)) => Ok(heard),
                Ok(Err(error)) => {
                    if let Some(gone) = gone {
                        gone.mark();
                    }
                    Err(error.into())
                }
                Err(_) => Err(on_timeout(answer).into()),
            }
        })
    }
}

#[derive(Clone, Debug)]
pub struct Older<S> {
    inner: S,
    peer: &'static str,
}

impl<S> Older<S> {
    pub(crate) fn new(inner: S, peer: &'static str) -> Self {
        assert!(!peer.is_empty(), "an older peer is named");
        Older { inner, peer }
    }
}

impl<S, B, Answered> Service<http::Request<B>> for Older<S>
where
    S: Service<http::Request<B>, Response = http::Response<Answered>>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let path = request.uri().path();
        let asked = path.rsplit('/').next().unwrap_or(path).to_owned();
        let peer = self.peer;
        let answering = self.inner.call(request);
        Box::pin(async move {
            let mut answered = answering.await?;
            if lacks(answered.headers()) {
                let said = Status::unimplemented(older(peer, &asked));
                let _ = said.add_header(answered.headers_mut());
            }
            Ok(answered)
        })
    }
}

fn lacks(headers: &http::HeaderMap) -> bool {
    Status::from_header_map(headers).is_some_and(|status| {
        status.code() == tonic::Code::Unimplemented && status.message().is_empty()
    })
}

#[must_use]
pub fn older(peer: &str, asked: &str) -> String {
    format!("{peer} is older and can't do {asked} yet: update it")
}

fn timed_out(within: Duration) -> Status {
    Status::deadline_exceeded(unanswered(within))
}

#[must_use]
pub fn unanswered(within: Duration) -> String {
    format!("luned did not answer in {}s", within.as_secs_f64())
}

pub async fn info_of_any_build(
    folder: &Folder,
    answer: Answer,
) -> Result<api::InfoResponse, Unreached> {
    let wait = answer.waits();
    assert!(
        !wait.is_zero(),
        "an info call waits some time for its answer"
    );
    let mut daemon = connect(folder, answer).await.map_err(Unreached::Connect)?;
    let Ok(answered) = tokio::time::timeout(wait, daemon.info(())).await else {
        return Err(Unreached::Asked(Status::deadline_exceeded(unanswered(
            wait,
        ))));
    };
    answered.map(Response::into_inner).map_err(Unreached::Asked)
}

pub async fn connect(folder: &Folder, answer: Answer) -> Result<Daemon, Error> {
    let mut socket = Some(folder.socket());
    let channel = endpoint()
        .connect_with_connector(service_fn(move |_: Uri| {
            let socket = socket.take();
            async move {
                let socket = socket.ok_or_else(went)?;
                mine(UnixStream::connect(socket).await?).map(TokioIo::new)
            }
        }))
        .await?;
    Ok(daemon(channel, None, answer, HERE))
}

fn bridged_endpoint(round_trip: RoundTrip) -> Endpoint {
    http2_endpoint(BRIDGED_STREAM_WINDOW_BYTES)
        .http2_keep_alive_interval(QUIET)
        .keep_alive_timeout(round_trip.pong)
        .keep_alive_while_idle(true)
}

pub async fn through(
    command: std::process::Command,
    round_trip: RoundTrip,
) -> Result<Daemon, Error> {
    through_with_frames(command, round_trip)
        .await
        .map(|(daemon, _)| daemon)
}

pub(crate) async fn through_with_frames(
    command: std::process::Command,
    round_trip: RoundTrip,
) -> Result<(Daemon, DaemonFrames), Error> {
    let mut command = Some(command);
    let channel = bridged_endpoint(round_trip)
        .connect_with_connector(service_fn(move |_: Uri| {
            let command = command.take();
            async move {
                let command = command.ok_or_else(went)?;
                Piped::bridged(command).await.map(TokioIo::new)
            }
        }))
        .await?;
    Ok((
        daemon(channel.clone(), None, round_trip.answer, THERE),
        daemon_frames(channel, None, round_trip.answer, THERE),
    ))
}

fn went() -> io::Error {
    io::Error::new(ErrorKind::NotConnected, "the luned reached went")
}

#[derive(Debug)]
pub enum Unbridged {
    Io(io::Error),
    Ended(ExitStatus),
    Said(String),
    Silent,
}

impl fmt::Display for Unbridged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unbridged::Io(error) => write!(f, "{error}"),
            Unbridged::Ended(ended) => write!(f, "it ended before it reached luned ({ended})"),
            Unbridged::Said(said) => write!(f, "it said {said:?} before it reached luned"),
            Unbridged::Silent => {
                write!(
                    f,
                    "it neither reached luned nor ended in {}s",
                    REACH.as_secs()
                )
            }
        }
    }
}

impl std::error::Error for Unbridged {}

impl From<io::Error> for Unbridged {
    fn from(error: io::Error) -> Self {
        Unbridged::Io(error)
    }
}

pub async fn stream(folder: &Folder) -> io::Result<UnixStream> {
    mine(UnixStream::connect(folder.socket()).await?)
}

struct Piped {
    stdout: BufReader<ChildStdout>,
    stdin: ChildStdin,
    _child: Child,
}

impl Piped {
    async fn bridged(command: std::process::Command) -> Result<Self, Unbridged> {
        let deadline = Instant::now() + REACH;
        let mut command = tokio::process::Command::from(command);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = program::spawn_tokio(command.kill_on_drop(true))?;
        let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
            return Err(io::Error::other("a command spawned piped has no pipes").into());
        };
        let mut stdout = BufReader::new(stdout);
        let mut said = Vec::new();
        let mut line = (&mut stdout).take(SAID_MAX);
        let heard = line.read_until(b'\n', &mut said);
        if let Ok(heard) = timeout_at(deadline, heard).await {
            heard?;
        }
        match said.as_slice() {
            BRIDGED => Ok(Piped {
                stdout,
                stdin,
                _child: child,
            }),
            [] => match timeout_at(deadline, child.wait()).await {
                Ok(ended) => Err(Unbridged::Ended(ended?)),
                Err(_) => Err(Unbridged::Silent),
            },
            said => Err(Unbridged::Said(String::from_utf8_lossy(said).into_owned())),
        }
    }
}

impl AsyncRead for Piped {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stdout).poll_read(context, buffer)
    }
}

impl AsyncWrite for Piped {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stdin).poll_write(context, buffer)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stdin).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stdin).poll_shutdown(context)
    }
}

pub async fn listening(folder: &Folder) -> io::Result<Option<PeerPid>> {
    let stream = mine(UnixStream::connect(folder.socket()).await?)?;
    Ok(stream.peer_cred()?.pid().and_then(PeerPid::from_raw))
}

fn mine(stream: UnixStream) -> io::Result<UnixStream> {
    if stream.peer_cred()?.uid() != rustix::process::getuid().as_raw() {
        let refusal = "another user's process listens on luned's socket";
        return Err(io::Error::new(ErrorKind::PermissionDenied, refusal));
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::future::pending;
    use std::io::ErrorKind;
    use std::pin::Pin;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex, PoisonError};
    use std::time::Duration;

    use lune_protocol::socket::SocketId;
    use lune_waits::{Began, Gap, Lasted, Patience, awaited, eventually_async};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::{Notify, mpsc, oneshot, watch};
    use tokio::time::Instant;
    use tokio_stream::wrappers::{ReceiverStream, UnixListenerStream};
    use tokio_stream::{Stream, StreamExt as _};
    use tonic::body::Body;
    use tonic::codegen::http::{Request, Response};
    use tonic::transport::{Channel, Server};
    use tonic::{Code, Request as GrpcRequest, Response as GrpcResponse, Status, Streaming};
    use tower::{BoxError, ServiceExt as _, service_fn};

    use super::{
        ANSWER, ASKED_MAX, ASKED_WAITING_MAX, Answer, CONNECTING, CONNECTING_MAX, Gone, HELD_MAX,
        HERE, Incompatible, KEPT_MAX, Kept, LocalWatch, Older, PeerPid, QUESTIONS_MAX, Reached,
        RoundTrip, STREAM_WINDOW_BYTES, Shared, Tracked, Unasked, Unbridged, Unreached, Unsent,
        WatchError, Within, connect_matched, keep, kept, kept_at, lock_kept, reach, through,
        timed_out, unanswered,
    };
    use crate::api::daemon_client::DaemonClient;
    use crate::api::daemon_server::{Daemon as DaemonService, DaemonServer};
    use crate::api::{
        self, AnswerRequest, AskRequest, AskResponse, AskReviewRequest, ChangeProjectsRequest,
        ChangeProjectsResponse, CloneRepositoryRequest, CloneRepositoryResponse,
        CreateIssueRequest, DraftIssueRequest, DraftIssueResponse, FileIssueRequest,
        FileIssueResponse, FramesRequest, InfoResponse, InspectPullAckRequest,
        InspectPullAckResponse, IssueRepositoriesRequest, IssueRepositoriesResponse,
        KeepChecksRequest, KeepChecksResponse, KeepHandoffRequest, KeepHandoffResponse,
        KeepImageRequest, KeepImageResponse, KeepPrintedRequest, KeepPrintedResponse,
        ListAgentsResponse, ListContentsRequest, ListContentsResponse,
        ListGithubRepositoriesRequest, ListGithubRepositoriesResponse, ListRepositoriesRequest,
        ListRepositoriesResponse, ListSessionsRequest, ListSessionsResponse, ListSkillsRequest,
        ListSkillsResponse, ListWorkRequest, ListWorkResponse, MakeWorktreeRequest,
        MakeWorktreeResponse, PasteRequest, PasteResponse, PostPullAckRequest, PostPullAckResponse,
        PruneRequest, PruneResponse, PrunesRequest, PrunesResponse, ReadDiffRequest,
        ReadDiffResponse, RebaseRequest, RebaseResponse, SayRequest, SearchSessionsRequest,
        SearchSessionsResponse, ShowRequest, ShowResponse, TranscriptEndsRequest,
        TranscriptEndsResponse, WaitingRequest, WaitingResponse, WatchChangesRequest,
        WatchLocalChangesRequest, WatchLocalResponse, WatchRequest,
    };
    use crate::changes::Unchanged;
    use crate::folder::{self, Folder};
    use crate::mux::own::api::ToViewer;
    use crate::remote::Destination;
    use crate::{release, tasks};

    #[derive(Clone)]
    enum AgentsAnswer {
        Ok,
        Unavailable(String),
        Park {
            arrived: Arc<AtomicUsize>,
            release: Arc<Notify>,
        },
    }

    #[derive(Clone)]
    struct Stub {
        version: String,
        built: Option<u64>,
        protocol: Option<u32>,
        protocol_min: Option<u32>,
        pid: u32,
        infos: Arc<AtomicUsize>,
        agents: Arc<Mutex<AgentsAnswer>>,
        flooded: Arc<AtomicUsize>,
        contents: String,
        watch_seq: Arc<AtomicU64>,
        watch_versioned: Arc<AtomicBool>,
        watch_unchanged: Arc<AtomicUsize>,
        watch_afters: Arc<Mutex<Vec<Option<api::Version>>>>,
        searching: watch::Sender<usize>,
    }

    struct Searching(watch::Sender<usize>);

    impl Searching {
        fn begun(searching: &watch::Sender<usize>) -> Searching {
            searching.send_modify(|searches| *searches += 1);
            Searching(searching.clone())
        }
    }

    impl Drop for Searching {
        fn drop(&mut self) {
            self.0.send_modify(|searches| *searches -= 1);
        }
    }

    impl Stub {
        fn own() -> Stub {
            lune_protocol::stamp!();
            Stub {
                version: release::VERSION.to_owned(),
                built: release::built(),
                protocol: Some(lune_protocol::PROTOCOL),
                protocol_min: Some(lune_protocol::PROTOCOL_MIN),
                pid: std::process::id(),
                infos: Arc::new(AtomicUsize::new(0)),
                agents: Arc::new(Mutex::new(AgentsAnswer::Ok)),
                flooded: Arc::new(AtomicUsize::new(0)),
                contents: "x".repeat(32 * 1024),
                watch_seq: Arc::new(AtomicU64::new(0)),
                watch_versioned: Arc::new(AtomicBool::new(true)),
                watch_unchanged: Arc::new(AtomicUsize::new(0)),
                watch_afters: Arc::new(Mutex::new(Vec::new())),
                searching: watch::Sender::new(0),
            }
        }

        fn serve(&self, folder: &Folder) -> Served {
            self.serve_with(folder, |server| {
                server.max_concurrent_streams(QUESTIONS_MAX)
            })
        }

        fn serve_with(&self, folder: &Folder, configure: fn(Server) -> Server) -> Served {
            let tasks = tasks::shared();
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(folder.path().join(folder::LOCK))
                .unwrap();
            lock.try_lock()
                .expect("a stub serves a folder no other stub holds, as luned does");
            let socket = folder.socket();
            let _ = std::fs::remove_file(&socket);
            let std_listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            std_listener.set_nonblocking(true).unwrap();
            let accepted = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&accepted);
            let (stop, stopping) = oneshot::channel::<()>();
            let stub = self.clone();
            let handle = tasks.spawn(async move {
                let listener = UnixListener::from_std(std_listener).unwrap();
                let incoming = UnixListenerStream::new(listener).map(move |stream| {
                    if stream.is_ok() {
                        counted.fetch_add(1, Ordering::Relaxed);
                    }
                    stream
                });
                let shutdown = async move {
                    let _ = stopping.await;
                };
                let _ = configure(Server::builder())
                    .add_service(DaemonServer::new(stub))
                    .serve_with_incoming_shutdown(incoming, shutdown)
                    .await;
            });
            Served {
                accepted,
                lock: Some(lock),
                stop: Some(stop),
                handle,
            }
        }
    }

    struct Served {
        accepted: Arc<AtomicUsize>,
        lock: Option<std::fs::File>,
        stop: Option<oneshot::Sender<()>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Served {
        fn accepted(&self) -> usize {
            self.accepted.load(Ordering::Relaxed)
        }

        fn lets_go_of_its_folder(&mut self) {
            let lock = self.lock.take();
            assert!(
                lock.is_some(),
                "a served stub holds its folder until it lets go"
            );
        }

        async fn stop(mut self) {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
            }
            let _ = (&mut self.handle).await;
        }
    }

    impl Drop for Served {
        fn drop(&mut self) {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
            }
            self.handle.abort();
        }
    }

    fn unserved() -> Status {
        Status::unimplemented("unneeded in this test")
    }

    #[tonic::async_trait]
    impl DaemonService for Stub {
        type AskReviewStream = Pin<Box<dyn Stream<Item = Result<AskResponse, Status>> + Send>>;
        type AskStream = Pin<Box<dyn Stream<Item = Result<AskResponse, Status>> + Send>>;
        type CloneRepositoryStream =
            Pin<Box<dyn Stream<Item = Result<CloneRepositoryResponse, Status>> + Send>>;
        type NewProjectStream =
            Pin<Box<dyn Stream<Item = Result<api::NewProjectResponse, Status>> + Send>>;
        type PromoteScratchStream =
            Pin<Box<dyn Stream<Item = Result<api::PromoteScratchResponse, Status>> + Send>>;
        type CreateIssueStream =
            Pin<Box<dyn Stream<Item = Result<FileIssueResponse, Status>> + Send>>;
        type DraftIssueStream =
            Pin<Box<dyn Stream<Item = Result<DraftIssueResponse, Status>> + Send>>;
        type InspectPullAckStream =
            Pin<Box<dyn Stream<Item = Result<InspectPullAckResponse, Status>> + Send>>;
        type PostPullAckStream =
            Pin<Box<dyn Stream<Item = Result<PostPullAckResponse, Status>> + Send>>;
        type FileIssueStream =
            Pin<Box<dyn Stream<Item = Result<FileIssueResponse, Status>> + Send>>;
        type FramesStream = Pin<Box<dyn Stream<Item = Result<ToViewer, Status>> + Send>>;
        type HoldSizeStream =
            Pin<Box<dyn Stream<Item = Result<api::HoldSizeResponse, Status>> + Send>>;
        type InspectReviewPostStream =
            Pin<Box<dyn Stream<Item = Result<api::InspectReviewPostResponse, Status>> + Send>>;
        type KeepChecksStream =
            Pin<Box<dyn Stream<Item = Result<KeepChecksResponse, Status>> + Send>>;
        type KeepImageStream =
            Pin<Box<dyn Stream<Item = Result<KeepImageResponse, Status>> + Send>>;
        type ListGithubRepositoriesStream =
            Pin<Box<dyn Stream<Item = Result<ListGithubRepositoriesResponse, Status>> + Send>>;
        type ListWorkStream = Pin<Box<dyn Stream<Item = Result<ListWorkResponse, Status>> + Send>>;
        type MakeWorktreeStream =
            Pin<Box<dyn Stream<Item = Result<MakeWorktreeResponse, Status>> + Send>>;
        type PasteStream = Pin<Box<dyn Stream<Item = Result<PasteResponse, Status>> + Send>>;
        type PostReviewCommentsStream =
            Pin<Box<dyn Stream<Item = Result<api::PostReviewCommentsResponse, Status>> + Send>>;
        type PruneStream = Pin<Box<dyn Stream<Item = Result<PruneResponse, Status>> + Send>>;
        type PrunesStream = Pin<Box<dyn Stream<Item = Result<PrunesResponse, Status>> + Send>>;
        type ReadDiffStream = Pin<Box<dyn Stream<Item = Result<ReadDiffResponse, Status>> + Send>>;
        type RebaseStream = Pin<Box<dyn Stream<Item = Result<RebaseResponse, Status>> + Send>>;
        type GitCommitStream =
            Pin<Box<dyn Stream<Item = Result<api::GitCommitResponse, Status>> + Send>>;
        type GitPushStream =
            Pin<Box<dyn Stream<Item = Result<api::GitPushResponse, Status>> + Send>>;
        type CreatePullRequestStream =
            Pin<Box<dyn Stream<Item = Result<api::CreatePullRequestResponse, Status>> + Send>>;
        type DraftSourceControlStream =
            Pin<Box<dyn Stream<Item = Result<api::DraftSourceControlResponse, Status>> + Send>>;
        type ShowStream = Pin<Box<dyn Stream<Item = Result<ShowResponse, Status>> + Send>>;
        type TunnelStream =
            Pin<Box<dyn Stream<Item = Result<api::TunnelFromServer, Status>> + Send>>;

        async fn info(&self, _: GrpcRequest<()>) -> Result<GrpcResponse<InfoResponse>, Status> {
            self.infos.fetch_add(1, Ordering::Relaxed);
            Ok(GrpcResponse::new(InfoResponse {
                version: self.version.clone(),
                pid: self.pid,
                started_at: None,
                claude_folder: None,
                built: self.built,
                agy_folder: None,
                protocol: self.protocol,
                protocol_min: self.protocol_min,
                mux: None,
                graphql_usage: None,
                harnesses: Vec::new(),
            }))
        }

        async fn list_agents(
            &self,
            _: GrpcRequest<()>,
        ) -> Result<GrpcResponse<ListAgentsResponse>, Status> {
            let answer = self
                .agents
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            match answer {
                AgentsAnswer::Ok => Ok(GrpcResponse::new(ListAgentsResponse::default())),
                AgentsAnswer::Unavailable(why) => Err(Status::unavailable(why)),
                AgentsAnswer::Park { arrived, release } => {
                    let notified = release.notified();
                    arrived.fetch_add(1, Ordering::Relaxed);
                    notified.await;
                    Ok(GrpcResponse::new(ListAgentsResponse::default()))
                }
            }
        }

        async fn watch(
            &self,
            _: GrpcRequest<WatchRequest>,
        ) -> Result<GrpcResponse<api::Host>, Status> {
            Err(unserved())
        }

        async fn watch_changes(
            &self,
            request: GrpcRequest<WatchChangesRequest>,
        ) -> Result<GrpcResponse<api::WatchResponse>, Status> {
            let after = request.into_inner().after;
            self.watch_afters
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(after);
            if let Some(after) = after
                && self
                    .watch_unchanged
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok()
            {
                let response = api::WatchResponse {
                    answer: Some(api::watch_response::Answer::Unchanged(after)),
                };
                return Ok(GrpcResponse::new(response));
            }
            let version = self.watch_versioned.load(Ordering::Relaxed).then(|| {
                let seq = self.watch_seq.fetch_add(1, Ordering::Relaxed) + 1;
                api::Version { pid: self.pid, seq }
            });
            let host = api::Host {
                version,
                ..api::Host::default()
            };
            let response = api::WatchResponse {
                answer: Some(api::watch_response::Answer::Host(Box::new(host))),
            };
            Ok(GrpcResponse::new(response))
        }

        async fn watch_local_changes(
            &self,
            _: GrpcRequest<WatchLocalChangesRequest>,
        ) -> Result<GrpcResponse<WatchLocalResponse>, Status> {
            Err(unserved())
        }

        async fn list_contents(
            &self,
            _: GrpcRequest<ListContentsRequest>,
        ) -> Result<GrpcResponse<ListContentsResponse>, Status> {
            Ok(GrpcResponse::new(ListContentsResponse {
                listed: self.contents.clone(),
            }))
        }

        async fn list_worktree_files(
            &self,
            _: GrpcRequest<api::ListWorktreeFilesRequest>,
        ) -> Result<GrpcResponse<api::ListWorktreeFilesResponse>, Status> {
            Ok(GrpcResponse::new(api::ListWorktreeFilesResponse {
                files: Vec::new(),
                truncated: false,
            }))
        }

        async fn read_worktree_file(
            &self,
            _: GrpcRequest<api::ReadWorktreeFileRequest>,
        ) -> Result<GrpcResponse<api::ReadWorktreeFileResponse>, Status> {
            Err(Status::unimplemented("unused"))
        }

        async fn ask(
            &self,
            request: GrpcRequest<AskRequest>,
        ) -> Result<GrpcResponse<Self::AskStream>, Status> {
            let words = request.into_inner().words;
            if words == "flood" {
                let (sent, heard) = mpsc::channel(1);
                let flooded = Arc::clone(&self.flooded);
                tokio::spawn(async move {
                    let chunk = "x".repeat(16 * 1024);
                    for _ in 0..256 {
                        let step = Some(api::ask_response::Step::Said(chunk.clone()));
                        if sent
                            .send(Ok(AskResponse { step, runner: None }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        flooded.fetch_add(chunk.len(), Ordering::Relaxed);
                    }
                });
                return Ok(GrpcResponse::new(Box::pin(ReceiverStream::new(heard))));
            }
            let (sent, heard) = mpsc::channel(1);
            let step = Some(api::ask_response::Step::Said("held".to_owned()));
            let _ = sent.send(Ok(AskResponse { step, runner: None })).await;
            let hold = ReceiverStream::new(heard).chain(tokio_stream::pending());
            Ok(GrpcResponse::new(Box::pin(hold)))
        }

        async fn ask_review(
            &self,
            _: GrpcRequest<AskReviewRequest>,
        ) -> Result<GrpcResponse<Self::AskReviewStream>, Status> {
            Err(unserved())
        }

        async fn list_skills(
            &self,
            _: GrpcRequest<ListSkillsRequest>,
        ) -> Result<GrpcResponse<ListSkillsResponse>, Status> {
            Err(unserved())
        }

        async fn list_quick_commands(
            &self,
            _: GrpcRequest<api::ListQuickCommandsRequest>,
        ) -> Result<GrpcResponse<api::ListQuickCommandsResponse>, Status> {
            Err(unserved())
        }

        async fn keep_checks(
            &self,
            _: GrpcRequest<KeepChecksRequest>,
        ) -> Result<GrpcResponse<Self::KeepChecksStream>, Status> {
            Err(unserved())
        }

        async fn keep_printed(
            &self,
            _: GrpcRequest<KeepPrintedRequest>,
        ) -> Result<GrpcResponse<KeepPrintedResponse>, Status> {
            Err(unserved())
        }

        async fn keep_handoff(
            &self,
            _: GrpcRequest<KeepHandoffRequest>,
        ) -> Result<GrpcResponse<KeepHandoffResponse>, Status> {
            Err(unserved())
        }

        async fn list_repositories(
            &self,
            _: GrpcRequest<ListRepositoriesRequest>,
        ) -> Result<GrpcResponse<ListRepositoriesResponse>, Status> {
            Err(unserved())
        }

        async fn list_github_repositories(
            &self,
            _: GrpcRequest<ListGithubRepositoriesRequest>,
        ) -> Result<GrpcResponse<Self::ListGithubRepositoriesStream>, Status> {
            Err(unserved())
        }

        async fn clone_repository(
            &self,
            _: GrpcRequest<CloneRepositoryRequest>,
        ) -> Result<GrpcResponse<Self::CloneRepositoryStream>, Status> {
            Err(unserved())
        }

        async fn new_project(
            &self,
            _: GrpcRequest<api::NewProjectRequest>,
        ) -> Result<GrpcResponse<Self::NewProjectStream>, Status> {
            Err(unserved())
        }

        async fn list_scratch(
            &self,
            _: GrpcRequest<api::ListScratchRequest>,
        ) -> Result<GrpcResponse<api::ListScratchResponse>, Status> {
            Err(unserved())
        }

        async fn start_scratch(
            &self,
            _: GrpcRequest<api::StartScratchRequest>,
        ) -> Result<GrpcResponse<api::StartScratchResponse>, Status> {
            Err(unserved())
        }

        async fn promote_scratch(
            &self,
            _: GrpcRequest<api::PromoteScratchRequest>,
        ) -> Result<GrpcResponse<Self::PromoteScratchStream>, Status> {
            Err(unserved())
        }

        async fn waiting(
            &self,
            _: GrpcRequest<WaitingRequest>,
        ) -> Result<GrpcResponse<WaitingResponse>, Status> {
            Err(unserved())
        }

        async fn answer(&self, _: GrpcRequest<AnswerRequest>) -> Result<GrpcResponse<()>, Status> {
            Err(unserved())
        }

        async fn transcript_ends(
            &self,
            _: GrpcRequest<TranscriptEndsRequest>,
        ) -> Result<GrpcResponse<TranscriptEndsResponse>, Status> {
            Err(unserved())
        }

        async fn list_sessions(
            &self,
            _: GrpcRequest<ListSessionsRequest>,
        ) -> Result<GrpcResponse<ListSessionsResponse>, Status> {
            Err(unserved())
        }

        async fn search_sessions(
            &self,
            _: GrpcRequest<SearchSessionsRequest>,
        ) -> Result<GrpcResponse<SearchSessionsResponse>, Status> {
            let _searching = Searching::begun(&self.searching);
            pending().await
        }

        async fn say(&self, _: GrpcRequest<SayRequest>) -> Result<GrpcResponse<()>, Status> {
            Err(unserved())
        }

        async fn paste(
            &self,
            _: GrpcRequest<PasteRequest>,
        ) -> Result<GrpcResponse<Self::PasteStream>, Status> {
            Err(unserved())
        }

        async fn prunes(
            &self,
            _: GrpcRequest<PrunesRequest>,
        ) -> Result<GrpcResponse<Self::PrunesStream>, Status> {
            Err(unserved())
        }

        async fn prune(
            &self,
            _: GrpcRequest<PruneRequest>,
        ) -> Result<GrpcResponse<Self::PruneStream>, Status> {
            Err(unserved())
        }

        async fn rebase(
            &self,
            _: GrpcRequest<RebaseRequest>,
        ) -> Result<GrpcResponse<Self::RebaseStream>, Status> {
            Err(unserved())
        }

        async fn git_status(
            &self,
            _: GrpcRequest<api::GitStatusRequest>,
        ) -> Result<GrpcResponse<api::GitStatusResponse>, Status> {
            Err(unserved())
        }

        async fn git_stage(
            &self,
            _: GrpcRequest<api::GitStageRequest>,
        ) -> Result<GrpcResponse<api::GitStageResponse>, Status> {
            Err(unserved())
        }

        async fn git_commit(
            &self,
            _: GrpcRequest<api::GitCommitRequest>,
        ) -> Result<GrpcResponse<Self::GitCommitStream>, Status> {
            Err(unserved())
        }

        async fn git_push(
            &self,
            _: GrpcRequest<api::GitPushRequest>,
        ) -> Result<GrpcResponse<Self::GitPushStream>, Status> {
            Err(unserved())
        }

        async fn create_pull_request(
            &self,
            _: GrpcRequest<api::CreatePullRequestRequest>,
        ) -> Result<GrpcResponse<Self::CreatePullRequestStream>, Status> {
            Err(unserved())
        }

        async fn draft_source_control(
            &self,
            _: GrpcRequest<api::DraftSourceControlRequest>,
        ) -> Result<GrpcResponse<Self::DraftSourceControlStream>, Status> {
            Err(unserved())
        }

        async fn file_issue(
            &self,
            _: GrpcRequest<FileIssueRequest>,
        ) -> Result<GrpcResponse<Self::FileIssueStream>, Status> {
            Err(unserved())
        }

        async fn draft_issue(
            &self,
            _: GrpcRequest<DraftIssueRequest>,
        ) -> Result<GrpcResponse<Self::DraftIssueStream>, Status> {
            Err(unserved())
        }

        async fn create_issue(
            &self,
            _: GrpcRequest<CreateIssueRequest>,
        ) -> Result<GrpcResponse<Self::CreateIssueStream>, Status> {
            Err(unserved())
        }

        async fn issue_repositories(
            &self,
            _: GrpcRequest<IssueRepositoriesRequest>,
        ) -> Result<GrpcResponse<IssueRepositoriesResponse>, Status> {
            Err(unserved())
        }

        async fn inspect_pull_ack(
            &self,
            _: GrpcRequest<InspectPullAckRequest>,
        ) -> Result<GrpcResponse<Self::InspectPullAckStream>, Status> {
            Err(unserved())
        }

        async fn post_pull_ack(
            &self,
            _: GrpcRequest<PostPullAckRequest>,
        ) -> Result<GrpcResponse<Self::PostPullAckStream>, Status> {
            Err(unserved())
        }

        async fn inspect_review_post(
            &self,
            _: GrpcRequest<api::InspectReviewPostRequest>,
        ) -> Result<GrpcResponse<Self::InspectReviewPostStream>, Status> {
            Err(unserved())
        }

        async fn post_review_comments(
            &self,
            _: GrpcRequest<api::PostReviewCommentsRequest>,
        ) -> Result<GrpcResponse<Self::PostReviewCommentsStream>, Status> {
            Err(unserved())
        }

        async fn watch_review(
            &self,
            _: GrpcRequest<api::WatchReviewRequest>,
        ) -> Result<GrpcResponse<()>, Status> {
            Err(unserved())
        }

        async fn unwatch_review(
            &self,
            _: GrpcRequest<api::UnwatchReviewRequest>,
        ) -> Result<GrpcResponse<api::UnwatchReviewResponse>, Status> {
            Err(unserved())
        }

        async fn set_review_hidden(
            &self,
            _: GrpcRequest<api::SetReviewHiddenRequest>,
        ) -> Result<GrpcResponse<api::SetReviewHiddenResponse>, Status> {
            Err(unserved())
        }

        async fn start_orchestrator(
            &self,
            _: GrpcRequest<api::StartOrchestratorRequest>,
        ) -> Result<GrpcResponse<api::StartOrchestratorResponse>, Status> {
            Err(unserved())
        }

        async fn stop_orchestrator(
            &self,
            _: GrpcRequest<api::StopOrchestratorRequest>,
        ) -> Result<GrpcResponse<api::StopOrchestratorResponse>, Status> {
            Err(unserved())
        }

        async fn list_orchestrators(
            &self,
            _: GrpcRequest<api::ListOrchestratorsRequest>,
        ) -> Result<GrpcResponse<api::ListOrchestratorsResponse>, Status> {
            Err(unserved())
        }

        async fn note_journal(
            &self,
            _: GrpcRequest<api::NoteJournalRequest>,
        ) -> Result<GrpcResponse<api::NoteJournalResponse>, Status> {
            Err(unserved())
        }

        async fn register_push_device(
            &self,
            _: GrpcRequest<api::RegisterPushDeviceRequest>,
        ) -> Result<GrpcResponse<api::RegisterPushDeviceResponse>, Status> {
            Err(unserved())
        }

        async fn unregister_push_device(
            &self,
            _: GrpcRequest<api::UnregisterPushDeviceRequest>,
        ) -> Result<GrpcResponse<api::UnregisterPushDeviceResponse>, Status> {
            Err(unserved())
        }

        type StartPairingStream =
            tokio_stream::wrappers::ReceiverStream<Result<api::StartPairingResponse, Status>>;

        async fn start_pairing(
            &self,
            _: GrpcRequest<api::StartPairingRequest>,
        ) -> Result<GrpcResponse<Self::StartPairingStream>, Status> {
            Err(unserved())
        }

        async fn list_devices(
            &self,
            _: GrpcRequest<api::ListDevicesRequest>,
        ) -> Result<GrpcResponse<api::ListDevicesResponse>, Status> {
            Err(unserved())
        }

        async fn revoke_device(
            &self,
            _: GrpcRequest<api::RevokeDeviceRequest>,
        ) -> Result<GrpcResponse<api::RevokeDeviceResponse>, Status> {
            Err(unserved())
        }

        async fn claim_pairing(
            &self,
            _: GrpcRequest<api::ClaimPairingRequest>,
        ) -> Result<GrpcResponse<api::ClaimPairingResponse>, Status> {
            Err(unserved())
        }

        async fn need_you(
            &self,
            _: GrpcRequest<api::NeedYouRequest>,
        ) -> Result<GrpcResponse<api::NeedYouResponse>, Status> {
            Err(unserved())
        }

        async fn need_done(
            &self,
            _: GrpcRequest<api::NeedDoneRequest>,
        ) -> Result<GrpcResponse<api::NeedDoneResponse>, Status> {
            Err(unserved())
        }

        async fn list_needs(
            &self,
            _: GrpcRequest<api::ListNeedsRequest>,
        ) -> Result<GrpcResponse<api::ListNeedsResponse>, Status> {
            Err(unserved())
        }

        async fn talk_brief(
            &self,
            _: GrpcRequest<api::TalkBriefRequest>,
        ) -> Result<GrpcResponse<api::TalkBriefResponse>, Status> {
            Err(unserved())
        }

        async fn list_overnight_queue(
            &self,
            _: GrpcRequest<api::ListOvernightQueueRequest>,
        ) -> Result<GrpcResponse<api::ListOvernightQueueResponse>, Status> {
            Err(unserved())
        }

        async fn add_overnight_queue(
            &self,
            _: GrpcRequest<api::AddOvernightQueueRequest>,
        ) -> Result<GrpcResponse<api::AddOvernightQueueResponse>, Status> {
            Err(unserved())
        }

        async fn remove_overnight_queue(
            &self,
            _: GrpcRequest<api::RemoveOvernightQueueRequest>,
        ) -> Result<GrpcResponse<api::RemoveOvernightQueueResponse>, Status> {
            Err(unserved())
        }

        async fn prune_overnight_queue(
            &self,
            _: GrpcRequest<api::PruneOvernightQueueRequest>,
        ) -> Result<GrpcResponse<api::PruneOvernightQueueResponse>, Status> {
            Err(unserved())
        }

        async fn note_input(
            &self,
            _: GrpcRequest<api::NoteInputRequest>,
        ) -> Result<GrpcResponse<()>, Status> {
            Err(unserved())
        }

        async fn open_terminal(
            &self,
            _: GrpcRequest<api::OpenTerminalRequest>,
        ) -> Result<GrpcResponse<api::OpenTerminalResponse>, Status> {
            Err(unserved())
        }

        async fn update_ask_view(
            &self,
            _: GrpcRequest<api::UpdateAskViewRequest>,
        ) -> Result<GrpcResponse<api::UpdateAskViewResponse>, Status> {
            Err(unserved())
        }

        async fn focus_view(
            &self,
            _: GrpcRequest<api::FocusViewRequest>,
        ) -> Result<GrpcResponse<()>, Status> {
            Err(unserved())
        }

        async fn send_input(
            &self,
            _: GrpcRequest<api::SendInputRequest>,
        ) -> Result<GrpcResponse<()>, Status> {
            Err(unserved())
        }

        async fn dump_terminal(
            &self,
            _: GrpcRequest<api::DumpTerminalRequest>,
        ) -> Result<GrpcResponse<api::DumpTerminalResponse>, Status> {
            Err(unserved())
        }

        async fn read_review_findings(
            &self,
            _: GrpcRequest<api::ReadReviewFindingsRequest>,
        ) -> Result<GrpcResponse<api::ReadReviewFindingsResponse>, Status> {
            Err(unserved())
        }

        async fn update_review_findings(
            &self,
            _: GrpcRequest<api::UpdateReviewFindingsRequest>,
        ) -> Result<GrpcResponse<api::UpdateReviewFindingsResponse>, Status> {
            Err(unserved())
        }

        async fn record_review_finding_issue(
            &self,
            _: GrpcRequest<api::RecordReviewFindingIssueRequest>,
        ) -> Result<GrpcResponse<api::RecordReviewFindingIssueResponse>, Status> {
            Err(unserved())
        }

        async fn list_saved_reviews(
            &self,
            _: GrpcRequest<api::ListSavedReviewsRequest>,
        ) -> Result<GrpcResponse<api::ListSavedReviewsResponse>, Status> {
            Err(unserved())
        }

        async fn create_automation(
            &self,
            _: GrpcRequest<api::CreateAutomationRequest>,
        ) -> Result<GrpcResponse<api::CreateAutomationResponse>, Status> {
            Err(unserved())
        }

        async fn list_automations(
            &self,
            _: GrpcRequest<api::ListAutomationsRequest>,
        ) -> Result<GrpcResponse<api::ListAutomationsResponse>, Status> {
            Err(unserved())
        }

        async fn show_automation(
            &self,
            _: GrpcRequest<api::ShowAutomationRequest>,
        ) -> Result<GrpcResponse<api::ShowAutomationResponse>, Status> {
            Err(unserved())
        }

        async fn update_automation(
            &self,
            _: GrpcRequest<api::UpdateAutomationRequest>,
        ) -> Result<GrpcResponse<api::UpdateAutomationResponse>, Status> {
            Err(unserved())
        }

        async fn remove_automation(
            &self,
            _: GrpcRequest<api::RemoveAutomationRequest>,
        ) -> Result<GrpcResponse<api::RemoveAutomationResponse>, Status> {
            Err(unserved())
        }

        async fn run_automation_now(
            &self,
            _: GrpcRequest<api::RunAutomationNowRequest>,
        ) -> Result<GrpcResponse<api::RunAutomationNowResponse>, Status> {
            Err(unserved())
        }

        async fn list_automation_runs(
            &self,
            _: GrpcRequest<api::ListAutomationRunsRequest>,
        ) -> Result<GrpcResponse<api::ListAutomationRunsResponse>, Status> {
            Err(unserved())
        }

        async fn show_automation_run(
            &self,
            _: GrpcRequest<api::ShowAutomationRunRequest>,
        ) -> Result<GrpcResponse<api::ShowAutomationRunResponse>, Status> {
            Err(unserved())
        }

        async fn keep_image(
            &self,
            _: GrpcRequest<Streaming<KeepImageRequest>>,
        ) -> Result<GrpcResponse<Self::KeepImageStream>, Status> {
            Err(unserved())
        }

        async fn show(
            &self,
            _: GrpcRequest<Streaming<ShowRequest>>,
        ) -> Result<GrpcResponse<Self::ShowStream>, Status> {
            Err(unserved())
        }

        async fn frames(
            &self,
            _: GrpcRequest<Streaming<FramesRequest>>,
        ) -> Result<GrpcResponse<Self::FramesStream>, Status> {
            Err(unserved())
        }

        async fn hold_size(
            &self,
            _: GrpcRequest<Streaming<api::HoldSizeRequest>>,
        ) -> Result<GrpcResponse<Self::HoldSizeStream>, Status> {
            Err(unserved())
        }

        async fn change_projects(
            &self,
            _: GrpcRequest<ChangeProjectsRequest>,
        ) -> Result<GrpcResponse<ChangeProjectsResponse>, Status> {
            Err(unserved())
        }

        async fn make_worktree(
            &self,
            _: GrpcRequest<MakeWorktreeRequest>,
        ) -> Result<GrpcResponse<Self::MakeWorktreeStream>, Status> {
            Err(unserved())
        }

        async fn list_work(
            &self,
            _: GrpcRequest<ListWorkRequest>,
        ) -> Result<GrpcResponse<Self::ListWorkStream>, Status> {
            Err(unserved())
        }

        async fn read_diff(
            &self,
            _: GrpcRequest<ReadDiffRequest>,
        ) -> Result<GrpcResponse<Self::ReadDiffStream>, Status> {
            Err(unserved())
        }

        async fn list_resume(
            &self,
            _: GrpcRequest<api::ListResumeRequest>,
        ) -> Result<GrpcResponse<api::ListResumeResponse>, Status> {
            Err(unserved())
        }

        async fn reload_resume(
            &self,
            _: GrpcRequest<api::ReloadResumeRequest>,
        ) -> Result<GrpcResponse<api::ReloadResumeResponse>, Status> {
            Err(unserved())
        }

        async fn start_flow(
            &self,
            _: GrpcRequest<api::StartFlowRequest>,
        ) -> Result<GrpcResponse<api::FlowStateResponse>, Status> {
            Err(unserved())
        }

        async fn start_review_flow(
            &self,
            _: GrpcRequest<api::StartReviewFlowRequest>,
        ) -> Result<GrpcResponse<api::FlowStateResponse>, Status> {
            Err(unserved())
        }

        async fn start_review_fix_flow(
            &self,
            _: GrpcRequest<api::StartReviewFixFlowRequest>,
        ) -> Result<GrpcResponse<api::FlowStateResponse>, Status> {
            Err(unserved())
        }

        async fn control_flow(
            &self,
            _: GrpcRequest<api::ControlFlowRequest>,
        ) -> Result<GrpcResponse<api::FlowStateResponse>, Status> {
            Err(unserved())
        }

        async fn set_flow_limits(
            &self,
            _: GrpcRequest<api::SetFlowLimitsRequest>,
        ) -> Result<GrpcResponse<api::SetFlowLimitsResponse>, Status> {
            Err(unserved())
        }

        async fn set_flow_hold(
            &self,
            _: GrpcRequest<api::SetFlowHoldRequest>,
        ) -> Result<GrpcResponse<api::SetFlowHoldResponse>, Status> {
            Err(unserved())
        }

        async fn move_flow(
            &self,
            _: GrpcRequest<api::MoveFlowRequest>,
        ) -> Result<GrpcResponse<api::MoveFlowResponse>, Status> {
            Err(unserved())
        }

        async fn report_flow_step(
            &self,
            _: GrpcRequest<api::ReportFlowStepRequest>,
        ) -> Result<GrpcResponse<api::ReportFlowStepResponse>, Status> {
            Err(unserved())
        }

        async fn list_flows(
            &self,
            _: GrpcRequest<api::ListFlowsRequest>,
        ) -> Result<GrpcResponse<api::ListFlowsResponse>, Status> {
            Err(unserved())
        }

        async fn hardware(
            &self,
            _: GrpcRequest<api::HardwareRequest>,
        ) -> Result<GrpcResponse<api::HardwareResponse>, Status> {
            Err(unserved())
        }

        async fn builds(
            &self,
            _: GrpcRequest<api::BuildsRequest>,
        ) -> Result<GrpcResponse<api::BuildsResponse>, Status> {
            Err(unserved())
        }

        async fn update_mux(
            &self,
            _: GrpcRequest<api::UpdateMuxRequest>,
        ) -> Result<GrpcResponse<api::UpdateMuxResponse>, Status> {
            Err(unserved())
        }

        async fn journal(
            &self,
            _: GrpcRequest<api::JournalRequest>,
        ) -> Result<GrpcResponse<api::JournalResponse>, Status> {
            Err(unserved())
        }

        async fn list_listening_ports(
            &self,
            _: GrpcRequest<api::ListListeningPortsRequest>,
        ) -> Result<GrpcResponse<api::ListListeningPortsResponse>, Status> {
            Err(unserved())
        }

        async fn open_forward(
            &self,
            _: GrpcRequest<api::OpenForwardRequest>,
        ) -> Result<GrpcResponse<api::OpenForwardResponse>, Status> {
            Err(unserved())
        }

        async fn close_forward(
            &self,
            _: GrpcRequest<api::CloseForwardRequest>,
        ) -> Result<GrpcResponse<api::CloseForwardResponse>, Status> {
            Err(unserved())
        }

        async fn list_forwards(
            &self,
            _: GrpcRequest<api::ListForwardsRequest>,
        ) -> Result<GrpcResponse<api::ListForwardsResponse>, Status> {
            Err(unserved())
        }

        async fn tunnel(
            &self,
            request: GrpcRequest<Streaming<api::TunnelFromClient>>,
        ) -> Result<GrpcResponse<Self::TunnelStream>, Status> {
            Ok(GrpcResponse::new(Box::pin(crate::forwards::serve_tunnel(
                request.into_inner(),
            ))))
        }
    }

    fn temp_folder() -> (tempfile::TempDir, Folder) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lune");
        let folder = folder::make(&path).unwrap();
        (dir, folder)
    }

    #[test]
    fn lune_keeps_one_connection_to_luned_and_checks_its_build_once_until_it_goes() {
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve(&folder);

        let transient = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let Reached::Matched(first) = transient.block_on(reach(&folder)).unwrap() else {
            panic!("the own build did not match");
        };
        drop(transient);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(second) = reach(&folder).await.unwrap() else {
                panic!("the cached channel did not match");
            };
            second.list_agents(ANSWER).await.unwrap();
            assert_eq!(
                served.accepted(),
                1,
                "a kept channel opens no second connection"
            );
            assert_eq!(
                stub.infos.load(Ordering::Relaxed),
                1,
                "build is checked once per channel"
            );

            *stub.agents.lock().unwrap() =
                AgentsAnswer::Unavailable("luned does not reach far now".to_owned());
            let far = second.list_agents(ANSWER).await;
            let Err(Unasked::Asked(status)) = far else {
                panic!("a server Unavailable did not arrive as Unasked::Asked");
            };
            assert_eq!(status.code(), Code::Unavailable);
            assert!(
                !first.gone.is(),
                "a server-returned Unavailable leaves the local channel kept"
            );
            *stub.agents.lock().unwrap() = AgentsAnswer::Ok;
            let Reached::Matched(third) = reach(&folder).await.unwrap() else {
                panic!("the kept channel vanished after a server-returned Unavailable");
            };
            third.list_agents(ANSWER).await.unwrap();
            assert_eq!(
                served.accepted(),
                1,
                "the same connection serves calls after Unavailable"
            );
            assert_eq!(stub.infos.load(Ordering::Relaxed), 1);
        });

        tasks.block_on(async {
            served.stop().await;
            eventually_async("lune sees its closed connection go", async || {
                first.gone.is().then_some(())
            })
            .await;
            assert!(
                kept(&folder).is_none(),
                "a closed connection evicts its kept channel"
            );
            let gone = first.list_agents(ANSWER).await.unwrap_err();
            assert!(
                matches!(gone, Unasked::Unsent(Unsent::ChannelGone)),
                "a gone channel refuses before sending: {gone:?}"
            );
        });

        let fresh = stub.serve(&folder);
        tasks.block_on(async {
            let Reached::Matched(again) = reach(&folder).await.unwrap() else {
                panic!("a fresh luned did not match");
            };
            again.list_agents(ANSWER).await.unwrap();
            assert_eq!(fresh.accepted(), 1);
            assert_eq!(stub.infos.load(Ordering::Relaxed), 2);
        });
    }

    #[test]
    fn a_kept_channel_to_a_folder_no_luned_holds_is_gone_though_its_connection_stays_open() {
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let mut served = stub.serve(&folder);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(first) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            first.list_agents(ANSWER).await.unwrap();
            assert!(kept(&folder).is_some(), "a held folder keeps its channel");

            served.lets_go_of_its_folder();
            assert!(
                kept(&folder).is_none(),
                "a folder no luned holds keeps no channel"
            );
            assert!(first.gone.is(), "its channel is gone, open as it is");
            let gone = first.list_agents(ANSWER).await.unwrap_err();
            assert!(
                matches!(gone, Unasked::Unsent(Unsent::ChannelGone)),
                "a gone channel refuses before sending: {gone:?}"
            );
            assert_eq!(served.accepted(), 1);
        });

        let fresh = stub.serve(&folder);
        tasks.block_on(async {
            let Reached::Matched(again) = reach(&folder).await.unwrap() else {
                panic!("a fresh luned did not match");
            };
            again.list_agents(ANSWER).await.unwrap();
            assert_eq!(fresh.accepted(), 1, "lune connects afresh");
        });
    }

    #[test]
    fn a_kept_channel_stays_while_its_folder_s_lock_is_missing_or_unread() {
        use std::os::unix::fs::PermissionsExt as _;

        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve(&folder);
        let lock = folder.path().join(folder::LOCK);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(first) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };

            std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::File::open(&lock).is_err() {
                assert!(
                    kept(&folder).is_some(),
                    "a lock lune cannot read leaves its channel kept"
                );
                assert!(first.unsure_said.load(Ordering::Relaxed));
            }

            std::fs::remove_file(&lock).unwrap();
            assert_eq!(folder::claimed(&folder).unwrap(), folder::Claimed::Unmade);
            assert!(
                kept(&folder).is_some(),
                "a missing lock is no sign that luned ended"
            );
            assert!(
                first.unsure_said.load(Ordering::Relaxed),
                "lune says it is unsure once its folder's lock is gone"
            );
            assert!(!first.gone.is());
            first.list_agents(ANSWER).await.unwrap();
            assert_eq!(served.accepted(), 1, "lune never connected again");
        });
    }

    #[test]
    fn a_replaced_socket_rechecks_luned_s_build_and_never_caches_an_incompatible_one() {
        let (_dir, folder) = temp_folder();
        let own = Stub::own();
        let mut old = own.serve(&folder);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(first) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            let old_id = SocketId::at(&folder.socket()).unwrap();
            first.list_agents(ANSWER).await.unwrap();
            assert!(kept(&folder).is_some());

            let mut next_build = Stub::own();
            next_build.version = "99.0.0".to_owned();
            next_build.built = None;
            old.lets_go_of_its_folder();
            let mut next_served = next_build.serve(&folder);
            let Reached::Matched(second) = reach(&folder).await.unwrap() else {
                panic!("another build at a compatible level was refused");
            };
            let stale_gone = Gone::default();
            let stale = Kept {
                shared: super::Shared::new(first.channel.clone(), stale_gone.clone()),
                socket_id: old_id,
            };
            let returned = keep(&folder.socket(), stale)
                .expect("a stale keep returns the already-kept live channel for the new socket");
            assert!(
                stale_gone.is(),
                "a stale channel arriving after restart is marked gone"
            );
            assert!(!returned.gone.is(), "keep never returns a gone channel");
            assert!(
                !second.gone.is(),
                "a stale keep leaves the live channel untouched"
            );
            let Reached::Matched(still) = reach(&folder).await.unwrap() else {
                panic!("the live channel did not stay kept after a stale keep");
            };
            still.list_agents(ANSWER).await.unwrap();
            assert_eq!(next_served.accepted(), 1);

            let mut newer = Stub::own();
            newer.version = "99.0.0".to_owned();
            newer.built = None;
            newer.protocol = Some(lune_protocol::PROTOCOL + 1);
            newer.protocol_min = Some(lune_protocol::PROTOCOL + 1);
            newer.pid = 4242;
            next_served.lets_go_of_its_folder();
            let replaced = newer.serve(&folder);

            let Reached::Incompatible(incompatible) = reach(&folder).await.unwrap() else {
                panic!("a replaced luned of a newer protocol was not refused");
            };
            assert_eq!(incompatible.build().side(), release::Side::Ahead);
            assert_eq!(incompatible.pid(), PeerPid::new(4242));
            assert!(
                second.gone.is(),
                "replacing the socket marks the old channel gone"
            );
            assert!(
                kept(&folder).is_none(),
                "an incompatible build is never kept in the cache"
            );
            let stale_no_live = Kept {
                shared: super::Shared::new(first.channel.clone(), Gone::default()),
                socket_id: old_id,
            };
            assert!(
                keep(&folder.socket(), stale_no_live).is_none(),
                "a stale keep with no live cached entry returns None rather than a gone channel"
            );

            let Reached::Incompatible(_) = reach(&folder).await.unwrap() else {
                panic!("a second reach to an incompatible build was not refused");
            };
            assert_eq!(
                replaced.accepted(),
                2,
                "incompatible builds connect afresh each time"
            );
            assert_eq!(newer.infos.load(Ordering::Relaxed), 2);
        });
    }

    #[test]
    fn a_connection_hyper_lets_go_of_or_errors_on_marks_its_channel_gone() {
        let tasks = tasks::shared();
        let _entered = tasks.enter();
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

        tasks.block_on(async {
            const IMPATIENT: Answer = Answer::of(Duration::from_millis(50));
            let gone = Gone::default();
            let ok = service_fn(|()| async { Ok::<_, &'static str>(()) });
            let mut watched = Within::watched(ok, ANSWER.waits(), timed_out, gone.clone());
            watched.ready().await.unwrap();
            watched.oneshot(()).await.unwrap();
            assert!(
                !gone.is(),
                "an Ok transport response leaves the channel alive"
            );

            let silent = service_fn(|()| pending::<Result<(), &'static str>>());
            let watched = Within::watched(silent, IMPATIENT.waits(), timed_out, gone.clone());
            let late = watched.oneshot(()).await.unwrap_err();
            assert_eq!(
                late.downcast_ref::<Status>().unwrap().code(),
                Code::DeadlineExceeded
            );
            assert!(!gone.is(), "a call deadline leaves the channel alive");

            let broken = service_fn(|()| async { Err::<(), _>("goaway") });
            let watched = Within::watched(broken, ANSWER.waits(), timed_out, gone.clone());
            assert!(watched.oneshot(()).await.is_err());
            assert!(gone.is(), "a transport error marks the channel gone");
        });
    }

    #[test]
    fn lune_bounds_held_streams_and_keeps_room_for_questions_on_one_channel() {
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve(&folder);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(shared) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            let mut watching = shared.watching(ANSWER, LocalWatch::Client).unwrap();
            let first = watching.next().await.unwrap();
            stub.watch_unchanged.store(1, Ordering::Relaxed);
            let second = watching.next().await.unwrap();
            assert_eq!(
                *stub.watch_afters.lock().unwrap(),
                vec![
                    None,
                    Some(first.version.to_api()),
                    Some(first.version.to_api())
                ],
                "Watching::next skips Unchanged and keeps asking past the last seen version"
            );
            assert!(second.version.seq() > first.version.seq());

            let mut held = Vec::new();
            for _ in 0..(HELD_MAX - 1) {
                let mut stream = shared
                    .ask(ANSWER, AskRequest::default())
                    .await
                    .expect("a stream within HELD_MAX opens");
                assert!(stream.message().await.unwrap().is_some());
                held.push(stream);
            }
            let refused = shared
                .ask(ANSWER, AskRequest::default())
                .await
                .err()
                .expect("a stream past HELD_MAX is refused");
            assert!(
                matches!(refused, Unasked::Unsent(Unsent::HoldsFull)),
                "{refused:?}"
            );
            assert!(matches!(
                Unchanged::of_asked(&refused),
                Unchanged::Refused(_)
            ));
            let nixos: Destination = "nixos".parse().unwrap();
            assert_eq!(
                refused.said(Some(&nixos)),
                format!("lune holds at most {HELD_MAX} streams to luned at once"),
                "a local budget refusal is never attributed to a remote machine"
            );
            let refused_watch = shared
                .watching(ANSWER, LocalWatch::Client)
                .err()
                .expect("watch shares HELD_MAX");
            assert_eq!(refused_watch, Unsent::HoldsFull);
            assert!(
                !shared.gone.is(),
                "refusing past HELD_MAX leaves the channel kept"
            );

            shared.list_agents(ANSWER).await.unwrap();
            assert_eq!(
                served.accepted(),
                1,
                "questions share the same connection while HELD is full"
            );

            drop(held.pop());
            let mut freed = shared
                .ask(ANSWER, AskRequest::default())
                .await
                .expect("dropping a held stream makes room for another");
            assert!(freed.message().await.unwrap().is_some());
            drop(watching);
            drop(held);
            drop(freed);

            stub.watch_versioned.store(false, Ordering::Relaxed);
            let mut unversioned = shared.watching(ANSWER, LocalWatch::Window).unwrap();
            assert!(
                matches!(unversioned.next().await, Err(WatchError::Unread(_))),
                "Watching::next rejects an answer with no version"
            );
        });
    }

    #[test]
    fn a_question_dropped_midway_ends_its_handler_and_keeps_the_channel() {
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let mut searching = stub.searching.subscribe();
        let served = stub.serve(&folder);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(shared) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            let client = shared.clone();
            let asked = tasks.spawn(async move {
                let request = SearchSessionsRequest::default();
                client.search_sessions(ANSWER, request).await
            });
            let begun = searching.wait_for(|searches| *searches == 1);
            drop(awaited("the search reaches its handler", begun).await);

            asked.abort();
            assert!(asked.await.unwrap_err().is_cancelled());
            let ended = searching.wait_for(|searches| *searches == 0);
            drop(awaited("the dropped search ends its handler", ended).await);

            assert!(!shared.gone.is(), "the channel outlives the question");
            shared.list_agents(ANSWER).await.unwrap();
            assert_eq!(served.accepted(), 1, "the next question rides the same one");
        });
    }

    #[test]
    fn short_question_bursts_wait_their_turn_up_to_the_bound_and_timeout_cleanly() {
        const IMPATIENT: Answer = Answer::of(Duration::from_millis(50));
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let arrived = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        *stub.agents.lock().unwrap() = AgentsAnswer::Park {
            arrived: Arc::clone(&arrived),
            release: Arc::clone(&release),
        };
        let served = stub.serve(&folder);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(shared) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            let mut active = Vec::new();
            for _ in 0..ASKED_MAX {
                let client = shared.clone();
                active.push(tasks.spawn(async move { client.list_agents(ANSWER).await }));
            }
            eventually_async("all ASKED_MAX questions reach the server", async || {
                (arrived.load(Ordering::Relaxed) == ASKED_MAX).then_some(())
            })
            .await;

            let mut waiting = Vec::new();
            for _ in 0..ASKED_WAITING_MAX {
                let client = shared.clone();
                waiting.push(tasks.spawn(async move { client.list_agents(ANSWER).await }));
            }
            eventually_async("all ASKED_WAITING_MAX waiters queue up", async || {
                (shared.budget.waiting.available() == 0).then_some(())
            })
            .await;

            let overflow = shared
                .list_agents(ANSWER)
                .await
                .expect_err("a question past ASKED_WAITING_MAX is refused");
            assert!(matches!(overflow, Unasked::Unsent(Unsent::QueueFull)), "{overflow:?}");
            assert!(matches!(Unchanged::of_asked(&overflow), Unchanged::Refused(_)));
            assert!(overflow.to_string().contains(&format!("at most {ASKED_WAITING_MAX} questions")));
            assert!(!shared.gone.is(), "queue overflow leaves the channel kept");

            *stub.agents.lock().unwrap() = AgentsAnswer::Ok;
            release.notify_waiters();
            let patience = Patience::begun();
            for handle in active.into_iter().chain(waiting) {
                let answered = patience.awaited("a queued question completes", handle).await;
                answered.unwrap().unwrap();
            }
            assert_eq!(served.accepted(), 1, "the whole burst rides one connection");

            let stuck_arrived = Arc::new(AtomicUsize::new(0));
            let stuck_release = Arc::new(Notify::new());
            *stub.agents.lock().unwrap() = AgentsAnswer::Park {
                arrived: Arc::clone(&stuck_arrived),
                release: Arc::clone(&stuck_release),
            };
            let mut stuck = Vec::new();
            for _ in 0..ASKED_MAX {
                let client = shared.clone();
                stuck.push(tasks.spawn(async move { client.list_agents(ANSWER).await }));
            }
            eventually_async("stuck questions fill ASKED_MAX", async || {
                (stuck_arrived.load(Ordering::Relaxed) == ASKED_MAX).then_some(())
            })
            .await;

            let began = Began::now();
            let late = shared
                .list_agents(IMPATIENT)
                .await
                .expect_err("a queued question times out when ASKED_MAX stay stuck");
            began.lasted().at_least(IMPATIENT.waits(), "a waiting question");
            assert!(
                matches!(late, Unasked::Unsent(Unsent::TimedOut(wait)) if wait == IMPATIENT.waits()),
                "{late:?}"
            );
            assert!(matches!(Unchanged::of_asked(&late), Unchanged::Refused(_)));
            assert_eq!(late.to_string(), "luned did not answer in 0.05s");
            stuck_release.notify_waiters();
            let patience = Patience::begun();
            for handle in stuck {
                let _ = patience.awaited("stuck question released", handle).await;
            }
        });
    }

    #[test]
    fn a_question_is_answered_while_unread_streams_fill_their_windows_on_the_same_channel() {
        const FLOODERS: usize = 3;
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve(&folder);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(shared) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            let mut flooders = Vec::new();
            for _ in 0..FLOODERS {
                let request = AskRequest {
                    words: "flood".to_owned(),
                    ..AskRequest::default()
                };
                let stream = shared.ask(ANSWER, request).await.unwrap();
                flooders.push(stream);
            }
            let filled = FLOODERS * (STREAM_WINDOW_BYTES as usize);
            eventually_async("unread streams fill their stream windows", async || {
                (stub.flooded.load(Ordering::Relaxed) >= filled).then_some(())
            })
            .await;

            let listed = shared
                .list_contents(ANSWER, ListContentsRequest::default())
                .await
                .expect("a question gets its answer while unread streams fill their windows");
            assert_eq!(listed.listed.len(), stub.contents.len());
            assert_eq!(served.accepted(), 1);
            drop(flooders);
        });
    }

    #[test]
    fn a_question_is_answered_over_a_bridge_while_unread_streams_fill_their_windows() {
        const FLOODERS: usize = super::HELD_MAX;
        const ONE_WAY: Gap = Gap::of(Duration::from_millis(1));
        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve_with(&folder, crate::daemon::configure_server);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let (mut daemon, _) = connect_bridged_with_delay(&folder, ONE_WAY).await;
            let mut flooders = Vec::new();
            for _ in 0..FLOODERS {
                let request = AskRequest {
                    words: "flood".to_owned(),
                    ..AskRequest::default()
                };
                flooders.push(daemon.ask(request).await.unwrap().into_inner());
            }
            let filled = FLOODERS * (super::BRIDGED_STREAM_WINDOW_BYTES as usize);
            eventually_async("unread streams fill their stream windows", async || {
                (stub.flooded.load(Ordering::Relaxed) >= filled).then_some(())
            })
            .await;

            let listed = daemon
                .list_contents(ListContentsRequest::default())
                .await
                .expect("a question gets its answer while unread streams fill their windows")
                .into_inner();
            assert_eq!(listed.listed.len(), stub.contents.len());
            assert_eq!(served.accepted(), 1);
            drop(flooders);
        });
    }

    #[test]
    fn an_expired_deadline_refuses_an_ask_without_sending_it() {
        let tasks = tasks::shared();
        tasks.block_on(async {
            let channel = Channel::from_static("http://[::1]:1").connect_lazy();
            let shared = Shared::new(channel, Gone::default());
            let sent = AtomicBool::new(false);
            let late = shared
                .ask_until(Instant::now(), ANSWER, |mut daemon| {
                    sent.store(true, Ordering::Relaxed);
                    async move { daemon.list_agents(()).await }
                })
                .await
                .expect_err("an expired deadline refuses before sending");
            assert!(
                !sent.load(Ordering::Relaxed),
                "an expired ask never sends its RPC"
            );
            assert!(
                matches!(late, Unasked::Unsent(Unsent::TimedOut(wait)) if wait == ANSWER.waits()),
                "{late:?}"
            );
            assert!(matches!(Unchanged::of_asked(&late), Unchanged::Refused(_)));
        });
    }

    #[test]
    fn build_verification_bounds_a_peer_that_accepts_but_never_becomes_ready() {
        const IMPATIENT: Answer = Answer::of(Duration::from_millis(50));
        const ZERO_STREAMS_SETTINGS: [u8; 15] = [0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0];
        let (_dir, folder) = temp_folder();
        let socket = folder.socket();
        let std_listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let tasks = tasks::shared();
        let peer = tasks.spawn(async move {
            let listener = UnixListener::from_std(std_listener).unwrap();
            let (mut accepted, _) = listener.accept().await.unwrap();
            accepted.write_all(&ZERO_STREAMS_SETTINGS).await.unwrap();
            let mut buf = [0_u8; 64];
            while matches!(accepted.read(&mut buf).await, Ok(read) if read > 0) {}
        });
        tasks.block_on(async {
            let began = Began::now();
            let result = connect_matched(socket, IMPATIENT).await;
            let Err(Unreached::Asked(late)) = result else {
                panic!("a peer with zero concurrent streams did not time out in poll_ready");
            };
            began
                .lasted()
                .at_least(IMPATIENT.waits(), "build verification wait");
            assert_eq!(late.code(), Code::DeadlineExceeded, "{late:?}");
            assert_eq!(late.message(), "luned did not answer in 0.05s");
            Patience::begun()
                .awaited("timed-out build verification closes its socket", peer)
                .await
                .unwrap();
        });
    }

    #[test]
    fn kept_channels_evict_the_first_socket_at_kept_max_and_connects_stop_at_connecting_max() {
        let tasks = tasks::shared();
        let _entered = tasks.enter();
        let dir = tempfile::tempdir().unwrap();
        let mut listeners = Vec::new();
        let mut paths = Vec::new();
        let mut created = Vec::new();
        for index in 0..=KEPT_MAX {
            let path = dir.path().join(format!("s{index:02}.sock"));
            listeners.push(std::os::unix::net::UnixListener::bind(&path).unwrap());
            let id = SocketId::at(&path).unwrap();
            let channel = Channel::from_static("http://[::1]:1").connect_lazy();
            let shared = Shared::new(channel, Gone::default());
            let stored = keep(
                &path,
                Kept {
                    shared,
                    socket_id: id,
                },
            )
            .unwrap();
            created.push(stored);
            paths.push(path);
        }
        assert!(
            kept_at(&paths[0]).is_none(),
            "the first entry is evicted past KEPT_MAX"
        );
        assert!(
            kept_at(&paths[KEPT_MAX]).is_some(),
            "the newest entry stays kept"
        );
        assert!(lock_kept().len() <= KEPT_MAX);
        for shared in &created {
            shared.gone.mark();
        }
        assert!(kept_at(&paths[KEPT_MAX]).is_none());
        drop(listeners);

        let (_folder_dir, folder) = temp_folder();
        let mut held = Vec::with_capacity(CONNECTING_MAX);
        for _ in 0..CONNECTING_MAX {
            held.push(CONNECTING.try_acquire().unwrap());
        }
        let refused = tasks.block_on(reach(&folder));
        assert!(
            matches!(refused, Err(Unreached::Busy)),
            "a connect past CONNECTING_MAX is refused as Unreached::Busy"
        );
        assert!(
            Unreached::Busy
                .to_string()
                .contains(&format!("at most {CONNECTING_MAX}"))
        );
        drop(held);
    }

    #[test]
    fn a_symlink_alias_to_the_same_folder_reuses_one_kept_channel_and_peer_pid_rejects_invalid_ids()
    {
        let (dir, folder) = temp_folder();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(folder.path(), &alias).unwrap();
        let via_parent = dir.path().join("parent");
        std::os::unix::fs::symlink(dir.path(), &via_parent).unwrap();
        let aliased = folder::open(&via_parent.join("lune")).unwrap().unwrap();
        assert_eq!(
            folder.path(),
            aliased.path(),
            "Folder canonicalizes parent path aliases"
        );
        assert!(
            folder::open(&alias).is_err(),
            "a leaf symlink is still refused as NotYours"
        );

        let stub = Stub::own();
        let served = stub.serve(&folder);
        let tasks = tasks::shared();
        tasks.block_on(async {
            let Reached::Matched(first) = reach(&folder).await.unwrap() else {
                panic!("the own build did not match");
            };
            let Reached::Matched(second) = reach(&aliased).await.unwrap() else {
                panic!("the aliased folder did not match");
            };
            first.list_agents(ANSWER).await.unwrap();
            second.list_agents(ANSWER).await.unwrap();
            assert_eq!(
                served.accepted(),
                1,
                "aliased folder paths share one kept channel"
            );
            assert_eq!(stub.infos.load(Ordering::Relaxed), 1);
        });

        assert_eq!(PeerPid::new(0), None);
        assert_eq!(PeerPid::new(1), None);
        assert_eq!(PeerPid::new(u32::MAX), None);
        assert_eq!(PeerPid::from_raw(0), None);
        assert_eq!(PeerPid::from_raw(1), None);
        assert_eq!(PeerPid::from_raw(-1), None);
        let valid = PeerPid::new(4242).unwrap();
        assert_eq!(valid.get(), 4242);

        let release::Of::Incompatible(newer) = release::of("99.0.0", None, None, None) else {
            panic!("a build of no level is incompatible");
        };
        let without_pid = Incompatible::of(newer, None).to_string();
        assert!(
            !without_pid.contains("pid"),
            "an absent peer pid is omitted: {without_pid}"
        );
    }

    #[test]
    fn a_call_an_older_peer_lacks_says_what_it_cannot_do_and_whom_to_update() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let answering = |message: &'static str| {
            let lacks = service_fn(move |_: Request<Body>| async move {
                Ok::<_, BoxError>(Status::unimplemented(message).into_http::<Body>())
            });
            DaemonClient::new(Older::new(
                Within::new(lacks, ANSWER.waits(), timed_out),
                HERE,
            ))
        };
        let lacked = runtime.block_on(answering("").list_agents(())).unwrap_err();
        assert_eq!(
            (lacked.code(), lacked.message()),
            (
                Code::Unimplemented,
                "luned on this machine is older and can't do ListAgents yet: update it"
            )
        );
        let refused = runtime
            .block_on(answering("not here").list_agents(()))
            .unwrap_err();
        assert_eq!(
            (refused.code(), refused.message()),
            (Code::Unimplemented, "not here"),
            "an answer that says why is left as it is"
        );
    }

    #[test]
    fn a_call_past_its_answer_says_luned_did_not_answer_in_time() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let silent = service_fn(|_: Request<Body>| pending::<Result<Response<Body>, BoxError>>());
        let mut daemon = DaemonClient::new(Within::new(silent, Duration::from_secs(1), timed_out));
        let late = runtime.block_on(daemon.info(())).unwrap_err();
        let said = (late.code(), late.message());
        assert_eq!(said, (Code::DeadlineExceeded, "luned did not answer in 1s"));
    }

    #[test]
    fn a_command_that_stalls_ends_its_call_on_the_keepalive_past_its_round_trip_and_runs_once() {
        const STALLS: RoundTrip = RoundTrip::of(Duration::from_secs(1));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut stalls = Command::new("sh");
        stalls.args(["-c", "echo luned; exec sleep 60"]);
        runtime.block_on(async {
            let mut stalled = through(stalls, STALLS).await.unwrap();
            let began = Began::now();
            let ended = stalled.info(()).await.expect_err("a stalled command answered");
            began.lasted().at_least(STALLS.pong, "a stalled call");
            assert_eq!(ended.code(), Code::Unavailable, "{ended:?}");
            let keepalive = sources(&ended).any(|error| error.to_string() == "keep-alive timed out");
            assert!(keepalive, "{ended:?}");
            let again = stalled.info(()).await.expect_err("it ran a command again");
            let went = sources(&again).filter_map(|error| error.downcast_ref::<Unbridged>()).any(|why| {
                matches!(why, Unbridged::Io(error) if error.kind() == ErrorKind::NotConnected)
            });
            assert!(went, "{again:?}");
        });
    }

    fn sources<'a>(
        error: &'a (dyn Error + 'static),
    ) -> impl Iterator<Item = &'a (dyn Error + 'static)> {
        std::iter::successors(Some(error), |&error| error.source())
    }

    #[test]
    fn a_channel_going_during_cache_lookup_or_insert_never_panics_or_poisons_kept() {
        const ROUNDS: usize = 512;
        let tasks = tasks::shared();
        let _entered = tasks.enter();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("racy.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let id = SocketId::at(&path).unwrap();
        let (to_marker, from_main) = std::sync::mpsc::channel::<(Gone, usize)>();
        let barrier = Arc::new(Barrier::new(2));
        let marker_barrier = Arc::clone(&barrier);
        let marker = std::thread::spawn(move || {
            while let Ok((gone, spins)) = from_main.recv() {
                marker_barrier.wait();
                for _ in 0..spins {
                    std::hint::spin_loop();
                }
                gone.mark();
                marker_barrier.wait();
            }
        });
        for round in 0..ROUNDS {
            let channel = Channel::from_static("http://[::1]:1").connect_lazy();
            let gone = Gone::default();
            let shared = Shared::new(channel, gone.clone());
            let spins = (round % 128) * 16;
            match round % 3 {
                0 => {
                    let _ = keep(
                        &path,
                        Kept {
                            shared,
                            socket_id: id,
                        },
                    );
                    to_marker.send((gone, spins)).unwrap();
                    barrier.wait();
                    let _ = kept_at(&path);
                    barrier.wait();
                }
                1 => {
                    to_marker.send((gone, spins)).unwrap();
                    barrier.wait();
                    let _ = keep(
                        &path,
                        Kept {
                            shared,
                            socket_id: id,
                        },
                    );
                    barrier.wait();
                }
                _ => {
                    let _ = keep(
                        &path,
                        Kept {
                            shared,
                            socket_id: id,
                        },
                    );
                    let second = Channel::from_static("http://[::1]:1").connect_lazy();
                    let fresh_gone = Gone::default();
                    let fresh = Shared::new(second, fresh_gone.clone());
                    to_marker.send((gone, spins)).unwrap();
                    barrier.wait();
                    let _ = keep(
                        &path,
                        Kept {
                            shared: fresh,
                            socket_id: id,
                        },
                    );
                    barrier.wait();
                    fresh_gone.mark();
                }
            }
        }
        drop(to_marker);
        marker.join().unwrap();
        assert!(
            kept_at(&path).is_none(),
            "every marked channel is evicted without poisoning KEPT"
        );
    }

    #[test]
    fn cancelling_reach_aborts_its_connect_task_and_bounds_live_connects() {
        const ZERO_STREAMS_SETTINGS: [u8; 15] = [0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0];
        let (_dir, folder) = temp_folder();
        let socket = folder.socket();
        let std_listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (accepted_tx, mut accepted_rx) = mpsc::unbounded_channel::<()>();
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let tasks = tasks::shared();
        let peer_live = Arc::clone(&live);
        let peer_peak = Arc::clone(&peak);
        let peer = tasks.spawn(async move {
            let listener = UnixListener::from_std(std_listener).unwrap();
            let mut readers = Vec::new();
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    incoming = listener.accept() => {
                        let Ok((mut stream, _)) = incoming else {
                            break;
                        };
                        let now = peer_live.fetch_add(1, Ordering::Relaxed) + 1;
                        peer_peak.fetch_max(now, Ordering::Relaxed);
                        let reader_live = Arc::clone(&peer_live);
                        let accepted = accepted_tx.clone();
                        readers.push(tokio::spawn(async move {
                            let _ = stream.write_all(&ZERO_STREAMS_SETTINGS).await;
                            let _ = accepted.send(());
                            let mut buf = [0_u8; 64];
                            while matches!(stream.read(&mut buf).await, Ok(read) if read > 0) {}
                            reader_live.fetch_sub(1, Ordering::Relaxed);
                        }));
                    },
                }
            }
            for reader in readers {
                reader.abort();
            }
        });
        tasks.block_on(async {
            let mut held = Vec::with_capacity(CONNECTING_MAX - 1);
            for _ in 0..(CONNECTING_MAX - 1) {
                held.push(CONNECTING.try_acquire().unwrap());
            }
            let patience = Patience::begun();
            for _ in 0..=CONNECTING_MAX {
                eventually_async("a cancelled reach frees its CONNECTING slot", async || {
                    tokio::select! {
                        result = reach(&folder) => match result {
                            Err(Unreached::Busy) => None,
                            Err(error) => panic!("a stalled peer failed: {error:?}"),
                            Ok(_) => panic!("a stalled peer answered"),
                        },
                        ready = accepted_rx.recv() => {
                            assert!(ready.is_some());
                            Some(())
                        },
                    }
                })
                .await;
            }
            assert!(
                peak.load(Ordering::Relaxed) <= CONNECTING_MAX,
                "cancelled reaches opened {} simultaneous sockets past CONNECTING_MAX ({CONNECTING_MAX})",
                peak.load(Ordering::Relaxed)
            );
            eventually_async("cancelled reaches close their sockets", async || {
                (live.load(Ordering::Relaxed) == 0).then_some(())
            })
            .await;
            let last = eventually_async("the last CONNECTING slot returns", async || {
                CONNECTING.try_acquire()
            })
            .await;
            drop(last);
            drop(held);
            let _ = stop_tx.send(());
            patience.awaited("stalled peer task ends", peer).await.unwrap();
        });
    }

    #[test]
    fn a_bound_in_part_of_a_second_is_said_exactly() {
        assert_eq!(
            unanswered(Duration::from_millis(1500)),
            "luned did not answer in 1.5s"
        );
        assert_eq!(
            unanswered(Duration::from_millis(250)),
            "luned did not answer in 0.25s"
        );
    }

    fn spawn_delay_pipe<R, W>(mut src: R, mut dst: W, one_way: Gap)
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<(Began, Vec<u8>)>();
        tokio::spawn(async move {
            let mut buf = vec![0_u8; 64 * 1024];
            loop {
                match src.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if tx.send((Began::now(), buf[..read].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        tokio::spawn(async move {
            while let Some((sent, chunk)) = rx.recv().await {
                lune_waits::apart_since(one_way, sent).await;
                if dst.write_all(&chunk).await.is_err() {
                    break;
                }
            }
            let _ = dst.shutdown().await;
        });
    }

    async fn connect_bridged_with_delay(
        folder: &Folder,
        one_way: Gap,
    ) -> (super::Daemon, super::DaemonFrames) {
        let mut socket = Some(folder.socket());
        let round_trip = RoundTrip::of(Duration::from_secs(30));
        let channel = super::bridged_endpoint(round_trip)
            .connect_with_connector(service_fn(move |_: tonic::transport::Uri| {
                let socket = socket.take();
                async move {
                    let socket = socket.ok_or_else(super::went)?;
                    let stream = UnixStream::connect(socket).await?;
                    let (client_end, proxy_end) = tokio::io::duplex(4 * 1024 * 1024);
                    let (stream_read, stream_write) = stream.into_split();
                    let (proxy_read, proxy_write) = tokio::io::split(proxy_end);
                    spawn_delay_pipe(proxy_read, stream_write, one_way);
                    spawn_delay_pipe(stream_read, proxy_write, one_way);
                    std::io::Result::Ok(hyper_util::rt::TokioIo::new(client_end))
                }
            }))
            .await
            .unwrap();
        (
            super::daemon(channel.clone(), None, round_trip.answer, super::THERE),
            super::daemon_frames(channel, None, round_trip.answer, super::THERE),
        )
    }

    async fn measure_tunnel_download(
        forwards: &Arc<crate::forwards::Forwards>,
        destination: &Destination,
        total_bytes: usize,
        connections: usize,
    ) -> Lasted {
        use std::net::Ipv4Addr;

        use lune_protocol::forwards::{BindAddress, Port, RemoteHost};
        use tokio::net::{TcpListener, TcpStream};
        use tokio::task::JoinSet;

        assert_eq!(total_bytes % connections, 0);
        let per_conn = total_bytes / connections;
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let backend_port = backend.local_addr().unwrap().port();
        let backend_task = tokio::spawn(async move {
            let chunk = vec![0xAB_u8; 64 * 1024];
            let mut handlers = JoinSet::new();
            for _ in 0..connections {
                let (mut stream, _) = backend.accept().await.unwrap();
                let chunk = chunk.clone();
                handlers.spawn(async move {
                    let mut remaining = per_conn;
                    while remaining > 0 {
                        let send = remaining.min(chunk.len());
                        stream.write_all(&chunk[..send]).await.unwrap();
                        remaining -= send;
                    }
                    stream.shutdown().await.unwrap();
                });
            }
            while let Some(res) = handlers.join_next().await {
                res.unwrap();
            }
        });

        let opened = forwards
            .open(crate::forwards::OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(backend_port).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        let local_port = opened.entry.local_port.get();

        let began = Began::now();
        let mut clients = JoinSet::new();
        for _ in 0..connections {
            clients.spawn(async move {
                let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port))
                    .await
                    .unwrap();
                let mut buf = vec![0_u8; 64 * 1024];
                let mut total = 0usize;
                loop {
                    let read = stream.read(&mut buf).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    total += read;
                }
                assert_eq!(total, per_conn);
            });
        }
        while let Some(res) = clients.join_next().await {
            res.unwrap();
        }
        let lasted = began.lasted();
        backend_task.await.unwrap();
        assert_eq!(
            forwards.close(&crate::forwards::CloseTarget::Id(opened.entry.id)),
            1
        );
        lasted
    }

    async fn measure_tunnel_upload(
        forwards: &Arc<crate::forwards::Forwards>,
        destination: &Destination,
        total_bytes: usize,
        connections: usize,
    ) -> Lasted {
        use std::net::Ipv4Addr;

        use lune_protocol::forwards::{BindAddress, Port, RemoteHost};
        use tokio::net::{TcpListener, TcpStream};
        use tokio::task::JoinSet;

        assert_eq!(total_bytes % connections, 0);
        let per_conn = total_bytes / connections;
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let backend_port = backend.local_addr().unwrap().port();
        let backend_task = tokio::spawn(async move {
            let mut handlers = JoinSet::new();
            for _ in 0..connections {
                let (mut stream, _) = backend.accept().await.unwrap();
                handlers.spawn(async move {
                    let mut buf = vec![0_u8; 64 * 1024];
                    let mut total = 0usize;
                    loop {
                        let read = stream.read(&mut buf).await.unwrap();
                        if read == 0 {
                            break;
                        }
                        total += read;
                    }
                    assert_eq!(total, per_conn);
                    stream.write_all(b"!").await.unwrap();
                    stream.shutdown().await.unwrap();
                });
            }
            while let Some(res) = handlers.join_next().await {
                res.unwrap();
            }
        });

        let opened = forwards
            .open(crate::forwards::OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(backend_port).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        let local_port = opened.entry.local_port.get();

        let began = Began::now();
        let chunk = vec![0xCD_u8; 64 * 1024];
        let mut clients = JoinSet::new();
        for _ in 0..connections {
            let chunk = chunk.clone();
            clients.spawn(async move {
                let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port))
                    .await
                    .unwrap();
                let mut remaining = per_conn;
                while remaining > 0 {
                    let send = remaining.min(chunk.len());
                    stream.write_all(&chunk[..send]).await.unwrap();
                    remaining -= send;
                }
                stream.shutdown().await.unwrap();
                let mut ack = [0_u8; 1];
                stream.read_exact(&mut ack).await.unwrap();
                assert_eq!(&ack, b"!");
            });
        }
        while let Some(res) = clients.join_next().await {
            res.unwrap();
        }
        let lasted = began.lasted();
        backend_task.await.unwrap();
        assert_eq!(
            forwards.close(&crate::forwards::CloseTarget::Id(opened.entry.id)),
            1
        );
        lasted
    }

    #[test]
    fn bridged_tunnel_scales_past_fixed_window_ceiling_over_50ms_rtt() {
        const TOTAL_BYTES: usize = 16 * 1024 * 1024;
        const ONE_WAY_TIME: Duration = Duration::from_millis(25);
        const ONE_WAY: Gap = Gap::of(ONE_WAY_TIME);
        const LOCAL_WINDOWS: u32 = TOTAL_BYTES as u32 / super::STREAM_WINDOW_BYTES;
        const LOCAL_WINDOW_TIME: Duration = ONE_WAY_TIME.saturating_mul(2 * LOCAL_WINDOWS);

        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve_with(&folder, crate::daemon::configure_server);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let (daemon_client, packed_frames_client) =
                connect_bridged_with_delay(&folder, ONE_WAY).await;
            let bridges = Arc::new(crate::remote::Bridges::default());
            let destination: Destination = "bench".parse().unwrap();
            let test_bridge =
                crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
            test_bridge.connected(daemon_client, packed_frames_client);

            let (core_tx, _core_rx) = std::sync::mpsc::sync_channel(64);
            let active = Arc::new(AtomicBool::new(false));
            let forwards = Arc::new(crate::forwards::Forwards::new(bridges, core_tx, active));

            let dl_1 = measure_tunnel_download(&forwards, &destination, TOTAL_BYTES, 1).await;
            let ul_1 = measure_tunnel_upload(&forwards, &destination, TOTAL_BYTES, 1).await;
            let dl_16 = measure_tunnel_download(&forwards, &destination, TOTAL_BYTES, 16).await;
            let ul_16 = measure_tunnel_upload(&forwards, &destination, TOTAL_BYTES, 16).await;

            eprintln!(
                "50ms RTT 16 MiB tunnel transfer durations: dl_1={dl_1:?}, ul_1={ul_1:?}, dl_16={dl_16:?}, ul_16={ul_16:?}"
            );

            assert!(
                dl_1.is_under(LOCAL_WINDOW_TIME),
                "1-conn download took {dl_1:?}, exceeding {LOCAL_WINDOW_TIME:?}"
            );
            assert!(
                ul_1.is_under(LOCAL_WINDOW_TIME),
                "1-conn upload took {ul_1:?}, exceeding {LOCAL_WINDOW_TIME:?}"
            );
            assert!(
                dl_16.is_under(LOCAL_WINDOW_TIME),
                "16-conn download took {dl_16:?}, exceeding {LOCAL_WINDOW_TIME:?}"
            );
            assert!(
                ul_16.is_under(LOCAL_WINDOW_TIME),
                "16-conn upload took {ul_16:?}, exceeding {LOCAL_WINDOW_TIME:?}"
            );

            drop(test_bridge);
            served.stop().await;
        });
    }

    #[test]
    fn unary_rpcs_succeed_on_bridged_channel_during_bulk_tunnel_transfer() {
        const TOTAL_BYTES: usize = 16 * 1024 * 1024;
        const ONE_WAY: Gap = Gap::of(Duration::from_millis(25));

        let (_dir, folder) = temp_folder();
        let stub = Stub::own();
        let served = stub.serve_with(&folder, crate::daemon::configure_server);

        let tasks = tasks::shared();
        tasks.block_on(async {
            let (daemon_client, packed_frames_client) =
                connect_bridged_with_delay(&folder, ONE_WAY).await;
            let mut rpc_client = daemon_client.clone();
            let bridges = Arc::new(crate::remote::Bridges::default());
            let destination: Destination = "concurrent".parse().unwrap();
            let test_bridge =
                crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
            test_bridge.connected(daemon_client, packed_frames_client);

            let (core_tx, _core_rx) = std::sync::mpsc::sync_channel(64);
            let active = Arc::new(AtomicBool::new(false));
            let forwards = Arc::new(crate::forwards::Forwards::new(bridges, core_tx, active));

            let transfer = tokio::spawn({
                let forwards = Arc::clone(&forwards);
                let destination = destination.clone();
                async move {
                    measure_tunnel_download(&forwards, &destination, TOTAL_BYTES, 4).await
                }
            });

            let mut rounds = 0_usize;
            while !transfer.is_finished() {
                let info = rpc_client
                    .info(())
                    .await
                    .expect("info RPC succeeds during bulk tunnel transfer")
                    .into_inner();
                assert_eq!(info.pid, stub.pid);

                let listed = rpc_client
                    .list_contents(ListContentsRequest::default())
                    .await
                    .expect("list_contents RPC succeeds during bulk tunnel transfer")
                    .into_inner();
                assert_eq!(listed.listed.len(), stub.contents.len());
                rounds += 1;
            }
            assert!(rounds > 0, "no question was asked during the transfer");

            let _lasted = transfer.await.unwrap();
            assert_eq!(served.accepted(), 1);

            drop(test_bridge);
            served.stop().await;
        });
    }
}

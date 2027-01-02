use std::future::Future;
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::net::Ipv6Addr;
use std::num::NonZeroU32;
use std::panic;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use hyper_util::rt::TokioIo;
use lune_domain::flows::{
    AskedTerms, HoldReason, MoveTo, StartLandHold, move_request, set_hold_request,
    set_start_after_request, start_entry,
};
use lune_domain::projects::WorktreeId;
use lune_domain::rows::FlowRow;
use lune_protocol::clock::ClockSkew;
use lune_protocol::copy::ServiceState;
use lune_protocol::turn::{SessionId, Turn};
use lune_protocol::watch::{HostVersion, WatchedAfter};
use tokio::net::UnixStream;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Code, Response, Status, Streaming};
use tower::service_fn;

use crate::api::change_projects_request::{Change, CloseView, CloseWorktree};
use crate::api::daemon_client::DaemonClient;
use crate::api::daemon_frames_client::DaemonFramesClient;
use crate::api::{self, On};
use crate::model::{Flow, FlowControl, Harness, LandHold, Telling, TerminalKey, flow_of};
use crate::terminal::{SizeHold, TerminalSize, TerminalView};
use crate::unanswered::{Explained, Refusals, Unanswered};
use crate::verbs::{
    Answer, Heard, Landed, Listed, Marked, OvernightQueue, Screen, Step, TalkBrief, Waiting,
};
use crate::waits::{self, NonZeroDuration, positive};

type Daemon = DaemonClient<Channel>;
type DaemonFrames = DaemonFramesClient<Channel>;

const CONNECT: Duration = Duration::from_secs(5);

const QUIET: Duration = Duration::from_secs(10);

const PONG: Duration = Duration::from_secs(10);

const WORKERS: usize = 2;

const STEPS_HELD: usize = 16;

pub const TACKLE: &str = "Tackle these";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum MoveFlowTarget {
    First,
    Last,
    Before { worktree: u64 },
    After { worktree: u64 },
}

#[uniffi::export(foreign)]
pub trait Observer: Send + Sync {
    fn changed(&self, telling: Arc<Telling>);
    fn lost(&self, why: Explained);
}

static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);

fn shared_handle(
    slot: &Mutex<Option<Runtime>>,
    build: impl FnOnce() -> Result<Runtime, Unanswered>,
) -> Result<Handle, Unanswered> {
    let mut guard = held(slot);
    if let Some(runtime) = guard.as_ref() {
        return Ok(runtime.handle().clone());
    }
    let runtime = build()?;
    let handle = runtime.handle().clone();
    *guard = Some(runtime);
    Ok(handle)
}

pub type Backoff = fn(failed: NonZeroU32, chance: u64) -> NonZeroDuration;

#[derive(Clone)]
struct Wake(Arc<watch::Sender<()>>);

impl Wake {
    fn new() -> Wake {
        let (tell, _) = watch::channel(());
        Wake(Arc::new(tell))
    }

    fn signal(&self) {
        self.0.send_replace(());
    }

    fn subscribe(&self) -> watch::Receiver<()> {
        self.0.subscribe()
    }
}

fn reached(status: &Status) -> bool {
    matches!(
        status.code(),
        Code::InvalidArgument
            | Code::FailedPrecondition
            | Code::NotFound
            | Code::AlreadyExists
            | Code::Aborted
            | Code::OutOfRange
            | Code::PermissionDenied
            | Code::Unimplemented
            | Code::Unauthenticated
    )
}

#[derive(Clone)]
pub(crate) struct Rpc {
    daemon: Daemon,
    frames: DaemonFrames,
    patience: NonZeroDuration,
    wake: Wake,
}

impl Rpc {
    pub(crate) fn new(channel: Channel, patience: NonZeroDuration) -> Rpc {
        let daemon = DaemonClient::new(channel.clone())
            .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX);
        let frames = DaemonFramesClient::new(channel)
            .max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX);
        Rpc {
            daemon,
            frames,
            patience,
            wake: Wake::new(),
        }
    }

    fn for_watch(&self) -> (Daemon, NonZeroDuration, watch::Receiver<()>) {
        (self.daemon.clone(), self.patience, self.wake.subscribe())
    }

    fn patience(&self) -> NonZeroDuration {
        self.patience
    }

    pub(crate) async fn unary<T, F>(
        &self,
        refusals: Refusals,
        ask: impl FnOnce(Daemon) -> F,
    ) -> Result<T, Unanswered>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        self.unary_within(self.patience, refusals, ask).await
    }

    async fn unary_within<T, F>(
        &self,
        within: NonZeroDuration,
        refusals: Refusals,
        ask: impl FnOnce(Daemon) -> F,
    ) -> Result<T, Unanswered>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        match timeout(within.get(), ask(self.daemon.clone())).await {
            Ok(Ok(answer)) => {
                self.wake.signal();
                Ok(answer.into_inner())
            }
            Ok(Err(status)) => {
                if reached(&status) {
                    self.wake.signal();
                }
                Err(Unanswered::of(&status, refusals))
            }
            Err(_) => Err(Unanswered::late(within.get())),
        }
    }

    async fn call_or_unimplemented<T, F>(
        &self,
        refusals: Refusals,
        call: F,
    ) -> Result<Option<T>, Unanswered>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        match timeout(self.patience.get(), call).await {
            Ok(Ok(answer)) => {
                self.wake.signal();
                Ok(Some(answer.into_inner()))
            }
            Ok(Err(status)) if status.code() == Code::Unimplemented => {
                self.wake.signal();
                Ok(None)
            }
            Ok(Err(status)) => {
                if reached(&status) {
                    self.wake.signal();
                }
                Err(Unanswered::of(&status, refusals))
            }
            Err(_) => Err(Unanswered::late(self.patience.get())),
        }
    }

    pub(crate) async fn unary_or_unimplemented<T, F>(
        &self,
        refusals: Refusals,
        ask: impl FnOnce(Daemon) -> F,
    ) -> Result<Option<T>, Unanswered>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        self.call_or_unimplemented(refusals, ask(self.daemon.clone()))
            .await
    }

    pub(crate) async fn frames_or_unimplemented<T, F>(
        &self,
        refusals: Refusals,
        ask: impl FnOnce(DaemonFrames) -> F,
    ) -> Result<Option<T>, Unanswered>
    where
        F: Future<Output = Result<Response<T>, Status>>,
    {
        self.call_or_unimplemented(refusals, ask(self.frames.clone()))
            .await
    }

    async fn first<T, F>(
        &self,
        works: NonZeroDuration,
        refusals: Refusals,
        ask: impl FnOnce(Daemon) -> F,
    ) -> Result<Option<T>, Unanswered>
    where
        F: Future<Output = Result<Response<Streaming<T>>, Status>>,
    {
        let mut answering = self.unary(refusals, ask).await?;
        let within = self.patience.saturating_add(works);
        match timeout(within.get(), answering.message()).await {
            Ok(Ok(said)) => Ok(said),
            Ok(Err(status)) => Err(Unanswered::of(&status, refusals)),
            Err(_) => Err(Unanswered::late(within.get())),
        }
    }
}

#[derive(uniffi::Object)]
pub struct Core {
    luned: String,
    rpc: Rpc,
    handle: Handle,
    backoff: Backoff,
    watching: Mutex<Option<JoinHandle<()>>>,
    input_sessions: Mutex<crate::terminal::InputSessions>,
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingTurn {
    turn: Turn,
    words: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Rest {
    Fresh { pending: Option<PendingTurn> },
    Idle { session: String, last: Last },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Last {
    Read(u64),
    Pending(PendingTurn),
    Unrepeatable,
}

impl Rest {
    fn fresh() -> Rest {
        Rest::Fresh { pending: None }
    }

    fn after(session: Option<String>, last: Last) -> Rest {
        match (session, last) {
            (Some(session), last) => Rest::Idle { session, last },
            (None, Last::Pending(pending)) => Rest::Fresh {
                pending: Some(pending),
            },
            (None, Last::Read(_) | Last::Unrepeatable) => Rest::fresh(),
        }
    }

    fn session(&self) -> Option<&str> {
        match self {
            Rest::Fresh { .. } => None,
            Rest::Idle { session, .. } => Some(session),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Read,
    Refused,
    Unread,
    Unusable,
}

impl Ending {
    fn of(unanswered: &Unanswered) -> Ending {
        match unanswered {
            Unanswered::Refused { .. } => Ending::Refused,
            Unanswered::InDoubt { .. } => Ending::Unread,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Talked {
    At(Rest),
    Running {
        turn: Turn,
        chat_words: Option<String>,
        was: Rest,
        session: Option<String>,
        heard: bool,
    },
}

impl Talked {
    fn begin(&mut self, chat_words: Option<&str>) -> Result<(Turn, Option<String>), Unanswered> {
        let Talked::At(rest) = self else {
            let why = "a turn of this conversation still runs: read it to its end first";
            return Err(Unanswered::refused(why));
        };
        let was = rest.clone();
        let (resumed, before, pending) = match &was {
            Rest::Fresh { pending } => (None, None, pending.as_ref()),
            Rest::Idle { session, last } => {
                let (before, pending) = match last {
                    Last::Read(read) => (Some(*read), None),
                    Last::Pending(pending) => (None, Some(pending)),
                    Last::Unrepeatable => (None, None),
                };
                (Some(session.clone()), before, pending)
            }
        };
        let turn = match pending {
            Some(pending) if chat_words == Some(pending.words.as_str()) => pending.turn,
            Some(_) | None => Turn::after(before),
        };
        *self = Talked::Running {
            turn,
            chat_words: chat_words.map(str::to_owned),
            was,
            session: None,
            heard: false,
        };
        Ok((turn, resumed))
    }

    fn heard(&mut self, of: u64, named: Option<String>) {
        if let Talked::Running {
            turn,
            session,
            heard,
            ..
        } = self
            && turn.key() == of
        {
            *heard = true;
            if named.is_some() {
                *session = named;
            }
        }
    }

    fn end(&mut self, of: u64, ending: Ending) {
        let Talked::Running {
            turn,
            chat_words,
            was,
            session,
            heard,
        } = self
        else {
            return;
        };
        if turn.key() != of {
            return;
        }
        let session = session.take().or_else(|| was.session().map(str::to_owned));
        let rest = match ending {
            Ending::Refused if !*heard => was.clone(),
            Ending::Read => Rest::after(session, Last::Read(of)),
            Ending::Refused | Ending::Unusable => Rest::after(session, Last::Unrepeatable),
            Ending::Unread => {
                let last = match chat_words.take() {
                    Some(words) => Last::Pending(PendingTurn { turn: *turn, words }),
                    None => Last::Unrepeatable,
                };
                Rest::after(session, last)
            }
        };
        *self = Talked::At(rest);
    }

    fn session(&self) -> Option<&str> {
        match self {
            Talked::At(rest) => rest.session(),
            Talked::Running { was, session, .. } => session.as_deref().or_else(|| was.session()),
        }
    }
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn on(on: Option<String>) -> Option<On> {
    on.map(|destination| On { destination })
}

#[uniffi::export]
pub fn tailnet_name(named: &str) -> Result<String, Unanswered> {
    tailnet_uri(named).map(|(host, _)| host)
}

fn validate_pairing_token(token: &str) -> Result<String, Unanswered> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(Unanswered::refused("Pairing token is empty."));
    }
    Ok(trimmed.to_owned())
}

async fn pair_with_channel(
    fallback_host: String,
    token: String,
    handle: Handle,
    channel: impl FnOnce() -> Channel + Send + 'static,
) -> Result<String, Unanswered> {
    match handle
        .spawn(async move {
            let rpc = Rpc::new(channel(), positive::ANSWER_WAIT);
            let request = api::ClaimPairingRequest { token };
            let response = rpc
                .unary_within(
                    positive::ANSWER_WAIT,
                    Refusals::Others,
                    |mut daemon| async move { daemon.claim_pairing(request).await },
                )
                .await?;
            let host = response.host.trim();
            if host.is_empty() {
                Ok(fallback_host)
            } else {
                tailnet_name(host).or(Ok(fallback_host))
            }
        })
        .await
    {
        Ok(done) => done,
        Err(ended) if ended.is_panic() => panic::resume_unwind(ended.into_panic()),
        Err(_) => Err(Unanswered::InDoubt {
            why: Explained::service(ServiceState::ConnectionLost),
        }),
    }
}

#[uniffi::export]
pub async fn pair(host: String, token: String) -> Result<String, Unanswered> {
    let fallback_host = tailnet_name(&host)?;
    let token = validate_pairing_token(&token)?;
    let endpoint = tailnet(&host)?;
    let handle = Core::shared_handle()?;
    pair_with_channel(fallback_host, token, handle, move || {
        endpoint.connect_lazy()
    })
    .await
}

pub async fn pair_over_socket(
    host: &str,
    socket: PathBuf,
    token: String,
) -> Result<String, Unanswered> {
    let fallback_host = tailnet_name(host)?;
    let token = validate_pairing_token(&token)?;
    let handle = Core::shared_handle()?;
    pair_with_channel(fallback_host, token, handle, move || {
        Endpoint::from_static("http://luned").connect_with_connector_lazy(service_fn(
            move |_: Uri| {
                let socket = socket.clone();
                async move { UnixStream::connect(socket).await.map(TokioIo::new) }
            },
        ))
    })
    .await
}

fn tailnet_uri(named: &str) -> Result<(String, Uri), Unanswered> {
    let host = named.trim();
    if host.is_empty() {
        return Err(Unanswered::refused("Enter a machine name or IP address."));
    }
    if host.contains("://") {
        return Err(Unanswered::refused(
            "Enter only the machine name or IP address, without a URL scheme like http://.",
        ));
    }
    if host.contains(char::is_whitespace) {
        return Err(Unanswered::refused("Machine names cannot contain spaces."));
    }
    if host.contains('@') {
        return Err(Unanswered::refused(
            "Enter only the machine name or IP address, without a username.",
        ));
    }
    if host.contains(['/', '?', '#']) {
        return Err(Unanswered::refused(
            "Enter only the machine name or IP address, without a path or query.",
        ));
    }
    let port_hint = || {
        Unanswered::refused(format!(
            "Enter only the machine name or IP address without a port — Lune adds port {} automatically.",
            lune_protocol::TAILNET_PORT
        ))
    };
    let bracket_hint = || {
        Unanswered::refused(
            "Use brackets only around a valid IPv6 address, such as [fd7a:115c:a1e0::1].",
        )
    };
    let address = |text: &str| text.parse::<Ipv6Addr>().is_ok();
    let authority = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((inner, "")) if address(inner) => host.to_owned(),
            Some((inner, suffix)) if address(inner) && suffix.starts_with(':') => {
                return Err(port_hint());
            }
            _ => return Err(bracket_hint()),
        },
        None if host.contains(['[', ']']) => return Err(bracket_hint()),
        None if !host.contains(':') => host.to_owned(),
        None if address(host) => format!("[{host}]"),
        None => {
            if let Some((name, port)) = host.split_once(':')
                && !name.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(port_hint());
            }
            return Err(Unanswered::refused(
                "Enter a valid machine name or IPv6 address.",
            ));
        }
    };
    let uri = format!("http://{authority}:{}", lune_protocol::TAILNET_PORT);
    let uri = uri.parse::<Uri>().map_err(|error| {
        Unanswered::refused(format!(
            "Enter a valid machine name or IP address without invalid characters ({error})."
        ))
    })?;
    Ok((host.to_owned(), uri))
}

fn tailnet(named: &str) -> Result<Endpoint, Unanswered> {
    let (_, uri) = tailnet_uri(named)?;
    Ok(Endpoint::from(uri)
        .connect_timeout(CONNECT)
        .http2_keep_alive_interval(QUIET)
        .keep_alive_timeout(PONG)
        .keep_alive_while_idle(false))
}

async fn watch_at<T>(
    deadline: Instant,
    within: NonZeroDuration,
    asked: impl Future<Output = Result<Response<T>, Status>>,
) -> Result<T, Explained> {
    match timeout_at(deadline, asked).await {
        Ok(Ok(answer)) => Ok(answer.into_inner()),
        Ok(Err(status)) => Err(Explained::of(&status)),
        Err(_) => Err(Explained::watch_timeout(within.get())),
    }
}

impl Core {
    fn of(
        luned: String,
        handle: Handle,
        patience: NonZeroDuration,
        backoff: Backoff,
        channel: impl FnOnce() -> Channel,
    ) -> Arc<Core> {
        let channel = {
            let _entered = handle.enter();
            channel()
        };
        assert!(!luned.is_empty(), "a luned has a name");
        Arc::new(Core {
            luned,
            rpc: Rpc::new(channel, patience),
            handle,
            backoff,
            watching: Mutex::new(None),
            input_sessions: Mutex::new(crate::terminal::InputSessions::default()),
        })
    }

    fn runtime() -> Result<Runtime, Unanswered> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(WORKERS)
            .thread_name("lune-phone")
            .enable_all()
            .build()
            .map_err(|error| Unanswered::refused(format!("no runtime: {error}")))
    }

    fn shared_handle() -> Result<Handle, Unanswered> {
        shared_handle(&RUNTIME, Core::runtime)
    }

    pub fn over_socket(
        luned: &str,
        socket: PathBuf,
        patience: NonZeroDuration,
        backoff: Backoff,
    ) -> Result<Arc<Core>, Unanswered> {
        let connect = move || {
            Endpoint::from_static("http://luned").connect_with_connector_lazy(service_fn(
                move |_: Uri| {
                    let socket = socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                },
            ))
        };
        let luned = luned.to_owned();
        Ok(Core::of(
            luned,
            Core::shared_handle()?,
            patience,
            backoff,
            connect,
        ))
    }

    async fn on_runtime<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, Unanswered>> + Send + 'static,
    ) -> Result<T, Unanswered> {
        match self.handle.spawn(work).await {
            Ok(done) => done,
            Err(ended) if ended.is_panic() => panic::resume_unwind(ended.into_panic()),
            Err(_) => Err(Unanswered::InDoubt {
                why: Explained::service(ServiceState::ConnectionLost),
            }),
        }
    }

    async fn get_talk_brief(
        &self,
        on: Option<String>,
        retry_failed: bool,
    ) -> Result<TalkBrief, Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::TalkBriefRequest {
            on: self::on(on),
            retry_failed,
        };
        self.on_runtime(async move {
            let said = rpc
                .unary_or_unimplemented(Refusals::Others, |mut daemon| async move {
                    daemon.talk_brief(request).await
                })
                .await?;
            Ok(said.map_or_else(TalkBrief::default, TalkBrief::of))
        })
        .await
    }

    async fn changed(&self, on: Option<On>, change: Change) -> Result<(), Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::ChangeProjectsRequest {
            on,
            change: Some(change),
        };
        let within = rpc.patience().max(positive::CHANGING_WAIT);
        self.on_runtime(async move {
            rpc.unary_within(within, Refusals::Changes, |mut daemon| async move {
                daemon.change_projects(request).await
            })
            .await
            .map(drop)
        })
        .await
    }
}

#[uniffi::export]
impl Core {
    #[uniffi::constructor]
    pub fn new(host: &str) -> Result<Arc<Core>, Unanswered> {
        let endpoint = tailnet(host)?;
        Ok(Core::of(
            tailnet_name(host)?,
            Core::shared_handle()?,
            positive::ANSWER_WAIT,
            waits::again,
            move || endpoint.connect_lazy(),
        ))
    }

    pub fn watch(&self, observer: Arc<dyn Observer>) {
        let mut watching = held(&self.watching);
        if let Some(watched) = watching.take() {
            watched.abort();
        }
        let (daemon, patience, woken) = self.rpc.for_watch();
        let luned = self.luned.clone();
        let watched = watched(luned, daemon, patience, observer, woken, self.backoff);
        *watching = Some(self.handle.spawn(watched));
    }

    pub fn stop(&self) {
        if let Some(watched) = held(&self.watching).take() {
            watched.abort();
        }
    }

    #[must_use]
    pub fn converse(self: Arc<Self>, on: Option<String>, cwd: Option<String>) -> Arc<Conversation> {
        let talked = Arc::new(Mutex::new(Talked::At(Rest::fresh())));
        Arc::new(Conversation {
            core: self,
            on,
            kind: ConversationKind::General { cwd },
            talked,
        })
    }

    #[must_use]
    pub fn talk(self: Arc<Self>, on: Option<String>) -> Arc<Conversation> {
        let talked = Arc::new(Mutex::new(Talked::At(Rest::fresh())));
        Arc::new(Conversation {
            core: self,
            on,
            kind: ConversationKind::Talk,
            talked,
        })
    }

    pub async fn talk_brief(&self, on: Option<String>) -> Result<TalkBrief, Unanswered> {
        self.get_talk_brief(on, false).await
    }

    pub async fn retry_talk_brief(&self, on: Option<String>) -> Result<TalkBrief, Unanswered> {
        self.get_talk_brief(on, true).await
    }

    pub async fn register_push_device(
        &self,
        token: String,
        environment: crate::model::PushEnvironment,
        bundle_id: String,
    ) -> Result<(), Unanswered> {
        let rpc = self.rpc.clone();
        let environment = match environment {
            crate::model::PushEnvironment::Sandbox => api::PushEnvironment::Sandbox,
            crate::model::PushEnvironment::Production => api::PushEnvironment::Production,
        };
        let request = api::RegisterPushDeviceRequest {
            token,
            environment: environment as i32,
            bundle_id,
        };
        self.on_runtime(async move {
            let _ = rpc
                .unary_or_unimplemented(Refusals::Others, |mut daemon| async move {
                    daemon.register_push_device(request).await
                })
                .await?;
            Ok(())
        })
        .await
    }

    pub async fn unregister_push_device(&self, token: String) -> Result<(), Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::UnregisterPushDeviceRequest { token };
        self.on_runtime(async move {
            let _ = rpc
                .unary_or_unimplemented(Refusals::Others, |mut daemon| async move {
                    daemon.unregister_push_device(request).await
                })
                .await?;
            Ok(())
        })
        .await
    }

    pub async fn list_overnight_queue(
        &self,
        on: Option<String>,
    ) -> Result<Option<OvernightQueue>, Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::ListOvernightQueueRequest { on: self::on(on) };
        self.on_runtime(async move {
            let said = rpc
                .unary_or_unimplemented(Refusals::Others, |mut daemon| async move {
                    daemon.list_overnight_queue(request).await
                })
                .await?;
            said.map(|said| OvernightQueue::of(Some(said))).transpose()
        })
        .await
    }

    pub async fn remove_overnight_queue(
        &self,
        on: Option<String>,
        issue_urls: Vec<String>,
    ) -> Result<OvernightQueue, Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::RemoveOvernightQueueRequest {
            on: self::on(on),
            issue_urls,
        };
        self.on_runtime(async move {
            let said = rpc
                .unary(Refusals::Others, |mut daemon| async move {
                    daemon.remove_overnight_queue(request).await
                })
                .await?;
            OvernightQueue::of(said.queue)
        })
        .await
    }

    pub async fn prune_overnight_queue(
        &self,
        on: Option<String>,
    ) -> Result<OvernightQueue, Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::PruneOvernightQueueRequest { on: self::on(on) };
        self.on_runtime(async move {
            let said = rpc
                .unary(Refusals::Others, |mut daemon| async move {
                    daemon.prune_overnight_queue(request).await
                })
                .await?;
            OvernightQueue::of(said.queue)
        })
        .await
    }

    #[must_use]
    pub fn terminal(&self, on: Option<String>, terminal: &TerminalKey) -> Arc<TerminalView> {
        let on = self::on(on);
        let api::TerminalKey { id, made_at } = terminal.to_api();
        let mux_key = lune_protocol::mux::v1::TerminalKey { id, made_at };
        let replay = self
            .input_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .for_terminal(on.as_ref(), mux_key);
        TerminalView::open_with_replay(self.rpc.clone(), &self.handle, on, terminal, replay)
    }

    #[must_use]
    pub fn hold_size(
        &self,
        on: Option<String>,
        terminal: &TerminalKey,
        size: &TerminalSize,
    ) -> Arc<SizeHold> {
        let on = self::on(on);
        SizeHold::open(self.rpc.clone(), &self.handle, on, terminal, size.domain())
    }

    pub async fn waiting(
        &self,
        on: Option<String>,
        terminal: Arc<TerminalKey>,
    ) -> Result<Waiting, Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::WaitingRequest {
            on: self::on(on),
            terminal: Some(terminal.to_api()),
        };
        self.on_runtime(async move {
            let said = rpc
                .unary(Refusals::Others, |mut daemon| async move {
                    daemon.waiting(request).await
                })
                .await?;
            Waiting::of(terminal, said)
        })
        .await
    }

    pub async fn answer(
        &self,
        on: Option<String>,
        screen: Screen,
        answer: Answer,
    ) -> Result<(), Unanswered> {
        let rpc = self.rpc.clone();
        let Screen { terminal, shown } = screen;
        let request = api::AnswerRequest {
            on: self::on(on),
            terminal: Some(terminal.to_api()),
            shown: Some(shown),
            answer: Some(answer.into_api()),
        };
        self.on_runtime(async move {
            rpc.unary(Refusals::Changes, |mut daemon| async move {
                daemon.answer(request).await
            })
            .await
            .map(drop)
        })
        .await
    }

    pub async fn new_agent(
        &self,
        on: Option<String>,
        project: u64,
        branch: String,
        harness: Harness,
        words: String,
        launch_options: Option<crate::model::LaunchOptions>,
    ) -> Result<Landed, Unanswered> {
        let rpc = self.rpc.clone();
        let prompted = api::Prompted {
            harness: api::Harness::from(harness).into(),
            words,
            launch_options: launch_options.and_then(|options| options.to_api()),
        };
        let opens = Some(api::Opens {
            runs: Some(api::opens::Runs::Agent(prompted)),
        });
        let request = api::MakeWorktreeRequest {
            on: self::on(on),
            project,
            branch,
            opens,
            folder: None,
        };
        self.on_runtime(async move {
            let said = rpc
                .first(
                    positive::MAKING_WAIT,
                    Refusals::Others,
                    |mut daemon| async move { daemon.make_worktree(request).await },
                )
                .await?;
            Landed::of(said)
        })
        .await
    }

    pub async fn work(&self, on: Option<String>, project: u64) -> Result<Listed, Unanswered> {
        let rpc = self.rpc.clone();
        let request = api::ListWorkRequest {
            on: self::on(on),
            project,
        };
        self.on_runtime(async move {
            let said = rpc
                .first(
                    positive::LISTING_WAIT,
                    Refusals::Others,
                    |mut daemon| async move { daemon.list_work(request).await },
                )
                .await?;
            Listed::of(said)
        })
        .await
    }

    pub async fn close_view(
        &self,
        on: Option<String>,
        terminal: Arc<TerminalKey>,
    ) -> Result<(), Unanswered> {
        let change = Change::CloseView(CloseView {
            terminal: Some(terminal.to_api()),
            view: None,
        });
        self.changed(self::on(on), change).await
    }

    pub async fn close_worktree(
        &self,
        on: Option<String>,
        worktree: u64,
        seen: Vec<u64>,
    ) -> Result<(), Unanswered> {
        self.changed(
            self::on(on),
            Change::CloseWorktree(CloseWorktree { worktree, seen }),
        )
        .await
    }

    pub async fn start_flow(
        &self,
        on: Option<String>,
        worktree: u64,
        interactive: bool,
        prompt: Option<String>,
        land_hold: LandHold,
    ) -> Result<Flow, Unanswered> {
        let rpc = self.rpc.clone();
        let request = start_flow_request(on, worktree, interactive, prompt, land_hold)?;
        self.on_runtime(async move {
            let reply = rpc
                .unary(Refusals::Changes, |mut daemon| async move {
                    daemon.start_flow(request).await
                })
                .await?;
            let said = reply
                .flow
                .as_ref()
                .ok_or_else(|| Unanswered::unread("luned started no flow"))?;
            flow_of(worktree, said).map_err(Unanswered::unread)
        })
        .await
    }

    pub async fn set_flow_hold(
        &self,
        on: Option<String>,
        worktree: u64,
        land_hold: LandHold,
    ) -> Result<Flow, Unanswered> {
        let rpc = self.rpc.clone();
        let request = set_flow_hold_request(on, worktree, land_hold)?;
        self.on_runtime(async move {
            let reply = rpc
                .unary(Refusals::Changes, |mut daemon| async move {
                    daemon.set_flow_hold(request).await
                })
                .await?;
            let said = reply
                .flow
                .as_ref()
                .ok_or_else(|| Unanswered::unread("luned returned no flow"))?;
            flow_of(worktree, said).map_err(Unanswered::unread)
        })
        .await
    }

    pub async fn clear_start_after(
        &self,
        on: Option<String>,
        worktree: u64,
    ) -> Result<Flow, Unanswered> {
        let rpc = self.rpc.clone();
        let request = clear_start_after_request(on, worktree)?;
        self.on_runtime(async move {
            let reply = rpc
                .unary(Refusals::Changes, |mut daemon| async move {
                    daemon.set_flow_hold(request).await
                })
                .await?;
            let said = reply
                .flow
                .as_ref()
                .ok_or_else(|| Unanswered::unread("luned returned no flow"))?;
            flow_of(worktree, said).map_err(Unanswered::unread)
        })
        .await
    }

    pub async fn move_flow(
        &self,
        on: Option<String>,
        worktree: u64,
        target: MoveFlowTarget,
    ) -> Result<Flow, Unanswered> {
        let rpc = self.rpc.clone();
        let request = move_flow_request(on, worktree, target)?;
        self.on_runtime(async move {
            let reply = rpc
                .unary(Refusals::Changes, |mut daemon| async move {
                    daemon.move_flow(request).await
                })
                .await?;
            let said = reply
                .flow
                .as_ref()
                .ok_or_else(|| Unanswered::unread("luned returned no flow"))?;
            flow_of(worktree, said).map_err(Unanswered::unread)
        })
        .await
    }

    pub async fn control_flow(
        &self,
        on: Option<String>,
        worktree: u64,
        control: FlowControl,
        harness: Option<Harness>,
    ) -> Result<(), Unanswered> {
        let rpc = self.rpc.clone();
        let request = control_flow_request(on, worktree, control, harness);
        self.on_runtime(async move {
            let reply = rpc
                .unary(Refusals::Changes, |mut daemon| async move {
                    daemon.control_flow(request).await
                })
                .await?;
            switch_taken(harness, reply.flow.as_ref())
        })
        .await
    }

    pub async fn need_done(&self, on: Option<String>, id: u32) -> Result<(), Unanswered> {
        let rpc = self.rpc.clone();
        let id =
            NonZeroU32::new(id).ok_or_else(|| Unanswered::refused("a need has a positive id"))?;
        let request = api::NeedDoneRequest {
            id: id.get(),
            on: self::on(on),
        };
        self.on_runtime(async move {
            let reply = rpc
                .unary(Refusals::Changes, |mut daemon| async move {
                    daemon.need_done(request).await
                })
                .await?;
            lune_protocol::needs::confirmed(&reply, id).map_err(Unanswered::unread)
        })
        .await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Poll {
    Immediate,
    Long { after: HostVersion },
}

#[derive(Debug, PartialEq, Eq)]
struct BackedOff {
    why: Explained,
    failed: NonZeroU32,
    tell: bool,
}

impl BackedOff {
    fn failed(&self) -> NonZeroU32 {
        self.failed
    }

    fn tell(&self) -> Option<&Explained> {
        self.tell.then_some(&self.why)
    }

    fn wake(self) -> Watch {
        Watch::Woken { why: self.why }
    }

    fn retry(self) -> Watch {
        Watch::Lost {
            why: self.why,
            failed: self.failed,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Watch {
    Fresh,
    Heard {
        after: HostVersion,
        shown: Arc<Telling>,
    },
    Lost {
        why: Explained,
        failed: NonZeroU32,
    },
    Woken {
        why: Explained,
    },
}

impl Watch {
    fn poll(&self) -> Poll {
        match self {
            Watch::Heard { after, .. } => Poll::Long { after: *after },
            Watch::Fresh | Watch::Lost { .. } | Watch::Woken { .. } => Poll::Immediate,
        }
    }

    fn heard(self, after: HostVersion, telling: Telling) -> (Watch, Option<Arc<Telling>>) {
        let (shown, changed) = match self {
            Watch::Heard { shown, .. } if *shown == telling => (shown, false),
            Watch::Heard { .. } | Watch::Fresh | Watch::Lost { .. } | Watch::Woken { .. } => {
                (Arc::new(telling), true)
            }
        };
        let told = changed.then(|| Arc::clone(&shown));
        (Watch::Heard { after, shown }, told)
    }

    fn lost(self, why: Explained) -> BackedOff {
        assert!(!why.summary.is_empty(), "a watch reports why it was lost");
        let (tell, failed) = match self {
            Watch::Lost {
                why: missed,
                failed,
            } => (missed != why, failed.saturating_add(1)),
            Watch::Woken { why: missed } => (missed != why, NonZeroU32::MIN),
            Watch::Fresh | Watch::Heard { .. } => (true, NonZeroU32::MIN),
        };
        BackedOff { why, failed, tell }
    }
}

async fn poll_watch(
    daemon: &mut Daemon,
    deadline: Instant,
    patience: NonZeroDuration,
    poll: Poll,
) -> Result<WatchedAfter, Explained> {
    let after = match poll {
        Poll::Immediate => None,
        Poll::Long { after } => Some(after),
    };
    let asked = api::WatchChangesRequest {
        after: after.map(HostVersion::to_api),
        waiter: api::ClientWaiter::Window.into(),
    };
    let response = watch_at(deadline, patience, daemon.watch_changes(asked)).await?;
    match after {
        None => response.read_host().map(WatchedAfter::Host),
        Some(after) => response.read_after(after),
    }
    .map_err(Explained::unread)
}

async fn watched(
    luned: String,
    mut daemon: Daemon,
    patience: NonZeroDuration,
    observer: Arc<dyn Observer>,
    mut woken: watch::Receiver<()>,
    backoff: Backoff,
) {
    let mut watch = Watch::Fresh;
    let mut clock = ClockSkew::new();
    loop {
        let asked_at = Instant::now();
        let deadline = asked_at + patience.get();
        let poll = watch.poll();
        if matches!(poll, Poll::Immediate) {
            woken.mark_unchanged();
        }
        let why = match poll_watch(&mut daemon, deadline, patience, poll).await {
            Ok(WatchedAfter::Host(host)) => {
                let offset = clock.observe(SystemTime::now(), host.host().server_now);
                let (next, telling) = watch.heard(
                    host.version(),
                    Telling::of_rebased(&luned, host.host(), offset),
                );
                watch = next;
                if let Some(telling) = telling {
                    observer.changed(telling);
                }
                sleep_until(asked_at + waits::PACE).await;
                continue;
            }
            Ok(WatchedAfter::Unchanged) => {
                sleep_until(asked_at + waits::PACE).await;
                continue;
            }
            Err(why) => why,
        };
        if matches!(poll, Poll::Long { .. }) {
            woken.mark_unchanged();
        }
        let backed_off = watch.lost(why);
        if let Some(why) = backed_off.tell() {
            observer.lost(why.clone());
        }
        let wait = backoff(backed_off.failed(), chance());
        let woke = tokio::select! {
            biased;
            heard = woken.changed() => match heard {
                Ok(()) => true,
                Err(_) => return,
            },
            () = tokio::time::sleep(wait.get()) => false,
        };
        watch = if woke {
            backed_off.wake()
        } else {
            backed_off.retry()
        };
    }
}

fn chance() -> u64 {
    RandomState::new().build_hasher().finish()
}

#[derive(uniffi::Object)]
pub struct Chat {
    harness: Harness,
    talked: Arc<Mutex<Talked>>,
}

#[uniffi::export]
impl Chat {
    #[uniffi::constructor]
    #[must_use]
    pub fn new(harness: Harness) -> Arc<Self> {
        Arc::new(Self {
            harness,
            talked: Arc::new(Mutex::new(Talked::At(Rest::fresh()))),
        })
    }

    pub fn ask(
        &self,
        core: Arc<Core>,
        on: Option<String>,
        words: String,
    ) -> Result<Arc<Asking>, Unanswered> {
        Arc::new(Conversation {
            core,
            on,
            kind: ConversationKind::Chat(self.harness),
            talked: Arc::clone(&self.talked),
        })
        .ask(words)
    }

    #[must_use]
    pub fn resumes(&self) -> bool {
        held(&self.talked).session().is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ConversationKind {
    Chat(Harness),
    General { cwd: Option<String> },
    Talk,
}

#[derive(uniffi::Object)]
pub struct Conversation {
    core: Arc<Core>,
    on: Option<String>,
    kind: ConversationKind,
    talked: Arc<Mutex<Talked>>,
}

impl Conversation {
    fn asked(self: Arc<Self>, words: String, marked: Marked) -> Result<Arc<Asking>, Unanswered> {
        let chat_words = match self.kind {
            ConversationKind::Chat(_) => Some(words.as_str()),
            ConversationKind::General { .. } | ConversationKind::Talk => None,
        };
        let (turn, resumed) = held(&self.talked).begin(chat_words)?;
        let on = on(self.on.clone());
        let request = match &self.kind {
            ConversationKind::Chat(harness) => api::AskRequest {
                on,
                chat_words: Some(words),
                harness: Some(api::Harness::from(*harness).into()),
                resumed,
                turn: turn.key(),
                before: turn.before(),
                ..api::AskRequest::default()
            },
            ConversationKind::General { cwd } => api::AskRequest {
                on,
                words,
                resumed,
                cwd: cwd.clone(),
                turn: turn.key(),
                before: turn.before(),
                marked_issues: marked.issues.into_iter().map(|n| n.raw()).collect(),
                marked_pulls: marked.pulls.into_iter().map(|n| n.raw()).collect(),
                ..api::AskRequest::default()
            },
            ConversationKind::Talk => api::AskRequest {
                on,
                words,
                talk: true,
                turn: turn.key(),
                before: turn.before(),
                ..api::AskRequest::default()
            },
        };
        let (tell, told) = mpsc::channel(STEPS_HELD);
        let talk = Talk {
            rpc: self.core.rpc.clone(),
            tell,
        };
        let reply = match self.kind {
            ConversationKind::Chat(harness) => Some(ChatReply::Awaiting {
                harness,
                resumed: request.resumed.clone(),
            }),
            ConversationKind::General { .. } | ConversationKind::Talk => None,
        };
        self.core.handle.spawn(talk.steps(request, reply));
        let listening = tokio::sync::Mutex::new(Listening {
            told,
            accepted: false,
            over: false,
        });
        Ok(Arc::new(Asking {
            listening,
            stopped: watch::Sender::new(false),
            conversation: self,
            turn: turn.key(),
        }))
    }
}

#[uniffi::export]
impl Conversation {
    pub fn ask(self: Arc<Self>, words: String) -> Result<Arc<Asking>, Unanswered> {
        self.asked(words, Marked::none())
    }

    pub fn tackle(self: Arc<Self>, marked: Marked) -> Result<Arc<Asking>, Unanswered> {
        if !matches!(self.kind, ConversationKind::General { .. }) {
            return Err(Unanswered::refused(
                "tackle is only for a project conversation",
            ));
        }
        if marked.is_empty() {
            return Err(Unanswered::refused("nothing is marked to tackle"));
        }
        marked.validate()?;
        self.asked(TACKLE.to_owned(), marked)
    }

    #[must_use]
    pub fn resumes(&self) -> bool {
        matches!(self.kind, ConversationKind::Talk) || held(&self.talked).session().is_some()
    }
}

enum Told {
    Accepted,
    Session(String),
    Step(Step),
    Ended,
    Failed(Unanswered),
    Unusable(Unanswered),
}

enum ChatReply {
    Awaiting {
        harness: Harness,
        resumed: Option<String>,
    },
    Receiving {
        steps: usize,
        bytes: usize,
    },
}

impl ChatReply {
    const STEPS_MAX: usize = 1024;
    const BYTES_MAX: usize = 1024 * 1024;

    fn read(&mut self, said: api::AskResponse) -> Result<Heard, Unanswered> {
        let runner = said.runner;
        let heard = Heard::of(said)?;
        match (&mut *self, &heard) {
            (Self::Awaiting { harness, resumed }, Heard::Session(id)) => {
                if runner != Some(api::Harness::from(*harness).into()) {
                    return Err(Unanswered::unread("a different agent answered the chat"));
                }
                if SessionId::parse(id).is_none() {
                    return Err(Unanswered::unread("invalid chat session"));
                }
                if resumed.as_ref().is_some_and(|expected| expected != id) {
                    return Err(Unanswered::unread("the agent changed chat sessions"));
                }
            }
            (Self::Awaiting { .. }, Heard::Step(_)) => {
                return Err(Unanswered::unread(
                    "the agent did not identify the chat session",
                ));
            }
            (Self::Receiving { .. }, Heard::Session(_)) => {
                return Err(Unanswered::unread("the agent named a second chat session"));
            }
            (Self::Receiving { steps, bytes }, Heard::Step(Step::Said { text })) => {
                if text.trim().is_empty() {
                    return Err(Unanswered::unread("the agent sent an empty chat message"));
                }
                if *steps == Self::STEPS_MAX || text.len() > Self::BYTES_MAX - *bytes {
                    return Err(Unanswered::unread(
                        "the chat reply exceeded the phone's display limit",
                    ));
                }
                *steps += 1;
                *bytes += text.len();
                assert!(*steps <= Self::STEPS_MAX);
                assert!(*bytes <= Self::BYTES_MAX);
                return Ok(heard);
            }
            (Self::Receiving { .. }, Heard::Step(Step::Ran { .. } | Step::Denied { .. })) => {
                return Err(Unanswered::unread(
                    "the agent attempted a tool in a message-only chat",
                ));
            }
        }
        *self = Self::Receiving { steps: 0, bytes: 0 };
        Ok(heard)
    }
}

struct Talk {
    rpc: Rpc,
    tell: mpsc::Sender<Told>,
}

impl Talk {
    async fn steps(self, request: api::AskRequest, mut chat: Option<ChatReply>) {
        let within = self.rpc.patience().saturating_add(positive::TURN_WAIT);
        let deadline = Instant::now() + within.get();
        let asked = tokio::select! {
            () = self.tell.closed() => return,
            asked = self.rpc.unary(Refusals::Others, |mut daemon| async move {
                daemon.ask(request).await
            }) => asked,
        };
        let mut steps = match asked {
            Ok(steps) => steps,
            Err(unanswered) => return self.last(Told::Failed(unanswered)).await,
        };
        if self.tell.send(Told::Accepted).await.is_err() {
            return;
        }
        loop {
            let said = tokio::select! {
                () = self.tell.closed() => return,
                said = timeout_at(deadline, steps.message()) => said,
            };
            let heard = match said {
                Ok(Ok(Some(said))) => match &mut chat {
                    Some(chat) => chat.read(said),
                    None => Heard::of(said),
                },
                Ok(Ok(None))
                    if matches!(
                        chat,
                        Some(ChatReply::Awaiting { .. } | ChatReply::Receiving { steps: 0, .. })
                    ) =>
                {
                    Err(Unanswered::unread(
                        "the agent ended the chat without a reply",
                    ))
                }
                Ok(Ok(None)) => return self.last(Told::Ended).await,
                Ok(Err(status)) => {
                    let failed = Unanswered::of(&status, Refusals::Others);
                    return self.last(Told::Failed(failed)).await;
                }
                Err(_) => {
                    let late = Unanswered::late(within.get());
                    return self.last(Told::Failed(late)).await;
                }
            };
            let told = match heard {
                Ok(Heard::Session(session)) => Told::Session(session),
                Ok(Heard::Step(step)) => Told::Step(step),
                Err(unusable) => return self.last(Told::Unusable(unusable)).await,
            };
            if self.tell.send(told).await.is_err() {
                return;
            }
        }
    }

    async fn last(self, told: Told) {
        let told = self.tell.send(told).await;
        assert!(told.is_ok() || self.tell.is_closed());
    }
}

struct Listening {
    told: mpsc::Receiver<Told>,
    accepted: bool,
    over: bool,
}

#[derive(uniffi::Object)]
pub struct Asking {
    listening: tokio::sync::Mutex<Listening>,
    stopped: watch::Sender<bool>,
    conversation: Arc<Conversation>,
    turn: u64,
}

impl Asking {
    fn talked(&self) -> MutexGuard<'_, Talked> {
        held(&self.conversation.talked)
    }

    fn over(&self, listening: &mut Listening, ending: Ending) {
        assert!(!listening.over, "a turn ends once");
        listening.over = true;
        self.talked().end(self.turn, ending);
    }

    async fn told(&self, listening: &mut Listening, until: &str) -> Told {
        let mut stopped = self.stopped.subscribe();
        let why = tokio::select! {
            biased;
            _ = stopped.wait_for(|stopped| *stopped) => {
                listening.told.close();
                Explained::plain(format!("the phone stopped the turn before {until}"))
            }
            told = listening.told.recv() => match told {
                Some(told) => return told,
                None => Explained::service(ServiceState::ConnectionLost),
            },
        };
        Told::Failed(Unanswered::InDoubt { why })
    }
}

#[uniffi::export]
impl Asking {
    pub fn stop(&self) {
        self.stopped.send_replace(true);
    }

    pub async fn arrived(&self) -> Result<(), Unanswered> {
        let mut listening = self.listening.lock().await;
        if listening.accepted {
            return Ok(());
        }
        if listening.over {
            let why = Explained::service(ServiceState::ConnectionLost);
            return Err(Unanswered::InDoubt { why });
        }
        let failed = match self.told(&mut listening, "luned took the words").await {
            Told::Accepted => {
                listening.accepted = true;
                return Ok(());
            }
            Told::Failed(unanswered) => unanswered,
            Told::Session(_) | Told::Step(_) | Told::Ended | Told::Unusable(_) => {
                unreachable!("the core tells that luned took the words before what it heard")
            }
        };
        self.over(&mut listening, Ending::of(&failed));
        Err(failed)
    }

    pub async fn next(&self) -> Result<Option<Step>, Unanswered> {
        let mut listening = self.listening.lock().await;
        loop {
            if listening.over {
                return Ok(None);
            }
            let (ended, ending) = match self.told(&mut listening, "the turn ended").await {
                Told::Accepted => {
                    listening.accepted = true;
                    continue;
                }
                Told::Session(session) => {
                    self.talked().heard(self.turn, Some(session));
                    continue;
                }
                Told::Step(step) => {
                    self.talked().heard(self.turn, None);
                    return Ok(Some(step));
                }
                Told::Ended => (Ok(None), Ending::Read),
                Told::Failed(unanswered) => {
                    let ending = Ending::of(&unanswered);
                    (Err(unanswered), ending)
                }
                Told::Unusable(unanswered) => (Err(unanswered), Ending::Unusable),
            };
            self.over(&mut listening, ending);
            return ended;
        }
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        if !self.listening.get_mut().over {
            self.talked().end(self.turn, Ending::Unread);
        }
    }
}

fn hold_reason(typed: Option<&str>) -> Result<Option<HoldReason>, String> {
    typed
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(HoldReason::parse)
        .transpose()
}

fn asked_land_hold(land_hold: LandHold) -> Result<Option<StartLandHold>, Unanswered> {
    let hold = match land_hold {
        LandHold::Unheld => return Ok(None),
        LandHold::Manual { reason } => hold_reason(reason.as_deref()).map(StartLandHold::Manual),
        LandHold::LandAfter { target } => target.try_into().map(StartLandHold::After),
    };
    hold.map(Some).map_err(Unanswered::refused)
}

fn start_flow_request(
    on: Option<String>,
    worktree: u64,
    interactive: bool,
    prompt: Option<String>,
    land_hold: LandHold,
) -> Result<api::StartFlowRequest, Unanswered> {
    let mode = if interactive {
        api::FlowMode::Interactive
    } else {
        api::FlowMode::Unattended
    };
    let terms = AskedTerms {
        land_hold: asked_land_hold(land_hold)?,
        ..AskedTerms::default()
    };
    Ok(api::StartFlowRequest {
        on: self::on(on),
        worktree,
        flow_name: None,
        mode: mode.into(),
        harness: api::Harness::Unspecified.into(),
        entry: Some(start_entry(prompt, None, &terms)),
        review_skills: None,
        harness_selection: None,
    })
}

fn set_flow_hold_request(
    on: Option<String>,
    worktree: u64,
    land_hold: LandHold,
) -> Result<api::SetFlowHoldRequest, Unanswered> {
    let hold = asked_land_hold(land_hold)?;
    let owner = WorktreeId::of(worktree).ok_or_else(|| Unanswered::refused("worktree has id 0"))?;
    let mut request = set_hold_request(owner, hold.as_ref());
    request.on = self::on(on);
    Ok(request)
}

fn clear_start_after_request(
    on: Option<String>,
    worktree: u64,
) -> Result<api::SetFlowHoldRequest, Unanswered> {
    let owner = WorktreeId::of(worktree).ok_or_else(|| Unanswered::refused("worktree has id 0"))?;
    let mut request = set_start_after_request(owner, None);
    request.on = self::on(on);
    Ok(request)
}

fn move_flow_request(
    on: Option<String>,
    worktree: u64,
    target: MoveFlowTarget,
) -> Result<api::MoveFlowRequest, Unanswered> {
    let owner = WorktreeId::of(worktree).ok_or_else(|| Unanswered::refused("worktree has id 0"))?;
    let to = match target {
        MoveFlowTarget::First => MoveTo::First,
        MoveFlowTarget::Last => MoveTo::Last,
        MoveFlowTarget::Before { worktree: other } => MoveTo::Before(
            WorktreeId::of(other).ok_or_else(|| Unanswered::refused("target worktree has id 0"))?,
        ),
        MoveFlowTarget::After { worktree: other } => MoveTo::After(
            WorktreeId::of(other).ok_or_else(|| Unanswered::refused("target worktree has id 0"))?,
        ),
    };
    let mut request = move_request(owner, to);
    request.on = self::on(on);
    Ok(request)
}

fn control_flow_request(
    on: Option<String>,
    worktree: u64,
    control: FlowControl,
    harness: Option<Harness>,
) -> api::ControlFlowRequest {
    api::ControlFlowRequest {
        on: self::on(on),
        worktree,
        control: control.to_api().into(),
        harness: harness.map(|harness| api::Harness::from(harness).into()),
    }
}

fn switch_taken(asked: Option<Harness>, flow: Option<&api::FlowSummary>) -> Result<(), Unanswered> {
    let (Some(to), Some(flow)) = (asked, flow) else {
        return Ok(());
    };
    FlowRow::of_api(flow)
        .map_err(Unanswered::unread)?
        .took_switch(to.into())
        .map_err(Unanswered::refused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LandAfterTarget;

    #[test]
    fn chat_only_accepts_text_after_the_expected_agent_identifies_its_session() {
        use api::ask_response::Step as Wire;
        let message = |step| api::AskResponse {
            step: Some(step),
            runner: None,
        };
        let session = |runner, id: &str| api::AskResponse {
            step: Some(Wire::Session(id.to_owned())),
            runner: Some(api::Harness::from(runner).into()),
        };
        let mut reply = ChatReply::Awaiting {
            harness: Harness::Codex,
            resumed: Some("abcd".to_owned()),
        };
        let text = message(Wire::Said("hello".to_owned()));
        for invalid in [
            text.clone(),
            message(Wire::Session("abcd".to_owned())),
            session(Harness::Pi, "abcd"),
            session(Harness::Codex, "1234"),
        ] {
            assert!(reply.read(invalid).is_err());
        }
        let valid = session(Harness::Codex, "abcd");
        assert!(matches!(reply.read(valid.clone()), Ok(Heard::Session(id)) if id == "abcd"));
        assert!(reply.read(valid).is_err());
        assert!(reply.read(message(Wire::Said(" ".to_owned()))).is_err());
        assert!(
            reply
                .read(message(Wire::Ran(api::ask_response::Ran::default())))
                .is_err()
        );
        assert!(
            matches!(reply.read(text), Ok(Heard::Step(Step::Said { text })) if text == "hello")
        );

        let mut fresh = ChatReply::Awaiting {
            harness: Harness::Pi,
            resumed: None,
        };
        assert!(fresh.read(session(Harness::Pi, "../invalid")).is_err());
        assert!(fresh.read(session(Harness::Pi, "1234")).is_ok());
    }

    #[test]
    fn chat_limits_both_the_number_of_messages_and_the_bytes_of_a_reply() {
        let message = |bytes| api::AskResponse {
            step: Some(api::ask_response::Step::Said("a".repeat(bytes))),
            runner: None,
        };
        let mut reply = ChatReply::Receiving { steps: 0, bytes: 0 };
        assert!(reply.read(message(ChatReply::BYTES_MAX)).is_ok());
        assert!(reply.read(message(1)).is_err());
        let mut reply = ChatReply::Receiving { steps: 0, bytes: 0 };
        for _ in 0..ChatReply::STEPS_MAX {
            assert!(reply.read(message(1)).is_ok());
        }
        assert!(reply.read(message(1)).is_err());
    }

    #[test]
    fn a_machine_is_reached_on_lune_s_port_of_the_tailnet() {
        let uri = |host: &str| tailnet(host).map(|endpoint| endpoint.uri().to_string());
        assert_eq!(uri(" desktop ").unwrap(), "http://desktop:7473/");
        assert_eq!(uri("100.101.2.3").unwrap(), "http://100.101.2.3:7473/");
        assert_eq!(
            uri("fd7a:115c:a1e0::1").unwrap(),
            "http://[fd7a:115c:a1e0::1]:7473/"
        );
        assert_eq!(
            uri("[fd7a:115c:a1e0::1]").unwrap(),
            "http://[fd7a:115c:a1e0::1]:7473/"
        );
        for (invalid, hint) in [
            ("", "Enter a machine name"),
            ("http://desktop", "URL scheme"),
            ("https://desktop:7473", "URL scheme"),
            ("me@desktop", "username"),
            ("desktop/x", "path or query"),
            ("two words", "spaces"),
            ("desktop:50051", "without a port"),
            ("desktop:7473", "without a port"),
            ("[desktop]", "brackets"),
            ("[desktop]:7473", "brackets"),
            ("desktop[", "brackets"),
            ("[fd7a::1", "brackets"),
            ("fd7a::1]", "brackets"),
            ("[fd7a::1]:7473", "without a port"),
        ] {
            let refusal = tailnet_name(invalid).unwrap_err();
            assert!(matches!(refusal, Unanswered::Refused { .. }), "{invalid:?}");
            assert!(refusal.why().contains(hint), "{invalid:?}: {refusal}");
            assert_eq!(tailnet(invalid).unwrap_err(), refusal);
        }
        assert_eq!(
            tailnet_name(" desktop\n"),
            Ok("desktop".to_owned()),
            "the name the core reaches"
        );
    }

    #[tokio::test]
    async fn a_watch_deadline_explains_the_timeout_and_keeps_the_wait_duration() {
        let within = positive::ANSWER_WAIT;
        let pending = std::future::pending::<Result<Response<()>, Status>>();
        let Err(why) = watch_at(Instant::now(), within, pending).await else {
            panic!("a watch with no answer must reach its deadline")
        };
        assert!(why.summary.contains("timed out"));
        assert_eq!(why.detail.as_deref(), Some("luned did not answer in 10s"));
    }

    fn idle(session: &str, last: Last) -> Talked {
        Talked::At(Rest::Idle {
            session: session.to_owned(),
            last,
        })
    }

    #[test]
    fn a_turn_is_the_one_before_only_once_it_was_read_to_its_end() {
        let mut talked = Talked::At(Rest::fresh());
        let (first, resumed) = talked.begin(None).unwrap();
        assert_eq!((first.before(), resumed), (None, None));
        talked.heard(first.key(), Some("7c22".to_owned()));
        talked.end(first.key(), Ending::Read);
        assert_eq!(talked, idle("7c22", Last::Read(first.key())));
        let (read, resumed) = talked.begin(None).unwrap();
        assert_eq!(
            (read.before(), resumed.as_deref()),
            (Some(first.key()), Some("7c22"))
        );
        talked.end(read.key(), Ending::Unread);
        let (unread, _) = talked.begin(None).unwrap();
        assert_eq!(
            unread.before(),
            None,
            "the turn left unread is none before, nor the one before it"
        );
    }

    #[test]
    fn a_conversation_takes_one_turn_at_a_time_and_an_old_turn_ends_none_after_it() {
        let mut talked = Talked::At(Rest::fresh());
        let (first, _) = talked.begin(None).unwrap();
        assert!(matches!(
            talked.begin(None),
            Err(Unanswered::Refused { .. })
        ));
        talked.heard(first.key(), Some("7c22".to_owned()));
        talked.end(first.key(), Ending::Unread);
        let (second, resumed) = talked.begin(None).unwrap();
        assert_eq!(
            resumed.as_deref(),
            Some("7c22"),
            "a turn left unread still names its session"
        );
        talked.end(first.key(), Ending::Read);
        assert!(matches!(talked, Talked::Running { turn, .. } if turn.key() == second.key()));
        assert_eq!(talked.session(), Some("7c22"));
    }

    #[test]
    fn a_turn_refused_before_luned_said_anything_leaves_the_conversation_as_it_was() {
        let mut talked = idle("7c22", Last::Read(5));
        let (refused, _) = talked.begin(None).unwrap();
        talked.end(refused.key(), Ending::Refused);
        assert_eq!(talked, idle("7c22", Last::Read(5)));
        let (heard, _) = talked.begin(None).unwrap();
        assert_eq!(heard.before(), Some(5));
        talked.heard(heard.key(), Some("7c22".to_owned()));
        talked.end(heard.key(), Ending::Refused);
        assert_eq!(
            talked,
            idle("7c22", Last::Unrepeatable),
            "a turn luned began was a turn, refused or not"
        );
        let mut fresh = Talked::At(Rest::fresh());
        let (first, _) = fresh.begin(None).unwrap();
        fresh.end(first.key(), Ending::Read);
        assert_eq!(
            fresh,
            Talked::At(Rest::fresh()),
            "a turn that named no session has none to resume"
        );
    }

    #[test]
    fn retrying_the_same_prompt_after_unread_reuses_the_pending_turn_key() {
        let mut fresh = Talked::At(Rest::fresh());
        let (first, resumed) = fresh.begin(Some("hello")).unwrap();
        assert_eq!((first.before(), resumed), (None, None));
        fresh.end(first.key(), Ending::Unread);

        let (retried, resumed) = fresh.begin(Some("hello")).unwrap();
        assert_eq!(retried, first);
        assert_eq!(resumed, None);
        fresh.heard(retried.key(), Some("7c22".to_owned()));
        fresh.end(retried.key(), Ending::Unread);

        let (retried_again, resumed) = fresh.begin(Some("hello")).unwrap();
        assert_eq!(retried_again, first);
        assert_eq!(resumed.as_deref(), Some("7c22"));
        fresh.end(retried_again.key(), Ending::Read);
        assert_eq!(fresh, idle("7c22", Last::Read(first.key())));

        let (second, resumed) = fresh.begin(Some("follow up")).unwrap();
        assert_eq!(second.before(), Some(first.key()));
        assert_eq!(resumed.as_deref(), Some("7c22"));
        fresh.end(second.key(), Ending::Unread);

        let (retried_second, resumed) = fresh.begin(Some("follow up")).unwrap();
        assert_eq!(retried_second, second);
        assert_eq!(resumed.as_deref(), Some("7c22"));
        fresh.end(retried_second.key(), Ending::Unread);

        let (different, resumed) = fresh.begin(Some("something else")).unwrap();
        assert_ne!(different.key(), second.key());
        assert_eq!(different.before(), None);
        assert_eq!(resumed.as_deref(), Some("7c22"));
        fresh.end(different.key(), Ending::Read);
        assert_eq!(fresh, idle("7c22", Last::Read(different.key())));
    }

    #[test]
    fn only_a_chat_repeats_the_turn_it_left_unread() {
        let mut talked = idle("7c22", Last::Read(5));
        let (first, _) = talked.begin(None).unwrap();
        talked.end(first.key(), Ending::Unread);
        assert_eq!(talked, idle("7c22", Last::Unrepeatable));
        let (retried, _) = talked.begin(None).unwrap();
        assert_ne!(
            retried.key(),
            first.key(),
            "a plan told in a turn nobody read is not agreed to under its key"
        );
        assert_eq!(retried.before(), None);
    }

    #[test]
    fn a_reply_the_phone_cannot_use_is_not_asked_for_again() {
        let mut talked = idle("7c22", Last::Read(5));
        let (first, _) = talked.begin(Some("hello")).unwrap();
        talked.end(first.key(), Ending::Unusable);
        assert_eq!(talked, idle("7c22", Last::Unrepeatable));
        let (retried, resumed) = talked.begin(Some("hello")).unwrap();
        assert_ne!(retried.key(), first.key());
        assert_eq!(resumed.as_deref(), Some("7c22"));
    }

    #[test]
    fn a_stopped_asking_dropped_late_does_not_end_the_retry_that_shares_its_turn() {
        let conversation = Core::new("desktop").unwrap().talk(None);
        let (turn, _) = held(&conversation.talked).begin(Some("hello")).unwrap();
        let (tell, told) = mpsc::channel(1);
        let stopped = Asking {
            listening: tokio::sync::Mutex::new(Listening {
                told,
                accepted: false,
                over: false,
            }),
            stopped: watch::Sender::new(false),
            conversation: Arc::clone(&conversation),
            turn: turn.key(),
        };
        stopped.stop();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(matches!(
            runtime.block_on(stopped.next()),
            Err(Unanswered::InDoubt { .. })
        ));
        let (retried, _) = held(&conversation.talked).begin(Some("hello")).unwrap();
        assert_eq!(retried, turn);
        drop(stopped);
        drop(tell);
        assert!(matches!(
            *held(&conversation.talked),
            Talked::Running { turn, .. } if turn == retried
        ));
    }

    #[test]
    fn a_conversation_tackles_nothing_when_nothing_is_marked() {
        let conversation = Core::new("desktop").unwrap().converse(None, None);
        let nothing = conversation.clone().tackle(Marked::none());
        assert!(
            matches!(nothing, Err(Unanswered::Refused { .. })),
            "{:?}",
            nothing.err()
        );
        assert_eq!(
            *held(&conversation.talked),
            Talked::At(Rest::fresh()),
            "and starts no turn"
        );
    }

    #[test]
    fn a_woken_watch_starts_its_backoff_over_without_repeating_the_same_loss() {
        let version = |seq| HostVersion::new(NonZeroU32::new(1).unwrap(), seq);
        let telling = || Telling::of("nixos", &api::Host::default());
        let watch = Watch::Fresh;
        assert_eq!(watch.poll(), Poll::Immediate);
        let (watch, shown) = watch.heard(version(1), telling());
        assert_eq!(shown, Some(Arc::new(telling())));
        assert_eq!(watch.poll(), Poll::Long { after: version(1) });
        let (watch, shown) = watch.heard(version(2), telling());
        assert_eq!(shown, None, "an unchanged model is not told twice");
        assert_eq!(watch.poll(), Poll::Long { after: version(2) });

        let first = watch.lost(Explained::plain("down"));
        assert_eq!(
            (first.tell(), first.failed().get()),
            (Some(&Explained::plain("down")), 1)
        );
        let watch = first.retry();
        assert_eq!(watch.poll(), Poll::Immediate);
        let second = watch.lost(Explained::plain("down"));
        assert_eq!((second.tell(), second.failed().get()), (None, 2));
        let third = second.retry().lost(Explained::plain("gone"));
        assert_eq!(
            (third.tell(), third.failed().get()),
            (Some(&Explained::plain("gone")), 3)
        );

        let watch = third.wake();
        assert_eq!(watch.poll(), Poll::Immediate);
        let reset = watch.lost(Explained::plain("gone"));
        assert_eq!(
            (reset.tell(), reset.failed().get()),
            (None, 1),
            "same loss is not repeated, backoff starts over"
        );
        let other = reset.wake().lost(Explained::plain("other"));
        assert_eq!(
            (other.tell(), other.failed().get()),
            (Some(&Explained::plain("other")), 1)
        );
        let (watch, shown) = other.wake().heard(version(3), telling());
        assert_eq!(
            shown,
            Some(Arc::new(telling())),
            "even the same model as before brings Tree and Inbox back",
        );
        assert_eq!(watch.poll(), Poll::Long { after: version(3) });
    }

    #[test]
    fn only_an_answer_from_luned_counts_as_having_reached_it() {
        const REACHED: &[Code] = &[
            Code::InvalidArgument,
            Code::FailedPrecondition,
            Code::NotFound,
            Code::AlreadyExists,
            Code::Aborted,
            Code::OutOfRange,
            Code::PermissionDenied,
            Code::Unimplemented,
            Code::Unauthenticated,
        ];
        for code in (0..=16).map(Code::from) {
            assert_eq!(
                reached(&Status::new(code, "said")),
                REACHED.contains(&code),
                "{code:?}"
            );
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let channel = Endpoint::from_static("http://luned").connect_lazy();
            let rpc = Rpc::new(
                channel,
                NonZeroDuration::new(Duration::from_millis(50)).unwrap(),
            );
            let (_, _, mut woken) = rpc.for_watch();
            assert!(!woken.has_changed().unwrap());

            let unavailable = rpc
                .unary::<(), _>(Refusals::Others, |_| async { Err(Status::unavailable("down")) })
                .await;
            assert!(matches!(unavailable, Err(Unanswered::InDoubt { .. })));
            assert!(!woken.has_changed().unwrap(), "transport failures do not wake");

            let late = rpc
                .unary::<(), _>(Refusals::Others, |_| std::future::pending())
                .await;
            assert!(matches!(late, Err(Unanswered::InDoubt { .. })));
            assert!(!woken.has_changed().unwrap(), "timeouts do not wake");

            let answered = rpc.unary(Refusals::Others, |_| async { Ok(Response::new(())) }).await;
            assert_eq!(answered, Ok(()));
            assert!(woken.has_changed().unwrap(), "ok answers wake");
            woken.mark_unchanged();

            let aborted = rpc
                .unary::<(), _>(Refusals::Others, |_| async { Err(Status::aborted("far went")) })
                .await;
            assert!(
                matches!(aborted, Err(Unanswered::InDoubt { .. })),
                "Aborted under Others is InDoubt to the caller",
            );
            assert!(
                woken.has_changed().unwrap(),
                "a gRPC Aborted from local luned still proves luned was reached and wakes the watch",
            );
        });
    }

    #[test]
    fn control_flow_request_forwards_optional_harness() {
        let switched = control_flow_request(
            Some("mac".to_owned()),
            42,
            FlowControl::RetryStep,
            Some(Harness::Codex),
        );
        assert_eq!(switched.worktree, 42);
        assert_eq!(switched.control, i32::from(api::FlowControl::RetryStep));
        assert_eq!(switched.harness, Some(i32::from(api::Harness::Codex)));

        let plain = control_flow_request(None, 42, FlowControl::Resume, None);
        assert_eq!(plain.control, i32::from(api::FlowControl::Resume));
        assert_eq!(plain.harness, None);
    }

    #[test]
    fn move_flow_request_builds_all_targets_and_rejects_zero_worktrees() {
        use api::move_flow_request::To;

        let first = move_flow_request(Some("mac".to_owned()), 7, MoveFlowTarget::First).unwrap();
        assert_eq!(
            first.on,
            Some(On {
                destination: "mac".to_owned()
            })
        );
        assert_eq!(first.worktree, 7);
        assert_eq!(first.to, Some(To::First(())));

        let last = move_flow_request(None, 7, MoveFlowTarget::Last).unwrap();
        assert_eq!(last.on, None);
        assert_eq!(last.worktree, 7);
        assert_eq!(last.to, Some(To::Last(())));

        let before = move_flow_request(None, 7, MoveFlowTarget::Before { worktree: 3 }).unwrap();
        assert_eq!(before.to, Some(To::BeforeWorktree(3)));

        let after = move_flow_request(None, 7, MoveFlowTarget::After { worktree: 9 }).unwrap();
        assert_eq!(after.to, Some(To::AfterWorktree(9)));

        assert!(matches!(
            move_flow_request(None, 0, MoveFlowTarget::First),
            Err(Unanswered::Refused { .. })
        ));
        assert!(matches!(
            move_flow_request(None, 7, MoveFlowTarget::Before { worktree: 0 }),
            Err(Unanswered::Refused { .. })
        ));
        assert!(matches!(
            move_flow_request(None, 7, MoveFlowTarget::After { worktree: 0 }),
            Err(Unanswered::Refused { .. })
        ));
    }

    #[test]
    fn clear_start_after_request_clears_dependency_and_rejects_zero_worktree() {
        use api::set_flow_hold_request::Hold;

        let request = clear_start_after_request(Some("mac".to_owned()), 11).unwrap();
        assert_eq!(
            request.on,
            Some(On {
                destination: "mac".to_owned()
            })
        );
        assert_eq!(request.worktree, 11);
        assert_eq!(request.hold, Some(Hold::ClearStartAfter(())));

        let local = clear_start_after_request(None, 11).unwrap();
        assert_eq!(local.on, None);
        assert_eq!(local.hold, Some(Hold::ClearStartAfter(())));

        assert!(matches!(
            clear_start_after_request(None, 0),
            Err(Unanswered::Refused { .. })
        ));
    }

    #[test]
    fn a_harness_switch_that_an_older_luned_ignored_is_refused() {
        let on = |harness: api::Harness, next: Option<api::Harness>| api::FlowSummary {
            worktree: 5,
            harness: harness.into(),
            harness_next: next.map(Into::into),
            flow_name: "ship".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: "1/3 implement".to_owned(),
            status: Some(api::flow_summary::Status::Running(())),
            ..api::FlowSummary::default()
        };
        let to = Some(Harness::Codex);
        let settled = on(api::Harness::Codex, None);
        let pending = on(api::Harness::ClaudeCode, Some(api::Harness::Codex));
        let ignored = on(api::Harness::ClaudeCode, None);
        assert!(switch_taken(to, Some(&settled)).is_ok());
        assert!(switch_taken(to, Some(&pending)).is_ok());
        assert!(switch_taken(to, None).is_ok(), "the flow ended");
        assert!(switch_taken(None, Some(&ignored)).is_ok());
        let refused = switch_taken(to, Some(&ignored)).unwrap_err();
        assert!(matches!(refused, Unanswered::Refused { .. }), "{refused:?}");
        assert!(refused.why().contains("claude"), "{}", refused.why());
    }

    #[cfg(target_os = "linux")]
    fn lune_phone_thread_count() -> usize {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                std::fs::read_to_string(entry.path().join("comm"))
                    .is_ok_and(|name| name.trim() == "lune-phone")
            })
            .count()
    }

    #[cfg(target_os = "linux")]
    fn lune_phone_threads_once_every_worker_is_up() -> usize {
        lune_waits::eventually("every worker of the runtime is up", || {
            let threads = lune_phone_thread_count();
            (threads >= WORKERS).then_some(threads)
        })
    }

    #[test]
    fn all_cores_share_one_runtime_with_constant_workers() {
        let patience = NonZeroDuration::new(Duration::from_millis(50)).unwrap();
        let network_cores: Vec<_> = (0..crate::gather::MACHINES_MAX)
            .map(|index| Core::new(&format!("host-{index}")).unwrap())
            .collect();
        let socket_cores: Vec<_> = (0..crate::gather::MACHINES_MAX)
            .map(|index| {
                Core::over_socket(
                    &format!("sock-{index}"),
                    PathBuf::from(format!("/nonexistent/lune-{index}.sock")),
                    patience,
                    waits::again,
                )
                .unwrap()
            })
            .collect();
        let shared_id = network_cores[0].handle.id();
        for core in network_cores.iter().chain(socket_cores.iter()) {
            assert_eq!(core.handle.id(), shared_id);
            assert_eq!(core.handle.metrics().num_workers(), WORKERS);
        }
        #[cfg(target_os = "linux")]
        assert_eq!(lune_phone_threads_once_every_worker_is_up(), WORKERS);

        drop(network_cores);
        drop(socket_cores);

        let recreated: Vec<_> = (0..crate::gather::MACHINES_MAX)
            .map(|index| Core::new(&format!("reconnect-{index}")).unwrap())
            .collect();
        for core in &recreated {
            assert_eq!(core.handle.id(), shared_id);
        }
        #[cfg(target_os = "linux")]
        assert_eq!(lune_phone_threads_once_every_worker_is_up(), WORKERS);
    }

    #[test]
    fn shared_runtime_failure_refuses_without_poisoning_retries() {
        let slot = Mutex::new(None);
        let refused = shared_handle(&slot, || Err(Unanswered::refused("no runtime: simulated")));
        assert!(matches!(refused, Err(Unanswered::Refused { .. })));
        assert!(held(&slot).is_none());

        let first = shared_handle(&slot, || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| Unanswered::refused(format!("no runtime: {error}")))
        })
        .unwrap();
        let second = shared_handle(&slot, || {
            Err(Unanswered::refused("cached runtime must not rebuild"))
        })
        .unwrap();
        assert_eq!(first.id(), second.id());
    }

    #[test]
    fn dropping_one_core_aborts_its_watch_while_another_keeps_running() {
        use std::sync::mpsc as std_mpsc;

        struct WatchProbe {
            lost: Mutex<std_mpsc::Sender<()>>,
            dropped: Mutex<Option<std_mpsc::Sender<()>>>,
        }

        impl Observer for WatchProbe {
            fn changed(&self, _telling: Arc<Telling>) {}

            fn lost(&self, _why: Explained) {
                let _ = held(&self.lost).send(());
            }
        }

        impl Drop for WatchProbe {
            fn drop(&mut self) {
                if let Some(sender) = held(&self.dropped).take() {
                    let _ = sender.send(());
                }
            }
        }

        let patience = NonZeroDuration::new(Duration::from_millis(50)).unwrap();
        let fast_backoff: Backoff = |_, _| NonZeroDuration::new(Duration::from_millis(20)).unwrap();
        let first = Core::over_socket(
            "first",
            PathBuf::from("/nonexistent/lune-first.sock"),
            patience,
            fast_backoff,
        )
        .unwrap();
        let second = Core::over_socket(
            "second",
            PathBuf::from("/nonexistent/lune-second.sock"),
            patience,
            fast_backoff,
        )
        .unwrap();
        assert_eq!(first.handle.id(), second.handle.id());

        let (first_lost_tx, first_lost_rx) = std_mpsc::channel();
        let (first_drop_tx, first_drop_rx) = std_mpsc::channel();
        first.watch(Arc::new(WatchProbe {
            lost: Mutex::new(first_lost_tx),
            dropped: Mutex::new(Some(first_drop_tx)),
        }));

        let (second_lost_tx, second_lost_rx) = std_mpsc::channel();
        let (second_drop_tx, _second_drop_rx) = std_mpsc::channel();
        second.watch(Arc::new(WatchProbe {
            lost: Mutex::new(second_lost_tx),
            dropped: Mutex::new(Some(second_drop_tx)),
        }));

        let () = lune_waits::heard(
            "the first core's watch runs on the shared runtime",
            &first_lost_rx,
        );
        let () = lune_waits::heard(
            "the second core's watch runs on the shared runtime",
            &second_lost_rx,
        );

        drop(first);
        let () = lune_waits::heard("dropping the first core ends its watch", &first_drop_rx);

        let rpc_result = second
            .handle
            .block_on(second.on_runtime(async { Ok(42_u32) }));
        assert_eq!(rpc_result, Ok(42));
        let brief = second.handle.block_on(second.talk_brief(None));
        assert!(matches!(brief, Err(Unanswered::InDoubt { .. })));
        assert!(
            held(&second.watching)
                .as_ref()
                .is_some_and(|task| !task.is_finished()),
            "second core watch must remain active on shared runtime"
        );

        let (restarted_lost_tx, restarted_lost_rx) = std_mpsc::channel();
        let (restarted_drop_tx, restarted_drop_rx) = std_mpsc::channel();
        second.watch(Arc::new(WatchProbe {
            lost: Mutex::new(restarted_lost_tx),
            dropped: Mutex::new(Some(restarted_drop_tx)),
        }));
        let () = lune_waits::heard(
            "the second core watches again after the first is dropped",
            &restarted_lost_rx,
        );
        second.stop();
        let () = lune_waits::heard(
            "stopping the second core ends its watch",
            &restarted_drop_rx,
        );
    }

    #[test]
    fn start_flow_request_encodes_land_after_targets_and_rejects_invalid_ones() {
        use api::start_flow_request::{Entry, HeldStart, held_start};

        let after_wt = start_flow_request(
            Some("mac".to_owned()),
            7,
            true,
            Some("ship it".to_owned()),
            LandHold::LandAfter {
                target: LandAfterTarget::Worktree { id: 42 },
            },
        )
        .unwrap();
        assert_eq!(
            after_wt.on,
            Some(On {
                destination: "mac".to_owned(),
            })
        );
        assert_eq!(after_wt.worktree, 7);
        assert_eq!(after_wt.mode, i32::from(api::FlowMode::Interactive));
        assert_eq!(
            after_wt.entry,
            Some(Entry::HeldStart(HeldStart {
                implement_prompt: Some("ship it".to_owned()),
                effort: None,
                hold: Some(held_start::Hold::AfterWorktree(42)),
            }))
        );

        let after_pr = start_flow_request(
            None,
            7,
            false,
            None,
            LandHold::LandAfter {
                target: LandAfterTarget::PrNumber { number: 1606 },
            },
        )
        .unwrap();
        assert_eq!(after_pr.mode, i32::from(api::FlowMode::Unattended));
        assert_eq!(
            after_pr.entry,
            Some(Entry::HeldStart(HeldStart {
                implement_prompt: None,
                effort: None,
                hold: Some(held_start::Hold::AfterPrNumber(1606)),
            }))
        );

        let url = "https://github.com/lorenzolfm/lune/pull/1606";
        let after_url = start_flow_request(
            None,
            7,
            false,
            None,
            LandHold::LandAfter {
                target: LandAfterTarget::PrUrl {
                    url: format!(" {url} "),
                },
            },
        )
        .unwrap();
        assert_eq!(
            after_url.entry,
            Some(Entry::HeldStart(HeldStart {
                implement_prompt: None,
                effort: None,
                hold: Some(held_start::Hold::AfterPrUrl(url.to_owned())),
            }))
        );

        assert!(matches!(
            start_flow_request(
                None,
                7,
                false,
                None,
                LandHold::LandAfter {
                    target: LandAfterTarget::Worktree { id: 0 },
                },
            ),
            Err(Unanswered::Refused { .. })
        ));
        assert!(matches!(
            start_flow_request(
                None,
                7,
                false,
                None,
                LandHold::LandAfter {
                    target: LandAfterTarget::PrNumber { number: 0 },
                },
            ),
            Err(Unanswered::Refused { .. })
        ));
        assert!(matches!(
            start_flow_request(
                None,
                7,
                false,
                None,
                LandHold::LandAfter {
                    target: LandAfterTarget::PrUrl {
                        url: "not-a-pr-url".to_owned(),
                    },
                },
            ),
            Err(Unanswered::Refused { .. })
        ));
    }

    #[test]
    fn set_flow_hold_request_encodes_land_after_targets_and_clear() {
        use api::set_flow_hold_request::Hold;

        let after_wt = set_flow_hold_request(
            Some("mac".to_owned()),
            7,
            LandHold::LandAfter {
                target: LandAfterTarget::Worktree { id: 19 },
            },
        )
        .unwrap();
        assert_eq!(
            after_wt.on,
            Some(On {
                destination: "mac".to_owned(),
            })
        );
        assert_eq!(after_wt.worktree, 7);
        assert_eq!(after_wt.hold, Some(Hold::AfterWorktree(19)));

        let after_pr = set_flow_hold_request(
            None,
            7,
            LandHold::LandAfter {
                target: LandAfterTarget::PrNumber { number: 42 },
            },
        )
        .unwrap();
        assert_eq!(after_pr.hold, Some(Hold::AfterPrNumber(42)));

        let url = "https://github.com/lorenzolfm/lune/pull/42";
        let after_url = set_flow_hold_request(
            None,
            7,
            LandHold::LandAfter {
                target: LandAfterTarget::PrUrl {
                    url: url.to_owned(),
                },
            },
        )
        .unwrap();
        assert_eq!(after_url.hold, Some(Hold::AfterPrUrl(url.to_owned())));

        let cleared = set_flow_hold_request(None, 7, LandHold::Unheld).unwrap();
        assert_eq!(cleared.hold, Some(Hold::Clear(())));
    }

    #[test]
    fn pair_rejects_empty_host_or_token() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert!(matches!(
                pair(String::new(), "token".to_owned()).await,
                Err(Unanswered::Refused { .. })
            ));
            assert!(matches!(
                pair("desktop.tail1.ts.net".to_owned(), "   ".to_owned()).await,
                Err(Unanswered::Refused { .. })
            ));
        });
    }

    #[tokio::test]
    async fn older_daemon_unimplemented_optional_rpcs_degrade_cleanly() {
        use crate::model::PushEnvironment;
        use tonic::body::Body;
        use tonic::codegen::http::Request;
        use tonic::transport::{Server, server::TcpIncoming};

        let cases = [
            (Status::unimplemented("older luned"), Ok(())),
            (
                Status::failed_precondition("daemon refused"),
                Err(Unanswered::refused("daemon refused")),
            ),
            (
                Status::unavailable("daemon down"),
                Err(Unanswered::InDoubt {
                    why: Explained::plain("daemon down"),
                }),
            ),
        ];
        for (status, expected) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let endpoint = Endpoint::from_shared(format!("http://{address}")).unwrap();
            let core = Core::of(
                "older-daemon".to_owned(),
                Handle::current(),
                positive::ANSWER_WAIT,
                waits::again,
                move || endpoint.connect_lazy(),
            );

            let (paths, mut received) = mpsc::channel(1);
            let reject = service_fn(move |request: Request<Body>| {
                paths.try_send(request.uri().path().to_owned()).unwrap();
                std::future::ready(Ok::<_, std::convert::Infallible>(
                    status.clone().into_http::<Body>(),
                ))
            });
            let server = Server::builder().serve_with_incoming(reject, TcpIncoming::from(listener));
            let calls = async {
                let mut assert_path = |path: &str| {
                    assert_eq!(received.try_recv().unwrap(), path);
                };
                let brief = expected.clone().map(|()| TalkBrief::default());
                assert_eq!(core.talk_brief(None).await, brief);
                assert_path("/lune.v1.Daemon/TalkBrief");
                assert_eq!(core.retry_talk_brief(Some("mac".to_owned())).await, brief);
                assert_path("/lune.v1.Daemon/TalkBrief");

                let production_token = "ab".repeat(32);
                for (token, environment) in [
                    (production_token.clone(), PushEnvironment::Production),
                    ("cd".repeat(32), PushEnvironment::Sandbox),
                ] {
                    assert_eq!(
                        core.register_push_device(token, environment, "dev.lune.ios".to_owned())
                            .await,
                        expected
                    );
                    assert_path("/lune.v1.Daemon/RegisterPushDevice");
                }
                assert_eq!(
                    core.unregister_push_device(production_token).await,
                    expected
                );
                assert_path("/lune.v1.Daemon/UnregisterPushDevice");
                assert_eq!(
                    core.list_overnight_queue(None).await,
                    expected.map(|()| None)
                );
                assert_path("/lune.v1.Daemon/ListOvernightQueue");
            };
            tokio::select! {
                result = server => panic!("rejecting daemon stopped early: {result:?}"),
                () = calls => {}
            }
        }
    }
}

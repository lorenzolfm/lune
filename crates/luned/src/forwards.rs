use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroU64};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError as SyncTrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use lune_domain::mux::TerminalKey;
pub use lune_protocol::forwards::ForwardId;
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, ForwardUrl, Port, RemoteHost, SafeLabel, TUNNEL_CHUNK_BYTES,
    TUNNEL_CONNECTIONS_MAX, TUNNEL_PENDING_FRAMES_MAX, TUNNEL_WINDOW_REFILL_FRAMES,
};
use lune_protocol::said::Said;
use tokio::io::{AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, SemaphorePermit, mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio::time::timeout;
use tokio_stream::{Stream, StreamExt as _};
use tonic::Status;

use crate::api::tunnel_from_client::Frame as ClientFrame;
use crate::api::tunnel_from_server::Frame as ServerFrame;
use crate::api::{
    ActiveForward, OpenForwardRequest, OpenForwardResponse, TunnelFromClient, TunnelFromServer,
    tunnel_from_client, tunnel_from_server,
};
use crate::core::{Command as CoreCommand, ForwardsRevision, ForwardsSnapshot};
use crate::log;
use crate::remote::{Bridges, Destination};
use crate::tasks::AbortOnDrop;

const TUNNEL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const TUNNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(6);

const TUNNEL_GATE_RETRIES_MAX: usize = 8;

const CONNECTION_CHANNEL_FRAMES_MAX: usize = TUNNEL_PENDING_FRAMES_MAX + 1;

const TUNNEL_OUTGOING_FRAMES_MAX: usize = TUNNEL_PENDING_FRAMES_MAX * 2;

const TUNNEL_CONTROL_FRAMES_MAX: usize = TUNNEL_CONNECTIONS_MAX * 3;

const _: () = {
    assert!(!TUNNEL_CONNECT_TIMEOUT.is_zero());
    assert!(TUNNEL_OPEN_TIMEOUT.as_millis() > TUNNEL_CONNECT_TIMEOUT.as_millis());
    assert!(TUNNEL_GATE_RETRIES_MAX > 0);
    assert!(CONNECTION_CHANNEL_FRAMES_MAX > TUNNEL_PENDING_FRAMES_MAX);
    assert!(TUNNEL_OUTGOING_FRAMES_MAX >= TUNNEL_PENDING_FRAMES_MAX);
    assert!(TUNNEL_CONTROL_FRAMES_MAX >= TUNNEL_CONNECTIONS_MAX * 2);
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSpec {
    pub destination: Destination,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub local_port: Option<Port>,
    pub bind_address: BindAddress,
    pub process_name: Option<SafeLabel>,
    pub terminal: Option<TerminalKey>,
}

impl OpenSpec {
    pub fn parse_api(raw: &OpenForwardRequest) -> Result<Self, String> {
        let destination: Destination = raw.destination.parse()?;
        let remote_port = Port::of_api(raw.remote_port)?;
        let remote_host = match raw.remote_host.as_deref() {
            Some(host) => RemoteHost::parse(host)?,
            None => RemoteHost::localhost(),
        };
        let local_port = raw.local_port.map(Port::of_api).transpose()?;
        let bind_address = match raw.bind_address.as_deref() {
            Some(addr) => BindAddress::parse(addr)?,
            None => BindAddress::localhost(),
        };
        let process_name = raw
            .process_name
            .as_deref()
            .map(SafeLabel::parse)
            .transpose()?;
        let terminal = raw.terminal.as_ref().map(TerminalKey::of).transpose()?;
        Ok(Self {
            destination,
            remote_host,
            remote_port,
            local_port,
            bind_address,
            process_name,
            terminal,
        })
    }

    #[must_use]
    pub fn to_api(&self) -> OpenForwardRequest {
        OpenForwardRequest {
            destination: self.destination.as_str().to_owned(),
            remote_port: self.remote_port.to_api(),
            remote_host: Some(self.remote_host.to_api()),
            local_port: self.local_port.map(Port::to_api),
            bind_address: Some(self.bind_address.to_string()),
            process_name: self
                .process_name
                .as_ref()
                .map(|label| label.as_str().to_owned()),
            terminal: self.terminal.map(Into::into),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedForward {
    pub entry: ForwardEntry,
    pub already_open: bool,
}

impl OpenedForward {
    pub fn parse_api(raw: &OpenForwardResponse) -> Result<Self, String> {
        let forward = raw
            .forward
            .as_ref()
            .ok_or_else(|| "luned returned no forward details".to_owned())?;
        let entry = ForwardEntry::parse_api(forward)?;
        Ok(Self {
            entry,
            already_open: raw.already_open,
        })
    }

    #[must_use]
    pub fn to_api(&self) -> OpenForwardResponse {
        OpenForwardResponse {
            forward: Some(self.entry.to_api()),
            already_open: self.already_open,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseTarget {
    Id(ForwardId),
    ByPort {
        destination: Option<Destination>,
        port: Port,
    },
    All {
        destination: Option<Destination>,
    },
}

impl CloseTarget {
    pub fn parse_api(raw: &crate::api::CloseForwardRequest) -> Result<Self, String> {
        use crate::api::close_forward_request::Target;
        match raw.target.as_ref() {
            Some(Target::Id(id)) => Ok(CloseTarget::Id(ForwardId::of_api(*id)?)),
            Some(Target::ByPort(by_port)) => {
                let destination = by_port
                    .destination
                    .as_deref()
                    .map(str::parse::<Destination>)
                    .transpose()?;
                let port = Port::of_api(by_port.port)?;
                Ok(CloseTarget::ByPort { destination, port })
            }
            Some(Target::All(all)) => {
                let destination = all
                    .destination
                    .as_deref()
                    .map(str::parse::<Destination>)
                    .transpose()?;
                Ok(CloseTarget::All { destination })
            }
            None => Err("close_forward target is required".to_owned()),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> crate::api::CloseForwardRequest {
        use crate::api::close_forward_request::{All, ByPort, Target};
        let target = match self {
            CloseTarget::Id(id) => Target::Id(id.get()),
            CloseTarget::ByPort { destination, port } => Target::ByPort(ByPort {
                destination: destination
                    .as_ref()
                    .map(|destination| destination.as_str().to_owned()),
                port: port.to_api(),
            }),
            CloseTarget::All { destination } => Target::All(All {
                destination: destination
                    .as_ref()
                    .map(|destination| destination.as_str().to_owned()),
            }),
        };
        crate::api::CloseForwardRequest {
            target: Some(target),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardReason(Arc<str>);

impl ForwardReason {
    #[must_use]
    pub fn clean(reason: &str) -> Option<Self> {
        const ELLIPSIS: char = '…';
        const _: () = assert!(log::SAID_MAX > ELLIPSIS.len_utf8());
        let truncated = reason.len() > log::SAID_MAX;
        let limit = if truncated {
            log::SAID_MAX - ELLIPSIS.len_utf8()
        } else {
            reason.len()
        };
        let mut text = String::with_capacity(reason.len().min(log::SAID_MAX));
        for ch in reason[..reason.floor_char_boundary(limit)].chars() {
            if matches!(ch, '\r' | '\n' | '\t') {
                text.push(' ');
            } else if !ch.is_control() {
                text.push(ch);
            }
        }
        if truncated {
            text.push(ELLIPSIS);
        }
        assert!(text.len() <= log::SAID_MAX);
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| Self(Arc::from(trimmed)))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ForwardReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardHealth {
    Healthy,
    Disconnected(Option<ForwardReason>),
    Error(Option<ForwardReason>),
}

impl ForwardHealth {
    fn from_api(raw: &ActiveForward) -> Result<Self, String> {
        let Some(code) = raw.health else {
            return Ok(Self::Healthy);
        };
        let reason = || raw.error.as_deref().and_then(ForwardReason::clean);
        match crate::api::ForwardHealth::try_from(code) {
            Ok(crate::api::ForwardHealth::Unspecified | crate::api::ForwardHealth::Healthy) => {
                Ok(Self::Healthy)
            }
            Ok(crate::api::ForwardHealth::Disconnected) => Ok(Self::Disconnected(reason())),
            Ok(crate::api::ForwardHealth::Error) => Ok(Self::Error(reason())),
            Err(_) => Err(format!("invalid forward health {code}")),
        }
    }

    const fn to_api(&self) -> crate::api::ForwardHealth {
        match self {
            Self::Healthy => crate::api::ForwardHealth::Healthy,
            Self::Disconnected(_) => crate::api::ForwardHealth::Disconnected,
            Self::Error(_) => crate::api::ForwardHealth::Error,
        }
    }

    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Healthy => None,
            Self::Disconnected(reason) | Self::Error(reason) => {
                reason.as_ref().map(ForwardReason::as_str)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardEntry {
    pub id: ForwardId,
    pub destination: Destination,
    pub bind_address: BindAddress,
    pub local_port: Port,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub process_name: Option<SafeLabel>,
    pub terminal: Option<TerminalKey>,
    pub health: ForwardHealth,
}

impl ForwardEntry {
    pub fn parse_api(raw: &ActiveForward) -> Result<Self, String> {
        let id = ForwardId::of_api(raw.id)?;
        let destination: Destination = raw.destination.parse()?;
        let bind_address = BindAddress::parse(&raw.bind_address)?;
        let local_port = Port::of_api(raw.local_port)?;
        let remote_host = RemoteHost::parse(&raw.remote_host)?;
        let remote_port = Port::of_api(raw.remote_port)?;
        let process_name = raw
            .process_name
            .as_deref()
            .map(SafeLabel::parse)
            .transpose()?;
        let terminal = raw.terminal.as_ref().map(TerminalKey::of).transpose()?;
        Ok(Self {
            id,
            destination,
            bind_address,
            local_port,
            remote_host,
            remote_port,
            process_name,
            terminal,
            health: ForwardHealth::from_api(raw)?,
        })
    }

    #[must_use]
    pub fn to_api(&self) -> ActiveForward {
        ActiveForward {
            id: self.id.get(),
            destination: self.destination.as_str().to_owned(),
            bind_address: self.bind_address.to_string(),
            local_port: self.local_port.to_api(),
            remote_host: self.remote_host.to_api(),
            remote_port: self.remote_port.to_api(),
            process_name: self
                .process_name
                .as_ref()
                .map(|label| label.as_str().to_owned()),
            terminal: self.terminal.map(Into::into),
            health: Some(self.health.to_api() as i32),
            error: self.health.reason().map(str::to_owned),
        }
    }

    #[must_use]
    pub fn url(&self) -> ForwardUrl {
        self.bind_address.url(self.local_port)
    }

    #[must_use]
    pub fn remote_label(&self) -> String {
        self.remote_host.format_remote_label(self.remote_port)
    }
}

#[derive(Debug)]
pub enum OpenError {
    UnknownDestination(Destination),
    TooManyForwards,
    BindFailed(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::UnknownDestination(destination) => {
                write!(f, "{destination} is not a watched remote machine")
            }
            OpenError::TooManyForwards => {
                write!(
                    f,
                    "at most {FORWARDS_MAX} port forwards may be open at once"
                )
            }
            OpenError::BindFailed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for OpenError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ConnectionId(NonZeroU64);

impl ConnectionId {
    fn of_api(raw: u64) -> Result<Self, String> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or_else(|| "connection id cannot be 0".to_owned())
    }

    const fn get(self) -> u64 {
        self.0.get()
    }
}

impl std::fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowCredit(NonZeroU32);

impl WindowCredit {
    fn of_api(raw: u32) -> Result<Self, String> {
        let Some(non_zero) = NonZeroU32::new(raw) else {
            return Err("tunnel window update frames cannot be 0".to_owned());
        };
        let as_usize =
            usize::try_from(non_zero.get()).map_err(|_| "tunnel window update overflow")?;
        if as_usize > TUNNEL_PENDING_FRAMES_MAX {
            return Err(format!(
                "tunnel window update {raw} exceeds limit {TUNNEL_PENDING_FRAMES_MAX}"
            ));
        }
        Ok(Self(non_zero))
    }

    fn from_consumed(count: usize) -> Self {
        assert!(count > 0);
        assert!(count <= TUNNEL_PENDING_FRAMES_MAX);
        let raw = u32::try_from(count).expect("refill batch fits u32");
        Self(NonZeroU32::new(raw).expect("count > 0"))
    }

    fn as_usize(self) -> usize {
        usize::try_from(self.0.get()).expect("validated window credit fits usize")
    }

    const fn to_api(self) -> u32 {
        self.0.get()
    }
}

struct TunnelChunk(Vec<u8>);

impl TunnelChunk {
    fn parse(bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.is_empty() {
            return Err("tunnel payload cannot be empty".to_owned());
        }
        if bytes.len() > TUNNEL_CHUNK_BYTES {
            return Err(format!(
                "tunnel payload ({} bytes) exceeded limit ({TUNNEL_CHUNK_BYTES})",
                bytes.len()
            ));
        }
        assert_ne!(bytes.len(), 0);
        assert!(bytes.len() <= TUNNEL_CHUNK_BYTES);
        Ok(Self(bytes))
    }

    fn into_bytes(self) -> Vec<u8> {
        assert_ne!(self.0.len(), 0);
        assert!(self.0.len() <= TUNNEL_CHUNK_BYTES);
        self.0
    }
}

pub struct PrioritizedStream<T> {
    control: Option<mpsc::Receiver<T>>,
    data: Option<mpsc::Receiver<T>>,
    _driver: Option<AbortOnDrop<()>>,
}

impl<T> Stream for PrioritizedStream<T> {
    type Item = T;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if let Some(control) = this.control.as_mut() {
            match control.poll_recv(cx) {
                Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                Poll::Ready(None) => this.control = None,
                Poll::Pending => {}
            }
        }
        if let Some(data) = this.data.as_mut() {
            match data.poll_recv(cx) {
                Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                Poll::Ready(None) => this.data = None,
                Poll::Pending => return Poll::Pending,
            }
        }
        if this.control.is_none() && this.data.is_none() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }
}

struct TunnelSender<T> {
    control: mpsc::Sender<T>,
    data: mpsc::Sender<T>,
}

impl<T> Clone for TunnelSender<T> {
    fn clone(&self) -> Self {
        Self {
            control: self.control.clone(),
            data: self.data.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlSendError {
    Full,
    Closed,
}

impl<T> TunnelSender<T> {
    fn channel() -> (Self, PrioritizedStream<T>) {
        let (control_tx, control_rx) = mpsc::channel(TUNNEL_CONTROL_FRAMES_MAX);
        let (data_tx, data_rx) = mpsc::channel(TUNNEL_OUTGOING_FRAMES_MAX);
        (
            Self {
                control: control_tx,
                data: data_tx,
            },
            PrioritizedStream {
                control: Some(control_rx),
                data: Some(data_rx),
                _driver: None,
            },
        )
    }

    fn channel_with_driver(
        make_driver: impl FnOnce(Self) -> AbortOnDrop<()>,
    ) -> PrioritizedStream<T> {
        let (control_tx, control_rx) = mpsc::channel(TUNNEL_CONTROL_FRAMES_MAX);
        let (data_tx, data_rx) = mpsc::channel(TUNNEL_OUTGOING_FRAMES_MAX);
        let sender = Self {
            control: control_tx,
            data: data_tx,
        };
        PrioritizedStream {
            control: Some(control_rx),
            data: Some(data_rx),
            _driver: Some(make_driver(sender)),
        }
    }

    #[must_use]
    async fn send_data(&self, frame: T) -> bool {
        self.data.send(frame).await.is_ok()
    }

    #[must_use]
    async fn send_control(&self, frame: T) -> bool {
        self.control.send(frame).await.is_ok()
    }

    fn try_send_control(&self, frame: T) -> Result<(), ControlSendError> {
        self.control.try_send(frame).map_err(|error| match error {
            TrySendError::Full(_) => ControlSendError::Full,
            TrySendError::Closed(_) => ControlSendError::Closed,
        })
    }

    fn is_closed(&self) -> bool {
        self.control.is_closed() || self.data.is_closed()
    }
}

struct RunningForward {
    entry: ForwardEntry,
    _task: AbortOnDrop<()>,
}

struct TunnelHandle {
    to_remote: TunnelSender<TunnelFromClient>,
    connections: Arc<Mutex<HashMap<ConnectionId, ClientConnection>>>,
    next_connection_id: AtomicU64,
    closed: Arc<AtomicBool>,
    reset: Arc<Notify>,
    _reader: AbortOnDrop<()>,
    _permit: OwnedSemaphorePermit,
}

impl TunnelHandle {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.to_remote.is_closed()
    }
}

struct SendWindow {
    credit: Semaphore,
    unacked: AtomicUsize,
}

impl SendWindow {
    fn new() -> Self {
        Self {
            credit: Semaphore::new(TUNNEL_PENDING_FRAMES_MAX),
            unacked: AtomicUsize::new(0),
        }
    }

    async fn acquire(&self) -> Result<SemaphorePermit<'_>, tokio::sync::AcquireError> {
        self.credit.acquire().await
    }

    fn consume(&self, permit: SemaphorePermit<'_>) {
        let previous = self.unacked.fetch_add(1, Ordering::AcqRel);
        assert!(previous < TUNNEL_PENDING_FRAMES_MAX);
        permit.forget();
    }

    fn grant(&self, frames: WindowCredit) -> Result<(), String> {
        let requested = frames.as_usize();
        assert!(requested > 0);
        assert!(requested <= TUNNEL_PENDING_FRAMES_MAX);
        let mut current = self.unacked.load(Ordering::Acquire);
        let mut granted = false;
        for _ in 0..=TUNNEL_PENDING_FRAMES_MAX {
            assert!(current <= TUNNEL_PENDING_FRAMES_MAX);
            if requested > current {
                return Err(format!(
                    "tunnel window update ({requested}) exceeded unacknowledged frames ({current})"
                ));
            }
            match self.unacked.compare_exchange(
                current,
                current - requested,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.credit.add_permits(requested);
                    granted = true;
                    break;
                }
                Err(actual) => current = actual,
            }
        }
        assert!(
            granted,
            "SendWindow::grant CAS loop exceeded TUNNEL_PENDING_FRAMES_MAX retries"
        );
        Ok(())
    }
}

enum RemoteClose {
    Clean,
    Aborted(Said),
}

struct ActiveClientHandles {
    from_remote: mpsc::Receiver<TcpWriterInput>,
    remote_close: oneshot::Receiver<RemoteClose>,
    send_window: Arc<SendWindow>,
}

enum ClientConnection {
    Opening {
        opened: oneshot::Sender<Result<ActiveClientHandles, String>>,
    },
    Open {
        input: mpsc::Sender<TcpWriterInput>,
        remote_close: oneshot::Sender<RemoteClose>,
        send_window: Arc<SendWindow>,
    },
    RemoteHalfClosed {
        remote_close: oneshot::Sender<RemoteClose>,
        send_window: Arc<SendWindow>,
    },
}

impl ClientConnection {
    fn close(self, error: Option<Said>) {
        match self {
            ClientConnection::Opening { opened } => {
                drop(opened.send(Err(
                    error.map_or_else(|| "connection closed".to_owned(), String::from),
                )));
            }
            ClientConnection::Open {
                input,
                remote_close,
                ..
            } => {
                drop(input);
                let _ = remote_close.send(match error {
                    Some(why) => RemoteClose::Aborted(why),
                    None => RemoteClose::Clean,
                });
            }
            ClientConnection::RemoteHalfClosed { remote_close, .. } => {
                let _ = remote_close.send(match error {
                    Some(why) => RemoteClose::Aborted(why),
                    None => RemoteClose::Clean,
                });
            }
        }
    }
}

enum TcpWriterInput {
    Data(TunnelChunk),
    HalfClose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TcpWriterEnd {
    PeerHalfClosed,
    PeerClosed,
    WriteFailed(String),
}

enum TcpWriterTask {
    Running(AbortOnDrop<TcpWriterEnd>),
    Finished,
}

impl TcpWriterTask {
    async fn finished(&mut self) -> Result<TcpWriterEnd, JoinError> {
        match self {
            Self::Running(handle) => {
                let result = handle.await;
                *self = Self::Finished;
                result
            }
            Self::Finished => std::future::pending().await,
        }
    }

    async fn drain(self) -> Option<Result<TcpWriterEnd, JoinError>> {
        match self {
            Self::Running(handle) => Some(handle.await),
            Self::Finished => None,
        }
    }

    fn abort(&mut self) {
        *self = Self::Finished;
    }
}

struct TcpWriterPipeline<W, T, F> {
    tcp_write: W,
    from_peer: mpsc::Receiver<TcpWriterInput>,
    to_peer: TunnelSender<T>,
    window_update: F,
    shutdown_context: String,
    write_error_prefix: &'static str,
    shutdown_error_prefix: &'static str,
}

impl<W, T, F> TcpWriterPipeline<W, T, F>
where
    W: AsyncWrite + Unpin + Send + 'static,
    T: Send + 'static,
    F: Fn(WindowCredit) -> T + Send + 'static,
{
    fn spawn(self) -> TcpWriterTask {
        TcpWriterTask::Running(AbortOnDrop::new(tokio::spawn(self.run())))
    }

    async fn run(self) -> TcpWriterEnd {
        let Self {
            mut tcp_write,
            mut from_peer,
            to_peer,
            window_update,
            shutdown_context,
            write_error_prefix,
            shutdown_error_prefix,
        } = self;
        let mut consumed_frames: usize = 0;
        let end = loop {
            assert!(consumed_frames < TUNNEL_WINDOW_REFILL_FRAMES);
            let Some(input) = from_peer.recv().await else {
                break TcpWriterEnd::PeerClosed;
            };
            match input {
                TcpWriterInput::Data(chunk) => {
                    if let Err(error) = tcp_write.write_all(&chunk.into_bytes()).await {
                        break TcpWriterEnd::WriteFailed(format!("{write_error_prefix}: {error}"));
                    }
                    consumed_frames += 1;
                    if consumed_frames >= TUNNEL_WINDOW_REFILL_FRAMES {
                        let credit = WindowCredit::from_consumed(consumed_frames);
                        if !to_peer.send_data(window_update(credit)).await {
                            break TcpWriterEnd::PeerClosed;
                        }
                        consumed_frames = 0;
                    }
                }
                TcpWriterInput::HalfClose => {
                    if let Err(error) = tcp_write.shutdown().await {
                        break TcpWriterEnd::WriteFailed(format!(
                            "{shutdown_error_prefix}: {error}"
                        ));
                    }
                    break TcpWriterEnd::PeerHalfClosed;
                }
            }
        };
        if matches!(end, TcpWriterEnd::PeerClosed)
            && let Err(error) = tcp_write.shutdown().await
            && !matches!(
                error.kind(),
                ErrorKind::NotConnected | ErrorKind::BrokenPipe
            )
        {
            log::say(&format!("{shutdown_context}: shutdown: {error}"));
        }
        end
    }
}

enum ClientReadLoopEnd {
    Done,
    Failed(String),
    AbortWriter(Option<Said>),
    DrainAfterRemoteClose,
    LocalHalfClosed,
}

enum ParsedServerFrame {
    Opened(ConnectionId),
    Data {
        connection_id: ConnectionId,
        payload: TunnelChunk,
    },
    HalfClose(ConnectionId),
    Close {
        connection_id: ConnectionId,
        error: Option<Said>,
    },
    WindowUpdate {
        connection_id: ConnectionId,
        frames: WindowCredit,
    },
}

struct FrameParseError {
    connection_id: Option<ConnectionId>,
    reason: String,
}

fn parse_connection_id(raw: u64) -> Result<ConnectionId, FrameParseError> {
    ConnectionId::of_api(raw).map_err(|reason| FrameParseError {
        connection_id: None,
        reason,
    })
}

fn parse_data_frame(
    conn_id: u64,
    payload: Vec<u8>,
) -> Result<(ConnectionId, TunnelChunk), FrameParseError> {
    let connection_id = parse_connection_id(conn_id)?;
    let payload = TunnelChunk::parse(payload).map_err(|reason| FrameParseError {
        connection_id: Some(connection_id),
        reason,
    })?;
    Ok((connection_id, payload))
}

fn parse_window_update_frame(
    conn_id: u64,
    frames: u32,
) -> Result<(ConnectionId, WindowCredit), FrameParseError> {
    let connection_id = parse_connection_id(conn_id)?;
    let frames = WindowCredit::of_api(frames).map_err(|reason| FrameParseError {
        connection_id: Some(connection_id),
        reason,
    })?;
    Ok((connection_id, frames))
}

fn parse_server_frame(message: TunnelFromServer) -> Result<ParsedServerFrame, FrameParseError> {
    let Some(frame) = message.frame else {
        return Err(FrameParseError {
            connection_id: None,
            reason: "missing frame in TunnelFromServer".to_owned(),
        });
    };
    match frame {
        ServerFrame::Opened(opened) => Ok(ParsedServerFrame::Opened(parse_connection_id(
            opened.conn_id,
        )?)),
        ServerFrame::Data(data) => {
            let (connection_id, payload) = parse_data_frame(data.conn_id, data.payload)?;
            Ok(ParsedServerFrame::Data {
                connection_id,
                payload,
            })
        }
        ServerFrame::HalfClose(half) => Ok(ParsedServerFrame::HalfClose(parse_connection_id(
            half.conn_id,
        )?)),
        ServerFrame::Close(closed) => {
            let connection_id = parse_connection_id(closed.conn_id)?;
            let error = match closed.error {
                Some(message) => Some(Said::new(message).ok_or_else(|| FrameParseError {
                    connection_id: Some(connection_id),
                    reason: "tunnel close error cannot be empty".to_owned(),
                })?),
                None => None,
            };
            Ok(ParsedServerFrame::Close {
                connection_id,
                error,
            })
        }
        ServerFrame::WindowUpdate(update) => {
            let (connection_id, frames) = parse_window_update_frame(update.conn_id, update.frames)?;
            Ok(ParsedServerFrame::WindowUpdate {
                connection_id,
                frames,
            })
        }
    }
}

enum ParsedClientFrame {
    Open {
        connection_id: ConnectionId,
        host: RemoteHost,
        port: Port,
    },
    Data {
        connection_id: ConnectionId,
        payload: TunnelChunk,
    },
    HalfClose(ConnectionId),
    Close(ConnectionId),
    WindowUpdate {
        connection_id: ConnectionId,
        frames: WindowCredit,
    },
}

fn parse_client_frame(message: TunnelFromClient) -> Result<ParsedClientFrame, FrameParseError> {
    let Some(frame) = message.frame else {
        return Err(FrameParseError {
            connection_id: None,
            reason: "missing frame in TunnelFromClient".to_owned(),
        });
    };
    match frame {
        ClientFrame::Open(open) => {
            let connection_id = parse_connection_id(open.conn_id)?;
            let host = RemoteHost::parse(&open.host).map_err(|reason| FrameParseError {
                connection_id: Some(connection_id),
                reason,
            })?;
            let port = Port::of_api(open.port).map_err(|reason| FrameParseError {
                connection_id: Some(connection_id),
                reason,
            })?;
            Ok(ParsedClientFrame::Open {
                connection_id,
                host,
                port,
            })
        }
        ClientFrame::Data(data) => {
            let (connection_id, payload) = parse_data_frame(data.conn_id, data.payload)?;
            Ok(ParsedClientFrame::Data {
                connection_id,
                payload,
            })
        }
        ClientFrame::HalfClose(half) => Ok(ParsedClientFrame::HalfClose(parse_connection_id(
            half.conn_id,
        )?)),
        ClientFrame::Close(closed) => Ok(ParsedClientFrame::Close(parse_connection_id(
            closed.conn_id,
        )?)),
        ClientFrame::WindowUpdate(update) => {
            let (connection_id, frames) = parse_window_update_frame(update.conn_id, update.frames)?;
            Ok(ParsedClientFrame::WindowUpdate {
                connection_id,
                frames,
            })
        }
    }
}

struct NonEmptyForwards {
    first: RunningForward,
    rest: Vec<RunningForward>,
}

impl NonEmptyForwards {
    fn one(first: RunningForward) -> Self {
        Self {
            first,
            rest: Vec::new(),
        }
    }

    fn push(&mut self, forward: RunningForward) {
        self.rest.push(forward);
    }

    fn len(&self) -> usize {
        1 + self.rest.len()
    }

    fn iter(&self) -> impl Iterator<Item = &RunningForward> {
        std::iter::once(&self.first).chain(self.rest.iter())
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut RunningForward> {
        std::iter::once(&mut self.first).chain(self.rest.iter_mut())
    }

    fn retain(self, mut keep: impl FnMut(&ForwardEntry) -> bool) -> Option<Self> {
        let mut kept = std::iter::once(self.first)
            .chain(self.rest)
            .filter(|running| keep(&running.entry));
        let first = kept.next()?;
        Some(Self {
            first,
            rest: kept.collect(),
        })
    }
}

struct DestinationForwards {
    forwards: NonEmptyForwards,
    tunnel: Option<Arc<TunnelHandle>>,
    tunnel_gate: Arc<tokio::sync::Mutex<()>>,
}

impl DestinationForwards {
    fn retain(self, keep: impl FnMut(&ForwardEntry) -> bool) -> Option<Self> {
        let forwards = self.forwards.retain(keep)?;
        Some(Self {
            forwards,
            tunnel: self.tunnel,
            tunnel_gate: self.tunnel_gate,
        })
    }
}

#[derive(Default)]
struct State {
    next_id: u64,
    revision: Option<ForwardsRevision>,
    by_destination: HashMap<Destination, DestinationForwards>,
}

impl State {
    fn total_forwards(&self) -> usize {
        let count: usize = self
            .by_destination
            .values()
            .map(|slot| slot.forwards.len())
            .sum();
        assert!(count <= FORWARDS_MAX);
        count
    }

    fn iter_entries(&self) -> impl Iterator<Item = &ForwardEntry> {
        self.by_destination
            .values()
            .flat_map(|slot| slot.forwards.iter().map(|running| &running.entry))
    }

    fn find_matching(&self, spec: &OpenSpec) -> Option<&ForwardEntry> {
        self.by_destination
            .get(&spec.destination)?
            .forwards
            .iter()
            .map(|running| &running.entry)
            .find(|entry| {
                entry.remote_host == spec.remote_host
                    && entry.remote_port == spec.remote_port
                    && entry.bind_address == spec.bind_address
                    && spec.local_port.is_none_or(|port| port == entry.local_port)
            })
    }

    fn allocate_id(&mut self) -> ForwardId {
        assert!(self.total_forwards() < FORWARDS_MAX);
        let mut allocated = None;
        for _ in 0..=FORWARDS_MAX {
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let candidate = ForwardId::new(self.next_id).expect("next_id is clamped to >= 1");
            if self.iter_entries().all(|entry| entry.id != candidate) {
                allocated = Some(candidate);
                break;
            }
        }
        allocated.expect("at most FORWARDS_MAX forward ids are in use")
    }

    fn retain_forwards(&mut self, mut keep: impl FnMut(&ForwardEntry) -> bool) -> usize {
        let before = self.total_forwards();
        let mut kept = HashMap::with_capacity(self.by_destination.len());
        for (destination, slot) in self.by_destination.drain() {
            if let Some(slot) = slot.retain(&mut keep) {
                kept.insert(destination, slot);
            }
        }
        self.by_destination = kept;
        let after = self.total_forwards();
        assert!(after <= before);
        before - after
    }
}

#[derive(Default)]
enum PendingPublish {
    #[default]
    Idle,
    Flushing {
        next: Option<ForwardsSnapshot>,
    },
}

struct CorePublisher {
    core: SyncSender<CoreCommand>,
    pending: Mutex<PendingPublish>,
}

struct FlushGuard<'a> {
    pending: &'a Mutex<PendingPublish>,
    armed: bool,
}

impl Drop for FlushGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            *locked(self.pending) = PendingPublish::Idle;
        }
    }
}

impl CorePublisher {
    fn new(core: SyncSender<CoreCommand>) -> Self {
        Self {
            core,
            pending: Mutex::new(PendingPublish::default()),
        }
    }

    fn publish(self: &Arc<Self>, snapshot: ForwardsSnapshot) {
        let needs_flush = {
            let mut pending = locked(&self.pending);
            match &mut *pending {
                PendingPublish::Idle => match self.core.try_send(CoreCommand::Forwards(snapshot)) {
                    Ok(()) => return,
                    Err(SyncTrySendError::Full(command)) => {
                        let CoreCommand::Forwards(returned) = command else {
                            unreachable!("try_send was given CoreCommand::Forwards");
                        };
                        *pending = PendingPublish::Flushing {
                            next: Some(returned),
                        };
                        true
                    }
                    Err(SyncTrySendError::Disconnected(_)) => {
                        log::say("forwards: failed to notify core: channel disconnected");
                        return;
                    }
                },
                PendingPublish::Flushing { next } => {
                    if next
                        .as_ref()
                        .is_none_or(|existing| snapshot.revision() > existing.revision())
                    {
                        *next = Some(snapshot);
                    }
                    false
                }
            }
        };
        if !needs_flush {
            return;
        }
        let publisher = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || publisher.flush_pending());
        } else {
            publisher.flush_pending();
        }
    }

    fn flush_pending(&self) {
        let mut guard = FlushGuard {
            pending: &self.pending,
            armed: true,
        };
        loop {
            let next = {
                let mut pending = locked(&self.pending);
                match &mut *pending {
                    PendingPublish::Flushing { next } => {
                        if let Some(snapshot) = next.take() {
                            snapshot
                        } else {
                            *pending = PendingPublish::Idle;
                            guard.armed = false;
                            return;
                        }
                    }
                    PendingPublish::Idle => {
                        guard.armed = false;
                        return;
                    }
                }
            };
            if let Err(error) = self.core.send(CoreCommand::Forwards(next)) {
                *locked(&self.pending) = PendingPublish::Idle;
                guard.armed = false;
                log::say(&format!("forwards: failed to notify core: {error}"));
                return;
            }
        }
    }
}

enum ProxyUpdate<'a> {
    TunnelFailed(&'a str),
    Connection(&'a Arc<TunnelHandle>, Result<(), &'a str>),
}

pub struct Forwards {
    bridges: Arc<Bridges>,
    publisher: Arc<CorePublisher>,
    active: Arc<AtomicBool>,
    open_gate: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

impl Forwards {
    #[must_use]
    pub fn new(
        bridges: Arc<Bridges>,
        core: SyncSender<CoreCommand>,
        active: Arc<AtomicBool>,
    ) -> Self {
        Self {
            bridges,
            publisher: Arc::new(CorePublisher::new(core)),
            active,
            open_gate: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::default()),
        }
    }

    pub async fn open(self: &Arc<Self>, spec: OpenSpec) -> Result<OpenedForward, OpenError> {
        let opening = self.open_gate.lock().await;
        if !self.bridges.has_destination(&spec.destination) {
            return Err(OpenError::UnknownDestination(spec.destination));
        }
        {
            let state = locked(&self.state);
            if let Some(existing) = state.find_matching(&spec) {
                return Ok(OpenedForward {
                    entry: existing.clone(),
                    already_open: true,
                });
            }
            if state.total_forwards() >= FORWARDS_MAX {
                return Err(OpenError::TooManyForwards);
            }
        }

        let listener = bind_local(spec.bind_address, spec.remote_port, spec.local_port).await?;
        let bound_addr = listener.local_addr().map_err(|error| {
            OpenError::BindFailed(format!("bound listener has no addr: {error}"))
        })?;
        let local_port = Port::new(bound_addr.port())
            .ok_or_else(|| OpenError::BindFailed("bound listener returned port 0".to_owned()))?;
        let bind_address = BindAddress::of(bound_addr.ip());

        let (entry, snapshot) = {
            let mut state = locked(&self.state);
            if !self.bridges.has_destination(&spec.destination) {
                return Err(OpenError::UnknownDestination(spec.destination));
            }
            if let Some(existing) = state.find_matching(&spec) {
                return Ok(OpenedForward {
                    entry: existing.clone(),
                    already_open: true,
                });
            }
            if state.total_forwards() >= FORWARDS_MAX {
                return Err(OpenError::TooManyForwards);
            }
            let id = state.allocate_id();
            let entry = ForwardEntry {
                id,
                destination: spec.destination.clone(),
                bind_address,
                local_port,
                remote_host: spec.remote_host.clone(),
                remote_port: spec.remote_port,
                process_name: spec.process_name,
                terminal: spec.terminal,
                health: match state
                    .by_destination
                    .get(&spec.destination)
                    .map(|slot| &slot.forwards.first.entry.health)
                {
                    Some(health @ ForwardHealth::Disconnected(_)) => health.clone(),
                    _ => ForwardHealth::Healthy,
                },
            };
            let manager = Arc::clone(self);
            let destination = entry.destination.clone();
            let remote_host = entry.remote_host.clone();
            let remote_port = entry.remote_port;
            let task = AbortOnDrop::new(tokio::spawn(accept_loop(
                manager,
                id,
                listener,
                destination,
                remote_host,
                remote_port,
            )));
            let running = RunningForward {
                entry: entry.clone(),
                _task: task,
            };
            match state.by_destination.get_mut(&entry.destination) {
                Some(slot) => slot.forwards.push(running),
                None => {
                    state.by_destination.insert(
                        entry.destination.clone(),
                        DestinationForwards {
                            forwards: NonEmptyForwards::one(running),
                            tunnel: None,
                            tunnel_gate: Arc::new(tokio::sync::Mutex::new(())),
                        },
                    );
                }
            }
            assert!(state.total_forwards() <= FORWARDS_MAX);
            let snapshot = self.commit_locked(&mut state);
            (entry, snapshot)
        };
        drop(opening);
        self.publish(snapshot);
        Ok(OpenedForward {
            entry,
            already_open: false,
        })
    }

    #[must_use]
    pub fn close(&self, target: &CloseTarget) -> u32 {
        let (closed, snapshot) = {
            let mut state = locked(&self.state);
            let closed = state.retain_forwards(|entry| !matches_close_target(entry, target));
            assert!(closed <= FORWARDS_MAX);
            let snapshot = (closed > 0).then(|| self.commit_locked(&mut state));
            if closed > 0 {
                assert!(snapshot.is_some());
            }
            (
                u32::try_from(closed).expect("closed count is bounded by FORWARDS_MAX"),
                snapshot,
            )
        };
        if let Some(snapshot) = snapshot {
            self.publish(snapshot);
        }
        closed
    }

    fn remove_exited(&self, id: ForwardId) {
        let snapshot = {
            let mut state = locked(&self.state);
            let removed = state.retain_forwards(|entry| entry.id != id);
            assert!(removed <= 1);
            if removed == 0 {
                return;
            }
            self.commit_locked(&mut state)
        };
        self.publish(snapshot);
    }

    pub fn retain_destinations(&self, destinations: &HashSet<Destination>) {
        let snapshot = {
            let mut state = locked(&self.state);
            let before = state.total_forwards();
            state
                .by_destination
                .retain(|destination, _| destinations.contains(destination));
            let after = state.total_forwards();
            assert!(after <= before);
            (after != before).then(|| self.commit_locked(&mut state))
        };
        if let Some(snapshot) = snapshot {
            self.publish(snapshot);
        }
    }

    #[must_use]
    pub fn list(&self, destination: Option<&Destination>) -> Vec<ForwardEntry> {
        let state = locked(&self.state);
        let mut listed: Vec<ForwardEntry> = match destination {
            Some(wanted) => state
                .by_destination
                .get(wanted)
                .into_iter()
                .flat_map(|slot| slot.forwards.iter().map(|running| running.entry.clone()))
                .collect(),
            None => state.iter_entries().cloned().collect(),
        };
        listed.sort_by_key(|entry| entry.id);
        assert!(listed.len() <= FORWARDS_MAX);
        listed
    }

    fn commit_locked(&self, state: &mut State) -> ForwardsSnapshot {
        let revision = ForwardsRevision::next(state.revision);
        state.revision = Some(revision);
        let forwards = snapshot_locked(state);
        let has_forwards = !state.by_destination.is_empty();
        self.active.store(has_forwards, Ordering::Release);
        ForwardsSnapshot::new(revision, forwards)
    }

    fn publish(&self, snapshot: ForwardsSnapshot) {
        self.publisher.publish(snapshot);
    }

    async fn tunnel_for(
        self: &Arc<Self>,
        destination: &Destination,
    ) -> Result<Arc<TunnelHandle>, String> {
        let mut acquired_gate = None;
        for _ in 0..TUNNEL_GATE_RETRIES_MAX {
            let tunnel_gate = {
                let state = locked(&self.state);
                let Some(slot) = state.by_destination.get(destination) else {
                    return Err(format!(
                        "{destination}: forward closed before tunnel opened"
                    ));
                };
                if let Some(existing) = slot.tunnel.as_ref()
                    && !existing.is_closed()
                {
                    return Ok(Arc::clone(existing));
                }
                Arc::clone(&slot.tunnel_gate)
            };
            let guard = tunnel_gate.clone().lock_owned().await;
            let matches_current_slot = {
                let state = locked(&self.state);
                let Some(slot) = state.by_destination.get(destination) else {
                    return Err(format!(
                        "{destination}: forward closed before tunnel opened"
                    ));
                };
                if let Some(existing) = slot.tunnel.as_ref()
                    && !existing.is_closed()
                {
                    return Ok(Arc::clone(existing));
                }
                Arc::ptr_eq(&slot.tunnel_gate, &tunnel_gate)
            };
            if matches_current_slot {
                acquired_gate = Some(guard);
                break;
            }
        }
        let Some(opening_tunnel) = acquired_gate else {
            return Err(format!(
                "{destination}: forward reopened too many times while opening tunnel"
            ));
        };
        let bridging = self
            .bridges
            .to(destination)
            .await
            .ok_or_else(|| format!("{destination} is not reached"))?;
        let permit = bridging
            .held
            .try_acquire_owned()
            .map_err(|_| format!("{destination}: bridge has no free stream slot for tunnel"))?;
        let mut daemon = bridging.daemon;
        let (to_remote, outgoing) = TunnelSender::<TunnelFromClient>::channel();
        let response = daemon
            .tunnel(outgoing)
            .await
            .map_err(|status| destination.said(&status))?;
        let incoming = response.into_inner();
        let connections = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let reset = Arc::new(Notify::new());
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let reader_connections = Arc::clone(&connections);
        let reader_closed = Arc::clone(&closed);
        let reader_reset = Arc::clone(&reset);
        let reader_to_remote = to_remote.clone();
        let manager = Arc::clone(self);
        let reader_destination = destination.clone();
        let reader = AbortOnDrop::new(tokio::spawn(async move {
            if ready_rx.await.is_err() {
                return;
            }
            let reason = drive_client_tunnel(
                &reader_destination,
                incoming,
                reader_connections,
                reader_to_remote,
                &reader_closed,
                &reader_reset,
            )
            .await;
            manager.drop_closed_tunnel(&reader_destination, &reader_closed, &reason);
        }));
        let handle = Arc::new(TunnelHandle {
            to_remote,
            connections,
            next_connection_id: AtomicU64::new(1),
            closed,
            reset,
            _reader: reader,
            _permit: permit,
        });
        let snapshot = {
            let mut state = locked(&self.state);
            let Some(slot) = state.by_destination.get_mut(destination) else {
                return Err(format!(
                    "{destination}: forward closed before tunnel opened"
                ));
            };
            if let Some(existing) = slot.tunnel.as_ref()
                && !existing.is_closed()
            {
                return Ok(Arc::clone(existing));
            }
            if !Arc::ptr_eq(
                &slot.tunnel_gate,
                tokio::sync::OwnedMutexGuard::mutex(&opening_tunnel),
            ) {
                return Err(format!(
                    "{destination}: forward replaced before tunnel opened"
                ));
            }
            if handle.is_closed() {
                return Err(format!("{destination}: tunnel stream closed before ready"));
            }
            if ready_tx.send(()).is_err() {
                return Err(format!("{destination}: tunnel reader exited before ready"));
            }
            assert!(
                slot.tunnel
                    .as_ref()
                    .is_none_or(|existing| existing.is_closed())
            );
            slot.tunnel = Some(Arc::clone(&handle));
            let mut restored = false;
            for running in slot.forwards.iter_mut() {
                if matches!(running.entry.health, ForwardHealth::Disconnected(_)) {
                    running.entry.health = ForwardHealth::Healthy;
                    restored = true;
                }
            }
            restored.then(|| self.commit_locked(&mut state))
        };
        if let Some(snapshot) = snapshot {
            self.publish(snapshot);
        }
        Ok(handle)
    }

    fn drop_closed_tunnel(
        &self,
        destination: &Destination,
        closed: &Arc<AtomicBool>,
        reason: &Said,
    ) {
        let snapshot = {
            let mut state = locked(&self.state);
            let Some(slot) = state.by_destination.get_mut(destination) else {
                return;
            };
            if !slot
                .tunnel
                .as_ref()
                .is_some_and(|handle| Arc::ptr_eq(&handle.closed, closed))
            {
                return;
            }
            slot.tunnel = None;
            let health = ForwardHealth::Disconnected(ForwardReason::clean(reason.as_str()));
            for running in slot.forwards.iter_mut() {
                running.entry.health = health.clone();
            }
            self.commit_locked(&mut state)
        };
        self.publish(snapshot);
    }

    fn update_proxy_health(
        &self,
        destination: &Destination,
        id: ForwardId,
        update: ProxyUpdate<'_>,
    ) {
        let snapshot = {
            let mut state = locked(&self.state);
            let Some(slot) = state.by_destination.get_mut(destination) else {
                return;
            };
            let result = match (&slot.tunnel, update) {
                (Some(current), ProxyUpdate::Connection(source, result))
                    if Arc::ptr_eq(current, source) && !current.is_closed() =>
                {
                    result
                }
                (None, ProxyUpdate::TunnelFailed(why)) => Err(why),
                _ => return,
            };
            let Some(running) = slot
                .forwards
                .iter_mut()
                .find(|running| running.entry.id == id)
            else {
                return;
            };
            if matches!(running.entry.health, ForwardHealth::Disconnected(_)) {
                return;
            }
            let health = match result {
                Ok(()) => ForwardHealth::Healthy,
                Err(why) => ForwardHealth::Error(ForwardReason::clean(why)),
            };
            if running.entry.health == health {
                return;
            }
            running.entry.health = health;
            self.commit_locked(&mut state)
        };
        self.publish(snapshot);
    }
}

fn matches_close_target(entry: &ForwardEntry, target: &CloseTarget) -> bool {
    match target {
        CloseTarget::Id(id) => entry.id == *id,
        CloseTarget::ByPort { destination, port } => {
            let destination_matches = destination
                .as_ref()
                .is_none_or(|wanted| *wanted == entry.destination);
            let port_matches = entry.local_port == *port || entry.remote_port == *port;
            destination_matches && port_matches
        }
        CloseTarget::All { destination } => destination
            .as_ref()
            .is_none_or(|wanted| *wanted == entry.destination),
    }
}

fn snapshot_locked(state: &State) -> Vec<ForwardEntry> {
    let mut entries: Vec<ForwardEntry> = state.iter_entries().cloned().collect();
    entries.sort_by_key(|entry| entry.id);
    assert!(entries.len() <= FORWARDS_MAX);
    entries
}

async fn bind_local(
    bind: BindAddress,
    remote_port: Port,
    explicit_local: Option<Port>,
) -> Result<TcpListener, OpenError> {
    if let Some(port) = explicit_local {
        let addr = SocketAddr::new(bind.ip(), port.get());
        return TcpListener::bind(addr)
            .await
            .map_err(|error| OpenError::BindFailed(format!("cannot bind {addr}: {error}")));
    }
    let preferred = SocketAddr::new(bind.ip(), remote_port.get());
    match TcpListener::bind(preferred).await {
        Ok(listener) => Ok(listener),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::AddrInUse | ErrorKind::PermissionDenied
            ) =>
        {
            let fallback = SocketAddr::new(bind.ip(), 0);
            TcpListener::bind(fallback)
                .await
                .map_err(|error| OpenError::BindFailed(format!("cannot bind {fallback}: {error}")))
        }
        Err(error) => Err(OpenError::BindFailed(format!(
            "cannot bind {preferred}: {error}"
        ))),
    }
}

struct AcceptLoopGuard {
    manager: Arc<Forwards>,
    id: ForwardId,
}

impl Drop for AcceptLoopGuard {
    fn drop(&mut self) {
        self.manager.remove_exited(self.id);
    }
}

async fn accept_loop(
    manager: Arc<Forwards>,
    id: ForwardId,
    listener: TcpListener,
    destination: Destination,
    remote_host: RemoteHost,
    remote_port: Port,
) {
    let _exit_guard = AcceptLoopGuard {
        manager: Arc::clone(&manager),
        id,
    };
    let mut active_connections: JoinSet<()> = JoinSet::new();
    loop {
        assert!(active_connections.len() <= TUNNEL_CONNECTIONS_MAX);
        tokio::select! {
            Some(joined) = active_connections.join_next(), if !active_connections.is_empty() => {
                check_task_join(&format!("{destination}:{remote_port}"), joined);
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(pair) => pair,
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::ConnectionAborted
                                | ErrorKind::ConnectionReset
                                | ErrorKind::Interrupted
                        ) =>
                    {
                        continue;
                    }
                    Err(error) => {
                        log::say(&format!(
                            "{destination}: port forward accept failed: {error}"
                        ));
                        return;
                    }
                };
                while let Some(joined) = active_connections.try_join_next() {
                    check_task_join(&format!("{destination}:{remote_port}"), joined);
                }
                if active_connections.len() >= TUNNEL_CONNECTIONS_MAX {
                    log::say(&format!(
                        "{destination}:{remote_port}: connection limit ({TUNNEL_CONNECTIONS_MAX}) reached"
                    ));
                    continue;
                }
                let manager = Arc::clone(&manager);
                let destination = destination.clone();
                let remote_host = remote_host.clone();
                active_connections.spawn(async move {
                    let tunnel = match manager.tunnel_for(&destination).await {
                        Ok(tunnel) => tunnel,
                        Err(why) => {
                            log::say(&format!("{destination}:{remote_port}: {why}"));
                            manager.update_proxy_health(&destination, id, ProxyUpdate::TunnelFailed(&why));
                            return;
                        }
                    };
                    if let Err(why) = proxy_local_connection(
                        &manager,
                        id,
                        &tunnel,
                        stream,
                        &destination,
                        &remote_host,
                        remote_port,
                    )
                    .await
                    {
                        log::say(&format!("{destination}:{remote_port}: {why}"));
                        manager.update_proxy_health(&destination, id, ProxyUpdate::Connection(&tunnel, Err(&why)));
                    }
                });
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseState {
    NeedsClose,
    Closed,
}

struct ClientConnectionGuard {
    connections: Arc<Mutex<HashMap<ConnectionId, ClientConnection>>>,
    to_remote: TunnelSender<TunnelFromClient>,
    tunnel_closed: Arc<AtomicBool>,
    tunnel_reset: Arc<Notify>,
    connection_id: ConnectionId,
    state: CloseState,
}

impl ClientConnectionGuard {
    fn mark_closed(&mut self) {
        self.state = CloseState::Closed;
    }
}

impl Drop for ClientConnectionGuard {
    fn drop(&mut self) {
        let removed = locked(&self.connections).remove(&self.connection_id);
        if self.state == CloseState::NeedsClose
            && removed.is_some()
            && let Err(ControlSendError::Full) = self
                .to_remote
                .try_send_control(client_close(self.connection_id))
        {
            log::say(&format!(
                "tunnel client control queue full while closing connection {}; resetting tunnel",
                self.connection_id
            ));
            self.tunnel_closed.store(true, Ordering::Release);
            self.tunnel_reset.notify_one();
        }
    }
}

fn allocate_connection_id(
    next_id: &AtomicU64,
    connections: &HashMap<ConnectionId, ClientConnection>,
) -> ConnectionId {
    assert!(connections.len() < TUNNEL_CONNECTIONS_MAX);
    let mut allocated = None;
    for _ in 0..=(TUNNEL_CONNECTIONS_MAX + 1) {
        let raw = next_id.fetch_add(1, Ordering::Relaxed);
        if let Some(non_zero) = NonZeroU64::new(raw) {
            let candidate = ConnectionId(non_zero);
            if !connections.contains_key(&candidate) {
                allocated = Some(candidate);
                break;
            }
        }
    }
    allocated.expect("at most TUNNEL_CONNECTIONS_MAX connection ids are in use")
}

async fn proxy_local_connection(
    manager: &Arc<Forwards>,
    id: ForwardId,
    tunnel: &Arc<TunnelHandle>,
    stream: TcpStream,
    destination: &Destination,
    remote_host: &RemoteHost,
    remote_port: Port,
) -> Result<(), String> {
    let (connection_id, opened_rx) = {
        let mut connections = locked(&tunnel.connections);
        if tunnel.is_closed() {
            return Err("tunnel closed before open".to_owned());
        }
        assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
        if connections.len() >= TUNNEL_CONNECTIONS_MAX {
            return Err(format!(
                "tunnel reached at most {TUNNEL_CONNECTIONS_MAX} concurrent connections"
            ));
        }
        let connection_id = allocate_connection_id(&tunnel.next_connection_id, &connections);
        let (opened_tx, opened_rx) = oneshot::channel();
        connections.insert(
            connection_id,
            ClientConnection::Opening { opened: opened_tx },
        );
        assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
        (connection_id, opened_rx)
    };
    let mut guard = ClientConnectionGuard {
        connections: Arc::clone(&tunnel.connections),
        to_remote: tunnel.to_remote.clone(),
        tunnel_closed: Arc::clone(&tunnel.closed),
        tunnel_reset: Arc::clone(&tunnel.reset),
        connection_id,
        state: CloseState::NeedsClose,
    };

    let open_frame = TunnelFromClient {
        frame: Some(ClientFrame::Open(tunnel_from_client::Open {
            conn_id: connection_id.get(),
            host: remote_host.to_api(),
            port: remote_port.to_api(),
        })),
    };
    if !tunnel.to_remote.send_control(open_frame).await {
        guard.mark_closed();
        return Err("tunnel stream closed before open".to_owned());
    }
    let ActiveClientHandles {
        from_remote,
        mut remote_close,
        send_window,
    } = match timeout(TUNNEL_OPEN_TIMEOUT, opened_rx).await {
        Ok(Ok(Ok(handles))) => handles,
        Ok(Ok(Err(why))) => {
            guard.mark_closed();
            return Err(why);
        }
        Ok(Err(_)) => {
            guard.mark_closed();
            return Err("tunnel closed before remote connected".to_owned());
        }
        Err(_) => return Err("remote connection timed out".to_owned()),
    };
    manager.update_proxy_health(destination, id, ProxyUpdate::Connection(tunnel, Ok(())));

    if let Err(error) = stream.set_nodelay(true) {
        log::say(&format!(
            "{destination}:{remote_port}: set_nodelay: {error}"
        ));
    }
    let (mut tcp_read, tcp_write) = stream.into_split();
    let to_remote = tunnel.to_remote.clone();
    let writer_context = format!("{destination}:{remote_port} writer");
    let mut write_task = TcpWriterPipeline {
        tcp_write,
        from_peer: from_remote,
        to_peer: to_remote.clone(),
        window_update: move |credit| client_window_update(connection_id, credit),
        shutdown_context: writer_context.clone(),
        write_error_prefix: "local write failed",
        shutdown_error_prefix: "local shutdown failed",
    }
    .spawn();

    let mut buffer = vec![0_u8; TUNNEL_CHUNK_BYTES];
    let loop_end = loop {
        assert!(guard.state == CloseState::NeedsClose);
        assert_eq!(buffer.len(), TUNNEL_CHUNK_BYTES);
        let permit = tokio::select! {
            closed = &mut remote_close => {
                guard.mark_closed();
                break match closed {
                    Ok(RemoteClose::Clean) => ClientReadLoopEnd::DrainAfterRemoteClose,
                    Ok(RemoteClose::Aborted(why)) => ClientReadLoopEnd::AbortWriter(Some(why)),
                    Err(_) => ClientReadLoopEnd::AbortWriter(None),
                };
            }
            joined = write_task.finished() => {
                match finish_client_writer(&writer_context, joined, &to_remote, connection_id).await {
                    ClientWriterOutcome::KeepReading => continue,
                    ClientWriterOutcome::Done => {
                        guard.mark_closed();
                        break ClientReadLoopEnd::Done;
                    }
                    ClientWriterOutcome::Failed(why) => {
                        guard.mark_closed();
                        break ClientReadLoopEnd::Failed(why);
                    }
                }
            }
            acquired = send_window.acquire() => {
                let Ok(permit) = acquired else {
                    break ClientReadLoopEnd::AbortWriter(None);
                };
                permit
            }
        };
        tokio::select! {
            closed = &mut remote_close => {
                drop(permit);
                guard.mark_closed();
                break match closed {
                    Ok(RemoteClose::Clean) => ClientReadLoopEnd::DrainAfterRemoteClose,
                    Ok(RemoteClose::Aborted(why)) => ClientReadLoopEnd::AbortWriter(Some(why)),
                    Err(_) => ClientReadLoopEnd::AbortWriter(None),
                };
            }
            joined = write_task.finished() => {
                drop(permit);
                match finish_client_writer(&writer_context, joined, &to_remote, connection_id).await {
                    ClientWriterOutcome::KeepReading => {}
                    ClientWriterOutcome::Done => {
                        guard.mark_closed();
                        break ClientReadLoopEnd::Done;
                    }
                    ClientWriterOutcome::Failed(why) => {
                        guard.mark_closed();
                        break ClientReadLoopEnd::Failed(why);
                    }
                }
            }
            result = tcp_read.read(&mut buffer) => {
                match result {
                    Ok(0) => {
                        drop(permit);
                        if !to_remote.send_data(client_half_close(connection_id)).await {
                            guard.mark_closed();
                            break ClientReadLoopEnd::AbortWriter(None);
                        }
                        break ClientReadLoopEnd::LocalHalfClosed;
                    }
                    Ok(read) => {
                        assert!(read > 0);
                        assert!(read <= TUNNEL_CHUNK_BYTES);
                        let frame = TunnelFromClient {
                            frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                                conn_id: connection_id.get(),
                                payload: buffer[..read].to_vec(),
                            })),
                        };
                        send_window.consume(permit);
                        if !to_remote.send_data(frame).await {
                            guard.mark_closed();
                            break ClientReadLoopEnd::AbortWriter(None);
                        }
                    }
                    Err(error) => {
                        drop(permit);
                        if !to_remote.send_control(client_close(connection_id)).await {
                            log::say(&format!(
                                "{destination}:{remote_port}: tunnel closed before reporting local read failure"
                            ));
                        }
                        guard.mark_closed();
                        break ClientReadLoopEnd::Failed(format!("local read failed: {error}"));
                    }
                }
            }
        }
    };
    match loop_end {
        ClientReadLoopEnd::Done => Ok(()),
        ClientReadLoopEnd::Failed(why) => {
            drop(write_task);
            Err(why)
        }
        ClientReadLoopEnd::AbortWriter(reason) => {
            drop(write_task);
            match reason {
                Some(why) => Err(why.into()),
                None => Ok(()),
            }
        }
        ClientReadLoopEnd::DrainAfterRemoteClose => {
            drain_after_remote_close(&writer_context, write_task).await
        }
        ClientReadLoopEnd::LocalHalfClosed => {
            if matches!(write_task, TcpWriterTask::Finished) {
                guard.mark_closed();
                return Ok(());
            }
            tokio::select! {
                closed = &mut remote_close => {
                    guard.mark_closed();
                    match closed {
                        Ok(RemoteClose::Clean) => {
                            drain_after_remote_close(&writer_context, write_task).await
                        }
                        Ok(RemoteClose::Aborted(why)) => {
                            drop(write_task);
                            Err(why.into())
                        }
                        Err(_) => {
                            drop(write_task);
                            Ok(())
                        }
                    }
                }
                joined = write_task.finished() => {
                    let outcome =
                        finish_client_writer(&writer_context, joined, &to_remote, connection_id)
                            .await;
                    guard.mark_closed();
                    match outcome {
                        ClientWriterOutcome::Failed(why) => Err(why),
                        ClientWriterOutcome::KeepReading | ClientWriterOutcome::Done => Ok(()),
                    }
                }
            }
        }
    }
}

async fn drain_after_remote_close(context: &str, write_task: TcpWriterTask) -> Result<(), String> {
    let Some(joined) = write_task.drain().await else {
        return Ok(());
    };
    match check_writer_join(context, joined) {
        TcpWriterEnd::PeerHalfClosed | TcpWriterEnd::PeerClosed => Ok(()),
        TcpWriterEnd::WriteFailed(why) => Err(why),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClientWriterOutcome {
    KeepReading,
    Done,
    Failed(String),
}

async fn finish_client_writer(
    context: &str,
    joined: Result<TcpWriterEnd, JoinError>,
    to_remote: &TunnelSender<TunnelFromClient>,
    connection_id: ConnectionId,
) -> ClientWriterOutcome {
    match check_writer_join(context, joined) {
        TcpWriterEnd::PeerHalfClosed => ClientWriterOutcome::KeepReading,
        TcpWriterEnd::PeerClosed => ClientWriterOutcome::Done,
        TcpWriterEnd::WriteFailed(why) => {
            if !to_remote.send_control(client_close(connection_id)).await {
                log::say(&format!(
                    "{context}: tunnel closed before reporting write failure"
                ));
            }
            ClientWriterOutcome::Failed(why)
        }
    }
}

enum ClientDataTarget {
    Send(mpsc::Sender<TcpWriterInput>),
    Invalid(&'static str),
    Missing,
}

enum ClientWindowTarget {
    Grant(Arc<SendWindow>),
    BeforeOpened,
    Missing,
}

fn said_reason(reason: impl Into<String>) -> Said {
    Said::new(reason.into()).expect("tunnel close reason is non-empty")
}

async fn drive_client_tunnel<S>(
    destination: &Destination,
    mut incoming: S,
    connections: Arc<Mutex<HashMap<ConnectionId, ClientConnection>>>,
    to_remote: TunnelSender<TunnelFromClient>,
    closed: &AtomicBool,
    reset: &Notify,
) -> Said
where
    S: Stream<Item = Result<TunnelFromServer, Status>> + Unpin,
{
    let exit_reason = loop {
        if closed.load(Ordering::Acquire) {
            break said_reason("tunnel closed");
        }
        let item = tokio::select! {
            biased;
            () = reset.notified() => break said_reason("tunnel reset"),
            next = incoming.next() => match next {
                Some(item) => item,
                None => break said_reason("tunnel stream closed"),
            },
        };
        let message = match item {
            Ok(message) => message,
            Err(status) => {
                let reason = destination.said(&status);
                log::say(&format!("{destination}: tunnel stream ended: {reason}"));
                break said_reason(reason);
            }
        };
        let frame = match parse_server_frame(message) {
            Ok(frame) => frame,
            Err(error) => {
                log::say(&format!(
                    "{destination}: invalid tunnel server frame: {}",
                    error.reason
                ));
                if let Some(connection_id) = error.connection_id
                    && !close_client_connection_nonblocking(
                        &connections,
                        &to_remote,
                        connection_id,
                        Some(said_reason(error.reason)),
                    )
                {
                    break said_reason("tunnel control queue full");
                }
                continue;
            }
        };
        match frame {
            ParsedServerFrame::Opened(connection_id) => {
                let mut guard = locked(&connections);
                assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                let Some(existing) = guard.remove(&connection_id) else {
                    drop(guard);
                    log::say(&format!(
                        "{destination}: closing unexpected Opened for tunnel connection {connection_id}"
                    ));
                    if !send_client_close_nonblocking(&to_remote, connection_id) {
                        break said_reason("tunnel control queue full");
                    }
                    continue;
                };
                match existing {
                    ClientConnection::Opening { opened } => {
                        let (input_tx, input_rx) = mpsc::channel(CONNECTION_CHANNEL_FRAMES_MAX);
                        let (close_tx, close_rx) = oneshot::channel();
                        let send_window = Arc::new(SendWindow::new());
                        guard.insert(
                            connection_id,
                            ClientConnection::Open {
                                input: input_tx,
                                remote_close: close_tx,
                                send_window: Arc::clone(&send_window),
                            },
                        );
                        assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                        drop(guard);
                        let delivered = opened.send(Ok(ActiveClientHandles {
                            from_remote: input_rx,
                            remote_close: close_rx,
                            send_window,
                        }));
                        if delivered.is_err() {
                            let keep_going = close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                connection_id,
                                Some(said_reason("client dropped before Opened")),
                            );
                            if !keep_going {
                                break said_reason("tunnel control queue full");
                            }
                        }
                    }
                    ClientConnection::Open { .. } | ClientConnection::RemoteHalfClosed { .. } => {
                        drop(guard);
                        log::say(&format!(
                            "{destination}: closing tunnel connection {connection_id} after duplicate Opened"
                        ));
                        existing.close(Some(said_reason("duplicate Opened frame")));
                        if !send_client_close_nonblocking(&to_remote, connection_id) {
                            break said_reason("tunnel control queue full");
                        }
                    }
                }
            }
            ParsedServerFrame::Data {
                connection_id,
                payload,
            } => {
                let target = {
                    let guard = locked(&connections);
                    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                    match guard.get(&connection_id) {
                        Some(ClientConnection::Open { input, .. }) => {
                            ClientDataTarget::Send(input.clone())
                        }
                        Some(ClientConnection::Opening { .. }) => {
                            ClientDataTarget::Invalid("received data before Opened")
                        }
                        Some(ClientConnection::RemoteHalfClosed { .. }) => {
                            ClientDataTarget::Invalid("received data after HalfClose")
                        }
                        None => ClientDataTarget::Missing,
                    }
                };
                match target {
                    ClientDataTarget::Invalid(reason) => {
                        log::say(&format!(
                            "{destination}: closing tunnel connection {connection_id}: {reason}"
                        ));
                        if !close_client_connection_nonblocking(
                            &connections,
                            &to_remote,
                            connection_id,
                            Some(said_reason(reason)),
                        ) {
                            break said_reason("tunnel control queue full");
                        }
                    }
                    ClientDataTarget::Send(sender) => {
                        match sender.try_send(TcpWriterInput::Data(payload)) {
                            Ok(()) => {}
                            Err(TrySendError::Full(_)) => {
                                log::say(&format!(
                                    "{destination}: closing tunnel connection {connection_id} after window overflow"
                                ));
                                if !close_client_connection_nonblocking(
                                    &connections,
                                    &to_remote,
                                    connection_id,
                                    Some(said_reason("tunnel receive window overflow")),
                                ) {
                                    break said_reason("tunnel control queue full");
                                }
                            }
                            Err(TrySendError::Closed(_)) => {
                                if !close_client_connection_nonblocking(
                                    &connections,
                                    &to_remote,
                                    connection_id,
                                    Some(said_reason("local connection writer closed")),
                                ) {
                                    break said_reason("tunnel control queue full");
                                }
                            }
                        }
                    }
                    ClientDataTarget::Missing => {}
                }
            }
            ParsedServerFrame::HalfClose(connection_id) => {
                let transition = {
                    let mut guard = locked(&connections);
                    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                    match guard.remove(&connection_id) {
                        Some(ClientConnection::Open {
                            input,
                            remote_close,
                            send_window,
                        }) => {
                            if input.try_send(TcpWriterInput::HalfClose).is_ok() {
                                guard.insert(
                                    connection_id,
                                    ClientConnection::RemoteHalfClosed {
                                        remote_close,
                                        send_window,
                                    },
                                );
                                Ok(())
                            } else {
                                drop(input);
                                let _ = remote_close.send(RemoteClose::Aborted(said_reason(
                                    "tunnel receive queue rejected HalfClose",
                                )));
                                Err("tunnel receive queue rejected HalfClose")
                            }
                        }
                        Some(opening @ ClientConnection::Opening { .. }) => {
                            opening.close(Some(said_reason("received half-close before Opened")));
                            Err("received half-close before Opened")
                        }
                        Some(half_closed @ ClientConnection::RemoteHalfClosed { .. }) => {
                            half_closed.close(Some(said_reason("received duplicate HalfClose")));
                            Err("received duplicate HalfClose")
                        }
                        None => Ok(()),
                    }
                };
                if let Err(reason) = transition {
                    log::say(&format!(
                        "{destination}: closing tunnel connection {connection_id}: {reason}"
                    ));
                    if !send_client_close_nonblocking(&to_remote, connection_id) {
                        break said_reason("tunnel control queue full");
                    }
                }
            }
            ParsedServerFrame::Close {
                connection_id,
                error,
            } => {
                let removed = {
                    let mut guard = locked(&connections);
                    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                    guard.remove(&connection_id)
                };
                if let Some(connection) = removed {
                    connection.close(error);
                }
            }
            ParsedServerFrame::WindowUpdate {
                connection_id,
                frames,
            } => {
                let target = {
                    let guard = locked(&connections);
                    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                    match guard.get(&connection_id) {
                        Some(
                            ClientConnection::Open { send_window, .. }
                            | ClientConnection::RemoteHalfClosed { send_window, .. },
                        ) => ClientWindowTarget::Grant(Arc::clone(send_window)),
                        Some(ClientConnection::Opening { .. }) => ClientWindowTarget::BeforeOpened,
                        None => ClientWindowTarget::Missing,
                    }
                };
                match target {
                    ClientWindowTarget::BeforeOpened => {
                        log::say(&format!(
                            "{destination}: closing tunnel connection {connection_id} after WindowUpdate before Opened"
                        ));
                        if !close_client_connection_nonblocking(
                            &connections,
                            &to_remote,
                            connection_id,
                            Some(said_reason("received window update before Opened")),
                        ) {
                            break said_reason("tunnel control queue full");
                        }
                    }
                    ClientWindowTarget::Grant(window) => {
                        if let Err(reason) = window.grant(frames) {
                            log::say(&format!(
                                "{destination}: closing tunnel connection {connection_id}: {reason}"
                            ));
                            if !close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                connection_id,
                                Some(said_reason(reason)),
                            ) {
                                break said_reason("tunnel control queue full");
                            }
                        }
                    }
                    ClientWindowTarget::Missing => {}
                }
            }
        }
    };
    closed.store(true, Ordering::Release);
    let mut guard = locked(&connections);
    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
    for (_, connection) in guard.drain() {
        connection.close(Some(said_reason("tunnel disconnected")));
    }
    assert_eq!(guard.len(), 0);
    exit_reason
}

#[must_use]
fn send_client_close_nonblocking(
    to_remote: &TunnelSender<TunnelFromClient>,
    connection_id: ConnectionId,
) -> bool {
    if matches!(
        to_remote.try_send_control(client_close(connection_id)),
        Err(ControlSendError::Full)
    ) {
        log::say(&format!(
            "tunnel client control queue full while closing connection {connection_id}; resetting tunnel"
        ));
        return false;
    }
    true
}

#[must_use]
fn close_client_connection_nonblocking(
    connections: &Mutex<HashMap<ConnectionId, ClientConnection>>,
    to_remote: &TunnelSender<TunnelFromClient>,
    connection_id: ConnectionId,
    error: Option<Said>,
) -> bool {
    if let Some(connection) = locked(connections).remove(&connection_id) {
        connection.close(error);
        return send_client_close_nonblocking(to_remote, connection_id);
    }
    true
}

pub fn serve_tunnel<S>(incoming: S) -> PrioritizedStream<Result<TunnelFromServer, Status>>
where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Send + Unpin + 'static,
{
    TunnelSender::channel_with_driver(|to_client| {
        AbortOnDrop::new(tokio::spawn(run_server_tunnel(incoming, to_client)))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConnGen(NonZeroU64);

impl ConnGen {
    fn next(counter: &mut u64) -> Self {
        *counter = counter
            .checked_add(1)
            .expect("tunnel generation never overflows u64");
        Self(NonZeroU64::new(*counter).expect("incremented generation is non-zero"))
    }
}

enum ServerConnection {
    Opening {
        generation: ConnGen,
        _dial_task: AbortOnDrop<()>,
    },
    Open {
        generation: ConnGen,
        to_tcp: mpsc::Sender<TcpWriterInput>,
        send_window: Arc<SendWindow>,
        _task: AbortOnDrop<()>,
    },
    ClientHalfClosed {
        generation: ConnGen,
        send_window: Arc<SendWindow>,
        _task: AbortOnDrop<()>,
    },
}

impl ServerConnection {
    const fn generation(&self) -> ConnGen {
        match self {
            ServerConnection::Opening { generation, .. }
            | ServerConnection::Open { generation, .. }
            | ServerConnection::ClientHalfClosed { generation, .. } => *generation,
        }
    }
}

enum ServerConnExit {
    AlreadyClosed,
    Failed(Said),
}

struct ServerConnExited {
    connection_id: ConnectionId,
    generation: ConnGen,
    exit: ServerConnExit,
}

struct DialOutcome {
    connection_id: ConnectionId,
    generation: ConnGen,
    host: RemoteHost,
    port: Port,
    result: Result<TcpStream, Said>,
}

async fn connect_remote(host: &RemoteHost, port: Port) -> std::io::Result<TcpStream> {
    match host {
        RemoteHost::Ip(dial) => TcpStream::connect(SocketAddr::new(dial.ip(), port.get())).await,
        RemoteHost::Name(name) => TcpStream::connect((name.as_str(), port.get())).await,
    }
}

async fn run_server_tunnel<S>(
    mut incoming: S,
    to_client: TunnelSender<Result<TunnelFromServer, Status>>,
) where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Unpin,
{
    let mut connections: HashMap<ConnectionId, ServerConnection> = HashMap::new();
    let mut next_gen: u64 = 0;
    let (dial_tx, mut dial_rx) = mpsc::channel::<DialOutcome>(TUNNEL_CONNECTIONS_MAX);
    let (exit_tx, mut exit_rx) = mpsc::channel::<ServerConnExited>(TUNNEL_CONNECTIONS_MAX);
    loop {
        assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
        tokio::select! {
            biased;
            Some(exited) = exit_rx.recv() => {
                if !handle_conn_exited(exited, &mut connections, &to_client) {
                    break;
                }
            }
            Some(dial) = dial_rx.recv() => {
                if !handle_dial_outcome(dial, &mut connections, &to_client, &exit_tx) {
                    break;
                }
            }
            item = incoming.next() => {
                let Some(item) = item else {
                    break;
                };
                if !handle_client_item(
                    item,
                    &mut connections,
                    &mut next_gen,
                    &to_client,
                    &dial_tx,
                ) {
                    break;
                }
            }
        }
    }
    connections.clear();
}

#[must_use]
fn handle_conn_exited(
    exited: ServerConnExited,
    connections: &mut HashMap<ConnectionId, ServerConnection>,
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
) -> bool {
    let matches_current = connections
        .get(&exited.connection_id)
        .is_some_and(|connection| connection.generation() == exited.generation);
    if !matches_current {
        return true;
    }
    connections.remove(&exited.connection_id);
    match exited.exit {
        ServerConnExit::AlreadyClosed => true,
        ServerConnExit::Failed(why) => {
            send_server_close_nonblocking(to_client, exited.connection_id, Some(why))
        }
    }
}

#[must_use]
fn handle_dial_outcome(
    dial: DialOutcome,
    connections: &mut HashMap<ConnectionId, ServerConnection>,
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
    exit_tx: &mpsc::Sender<ServerConnExited>,
) -> bool {
    let DialOutcome {
        connection_id,
        generation,
        host,
        port,
        result,
    } = dial;
    let Some(ServerConnection::Opening {
        generation: expected,
        ..
    }) = connections.get(&connection_id)
    else {
        return true;
    };
    if *expected != generation {
        return true;
    }
    let stream = match result {
        Ok(stream) => stream,
        Err(why) => {
            connections.remove(&connection_id);
            return send_server_close_nonblocking(to_client, connection_id, Some(why));
        }
    };
    if let Err(error) = stream.set_nodelay(true) {
        log::say(&format!(
            "tunnel server {}: set_nodelay: {error}",
            host.format_endpoint(port)
        ));
    }
    let opened = TunnelFromServer {
        frame: Some(ServerFrame::Opened(tunnel_from_server::Opened {
            conn_id: connection_id.get(),
        })),
    };
    if let Err(error) = to_client.try_send_control(Ok(opened)) {
        connections.remove(&connection_id);
        if error == ControlSendError::Full {
            log::say(&format!(
                "tunnel server control queue full while opening connection {connection_id}; resetting tunnel"
            ));
        }
        return false;
    }
    let (to_tcp, from_client) = mpsc::channel(CONNECTION_CHANNEL_FRAMES_MAX);
    let send_window = Arc::new(SendWindow::new());
    let exit_tx = exit_tx.clone();
    let to_client_for_conn = to_client.clone();
    let conn_window = Arc::clone(&send_window);
    let task = AbortOnDrop::new(tokio::spawn(async move {
        let exit = run_server_open_connection(
            connection_id,
            host,
            port,
            stream,
            from_client,
            to_client_for_conn,
            conn_window,
        )
        .await;
        let _ = exit_tx
            .send(ServerConnExited {
                connection_id,
                generation,
                exit,
            })
            .await;
    }));
    connections.insert(
        connection_id,
        ServerConnection::Open {
            generation,
            to_tcp,
            send_window,
            _task: task,
        },
    );
    assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
    true
}

#[must_use]
fn handle_client_item(
    item: Result<TunnelFromClient, Status>,
    connections: &mut HashMap<ConnectionId, ServerConnection>,
    next_gen: &mut u64,
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
    dial_tx: &mpsc::Sender<DialOutcome>,
) -> bool {
    assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
    let message = match item {
        Ok(message) => message,
        Err(status) => {
            log::say(&format!("tunnel server stream error: {status}"));
            return false;
        }
    };
    let frame = match parse_client_frame(message) {
        Ok(frame) => frame,
        Err(error) => {
            log::say(&format!("tunnel server invalid frame: {}", error.reason));
            if let Some(connection_id) = error.connection_id {
                connections.remove(&connection_id);
                if !send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason(error.reason)),
                ) {
                    return false;
                }
            }
            return true;
        }
    };
    match frame {
        ParsedClientFrame::Open {
            connection_id,
            host,
            port,
        } => {
            if connections.contains_key(&connection_id) {
                log::say(&format!(
                    "tunnel server closing duplicate Open for connection {connection_id}"
                ));
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason("duplicate Open for active connection")),
                );
            }
            if connections.len() >= TUNNEL_CONNECTIONS_MAX {
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason(format!(
                        "too many concurrent tunnel connections ({TUNNEL_CONNECTIONS_MAX})"
                    ))),
                );
            }
            let generation = ConnGen::next(next_gen);
            let dial_tx = dial_tx.clone();
            let dial_task = AbortOnDrop::new(tokio::spawn(async move {
                let connected = timeout(TUNNEL_CONNECT_TIMEOUT, connect_remote(&host, port)).await;
                let result = match connected {
                    Ok(Ok(stream)) => Ok(stream),
                    Ok(Err(error)) => Err(said_reason(format!(
                        "{}: {error}",
                        host.format_endpoint(port)
                    ))),
                    Err(_) => Err(said_reason(format!(
                        "{}: connection timed out",
                        host.format_endpoint(port)
                    ))),
                };
                let _ = dial_tx
                    .send(DialOutcome {
                        connection_id,
                        generation,
                        host,
                        port,
                        result,
                    })
                    .await;
            }));
            connections.insert(
                connection_id,
                ServerConnection::Opening {
                    generation,
                    _dial_task: dial_task,
                },
            );
            assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
        }
        ParsedClientFrame::Data {
            connection_id,
            payload,
        } => match connections.get(&connection_id) {
            Some(ServerConnection::Open { to_tcp, .. }) => {
                match to_tcp.try_send(TcpWriterInput::Data(payload)) {
                    Ok(()) | Err(TrySendError::Closed(_)) => {}
                    Err(TrySendError::Full(_)) => {
                        connections.remove(&connection_id);
                        return send_server_close_nonblocking(
                            to_client,
                            connection_id,
                            Some(said_reason("tunnel receive window overflow")),
                        );
                    }
                }
            }
            Some(ServerConnection::Opening { .. }) => {
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason("received data before Opened")),
                );
            }
            Some(ServerConnection::ClientHalfClosed { .. }) => {
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason("received data after HalfClose")),
                );
            }
            None => {}
        },
        ParsedClientFrame::HalfClose(connection_id) => match connections.remove(&connection_id) {
            Some(ServerConnection::Open {
                generation,
                to_tcp,
                send_window,
                _task: task,
            }) => {
                let _ = to_tcp.try_send(TcpWriterInput::HalfClose);
                connections.insert(
                    connection_id,
                    ServerConnection::ClientHalfClosed {
                        generation,
                        send_window,
                        _task: task,
                    },
                );
            }
            Some(ServerConnection::Opening { .. }) => {
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason("received half-close before Opened")),
                );
            }
            Some(ServerConnection::ClientHalfClosed { .. }) => {
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason("received duplicate HalfClose")),
                );
            }
            None => {}
        },
        ParsedClientFrame::Close(connection_id) => {
            connections.remove(&connection_id);
        }
        ParsedClientFrame::WindowUpdate {
            connection_id,
            frames,
        } => match connections.get(&connection_id) {
            Some(
                ServerConnection::Open { send_window, .. }
                | ServerConnection::ClientHalfClosed { send_window, .. },
            ) => {
                if let Err(reason) = send_window.grant(frames) {
                    log::say(&format!(
                        "tunnel server closing connection {connection_id}: {reason}"
                    ));
                    connections.remove(&connection_id);
                    return send_server_close_nonblocking(
                        to_client,
                        connection_id,
                        Some(said_reason(reason)),
                    );
                }
            }
            Some(ServerConnection::Opening { .. }) => {
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(said_reason("received window update before Opened")),
                );
            }
            None => {}
        },
    }
    true
}

#[must_use]
fn send_server_close_nonblocking(
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
    connection_id: ConnectionId,
    error: Option<Said>,
) -> bool {
    if matches!(
        to_client.try_send_control(Ok(server_close(connection_id, error))),
        Err(ControlSendError::Full)
    ) {
        log::say(&format!(
            "tunnel server control queue full while closing connection {connection_id}; resetting tunnel"
        ));
        return false;
    }
    true
}

async fn run_server_open_connection(
    connection_id: ConnectionId,
    host: RemoteHost,
    port: Port,
    stream: TcpStream,
    from_client: mpsc::Receiver<TcpWriterInput>,
    to_client: TunnelSender<Result<TunnelFromServer, Status>>,
    send_window: Arc<SendWindow>,
) -> ServerConnExit {
    let (mut tcp_read, tcp_write) = stream.into_split();
    let writer_context = format!("tunnel server {} writer", host.format_endpoint(port));
    let mut writer = TcpWriterPipeline {
        tcp_write,
        from_peer: from_client,
        to_peer: to_client.clone(),
        window_update: move |credit| Ok(server_window_update(connection_id, credit)),
        shutdown_context: writer_context.clone(),
        write_error_prefix: "write failed",
        shutdown_error_prefix: "shutdown failed",
    }
    .spawn();

    let mut buffer = vec![0_u8; TUNNEL_CHUNK_BYTES];
    loop {
        assert_eq!(buffer.len(), TUNNEL_CHUNK_BYTES);
        let permit = tokio::select! {
            joined = writer.finished() => {
                match classify_server_writer(&writer_context, joined, &host, port) {
                    ServerWriterOutcome::KeepReading => continue,
                    ServerWriterOutcome::Stop(exit) => return exit,
                }
            }
            acquired = send_window.acquire() => {
                let Ok(permit) = acquired else {
                    writer.abort();
                    return ServerConnExit::AlreadyClosed;
                };
                permit
            }
        };
        tokio::select! {
            joined = writer.finished() => {
                drop(permit);
                match classify_server_writer(&writer_context, joined, &host, port) {
                    ServerWriterOutcome::KeepReading => {}
                    ServerWriterOutcome::Stop(exit) => return exit,
                }
            }
            result = tcp_read.read(&mut buffer) => {
                match result {
                    Ok(0) => {
                        drop(permit);
                        if !to_client.send_data(Ok(server_half_close(connection_id))).await {
                            writer.abort();
                            return ServerConnExit::AlreadyClosed;
                        }
                        break;
                    }
                    Ok(read) => {
                        assert!(read > 0);
                        assert!(read <= TUNNEL_CHUNK_BYTES);
                        let frame = TunnelFromServer {
                            frame: Some(ServerFrame::Data(tunnel_from_server::Data {
                                conn_id: connection_id.get(),
                                payload: buffer[..read].to_vec(),
                            })),
                        };
                        send_window.consume(permit);
                        if !to_client.send_data(Ok(frame)).await {
                            writer.abort();
                            return ServerConnExit::AlreadyClosed;
                        }
                    }
                    Err(error) => {
                        drop(permit);
                        writer.abort();
                        return ServerConnExit::Failed(said_reason(error.to_string()));
                    }
                }
            }
        }
    }
    if let Some(joined) = writer.drain().await
        && let ServerWriterOutcome::Stop(exit) =
            classify_server_writer(&writer_context, joined, &host, port)
    {
        return exit;
    }
    if !to_client
        .send_data(Ok(server_close(connection_id, None)))
        .await
    {
        log::say(&format!(
            "{writer_context}: tunnel closed before final Close frame"
        ));
    }
    ServerConnExit::AlreadyClosed
}

enum ServerWriterOutcome {
    KeepReading,
    Stop(ServerConnExit),
}

fn classify_server_writer(
    context: &str,
    joined: Result<TcpWriterEnd, JoinError>,
    host: &RemoteHost,
    port: Port,
) -> ServerWriterOutcome {
    match check_writer_join(context, joined) {
        TcpWriterEnd::PeerHalfClosed => ServerWriterOutcome::KeepReading,
        TcpWriterEnd::PeerClosed => ServerWriterOutcome::Stop(ServerConnExit::AlreadyClosed),
        TcpWriterEnd::WriteFailed(why) => ServerWriterOutcome::Stop(ServerConnExit::Failed(
            said_reason(format!("{}: {why}", host.format_endpoint(port))),
        )),
    }
}

fn check_task_join(context: &str, joined: Result<(), JoinError>) {
    if let Err(error) = joined {
        assert!(!error.is_panic(), "{context}: task panicked: {error}");
    }
}

fn check_writer_join(context: &str, joined: Result<TcpWriterEnd, JoinError>) -> TcpWriterEnd {
    match joined {
        Ok(end) => end,
        Err(error) => {
            assert!(!error.is_panic(), "{context}: task panicked: {error}");
            TcpWriterEnd::PeerClosed
        }
    }
}

fn client_half_close(connection_id: ConnectionId) -> TunnelFromClient {
    TunnelFromClient {
        frame: Some(ClientFrame::HalfClose(tunnel_from_client::HalfClose {
            conn_id: connection_id.get(),
        })),
    }
}

fn client_close(connection_id: ConnectionId) -> TunnelFromClient {
    TunnelFromClient {
        frame: Some(ClientFrame::Close(tunnel_from_client::Close {
            conn_id: connection_id.get(),
        })),
    }
}

fn client_window_update(connection_id: ConnectionId, frames: WindowCredit) -> TunnelFromClient {
    TunnelFromClient {
        frame: Some(ClientFrame::WindowUpdate(
            tunnel_from_client::WindowUpdate {
                conn_id: connection_id.get(),
                frames: frames.to_api(),
            },
        )),
    }
}

fn server_half_close(connection_id: ConnectionId) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::HalfClose(tunnel_from_server::HalfClose {
            conn_id: connection_id.get(),
        })),
    }
}

fn server_close(connection_id: ConnectionId, error: Option<Said>) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::Close(tunnel_from_server::Close {
            conn_id: connection_id.get(),
            error: error.map(String::from),
        })),
    }
}

fn server_window_update(connection_id: ConnectionId, frames: WindowCredit) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::WindowUpdate(
            tunnel_from_server::WindowUpdate {
                conn_id: connection_id.get(),
                frames: frames.to_api(),
            },
        )),
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::net::TcpListener;
    use tokio_stream::wrappers::ReceiverStream;

    use super::*;

    #[tokio::test]
    async fn server_tunnel_proxies_tcp_echo_end_to_end() {
        let echo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = echo.accept().await {
                let mut buffer = [0_u8; 64];
                if let Ok(read) = stream.read(&mut buffer).await {
                    let _ = stream.write_all(&buffer[..read]).await;
                }
            }
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(16);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 1,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let first = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            first.frame,
            Some(ServerFrame::Opened(tunnel_from_server::Opened {
                conn_id: 1
            }))
        ));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                    conn_id: 1,
                    payload: b"hello lune".to_vec(),
                })),
            }))
            .await
            .unwrap();
        let conn1 = ConnectionId::of_api(1).unwrap();
        client_tx.send(Ok(client_half_close(conn1))).await.unwrap();

        let mut received = Vec::new();
        while let Some(Ok(message)) = server_stream.next().await {
            match message.frame {
                Some(ServerFrame::Data(data)) => received.extend_from_slice(&data.payload),
                Some(ServerFrame::HalfClose(_) | ServerFrame::Close(_)) => break,
                _ => {}
            }
        }
        assert_eq!(received, b"hello lune");
    }

    #[tokio::test]
    async fn server_tunnel_rejects_oversized_payload_and_streams_past_initial_window() {
        let sink = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = sink.local_addr().unwrap().port();
        let total_frames = TUNNEL_PENDING_FRAMES_MAX + TUNNEL_WINDOW_REFILL_FRAMES * 2;
        let payload_len = total_frames * TUNNEL_CHUNK_BYTES;
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = sink.accept().await {
                tokio::spawn(async move {
                    let mut read_total = 0usize;
                    let mut scratch = vec![0_u8; TUNNEL_CHUNK_BYTES];
                    while let Ok(read) = stream.read(&mut scratch).await {
                        if read == 0 {
                            break;
                        }
                        read_total += read;
                    }
                    let _ = stream.write_all(&read_total.to_le_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(64);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 1,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let first = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(first.frame, Some(ServerFrame::Opened(_))));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                    conn_id: 1,
                    payload: vec![0_u8; TUNNEL_CHUNK_BYTES + 1],
                })),
            }))
            .await
            .unwrap();
        let rejected = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            rejected.frame,
            Some(ServerFrame::Close(tunnel_from_server::Close {
                conn_id: 1,
                error: Some(_)
            }))
        ));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 2,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let opened = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(opened.frame, Some(ServerFrame::Opened(_))));

        let chunk = vec![0x5A_u8; TUNNEL_CHUNK_BYTES];
        let mut credits = TUNNEL_PENDING_FRAMES_MAX;
        let mut sent = 0usize;
        let mut reply = Vec::new();
        while sent < total_frames {
            while credits == 0 {
                let message = server_stream.next().await.unwrap().unwrap();
                match message.frame {
                    Some(ServerFrame::WindowUpdate(update)) => {
                        assert_eq!(update.conn_id, 2);
                        credits += usize::try_from(update.frames).unwrap();
                    }
                    other => panic!("unexpected frame while waiting for credit: {other:?}"),
                }
            }
            client_tx
                .send(Ok(TunnelFromClient {
                    frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                        conn_id: 2,
                        payload: chunk.clone(),
                    })),
                }))
                .await
                .unwrap();
            credits -= 1;
            sent += 1;
        }
        let conn2 = ConnectionId::of_api(2).unwrap();
        client_tx.send(Ok(client_half_close(conn2))).await.unwrap();
        while let Some(Ok(message)) = server_stream.next().await {
            match message.frame {
                Some(ServerFrame::Data(data)) => reply.extend_from_slice(&data.payload),
                Some(ServerFrame::HalfClose(_) | ServerFrame::Close(_)) => break,
                Some(ServerFrame::WindowUpdate(_)) => {}
                other => panic!("unexpected frame: {other:?}"),
            }
        }
        assert_eq!(reply, payload_len.to_le_bytes());
    }

    #[tokio::test]
    async fn bind_local_falls_back_when_preferred_port_is_busy() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let busy_port = Port::new(occupied.local_addr().unwrap().port()).unwrap();

        let listener = bind_local(BindAddress::localhost(), busy_port, None)
            .await
            .expect("falls back to ephemeral port");
        let bound_port = listener.local_addr().unwrap().port();
        assert_ne!(bound_port, busy_port.get());

        let explicit = bind_local(BindAddress::localhost(), busy_port, Some(busy_port)).await;
        assert!(explicit.is_err());
    }

    #[tokio::test]
    async fn prioritized_stream_drains_control_close_ahead_of_saturated_data_queue() {
        let (sender, mut stream) = TunnelSender::<u32>::channel();
        for n in 0..TUNNEL_OUTGOING_FRAMES_MAX {
            assert!(sender.send_data(u32::try_from(n).unwrap()).await);
        }
        assert_eq!(sender.try_send_control(999_999), Ok(()));
        assert_eq!(stream.next().await, Some(999_999));
        assert_eq!(stream.next().await, Some(0));
    }

    #[test]
    fn forward_entry_parse_api_validates_id_destination_ports_and_terminal() {
        let valid = ActiveForward {
            id: 4,
            destination: "vps".to_owned(),
            bind_address: "127.0.0.1".to_owned(),
            local_port: 3000,
            remote_host: "127.0.0.1".to_owned(),
            remote_port: 3000,
            process_name: Some("node".to_owned()),
            terminal: None,
            health: None,
            error: None,
        };
        let parsed = ForwardEntry::parse_api(&valid).unwrap();
        assert_eq!(parsed.url().as_str(), "http://localhost:3000");
        assert_eq!(parsed.remote_label(), ":3000");

        let zero_port = ActiveForward {
            local_port: 0,
            ..valid.clone()
        };
        assert!(ForwardEntry::parse_api(&zero_port).is_err());

        let zero_id = ActiveForward {
            id: 0,
            ..valid.clone()
        };
        assert!(ForwardEntry::parse_api(&zero_id).is_err());

        let empty_label = ActiveForward {
            process_name: Some(String::new()),
            ..valid.clone()
        };
        assert!(ForwardEntry::parse_api(&empty_label).is_err());

        let bad_terminal = ActiveForward {
            terminal: Some(crate::api::TerminalKey {
                id: 0,
                made_at: None,
            }),
            ..valid
        };
        assert!(ForwardEntry::parse_api(&bad_terminal).is_err());
    }

    #[test]
    fn parse_tunnel_frames_rejects_empty_zero_id_and_invalid_window() {
        assert!(parse_client_frame(TunnelFromClient { frame: None }).is_err());
        assert!(parse_server_frame(TunnelFromServer { frame: None }).is_err());

        let client_zero_id = parse_client_frame(TunnelFromClient {
            frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                conn_id: 0,
                payload: Vec::new(),
            })),
        })
        .err()
        .unwrap();
        assert_eq!(client_zero_id.connection_id, None);

        let server_zero_id = parse_server_frame(TunnelFromServer {
            frame: Some(ServerFrame::Data(tunnel_from_server::Data {
                conn_id: 0,
                payload: Vec::new(),
            })),
        })
        .err()
        .unwrap();
        assert_eq!(server_zero_id.connection_id, None);

        let server_window_err = parse_server_frame(TunnelFromServer {
            frame: Some(ServerFrame::WindowUpdate(
                tunnel_from_server::WindowUpdate {
                    conn_id: 7,
                    frames: 0,
                },
            )),
        })
        .err()
        .unwrap();
        assert_eq!(
            server_window_err.connection_id,
            Some(ConnectionId::of_api(7).unwrap())
        );

        let client_window_err = parse_client_frame(TunnelFromClient {
            frame: Some(ClientFrame::WindowUpdate(
                tunnel_from_client::WindowUpdate {
                    conn_id: 7,
                    frames: 0,
                },
            )),
        })
        .err()
        .unwrap();
        assert_eq!(
            client_window_err.connection_id,
            Some(ConnectionId::of_api(7).unwrap())
        );

        let empty_close_err = parse_server_frame(TunnelFromServer {
            frame: Some(ServerFrame::Close(tunnel_from_server::Close {
                conn_id: 9,
                error: Some(String::new()),
            })),
        })
        .err()
        .unwrap();
        assert_eq!(
            empty_close_err.connection_id,
            Some(ConnectionId::of_api(9).unwrap())
        );

        let client_empty_data = parse_client_frame(TunnelFromClient {
            frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                conn_id: 3,
                payload: Vec::new(),
            })),
        })
        .err()
        .unwrap();
        assert_eq!(
            client_empty_data.connection_id,
            Some(ConnectionId::of_api(3).unwrap())
        );

        let server_empty_data = parse_server_frame(TunnelFromServer {
            frame: Some(ServerFrame::Data(tunnel_from_server::Data {
                conn_id: 3,
                payload: Vec::new(),
            })),
        })
        .err()
        .unwrap();
        assert_eq!(
            server_empty_data.connection_id,
            Some(ConnectionId::of_api(3).unwrap())
        );
    }

    #[tokio::test]
    async fn server_tunnel_closes_duplicate_open_for_active_connection() {
        let hold = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = hold.local_addr().unwrap().port();
        let _acceptor = tokio::spawn(async move {
            let mut kept = Vec::new();
            while let Ok((stream, _)) = hold.accept().await {
                kept.push(stream);
            }
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(16);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        let open = || {
            Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 1,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            })
        };
        client_tx.send(open()).await.unwrap();
        let opened = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(opened.frame, Some(ServerFrame::Opened(_))));

        client_tx.send(open()).await.unwrap();
        let closed = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            closed.frame,
            Some(ServerFrame::Close(tunnel_from_server::Close {
                conn_id: 1,
                error: Some(_)
            }))
        ));
    }

    #[tokio::test]
    async fn accept_loop_exit_guard_removes_dead_forward_and_clears_active_flag() {
        let (core_tx, core_rx) = std::sync::mpsc::sync_channel(8);
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(bridges, core_tx, Arc::clone(&active)));

        let OpenedForward {
            entry,
            already_open,
        } = forwards
            .open(OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(!already_open);
        assert!(active.load(Ordering::Acquire));

        let first = core_rx.recv().unwrap();
        let CoreCommand::Forwards(snap1) = first else {
            panic!("expected forwards snapshot");
        };
        assert_eq!(snap1.revision(), ForwardsRevision::new(1).unwrap());
        assert_eq!(snap1.into_forwards().len(), 1);

        forwards.remove_exited(entry.id);
        assert!(!active.load(Ordering::Acquire));
        assert_eq!(forwards.list(None).len(), 0);

        let second = core_rx.recv().unwrap();
        let CoreCommand::Forwards(snap2) = second else {
            panic!("expected forwards snapshot");
        };
        assert_eq!(snap2.revision(), ForwardsRevision::new(2).unwrap());
        assert_eq!(snap2.into_forwards().len(), 0);
    }

    #[tokio::test]
    async fn server_tunnel_keeps_half_closed_connection_alive_when_another_opens() {
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = backend.local_addr().unwrap().port();
        let (eof_tx, eof_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let backend_task = tokio::spawn(async move {
            let (mut first, _) = backend.accept().await.unwrap();
            let mut request = Vec::new();
            first.read_to_end(&mut request).await.unwrap();
            assert_eq!(request, b"req1");
            let _ = eof_tx.send(());
            let (second, _) = backend.accept().await.unwrap();
            let _ = release_rx.await;
            first.write_all(b"resp1").await.unwrap();
            let _ = first.shutdown().await;
            drop(second);
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(16);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 1,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let opened1 = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            opened1.frame,
            Some(ServerFrame::Opened(tunnel_from_server::Opened {
                conn_id: 1
            }))
        ));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                    conn_id: 1,
                    payload: b"req1".to_vec(),
                })),
            }))
            .await
            .unwrap();
        let conn1 = ConnectionId::of_api(1).unwrap();
        client_tx.send(Ok(client_half_close(conn1))).await.unwrap();
        eof_rx.await.unwrap();

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 2,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let opened2 = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            opened2.frame,
            Some(ServerFrame::Opened(tunnel_from_server::Opened {
                conn_id: 2
            }))
        ));

        let _ = release_tx.send(());

        let mut received = Vec::new();
        let mut saw_close1 = false;
        while let Some(Ok(message)) = server_stream.next().await {
            match message.frame {
                Some(ServerFrame::Data(data)) if data.conn_id == 1 => {
                    received.extend_from_slice(&data.payload);
                }
                Some(ServerFrame::Close(closed)) if closed.conn_id == 1 => {
                    assert_eq!(closed.error, None);
                    saw_close1 = true;
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(received, b"resp1");
        assert!(saw_close1);
        backend_task.await.unwrap();
    }

    #[tokio::test]
    async fn server_tunnel_closes_connection_on_unsolicited_window_update_without_panicking() {
        let window = SendWindow::new();
        let permit = window.acquire().await.unwrap();
        assert!(window.grant(WindowCredit::of_api(1).unwrap()).is_err());
        drop(permit);
        assert!(window.grant(WindowCredit::of_api(1).unwrap()).is_err());

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _acceptor = tokio::spawn(async move {
            let mut kept = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                kept.push(stream);
            }
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(16);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 1,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let opened = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(opened.frame, Some(ServerFrame::Opened(_))));

        let conn1 = ConnectionId::of_api(1).unwrap();
        client_tx
            .send(Ok(client_window_update(
                conn1,
                WindowCredit::of_api(1).unwrap(),
            )))
            .await
            .unwrap();
        let closed = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            closed.frame,
            Some(ServerFrame::Close(tunnel_from_server::Close {
                conn_id: 1,
                error: Some(_)
            }))
        ));
    }

    #[tokio::test]
    async fn drive_client_tunnel_sends_close_for_unexpected_opened() {
        let (server_tx, server_rx) = mpsc::channel::<Result<TunnelFromServer, Status>>(4);
        let (to_remote, mut outgoing) = TunnelSender::<TunnelFromClient>::channel();
        let connections = Arc::new(Mutex::new(HashMap::new()));
        let destination: Destination = "vps".parse().unwrap();

        let closed = AtomicBool::new(false);
        let reset = Notify::new();
        let driver = tokio::spawn(async move {
            let reason = drive_client_tunnel(
                &destination,
                ReceiverStream::new(server_rx),
                connections,
                to_remote,
                &closed,
                &reset,
            )
            .await;
            assert!(closed.load(Ordering::Acquire));
            assert_eq!(reason.as_str(), "tunnel stream closed");
        });

        server_tx
            .send(Ok(TunnelFromServer {
                frame: Some(ServerFrame::Opened(tunnel_from_server::Opened {
                    conn_id: 42,
                })),
            }))
            .await
            .unwrap();
        let sent = outgoing.next().await.unwrap();
        assert!(matches!(
            sent.frame,
            Some(ClientFrame::Close(tunnel_from_client::Close {
                conn_id: 42
            }))
        ));

        drop(server_tx);
        driver.await.unwrap();
    }

    #[tokio::test]
    async fn accept_loop_handles_burst_past_connection_limit_without_panicking() {
        let (core_tx, _core_rx) = std::sync::mpsc::sync_channel(16);
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(bridges, core_tx, Arc::clone(&active)));

        let OpenedForward { entry, .. } = forwards
            .open(OpenSpec {
                destination,
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();

        let mut clients = JoinSet::new();
        for _ in 0..(TUNNEL_CONNECTIONS_MAX + 32) {
            let local_port = entry.local_port.get();
            clients.spawn(async move {
                let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port)).await;
            });
        }
        while let Some(joined) = clients.join_next().await {
            joined.unwrap();
        }

        assert_eq!(forwards.list(None).len(), 1);
        assert!(active.load(Ordering::Acquire));
        assert_eq!(forwards.close(&CloseTarget::Id(entry.id)), 1);
    }

    #[tokio::test]
    async fn server_tunnel_reports_write_failure_after_backend_half_close() {
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = backend.local_addr().unwrap().port();
        let backend_task = tokio::spawn(async move {
            let (stream, _) = backend.accept().await.unwrap();
            drop(stream);
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(32);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                    conn_id: 1,
                    host: "127.0.0.1".to_owned(),
                    port: u32::from(port),
                })),
            }))
            .await
            .unwrap();
        let opened = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(opened.frame, Some(ServerFrame::Opened(_))));
        let half_closed = server_stream.next().await.unwrap().unwrap();
        assert!(matches!(half_closed.frame, Some(ServerFrame::HalfClose(_))));
        backend_task.await.unwrap();

        let feeder = tokio::spawn(async move {
            for _ in 0..TUNNEL_PENDING_FRAMES_MAX {
                if client_tx
                    .send(Ok(TunnelFromClient {
                        frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                            conn_id: 1,
                            payload: vec![0xAB_u8; TUNNEL_CHUNK_BYTES],
                        })),
                    }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            client_tx
        });
        let mut close_error = None;
        while let Some(Ok(message)) = server_stream.next().await {
            if let Some(ServerFrame::Close(closed)) = message.frame {
                close_error = Some(closed.error);
                break;
            }
        }
        let _keep_tx = feeder.await.unwrap();
        assert!(
            close_error
                .flatten()
                .as_deref()
                .is_some_and(|message| message.contains("write failed")),
            "expected write failure close error"
        );
    }

    #[tokio::test]
    async fn server_tunnel_rejects_data_and_duplicate_half_close_after_half_close() {
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = backend.local_addr().unwrap().port();
        let _acceptor = tokio::spawn(async move {
            let mut kept = Vec::new();
            while let Ok((stream, _)) = backend.accept().await {
                kept.push(stream);
            }
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(16);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        for (conn_id, trailing_frame) in [
            (
                1_u64,
                TunnelFromClient {
                    frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                        conn_id: 1,
                        payload: b"illegal".to_vec(),
                    })),
                },
            ),
            (2_u64, client_half_close(ConnectionId::of_api(2).unwrap())),
        ] {
            client_tx
                .send(Ok(TunnelFromClient {
                    frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                        conn_id,
                        host: "127.0.0.1".to_owned(),
                        port: u32::from(port),
                    })),
                }))
                .await
                .unwrap();
            let opened = server_stream.next().await.unwrap().unwrap();
            assert!(matches!(opened.frame, Some(ServerFrame::Opened(_))));

            let id = ConnectionId::of_api(conn_id).unwrap();
            client_tx.send(Ok(client_half_close(id))).await.unwrap();
            client_tx.send(Ok(trailing_frame)).await.unwrap();

            let closed = server_stream.next().await.unwrap().unwrap();
            assert!(matches!(
                closed.frame,
                Some(ServerFrame::Close(tunnel_from_server::Close {
                    conn_id: closed_id,
                    error: Some(_),
                })) if closed_id == conn_id
            ));
        }
    }

    #[tokio::test]
    async fn drive_client_tunnel_rejects_data_and_duplicate_half_close_after_half_close() {
        for trailing in [
            TunnelFromServer {
                frame: Some(ServerFrame::Data(tunnel_from_server::Data {
                    conn_id: 1,
                    payload: b"late".to_vec(),
                })),
            },
            server_half_close(ConnectionId::of_api(1).unwrap()),
        ] {
            let (server_tx, server_rx) = mpsc::channel::<Result<TunnelFromServer, Status>>(8);
            let (to_remote, mut outgoing) = TunnelSender::<TunnelFromClient>::channel();
            let connections = Arc::new(Mutex::new(HashMap::new()));
            let conn1 = ConnectionId::of_api(1).unwrap();
            let (opened_tx, opened_rx) = oneshot::channel();
            locked(&connections).insert(conn1, ClientConnection::Opening { opened: opened_tx });

            let destination: Destination = "vps".parse().unwrap();
            let closed = AtomicBool::new(false);
            let reset = Notify::new();
            let driver = tokio::spawn(async move {
                drive_client_tunnel(
                    &destination,
                    ReceiverStream::new(server_rx),
                    connections,
                    to_remote,
                    &closed,
                    &reset,
                )
                .await;
            });

            server_tx
                .send(Ok(TunnelFromServer {
                    frame: Some(ServerFrame::Opened(tunnel_from_server::Opened {
                        conn_id: 1,
                    })),
                }))
                .await
                .unwrap();
            let _handles = opened_rx.await.unwrap().unwrap();
            server_tx.send(Ok(server_half_close(conn1))).await.unwrap();
            server_tx.send(Ok(trailing)).await.unwrap();

            let sent = outgoing.next().await.unwrap();
            assert!(matches!(
                sent.frame,
                Some(ClientFrame::Close(tunnel_from_client::Close { conn_id: 1 }))
            ));
            drop(server_tx);
            driver.await.unwrap();
        }
    }

    #[tokio::test]
    async fn concurrent_open_with_explicit_local_port_is_idempotent_and_retaining_blocks_removed_destination()
     {
        let (core_tx, _core_rx) = std::sync::mpsc::sync_channel(16);
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(
            Arc::clone(&bridges),
            core_tx,
            Arc::clone(&active),
        ));

        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let explicit_port = Port::new(probe.local_addr().unwrap().port()).unwrap();
        drop(probe);

        let spec = OpenSpec {
            destination: destination.clone(),
            remote_host: RemoteHost::localhost(),
            remote_port: Port::new(3000).unwrap(),
            local_port: Some(explicit_port),
            bind_address: BindAddress::localhost(),
            process_name: None,
            terminal: None,
        };
        let (first, second) = tokio::join!(forwards.open(spec.clone()), forwards.open(spec));
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!(first.entry.id, second.entry.id);
        assert_ne!(first.already_open, second.already_open);

        let empty = HashSet::new();
        bridges.retain_destinations(&empty);
        forwards.retain_destinations(&empty);
        assert!(!active.load(Ordering::Acquire));
        assert!(matches!(
            forwards
                .open(OpenSpec {
                    destination,
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(3001).unwrap(),
                    local_port: None,
                    bind_address: BindAddress::localhost(),
                    process_name: None,
                    terminal: None,
                })
                .await,
            Err(OpenError::UnknownDestination(_))
        ));
    }

    #[tokio::test]
    async fn handle_dial_outcome_and_conn_exited_ignore_stale_generations() {
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = Port::new(backend.local_addr().unwrap().port()).unwrap();
        let accept = tokio::spawn(async move { backend.accept().await.unwrap().0 });
        let stale_stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get()))
            .await
            .unwrap();
        let _server_side = accept.await.unwrap();

        let (to_client, mut outgoing) = TunnelSender::<Result<TunnelFromServer, Status>>::channel();
        let (exit_tx, _exit_rx) = mpsc::channel::<ServerConnExited>(4);
        let conn_id = ConnectionId::of_api(1).unwrap();
        let gen1 = ConnGen(NonZeroU64::new(1).unwrap());
        let gen2 = ConnGen(NonZeroU64::new(2).unwrap());
        let mut connections = HashMap::new();
        connections.insert(
            conn_id,
            ServerConnection::Opening {
                generation: gen2,
                _dial_task: AbortOnDrop::new(tokio::spawn(std::future::pending())),
            },
        );

        let keep_going = handle_dial_outcome(
            DialOutcome {
                connection_id: conn_id,
                generation: gen1,
                host: RemoteHost::localhost(),
                port,
                result: Ok(stale_stream),
            },
            &mut connections,
            &to_client,
            &exit_tx,
        );
        assert!(keep_going);
        assert!(matches!(
            connections.get(&conn_id),
            Some(ServerConnection::Opening { generation, .. }) if *generation == gen2
        ));

        let stale_exit = handle_conn_exited(
            ServerConnExited {
                connection_id: conn_id,
                generation: gen1,
                exit: ServerConnExit::Failed(said_reason("stale")),
            },
            &mut connections,
            &to_client,
        );
        assert!(stale_exit);
        assert!(connections.contains_key(&conn_id));

        let current_exit = handle_conn_exited(
            ServerConnExited {
                connection_id: conn_id,
                generation: gen2,
                exit: ServerConnExit::Failed(said_reason("boom")),
            },
            &mut connections,
            &to_client,
        );
        assert!(current_exit);
        assert!(!connections.contains_key(&conn_id));
        let sent = outgoing.next().await.unwrap().unwrap();
        assert!(matches!(
            sent.frame,
            Some(ServerFrame::Close(tunnel_from_server::Close {
                conn_id: 1,
                error: Some(ref msg),
            })) if msg == "boom"
        ));
    }

    #[tokio::test]
    async fn publish_offloads_when_core_channel_is_full_without_blocking_worker() {
        let (core_tx, core_rx) = std::sync::mpsc::sync_channel(1);
        let sentinel_rev = ForwardsRevision::new(99).unwrap();
        core_tx
            .try_send(CoreCommand::Forwards(ForwardsSnapshot::new(
                sentinel_rev,
                Vec::new(),
            )))
            .unwrap();
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(bridges, core_tx, active));

        let opened = forwards
            .open(OpenSpec {
                destination,
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(!opened.already_open);

        let first = core_rx.recv().unwrap();
        assert!(matches!(first, CoreCommand::Forwards(s) if s.revision() == sentinel_rev));
        let delivered = tokio::task::spawn_blocking(move || core_rx.recv())
            .await
            .unwrap()
            .expect("offloaded snapshot arrives once core drains");
        let CoreCommand::Forwards(snapshot) = delivered else {
            panic!("expected forwards snapshot");
        };
        assert_eq!(snapshot.revision(), ForwardsRevision::new(1).unwrap());
        assert_eq!(snapshot.into_forwards().len(), 1);
    }

    #[tokio::test]
    async fn publish_coalesces_superseded_snapshots_while_core_channel_is_full() {
        let (core_tx, core_rx) = std::sync::mpsc::sync_channel(1);
        let rev99 = ForwardsRevision::new(99).unwrap();
        let rev1 = ForwardsRevision::new(1).unwrap();
        let rev2 = ForwardsRevision::new(2).unwrap();
        let rev3 = ForwardsRevision::new(3).unwrap();
        core_tx
            .try_send(CoreCommand::Forwards(ForwardsSnapshot::new(
                rev99,
                Vec::new(),
            )))
            .unwrap();
        let publisher = Arc::new(CorePublisher::new(core_tx));
        publisher.publish(ForwardsSnapshot::new(rev1, Vec::new()));
        publisher.publish(ForwardsSnapshot::new(rev2, Vec::new()));
        publisher.publish(ForwardsSnapshot::new(rev3, Vec::new()));

        let sentinel = core_rx.recv().unwrap();
        assert!(matches!(sentinel, CoreCommand::Forwards(s) if s.revision() == rev99));
        drop(publisher);

        let delivered = tokio::task::spawn_blocking(move || {
            let mut revisions = Vec::new();
            while let Ok(CoreCommand::Forwards(snapshot)) = core_rx.recv() {
                revisions.push(snapshot.revision());
            }
            revisions
        })
        .await
        .unwrap();
        assert_eq!(delivered.last().copied(), Some(rev3));
        assert!(
            delivered.len() <= 2,
            "superseded revisions should coalesce: {delivered:?}"
        );
    }

    #[test]
    fn open_spec_and_close_target_parse_api_round_trip_and_reject_invalid() {
        let spec = OpenSpec {
            destination: "vps".parse().unwrap(),
            remote_host: RemoteHost::parse("127.0.0.2").unwrap(),
            remote_port: Port::new(3000).unwrap(),
            local_port: Some(Port::new(8080).unwrap()),
            bind_address: BindAddress::localhost(),
            process_name: SafeLabel::parse("vite").ok(),
            terminal: None,
        };
        assert_eq!(OpenSpec::parse_api(&spec.to_api()).unwrap(), spec);

        let mut defaulted_bind = spec.to_api();
        defaulted_bind.bind_address = None;
        assert_eq!(
            OpenSpec::parse_api(&defaulted_bind).unwrap().bind_address,
            BindAddress::localhost()
        );

        let mut bad_open = spec.to_api();
        bad_open.remote_port = 0;
        assert!(OpenSpec::parse_api(&bad_open).is_err());

        let mut empty_label = spec.to_api();
        empty_label.process_name = Some(String::new());
        assert!(OpenSpec::parse_api(&empty_label).is_err());

        let by_id = CloseTarget::Id(ForwardId::new(7).unwrap());
        assert_eq!(CloseTarget::parse_api(&by_id.to_api()).unwrap(), by_id);

        let by_port = CloseTarget::ByPort {
            destination: Some("vps".parse().unwrap()),
            port: Port::new(3000).unwrap(),
        };
        assert_eq!(CloseTarget::parse_api(&by_port.to_api()).unwrap(), by_port);

        let all = CloseTarget::All { destination: None };
        assert_eq!(CloseTarget::parse_api(&all.to_api()).unwrap(), all);

        assert!(CloseTarget::parse_api(&crate::api::CloseForwardRequest { target: None }).is_err());
        assert!(
            CloseTarget::parse_api(&crate::api::CloseForwardRequest {
                target: Some(crate::api::close_forward_request::Target::Id(0)),
            })
            .is_err()
        );
    }

    #[tokio::test]
    async fn dropping_serve_tunnel_stream_aborts_driver_even_while_incoming_stays_open() {
        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(4);
        let server_stream = serve_tunnel(ReceiverStream::new(client_rx));
        drop(server_stream);
        lune_waits::awaited(
            "dropping PrioritizedStream aborts run_server_tunnel",
            client_tx.closed(),
        )
        .await;
    }

    #[tokio::test]
    async fn open_matches_exact_bind_address_instead_of_wildcarding_default() {
        let (core_tx, _core_rx) = std::sync::mpsc::sync_channel(16);
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(bridges, core_tx, active));

        let mut alt_bind = None;
        for raw in ["::1", "127.0.0.2", "0.0.0.0"] {
            let candidate = BindAddress::parse(raw).unwrap();
            if TcpListener::bind((candidate.ip(), 0)).await.is_ok() {
                alt_bind = Some(candidate);
                break;
            }
        }
        let alt_bind = alt_bind.expect("host binds at least one address besides 127.0.0.1");
        assert_ne!(alt_bind, BindAddress::localhost());
        let first = forwards
            .open(OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: alt_bind,
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(!first.already_open);
        assert_eq!(first.entry.bind_address, alt_bind);

        let second = forwards
            .open(OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(!second.already_open);
        assert_eq!(second.entry.bind_address, BindAddress::localhost());
        assert_ne!(first.entry.id, second.entry.id);

        let third = forwards
            .open(OpenSpec {
                destination,
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(third.already_open);
        assert_eq!(third.entry.id, second.entry.id);
    }

    #[tokio::test]
    async fn server_tunnel_reaps_exited_connection_so_conn_id_can_be_reused_cleanly() {
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = backend.local_addr().unwrap().port();
        let _acceptor = tokio::spawn(async move {
            while let Ok((mut stream, _)) = backend.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0_u8; 32];
                    if let Ok(read) = stream.read(&mut buf).await
                        && read > 0
                    {
                        let _ = stream.write_all(&buf[..read]).await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });

        let (client_tx, client_rx) = mpsc::channel::<Result<TunnelFromClient, Status>>(16);
        let mut server_stream = serve_tunnel(ReceiverStream::new(client_rx));

        for payload in [&b"first"[..], &b"second"[..]] {
            client_tx
                .send(Ok(TunnelFromClient {
                    frame: Some(ClientFrame::Open(tunnel_from_client::Open {
                        conn_id: 1,
                        host: "127.0.0.1".to_owned(),
                        port: u32::from(port),
                    })),
                }))
                .await
                .unwrap();
            let opened = server_stream.next().await.unwrap().unwrap();
            assert!(matches!(
                opened.frame,
                Some(ServerFrame::Opened(tunnel_from_server::Opened {
                    conn_id: 1
                }))
            ));
            client_tx
                .send(Ok(TunnelFromClient {
                    frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                        conn_id: 1,
                        payload: payload.to_vec(),
                    })),
                }))
                .await
                .unwrap();
            let conn1 = ConnectionId::of_api(1).unwrap();
            client_tx.send(Ok(client_half_close(conn1))).await.unwrap();

            let mut reply = Vec::new();
            let mut saw_close = false;
            while let Some(Ok(message)) = server_stream.next().await {
                match message.frame {
                    Some(ServerFrame::Data(data)) => reply.extend_from_slice(&data.payload),
                    Some(ServerFrame::Close(closed)) => {
                        assert_eq!(closed.error, None);
                        saw_close = true;
                        break;
                    }
                    _ => {}
                }
            }
            assert_eq!(reply, payload);
            assert!(saw_close);
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn forward_entry_health_round_trips_defaults_missing_and_bounds_errors() {
        let legacy = ActiveForward {
            id: 9,
            destination: "vps".to_owned(),
            bind_address: "127.0.0.1".to_owned(),
            local_port: 3000,
            remote_host: "127.0.0.1".to_owned(),
            remote_port: 3000,
            process_name: None,
            terminal: None,
            health: None,
            error: None,
        };
        let parsed = ForwardEntry::parse_api(&legacy).unwrap();
        assert_eq!(parsed.health, ForwardHealth::Healthy);
        assert_eq!(parsed.to_api().error, None);

        let oversized = format!("{}é{}", "a".repeat(log::SAID_MAX - 4), "tail");
        let errored = ActiveForward {
            health: Some(crate::api::ForwardHealth::Error as i32),
            error: Some(oversized),
            ..legacy.clone()
        };
        let parsed_err = ForwardEntry::parse_api(&errored).unwrap();
        assert!(matches!(parsed_err.health, ForwardHealth::Error(_)));
        let bounded = parsed_err.health.reason().unwrap();
        assert!(bounded.len() <= log::SAID_MAX);
        assert!(bounded.ends_with('…'));

        let round_tripped = ForwardEntry::parse_api(&parsed_err.to_api()).unwrap();
        assert_eq!(round_tripped, parsed_err);

        let contradictory = ActiveForward {
            health: Some(crate::api::ForwardHealth::Healthy as i32),
            error: Some("stale error".to_owned()),
            ..legacy.clone()
        };
        assert_eq!(ForwardEntry::parse_api(&contradictory).unwrap(), parsed);
        assert_eq!(ForwardReason::clean(" \n\0\r "), None);
        assert_eq!(
            ForwardReason::clean(" \x1bfailed\tto\nconnect ")
                .unwrap()
                .as_str(),
            "failed to connect"
        );
        let exact = "é".repeat(log::SAID_MAX / 2);
        assert_eq!(ForwardReason::clean(&exact).unwrap().as_str(), exact);

        let invalid_health = ActiveForward {
            health: Some(99),
            ..legacy
        };
        assert!(ForwardEntry::parse_api(&invalid_health).is_err());
    }

    fn test_tunnel() -> (Arc<TunnelHandle>, PrioritizedStream<TunnelFromClient>) {
        let (to_remote, outgoing) = TunnelSender::<TunnelFromClient>::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let handle = Arc::new(TunnelHandle {
            to_remote,
            connections: Arc::new(Mutex::new(HashMap::new())),
            next_connection_id: AtomicU64::new(1),
            closed,
            reset: Arc::new(Notify::new()),
            _reader: AbortOnDrop::new(tokio::spawn(async {})),
            _permit: Arc::new(tokio::sync::Semaphore::new(1))
                .try_acquire_owned()
                .unwrap(),
        });
        (handle, outgoing)
    }

    #[tokio::test]
    async fn drop_closed_tunnel_marks_forwards_disconnected_and_publishes_new_revision() {
        let (core_tx, core_rx) = std::sync::mpsc::sync_channel(8);
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(bridges, core_tx, active));

        let opened = forwards
            .open(OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        let CoreCommand::Forwards(initial) = core_rx.try_recv().unwrap() else {
            panic!("expected initial snapshot");
        };
        assert_eq!(initial.revision(), ForwardsRevision::new(1).unwrap());
        let initial_forwards = initial.into_forwards();
        assert_eq!(initial_forwards[0].health, ForwardHealth::Healthy);

        let (handle, _outgoing) = test_tunnel();
        let closed = Arc::clone(&handle.closed);
        {
            let mut state = locked(&forwards.state);
            state.by_destination.get_mut(&destination).unwrap().tunnel = Some(handle);
        }

        closed.store(true, Ordering::Release);
        forwards.drop_closed_tunnel(&destination, &closed, &said_reason("ssh transport reset"));

        let CoreCommand::Forwards(disconnected) = core_rx.try_recv().unwrap() else {
            panic!("expected disconnected snapshot");
        };
        assert_eq!(disconnected.revision(), ForwardsRevision::new(2).unwrap());
        let disconnected_forwards = disconnected.into_forwards();
        assert_eq!(disconnected_forwards.len(), 1);
        assert_eq!(disconnected_forwards[0].id, opened.entry.id);
        assert!(matches!(
            disconnected_forwards[0].health,
            ForwardHealth::Disconnected(_)
        ));
        assert_eq!(
            disconnected_forwards[0].health.reason(),
            Some("ssh transport reset")
        );

        forwards.update_proxy_health(
            &destination,
            opened.entry.id,
            ProxyUpdate::TunnelFailed("reconnect failed"),
        );
        assert!(core_rx.try_recv().is_err());
        assert_eq!(forwards.list(None), disconnected_forwards);
        let added = forwards
            .open(OpenSpec {
                destination,
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3001).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert_eq!(added.entry.health, disconnected_forwards[0].health);
        assert_eq!(forwards.list(None).len(), 2);
    }

    #[tokio::test]
    async fn proxy_health_ignores_stale_tunnels_and_publishes_only_changes() {
        let (core_tx, core_rx) = std::sync::mpsc::sync_channel(8);
        let active = Arc::new(AtomicBool::new(false));
        let bridges = Arc::new(Bridges::default());
        let destination: Destination = "vps".parse().unwrap();
        let _bridge = crate::remote::TestBridge::new(Arc::clone(&bridges), destination.clone());
        let forwards = Arc::new(Forwards::new(bridges, core_tx, active));

        let opened = forwards
            .open(OpenSpec {
                destination: destination.clone(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(matches!(core_rx.try_recv(), Ok(CoreCommand::Forwards(_))));
        let (old, _old_outgoing) = test_tunnel();
        let (current, _outgoing) = test_tunnel();
        locked(&forwards.state)
            .by_destination
            .get_mut(&destination)
            .unwrap()
            .tunnel = Some(Arc::clone(&current));
        let update = |source, result| {
            forwards.update_proxy_health(
                &destination,
                opened.entry.id,
                ProxyUpdate::Connection(source, result),
            );
        };
        update(&old, Err("obsolete failure"));
        forwards.update_proxy_health(
            &destination,
            opened.entry.id,
            ProxyUpdate::TunnelFailed("obsolete dial failure"),
        );
        assert!(core_rx.try_recv().is_err());

        update(&current, Err("connection refused"));
        let CoreCommand::Forwards(errored) = core_rx.try_recv().unwrap() else {
            panic!("expected error snapshot");
        };
        assert_eq!(errored.revision(), ForwardsRevision::new(2).unwrap());
        let errored_forwards = errored.into_forwards();
        assert!(matches!(
            errored_forwards[0].health,
            ForwardHealth::Error(_)
        ));
        assert_eq!(
            errored_forwards[0].health.reason(),
            Some("connection refused")
        );

        update(&current, Err("connection refused"));
        assert!(core_rx.try_recv().is_err());

        update(&old, Ok(()));
        assert!(core_rx.try_recv().is_err());
        update(&current, Ok(()));
        let CoreCommand::Forwards(recovered) = core_rx.try_recv().unwrap() else {
            panic!("expected recovered snapshot");
        };
        assert_eq!(recovered.revision(), ForwardsRevision::new(3).unwrap());
        let recovered_forwards = recovered.into_forwards();
        assert_eq!(recovered_forwards[0].health, ForwardHealth::Healthy);
        assert_eq!(recovered_forwards[0].health.reason(), None);

        update(&current, Ok(()));
        assert!(core_rx.try_recv().is_err());
        current.closed.store(true, Ordering::Release);
        update(&current, Err("tunnel disconnected"));
        assert!(core_rx.try_recv().is_err());
        assert_eq!(forwards.list(None), recovered_forwards);
    }

    struct MockTcpWriter {
        written: Arc<Mutex<Vec<u8>>>,
        shutdown_calls: Arc<AtomicUsize>,
        write_error: Option<ErrorKind>,
        shutdown_error: Option<ErrorKind>,
    }

    impl AsyncWrite for MockTcpWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if let Some(kind) = self.write_error {
                return Poll::Ready(Err(std::io::Error::new(kind, "mock write error")));
            }
            locked(&self.written).extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.shutdown_calls.fetch_add(1, Ordering::AcqRel);
            if let Some(kind) = self.shutdown_error {
                return Poll::Ready(Err(std::io::Error::new(kind, "mock shutdown error")));
            }
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn tcp_writer_pipeline_refills_window_handles_shutdown_and_check_join() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        let (input_tx, input_rx) = mpsc::channel(TUNNEL_WINDOW_REFILL_FRAMES + 2);
        let (to_peer, mut outgoing) = TunnelSender::channel();
        let connection_id = ConnectionId::of_api(7).unwrap();

        let task = TcpWriterPipeline {
            tcp_write: MockTcpWriter {
                written: Arc::clone(&written),
                shutdown_calls: Arc::clone(&shutdown_calls),
                write_error: None,
                shutdown_error: None,
            },
            from_peer: input_rx,
            to_peer,
            window_update: move |credit| client_window_update(connection_id, credit),
            shutdown_context: "test writer".to_owned(),
            write_error_prefix: "local write failed",
            shutdown_error_prefix: "local shutdown failed",
        }
        .spawn();

        for index in 0..TUNNEL_WINDOW_REFILL_FRAMES {
            let chunk = TunnelChunk::parse(vec![u8::try_from(index % 251).unwrap()]).unwrap();
            input_tx.send(TcpWriterInput::Data(chunk)).await.unwrap();
        }
        input_tx.send(TcpWriterInput::HalfClose).await.unwrap();

        let joined = task.drain().await.expect("writer task was running");
        assert_eq!(
            check_writer_join("test writer", joined),
            TcpWriterEnd::PeerHalfClosed
        );
        assert_eq!(locked(&written).len(), TUNNEL_WINDOW_REFILL_FRAMES);
        assert_eq!(shutdown_calls.load(Ordering::Acquire), 1);

        let frame = outgoing.next().await.expect("expected window refill frame");
        assert_eq!(
            frame.frame,
            Some(ClientFrame::WindowUpdate(
                tunnel_from_client::WindowUpdate {
                    conn_id: connection_id.get(),
                    frames: WindowCredit::from_consumed(TUNNEL_WINDOW_REFILL_FRAMES).to_api(),
                }
            ))
        );

        for kind in [ErrorKind::NotConnected, ErrorKind::BrokenPipe] {
            let close_shutdown_calls = Arc::new(AtomicUsize::new(0));
            let (close_tx, close_rx) = mpsc::channel(1);
            let (close_to_peer, _close_outgoing) = TunnelSender::channel();
            let close_task = TcpWriterPipeline {
                tcp_write: MockTcpWriter {
                    written: Arc::new(Mutex::new(Vec::new())),
                    shutdown_calls: Arc::clone(&close_shutdown_calls),
                    write_error: None,
                    shutdown_error: Some(kind),
                },
                from_peer: close_rx,
                to_peer: close_to_peer,
                window_update: move |credit| {
                    Ok::<_, Status>(server_window_update(connection_id, credit))
                },
                shutdown_context: "peer close writer".to_owned(),
                write_error_prefix: "write failed",
                shutdown_error_prefix: "shutdown failed",
            }
            .spawn();
            drop(close_tx);
            let close_joined = close_task.drain().await.expect("close writer was running");
            assert_eq!(
                check_writer_join("peer close writer", close_joined),
                TcpWriterEnd::PeerClosed
            );
            assert_eq!(close_shutdown_calls.load(Ordering::Acquire), 1);
        }

        let (err_tx, err_rx) = mpsc::channel(1);
        let (err_to_peer, _err_outgoing) = TunnelSender::channel();
        let err_task = TcpWriterPipeline {
            tcp_write: MockTcpWriter {
                written: Arc::new(Mutex::new(Vec::new())),
                shutdown_calls: Arc::new(AtomicUsize::new(0)),
                write_error: Some(ErrorKind::BrokenPipe),
                shutdown_error: None,
            },
            from_peer: err_rx,
            to_peer: err_to_peer,
            window_update: move |credit| client_window_update(connection_id, credit),
            shutdown_context: "error writer".to_owned(),
            write_error_prefix: "local write failed",
            shutdown_error_prefix: "local shutdown failed",
        }
        .spawn();
        err_tx
            .send(TcpWriterInput::Data(TunnelChunk::parse(vec![1]).unwrap()))
            .await
            .unwrap();
        let err_joined = err_task.drain().await.expect("error writer was running");
        match check_writer_join("error writer", err_joined) {
            TcpWriterEnd::WriteFailed(message) => {
                assert!(message.starts_with("local write failed: "), "{message}");
            }
            other => panic!("expected WriteFailed, got {other:?}"),
        }

        let handle = tokio::spawn(async { std::future::pending::<TcpWriterEnd>().await });
        handle.abort();
        let cancelled = handle.await;
        assert_eq!(
            check_writer_join("cancelled writer", cancelled),
            TcpWriterEnd::PeerClosed
        );
    }

    #[tokio::test]
    #[should_panic(expected = "panicking writer: task panicked:")]
    async fn check_writer_join_panics_when_writer_task_panics() {
        let handle: tokio::task::JoinHandle<TcpWriterEnd> = tokio::spawn(async {
            panic!("boom");
        });
        let panicked = handle.await;
        let _ = check_writer_join("panicking writer", panicked);
    }
}

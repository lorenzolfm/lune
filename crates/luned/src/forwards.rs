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
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, Port, RemoteHost, SafeLabel, TUNNEL_CHUNK_BYTES,
    TUNNEL_CONNECTIONS_MAX, TUNNEL_PENDING_FRAMES_MAX, TUNNEL_WINDOW_REFILL_FRAMES,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit, mpsc, oneshot};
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
use crate::core::{Command as CoreCommand, ForwardsSnapshot};
use crate::log;
use crate::remote::{Bridges, Destination};
use crate::tasks::AbortOnDrop;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const OPEN_TIMEOUT: Duration = Duration::from_secs(6);

const CONNECTION_CHANNEL_FRAMES_MAX: usize = TUNNEL_PENDING_FRAMES_MAX + 1;

const TUNNEL_OUTGOING_FRAMES_MAX: usize = TUNNEL_PENDING_FRAMES_MAX * 2;

const TUNNEL_CONTROL_FRAMES_MAX: usize = TUNNEL_CONNECTIONS_MAX * 3;

const _: () = {
    assert!(!CONNECT_TIMEOUT.is_zero());
    assert!(OPEN_TIMEOUT.as_millis() > CONNECT_TIMEOUT.as_millis());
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
    pub bind_address: Option<BindAddress>,
    pub process_name: Option<SafeLabel>,
    pub terminal: Option<TerminalKey>,
}

impl OpenSpec {
    #[must_use]
    pub fn to_api(&self) -> OpenForwardRequest {
        OpenForwardRequest {
            destination: self.destination.as_str().to_owned(),
            remote_port: self.remote_port.to_api(),
            remote_host: Some(self.remote_host.to_api()),
            local_port: self.local_port.map(Port::to_api),
            bind_address: self.bind_address.map(|addr| addr.to_string()),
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
    Id(NonZeroU64),
    ByPort {
        destination: Option<Destination>,
        port: Port,
    },
    All {
        destination: Option<Destination>,
    },
}

impl CloseTarget {
    #[must_use]
    pub fn to_api(&self) -> crate::api::CloseForwardRequest {
        use crate::api::close_forward_request::{All, ByPort, Target};
        let target = match self {
            CloseTarget::Id(id) => Target::Id(id.get()),
            CloseTarget::ByPort { destination, port } => Target::ByPort(ByPort {
                destination: destination.as_ref().map(|dest| dest.as_str().to_owned()),
                port: port.to_api(),
            }),
            CloseTarget::All { destination } => Target::All(All {
                destination: destination.as_ref().map(|dest| dest.as_str().to_owned()),
            }),
        };
        crate::api::CloseForwardRequest {
            target: Some(target),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardEntry {
    pub id: NonZeroU64,
    pub destination: Destination,
    pub bind_address: BindAddress,
    pub local_port: Port,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub process_name: Option<SafeLabel>,
    pub terminal: Option<TerminalKey>,
}

impl ForwardEntry {
    pub fn parse_api(raw: &ActiveForward) -> Result<Self, String> {
        let id = NonZeroU64::new(raw.id).ok_or_else(|| "forward id cannot be 0".to_owned())?;
        let destination: Destination = raw.destination.parse()?;
        let bind_address = BindAddress::parse(&raw.bind_address)?;
        let local_port = Port::of_api(raw.local_port)?;
        let remote_host = RemoteHost::parse(&raw.remote_host)?;
        let remote_port = Port::of_api(raw.remote_port)?;
        let process_name = raw.process_name.as_deref().and_then(SafeLabel::clean);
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
        }
    }

    #[must_use]
    pub fn url(&self) -> String {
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
    control: mpsc::Receiver<T>,
    data: mpsc::Receiver<T>,
    control_closed: bool,
    data_closed: bool,
}

impl<T> Stream for PrioritizedStream<T> {
    type Item = T;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if !this.control_closed {
            match this.control.poll_recv(cx) {
                Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                Poll::Ready(None) => this.control_closed = true,
                Poll::Pending => {}
            }
        }
        if !this.data_closed {
            match this.data.poll_recv(cx) {
                Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                Poll::Ready(None) => this.data_closed = true,
                Poll::Pending => return Poll::Pending,
            }
        }
        if this.control_closed && this.data_closed {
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
                control: control_rx,
                data: data_rx,
                control_closed: false,
                data_closed: false,
            },
        )
    }

    async fn send_data(&self, frame: T) -> Result<(), ()> {
        self.data.send(frame).await.map_err(|_| ())
    }

    async fn send_control(&self, frame: T) -> Result<(), ()> {
        self.control.send(frame).await.map_err(|_| ())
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

struct ActiveClientHandles {
    from_remote: mpsc::Receiver<ClientInput>,
    remote_abort: oneshot::Receiver<()>,
    send_window: Arc<SendWindow>,
}

enum ClientConnection {
    Opening {
        opened: oneshot::Sender<Result<ActiveClientHandles, String>>,
    },
    Open {
        input: mpsc::Sender<ClientInput>,
        remote_abort: oneshot::Sender<()>,
        send_window: Arc<SendWindow>,
    },
    RemoteHalfClosed {
        remote_abort: oneshot::Sender<()>,
        send_window: Arc<SendWindow>,
    },
}

impl ClientConnection {
    fn close(self, error: Option<String>) {
        match self {
            ClientConnection::Opening { opened } => {
                drop(opened.send(Err(error.unwrap_or_else(|| "connection closed".to_owned()))));
            }
            ClientConnection::Open {
                input,
                remote_abort,
                ..
            } => {
                drop(input);
                if error.is_some() {
                    let _ = remote_abort.send(());
                }
            }
            ClientConnection::RemoteHalfClosed { remote_abort, .. } => {
                if error.is_some() {
                    let _ = remote_abort.send(());
                }
            }
        }
    }
}

enum ClientInput {
    Data(TunnelChunk),
    HalfClose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientWriterEnd {
    RemoteHalfClosed,
    RemoteClosed,
    LocalWriteFailed,
}

enum ClientWriterTask {
    Running(AbortOnDrop<ClientWriterEnd>),
    Finished,
}

impl ClientWriterTask {
    async fn finished(&mut self) -> Result<ClientWriterEnd, JoinError> {
        match self {
            Self::Running(handle) => {
                let result = handle.await;
                *self = Self::Finished;
                result
            }
            Self::Finished => std::future::pending().await,
        }
    }

    async fn drain(self) -> Option<Result<ClientWriterEnd, JoinError>> {
        match self {
            Self::Running(handle) => Some(handle.await),
            Self::Finished => None,
        }
    }
}

enum ClientReadLoopEnd {
    Done,
    AbortWriter,
    DrainWriter,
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
        error: Option<String>,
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

fn parse_server_frame(message: TunnelFromServer) -> Result<ParsedServerFrame, FrameParseError> {
    let Some(frame) = message.frame else {
        return Err(FrameParseError {
            connection_id: None,
            reason: "missing frame in TunnelFromServer".to_owned(),
        });
    };
    match frame {
        ServerFrame::Opened(opened) => {
            let connection_id =
                ConnectionId::of_api(opened.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            Ok(ParsedServerFrame::Opened(connection_id))
        }
        ServerFrame::Data(data) => {
            let connection_id =
                ConnectionId::of_api(data.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            let payload = TunnelChunk::parse(data.payload).map_err(|reason| FrameParseError {
                connection_id: Some(connection_id),
                reason,
            })?;
            Ok(ParsedServerFrame::Data {
                connection_id,
                payload,
            })
        }
        ServerFrame::HalfClose(half) => {
            let connection_id =
                ConnectionId::of_api(half.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            Ok(ParsedServerFrame::HalfClose(connection_id))
        }
        ServerFrame::Close(closed) => {
            let connection_id =
                ConnectionId::of_api(closed.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            let error = closed.error.filter(|msg| !msg.is_empty());
            Ok(ParsedServerFrame::Close {
                connection_id,
                error,
            })
        }
        ServerFrame::WindowUpdate(update) => {
            let connection_id =
                ConnectionId::of_api(update.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            let frames = WindowCredit::of_api(update.frames).map_err(|reason| FrameParseError {
                connection_id: Some(connection_id),
                reason,
            })?;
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
            let connection_id =
                ConnectionId::of_api(open.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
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
            let connection_id =
                ConnectionId::of_api(data.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            let payload = TunnelChunk::parse(data.payload).map_err(|reason| FrameParseError {
                connection_id: Some(connection_id),
                reason,
            })?;
            Ok(ParsedClientFrame::Data {
                connection_id,
                payload,
            })
        }
        ClientFrame::HalfClose(half) => {
            let connection_id =
                ConnectionId::of_api(half.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            Ok(ParsedClientFrame::HalfClose(connection_id))
        }
        ClientFrame::Close(closed) => {
            let connection_id =
                ConnectionId::of_api(closed.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            Ok(ParsedClientFrame::Close(connection_id))
        }
        ClientFrame::WindowUpdate(update) => {
            let connection_id =
                ConnectionId::of_api(update.conn_id).map_err(|reason| FrameParseError {
                    connection_id: None,
                    reason,
                })?;
            let frames = WindowCredit::of_api(update.frames).map_err(|reason| FrameParseError {
                connection_id: Some(connection_id),
                reason,
            })?;
            Ok(ParsedClientFrame::WindowUpdate {
                connection_id,
                frames,
            })
        }
    }
}

struct DestinationForwards {
    forwards: Vec<RunningForward>,
    tunnel: Option<Arc<TunnelHandle>>,
    tunnel_gate: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    revision: u64,
    by_destination: HashMap<Destination, DestinationForwards>,
}

impl State {
    fn total_forwards(&self) -> usize {
        let count: usize = self
            .by_destination
            .values()
            .map(|slot| {
                assert!(!slot.forwards.is_empty());
                slot.forwards.len()
            })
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
                    && spec.local_port.is_none_or(|port| port == entry.local_port)
                    && spec
                        .bind_address
                        .is_none_or(|addr| entry.bind_address == addr)
            })
    }

    fn allocate_id(&mut self) -> NonZeroU64 {
        assert!(self.total_forwards() < FORWARDS_MAX);
        let mut allocated = None;
        for _ in 0..=FORWARDS_MAX {
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let candidate = NonZeroU64::new(self.next_id).expect("next_id is clamped to >= 1");
            if self.iter_entries().all(|entry| entry.id != candidate) {
                allocated = Some(candidate);
                break;
            }
        }
        allocated.expect("at most FORWARDS_MAX forward ids are in use")
    }

    fn retain_forwards(&mut self, mut keep: impl FnMut(&ForwardEntry) -> bool) -> usize {
        let before = self.total_forwards();
        self.by_destination.retain(|_, slot| {
            slot.forwards.retain(|running| keep(&running.entry));
            !slot.forwards.is_empty()
        });
        let after = self.total_forwards();
        assert!(after <= before);
        before - after
    }
}

pub struct Forwards {
    bridges: Arc<Bridges>,
    core: SyncSender<CoreCommand>,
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
            core,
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

        let requested_bind = spec.bind_address.unwrap_or_else(BindAddress::localhost);
        let listener = bind_local(requested_bind, spec.remote_port, spec.local_port).await?;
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
            state
                .by_destination
                .entry(entry.destination.clone())
                .or_insert_with(|| DestinationForwards {
                    forwards: Vec::new(),
                    tunnel: None,
                    tunnel_gate: Arc::new(tokio::sync::Mutex::new(())),
                })
                .forwards
                .push(RunningForward {
                    entry: entry.clone(),
                    _task: task,
                });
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
            let snapshot = (closed > 0).then(|| self.commit_locked(&mut state));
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

    fn remove_exited(&self, id: NonZeroU64) {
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
        state.revision = state
            .revision
            .checked_add(1)
            .expect("forwards revision never overflows u64");
        self.active
            .store(!state.by_destination.is_empty(), Ordering::Release);
        ForwardsSnapshot {
            revision: state.revision,
            forwards: snapshot_locked(state),
        }
    }

    fn publish(&self, snapshot: ForwardsSnapshot) {
        assert!(snapshot.forwards.len() <= FORWARDS_MAX);
        match self.core.try_send(CoreCommand::Forwards(snapshot)) {
            Ok(()) => {}
            Err(SyncTrySendError::Full(command)) => {
                let core = self.core.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn_blocking(move || {
                        if let Err(error) = core.send(command) {
                            log::say(&format!("forwards: failed to notify core: {error}"));
                        }
                    });
                } else if let Err(error) = core.send(command) {
                    log::say(&format!("forwards: failed to notify core: {error}"));
                }
            }
            Err(SyncTrySendError::Disconnected(_)) => {
                log::say("forwards: failed to notify core: channel disconnected");
            }
        }
    }

    async fn tunnel_for(
        self: &Arc<Self>,
        destination: &Destination,
    ) -> Result<Arc<TunnelHandle>, String> {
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
        let _opening_tunnel = tunnel_gate.lock().await;
        {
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
        }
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
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let reader_connections = Arc::clone(&connections);
        let reader_closed = Arc::clone(&closed);
        let reader_to_remote = to_remote.clone();
        let manager = Arc::clone(self);
        let reader_destination = destination.clone();
        let reader = AbortOnDrop::new(tokio::spawn(async move {
            if ready_rx.await.is_err() {
                return;
            }
            drive_client_tunnel(
                &reader_destination,
                incoming,
                reader_connections,
                reader_to_remote,
            )
            .await;
            reader_closed.store(true, Ordering::Release);
            manager.drop_closed_tunnel(&reader_destination, &reader_closed);
        }));
        let handle = Arc::new(TunnelHandle {
            to_remote,
            connections,
            next_connection_id: AtomicU64::new(1),
            closed,
            _reader: reader,
            _permit: permit,
        });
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
        if handle.is_closed() {
            return Err(format!("{destination}: tunnel stream closed before ready"));
        }
        slot.tunnel = Some(Arc::clone(&handle));
        let _ = ready_tx.send(());
        Ok(handle)
    }

    fn drop_closed_tunnel(&self, destination: &Destination, closed: &Arc<AtomicBool>) {
        let mut state = locked(&self.state);
        if let Some(slot) = state.by_destination.get_mut(destination)
            && slot
                .tunnel
                .as_ref()
                .is_some_and(|handle| Arc::ptr_eq(&handle.closed, closed))
        {
            slot.tunnel = None;
        }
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
                .map_err(|err| OpenError::BindFailed(format!("cannot bind {fallback}: {err}")))
        }
        Err(error) => Err(OpenError::BindFailed(format!(
            "cannot bind {preferred}: {error}"
        ))),
    }
}

struct AcceptLoopGuard {
    manager: Arc<Forwards>,
    id: NonZeroU64,
}

impl Drop for AcceptLoopGuard {
    fn drop(&mut self) {
        self.manager.remove_exited(self.id);
    }
}

async fn accept_loop(
    manager: Arc<Forwards>,
    id: NonZeroU64,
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
                    if let Err(why) = proxy_local_connection(
                        &manager,
                        stream,
                        &destination,
                        &remote_host,
                        remote_port,
                    )
                    .await
                    {
                        log::say(&format!("{destination}:{remote_port}: {why}"));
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
                "tunnel client control queue full while closing connection {}",
                self.connection_id
            ));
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
    stream: TcpStream,
    destination: &Destination,
    remote_host: &RemoteHost,
    remote_port: Port,
) -> Result<(), String> {
    let tunnel = manager.tunnel_for(destination).await?;
    let (connection_id, opened_rx) = {
        let mut connections = locked(&tunnel.connections);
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
    if tunnel.to_remote.send_control(open_frame).await.is_err() {
        guard.mark_closed();
        return Err("tunnel stream closed before open".to_owned());
    }
    let ActiveClientHandles {
        mut from_remote,
        mut remote_abort,
        send_window,
    } = match timeout(OPEN_TIMEOUT, opened_rx).await {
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

    if let Err(error) = stream.set_nodelay(true) {
        log::say(&format!(
            "{destination}:{remote_port}: set_nodelay: {error}"
        ));
    }
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let to_remote = tunnel.to_remote.clone();
    let to_remote_for_writer = tunnel.to_remote.clone();
    let writer_context = format!("{destination}:{remote_port} writer");
    let mut write_task = ClientWriterTask::Running(AbortOnDrop::new(tokio::spawn(async move {
        let mut consumed_frames: usize = 0;
        let end = loop {
            assert!(consumed_frames < TUNNEL_WINDOW_REFILL_FRAMES);
            let Some(input) = from_remote.recv().await else {
                break ClientWriterEnd::RemoteClosed;
            };
            match input {
                ClientInput::Data(chunk) => {
                    if tcp_write.write_all(&chunk.into_bytes()).await.is_err() {
                        break ClientWriterEnd::LocalWriteFailed;
                    }
                    consumed_frames += 1;
                    if consumed_frames >= TUNNEL_WINDOW_REFILL_FRAMES {
                        let credit = WindowCredit::from_consumed(consumed_frames);
                        if to_remote_for_writer
                            .send_data(client_window_update(connection_id, credit))
                            .await
                            .is_err()
                        {
                            break ClientWriterEnd::RemoteClosed;
                        }
                        consumed_frames = 0;
                    }
                }
                ClientInput::HalfClose => {
                    if tcp_write.shutdown().await.is_err() {
                        break ClientWriterEnd::LocalWriteFailed;
                    }
                    break ClientWriterEnd::RemoteHalfClosed;
                }
            }
        };
        drop(tcp_write.shutdown().await);
        end
    })));

    let mut buffer = vec![0_u8; TUNNEL_CHUNK_BYTES];
    let loop_end = loop {
        let permit = tokio::select! {
            aborted = &mut remote_abort => {
                guard.mark_closed();
                break if aborted.is_ok() {
                    ClientReadLoopEnd::AbortWriter
                } else {
                    ClientReadLoopEnd::DrainWriter
                };
            }
            joined = write_task.finished() => {
                match finish_client_writer(&writer_context, joined, &to_remote, connection_id).await {
                    ClientWriterOutcome::KeepReading => continue,
                    ClientWriterOutcome::Done => {
                        guard.mark_closed();
                        break ClientReadLoopEnd::Done;
                    }
                }
            }
            acquired = send_window.acquire() => {
                let Ok(permit) = acquired else {
                    break ClientReadLoopEnd::AbortWriter;
                };
                permit
            }
        };
        tokio::select! {
            aborted = &mut remote_abort => {
                drop(permit);
                guard.mark_closed();
                break if aborted.is_ok() {
                    ClientReadLoopEnd::AbortWriter
                } else {
                    ClientReadLoopEnd::DrainWriter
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
                }
            }
            result = tcp_read.read(&mut buffer) => {
                match result {
                    Ok(0) => {
                        drop(permit);
                        if to_remote.send_data(client_half_close(connection_id)).await.is_err() {
                            guard.mark_closed();
                            break ClientReadLoopEnd::AbortWriter;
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
                        if to_remote.send_data(frame).await.is_err() {
                            guard.mark_closed();
                            break ClientReadLoopEnd::AbortWriter;
                        }
                    }
                    Err(_) => {
                        drop(permit);
                        let _ = to_remote.send_control(client_close(connection_id)).await;
                        guard.mark_closed();
                        break ClientReadLoopEnd::AbortWriter;
                    }
                }
            }
        }
    };
    match loop_end {
        ClientReadLoopEnd::Done => {}
        ClientReadLoopEnd::AbortWriter => {
            drop(write_task);
        }
        ClientReadLoopEnd::DrainWriter | ClientReadLoopEnd::LocalHalfClosed => {
            if let Some(joined) = write_task.drain().await {
                let _ =
                    finish_client_writer(&writer_context, joined, &to_remote, connection_id).await;
            }
            guard.mark_closed();
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClientWriterOutcome {
    KeepReading,
    Done,
}

async fn finish_client_writer(
    context: &str,
    joined: Result<ClientWriterEnd, JoinError>,
    to_remote: &TunnelSender<TunnelFromClient>,
    connection_id: ConnectionId,
) -> ClientWriterOutcome {
    match check_client_writer_join(context, joined) {
        ClientWriterEnd::RemoteHalfClosed => ClientWriterOutcome::KeepReading,
        ClientWriterEnd::RemoteClosed => ClientWriterOutcome::Done,
        ClientWriterEnd::LocalWriteFailed => {
            let _ = to_remote.send_control(client_close(connection_id)).await;
            ClientWriterOutcome::Done
        }
    }
}

async fn drive_client_tunnel<S>(
    destination: &Destination,
    mut incoming: S,
    connections: Arc<Mutex<HashMap<ConnectionId, ClientConnection>>>,
    to_remote: TunnelSender<TunnelFromClient>,
) where
    S: Stream<Item = Result<TunnelFromServer, Status>> + Unpin,
{
    while let Some(item) = incoming.next().await {
        let message = match item {
            Ok(message) => message,
            Err(status) => {
                log::say(&format!(
                    "{destination}: tunnel stream ended: {}",
                    destination.said(&status)
                ));
                break;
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
                        Some(error.reason),
                    )
                {
                    break;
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
                    if matches!(
                        to_remote.try_send_control(client_close(connection_id)),
                        Err(ControlSendError::Full)
                    ) {
                        break;
                    }
                    continue;
                };
                match existing {
                    ClientConnection::Opening { opened } => {
                        let (input_tx, input_rx) = mpsc::channel(CONNECTION_CHANNEL_FRAMES_MAX);
                        let (abort_tx, abort_rx) = oneshot::channel();
                        let send_window = Arc::new(SendWindow::new());
                        guard.insert(
                            connection_id,
                            ClientConnection::Open {
                                input: input_tx,
                                remote_abort: abort_tx,
                                send_window: Arc::clone(&send_window),
                            },
                        );
                        assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                        drop(guard);
                        if opened
                            .send(Ok(ActiveClientHandles {
                                from_remote: input_rx,
                                remote_abort: abort_rx,
                                send_window,
                            }))
                            .is_err()
                            && !close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                connection_id,
                                Some("client dropped before Opened".to_owned()),
                            )
                        {
                            break;
                        }
                    }
                    ClientConnection::Open { .. } | ClientConnection::RemoteHalfClosed { .. } => {
                        drop(guard);
                        log::say(&format!(
                            "{destination}: closing tunnel connection {connection_id} after duplicate Opened"
                        ));
                        existing.close(Some("duplicate Opened frame".to_owned()));
                        if matches!(
                            to_remote.try_send_control(client_close(connection_id)),
                            Err(ControlSendError::Full)
                        ) {
                            break;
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
                        Some(ClientConnection::Open { input, .. }) => Ok(Some(input.clone())),
                        Some(ClientConnection::Opening { .. }) => {
                            Err("received data before Opened")
                        }
                        Some(ClientConnection::RemoteHalfClosed { .. }) => {
                            Err("received data after HalfClose")
                        }
                        None => Ok(None),
                    }
                };
                match target {
                    Err(reason) => {
                        log::say(&format!(
                            "{destination}: closing tunnel connection {connection_id}: {reason}"
                        ));
                        if !close_client_connection_nonblocking(
                            &connections,
                            &to_remote,
                            connection_id,
                            Some(reason.to_owned()),
                        ) {
                            break;
                        }
                    }
                    Ok(Some(sender)) => match sender.try_send(ClientInput::Data(payload)) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            log::say(&format!(
                                "{destination}: closing tunnel connection {connection_id} after window overflow"
                            ));
                            if !close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                connection_id,
                                Some("tunnel receive window overflow".to_owned()),
                            ) {
                                break;
                            }
                        }
                        Err(TrySendError::Closed(_)) => {
                            if !close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                connection_id,
                                Some("local connection writer closed".to_owned()),
                            ) {
                                break;
                            }
                        }
                    },
                    Ok(None) => {}
                }
            }
            ParsedServerFrame::HalfClose(connection_id) => {
                let transition = {
                    let mut guard = locked(&connections);
                    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
                    match guard.remove(&connection_id) {
                        Some(ClientConnection::Open {
                            input,
                            remote_abort,
                            send_window,
                        }) => {
                            if input.try_send(ClientInput::HalfClose).is_ok() {
                                guard.insert(
                                    connection_id,
                                    ClientConnection::RemoteHalfClosed {
                                        remote_abort,
                                        send_window,
                                    },
                                );
                                Ok(())
                            } else {
                                drop(input);
                                let _ = remote_abort.send(());
                                Err("tunnel receive queue rejected HalfClose")
                            }
                        }
                        Some(opening @ ClientConnection::Opening { .. }) => {
                            opening.close(Some("received half-close before Opened".to_owned()));
                            Err("received half-close before Opened")
                        }
                        Some(half_closed @ ClientConnection::RemoteHalfClosed { .. }) => {
                            half_closed.close(Some("received duplicate HalfClose".to_owned()));
                            Err("received duplicate HalfClose")
                        }
                        None => Ok(()),
                    }
                };
                if let Err(reason) = transition {
                    log::say(&format!(
                        "{destination}: closing tunnel connection {connection_id}: {reason}"
                    ));
                    if matches!(
                        to_remote.try_send_control(client_close(connection_id)),
                        Err(ControlSendError::Full)
                    ) {
                        log::say(&format!(
                            "tunnel client control queue full while closing connection {connection_id}; resetting tunnel"
                        ));
                        break;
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
                        ) => Ok(Some(Arc::clone(send_window))),
                        Some(ClientConnection::Opening { .. }) => Err(()),
                        None => Ok(None),
                    }
                };
                match target {
                    Err(()) => {
                        log::say(&format!(
                            "{destination}: closing tunnel connection {connection_id} after WindowUpdate before Opened"
                        ));
                        if !close_client_connection_nonblocking(
                            &connections,
                            &to_remote,
                            connection_id,
                            Some("received window update before Opened".to_owned()),
                        ) {
                            break;
                        }
                    }
                    Ok(Some(window)) => {
                        if let Err(reason) = window.grant(frames) {
                            log::say(&format!(
                                "{destination}: closing tunnel connection {connection_id}: {reason}"
                            ));
                            if !close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                connection_id,
                                Some(reason),
                            ) {
                                break;
                            }
                        }
                    }
                    Ok(None) => {}
                }
            }
        }
    }
    let mut guard = locked(&connections);
    assert!(guard.len() <= TUNNEL_CONNECTIONS_MAX);
    for (_, connection) in guard.drain() {
        connection.close(Some("tunnel disconnected".to_owned()));
    }
    assert_eq!(guard.len(), 0);
}

#[must_use]
fn close_client_connection_nonblocking(
    connections: &Mutex<HashMap<ConnectionId, ClientConnection>>,
    to_remote: &TunnelSender<TunnelFromClient>,
    connection_id: ConnectionId,
    error: Option<String>,
) -> bool {
    if let Some(connection) = locked(connections).remove(&connection_id) {
        connection.close(error);
        if matches!(
            to_remote.try_send_control(client_close(connection_id)),
            Err(ControlSendError::Full)
        ) {
            log::say(&format!(
                "tunnel client control queue full while closing connection {connection_id}; resetting tunnel"
            ));
            return false;
        }
    }
    true
}

pub fn serve_tunnel<S>(incoming: S) -> PrioritizedStream<Result<TunnelFromServer, Status>>
where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Send + Unpin + 'static,
{
    let (to_client, outgoing) = TunnelSender::channel();
    tokio::spawn(run_server_tunnel(incoming, to_client));
    outgoing
}

enum ServerConnection {
    Opening {
        dial_id: u64,
        _dial_task: AbortOnDrop<()>,
    },
    Open {
        to_tcp: mpsc::Sender<ServerConnectionInput>,
        send_window: Arc<SendWindow>,
        task: AbortOnDrop<()>,
    },
    ClientHalfClosed {
        send_window: Arc<SendWindow>,
        task: AbortOnDrop<()>,
    },
}

impl ServerConnection {
    fn is_finished(&self) -> bool {
        match self {
            ServerConnection::Opening { .. } => false,
            ServerConnection::Open { task, .. }
            | ServerConnection::ClientHalfClosed { task, .. } => task.is_finished(),
        }
    }
}

struct DialOutcome {
    connection_id: ConnectionId,
    dial_id: u64,
    host: RemoteHost,
    port: Port,
    result: Result<TcpStream, String>,
}

enum ServerConnectionInput {
    Data(TunnelChunk),
    HalfClose,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerWriterEnd {
    ClientHalfClosed,
    ClientClosed,
    TcpWriteFailed,
}

enum ServerWriterTask {
    Running(AbortOnDrop<ServerWriterEnd>),
    Finished,
}

impl ServerWriterTask {
    async fn finished(&mut self) -> Result<ServerWriterEnd, JoinError> {
        match self {
            Self::Running(handle) => {
                let result = handle.await;
                *self = Self::Finished;
                result
            }
            Self::Finished => std::future::pending().await,
        }
    }

    async fn drain(self) -> Option<Result<ServerWriterEnd, JoinError>> {
        match self {
            Self::Running(handle) => Some(handle.await),
            Self::Finished => None,
        }
    }

    fn abort(&mut self) {
        *self = Self::Finished;
    }
}

async fn connect_remote(host: &RemoteHost, port: Port) -> std::io::Result<TcpStream> {
    match host {
        RemoteHost::Ip(ip) => TcpStream::connect(SocketAddr::new(*ip, port.get())).await,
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
    let mut next_dial_id: u64 = 0;
    let (dial_tx, mut dial_rx) = mpsc::channel::<DialOutcome>(TUNNEL_CONNECTIONS_MAX);
    loop {
        assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
        tokio::select! {
            biased;
            Some(dial) = dial_rx.recv() => {
                if !handle_dial_outcome(dial, &mut connections, &to_client) {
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
                    &mut next_dial_id,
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
fn handle_dial_outcome(
    dial: DialOutcome,
    connections: &mut HashMap<ConnectionId, ServerConnection>,
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
) -> bool {
    let DialOutcome {
        connection_id,
        dial_id,
        host,
        port,
        result,
    } = dial;
    if !matches!(
        connections.get(&connection_id),
        Some(ServerConnection::Opening {
            dial_id: expected,
            ..
        }) if *expected == dial_id
    ) {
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
    let task = AbortOnDrop::new(tokio::spawn(run_server_open_connection(
        connection_id,
        host,
        port,
        stream,
        from_client,
        to_client.clone(),
        Arc::clone(&send_window),
    )));
    connections.insert(
        connection_id,
        ServerConnection::Open {
            to_tcp,
            send_window,
            task,
        },
    );
    assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
    true
}

#[must_use]
fn handle_client_item(
    item: Result<TunnelFromClient, Status>,
    connections: &mut HashMap<ConnectionId, ServerConnection>,
    next_dial_id: &mut u64,
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
    dial_tx: &mpsc::Sender<DialOutcome>,
) -> bool {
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
                if !send_server_close_nonblocking(to_client, connection_id, Some(error.reason)) {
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
            connections.retain(|_, connection| !connection.is_finished());
            if connections.contains_key(&connection_id) {
                log::say(&format!(
                    "tunnel server closing duplicate Open for connection {connection_id}"
                ));
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some("duplicate Open for active connection".to_owned()),
                );
            }
            if connections.len() >= TUNNEL_CONNECTIONS_MAX {
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some(format!(
                        "too many concurrent tunnel connections ({TUNNEL_CONNECTIONS_MAX})"
                    )),
                );
            }
            *next_dial_id = next_dial_id
                .checked_add(1)
                .expect("tunnel dial id never overflows u64");
            let dial_id = *next_dial_id;
            let dial_tx = dial_tx.clone();
            let dial_task = AbortOnDrop::new(tokio::spawn(async move {
                let connected = timeout(CONNECT_TIMEOUT, connect_remote(&host, port)).await;
                let result = match connected {
                    Ok(Ok(stream)) => Ok(stream),
                    Ok(Err(error)) => Err(format!("{}: {error}", host.format_endpoint(port))),
                    Err(_) => Err(format!(
                        "{}: connection timed out",
                        host.format_endpoint(port)
                    )),
                };
                let _ = dial_tx
                    .send(DialOutcome {
                        connection_id,
                        dial_id,
                        host,
                        port,
                        result,
                    })
                    .await;
            }));
            connections.insert(
                connection_id,
                ServerConnection::Opening {
                    dial_id,
                    _dial_task: dial_task,
                },
            );
            assert!(connections.len() <= TUNNEL_CONNECTIONS_MAX);
        }
        ParsedClientFrame::Data {
            connection_id,
            payload,
        } => match connections.get(&connection_id) {
            Some(ServerConnection::Open { to_tcp, task, .. }) => {
                match to_tcp.try_send(ServerConnectionInput::Data(payload)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        connections.remove(&connection_id);
                        return send_server_close_nonblocking(
                            to_client,
                            connection_id,
                            Some("tunnel receive window overflow".to_owned()),
                        );
                    }
                    Err(TrySendError::Closed(_)) => {
                        let finished = task.is_finished();
                        connections.remove(&connection_id);
                        if !finished {
                            return send_server_close_nonblocking(
                                to_client,
                                connection_id,
                                Some("tunnel connection write half closed".to_owned()),
                            );
                        }
                    }
                }
            }
            Some(ServerConnection::Opening { .. }) => {
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some("received data before Opened".to_owned()),
                );
            }
            Some(ServerConnection::ClientHalfClosed { .. }) => {
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some("received data after HalfClose".to_owned()),
                );
            }
            None => {}
        },
        ParsedClientFrame::HalfClose(connection_id) => match connections.remove(&connection_id) {
            Some(ServerConnection::Open {
                to_tcp,
                send_window,
                task,
            }) => {
                if to_tcp.try_send(ServerConnectionInput::HalfClose).is_ok() {
                    connections.insert(
                        connection_id,
                        ServerConnection::ClientHalfClosed { send_window, task },
                    );
                } else if !task.is_finished() {
                    return send_server_close_nonblocking(
                        to_client,
                        connection_id,
                        Some("tunnel connection write half closed".to_owned()),
                    );
                }
            }
            Some(ServerConnection::Opening { .. }) => {
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some("received half-close before Opened".to_owned()),
                );
            }
            Some(ServerConnection::ClientHalfClosed { .. }) => {
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some("received duplicate HalfClose".to_owned()),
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
                    return send_server_close_nonblocking(to_client, connection_id, Some(reason));
                }
            }
            Some(ServerConnection::Opening { .. }) => {
                connections.remove(&connection_id);
                return send_server_close_nonblocking(
                    to_client,
                    connection_id,
                    Some("received window update before Opened".to_owned()),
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
    error: Option<String>,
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
    mut from_client: mpsc::Receiver<ServerConnectionInput>,
    to_client: TunnelSender<Result<TunnelFromServer, Status>>,
    send_window: Arc<SendWindow>,
) {
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let to_client_for_writer = to_client.clone();
    let writer_context = format!("tunnel server {} writer", host.format_endpoint(port));
    let mut writer = ServerWriterTask::Running(AbortOnDrop::new(tokio::spawn(async move {
        let mut consumed_frames: usize = 0;
        let end = loop {
            assert!(consumed_frames < TUNNEL_WINDOW_REFILL_FRAMES);
            let Some(input) = from_client.recv().await else {
                break ServerWriterEnd::ClientClosed;
            };
            match input {
                ServerConnectionInput::Data(chunk) => {
                    if tcp_write.write_all(&chunk.into_bytes()).await.is_err() {
                        break ServerWriterEnd::TcpWriteFailed;
                    }
                    consumed_frames += 1;
                    if consumed_frames >= TUNNEL_WINDOW_REFILL_FRAMES {
                        let credit = WindowCredit::from_consumed(consumed_frames);
                        if to_client_for_writer
                            .send_data(Ok(server_window_update(connection_id, credit)))
                            .await
                            .is_err()
                        {
                            break ServerWriterEnd::ClientClosed;
                        }
                        consumed_frames = 0;
                    }
                }
                ServerConnectionInput::HalfClose => {
                    break ServerWriterEnd::ClientHalfClosed;
                }
            }
        };
        drop(tcp_write.shutdown().await);
        end
    })));

    let mut buffer = vec![0_u8; TUNNEL_CHUNK_BYTES];
    let mut sent_close = false;
    loop {
        let permit = tokio::select! {
            joined = writer.finished() => {
                match finish_server_writer(
                    &writer_context,
                    joined,
                    &to_client,
                    connection_id,
                    &host,
                    port,
                )
                .await
                {
                    ServerWriterOutcome::KeepReading => continue,
                    ServerWriterOutcome::CloseSent => {
                        sent_close = true;
                        break;
                    }
                }
            }
            acquired = send_window.acquire() => {
                let Ok(permit) = acquired else {
                    writer.abort();
                    break;
                };
                permit
            }
        };
        tokio::select! {
            joined = writer.finished() => {
                drop(permit);
                match finish_server_writer(
                    &writer_context,
                    joined,
                    &to_client,
                    connection_id,
                    &host,
                    port,
                )
                .await
                {
                    ServerWriterOutcome::KeepReading => {}
                    ServerWriterOutcome::CloseSent => {
                        sent_close = true;
                        break;
                    }
                }
            }
            result = tcp_read.read(&mut buffer) => {
                match result {
                    Ok(0) => {
                        drop(permit);
                        if to_client.send_data(Ok(server_half_close(connection_id))).await.is_err() {
                            writer.abort();
                            sent_close = true;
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
                        if to_client.send_data(Ok(frame)).await.is_err() {
                            writer.abort();
                            sent_close = true;
                            break;
                        }
                    }
                    Err(error) => {
                        drop(permit);
                        let _ = to_client
                            .send_control(Ok(server_close(
                                connection_id,
                                Some(error.to_string()),
                            )))
                            .await;
                        writer.abort();
                        sent_close = true;
                        break;
                    }
                }
            }
        }
    }
    if let Some(joined) = writer.drain().await
        && finish_server_writer(
            &writer_context,
            joined,
            &to_client,
            connection_id,
            &host,
            port,
        )
        .await
            == ServerWriterOutcome::CloseSent
    {
        sent_close = true;
    }
    if !sent_close {
        let _ = to_client
            .send_data(Ok(server_close(connection_id, None)))
            .await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerWriterOutcome {
    KeepReading,
    CloseSent,
}

async fn finish_server_writer(
    context: &str,
    joined: Result<ServerWriterEnd, JoinError>,
    to_client: &TunnelSender<Result<TunnelFromServer, Status>>,
    connection_id: ConnectionId,
    host: &RemoteHost,
    port: Port,
) -> ServerWriterOutcome {
    match check_server_writer_join(context, joined) {
        ServerWriterEnd::ClientHalfClosed => ServerWriterOutcome::KeepReading,
        ServerWriterEnd::ClientClosed => ServerWriterOutcome::CloseSent,
        ServerWriterEnd::TcpWriteFailed => {
            let _ = to_client
                .send_control(Ok(server_close(
                    connection_id,
                    Some(format!("{}: write failed", host.format_endpoint(port))),
                )))
                .await;
            ServerWriterOutcome::CloseSent
        }
    }
}

fn check_task_join(context: &str, joined: Result<(), JoinError>) {
    if let Err(error) = joined {
        assert!(!error.is_panic(), "{context}: task panicked: {error}");
    }
}

fn check_client_writer_join(
    context: &str,
    joined: Result<ClientWriterEnd, JoinError>,
) -> ClientWriterEnd {
    match joined {
        Ok(end) => end,
        Err(error) => {
            assert!(!error.is_panic(), "{context}: task panicked: {error}");
            ClientWriterEnd::RemoteClosed
        }
    }
}

fn check_server_writer_join(
    context: &str,
    joined: Result<ServerWriterEnd, JoinError>,
) -> ServerWriterEnd {
    match joined {
        Ok(end) => end,
        Err(error) => {
            assert!(!error.is_panic(), "{context}: task panicked: {error}");
            ServerWriterEnd::ClientClosed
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

fn server_close(connection_id: ConnectionId, error: Option<String>) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::Close(tunnel_from_server::Close {
            conn_id: connection_id.get(),
            error,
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
            sender.send_data(u32::try_from(n).unwrap()).await.unwrap();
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
        };
        let parsed = ForwardEntry::parse_api(&valid).unwrap();
        assert_eq!(parsed.url(), "http://localhost:3000");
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
        assert!(
            parse_client_frame(TunnelFromClient {
                frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                    conn_id: 0,
                    payload: Vec::new(),
                })),
            })
            .is_err()
        );
        let err = parse_server_frame(TunnelFromServer {
            frame: Some(ServerFrame::WindowUpdate(
                tunnel_from_server::WindowUpdate {
                    conn_id: 7,
                    frames: 0,
                },
            )),
        })
        .err()
        .unwrap();
        assert_eq!(err.connection_id, Some(ConnectionId::of_api(7).unwrap()));

        let empty_data = parse_client_frame(TunnelFromClient {
            frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                conn_id: 3,
                payload: Vec::new(),
            })),
        })
        .err()
        .unwrap();
        assert_eq!(
            empty_data.connection_id,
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
                bind_address: None,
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
        assert_eq!(snap1.revision, 1);
        assert_eq!(snap1.forwards.len(), 1);

        forwards.remove_exited(entry.id);
        assert!(!active.load(Ordering::Acquire));
        assert_eq!(forwards.list(None).len(), 0);

        let second = core_rx.recv().unwrap();
        let CoreCommand::Forwards(snap2) = second else {
            panic!("expected forwards snapshot");
        };
        assert_eq!(snap2.revision, 2);
        assert_eq!(snap2.forwards.len(), 0);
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

        let driver = tokio::spawn(async move {
            drive_client_tunnel(
                &destination,
                ReceiverStream::new(server_rx),
                connections,
                to_remote,
            )
            .await;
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
                bind_address: None,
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
            for _ in 0..32 {
                if client_tx
                    .send(Ok(TunnelFromClient {
                        frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                            conn_id: 1,
                            payload: vec![0xAB_u8; 4096],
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
            let driver = tokio::spawn(async move {
                drive_client_tunnel(
                    &destination,
                    ReceiverStream::new(server_rx),
                    connections,
                    to_remote,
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
            bind_address: None,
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
                    bind_address: None,
                    process_name: None,
                    terminal: None,
                })
                .await,
            Err(OpenError::UnknownDestination(_))
        ));
    }

    #[tokio::test]
    async fn handle_dial_outcome_ignores_stale_dial_id_for_reused_connection_id() {
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = Port::new(backend.local_addr().unwrap().port()).unwrap();
        let accept = tokio::spawn(async move { backend.accept().await.unwrap().0 });
        let stale_stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get()))
            .await
            .unwrap();
        let _server_side = accept.await.unwrap();

        let (to_client, mut outgoing) = TunnelSender::<Result<TunnelFromServer, Status>>::channel();
        let conn_id = ConnectionId::of_api(1).unwrap();
        let mut connections = HashMap::new();
        connections.insert(
            conn_id,
            ServerConnection::Opening {
                dial_id: 2,
                _dial_task: AbortOnDrop::new(tokio::spawn(std::future::pending())),
            },
        );

        let keep_going = handle_dial_outcome(
            DialOutcome {
                connection_id: conn_id,
                dial_id: 1,
                host: RemoteHost::localhost(),
                port,
                result: Ok(stale_stream),
            },
            &mut connections,
            &to_client,
        );
        assert!(keep_going);
        assert!(matches!(
            connections.get(&conn_id),
            Some(ServerConnection::Opening { dial_id: 2, .. })
        ));
        drop(to_client);
        assert!(outgoing.next().await.is_none());
    }

    #[tokio::test]
    async fn publish_offloads_when_core_channel_is_full_without_blocking_worker() {
        let (core_tx, core_rx) = std::sync::mpsc::sync_channel(1);
        core_tx
            .try_send(CoreCommand::Forwards(ForwardsSnapshot {
                revision: 0,
                forwards: Vec::new(),
            }))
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
                bind_address: None,
                process_name: None,
                terminal: None,
            })
            .await
            .unwrap();
        assert!(!opened.already_open);

        let first = core_rx.recv().unwrap();
        assert!(matches!(first, CoreCommand::Forwards(s) if s.revision == 0));
        let delivered = tokio::task::spawn_blocking(move || core_rx.recv())
            .await
            .unwrap()
            .expect("offloaded snapshot arrives once core drains");
        assert!(matches!(
            delivered,
            CoreCommand::Forwards(s) if s.revision == 1 && s.forwards.len() == 1
        ));
    }
}

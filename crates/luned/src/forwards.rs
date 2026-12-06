use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lune_domain::mux::TerminalKey;
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, Port, RemoteHost, TUNNEL_CHUNK_BYTES, TUNNEL_CONNS_MAX,
    TUNNEL_PENDING_FRAMES_MAX, TUNNEL_WINDOW_REFILL_FRAMES, clean_process_name,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt as _};
use tonic::{Status, Streaming};

use crate::api::tunnel_from_client::Frame as ClientFrame;
use crate::api::tunnel_from_server::Frame as ServerFrame;
use crate::api::{
    ActiveForward, TunnelFromClient, TunnelFromServer, tunnel_from_client, tunnel_from_server,
};
use crate::core::Command as CoreCommand;
use crate::log;
use crate::remote::{Bridges, Destination};
use crate::tasks::AbortOnDrop;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const OPEN_TIMEOUT: Duration = Duration::from_secs(6);

const CONNECTION_CHANNEL_CAPACITY: usize = TUNNEL_PENDING_FRAMES_MAX + 2;

const TUNNEL_OUTGOING_FRAMES_MAX: usize = TUNNEL_PENDING_FRAMES_MAX * 2;

const _: () = {
    assert!(!CONNECT_TIMEOUT.is_zero());
    assert!(OPEN_TIMEOUT.as_millis() > CONNECT_TIMEOUT.as_millis());
    assert!(CONNECTION_CHANNEL_CAPACITY >= TUNNEL_PENDING_FRAMES_MAX + 2);
    assert!(TUNNEL_OUTGOING_FRAMES_MAX >= TUNNEL_PENDING_FRAMES_MAX);
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSpec {
    pub destination: Destination,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub local_port: Option<Port>,
    pub bind_address: BindAddress,
    pub explicit_bind: bool,
    pub process_name: Option<String>,
    pub terminal: Option<TerminalKey>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardEntry {
    pub id: NonZeroU64,
    pub destination: Destination,
    pub bind_address: BindAddress,
    pub local_port: Port,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub process_name: Option<String>,
    pub terminal: Option<TerminalKey>,
}

impl ForwardEntry {
    #[must_use]
    pub fn to_api(&self) -> ActiveForward {
        assert!(self.local_port.get() > 0);
        assert!(self.remote_port.get() > 0);
        ActiveForward {
            id: self.id.get(),
            destination: self.destination.as_str().to_owned(),
            bind_address: self.bind_address.to_string(),
            local_port: self.local_port.to_api(),
            remote_host: self.remote_host.as_str().to_owned(),
            remote_port: self.remote_port.to_api(),
            process_name: self.process_name.clone(),
            terminal: self.terminal.map(Into::into),
        }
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

struct RunningForward {
    entry: ForwardEntry,
    _task: AbortOnDrop<()>,
}

struct TunnelHandle {
    to_remote: mpsc::Sender<TunnelFromClient>,
    connections: Arc<Mutex<HashMap<u64, ClientConnection>>>,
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

struct ClientConnection {
    opened: Option<oneshot::Sender<Result<(), String>>>,
    input: mpsc::Sender<ConnectionInput>,
    send_credit: Arc<Semaphore>,
}

enum ConnectionInput {
    Data(Vec<u8>),
    HalfClose,
    Close,
}

#[derive(Default)]
struct State {
    next_id: u64,
    forwards: Vec<RunningForward>,
    tunnels: HashMap<Destination, Arc<TunnelHandle>>,
}

impl State {
    fn find_matching(&self, spec: &OpenSpec) -> Option<&ForwardEntry> {
        self.forwards
            .iter()
            .map(|running| &running.entry)
            .find(|entry| {
                entry.destination == spec.destination
                    && entry.remote_host == spec.remote_host
                    && entry.remote_port == spec.remote_port
                    && spec.local_port.is_none_or(|port| port == entry.local_port)
                    && (!spec.explicit_bind || entry.bind_address == spec.bind_address)
            })
    }

    fn allocate_id(&mut self) -> NonZeroU64 {
        loop {
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let candidate = NonZeroU64::new(self.next_id).expect("next_id is clamped to >= 1");
            if self
                .forwards
                .iter()
                .all(|running| running.entry.id != candidate)
            {
                return candidate;
            }
        }
    }
}

pub struct Forwards {
    bridges: Arc<Bridges>,
    core: SyncSender<CoreCommand>,
    active: Arc<AtomicBool>,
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
            state: Mutex::new(State::default()),
        }
    }

    pub async fn open(self: &Arc<Self>, spec: OpenSpec) -> Result<(ForwardEntry, bool), OpenError> {
        if !self.bridges.has_destination(&spec.destination) {
            return Err(OpenError::UnknownDestination(spec.destination));
        }
        {
            let state = locked(&self.state);
            assert!(state.forwards.len() <= FORWARDS_MAX);
            if let Some(existing) = state.find_matching(&spec) {
                return Ok((existing.clone(), true));
            }
            if state.forwards.len() >= FORWARDS_MAX {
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
            assert!(state.forwards.len() <= FORWARDS_MAX);
            if !self.bridges.has_destination(&spec.destination) {
                return Err(OpenError::UnknownDestination(spec.destination));
            }
            if let Some(existing) = state.find_matching(&spec) {
                return Ok((existing.clone(), true));
            }
            if state.forwards.len() >= FORWARDS_MAX {
                return Err(OpenError::TooManyForwards);
            }
            let id = state.allocate_id();
            let process_name = spec
                .process_name
                .map(|raw| clean_process_name(&raw))
                .filter(|name| !name.is_empty());
            let entry = ForwardEntry {
                id,
                destination: spec.destination.clone(),
                bind_address,
                local_port,
                remote_host: spec.remote_host.clone(),
                remote_port: spec.remote_port,
                process_name,
                terminal: spec.terminal,
            };
            let manager = Arc::clone(self);
            let destination = entry.destination.clone();
            let remote_host = entry.remote_host.clone();
            let remote_port = entry.remote_port;
            let task = AbortOnDrop::new(tokio::spawn(accept_loop(
                manager,
                listener,
                destination,
                remote_host,
                remote_port,
            )));
            state.forwards.push(RunningForward {
                entry: entry.clone(),
                _task: task,
            });
            assert!(state.forwards.len() <= FORWARDS_MAX);
            (entry, snapshot_locked(&state))
        };
        self.publish(snapshot);
        Ok((entry, false))
    }

    #[must_use]
    pub fn close(&self, target: &CloseTarget) -> u32 {
        let (closed, snapshot) = {
            let mut state = locked(&self.state);
            let before = state.forwards.len();
            assert!(before <= FORWARDS_MAX);
            state.forwards.retain(|running| {
                let entry = &running.entry;
                match target {
                    CloseTarget::Id(id) => entry.id != *id,
                    CloseTarget::ByPort { destination, port } => {
                        let destination_matches = destination
                            .as_ref()
                            .is_none_or(|wanted| *wanted == entry.destination);
                        let port_matches = entry.local_port == *port || entry.remote_port == *port;
                        !(destination_matches && port_matches)
                    }
                    CloseTarget::All { destination } => destination
                        .as_ref()
                        .is_some_and(|wanted| *wanted != entry.destination),
                }
            });
            assert!(state.forwards.len() <= before);
            let closed = before - state.forwards.len();
            prune_unused_tunnels(&mut state);
            (
                u32::try_from(closed).expect("closed count is bounded by FORWARDS_MAX"),
                (closed > 0).then(|| snapshot_locked(&state)),
            )
        };
        if let Some(snapshot) = snapshot {
            self.publish(snapshot);
        }
        closed
    }

    pub fn retain_destinations(&self, destinations: &HashSet<Destination>) {
        let snapshot = {
            let mut state = locked(&self.state);
            let before = state.forwards.len();
            state
                .forwards
                .retain(|running| destinations.contains(&running.entry.destination));
            state
                .tunnels
                .retain(|destination, _| destinations.contains(destination));
            assert!(state.forwards.len() <= before);
            (state.forwards.len() != before).then(|| snapshot_locked(&state))
        };
        if let Some(snapshot) = snapshot {
            self.publish(snapshot);
        }
    }

    #[must_use]
    pub fn list(&self, destination: Option<&Destination>) -> Vec<ActiveForward> {
        let state = locked(&self.state);
        assert!(state.forwards.len() <= FORWARDS_MAX);
        let listed: Vec<ActiveForward> = state
            .forwards
            .iter()
            .filter(|running| destination.is_none_or(|wanted| running.entry.destination == *wanted))
            .map(|running| running.entry.to_api())
            .collect();
        assert!(listed.len() <= FORWARDS_MAX);
        listed
    }

    fn publish(&self, snapshot: Vec<ActiveForward>) {
        assert!(snapshot.len() <= FORWARDS_MAX);
        self.active.store(!snapshot.is_empty(), Ordering::Relaxed);
        if let Err(error) = self.core.send(CoreCommand::Forwards(snapshot)) {
            log::say(&format!("forwards: failed to notify core: {error}"));
        }
    }

    async fn tunnel_for(
        self: &Arc<Self>,
        destination: &Destination,
    ) -> Result<Arc<TunnelHandle>, String> {
        if let Some(existing) = locked(&self.state).tunnels.get(destination).cloned()
            && !existing.is_closed()
        {
            return Ok(existing);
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
        let (to_remote, outgoing) = mpsc::channel::<TunnelFromClient>(TUNNEL_OUTGOING_FRAMES_MAX);
        let response = daemon
            .tunnel(ReceiverStream::new(outgoing))
            .await
            .map_err(|status| destination.said(&status))?;
        let incoming = response.into_inner();
        let connections = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let reader_connections = Arc::clone(&connections);
        let reader_closed = Arc::clone(&closed);
        let reader_to_remote = to_remote.clone();
        let manager = Arc::clone(self);
        let reader_destination = destination.clone();
        let reader = AbortOnDrop::new(tokio::spawn(async move {
            drive_client_tunnel(
                &reader_destination,
                incoming,
                reader_connections,
                reader_to_remote,
            )
            .await;
            reader_closed.store(true, Ordering::Release);
            manager.drop_closed_tunnel(&reader_destination);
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
        if let Some(existing) = state.tunnels.get(destination).cloned()
            && !existing.is_closed()
        {
            return Ok(existing);
        }
        if !state
            .forwards
            .iter()
            .any(|running| running.entry.destination == *destination)
        {
            return Err(format!(
                "{destination}: forward closed before tunnel opened"
            ));
        }
        state
            .tunnels
            .insert(destination.clone(), Arc::clone(&handle));
        Ok(handle)
    }

    fn drop_closed_tunnel(&self, destination: &Destination) {
        let mut state = locked(&self.state);
        if let Some(handle) = state.tunnels.get(destination)
            && handle.is_closed()
        {
            state.tunnels.remove(destination);
        }
    }
}

fn snapshot_locked(state: &State) -> Vec<ActiveForward> {
    assert!(state.forwards.len() <= FORWARDS_MAX);
    state
        .forwards
        .iter()
        .map(|running| running.entry.to_api())
        .collect()
}

fn prune_unused_tunnels(state: &mut State) {
    let active: HashSet<Destination> = state
        .forwards
        .iter()
        .map(|running| running.entry.destination.clone())
        .collect();
    state
        .tunnels
        .retain(|destination, _| active.contains(destination));
    assert!(state.tunnels.len() <= active.len());
}

async fn bind_local(
    bind: BindAddress,
    remote_port: Port,
    explicit_local: Option<Port>,
) -> Result<TcpListener, OpenError> {
    assert!(remote_port.get() > 0);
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

async fn accept_loop(
    manager: Arc<Forwards>,
    listener: TcpListener,
    destination: Destination,
    remote_host: RemoteHost,
    remote_port: Port,
) {
    assert!(remote_port.get() > 0);
    let mut active_connections: JoinSet<()> = JoinSet::new();
    let connection_slots = Arc::new(Semaphore::new(TUNNEL_CONNS_MAX));
    loop {
        assert!(active_connections.len() <= TUNNEL_CONNS_MAX);
        tokio::select! {
            Some(joined) = active_connections.join_next(), if !active_connections.is_empty() => {
                check_task_join(&format!("{destination}:{remote_port}"), joined);
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(pair) => pair,
                    Err(error) => {
                        log::say(&format!(
                            "{destination}: port forward accept failed: {error}"
                        ));
                        return;
                    }
                };
                let Ok(slot) = Arc::clone(&connection_slots).try_acquire_owned() else {
                    log::say(&format!(
                        "{destination}:{remote_port}: connection limit ({TUNNEL_CONNS_MAX}) reached"
                    ));
                    continue;
                };
                let manager = Arc::clone(&manager);
                let destination = destination.clone();
                let remote_host = remote_host.clone();
                active_connections.spawn(async move {
                    let _slot = slot;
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

struct ClientConnectionGuard {
    connections: Arc<Mutex<HashMap<u64, ClientConnection>>>,
    to_remote: mpsc::Sender<TunnelFromClient>,
    connection_id: u64,
    notified_close: bool,
}

impl ClientConnectionGuard {
    fn mark_closed(&mut self) {
        self.notified_close = true;
    }
}

impl Drop for ClientConnectionGuard {
    fn drop(&mut self) {
        let removed = locked(&self.connections).remove(&self.connection_id);
        if !self.notified_close
            && removed.is_some()
            && let Err(TrySendError::Full(_)) =
                self.to_remote.try_send(client_close(self.connection_id))
        {
            log::say(&format!(
                "tunnel client outgoing queue full while closing connection {}",
                self.connection_id
            ));
        }
    }
}

fn allocate_connection_id(
    next_id: &AtomicU64,
    connections: &HashMap<u64, ClientConnection>,
) -> u64 {
    assert!(connections.len() < TUNNEL_CONNS_MAX);
    loop {
        let candidate = next_id.fetch_add(1, Ordering::Relaxed);
        if candidate != 0 && !connections.contains_key(&candidate) {
            return candidate;
        }
    }
}

async fn proxy_local_connection(
    manager: &Arc<Forwards>,
    stream: TcpStream,
    destination: &Destination,
    remote_host: &RemoteHost,
    remote_port: Port,
) -> Result<(), String> {
    assert!(remote_port.get() > 0);
    let tunnel = manager.tunnel_for(destination).await?;
    let (connection_id, opened_rx, from_remote, send_credit) = {
        let mut connections = locked(&tunnel.connections);
        assert!(connections.len() <= TUNNEL_CONNS_MAX);
        if connections.len() >= TUNNEL_CONNS_MAX {
            return Err(format!(
                "tunnel reached at most {TUNNEL_CONNS_MAX} concurrent connections"
            ));
        }
        let connection_id = allocate_connection_id(&tunnel.next_connection_id, &connections);
        let (opened_tx, opened_rx) = oneshot::channel();
        let (input_tx, input_rx) = mpsc::channel(CONNECTION_CHANNEL_CAPACITY);
        let send_credit = Arc::new(Semaphore::new(TUNNEL_PENDING_FRAMES_MAX));
        connections.insert(
            connection_id,
            ClientConnection {
                opened: Some(opened_tx),
                input: input_tx,
                send_credit: Arc::clone(&send_credit),
            },
        );
        assert!(connections.len() <= TUNNEL_CONNS_MAX);
        (connection_id, opened_rx, input_rx, send_credit)
    };
    let mut guard = ClientConnectionGuard {
        connections: Arc::clone(&tunnel.connections),
        to_remote: tunnel.to_remote.clone(),
        connection_id,
        notified_close: false,
    };

    let open_frame = TunnelFromClient {
        frame: Some(ClientFrame::Open(tunnel_from_client::Open {
            conn_id: connection_id,
            host: remote_host.as_str().to_owned(),
            port: remote_port.to_api(),
        })),
    };
    if tunnel.to_remote.send(open_frame).await.is_err() {
        guard.mark_closed();
        return Err("tunnel stream closed before open".to_owned());
    }
    let opened = match timeout(OPEN_TIMEOUT, opened_rx).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(why))) => Err(why),
        Ok(Err(_)) => Err("tunnel closed before remote connected".to_owned()),
        Err(_) => Err("remote connection timed out".to_owned()),
    };
    opened?;

    if let Err(error) = stream.set_nodelay(true) {
        log::say(&format!(
            "{destination}:{remote_port}: set_nodelay: {error}"
        ));
    }
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let to_remote = tunnel.to_remote.clone();
    let to_remote_for_writer = tunnel.to_remote.clone();
    let mut write_task = AbortOnDrop::new(tokio::spawn(async move {
        let mut from_remote = from_remote;
        let mut consumed_frames: usize = 0;
        while let Some(input) = from_remote.recv().await {
            match input {
                ConnectionInput::Data(bytes) => {
                    assert!(bytes.len() <= TUNNEL_CHUNK_BYTES);
                    if tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                    consumed_frames += 1;
                    if consumed_frames >= TUNNEL_WINDOW_REFILL_FRAMES {
                        let frames = u32::try_from(consumed_frames).expect("refill batch fits u32");
                        if to_remote_for_writer
                            .send(client_window_update(connection_id, frames))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        consumed_frames = 0;
                    }
                }
                ConnectionInput::HalfClose => {
                    drop(tcp_write.shutdown().await);
                }
                ConnectionInput::Close => break,
            }
        }
        drop(tcp_write.shutdown().await);
    }));

    let mut buffer = vec![0_u8; TUNNEL_CHUNK_BYTES];
    let mut write_done = false;
    let mut abort_write = false;
    loop {
        let permit = tokio::select! {
            joined = &mut write_task, if !write_done => {
                write_done = true;
                check_task_join(&format!("{destination}:{remote_port} writer"), joined);
                drop(to_remote.send(client_close(connection_id)).await);
                guard.mark_closed();
                break;
            }
            acquired = send_credit.acquire() => {
                let Ok(permit) = acquired else {
                    abort_write = true;
                    break;
                };
                permit
            }
        };
        tokio::select! {
            joined = &mut write_task, if !write_done => {
                drop(permit);
                write_done = true;
                check_task_join(&format!("{destination}:{remote_port} writer"), joined);
                drop(to_remote.send(client_close(connection_id)).await);
                guard.mark_closed();
                break;
            }
            result = tcp_read.read(&mut buffer) => {
                match result {
                    Ok(0) => {
                        drop(permit);
                        drop(to_remote.send(client_half_close(connection_id)).await);
                        break;
                    }
                    Ok(read) => {
                        assert!(read > 0);
                        assert!(read <= TUNNEL_CHUNK_BYTES);
                        let frame = TunnelFromClient {
                            frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                                conn_id: connection_id,
                                payload: buffer[..read].to_vec(),
                            })),
                        };
                        if to_remote.send(frame).await.is_err() {
                            drop(permit);
                            abort_write = true;
                            guard.mark_closed();
                            break;
                        }
                        permit.forget();
                    }
                    Err(_) => {
                        drop(permit);
                        drop(to_remote.send(client_close(connection_id)).await);
                        abort_write = true;
                        guard.mark_closed();
                        break;
                    }
                }
            }
        }
    }
    if abort_write {
        drop(write_task);
    } else if !write_done {
        check_task_join(
            &format!("{destination}:{remote_port} writer"),
            write_task.await,
        );
    }
    guard.mark_closed();
    Ok(())
}

async fn drive_client_tunnel(
    destination: &Destination,
    mut incoming: Streaming<TunnelFromServer>,
    connections: Arc<Mutex<HashMap<u64, ClientConnection>>>,
    to_remote: mpsc::Sender<TunnelFromClient>,
) {
    loop {
        let message = match incoming.message().await {
            Ok(Some(message)) => message,
            Ok(None) => break,
            Err(status) => {
                log::say(&format!(
                    "{destination}: tunnel stream ended: {}",
                    destination.said(&status)
                ));
                break;
            }
        };
        let Some(frame) = message.frame else {
            continue;
        };
        match frame {
            ServerFrame::Opened(opened) => {
                let waiter = locked(&connections)
                    .get_mut(&opened.conn_id)
                    .and_then(|connection| connection.opened.take());
                if let Some(waiter) = waiter {
                    drop(waiter.send(Ok(())));
                }
            }
            ServerFrame::Data(data) => {
                if data.payload.len() > TUNNEL_CHUNK_BYTES {
                    log::say(&format!(
                        "{destination}: closing tunnel connection {} with oversized payload ({} bytes)",
                        data.conn_id,
                        data.payload.len()
                    ));
                    close_client_connection_nonblocking(
                        &connections,
                        &to_remote,
                        data.conn_id,
                        Some("tunnel payload exceeded limit".to_owned()),
                    );
                    continue;
                }
                let sender = locked(&connections)
                    .get(&data.conn_id)
                    .map(|connection| connection.input.clone());
                if let Some(sender) = sender {
                    match sender.try_send(ConnectionInput::Data(data.payload)) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            log::say(&format!(
                                "{destination}: closing tunnel connection {} after window overflow",
                                data.conn_id
                            ));
                            close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                data.conn_id,
                                Some("tunnel receive window overflow".to_owned()),
                            );
                        }
                        Err(TrySendError::Closed(_)) => {
                            close_client_connection_nonblocking(
                                &connections,
                                &to_remote,
                                data.conn_id,
                                None,
                            );
                        }
                    }
                }
            }
            ServerFrame::HalfClose(half) => {
                let sender = locked(&connections)
                    .get(&half.conn_id)
                    .map(|connection| connection.input.clone());
                if let Some(sender) = sender
                    && sender.try_send(ConnectionInput::HalfClose).is_err()
                {
                    close_client_connection_nonblocking(
                        &connections,
                        &to_remote,
                        half.conn_id,
                        None,
                    );
                }
            }
            ServerFrame::Close(closed) => {
                let removed = locked(&connections).remove(&closed.conn_id);
                if let Some(connection) = removed {
                    if let Some(waiter) = connection.opened {
                        drop(
                            waiter.send(Err(closed
                                .error
                                .unwrap_or_else(|| "remote closed connection".to_owned()))),
                        );
                    }
                    drop(connection.input.try_send(ConnectionInput::Close));
                }
            }
            ServerFrame::WindowUpdate(update) => {
                let valid = update.frames > 0
                    && usize::try_from(update.frames)
                        .is_ok_and(|frames| frames <= TUNNEL_PENDING_FRAMES_MAX);
                if !valid {
                    close_client_connection_nonblocking(
                        &connections,
                        &to_remote,
                        update.conn_id,
                        Some("invalid tunnel window update".to_owned()),
                    );
                    continue;
                }
                let credit = locked(&connections)
                    .get(&update.conn_id)
                    .map(|connection| Arc::clone(&connection.send_credit));
                if let Some(credit) = credit {
                    grant_bounded_credit(&credit, update.frames);
                }
            }
        }
    }
    let mut guard = locked(&connections);
    for (_, connection) in guard.drain() {
        if let Some(waiter) = connection.opened {
            drop(waiter.send(Err("tunnel disconnected".to_owned())));
        }
        drop(connection.input.try_send(ConnectionInput::Close));
    }
}

fn close_client_connection_nonblocking(
    connections: &Mutex<HashMap<u64, ClientConnection>>,
    to_remote: &mpsc::Sender<TunnelFromClient>,
    connection_id: u64,
    error: Option<String>,
) {
    if let Some(connection) = locked(connections).remove(&connection_id) {
        if let Some(waiter) = connection.opened {
            drop(waiter.send(Err(error.unwrap_or_else(|| "connection closed".to_owned()))));
        }
        drop(connection.input.try_send(ConnectionInput::Close));
        drop(to_remote.try_send(client_close(connection_id)));
    }
}

pub fn serve_tunnel<S>(incoming: S) -> ReceiverStream<Result<TunnelFromServer, Status>>
where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Send + Unpin + 'static,
{
    let (to_client, outgoing) = mpsc::channel(TUNNEL_OUTGOING_FRAMES_MAX);
    tokio::spawn(run_server_tunnel(incoming, to_client));
    ReceiverStream::new(outgoing)
}

struct ServerConnection {
    to_tcp: mpsc::Sender<ServerConnectionInput>,
    send_credit: Arc<Semaphore>,
    _task: AbortOnDrop<()>,
}

enum ServerConnectionInput {
    Data(Vec<u8>),
    HalfClose,
}

async fn run_server_tunnel<S>(
    mut incoming: S,
    to_client: mpsc::Sender<Result<TunnelFromServer, Status>>,
) where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Unpin,
{
    let mut connections: HashMap<u64, ServerConnection> = HashMap::new();
    while let Some(item) = incoming.next().await {
        assert!(connections.len() <= TUNNEL_CONNS_MAX);
        let message = match item {
            Ok(message) => message,
            Err(status) => {
                log::say(&format!("tunnel server stream error: {status}"));
                break;
            }
        };
        let Some(frame) = message.frame else {
            continue;
        };
        match frame {
            ClientFrame::Open(open) => {
                let connection_id = open.conn_id;
                connections.retain(|_, connection| !connection.to_tcp.is_closed());
                if connection_id == 0 {
                    send_server_close_nonblocking(
                        &to_client,
                        connection_id,
                        Some("connection id cannot be 0".to_owned()),
                    );
                    continue;
                }
                if connections.contains_key(&connection_id) {
                    continue;
                }
                if connections.len() >= TUNNEL_CONNS_MAX {
                    send_server_close_nonblocking(
                        &to_client,
                        connection_id,
                        Some(format!(
                            "too many concurrent tunnel connections ({TUNNEL_CONNS_MAX})"
                        )),
                    );
                    continue;
                }
                let host = match RemoteHost::parse(&open.host) {
                    Ok(host) => host,
                    Err(why) => {
                        send_server_close_nonblocking(&to_client, connection_id, Some(why));
                        continue;
                    }
                };
                let port = match Port::of_api(open.port) {
                    Ok(port) => port,
                    Err(why) => {
                        send_server_close_nonblocking(&to_client, connection_id, Some(why));
                        continue;
                    }
                };
                let (to_tcp, from_client) = mpsc::channel(CONNECTION_CHANNEL_CAPACITY);
                let send_credit = Arc::new(Semaphore::new(TUNNEL_PENDING_FRAMES_MAX));
                let task = AbortOnDrop::new(tokio::spawn(run_server_connection(
                    connection_id,
                    host,
                    port,
                    from_client,
                    to_client.clone(),
                    Arc::clone(&send_credit),
                )));
                connections.insert(
                    connection_id,
                    ServerConnection {
                        to_tcp,
                        send_credit,
                        _task: task,
                    },
                );
                assert!(connections.len() <= TUNNEL_CONNS_MAX);
            }
            ClientFrame::Data(data) => {
                if data.payload.len() > TUNNEL_CHUNK_BYTES {
                    connections.remove(&data.conn_id);
                    send_server_close_nonblocking(
                        &to_client,
                        data.conn_id,
                        Some("tunnel chunk exceeded limit".to_owned()),
                    );
                    continue;
                }
                if let Some(connection) = connections.get(&data.conn_id) {
                    match connection
                        .to_tcp
                        .try_send(ServerConnectionInput::Data(data.payload))
                    {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            connections.remove(&data.conn_id);
                            send_server_close_nonblocking(
                                &to_client,
                                data.conn_id,
                                Some("tunnel receive window overflow".to_owned()),
                            );
                        }
                        Err(TrySendError::Closed(_)) => {
                            connections.remove(&data.conn_id);
                        }
                    }
                }
            }
            ClientFrame::HalfClose(half) => {
                if let Some(connection) = connections.get(&half.conn_id)
                    && connection
                        .to_tcp
                        .try_send(ServerConnectionInput::HalfClose)
                        .is_err()
                {
                    connections.remove(&half.conn_id);
                }
            }
            ClientFrame::Close(closed) => {
                connections.remove(&closed.conn_id);
            }
            ClientFrame::WindowUpdate(update) => {
                let valid = update.frames > 0
                    && usize::try_from(update.frames)
                        .is_ok_and(|frames| frames <= TUNNEL_PENDING_FRAMES_MAX);
                if !valid {
                    connections.remove(&update.conn_id);
                    send_server_close_nonblocking(
                        &to_client,
                        update.conn_id,
                        Some("invalid tunnel window update".to_owned()),
                    );
                    continue;
                }
                if let Some(connection) = connections.get(&update.conn_id) {
                    grant_bounded_credit(&connection.send_credit, update.frames);
                }
            }
        }
    }
    connections.clear();
}

fn send_server_close_nonblocking(
    to_client: &mpsc::Sender<Result<TunnelFromServer, Status>>,
    connection_id: u64,
    error: Option<String>,
) {
    if let Err(TrySendError::Full(_)) = to_client.try_send(Ok(server_close(connection_id, error))) {
        log::say(&format!(
            "tunnel server outgoing queue full while closing connection {connection_id}"
        ));
    }
}

async fn run_server_connection(
    connection_id: u64,
    host: RemoteHost,
    port: Port,
    mut from_client: mpsc::Receiver<ServerConnectionInput>,
    to_client: mpsc::Sender<Result<TunnelFromServer, Status>>,
    send_credit: Arc<Semaphore>,
) {
    assert!(connection_id > 0);
    assert!(port.get() > 0);
    let connected = timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((host.as_str(), port.get())),
    )
    .await;
    let stream = match connected {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            drop(
                to_client
                    .send(Ok(server_close(
                        connection_id,
                        Some(format!("{host}:{port}: {error}")),
                    )))
                    .await,
            );
            return;
        }
        Err(_) => {
            drop(
                to_client
                    .send(Ok(server_close(
                        connection_id,
                        Some(format!("{host}:{port}: connection timed out")),
                    )))
                    .await,
            );
            return;
        }
    };
    if let Err(error) = stream.set_nodelay(true) {
        log::say(&format!(
            "tunnel server {host}:{port}: set_nodelay: {error}"
        ));
    }
    let opened = TunnelFromServer {
        frame: Some(ServerFrame::Opened(tunnel_from_server::Opened {
            conn_id: connection_id,
        })),
    };
    if to_client.send(Ok(opened)).await.is_err() {
        return;
    }
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let to_client_for_writer = to_client.clone();
    let writer = AbortOnDrop::new(tokio::spawn(async move {
        let mut consumed_frames: usize = 0;
        while let Some(input) = from_client.recv().await {
            match input {
                ServerConnectionInput::Data(bytes) => {
                    assert!(bytes.len() <= TUNNEL_CHUNK_BYTES);
                    if tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                    consumed_frames += 1;
                    if consumed_frames >= TUNNEL_WINDOW_REFILL_FRAMES {
                        let frames = u32::try_from(consumed_frames).expect("refill batch fits u32");
                        if to_client_for_writer
                            .send(Ok(server_window_update(connection_id, frames)))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        consumed_frames = 0;
                    }
                }
                ServerConnectionInput::HalfClose => {
                    drop(tcp_write.shutdown().await);
                    break;
                }
            }
        }
        drop(tcp_write.shutdown().await);
    }));

    let mut buffer = vec![0_u8; TUNNEL_CHUNK_BYTES];
    let mut sent_close = false;
    let mut abort_writer = false;
    loop {
        let Ok(permit) = send_credit.acquire().await else {
            abort_writer = true;
            break;
        };
        match tcp_read.read(&mut buffer).await {
            Ok(0) => {
                drop(permit);
                drop(to_client.send(Ok(server_half_close(connection_id))).await);
                break;
            }
            Ok(read) => {
                assert!(read > 0);
                assert!(read <= TUNNEL_CHUNK_BYTES);
                let frame = TunnelFromServer {
                    frame: Some(ServerFrame::Data(tunnel_from_server::Data {
                        conn_id: connection_id,
                        payload: buffer[..read].to_vec(),
                    })),
                };
                if to_client.send(Ok(frame)).await.is_err() {
                    drop(permit);
                    abort_writer = true;
                    sent_close = true;
                    break;
                }
                permit.forget();
            }
            Err(error) => {
                drop(permit);
                drop(
                    to_client
                        .send(Ok(server_close(connection_id, Some(error.to_string()))))
                        .await,
                );
                abort_writer = true;
                sent_close = true;
                break;
            }
        }
    }
    if abort_writer {
        drop(writer);
    } else {
        check_task_join(&format!("tunnel server {host}:{port} writer"), writer.await);
    }
    if !sent_close {
        drop(to_client.send(Ok(server_close(connection_id, None))).await);
    }
}

fn grant_bounded_credit(credit: &Semaphore, frames: u32) {
    assert!(frames > 0);
    let requested = usize::try_from(frames).expect("validated frames fits usize");
    assert!(requested <= TUNNEL_PENDING_FRAMES_MAX);
    let available = credit.available_permits();
    let headroom = TUNNEL_PENDING_FRAMES_MAX.saturating_sub(available);
    let grant = requested.min(headroom);
    if grant > 0 {
        credit.add_permits(grant);
    }
    assert!(credit.available_permits() <= TUNNEL_PENDING_FRAMES_MAX);
}

fn check_task_join(context: &str, joined: Result<(), JoinError>) {
    if let Err(error) = joined {
        assert!(!error.is_panic(), "{context}: task panicked: {error}");
    }
}

fn client_half_close(connection_id: u64) -> TunnelFromClient {
    TunnelFromClient {
        frame: Some(ClientFrame::HalfClose(tunnel_from_client::HalfClose {
            conn_id: connection_id,
        })),
    }
}

fn client_close(connection_id: u64) -> TunnelFromClient {
    TunnelFromClient {
        frame: Some(ClientFrame::Close(tunnel_from_client::Close {
            conn_id: connection_id,
        })),
    }
}

fn client_window_update(connection_id: u64, frames: u32) -> TunnelFromClient {
    assert!(frames > 0);
    TunnelFromClient {
        frame: Some(ClientFrame::WindowUpdate(
            tunnel_from_client::WindowUpdate {
                conn_id: connection_id,
                frames,
            },
        )),
    }
}

fn server_half_close(connection_id: u64) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::HalfClose(tunnel_from_server::HalfClose {
            conn_id: connection_id,
        })),
    }
}

fn server_close(connection_id: u64, error: Option<String>) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::Close(tunnel_from_server::Close {
            conn_id: connection_id,
            error,
        })),
    }
}

fn server_window_update(connection_id: u64, frames: u32) -> TunnelFromServer {
    assert!(frames > 0);
    TunnelFromServer {
        frame: Some(ServerFrame::WindowUpdate(
            tunnel_from_server::WindowUpdate {
                conn_id: connection_id,
                frames,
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
        client_tx.send(Ok(client_half_close(1))).await.unwrap();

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
        client_tx.send(Ok(client_half_close(2))).await.unwrap();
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
}

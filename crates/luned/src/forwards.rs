use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lune_domain::mux::TerminalKey;
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, Port, RemoteHost, TUNNEL_CHUNK_BYTES, TUNNEL_CONNS_MAX,
    TUNNEL_PENDING_FRAMES_MAX, clean_process_name,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};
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

const OPEN_WAIT: Duration = Duration::from_secs(6);

const _: () = {
    assert!(!CONNECT_TIMEOUT.is_zero());
    assert!(OPEN_WAIT.as_millis() > CONNECT_TIMEOUT.as_millis());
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
    Id(u64),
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
    pub id: u64,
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
        ActiveForward {
            id: self.id,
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
    conns: Arc<Mutex<ClientConns>>,
    next_conn: AtomicU64,
    closed: Arc<AtomicBool>,
    _reader: AbortOnDrop<()>,
    _permit: OwnedSemaphorePermit,
}

impl TunnelHandle {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.to_remote.is_closed()
    }
}

#[derive(Default)]
struct ClientConns {
    opening: HashMap<u64, oneshot::Sender<Result<(), String>>>,
    active: HashMap<u64, mpsc::Sender<ConnInput>>,
}

enum ConnInput {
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
            if let Some(existing) = state.forwards.iter().find(|running| {
                let e = &running.entry;
                e.destination == spec.destination
                    && e.remote_host == spec.remote_host
                    && e.remote_port == spec.remote_port
                    && spec.local_port.is_none_or(|port| port == e.local_port)
                    && (!spec.explicit_bind || e.bind_address == spec.bind_address)
            }) {
                return Ok((existing.entry.clone(), true));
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
            if let Some(existing) = state.forwards.iter().find(|running| {
                let e = &running.entry;
                e.destination == spec.destination
                    && e.remote_host == spec.remote_host
                    && e.remote_port == spec.remote_port
                    && spec.local_port.is_none_or(|port| port == e.local_port)
                    && (!spec.explicit_bind || e.bind_address == spec.bind_address)
            }) {
                return Ok((existing.entry.clone(), true));
            }
            if state.forwards.len() >= FORWARDS_MAX {
                return Err(OpenError::TooManyForwards);
            }
            state.next_id = state.next_id.wrapping_add(1).max(1);
            let id = state.next_id;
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
            state.forwards.retain(|running| {
                let entry = &running.entry;
                match target {
                    CloseTarget::Id(id) => entry.id != *id,
                    CloseTarget::ByPort { destination, port } => {
                        let dest_matches = destination
                            .as_ref()
                            .is_none_or(|dest| *dest == entry.destination);
                        let port_matches = entry.local_port == *port || entry.remote_port == *port;
                        !(dest_matches && port_matches)
                    }
                    CloseTarget::All { destination } => destination
                        .as_ref()
                        .is_some_and(|dest| *dest != entry.destination),
                }
            });
            let closed = before.saturating_sub(state.forwards.len());
            prune_unused_tunnels(&mut state);
            (
                u32::try_from(closed).unwrap_or(u32::MAX),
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
            (state.forwards.len() != before).then(|| snapshot_locked(&state))
        };
        if let Some(snapshot) = snapshot {
            self.publish(snapshot);
        }
    }

    #[must_use]
    pub fn list(&self, destination: Option<&Destination>) -> Vec<ActiveForward> {
        let state = locked(&self.state);
        state
            .forwards
            .iter()
            .filter(|running| destination.is_none_or(|dest| running.entry.destination == *dest))
            .map(|running| running.entry.to_api())
            .collect()
    }

    fn publish(&self, snapshot: Vec<ActiveForward>) {
        self.active.store(!snapshot.is_empty(), Ordering::Relaxed);
        let _ = self.core.send(CoreCommand::Forwards(snapshot));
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
        let (to_remote, outgoing) = mpsc::channel::<TunnelFromClient>(TUNNEL_PENDING_FRAMES_MAX);
        let response = daemon
            .tunnel(ReceiverStream::new(outgoing))
            .await
            .map_err(|status| destination.said(&status))?;
        let incoming = response.into_inner();
        let conns = Arc::new(Mutex::new(ClientConns::default()));
        let closed = Arc::new(AtomicBool::new(false));
        let reader_conns = Arc::clone(&conns);
        let reader_closed = Arc::clone(&closed);
        let manager = Arc::clone(self);
        let reader_dest = destination.clone();
        let reader = AbortOnDrop::new(tokio::spawn(async move {
            drive_client_tunnel(incoming, reader_conns).await;
            reader_closed.store(true, Ordering::Release);
            manager.drop_closed_tunnel(&reader_dest);
        }));
        let handle = Arc::new(TunnelHandle {
            to_remote,
            conns,
            next_conn: AtomicU64::new(1),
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

async fn accept_loop(
    manager: Arc<Forwards>,
    listener: TcpListener,
    destination: Destination,
    remote_host: RemoteHost,
    remote_port: Port,
) {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                log::say(&format!(
                    "{destination}: port forward accept failed: {error}"
                ));
                return;
            }
        };
        let manager = Arc::clone(&manager);
        let destination = destination.clone();
        let remote_host = remote_host.clone();
        tokio::spawn(async move {
            if let Err(why) =
                proxy_local_connection(&manager, stream, &destination, &remote_host, remote_port)
                    .await
            {
                log::say(&format!("{destination}:{remote_port}: {why}"));
            }
        });
    }
}

async fn proxy_local_connection(
    manager: &Arc<Forwards>,
    stream: TcpStream,
    destination: &Destination,
    remote_host: &RemoteHost,
    remote_port: Port,
) -> Result<(), String> {
    let tunnel = manager.tunnel_for(destination).await?;
    let (conn_id, opened_rx, from_remote) = {
        let mut conns = locked(&tunnel.conns);
        if conns.opening.len() + conns.active.len() >= TUNNEL_CONNS_MAX {
            return Err(format!(
                "tunnel reached at most {TUNNEL_CONNS_MAX} concurrent connections"
            ));
        }
        let conn_id = tunnel.next_conn.fetch_add(1, Ordering::Relaxed);
        let (opened_tx, opened_rx) = oneshot::channel();
        let (input_tx, input_rx) = mpsc::channel(TUNNEL_PENDING_FRAMES_MAX);
        conns.opening.insert(conn_id, opened_tx);
        conns.active.insert(conn_id, input_tx);
        (conn_id, opened_rx, input_rx)
    };
    let open_frame = TunnelFromClient {
        frame: Some(ClientFrame::Open(tunnel_from_client::Open {
            conn_id,
            host: remote_host.as_str().to_owned(),
            port: remote_port.to_api(),
        })),
    };
    if tunnel.to_remote.send(open_frame).await.is_err() {
        cleanup_client_conn(&tunnel.conns, conn_id);
        return Err("tunnel stream closed before open".to_owned());
    }
    let opened = match timeout(OPEN_WAIT, opened_rx).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(why))) => Err(why),
        Ok(Err(_)) => Err("tunnel closed before remote connected".to_owned()),
        Err(_) => Err("remote connection timed out".to_owned()),
    };
    if let Err(why) = opened {
        cleanup_client_conn(&tunnel.conns, conn_id);
        return Err(why);
    }

    let _ = stream.set_nodelay(true);
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let to_remote = tunnel.to_remote.clone();
    let conns_for_read = Arc::clone(&tunnel.conns);
    let mut write_task = tokio::spawn(async move {
        let mut from_remote = from_remote;
        while let Some(input) = from_remote.recv().await {
            match input {
                ConnInput::Data(bytes) => {
                    if tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                ConnInput::HalfClose => {
                    let _ = tcp_write.shutdown().await;
                }
                ConnInput::Close => break,
            }
        }
        let _ = tcp_write.shutdown().await;
    });

    let mut buf = vec![0_u8; TUNNEL_CHUNK_BYTES];
    let mut write_done = false;
    loop {
        tokio::select! {
            _ = &mut write_task, if !write_done => {
                write_done = true;
                let _ = to_remote
                    .send(TunnelFromClient {
                        frame: Some(ClientFrame::Close(tunnel_from_client::Close { conn_id })),
                    })
                    .await;
                break;
            }
            result = tcp_read.read(&mut buf) => {
                match result {
                    Ok(0) => {
                        let _ = to_remote
                            .send(TunnelFromClient {
                                frame: Some(ClientFrame::HalfClose(tunnel_from_client::HalfClose {
                                    conn_id,
                                })),
                            })
                            .await;
                        break;
                    }
                    Ok(read) => {
                        let frame = TunnelFromClient {
                            frame: Some(ClientFrame::Data(tunnel_from_client::Data {
                                conn_id,
                                payload: buf[..read].to_vec(),
                            })),
                        };
                        if to_remote.send(frame).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = to_remote
                            .send(TunnelFromClient {
                                frame: Some(ClientFrame::Close(tunnel_from_client::Close { conn_id })),
                            })
                            .await;
                        write_task.abort();
                        write_done = true;
                        break;
                    }
                }
            }
        }
    }
    if !write_done {
        let _ = write_task.await;
    }
    cleanup_client_conn(&conns_for_read, conn_id);
    Ok(())
}

fn cleanup_client_conn(conns: &Mutex<ClientConns>, conn_id: u64) {
    let mut conns = locked(conns);
    conns.opening.remove(&conn_id);
    conns.active.remove(&conn_id);
}

async fn drive_client_tunnel(
    mut incoming: Streaming<TunnelFromServer>,
    conns: Arc<Mutex<ClientConns>>,
) {
    while let Ok(Some(message)) = incoming.message().await {
        let Some(frame) = message.frame else {
            continue;
        };
        match frame {
            ServerFrame::Opened(opened) => {
                if let Some(waiter) = locked(&conns).opening.remove(&opened.conn_id) {
                    let _ = waiter.send(Ok(()));
                }
            }
            ServerFrame::Data(data) => {
                let tx = locked(&conns).active.get(&data.conn_id).cloned();
                if let Some(tx) = tx
                    && tx.send(ConnInput::Data(data.payload)).await.is_err()
                {
                    cleanup_client_conn(&conns, data.conn_id);
                }
            }
            ServerFrame::HalfClose(half) => {
                let tx = locked(&conns).active.get(&half.conn_id).cloned();
                if let Some(tx) = tx {
                    let _ = tx.send(ConnInput::HalfClose).await;
                }
            }
            ServerFrame::Close(closed) => {
                let (waiter, tx) = {
                    let mut guard = locked(&conns);
                    (
                        guard.opening.remove(&closed.conn_id),
                        guard.active.remove(&closed.conn_id),
                    )
                };
                if let Some(waiter) = waiter {
                    let _ = waiter.send(Err(closed
                        .error
                        .clone()
                        .unwrap_or_else(|| "remote closed connection".to_owned())));
                }
                if let Some(tx) = tx {
                    let _ = tx.send(ConnInput::Close).await;
                }
            }
        }
    }
    let mut guard = locked(&conns);
    for (_, waiter) in guard.opening.drain() {
        let _ = waiter.send(Err("tunnel disconnected".to_owned()));
    }
    guard.active.clear();
}

pub fn serve_tunnel<S>(incoming: S) -> ReceiverStream<Result<TunnelFromServer, Status>>
where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Send + Unpin + 'static,
{
    let (out_tx, out_rx) = mpsc::channel(TUNNEL_PENDING_FRAMES_MAX);
    tokio::spawn(run_server_tunnel(incoming, out_tx));
    ReceiverStream::new(out_rx)
}

struct ServerConn {
    to_tcp: mpsc::Sender<ServerConnInput>,
    _task: AbortOnDrop<()>,
}

enum ServerConnInput {
    Data(Vec<u8>),
    HalfClose,
}

async fn run_server_tunnel<S>(
    mut incoming: S,
    out_tx: mpsc::Sender<Result<TunnelFromServer, Status>>,
) where
    S: Stream<Item = Result<TunnelFromClient, Status>> + Unpin,
{
    let mut conns: HashMap<u64, ServerConn> = HashMap::new();
    while let Some(item) = incoming.next().await {
        let Ok(message) = item else {
            break;
        };
        let Some(frame) = message.frame else {
            continue;
        };
        match frame {
            ClientFrame::Open(open) => {
                let conn_id = open.conn_id;
                conns.retain(|_, conn| !conn.to_tcp.is_closed());
                if conns.contains_key(&conn_id) {
                    continue;
                }
                if conns.len() >= TUNNEL_CONNS_MAX {
                    let _ = out_tx
                        .send(Ok(server_close(
                            conn_id,
                            Some(format!(
                                "too many concurrent tunnel connections ({TUNNEL_CONNS_MAX})"
                            )),
                        )))
                        .await;
                    continue;
                }
                let host = match RemoteHost::parse(&open.host) {
                    Ok(host) => host,
                    Err(why) => {
                        let _ = out_tx.send(Ok(server_close(conn_id, Some(why)))).await;
                        continue;
                    }
                };
                let port = match Port::of_api(open.port) {
                    Ok(port) => port,
                    Err(why) => {
                        let _ = out_tx.send(Ok(server_close(conn_id, Some(why)))).await;
                        continue;
                    }
                };
                let (to_tcp, from_client) = mpsc::channel(TUNNEL_PENDING_FRAMES_MAX);
                let out_clone = out_tx.clone();
                let task = AbortOnDrop::new(tokio::spawn(run_server_conn(
                    conn_id,
                    host,
                    port,
                    from_client,
                    out_clone,
                )));
                conns.insert(
                    conn_id,
                    ServerConn {
                        to_tcp,
                        _task: task,
                    },
                );
            }
            ClientFrame::Data(data) => {
                if data.payload.len() > TUNNEL_CHUNK_BYTES * 2 {
                    conns.remove(&data.conn_id);
                    let _ = out_tx
                        .send(Ok(server_close(
                            data.conn_id,
                            Some("tunnel chunk exceeded limit".to_owned()),
                        )))
                        .await;
                    continue;
                }
                if let Some(conn) = conns.get(&data.conn_id)
                    && conn
                        .to_tcp
                        .send(ServerConnInput::Data(data.payload))
                        .await
                        .is_err()
                {
                    conns.remove(&data.conn_id);
                }
            }
            ClientFrame::HalfClose(half) => {
                if let Some(conn) = conns.get(&half.conn_id) {
                    let _ = conn.to_tcp.send(ServerConnInput::HalfClose).await;
                }
            }
            ClientFrame::Close(closed) => {
                conns.remove(&closed.conn_id);
            }
        }
    }
    conns.clear();
}

async fn run_server_conn(
    conn_id: u64,
    host: RemoteHost,
    port: Port,
    mut from_client: mpsc::Receiver<ServerConnInput>,
    out_tx: mpsc::Sender<Result<TunnelFromServer, Status>>,
) {
    let connected = timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((host.as_str(), port.get())),
    )
    .await;
    let stream = match connected {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            let _ = out_tx
                .send(Ok(server_close(
                    conn_id,
                    Some(format!("{host}:{port}: {error}")),
                )))
                .await;
            return;
        }
        Err(_) => {
            let _ = out_tx
                .send(Ok(server_close(
                    conn_id,
                    Some(format!("{host}:{port}: connection timed out")),
                )))
                .await;
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    let opened = TunnelFromServer {
        frame: Some(ServerFrame::Opened(tunnel_from_server::Opened { conn_id })),
    };
    if out_tx.send(Ok(opened)).await.is_err() {
        return;
    }
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    let writer = tokio::spawn(async move {
        while let Some(input) = from_client.recv().await {
            match input {
                ServerConnInput::Data(bytes) => {
                    if tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                ServerConnInput::HalfClose => {
                    let _ = tcp_write.shutdown().await;
                    break;
                }
            }
        }
        let _ = tcp_write.shutdown().await;
    });

    let mut buf = vec![0_u8; TUNNEL_CHUNK_BYTES];
    loop {
        match tcp_read.read(&mut buf).await {
            Ok(0) => {
                let _ = out_tx
                    .send(Ok(TunnelFromServer {
                        frame: Some(ServerFrame::HalfClose(tunnel_from_server::HalfClose {
                            conn_id,
                        })),
                    }))
                    .await;
                break;
            }
            Ok(read) => {
                let frame = TunnelFromServer {
                    frame: Some(ServerFrame::Data(tunnel_from_server::Data {
                        conn_id,
                        payload: buf[..read].to_vec(),
                    })),
                };
                if out_tx.send(Ok(frame)).await.is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = out_tx
                    .send(Ok(server_close(conn_id, Some(error.to_string()))))
                    .await;
                break;
            }
        }
    }
    let _ = writer.await;
    let _ = out_tx.send(Ok(server_close(conn_id, None))).await;
}

fn server_close(conn_id: u64, error: Option<String>) -> TunnelFromServer {
    TunnelFromServer {
        frame: Some(ServerFrame::Close(tunnel_from_server::Close {
            conn_id,
            error,
        })),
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
                let mut buf = [0_u8; 64];
                if let Ok(read) = stream.read(&mut buf).await {
                    let _ = stream.write_all(&buf[..read]).await;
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
        client_tx
            .send(Ok(TunnelFromClient {
                frame: Some(ClientFrame::HalfClose(tunnel_from_client::HalfClose {
                    conn_id: 1,
                })),
            }))
            .await
            .unwrap();

        let mut received = Vec::new();
        while let Some(Ok(msg)) = server_stream.next().await {
            match msg.frame {
                Some(ServerFrame::Data(data)) => received.extend_from_slice(&data.payload),
                Some(ServerFrame::HalfClose(_) | ServerFrame::Close(_)) => break,
                _ => {}
            }
        }
        assert_eq!(received, b"hello lune");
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

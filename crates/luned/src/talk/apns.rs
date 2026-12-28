use std::fmt;
use std::fs::OpenOptions;
use std::io::Read as _;
#[cfg(test)]
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http2::SendRequest;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use lune_protocol::machine::MachineId;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey as _;
use rustix::fs::OFlags;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use super::push::{CauseKey, PushNotice, PushOutcome, PushTransport};
use crate::devices;
use crate::log;
use crate::notifications::{self, ApnsConfig, AppleId, NotificationsConfig};
use crate::push_devices::{
    BundleId, PUSH_DEVICES_MAX, PushDeviceStore, PushEnvironment, PushRegistration,
};

const KEY_BYTES_MAX: u64 = 16 * 1024;
const APNS_PAYLOAD_BYTES_MAX: usize = 4 * 1024;
const RESPONSE_BYTES_MAX: usize = 4 * 1024;
const IN_FLIGHT_MAX: usize = 16;
const DEVICE_FANOUT_MAX: usize = PUSH_DEVICES_MAX;
const JWT_TTL: Duration = Duration::from_mins(50);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const H2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
const H2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const APNS_PORT: u16 = 443;

const _: () = assert!(KEY_BYTES_MAX > 0);
const _: () = assert!(APNS_PAYLOAD_BYTES_MAX > 0);
const _: () = assert!(RESPONSE_BYTES_MAX > 0);
const _: () = assert!(IN_FLIGHT_MAX > 0);
const _: () = assert!(DEVICE_FANOUT_MAX > 0);

struct PooledConnection {
    generation: u64,
    sender: SendRequest<Full<Bytes>>,
}

enum SlotState {
    Open {
        next_generation: u64,
        connection: Option<PooledConnection>,
    },
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectionOrigin {
    Fresh,
    Reused,
}

struct AcquiredConnection {
    generation: u64,
    sender: SendRequest<Full<Bytes>>,
    origin: ConnectionOrigin,
}

enum CacheLookup {
    Hit(AcquiredConnection),
    Miss,
    Closed,
}

enum AcquireError {
    Closed,
    Connect(String),
}

enum AttemptFailure {
    Retryable(String),
    Fatal(String),
}

impl AttemptFailure {
    fn into_message(self) -> String {
        match self {
            Self::Retryable(message) | Self::Fatal(message) => message,
        }
    }
}

async fn wait_closed(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|&closed| closed).await;
}

struct HostSlot {
    state: Mutex<SlotState>,
    connect_lock: AsyncMutex<()>,
}

impl HostSlot {
    fn new() -> Self {
        Self {
            state: Mutex::new(SlotState::Open {
                next_generation: 1,
                connection: None,
            }),
            connect_lock: AsyncMutex::new(()),
        }
    }

    fn try_cached(&self) -> CacheLookup {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *guard {
            SlotState::Closed => CacheLookup::Closed,
            SlotState::Open { connection, .. } => {
                if let Some(conn) = connection.as_ref() {
                    if !conn.sender.is_closed() {
                        return CacheLookup::Hit(AcquiredConnection {
                            generation: conn.generation,
                            sender: conn.sender.clone(),
                            origin: ConnectionOrigin::Reused,
                        });
                    }
                    *connection = None;
                }
                CacheLookup::Miss
            }
        }
    }

    async fn acquire(
        &self,
        endpoint: &Endpoint,
        environment: PushEnvironment,
        shutdown: &watch::Sender<bool>,
    ) -> Result<AcquiredConnection, AcquireError> {
        match self.try_cached() {
            CacheLookup::Hit(conn) => return Ok(conn),
            CacheLookup::Closed => return Err(AcquireError::Closed),
            CacheLookup::Miss => {}
        }
        let mut shutdown_rx = shutdown.subscribe();
        let _connect_guard = tokio::select! {
            biased;
            () = wait_closed(&mut shutdown_rx) => return Err(AcquireError::Closed),
            guard = self.connect_lock.lock() => guard,
        };
        match self.try_cached() {
            CacheLookup::Hit(conn) => return Ok(conn),
            CacheLookup::Closed => return Err(AcquireError::Closed),
            CacheLookup::Miss => {}
        }
        let sender = tokio::select! {
            biased;
            () = wait_closed(&mut shutdown_rx) => return Err(AcquireError::Closed),
            result = connect_endpoint(endpoint, environment, shutdown) => {
                result.map_err(AcquireError::Connect)?
            }
        };
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *guard {
            SlotState::Closed => Err(AcquireError::Closed),
            SlotState::Open {
                next_generation,
                connection,
            } => {
                let generation = *next_generation;
                *next_generation = generation.wrapping_add(1);
                let cloned = sender.clone();
                *connection = Some(PooledConnection { generation, sender });
                Ok(AcquiredConnection {
                    generation,
                    sender: cloned,
                    origin: ConnectionOrigin::Fresh,
                })
            }
        }
    }

    fn evict_if_matches(&self, generation: u64) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SlotState::Open { connection, .. } = &mut *guard
            && connection
                .as_ref()
                .is_some_and(|conn| conn.generation == generation)
        {
            *connection = None;
        }
    }

    fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = SlotState::Closed;
    }
}

struct ConnectionPool {
    sandbox: HostSlot,
    production: HostSlot,
    shutdown: watch::Sender<bool>,
}

impl ConnectionPool {
    fn new() -> Self {
        let (shutdown, _) = watch::channel(false);
        Self {
            sandbox: HostSlot::new(),
            production: HostSlot::new(),
            shutdown,
        }
    }

    fn slot(&self, environment: PushEnvironment) -> &HostSlot {
        match environment {
            PushEnvironment::Sandbox => &self.sandbox,
            PushEnvironment::Production => &self.production,
        }
    }

    fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    fn close_all(&self) {
        self.sandbox.close();
        self.production.close();
        self.shutdown.send_replace(true);
    }
}

#[derive(Serialize)]
struct JwtHeader<'a> {
    alg: &'static str,
    kid: &'a str,
}

#[derive(Serialize)]
struct JwtClaims<'a> {
    iss: &'a str,
    iat: u64,
}

struct CachedJwt {
    issued_at: SystemTime,
    token: String,
}

pub struct JwtSigner {
    signing_key: SigningKey,
    key_id: AppleId,
    team_id: AppleId,
    cached: Mutex<Option<CachedJwt>>,
}

impl fmt::Debug for JwtSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JwtSigner")
            .field("key_id", &self.key_id)
            .field("team_id", &self.team_id)
            .field("signing_key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl JwtSigner {
    pub fn from_pem_file(path: &Path, key_id: AppleId, team_id: AppleId) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(OFlags::NONBLOCK.bits().cast_signed())
            .open(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        devices::owned_and_private(&file).map_err(|why| format!("{}: {why}", path.display()))?;
        let mut pem = Vec::new();
        file.take(KEY_BYTES_MAX + 1)
            .read_to_end(&mut pem)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let len = u64::try_from(pem.len()).expect("key length fits u64");
        if len > KEY_BYTES_MAX {
            return Err(format!("{}: exceeds {KEY_BYTES_MAX} bytes", path.display()));
        }
        let pem_text = String::from_utf8(pem)
            .map_err(|_| format!("{}: is not valid UTF-8", path.display()))?;
        Self::from_pem_str(&pem_text, key_id, team_id)
    }

    pub fn from_pem_str(pem: &str, key_id: AppleId, team_id: AppleId) -> Result<Self, String> {
        let signing_key = SigningKey::from_pkcs8_pem(pem)
            .map_err(|_| "invalid PKCS#8 P-256 private key".to_owned())?;
        Ok(Self {
            signing_key,
            key_id,
            team_id,
            cached: Mutex::new(None),
        })
    }

    pub fn invalidate(&self) {
        let mut guard = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = None;
    }

    pub fn token_at(&self, now: SystemTime) -> Result<String, String> {
        let mut guard = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = guard.as_ref()
            && let Ok(elapsed) = now.duration_since(cached.issued_at)
            && elapsed < JWT_TTL
        {
            return Ok(cached.token.clone());
        }
        let iat = now
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "system clock is before UNIX_EPOCH".to_owned())?
            .as_secs();
        let header_json = serde_json::to_vec(&JwtHeader {
            alg: "ES256",
            kid: self.key_id.as_str(),
        })
        .map_err(|error| format!("jwt header serialization failed: {error}"))?;
        let claims_json = serde_json::to_vec(&JwtClaims {
            iss: self.team_id.as_str(),
            iat,
        })
        .map_err(|error| format!("jwt claims serialization failed: {error}"))?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header_json),
            URL_SAFE_NO_PAD.encode(claims_json)
        );
        let signature: Signature = self.signing_key.sign(signing_input.as_bytes());
        let encoded_sig = URL_SAFE_NO_PAD.encode(signature.to_bytes());
        let token = format!("{signing_input}.{encoded_sig}");
        *guard = Some(CachedJwt {
            issued_at: now,
            token: token.clone(),
        });
        Ok(token)
    }
}

#[derive(Serialize)]
struct ApnsPayload<'a> {
    aps: Aps<'a>,
    lune: LuneUserInfo<'a>,
}

#[derive(Serialize)]
struct Aps<'a> {
    alert: ApsAlert<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound: Option<&'static str>,
}

#[derive(Serialize)]
struct ApsAlert<'a> {
    title: &'a str,
    body: &'a str,
}

#[derive(Serialize)]
struct LuneTerminal {
    terminal_id: NonZeroU32,
    terminal_made: String,
}

#[derive(Serialize)]
struct LuneContext<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LuneUserInfo<'a> {
    FlowPaused {
        #[serde(flatten)]
        context: LuneContext<'a>,
    },
    AgentWaiting {
        #[serde(flatten)]
        context: LuneContext<'a>,
        #[serde(flatten)]
        terminal: Option<LuneTerminal>,
    },
}

fn trimmed_non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[derive(Deserialize)]
struct ApnsErrorBody {
    reason: Option<String>,
}

#[derive(Clone)]
enum Endpoint {
    Apple {
        tls: TlsConnector,
    },
    #[cfg(test)]
    PlainHttp2 {
        addr: SocketAddr,
    },
}

#[derive(Clone)]
enum Allowlist {
    File(PathBuf),
    #[cfg(test)]
    AllowAll,
}

pub struct ApnsTransport {
    signer: Arc<JwtSigner>,
    store: Arc<PushDeviceStore>,
    allowlist: Allowlist,
    default_bundle_id: BundleId,
    machine_name: Option<String>,
    machine_id: Option<MachineId>,
    endpoint: Endpoint,
    pool: Arc<ConnectionPool>,
    runtime: Handle,
    in_flight: Arc<Semaphore>,
    load_notifications: Arc<dyn Fn() -> NotificationsConfig + Send + Sync>,
}

impl Drop for ApnsTransport {
    fn drop(&mut self) {
        self.pool.close_all();
    }
}

#[cfg(test)]
pub(crate) struct TestApnsOptions {
    pub(crate) devices_file: Option<PathBuf>,
    pub(crate) default_bundle_id: BundleId,
    pub(crate) machine_name: Option<String>,
    pub(crate) machine_id: Option<MachineId>,
    pub(crate) config: NotificationsConfig,
}

impl ApnsTransport {
    pub fn new(
        config: &ApnsConfig,
        store: Arc<PushDeviceStore>,
        devices_file: PathBuf,
        machine_name: Option<String>,
        machine_id: Option<MachineId>,
        runtime: Handle,
    ) -> Result<Self, String> {
        let signer = Arc::new(JwtSigner::from_pem_file(
            &config.key_path,
            config.key_id.clone(),
            config.team_id.clone(),
        )?);
        let tls = build_tls_connector()?;
        Ok(Self {
            signer,
            store,
            allowlist: Allowlist::File(devices_file),
            default_bundle_id: config.bundle_id.clone(),
            machine_name,
            machine_id,
            endpoint: Endpoint::Apple { tls },
            pool: Arc::new(ConnectionPool::new()),
            runtime,
            in_flight: Arc::new(Semaphore::new(IN_FLIGHT_MAX)),
            load_notifications: Arc::new(|| notifications::load().config),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        signer: Arc<JwtSigner>,
        store: Arc<PushDeviceStore>,
        addr: SocketAddr,
        runtime: Handle,
        options: TestApnsOptions,
    ) -> Self {
        let allowlist = match options.devices_file {
            Some(path) => Allowlist::File(path),
            None => Allowlist::AllowAll,
        };
        let config = options.config;
        Self {
            signer,
            store,
            allowlist,
            default_bundle_id: options.default_bundle_id,
            machine_name: options.machine_name,
            machine_id: options.machine_id,
            endpoint: Endpoint::PlainHttp2 { addr },
            pool: Arc::new(ConnectionPool::new()),
            runtime,
            in_flight: Arc::new(Semaphore::new(IN_FLIGHT_MAX)),
            load_notifications: Arc::new(move || config.clone()),
        }
    }

    pub fn build_payload(
        notice: &PushNotice,
        machine_name: Option<&str>,
        machine_id: Option<MachineId>,
        sound_enabled: bool,
    ) -> Result<Vec<u8>, String> {
        let machine = machine_name.and_then(trimmed_non_empty);
        let machine_id = machine_id.map(|id| id.to_string());
        let project = notice.project.as_deref().and_then(trimmed_non_empty);
        let worktree = notice.worktree.as_deref().and_then(trimmed_non_empty);
        let serialize = |project, worktree| {
            let context = LuneContext {
                machine,
                machine_id: machine_id.as_deref(),
                project,
                worktree,
            };
            let lune = match notice.cause {
                CauseKey::Auth { .. } | CauseKey::Worktree { .. } => {
                    LuneUserInfo::FlowPaused { context }
                }
                CauseKey::Agent { .. } => LuneUserInfo::AgentWaiting {
                    context,
                    terminal: notice.terminal.map(|terminal| LuneTerminal {
                        terminal_id: terminal.id,
                        terminal_made: terminal.made.nanos().to_string(),
                    }),
                },
            };
            let payload = ApnsPayload {
                aps: Aps {
                    alert: ApsAlert {
                        title: &notice.title,
                        body: &notice.body,
                    },
                    sound: sound_enabled.then_some("default"),
                },
                lune,
            };
            serde_json::to_vec(&payload)
                .map_err(|error| format!("apns payload not serialized: {error}"))
        };

        let bytes = serialize(project, worktree)?;
        if bytes.len() <= APNS_PAYLOAD_BYTES_MAX {
            return Ok(bytes);
        }
        if worktree.is_some() {
            let without_worktree = serialize(project, None)?;
            if without_worktree.len() <= APNS_PAYLOAD_BYTES_MAX {
                return Ok(without_worktree);
            }
        }
        if project.is_some() {
            let without_place = serialize(None, None)?;
            if without_place.len() <= APNS_PAYLOAD_BYTES_MAX {
                return Ok(without_place);
            }
        }
        Err(format!(
            "apns payload exceeds {APNS_PAYLOAD_BYTES_MAX} bytes ({} bytes)",
            bytes.len()
        ))
    }
}

impl PushTransport for ApnsTransport {
    fn send(&self, notice: &PushNotice) -> Result<PushOutcome, String> {
        let config = (self.load_notifications)();
        if !config.allows_push(notice.category, self.machine_name.as_deref()) {
            return Ok(PushOutcome::Sent);
        }
        let registrations = self.store.snapshot();
        if registrations.is_empty() {
            return Ok(PushOutcome::Sent);
        }
        let Ok(permit) = Arc::clone(&self.in_flight).try_acquire_owned() else {
            log::say("apns: delivery queue full; dropping push");
            return Ok(PushOutcome::Sent);
        };
        let sound_enabled = config.push_sound_enabled(notice.category);
        let payload = Bytes::from(Self::build_payload(
            notice,
            self.machine_name.as_deref(),
            self.machine_id,
            sound_enabled,
        )?);
        let jwt = self.signer.token_at(SystemTime::now())?;
        let job = DeliveryJob {
            registrations,
            payload,
            jwt,
            signer: Arc::clone(&self.signer),
            default_bundle_id: self.default_bundle_id.clone(),
            endpoint: self.endpoint.clone(),
            pool: Arc::clone(&self.pool),
            allowlist: self.allowlist.clone(),
            store: Arc::clone(&self.store),
        };

        self.runtime.spawn(async move {
            let _permit = permit;
            deliver_all(job).await;
        });
        Ok(PushOutcome::Sent)
    }
}

struct DeliveryJob {
    registrations: Vec<PushRegistration>,
    payload: Bytes,
    jwt: String,
    signer: Arc<JwtSigner>,
    default_bundle_id: BundleId,
    endpoint: Endpoint,
    pool: Arc<ConnectionPool>,
    allowlist: Allowlist,
    store: Arc<PushDeviceStore>,
}

async fn deliver_all(job: DeliveryJob) {
    let DeliveryJob {
        registrations,
        payload,
        jwt,
        signer,
        default_bundle_id,
        endpoint,
        pool,
        allowlist,
        store,
    } = job;
    let registrations = match allowlist {
        Allowlist::File(path) => {
            match tokio::task::spawn_blocking(move || devices::allowed(&path)).await {
                Ok(Ok(allowed)) => registrations
                    .into_iter()
                    .filter(|reg| allowed.lets_in(&reg.device))
                    .collect::<Vec<_>>(),
                Ok(Err(why)) => {
                    log::say(&format!("apns: allowlist not read ({why}); skipping push"));
                    return;
                }
                Err(error) => {
                    log::say(&format!("apns: allowlist task failed: {error}"));
                    return;
                }
            }
        }
        #[cfg(test)]
        Allowlist::AllowAll => registrations,
    };
    if registrations.is_empty() {
        return;
    }

    let jwt: Arc<str> = Arc::from(jwt);
    let default_bundle_id = Arc::new(default_bundle_id);
    let mut tasks = JoinSet::new();

    for reg in registrations {
        if tasks.len() >= DEVICE_FANOUT_MAX {
            let _ = tasks.join_next().await;
        }
        let endpoint = endpoint.clone();
        let pool = Arc::clone(&pool);
        let jwt = Arc::clone(&jwt);
        let default_bundle_id = Arc::clone(&default_bundle_id);
        let payload = payload.clone();
        let signer = Arc::clone(&signer);
        let store = Arc::clone(&store);
        tasks.spawn(async move {
            deliver_device(
                &endpoint,
                &pool,
                &reg,
                &default_bundle_id,
                &jwt,
                payload,
                &signer,
                &store,
            )
            .await;
        });
    }

    while tasks.join_next().await.is_some() {}
}

async fn deliver_device(
    endpoint: &Endpoint,
    pool: &ConnectionPool,
    reg: &PushRegistration,
    default_bundle_id: &BundleId,
    jwt: &str,
    payload: Bytes,
    signer: &JwtSigner,
    store: &PushDeviceStore,
) {
    let topic = reg
        .bundle_id
        .as_ref()
        .map_or(default_bundle_id.as_str(), BundleId::as_str);
    let mut shutdown_rx = pool.subscribe_shutdown();
    let outcome = tokio::select! {
        biased;
        () = wait_closed(&mut shutdown_rx) => return,
        outcome = timeout(
            REQUEST_TIMEOUT,
            send_one(endpoint, pool, reg, topic, jwt, payload),
        ) => outcome,
    };
    match outcome {
        Ok(Ok(DeliveryStatus::Delivered)) => {}
        Ok(Ok(DeliveryStatus::EvictToken(reason))) => {
            if store.evict_token(&reg.token) {
                log::say(&format!(
                    "apns: evicted stale push token for device {} ({reason})",
                    reg.device
                ));
            }
        }
        Ok(Ok(DeliveryStatus::ExpiredToken)) => {
            signer.invalidate();
            log::say(&format!(
                "apns: provider token expired for device {}; invalidated cache",
                reg.device
            ));
        }
        Ok(Ok(DeliveryStatus::Rejected { status, reason })) => {
            log::say(&format!(
                "apns: delivery rejected for device {} (HTTP {status}: {reason})",
                reg.device
            ));
        }
        Ok(Err(why)) => {
            log::say(&format!(
                "apns: delivery failed for device {}: {why}",
                reg.device
            ));
        }
        Err(_) => {
            log::say(&format!(
                "apns: delivery timed out for device {}",
                reg.device
            ));
        }
    }
}

enum DeliveryStatus {
    Delivered,
    EvictToken(String),
    ExpiredToken,
    Rejected { status: u16, reason: String },
}

async fn send_one(
    endpoint: &Endpoint,
    pool: &ConnectionPool,
    reg: &PushRegistration,
    topic: &str,
    jwt: &str,
    payload: Bytes,
) -> Result<DeliveryStatus, String> {
    let authority = match endpoint {
        Endpoint::Apple { .. } => reg.environment.apns_host().to_owned(),
        #[cfg(test)]
        Endpoint::PlainHttp2 { addr } => addr.to_string(),
    };
    let uri = format!("https://{authority}/3/device/{}", reg.token.as_str());
    let auth = format!("bearer {jwt}");
    let build_request = || {
        Request::builder()
            .method(Method::POST)
            .uri(&uri)
            .header(header::AUTHORIZATION, &auth)
            .header("apns-topic", topic)
            .header("apns-push-type", "alert")
            .header("apns-priority", "10")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(payload.clone()))
            .map_err(|error| format!("request build failed: {error}"))
    };

    let response = send_h2_pooled(pool, endpoint, reg.environment, build_request).await?;

    let status = response.status();
    let body_bytes = Limited::new(response.into_body(), RESPONSE_BYTES_MAX)
        .collect()
        .await
        .map_err(|error| format!("response read failed: {error}"))?
        .to_bytes();

    if status == StatusCode::OK {
        return Ok(DeliveryStatus::Delivered);
    }

    let reason = serde_json::from_slice::<ApnsErrorBody>(&body_bytes)
        .ok()
        .and_then(|parsed| parsed.reason)
        .unwrap_or_else(|| "unknown".to_owned());

    if reason == "ExpiredProviderToken" {
        return Ok(DeliveryStatus::ExpiredToken);
    }

    if status == StatusCode::GONE || reason == "Unregistered" || reason == "BadDeviceToken" {
        return Ok(DeliveryStatus::EvictToken(reason));
    }

    Ok(DeliveryStatus::Rejected {
        status: status.as_u16(),
        reason,
    })
}

async fn send_h2_pooled(
    pool: &ConnectionPool,
    endpoint: &Endpoint,
    environment: PushEnvironment,
    build_request: impl Fn() -> Result<Request<Full<Bytes>>, String>,
) -> Result<http::Response<hyper::body::Incoming>, String> {
    match send_h2_attempt(pool, endpoint, environment, build_request()?).await {
        Ok(response) => Ok(response),
        Err(AttemptFailure::Retryable(_)) => {
            send_h2_attempt(pool, endpoint, environment, build_request()?)
                .await
                .map_err(AttemptFailure::into_message)
        }
        Err(AttemptFailure::Fatal(error)) => Err(error),
    }
}

async fn send_h2_attempt(
    pool: &ConnectionPool,
    endpoint: &Endpoint,
    environment: PushEnvironment,
    req: Request<Full<Bytes>>,
) -> Result<http::Response<hyper::body::Incoming>, AttemptFailure> {
    let slot = pool.slot(environment);
    let mut acquired = slot
        .acquire(endpoint, environment, &pool.shutdown)
        .await
        .map_err(|error| match error {
            AcquireError::Closed => AttemptFailure::Fatal("apns transport shut down".to_owned()),
            AcquireError::Connect(why) => AttemptFailure::Fatal(why),
        })?;
    if let Err(error) = acquired.sender.ready().await {
        slot.evict_if_matches(acquired.generation);
        let message = format!("http2 connection not ready: {error}");
        return Err(match acquired.origin {
            ConnectionOrigin::Reused => AttemptFailure::Retryable(message),
            ConnectionOrigin::Fresh => AttemptFailure::Fatal(message),
        });
    }
    match acquired.sender.try_send_request(req).await {
        Ok(response) => Ok(response),
        Err(mut try_err) => {
            let unsent = try_err.take_message().is_some();
            let error = try_err.into_error();
            slot.evict_if_matches(acquired.generation);
            let message = format!("http2 request failed: {error}");
            if acquired.origin == ConnectionOrigin::Reused && (unsent || !error.is_user()) {
                return Err(AttemptFailure::Retryable(message));
            }
            Err(AttemptFailure::Fatal(message))
        }
    }
}

async fn connect_endpoint(
    endpoint: &Endpoint,
    environment: PushEnvironment,
    shutdown: &watch::Sender<bool>,
) -> Result<SendRequest<Full<Bytes>>, String> {
    match endpoint {
        Endpoint::Apple { tls } => {
            let host = environment.apns_host();
            let tcp = TcpStream::connect((host, APNS_PORT))
                .await
                .map_err(|error| format!("tcp connect failed: {error}"))?;
            let _ = tcp.set_nodelay(true);
            let server_name = ServerName::try_from(host.to_owned())
                .map_err(|_| "invalid APNs server name".to_owned())?;
            let tls_stream = tls
                .connect(server_name, tcp)
                .await
                .map_err(|error| format!("tls handshake failed: {error}"))?;
            connect_h2(TokioIo::new(tls_stream), shutdown).await
        }
        #[cfg(test)]
        Endpoint::PlainHttp2 { addr } => {
            let tcp = TcpStream::connect(*addr)
                .await
                .map_err(|error| format!("tcp connect failed: {error}"))?;
            let _ = tcp.set_nodelay(true);
            connect_h2(TokioIo::new(tcp), shutdown).await
        }
    }
}

async fn connect_h2<IO>(
    io: IO,
    shutdown: &watch::Sender<bool>,
) -> Result<SendRequest<Full<Bytes>>, String>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let mut builder = hyper::client::conn::http2::Builder::new(TokioExecutor::new());
    builder
        .timer(TokioTimer::new())
        .keep_alive_interval(Some(H2_KEEP_ALIVE_INTERVAL))
        .keep_alive_timeout(H2_KEEP_ALIVE_TIMEOUT)
        .keep_alive_while_idle(true);
    let (sender, conn) = builder
        .handshake(io)
        .await
        .map_err(|error| format!("http2 handshake failed: {error}"))?;
    let mut shutdown_rx = shutdown.subscribe();
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = wait_closed(&mut shutdown_rx) => {}
            _ = conn => {}
        }
    });
    Ok(sender)
}

fn build_tls_connector() -> Result<TlsConnector, String> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err("no native TLS root certificates available for APNs".to_owned());
    }
    #[expect(
        deprecated,
        reason = "ring keeps pure-Rust/ISC+Apache-2.0 licensing without aws-lc-sys native build deps"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("tls protocol config failed: {error}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs::{self, Permissions};
    use std::num::NonZeroU32;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hyper::service::service_fn;
    use lune_protocol::made::Made;
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier as _;
    use p256::pkcs8::EncodePrivateKey as _;
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;
    use tokio::sync::{Notify, mpsc, oneshot};

    use super::*;
    use crate::devices::DeviceId;
    use crate::journal::NotedTerminal;
    use crate::notifications::{CategoryMode, NotificationCategory};
    use crate::push_devices::{PushEnvironment, PushToken};

    fn generated_pem() -> (String, VerifyingKey) {
        let secret = p256::SecretKey::from_slice(&[7_u8; 32]).unwrap();
        let signing = SigningKey::from(&secret);
        let verifying = *signing.verifying_key();
        let pem = secret
            .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
            .unwrap()
            .to_string();
        (pem, verifying)
    }

    fn apple_id(raw: &str) -> AppleId {
        AppleId::parse(raw).unwrap()
    }

    fn device(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    fn sample_token(ch: char) -> PushToken {
        PushToken::parse(&std::iter::repeat_n(ch, 64).collect::<String>()).unwrap()
    }

    #[test]
    fn jwt_signer_produces_verifiable_es256_and_caches_for_50_minutes() {
        let (pem, verifying) = generated_pem();
        let signer =
            JwtSigner::from_pem_str(&pem, apple_id("ABC1234567"), apple_id("TEAM123456")).unwrap();

        let debug = format!("{signer:?}");
        assert!(!debug.contains("PRIVATE KEY"));
        assert!(debug.contains("<redacted>"));

        let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let first = signer.token_at(t0).unwrap();
        let parts: Vec<&str> = first.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], "ABC1234567");

        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "TEAM123456");
        assert_eq!(claims["iat"], 1_700_000_000);

        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        verifying.verify(signing_input.as_bytes(), &sig).unwrap();

        let t_cached = t0 + Duration::from_mins(49);
        assert_eq!(signer.token_at(t_cached).unwrap(), first);

        let t_expired = t0 + Duration::from_mins(50);
        let refreshed = signer.token_at(t_expired).unwrap();
        assert_ne!(refreshed, first);

        signer.invalidate();
        let after_invalidate = signer.token_at(t_expired + Duration::from_secs(1)).unwrap();
        assert_ne!(after_invalidate, refreshed);
    }

    #[test]
    fn pem_loader_enforces_0600_or_0400_permissions_and_rejects_fifo() {
        let (pem, _) = generated_pem();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AuthKey.p8");
        fs::write(&path, &pem).unwrap();

        for mode in [0o600, 0o400] {
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            assert!(
                JwtSigner::from_pem_file(&path, apple_id("ABC1234567"), apple_id("TEAM123456"))
                    .is_ok(),
                "{mode:o}"
            );
        }

        for mode in [0o644, 0o620, 0o640, 0o666] {
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            let err =
                JwtSigner::from_pem_file(&path, apple_id("ABC1234567"), apple_id("TEAM123456"))
                    .unwrap_err();
            assert!(err.contains("not private"), "{mode:o}: {err}");
        }

        let fifo = dir.path().join("pipe.p8");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let err = JwtSigner::from_pem_file(&fifo, apple_id("ABC1234567"), apple_id("TEAM123456"))
            .unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn apns_transport_delivers_payload_respects_allowlist_and_evicts_http_410_tokens() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let devices_path = dir.path().join(devices::FILE);
            fs::write(&devices_path, "nStale1CNTRL\nnLive2CNTRL\n").unwrap();
            fs::set_permissions(&devices_path, Permissions::from_mode(0o600)).unwrap();

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let (seen_tx, mut seen_rx) = mpsc::channel::<(String, String, serde_json::Value)>(8);
            let stale_token = sample_token('d');
            let live_token = sample_token('e');
            let revoked_token = sample_token('f');
            let stale_path = format!("/3/device/{}", stale_token.as_str());

            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    let (stream, _) = listener.accept().await.unwrap();
                    let tx = seen_tx.clone();
                    let stale = stale_path.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                            let tx = tx.clone();
                            let stale = stale.clone();
                            async move {
                                let path = req.uri().path().to_owned();
                                let topic = req
                                    .headers()
                                    .get("apns-topic")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("")
                                    .to_owned();
                                let body = req.into_body().collect().await.unwrap().to_bytes();
                                let json: serde_json::Value =
                                    serde_json::from_slice(&body).unwrap();
                                let _ = tx.send((path.clone(), topic, json)).await;
                                if path == stale {
                                    Ok::<_, hyper::Error>(
                                        http::Response::builder()
                                            .status(StatusCode::GONE)
                                            .body(Full::new(Bytes::from_static(
                                                br#"{"reason":"Unregistered"}"#,
                                            )))
                                            .unwrap(),
                                    )
                                } else {
                                    Ok::<_, hyper::Error>(
                                        http::Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                    )
                                }
                            }
                        });
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
            });

            let (pem, _) = generated_pem();
            let signer = Arc::new(
                JwtSigner::from_pem_str(&pem, apple_id("ABC1234567"), apple_id("TEAM123456"))
                    .unwrap(),
            );
            let store = Arc::new(PushDeviceStore::in_memory());
            store
                .register(
                    device("nStale1CNTRL"),
                    stale_token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();
            store
                .register(
                    device("nLive2CNTRL"),
                    live_token.clone(),
                    PushEnvironment::Production,
                    Some(BundleId::parse("com.lorenzolfm.lune").unwrap()),
                )
                .unwrap();
            store
                .register(
                    device("nRevoked3CNTRL"),
                    revoked_token,
                    PushEnvironment::Production,
                    None,
                )
                .unwrap();

            let machine_id = MachineId::of(0x00ab_cdef_0123_4567).unwrap();
            let transport = ApnsTransport::for_test(
                signer,
                Arc::clone(&store),
                addr,
                Handle::current(),
                TestApnsOptions {
                    devices_file: Some(devices_path),
                    default_bundle_id: BundleId::parse("com.custom.lune").unwrap(),
                    machine_name: Some("mac-mini".to_owned()),
                    machine_id: Some(machine_id),
                    config: NotificationsConfig::default(),
                },
            );

            let notice = PushNotice {
                title: "lune: claude".to_owned(),
                body: "Waiting on an answer".to_owned(),
                cause: CauseKey::Agent {
                    terminal: "7-123456789".to_owned(),
                },
                category: NotificationCategory::Asked,
                terminal: Some(NotedTerminal {
                    id: NonZeroU32::new(7).unwrap(),
                    made: Made::from_nanos(123_456_789),
                }),
                project: Some("lune".to_owned()),
                worktree: None,
                pr: None,
            };

            assert_eq!(transport.send(&notice).unwrap(), PushOutcome::Sent);

            let mut received = Vec::new();
            let patience = lune_waits::Patience::begun();
            for _ in 0..2 {
                let item = patience
                    .awaited("apns request received", seen_rx.recv())
                    .await
                    .unwrap();
                received.push(item);
            }
            patience
                .awaited("apns test server finishes", server)
                .await
                .unwrap();

            for (path, topic, json) in &received {
                if path.ends_with(stale_token.as_str()) {
                    assert_eq!(topic, "com.custom.lune");
                } else {
                    assert_eq!(topic, "com.lorenzolfm.lune");
                }
                assert_eq!(json["aps"]["alert"]["title"], "lune: claude");
                assert_eq!(json["aps"]["alert"]["body"], "Waiting on an answer");
                assert_eq!(json["aps"]["sound"], "default");
                assert_eq!(json["lune"]["kind"], "agent_waiting");
                assert_eq!(json["lune"]["machine"], "mac-mini");
                assert_eq!(json["lune"]["machine_id"], "00abcdef01234567");
                assert_eq!(json["lune"]["terminal_id"], 7);
                assert_eq!(json["lune"]["terminal_made"], "123456789");
                assert_eq!(json["lune"]["project"], "lune");
                assert!(json["lune"].get("worktree").is_none());
            }

            lune_waits::eventually_async("stale token is evicted from store", || {
                let store = Arc::clone(&store);
                let stale = stale_token.clone();
                async move {
                    (!store.snapshot().iter().any(|reg| reg.token == stale)).then_some(())
                }
            })
            .await;
            let remaining: Vec<DeviceId> = store.snapshot().into_iter().map(|r| r.device).collect();
            assert_eq!(
                remaining,
                vec![device("nLive2CNTRL"), device("nRevoked3CNTRL")]
            );
        });
    }

    #[test]
    fn notifications_config_mutes_machines_and_categories() {
        let mut config = NotificationsConfig::default();
        assert!(config.allows_push(NotificationCategory::Asked, Some("mac")));
        assert!(config.push_sound_enabled(NotificationCategory::Asked));

        config.asked = CategoryMode::Silent;
        assert!(config.allows_push(NotificationCategory::Asked, Some("mac")));
        assert!(!config.push_sound_enabled(NotificationCategory::Asked));

        config.asked = CategoryMode::Off;
        assert!(!config.allows_push(NotificationCategory::Asked, Some("mac")));

        config.asked = CategoryMode::System;
        config.muted_machines.here = true;
        assert!(!config.allows_push(NotificationCategory::Asked, None));
        assert!(!config.allows_push(NotificationCategory::Asked, Some("local")));
    }

    #[test]
    fn build_payload_serializes_flow_paused_metadata_for_worktree_and_auth() {
        let machine_id = MachineId::of(0x00ab_cdef_0123_4567).unwrap();
        let worktree_notice = PushNotice {
            title: "lune: step failed".to_owned(),
            body: "cargo test failed".to_owned(),
            cause: CauseKey::Worktree {
                worktree: "/work/lune-fix".to_owned(),
                reason: "step failed".to_owned(),
            },
            category: NotificationCategory::Error,
            terminal: None,
            project: Some("lune".to_owned()),
            worktree: Some("/work/lune-fix".to_owned()),
            pr: None,
        };
        let raw = ApnsTransport::build_payload(
            &worktree_notice,
            Some("mac-mini"),
            Some(machine_id),
            true,
        )
        .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(json["lune"]["kind"], "flow_paused");
        assert_eq!(json["lune"]["machine"], "mac-mini");
        assert_eq!(json["lune"]["machine_id"], "00abcdef01234567");
        assert_eq!(json["lune"]["project"], "lune");
        assert_eq!(json["lune"]["worktree"], "/work/lune-fix");
        assert!(json["lune"].get("terminal_id").is_none());
        assert!(json["lune"].get("terminal_made").is_none());

        let auth_notice = PushNotice {
            title: "flow: auth failed".to_owned(),
            body: "sign in again".to_owned(),
            cause: CauseKey::Auth {
                detail: "oauth expired".to_owned(),
            },
            category: NotificationCategory::Auth,
            terminal: None,
            project: None,
            worktree: None,
            pr: None,
        };
        let raw_auth =
            ApnsTransport::build_payload(&auth_notice, Some("mac-mini"), None, false).unwrap();
        let auth_json: serde_json::Value = serde_json::from_slice(&raw_auth).unwrap();
        assert_eq!(auth_json["lune"]["kind"], "flow_paused");
        assert_eq!(auth_json["lune"]["machine"], "mac-mini");
        assert!(auth_json["aps"].get("sound").is_none());
        assert!(auth_json["lune"].get("project").is_none());
        assert!(auth_json["lune"].get("worktree").is_none());
        assert!(auth_json["lune"].get("terminal_id").is_none());
        assert!(auth_json["lune"].get("terminal_made").is_none());
    }

    #[test]
    fn build_payload_preserves_terminal_fields_and_kind_for_agent_notice() {
        let machine_id = MachineId::of(0x00ab_cdef_0123_4567).unwrap();
        let notice = PushNotice {
            title: "lune: claude".to_owned(),
            body: "Waiting on an answer".to_owned(),
            cause: CauseKey::Agent {
                terminal: "7-123456789".to_owned(),
            },
            category: NotificationCategory::Asked,
            terminal: Some(NotedTerminal {
                id: NonZeroU32::new(7).unwrap(),
                made: Made::from_nanos(123_456_789),
            }),
            project: Some("lune".to_owned()),
            worktree: Some("/work/lune".to_owned()),
            pr: None,
        };
        let raw = ApnsTransport::build_payload(&notice, Some("mac-mini"), Some(machine_id), true)
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(json["lune"]["kind"], "agent_waiting");
        assert_eq!(json["lune"]["machine"], "mac-mini");
        assert_eq!(json["lune"]["machine_id"], "00abcdef01234567");
        assert_eq!(json["lune"]["terminal_id"], 7);
        assert_eq!(json["lune"]["terminal_made"], "123456789");
        assert_eq!(json["lune"]["project"], "lune");
        assert_eq!(json["lune"]["worktree"], "/work/lune");
    }

    #[test]
    fn build_payload_omits_terminal_on_flow_paused_blank_strings_and_oversized_worktree() {
        let paused_with_terminal = PushNotice {
            title: "lune: step failed".to_owned(),
            body: "cargo test failed".to_owned(),
            cause: CauseKey::Worktree {
                worktree: "/work/lune-fix".to_owned(),
                reason: "step failed".to_owned(),
            },
            category: NotificationCategory::Error,
            terminal: Some(NotedTerminal {
                id: NonZeroU32::new(7).unwrap(),
                made: Made::from_nanos(123_456_789),
            }),
            project: Some("   ".to_owned()),
            worktree: Some("  ".to_owned()),
            pr: None,
        };
        let raw =
            ApnsTransport::build_payload(&paused_with_terminal, Some("   "), None, true).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(json["lune"]["kind"], "flow_paused");
        assert!(json["lune"].get("machine").is_none());
        assert!(json["lune"].get("project").is_none());
        assert!(json["lune"].get("worktree").is_none());
        assert!(json["lune"].get("terminal_id").is_none());
        assert!(json["lune"].get("terminal_made").is_none());

        let huge_path = format!("/work/{}", "a".repeat(APNS_PAYLOAD_BYTES_MAX));
        let oversized = PushNotice {
            title: "lune: step failed".to_owned(),
            body: "cargo test failed".to_owned(),
            cause: CauseKey::Worktree {
                worktree: huge_path.clone(),
                reason: "step failed".to_owned(),
            },
            category: NotificationCategory::Error,
            terminal: None,
            project: Some("lune".to_owned()),
            worktree: Some(huge_path),
            pr: None,
        };
        let bounded =
            ApnsTransport::build_payload(&oversized, Some("mac-mini"), None, true).unwrap();
        assert!(bounded.len() <= APNS_PAYLOAD_BYTES_MAX);
        let bounded_json: serde_json::Value = serde_json::from_slice(&bounded).unwrap();
        assert_eq!(bounded_json["lune"]["kind"], "flow_paused");
        assert_eq!(bounded_json["lune"]["project"], "lune");
        assert!(bounded_json["lune"].get("worktree").is_none());
    }

    fn sample_notice(body: &str) -> PushNotice {
        PushNotice {
            title: "lune: claude".to_owned(),
            body: body.to_owned(),
            cause: CauseKey::Agent {
                terminal: "7-123456789".to_owned(),
            },
            category: NotificationCategory::Asked,
            terminal: Some(NotedTerminal {
                id: NonZeroU32::new(7).unwrap(),
                made: Made::from_nanos(123_456_789),
            }),
            project: Some("lune".to_owned()),
            worktree: None,
            pr: None,
        }
    }

    fn test_transport(store: Arc<PushDeviceStore>, addr: SocketAddr) -> ApnsTransport {
        let (pem, _) = generated_pem();
        let signer = Arc::new(
            JwtSigner::from_pem_str(&pem, apple_id("ABC1234567"), apple_id("TEAM123456")).unwrap(),
        );
        ApnsTransport::for_test(
            signer,
            store,
            addr,
            Handle::current(),
            TestApnsOptions {
                devices_file: None,
                default_bundle_id: BundleId::parse("com.lorenzolfm.lune").unwrap(),
                machine_name: Some("mac-mini".to_owned()),
                machine_id: None,
                config: NotificationsConfig::default(),
            },
        )
    }

    #[test]
    fn apns_transport_reuses_single_connection_per_environment() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let accepted = Arc::new(AtomicUsize::new(0));
            let (seen_tx, mut seen_rx) = mpsc::channel::<(usize, String)>(32);

            let server_accepted = Arc::clone(&accepted);
            let server = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let conn_id = server_accepted.fetch_add(1, Ordering::AcqRel) + 1;
                    let tx = seen_tx.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                            let tx = tx.clone();
                            async move {
                                let path = req.uri().path().to_owned();
                                let _ = req.into_body().collect().await;
                                let _ = tx.send((conn_id, path)).await;
                                Ok::<_, hyper::Error>(
                                    http::Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap(),
                                )
                            }
                        });
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            let sandbox_tokens = [
                sample_token('1'),
                sample_token('2'),
                sample_token('3'),
                sample_token('4'),
            ];
            let prod_tokens = [sample_token('a'), sample_token('b')];
            for (idx, token) in sandbox_tokens.iter().enumerate() {
                store
                    .register(
                        device(&format!("nSand{idx}CNTRL")),
                        token.clone(),
                        PushEnvironment::Sandbox,
                        None,
                    )
                    .unwrap();
            }
            for (idx, token) in prod_tokens.iter().enumerate() {
                store
                    .register(
                        device(&format!("nProd{idx}CNTRL")),
                        token.clone(),
                        PushEnvironment::Production,
                        None,
                    )
                    .unwrap();
            }

            let transport = test_transport(Arc::clone(&store), addr);
            for round in 0..3 {
                assert_eq!(
                    transport
                        .send(&sample_notice(&format!("round {round}")))
                        .unwrap(),
                    PushOutcome::Sent
                );
            }

            let patience = lune_waits::Patience::begun();
            let mut sandbox_conns = HashSet::new();
            let mut prod_conns = HashSet::new();
            for _ in 0..18 {
                let (conn_id, path) = patience
                    .awaited("reused apns request received", seen_rx.recv())
                    .await
                    .unwrap();
                if sandbox_tokens.iter().any(|t| path.ends_with(t.as_str())) {
                    sandbox_conns.insert(conn_id);
                } else if prod_tokens.iter().any(|t| path.ends_with(t.as_str())) {
                    prod_conns.insert(conn_id);
                } else {
                    panic!("unexpected token path: {path}");
                }
            }

            assert_eq!(accepted.load(Ordering::Acquire), 2);
            assert_eq!(sandbox_conns.len(), 1);
            assert_eq!(prod_conns.len(), 1);
            assert_ne!(sandbox_conns, prod_conns);

            drop(transport);
            server.abort();
        });
    }

    #[test]
    fn apns_transport_fans_out_concurrently_without_stalling_healthy_devices() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let stalled_token = sample_token('1');
            let healthy_token = sample_token('2');
            let stalled_path = format!("/3/device/{}", stalled_token.as_str());

            let stalled_arrived = Arc::new(Notify::new());
            let release_stalled = Arc::new(Notify::new());
            let (healthy_tx, mut healthy_rx) = mpsc::channel::<String>(4);

            let arrived_for_server = Arc::clone(&stalled_arrived);
            let release_for_server = Arc::clone(&release_stalled);
            let server = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let stalled_path = stalled_path.clone();
                    let arrived = Arc::clone(&arrived_for_server);
                    let release = Arc::clone(&release_for_server);
                    let healthy_tx = healthy_tx.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                            let stalled_path = stalled_path.clone();
                            let arrived = Arc::clone(&arrived);
                            let release = Arc::clone(&release);
                            let healthy_tx = healthy_tx.clone();
                            async move {
                                let path = req.uri().path().to_owned();
                                let _ = req.into_body().collect().await;
                                if path == stalled_path {
                                    arrived.notify_one();
                                    release.notified().await;
                                } else {
                                    let _ = healthy_tx.send(path).await;
                                }
                                Ok::<_, hyper::Error>(
                                    http::Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap(),
                                )
                            }
                        });
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            store
                .register(
                    device("nAlpha1CNTRL"),
                    stalled_token,
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();
            store
                .register(
                    device("nBeta2CNTRL"),
                    healthy_token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();

            let transport = test_transport(Arc::clone(&store), addr);
            assert_eq!(
                transport.send(&sample_notice("fanout check")).unwrap(),
                PushOutcome::Sent
            );

            let patience = lune_waits::Patience::begun();
            patience
                .awaited(
                    "stalled device request arrived concurrently",
                    stalled_arrived.notified(),
                )
                .await;
            let delivered_path = patience
                .awaited(
                    "healthy device receives push while stalled device blocks",
                    healthy_rx.recv(),
                )
                .await
                .unwrap();

            assert!(delivered_path.ends_with(healthy_token.as_str()));
            release_stalled.notify_one();

            drop(transport);
            server.abort();
        });
    }

    #[test]
    fn apns_transport_reconnects_after_server_closes_connection() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let accepted = Arc::new(AtomicUsize::new(0));
            let (seen_tx, mut seen_rx) = mpsc::channel::<(usize, String)>(8);
            let (first_closed_tx, first_closed_rx) = oneshot::channel::<()>();

            let server_accepted = Arc::clone(&accepted);
            let server = tokio::spawn(async move {
                let mut first_closed_tx = Some(first_closed_tx);
                for conn_index in 1..=2 {
                    let (stream, _) = listener.accept().await.unwrap();
                    server_accepted.fetch_add(1, Ordering::AcqRel);
                    let tx = seen_tx.clone();
                    let (first_req_tx, first_req_rx) = oneshot::channel::<()>();
                    let first_req_tx = Arc::new(Mutex::new(Some(first_req_tx)));
                    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let tx = tx.clone();
                        let first_req_tx = Arc::clone(&first_req_tx);
                        async move {
                            let path = req.uri().path().to_owned();
                            let _ = req.into_body().collect().await;
                            let _ = tx.send((conn_index, path)).await;
                            if let Some(done) = first_req_tx
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .take()
                            {
                                let _ = done.send(());
                            }
                            Ok::<_, hyper::Error>(
                                http::Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                            )
                        }
                    });
                    let conn = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service);
                    if conn_index == 1 {
                        tokio::pin!(conn);
                        tokio::select! {
                            _ = &mut conn => {}
                            _ = first_req_rx => {
                                conn.as_mut().graceful_shutdown();
                                let _ = conn.await;
                            }
                        }
                        if let Some(done) = first_closed_tx.take() {
                            let _ = done.send(());
                        }
                    } else {
                        tokio::spawn(async move {
                            let _ = conn.await;
                        });
                    }
                }
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            let token = sample_token('c');
            store
                .register(
                    device("nRecon1CNTRL"),
                    token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();

            let transport = test_transport(Arc::clone(&store), addr);
            let patience = lune_waits::Patience::begun();

            assert_eq!(
                transport.send(&sample_notice("before close")).unwrap(),
                PushOutcome::Sent
            );
            let (first_conn, first_path) = patience
                .awaited("first notification delivered", seen_rx.recv())
                .await
                .unwrap();
            assert_eq!(first_conn, 1);
            assert!(first_path.ends_with(token.as_str()));

            patience
                .awaited("server closed first h2 connection", first_closed_rx)
                .await
                .unwrap();

            assert_eq!(
                transport.send(&sample_notice("after close")).unwrap(),
                PushOutcome::Sent
            );
            let (second_conn, second_path) = patience
                .awaited(
                    "second notification delivered after reconnect",
                    seen_rx.recv(),
                )
                .await
                .unwrap();
            assert_eq!(second_conn, 2);
            assert!(second_path.ends_with(token.as_str()));
            assert_eq!(accepted.load(Ordering::Acquire), 2);

            drop(transport);
            patience
                .awaited("reconnect test server finishes", server)
                .await
                .unwrap();
        });
    }

    #[test]
    fn apns_transport_drop_aborts_pooled_connection_drivers() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let (seen_tx, mut seen_rx) = mpsc::channel::<String>(4);
            let (conn_closed_tx, mut conn_closed_rx) = oneshot::channel::<()>();

            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let seen_tx = seen_tx.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let _ = req.into_body().collect().await;
                        let _ = seen_tx.send(path).await;
                        Ok::<_, hyper::Error>(
                            http::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
                let _ = conn_closed_tx.send(());
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            let token = sample_token('9');
            store
                .register(
                    device("nDrop1CNTRL"),
                    token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();

            let transport = test_transport(Arc::clone(&store), addr);
            let patience = lune_waits::Patience::begun();

            assert_eq!(
                transport.send(&sample_notice("keep open")).unwrap(),
                PushOutcome::Sent
            );
            let delivered = patience
                .awaited("initial notification delivered", seen_rx.recv())
                .await
                .unwrap();
            assert!(delivered.ends_with(token.as_str()));
            assert!(
                matches!(
                    conn_closed_rx.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ),
                "pooled connection should remain open while ApnsTransport is alive"
            );

            drop(transport);

            patience
                .awaited(
                    "pooled connection closes promptly after ApnsTransport drop",
                    conn_closed_rx,
                )
                .await
                .unwrap();
            patience
                .awaited("drop test server finishes", server)
                .await
                .unwrap();
        });
    }

    #[test]
    fn apns_transport_eviction_preserves_other_in_flight_streams() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let slow_token = sample_token('1');
            let fast_token = sample_token('2');
            let slow_path = format!("/3/device/{}", slow_token.as_str());

            let slow_arrived = Arc::new(Notify::new());
            let release_slow = Arc::new(Notify::new());
            let (conn1_closed_tx, conn1_closed_rx) = oneshot::channel::<()>();
            let (conn2_tx, mut conn2_rx) = mpsc::channel::<String>(4);

            let slow_arrived_srv = Arc::clone(&slow_arrived);
            let release_slow_srv = Arc::clone(&release_slow);
            let server = tokio::spawn(async move {
                let (stream1, _) = listener.accept().await.unwrap();
                let slow_path_1 = slow_path.clone();
                let arrived = Arc::clone(&slow_arrived_srv);
                let release = Arc::clone(&release_slow_srv);
                let service1 = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let slow_path = slow_path_1.clone();
                    let arrived = Arc::clone(&arrived);
                    let release = Arc::clone(&release);
                    async move {
                        let path = req.uri().path().to_owned();
                        let _ = req.into_body().collect().await;
                        if path == slow_path {
                            arrived.notify_one();
                            release.notified().await;
                            return Ok::<_, hyper::Error>(
                                http::Response::builder()
                                    .status(StatusCode::GONE)
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"reason":"Unregistered"}"#,
                                    )))
                                    .unwrap(),
                            );
                        }
                        Ok::<_, hyper::Error>(
                            http::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let conn1_task = tokio::spawn(async move {
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream1), service1)
                        .await;
                    let _ = conn1_closed_tx.send(());
                });

                let (stream2, _) = listener.accept().await.unwrap();
                let conn2_tx_srv = conn2_tx.clone();
                let service2 = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let tx = conn2_tx_srv.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let _ = req.into_body().collect().await;
                        let _ = tx.send(path).await;
                        Ok::<_, hyper::Error>(
                            http::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let conn2_task = tokio::spawn(async move {
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream2), service2)
                        .await;
                });

                let _ = conn1_task.await;
                let _ = conn2_task.await;
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            store
                .register(
                    device("nSlow1CNTRL"),
                    slow_token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();

            let transport = test_transport(Arc::clone(&store), addr);
            let patience = lune_waits::Patience::begun();

            assert_eq!(
                transport.send(&sample_notice("first in flight")).unwrap(),
                PushOutcome::Sent
            );
            patience
                .awaited("first request arrived on conn 1", slow_arrived.notified())
                .await;

            transport
                .pool
                .slot(PushEnvironment::Sandbox)
                .evict_if_matches(1);

            store
                .register(
                    device("nFast2CNTRL"),
                    fast_token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();
            assert_eq!(
                transport.send(&sample_notice("second reconnects")).unwrap(),
                PushOutcome::Sent
            );

            let mut saw_fast_on_conn2 = false;
            for _ in 0..2 {
                let path = patience
                    .awaited("second notice delivered on conn 2", conn2_rx.recv())
                    .await
                    .unwrap();
                if path.ends_with(fast_token.as_str()) {
                    saw_fast_on_conn2 = true;
                }
            }
            assert!(saw_fast_on_conn2);

            release_slow.notify_one();

            lune_waits::eventually_async(
                "in-flight stream on evicted conn 1 completes and evicts 410 token",
                || {
                    let store = Arc::clone(&store);
                    let slow = slow_token.clone();
                    async move {
                        (!store.snapshot().iter().any(|reg| reg.token == slow)).then_some(())
                    }
                },
            )
            .await;

            patience
                .awaited(
                    "evicted conn 1 drains and closes without leaking driver",
                    conn1_closed_rx,
                )
                .await
                .unwrap();

            drop(transport);
            patience
                .awaited("eviction preservation server finishes", server)
                .await
                .unwrap();
        });
    }

    #[test]
    fn apns_transport_retries_reused_connection_when_peer_drops_mid_request() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let accepted = Arc::new(AtomicUsize::new(0));
            let (seen_tx, mut seen_rx) = mpsc::channel::<(usize, String)>(8);

            let server_accepted = Arc::clone(&accepted);
            let server = tokio::spawn(async move {
                let (stream1, _) = listener.accept().await.unwrap();
                server_accepted.fetch_add(1, Ordering::AcqRel);
                let (drop_conn_tx, drop_conn_rx) = oneshot::channel::<()>();
                let drop_conn_tx = Arc::new(Mutex::new(Some(drop_conn_tx)));
                let req_count = Arc::new(AtomicUsize::new(0));
                let tx1 = seen_tx.clone();
                let service1 = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let tx = tx1.clone();
                    let drop_tx = Arc::clone(&drop_conn_tx);
                    let count = req_count.fetch_add(1, Ordering::AcqRel) + 1;
                    async move {
                        let path = req.uri().path().to_owned();
                        let _ = req.into_body().collect().await;
                        if count == 1 {
                            let _ = tx.send((1, path)).await;
                            return Ok::<_, hyper::Error>(
                                http::Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                            );
                        }
                        if let Some(done) = drop_tx
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take()
                        {
                            let _ = done.send(());
                        }
                        std::future::pending::<Result<http::Response<Full<Bytes>>, hyper::Error>>()
                            .await
                    }
                });
                let conn1 = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream1), service1);
                tokio::select! {
                    _ = conn1 => {}
                    _ = drop_conn_rx => {}
                }

                let (stream2, _) = listener.accept().await.unwrap();
                server_accepted.fetch_add(1, Ordering::AcqRel);
                let tx2 = seen_tx.clone();
                let service2 = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let tx = tx2.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let _ = req.into_body().collect().await;
                        let _ = tx.send((2, path)).await;
                        Ok::<_, hyper::Error>(
                            http::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream2), service2)
                    .await;
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            let token = sample_token('a');
            store
                .register(
                    device("nDropMid1CNTRL"),
                    token.clone(),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();

            let transport = test_transport(Arc::clone(&store), addr);
            let patience = lune_waits::Patience::begun();

            assert_eq!(
                transport.send(&sample_notice("first ok")).unwrap(),
                PushOutcome::Sent
            );
            let (conn1, path1) = patience
                .awaited("first notice delivered on conn 1", seen_rx.recv())
                .await
                .unwrap();
            assert_eq!(conn1, 1);
            assert!(path1.ends_with(token.as_str()));

            assert_eq!(
                transport
                    .send(&sample_notice("second hits mid-request drop"))
                    .unwrap(),
                PushOutcome::Sent
            );
            let (conn2, path2) = patience
                .awaited("second notice retried on conn 2", seen_rx.recv())
                .await
                .unwrap();
            assert_eq!(conn2, 2);
            assert!(path2.ends_with(token.as_str()));
            assert_eq!(accepted.load(Ordering::Acquire), 2);

            drop(transport);
            patience
                .awaited("mid-request drop server finishes", server)
                .await
                .unwrap();
        });
    }

    #[test]
    fn apns_transport_drop_cancels_in_flight_connect_promptly() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let (accepted_tx, accepted_rx) = oneshot::channel::<()>();
            let (eof_tx, mut eof_rx) = oneshot::channel::<()>();

            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let _ = accepted_tx.send(());
                let mut buf = [0_u8; 256];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                let _ = eof_tx.send(());
            });

            let store = Arc::new(PushDeviceStore::in_memory());
            store
                .register(
                    device("nHang1CNTRL"),
                    sample_token('8'),
                    PushEnvironment::Sandbox,
                    None,
                )
                .unwrap();

            let transport = test_transport(Arc::clone(&store), addr);
            let in_flight = Arc::clone(&transport.in_flight);
            let patience = lune_waits::Patience::begun();

            assert_eq!(
                transport.send(&sample_notice("hung handshake")).unwrap(),
                PushOutcome::Sent
            );
            patience
                .awaited("server accepted stalled handshake socket", accepted_rx)
                .await
                .unwrap();
            assert!(matches!(
                eof_rx.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            assert_eq!(in_flight.available_permits(), IN_FLIGHT_MAX - 1);

            drop(transport);

            patience
                .awaited("stalled handshake socket closes on transport drop", eof_rx)
                .await
                .unwrap();
            lune_waits::eventually_async("in-flight permit released on transport drop", || {
                let in_flight = Arc::clone(&in_flight);
                async move { (in_flight.available_permits() == IN_FLIGHT_MAX).then_some(()) }
            })
            .await;

            patience
                .awaited("stalled handshake server finishes", server)
                .await
                .unwrap();
        });
    }
}

use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::oneshot;

use crate::devices::DeviceId;

pub const TTL: Duration = Duration::from_mins(5);

pub const TTL_SECONDS: u32 = 5 * 60;

pub const ACTIVE_MAX: usize = 4;

const TOKEN_BYTES: usize = 24;

const _: () = assert!(ACTIVE_MAX > 0);
const _: () = assert!(TOKEN_BYTES >= 16);

#[derive(Clone, PartialEq, Eq)]
pub struct PairingToken(String);

impl PairingToken {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PairingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedDevice {
    pub id: DeviceId,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimOutcome {
    Claimed(ClaimedDevice),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionId(u64);

#[derive(Debug, PartialEq, Eq)]
pub enum PairingError {
    TooManyActive { max: usize },
    Entropy(String),
    InvalidToken,
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyActive { max } => {
                write!(f, "already {max} active pairing sessions; try again later")
            }
            Self::Entropy(why) => write!(f, "failed to generate pairing token: {why}"),
            Self::InvalidToken => f.write_str("pairing token is invalid, expired, or already used"),
        }
    }
}

pub struct StartedSession {
    pub id: SessionId,
    pub token: PairingToken,
    pub expires_at: Instant,
    pub claimed: oneshot::Receiver<ClaimOutcome>,
}

pub struct ClaimedSession {
    notify: oneshot::Sender<ClaimOutcome>,
}

impl ClaimedSession {
    pub fn notify(self, device: ClaimedDevice) {
        let _ = self.notify.send(ClaimOutcome::Claimed(device));
    }

    pub fn fail(self, reason: String) {
        let _ = self.notify.send(ClaimOutcome::Failed(reason));
    }
}

struct ActiveSession {
    id: SessionId,
    token: PairingToken,
    expires_at: Instant,
    notify: oneshot::Sender<ClaimOutcome>,
}

struct State {
    next_id: u64,
    sessions: Vec<ActiveSession>,
}

pub struct PairingManager {
    state: Mutex<State>,
}

impl Default for PairingManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PairingManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                next_id: 1,
                sessions: Vec::new(),
            }),
        }
    }

    pub fn start(&self) -> Result<StartedSession, PairingError> {
        self.start_at(Instant::now())
    }

    pub fn start_at(&self, now: Instant) -> Result<StartedSession, PairingError> {
        let token = generate_token()?;
        self.start_with_token_at(now, token)
    }

    fn start_with_token_at(
        &self,
        now: Instant,
        token: PairingToken,
    ) -> Result<StartedSession, PairingError> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        prune_expired(&mut guard.sessions, now);
        if guard.sessions.len() >= ACTIVE_MAX {
            return Err(PairingError::TooManyActive { max: ACTIVE_MAX });
        }
        let id = SessionId(guard.next_id);
        guard.next_id = guard.next_id.wrapping_add(1);
        let expires_at = now + TTL;
        let (tx, rx) = oneshot::channel();
        guard.sessions.push(ActiveSession {
            id,
            token: token.clone(),
            expires_at,
            notify: tx,
        });
        assert!(guard.sessions.len() <= ACTIVE_MAX);
        Ok(StartedSession {
            id,
            token,
            expires_at,
            claimed: rx,
        })
    }

    #[must_use]
    pub fn has_active(&self) -> bool {
        self.has_active_at(Instant::now())
    }

    #[must_use]
    pub fn has_active_at(&self, now: Instant) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        prune_expired(&mut guard.sessions, now);
        !guard.sessions.is_empty()
    }

    pub fn cancel(&self, id: SessionId) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = guard.sessions.len();
        guard.sessions.retain(|session| session.id != id);
        guard.sessions.len() < before
    }

    pub fn claim(&self, candidate: &str) -> Result<ClaimedSession, PairingError> {
        self.claim_at(candidate, Instant::now())
    }

    pub fn claim_at(&self, candidate: &str, now: Instant) -> Result<ClaimedSession, PairingError> {
        let candidate_bytes = candidate.as_bytes();
        if candidate_bytes.is_empty() {
            return Err(PairingError::InvalidToken);
        }
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        prune_expired(&mut guard.sessions, now);
        let mut matched: Option<usize> = None;
        for (index, session) in guard.sessions.iter().enumerate() {
            if constant_time_eq(session.token.as_str().as_bytes(), candidate_bytes) {
                matched = Some(index);
            }
        }
        let Some(index) = matched else {
            return Err(PairingError::InvalidToken);
        };
        let session = guard.sessions.swap_remove(index);
        Ok(ClaimedSession {
            notify: session.notify,
        })
    }
}

fn prune_expired(sessions: &mut Vec<ActiveSession>, now: Instant) {
    sessions.retain(|session| session.expires_at > now);
}

fn generate_token() -> Result<PairingToken, PairingError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    let mut file = File::open("/dev/urandom")
        .map_err(|error| PairingError::Entropy(format!("/dev/urandom: {error}")))?;
    file.read_exact(&mut bytes)
        .map_err(|error| PairingError::Entropy(format!("/dev/urandom: {error}")))?;
    Ok(PairingToken(URL_SAFE_NO_PAD.encode(bytes)))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&lhs, &rhs) in left.iter().zip(right.iter()) {
        diff |= std::hint::black_box(lhs ^ rhs);
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device_id(raw: &str) -> DeviceId {
        DeviceId::try_from(raw.to_owned()).unwrap()
    }

    #[test]
    fn token_debug_is_redacted_and_tokens_are_unique() {
        let manager = PairingManager::new();
        let now = Instant::now();
        let first = manager.start_at(now).unwrap();
        let second = manager.start_at(now).unwrap();
        assert_ne!(first.token.as_str(), second.token.as_str());
        assert_eq!(first.token.as_str().len(), 32);
        assert_eq!(format!("{:?}", first.token), "<redacted>");
    }

    #[test]
    fn active_sessions_are_bounded_to_four_and_prune_on_expiry() {
        let manager = PairingManager::new();
        let start = Instant::now();
        for _ in 0..ACTIVE_MAX {
            manager.start_at(start).unwrap();
        }
        assert_eq!(
            manager.start_at(start).err(),
            Some(PairingError::TooManyActive { max: ACTIVE_MAX })
        );
        assert!(manager.has_active_at(start + Duration::from_secs(u64::from(TTL_SECONDS - 1))));
        assert!(!manager.has_active_at(start + TTL));
        let fresh = manager.start_at(start + TTL).unwrap();
        assert!(manager.has_active_at(start + TTL));
        assert!(manager.cancel(fresh.id));
        assert!(!manager.has_active_at(start + TTL));
    }

    #[test]
    fn claim_is_single_use_and_rejects_wrong_or_expired_tokens() {
        let manager = PairingManager::new();
        let start = Instant::now();
        let mut session = manager.start_at(start).unwrap();
        let token = session.token.as_str().to_owned();

        assert_eq!(
            manager.claim_at("", start).err(),
            Some(PairingError::InvalidToken)
        );
        assert_eq!(
            manager.claim_at("wrong-token", start).err(),
            Some(PairingError::InvalidToken)
        );
        assert!(manager.has_active_at(start));

        let claimed = manager
            .claim_at(&token, start + Duration::from_secs(10))
            .unwrap();
        claimed.notify(ClaimedDevice {
            id: device_id("nPhone1CNTRL"),
            label: "phone.tail1.ts.net".to_owned(),
        });
        let notified = session.claimed.try_recv().unwrap();
        assert_eq!(
            notified,
            ClaimOutcome::Claimed(ClaimedDevice {
                id: device_id("nPhone1CNTRL"),
                label: "phone.tail1.ts.net".to_owned(),
            })
        );

        assert_eq!(
            manager
                .claim_at(&token, start + Duration::from_secs(11))
                .err(),
            Some(PairingError::InvalidToken)
        );
        assert!(!manager.has_active_at(start + Duration::from_secs(11)));
    }

    #[test]
    fn expired_token_cannot_be_claimed() {
        let manager = PairingManager::new();
        let start = Instant::now();
        let session = manager.start_at(start).unwrap();
        let token = session.token.as_str().to_owned();

        assert_eq!(
            manager.claim_at(&token, start + TTL).err(),
            Some(PairingError::InvalidToken)
        );
        assert!(!manager.has_active_at(start + TTL));
    }

    #[test]
    fn cancel_invalidates_token_and_closes_waiter() {
        let manager = PairingManager::new();
        let start = Instant::now();
        let mut session = manager.start_at(start).unwrap();
        let token = session.token.as_str().to_owned();

        assert!(manager.cancel(session.id));
        assert!(!manager.cancel(session.id));
        assert!(session.claimed.try_recv().is_err());
        assert_eq!(
            manager.claim_at(&token, start).err(),
            Some(PairingError::InvalidToken)
        );
    }

    #[test]
    fn claim_failure_notifies_waiter_with_reason() {
        let manager = PairingManager::new();
        let start = Instant::now();
        let mut session = manager.start_at(start).unwrap();
        let token = session.token.as_str().to_owned();

        let claimed = manager.claim_at(&token, start).unwrap();
        claimed.fail("allowlist full".to_owned());
        assert_eq!(
            session.claimed.try_recv().unwrap(),
            ClaimOutcome::Failed("allowlist full".to_owned())
        );
    }

    #[test]
    fn constant_time_eq_compares_bytes_accurately() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(constant_time_eq(b"", b""));
    }
}

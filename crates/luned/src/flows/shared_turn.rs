use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher as _, Hasher as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lune_domain::flows::{
    FLOWS_MAX, GitOid, SharedAsk, SharedRepository, TurnHolder, TurnStanding, TurnWait,
};
use lune_domain::git::{OsDir, ShortBranch};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::{PullNumber, PullPage};
use lune_protocol::machine::MachineId;

use crate::flows::ops;
use crate::git::{self, ClaimRef, Lease, RemoteName};
use crate::log;

pub const SHARED_TURN_LEASE: Duration = Duration::from_secs(180);

pub const SHARED_TURN_RENEW: Duration = Duration::from_secs(45);

pub const SHARED_TURN_POLL_MIN: Duration = Duration::from_secs(8);

pub const SHARED_TURN_POLL_MAX: Duration = Duration::from_secs(16);

const WORKER_RETRY_WAIT: Duration = Duration::from_secs(1);

const MACHINE_NAME_BYTES_MAX: usize = 64;

const CLAIM_NOTE_LINES_MAX: usize = 64;

const UNKNOWN_MACHINE: &str = "another machine";

const CLAIM_HEADER: &str = "lune landing turn";

const _: () = assert!(SHARED_TURN_RENEW.as_secs() > 0);
const _: () = assert!(SHARED_TURN_RENEW.as_secs() * 3 <= SHARED_TURN_LEASE.as_secs());
const _: () = assert!(SHARED_TURN_POLL_MIN.as_secs() > 0);
const _: () = assert!(SHARED_TURN_POLL_MIN.as_secs() <= SHARED_TURN_POLL_MAX.as_secs());
const _: () = assert!(SHARED_TURN_POLL_MAX.as_secs() < SHARED_TURN_LEASE.as_secs());
const _: () = assert!(WORKER_RETRY_WAIT.as_secs() > 0);
const _: () = assert!(MACHINE_NAME_BYTES_MAX > 0);
const _: () = assert!(CLAIM_NOTE_LINES_MAX >= 8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    lease: Duration,
    renew: Duration,
    poll_min: Duration,
    poll_max: Duration,
}

impl Timing {
    pub const DEFAULT: Timing = Timing {
        lease: SHARED_TURN_LEASE,
        renew: SHARED_TURN_RENEW,
        poll_min: SHARED_TURN_POLL_MIN,
        poll_max: SHARED_TURN_POLL_MAX,
    };

    pub fn new(
        lease: Duration,
        renew: Duration,
        poll_min: Duration,
        poll_max: Duration,
    ) -> Result<Timing, String> {
        if lease.is_zero() {
            return Err("shared turn lease must be positive".to_owned());
        }
        if renew.is_zero() || renew >= lease {
            return Err("shared turn renewal must be positive and shorter than lease".to_owned());
        }
        if poll_min.is_zero() || poll_min > poll_max {
            return Err("shared turn poll range must be positive and ordered".to_owned());
        }
        if poll_max >= lease {
            return Err("shared turn maximum poll wait must be shorter than lease".to_owned());
        }
        Ok(Timing {
            lease,
            renew,
            poll_min,
            poll_max,
        })
    }

    #[must_use]
    pub const fn lease(self) -> Duration {
        self.lease
    }

    #[must_use]
    pub const fn renew(self) -> Duration {
        self.renew
    }

    #[must_use]
    pub const fn poll_min(self) -> Duration {
        self.poll_min
    }

    #[must_use]
    pub const fn poll_max(self) -> Duration {
        self.poll_max
    }

    fn assert_valid(self) {
        assert!(!self.lease.is_zero(), "shared turn lease is positive");
        assert!(!self.renew.is_zero(), "shared turn renewal is positive");
        assert!(self.renew < self.lease, "renewal is shorter than lease");
        assert!(!self.poll_min.is_zero(), "minimum poll wait is positive");
        assert!(
            self.poll_min <= self.poll_max,
            "minimum poll wait does not exceed maximum"
        );
        assert!(
            self.poll_max < self.lease,
            "maximum poll wait is shorter than lease"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnIdentity {
    machine: String,
    machine_id: MachineId,
}

impl TurnIdentity {
    #[must_use]
    pub fn local() -> TurnIdentity {
        TurnIdentity::local_in(None)
    }

    #[must_use]
    pub fn local_in(state_dir: Option<&Path>) -> TurnIdentity {
        let kept = match state_dir {
            Some(dir) => crate::machine::kept_in(dir),
            None => crate::machine::kept(),
        };
        let machine_id = match kept {
            Ok(id) => id,
            Err(why) => {
                log::say(&format!(
                    "flows shared turn: could not read machine id, using an ephemeral id: {why}"
                ));
                crate::projects::random(MachineId::of).unwrap_or_else(|_| {
                    let seed = mix_u64(random_seed());
                    MachineId::of(seed.max(1)).expect("non-zero u64 makes a MachineId")
                })
            }
        };
        let raw_node = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        TurnIdentity::of(&raw_node, machine_id)
    }

    #[must_use]
    pub fn of(machine: &str, machine_id: MachineId) -> TurnIdentity {
        let cleaned = sanitize_machine_name(machine);
        let machine = if cleaned.is_empty() {
            machine_id.to_string()
        } else {
            cleaned
        };
        assert_ne!(machine, "");
        assert!(!machine.chars().any(char::is_control));
        TurnIdentity {
            machine,
            machine_id,
        }
    }

    #[must_use]
    pub fn machine(&self) -> &str {
        &self.machine
    }

    #[must_use]
    pub const fn machine_id(&self) -> MachineId {
        self.machine_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TurnKey {
    pub repository: SharedRepository,
    pub base: String,
}

impl TurnKey {
    #[must_use]
    pub fn of(ask: &SharedAsk) -> TurnKey {
        TurnKey {
            repository: ask.repository.clone(),
            base: ask.base.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnLocation {
    pub common: OsDir,
    pub remote: RemoteName,
    pub claim_ref: ClaimRef,
}

impl TurnLocation {
    pub fn resolve(dir: &Dir, pull: &PullPage, base: &str) -> Result<TurnLocation, String> {
        let common = git::common_dir(dir)?;
        let remote_name = ops::remote_for_shared_turn(dir, pull)?;
        let remote = RemoteName::parse(&remote_name)?;
        let base_branch = ShortBranch::parse(base)?;
        let claim_ref = ClaimRef::landing_on(&base_branch)?;
        Ok(TurnLocation {
            common,
            remote,
            claim_ref,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimNote {
    pub machine: String,
    pub machine_id: Option<MachineId>,
    pub pull: Option<PullNumber>,
    pub since_secs: Option<u64>,
    pub renewal: u64,
}

impl ClaimNote {
    #[must_use]
    pub fn format(
        identity: &TurnIdentity,
        pull: PullNumber,
        since_secs: u64,
        renewal: u64,
    ) -> String {
        assert_ne!(identity.machine(), "");
        assert!(!identity.machine().chars().any(char::is_control));
        let formatted = format!(
            "{CLAIM_HEADER}\n\nmachine: {}\nmachine_id: {}\npull: {}\nsince: {since_secs}\nrenewal: {renewal}\n",
            identity.machine(),
            identity.machine_id(),
            pull.get(),
        );
        assert!(!formatted.contains('\0'));
        formatted
    }

    #[must_use]
    pub fn parse(message: &str) -> ClaimNote {
        let mut machine = String::new();
        let mut machine_id = None;
        let mut pull = None;
        let mut since_secs = None;
        let mut renewal = 0;
        for line in message.lines().take(CLAIM_NOTE_LINES_MAX) {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "machine" => machine = sanitize_machine_name(value),
                "machine_id" => machine_id = value.parse::<MachineId>().ok(),
                "pull" => pull = parse_pull_number(value),
                "since" => since_secs = value.parse::<u64>().ok(),
                "renewal" => renewal = value.parse::<u64>().unwrap_or(0),
                _ => {}
            }
        }
        ClaimNote {
            machine,
            machine_id,
            pull,
            since_secs,
            renewal,
        }
    }

    #[must_use]
    pub fn into_holder(self) -> TurnHolder {
        let machine = if self.machine.is_empty() {
            UNKNOWN_MACHINE.to_owned()
        } else {
            self.machine
        };
        TurnHolder {
            machine,
            pull: self.pull,
        }
    }
}

fn parse_pull_number(value: &str) -> Option<PullNumber> {
    let stripped = value
        .strip_prefix('!')
        .or_else(|| value.strip_prefix('#'))
        .unwrap_or(value);
    if let Ok(number) = stripped.parse::<u32>() {
        return PullNumber::of(number);
    }
    PullPage::parse(value).ok().map(|page| page.number())
}

fn sanitize_machine_name(raw: &str) -> String {
    let mut out = String::with_capacity(MACHINE_NAME_BYTES_MAX);
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > MACHINE_NAME_BYTES_MAX {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim().to_owned();
    assert!(trimmed.len() <= MACHINE_NAME_BYTES_MAX);
    assert!(!trimmed.chars().any(char::is_control));
    trimmed
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldLease {
    worktree: WorktreeId,
    location: TurnLocation,
    oid: GitOid,
    since_secs: u64,
    renewal: u64,
}

#[derive(Debug, Default)]
struct LeaseSlot {
    active: AtomicBool,
    held: Mutex<Option<HeldLease>>,
}

impl LeaseSlot {
    fn revoke(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug)]
pub struct TurnGuard {
    worktree: WorktreeId,
    slot: Arc<LeaseSlot>,
}

impl TurnGuard {
    pub fn confirm(&self) -> Result<(), TurnWait> {
        if !self.slot.is_active() {
            return Err(TurnWait::Asked);
        }
        let mut slot = self
            .slot
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.slot.is_active() {
            *slot = None;
            return Err(TurnWait::Asked);
        }
        let Some(held) = slot.clone() else {
            return Err(TurnWait::Asked);
        };
        if held.worktree != self.worktree {
            return Err(TurnWait::Asked);
        }
        match git::claim_at(
            &held.location.common,
            &held.location.remote,
            &held.location.claim_ref,
        ) {
            Ok(Some(remote_oid)) if remote_oid == held.oid => Ok(()),
            Ok(Some(remote_oid)) => {
                *slot = None;
                self.slot.revoke();
                drop(slot);
                let holder =
                    read_holder(&held.location, &remote_oid).unwrap_or_else(unknown_holder);
                Err(TurnWait::TakenBy(holder))
            }
            Ok(None) => {
                *slot = None;
                self.slot.revoke();
                Err(TurnWait::Asked)
            }
            Err(why) => Err(TurnWait::Unreached(why)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldTrack {
    worktree: WorktreeId,
    location: TurnLocation,
    oid: GitOid,
    since_secs: u64,
    renewal: u64,
    last_renewed: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedClaim {
    oid: GitOid,
    first_seen: Instant,
    holder: Option<TurnHolder>,
}

impl ObservedClaim {
    fn displayed_holder(&self) -> TurnHolder {
        self.holder.clone().unwrap_or_else(unknown_holder)
    }
}

enum TurnEntryState {
    Idle,
    Held {
        track: HeldTrack,
        unreached: Option<String>,
    },
    Waiting {
        observed: Option<ObservedClaim>,
        wait: TurnWait,
    },
}

struct TurnEntry {
    slot: Arc<LeaseSlot>,
    in_flight: bool,
    deferred_until: Option<Instant>,
    state: TurnEntryState,
    next_at: Instant,
}

impl TurnEntry {
    fn new(now: Instant) -> TurnEntry {
        TurnEntry {
            slot: Arc::new(LeaseSlot::default()),
            in_flight: false,
            deferred_until: None,
            state: TurnEntryState::Idle,
            next_at: now,
        }
    }

    fn held_track(&self) -> Option<&HeldTrack> {
        match &self.state {
            TurnEntryState::Held { track, .. } => Some(track),
            TurnEntryState::Idle | TurnEntryState::Waiting { .. } => None,
        }
    }

    fn observed(&self) -> Option<&ObservedClaim> {
        match &self.state {
            TurnEntryState::Waiting { observed, .. } => observed.as_ref(),
            TurnEntryState::Idle | TurnEntryState::Held { .. } => None,
        }
    }

    fn wait_reason(&self) -> TurnWait {
        match &self.state {
            TurnEntryState::Held {
                unreached: Some(why),
                ..
            } => TurnWait::Unreached(why.clone()),
            TurnEntryState::Idle
            | TurnEntryState::Held {
                unreached: None, ..
            } => TurnWait::Asked,
            TurnEntryState::Waiting { wait, .. } => wait.clone(),
        }
    }
}

pub struct TurnJob(TurnJobKind);

struct AskJob {
    key: TurnKey,
    ask: SharedAsk,
    slot: Arc<LeaseSlot>,
    identity: TurnIdentity,
    dir: Dir,
    observed: Option<ObservedClaim>,
    lease: Duration,
}

struct RenewJob {
    key: TurnKey,
    ask: SharedAsk,
    slot: Arc<LeaseSlot>,
    identity: TurnIdentity,
    location: TurnLocation,
    expected_oid: GitOid,
    since_secs: u64,
    next_renewal: u64,
}

struct ReleaseJob {
    key: TurnKey,
    slot: Arc<LeaseSlot>,
    location: TurnLocation,
    expected_oid: GitOid,
}

enum TurnJobKind {
    Ask(AskJob),
    Renew(RenewJob),
    Release(ReleaseJob),
}

impl TurnJob {
    #[must_use]
    pub fn key(&self) -> &TurnKey {
        match &self.0 {
            TurnJobKind::Ask(job) => &job.key,
            TurnJobKind::Renew(job) => &job.key,
            TurnJobKind::Release(job) => &job.key,
        }
    }

    #[must_use]
    pub fn worktree(&self) -> Option<WorktreeId> {
        match &self.0 {
            TurnJobKind::Ask(job) => Some(job.ask.worktree),
            TurnJobKind::Renew(job) => Some(job.ask.worktree),
            TurnJobKind::Release(_) => None,
        }
    }

    #[must_use]
    pub fn run(self, now: Instant, now_secs: u64) -> TurnResult {
        match self.0 {
            TurnJobKind::Ask(job) => job.run(now, now_secs),
            TurnJobKind::Renew(job) => job.run(),
            TurnJobKind::Release(job) => job.run(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnResult {
    Acquired {
        key: TurnKey,
        ask: SharedAsk,
        location: TurnLocation,
        oid: GitOid,
        since_secs: u64,
        renewal: u64,
    },
    Renewed {
        key: TurnKey,
        ask: SharedAsk,
        oid: GitOid,
        renewal: u64,
    },
    Lost {
        key: TurnKey,
        ask: SharedAsk,
        wait: TurnWait,
        observed: Option<(GitOid, Option<TurnHolder>)>,
    },
    Occupied {
        key: TurnKey,
        ask: SharedAsk,
        oid: GitOid,
        holder: Option<TurnHolder>,
    },
    StillOccupied {
        key: TurnKey,
        ask: SharedAsk,
        oid: GitOid,
        holder: Option<TurnHolder>,
    },
    FreeAgain {
        key: TurnKey,
        ask: SharedAsk,
    },
    Unreached {
        key: TurnKey,
        ask: SharedAsk,
        why: String,
        kept_hold: bool,
    },
    Released {
        key: TurnKey,
        error: Option<String>,
    },
    Panicked {
        key: TurnKey,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnUpdate {
    pub ask: SharedAsk,
    pub standing: TurnStanding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnApplied {
    pub update: Option<TurnUpdate>,
    pub acquired: bool,
    pub note: Option<String>,
}

pub struct SharedTurns {
    identity: TurnIdentity,
    timing: Timing,
    entries: BTreeMap<TurnKey, TurnEntry>,
    rng: u64,
}

impl SharedTurns {
    #[must_use]
    pub fn new(identity: TurnIdentity, timing: Timing) -> SharedTurns {
        timing.assert_valid();
        let seed = mix_u64(random_seed() ^ identity.machine_id().get());
        SharedTurns {
            identity,
            timing,
            entries: BTreeMap::new(),
            rng: seed.max(1),
        }
    }

    #[must_use]
    pub fn local() -> SharedTurns {
        SharedTurns::new(TurnIdentity::local(), Timing::DEFAULT)
    }

    #[must_use]
    pub fn local_in(state_dir: Option<&Path>) -> SharedTurns {
        SharedTurns::new(TurnIdentity::local_in(state_dir), Timing::DEFAULT)
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_seed(identity: TurnIdentity, timing: Timing, seed: u64) -> SharedTurns {
        timing.assert_valid();
        SharedTurns {
            identity,
            timing,
            entries: BTreeMap::new(),
            rng: seed.max(1),
        }
    }

    #[must_use]
    pub fn identity(&self) -> &TurnIdentity {
        &self.identity
    }

    #[must_use]
    pub fn timing(&self) -> Timing {
        self.timing
    }

    #[must_use]
    pub fn next_due(&self, now: Instant) -> Option<Duration> {
        self.entries
            .values()
            .filter(|entry| !entry.in_flight)
            .map(|entry| {
                let due = match entry.deferred_until {
                    Some(until) if until > entry.next_at => until,
                    _ => entry.next_at,
                };
                due.saturating_duration_since(now)
            })
            .min()
    }

    #[must_use]
    pub fn has_in_flight(&self) -> bool {
        self.entries.values().any(|entry| entry.in_flight)
    }

    pub fn cancel_in_flight(&mut self, key: &TurnKey, now: Instant) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.in_flight = false;
            let retry_at = now + WORKER_RETRY_WAIT;
            entry.deferred_until = Some(retry_at);
            entry.next_at = retry_at;
        }
    }

    #[must_use]
    pub fn guard_for(
        &self,
        worktree: WorktreeId,
        repository: &SharedRepository,
        base: &str,
    ) -> Option<TurnGuard> {
        let key = TurnKey {
            repository: repository.clone(),
            base: base.to_owned(),
        };
        let entry = self.entries.get(&key)?;
        let held = entry.held_track()?;
        (held.worktree == worktree).then(|| TurnGuard {
            worktree,
            slot: Arc::clone(&entry.slot),
        })
    }

    #[must_use]
    pub fn wait_for(&self, repository: &SharedRepository, base: &str) -> TurnWait {
        let key = TurnKey {
            repository: repository.clone(),
            base: base.to_owned(),
        };
        let Some(entry) = self.entries.get(&key) else {
            return TurnWait::Asked;
        };
        entry.wait_reason()
    }

    pub fn on_turn_lost(&mut self, worktree: WorktreeId, wait: &TurnWait, now: Instant) {
        let delay = self.jitter();
        for entry in self.entries.values_mut() {
            let matches_worktree = entry
                .held_track()
                .is_some_and(|held| held.worktree == worktree);
            if !matches_worktree {
                continue;
            }
            match wait {
                TurnWait::Unreached(why) => {
                    if let TurnEntryState::Held { unreached, .. } = &mut entry.state {
                        *unreached = Some(why.clone());
                    }
                }
                TurnWait::Asked | TurnWait::TakenBy(_) => {
                    entry.slot.revoke();
                    entry.slot = Arc::new(LeaseSlot::default());
                    entry.state = TurnEntryState::Waiting {
                        observed: None,
                        wait: wait.clone(),
                    };
                }
            }
            entry.deferred_until = None;
            entry.next_at = now + delay;
        }
    }

    pub fn plan(
        &mut self,
        asks: &[SharedAsk],
        now: Instant,
        folder: impl Fn(WorktreeId) -> Result<Dir, String>,
    ) -> (Vec<TurnJob>, Vec<TurnUpdate>) {
        assert!(asks.len() <= FLOWS_MAX);
        let mut ask_by_key: BTreeMap<TurnKey, &SharedAsk> = BTreeMap::new();
        for ask in asks {
            ask_by_key.insert(TurnKey::of(ask), ask);
        }
        let wanted_keys: BTreeSet<TurnKey> = ask_by_key.keys().cloned().collect();
        self.entries.retain(|key, entry| {
            entry.in_flight || entry.held_track().is_some() || wanted_keys.contains(key)
        });

        let mut jobs = Vec::new();
        let mut immediate = Vec::new();

        for (key, entry) in &mut self.entries {
            if entry.in_flight {
                continue;
            }
            if entry.deferred_until.is_some_and(|until| now < until) {
                continue;
            }
            entry.deferred_until = None;
            let Some((location, expected_oid, held_worktree)) = entry
                .held_track()
                .map(|held| (held.location.clone(), held.oid.clone(), held.worktree))
            else {
                continue;
            };
            let still_wanted = ask_by_key
                .get(key)
                .is_some_and(|ask| ask.worktree == held_worktree);
            if !still_wanted {
                entry.in_flight = true;
                jobs.push(TurnJob(TurnJobKind::Release(ReleaseJob {
                    key: key.clone(),
                    slot: Arc::clone(&entry.slot),
                    location,
                    expected_oid,
                })));
            }
        }

        for (key, ask) in ask_by_key {
            let entry = self
                .entries
                .entry(key.clone())
                .or_insert_with(|| TurnEntry::new(now));
            if entry.in_flight || now < entry.next_at {
                continue;
            }
            if entry.deferred_until.is_some_and(|until| now < until) {
                continue;
            }
            entry.deferred_until = None;
            if let Some((held_worktree, location, expected_oid, since_secs, next_renewal)) =
                entry.held_track().map(|held| {
                    (
                        held.worktree,
                        held.location.clone(),
                        held.oid.clone(),
                        held.since_secs,
                        held.renewal.saturating_add(1),
                    )
                })
            {
                assert_eq!(held_worktree, ask.worktree);
                entry.in_flight = true;
                jobs.push(TurnJob(TurnJobKind::Renew(RenewJob {
                    key,
                    ask: ask.clone(),
                    slot: Arc::clone(&entry.slot),
                    identity: self.identity.clone(),
                    location,
                    expected_oid,
                    since_secs,
                    next_renewal,
                })));
                continue;
            }
            match folder(ask.worktree) {
                Ok(dir) => {
                    entry.in_flight = true;
                    jobs.push(TurnJob(TurnJobKind::Ask(AskJob {
                        key,
                        ask: ask.clone(),
                        slot: Arc::clone(&entry.slot),
                        identity: self.identity.clone(),
                        dir,
                        observed: entry.observed().cloned(),
                        lease: self.timing.lease,
                    })));
                }
                Err(why) => {
                    let delay = self.jitter();
                    if let Some(entry) = self.entries.get_mut(&key) {
                        let prior_observed = entry.observed().cloned();
                        entry.state = TurnEntryState::Waiting {
                            observed: prior_observed,
                            wait: TurnWait::Unreached(why.clone()),
                        };
                        entry.next_at = now + delay;
                    }
                    immediate.push(TurnUpdate {
                        ask: ask.clone(),
                        standing: TurnStanding::Waits(TurnWait::Unreached(why)),
                    });
                }
            }
        }

        (jobs, immediate)
    }

    pub fn apply(&mut self, result: TurnResult, now: Instant) -> TurnApplied {
        let jitter = self.jitter();
        let renew = self.timing.renew;
        match result {
            TurnResult::Acquired {
                key,
                ask,
                location,
                oid,
                since_secs,
                renewal,
            } => {
                let entry = self
                    .entries
                    .entry(key)
                    .or_insert_with(|| TurnEntry::new(now));
                entry.in_flight = false;
                entry.deferred_until = None;
                entry.state = TurnEntryState::Held {
                    track: HeldTrack {
                        worktree: ask.worktree,
                        location,
                        oid,
                        since_secs,
                        renewal,
                        last_renewed: now,
                    },
                    unreached: None,
                };
                entry.next_at = now + renew;
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Held,
                    }),
                    acquired: true,
                    note: None,
                }
            }
            TurnResult::Renewed {
                key,
                ask,
                oid,
                renewal,
            } => {
                let Some(entry) = self.entries.get_mut(&key) else {
                    return TurnApplied {
                        update: None,
                        acquired: false,
                        note: None,
                    };
                };
                entry.in_flight = false;
                entry.deferred_until = None;
                if let TurnEntryState::Held { track, unreached } = &mut entry.state
                    && track.worktree == ask.worktree
                {
                    track.oid = oid;
                    track.renewal = renewal;
                    track.last_renewed = now;
                    *unreached = None;
                    entry.next_at = now + renew;
                    return TurnApplied {
                        update: Some(TurnUpdate {
                            ask,
                            standing: TurnStanding::Held,
                        }),
                        acquired: false,
                        note: None,
                    };
                }
                entry.next_at = now + jitter;
                TurnApplied {
                    update: None,
                    acquired: false,
                    note: None,
                }
            }
            TurnResult::Lost {
                key,
                ask,
                wait,
                observed,
            } => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.deferred_until = None;
                    entry.slot.revoke();
                    entry.slot = Arc::new(LeaseSlot::default());
                    entry.state = TurnEntryState::Waiting {
                        observed: observed.map(|(oid, holder)| ObservedClaim {
                            oid,
                            first_seen: now,
                            holder,
                        }),
                        wait: wait.clone(),
                    };
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(wait),
                    }),
                    acquired: false,
                    note: Some("lost the shared landing turn and returned to the line".to_owned()),
                }
            }
            TurnResult::Occupied {
                key,
                ask,
                oid,
                holder,
            } => {
                let displayed = holder.clone().unwrap_or_else(unknown_holder);
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.deferred_until = None;
                    let first_seen = entry
                        .observed()
                        .filter(|existing| existing.oid == oid)
                        .map_or(now, |existing| existing.first_seen);
                    entry.state = TurnEntryState::Waiting {
                        observed: Some(ObservedClaim {
                            oid,
                            first_seen,
                            holder,
                        }),
                        wait: TurnWait::TakenBy(displayed.clone()),
                    };
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(TurnWait::TakenBy(displayed)),
                    }),
                    acquired: false,
                    note: None,
                }
            }
            TurnResult::StillOccupied {
                key,
                ask,
                oid,
                holder,
            } => {
                let mut displayed = holder.clone().unwrap_or_else(unknown_holder);
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.deferred_until = None;
                    let observed = match entry.observed() {
                        Some(existing) if existing.oid == oid => ObservedClaim {
                            oid,
                            first_seen: existing.first_seen,
                            holder: holder.or_else(|| existing.holder.clone()),
                        },
                        _ => ObservedClaim {
                            oid,
                            first_seen: now,
                            holder,
                        },
                    };
                    displayed = observed.displayed_holder();
                    entry.state = TurnEntryState::Waiting {
                        observed: Some(observed),
                        wait: TurnWait::TakenBy(displayed.clone()),
                    };
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(TurnWait::TakenBy(displayed)),
                    }),
                    acquired: false,
                    note: None,
                }
            }
            TurnResult::FreeAgain { key, ask } => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.deferred_until = None;
                    entry.state = TurnEntryState::Waiting {
                        observed: None,
                        wait: TurnWait::Asked,
                    };
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(TurnWait::Asked),
                    }),
                    acquired: false,
                    note: None,
                }
            }
            TurnResult::Unreached {
                key,
                ask,
                why,
                kept_hold,
            } => {
                let Some(entry) = self.entries.get_mut(&key) else {
                    return TurnApplied {
                        update: None,
                        acquired: false,
                        note: None,
                    };
                };
                entry.in_flight = false;
                entry.deferred_until = None;
                entry.next_at = now + jitter;
                if kept_hold {
                    if let TurnEntryState::Held { track, unreached } = &mut entry.state
                        && track.worktree == ask.worktree
                    {
                        *unreached = Some(why.clone());
                        return TurnApplied {
                            update: Some(TurnUpdate {
                                ask,
                                standing: TurnStanding::Waits(TurnWait::Unreached(why)),
                            }),
                            acquired: false,
                            note: None,
                        };
                    }
                    return TurnApplied {
                        update: None,
                        acquired: false,
                        note: None,
                    };
                }
                let prior_observed = entry.observed().cloned();
                entry.state = TurnEntryState::Waiting {
                    observed: prior_observed,
                    wait: TurnWait::Unreached(why.clone()),
                };
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(TurnWait::Unreached(why)),
                    }),
                    acquired: false,
                    note: None,
                }
            }
            TurnResult::Released { key, error } => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.deferred_until = None;
                    entry.slot.revoke();
                    entry.slot = Arc::new(LeaseSlot::default());
                    entry.state = TurnEntryState::Idle;
                    entry.next_at = now + jitter;
                }
                let note =
                    error.map(|why| format!("could not give back shared landing turn: {why}"));
                TurnApplied {
                    update: None,
                    acquired: false,
                    note,
                }
            }
            TurnResult::Panicked { key } => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.deferred_until = None;
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: None,
                    acquired: false,
                    note: Some("shared landing turn worker panicked".to_owned()),
                }
            }
        }
    }

    fn jitter(&mut self) -> Duration {
        let min_ms = u64::try_from(self.timing.poll_min.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.timing.poll_max.as_millis()).unwrap_or(u64::MAX);
        let delay = if max_ms <= min_ms {
            self.timing.poll_min
        } else {
            let span = max_ms - min_ms + 1;
            let pick = self.next_u64() % span;
            Duration::from_millis(min_ms + pick)
        };
        assert!(delay >= self.timing.poll_min);
        assert!(delay <= self.timing.poll_max);
        delay
    }

    fn next_u64(&mut self) -> u64 {
        self.rng = self.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mix_u64(self.rng)
    }
}

impl AskJob {
    fn run(self, now: Instant, now_secs: u64) -> TurnResult {
        let location = match TurnLocation::resolve(&self.dir, &self.ask.pull, &self.ask.base) {
            Ok(location) => location,
            Err(why) => {
                return TurnResult::Unreached {
                    key: self.key,
                    ask: self.ask,
                    why,
                    kept_hold: false,
                };
            }
        };
        let remote = match git::claim_at(&location.common, &location.remote, &location.claim_ref) {
            Ok(remote) => remote,
            Err(why) => {
                return TurnResult::Unreached {
                    key: self.key,
                    ask: self.ask,
                    why,
                    kept_hold: false,
                };
            }
        };
        let Some(remote_oid) = remote else {
            return self.try_take_or_probe(location, Lease::Absent, now_secs, 0);
        };
        if let Some(obs) = self.observed.as_ref()
            && obs.oid == remote_oid
        {
            if now.saturating_duration_since(obs.first_seen) >= self.lease {
                return self.try_take_or_probe(location, Lease::At(&remote_oid), now_secs, 0);
            }
            if let Some(holder) = obs.holder.as_ref() {
                return TurnResult::StillOccupied {
                    key: self.key,
                    ask: self.ask,
                    oid: remote_oid,
                    holder: Some(holder.clone()),
                };
            }
            let note = git::read_claim(
                &location.common,
                &location.remote,
                &location.claim_ref,
                &remote_oid,
            )
            .ok()
            .map(|message| ClaimNote::parse(&message));
            if let Some(note) = note.as_ref()
                && note.machine_id == Some(self.identity.machine_id())
            {
                let (since_secs, next_renewal) = self.reclaim_params(note, now_secs);
                return self.try_take_or_probe(
                    location,
                    Lease::At(&remote_oid),
                    since_secs,
                    next_renewal,
                );
            }
            return TurnResult::StillOccupied {
                key: self.key,
                ask: self.ask,
                oid: remote_oid,
                holder: note.map(ClaimNote::into_holder),
            };
        }
        let note = git::read_claim(
            &location.common,
            &location.remote,
            &location.claim_ref,
            &remote_oid,
        )
        .ok()
        .map(|message| ClaimNote::parse(&message));
        if let Some(note) = note.as_ref()
            && note.machine_id == Some(self.identity.machine_id())
        {
            let (since_secs, next_renewal) = self.reclaim_params(note, now_secs);
            return self.try_take_or_probe(
                location,
                Lease::At(&remote_oid),
                since_secs,
                next_renewal,
            );
        }
        TurnResult::Occupied {
            key: self.key,
            ask: self.ask,
            oid: remote_oid,
            holder: note.map(ClaimNote::into_holder),
        }
    }

    fn reclaim_params(&self, note: &ClaimNote, now_secs: u64) -> (u64, u64) {
        let since_secs = if note.pull == Some(self.ask.pull.number()) {
            note.since_secs.unwrap_or(now_secs)
        } else {
            now_secs
        };
        (since_secs, note.renewal.saturating_add(1))
    }

    fn try_take_or_probe(
        self,
        location: TurnLocation,
        expected: Lease<'_>,
        since_secs: u64,
        renewal: u64,
    ) -> TurnResult {
        let message =
            ClaimNote::format(&self.identity, self.ask.pull.number(), since_secs, renewal);
        let new_oid = match git::make_claim(&location.common, &message) {
            Ok(oid) => oid,
            Err(why) => {
                return TurnResult::Unreached {
                    key: self.key,
                    ask: self.ask,
                    why,
                    kept_hold: false,
                };
            }
        };
        match git::swap_claim(
            &location.common,
            &location.remote,
            &location.claim_ref,
            expected,
            Some(&new_oid),
        ) {
            Ok(()) => {
                let mut guard = self
                    .slot
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *guard = Some(HeldLease {
                    worktree: self.ask.worktree,
                    location: location.clone(),
                    oid: new_oid.clone(),
                    since_secs,
                    renewal,
                });
                self.slot.active.store(true, Ordering::Release);
                drop(guard);
                TurnResult::Acquired {
                    key: self.key,
                    ask: self.ask,
                    location,
                    oid: new_oid,
                    since_secs,
                    renewal,
                }
            }
            Err(push_err) => {
                match git::claim_at(&location.common, &location.remote, &location.claim_ref) {
                    Ok(Some(winner_oid)) => {
                        if matches!(expected, Lease::At(exp) if *exp == winner_oid) {
                            return TurnResult::Unreached {
                                key: self.key,
                                ask: self.ask,
                                why: push_err,
                                kept_hold: false,
                            };
                        }
                        let holder = read_holder(&location, &winner_oid);
                        TurnResult::Occupied {
                            key: self.key,
                            ask: self.ask,
                            oid: winner_oid,
                            holder,
                        }
                    }
                    Ok(None) => {
                        if matches!(expected, Lease::At(_)) || git::is_claim_race(&push_err) {
                            TurnResult::FreeAgain {
                                key: self.key,
                                ask: self.ask,
                            }
                        } else {
                            TurnResult::Unreached {
                                key: self.key,
                                ask: self.ask,
                                why: push_err,
                                kept_hold: false,
                            }
                        }
                    }
                    Err(_) => TurnResult::Unreached {
                        key: self.key,
                        ask: self.ask,
                        why: push_err,
                        kept_hold: false,
                    },
                }
            }
        }
    }
}

impl RenewJob {
    fn run(self) -> TurnResult {
        if !self.slot.is_active() {
            return TurnResult::Lost {
                key: self.key,
                ask: self.ask,
                wait: TurnWait::Asked,
                observed: None,
            };
        }
        let mut guard = self
            .slot
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let still_matches = self.slot.is_active()
            && guard.as_ref().is_some_and(|held| {
                held.worktree == self.ask.worktree && held.oid == self.expected_oid
            });
        if !still_matches {
            return TurnResult::Lost {
                key: self.key,
                ask: self.ask,
                wait: TurnWait::Asked,
                observed: None,
            };
        }
        let message = ClaimNote::format(
            &self.identity,
            self.ask.pull.number(),
            self.since_secs,
            self.next_renewal,
        );
        let new_oid = match git::make_claim(&self.location.common, &message) {
            Ok(oid) => oid,
            Err(why) => {
                return TurnResult::Unreached {
                    key: self.key,
                    ask: self.ask,
                    why,
                    kept_hold: true,
                };
            }
        };
        match git::swap_claim(
            &self.location.common,
            &self.location.remote,
            &self.location.claim_ref,
            Lease::At(&self.expected_oid),
            Some(&new_oid),
        ) {
            Ok(()) => {
                if let Some(held) = guard.as_mut() {
                    held.oid = new_oid.clone();
                    held.renewal = self.next_renewal;
                }
                TurnResult::Renewed {
                    key: self.key,
                    ask: self.ask,
                    oid: new_oid,
                    renewal: self.next_renewal,
                }
            }
            Err(push_err) => {
                match git::claim_at(
                    &self.location.common,
                    &self.location.remote,
                    &self.location.claim_ref,
                ) {
                    Ok(Some(remote_oid)) if remote_oid != self.expected_oid => {
                        *guard = None;
                        self.slot.revoke();
                        drop(guard);
                        let holder = read_holder(&self.location, &remote_oid);
                        let displayed = holder.clone().unwrap_or_else(unknown_holder);
                        TurnResult::Lost {
                            key: self.key,
                            ask: self.ask,
                            wait: TurnWait::TakenBy(displayed),
                            observed: Some((remote_oid, holder)),
                        }
                    }
                    Ok(None) => {
                        *guard = None;
                        self.slot.revoke();
                        TurnResult::Lost {
                            key: self.key,
                            ask: self.ask,
                            wait: TurnWait::Asked,
                            observed: None,
                        }
                    }
                    Ok(Some(_)) => TurnResult::Unreached {
                        key: self.key,
                        ask: self.ask,
                        why: push_err,
                        kept_hold: true,
                    },
                    Err(ls_err) => TurnResult::Unreached {
                        key: self.key,
                        ask: self.ask,
                        why: ls_err,
                        kept_hold: true,
                    },
                }
            }
        }
    }
}

impl ReleaseJob {
    fn run(self) -> TurnResult {
        self.slot.revoke();
        let mut guard = self
            .slot
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current_oid = guard
            .as_ref()
            .map_or(self.expected_oid, |held| held.oid.clone());
        let outcome = git::swap_claim(
            &self.location.common,
            &self.location.remote,
            &self.location.claim_ref,
            Lease::At(&current_oid),
            None,
        );
        *guard = None;
        TurnResult::Released {
            key: self.key,
            error: outcome.err(),
        }
    }
}

fn unknown_holder() -> TurnHolder {
    TurnHolder {
        machine: UNKNOWN_MACHINE.to_owned(),
        pull: None,
    }
}

fn read_holder(location: &TurnLocation, oid: &GitOid) -> Option<TurnHolder> {
    git::read_claim(&location.common, &location.remote, &location.claim_ref, oid)
        .ok()
        .map(|message| ClaimNote::parse(&message).into_holder())
}

fn random_seed() -> u64 {
    if let Ok(seed) = crate::projects::random(Some) {
        return seed;
    }
    let state = RandomState::new();
    let mut hasher = state.build_hasher();
    hasher.write_u64(u64::from(std::process::id()));
    hasher.finish()
}

const fn mix_u64(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Barrier;
    use std::thread;

    use lune_domain::agent::FlowHarness;
    use lune_domain::flows::{
        CheckoutLocation, FlowControl, FlowEffect, FlowEntry, FlowEvent, FlowMode, FlowRegistry,
        FlowSpec, LandingCheckout, MergeOutcome, MergeStateStatus, Mergeable, PrSnapshot, PrState,
        RebaseOutcome, StageKind, TurnHeard,
    };
    use lune_protocol::github::Checks;

    use super::*;

    const REPO: &str = "github.com/acme/widget";
    const REPO_URL: &str = "https://github.com/acme/widget";

    fn shared_repo() -> SharedRepository {
        SharedRepository::parse(REPO).unwrap()
    }

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn machine(id: u64) -> MachineId {
        MachineId::of(id).unwrap()
    }

    fn pull(number: u32) -> PullPage {
        PullPage::parse(&format!("https://github.com/acme/widget/pull/{number}")).unwrap()
    }

    fn fast_timing() -> Timing {
        Timing::new(
            Duration::from_secs(60),
            Duration::from_secs(15),
            Duration::from_secs(2),
            Duration::from_secs(4),
        )
        .unwrap()
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = crate::git::scratch(dir, args).unwrap();
        String::from_utf8_lossy(&out).trim().to_owned()
    }

    fn point_origin_via_instead_of(clone: &Path, bare: &Path, url: &str) {
        let bare_target = format!("file://{}", bare.display());
        run_git(clone, &["remote", "set-url", "origin", url]);
        run_git(
            clone,
            &["config", &format!("url.{bare_target}.insteadOf"), url],
        );
    }

    struct BareRig {
        temp: tempfile::TempDir,
        bare: OsDir,
        alpha_dir: Dir,
        beta_dir: Dir,
        base_oid: GitOid,
    }

    impl BareRig {
        fn new() -> BareRig {
            let temp = tempfile::tempdir().unwrap();
            let bare_path = temp.path().join("remote.git");
            fs::create_dir_all(&bare_path).unwrap();
            run_git(&bare_path, &["init", "--bare", "-b", "main"]);

            let seed = temp.path().join("seed");
            fs::create_dir_all(&seed).unwrap();
            run_git(&seed, &["init", "-b", "main"]);
            fs::write(seed.join("README"), "hello\n").unwrap();
            run_git(&seed, &["add", "README"]);
            run_git(&seed, &["commit", "-m", "initial"]);
            let head = run_git(&seed, &["rev-parse", "HEAD"]);
            run_git(
                &seed,
                &["remote", "add", "origin", bare_path.to_str().unwrap()],
            );
            run_git(&seed, &["push", "-u", "origin", "main"]);

            let alpha = temp.path().join("alpha");
            run_git(
                temp.path(),
                &[
                    "clone",
                    bare_path.to_str().unwrap(),
                    alpha.to_str().unwrap(),
                ],
            );
            point_origin_via_instead_of(&alpha, &bare_path, REPO_URL);
            let beta = temp.path().join("beta");
            run_git(
                temp.path(),
                &["clone", bare_path.to_str().unwrap(), beta.to_str().unwrap()],
            );
            point_origin_via_instead_of(&beta, &bare_path, REPO_URL);

            BareRig {
                bare: OsDir::parse(bare_path.to_str().unwrap()).unwrap(),
                alpha_dir: Dir::parse(alpha.to_str().unwrap()).unwrap(),
                beta_dir: Dir::parse(beta.to_str().unwrap()).unwrap(),
                base_oid: GitOid::parse(&head).unwrap(),
                temp,
            }
        }

        fn claim_refs(&self) -> Vec<String> {
            let listed = run_git(
                self.bare.as_path(),
                &[
                    "--git-dir",
                    ".",
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/lune/",
                ],
            );
            if listed.is_empty() {
                Vec::new()
            } else {
                listed.lines().map(str::to_owned).collect()
            }
        }

        fn claim_oid(&self, base: &str) -> Option<GitOid> {
            let out = crate::git::scratch(
                self.bare.as_path(),
                &[
                    "--git-dir",
                    ".",
                    "rev-parse",
                    "--verify",
                    &format!("refs/lune/landing/{base}"),
                ],
            )
            .ok()?;
            let text = String::from_utf8_lossy(&out);
            Some(GitOid::parse(text.trim()).unwrap())
        }
    }

    struct MachineNode {
        registry: FlowRegistry,
        turns: SharedTurns,
        dir: Dir,
        worktree: WorktreeId,
    }

    impl MachineNode {
        fn new(
            name: &str,
            id: u64,
            dir: Dir,
            worktree: WorktreeId,
            shared_repos: BTreeSet<SharedRepository>,
            seed: u64,
        ) -> MachineNode {
            let mut registry = FlowRegistry::default();
            registry.share_turns_in(shared_repos);
            let identity = TurnIdentity::of(name, machine(id));
            let turns = SharedTurns::with_seed(identity, fast_timing(), seed);
            MachineNode {
                registry,
                turns,
                dir,
                worktree,
            }
        }

        fn start_landing(
            &mut self,
            pr_num: u32,
            base: &str,
            head: &GitOid,
            now_secs: u64,
        ) -> Vec<FlowEffect> {
            let mut spec = FlowSpec::default_spec();
            spec.stages.retain(|stage| stage.kind == StageKind::Land);
            let effects = self
                .registry
                .start_at(
                    self.worktree,
                    spec,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    now_secs,
                )
                .unwrap();
            assert!(
                matches!(effects.as_slice(), [FlowEffect::PushIfAhead { .. }]),
                "{effects:?}"
            );
            let shares_widget = self
                .registry
                .repositories_sharing_turns()
                .contains(&shared_repo());
            if shares_widget {
                assert_eq!(
                    self.registry.handle(
                        self.worktree,
                        FlowEvent::LandingTurnLost(TurnWait::Asked),
                        now_secs,
                    ),
                    []
                );
            } else {
                let pushed = LandingCheckout {
                    location: CheckoutLocation {
                        folder: self.dir.clone(),
                        common_dir: git::common_dir(&self.dir).unwrap(),
                        branch: ShortBranch::parse("feat").unwrap(),
                    },
                    head: head.clone(),
                };
                self.registry.handle(
                    self.worktree,
                    FlowEvent::PushFinished {
                        result: Ok(pushed),
                        now_secs,
                    },
                    now_secs,
                );
            }
            let snap = self.snapshot(pr_num, base, head, MergeStateStatus::Clean, None);
            self.poll(snap, now_secs + 1)
        }

        fn snapshot(
            &self,
            pr_num: u32,
            base: &str,
            head: &GitOid,
            merge_state: MergeStateStatus,
            checks: Option<Checks>,
        ) -> PrSnapshot {
            PrSnapshot {
                url: pull(pr_num),
                title: None,
                state: PrState::Open,
                head_oid: head.clone(),
                base_name: base.to_owned(),
                mergeable: Mergeable::Mergeable,
                merge_state,
                checks: checks.or(Some(Checks {
                    pending: 0,
                    failed: 0,
                    passed: 2,
                })),
                location: CheckoutLocation {
                    folder: self.dir.clone(),
                    common_dir: git::common_dir(&self.dir).unwrap(),
                    branch: ShortBranch::parse("feat").unwrap(),
                },
            }
        }

        fn poll(&mut self, snapshot: PrSnapshot, now_secs: u64) -> Vec<FlowEffect> {
            self.registry.handle(
                self.worktree,
                FlowEvent::PrSnapshot { snapshot, now_secs },
                now_secs,
            )
        }

        fn plan_jobs(&mut self, now: Instant) -> Vec<TurnJob> {
            let asks = self.registry.shared_asks();
            let dir = self.dir.clone();
            let (jobs, immediate) = self.turns.plan(&asks, now, |_| Ok(dir.clone()));
            for update in immediate {
                self.registry.hear_shared_turn(&update.ask, update.standing);
            }
            jobs
        }

        fn step_turns(&mut self, now: Instant, now_secs: u64) -> Vec<TurnHeard> {
            let jobs = self.plan_jobs(now);
            let mut heard = Vec::new();
            for job in jobs {
                let result = job.run(now, now_secs);
                let applied = self.turns.apply(result, now);
                if let Some(update) = applied.update {
                    heard.push(self.registry.hear_shared_turn(&update.ask, update.standing));
                }
            }
            heard
        }

        fn badge(&self) -> String {
            self.registry.summary(self.worktree).unwrap().badge
        }

        fn detail(&self) -> Option<String> {
            self.registry.summary(self.worktree).unwrap().detail
        }

        fn guard(&self, base: &str) -> Option<TurnGuard> {
            self.turns.guard_for(self.worktree, &shared_repo(), base)
        }

        fn advance_to_merge(&mut self, pr_num: u32, base: &str, head: &GitOid, now_secs: u64) {
            let snap = self.snapshot(pr_num, base, head, MergeStateStatus::Clean, None);
            let effects = self.poll(snap.clone(), now_secs);
            assert_eq!(
                effects,
                [FlowEffect::RunRebase {
                    worktree: self.worktree
                }]
            );
            let push_effects = self.registry.handle(
                self.worktree,
                FlowEvent::RebaseFinished(RebaseOutcome::Already),
                now_secs + 1,
            );
            assert!(
                matches!(push_effects.as_slice(), [FlowEffect::PushIfAhead { .. }]),
                "{push_effects:?}"
            );
            let guard = self.guard(base).unwrap();
            assert_eq!(guard.confirm(), Ok(()));
            let pushed = LandingCheckout {
                location: snap.location.clone(),
                head: head.clone(),
            };
            self.registry.handle(
                self.worktree,
                FlowEvent::PushFinished {
                    result: Ok(pushed),
                    now_secs: now_secs + 2,
                },
                now_secs + 2,
            );
            assert!(self.badge().ends_with(" CI"), "{}", self.badge());
            let merge_effects = self.poll(snap, now_secs + 3);
            assert!(
                matches!(merge_effects.as_slice(), [FlowEffect::MergePr { .. }]),
                "{merge_effects:?}"
            );
            assert_eq!(guard.confirm(), Ok(()));
            self.registry.handle(
                self.worktree,
                FlowEvent::MergeFinished {
                    outcome: MergeOutcome::Merged,
                    now_secs: now_secs + 4,
                },
                now_secs + 4,
            );
        }
    }

    #[test]
    fn claim_note_round_trips_and_handles_missing_fields() {
        let identity = TurnIdentity::of("elo\n", machine(0x00ab_cdef_0123_4567));
        let formatted = ClaimNote::format(&identity, PullNumber::of(42).unwrap(), 1_700_000_000, 3);
        let parsed = ClaimNote::parse(&formatted);
        assert_eq!(parsed.machine, "elo");
        assert_eq!(parsed.machine_id, Some(machine(0x00ab_cdef_0123_4567)));
        assert_eq!(parsed.pull, PullNumber::of(42));
        assert_eq!(parsed.since_secs, Some(1_700_000_000));
        assert_eq!(parsed.renewal, 3);

        let fallback = ClaimNote::parse("unrecognized commit message");
        assert_eq!(
            fallback.into_holder(),
            TurnHolder {
                machine: UNKNOWN_MACHINE.to_owned(),
                pull: None,
            }
        );
    }

    #[test]
    fn two_machines_on_one_bare_repo_land_one_at_a_time_and_second_goes_after_merge() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);
        assert!(alpha.badge().ends_with(" in line"));
        assert!(beta.badge().ends_with(" in line"));

        alpha.step_turns(t0, 1005);
        beta.step_turns(t0, 1005);
        assert_eq!(rig.claim_refs(), ["refs/lune/landing/main"]);
        assert_eq!(
            beta.detail().as_deref(),
            Some("waiting its turn to land: !1 on alpha lands first")
        );
        assert!(beta.badge().ends_with(" in line"));
        assert_eq!(
            beta.poll(
                beta.snapshot(2, "main", &rig.base_oid, MergeStateStatus::Clean, None),
                1006
            ),
            []
        );

        alpha.advance_to_merge(1, "main", &rig.base_oid, 1010);
        assert_eq!(alpha.registry.shared_asks(), []);

        alpha.step_turns(t0 + Duration::from_secs(5), 1015);
        assert_eq!(rig.claim_refs(), Vec::<String>::new());

        beta.step_turns(t0 + Duration::from_secs(6), 1016);
        assert_eq!(rig.claim_refs(), ["refs/lune/landing/main"]);
        beta.advance_to_merge(2, "main", &rig.base_oid, 1020);
        beta.step_turns(t0 + Duration::from_secs(7), 1025);
        assert_eq!(rig.claim_refs(), Vec::<String>::new());
    }

    #[test]
    fn two_machines_racing_at_the_same_moment_pick_one_winner() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        let alpha_job = alpha.plan_jobs(t0).pop().unwrap();
        let beta_job = beta.plan_jobs(t0).pop().unwrap();
        let barrier = Barrier::new(2);
        let (alpha_res, beta_res) = thread::scope(|scope| {
            let b = &barrier;
            let h1 = scope.spawn(move || {
                b.wait();
                alpha_job.run(t0, 1005)
            });
            let h2 = scope.spawn(move || {
                b.wait();
                beta_job.run(t0, 1005)
            });
            (h1.join().unwrap(), h2.join().unwrap())
        });

        let a_won = matches!(alpha_res, TurnResult::Acquired { .. });
        let b_won = matches!(beta_res, TurnResult::Acquired { .. });
        assert_ne!(a_won, b_won, "alpha={alpha_res:?}, beta={beta_res:?}");

        let a_applied = alpha.turns.apply(alpha_res, t0);
        if let Some(update) = a_applied.update {
            alpha
                .registry
                .hear_shared_turn(&update.ask, update.standing);
        }
        let b_applied = beta.turns.apply(beta_res, t0);
        if let Some(update) = b_applied.update {
            beta.registry.hear_shared_turn(&update.ask, update.standing);
        }

        let (winner, loser, winner_name, winner_pr) = if a_won {
            (&mut alpha, &mut beta, "alpha", 1)
        } else {
            (&mut beta, &mut alpha, "beta", 2)
        };
        assert_eq!(
            loser.detail().as_deref(),
            Some(
                format!("waiting its turn to land: !{winner_pr} on {winner_name} lands first")
                    .as_str()
            )
        );
        assert!(loser.badge().ends_with(" in line"));
        assert_eq!(winner.registry.next_in_line_due(), [winner.worktree]);
        assert_eq!(loser.registry.next_in_line_due(), []);
    }

    #[test]
    fn holder_stops_renewing_and_waiter_takes_over_after_full_lease_while_renewal_prevents_takeover()
     {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1);
        let first_oid = rig.claim_oid("main").unwrap();

        beta.step_turns(t0, 100_000);
        assert!(beta.guard("main").is_none());

        alpha.step_turns(t0 + Duration::from_secs(20), 100_020);
        let renewed_oid = rig.claim_oid("main").unwrap();
        assert_ne!(renewed_oid, first_oid);

        beta.step_turns(t0 + Duration::from_secs(25), 100_025);
        assert!(beta.guard("main").is_none());

        beta.step_turns(t0 + Duration::from_secs(84), 100_084);
        assert!(
            beta.guard("main").is_none(),
            "must not take over before seeing the renewed oid unchanged for the full 60s lease"
        );
        assert_eq!(rig.claim_oid("main"), Some(renewed_oid.clone()));

        beta.step_turns(t0 + Duration::from_secs(89), 100_089);
        assert!(beta.guard("main").is_some());
        assert_ne!(rig.claim_oid("main"), Some(renewed_oid));
        assert_eq!(beta.registry.next_in_line_due(), [wt(2)]);
    }

    #[test]
    fn stale_holder_returning_after_takeover_refuses_to_push_or_merge_and_returns_in_line() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1000);
        let snap = alpha.snapshot(1, "main", &rig.base_oid, MergeStateStatus::Clean, None);
        let effects = alpha.poll(snap.clone(), 1001);
        assert_eq!(effects, [FlowEffect::RunRebase { worktree: wt(1) }]);
        alpha.registry.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Already),
            1002,
        );
        let pushed = LandingCheckout {
            location: snap.location.clone(),
            head: rig.base_oid.clone(),
        };
        alpha.registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed),
                now_secs: 1003,
            },
            1003,
        );
        assert!(alpha.badge().ends_with(" CI"));

        let stale_guard = alpha.guard("main").unwrap();
        beta.step_turns(t0, 1005);
        beta.step_turns(t0 + Duration::from_secs(60), 1065);
        assert!(beta.guard("main").is_some());

        let lost_wait = stale_guard.confirm().unwrap_err();
        assert_eq!(
            lost_wait,
            TurnWait::TakenBy(TurnHolder {
                machine: "beta".to_owned(),
                pull: PullNumber::of(2),
            })
        );
        alpha
            .turns
            .on_turn_lost(wt(1), &lost_wait, t0 + Duration::from_secs(61));
        alpha
            .registry
            .handle(wt(1), FlowEvent::LandingTurnLost(lost_wait), 1066);
        assert!(alpha.badge().ends_with(" in line"));
        assert_eq!(
            alpha.detail().as_deref(),
            Some("waiting its turn to land: !2 on beta lands first")
        );
    }

    #[test]
    fn holder_renewal_after_takeover_puts_waiting_ci_ship_back_in_line() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1000);
        let snap = alpha.snapshot(1, "main", &rig.base_oid, MergeStateStatus::Clean, None);
        alpha.poll(snap.clone(), 1001);
        alpha.registry.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Already),
            1002,
        );
        let pushed = LandingCheckout {
            location: snap.location,
            head: rig.base_oid.clone(),
        };
        alpha.registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed),
                now_secs: 1003,
            },
            1003,
        );
        assert!(alpha.badge().ends_with(" CI"));

        beta.step_turns(t0, 1005);
        beta.step_turns(t0 + Duration::from_secs(60), 1065);
        assert!(beta.guard("main").is_some());

        let heard = alpha.step_turns(t0 + Duration::from_secs(65), 1070);
        assert_eq!(heard, [TurnHeard::BackInLine]);
        assert!(alpha.badge().ends_with(" in line"));
        assert_eq!(
            alpha.detail().as_deref(),
            Some("waiting its turn to land: !2 on beta lands first")
        );
    }

    #[test]
    fn holder_releases_turn_on_pause_ci_failure_or_abort() {
        for action in ["pause", "ci_fail", "abort"] {
            let rig = BareRig::new();
            let shared = BTreeSet::from([shared_repo()]);
            let mut alpha =
                MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
            let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
            let t0 = Instant::now();

            alpha.start_landing(1, "main", &rig.base_oid, 1000);
            beta.start_landing(2, "main", &rig.base_oid, 1000);

            alpha.step_turns(t0, 1005);
            let snap = alpha.snapshot(1, "main", &rig.base_oid, MergeStateStatus::Clean, None);
            alpha.poll(snap.clone(), 1006);
            alpha.registry.handle(
                wt(1),
                FlowEvent::RebaseFinished(RebaseOutcome::Already),
                1007,
            );
            let pushed = LandingCheckout {
                location: snap.location.clone(),
                head: rig.base_oid.clone(),
            };
            alpha.registry.handle(
                wt(1),
                FlowEvent::PushFinished {
                    result: Ok(pushed),
                    now_secs: 1008,
                },
                1008,
            );
            beta.step_turns(t0, 1009);
            assert!(beta.badge().ends_with(" in line"), "{action}");
            assert_eq!(rig.claim_refs(), ["refs/lune/landing/main"], "{action}");

            match action {
                "pause" => {
                    alpha
                        .registry
                        .control(wt(1), FlowControl::Pause, 1010)
                        .unwrap();
                }
                "ci_fail" => {
                    let failed = alpha.snapshot(
                        1,
                        "main",
                        &rig.base_oid,
                        MergeStateStatus::Clean,
                        Some(Checks {
                            pending: 0,
                            failed: 1,
                            passed: 1,
                        }),
                    );
                    let effects = alpha.poll(failed, 1010);
                    assert!(
                        matches!(effects.as_slice(), [FlowEffect::KeepChecks { .. }]),
                        "{action}: {effects:?}"
                    );
                }
                "abort" => {
                    alpha
                        .registry
                        .control(wt(1), FlowControl::Abort, 1010)
                        .unwrap();
                }
                _ => unreachable!(),
            }

            alpha.step_turns(t0 + Duration::from_secs(1), 1011);
            assert!(
                rig.claim_refs().is_empty(),
                "{action} must release refs/lune/landing/main"
            );

            beta.step_turns(t0 + Duration::from_secs(5), 1015);
            assert!(beta.guard("main").is_some(), "{action}");
            assert_eq!(beta.registry.next_in_line_due(), [wt(2)], "{action}");
        }
    }

    #[test]
    fn unreachable_remote_keeps_ship_in_line_and_refuses_merge() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1005);
        let guard = alpha.guard("main").unwrap();
        assert_eq!(guard.confirm(), Ok(()));

        fs::remove_dir_all(rig.bare.as_path()).unwrap();

        beta.step_turns(t0, 1006);
        assert!(beta.badge().ends_with(" in line"));
        assert!(
            beta.detail()
                .as_deref()
                .is_some_and(|d| d.contains("could not ask for the shared turn")),
            "{:?}",
            beta.detail()
        );
        assert_eq!(
            beta.poll(
                beta.snapshot(2, "main", &rig.base_oid, MergeStateStatus::Clean, None),
                1007
            ),
            []
        );

        let err = guard.confirm().unwrap_err();
        assert!(matches!(err, TurnWait::Unreached(_)), "{err:?}");
    }

    #[test]
    fn unlisted_repository_writes_no_ref_and_lands_unchanged() {
        let rig = BareRig::new();
        let other_only =
            BTreeSet::from([SharedRepository::parse("github.com/acme/other").unwrap()]);
        let mut alpha = MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), other_only, 1);
        let t0 = Instant::now();

        let effects = alpha.start_landing(1, "main", &rig.base_oid, 1000);
        assert_eq!(alpha.registry.shared_asks(), []);
        assert_eq!(alpha.plan_jobs(t0).len(), 0);
        assert_eq!(rig.claim_refs(), Vec::<String>::new());
        assert!(
            matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]),
            "{effects:?}"
        );
        assert_eq!(rig.claim_refs(), Vec::<String>::new());
    }

    #[test]
    fn turn_survives_luned_restart_and_continues_without_waiting_for_lease() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared.clone(), 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1005);
        let snap = alpha.snapshot(1, "main", &rig.base_oid, MergeStateStatus::Clean, None);
        alpha.poll(snap.clone(), 1006);
        alpha.registry.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Already),
            1007,
        );
        let pushed = LandingCheckout {
            location: snap.location.clone(),
            head: rig.base_oid.clone(),
        };
        alpha.registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed),
                now_secs: 1008,
            },
            1008,
        );
        let before_restart_oid = rig.claim_oid("main").unwrap();
        beta.step_turns(t0, 1009);
        assert!(beta.badge().ends_with(" in line"));

        let saved_json = serde_json::to_string(&alpha.registry).unwrap();
        let mut reloaded: FlowRegistry = serde_json::from_str(&saved_json).unwrap();
        reloaded.on_daemon_restarted_detailed();
        reloaded.share_turns_in(shared);
        reloaded.control(wt(1), FlowControl::Resume, 1015).unwrap();

        let mut restarted_alpha = MachineNode {
            registry: reloaded,
            turns: SharedTurns::with_seed(TurnIdentity::of("alpha", machine(1)), fast_timing(), 99),
            dir: rig.alpha_dir.clone(),
            worktree: wt(1),
        };
        assert_eq!(restarted_alpha.registry.next_in_line_due(), [wt(1)]);
        restarted_alpha.poll(snap, 1016);
        assert_eq!(restarted_alpha.registry.shared_asks().len(), 1);

        restarted_alpha.step_turns(t0 + Duration::from_secs(2), 1017);
        let reclaimed_oid = rig.claim_oid("main").unwrap();
        assert_ne!(reclaimed_oid, before_restart_oid);
        assert!(restarted_alpha.guard("main").is_some());
        assert_eq!(restarted_alpha.registry.next_in_line_due(), [wt(1)]);

        beta.step_turns(t0 + Duration::from_secs(10), 1025);
        assert!(beta.guard("main").is_none());
        assert!(beta.badge().ends_with(" in line"));

        restarted_alpha.advance_to_merge(1, "main", &rig.base_oid, 1030);
        restarted_alpha.step_turns(t0 + Duration::from_secs(15), 1035);
        assert_eq!(rig.claim_refs(), Vec::<String>::new());
    }

    #[test]
    fn different_base_branches_on_same_repo_do_not_block_each_other() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "release", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1005);
        beta.step_turns(t0, 1005);

        assert!(alpha.guard("main").is_some());
        assert!(beta.guard("release").is_some());
        assert_eq!(
            rig.claim_refs(),
            ["refs/lune/landing/main", "refs/lune/landing/release"]
        );
    }

    #[test]
    fn fork_remote_is_refused_and_never_receives_a_claim_ref() {
        let rig = BareRig::new();
        let fork_bare = rig.temp.path().join("fork.git");
        fs::create_dir_all(&fork_bare).unwrap();
        run_git(&fork_bare, &["init", "--bare", "-b", "main"]);
        let fork_clone = rig.temp.path().join("fork-work");
        run_git(
            rig.temp.path(),
            &["clone", rig.bare.as_str(), fork_clone.to_str().unwrap()],
        );
        point_origin_via_instead_of(&fork_clone, &fork_bare, "https://github.com/forker/widget");
        let fork_dir = Dir::parse(fork_clone.to_str().unwrap()).unwrap();

        let err = TurnLocation::resolve(&fork_dir, &pull(1), "main").unwrap_err();
        assert!(err.contains("has no remote matching"), "{err}");
        let listed = run_git(
            &fork_bare,
            &[
                "--git-dir",
                ".",
                "for-each-ref",
                "--format=%(refname)",
                "refs/lune/",
            ],
        );
        assert!(
            listed.is_empty(),
            "fork must never receive a claim ref: {listed}"
        );
    }

    #[test]
    fn non_race_push_rejection_surfaces_as_unreached_instead_of_silently_retrying() {
        use std::os::unix::fs::PermissionsExt as _;

        let rig = BareRig::new();
        let hook = rig.bare.as_path().join("hooks/pre-receive");
        fs::write(
            &hook,
            "#!/bin/sh\necho 'refs/lune/ protected' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha = MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared, 1);
        let t0 = Instant::now();
        alpha.start_landing(1, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1005);
        assert_eq!(rig.claim_refs(), Vec::<String>::new());
        assert!(
            alpha
                .detail()
                .as_deref()
                .is_some_and(|d| d.contains("could not ask for the shared turn")),
            "{:?}",
            alpha.detail()
        );
    }

    #[test]
    fn stale_renewed_after_turn_lost_does_not_regress_standing_to_held() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha = MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared, 1);
        let t0 = Instant::now();
        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        alpha.step_turns(t0, 1005);
        assert!(alpha.guard("main").is_some());

        let ask = alpha.registry.shared_asks().pop().unwrap();
        let key = TurnKey::of(&ask);
        let beta_wait = TurnWait::TakenBy(TurnHolder {
            machine: "beta".to_owned(),
            pull: PullNumber::of(9),
        });
        alpha
            .turns
            .on_turn_lost(wt(1), &beta_wait, t0 + Duration::from_secs(10));
        assert!(alpha.guard("main").is_none());

        let stale_renewed = alpha.turns.apply(
            TurnResult::Renewed {
                key: key.clone(),
                ask: ask.clone(),
                oid: rig.base_oid.clone(),
                renewal: 2,
            },
            t0 + Duration::from_secs(11),
        );
        assert!(stale_renewed.update.is_none());
        assert!(alpha.guard("main").is_none());
        assert_eq!(alpha.turns.wait_for(&shared_repo(), "main"), beta_wait);
        assert!(
            alpha.turns.next_due(t0 + Duration::from_secs(11)).unwrap() <= fast_timing().poll_max()
        );

        let stale_unreached = alpha.turns.apply(
            TurnResult::Unreached {
                key,
                ask,
                why: "old timeout".to_owned(),
                kept_hold: true,
            },
            t0 + Duration::from_secs(12),
        );
        assert!(stale_unreached.update.is_none());
        assert_eq!(alpha.turns.wait_for(&shared_repo(), "main"), beta_wait);
    }

    #[test]
    fn cancel_in_flight_backs_off_and_panicked_worker_clears_in_flight() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha = MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared, 1);
        let t0 = Instant::now();
        alpha.start_landing(1, "main", &rig.base_oid, 1000);

        let job = alpha.plan_jobs(t0).pop().unwrap();
        let key = job.key().clone();
        assert!(alpha.turns.has_in_flight());

        alpha.turns.cancel_in_flight(&key, t0);
        assert!(!alpha.turns.has_in_flight());
        assert_eq!(alpha.turns.next_due(t0), Some(WORKER_RETRY_WAIT));
        assert!(alpha.plan_jobs(t0).is_empty());

        let job = alpha.plan_jobs(t0 + WORKER_RETRY_WAIT).pop().unwrap();
        assert!(alpha.turns.has_in_flight());
        let applied = alpha.turns.apply(
            TurnResult::Panicked {
                key: job.key().clone(),
            },
            t0 + WORKER_RETRY_WAIT,
        );
        assert!(!alpha.turns.has_in_flight());
        assert!(applied.note.is_some());
        assert!(alpha.turns.next_due(t0 + WORKER_RETRY_WAIT).unwrap() >= fast_timing().poll_min());
    }

    #[test]
    fn invalid_base_branch_names_and_timings_are_rejected() {
        for bad_base in [
            "../../heads/main",
            "a..b",
            "a@{0}",
            "a*",
            "a.lock",
            "/main",
            "main/",
            "main.",
            "@",
        ] {
            let branch = ShortBranch::parse(bad_base).unwrap();
            assert!(
                ClaimRef::landing_on(&branch).is_err(),
                "{bad_base:?} must be rejected"
            );
        }
        assert!(ClaimRef::landing_on(&ShortBranch::parse("release/v1.0").unwrap()).is_ok());

        let s = Duration::from_secs;
        assert!(Timing::new(s(0), s(1), s(1), s(2)).is_err());
        assert!(Timing::new(s(60), s(0), s(1), s(2)).is_err());
        assert!(Timing::new(s(60), s(60), s(1), s(2)).is_err());
        assert!(Timing::new(s(60), s(15), s(0), s(2)).is_err());
        assert!(Timing::new(s(60), s(15), s(5), s(4)).is_err());
        assert!(Timing::new(s(60), s(15), s(5), s(60)).is_err());
    }

    #[test]
    fn unresolved_holder_retries_read_claim_and_reclaims_own_turn_before_lease() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha = MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared, 1);
        let t0 = Instant::now();
        alpha.start_landing(1, "main", &rig.base_oid, 1000);

        let common = git::common_dir(&rig.alpha_dir).unwrap();
        let remote = RemoteName::parse("origin").unwrap();
        let claim_ref = ClaimRef::landing_on(&ShortBranch::parse("main").unwrap()).unwrap();
        let note = ClaimNote::format(
            &TurnIdentity::of("alpha", machine(1)),
            PullNumber::of(1).unwrap(),
            1000,
            0,
        );
        let oid = git::make_claim(&common, &note).unwrap();
        git::swap_claim(&common, &remote, &claim_ref, Lease::Absent, Some(&oid)).unwrap();

        let ask = alpha.registry.shared_asks().pop().unwrap();
        let key = TurnKey::of(&ask);
        let _ = alpha.plan_jobs(t0);
        alpha.turns.apply(
            TurnResult::Occupied {
                key,
                ask,
                oid: oid.clone(),
                holder: None,
            },
            t0,
        );
        assert!(alpha.guard("main").is_none());

        alpha.step_turns(t0 + Duration::from_secs(5), 1005);
        assert!(
            alpha.guard("main").is_some(),
            "unresolved observation retries read_claim and reclaims own turn immediately"
        );
        assert_ne!(rig.claim_oid("main"), Some(oid));
    }

    #[test]
    fn plan_defers_git_resolution_and_ask_job_reports_unreached_preserving_observed() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1005);
        let alpha_oid = rig.claim_oid("main").unwrap();
        beta.step_turns(t0, 1006);
        assert!(beta.guard("main").is_none());

        let not_a_repo = tempfile::tempdir().unwrap();
        let bad_dir = Dir::parse(not_a_repo.path().to_str().unwrap()).unwrap();
        let asks = beta.registry.shared_asks();
        let t1 = t0 + Duration::from_secs(5);
        let (mut jobs, immediate) = beta.turns.plan(&asks, t1, |_| Ok(bad_dir.clone()));
        assert_eq!(immediate, []);
        assert_eq!(jobs.len(), 1);

        let result = jobs.pop().unwrap().run(t1, 1011);
        assert!(
            matches!(
                &result,
                TurnResult::Unreached {
                    kept_hold: false,
                    ..
                }
            ),
            "{result:?}"
        );
        let applied = beta.turns.apply(result, t1);
        assert!(matches!(
            applied.update.as_ref().map(|u| &u.standing),
            Some(TurnStanding::Waits(TurnWait::Unreached(_)))
        ));
        assert!(matches!(
            beta.turns.wait_for(&shared_repo(), "main"),
            TurnWait::Unreached(_)
        ));
        let due = beta.turns.next_due(t1).unwrap();
        assert!(due >= fast_timing().poll_min());
        assert!(due <= fast_timing().poll_max());

        beta.step_turns(t0 + fast_timing().lease(), 1066);
        assert!(
            beta.guard("main").is_some(),
            "prior observed claim must be preserved across worker resolution errors"
        );
        assert_ne!(rig.claim_oid("main"), Some(alpha_oid));
    }

    #[test]
    fn missing_worktree_in_plan_produces_immediate_unreached_update_preserving_observed() {
        let rig = BareRig::new();
        let shared = BTreeSet::from([shared_repo()]);
        let mut alpha =
            MachineNode::new("alpha", 1, rig.alpha_dir.clone(), wt(1), shared.clone(), 1);
        let mut beta = MachineNode::new("beta", 2, rig.beta_dir.clone(), wt(2), shared, 2);
        let t0 = Instant::now();

        alpha.start_landing(1, "main", &rig.base_oid, 1000);
        beta.start_landing(2, "main", &rig.base_oid, 1000);

        alpha.step_turns(t0, 1005);
        let alpha_oid = rig.claim_oid("main").unwrap();
        beta.step_turns(t0, 1006);
        assert!(beta.guard("main").is_none());

        let asks = beta.registry.shared_asks();
        let t1 = t0 + Duration::from_secs(5);
        let (jobs, immediate) = beta.turns.plan(&asks, t1, |worktree| {
            Err(format!("unknown worktree {worktree}"))
        });
        assert!(jobs.is_empty());
        assert_eq!(immediate.len(), 1);
        assert_eq!(
            immediate[0].standing,
            TurnStanding::Waits(TurnWait::Unreached(format!("unknown worktree {}", wt(2))))
        );
        assert_eq!(
            beta.turns.wait_for(&shared_repo(), "main"),
            TurnWait::Unreached(format!("unknown worktree {}", wt(2)))
        );
        let due = beta.turns.next_due(t1).unwrap();
        assert!(due >= fast_timing().poll_min());
        assert!(due <= fast_timing().poll_max());

        beta.step_turns(t0 + fast_timing().lease(), 1066);
        assert!(
            beta.guard("main").is_some(),
            "prior observed claim must be preserved across missing worktree errors"
        );
        assert_ne!(rig.claim_oid("main"), Some(alpha_oid));
    }
}

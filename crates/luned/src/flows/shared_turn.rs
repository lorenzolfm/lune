use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher as _, Hasher as _};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lune_domain::flows::{FLOWS_MAX, GitOid, SharedAsk, TurnHolder, TurnStanding, TurnWait};
use lune_domain::git::{OsDir, ShortBranch};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::{PullNumber, PullPage};
use lune_protocol::machine::MachineId;

use crate::flows::ops;
use crate::git::{self, ClaimRef, Lease, RemoteName};

pub const SHARED_TURN_LEASE: Duration = Duration::from_secs(180);

pub const SHARED_TURN_RENEW: Duration = Duration::from_secs(45);

pub const SHARED_TURN_POLL_MIN: Duration = Duration::from_secs(8);

pub const SHARED_TURN_POLL_MAX: Duration = Duration::from_secs(16);

const MACHINE_NAME_BYTES_MAX: usize = 64;

const UNKNOWN_MACHINE: &str = "another machine";

const CLAIM_HEADER: &str = "lune landing turn";

const _: () = assert!(SHARED_TURN_RENEW.as_secs() > 0);
const _: () = assert!(SHARED_TURN_RENEW.as_secs() * 3 <= SHARED_TURN_LEASE.as_secs());
const _: () = assert!(SHARED_TURN_POLL_MIN.as_secs() > 0);
const _: () = assert!(SHARED_TURN_POLL_MIN.as_secs() <= SHARED_TURN_POLL_MAX.as_secs());
const _: () = assert!(SHARED_TURN_POLL_MAX.as_secs() < SHARED_TURN_LEASE.as_secs());
const _: () = assert!(MACHINE_NAME_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub lease: Duration,
    pub renew: Duration,
    pub poll_min: Duration,
    pub poll_max: Duration,
}

impl Timing {
    pub const DEFAULT: Timing = Timing {
        lease: SHARED_TURN_LEASE,
        renew: SHARED_TURN_RENEW,
        poll_min: SHARED_TURN_POLL_MIN,
        poll_max: SHARED_TURN_POLL_MAX,
    };

    fn assert_valid(self) {
        assert!(!self.lease.is_zero(), "shared turn lease is positive");
        assert!(!self.renew.is_zero(), "shared turn renewal is positive");
        assert!(self.renew < self.lease, "renewal is shorter than lease");
        assert!(
            self.poll_min <= self.poll_max,
            "minimum poll wait does not exceed maximum"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnIdentity {
    pub machine: String,
    pub machine_id: MachineId,
}

impl TurnIdentity {
    #[must_use]
    pub fn local() -> TurnIdentity {
        let machine_id = crate::machine::kept()
            .ok()
            .or_else(|| crate::projects::random(MachineId::of).ok())
            .unwrap_or_else(|| {
                let seed = mix_u64(random_seed());
                MachineId::of(seed.max(1)).expect("non-zero u64 makes a MachineId")
            });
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
        TurnIdentity {
            machine,
            machine_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TurnKey {
    pub repository: String,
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
        let remote_name = ops::remote_for_pull(dir, pull)?;
        let remote = RemoteName::parse(&remote_name)?;
        let base_branch = ShortBranch::parse(base)?;
        let claim_ref = ClaimRef::landing_on(&base_branch);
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
        format!(
            "{CLAIM_HEADER}\n\nmachine: {}\nmachine_id: {}\npull: {}\nsince: {since_secs}\nrenewal: {renewal}\n",
            identity.machine,
            identity.machine_id,
            pull.get(),
        )
    }

    #[must_use]
    pub fn parse(message: &str) -> ClaimNote {
        let mut machine = String::new();
        let mut machine_id = None;
        let mut pull = None;
        let mut since_secs = None;
        let mut renewal = 0;
        for line in message.lines() {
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
    let cleaned: String = raw.trim().chars().filter(|ch| !ch.is_control()).collect();
    let mut end = cleaned.len().min(MACHINE_NAME_BYTES_MAX);
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].trim().to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldLease {
    worktree: WorktreeId,
    location: TurnLocation,
    oid: GitOid,
    since_secs: u64,
    renewal: u64,
}

#[derive(Clone, Debug, Default)]
struct LeaseSlot {
    held: Option<HeldLease>,
}

#[derive(Clone, Debug)]
pub struct TurnGuard {
    worktree: WorktreeId,
    slot: Arc<Mutex<LeaseSlot>>,
}

impl TurnGuard {
    pub fn confirm(&self) -> Result<(), TurnWait> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(held) = slot.held.clone() else {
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
                slot.held = None;
                let holder = read_holder(&held.location, &remote_oid);
                Err(TurnWait::TakenBy(holder))
            }
            Ok(None) => {
                slot.held = None;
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
    holder: TurnHolder,
}

struct TurnEntry {
    slot: Arc<Mutex<LeaseSlot>>,
    in_flight: bool,
    held: Option<HeldTrack>,
    observed: Option<ObservedClaim>,
    last_wait: Option<TurnWait>,
    next_at: Instant,
}

impl TurnEntry {
    fn new(now: Instant) -> TurnEntry {
        TurnEntry {
            slot: Arc::new(Mutex::new(LeaseSlot::default())),
            in_flight: false,
            held: None,
            observed: None,
            last_wait: None,
            next_at: now,
        }
    }
}

pub struct TurnJob(TurnJobKind);

enum TurnJobKind {
    Ask {
        key: TurnKey,
        ask: SharedAsk,
        slot: Arc<Mutex<LeaseSlot>>,
        identity: TurnIdentity,
        location: TurnLocation,
        observed: Option<ObservedClaim>,
        lease: Duration,
    },
    Renew {
        key: TurnKey,
        ask: SharedAsk,
        slot: Arc<Mutex<LeaseSlot>>,
        identity: TurnIdentity,
        location: TurnLocation,
        expected_oid: GitOid,
        since_secs: u64,
        next_renewal: u64,
    },
    Release {
        key: TurnKey,
        slot: Arc<Mutex<LeaseSlot>>,
        location: TurnLocation,
        expected_oid: GitOid,
    },
}

impl TurnJob {
    #[must_use]
    pub fn key(&self) -> &TurnKey {
        match &self.0 {
            TurnJobKind::Ask { key, .. }
            | TurnJobKind::Renew { key, .. }
            | TurnJobKind::Release { key, .. } => key,
        }
    }

    #[must_use]
    pub fn worktree(&self) -> Option<WorktreeId> {
        match &self.0 {
            TurnJobKind::Ask { ask, .. } | TurnJobKind::Renew { ask, .. } => Some(ask.worktree),
            TurnJobKind::Release { .. } => None,
        }
    }

    #[must_use]
    pub fn run(self, now: Instant, now_secs: u64) -> TurnResult {
        match self.0 {
            TurnJobKind::Ask {
                key,
                ask,
                slot,
                identity,
                location,
                observed,
                lease,
            } => run_ask(
                key,
                ask,
                &slot,
                &identity,
                location,
                observed.as_ref(),
                lease,
                now,
                now_secs,
            ),
            TurnJobKind::Renew {
                key,
                ask,
                slot,
                identity,
                location,
                expected_oid,
                since_secs,
                next_renewal,
            } => run_renew(
                key,
                ask,
                &slot,
                &identity,
                &location,
                &expected_oid,
                since_secs,
                next_renewal,
            ),
            TurnJobKind::Release {
                key,
                slot,
                location,
                expected_oid,
            } => run_release(key, &slot, &location, expected_oid),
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
        observed: Option<(GitOid, TurnHolder)>,
    },
    Occupied {
        key: TurnKey,
        ask: SharedAsk,
        oid: GitOid,
        holder: TurnHolder,
    },
    StillOccupied {
        key: TurnKey,
        ask: SharedAsk,
        oid: GitOid,
        holder: TurnHolder,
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
        let seed = mix_u64(random_seed() ^ identity.machine_id.get());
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
            .map(|entry| entry.next_at.saturating_duration_since(now))
            .min()
    }

    #[must_use]
    pub fn has_in_flight(&self) -> bool {
        self.entries.values().any(|entry| entry.in_flight)
    }

    pub fn cancel_in_flight(&mut self, key: &TurnKey) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.in_flight = false;
        }
    }

    #[must_use]
    pub fn guard_for(
        &self,
        worktree: WorktreeId,
        repository: &str,
        base: &str,
    ) -> Option<TurnGuard> {
        let key = TurnKey {
            repository: repository.to_owned(),
            base: base.to_owned(),
        };
        let entry = self.entries.get(&key)?;
        let held = entry.held.as_ref()?;
        (held.worktree == worktree).then(|| TurnGuard {
            worktree,
            slot: Arc::clone(&entry.slot),
        })
    }

    #[must_use]
    pub fn wait_for(&self, repository: &str, base: &str) -> TurnWait {
        let key = TurnKey {
            repository: repository.to_owned(),
            base: base.to_owned(),
        };
        let Some(entry) = self.entries.get(&key) else {
            return TurnWait::Asked;
        };
        if let Some(observed) = entry.observed.as_ref() {
            return TurnWait::TakenBy(observed.holder.clone());
        }
        entry.last_wait.clone().unwrap_or(TurnWait::Asked)
    }

    pub fn on_turn_lost(&mut self, worktree: WorktreeId, wait: &TurnWait, now: Instant) {
        let delay = self.jitter();
        for entry in self.entries.values_mut() {
            if entry
                .held
                .as_ref()
                .is_some_and(|held| held.worktree == worktree)
            {
                entry.last_wait = Some(wait.clone());
                if !matches!(wait, TurnWait::Unreached(_)) {
                    entry.held = None;
                    let mut slot = entry.slot.lock().unwrap_or_else(PoisonError::into_inner);
                    if slot
                        .held
                        .as_ref()
                        .is_some_and(|held| held.worktree == worktree)
                    {
                        slot.held = None;
                    }
                }
                entry.next_at = now + delay;
            }
        }
    }

    pub fn plan(
        &mut self,
        asks: &[SharedAsk],
        now: Instant,
        resolve: impl Fn(&SharedAsk) -> Result<TurnLocation, String>,
    ) -> (Vec<TurnJob>, Vec<TurnUpdate>) {
        assert!(asks.len() <= FLOWS_MAX);
        let mut ask_by_key: BTreeMap<TurnKey, &SharedAsk> = BTreeMap::new();
        for ask in asks {
            ask_by_key.insert(TurnKey::of(ask), ask);
        }
        let wanted_keys: BTreeSet<TurnKey> = ask_by_key.keys().cloned().collect();
        self.entries.retain(|key, entry| {
            entry.in_flight || entry.held.is_some() || wanted_keys.contains(key)
        });

        let mut jobs = Vec::new();
        let mut immediate = Vec::new();

        for (key, entry) in &mut self.entries {
            if entry.in_flight {
                continue;
            }
            let Some(held) = entry.held.as_ref() else {
                continue;
            };
            let still_wanted = ask_by_key
                .get(key)
                .is_some_and(|ask| ask.worktree == held.worktree);
            if !still_wanted {
                entry.in_flight = true;
                jobs.push(TurnJob(TurnJobKind::Release {
                    key: key.clone(),
                    slot: Arc::clone(&entry.slot),
                    location: held.location.clone(),
                    expected_oid: held.oid.clone(),
                }));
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
            if let Some(held) = entry.held.as_ref() {
                assert_eq!(held.worktree, ask.worktree);
                entry.in_flight = true;
                jobs.push(TurnJob(TurnJobKind::Renew {
                    key,
                    ask: ask.clone(),
                    slot: Arc::clone(&entry.slot),
                    identity: self.identity.clone(),
                    location: held.location.clone(),
                    expected_oid: held.oid.clone(),
                    since_secs: held.since_secs,
                    next_renewal: held.renewal.saturating_add(1),
                }));
                continue;
            }
            match resolve(ask) {
                Ok(location) => {
                    entry.in_flight = true;
                    jobs.push(TurnJob(TurnJobKind::Ask {
                        key,
                        ask: ask.clone(),
                        slot: Arc::clone(&entry.slot),
                        identity: self.identity.clone(),
                        location,
                        observed: entry.observed.clone(),
                        lease: self.timing.lease,
                    }));
                }
                Err(why) => {
                    let delay = self.jitter();
                    if let Some(entry) = self.entries.get_mut(&key) {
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
                entry.observed = None;
                entry.last_wait = None;
                entry.held = Some(HeldTrack {
                    worktree: ask.worktree,
                    location,
                    oid,
                    since_secs,
                    renewal,
                    last_renewed: now,
                });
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
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    if let Some(held) = entry.held.as_mut() {
                        held.oid = oid;
                        held.renewal = renewal;
                        held.last_renewed = now;
                    }
                    entry.next_at = now + renew;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Held,
                    }),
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
                    entry.held = None;
                    entry.observed = observed.map(|(oid, holder)| ObservedClaim {
                        oid,
                        first_seen: now,
                        holder,
                    });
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
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.held = None;
                    let first_seen = entry
                        .observed
                        .as_ref()
                        .filter(|existing| existing.oid == oid)
                        .map_or(now, |existing| existing.first_seen);
                    entry.observed = Some(ObservedClaim {
                        oid,
                        first_seen,
                        holder: holder.clone(),
                    });
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(TurnWait::TakenBy(holder)),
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
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.held = None;
                    if entry.observed.as_ref().is_none_or(|obs| obs.oid != oid) {
                        entry.observed = Some(ObservedClaim {
                            oid,
                            first_seen: now,
                            holder: holder.clone(),
                        });
                    }
                    entry.next_at = now + jitter;
                }
                TurnApplied {
                    update: Some(TurnUpdate {
                        ask,
                        standing: TurnStanding::Waits(TurnWait::TakenBy(holder)),
                    }),
                    acquired: false,
                    note: None,
                }
            }
            TurnResult::FreeAgain { key, ask } => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    entry.held = None;
                    entry.observed = None;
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
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.in_flight = false;
                    if !kept_hold {
                        entry.held = None;
                    }
                    entry.next_at = now + jitter;
                }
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
                    entry.held = None;
                    entry.observed = None;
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
        }
    }

    fn jitter(&mut self) -> Duration {
        let min_ms = u64::try_from(self.timing.poll_min.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.timing.poll_max.as_millis()).unwrap_or(u64::MAX);
        if max_ms <= min_ms {
            return self.timing.poll_min;
        }
        let span = max_ms - min_ms + 1;
        let pick = self.next_u64() % span;
        Duration::from_millis(min_ms + pick)
    }

    fn next_u64(&mut self) -> u64 {
        self.rng = self.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mix_u64(self.rng)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "ask worker receives key, ask, lease slot, identity, location, prior observation, lease duration, and timestamps"
)]
fn run_ask(
    key: TurnKey,
    ask: SharedAsk,
    slot: &Arc<Mutex<LeaseSlot>>,
    identity: &TurnIdentity,
    location: TurnLocation,
    observed: Option<&ObservedClaim>,
    lease: Duration,
    now: Instant,
    now_secs: u64,
) -> TurnResult {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let remote = match git::claim_at(&location.common, &location.remote, &location.claim_ref) {
        Ok(remote) => remote,
        Err(why) => {
            return TurnResult::Unreached {
                key,
                ask,
                why,
                kept_hold: false,
            };
        }
    };
    let Some(remote_oid) = remote else {
        return try_take_or_probe(
            key,
            ask,
            &mut guard,
            identity,
            location,
            Lease::Absent,
            now_secs,
            0,
        );
    };
    if let Some(obs) = observed
        && obs.oid == remote_oid
    {
        if now.saturating_duration_since(obs.first_seen) < lease {
            return TurnResult::StillOccupied {
                key,
                ask,
                oid: remote_oid,
                holder: obs.holder.clone(),
            };
        }
        return try_take_or_probe(
            key,
            ask,
            &mut guard,
            identity,
            location,
            Lease::At(&remote_oid),
            now_secs,
            0,
        );
    }
    let note = match git::read_claim(
        &location.common,
        &location.remote,
        &location.claim_ref,
        &remote_oid,
    ) {
        Ok(message) => Some(ClaimNote::parse(&message)),
        Err(_) => None,
    };
    if let Some(note) = note.as_ref()
        && note.machine_id == Some(identity.machine_id)
    {
        let since_secs = if note.pull == Some(ask.pull.number()) {
            note.since_secs.unwrap_or(now_secs)
        } else {
            now_secs
        };
        let next_renewal = note.renewal.saturating_add(1);
        return try_take_or_probe(
            key,
            ask,
            &mut guard,
            identity,
            location,
            Lease::At(&remote_oid),
            since_secs,
            next_renewal,
        );
    }
    let holder = note.map_or_else(
        || TurnHolder {
            machine: UNKNOWN_MACHINE.to_owned(),
            pull: None,
        },
        ClaimNote::into_holder,
    );
    TurnResult::Occupied {
        key,
        ask,
        oid: remote_oid,
        holder,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "atomic claim swap needs key, ask, lease slot, identity, location, expected lease, start timestamp, and renewal count"
)]
fn try_take_or_probe(
    key: TurnKey,
    ask: SharedAsk,
    slot: &mut LeaseSlot,
    identity: &TurnIdentity,
    location: TurnLocation,
    expected: Lease<'_>,
    since_secs: u64,
    renewal: u64,
) -> TurnResult {
    let message = ClaimNote::format(identity, ask.pull.number(), since_secs, renewal);
    let new_oid = match git::make_claim(&location.common, &message) {
        Ok(oid) => oid,
        Err(why) => {
            return TurnResult::Unreached {
                key,
                ask,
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
            slot.held = Some(HeldLease {
                worktree: ask.worktree,
                location: location.clone(),
                oid: new_oid.clone(),
                since_secs,
                renewal,
            });
            TurnResult::Acquired {
                key,
                ask,
                location,
                oid: new_oid,
                since_secs,
                renewal,
            }
        }
        Err(push_err) => {
            match git::claim_at(&location.common, &location.remote, &location.claim_ref) {
                Ok(Some(winner_oid)) => {
                    let holder = read_holder(&location, &winner_oid);
                    TurnResult::Occupied {
                        key,
                        ask,
                        oid: winner_oid,
                        holder,
                    }
                }
                Ok(None) => TurnResult::FreeAgain { key, ask },
                Err(_) => TurnResult::Unreached {
                    key,
                    ask,
                    why: push_err,
                    kept_hold: false,
                },
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renewal worker receives key, ask, lease slot, identity, location, expected oid, start timestamp, and next renewal"
)]
fn run_renew(
    key: TurnKey,
    ask: SharedAsk,
    slot: &Arc<Mutex<LeaseSlot>>,
    identity: &TurnIdentity,
    location: &TurnLocation,
    expected_oid: &GitOid,
    since_secs: u64,
    next_renewal: u64,
) -> TurnResult {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let still_matches = guard
        .held
        .as_ref()
        .is_some_and(|held| held.worktree == ask.worktree && held.oid == *expected_oid);
    if !still_matches {
        return TurnResult::Lost {
            key,
            ask,
            wait: TurnWait::Asked,
            observed: None,
        };
    }
    let message = ClaimNote::format(identity, ask.pull.number(), since_secs, next_renewal);
    let new_oid = match git::make_claim(&location.common, &message) {
        Ok(oid) => oid,
        Err(why) => {
            return TurnResult::Unreached {
                key,
                ask,
                why,
                kept_hold: true,
            };
        }
    };
    match git::swap_claim(
        &location.common,
        &location.remote,
        &location.claim_ref,
        Lease::At(expected_oid),
        Some(&new_oid),
    ) {
        Ok(()) => {
            if let Some(held) = guard.held.as_mut() {
                held.oid = new_oid.clone();
                held.renewal = next_renewal;
            }
            TurnResult::Renewed {
                key,
                ask,
                oid: new_oid,
                renewal: next_renewal,
            }
        }
        Err(push_err) => {
            match git::claim_at(&location.common, &location.remote, &location.claim_ref) {
                Ok(Some(remote_oid)) if remote_oid != *expected_oid => {
                    guard.held = None;
                    let holder = read_holder(location, &remote_oid);
                    TurnResult::Lost {
                        key,
                        ask,
                        wait: TurnWait::TakenBy(holder.clone()),
                        observed: Some((remote_oid, holder)),
                    }
                }
                Ok(None) => {
                    guard.held = None;
                    TurnResult::Lost {
                        key,
                        ask,
                        wait: TurnWait::Asked,
                        observed: None,
                    }
                }
                Ok(Some(_)) => TurnResult::Unreached {
                    key,
                    ask,
                    why: push_err,
                    kept_hold: true,
                },
                Err(ls_err) => TurnResult::Unreached {
                    key,
                    ask,
                    why: ls_err,
                    kept_hold: true,
                },
            }
        }
    }
}

fn run_release(
    key: TurnKey,
    slot: &Arc<Mutex<LeaseSlot>>,
    location: &TurnLocation,
    expected_oid: GitOid,
) -> TurnResult {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let current_oid = guard
        .held
        .as_ref()
        .map_or(expected_oid, |held| held.oid.clone());
    let outcome = git::swap_claim(
        &location.common,
        &location.remote,
        &location.claim_ref,
        Lease::At(&current_oid),
        None,
    );
    guard.held = None;
    TurnResult::Released {
        key,
        error: outcome.err(),
    }
}

fn read_holder(location: &TurnLocation, oid: &GitOid) -> TurnHolder {
    match git::read_claim(&location.common, &location.remote, &location.claim_ref, oid) {
        Ok(message) => ClaimNote::parse(&message).into_holder(),
        Err(_) => TurnHolder {
            machine: UNKNOWN_MACHINE.to_owned(),
            pull: None,
        },
    }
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
        Timing {
            lease: Duration::from_secs(60),
            renew: Duration::from_secs(15),
            poll_min: Duration::from_secs(2),
            poll_max: Duration::from_secs(4),
        }
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = crate::git::scratch(dir, args).unwrap();
        String::from_utf8_lossy(&out).trim().to_owned()
    }

    struct BareRig {
        _temp: tempfile::TempDir,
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
            let beta = temp.path().join("beta");
            run_git(
                temp.path(),
                &["clone", bare_path.to_str().unwrap(), beta.to_str().unwrap()],
            );

            BareRig {
                bare: OsDir::parse(bare_path.to_str().unwrap()).unwrap(),
                alpha_dir: Dir::parse(alpha.to_str().unwrap()).unwrap(),
                beta_dir: Dir::parse(beta.to_str().unwrap()).unwrap(),
                base_oid: GitOid::parse(&head).unwrap(),
                _temp: temp,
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
            shared_repos: BTreeSet<String>,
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
            let shares_widget = self.registry.repositories_sharing_turns().contains(REPO);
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
            let (jobs, immediate) = self.turns.plan(&asks, now, |ask| {
                TurnLocation::resolve(&dir, &ask.pull, &ask.base)
            });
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
            self.turns.guard_for(self.worktree, REPO, base)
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
            let shared = BTreeSet::from([REPO.to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
        let other_only = BTreeSet::from(["github.com/acme/other".to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
        let shared = BTreeSet::from([REPO.to_owned()]);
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
}

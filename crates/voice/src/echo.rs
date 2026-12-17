#[cfg(any(target_os = "macos", test))]
use std::mem;
#[cfg(any(target_os = "macos", test))]
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(any(target_os = "macos", test))]
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

#[cfg(any(target_os = "macos", test))]
use arc_swap::{ArcSwapOption, Guard};

#[cfg(target_os = "macos")]
use crate::mic::CaptureRing;
#[cfg(target_os = "macos")]
use crate::speaker::{Feed, Quiet};
#[cfg(target_os = "macos")]
use crate::vpio::{self, CaptureSlot, PlaybackSlot};

#[cfg(any(target_os = "macos", test))]
pub(crate) struct SlotCell<T> {
    active: ArcSwapOption<T>,
    retired: Mutex<Vec<Arc<T>>>,
}

#[cfg(any(target_os = "macos", test))]
impl<T> Default for SlotCell<T> {
    fn default() -> Self {
        Self {
            active: ArcSwapOption::empty(),
            retired: Mutex::new(Vec::new()),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
impl<T> SlotCell<T> {
    pub(crate) fn load(&self) -> Guard<Option<Arc<T>>> {
        self.active.load()
    }

    pub(crate) fn store(&self, slot: Option<T>) {
        let prev = self.active.swap(slot.map(Arc::new));
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.retain(|old| Arc::strong_count(old) > 1);
        if let Some(old) = prev
            && Arc::strong_count(&old) > 1
        {
            retired.push(old);
        }
    }

    #[cfg(test)]
    fn reclaim(&self) -> usize {
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.retain(|old| Arc::strong_count(old) > 1);
        retired.len()
    }
}

pub const AVAILABLE: bool = cfg!(target_os = "macos");

const SLOTS: usize = 32;

const TICK_MS: u128 = 10;

const WINDOW_TICKS: u32 = 25;

const _: () = assert!(SLOTS > WINDOW_TICKS as usize);

#[derive(Debug)]
pub(crate) struct PlaybackMeter {
    epoch: Instant,
    slots: [AtomicU64; SLOTS],
}

impl PlaybackMeter {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            slots: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    pub(crate) fn record_rms(&self, rms: f32) {
        let rms = if rms.is_finite() && rms > 0.0 {
            rms
        } else {
            0.0
        };
        let tick = self.tick();
        let index = (tick as usize) % SLOTS;
        assert!(index < SLOTS);
        let slot = &self.slots[index];
        let prev = slot.load(Ordering::Relaxed);
        let (prev_tick, prev_rms) = unpack(prev);
        let chosen = if prev_tick == tick {
            prev_rms.max(rms)
        } else {
            rms
        };
        assert!(chosen.is_finite() && chosen >= 0.0);
        slot.store(pack(tick, chosen), Ordering::Relaxed);
    }

    pub(crate) fn recent_rms(&self) -> f32 {
        let now = self.tick();
        let mut peak = 0.0f32;
        for slot in &self.slots {
            let (tick, rms) = unpack(slot.load(Ordering::Relaxed));
            if rms.is_finite() && rms > 0.0 && now.wrapping_sub(tick) <= WINDOW_TICKS {
                peak = peak.max(rms);
            }
        }
        assert!(peak.is_finite() && peak >= 0.0);
        peak
    }

    fn tick(&self) -> u32 {
        (self.epoch.elapsed().as_millis() / TICK_MS) as u32
    }
}

fn pack(tick: u32, rms: f32) -> u64 {
    (u64::from(tick) << 32) | u64::from(rms.to_bits())
}

fn unpack(packed: u64) -> (u32, f32) {
    let tick = (packed >> 32) as u32;
    let rms = f32::from_bits(packed as u32);
    (tick, rms)
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LeaseId(NonZeroU64);

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VpioLeases {
    OutputOnly(LeaseId),
    InputOnly(LeaseId),
    Both { output: LeaseId, input: LeaseId },
}

#[cfg(any(target_os = "macos", test))]
enum VpioState<U> {
    Stopped,
    Running { unit: U, leases: VpioLeases },
}

#[cfg(any(target_os = "macos", test))]
struct VpioPool<U> {
    state: VpioState<U>,
    next_lease: u64,
}

#[cfg(any(target_os = "macos", test))]
impl<U> Default for VpioPool<U> {
    fn default() -> Self {
        Self {
            state: VpioState::Stopped,
            next_lease: 0,
        }
    }
}

#[cfg(any(target_os = "macos", test))]
impl<U> std::fmt::Debug for VpioPool<U> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (running, output, input) = match &self.state {
            VpioState::Stopped => (false, false, false),
            VpioState::Running { leases, .. } => match leases {
                VpioLeases::OutputOnly(_) => (true, true, false),
                VpioLeases::InputOnly(_) => (true, false, true),
                VpioLeases::Both { .. } => (true, true, true),
            },
        };
        f.debug_struct("VpioPool")
            .field("running", &running)
            .field("output", &output)
            .field("input", &input)
            .field("next_lease", &self.next_lease)
            .finish()
    }
}

#[cfg(any(target_os = "macos", test))]
impl<U> VpioPool<U> {
    fn alloc_id(&mut self) -> LeaseId {
        self.next_lease = self
            .next_lease
            .checked_add(1)
            .expect("lease id does not overflow u64");
        LeaseId(NonZeroU64::new(self.next_lease).expect("incremented lease id is non-zero"))
    }

    fn attach_output<R>(
        &mut self,
        start: impl FnOnce() -> Result<U, String>,
        attach: impl FnOnce(&U) -> Result<R, String>,
    ) -> Result<(LeaseId, R), String> {
        let id = self.alloc_id();
        match &mut self.state {
            VpioState::Stopped => {
                let unit = start()?;
                let result = attach(&unit)?;
                self.state = VpioState::Running {
                    unit,
                    leases: VpioLeases::OutputOnly(id),
                };
                Ok((id, result))
            }
            VpioState::Running { unit, leases } => match *leases {
                VpioLeases::InputOnly(input) => {
                    let result = attach(unit)?;
                    *leases = VpioLeases::Both { output: id, input };
                    Ok((id, result))
                }
                VpioLeases::OutputOnly(_) | VpioLeases::Both { .. } => {
                    Err("voice processing output is already in use".to_owned())
                }
            },
        }
    }

    fn attach_input(
        &mut self,
        start: impl FnOnce() -> Result<U, String>,
        attach: impl FnOnce(&U),
    ) -> Result<LeaseId, String> {
        let id = self.alloc_id();
        match &mut self.state {
            VpioState::Stopped => {
                let unit = start()?;
                attach(&unit);
                self.state = VpioState::Running {
                    unit,
                    leases: VpioLeases::InputOnly(id),
                };
                Ok(id)
            }
            VpioState::Running { unit, leases } => match *leases {
                VpioLeases::OutputOnly(output) => {
                    attach(unit);
                    *leases = VpioLeases::Both { output, input: id };
                    Ok(id)
                }
                VpioLeases::InputOnly(_) | VpioLeases::Both { .. } => {
                    Err("voice processing input is already in use".to_owned())
                }
            },
        }
    }

    fn release_output(&mut self, id: LeaseId, detach: impl FnOnce(&U)) -> Option<U> {
        match mem::replace(&mut self.state, VpioState::Stopped) {
            VpioState::Running {
                unit,
                leases: VpioLeases::OutputOnly(held),
            } => {
                assert_eq!(held, id, "released output lease matches the active lease");
                detach(&unit);
                Some(unit)
            }
            VpioState::Running {
                unit,
                leases: VpioLeases::Both { output, input },
            } => {
                assert_eq!(output, id, "released output lease matches the active lease");
                detach(&unit);
                self.state = VpioState::Running {
                    unit,
                    leases: VpioLeases::InputOnly(input),
                };
                None
            }
            other => {
                self.state = other;
                unreachable!(
                    "an output lease exists only while voice processing holds an output lease"
                );
            }
        }
    }

    fn release_input(&mut self, id: LeaseId, detach: impl FnOnce(&U)) -> Option<U> {
        match mem::replace(&mut self.state, VpioState::Stopped) {
            VpioState::Running {
                unit,
                leases: VpioLeases::InputOnly(held),
            } => {
                assert_eq!(held, id, "released input lease matches the active lease");
                detach(&unit);
                Some(unit)
            }
            VpioState::Running {
                unit,
                leases: VpioLeases::Both { output, input },
            } => {
                assert_eq!(input, id, "released input lease matches the active lease");
                detach(&unit);
                self.state = VpioState::Running {
                    unit,
                    leases: VpioLeases::OutputOnly(output),
                };
                None
            }
            other => {
                self.state = other;
                unreachable!(
                    "an input lease exists only while voice processing holds an input lease"
                );
            }
        }
    }
}

#[derive(Debug)]
struct Inner {
    cancel: AtomicBool,
    cpal_playing: AtomicUsize,
    meter: Arc<PlaybackMeter>,
    #[cfg(target_os = "macos")]
    vpio: Mutex<VpioPool<vpio::Unit>>,
}

#[derive(Clone, Debug)]
pub struct Echo {
    inner: Arc<Inner>,
}

impl Default for Echo {
    fn default() -> Self {
        Self::new()
    }
}

impl Echo {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                cancel: AtomicBool::new(false),
                cpal_playing: AtomicUsize::new(0),
                meter: Arc::new(PlaybackMeter::new()),
                #[cfg(target_os = "macos")]
                vpio: Mutex::new(VpioPool::default()),
            }),
        }
    }

    pub fn set_cancel(&self, cancel: bool) {
        self.inner.cancel.store(cancel, Ordering::Relaxed);
    }

    #[must_use]
    pub fn wants_cancel(&self) -> bool {
        self.inner.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn meter(&self) -> Arc<PlaybackMeter> {
        Arc::clone(&self.inner.meter)
    }

    pub(crate) fn recent_playback_rms(&self) -> f32 {
        self.inner.meter.recent_rms()
    }

    pub(crate) fn cpal_guard(&self) -> CpalGuard {
        self.inner.cpal_playing.fetch_add(1, Ordering::Relaxed);
        CpalGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn cpal_playing(&self) -> bool {
        self.inner.cpal_playing.load(Ordering::Relaxed) > 0
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn attach_vpio_output(
        &self,
        feed: Arc<Feed>,
        quiet: Quiet,
        expected_rate: Option<u64>,
    ) -> Result<(OutputLease, u32), String> {
        let mut pool = self
            .inner
            .vpio
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (id, rate) = pool.attach_output(
            || vpio::Unit::start(Arc::clone(&self.inner.meter)),
            |unit| {
                let rate = unit.out_rate();
                if expected_rate.is_some_and(|expected| expected != u64::from(rate)) {
                    return Err("the speaker sample rate changed while paused".to_owned());
                }
                unit.set_output(Some(PlaybackSlot { feed, quiet }));
                Ok(rate)
            },
        )?;
        drop(pool);
        Ok((
            OutputLease {
                inner: Arc::clone(&self.inner),
                id,
            },
            rate,
        ))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn attach_vpio_input(&self) -> Result<(InputLease, Arc<CaptureRing>, u32), String> {
        let mut pool = self
            .inner
            .vpio
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut attached = None;
        let id = pool.attach_input(
            || vpio::Unit::start(Arc::clone(&self.inner.meter)),
            |unit| {
                let in_rate = unit.in_rate();
                let ring = Arc::new(CaptureRing::for_format(1, in_rate));
                unit.set_input(Some(CaptureSlot {
                    ring: Arc::clone(&ring),
                }));
                attached = Some((ring, in_rate));
            },
        )?;
        drop(pool);
        let (ring, in_rate) =
            attached.ok_or_else(|| "voice processing input did not attach".to_owned())?;
        Ok((
            InputLease {
                inner: Arc::clone(&self.inner),
                id,
            },
            ring,
            in_rate,
        ))
    }
}

pub(crate) struct CpalGuard {
    inner: Arc<Inner>,
}

impl Drop for CpalGuard {
    fn drop(&mut self) {
        let previous = self.inner.cpal_playing.fetch_sub(1, Ordering::Relaxed);
        assert!(previous > 0, "a cpal guard drops only while counted");
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct OutputLease {
    inner: Arc<Inner>,
    id: LeaseId,
}

#[cfg(target_os = "macos")]
impl Drop for OutputLease {
    fn drop(&mut self) {
        let stopped = {
            let mut pool = self
                .inner
                .vpio
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pool.release_output(self.id, |unit| unit.set_output(None))
        };
        drop(stopped);
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct InputLease {
    inner: Arc<Inner>,
    id: LeaseId,
}

#[cfg(target_os = "macos")]
impl Drop for InputLease {
    fn drop(&mut self) {
        let stopped = {
            let mut pool = self
                .inner
                .vpio
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pool.release_input(self.id, |unit| unit.set_input(None))
        };
        drop(stopped);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn playback_meter_tracks_peak_rms_in_recent_window() {
        let meter = PlaybackMeter::new();
        assert!(meter.recent_rms().abs() < f32::EPSILON);
        meter.record_rms(0.15);
        assert!((meter.recent_rms() - 0.15).abs() < 1e-6);
        meter.record_rms(0.05);
        assert!((meter.recent_rms() - 0.15).abs() < 1e-6);
        meter.record_rms(0.32);
        assert!((meter.recent_rms() - 0.32).abs() < 1e-6);
        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5] {
            meter.record_rms(non_finite);
        }
        assert!((meter.recent_rms() - 0.32).abs() < 1e-6);
    }

    #[test]
    fn echo_toggles_cancel_flag_across_clones() {
        let first = Echo::new();
        let second = first.clone();
        assert!(!first.wants_cancel());
        first.set_cancel(true);
        assert!(second.wants_cancel());
        second.set_cancel(false);
        assert!(!first.wants_cancel());
    }

    #[derive(Default)]
    struct FakeUnit {
        output: Cell<bool>,
        input: Cell<bool>,
    }

    #[test]
    fn vpio_pool_shares_one_unit_rejects_duplicate_leases_and_stops_when_last_drops() {
        let mut pool = VpioPool::<FakeUnit>::default();
        let mut starts = 0usize;

        let (out_id, ()) = pool
            .attach_output(
                || {
                    starts += 1;
                    Ok(FakeUnit::default())
                },
                |unit| {
                    unit.output.set(true);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(starts, 1);

        assert!(
            pool.attach_output(|| Ok(FakeUnit::default()), |_| Ok(()))
                .is_err(),
            "a second output lease cannot clobber the active output"
        );

        let in_id = pool
            .attach_input(
                || {
                    starts += 1;
                    Ok(FakeUnit::default())
                },
                |unit| unit.input.set(true),
            )
            .unwrap();
        assert_eq!(starts, 1, "input shares the running unit");

        assert!(
            pool.attach_input(|| Ok(FakeUnit::default()), |_| ())
                .is_err(),
            "a second input lease cannot clobber the active input"
        );

        assert!(
            pool.release_output(out_id, |unit| unit.output.set(false))
                .is_none(),
            "unit stays alive while input lease is held"
        );
        assert!(
            pool.attach_output(
                || unreachable!(),
                |_| Err::<(), _>("rate changed".to_owned())
            )
            .is_err(),
            "a failed resume leaves the input lease alone"
        );
        let stopped = pool
            .release_input(in_id, |unit| unit.input.set(false))
            .expect("unit stops when final lease drops");
        assert!(!stopped.output.get());
        assert!(!stopped.input.get());
        assert!(matches!(pool.state, VpioState::Stopped));
    }

    #[test]
    fn vpio_pool_stays_stopped_if_unit_start_fails() {
        let mut pool = VpioPool::<FakeUnit>::default();
        assert!(
            pool.attach_input(|| Err("no audio unit".to_owned()), |_| ())
                .is_err()
        );
        assert!(matches!(pool.state, VpioState::Stopped));
    }

    struct DropCounter(Arc<AtomicUsize>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn slot_cell_loads_lock_free_and_reclaims_retired_slots_off_thread() {
        let drops = Arc::new(AtomicUsize::new(0));
        let cell = SlotCell::default();
        cell.store(Some(DropCounter(Arc::clone(&drops))));

        let retired_guard = cell.retired.lock().unwrap();
        let (rt_guard, allocations) = crate::count_allocations(|| cell.load());
        drop(retired_guard);
        assert_eq!(allocations, 0);
        assert!(rt_guard.is_some());

        cell.store(None);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        drop(rt_guard);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        assert_eq!(cell.reclaim(), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
}

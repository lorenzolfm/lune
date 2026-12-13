use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(target_os = "macos")]
use std::sync::mpsc::Sender;
#[cfg(target_os = "macos")]
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

#[cfg(target_os = "macos")]
use crate::mic::Samples;
#[cfg(target_os = "macos")]
use crate::speaker::{Feed, Quiet};
#[cfg(target_os = "macos")]
use crate::vpio::{self, PlaybackSlot};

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
        let slot = &self.slots[(tick as usize) % SLOTS];
        let prev = slot.load(Ordering::Relaxed);
        let (prev_tick, prev_rms) = unpack(prev);
        let chosen = if prev_tick == tick {
            prev_rms.max(rms)
        } else {
            rms
        };
        slot.store(pack(tick, chosen), Ordering::Relaxed);
    }

    pub(crate) fn recent_rms(&self) -> f32 {
        let now = self.tick();
        let mut peak = 0.0f32;
        for slot in &self.slots {
            let (tick, rms) = unpack(slot.load(Ordering::Relaxed));
            if rms > 0.0 && now.wrapping_sub(tick) <= WINDOW_TICKS {
                peak = peak.max(rms);
            }
        }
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

#[cfg(target_os = "macos")]
#[derive(Default)]
struct VpioState {
    unit: Option<vpio::Unit>,
    output_leases: usize,
    input_leases: usize,
}

#[cfg(target_os = "macos")]
impl std::fmt::Debug for VpioState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VpioState")
            .field("running", &self.unit.is_some())
            .field("output_leases", &self.output_leases)
            .field("input_leases", &self.input_leases)
            .finish()
    }
}

#[derive(Debug)]
struct Inner {
    cancel: AtomicBool,
    cpal_playing: AtomicUsize,
    meter: Arc<PlaybackMeter>,
    #[cfg(target_os = "macos")]
    vpio: Mutex<VpioState>,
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
                vpio: Mutex::new(VpioState::default()),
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
    ) -> Result<(OutputLease, u32), String> {
        let mut state = self
            .inner
            .vpio
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.unit.is_none() {
            state.unit = Some(vpio::Unit::start(Arc::clone(&self.inner.meter))?);
        }
        let unit = state.unit.as_ref().expect("unit started above");
        unit.set_output(Some(PlaybackSlot { feed, quiet }));
        let rate = unit.out_rate();
        state.output_leases += 1;
        drop(state);
        Ok((
            OutputLease {
                inner: Arc::clone(&self.inner),
            },
            rate,
        ))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn attach_vpio_input(&self, heard: Sender<Samples>) -> Result<InputLease, String> {
        let mut state = self
            .inner
            .vpio
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.unit.is_none() {
            state.unit = Some(vpio::Unit::start(Arc::clone(&self.inner.meter))?);
        }
        let unit = state.unit.as_ref().expect("unit started above");
        unit.set_input(Some(heard));
        state.input_leases += 1;
        drop(state);
        Ok(InputLease {
            inner: Arc::clone(&self.inner),
        })
    }
}

pub(crate) struct CpalGuard {
    inner: Arc<Inner>,
}

impl Drop for CpalGuard {
    fn drop(&mut self) {
        self.inner.cpal_playing.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct OutputLease {
    inner: Arc<Inner>,
}

#[cfg(target_os = "macos")]
impl Drop for OutputLease {
    fn drop(&mut self) {
        let stopped = {
            let mut state = self
                .inner
                .vpio
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(unit) = state.unit.as_ref() {
                unit.set_output(None);
            }
            state.output_leases = state.output_leases.saturating_sub(1);
            if state.output_leases == 0 && state.input_leases == 0 {
                state.unit.take()
            } else {
                None
            }
        };
        drop(stopped);
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct InputLease {
    inner: Arc<Inner>,
}

#[cfg(target_os = "macos")]
impl Drop for InputLease {
    fn drop(&mut self) {
        let stopped = {
            let mut state = self
                .inner
                .vpio
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(unit) = state.unit.as_ref() {
                unit.set_input(None);
            }
            state.input_leases = state.input_leases.saturating_sub(1);
            if state.output_leases == 0 && state.input_leases == 0 {
                state.unit.take()
            } else {
                None
            }
        };
        drop(stopped);
    }
}

#[cfg(test)]
mod tests {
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
        meter.record_rms(f32::NAN);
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
}

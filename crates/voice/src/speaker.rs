use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{
    Device, ErrorKind, FromSample, Sample as _, SampleFormat, SizedSample, Stream,
    SupportedStreamConfig,
};
use crossbeam_queue::ArrayQueue;

use crate::echo::{CpalGuard, Echo, PlaybackMeter};

const LOOK: Duration = Duration::from_millis(10);

const STALLED: Duration = Duration::from_secs(5);

const DEFAULT_PLAYBACK_CAPACITY: usize = 131_072;

const DEFAULT_SCRATCH_CAPACITY: usize = 4_096;

#[derive(Clone, Debug, Default)]
pub struct Quiet {
    pub cut: Arc<AtomicBool>,
    pub held: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Playback {
    Playing,
    Held,
    Cut,
}

impl Quiet {
    fn playback(&self) -> Playback {
        let held = self.held.load(Ordering::Acquire);
        if self.cut.load(Ordering::Relaxed) {
            Playback::Cut
        } else if held {
            Playback::Held
        } else {
            Playback::Playing
        }
    }

    pub(crate) fn ready(&self) -> bool {
        loop {
            match self.playback() {
                Playback::Cut => return false,
                Playback::Held => thread::sleep(LOOK),
                Playback::Playing => return true,
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Feed {
    samples: ArrayQueue<f32>,
    taken: AtomicU64,
    callback_samples_max: AtomicU64,
    has_failed: AtomicBool,
    pub(crate) failed: Mutex<Option<String>>,
    waiter_sleeping: AtomicBool,
    wake_lock: Mutex<()>,
    wake_cond: Condvar,
}

impl Default for Feed {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_PLAYBACK_CAPACITY)
    }
}

impl Feed {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            samples: ArrayQueue::new(capacity.max(1)),
            taken: AtomicU64::new(0),
            callback_samples_max: AtomicU64::new(0),
            has_failed: AtomicBool::new(false),
            failed: Mutex::new(None),
            waiter_sleeping: AtomicBool::new(false),
            wake_lock: Mutex::new(()),
            wake_cond: Condvar::new(),
        }
    }

    pub(crate) fn push_sample(&self, sample: f32) -> Result<(), f32> {
        self.samples.push(sample)
    }

    pub(crate) fn len(&self) -> usize {
        self.samples.len()
    }

    pub(crate) fn record_failure(&self, why: String) {
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        self.has_failed.store(true, Ordering::Release);
        self.wake_cond.notify_one();
    }

    pub(crate) fn take_failure(&self) -> Option<String> {
        if !self.has_failed.load(Ordering::Acquire) {
            return None;
        }
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn wait_for_change(&self, quiet: &Quiet, held: bool, ahead_samples: u64) {
        let guard = self
            .wake_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.waiter_sleeping.store(true, Ordering::SeqCst);
        let still_waiting = !self.has_failed.load(Ordering::Acquire)
            && quiet.playback() != Playback::Cut
            && (held || self.samples.len() as u64 > ahead_samples);
        if still_waiting {
            let _ = self.wake_cond.wait_timeout(guard, LOOK);
        }
        self.waiter_sleeping.store(false, Ordering::Release);
    }

    fn wait_for_space(&self, quiet: &Quiet) {
        let guard = self
            .wake_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.waiter_sleeping.store(true, Ordering::SeqCst);
        let still_full = !self.has_failed.load(Ordering::Acquire)
            && quiet.playback() != Playback::Cut
            && self.samples.is_full();
        if still_full {
            let _ = self.wake_cond.wait_timeout(guard, LOOK);
        }
        self.waiter_sleeping.store(false, Ordering::Release);
    }

    fn ahead_samples(&self, rate: u64, ahead: Duration) -> u64 {
        if ahead.is_zero() {
            return 0;
        }
        let target = rate * ahead.as_millis() as u64 / 1000;
        target.max(self.callback_samples_max.load(Ordering::Relaxed))
    }

    pub(crate) fn render<T: SizedSample + FromSample<f32>>(
        &self,
        quiet: &Quiet,
        samples: &mut [T],
    ) -> f32 {
        self.callback_samples_max
            .fetch_max(samples.len() as u64, Ordering::Relaxed);
        if quiet.playback() != Playback::Playing {
            samples.fill(0.0_f32.to_sample::<T>());
            return 0.0;
        }
        let mut taken = 0usize;
        let mut sum_sq = 0.0f32;
        for sample in samples.iter_mut() {
            let Some(value) = self.samples.pop() else {
                break;
            };
            sum_sq += value * value;
            *sample = value.to_sample::<T>();
            taken += 1;
        }
        samples[taken..].fill(0.0_f32.to_sample::<T>());
        if taken > 0 {
            self.taken.fetch_add(taken as u64, Ordering::Relaxed);
            if self.waiter_sleeping.load(Ordering::SeqCst) {
                self.wake_cond.notify_one();
            }
        }
        if samples.is_empty() {
            0.0
        } else {
            (sum_sq / samples.len() as f32).sqrt()
        }
    }
}

enum SpeakerStream {
    Cpal {
        _stream: Stream,
        _guard: CpalGuard,
    },
    #[cfg(target_os = "macos")]
    Vpio {
        echo: Echo,
        lease: Option<crate::echo::OutputLease>,
    },
}

pub struct Speaker {
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "keeps the output stream open")
    )]
    stream: SpeakerStream,
    feed: Arc<Feed>,
    quiet: Quiet,
    up: Up,
    scratch: Vec<f32>,
    rate: u64,
}

pub fn speakers_there() -> Result<(), String> {
    by_default(&default_output()?).map(drop)
}

impl Speaker {
    pub fn open(rate: u32, quiet: Quiet, echo: &Echo) -> Result<Speaker, String> {
        let feed = Arc::new(Feed::default());
        #[cfg(target_os = "macos")]
        if echo.wants_cancel()
            && let Ok((lease, out_rate)) =
                echo.attach_vpio_output(Arc::clone(&feed), quiet.clone(), None)
        {
            let up = Up::new(rate, out_rate, 1);
            return Ok(Speaker {
                stream: SpeakerStream::Vpio {
                    echo: echo.clone(),
                    lease: Some(lease),
                },
                feed,
                quiet,
                up,
                scratch: Vec::with_capacity(DEFAULT_SCRATCH_CAPACITY),
                rate: u64::from(out_rate),
            });
        }
        let guard = echo.cpal_guard();
        let device = default_output()?;
        let config = chosen(&device, rate)?;
        let meter = echo.meter();
        let stream = match config.sample_format() {
            SampleFormat::F32 => stream::<f32>(&device, &config, &feed, &quiet, &meter),
            SampleFormat::I16 => stream::<i16>(&device, &config, &feed, &quiet, &meter),
            SampleFormat::I32 => stream::<i32>(&device, &config, &feed, &quiet, &meter),
            SampleFormat::U16 => stream::<u16>(&device, &config, &feed, &quiet, &meter),
            SampleFormat::U8 => stream::<u8>(&device, &config, &feed, &quiet, &meter),
            other => {
                return Err(format!(
                    "the speakers take {other} samples, lune makes none"
                ));
            }
        }?;
        stream
            .play()
            .map_err(|error| format!("the speakers do not start: {error}"))?;
        let up = Up::new(rate, config.sample_rate(), config.channels());
        let channels = u64::from(config.channels().max(1));
        let rate = u64::from(config.sample_rate()) * channels;
        Ok(Speaker {
            stream: SpeakerStream::Cpal {
                _stream: stream,
                _guard: guard,
            },
            feed,
            quiet,
            up,
            scratch: Vec::with_capacity(DEFAULT_SCRATCH_CAPACITY),
            rate,
        })
    }

    pub fn play(&mut self, samples: &[f32]) {
        self.scratch.clear();
        self.up.push(samples, &mut self.scratch);
        let (mut last, mut moved) = (self.feed.taken.load(Ordering::Relaxed), Instant::now());
        let mut index = 0;
        while index < self.scratch.len() {
            let sample = self.scratch[index];
            if self.feed.push_sample(sample).is_ok() {
                index += 1;
                continue;
            }
            if self.quiet.playback() == Playback::Cut
                || self.feed.has_failed.load(Ordering::Acquire)
            {
                return;
            }
            let taken = self.feed.taken.load(Ordering::Relaxed);
            let held = self.quiet.playback() == Playback::Held;
            if taken != last || held {
                (last, moved) = (taken, Instant::now());
            } else if moved.elapsed() >= STALLED {
                return;
            }
            self.feed.wait_for_space(&self.quiet);
        }
    }

    pub fn wait(&mut self, ahead: Duration) -> Result<bool, String> {
        let (mut last, mut moved) = (self.feed.taken.load(Ordering::Relaxed), Instant::now());
        loop {
            let held = match self.quiet.playback() {
                Playback::Cut => return Ok(false),
                Playback::Held => true,
                Playback::Playing => false,
            };
            if let Some(why) = self.feed.take_failure() {
                return Err(why);
            }
            #[cfg(target_os = "macos")]
            if let SpeakerStream::Vpio { echo, lease } = &mut self.stream {
                sync_output(lease, held, || {
                    echo.attach_vpio_output(
                        Arc::clone(&self.feed),
                        self.quiet.clone(),
                        Some(self.rate),
                    )
                    .map(|(output, _)| output)
                })?;
            }
            let ahead_samples = self.feed.ahead_samples(self.rate, ahead);
            let left = self.feed.len();
            if !held && left as u64 <= ahead_samples {
                return Ok(true);
            }
            let taken = self.feed.taken.load(Ordering::Relaxed);
            if taken != last || held {
                (last, moved) = (taken, Instant::now());
            } else if moved.elapsed() >= STALLED {
                return Err("the speakers have stopped taking sound".to_owned());
            }
            self.feed.wait_for_change(&self.quiet, held, ahead_samples);
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn sync_output<L>(
    lease: &mut Option<L>,
    held: bool,
    attach: impl FnOnce() -> Result<L, String>,
) -> Result<(), String> {
    if held {
        *lease = None;
    } else if lease.is_none() {
        *lease = Some(attach()?);
    }
    assert_eq!(lease.is_none(), held);
    Ok(())
}

fn default_output() -> Result<Device, String> {
    crate::hush::alsa_errors();
    let device = cpal::default_host().default_output_device();
    device.ok_or_else(|| "this machine has no speakers".to_owned())
}

fn by_default(device: &Device) -> Result<SupportedStreamConfig, String> {
    device
        .default_output_config()
        .map_err(|error| format!("the speakers say nothing of how they play: {error}"))
}

fn chosen(device: &Device, rate: u32) -> Result<SupportedStreamConfig, String> {
    let as_it_comes = device
        .supported_output_configs()
        .ok()
        .and_then(|mut configs| {
            configs.find_map(|range| {
                let fits = range.channels() == 1 && range.sample_format() == SampleFormat::F32;
                fits.then(|| range.try_with_sample_rate(rate)).flatten()
            })
        });
    match as_it_comes {
        Some(config) => Ok(config),
        None => by_default(device),
    }
}

fn stream<T>(
    device: &Device,
    config: &SupportedStreamConfig,
    feed: &Arc<Feed>,
    quiet: &Quiet,
    meter: &Arc<PlaybackMeter>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let (playing, failing, quiet, meter) = (
        Arc::clone(feed),
        Arc::clone(feed),
        quiet.clone(),
        Arc::clone(meter),
    );
    let stream = device.build_output_stream(
        config.config(),
        move |samples: &mut [T], _: &_| {
            let rms = playing.render(&quiet, samples);
            meter.record_rms(rms);
        },
        move |error| {
            if matches!(error.kind(), ErrorKind::Xrun | ErrorKind::DeviceChanged) {
                return;
            }
            failing.record_failure(format!("the speakers stopped: {error}"));
        },
        None,
    );
    stream.map_err(|error| format!("the speakers do not open: {error}"))
}

#[derive(Debug)]
struct Up {
    channels: usize,
    step: f64,
    last: f32,
    at: f64,
}

impl Up {
    fn new(from: u32, to: u32, channels: u16) -> Up {
        let channels = usize::from(channels.max(1));
        Up {
            channels,
            step: f64::from(from.max(1)) / f64::from(to.max(1)),
            last: 0.0,
            at: 0.0,
        }
    }

    fn push(&mut self, samples: &[f32], taken: &mut Vec<f32>) {
        for &sample in samples {
            while self.at < 1.0 {
                let frame = self.last + (sample - self.last) * self.at as f32;
                taken.extend(std::iter::repeat_n(frame, self.channels));
                self.at += self.step;
            }
            self.at -= 1.0;
            self.last = sample;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_releases_the_shared_audio_unit_until_resume() {
        let output = Arc::new(());
        let mut lease = Some(Arc::clone(&output));
        sync_output(&mut lease, true, || unreachable!()).unwrap();
        assert_eq!(Arc::strong_count(&output), 1);
        sync_output(&mut lease, true, || unreachable!()).unwrap();
        assert!(sync_output(&mut lease, false, || Err("unavailable".to_owned())).is_err());
        assert!(lease.is_none());
        sync_output(&mut lease, false, || Ok(Arc::clone(&output))).unwrap();
        sync_output(&mut lease, false, || unreachable!()).unwrap();
        assert_eq!(Arc::strong_count(&output), 2);
    }

    #[test]
    fn the_queue_covers_a_large_device_callback_but_drains_to_zero_at_the_end() {
        let feed = Feed::default();
        let quiet = Quiet::default();
        let ahead = Duration::from_millis(60);
        assert_eq!(feed.ahead_samples(48_000, ahead), 2_880);
        feed.push_sample(0.5).unwrap();
        let mut out = [0.5_f32; 4096];
        let rms = feed.render(&quiet, &mut out);
        assert_eq!(rms.to_bits(), (0.5_f32 / 64.0).to_bits());
        assert_eq!(out[0], 0.5);
        assert_eq!(out[1..], [0.0; 4095]);
        assert_eq!(feed.taken.load(Ordering::Relaxed), 1);
        assert_eq!(feed.ahead_samples(48_000, ahead), 4096);
        assert_eq!(feed.ahead_samples(48_000, Duration::ZERO), 0);
    }

    #[test]
    fn releasing_a_hold_cannot_restart_a_stopped_reading() {
        let feed = Feed::default();
        feed.push_sample(0.75).unwrap();
        let quiet = Quiet::default();
        quiet.held.store(true, Ordering::Release);
        assert_eq!(quiet.playback(), Playback::Held);
        quiet.cut.store(true, Ordering::Relaxed);
        assert!(!quiet.ready());
        quiet.held.store(false, Ordering::Release);
        assert_eq!(quiet.playback(), Playback::Cut);
        let mut out = [0_u16; 1];
        assert_eq!(feed.render(&quiet, &mut out).to_bits(), 0);
        assert_eq!(out, [32_768]);
        assert_eq!(feed.taken.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_hold_outputs_silence_and_resumes_on_the_very_next_sample() {
        let feed = Feed::default();
        let quiet = Quiet::default();
        for sample in [0.5, 0.25, -0.5, -0.25] {
            feed.push_sample(sample).unwrap();
        }
        let mut out = [0.0_f32; 2];
        let _ = feed.render(&quiet, &mut out);
        assert_eq!(out, [0.5, 0.25]);
        quiet.held.store(true, Ordering::Relaxed);
        for _ in 0..3 {
            assert_eq!(feed.render(&quiet, &mut out).to_bits(), 0);
            assert_eq!(out, [0.0; 2]);
            assert_eq!(feed.taken.load(Ordering::Relaxed), 2);
        }
        quiet.held.store(false, Ordering::Relaxed);
        let _ = feed.render(&quiet, &mut out);
        assert_eq!(out, [-0.5, -0.25]);
        assert_eq!(feed.taken.load(Ordering::Relaxed), 4);
    }

    fn up(from: u32, to: u32, channels: u16, samples: &[f32]) -> Vec<f32> {
        let mut taken = Vec::new();
        Up::new(from, to, channels).push(samples, &mut taken);
        taken
    }

    #[test]
    fn what_the_speakers_take_as_it_comes_goes_through_a_sample_late() {
        assert_eq!(up(24_000, 24_000, 1, &[0.5, -0.25, 1.0]), [0.0, 0.5, -0.25]);
    }

    #[test]
    fn each_channel_has_the_same() {
        assert_eq!(up(24_000, 24_000, 2, &[0.5, 1.0]), [0.0, 0.0, 0.5, 0.5]);
    }

    #[test]
    fn a_higher_rate_falls_on_the_line_between_samples() {
        assert_eq!(up(24_000, 48_000, 1, &[1.0, 0.0]), [0.0, 0.5, 1.0, 0.5]);
    }

    #[test]
    fn a_second_of_what_comes_is_a_second_at_any_rate() {
        for to in [16_000, 22_050, 24_000, 44_100, 48_000, 96_000] {
            let second = vec![0.25; 24_000];
            let taken = up(24_000, to, 2, &second);
            assert!(
                taken.len().abs_diff(to as usize * 2) <= 2,
                "{to}: {}",
                taken.len()
            );
        }
    }

    #[test]
    fn what_comes_in_pieces_plays_as_what_comes_whole() {
        let samples: Vec<f32> = (0..200).map(|at| (at as f32 * 0.1).sin()).collect();
        let mut pieces = Vec::new();
        let mut up_in_pieces = Up::new(24_000, 44_100, 1);
        for piece in samples.chunks(7) {
            up_in_pieces.push(piece, &mut pieces);
        }
        assert_eq!(pieces, up(24_000, 44_100, 1, &samples));
    }

    #[test]
    fn feed_render_performs_zero_heap_allocations() {
        let feed = Feed::with_capacity(8_192);
        let quiet = Quiet::default();
        let mut out = [0.0_f32; 512];
        for i in 0..4_096 {
            feed.push_sample((i as f32 * 0.01).sin()).unwrap();
        }
        let ((), allocations) = crate::count_allocations(|| {
            for _ in 0..20 {
                let _ = feed.render(&quiet, &mut out);
            }
            quiet.held.store(true, Ordering::Release);
            let _ = feed.render(&quiet, &mut out);
            quiet.cut.store(true, Ordering::Relaxed);
            let _ = feed.render(&quiet, &mut out);
        });
        assert_eq!(allocations, 0);
        assert_eq!(feed.taken.load(Ordering::Relaxed), 4_096);
    }

    #[test]
    fn feed_render_does_not_block_or_allocate_while_control_locks_are_held() {
        let feed = Feed::with_capacity(1_024);
        let quiet = Quiet::default();
        for sample in [0.5_f32, -0.5, 0.25, -0.25] {
            feed.push_sample(sample).unwrap();
        }
        let failed_guard = feed.failed.lock().unwrap();
        let wake_guard = feed.wake_lock.lock().unwrap();
        let mut out = [0.0_f32; 4];
        let (rms, allocations) = crate::count_allocations(|| feed.render(&quiet, &mut out));
        drop(wake_guard);
        drop(failed_guard);
        assert_eq!(allocations, 0);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25]);
        assert!(rms > 0.0);
        assert_eq!(feed.taken.load(Ordering::Relaxed), 4);
    }
}

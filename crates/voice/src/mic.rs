use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig};
use crossbeam_queue::ArrayQueue;

use crate::echo::Echo;
use crate::over::Mode;

pub const RATE: u32 = 16_000;

const MIN_CAPTURE_CAPACITY: usize = 65_536;

const MAX_CAPTURE_CAPACITY: usize = 1_048_576;

const DRAIN_BATCH_LIMIT: usize = 16_384;

#[derive(Debug)]
pub(crate) struct CaptureRing {
    samples: ArrayQueue<f32>,
    dropped: AtomicU64,
    closed: AtomicBool,
    has_failed: AtomicBool,
    failed: Mutex<Option<String>>,
    waiter_sleeping: AtomicBool,
    wake_lock: Mutex<()>,
    wake_cond: Condvar,
}

impl CaptureRing {
    pub(crate) fn for_format(channels: u16, rate: u32) -> Self {
        let channels = usize::from(channels.max(1));
        let target = (u64::from(rate.max(1)) * channels as u64) as usize;
        let clamped = target.clamp(MIN_CAPTURE_CAPACITY, MAX_CAPTURE_CAPACITY);
        let capacity = (clamped / channels).max(1) * channels;
        Self::with_capacity(capacity)
    }

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            samples: ArrayQueue::new(capacity.max(1)),
            dropped: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            has_failed: AtomicBool::new(false),
            failed: Mutex::new(None),
            waiter_sleeping: AtomicBool::new(false),
            wake_lock: Mutex::new(()),
            wake_cond: Condvar::new(),
        }
    }

    #[cfg_attr(
        not(any(target_os = "macos", test)),
        expect(dead_code, reason = "called by macOS VPIO input callback and tests")
    )]
    pub(crate) fn push_slice(&self, samples: &[f32]) -> usize {
        let mut pushed = 0usize;
        for &sample in samples {
            if self.samples.push(sample).is_err() {
                break;
            }
            pushed += 1;
        }
        let dropped = samples.len() - pushed;
        if dropped > 0 {
            self.dropped.fetch_add(dropped as u64, Ordering::Relaxed);
        }
        if pushed > 0 && self.waiter_sleeping.load(Ordering::SeqCst) {
            self.wake_cond.notify_one();
        }
        pushed
    }

    pub(crate) fn push_samples<T>(&self, samples: &[T]) -> usize
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let mut pushed = 0usize;
        for sample in samples {
            if self.samples.push(sample.to_sample::<f32>()).is_err() {
                break;
            }
            pushed += 1;
        }
        let dropped = samples.len() - pushed;
        if dropped > 0 {
            self.dropped.fetch_add(dropped as u64, Ordering::Relaxed);
        }
        if pushed > 0 && self.waiter_sleeping.load(Ordering::SeqCst) {
            self.wake_cond.notify_one();
        }
        pushed
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake_cond.notify_one();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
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

    fn drain_into(&self, out: &mut Vec<f32>, max: usize) -> usize {
        out.clear();
        let mut popped = 0;
        while popped < max {
            let Some(sample) = self.samples.pop() else {
                break;
            };
            out.push(sample);
            popped += 1;
        }
        popped
    }

    fn wait_for_data(&self, timeout: Duration) {
        let guard = self
            .wake_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.waiter_sleeping.store(true, Ordering::SeqCst);
        let empty = self.samples.is_empty()
            && !self.has_failed.load(Ordering::Acquire)
            && !self.closed.load(Ordering::Acquire);
        if empty {
            let _ = self.wake_cond.wait_timeout(guard, timeout);
        }
        self.waiter_sleeping.store(false, Ordering::Release);
    }
}

pub(crate) enum CaptureBatch {
    Samples(Vec<f32>),
    Timeout,
    Disconnected,
}

pub(crate) struct CaptureReader {
    ring: Arc<CaptureRing>,
    down: Down,
    raw: Vec<f32>,
}

impl CaptureReader {
    pub(crate) fn new(ring: Arc<CaptureRing>, channels: u16, rate: u32) -> Self {
        Self {
            ring,
            down: Down::new(channels, rate),
            raw: Vec::with_capacity(4_096),
        }
    }

    pub(crate) fn try_next(&mut self) -> Result<Option<Vec<f32>>, String> {
        loop {
            if let Some(why) = self.ring.take_failure() {
                return Err(why);
            }
            let popped = self.ring.drain_into(&mut self.raw, DRAIN_BATCH_LIMIT);
            if popped == 0 {
                return Ok(None);
            }
            let mut batch = Vec::new();
            self.down.push(self.raw.drain(..), &mut batch);
            if !batch.is_empty() {
                return Ok(Some(batch));
            }
        }
    }

    pub(crate) fn recv_timeout(&mut self, timeout: Duration) -> Result<CaptureBatch, String> {
        if let Some(batch) = self.try_next()? {
            return Ok(CaptureBatch::Samples(batch));
        }
        if self.ring.is_closed() {
            return Ok(CaptureBatch::Disconnected);
        }
        self.ring.wait_for_data(timeout);
        if let Some(batch) = self.try_next()? {
            return Ok(CaptureBatch::Samples(batch));
        }
        if self.ring.is_closed() {
            Ok(CaptureBatch::Disconnected)
        } else {
            Ok(CaptureBatch::Timeout)
        }
    }
}

pub struct Mic {
    inner: Option<MicKind>,
    ring: Arc<CaptureRing>,
}

impl Drop for Mic {
    fn drop(&mut self) {
        drop(self.inner.take());
        self.ring.close();
    }
}

enum MicKind {
    Cpal(#[expect(dead_code, reason = "held to keep the input stream open")] Stream),
    #[cfg(target_os = "macos")]
    Vpio(
        #[expect(
            dead_code,
            reason = "held to keep the voice processing input lease open"
        )]
        crate::echo::InputLease,
    ),
}

impl Mic {
    pub(crate) fn open_for(echo: &Echo, over: bool) -> Result<(Mic, CaptureReader, Mode), String> {
        #[cfg(target_os = "macos")]
        if over
            && echo.wants_cancel()
            && !echo.cpal_playing()
            && let Ok((lease, ring, in_rate)) = echo.attach_vpio_input()
        {
            let reader = CaptureReader::new(Arc::clone(&ring), 1, in_rate);
            return Ok((
                Mic {
                    inner: Some(MicKind::Vpio(lease)),
                    ring,
                },
                reader,
                Mode::EchoCancelled,
            ));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (echo, over);
        Self::open_cpal().map(|(mic, reader)| (mic, reader, Mode::Fallback))
    }

    fn open_cpal() -> Result<(Mic, CaptureReader), String> {
        crate::hush::alsa_errors();
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or("this machine has no microphone")?;
        let config = chosen(&device)?;
        let ring = Arc::new(CaptureRing::for_format(
            config.channels(),
            config.sample_rate(),
        ));
        let stream = match config.sample_format() {
            SampleFormat::F32 => stream::<f32>(&device, &config, &ring),
            SampleFormat::I16 => stream::<i16>(&device, &config, &ring),
            SampleFormat::I32 => stream::<i32>(&device, &config, &ring),
            SampleFormat::U16 => stream::<u16>(&device, &config, &ring),
            SampleFormat::U8 => stream::<u8>(&device, &config, &ring),
            other => {
                return Err(format!(
                    "the microphone gives {other} samples, lune reads none"
                ));
            }
        }?;
        stream
            .play()
            .map_err(|error| format!("the microphone does not start: {error}"))?;
        let reader = CaptureReader::new(Arc::clone(&ring), config.channels(), config.sample_rate());
        Ok((
            Mic {
                inner: Some(MicKind::Cpal(stream)),
                ring,
            },
            reader,
        ))
    }
}

fn chosen(device: &Device) -> Result<SupportedStreamConfig, String> {
    let as_taken = device
        .supported_input_configs()
        .ok()
        .and_then(|mut configs| {
            configs.find_map(|range| {
                let fits = range.channels() == 1 && range.sample_format() == SampleFormat::F32;
                fits.then(|| range.try_with_sample_rate(RATE)).flatten()
            })
        });
    match as_taken {
        Some(config) => Ok(config),
        None => device
            .default_input_config()
            .map_err(|error| format!("the microphone says nothing of how it records: {error}")),
    }
}

fn stream<T>(
    device: &Device,
    config: &SupportedStreamConfig,
    ring: &Arc<CaptureRing>,
) -> Result<Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let pushing = Arc::clone(ring);
    let failing = Arc::clone(ring);
    let stream = device.build_input_stream(
        config.config(),
        move |samples: &[T], _: &_| {
            pushing.push_samples(samples);
        },
        move |error| {
            failing.record_failure(format!("the microphone stopped: {error}"));
        },
        None,
    );
    stream.map_err(|error| format!("the microphone does not open: {error}"))
}

#[derive(Debug)]
pub(crate) struct Down {
    channels: usize,
    step: f64,
    frames: u64,
    edge: f64,
    sum: f32,
    summed: u32,
    frame: Vec<f32>,
}

impl Down {
    pub(crate) fn new(channels: u16, rate: u32) -> Down {
        let channels = usize::from(channels.max(1));
        let step = f64::from(rate.max(1)) / f64::from(RATE);
        Down {
            channels,
            step,
            frames: 0,
            edge: step,
            sum: 0.0,
            summed: 0,
            frame: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, samples: impl Iterator<Item = f32>, taken: &mut Vec<f32>) {
        for sample in samples {
            self.frame.push(sample);
            if self.frame.len() < self.channels {
                continue;
            }
            let mixed = self.frame.drain(..).sum::<f32>() / self.channels as f32;
            self.sum += mixed;
            self.summed += 1;
            self.frames += 1;
            let mean = self.sum / self.summed as f32;
            let mut took = false;
            while self.frames as f64 >= self.edge {
                taken.push(mean);
                self.edge += self.step;
                took = true;
            }
            if took {
                (self.sum, self.summed) = (0.0, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(channels: u16, rate: u32, samples: &[f32]) -> Vec<f32> {
        let mut taken = Vec::new();
        Down::new(channels, rate).push(samples.iter().copied(), &mut taken);
        taken
    }

    #[test]
    fn what_the_model_takes_goes_through_as_it_is() {
        assert_eq!(down(1, RATE, &[0.5, -0.25, 1.0]), [0.5, -0.25, 1.0]);
    }

    #[test]
    fn channels_are_mixed_into_one() {
        assert_eq!(down(2, RATE, &[1.0, 0.0, -0.5, -0.5]), [0.5, -0.5]);
    }

    #[test]
    fn a_higher_rate_takes_the_mean_of_the_frames_each_sample_stands_for() {
        assert_eq!(
            down(1, 48_000, &[0.0, 0.25, 0.5, 1.0, 1.0, 1.0]),
            [0.25, 1.0]
        );
    }

    #[test]
    fn a_second_of_any_rate_is_a_second_taken() {
        for rate in [8_000, 22_050, 44_100, 48_000, 96_000] {
            let second = vec![0.25; rate as usize * 2];
            let taken = down(2, rate, &second);
            assert!(
                taken.len().abs_diff(RATE as usize) <= 1,
                "{rate}: {}",
                taken.len()
            );
        }
    }

    #[test]
    fn a_frame_split_between_batches_is_one_frame() {
        let mut down = Down::new(2, RATE);
        let mut taken = Vec::new();
        down.push([1.0, 0.0, 0.5].into_iter(), &mut taken);
        down.push([0.5].into_iter(), &mut taken);
        assert_eq!(taken, [0.5, 0.5]);
    }

    #[test]
    fn capture_ring_push_performs_zero_heap_allocations() {
        let ring = CaptureRing::with_capacity(4_096);
        let f32_batch = [0.25_f32; 512];
        let i16_batch = [8_192_i16; 512];
        let ((), allocations) = crate::count_allocations(|| {
            for _ in 0..16 {
                let _ = ring.push_slice(&f32_batch);
                let _ = ring.push_samples(&i16_batch);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(ring.dropped(), (16 * 1_024 - 4_096) as u64);
    }

    #[test]
    fn capture_push_does_not_block_or_allocate_while_control_locks_are_held() {
        let ring = CaptureRing::with_capacity(8);
        let failed_guard = ring.failed.lock().unwrap();
        let wake_guard = ring.wake_lock.lock().unwrap();
        let (float_pushed, float_allocs) =
            crate::count_allocations(|| ring.push_slice(&[0.5, -0.5, 0.25, -0.25, 0.1]));
        let (int_pushed, int_allocs) =
            crate::count_allocations(|| ring.push_samples(&[0_i16, 0, 0, 0, 0]));
        drop(wake_guard);
        drop(failed_guard);
        assert_eq!(float_allocs, 0);
        assert_eq!(int_allocs, 0);
        assert_eq!(float_pushed, 5);
        assert_eq!(int_pushed, 3);
        assert_eq!(ring.dropped(), 2);
    }

    #[test]
    fn capture_reader_downsamples_off_thread_and_reports_errors() {
        let ring = Arc::new(CaptureRing::with_capacity(64));
        let mut reader = CaptureReader::new(Arc::clone(&ring), 2, 48_000);
        let raw = [0.0, 0.0, 0.5, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        assert_eq!(ring.push_slice(&raw), raw.len());
        let expected = down(2, 48_000, &raw);
        assert_eq!(reader.try_next().unwrap(), Some(expected));
        assert_eq!(reader.try_next().unwrap(), None);
        ring.record_failure("the microphone stopped: test".to_owned());
        assert_eq!(
            reader.try_next().unwrap_err(),
            "the microphone stopped: test"
        );
        ring.close();
        assert!(ring.is_closed());
    }
}

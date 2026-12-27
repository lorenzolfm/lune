use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig};

use crate::echo::Echo;
use crate::hush::NONFATAL;
use crate::over::Mode;
use crate::ring::Ring;

pub const RATE: u32 = 16_000;

const NO_MICROPHONE: &str =
    "no microphone was found on this machine; connect or enable one to dictate";

const UNUSABLE_MICROPHONE: &str =
    "the microphone could not be read; check that an audio input is enabled and permitted";

pub type Samples = Result<Vec<f32>, String>;

const LOOK: Duration = Duration::from_millis(10);

const CAPTURE_SECONDS: usize = 4;

const CAPTURE_SAMPLES_MAX: usize = 4_194_304;

const RAW_SAMPLES: usize = 4_096;

const _: () = assert!(LOOK.as_millis() < CAPTURE_SECONDS as u128 * 1000);

#[derive(Debug)]
pub(crate) struct CaptureRing {
    ring: Ring,
    overflowed: AtomicBool,
    first_notice: AtomicUsize,
}

impl CaptureRing {
    pub(crate) fn new(channels: u16, rate: u32) -> Self {
        let samples = (rate as usize)
            .saturating_mul(usize::from(channels))
            .saturating_mul(CAPTURE_SECONDS);
        Self::holding(samples.min(CAPTURE_SAMPLES_MAX), channels)
    }

    fn holding(samples: usize, channels: u16) -> Self {
        Self {
            ring: Ring::new(samples, channels),
            overflowed: AtomicBool::new(false),
            first_notice: AtomicUsize::new(NONFATAL.len()),
        }
    }

    fn stream_error(&self, error: &cpal::Error, failed: &Sender<Samples>) {
        if let Some(index) = NONFATAL.iter().position(|kind| *kind == error.kind()) {
            let _ = self.first_notice.compare_exchange(
                NONFATAL.len(),
                index,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        } else {
            let _ = failed.send(Err(format!("the microphone stopped: {error}")));
        }
    }

    pub(crate) fn push<T>(&self, samples: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let taken = self.ring.push(samples, cpal::Sample::to_sample::<f32>);
        if taken < samples.len() {
            self.overflowed.store(true, Ordering::Release);
        }
    }
}

struct Collector {
    closing: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Collector {
    fn start(
        ring: Arc<CaptureRing>,
        down: Down,
        heard: Sender<Samples>,
        log: impl FnOnce(&str) + Send + 'static,
    ) -> Result<Self, String> {
        let (closing, closed) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("lune-mic".to_owned())
            .spawn(move || collect(&ring, down, &closed, &heard, log))
            .map_err(|error| format!("the microphone cannot be read: {error}"))?;
        Ok(Self {
            closing: Some(closing),
            thread: Some(thread),
        })
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        drop(self.closing.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn collect(
    ring: &CaptureRing,
    mut down: Down,
    closed: &Receiver<()>,
    heard: &Sender<Samples>,
    log: impl FnOnce(&str),
) {
    let mut log = Some(log);
    let mut raw = vec![0.0; RAW_SAMPLES];
    loop {
        let closing = closed.recv_timeout(LOOK) != Err(RecvTimeoutError::Timeout);
        if let Some(kind) = NONFATAL.get(ring.first_notice.load(Ordering::Relaxed))
            && let Some(log) = log.take()
        {
            log(&format!(
                "the microphone kept recording after {kind:?}: {kind}"
            ));
        }
        let mut batch = Vec::new();
        loop {
            let taken = ring.ring.pop(&mut raw, |sample| sample);
            if taken == 0 {
                break;
            }
            down.push(raw[..taken].iter().copied(), &mut batch);
        }
        if ring.overflowed.load(Ordering::Acquire) {
            let _ = heard.send(Err(
                "the microphone's sound came faster than it was read".to_owned()
            ));
            return;
        }
        if !batch.is_empty() && heard.send(Ok(batch)).is_err() {
            return;
        }
        if closing {
            return;
        }
    }
}

pub struct Mic {
    _inner: MicKind,
    _collector: Collector,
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

pub fn microphone_there() -> Result<(), String> {
    let device = default_input()?;
    chosen(&device)
        .map(drop)
        .map_err(|_| UNUSABLE_MICROPHONE.to_owned())
}

impl Mic {
    pub fn open_for(
        heard: Sender<Samples>,
        echo: &Echo,
        over: bool,
        log: fn(&str),
    ) -> Result<(Mic, Mode), String> {
        #[cfg(target_os = "macos")]
        if over
            && echo.wants_cancel()
            && !echo.cpal_playing()
            && let Ok((lease, ring, rate)) = echo.attach_vpio_input()
        {
            return Ok((
                Mic {
                    _inner: MicKind::Vpio(lease),
                    _collector: Collector::start(ring, Down::new(1, rate), heard, log)?,
                },
                Mode::EchoCancelled,
            ));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (echo, over);
        Self::open_cpal(heard, log).map(|mic| (mic, Mode::Fallback))
    }

    fn open_cpal(heard: Sender<Samples>, log: fn(&str)) -> Result<Mic, String> {
        let device = default_input()?;
        let config = chosen(&device)?;
        let (channels, rate) = (config.channels(), config.sample_rate());
        let ring = Arc::new(CaptureRing::new(channels, rate));
        let failed = heard.clone();
        let stream = match config.sample_format() {
            SampleFormat::F32 => stream::<f32>(&device, &config, &ring, failed),
            SampleFormat::I16 => stream::<i16>(&device, &config, &ring, failed),
            SampleFormat::I32 => stream::<i32>(&device, &config, &ring, failed),
            SampleFormat::U16 => stream::<u16>(&device, &config, &ring, failed),
            SampleFormat::U8 => stream::<u8>(&device, &config, &ring, failed),
            other => {
                return Err(format!(
                    "the microphone gives {other} samples, lune reads none"
                ));
            }
        }?;
        stream
            .play()
            .map_err(|error| format!("the microphone does not start: {error}"))?;
        Ok(Mic {
            _inner: MicKind::Cpal(stream),
            _collector: Collector::start(ring, Down::new(channels, rate), heard, log)?,
        })
    }
}

fn default_input() -> Result<Device, String> {
    crate::hush::alsa_errors();
    cpal::default_host()
        .default_input_device()
        .ok_or_else(|| NO_MICROPHONE.to_owned())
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
    failed: Sender<Samples>,
) -> Result<Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let errors = Arc::clone(ring);
    let ring = Arc::clone(ring);
    let stream = device.build_input_stream(
        config.config(),
        move |samples: &[T], _: &_| {
            ring.push(samples);
        },
        move |error| errors.stream_error(&error, &failed),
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
    use cpal::{Error, ErrorKind};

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
    fn microphone_there_errors_use_plain_language() {
        if let Err(why) = microphone_there() {
            assert!(
                why == NO_MICROPHONE || why == UNUSABLE_MICROPHONE,
                "unexpected microphone error: {why}"
            );
            assert!(!why.contains("cpal"), "{why}");
        }
    }

    #[test]
    fn taking_a_callback_makes_no_allocation() {
        let ring = CaptureRing::holding(1_024, 2);
        let ((), allocations) = crate::count_allocations(|| {
            ring.push(&[0.25_f32; 512]);
            ring.push(&[8_192_i16; 512]);
            ring.push(&[8_192_i16; 512]);
        });
        assert_eq!(allocations, 0);
        assert_eq!(ring.ring.len(), 1_024);
        assert!(ring.overflowed.load(Ordering::Acquire));
    }

    #[test]
    fn what_is_said_while_nobody_listens_is_kept() {
        let raw: Vec<f32> = (0..96_000).map(|at| (at as f32 * 0.01).sin()).collect();
        let ring = Arc::new(CaptureRing::holding(9_600, 2));
        let (heard, hearing) = mpsc::channel();
        let collector =
            Collector::start(Arc::clone(&ring), Down::new(2, 48_000), heard, |_| {}).unwrap();
        for callback in raw.chunks(960) {
            while ring.ring.len() + callback.len() > ring.ring.capacity() {
                thread::yield_now();
            }
            ring.push(callback);
        }
        drop(collector);
        let kept: Vec<f32> = hearing.try_iter().flat_map(Result::unwrap).collect();
        assert_eq!(kept, down(2, 48_000, &raw));
    }

    #[test]
    fn sound_continues_across_an_xrun_and_only_the_first_notice_is_logged() {
        let ring = Arc::new(CaptureRing::holding(4, 1));
        let (heard, hearing) = mpsc::channel();
        let (log, lines) = mpsc::channel();
        let collector = Collector::start(
            Arc::clone(&ring),
            Down::new(1, RATE),
            heard.clone(),
            move |line| log.send(line.to_owned()).unwrap(),
        )
        .unwrap();
        ring.push(&[0.25_f32]);
        ring.stream_error(&Error::new(ErrorKind::Xrun), &heard);
        ring.push(&[0.5_f32]);
        ring.stream_error(&Error::new(ErrorKind::DeviceChanged), &heard);
        drop(collector);
        let kept: Vec<f32> = hearing.try_iter().flat_map(Result::unwrap).collect();
        assert_eq!(kept, [0.25, 0.5]);
        assert!(lines.try_recv().unwrap().contains("Xrun"));
        assert!(lines.try_recv().is_err());
    }

    #[test]
    fn nonfatal_stream_errors_need_no_allocation() {
        for kind in [
            ErrorKind::Xrun,
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
        ] {
            let ring = CaptureRing::holding(4, 1);
            let (heard, hearing) = mpsc::channel();
            let error = Error::new(kind);
            let ((), allocations) = crate::count_allocations(|| ring.stream_error(&error, &heard));
            assert_eq!(allocations, 0);
            assert!(hearing.try_recv().is_err());
            assert_eq!(NONFATAL[ring.first_notice.load(Ordering::Relaxed)], kind);
        }
    }

    #[test]
    fn a_lost_microphone_still_stops_dictation_with_its_reason() {
        let ring = CaptureRing::holding(4, 1);
        let (heard, hearing) = mpsc::channel();
        ring.stream_error(&Error::new(ErrorKind::Xrun), &heard);
        let error = Error::with_message(ErrorKind::DeviceNotAvailable, "input disconnected");
        ring.stream_error(&error, &heard);
        assert_eq!(
            hearing.try_recv().unwrap(),
            Err(format!("the microphone stopped: {error}"))
        );
    }

    #[test]
    fn sound_that_was_lost_is_an_error() {
        let ring = Arc::new(CaptureRing::holding(4, 1));
        ring.push(&[0.5_f32; 5]);
        let (heard, hearing) = mpsc::channel();
        drop(Collector::start(ring, Down::new(1, RATE), heard, |_| {}).unwrap());
        assert_eq!(
            hearing.try_iter().collect::<Vec<_>>(),
            [Err(
                "the microphone's sound came faster than it was read".to_owned()
            )]
        );
    }
}

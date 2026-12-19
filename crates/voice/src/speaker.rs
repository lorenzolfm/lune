use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{
    Device, ErrorKind, FromSample, Sample as _, SampleFormat, SizedSample, Stream,
    SupportedStreamConfig,
};

use crate::echo::{CpalGuard, Echo, PlaybackMeter};
use crate::ring::Ring;

const LOOK: Duration = Duration::from_millis(10);

const STALLED: Duration = Duration::from_secs(5);

const PLAYBACK_SAMPLES: usize = 131_072;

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
    samples: Ring,
    taken: AtomicU64,
    callback_samples_max: AtomicU64,
    failed: Mutex<Option<String>>,
}

impl Feed {
    fn new(channels: u16) -> Self {
        Self::holding(PLAYBACK_SAMPLES, channels)
    }

    fn holding(samples: usize, channels: u16) -> Self {
        Self {
            samples: Ring::new(samples, channels),
            taken: AtomicU64::new(0),
            callback_samples_max: AtomicU64::new(0),
            failed: Mutex::new(None),
        }
    }

    fn pour(
        &self,
        samples: &[f32],
        mut drained: impl FnMut() -> Result<bool, String>,
    ) -> Result<bool, String> {
        let mut left = samples;
        loop {
            left = &left[self.samples.push(left, |sample| sample)..];
            if left.is_empty() {
                return Ok(true);
            }
            if !drained()? {
                return Ok(false);
            }
        }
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
        let mut sum_sq = 0.0f32;
        let taken = self.samples.pop(samples, |value| {
            sum_sq += value * value;
            value.to_sample::<T>()
        });
        self.taken.fetch_add(taken as u64, Ordering::Relaxed);
        samples[taken..].fill(0.0_f32.to_sample::<T>());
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
    rate: u64,
}

pub fn speakers_there() -> Result<(), String> {
    by_default(&default_output()?).map(drop)
}

impl Speaker {
    pub fn open(rate: u32, quiet: Quiet, echo: &Echo) -> Result<Speaker, String> {
        #[cfg(target_os = "macos")]
        if echo.wants_cancel() {
            let feed = Arc::new(Feed::new(1));
            if let Ok((lease, out_rate)) =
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
                    rate: u64::from(out_rate),
                });
            }
        }
        let guard = echo.cpal_guard();
        let device = default_output()?;
        let config = chosen(&device, rate)?;
        let feed = Arc::new(Feed::new(config.channels()));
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
            rate,
        })
    }

    pub fn play(&mut self, samples: &[f32]) -> Result<bool, String> {
        let mut made = Vec::new();
        self.up.push(samples, &mut made);
        let feed = Arc::clone(&self.feed);
        let half = feed.samples.capacity() as u64 / 2;
        feed.pour(&made, || self.drained(|_| half))
    }

    pub fn wait(&mut self, ahead: Duration) -> Result<bool, String> {
        let rate = self.rate;
        self.drained(|feed| feed.ahead_samples(rate, ahead))
    }

    fn drained(&mut self, samples_max: impl Fn(&Feed) -> u64) -> Result<bool, String> {
        let (mut last, mut moved) = (self.feed.taken.load(Ordering::Relaxed), Instant::now());
        loop {
            let held = match self.quiet.playback() {
                Playback::Cut => return Ok(false),
                Playback::Held => true,
                Playback::Playing => false,
            };
            let failed = self
                .feed
                .failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(why) = failed {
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
            let left = self.feed.samples.len();
            if !held && left as u64 <= samples_max(&self.feed) {
                return Ok(true);
            }
            let taken = self.feed.taken.load(Ordering::Relaxed);
            if taken != last || held {
                (last, moved) = (taken, Instant::now());
            } else if moved.elapsed() >= STALLED {
                return Err("the speakers have stopped taking sound".to_owned());
            }
            thread::sleep(LOOK);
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
            let why = format!("the speakers stopped: {error}");
            *failing
                .failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(why);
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

    fn pour(feed: &Feed, samples: &[f32]) {
        assert_eq!(feed.pour(samples, || unreachable!()), Ok(true));
    }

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
        let feed = Feed::new(1);
        let quiet = Quiet::default();
        let ahead = Duration::from_millis(60);
        assert_eq!(feed.ahead_samples(48_000, ahead), 2_880);
        pour(&feed, &[0.5]);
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
        let feed = Feed::new(1);
        pour(&feed, &[0.75]);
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
        let feed = Feed::new(1);
        let quiet = Quiet::default();
        pour(&feed, &[0.5, 0.25, -0.5, -0.25]);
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
    fn rendering_makes_no_allocation() {
        let feed = Feed::holding(4_096, 1);
        let quiet = Quiet::default();
        let mut out = [0.0_f32; 512];
        pour(&feed, &[0.5; 4_096]);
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
    fn more_than_the_queue_holds_plays_whole_once_it_drains() {
        let feed = Feed::holding(8, 2);
        let quiet = Quiet::default();
        let samples: Vec<f32> = (0..50).map(|at| at as f32 / 100.0).collect();
        let mut played = Vec::new();
        let mut render = || {
            let mut out = [0.0_f32; 6];
            let before = feed.taken.load(Ordering::Relaxed);
            let _ = feed.render(&quiet, &mut out);
            let taken = feed.taken.load(Ordering::Relaxed) - before;
            played.extend_from_slice(&out[..taken as usize]);
            Ok(true)
        };
        assert_eq!(feed.pour(&samples, &mut render), Ok(true));
        render().unwrap();
        render().unwrap();
        assert_eq!(played, samples);
    }

    #[test]
    fn a_full_queue_says_why_the_rest_was_not_played() {
        let feed = Feed::holding(8, 1);
        assert_eq!(feed.pour(&[0.5; 9], || Ok(false)), Ok(false));
        let why = "the speakers have stopped taking sound".to_owned();
        assert_eq!(feed.pour(&[0.5], || Err(why.clone())), Err(why));
    }
}

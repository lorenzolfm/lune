use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use transcribe_cpp::{
    Model, RunOptions, Session, SessionOptions, Stream, StreamOptions, StreamUpdate,
};

use crate::echo::Echo;
use crate::mic::{self, Mic};
use crate::over::{self, Over, PreRoll};

const TAIL: Duration = Duration::from_millis(200);

const LONGEST: Duration = Duration::from_mins(5);

const LOOK: Duration = Duration::from_millis(20);

const BATCH: usize = mic::RATE as usize / 10;

const LEVEL: Duration = Duration::from_millis(50);

const SHORTEST: usize = mic::RATE as usize * 3 / 2;

const STRETCH: usize = mic::RATE as usize * 3 / 100;

const PREROLL: usize = mic::RATE as usize * 3 / 10;

const QUIET: f32 = 1e-5;

const PAUSE: Duration = Duration::from_millis(1500);

const UNSPOKEN: Duration = Duration::from_secs(30);

const _: () = assert!(PAUSE.as_millis() > TAIL.as_millis());
const _: () = assert!(UNSPOKEN.as_secs() < LONGEST.as_secs());
const _: () = assert!(PREROLL >= STRETCH);
const _: () = assert!(mic::RATE.is_multiple_of(1000));

const THREADS: usize = 16;

const _: () = assert!(THREADS >= 1);
const _: () = assert!(THREADS <= i32::MAX as usize);

const UNHEARD: &str = "the microphone heard nothing: is it muted?";

#[derive(Debug, PartialEq)]
pub enum Hearing {
    Loading,
    Listening,
    CutIn,
    Level(f32),
    Words(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ends {
    Asked,
    Paused,
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeechTiming {
    pause: Option<Duration>,
    unspoken: Option<Duration>,
    max_turn: Option<Duration>,
}

impl SpeechTiming {
    pub const DEFAULT: Self = Self {
        pause: Some(PAUSE),
        unspoken: Some(UNSPOKEN),
        max_turn: Some(LONGEST),
    };

    pub const OFF: Self = Self {
        pause: None,
        unspoken: None,
        max_turn: None,
    };

    pub fn with_pause(mut self, pause: Option<Duration>) -> Result<Self, String> {
        if let Some(limit) = pause
            && limit <= TAIL
        {
            return Err("speech pause limit must exceed the microphone tail".to_owned());
        }
        self.pause = pause;
        Ok(self)
    }

    pub fn with_unspoken(mut self, unspoken: Option<Duration>) -> Result<Self, String> {
        if let Some(limit) = unspoken
            && limit.is_zero()
        {
            return Err("speech unspoken limit must be greater than zero".to_owned());
        }
        self.unspoken = unspoken;
        Ok(self)
    }

    pub fn with_max_turn(mut self, max_turn: Option<Duration>) -> Result<Self, String> {
        if let Some(limit) = max_turn
            && limit.is_zero()
        {
            return Err("speech max turn limit must be greater than zero".to_owned());
        }
        self.max_turn = max_turn;
        Ok(self)
    }

    #[must_use]
    pub const fn pause(self) -> Option<Duration> {
        self.pause
    }

    #[must_use]
    pub const fn unspoken(self) -> Option<Duration> {
        self.unspoken
    }

    #[must_use]
    pub const fn max_turn(self) -> Option<Duration> {
        self.max_turn
    }

    fn assert_valid(self) {
        if let Some(limit) = self.pause {
            assert!(limit > TAIL, "speech pause limit exceeds microphone tail");
        }
        if let Some(limit) = self.unspoken {
            assert!(!limit.is_zero(), "speech unspoken limit is non-zero");
        }
        if let Some(limit) = self.max_turn {
            assert!(!limit.is_zero(), "speech max turn limit is non-zero");
        }
    }

    #[must_use]
    fn turn_over(self, started: Instant, now: Instant) -> bool {
        self.max_turn
            .is_some_and(|limit| now.saturating_duration_since(started) >= limit)
    }
}

impl Default for SpeechTiming {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechFile(PathBuf);

impl SpeechFile {
    pub fn new(path: PathBuf) -> Result<Self, String> {
        if path.as_os_str().is_empty() {
            return Err("the speech model path is empty".to_owned());
        }
        Ok(Self(path))
    }
}

pub struct Ears {
    model: SpeechFile,
    loaded: Option<Session>,
    echo: Echo,
}

impl Ears {
    #[must_use]
    pub fn new(model: SpeechFile, echo: Echo) -> Self {
        Self {
            model,
            loaded: None,
            echo,
        }
    }

    pub fn hear(
        &mut self,
        stop: &Receiver<()>,
        ends: Ends,
        timing: SpeechTiming,
        said: &dyn Fn(Hearing),
    ) -> Result<String, String> {
        heard(
            &self.model,
            &mut self.loaded,
            &self.echo,
            stop,
            ends,
            timing,
            said,
        )
    }
}

fn heard(
    model: &SpeechFile,
    loaded: &mut Option<Session>,
    echo: &Echo,
    stop: &Receiver<()>,
    ends: Ends,
    timing: SpeechTiming,
    said: &dyn Fn(Hearing),
) -> Result<String, String> {
    timing.assert_valid();
    let (sender, heard) = mpsc::channel();
    let (mic, mode) = Mic::open_for(sender, echo, ends == Ends::Over)?;
    let session = if let Some(session) = loaded {
        session
    } else {
        said(Hearing::Loading);
        loaded.insert(load(model)?)
    };
    said(Hearing::Listening);
    let mut started = Instant::now();
    let mut mic = Some(mic);
    let mut leveled: Option<Instant> = None;
    let mut off: Option<Instant> = None;
    let mut waiting = (ends == Ends::Over).then(|| (Over::new(mode), PreRoll::new(over::PREROLL)));
    let next = |pause: &Pause| loop {
        if mic.is_none() {
            return heard.try_iter().next().transpose();
        }
        match stop.try_recv() {
            Ok(()) => {
                if waiting.is_some() {
                    return Ok(None);
                }
                off.get_or_insert_with(|| Instant::now() + TAIL);
            }
            Err(TryRecvError::Disconnected) => return Err("given up".to_owned()),
            Err(TryRecvError::Empty) => {}
        }
        let now = Instant::now();
        if off.is_some_and(|off| now >= off)
            || timing.turn_over(started, now)
            || (waiting.is_none() && pause.over(ends, timing, started, now))
        {
            if waiting.is_some() {
                return Ok(None);
            }
            drop(mic.take());
            continue;
        }
        let samples = match heard.recv_timeout(LOOK) {
            Ok(samples) => samples?,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err("the microphone went".to_owned()),
        };
        if leveled.is_none_or(|leveled| now - leveled >= LEVEL) {
            said(Hearing::Level(level(&samples)));
            leveled = Some(now);
        }
        let incoming = if let Some((detector, preroll)) = &mut waiting {
            preroll.push(&samples);
            let Some(onset) = detector.hear(&samples, echo.recent_playback_rms()) else {
                continue;
            };
            let kept = preroll.take_recent(onset);
            waiting = None;
            started = now;
            said(Hearing::CutIn);
            kept
        } else {
            samples
        };
        return Ok(Some(incoming));
    };
    transcribe(session, ends, said, next)
}

fn transcribe(
    session: &mut Session,
    ends: Ends,
    said: &dyn Fn(Hearing),
    mut next: impl FnMut(&Pause) -> Result<Option<Vec<f32>>, String>,
) -> Result<String, String> {
    let mut gate = Gate::new();
    while let Some(samples) = next(&Pause::default())? {
        let Some(mut turn) = gate.onset(&samples) else {
            continue;
        };
        let mut stream = session
            .stream(&RunOptions::default(), &StreamOptions::default())
            .map_err(|error| format!("the speech model does not start: {error}"))?;
        loop {
            if turn.fed == 0 || turn.batch.len() >= BATCH {
                let update = turn.feed(&mut stream, said)?;
                if turn.expired(&update) {
                    break;
                }
            }
            let Some(samples) = next(&turn.pause)? else {
                return finish(&mut stream, turn, ends, said);
            };
            turn.push(&samples);
        }
    }
    match ends {
        Ends::Asked if !gate.loudest.heard() => Err(UNHEARD.to_owned()),
        Ends::Asked => Err("the speech model made out no words".to_owned()),
        Ends::Paused | Ends::Over => Ok(String::new()),
    }
}

fn finish(
    stream: &mut Stream<'_>,
    mut turn: Turn<'_>,
    ends: Ends,
    said: &dyn Fn(Hearing),
) -> Result<String, String> {
    let minimum = SHORTEST.saturating_sub(turn.fed);
    if turn.batch.len() < minimum {
        turn.batch.resize(minimum, 0.0);
    }
    if !turn.batch.is_empty() {
        turn.feed(stream, said)?;
    }
    assert!(turn.fed >= SHORTEST);
    stream
        .finalize()
        .map_err(|error| format!("the speech model failed: {error}"))?;
    let text = stream.text().full.trim().to_owned();
    if text.is_empty() && ends == Ends::Asked {
        return Err("the speech model made out no words".to_owned());
    }
    Ok(text)
}

fn load(model: &SpeechFile) -> Result<Session, String> {
    let path = model.0.as_path();
    transcribe_cpp::disable_logging();
    let model = Model::load(path).map_err(|error| {
        format!(
            "the speech model cannot be read in, {}: {error}",
            path.display()
        )
    })?;
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(THREADS);
    let options = SessionOptions {
        n_threads: threads as i32,
        ..SessionOptions::default()
    };
    let session = model.session_with(&options);
    session.map_err(|error| format!("the speech model does not start: {error}"))
}

#[derive(Debug, Default)]
struct Pause {
    changed: Option<Instant>,
}

impl Pause {
    fn heard(&mut self, words: &str, at: Instant) {
        if !words.trim().is_empty() {
            self.changed = Some(at);
        }
    }

    fn over(&self, ends: Ends, timing: SpeechTiming, started: Instant, now: Instant) -> bool {
        match (ends, self.changed) {
            (Ends::Asked, _) => false,
            (Ends::Paused | Ends::Over, Some(changed)) => timing
                .pause
                .is_some_and(|limit| now.saturating_duration_since(changed) >= limit),
            (Ends::Paused | Ends::Over, None) => timing
                .unspoken
                .is_some_and(|limit| now.saturating_duration_since(started) >= limit),
        }
    }
}

fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let power = samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32;
    let decibels = 10.0 * power.max(1e-12).log10();
    ((decibels + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[derive(Debug, Default)]
struct Loudest {
    sum: f32,
    summed: usize,
    most: f32,
}

impl Loudest {
    fn hear(&mut self, samples: &[f32]) -> bool {
        assert!(self.summed < STRETCH);
        let mut loud = false;
        for sample in samples {
            self.sum += sample * sample;
            self.summed += 1;
            if self.summed == STRETCH {
                let power = self.sum / STRETCH as f32;
                self.most = self.most.max(power);
                if power >= QUIET {
                    loud = true;
                }
                (self.sum, self.summed) = (0.0, 0);
            }
        }
        loud
    }

    fn heard(&self) -> bool {
        self.most >= QUIET
    }
}

#[derive(Debug)]
struct Gate {
    loudest: Loudest,
    preroll: PreRoll,
}

impl Gate {
    fn new() -> Self {
        Self {
            loudest: Loudest::default(),
            preroll: PreRoll::new(PREROLL),
        }
    }

    fn onset(&mut self, samples: &[f32]) -> Option<Turn<'_>> {
        if !self.loudest.hear(samples) {
            self.preroll.push(samples);
            return None;
        }
        let mut batch = self.preroll.take_recent(PREROLL);
        assert!(batch.len() <= PREROLL);
        batch.extend_from_slice(samples);
        assert!(batch.len() >= STRETCH);
        Some(Turn {
            gate: self,
            loud_until: batch.len(),
            batch,
            fed: 0,
            pause: Pause::default(),
        })
    }
}

#[derive(Debug)]
struct Turn<'a> {
    gate: &'a mut Gate,
    batch: Vec<f32>,
    fed: usize,
    loud_until: usize,
    pause: Pause,
}

impl Turn<'_> {
    fn push(&mut self, samples: &[f32]) {
        self.batch.extend_from_slice(samples);
        if self.pause.changed.is_none() {
            self.gate.preroll.push(samples);
            if self.gate.loudest.hear(samples) {
                self.loud_until = self.fed + self.batch.len();
            }
        }
    }

    fn feed(
        &mut self,
        stream: &mut Stream<'_>,
        said: &dyn Fn(Hearing),
    ) -> Result<StreamUpdate, String> {
        assert!(
            !self.batch.is_empty(),
            "the speech model is fed no empty batch"
        );
        let update = stream
            .feed(&self.batch)
            .map_err(|error| format!("the speech model failed: {error}"))?;
        self.advance();
        if update.committed_changed || update.tentative_changed {
            let words = stream.text().display();
            self.pause.heard(&words, Instant::now());
            said(Hearing::Words(words));
        }
        Ok(update)
    }

    fn advance(&mut self) {
        self.fed += self.batch.len();
        self.batch.clear();
        assert!(self.loud_until <= self.fed);
    }

    fn expired(&self, update: &StreamUpdate) -> bool {
        assert!(self.batch.is_empty(), "expiry follows a complete feed");
        let loud_until_ms = self.loud_until.div_ceil(mic::RATE as usize / 1000);
        self.pause.changed.is_none()
            && update.audio_committed_ms >= loud_until_ms as i64 + PAUSE.as_millis() as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: f32, seconds: f32) -> Vec<f32> {
        let count = (mic::RATE as f32 * seconds) as usize;
        (0..count)
            .map(|at| amplitude * (at as f32 * 0.05).sin())
            .collect()
    }

    #[test]
    fn silence_and_hiss_are_nothing_heard() {
        for heard in [vec![0.0; mic::RATE as usize], tone(0.002, 1.0)] {
            let mut loudest = Loudest::default();
            loudest.hear(&heard);
            assert!(!loudest.heard());
        }
    }

    #[test]
    fn a_word_in_silence_is_heard() {
        let mut loudest = Loudest::default();
        loudest.hear(&vec![0.0; mic::RATE as usize]);
        loudest.hear(&tone(0.1, 0.05));
        loudest.hear(&vec![0.0; mic::RATE as usize]);
        assert!(loudest.heard());
    }

    #[test]
    fn a_stretch_split_between_batches_counts_whole() {
        let mut loudest = Loudest::default();
        let word = tone(0.1, 0.03);
        let (first, last) = word.split_at(STRETCH / 2);
        loudest.hear(first);
        assert!(!loudest.heard());
        loudest.hear(last);
        assert!(loudest.heard());
    }

    #[test]
    fn a_pause_after_words_ends_the_hearing_and_silence_alone_ends_it_later() {
        let started = Instant::now();
        let after = |past: Duration| started + past;
        let short_of = |past: Duration| after(past.saturating_sub(TAIL));
        let timing = SpeechTiming::DEFAULT;
        let mut pause = Pause::default();
        assert!(!pause.over(Ends::Paused, timing, started, short_of(UNSPOKEN)));
        assert!(pause.over(Ends::Paused, timing, started, after(UNSPOKEN)));
        assert!(!pause.over(Ends::Asked, timing, started, after(LONGEST)));

        pause.heard(" ", after(PAUSE));
        assert!(!pause.over(Ends::Paused, timing, started, after(PAUSE)));
        pause.heard("What is", after(PAUSE));
        assert!(!pause.over(Ends::Paused, timing, started, short_of(PAUSE * 2)));
        pause.heard("What is next?", short_of(PAUSE * 2));
        assert!(!pause.over(Ends::Paused, timing, started, after(PAUSE * 2)));
        assert!(pause.over(Ends::Paused, timing, started, short_of(PAUSE * 3)));
        assert!(pause.over(Ends::Over, timing, started, short_of(PAUSE * 3)));
        assert!(!pause.over(Ends::Asked, timing, started, after(PAUSE * 3)));
    }

    #[test]
    fn custom_and_disabled_speech_timings_control_pause_unspoken_and_max_turn() {
        let started = Instant::now();
        let after = |past: Duration| started + past;

        let off = SpeechTiming::OFF;
        off.assert_valid();
        let mut pause = Pause::default();
        assert!(!pause.over(Ends::Paused, off, started, after(Duration::from_hours(1))));
        assert!(!off.turn_over(started, after(Duration::from_hours(1))));
        pause.heard("hello", after(Duration::from_secs(1)));
        assert!(!pause.over(Ends::Paused, off, started, after(Duration::from_hours(1))));
        assert!(!pause.over(Ends::Over, off, started, after(Duration::from_hours(1))));

        let ten_x = SpeechTiming::DEFAULT
            .with_pause(Some(Duration::from_secs(15)))
            .expect("15s pause is valid")
            .with_unspoken(Some(Duration::from_mins(5)))
            .expect("5m unspoken is valid")
            .with_max_turn(Some(Duration::from_mins(50)))
            .expect("50m max turn is valid");
        ten_x.assert_valid();
        let mut extended = Pause::default();
        assert!(!extended.over(
            Ends::Paused,
            ten_x,
            started,
            after(Duration::from_secs(299))
        ));
        assert!(extended.over(Ends::Paused, ten_x, started, after(Duration::from_mins(5))));
        assert!(!ten_x.turn_over(started, after(Duration::from_secs(2_999))));
        assert!(ten_x.turn_over(started, after(Duration::from_mins(50))));

        let heard_at = after(Duration::from_secs(2));
        extended.heard("hello", heard_at);
        assert!(!extended.over(
            Ends::Paused,
            ten_x,
            started,
            heard_at + Duration::from_millis(14_999)
        ));
        assert!(extended.over(
            Ends::Paused,
            ten_x,
            started,
            heard_at + Duration::from_secs(15)
        ));
        assert!(extended.over(
            Ends::Over,
            ten_x,
            started,
            heard_at + Duration::from_secs(15)
        ));
    }

    #[test]
    fn speech_timing_rejects_zero_and_sub_tail_limits() {
        assert!(
            SpeechTiming::DEFAULT
                .with_pause(Some(Duration::ZERO))
                .is_err()
        );
        assert!(SpeechTiming::DEFAULT.with_pause(Some(TAIL)).is_err());
        assert!(
            SpeechTiming::DEFAULT
                .with_pause(Some(TAIL + Duration::from_millis(1)))
                .is_ok()
        );
        assert!(
            SpeechTiming::DEFAULT
                .with_unspoken(Some(Duration::ZERO))
                .is_err()
        );
        assert!(
            SpeechTiming::DEFAULT
                .with_max_turn(Some(Duration::ZERO))
                .is_err()
        );
    }

    #[test]
    fn speech_file_rejects_an_empty_path() {
        assert!(SpeechFile::new(PathBuf::new()).is_err());
        assert!(SpeechFile::new(PathBuf::from("model.gguf")).is_ok());
    }

    #[test]
    fn the_level_goes_from_silence_to_the_loudest() {
        assert!(level(&[]).abs() < f32::EPSILON);
        assert!(level(&[0.0; 160]).abs() < f32::EPSILON);
        assert!((level(&[1.0; 160]) - 1.0).abs() < f32::EPSILON);
        let (quiet, loud) = (level(&tone(0.01, 0.01)), level(&tone(0.3, 0.01)));
        assert!(0.0 < quiet && quiet < loud && loud < 1.0, "{quiet} {loud}");
    }

    #[test]
    fn thirty_seconds_of_silence_never_opens_the_gate() {
        let mut gate = Gate::new();
        let quiet = vec![0.0; BATCH];
        for _ in 0..UNSPOKEN.as_secs() as usize * mic::RATE as usize / BATCH {
            assert!(gate.onset(&quiet).is_none());
        }
        assert!(!gate.loudest.heard());
        assert_eq!(gate.preroll.take_recent(usize::MAX).len(), PREROLL);
    }

    #[test]
    fn speech_onset_flushes_preroll_in_order_before_the_triggering_batch() {
        let quiet: Vec<f32> = (0..PREROLL + BATCH)
            .map(|index| index as f32 * 1e-7)
            .collect();
        for lead in [&quiet[..BATCH], &quiet[..]] {
            let mut gate = Gate::new();
            for chunk in lead.chunks(BATCH) {
                assert!(gate.onset(chunk).is_none());
            }
            let onset = tone(0.1, 0.1);
            let turn = gate.onset(&onset).unwrap();
            let kept = &lead[lead.len().saturating_sub(PREROLL)..];
            assert_eq!(&turn.batch[..kept.len()], kept);
            assert_eq!(&turn.batch[kept.len()..], onset.as_slice());
        }
    }

    #[test]
    fn the_first_complete_window_opens_without_padding_or_losing_a_sample() {
        let mut gate = Gate::new();
        let word = tone(0.1, 0.03);
        let (lead, last) = word.split_at(STRETCH - 1);
        assert!(gate.onset(lead).is_none());
        assert!(!gate.loudest.heard());
        let turn = gate.onset(last).unwrap();
        assert_eq!(turn.batch, word);
        assert_eq!(turn.loud_until, STRETCH);
        assert_eq!(turn.fed, 0);
        assert!(turn.pause.changed.is_none());
    }

    #[test]
    fn an_energy_window_spanning_expiry_reopens_with_both_halves() {
        let mut gate = Gate::new();
        let mut turn = gate.onset(&tone(0.1, 0.03)).unwrap();
        turn.advance();
        let word = tone(0.1, 0.03);
        let (first, last) = word.split_at(STRETCH / 2);
        turn.push(&vec![0.0; 110 * STRETCH]);
        turn.push(first);
        turn.advance();
        let update = StreamUpdate {
            audio_committed_ms: 2080,
            ..StreamUpdate::default()
        };
        assert!(turn.expired(&update));
        let reopened = gate.onset(last).unwrap();
        assert_eq!(reopened.batch.len(), PREROLL + last.len());
        assert_eq!(&reopened.batch[PREROLL - first.len()..], word.as_slice());
    }

    #[test]
    fn short_speech_waits_for_words_buffered_past_the_first_decode() {
        let mut gate = Gate::new();
        let mut turn = gate.onset(&tone(0.1, 0.1)).unwrap();
        let mut update = StreamUpdate::default();
        turn.advance();
        assert!(!turn.expired(&update));
        turn.push(&vec![0.0; 2 * mic::RATE as usize]);
        turn.advance();
        update.audio_committed_ms = 1040;
        assert!(!turn.expired(&update));
        turn.push(&vec![0.0; 11 * BATCH]);
        turn.advance();
        update.audio_committed_ms = 2080;
        turn.pause.heard("stop", Instant::now());
        assert!(!turn.expired(&update));
    }

    #[test]
    fn transient_noise_expires_only_after_decoded_quiet_and_keeps_the_next_onset() {
        let mut gate = Gate::new();
        let mut turn = gate.onset(&tone(0.1, 0.03)).unwrap();
        turn.advance();
        turn.pause.heard(" ", Instant::now());
        turn.push(&vec![0.0; 66 * STRETCH]);
        turn.push(&tone(0.1, 0.03));
        turn.advance();
        let mut update = StreamUpdate {
            audio_committed_ms: 2040,
            ..StreamUpdate::default()
        };
        assert!(!turn.expired(&update));
        let lead = vec![0.001; 15 * BATCH];
        turn.push(&lead);
        turn.advance();
        update.audio_committed_ms += PAUSE.as_millis() as i64 - 1;
        assert!(!turn.expired(&update));
        update.audio_committed_ms += 1;
        assert!(turn.expired(&update));
        let onset = tone(0.1, 0.1);
        let turn = gate.onset(&onset).unwrap();
        assert_eq!(&turn.batch[..PREROLL], &lead[lead.len() - PREROLL..]);
        assert_eq!(&turn.batch[PREROLL..], onset.as_slice());
    }
}

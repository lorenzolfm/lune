use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use transcribe_cpp::{Model, RunOptions, Session, SessionOptions, Stream, StreamOptions};

use crate::echo::Echo;
use crate::mic::{self, Mic};
use crate::over::{self, Over};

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
const _: () = assert!(PREROLL > 0);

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
        said: &dyn Fn(Hearing),
    ) -> Result<String, String> {
        heard(&self.model, &mut self.loaded, &self.echo, stop, ends, said)
    }
}

fn heard(
    model: &SpeechFile,
    loaded: &mut Option<Session>,
    echo: &Echo,
    stop: &Receiver<()>,
    ends: Ends,
    said: &dyn Fn(Hearing),
) -> Result<String, String> {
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
    let (mut gate, mut batch) = (Gate::new(), Vec::new());
    let mut leveled: Option<Instant> = None;
    let mut off: Option<Instant> = None;
    let mut pause = Pause::default();
    let mut waiting =
        (ends == Ends::Over).then(|| (Over::new(mode), over::PreRoll::new(over::PREROLL)));
    loop {
        match stop.try_recv() {
            Ok(()) => {
                if waiting.is_some() {
                    drop(mic);
                    return Ok(String::new());
                }
                off.get_or_insert_with(|| Instant::now() + TAIL);
            }
            Err(TryRecvError::Disconnected) => return Err("given up".to_owned()),
            Err(TryRecvError::Empty) => {}
        }
        let now = Instant::now();
        if off.is_some_and(|off| now >= off)
            || now - started >= LONGEST
            || (waiting.is_none() && pause.over(ends, started, now))
        {
            break;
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
        if gate.push(&incoming, now, &mut batch) != GateStep::Opened {
            continue;
        }
        let mut stream = open_stream(session)?;
        let mut fed = batch.len();
        if let Some(words) = feed(&mut stream, &batch)? {
            gate.heard_words(&words);
            pause.heard(&words, now);
            said(Hearing::Words(words));
        }
        batch.clear();
        let expired = loop {
            match stop.try_recv() {
                Ok(()) => {
                    off.get_or_insert_with(|| Instant::now() + TAIL);
                }
                Err(TryRecvError::Disconnected) => return Err("given up".to_owned()),
                Err(TryRecvError::Empty) => {}
            }
            let now = Instant::now();
            if off.is_some_and(|off| now >= off)
                || now - started >= LONGEST
                || pause.over(ends, started, now)
            {
                break false;
            }
            if gate.expire(now) {
                batch.clear();
                break true;
            }
            let samples = match heard.recv_timeout(LOOK) {
                Ok(samples) => samples?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("the microphone went".to_owned());
                }
            };
            if leveled.is_none_or(|leveled| now - leveled >= LEVEL) {
                said(Hearing::Level(level(&samples)));
                leveled = Some(now);
            }
            gate.push(&samples, now, &mut batch);
            if batch.len() >= BATCH {
                fed += batch.len();
                if let Some(words) = feed(&mut stream, &batch)? {
                    gate.heard_words(&words);
                    pause.heard(&words, now);
                    said(Hearing::Words(words));
                }
                batch.clear();
            }
        };
        if !expired {
            drop(mic);
            let ended = Instant::now();
            for samples in heard.try_iter().flatten() {
                gate.push(&samples, ended, &mut batch);
            }
            return finish(&mut stream, &mut batch, fed, ends, said);
        }
    }
    drop(mic);
    if waiting.is_some() {
        return Ok(String::new());
    }
    let ended = Instant::now();
    for samples in heard.try_iter().flatten() {
        gate.push(&samples, ended, &mut batch);
    }
    if !gate.heard() {
        return match ends {
            Ends::Asked => Err(UNHEARD.to_owned()),
            Ends::Paused | Ends::Over => Ok(String::new()),
        };
    }
    if !gate.active() {
        return match ends {
            Ends::Asked => Err("the speech model made out no words".to_owned()),
            Ends::Paused | Ends::Over => Ok(String::new()),
        };
    }
    let mut stream = open_stream(session)?;
    finish(&mut stream, &mut batch, 0, ends, said)
}

fn open_stream(session: &mut Session) -> Result<Stream<'_>, String> {
    session
        .stream(&RunOptions::default(), &StreamOptions::default())
        .map_err(|error| format!("the speech model does not start: {error}"))
}

fn finish(
    stream: &mut Stream<'_>,
    batch: &mut Vec<f32>,
    fed: usize,
    ends: Ends,
    said: &dyn Fn(Hearing),
) -> Result<String, String> {
    batch.resize(
        batch.len() + SHORTEST.saturating_sub(fed + batch.len()),
        0.0,
    );
    if !batch.is_empty()
        && let Some(words) = feed(stream, batch)?
    {
        said(Hearing::Words(words));
    }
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

fn feed(stream: &mut Stream<'_>, samples: &[f32]) -> Result<Option<String>, String> {
    assert!(
        !samples.is_empty(),
        "the speech model is fed no empty batch"
    );
    let update = stream
        .feed(samples)
        .map_err(|error| format!("the speech model failed: {error}"))?;
    let changed = update.committed_changed || update.tentative_changed;
    Ok(changed.then(|| stream.text().display()))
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

    fn over(&self, ends: Ends, started: Instant, now: Instant) -> bool {
        match (ends, self.changed) {
            (Ends::Asked, _) => false,
            (Ends::Paused | Ends::Over, Some(changed)) => {
                now.saturating_duration_since(changed) >= PAUSE
            }
            (Ends::Paused | Ends::Over, None) => now.saturating_duration_since(started) >= UNSPOKEN,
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
struct PreRoll {
    samples: Vec<f32>,
    head: usize,
    capacity: usize,
}

impl PreRoll {
    fn new(capacity: usize) -> Self {
        Self {
            samples: Vec::with_capacity(capacity),
            head: 0,
            capacity,
        }
    }

    fn push(&mut self, samples: &[f32]) {
        if self.capacity == 0 {
            return;
        }
        if samples.len() >= self.capacity {
            self.samples.clear();
            self.samples
                .extend_from_slice(&samples[samples.len() - self.capacity..]);
            self.head = 0;
            return;
        }
        let free = self.capacity - self.samples.len();
        let fill = free.min(samples.len());
        self.samples.extend_from_slice(&samples[..fill]);
        for &sample in &samples[fill..] {
            self.samples[self.head] = sample;
            self.head += 1;
            if self.head == self.capacity {
                self.head = 0;
            }
        }
    }

    fn drain_into(&mut self, out: &mut Vec<f32>) {
        let (newest, oldest) = self.samples.split_at(self.head);
        out.extend_from_slice(oldest);
        out.extend_from_slice(newest);
        self.samples.clear();
        self.head = 0;
    }

    fn clear(&mut self) {
        self.samples.clear();
        self.head = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateStep {
    Idle,
    Opened,
    Active,
}

#[derive(Debug)]
enum GateState {
    Idle,
    Active { loud_at: Instant, words: bool },
}

#[derive(Debug)]
struct Gate {
    loudest: Loudest,
    preroll: PreRoll,
    state: GateState,
}

impl Gate {
    fn new() -> Self {
        Self {
            loudest: Loudest::default(),
            preroll: PreRoll::new(PREROLL),
            state: GateState::Idle,
        }
    }

    fn push(&mut self, samples: &[f32], now: Instant, out: &mut Vec<f32>) -> GateStep {
        let loud = self.loudest.hear(samples);
        match &mut self.state {
            GateState::Idle => {
                if loud {
                    self.preroll.drain_into(out);
                    out.extend_from_slice(samples);
                    self.state = GateState::Active {
                        loud_at: now,
                        words: false,
                    };
                    GateStep::Opened
                } else {
                    self.preroll.push(samples);
                    GateStep::Idle
                }
            }
            GateState::Active { loud_at, .. } => {
                if loud {
                    *loud_at = now;
                }
                out.extend_from_slice(samples);
                GateStep::Active
            }
        }
    }

    fn heard_words(&mut self, words: &str) {
        if !words.trim().is_empty()
            && let GateState::Active { words, .. } = &mut self.state
        {
            *words = true;
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        if let GateState::Active { loud_at, words } = self.state
            && !words
            && now.saturating_duration_since(loud_at) >= PAUSE
        {
            self.state = GateState::Idle;
            self.preroll.clear();
            return true;
        }
        false
    }

    fn heard(&self) -> bool {
        self.loudest.heard()
    }

    fn active(&self) -> bool {
        matches!(self.state, GateState::Active { .. })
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
        let mut pause = Pause::default();
        assert!(!pause.over(Ends::Paused, started, short_of(UNSPOKEN)));
        assert!(pause.over(Ends::Paused, started, after(UNSPOKEN)));
        assert!(!pause.over(Ends::Asked, started, after(LONGEST)));

        pause.heard(" ", after(PAUSE));
        assert!(!pause.over(Ends::Paused, started, after(PAUSE)));
        pause.heard("What is", after(PAUSE));
        assert!(!pause.over(Ends::Paused, started, short_of(PAUSE * 2)));
        pause.heard("What is next?", short_of(PAUSE * 2));
        assert!(!pause.over(Ends::Paused, started, after(PAUSE * 2)));
        assert!(pause.over(Ends::Paused, started, short_of(PAUSE * 3)));
        assert!(pause.over(Ends::Over, started, short_of(PAUSE * 3)));
        assert!(!pause.over(Ends::Asked, started, after(PAUSE * 3)));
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
        let started = Instant::now();
        let mut gate = Gate::new();
        let mut batch = Vec::new();
        let quiet = vec![0.0; BATCH];
        let mut feeds = 0usize;
        let batches = UNSPOKEN.as_secs() as usize * 10;
        for index in 0..batches {
            let now = started + Duration::from_millis(index as u64 * 100);
            assert!(!gate.expire(now));
            let step = gate.push(&quiet, now, &mut batch);
            if step != GateStep::Idle {
                feeds += 1;
            }
        }
        assert_eq!(feeds, 0);
        assert_eq!(batch, [] as [f32; 0]);
        assert!(!gate.active());
        assert!(!gate.heard());
        assert_eq!(gate.preroll.samples.capacity(), PREROLL);
    }

    #[test]
    fn speech_onset_flushes_preroll_in_order_before_the_triggering_batch() {
        let started = Instant::now();
        let mut gate = Gate::new();
        let mut batch = Vec::new();
        let quiet_chunks: Vec<f32> = (0..(PREROLL + BATCH))
            .map(|index| (index as f32) * 1e-7)
            .collect();
        for (offset, chunk) in quiet_chunks.chunks(BATCH).enumerate() {
            let now = started + Duration::from_millis(offset as u64 * 100);
            assert_eq!(gate.push(chunk, now, &mut batch), GateStep::Idle);
        }
        assert_eq!(batch, [] as [f32; 0]);
        assert_eq!(gate.preroll.samples.capacity(), PREROLL);

        let onset = tone(0.1, 0.1);
        let at = started + Duration::from_millis(500);
        assert_eq!(gate.push(&onset, at, &mut batch), GateStep::Opened);
        assert!(gate.active());
        assert!(gate.heard());
        assert_eq!(batch.len(), PREROLL + onset.len());
        assert_eq!(
            &batch[..PREROLL],
            &quiet_chunks[quiet_chunks.len() - PREROLL..]
        );
        assert_eq!(&batch[PREROLL..], onset.as_slice());
    }

    #[test]
    fn onset_with_partial_preroll_keeps_every_preceding_sample() {
        let started = Instant::now();
        let mut gate = Gate::new();
        let mut batch = Vec::new();
        let lead = vec![1e-6; BATCH];
        assert_eq!(gate.push(&lead, started, &mut batch), GateStep::Idle);
        let onset = tone(0.1, 0.05);
        assert_eq!(
            gate.push(&onset, started + Duration::from_millis(100), &mut batch),
            GateStep::Opened
        );
        assert_eq!(batch.len(), lead.len() + onset.len());
        assert_eq!(&batch[..lead.len()], lead.as_slice());
        assert_eq!(&batch[lead.len()..], onset.as_slice());
    }

    #[test]
    fn transient_noise_without_words_returns_the_gate_to_idle_after_hangover() {
        let started = Instant::now();
        let mut gate = Gate::new();
        let mut batch = Vec::new();
        let tap = tone(0.1, 0.03);
        let quiet = vec![0.0; BATCH];

        assert_eq!(gate.push(&tap, started, &mut batch), GateStep::Opened);
        batch.clear();

        let before = started + PAUSE.saturating_sub(Duration::from_millis(100));
        assert!(!gate.expire(before));
        assert_eq!(gate.push(&quiet, before, &mut batch), GateStep::Active);
        batch.clear();

        let after = started + PAUSE;
        assert!(gate.expire(after));
        assert!(!gate.active());
        assert!(gate.heard());
        assert_eq!(
            gate.push(&quiet, after + Duration::from_millis(100), &mut batch),
            GateStep::Idle
        );
        assert_eq!(batch, [] as [f32; 0]);

        let speech = tone(0.1, 0.1);
        assert_eq!(
            gate.push(&speech, after + Duration::from_millis(200), &mut batch),
            GateStep::Opened
        );
        assert_eq!(batch.len(), quiet.len() + speech.len());
    }

    #[test]
    fn recognized_words_keep_the_gate_active_past_hangover() {
        let started = Instant::now();
        let mut gate = Gate::new();
        let mut batch = Vec::new();
        let speech = tone(0.1, 0.1);

        assert_eq!(gate.push(&speech, started, &mut batch), GateStep::Opened);
        gate.heard_words("   ");
        assert!(!gate.expire(started + PAUSE.saturating_sub(Duration::from_millis(100))));
        gate.heard_words("stop");
        assert!(!gate.expire(started + PAUSE * 3));
        assert!(gate.active());
    }
}

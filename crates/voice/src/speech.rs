use std::fs::File;
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use transcribe_cpp::{
    Model as ParakeetModel, RunOptions, Session as ParakeetSession, SessionOptions,
    Stream as ParakeetStream, StreamOptions,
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

const PARAKEET_THREADS: usize = 16;

const TINYASR_THREADS: usize = 4;

const TINYASR_DECODE_RTF: f32 = 0.1;

const TINYASR_FRAME_SAMPLES: usize = 640;

const TINYASR_FRAME_MS: usize = 40;

pub const TINYASR_MODEL_UNZIPPED_MAX: usize = 36_923_569;

pub const TINYASR_VAD_UNZIPPED_MAX: usize = 2_204_103;

const GUNZIP_CHUNK_BYTES: usize = 64 * 1024;

const GUNZIP_INTERRUPTS_MAX: usize = 64;

const _: () = assert!(PARAKEET_THREADS >= 1);
const _: () = assert!(PARAKEET_THREADS <= i32::MAX as usize);
const _: () = assert!(TINYASR_THREADS >= 1);
const _: () = assert!(TINYASR_FRAME_SAMPLES == (mic::RATE as usize * TINYASR_FRAME_MS) / 1000);
const _: () = assert!(TINYASR_MODEL_UNZIPPED_MAX > 0);
const _: () = assert!(TINYASR_VAD_UNZIPPED_MAX > 0);
const _: () = assert!(GUNZIP_CHUNK_BYTES > 0);
const _: () = assert!(GUNZIP_INTERRUPTS_MAX > 0);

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpeechLanguage {
    #[default]
    En,
    Es,
    It,
    Pt,
}

impl SpeechLanguage {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
            Self::It => "it",
            Self::Pt => "pt",
        }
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

    #[must_use]
    pub fn as_path(&self) -> &Path {
        self.0.as_path()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TinyAsrFiles {
    asr: SpeechFile,
    vad: SpeechFile,
}

impl TinyAsrFiles {
    pub fn new(asr: PathBuf, vad: PathBuf) -> Result<Self, String> {
        let asr = SpeechFile::new(asr)?;
        let vad = SpeechFile::new(vad)?;
        if asr == vad {
            return Err("speech model files must be distinct".to_owned());
        }
        Ok(Self { asr, vad })
    }

    #[must_use]
    pub fn asr(&self) -> &Path {
        self.asr.as_path()
    }

    #[must_use]
    pub fn vad(&self) -> &Path {
        self.vad.as_path()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechModel {
    Parakeet(SpeechFile),
    TinyAsr {
        files: TinyAsrFiles,
        language: SpeechLanguage,
    },
}

pub struct Recognizer {
    engine: Engine,
}

impl Recognizer {
    pub fn load(model: &SpeechModel) -> Result<Self, String> {
        Ok(Self {
            engine: Engine::load(model)?,
        })
    }

    pub fn transcribe(&mut self, samples: &[f32]) -> Result<String, String> {
        let mut stream = self.engine.start()?;
        let mut fed = 0usize;
        for chunk in samples.chunks(BATCH) {
            stream.feed(chunk)?;
            fed = fed.saturating_add(chunk.len());
        }
        assert_eq!(fed, samples.len());
        let minimum = stream.min_samples().saturating_sub(fed);
        if minimum > 0 {
            let pad = vec![0.0; minimum];
            stream.feed(&pad)?;
            fed = fed.saturating_add(minimum);
        }
        assert!(fed >= stream.min_samples());
        Ok(stream.finalize()?.trim().to_owned())
    }
}

pub struct Ears {
    model: SpeechModel,
    loaded: Option<Engine>,
    echo: Echo,
    log: fn(&str),
}

impl Ears {
    #[must_use]
    pub fn new(model: SpeechModel, echo: Echo, log: fn(&str)) -> Self {
        Self {
            model,
            loaded: None,
            echo,
            log,
        }
    }

    pub fn hear(
        &mut self,
        stop: &Receiver<()>,
        ends: Ends,
        timing: SpeechTiming,
        said: &dyn Fn(Hearing),
    ) -> Result<String, String> {
        heard(self, stop, ends, timing, said)
    }
}

enum Engine {
    Parakeet(ParakeetSession),
    TinyAsr {
        models: Box<tinyasr::Models>,
        language: SpeechLanguage,
    },
}

impl Engine {
    fn load(model: &SpeechModel) -> Result<Self, String> {
        match model {
            SpeechModel::Parakeet(file) => load_parakeet(file).map(Self::Parakeet),
            SpeechModel::TinyAsr { files, language } => {
                load_tinyasr(files).map(|models| Self::TinyAsr {
                    models: Box::new(models),
                    language: *language,
                })
            }
        }
    }

    fn start(&mut self) -> Result<EngineStream<'_>, String> {
        match self {
            Self::Parakeet(session) => session
                .stream(&RunOptions::default(), &StreamOptions::default())
                .map(EngineStream::Parakeet)
                .map_err(|error| format!("the speech model does not start: {error}")),
            Self::TinyAsr { models, language } => {
                let origin = Instant::now();
                let options = tinyasr::Options {
                    clock: Some(Box::new(move || origin.elapsed().as_secs_f64())),
                    decode_rtf: TINYASR_DECODE_RTF,
                    beam: tinyasr::DEFAULT_BEAM,
                    low_cpu: false,
                };
                let session = tinyasr::Session::new(models, language.code(), options)
                    .map_err(|error| format!("the speech model does not start: {error}"))?;
                Ok(EngineStream::TinyAsr {
                    session: Box::new(session),
                    transcript: TinyAsrTranscript::default(),
                    samples_fed: 0,
                })
            }
        }
    }
}

#[derive(Debug, Default)]
struct FeedUpdate {
    words: Option<String>,
    decoded_ms: i64,
}

enum EngineStream<'a> {
    Parakeet(ParakeetStream<'a>),
    TinyAsr {
        session: Box<tinyasr::Session<'a>>,
        transcript: TinyAsrTranscript,
        samples_fed: u64,
    },
}

impl EngineStream<'_> {
    fn feed(&mut self, samples: &[f32]) -> Result<FeedUpdate, String> {
        assert!(!samples.is_empty(), "speech stream is fed non-empty audio");
        match self {
            Self::Parakeet(stream) => {
                let update = stream
                    .feed(samples)
                    .map_err(|error| format!("the speech model failed: {error}"))?;
                let words = (update.committed_changed || update.tentative_changed)
                    .then(|| stream.text().display());
                Ok(FeedUpdate {
                    words,
                    decoded_ms: update.audio_committed_ms,
                })
            }
            Self::TinyAsr {
                session,
                transcript,
                samples_fed,
            } => {
                let events = session.push(samples);
                let added = u64::try_from(samples.len()).unwrap_or(u64::MAX);
                *samples_fed = samples_fed.saturating_add(added);
                let words = transcript.apply(events);
                let frames = *samples_fed / TINYASR_FRAME_SAMPLES as u64;
                let decoded_ms = i64::try_from(frames.saturating_mul(TINYASR_FRAME_MS as u64))
                    .unwrap_or(i64::MAX);
                assert!(decoded_ms >= 0);
                Ok(FeedUpdate { words, decoded_ms })
            }
        }
    }

    const fn min_samples(&self) -> usize {
        match self {
            Self::Parakeet(_) => SHORTEST,
            Self::TinyAsr { .. } => 0,
        }
    }

    fn finalize(self) -> Result<String, String> {
        match self {
            Self::Parakeet(mut stream) => {
                stream
                    .finalize()
                    .map_err(|error| format!("the speech model failed: {error}"))?;
                Ok(stream.text().full)
            }
            Self::TinyAsr {
                mut session,
                mut transcript,
                ..
            } => {
                let events = session.finish();
                transcript.apply(events);
                assert!(
                    transcript.open.is_empty(),
                    "tinyasr finish commits all open words"
                );
                assert!(
                    transcript.tail.is_empty(),
                    "tinyasr finish clears all streaming tail words"
                );
                Ok(transcript.text())
            }
        }
    }
}

#[derive(Debug, Default)]
struct TinyAsrTranscript {
    committed: Vec<tinyasr::Word>,
    open: Vec<tinyasr::Word>,
    tail: Vec<tinyasr::Word>,
    shown: String,
}

impl TinyAsrTranscript {
    fn apply(&mut self, events: Vec<tinyasr::Event>) -> Option<String> {
        let mut touched = false;
        for event in events {
            match event {
                tinyasr::Event::Commit(words) => {
                    self.committed.extend(words);
                    touched = true;
                }
                tinyasr::Event::Partial { open, tail } => {
                    self.open = open;
                    self.tail = tail;
                    touched = true;
                }
                tinyasr::Event::Replace(words) => {
                    self.committed = words;
                    touched = true;
                }
                tinyasr::Event::Eou { .. } => {}
            }
        }
        if !touched {
            return None;
        }
        let next = self.text();
        if next == self.shown {
            return None;
        }
        self.shown.clone_from(&next);
        Some(next)
    }

    fn text(&self) -> String {
        let mut out = String::new();
        for word in self.committed.iter().chain(&self.open).chain(&self.tail) {
            if word.text.is_empty() {
                continue;
            }
            if !out.is_empty() && !word.join {
                out.push(' ');
            }
            out.push_str(&word.text);
        }
        out
    }
}

fn heard(
    ears: &mut Ears,
    stop: &Receiver<()>,
    ends: Ends,
    timing: SpeechTiming,
    said: &dyn Fn(Hearing),
) -> Result<String, String> {
    timing.assert_valid();
    let (sender, heard) = mpsc::channel();
    let (mic, mode) = Mic::open_for(sender, &ears.echo, ends == Ends::Over, ears.log)?;
    let engine = if let Some(engine) = &mut ears.loaded {
        engine
    } else {
        said(Hearing::Loading);
        ears.loaded.insert(Engine::load(&ears.model)?)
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
            let Some(onset) = detector.hear(&samples, ears.echo.recent_playback_rms()) else {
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
    transcribe(engine, ends, said, next)
}

fn transcribe(
    engine: &mut Engine,
    ends: Ends,
    said: &dyn Fn(Hearing),
    mut next: impl FnMut(&Pause) -> Result<Option<Vec<f32>>, String>,
) -> Result<String, String> {
    let mut gate = Gate::new();
    while let Some(samples) = next(&Pause::default())? {
        let Some(mut turn) = gate.onset(&samples) else {
            continue;
        };
        let mut stream = engine.start()?;
        loop {
            if turn.fed == 0 || turn.batch.len() >= BATCH {
                let update = turn.feed(&mut stream, said)?;
                if turn.expired(update.decoded_ms) {
                    break;
                }
            }
            let Some(samples) = next(&turn.pause)? else {
                return finish(stream, turn, ends, said);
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
    mut stream: EngineStream<'_>,
    mut turn: Turn<'_>,
    ends: Ends,
    said: &dyn Fn(Hearing),
) -> Result<String, String> {
    let minimum = stream.min_samples().saturating_sub(turn.fed);
    if turn.batch.len() < minimum {
        turn.batch.resize(minimum, 0.0);
    }
    if !turn.batch.is_empty() {
        turn.feed(&mut stream, said)?;
    }
    assert!(turn.fed >= stream.min_samples());
    let text = stream.finalize()?.trim().to_owned();
    if text.is_empty() && ends == Ends::Asked {
        return Err("the speech model made out no words".to_owned());
    }
    Ok(text)
}

fn load_parakeet(model: &SpeechFile) -> Result<ParakeetSession, String> {
    let path = model.0.as_path();
    transcribe_cpp::disable_logging();
    let model = ParakeetModel::load(path).map_err(|error| {
        format!(
            "the speech model cannot be read in, {}: {error}",
            path.display()
        )
    })?;
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(PARAKEET_THREADS);
    let options = SessionOptions {
        n_threads: threads as i32,
        ..SessionOptions::default()
    };
    let session = model.session_with(&options);
    session.map_err(|error| format!("the speech model does not start: {error}"))
}

fn load_tinyasr(files: &TinyAsrFiles) -> Result<tinyasr::Models, String> {
    let asr = gunzip_bounded(files.asr(), TINYASR_MODEL_UNZIPPED_MAX)?;
    let vad = gunzip_bounded(files.vad(), TINYASR_VAD_UNZIPPED_MAX)?;
    assert!(!asr.is_empty(), "gunzipped tinyasr model is non-empty");
    assert!(!vad.is_empty(), "gunzipped tinyasr vad is non-empty");
    let mut models = tinyasr::Models::load(tinyasr::Files {
        asr: &asr,
        vad: &vad,
    })
    .map_err(|error| format!("the speech model cannot be read in: {error}"))?;
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(TINYASR_THREADS);
    assert!((1..=TINYASR_THREADS).contains(&threads));
    models.set_threads(threads);
    Ok(models)
}

fn gunzip_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    assert!(max_bytes > 0);
    let file = File::open(path).map_err(|error| {
        format!(
            "the speech model cannot be read in, {}: {error}",
            path.display()
        )
    })?;
    let metadata = file.metadata().map_err(|error| {
        format!(
            "the speech model cannot be read in, {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "the speech model cannot be read in, {}: not a regular file",
            path.display()
        ));
    }
    let compressed_max = u64::try_from(max_bytes)
        .expect("max_bytes fits in u64")
        .saturating_add(GUNZIP_CHUNK_BYTES as u64);
    if metadata.len() > compressed_max {
        return Err(format!(
            "the speech model cannot be read in, {}: compressed archive exceeds limit of {compressed_max} bytes",
            path.display()
        ));
    }
    gunzip_reader(BufReader::new(file.take(compressed_max)), max_bytes).map_err(|error| {
        format!(
            "the speech model cannot be read in, {}: {error}",
            path.display()
        )
    })
}

fn gunzip_reader(reader: impl Read, max_bytes: usize) -> Result<Vec<u8>, String> {
    assert!(max_bytes > 0);
    let mut decoder = GzDecoder::new(reader);
    let mut out = Vec::new();
    let mut buf = vec![0u8; GUNZIP_CHUNK_BYTES].into_boxed_slice();
    let reads_max = max_bytes
        .saturating_add(GUNZIP_INTERRUPTS_MAX)
        .saturating_add(1);
    let mut interrupts = 0usize;
    let mut eof = false;
    for _ in 0..reads_max {
        let read = match decoder.read(&mut buf) {
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                interrupts += 1;
                if interrupts > GUNZIP_INTERRUPTS_MAX {
                    return Err("damaged gzip archive: interrupted too many times".to_owned());
                }
                continue;
            }
            Err(error) => return Err(format!("damaged gzip archive: {error}")),
        };
        if read == 0 {
            eof = true;
            break;
        }
        if out.len().saturating_add(read) > max_bytes {
            return Err(format!(
                "uncompressed archive exceeds limit of {max_bytes} bytes"
            ));
        }
        out.extend_from_slice(&buf[..read]);
    }
    assert!(eof, "bounded gunzip loop terminates at EOF or errors");
    if out.is_empty() {
        return Err("gzip archive is empty".to_owned());
    }
    assert!(out.len() <= max_bytes);
    Ok(out)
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
        stream: &mut EngineStream<'_>,
        said: &dyn Fn(Hearing),
    ) -> Result<FeedUpdate, String> {
        assert!(
            !self.batch.is_empty(),
            "the speech model is fed no empty batch"
        );
        let update = stream.feed(&self.batch)?;
        self.advance();
        if let Some(words) = &update.words {
            self.pause.heard(words, Instant::now());
            said(Hearing::Words(words.clone()));
        }
        Ok(update)
    }

    fn advance(&mut self) {
        self.fed += self.batch.len();
        self.batch.clear();
        assert!(self.loud_until <= self.fed);
    }

    fn expired(&self, decoded_ms: i64) -> bool {
        assert!(self.batch.is_empty(), "expiry follows a complete feed");
        let loud_until_ms = self.loud_until.div_ceil(mic::RATE as usize / 1000);
        self.pause.changed.is_none()
            && decoded_ms >= loud_until_ms as i64 + PAUSE.as_millis() as i64
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn tone(amplitude: f32, seconds: f32) -> Vec<f32> {
        let count = (mic::RATE as f32 * seconds) as usize;
        (0..count)
            .map(|at| amplitude * (at as f32 * 0.05).sin())
            .collect()
    }

    fn word(text: &str, join: bool) -> tinyasr::Word {
        tinyasr::Word {
            text: text.to_owned(),
            start: 0.0,
            end: 0.1,
            join,
        }
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(bytes).expect("gzip write succeeds");
        encoder.finish().expect("gzip finish succeeds")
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
    fn tinyasr_files_rejects_empty_or_duplicate_paths() {
        assert!(TinyAsrFiles::new(PathBuf::new(), PathBuf::from("vad.onnx.gz")).is_err());
        assert!(TinyAsrFiles::new(PathBuf::from("asr.tzf.gz"), PathBuf::new()).is_err());
        assert!(TinyAsrFiles::new(PathBuf::from("same.gz"), PathBuf::from("same.gz")).is_err());
        assert!(
            TinyAsrFiles::new(PathBuf::from("asr.tzf.gz"), PathBuf::from("vad.onnx.gz")).is_ok()
        );
    }

    #[test]
    fn tinyasr_transcript_combines_commit_partial_replace_and_join_words() {
        let mut transcript = TinyAsrTranscript::default();
        assert_eq!(transcript.text(), "");
        assert_eq!(
            transcript.apply(vec![tinyasr::Event::Eou { at: 0.5, p: 0.2 }]),
            None
        );

        let shown = transcript.apply(vec![tinyasr::Event::Partial {
            open: vec![word("Hel", false), word("lo", true)],
            tail: vec![word("wor", false), word("ld", true)],
        }]);
        assert_eq!(shown.as_deref(), Some("Hello world"));

        assert_eq!(
            transcript.apply(vec![tinyasr::Event::Partial {
                open: vec![word("Hello", false)],
                tail: vec![word("world", false)],
            }]),
            None
        );

        let shown = transcript.apply(vec![
            tinyasr::Event::Commit(vec![word("Hello,", false)]),
            tinyasr::Event::Partial {
                open: vec![word("how", false), word("are", false)],
                tail: vec![word("you", false)],
            },
        ]);
        assert_eq!(shown.as_deref(), Some("Hello, how are you"));

        let shown = transcript.apply(vec![
            tinyasr::Event::Commit(vec![
                word("how", false),
                word("are", false),
                word("you?", false),
            ]),
            tinyasr::Event::Partial {
                open: Vec::new(),
                tail: Vec::new(),
            },
        ]);
        assert_eq!(shown.as_deref(), Some("Hello, how are you?"));

        let shown = transcript.apply(vec![tinyasr::Event::Replace(vec![
            word("Hello,", false),
            word("how", false),
            word("are", false),
            word("you", false),
            word("?", true),
        ])]);
        assert_eq!(shown, None);
        assert_eq!(transcript.text(), "Hello, how are you?");

        let shown = transcript.apply(vec![tinyasr::Event::Partial {
            open: vec![word("Next", false)],
            tail: vec![word("!", true)],
        }]);
        assert_eq!(shown.as_deref(), Some("Hello, how are you? Next!"));

        let shown = transcript.apply(vec![tinyasr::Event::Replace(vec![
            word("Replaced", false),
            word("text.", false),
        ])]);
        assert_eq!(shown.as_deref(), Some("Replaced text. Next!"));

        let shown = transcript.apply(vec![tinyasr::Event::Partial {
            open: Vec::new(),
            tail: Vec::new(),
        }]);
        assert_eq!(shown.as_deref(), Some("Replaced text."));
    }

    #[test]
    fn gunzip_rejects_damaged_empty_and_oversized_archives() {
        let payload = b"hello tinyasr bytes";
        let compressed = gzip(payload);
        assert_eq!(
            gunzip_reader(compressed.as_slice(), payload.len()).unwrap(),
            payload
        );

        let oversized = gunzip_reader(compressed.as_slice(), payload.len() - 1).unwrap_err();
        assert!(oversized.contains("exceeds limit"), "{oversized}");

        let damaged = gunzip_reader(&b"not a gzip stream"[..], 1024).unwrap_err();
        assert!(damaged.contains("damaged gzip"), "{damaged}");

        let truncated = gunzip_reader(&compressed[..compressed.len() / 2], 1024).unwrap_err();
        assert!(truncated.contains("damaged gzip"), "{truncated}");

        let empty = gunzip_reader(gzip(b"").as_slice(), 1024).unwrap_err();
        assert!(empty.contains("empty"), "{empty}");
    }

    #[test]
    fn gunzip_retries_interrupted_reads_within_bound() {
        struct InterruptingReader<'a> {
            bytes: &'a [u8],
            position: usize,
            interrupts_left: usize,
        }

        impl Read for InterruptingReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.position >= 10 && self.interrupts_left > 0 {
                    self.interrupts_left -= 1;
                    return Err(std::io::Error::from(ErrorKind::Interrupted));
                }
                let remaining = &self.bytes[self.position..];
                if remaining.is_empty() {
                    return Ok(0);
                }
                let step = if self.position < 10 {
                    (10 - self.position).min(buf.len())
                } else {
                    remaining.len().min(buf.len())
                };
                buf[..step].copy_from_slice(&remaining[..step]);
                self.position += step;
                Ok(step)
            }
        }

        let payload = b"tinyasr interrupted recovery";
        let compressed = gzip(payload);
        let recovered = gunzip_reader(
            InterruptingReader {
                bytes: &compressed,
                position: 0,
                interrupts_left: 3,
            },
            payload.len(),
        )
        .expect("bounded interrupts recover");
        assert_eq!(recovered, payload);

        let too_many = gunzip_reader(
            InterruptingReader {
                bytes: &compressed,
                position: 0,
                interrupts_left: GUNZIP_INTERRUPTS_MAX + 1,
            },
            payload.len(),
        )
        .unwrap_err();
        assert!(
            too_many.contains("interrupted too many times"),
            "{too_many}"
        );
    }

    #[test]
    fn loading_damaged_or_oversized_tinyasr_files_returns_error_not_panic() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        struct TempDir(PathBuf);

        impl TempDir {
            fn new() -> Self {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("lune-tinyasr-bad-gz-{}-{id}", std::process::id()));
                std::fs::create_dir_all(&path).expect("temp dir");
                Self(path)
            }

            fn path(&self) -> &Path {
                self.0.as_path()
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let temp = TempDir::new();
        let asr_path = temp.path().join("asr.tzf.gz");
        let vad_path = temp.path().join("vad.onnx.gz");

        std::fs::write(&asr_path, b"corrupt gzip bytes").expect("write corrupt asr");
        std::fs::write(&vad_path, gzip(b"small")).expect("write vad");
        let files = TinyAsrFiles::new(asr_path.clone(), vad_path.clone()).expect("distinct paths");
        let error = load_tinyasr(&files).err().expect("corrupt gzip fails");
        assert!(error.contains("cannot be read in"), "{error}");

        std::fs::write(&asr_path, gzip(b"not a tzf model")).expect("write corrupt tzf");
        std::fs::write(&vad_path, gzip(b"not an onnx model")).expect("write corrupt onnx");
        let error = load_tinyasr(&files).err().expect("corrupt tzf fails");
        assert!(error.contains("cannot be read in"), "{error}");

        let oversized_vad = vec![0u8; TINYASR_VAD_UNZIPPED_MAX + 1];
        std::fs::write(&asr_path, gzip(b"small")).expect("write small asr");
        std::fs::write(&vad_path, gzip(&oversized_vad)).expect("write oversized vad");
        let error = load_tinyasr(&files).err().expect("oversized vad fails");
        assert!(error.contains("exceeds limit"), "{error}");

        let directory_error = gunzip_bounded(temp.path(), 1024).unwrap_err();
        assert!(
            directory_error.contains("not a regular file"),
            "{directory_error}"
        );

        let oversized_compressed = temp.path().join("huge.gz");
        std::fs::write(&oversized_compressed, vec![0u8; GUNZIP_CHUNK_BYTES + 17])
            .expect("write oversized compressed");
        let compressed_error = gunzip_bounded(&oversized_compressed, 16).unwrap_err();
        assert!(
            compressed_error.contains("compressed archive exceeds limit"),
            "{compressed_error}"
        );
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
        assert!(turn.expired(2080));
        let reopened = gate.onset(last).unwrap();
        assert_eq!(reopened.batch.len(), PREROLL + last.len());
        assert_eq!(&reopened.batch[PREROLL - first.len()..], word.as_slice());
    }

    #[test]
    fn short_speech_waits_for_words_buffered_past_the_first_decode() {
        let mut gate = Gate::new();
        let mut turn = gate.onset(&tone(0.1, 0.1)).unwrap();
        turn.advance();
        assert!(!turn.expired(0));
        turn.push(&vec![0.0; 2 * mic::RATE as usize]);
        turn.advance();
        assert!(!turn.expired(1040));
        turn.push(&vec![0.0; 11 * BATCH]);
        turn.advance();
        turn.pause.heard("stop", Instant::now());
        assert!(!turn.expired(2080));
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
        let mut decoded_ms = 2040;
        assert!(!turn.expired(decoded_ms));
        let lead = vec![0.001; 15 * BATCH];
        turn.push(&lead);
        turn.advance();
        decoded_ms += PAUSE.as_millis() as i64 - 1;
        assert!(!turn.expired(decoded_ms));
        decoded_ms += 1;
        assert!(turn.expired(decoded_ms));
        let onset = tone(0.1, 0.1);
        let turn = gate.onset(&onset).unwrap();
        assert_eq!(&turn.batch[..PREROLL], &lead[lead.len() - PREROLL..]);
        assert_eq!(&turn.batch[PREROLL..], onset.as_slice());
    }
}

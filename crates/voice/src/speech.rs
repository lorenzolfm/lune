use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use transcribe_cpp::{Model, RunOptions, Session, SessionOptions, Stream, StreamOptions};

use crate::echo::Echo;
use crate::mic::{self, Mic};
use crate::over::{self, Mode, Over, PreRoll};

const TAIL: Duration = Duration::from_millis(200);

const LONGEST: Duration = Duration::from_mins(5);

const LOOK: Duration = Duration::from_millis(20);

const BATCH: usize = mic::RATE as usize / 10;

const LEVEL: Duration = Duration::from_millis(50);

const SHORTEST: usize = mic::RATE as usize * 3 / 2;

const STRETCH: usize = mic::RATE as usize * 3 / 100;

const QUIET: f32 = 1e-5;

const PAUSE: Duration = Duration::from_millis(1500);

const UNSPOKEN: Duration = Duration::from_secs(30);

const _: () = assert!(PAUSE.as_millis() > TAIL.as_millis());
const _: () = assert!(UNSPOKEN.as_secs() < LONGEST.as_secs());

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
    let (mic, aec) = Mic::open_for(sender, echo, ends == Ends::Over)?;
    let session = if let Some(session) = loaded {
        session
    } else {
        said(Hearing::Loading);
        loaded.insert(load(model)?)
    };
    let mut stream = session
        .stream(&RunOptions::default(), &StreamOptions::default())
        .map_err(|error| format!("the speech model does not start: {error}"))?;
    said(Hearing::Listening);
    let mut started = Instant::now();
    let (mut loudest, mut batch, mut fed) = (Loudest::default(), Vec::new(), 0);
    let mut leveled: Option<Instant> = None;
    let mut off: Option<Instant> = None;
    let mut pause = Pause::default();
    let mut taking = ends != Ends::Over;
    let mut over = (ends == Ends::Over).then(|| {
        let mode = if aec {
            Mode::EchoCancelled
        } else {
            Mode::Fallback
        };
        (Over::new(mode), PreRoll::new(over::PREROLL))
    });
    loop {
        match stop.try_recv() {
            Ok(()) => {
                if !taking {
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
            || (taking && pause.over(ends, started, now))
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
        if !taking {
            if let Some((detector, preroll)) = &mut over {
                preroll.push(&samples);
                if detector.hear(&samples, echo.recent_playback_rms()) {
                    taking = true;
                    started = now;
                    said(Hearing::CutIn);
                    let kept = preroll.take_recent(detector.onset_samples());
                    loudest.hear(&kept);
                    batch.extend(kept);
                    if batch.len() >= BATCH {
                        fed += batch.len();
                        if let Some(words) = feed(&mut stream, &batch)? {
                            pause.heard(&words, now);
                            said(Hearing::Words(words));
                        }
                        batch.clear();
                    }
                }
            }
            continue;
        }
        loudest.hear(&samples);
        batch.extend(samples);
        if batch.len() >= BATCH {
            fed += batch.len();
            if let Some(words) = feed(&mut stream, &batch)? {
                pause.heard(&words, now);
                said(Hearing::Words(words));
            }
            batch.clear();
        }
    }
    drop(mic);
    if !taking {
        return Ok(String::new());
    }
    for samples in heard.try_iter().flatten() {
        loudest.hear(&samples);
        batch.extend(samples);
    }
    if !loudest.heard() {
        return match ends {
            Ends::Asked => Err(UNHEARD.to_owned()),
            Ends::Paused | Ends::Over => Ok(String::new()),
        };
    }
    batch.resize(
        batch.len() + SHORTEST.saturating_sub(fed + batch.len()),
        0.0,
    );
    if !batch.is_empty()
        && let Some(words) = feed(&mut stream, &batch)?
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
    fn hear(&mut self, samples: &[f32]) {
        for sample in samples {
            self.sum += sample * sample;
            self.summed += 1;
            if self.summed == STRETCH {
                self.most = self.most.max(self.sum / STRETCH as f32);
                (self.sum, self.summed) = (0.0, 0);
            }
        }
    }

    fn heard(&self) -> bool {
        self.most >= QUIET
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
}

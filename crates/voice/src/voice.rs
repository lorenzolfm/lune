use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use libsonic::SonicStream;
use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, Synth};
use xn::threadpool::{PoolConfig, start_pool_with};

use crate::echo::Echo;
use crate::speaker::{Quiet, Speaker};

const THREADS: usize = 2;

const _: () = assert!(THREADS >= 2);

const BLOCKS_PER_SECOND: u32 = 50;

const AHEAD: Duration = Duration::from_millis(60);

const TAIL: Duration = Duration::from_millis(200);

const SEGMENT_CHARS_MAX: usize = 120;

const CLOSING_DELIMITERS: [char; 6] = ['"', '\'', ')', ']', '”', '’'];

const SENTENCE_STOPS: [char; 3] = ['.', '!', '?'];

const CLAUSE_STOPS: [char; 5] = [';', ':', ',', '—', '–'];

const _: () = assert!(SEGMENT_CHARS_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceFiles {
    config: PathBuf,
    tokenizer: PathBuf,
    voice: PathBuf,
    weights: PathBuf,
}

impl VoiceFiles {
    pub fn new(
        config: PathBuf,
        tokenizer: PathBuf,
        voice: PathBuf,
        weights: PathBuf,
    ) -> Result<Self, String> {
        let paths = [&config, &tokenizer, &voice, &weights];
        if paths.iter().any(|path| path.as_os_str().is_empty()) {
            return Err("a voice model path is empty".to_owned());
        }
        for (index, first) in paths.iter().enumerate() {
            if paths[index + 1..].contains(first) {
                return Err("voice model files must be distinct".to_owned());
            }
        }
        Ok(Self {
            config,
            tokenizer,
            voice,
            weights,
        })
    }
}

pub struct Mouth {
    files: VoiceFiles,
    loaded: Option<Synth>,
    echo: Echo,
}

impl Mouth {
    #[must_use]
    pub fn new(files: VoiceFiles, echo: Echo) -> Self {
        Self {
            files,
            loaded: None,
            echo,
        }
    }

    pub fn read(
        &mut self,
        text: &str,
        quiet: &Quiet,
        speed: impl Fn() -> f32,
        speaking: impl FnMut(&str),
    ) -> Result<(), String> {
        read(
            &self.files,
            &mut self.loaded,
            &self.echo,
            text,
            quiet,
            speed,
            speaking,
        )
    }
}

fn read(
    model: &VoiceFiles,
    loaded: &mut Option<Synth>,
    echo: &Echo,
    text: &str,
    quiet: &Quiet,
    speed: impl Fn() -> f32,
    mut speaking: impl FnMut(&str),
) -> Result<(), String> {
    if quiet.cut.load(Ordering::Relaxed) {
        return Ok(());
    }
    let segments = segments(text);
    if segments.is_empty() {
        return Ok(());
    }
    let synth = if let Some(synth) = loaded {
        synth
    } else {
        loaded.insert(load(model)?)
    };
    let failed = |error: ptts::Error| format!("the voice failed: {error}");
    let rate = synth.sample_rate();
    let mut tempo = Tempo::new(rate)?;
    if !quiet.ready() {
        return Ok(());
    }
    let mut speaker = Speaker::open(rate, quiet.clone(), echo)?;
    for segment in segments {
        if quiet.cut.load(Ordering::Relaxed) || !quiet.ready() {
            return Ok(());
        }
        if !speaker.wait(AHEAD)? {
            return Ok(());
        }
        speaking(segment);
        for samples in synth.stream(segment).map_err(failed)? {
            for block in samples
                .map_err(failed)?
                .chunks((rate / BLOCKS_PER_SECOND) as usize)
            {
                if !speaker.wait(AHEAD)? {
                    return Ok(());
                }
                if !tempo.push(block, speed(), |pcm| speaker.play(pcm))? {
                    return Ok(());
                }
            }
        }
    }
    if speaker.play(&tempo.finish())? && speaker.wait(Duration::ZERO)? {
        thread::sleep(TAIL);
    }
    Ok(())
}

fn segments(text: &str) -> Vec<&str> {
    segments_within(text, SEGMENT_CHARS_MAX)
}

fn segments_within(text: &str, max_chars: usize) -> Vec<&str> {
    assert!(max_chars > 0);
    let mut out = Vec::new();
    for line in text.lines() {
        let mut start = None;
        let mut chars = line.char_indices().peekable();
        while let Some((index, ch)) = chars.next() {
            if ch.is_whitespace() {
                continue;
            }
            let seg_start = *start.get_or_insert(index);
            let mut end = index + ch.len_utf8();
            if SENTENCE_STOPS.contains(&ch) {
                while let Some(&(next_index, next_ch)) = chars.peek() {
                    if SENTENCE_STOPS.contains(&next_ch) || CLOSING_DELIMITERS.contains(&next_ch) {
                        end = next_index + next_ch.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                let boundary = chars
                    .peek()
                    .is_none_or(|&(_, next_ch)| next_ch.is_whitespace());
                if boundary {
                    let piece = line[seg_start..end].trim();
                    if !piece.is_empty() {
                        split_long_segment(piece, max_chars, &mut out);
                    }
                    start = None;
                }
            }
        }
        if let Some(seg_start) = start {
            let piece = line[seg_start..].trim();
            if !piece.is_empty() {
                split_long_segment(piece, max_chars, &mut out);
            }
        }
    }
    out
}

fn split_long_segment<'a>(mut rest: &'a str, max_chars: usize, out: &mut Vec<&'a str>) {
    while !rest.is_empty() {
        if rest.chars().count() <= max_chars {
            out.push(rest);
            return;
        }
        let limit = rest
            .char_indices()
            .nth(max_chars)
            .map_or(rest.len(), |(index, _)| index);
        let mut clause_split = None;
        let mut word_split = None;
        let mut chars = rest.char_indices().peekable();
        while let Some((index, ch)) = chars.next() {
            if index >= limit {
                break;
            }
            if ch.is_whitespace() {
                continue;
            }
            let end = index + ch.len_utf8();
            let next_is_space = chars
                .peek()
                .is_none_or(|&(_, next_ch)| next_ch.is_whitespace());
            if next_is_space && end <= limit {
                word_split = Some(end);
                let trimmed = rest[..end].trim_end_matches(CLOSING_DELIMITERS);
                if trimmed.ends_with(CLAUSE_STOPS) {
                    clause_split = Some(end);
                }
            }
        }
        let split = clause_split
            .or(word_split)
            .unwrap_or_else(|| rest.find(char::is_whitespace).unwrap_or(rest.len()));
        let piece = rest[..split].trim();
        if !piece.is_empty() {
            out.push(piece);
        }
        rest = rest[split..].trim_start();
    }
}

struct Tempo {
    stream: SonicStream,
    started: bool,
}

impl Tempo {
    fn new(rate: u32) -> Result<Self, String> {
        let stream = SonicStream::new(rate, 1).map_err(|error| error.to_string())?;
        assert!(rate >= BLOCKS_PER_SECOND);
        Ok(Self {
            stream,
            started: false,
        })
    }

    fn push<R>(&mut self, samples: &[f32], speed: f32, play: impl FnOnce(&[f32]) -> R) -> R {
        assert!(speed.is_finite());
        assert!(speed > 0.0);
        if !self.started && (speed - 1.0).abs() < f32::EPSILON {
            return play(samples);
        }
        self.started = true;
        self.stream.set_speed(speed);
        self.stream.write_f32(samples);
        play(&self.stream.read_f32(self.stream.available_frames()))
    }

    fn finish(mut self) -> Vec<f32> {
        self.stream.flush();
        self.stream.read_f32(self.stream.available_frames())
    }
}

fn load(model: &VoiceFiles) -> Result<Synth, String> {
    start_pool_with(
        PoolConfig {
            workers: THREADS - 1,
            spin_budget: None,
        },
        |worker| {
            thread::spawn(worker);
        },
    );
    let unread = |error: ptts::Error| format!("the voice cannot be read in: {error}");
    let config = read_config(&model.config).map_err(unread)?;
    let synth = Synth::builder(config, &model.weights, Lang::En)
        .device(DeviceKind::Cpu)
        .quant(Quant::Q80)
        .tokenizer_file(&model.tokenizer)
        .add_voice("default", &model.voice)
        .build();
    synth.map_err(unread)
}

#[cfg(test)]
pub(crate) fn at_speed(input: &[f32], rate: u32, speed: f32) -> Vec<f32> {
    let mut tempo = Tempo::new(rate).expect("a supported sample rate");
    let mut output = Vec::new();
    for block in input.chunks((rate / BLOCKS_PER_SECOND) as usize) {
        tempo.push(block, speed, |pcm| output.extend_from_slice(pcm));
    }
    output.extend(tempo.finish());
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 24_000;

    fn tone() -> Vec<f32> {
        (0..RATE)
            .map(|i| (std::f32::consts::TAU * 200.0 * i as f32 / RATE as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn every_speed_changes_duration_and_keeps_pitch() {
        let input = tone();
        for quarters in 3..=8 {
            let speed = quarters as f32 / 4.0;
            let output = at_speed(&input, RATE, speed);
            if quarters == 4 {
                assert_eq!(output, input);
            }
            let expected = (RATE as f32 / speed) as usize;
            assert!(
                output.len().abs_diff(expected) < 480,
                "{speed}x: {} samples",
                output.len()
            );
            let crossings = output
                .windows(2)
                .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
                .count();
            let hz = crossings as f32 * RATE as f32 / output.len() as f32;
            assert!((hz - 200.0).abs() < 5.0, "{speed}x: {hz} Hz");
        }
    }

    #[test]
    fn changing_speed_takes_effect_in_the_same_stream() {
        let input = tone();
        let mut tempo = Tempo::new(RATE).unwrap();
        for speed in [1.0, 2.0, 0.75, 1.25, 1.0] {
            let mut played = 0;
            for block in input.chunks((RATE / BLOCKS_PER_SECOND) as usize) {
                tempo.push(block, speed, |pcm| played += pcm.len());
            }
            let expected = (RATE as f32 / speed) as usize;
            assert!(
                played.abs_diff(expected) < 1_200,
                "{speed}x: {played} samples"
            );
        }
    }

    fn sample_files() -> VoiceFiles {
        VoiceFiles::new(
            PathBuf::from("config.json"),
            PathBuf::from("tokenizer.json"),
            PathBuf::from("voice.safetensors"),
            PathBuf::from("model.gguf"),
        )
        .expect("valid voice files")
    }

    #[test]
    fn cut_returns_early_without_loading_the_model() {
        let mut mouth = Mouth::new(sample_files(), Echo::new());
        let quiet = Quiet::default();
        quiet.cut.store(true, Ordering::Relaxed);
        let mut spoken = Vec::new();
        assert_eq!(
            mouth.read(
                "hello",
                &quiet,
                || 1.0,
                |segment| {
                    spoken.push(segment.to_owned());
                }
            ),
            Ok(())
        );
        assert_eq!(spoken, Vec::<String>::new());
    }

    #[test]
    fn segments_splits_sentences_and_preserves_inline_dots() {
        let text = "First sentence. Second sentence! Third question? It took 1.5 hours to read lune.log. She said \"really?\" Yes.";
        assert_eq!(
            segments(text),
            vec![
                "First sentence.",
                "Second sentence!",
                "Third question?",
                "It took 1.5 hours to read lune.log.",
                "She said \"really?\"",
                "Yes.",
            ]
        );
        assert_eq!(segments("One\nTwo\n\nThree"), vec!["One", "Two", "Three"]);
        assert_eq!(segments("   \n\t  "), Vec::<&str>::new());
    }

    #[test]
    fn segments_splits_long_sentences_on_clauses_then_words() {
        let clause_text = "First clause has several words, second clause continues on; third clause wraps up the thought";
        assert_eq!(
            segments_within(clause_text, 40),
            vec![
                "First clause has several words,",
                "second clause continues on;",
                "third clause wraps up the thought",
            ]
        );

        let unpunctuated = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let chunks = segments_within(unpunctuated, 20);
        assert!(chunks.len() >= 3);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 20));
        assert_eq!(chunks.join(" "), unpunctuated);
    }

    #[test]
    fn segments_handles_overlong_words_and_multibyte_chars() {
        let long_word = "a".repeat(SEGMENT_CHARS_MAX + 25);
        assert_eq!(segments(&long_word), vec![long_word.as_str()]);

        let utf8 = "café ".repeat(30);
        let chunks = segments_within(utf8.trim(), 24);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 24));
        assert_eq!(chunks.join(" "), utf8.trim());
    }

    #[test]
    fn voice_files_rejects_an_empty_path() {
        let err = VoiceFiles::new(
            PathBuf::from("config.json"),
            PathBuf::from("tokenizer.json"),
            PathBuf::from("voice.safetensors"),
            PathBuf::new(),
        )
        .unwrap_err();
        assert_eq!(err, "a voice model path is empty");
    }

    #[test]
    fn voice_files_rejects_duplicate_paths() {
        let err = VoiceFiles::new(
            PathBuf::from("config.json"),
            PathBuf::from("config.json"),
            PathBuf::from("voice.safetensors"),
            PathBuf::from("model.gguf"),
        )
        .unwrap_err();
        assert_eq!(err, "voice model files must be distinct");
    }
}

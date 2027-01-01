use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use libsonic::SonicStream;
use ptts::checkpoint::read_config;
use ptts::preprocess::{Lang, Normalize};
use ptts::synth::{DeviceKind, Quant, Synth};
use xn::threadpool::{PoolConfig, start_pool_with};

use crate::echo::Echo;
use crate::speaker::{Quiet, Speaker};

const THREADS: usize = 2;

const _: () = assert!(THREADS >= 2);

const BLOCKS_PER_SECOND: u32 = 50;

const AHEAD: Duration = Duration::from_millis(60);

const TAIL: Duration = Duration::from_millis(200);

const SEGMENT_CHARS_TARGET: usize = 120;

const CLOSING_DELIMITERS: [char; 6] = ['"', '\'', ')', ']', '”', '’'];

const SENTENCE_STOPS: [char; 3] = ['.', '!', '?'];

const CLAUSE_STOPS: [char; 5] = [';', ':', ',', '—', '–'];

const _: () = assert!(SEGMENT_CHARS_TARGET > 0);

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
    let mut prompts = prompts(text).peekable();
    if prompts.peek().is_none() {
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
    for (segment, prompt) in prompts {
        if !speaker.wait(AHEAD)? {
            return Ok(());
        }
        let mut pending = Some(|| speaking(segment));
        for samples in synth.stream(&prompt).map_err(failed)? {
            for block in samples
                .map_err(failed)?
                .chunks((rate / BLOCKS_PER_SECOND) as usize)
            {
                if !speaker.wait(AHEAD)? {
                    return Ok(());
                }
                if !tempo.push(block, speed(), |pcm| {
                    play_block(pcm, &mut pending, |samples| speaker.play(samples))
                })? {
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

fn play_block(
    samples: &[f32],
    pending: &mut Option<impl FnOnce()>,
    play: impl FnOnce(&[f32]) -> Result<bool, String>,
) -> Result<bool, String> {
    if samples.is_empty() {
        return Ok(true);
    }
    if !play(samples)? {
        return Ok(false);
    }
    if let Some(speaking) = pending.take() {
        speaking();
    }
    Ok(true)
}

fn prompts(text: &str) -> impl Iterator<Item = (&str, String)> {
    let normalize = Normalize::for_lang(Lang::En);
    segments_within(text, SEGMENT_CHARS_TARGET).filter_map(move |segment| {
        let prompt = normalize.apply(segment);
        (!prompt.trim().is_empty()).then(|| (segment, prompt.into_owned()))
    })
}

fn segments_within(mut text: &str, target_chars: usize) -> impl Iterator<Item = &str> {
    assert!(target_chars > 0);
    std::iter::from_fn(move || {
        text = text.trim_start();
        if text.is_empty() {
            return None;
        }
        let end = segment_end(text, target_chars);
        assert!(end > 0);
        let (segment, rest) = text.split_at(end);
        assert!(rest.is_empty() || rest.starts_with(char::is_whitespace));
        text = rest;
        Some(segment)
    })
}

fn segment_end(text: &str, target_chars: usize) -> usize {
    assert_ne!(text, "");
    assert!(!text.starts_with(char::is_whitespace));
    let mut offset = 0;
    let mut chars = 0;
    let mut word_end = 0;
    let mut clause_end = None;
    for part in text.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        if !word.is_empty() {
            chars += word.chars().count();
            if chars > target_chars && word_end > 0 {
                return clause_end.unwrap_or(word_end);
            }
            word_end = offset + word.len();
            let bare = word.trim_end_matches(CLOSING_DELIMITERS);
            if chars > target_chars || bare.ends_with(SENTENCE_STOPS) {
                return word_end;
            }
            if bare.ends_with(CLAUSE_STOPS) {
                clause_end = Some(word_end);
            }
        }
        if part.ends_with('\n') {
            return word_end;
        }
        offset += part.len();
        chars += 1;
    }
    word_end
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
    let synth = Synth::builder(config, &model.weights, Normalize::OFF)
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

    fn segments(text: &str) -> Vec<&str> {
        segments_within(text, SEGMENT_CHARS_TARGET).collect()
    }

    #[test]
    fn only_the_first_accepted_audio_block_announces_a_segment() {
        let calls = std::cell::Cell::new(0);
        let mut pending = Some(|| calls.set(calls.get() + 1));
        let block = &[0.5; 16];
        assert!(play_block(&[], &mut pending, |_| panic!("no audio")).unwrap());
        assert!(!play_block(block, &mut pending, |_| Ok(false)).unwrap());
        let failed = Err("speaker failed".to_owned());
        assert_eq!(play_block(block, &mut pending, |_| failed.clone()), failed);
        assert_eq!(calls.get(), 0);
        assert!(
            play_block(block, &mut pending, |samples| {
                assert_eq!(samples, block);
                assert_eq!(calls.get(), 0);
                Ok(true)
            })
            .unwrap()
        );
        assert_eq!(calls.get(), 1);
        assert!(play_block(block, &mut pending, |_| Ok(true)).unwrap());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn silent_segments_do_not_interrupt_the_reading() {
        let text = "First.\n—\n[]\nNext.";
        let spoken: Vec<_> = prompts(text).map(|(segment, _)| segment).collect();
        assert_eq!(spoken, ["First.", "Next."]);
        let mut mouth = Mouth::new(sample_files(), Echo::new());
        assert_eq!(
            mouth.read("  \n—\n[]", &Quiet::default(), || 1.0, |_| panic!("silent")),
            Ok(())
        );
        assert!(mouth.loaded.is_none());
    }

    #[test]
    fn splitting_a_long_reading_needs_no_segment_buffer() {
        let text = "one two three four ".repeat(4096);
        let (count, allocations) = crate::count_allocations(|| {
            segments_within(&text, 18)
                .inspect(|part| {
                    assert_eq!(*part, "one two three four");
                })
                .count()
        });
        assert_eq!(count, 4096);
        assert_eq!(allocations, 0);
    }

    #[test]
    fn segment_boundaries_count_unicode_spaces_and_keep_attached_punctuation() {
        let text = "  é,\u{2003}abc d\r\n“Why?!”   end.  ";
        let parts: Vec<_> = segments_within(text, 6).collect();
        assert_eq!(parts, ["é,", "abc d", "“Why?!”", "end."]);
        assert_eq!(
            segments("first  \r\n   second!\tlast"),
            ["first", "second!", "last"]
        );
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
            segments_within(clause_text, 40).collect::<Vec<_>>(),
            vec![
                "First clause has several words,",
                "second clause continues on;",
                "third clause wraps up the thought",
            ]
        );

        let unpunctuated = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let chunks: Vec<_> = segments_within(unpunctuated, 20).collect();
        assert!(chunks.len() >= 3);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 20));
        assert_eq!(chunks.join(" "), unpunctuated);
    }

    #[test]
    fn segments_handles_overlong_words_and_multibyte_chars() {
        let long_word = "a".repeat(SEGMENT_CHARS_TARGET + 25);
        assert_eq!(segments(&long_word), vec![long_word.as_str()]);

        let utf8 = "café ".repeat(30);
        let chunks: Vec<_> = segments_within(utf8.trim(), 24).collect();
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

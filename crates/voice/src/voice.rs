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
    ) -> Result<(), String> {
        read(
            &self.files,
            &mut self.loaded,
            &self.echo,
            text,
            quiet,
            speed,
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
) -> Result<(), String> {
    if quiet.cut.load(Ordering::Relaxed) {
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
    for samples in synth.stream(text).map_err(failed)? {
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
    if speaker.play(&tempo.finish())? && speaker.wait(Duration::ZERO)? {
        thread::sleep(TAIL);
    }
    Ok(())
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
        assert_eq!(mouth.read("hello", &quiet, || 1.0), Ok(()));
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

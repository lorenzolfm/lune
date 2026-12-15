use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, Synth};
use xn::threadpool::{PoolConfig, start_pool_with};

use crate::echo::Echo;
use crate::speaker::{Quiet, Speaker};

const THREADS: usize = 2;

const _: () = assert!(THREADS >= 2);

const AHEAD: Duration = Duration::from_secs(2);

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

    pub fn read(&mut self, text: &str, quiet: &Quiet) -> Result<(), String> {
        read(&self.files, &mut self.loaded, &self.echo, text, quiet)
    }
}

fn read(
    model: &VoiceFiles,
    loaded: &mut Option<Synth>,
    echo: &Echo,
    text: &str,
    quiet: &Quiet,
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
    let mut speaker = Speaker::open(synth.sample_rate(), quiet.clone(), echo)?;
    for samples in synth.stream(text).map_err(failed)? {
        speaker.play(&samples.map_err(failed)?);
        if !speaker.wait(AHEAD)? {
            return Ok(());
        }
    }
    if speaker.wait(Duration::ZERO)? {
        thread::sleep(TAIL);
    }
    Ok(())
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
mod tests {
    use super::*;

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
        assert_eq!(mouth.read("hello", &quiet), Ok(()));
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

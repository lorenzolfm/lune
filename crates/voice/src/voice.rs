use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, Synth};
use xn::threadpool::{PoolConfig, start_pool_with};

use crate::speaker::{Quiet, Speaker};

const THREADS: usize = 2;

const _: () = assert!(THREADS >= 2);

const AHEAD: Duration = Duration::from_secs(2);

const TAIL: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceFiles {
    pub config: PathBuf,
    pub tokenizer: PathBuf,
    pub voice: PathBuf,
    pub weights: PathBuf,
}

#[derive(Default)]
pub struct Mouth {
    loaded: Option<(VoiceFiles, Synth)>,
}

impl Mouth {
    pub fn read(&mut self, model: &VoiceFiles, text: &str, quiet: &Quiet) -> Result<(), String> {
        read(&mut self.loaded, model, text, quiet)
    }
}

fn assert_valid_files(files: &VoiceFiles) {
    let paths = [
        &files.config,
        &files.tokenizer,
        &files.voice,
        &files.weights,
    ];
    for path in paths {
        assert!(!path.as_os_str().is_empty(), "a voice model path is empty");
    }
    for (index, first) in paths.iter().enumerate() {
        for second in &paths[index + 1..] {
            assert_ne!(first, second, "voice model files must be distinct");
        }
    }
}

fn read(
    loaded: &mut Option<(VoiceFiles, Synth)>,
    model: &VoiceFiles,
    text: &str,
    quiet: &Quiet,
) -> Result<(), String> {
    assert_valid_files(model);
    if let Some((files, _)) = loaded {
        assert_eq!(&*files, model, "the voice model changed once loaded");
    }
    if quiet.cut.load(Ordering::Relaxed) {
        return Ok(());
    }
    let synth = if let Some((_, synth)) = loaded {
        synth
    } else {
        &mut loaded.insert((model.clone(), load(model)?)).1
    };
    let failed = |error: ptts::Error| format!("the voice failed: {error}");
    let mut speaker = Speaker::open(synth.sample_rate(), quiet.clone())?;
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
    assert_valid_files(model);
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
        VoiceFiles {
            config: PathBuf::from("config.json"),
            tokenizer: PathBuf::from("tokenizer.json"),
            voice: PathBuf::from("voice.safetensors"),
            weights: PathBuf::from("model.gguf"),
        }
    }

    #[test]
    fn valid_files_pass_the_precondition_and_cut_returns_early() {
        let mut mouth = Mouth::default();
        let quiet = Quiet::default();
        quiet.cut.store(true, Ordering::Relaxed);
        assert_eq!(mouth.read(&sample_files(), "hello", &quiet), Ok(()));
    }

    #[test]
    #[should_panic(expected = "a voice model path is empty")]
    fn empty_file_path_panics_before_cut_returns_early() {
        let mut mouth = Mouth::default();
        let quiet = Quiet::default();
        quiet.cut.store(true, Ordering::Relaxed);
        let mut files = sample_files();
        files.weights = PathBuf::new();
        let _ = mouth.read(&files, "hello", &quiet);
    }

    #[test]
    #[should_panic(expected = "voice model files must be distinct")]
    fn duplicate_file_paths_panic_before_cut_returns_early() {
        let mut mouth = Mouth::default();
        let quiet = Quiet::default();
        quiet.cut.store(true, Ordering::Relaxed);
        let mut files = sample_files();
        files.tokenizer = files.config.clone();
        let _ = mouth.read(&files, "hello", &quiet);
    }
}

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

const AHEAD: Duration = Duration::from_secs(2);

const TAIL: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    pub config: PathBuf,
    pub tokenizer: PathBuf,
    pub voice: PathBuf,
    pub weights: PathBuf,
}

#[derive(Default)]
pub struct Mouth {
    loaded: Option<(Files, Synth)>,
}

impl Mouth {
    pub fn read(&mut self, model: &Files, text: &str, quiet: &Quiet) -> Result<(), String> {
        read(&mut self.loaded, model, text, quiet)
    }
}

fn read(
    loaded: &mut Option<(Files, Synth)>,
    model: &Files,
    text: &str,
    quiet: &Quiet,
) -> Result<(), String> {
    if quiet.cut.load(Ordering::Relaxed) {
        return Ok(());
    }
    let synth = if let Some((files, synth)) = loaded {
        assert_eq!(&*files, model, "the voice model changed once loaded");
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

fn load(model: &Files) -> Result<Synth, String> {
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

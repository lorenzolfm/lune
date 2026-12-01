use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;

pub const NO_VOICE: &str = "this lune was built without a voice: it neither hears nor reads aloud";

pub enum Heard {}

pub struct Ears {
    missing: &'static str,
}

impl Default for Ears {
    fn default() -> Ears {
        Ears { missing: NO_VOICE }
    }
}

impl Ears {
    pub fn hear(
        &mut self,
        _: &Path,
        _: &Receiver<()>,
        _: &dyn Fn(Heard),
    ) -> Result<String, String> {
        Err(self.missing.to_owned())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Quiet {
    pub cut: Arc<AtomicBool>,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only a voice reads whether it is held")
    )]
    pub held: Arc<AtomicBool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    pub config: PathBuf,
    pub tokenizer: PathBuf,
    pub voice: PathBuf,
    pub weights: PathBuf,
}

pub struct Mouth {
    missing: &'static str,
}

impl Default for Mouth {
    fn default() -> Mouth {
        Mouth { missing: NO_VOICE }
    }
}

impl Mouth {
    pub fn read(&mut self, _: &Files, _: &str, _: &Quiet) -> Result<(), String> {
        Err(self.missing.to_owned())
    }
}

pub fn speakers_there() -> Result<(), String> {
    Err(NO_VOICE.to_owned())
}

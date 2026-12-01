use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;

pub const NO_VOICE: &str = "this lune was built without a voice: it neither hears nor reads aloud";

#[derive(Clone, Copy, Debug)]
enum Never {}

#[derive(Clone, Copy, Debug)]
pub struct Voiced(Never);

pub enum Hearing {}

pub struct Ears {
    voiced: Voiced,
}

pub fn ears(voiced: Voiced) -> Ears {
    Ears { voiced }
}

impl Ears {
    pub fn hear(
        &mut self,
        _: &Path,
        _: &Receiver<()>,
        _: &dyn Fn(Hearing),
    ) -> Result<String, String> {
        match self.voiced.0 {}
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
pub struct VoiceFiles {
    pub config: PathBuf,
    pub tokenizer: PathBuf,
    pub voice: PathBuf,
    pub weights: PathBuf,
}

pub struct Mouth {
    voiced: Voiced,
}

pub fn mouth(voiced: Voiced) -> Mouth {
    Mouth { voiced }
}

impl Mouth {
    pub fn read(&mut self, _: &VoiceFiles, _: &str, _: &Quiet) -> Result<(), String> {
        match self.voiced.0 {}
    }
}

pub fn speakers_there(voiced: Voiced) -> Result<(), String> {
    match voiced.0 {}
}

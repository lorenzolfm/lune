use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;

pub const ECHO_CANCELLATION: bool = false;

#[derive(Clone, Debug, Default)]
pub struct Echo(());

impl Echo {
    #[expect(clippy::unused_self, reason = "matches lune_voice::Echo::set_cancel")]
    pub fn set_cancel(&self, _: bool) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Never {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Voiced(Never);

pub enum Hearing {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ends {
    Asked,
    Paused,
    Over,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeechTiming(pub(super) ());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpeechLanguage {
    #[default]
    En,
    Es,
    It,
    Pt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechFile(());

impl SpeechFile {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches lune_voice::SpeechFile::new"
    )]
    pub fn new(path: PathBuf) -> Result<Self, String> {
        if path.as_os_str().is_empty() {
            return Err("the speech model path is empty".to_owned());
        }
        Ok(Self(()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TinyAsrFiles(());

impl TinyAsrFiles {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches lune_voice::TinyAsrFiles::new"
    )]
    pub fn new(asr: PathBuf, vad: PathBuf) -> Result<Self, String> {
        if asr.as_os_str().is_empty() || vad.as_os_str().is_empty() {
            return Err("the speech model path is empty".to_owned());
        }
        if asr == vad {
            return Err("speech model files must be distinct".to_owned());
        }
        Ok(Self(()))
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

pub struct Ears {
    voiced: Voiced,
}

pub fn ears(voiced: Voiced, _: SpeechModel, _: Echo) -> Ears {
    Ears { voiced }
}

impl Ears {
    pub fn hear(
        &mut self,
        _: &Receiver<()>,
        _: Ends,
        _: SpeechTiming,
        _: &dyn Fn(Hearing),
    ) -> Result<String, String> {
        match self.voiced.0 {}
    }
}

#[derive(Clone, Debug, Default)]
pub struct Quiet {
    pub cut: Arc<AtomicBool>,
    #[expect(dead_code, reason = "only a voice reads whether it is held")]
    pub held: Arc<AtomicBool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceFiles(());

impl VoiceFiles {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches lune_voice::VoiceFiles::new"
    )]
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
        Ok(Self(()))
    }
}

pub struct Mouth {
    voiced: Voiced,
}

pub fn mouth(voiced: Voiced, _: VoiceFiles, _: Echo) -> Mouth {
    Mouth { voiced }
}

impl Mouth {
    pub fn read(
        &mut self,
        _: &str,
        _: &Quiet,
        _: impl Fn() -> f32,
        _: impl FnMut(&str),
    ) -> Result<(), String> {
        match self.voiced.0 {}
    }
}

pub fn microphone_there(voiced: Voiced) -> Result<(), String> {
    match voiced.0 {}
}

pub fn speakers_there(voiced: Voiced) -> Result<(), String> {
    match voiced.0 {}
}

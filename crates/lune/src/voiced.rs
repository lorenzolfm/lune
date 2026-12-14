use std::fmt;

#[cfg(feature = "voice")]
pub use lune_voice::{Ears, Ends, Hearing, Mouth, Quiet, SpeechFile, VoiceFiles};

#[cfg(not(feature = "voice"))]
mod voiceless;
#[cfg(not(feature = "voice"))]
pub use voiceless::{
    Ears, Ends, Hearing, Mouth, Quiet, SpeechFile, VoiceFiles, Voiced, ears, microphone_there,
    mouth, speakers_there,
};

use crate::speech::Spoken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoVoice;

impl NoVoice {
    pub const TEXT: &'static str =
        "this lune was built without a voice: it neither hears nor reads aloud";
}

impl fmt::Display for NoVoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(Self::TEXT)
    }
}

#[cfg(feature = "voice")]
#[derive(Clone, Copy, Debug)]
pub struct Voiced(());

#[cfg(feature = "voice")]
pub const VOICE: Result<Voiced, NoVoice> = Ok(Voiced(()));
#[cfg(not(feature = "voice"))]
pub const VOICE: Result<Voiced, NoVoice> = Err(NoVoice);

#[cfg(feature = "voice")]
pub fn ears(_: Voiced, model: SpeechFile) -> Ears {
    Ears::new(model)
}

#[cfg(feature = "voice")]
pub fn mouth(_: Voiced, files: VoiceFiles) -> Mouth {
    Mouth::new(files)
}

#[cfg(feature = "voice")]
pub fn microphone_there(_: Voiced) -> Result<(), String> {
    lune_voice::microphone_there()
}

#[cfg(feature = "voice")]
pub fn speakers_there(_: Voiced) -> Result<(), String> {
    lune_voice::speakers_there()
}

#[cfg(feature = "voice")]
impl From<Hearing> for Spoken {
    fn from(hearing: Hearing) -> Spoken {
        match hearing {
            Hearing::Loading => Spoken::Loading,
            Hearing::Listening => Spoken::Listening,
            Hearing::Level(level) => Spoken::Level(level),
            Hearing::Words(words) => Spoken::Words(words),
        }
    }
}

#[cfg(not(feature = "voice"))]
impl From<Hearing> for Spoken {
    fn from(hearing: Hearing) -> Spoken {
        match hearing {}
    }
}

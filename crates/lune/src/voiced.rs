#[cfg(feature = "voice")]
pub use lune_voice::{Ears, Hearing, Mouth, Quiet, SpeechFile, VoiceFiles};

#[cfg(not(feature = "voice"))]
mod voiceless;
#[cfg(not(feature = "voice"))]
pub use voiceless::{
    Ears, Hearing, Mouth, NO_VOICE, Quiet, SpeechFile, VoiceFiles, Voiced, ears, mouth,
    speakers_there,
};

use crate::speech::Spoken;

#[cfg(feature = "voice")]
#[derive(Clone, Copy, Debug)]
pub struct Voiced(());

#[cfg(feature = "voice")]
pub const VOICE: Result<Voiced, &str> = Ok(Voiced(()));
#[cfg(not(feature = "voice"))]
pub const VOICE: Result<Voiced, &str> = Err(NO_VOICE);

#[cfg(feature = "voice")]
pub fn ears(_: Voiced, model: SpeechFile) -> Ears {
    Ears::new(model)
}

#[cfg(feature = "voice")]
pub fn mouth(_: Voiced, files: VoiceFiles) -> Mouth {
    Mouth::new(files)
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

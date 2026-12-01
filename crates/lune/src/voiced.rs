#[cfg(feature = "voice")]
pub use lune_voice::{Ears, Files, Heard, Mouth, Quiet, speakers_there};

#[cfg(not(feature = "voice"))]
mod voiceless;
#[cfg(not(feature = "voice"))]
pub use voiceless::{Ears, Files, Heard, Mouth, NO_VOICE, Quiet, speakers_there};

use crate::speech::Spoken;

#[cfg(feature = "voice")]
pub const MISSING: Option<&str> = None;
#[cfg(not(feature = "voice"))]
pub const MISSING: Option<&str> = Some(NO_VOICE);

#[cfg(feature = "voice")]
impl From<Heard> for Spoken {
    fn from(heard: Heard) -> Spoken {
        match heard {
            Heard::Loading => Spoken::Loading,
            Heard::Listening => Spoken::Listening,
            Heard::Level(level) => Spoken::Level(level),
            Heard::Words(words) => Spoken::Words(words),
        }
    }
}

#[cfg(not(feature = "voice"))]
impl From<Heard> for Spoken {
    fn from(heard: Heard) -> Spoken {
        match heard {}
    }
}

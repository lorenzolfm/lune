#[cfg(feature = "voice")]
pub use lune_voice::{Ears, Files, Heard, Mouth, Quiet, speakers_there};

#[cfg(not(feature = "voice"))]
mod voiceless;
#[cfg(not(feature = "voice"))]
pub use voiceless::{Ears, Files, Heard, NO_VOICE, Quiet, Voiced, ears, mouth, speakers_there};

use crate::speech::Spoken;

#[cfg(feature = "voice")]
#[derive(Clone, Copy, Debug)]
pub struct Voiced(());

#[cfg(feature = "voice")]
pub const VOICE: Result<Voiced, &str> = Ok(Voiced(()));
#[cfg(not(feature = "voice"))]
pub const VOICE: Result<Voiced, &str> = Err(NO_VOICE);

#[cfg(feature = "voice")]
pub fn ears(_: Voiced) -> Ears {
    Ears::default()
}

#[cfg(feature = "voice")]
pub fn mouth(_: Voiced) -> Mouth {
    Mouth::default()
}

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

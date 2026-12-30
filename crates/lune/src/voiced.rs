use std::fmt;

#[cfg(feature = "voice")]
pub use lune_voice::{
    ECHO_CANCELLATION, Ears, Echo, Ends, Hearing, Mouth, Quiet, SpeechFile, SpeechLanguage,
    SpeechModel, SpeechTiming, TinyAsrFiles, VoiceFiles,
};

#[cfg(not(feature = "voice"))]
mod voiceless;
#[cfg(not(feature = "voice"))]
pub use voiceless::{
    ECHO_CANCELLATION, Ears, Echo, Ends, Hearing, Mouth, Quiet, SpeechFile, SpeechLanguage,
    SpeechModel, SpeechTiming, TinyAsrFiles, VoiceFiles, Voiced, ears, microphone_there, mouth,
    speakers_there,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Voiced(());

#[cfg(feature = "voice")]
pub const VOICE: Result<Voiced, NoVoice> = Ok(Voiced(()));
#[cfg(not(feature = "voice"))]
pub const VOICE: Result<Voiced, NoVoice> = Err(NoVoice);

#[cfg(feature = "voice")]
pub fn ears(_: Voiced, model: SpeechModel, echo: Echo) -> Ears {
    Ears::new(model, echo, luned::log::say)
}

#[cfg(feature = "voice")]
pub fn mouth(_: Voiced, files: VoiceFiles, echo: Echo) -> Mouth {
    Mouth::new(files, echo)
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
            Hearing::CutIn => Spoken::CutIn,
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

#[cfg(feature = "voice")]
const fn option_duration_eq(
    left: Option<std::time::Duration>,
    right: Option<std::time::Duration>,
) -> bool {
    match (left, right) {
        (Some(a), Some(b)) => a.as_nanos() == b.as_nanos(),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(feature = "voice")]
const _: () = {
    let configured = luned::accessibility::SpeechTiming::DEFAULT;
    let voice = SpeechTiming::DEFAULT;
    assert!(
        option_duration_eq(configured.pause(), voice.pause()),
        "configured default speech pause matches lune-voice default"
    );
    assert!(
        option_duration_eq(configured.unspoken(), voice.unspoken()),
        "configured default speech unspoken timeout matches lune-voice default"
    );
    assert!(
        option_duration_eq(configured.max_turn(), voice.max_turn()),
        "configured default speech max turn matches lune-voice default"
    );
};

#[cfg(feature = "voice")]
pub fn speech_timing(timing: luned::accessibility::SpeechTiming) -> SpeechTiming {
    SpeechTiming::DEFAULT
        .with_pause(timing.pause())
        .expect("configured speech pause exceeds lune-voice tail")
        .with_unspoken(timing.unspoken())
        .expect("configured speech unspoken timeout is non-zero")
        .with_max_turn(timing.max_turn())
        .expect("configured speech max turn is non-zero")
}

#[cfg(not(feature = "voice"))]
pub fn speech_timing(_: luned::accessibility::SpeechTiming) -> SpeechTiming {
    SpeechTiming(())
}

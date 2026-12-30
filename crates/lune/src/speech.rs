use std::num::NonZeroU64;
use std::sync::mpsc::{self, Receiver, SendError, Sender};
use std::thread;

use luned::accessibility::SpeechTiming as ConfiguredTiming;
use luned::dictation::{DictationConfig, DictationLanguage, DictationModel};
use luned::log;

use crate::brief::Asking;
use crate::due::Due;
use crate::host::{Event, Events, ToLoop};
use crate::jobs;
use crate::models::{self, Pin};
use crate::voiced::{
    self, Ears, Echo, Ends, SpeechFile, SpeechLanguage, SpeechModel, SpeechTiming, TinyAsrFiles,
    Voiced,
};

const PARAKEET_PINS: [Pin; 1] = [Pin {
    file: "parakeet-unified-en-0.6b-Q8_0.gguf",
    url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/\
          7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf",
    bytes: 731_357_568,
    sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
}];

macro_rules! tinyasr_of_revision {
    ($file:literal) => {
        concat!(
            "https://huggingface.co/TelegramMessenger/TinyASR/resolve/",
            "0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models/",
            $file
        )
    };
}

const TINYASR_MODEL: Pin = Pin {
    file: "en-es-it-pt.tzf.gz",
    url: tinyasr_of_revision!("en-es-it-pt.tzf.gz"),
    bytes: 32_201_841,
    sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
};

const TINYASR_VAD: Pin = Pin {
    file: "silero_vad.onnx.gz",
    url: tinyasr_of_revision!("silero_vad.onnx.gz"),
    bytes: 1_936_861,
    sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
};

const TINYASR_PINS: [Pin; 2] = [TINYASR_MODEL, TINYASR_VAD];

const fn pin_valid(pin: &Pin) -> bool {
    !pin.file.is_empty() && pin.bytes > 0 && pin.sha256.len() == 64
}

const fn bytes_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

const _: () = assert!(pin_valid(&PARAKEET_PINS[0]));
const _: () = assert!(pin_valid(&TINYASR_MODEL));
const _: () = assert!(pin_valid(&TINYASR_VAD));
const _: () = assert!(!bytes_equal(
    TINYASR_MODEL.file.as_bytes(),
    TINYASR_VAD.file.as_bytes()
));
const _: () = assert!(!bytes_equal(
    TINYASR_MODEL.sha256.as_bytes(),
    TINYASR_VAD.sha256.as_bytes()
));
const _: () = assert!(bytes(DictationModel::Parakeet) >= 1_000_000);
const _: () = assert!(bytes(DictationModel::TinyAsr) >= 1_000_000);

const fn pins(model: DictationModel) -> &'static [Pin] {
    match model {
        DictationModel::Parakeet => &PARAKEET_PINS,
        DictationModel::TinyAsr => &TINYASR_PINS,
    }
}

pub const fn bytes(model: DictationModel) -> u64 {
    models::bytes(pins(model))
}

#[derive(Debug, PartialEq)]
pub enum Spoken {
    Loading,
    Listening,
    CutIn,
    Level(f32),
    Words(String),
    Ended(Result<String, String>),
}

pub fn fetched(model: DictationModel) -> bool {
    models::fetched(pins(model))
}

pub fn fetch(
    model: DictationModel,
    voiced: Voiced,
    number: NonZeroU64,
    events: &Events,
) -> Result<Asking, jobs::Busy> {
    let went = move |fetched| Event::Fetched { number, fetched };
    models::fetch(pins(model), events, went, move || {
        voiced::microphone_there(voiced)
    })
}

pub struct Speech {
    jobs: Sender<Job>,
    voiced: Voiced,
    config: DictationConfig,
    echo: Echo,
}

struct Job {
    number: NonZeroU64,
    ends: Ends,
    timing: SpeechTiming,
    events: ToLoop,
    stop: Receiver<()>,
    ended: Due<String>,
}

impl Speech {
    pub fn start(voiced: Voiced, config: DictationConfig, echo: Echo) -> Speech {
        let (jobs, taken) = mpsc::channel::<Job>();
        let worker_echo = echo.clone();
        thread::spawn(move || {
            let mut ears: Option<Ears> = None;
            for job in taken {
                listen(voiced, config, &worker_echo, &mut ears, job);
            }
        });
        Speech {
            jobs,
            voiced,
            config,
            echo,
        }
    }

    pub fn listen(
        &mut self,
        number: NonZeroU64,
        ends: Ends,
        timing: ConfiguredTiming,
        events: &Events,
    ) -> Listening {
        let (listening, stop) = Listening::new();
        let ended = Due::new(events, move |ended| Event::Spoken {
            number,
            spoken: Spoken::Ended(ended),
        });
        let job = Job {
            number,
            ends,
            timing: voiced::speech_timing(timing),
            events: events.to_loop(),
            stop,
            ended,
        };
        if let Err(SendError(job)) = self.jobs.send(job) {
            log::say("dictation's thread had ended: another listens");
            *self = Speech::start(self.voiced, self.config, self.echo.clone());
            let sent = self
                .jobs
                .send(job)
                .map_err(|SendError(job)| job.ended.forgone());
            assert!(
                sent.is_ok(),
                "dictation just started takes what it is given"
            );
        }
        listening
    }
}

#[derive(Debug)]
pub struct Listening {
    finish: Sender<()>,
}

impl Listening {
    pub fn new() -> (Listening, Receiver<()>) {
        let (finish, stop) = mpsc::channel();
        (Listening { finish }, stop)
    }

    pub fn finish(&self) {
        let _ = self.finish.send(());
    }
}

const fn speech_language(language: DictationLanguage) -> SpeechLanguage {
    match language {
        DictationLanguage::En => SpeechLanguage::En,
        DictationLanguage::Es => SpeechLanguage::Es,
        DictationLanguage::It => SpeechLanguage::It,
        DictationLanguage::Pt => SpeechLanguage::Pt,
    }
}

fn model_files(config: DictationConfig) -> Result<SpeechModel, String> {
    match config {
        DictationConfig::Parakeet => PARAKEET_PINS[0]
            .path()
            .and_then(SpeechFile::new)
            .map(SpeechModel::Parakeet),
        DictationConfig::TinyAsr { language } => {
            let files = TinyAsrFiles::new(TINYASR_MODEL.path()?, TINYASR_VAD.path()?)?;
            Ok(SpeechModel::TinyAsr {
                files,
                language: speech_language(language),
            })
        }
    }
}

fn listen(voiced: Voiced, config: DictationConfig, echo: &Echo, ears: &mut Option<Ears>, job: Job) {
    let Job {
        number,
        ends,
        timing,
        events,
        stop,
        ended,
    } = job;
    let said = |heard| {
        let spoken = Spoken::from(heard);
        let _ = events.send(Event::Spoken { number, spoken });
    };
    let heard = match ears {
        Some(ears) => ears.hear(&stop, ends, timing, &said),
        None => model_files(config).and_then(|model| {
            ears.insert(voiced::ears(voiced, model, echo.clone()))
                .hear(&stop, ends, timing, &said)
        }),
    };
    ended.pay(heard);
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::path::Path;

    use super::*;

    fn fetched_in(model: DictationModel, data: &Path) -> bool {
        let root = Some(OsString::from(data.as_os_str()));
        pins(model).iter().all(|pin| {
            pin.kept_in(root.clone(), None)
                .is_ok_and(|path| pin.whole(&path))
        })
    }

    fn write_pin(pin: &Pin, data: &Path) {
        let path = pin
            .kept_in(Some(OsString::from(data.as_os_str())), None)
            .unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(&path).unwrap();
        file.set_len(pin.bytes).unwrap();
    }

    #[test]
    fn each_model_has_its_own_pins_and_size() {
        assert_eq!(pins(DictationModel::Parakeet).len(), 1);
        assert_eq!(bytes(DictationModel::Parakeet), 731_357_568);
        assert_eq!(bytes(DictationModel::Parakeet) / 1_000_000, 731);

        assert_eq!(pins(DictationModel::TinyAsr).len(), 2);
        assert_eq!(bytes(DictationModel::TinyAsr), 32_201_841 + 1_936_861);
        assert_eq!(bytes(DictationModel::TinyAsr) / 1_000_000, 34);
    }

    #[test]
    fn each_model_checks_only_its_own_pins() {
        let scratch = tempfile::tempdir().unwrap();
        assert!(!fetched_in(DictationModel::Parakeet, scratch.path()));
        assert!(!fetched_in(DictationModel::TinyAsr, scratch.path()));

        write_pin(&PARAKEET_PINS[0], scratch.path());
        assert!(fetched_in(DictationModel::Parakeet, scratch.path()));
        assert!(!fetched_in(DictationModel::TinyAsr, scratch.path()));

        let tinyasr_only = tempfile::tempdir().unwrap();
        write_pin(&TINYASR_MODEL, tinyasr_only.path());
        assert!(!fetched_in(DictationModel::Parakeet, tinyasr_only.path()));
        assert!(!fetched_in(DictationModel::TinyAsr, tinyasr_only.path()));

        write_pin(&TINYASR_VAD, tinyasr_only.path());
        assert!(!fetched_in(DictationModel::Parakeet, tinyasr_only.path()));
        assert!(fetched_in(DictationModel::TinyAsr, tinyasr_only.path()));
    }
}

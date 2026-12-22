use std::num::NonZeroU64;
use std::sync::mpsc::{self, Receiver, SendError, Sender};
use std::thread;

use luned::accessibility::SpeechTiming as ConfiguredTiming;
use luned::log;

use crate::brief::Asking;
use crate::due::Due;
use crate::host::{Event, Events, ToLoop};
use crate::jobs;
use crate::models::{self, Pin};
use crate::voiced::{self, Ears, Echo, Ends, SpeechFile, SpeechTiming, Voiced};

const PINS: [Pin; 1] = [Pin {
    file: "parakeet-unified-en-0.6b-Q8_0.gguf",
    url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/\
          7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf",
    bytes: 731_357_568,
    sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
}];

pub const BYTES: u64 = models::bytes(&PINS);

#[derive(Debug, PartialEq)]
pub enum Spoken {
    Loading,
    Listening,
    CutIn,
    Level(f32),
    Words(String),
    Ended(Result<String, String>),
}

pub fn fetched() -> bool {
    models::fetched(&PINS)
}

pub fn fetch(voiced: Voiced, number: NonZeroU64, events: &Events) -> Result<Asking, jobs::Busy> {
    let went = move |fetched| Event::Fetched { number, fetched };
    models::fetch(&PINS, events, went, move || {
        voiced::microphone_there(voiced)
    })
}

pub struct Speech {
    jobs: Sender<Job>,
    voiced: Voiced,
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
    pub fn start(voiced: Voiced, echo: Echo) -> Speech {
        let (jobs, taken) = mpsc::channel::<Job>();
        let worker_echo = echo.clone();
        thread::spawn(move || {
            let mut ears: Option<Ears> = None;
            for job in taken {
                listen(voiced, &worker_echo, &mut ears, job);
            }
        });
        Speech { jobs, voiced, echo }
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
            *self = Speech::start(self.voiced, self.echo.clone());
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

fn listen(voiced: Voiced, echo: &Echo, ears: &mut Option<Ears>, job: Job) {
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
        None => PINS[0].path().and_then(SpeechFile::new).and_then(|model| {
            ears.insert(voiced::ears(voiced, model, echo.clone()))
                .hear(&stop, ends, timing, &said)
        }),
    };
    ended.pay(heard);
}

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SendError, Sender};
use std::thread;

use luned::log;

use crate::aloud::{Snippet, Speed};
use crate::brief::Asking;
use crate::due::Due;
use crate::host::{Event, Events, ToLoop};
use crate::models::{self, Pin};
use crate::voiced::{self, Echo, Mouth, Quiet, VoiceFiles, Voiced};

macro_rules! of_revision {
    ($file:literal) => {
        concat!(
            "https://huggingface.co/gradium/phonon-31m-en/resolve/",
            "8c64b55ec301728e2d1695bfea87a08a267d0c2d/",
            $file
        )
    };
}

const CONFIG: Pin = Pin {
    file: "config.json",
    url: of_revision!("config.json"),
    bytes: 2_851,
    sha256: "7062ea376e6b158543c8abec8e5af67df171c49ad70eb7e2a0fb25c16f265e06",
};

const TOKENIZER: Pin = Pin {
    file: "tokenizer.json",
    url: of_revision!("tokenizer.json"),
    bytes: 277_967,
    sha256: "691a00068fa7b989f2f3e5ae5daa2d1a5bb319f2d5360deafcfb19a8bb6e7936",
};

const VOICE: Pin = Pin {
    file: "default-voice.safetensors",
    url: of_revision!("default-voice.safetensors"),
    bytes: 256_136,
    sha256: "f739e8c4c76ee7f92e7c94a82002748c8cd22e99582ac49f7b9b94cd63786e18",
};

const WEIGHTS: Pin = Pin {
    file: "model.q8.gguf",
    url: of_revision!("model.q8.gguf"),
    bytes: 64_512_352,
    sha256: "a7d9aad2cd6dc66473f24a08bc6d2939030ef4d751ef82349361fbef3272dbae",
};

const PINS: [Pin; 4] = [CONFIG, VOICE, TOKENIZER, WEIGHTS];

pub const BYTES: u64 = models::bytes(&PINS);

pub fn fetched() -> bool {
    models::fetched(&PINS)
}

pub fn fetch(voiced: Voiced, events: &Events) -> Result<Asking, crate::jobs::Busy> {
    models::fetch(&PINS, events, Event::VoiceFetched, move || {
        voiced::speakers_there(voiced)
    })
}

pub struct Voice {
    jobs: Sender<Job>,
    held: Arc<AtomicBool>,
    voiced: Voiced,
    echo: Echo,
}

struct Job {
    number: u64,
    text: String,
    quiet: Quiet,
    speed: Speed,
    events: ToLoop,
    ended: Due<()>,
}

impl Voice {
    pub fn start(voiced: Voiced, held: Arc<AtomicBool>, echo: Echo) -> Voice {
        let (jobs, taken) = mpsc::channel::<Job>();
        let worker_echo = echo.clone();
        thread::spawn(move || {
            let mut mouth: Option<Mouth> = None;
            for job in taken {
                let Job {
                    number,
                    text,
                    quiet,
                    speed,
                    events,
                    ended,
                } = job;
                let speaking = |segment: &str| {
                    if let Some(text) = Snippet::new(segment) {
                        events.deliver(Event::VoiceSpeaking { number, text });
                    }
                };
                let read = match &mut mouth {
                    Some(mouth) => mouth.read(&text, &quiet, || speed.factor(), speaking),
                    None => files().and_then(|files| {
                        mouth
                            .insert(voiced::mouth(voiced, files, worker_echo.clone()))
                            .read(&text, &quiet, || speed.factor(), speaking)
                    }),
                };
                ended.pay(read);
            }
        });
        Voice {
            jobs,
            held,
            voiced,
            echo,
        }
    }

    pub fn read(&mut self, number: u64, text: String, speed: Speed, events: &Events) -> Reading {
        let (reading, quiet) = Reading::new(Arc::clone(&self.held));
        let ended = Due::new(events, move |ended| Event::Voiced { number, ended });
        if let Err(SendError(job)) = self.jobs.send(Job {
            number,
            text,
            quiet,
            speed,
            events: events.to_loop(),
            ended,
        }) {
            log::say("the voice's thread had ended: another reads");
            *self = Voice::start(self.voiced, Arc::clone(&self.held), self.echo.clone());
            let sent = self
                .jobs
                .send(job)
                .map_err(|SendError(job)| job.ended.forgone());
            assert!(sent.is_ok(), "a voice just started takes what it is given");
        }
        reading
    }
}

#[derive(Debug)]
pub struct Reading {
    cut: Arc<AtomicBool>,
}

impl Reading {
    pub fn new(held: Arc<AtomicBool>) -> (Reading, Quiet) {
        let quiet = Quiet {
            cut: Arc::new(AtomicBool::new(false)),
            held,
        };
        (
            Reading {
                cut: Arc::clone(&quiet.cut),
            },
            quiet,
        )
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.cut.store(true, Ordering::Relaxed);
    }
}

fn files() -> Result<VoiceFiles, String> {
    VoiceFiles::new(
        CONFIG.path()?,
        TOKENIZER.path()?,
        VOICE.path()?,
        WEIGHTS.path()?,
    )
}

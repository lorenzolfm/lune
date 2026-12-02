use std::path::Path;
use std::time::{Duration, Instant};

use luned::hardware::Use;
use luned::log;

use crate::due::Due;
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::reach::{self, Luned};

pub const EVERY: Duration = Duration::from_secs(3);

const _: () = assert!(EVERY.as_secs() >= 1);

#[derive(Debug, Default)]
pub struct Poll {
    on: Machine,
    heard: Heard,
    asking: bool,
    logged: Option<String>,
}

#[derive(Debug, Default)]
enum Heard {
    #[default]
    Nothing,
    Read {
        used: Use,
        next: Instant,
    },
    Unread {
        next: Instant,
    },
}

impl Heard {
    fn next(&self) -> Option<Instant> {
        match self {
            Heard::Nothing => None,
            Heard::Read { next, .. } | Heard::Unread { next } => Some(*next),
        }
    }

    fn used(&self) -> Option<Use> {
        match self {
            Heard::Read { used, .. } => Some(*used),
            Heard::Nothing | Heard::Unread { .. } => None,
        }
    }
}

impl Poll {
    #[must_use]
    pub fn ask(&mut self, on: &Machine, now: Instant) -> bool {
        if self.on != *on {
            self.on = on.clone();
            self.heard = Heard::Nothing;
        }
        if self.asking {
            return false;
        }
        if self.heard.next().is_some_and(|next| now < next) {
            return false;
        }
        self.asking = true;
        true
    }

    #[must_use]
    pub fn heard(&mut self, on: &Machine, read: Result<Use, String>, now: Instant) -> bool {
        assert!(self.asking, "a reading is heard only once it was asked");
        self.asking = false;
        if self.on != *on {
            return false;
        }
        let before = self.heard.used();
        let next = now + EVERY;
        self.heard = match read {
            Ok(used) => {
                self.logged = None;
                Heard::Read { used, next }
            }
            Err(why) => {
                if self.logged.as_ref() != Some(&why) {
                    log::say(&format!("the hardware in use is unread: {why}"));
                }
                self.logged = Some(why);
                Heard::Unread { next }
            }
        };
        before != self.heard.used()
    }

    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        if self.asking { None } else { self.heard.next() }
    }

    #[must_use]
    pub fn used(&self, on: &Machine) -> Option<Use> {
        self.heard.used().filter(|_| self.on == *on)
    }
}

pub fn fetch(folder: &Path, on: &Machine, events: &Events) {
    let (folder, on) = (folder.to_owned(), on.clone());
    let asked = on.clone();
    let due = Due::new(events, move |used| Event::Hardware { on: asked, used });
    match jobs::try_slot() {
        Ok(slot) => {
            slot.run(move || {
                due.pay(
                    Luned::at(&folder, &on, reach::ANSWER).and_then(|mut luned| luned.hardware()),
                );
            });
        }
        Err(busy) => due.pay(Err(busy.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use lune_protocol::telemetry::UsedPermille;

    use super::*;

    fn used(cpu: u16, memory: u16) -> Use {
        Use {
            cpu: UsedPermille::try_new(cpu).unwrap(),
            memory: UsedPermille::try_new(memory).unwrap(),
        }
    }

    fn far() -> Machine {
        Machine::Remote("me@my-vps".parse().unwrap())
    }

    #[test]
    fn a_machine_is_asked_at_once_then_again_only_once_the_last_answer_is_old() {
        let start = Instant::now();
        let mut poll = Poll::default();
        assert!(poll.ask(&Machine::Local, start));
        assert!(!poll.ask(&Machine::Local, start));
        assert_eq!(poll.due(), None);
        assert!(poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(poll.due(), Some(start + EVERY));
        assert!(!poll.ask(&Machine::Local, start + EVERY / 2));
        assert!(poll.ask(&Machine::Local, start + EVERY));
        assert!(!poll.heard(&Machine::Local, Ok(used(100, 200)), start + EVERY));
    }

    #[test]
    fn what_is_shown_is_of_the_machine_asked_last_and_none_once_it_fails() {
        let start = Instant::now();
        let mut poll = Poll::default();
        assert!(poll.ask(&Machine::Local, start));
        assert!(poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(poll.used(&Machine::Local), Some(used(100, 200)));
        assert_eq!(poll.used(&far()), None);

        assert!(poll.ask(&far(), start));
        assert_eq!(poll.used(&Machine::Local), None);
        assert!(!poll.heard(&far(), Err("luned does not reach it".to_owned()), start));
        assert_eq!(poll.used(&far()), None);
        assert!(poll.ask(&far(), start + EVERY));
        assert!(poll.heard(&far(), Ok(used(900, 50)), start + EVERY));
        assert_eq!(poll.used(&far()), Some(used(900, 50)));
    }

    #[test]
    fn an_answer_for_a_machine_left_is_dropped_and_the_new_one_is_asked_next() {
        let start = Instant::now();
        let mut poll = Poll::default();
        assert!(poll.ask(&Machine::Local, start));
        assert!(!poll.ask(&far(), start));
        assert!(!poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(poll.used(&Machine::Local), None);
        assert_eq!(poll.due(), None);
        assert!(poll.ask(&far(), start));
    }
}

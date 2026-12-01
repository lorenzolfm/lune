use std::path::Path;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use luned::hardware::Use;
use luned::log;

use crate::due::Due;
use crate::host::Event;
use crate::machines::Machine;
use crate::reach::{self, Luned};

pub const EVERY: Duration = Duration::from_secs(3);

const _: () = assert!(EVERY.as_secs() >= 1);

#[derive(Debug, Default)]
pub struct Gauge {
    on: Machine,
    used: Option<Use>,
    unread: Option<String>,
    asking: bool,
    next: Option<Instant>,
}

impl Gauge {
    #[must_use]
    pub fn ask(&mut self, on: &Machine, now: Instant) -> bool {
        if self.on != *on {
            self.on = on.clone();
            self.used = None;
            self.next = None;
        }
        if self.asking || self.next.is_some_and(|next| now < next) {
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
        self.next = Some(now + EVERY);
        let before = self.used;
        match read {
            Ok(used) => {
                self.used = Some(used);
                self.unread = None;
            }
            Err(why) => {
                if self.unread.as_ref() != Some(&why) {
                    log::say(&format!("the hardware in use is unread: {why}"));
                }
                self.used = None;
                self.unread = Some(why);
            }
        }
        before != self.used
    }

    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        if self.asking { None } else { self.next }
    }

    #[must_use]
    pub fn used(&self, on: &Machine) -> Option<Use> {
        self.used.filter(|_| self.on == *on)
    }
}

pub fn fetch(luned: &Path, on: &Machine, events: &Sender<Event>) {
    let (luned, on) = (luned.to_owned(), on.clone());
    let asked = on.clone();
    let due = Due::new(events, move |used| Event::Hardware { on: asked, used });
    thread::spawn(move || {
        due.pay(Luned::at(&luned, &on, reach::ANSWER).and_then(|mut luned| luned.hardware()));
    });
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
        let mut gauge = Gauge::default();
        assert!(gauge.ask(&Machine::Local, start));
        assert!(!gauge.ask(&Machine::Local, start));
        assert_eq!(gauge.due(), None);
        assert!(gauge.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(gauge.due(), Some(start + EVERY));
        assert!(!gauge.ask(&Machine::Local, start + EVERY / 2));
        assert!(gauge.ask(&Machine::Local, start + EVERY));
        assert!(!gauge.heard(&Machine::Local, Ok(used(100, 200)), start + EVERY));
    }

    #[test]
    fn what_is_shown_is_of_the_machine_asked_last_and_none_once_it_fails() {
        let start = Instant::now();
        let mut gauge = Gauge::default();
        assert!(gauge.ask(&Machine::Local, start));
        assert!(gauge.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(gauge.used(&Machine::Local), Some(used(100, 200)));
        assert_eq!(gauge.used(&far()), None);

        assert!(gauge.ask(&far(), start));
        assert_eq!(gauge.used(&Machine::Local), None);
        assert!(!gauge.heard(&far(), Err("luned does not reach it".to_owned()), start));
        assert_eq!(gauge.used(&far()), None);
        assert!(gauge.ask(&far(), start + EVERY));
        assert!(gauge.heard(&far(), Ok(used(900, 50)), start + EVERY));
        assert_eq!(gauge.used(&far()), Some(used(900, 50)));
    }

    #[test]
    fn an_answer_for_a_machine_left_is_dropped_and_the_new_one_is_asked_next() {
        let start = Instant::now();
        let mut gauge = Gauge::default();
        assert!(gauge.ask(&Machine::Local, start));
        assert!(!gauge.ask(&far(), start));
        assert!(!gauge.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(gauge.used(&Machine::Local), None);
        assert_eq!(gauge.due(), None);
        assert!(gauge.ask(&far(), start));
    }
}

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use luned::hardware::Use;
use luned::log;

use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::reach::{self, Luned};

pub const EVERY: Duration = Duration::from_secs(3);

pub const SAMPLES_MAX: usize = 60;

pub const MACHINES_MAX: usize = 64;

const _: () = assert!(EVERY.as_secs() >= 1);
const _: () = assert!(SAMPLES_MAX >= 2);
const _: () = assert!(MACHINES_MAX >= 1);

#[derive(Debug, Default)]
pub struct Poll {
    gauges: HashMap<Machine, Gauge>,
    revision: u64,
}

#[derive(Debug, Default)]
struct Gauge {
    heard: Heard,
    asking: bool,
    wanted: bool,
    logged: Option<String>,
    samples: VecDeque<Use>,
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

impl Gauge {
    fn due(&self, now: Instant) -> bool {
        !self.asking && self.heard.next().is_none_or(|next| next <= now)
    }
}

impl Poll {
    #[must_use]
    pub fn ask<'a>(
        &mut self,
        wanted: impl IntoIterator<Item = &'a Machine>,
        now: Instant,
    ) -> Vec<Machine> {
        for gauge in self.gauges.values_mut() {
            gauge.wanted = false;
        }
        for on in wanted {
            if !self.gauges.contains_key(on) && self.gauges.len() >= MACHINES_MAX {
                continue;
            }
            self.gauges.entry(on.clone()).or_default().wanted = true;
        }
        let mut dropped = false;
        self.gauges.retain(|_, gauge| {
            let keep = gauge.wanted || gauge.asking;
            if !keep && (gauge.heard.used().is_some() || !gauge.samples.is_empty()) {
                dropped = true;
            }
            keep
        });
        if dropped {
            self.revision = self.revision.wrapping_add(1);
        }
        assert!(self.gauges.len() <= MACHINES_MAX);
        let mut asked = Vec::new();
        for (on, gauge) in &mut self.gauges {
            if gauge.wanted && gauge.due(now) {
                gauge.asking = true;
                asked.push(on.clone());
            }
        }
        asked
    }

    #[must_use]
    pub fn heard(&mut self, on: &Machine, read: Result<Use, String>, now: Instant) -> bool {
        let gauge = self
            .gauges
            .get_mut(on)
            .expect("a reading is heard only for a machine asked");
        assert!(gauge.asking, "a reading is heard only once it was asked");
        gauge.asking = false;
        if !gauge.wanted {
            let had_data = gauge.heard.used().is_some() || !gauge.samples.is_empty();
            self.gauges.remove(on);
            if had_data {
                self.revision = self.revision.wrapping_add(1);
            }
            return false;
        }
        let before = gauge.heard.used();
        let next = now + EVERY;
        let (heard, observable_changed) = match read {
            Ok(used) => {
                gauge.logged = None;
                if gauge.samples.len() == SAMPLES_MAX {
                    gauge.samples.pop_front();
                }
                gauge.samples.push_back(used);
                (Heard::Read { used, next }, true)
            }
            Err(why) => {
                if gauge.logged.as_ref() != Some(&why) {
                    let machine = on
                        .destination()
                        .map_or_else(|| "this machine".to_owned(), ToString::to_string);
                    log::say(&format!(
                        "the hardware in use on {machine} is unread: {why}"
                    ));
                }
                gauge.logged = Some(why);
                (Heard::Unread { next }, before.is_some())
            }
        };
        gauge.heard = heard;
        if observable_changed {
            self.revision = self.revision.wrapping_add(1);
        }
        assert!(gauge.samples.len() <= SAMPLES_MAX);
        before != gauge.heard.used()
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        let waiting = self.gauges.values().filter(|gauge| !gauge.asking);
        waiting.filter_map(|gauge| gauge.heard.next()).min()
    }

    #[must_use]
    pub fn used(&self, on: &Machine) -> Option<Use> {
        self.gauges.get(on).and_then(|gauge| gauge.heard.used())
    }

    #[must_use]
    pub fn samples(&self, on: &Machine) -> Vec<Use> {
        self.gauges
            .get(on)
            .map(|gauge| gauge.samples.iter().copied().collect())
            .unwrap_or_default()
    }
}

pub fn fetch(folder: &Path, on: &Machine, events: &Events) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let (folder, on) = (folder.to_owned(), on.clone());
    let asked = on.clone();
    slot.run_due(
        events,
        move |used| Event::Hardware { on: asked, used },
        move |due| {
            due.pay(Luned::at(&folder, &on, reach::ANSWER).and_then(|mut luned| luned.hardware()));
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use lune_protocol::telemetry::UsedPermille;

    use super::*;

    fn used(cpu: u16, memory: u16) -> Use {
        Use {
            cpu: UsedPermille::try_new(cpu).unwrap(),
            memory: UsedPermille::try_new(memory).unwrap(),
            disk: Some(UsedPermille::try_new(640).unwrap()),
        }
    }

    fn far() -> Machine {
        Machine::Remote("me@my-vps".parse().unwrap())
    }

    fn asked(poll: &mut Poll, wanted: &[Machine], now: Instant) -> Vec<Machine> {
        let mut asked = poll.ask(wanted, now);
        asked.sort_by_key(|on| format!("{on:?}"));
        asked
    }

    #[test]
    fn a_machine_is_asked_at_once_then_again_only_once_the_last_answer_is_old() {
        let start = Instant::now();
        let mut poll = Poll::default();
        let here = [Machine::Local];
        assert_eq!(asked(&mut poll, &here, start), here);
        assert_eq!(asked(&mut poll, &here, start), []);
        assert_eq!(poll.due(), None);
        assert!(poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(poll.due(), Some(start + EVERY));
        assert_eq!(asked(&mut poll, &here, start + EVERY / 2), []);
        assert_eq!(asked(&mut poll, &here, start + EVERY), here);
        assert!(!poll.heard(&Machine::Local, Ok(used(100, 200)), start + EVERY));
    }

    #[test]
    fn what_is_shown_is_of_the_machines_wanted_and_none_once_it_fails() {
        let start = Instant::now();
        let mut poll = Poll::default();
        assert_eq!(asked(&mut poll, &[Machine::Local], start), [Machine::Local]);
        assert!(poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(poll.used(&Machine::Local), Some(used(100, 200)));
        assert_eq!(poll.used(&far()), None);

        assert_eq!(asked(&mut poll, &[far()], start), [far()]);
        assert_eq!(poll.used(&Machine::Local), None);
        assert!(!poll.heard(&far(), Err("luned does not reach it".to_owned()), start));
        assert_eq!(poll.used(&far()), None);
        assert_eq!(asked(&mut poll, &[far()], start + EVERY), [far()]);
        assert!(poll.heard(&far(), Ok(used(900, 50)), start + EVERY));
        assert_eq!(poll.used(&far()), Some(used(900, 50)));
    }

    #[test]
    fn an_answer_for_a_machine_no_longer_wanted_is_dropped() {
        let start = Instant::now();
        let mut poll = Poll::default();
        assert_eq!(asked(&mut poll, &[Machine::Local], start), [Machine::Local]);
        assert_eq!(asked(&mut poll, &[far()], start), [far()]);
        assert!(!poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        assert_eq!(poll.used(&Machine::Local), None);
        assert_eq!(poll.due(), None);
        assert_eq!(asked(&mut poll, &[Machine::Local], start), [Machine::Local]);
    }

    #[test]
    fn every_machine_wanted_is_asked_and_keeps_its_last_samples_up_to_a_bound() {
        let start = Instant::now();
        let mut poll = Poll::default();
        let both = [Machine::Local, far()];
        let mut now = start;
        for round in 0..SAMPLES_MAX + 3 {
            assert_eq!(asked(&mut poll, &both, now).len(), 2, "round {round}");
            let cpu = u16::try_from(round % 1000).unwrap();
            let _ = poll.heard(&Machine::Local, Ok(used(cpu, 1)), now);
            let _ = poll.heard(&far(), Err("lost".to_owned()), now);
            now += EVERY;
        }
        let samples = poll.samples(&Machine::Local);
        assert_eq!(samples.len(), SAMPLES_MAX);
        assert_eq!(
            samples[0],
            used(3, 1),
            "the oldest samples are let go first"
        );
        assert_eq!(poll.samples(&far()), []);
        assert_eq!(asked(&mut poll, &[far()], now), [far()]);
        assert_eq!(
            poll.samples(&Machine::Local),
            [],
            "a machine let go forgets its samples"
        );
    }

    #[test]
    fn revision_advances_on_samples_lost_readings_and_evictions() {
        let start = Instant::now();
        let mut poll = Poll::default();
        let rev0 = poll.revision();

        assert_eq!(asked(&mut poll, &[Machine::Local], start), [Machine::Local]);
        assert_eq!(poll.revision(), rev0);

        assert!(poll.heard(&Machine::Local, Ok(used(100, 200)), start));
        let rev1 = poll.revision();
        assert_ne!(rev1, rev0);

        assert_eq!(
            asked(&mut poll, &[Machine::Local], start + EVERY),
            [Machine::Local]
        );
        assert!(!poll.heard(&Machine::Local, Ok(used(100, 200)), start + EVERY));
        let rev2 = poll.revision();
        assert_ne!(rev2, rev1, "a repeated sample still extends the sparkline");

        assert_eq!(asked(&mut poll, &[far()], start + EVERY), [far()]);
        let rev3 = poll.revision();
        assert_ne!(rev3, rev2, "evicting a read machine invalidates caches");

        assert!(!poll.heard(&far(), Err("unreachable".to_owned()), start + EVERY));
        assert_eq!(
            poll.revision(),
            rev3,
            "an error on an unread machine leaves readings unchanged"
        );

        assert_eq!(asked(&mut poll, &[far()], start + EVERY * 2), [far()]);
        assert!(poll.heard(&far(), Ok(used(400, 500)), start + EVERY * 2));
        let rev4 = poll.revision();
        assert_ne!(rev4, rev3);

        assert_eq!(asked(&mut poll, &[far()], start + EVERY * 3), [far()]);
        assert!(poll.heard(&far(), Err("lost".to_owned()), start + EVERY * 3));
        let rev5 = poll.revision();
        assert_ne!(rev5, rev4, "losing a previous reading invalidates caches");
    }
}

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

const LOADED_PERMILLE: u16 = 800;

const OFFLOAD_HEADROOM_PERMILLE: u16 = 100;

const _: () = assert!(EVERY.as_secs() >= 1);
const _: () = assert!(SAMPLES_MAX >= 2);
const _: () = assert!(MACHINES_MAX >= 1);
const _: () = assert!(LOADED_PERMILLE <= 1000);
const _: () = assert!(OFFLOAD_HEADROOM_PERMILLE > 0);
const _: () = assert!(OFFLOAD_HEADROOM_PERMILLE <= LOADED_PERMILLE);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffloadCandidate {
    pub on: Machine,
    pub used: Use,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffloadOffer {
    pub target: Use,
    pub suggested: OffloadCandidate,
}

#[must_use]
const fn peak_permille(used: Use) -> u16 {
    let cpu = used.cpu.get();
    let memory = used.memory.get();
    if cpu >= memory { cpu } else { memory }
}

#[must_use]
const fn is_loaded(used: Use) -> bool {
    peak_permille(used) >= LOADED_PERMILLE
}

#[must_use]
fn suggest_offload<'a>(
    target: &Machine,
    target_used: Use,
    peers: impl IntoIterator<Item = (&'a Machine, Use)>,
) -> Option<OffloadOffer> {
    if !is_loaded(target_used) {
        return None;
    }
    let target_peak = peak_permille(target_used);
    let suggested = peers
        .into_iter()
        .take(MACHINES_MAX)
        .filter(|(peer, _)| *peer != target)
        .filter(|(_, used)| {
            let peer_peak = peak_permille(*used);
            peer_peak < LOADED_PERMILLE && peer_peak + OFFLOAD_HEADROOM_PERMILLE <= target_peak
        })
        .min_by_key(|(_, used)| {
            (
                peak_permille(*used),
                u32::from(used.cpu.get()) + u32::from(used.memory.get()),
            )
        })
        .map(|(on, used)| OffloadCandidate {
            on: on.clone(),
            used,
        })?;
    assert_ne!(&suggested.on, target);
    assert!(!is_loaded(suggested.used));
    assert!(target_peak - peak_permille(suggested.used) >= OFFLOAD_HEADROOM_PERMILLE);
    Some(OffloadOffer {
        target: target_used,
        suggested,
    })
}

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

    #[must_use]
    pub fn suggest_offload<'a>(
        &self,
        target: &Machine,
        peers: impl IntoIterator<Item = &'a Machine>,
        now: Instant,
    ) -> Option<OffloadOffer> {
        let fresh = |on: &Machine| {
            let gauge = self.gauges.get(on)?;
            match gauge.heard {
                Heard::Read { used, next } if gauge.wanted && now < next => Some(used),
                _ => None,
            }
        };
        let target_used = fresh(target)?;
        if !is_loaded(target_used) {
            return None;
        }
        let readings = peers
            .into_iter()
            .take(MACHINES_MAX)
            .filter_map(|peer| fresh(peer).map(|used| (peer, used)));
        suggest_offload(target, target_used, readings)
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

    fn peer(name: &str) -> Machine {
        Machine::Remote(name.parse().unwrap())
    }

    #[test]
    fn pressure_threshold_triggers_at_eight_hundred_permille_on_cpu_or_memory() {
        assert!(!is_loaded(used(0, 0)));
        assert!(!is_loaded(used(799, 799)));
        assert!(is_loaded(used(800, 100)));
        assert!(is_loaded(used(100, 800)));
        assert!(is_loaded(used(950, 920)));
        assert_eq!(peak_permille(used(420, 810)), 810);
        assert_eq!(peak_permille(used(850, 300)), 850);
    }

    #[test]
    fn offload_picks_lowest_peak_peer_below_threshold_with_sufficient_headroom() {
        let alpha = peer("me@alpha");
        let beta = peer("me@beta");
        let gamma = peer("me@gamma");

        let offer = suggest_offload(
            &Machine::Local,
            used(860, 400),
            [
                (&Machine::Local, used(100, 100)),
                (&alpha, used(500, 200)),
                (&beta, used(300, 450)),
                (&gamma, used(450, 200)),
            ],
        );
        assert_eq!(
            offer,
            Some(OffloadOffer {
                target: used(860, 400),
                suggested: OffloadCandidate {
                    on: gamma,
                    used: used(450, 200),
                },
            })
        );
    }

    #[test]
    fn offload_suppresses_when_target_is_unloaded_or_peers_lack_headroom() {
        let alpha = peer("me@alpha");
        let beta = peer("me@beta");

        assert_eq!(
            suggest_offload(&Machine::Local, used(799, 799), [(&alpha, used(100, 100))]),
            None
        );

        assert_eq!(
            suggest_offload(
                &Machine::Local,
                used(800, 300),
                [(&alpha, used(701, 100)), (&beta, used(200, 750))],
            ),
            None
        );

        let exact_headroom =
            suggest_offload(&Machine::Local, used(800, 300), [(&alpha, used(700, 100))]);
        assert_eq!(
            exact_headroom.map(|offer| offer.suggested.on),
            Some(alpha.clone())
        );

        assert_eq!(
            suggest_offload(&Machine::Local, used(950, 400), [(&alpha, used(800, 100))]),
            None
        );
    }

    #[test]
    fn poll_suggest_offload_uses_only_fresh_cached_readings() {
        let start = Instant::now();
        let mut poll = Poll::default();
        let alpha = peer("me@alpha");
        let beta = peer("me@beta");
        let machines = [Machine::Local, alpha.clone(), beta.clone()];

        assert_eq!(
            poll.suggest_offload(&Machine::Local, &machines, start),
            None
        );

        assert_eq!(poll.ask(&machines, start).len(), machines.len());
        assert!(poll.heard(&Machine::Local, Ok(used(850, 400)), start));
        assert!(!poll.heard(&alpha, Err("unreachable".to_owned()), start));
        assert_eq!(
            poll.suggest_offload(&Machine::Local, &machines, start),
            None
        );

        assert!(poll.heard(&beta, Ok(used(300, 250)), start));
        assert_eq!(
            poll.suggest_offload(&Machine::Local, &machines, start),
            Some(OffloadOffer {
                target: used(850, 400),
                suggested: OffloadCandidate {
                    on: beta.clone(),
                    used: used(300, 250),
                },
            })
        );

        let due = start + EVERY;
        assert!(
            poll.suggest_offload(&Machine::Local, &machines, due)
                .is_none()
        );
        assert_eq!(poll.ask(&machines, due).len(), machines.len());
        assert!(poll.heard(&Machine::Local, Ok(used(920, 400)), due));
        assert_eq!(poll.used(&beta), Some(used(300, 250)));
        assert!(
            poll.suggest_offload(&Machine::Local, &machines, due)
                .is_none()
        );
        assert!(poll.heard(&beta, Ok(used(200, 100)), due));
        assert!(
            poll.suggest_offload(&Machine::Local, &machines, due)
                .is_some()
        );
        let next = due + EVERY;
        assert_eq!(poll.ask(&machines, next).len(), 2);
        assert!(poll.heard(&beta, Ok(used(300, 100)), next));
        assert!(
            poll.suggest_offload(&Machine::Local, &machines, next)
                .is_none()
        );
    }
}

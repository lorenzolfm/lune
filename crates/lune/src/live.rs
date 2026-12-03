use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use lune_domain::projects::ViewId;

use crate::ledger::{Key, Mark, Session};
use crate::machines::Machine;

pub const GONE: Duration = Duration::from_secs(10);

#[derive(Debug, Default, PartialEq)]
pub struct Lists {
    projects: HashMap<Session, HashMap<Machine, HashSet<ViewId>>>,
    unsure: HashSet<Machine>,
}

impl Lists {
    pub fn lists<V: IntoIterator<Item = ViewId>>(
        &mut self,
        machine: &Machine,
        sessions: impl IntoIterator<Item = (Session, V)>,
        whole: bool,
    ) {
        for (session, views) in sessions {
            self.projects
                .entry(session)
                .or_default()
                .insert(machine.clone(), views.into_iter().collect());
        }
        if !whole {
            self.unsure.insert(machine.clone());
        }
    }

    pub fn unreached(&mut self, machine: &Machine) {
        self.unsure.insert(machine.clone());
    }
}

fn gone_at(since: Instant) -> Instant {
    since + GONE
}

pub enum Heard<'a> {
    Live(Vec<&'a Machine>),
    Missing(Vec<&'a Machine>),
    Unlisted,
}

pub trait Runs: Mark {
    fn heard(self, live: &Lists) -> Heard<'_>;
}

impl Runs for Session {
    fn heard(self, live: &Lists) -> Heard<'_> {
        match live.projects.get(&self) {
            Some(machines) if !machines.is_empty() => Heard::Live(machines.keys().collect()),
            _ => Heard::Unlisted,
        }
    }
}

impl Runs for Key {
    fn heard(self, live: &Lists) -> Heard<'_> {
        let Some(machines) = live.projects.get(&self.session) else {
            return Heard::Unlisted;
        };
        let on: Vec<&Machine> = machines
            .iter()
            .filter_map(|(machine, views)| views.contains(&self.view).then_some(machine))
            .collect();
        if !on.is_empty() {
            Heard::Live(on)
        } else if !machines.is_empty() {
            Heard::Missing(machines.keys().collect())
        } else {
            Heard::Unlisted
        }
    }
}

#[derive(Debug)]
pub struct Missing<R> {
    since: BTreeMap<R, Instant>,
    ran_on: BTreeMap<R, HashSet<Machine>>,
}

impl<R> Default for Missing<R> {
    fn default() -> Self {
        Missing {
            since: BTreeMap::new(),
            ran_on: BTreeMap::new(),
        }
    }
}

impl<R: Runs> Missing<R> {
    pub fn due(&self) -> Option<Instant> {
        self.since.values().min().copied().map(gone_at)
    }

    pub fn gone(&mut self, kept: &BTreeSet<R>, live: Option<&Lists>, at: Instant) -> BTreeSet<R> {
        self.since.retain(|mark, _| kept.contains(mark));
        self.ran_on.retain(|mark, _| kept.contains(mark));
        let Some(live) = live else {
            self.since.clear();
            return BTreeSet::new();
        };
        let mut gone = BTreeSet::new();
        for mark in kept {
            match mark.heard(live) {
                Heard::Live(machines) => {
                    self.ran_on
                        .insert(*mark, machines.into_iter().cloned().collect());
                    self.since.remove(mark);
                    continue;
                }
                Heard::Missing(machines) => {
                    self.ran_on
                        .entry(*mark)
                        .or_insert_with(|| machines.into_iter().cloned().collect());
                }
                Heard::Unlisted => {}
            }
            let unsure = match self.ran_on.get(mark) {
                Some(machines) => machines.iter().any(|machine| live.unsure.contains(machine)),
                None => !live.unsure.is_empty(),
            };
            if unsure {
                self.since.remove(mark);
                continue;
            }
            let since = *self.since.entry(*mark).or_insert(at);
            if gone_at(since) <= at {
                gone.insert(*mark);
            }
        }
        for mark in &gone {
            self.since.remove(mark);
            self.ran_on.remove(mark);
        }
        assert!(
            self.due().is_none_or(|due| due > at),
            "a missing mark that is due goes"
        );
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(n: u64) -> Session {
        Session::Project(lune_domain::projects::ProjectId::of(n).unwrap())
    }

    fn lists<const N: usize>(machines: [(&Machine, &[Session], bool); N]) -> Lists {
        let mut live = Lists::default();
        for (machine, sessions, whole) in machines {
            live.lists(
                machine,
                sessions.iter().map(|session| (*session, [])),
                whole,
            );
        }
        live
    }

    #[test]
    fn a_session_ends_by_the_list_of_the_machine_it_ran_on() {
        let (here, vps) = (Machine::Local, Machine::Remote("me@vps".parse().unwrap()));
        let [mine, its, unheard] = [1, 2, 3].map(session);
        let kept = BTreeSet::from([mine, its, unheard]);
        let mut missing = Missing::default();
        let start = Instant::now();
        let both = lists([(&here, &[mine], true), (&vps, &[its], true)]);
        assert!(missing.gone(&kept, Some(&both), start).is_empty());

        let unreached = lists([(&here, &[], true), (&vps, &[], false)]);
        assert!(missing.gone(&kept, Some(&unreached), start).is_empty());
        let gone = missing.gone(&kept, Some(&unreached), start + GONE);
        assert_eq!(gone, BTreeSet::from([mine]));

        let kept = BTreeSet::from([its, unheard]);
        let forgotten = lists([(&here, &[], true)]);
        assert!(
            missing
                .gone(&kept, Some(&forgotten), start + GONE * 2)
                .is_empty()
        );
        assert_eq!(
            missing.gone(&kept, Some(&forgotten), start + GONE * 3),
            kept
        );
    }

    #[test]
    fn overlapping_sessions_across_machines_keep_each_machines_views() {
        let (here, vps) = (Machine::Local, Machine::Remote("me@vps".parse().unwrap()));
        let shared = session(1);
        let key = |view: u64| Key {
            session: shared,
            view: ViewId::of(view).unwrap(),
        };
        let (both_have, only_local, closed) = (key(1), key(2), key(3));
        let kept = BTreeSet::from([both_have, only_local, closed]);
        let mut missing = Missing::default();
        let start = Instant::now();

        let mut live = Lists::default();
        live.lists(
            &here,
            [(shared, [ViewId::of(1).unwrap(), ViewId::of(2).unwrap()])],
            true,
        );
        live.lists(&vps, [(shared, [ViewId::of(1).unwrap()])], true);

        assert!(missing.gone(&kept, Some(&live), start).is_empty());
        assert_eq!(
            missing.gone(&kept, Some(&live), start + GONE),
            BTreeSet::from([closed]),
            "a remote project with the same id does not overwrite local views"
        );

        let kept = BTreeSet::from([both_have, only_local]);
        let mut vps_away = Lists::default();
        vps_away.lists(&here, [(shared, [ViewId::of(2).unwrap()])], true);
        vps_away.unreached(&vps);
        assert!(
            missing
                .gone(&kept, Some(&vps_away), start + GONE * 2)
                .is_empty()
        );
        assert!(
            missing
                .gone(&kept, Some(&vps_away), start + GONE * 3)
                .is_empty(),
            "a view that also ran on an unreached remote stays kept until it is reached"
        );
    }
}

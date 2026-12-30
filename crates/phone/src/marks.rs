use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lune_domain::rows::Told;
use lune_protocol::agent_status::AgentStatus;
use lune_protocol::clock::ClockOffset;
use lune_protocol::made::Made;
use lune_protocol::shell::{Doing, Ending, Front};

use crate::api;
use crate::model::{Agent, Held, Machine, TerminalKey, View, Worktree};

pub const VISITS_MAX: usize = 512;

const LONG: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Mark {
    Waiting,
    Idle,
    Finished,
    Busy,
    Error,
    Failed,
    Shell,
    Other { letter: String },
    Unreported,
    Passed,
    Broke,
    Ran,
}

pub(crate) enum Read {
    Shows(Mark),
    Clears,
}

impl Read {
    fn shown(self) -> Option<Mark> {
        match self {
            Read::Shows(mark) => Some(mark),
            Read::Clears => None,
        }
    }
}

impl Mark {
    pub(crate) fn read(&self) -> Option<Read> {
        match self {
            Mark::Finished => Some(Read::Shows(Mark::Idle)),
            Mark::Failed => Some(Read::Shows(Mark::Error)),
            Mark::Passed | Mark::Broke | Mark::Ran => Some(Read::Clears),
            Mark::Waiting
            | Mark::Idle
            | Mark::Busy
            | Mark::Error
            | Mark::Shell
            | Mark::Other { .. }
            | Mark::Unreported => None,
        }
    }

    pub(crate) fn is_news(&self) -> bool {
        self.read().is_some()
    }
}

#[uniffi::export]
#[must_use]
pub fn mark_is_news(mark: &Mark) -> bool {
    mark.is_news()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Stamp {
    pub mark: Mark,
    pub since: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Tally {
    pub waiting: u32,
    pub dots: u32,
    pub busy: u32,
}

impl Tally {
    fn of(marks: impl Iterator<Item = Mark>) -> Tally {
        marks.fold(Tally::default(), |tally, mark| {
            tally.plus(Tally {
                waiting: u32::from(mark == Mark::Waiting),
                dots: u32::from(mark.is_news()),
                busy: u32::from(mark == Mark::Busy),
            })
        })
    }

    fn sum(tallies: impl Iterator<Item = Tally>) -> Tally {
        tallies.fold(Tally::default(), Tally::plus)
    }

    fn plus(self, other: Tally) -> Tally {
        let counted = "a tally counts fewer views than a u32 holds";
        Tally {
            waiting: self.waiting.checked_add(other.waiting).expect(counted),
            dots: self.dots.checked_add(other.dots).expect(counted),
            busy: self.busy.checked_add(other.busy).expect(counted),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Badge {
    Waiting { count: u32 },
    New,
    Busy,
}

#[uniffi::export]
#[must_use]
pub fn badge_of(tally: Tally, folded: bool) -> Option<Badge> {
    if tally.waiting > 0 {
        return Some(Badge::Waiting {
            count: tally.waiting,
        });
    }
    if folded && tally.dots > 0 {
        return Some(Badge::New);
    }
    if folded && tally.busy > 0 {
        return Some(Badge::Busy);
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Visit {
    pub machine: String,
    pub terminal: String,
    pub at: SystemTime,
}

#[derive(Debug, Default, PartialEq, Eq, uniffi::Object)]
pub struct Visits {
    kept: Vec<Visit>,
}

#[uniffi::export]
impl Visits {
    #[uniffi::constructor]
    #[must_use]
    pub fn kept(visits: Vec<Visit>) -> Arc<Visits> {
        Arc::new(Visits::newest(visits))
    }

    #[must_use]
    pub fn noted(&self, terminal: &TerminalKey, at: SystemTime) -> Arc<Visits> {
        let mut visits = Vec::with_capacity(self.kept.len() + 1);
        visits.extend(self.kept.iter().cloned());
        visits.push(Visit {
            machine: terminal.machine(),
            terminal: terminal.visit_key(),
            at,
        });
        Visits::kept(visits)
    }

    #[must_use]
    pub fn listed(&self) -> Vec<Visit> {
        self.kept.clone()
    }
}

impl Visits {
    fn newest(mut visits: Vec<Visit>) -> Visits {
        visits.sort_by_key(|visit| Reverse(visit.at));
        let mut seen: HashSet<(String, String)> = HashSet::with_capacity(VISITS_MAX);
        let mut kept: Vec<Visit> = Vec::with_capacity(visits.len().min(VISITS_MAX));
        for visit in visits {
            if kept.len() == VISITS_MAX {
                break;
            }
            if seen.insert((visit.machine.clone(), visit.terminal.clone())) {
                kept.push(visit);
            }
        }
        assert!(kept.len() <= VISITS_MAX);
        assert_eq!(seen.len(), kept.len());
        Visits { kept }
    }
}

pub(crate) type Spot = (NonZeroU32, Made);

pub(crate) fn of_agent(agent: &api::Agent, offset: ClockOffset) -> Stamp {
    let status = AgentStatus::of_api(agent);
    let standing = match &status {
        AgentStatus::Blocked { .. } => Mark::Waiting,
        AgentStatus::Idle | AgentStatus::Stopped | AgentStatus::Done { .. } => Mark::Idle,
        AgentStatus::Working => Mark::Busy,
        AgentStatus::Error { .. } => Mark::Error,
        AgentStatus::Shell => Mark::Shell,
        AgentStatus::Other(word) => {
            initial(word.as_str()).map_or(Mark::Unreported, |letter| Mark::Other { letter })
        }
        AgentStatus::Unreported => Mark::Unreported,
    };
    let since = agent
        .status_since
        .and_then(|since| SystemTime::try_from(since).ok())
        .map(|since| offset.rebase_system_time(since));
    let ended = since.is_some() && (status.is_finished_turn() || standing == Mark::Error);
    let mark = match standing {
        Mark::Error if ended => Mark::Failed,
        Mark::Idle if ended => Mark::Finished,
        standing => standing,
    };
    Stamp { mark, since }
}

pub(crate) fn of_shell(told: &Told, offset: ClockOffset) -> Option<Stamp> {
    let doing = match told {
        Told::Unhooked => return None,
        Told::Unread => {
            return Some(Stamp {
                mark: Mark::Unreported,
                since: None,
            });
        }
        Told::Doing(doing) => doing,
    };
    let result = match doing {
        Doing::Going { since, front, .. } => {
            let mark = match front {
                Front::Working => Mark::Busy,
                Front::Asking => Mark::Waiting,
                Front::Interactive => return None,
            };
            Some(Stamp {
                mark,
                since: Some(offset.rebase_system_time(*since)),
            })
        }
        Doing::Ended {
            at, ending, took, ..
        } => {
            if *took < LONG {
                return None;
            }
            let mark = match ending {
                Some(Ending::Exited(0)) => Mark::Passed,
                Some(Ending::Exited(_)) => Mark::Broke,
                Some(Ending::Resumed) | None => Mark::Ran,
            };
            Some(Stamp {
                mark,
                since: Some(offset.rebase_system_time(*at)),
            })
        }
        Doing::Stopped { .. } | Doing::Ready => None,
    };
    if let Some(stamp) = &result
        && stamp.mark.is_news()
    {
        assert!(stamp.since.is_some(), "shell news carries when it ended");
    }
    result
}

fn initial(word: &str) -> Option<String> {
    let initial = word.trim().chars().next()?.to_uppercase().next()?;
    Some(initial.to_string())
}

pub(crate) struct Visited<'a> {
    at: HashMap<(&'a str, &'a str), SystemTime>,
}

impl<'a> Visited<'a> {
    pub(crate) fn of(visits: &'a Visits) -> Visited<'a> {
        let at: HashMap<(&str, &str), SystemTime> = visits
            .kept
            .iter()
            .map(|visit| ((visit.machine.as_str(), visit.terminal.as_str()), visit.at))
            .collect();
        assert_eq!(
            at.len(),
            visits.kept.len(),
            "the phone keeps a visit a terminal"
        );
        Visited { at }
    }

    fn read(&self, terminal: &TerminalKey, mark: &Mark, since: Option<SystemTime>) -> Option<Read> {
        let read = mark.read()?;
        let ended = since.expect("news has the time it ended");
        let visit_key = terminal.visit_key();
        let spot = (terminal.machine_name(), visit_key.as_str());
        let seen = self.at.get(&spot).is_some_and(|at| *at >= ended);
        seen.then_some(read)
    }
}

pub(crate) fn read_agent(mut agent: Agent, visited: &Visited<'_>) -> Agent {
    let read = match agent.terminal.as_ref() {
        Some(terminal) => visited.read(terminal, &agent.mark, agent.since),
        None => agent.mark.read(),
    };
    if let Some(read) = read {
        agent.mark = read
            .shown()
            .expect("an agent's news reads as a mark of its own");
    }
    agent
}

pub(crate) fn read_machine(mut machine: Machine, visited: &Visited<'_>) -> Machine {
    if let Some(orch) = &mut machine.main_orchestrator {
        read_view(&mut orch.view, visited);
    }
    if let Held::Kept { projects } = &mut machine.held {
        for project in projects {
            if let Some(orch) = &mut project.orchestrator {
                read_view(&mut orch.view, visited);
            }
            for worktree in project.holds.worktrees_mut() {
                for view in &mut worktree.views {
                    read_view(view, visited);
                }
            }
        }
    }
    tallied(&mut machine);
    machine
}

fn read_view(view: &mut View, visited: &Visited<'_>) {
    let Some(stamp) = &view.stamp else {
        return;
    };
    let terminal = view.key().expect("a stamped view has its terminal's key");
    if let Some(read) = visited.read(terminal, &stamp.mark, stamp.since) {
        let since = stamp.since;
        view.stamp = read.shown().map(|mark| Stamp { mark, since });
    }
}

fn view_tally(view: &View) -> Tally {
    Tally::of(view.stamp.iter().map(|stamp| stamp.mark.clone()))
}

pub(crate) fn tallied(machine: &mut Machine) {
    let main_tally = machine
        .main_orchestrator
        .as_ref()
        .map_or_else(Tally::default, |orch| view_tally(&orch.view));
    let Held::Kept { projects } = &mut machine.held else {
        machine.tally = main_tally;
        return;
    };
    for project in projects.iter_mut() {
        for worktree in project.holds.worktrees_mut() {
            worktree.tally = worktree_tally(worktree);
        }
        let orch_tally = project
            .orchestrator
            .as_ref()
            .map_or_else(Tally::default, |orch| view_tally(&orch.view));
        project.tally = Tally::sum(
            std::iter::once(orch_tally).chain(project.holds.worktrees().iter().map(|it| it.tally)),
        );
    }
    machine.tally =
        Tally::sum(std::iter::once(main_tally).chain(projects.iter().map(|it| it.tally)));
}

fn worktree_tally(worktree: &Worktree) -> Tally {
    let marks = worktree
        .views
        .iter()
        .filter_map(|view| view.stamp.as_ref())
        .map(|stamp| stamp.mark.clone());
    Tally::of(marks)
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn visit(machine: &str, terminal: &str, secs: u64) -> Visit {
        Visit {
            machine: machine.to_owned(),
            terminal: terminal.to_owned(),
            at: at(secs),
        }
    }

    #[test]
    fn a_waiting_view_badges_its_worktree_folded_or_not_and_news_or_work_only_folded() {
        let tally = |waiting, dots, busy| Tally {
            waiting,
            dots,
            busy,
        };
        let badges = [
            (tally(2, 1, 1), false, Some(Badge::Waiting { count: 2 })),
            (tally(2, 1, 1), true, Some(Badge::Waiting { count: 2 })),
            (tally(0, 1, 1), false, None),
            (tally(0, 1, 1), true, Some(Badge::New)),
            (tally(0, 0, 3), true, Some(Badge::Busy)),
            (tally(0, 0, 0), true, None),
        ];
        for (tally, folded, badge) in badges {
            assert_eq!(badge_of(tally, folded), badge, "{tally:?} folded {folded}");
        }
    }

    #[test]
    fn the_phone_keeps_the_last_visit_to_each_terminal_newest_first_and_at_most_its_bound() {
        let kept = Visits::kept(vec![
            visit("nixos", "1-7", 10),
            visit("mac", "1-7", 5),
            visit("nixos", "1-7", 30),
            visit("nixos", "2-7", 20),
        ]);
        assert_eq!(
            kept.listed(),
            [
                visit("nixos", "1-7", 30),
                visit("nixos", "2-7", 20),
                visit("mac", "1-7", 5)
            ]
        );
        let many: Vec<Visit> = (0..=u64::try_from(VISITS_MAX).unwrap())
            .map(|it| visit("nixos", &it.to_string(), it))
            .collect();
        let kept = Visits::kept(many).listed();
        assert_eq!(kept.len(), VISITS_MAX);
        assert_eq!(kept.last(), Some(&visit("nixos", "1", 1)));
    }

    #[test]
    fn visiting_clears_unread_under_leading_and_lagging_remote_clock_skew() {
        use lune_protocol::clock::ClockSkew;
        use prost_types::Timestamp;

        let phone_now = at(10_000);
        let key = TerminalKey::of(
            "nixos",
            &api::TerminalKey {
                id: 7,
                made_at: Some(Timestamp::from(at(1_000))),
            },
        )
        .unwrap();

        let mut clock = ClockSkew::new();
        let leading_server = phone_now + Duration::from_mins(5);
        let leading_ended = leading_server - Duration::from_secs(12);
        let offset = clock.observe(phone_now, Some(Timestamp::from(leading_server)));
        let stamp = of_agent(
            &api::Agent {
                reported_status: Some(api::agent::ReportedStatus::Done(api::DoneStatus::default())),
                status_since: Some(Timestamp::from(leading_ended)),
                ..api::Agent::default()
            },
            offset,
        );
        assert_eq!(stamp.mark, Mark::Finished);
        assert_eq!(stamp.since, Some(phone_now - Duration::from_secs(12)));

        let visits = Visits::default().noted(&key, stamp.since.unwrap());
        let visited = Visited::of(&visits);
        assert!(visited.read(&key, &stamp.mark, stamp.since).is_some());

        let legacy_stamp = of_agent(
            &api::Agent {
                reported_status: Some(api::agent::ReportedStatus::Done(api::DoneStatus::default())),
                status_since: Some(Timestamp::from(leading_ended)),
                ..api::Agent::default()
            },
            ClockOffset::ZERO,
        );
        let legacy_visits = Visits::default().noted(&key, legacy_stamp.since.unwrap());
        assert!(
            Visited::of(&legacy_visits)
                .read(&key, &legacy_stamp.mark, legacy_stamp.since)
                .is_some()
        );

        let after_reconnect = phone_now + Duration::from_secs(20);
        let lagging_server = after_reconnect - Duration::from_mins(5);
        let lagging_ended = lagging_server - Duration::from_secs(5);
        let lagging_offset = clock.observe(after_reconnect, Some(Timestamp::from(lagging_server)));
        let next_stamp = of_agent(
            &api::Agent {
                reported_status: Some(api::agent::ReportedStatus::Done(api::DoneStatus::default())),
                status_since: Some(Timestamp::from(lagging_ended)),
                ..api::Agent::default()
            },
            lagging_offset,
        );
        assert_eq!(
            next_stamp.since,
            Some(after_reconnect - Duration::from_secs(5))
        );
        assert!(
            visited
                .read(&key, &next_stamp.mark, next_stamp.since)
                .is_none()
        );

        let next_visits = visits.noted(&key, next_stamp.since.unwrap());
        assert!(
            Visited::of(&next_visits)
                .read(&key, &next_stamp.mark, next_stamp.since)
                .is_some()
        );
    }
}

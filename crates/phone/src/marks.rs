use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::time::{Duration, SystemTime};

use lune_protocol::agent_status::AgentStatus;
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
    Ran,
}

impl Mark {
    pub(crate) fn is_news(&self) -> bool {
        matches!(
            self,
            Mark::Finished | Mark::Passed | Mark::Failed | Mark::Ran
        )
    }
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

#[uniffi::export]
#[must_use]
pub fn visits_kept(mut visits: Vec<Visit>) -> Vec<Visit> {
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
    kept
}

pub(crate) type Spot = (NonZeroU32, Made);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum News {
    Agent { ended: SystemTime, read: Mark },
    Shell { ended: SystemTime },
}

impl News {
    fn ended(&self) -> SystemTime {
        match self {
            News::Agent { ended, .. } | News::Shell { ended } => *ended,
        }
    }
}

pub(crate) type NewsAt = HashMap<Spot, News>;

pub(crate) fn of_agent(agent: &api::Agent) -> (Stamp, Option<News>) {
    let status = AgentStatus::of_api(agent);
    let read = match &status {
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
        .and_then(|since| SystemTime::try_from(since).ok());
    let ended = since.filter(|_| status.is_finished_turn() || read == Mark::Error);
    let Some(ended) = ended else {
        return stamped(Stamp { mark: read, since }, None);
    };
    let mark = if read == Mark::Error {
        Mark::Failed
    } else {
        Mark::Finished
    };
    stamped(Stamp { mark, since }, Some(News::Agent { ended, read }))
}

pub(crate) fn of_shell(shell: Option<&api::Shell>) -> Option<(Stamp, Option<News>)> {
    let Ok(doing) = Doing::of_api(shell?) else {
        let unread = Stamp {
            mark: Mark::Unreported,
            since: None,
        };
        return Some(stamped(unread, None));
    };
    match doing {
        Doing::Going { since, front, .. } => {
            let mark = match front {
                Front::Working => Mark::Busy,
                Front::Asking => Mark::Waiting,
                Front::Interactive => return None,
            };
            let since = Some(since);
            Some(stamped(Stamp { mark, since }, None))
        }
        Doing::Ended {
            at, ending, took, ..
        } => {
            if took < LONG {
                return None;
            }
            let mark = match ending {
                Some(Ending::Exited(0)) => Mark::Passed,
                Some(Ending::Exited(_)) => Mark::Failed,
                Some(Ending::Resumed) | None => Mark::Ran,
            };
            let stamp = Stamp {
                mark,
                since: Some(at),
            };
            Some(stamped(stamp, Some(News::Shell { ended: at })))
        }
        Doing::Stopped { .. } | Doing::Ready => None,
    }
}

fn stamped(stamp: Stamp, news: Option<News>) -> (Stamp, Option<News>) {
    assert_eq!(
        news.is_some(),
        stamp.mark.is_news(),
        "a mark is news exactly when what it shows ended"
    );
    if let Some(News::Agent { read, .. }) = &news {
        assert!(!read.is_news(), "news reads as a mark that is not news");
    }
    (stamp, news)
}

fn initial(word: &str) -> Option<String> {
    let initial = word.trim().chars().next()?.to_uppercase().next()?;
    Some(initial.to_string())
}

pub(crate) struct Visited<'a> {
    at: HashMap<(&'a str, &'a str), SystemTime>,
}

impl<'a> Visited<'a> {
    pub(crate) fn of(visits: &'a [Visit]) -> Visited<'a> {
        assert!(
            visits.len() <= VISITS_MAX,
            "the phone keeps {VISITS_MAX} visits at the most"
        );
        let mut at: HashMap<(&str, &str), SystemTime> = HashMap::with_capacity(visits.len());
        for visit in visits {
            let spot = (visit.machine.as_str(), visit.terminal.as_str());
            let last = at.entry(spot).or_insert(visit.at);
            *last = (*last).max(visit.at);
        }
        Visited { at }
    }

    fn is_read(&self, terminal: &TerminalKey, news: &News) -> bool {
        let visit_key = terminal.visit_key();
        let spot = (terminal.machine_name(), visit_key.as_str());
        self.at.get(&spot).is_some_and(|at| *at >= news.ended())
    }
}

pub(crate) fn read_agent(mut agent: Agent, news_at: &NewsAt, visited: &Visited<'_>) -> Agent {
    let Some(terminal) = agent.terminal.as_ref() else {
        return agent;
    };
    if !agent.mark.is_news() {
        return agent;
    }
    let news = news_at
        .get(&terminal.spot())
        .expect("an agent's news is noted under its terminal");
    if !visited.is_read(terminal, news) {
        return agent;
    }
    let News::Agent { read, .. } = news else {
        panic!("a terminal with an agent notes the agent's news, not its shell's");
    };
    agent.mark = read.clone();
    assert!(!agent.mark.is_news());
    agent
}

pub(crate) fn read_machine(
    mut machine: Machine,
    news_at: &NewsAt,
    visited: &Visited<'_>,
) -> Machine {
    if let Held::Kept { projects } = &mut machine.held {
        for project in projects {
            for worktree in project.holds.worktrees_mut() {
                for view in &mut worktree.views {
                    read_view(view, news_at, visited);
                }
            }
        }
    }
    tallied(&mut machine);
    machine
}

fn read_view(view: &mut View, news_at: &NewsAt, visited: &Visited<'_>) {
    let Some(stamp) = &view.stamp else {
        return;
    };
    if !stamp.mark.is_news() {
        return;
    }
    let since = stamp.since;
    let terminal = view.key().expect("a stamped view has its terminal's key");
    let news = news_at
        .get(&terminal.spot())
        .expect("a view's news is noted under its terminal");
    if !visited.is_read(terminal, news) {
        return;
    }
    view.stamp = match news {
        News::Agent { read, .. } => Some(Stamp {
            mark: read.clone(),
            since,
        }),
        News::Shell { .. } => None,
    };
    assert!(view.stamp.as_ref().is_none_or(|it| !it.mark.is_news()));
}

pub(crate) fn tallied(machine: &mut Machine) {
    let Held::Kept { projects } = &mut machine.held else {
        machine.tally = Tally::default();
        return;
    };
    for project in projects.iter_mut() {
        for worktree in project.holds.worktrees_mut() {
            worktree.tally = worktree_tally(worktree);
        }
        project.tally = Tally::sum(project.holds.worktrees().iter().map(|it| it.tally));
    }
    machine.tally = Tally::sum(projects.iter().map(|it| it.tally));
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
        let kept = visits_kept(vec![
            visit("nixos", "1-7", 10),
            visit("mac", "1-7", 5),
            visit("nixos", "1-7", 30),
            visit("nixos", "2-7", 20),
        ]);
        assert_eq!(
            kept,
            [
                visit("nixos", "1-7", 30),
                visit("nixos", "2-7", 20),
                visit("mac", "1-7", 5)
            ]
        );
        let many: Vec<Visit> = (0..=u64::try_from(VISITS_MAX).unwrap())
            .map(|it| visit("nixos", &it.to_string(), it))
            .collect();
        let kept = visits_kept(many);
        assert_eq!(kept.len(), VISITS_MAX);
        assert_eq!(kept.last(), Some(&visit("nixos", "1", 1)));
    }
}

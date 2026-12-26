use std::time::{Duration, Instant};

use lune_domain::flows::MoveTo;
use lune_domain::projects::WorktreeId;

use crate::machines::Machine;

pub const MOVES_MAX: usize = 64;

pub const HEARD_WITHIN: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowMove {
    pub worktree: WorktreeId,
    pub to: MoveTo,
}

impl FlowMove {
    fn applied_to(self, order: &mut Vec<WorktreeId>) {
        let count = order.len();
        let place = |order: &[WorktreeId], beside| order.iter().position(|it| *it == beside);
        let Some(from) = place(order, self.worktree) else {
            return;
        };
        let to = match self.to {
            MoveTo::First => 0,
            MoveTo::Last => count - 1,
            MoveTo::Before(other) | MoveTo::After(other) => {
                let Some(beside) = place(order, other).filter(|at| *at != from) else {
                    return;
                };
                let without = beside - usize::from(from < beside);
                without + usize::from(matches!(self.to, MoveTo::After(_)))
            }
        };
        let moved = order.remove(from);
        order.insert(to, moved);
        assert_eq!(order.len(), count, "a move keeps every flow");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lands {
    Unanswered,
    HeardBy(Instant),
}

#[derive(Debug)]
struct Pending<T> {
    on: Machine,
    ticket: u64,
    asked: T,
    lands: Lands,
}

#[derive(Debug)]
pub struct Unheard<T> {
    pending: Vec<Pending<T>>,
}

impl<T> Default for Unheard<T> {
    fn default() -> Unheard<T> {
        Unheard {
            pending: Vec::new(),
        }
    }
}

impl<T> Unheard<T> {
    #[must_use]
    pub fn is_full(&self) -> bool {
        assert!(self.pending.len() <= MOVES_MAX);
        self.pending.len() == MOVES_MAX
    }

    pub fn on<'a>(&'a self, on: &'a Machine) -> impl Iterator<Item = &'a T> {
        let of_machine = self.pending.iter().filter(move |it| it.on == *on);
        of_machine.map(|it| &it.asked)
    }

    pub fn ask(&mut self, on: Machine, ticket: u64, asked: T) {
        assert!(
            !self.is_full(),
            "a full list refuses the change before this"
        );
        self.pending.push(Pending {
            on,
            ticket,
            asked,
            lands: Lands::Unanswered,
        });
    }

    pub fn answered(&mut self, ticket: u64, now: Instant) {
        let answered = self
            .pending
            .iter_mut()
            .find(|it| it.ticket == ticket && it.lands == Lands::Unanswered);
        if let Some(answered) = answered {
            answered.lands = Lands::HeardBy(now + HEARD_WITHIN);
        }
    }

    pub fn refused(&mut self, ticket: u64) -> bool {
        let before = self.pending.len();
        self.pending
            .retain(|it| it.ticket != ticket || it.lands != Lands::Unanswered);
        self.pending.len() < before
    }

    pub fn settle(&mut self, is_shown: impl Fn(&Machine, &T) -> bool) {
        self.pending
            .retain(|it| it.lands == Lands::Unanswered || !is_shown(&it.on, &it.asked));
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.pending.len();
        self.pending.retain(|it| match it.lands {
            Lands::Unanswered => true,
            Lands::HeardBy(by) => now < by,
        });
        self.pending.len() < before
    }

    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        let by = self.pending.iter().filter_map(|it| match it.lands {
            Lands::Unanswered => None,
            Lands::HeardBy(by) => Some(by),
        });
        by.min()
    }
}

pub type FlowMoves = Unheard<FlowMove>;

impl Unheard<FlowMove> {
    #[must_use]
    pub fn ticket_of(&self, on: &Machine, worktree: WorktreeId) -> Option<u64> {
        self.pending
            .iter()
            .find(|it| {
                it.lands == Lands::Unanswered && it.on == *on && it.asked.worktree == worktree
            })
            .map(|it| it.ticket)
    }

    #[must_use]
    pub fn order(&self, on: &Machine, heard: &[WorktreeId]) -> Vec<WorktreeId> {
        let mut order = heard.to_vec();
        for asked in self.on(on) {
            asked.applied_to(&mut order);
        }
        assert_eq!(order.len(), heard.len(), "moves only reorder the flows");
        order
    }

    pub fn heard(&mut self, on: &Machine, heard: &[Vec<WorktreeId>]) {
        let mut of_machine = self.pending.iter().filter(|it| it.on == *on);
        let answered = of_machine.all(|it| it.lands != Lands::Unanswered);
        let shown = |line: &Vec<WorktreeId>| self.order(on, line) == *line;
        if answered && heard.iter().all(shown) {
            self.pending.retain(|it| it.on != *on);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn ids(ids: &[u64]) -> Vec<WorktreeId> {
        ids.iter().copied().map(wt).collect()
    }

    fn moved(order: &[u64], worktree: u64, to: MoveTo) -> Vec<WorktreeId> {
        let mut order = ids(order);
        let asked = FlowMove {
            worktree: wt(worktree),
            to,
        };
        asked.applied_to(&mut order);
        let once = order.clone();
        asked.applied_to(&mut order);
        assert_eq!(
            order, once,
            "a move that luned already made changes nothing"
        );
        order
    }

    #[test]
    fn a_move_lands_beside_its_neighbour_and_repeats_without_effect() {
        assert_eq!(moved(&[1, 2, 3], 3, MoveTo::Before(wt(2))), ids(&[1, 3, 2]));
        assert_eq!(moved(&[1, 2, 3], 1, MoveTo::After(wt(2))), ids(&[2, 1, 3]));
        assert_eq!(moved(&[1, 2, 3], 1, MoveTo::After(wt(3))), ids(&[2, 3, 1]));
        assert_eq!(moved(&[1, 2, 3], 3, MoveTo::First), ids(&[3, 1, 2]));
        assert_eq!(moved(&[1, 2, 3], 1, MoveTo::Last), ids(&[2, 3, 1]));
        assert_eq!(moved(&[1, 2, 3], 9, MoveTo::First), ids(&[1, 2, 3]));
        assert_eq!(moved(&[1, 2, 3], 1, MoveTo::After(wt(9))), ids(&[1, 2, 3]));
        assert_eq!(moved(&[1, 2, 3], 1, MoveTo::After(wt(1))), ids(&[1, 2, 3]));
    }

    #[test]
    fn a_move_shows_until_its_order_is_heard_and_a_refused_one_goes_back() {
        let now = Instant::now();
        let on = Machine::Local;
        let up = |other| FlowMove {
            worktree: wt(3),
            to: MoveTo::Before(wt(other)),
        };
        let mut moves = FlowMoves::default();
        moves.ask(on.clone(), 7, up(2));
        assert_eq!(moves.ticket_of(&on, wt(3)), Some(7));
        assert_eq!(moves.ticket_of(&on, wt(2)), None);
        moves.ask(on.clone(), 7, up(1));
        assert_eq!(moves.order(&on, &ids(&[1, 2, 3])), ids(&[3, 1, 2]));

        moves.answered(7, now);
        assert_eq!(moves.due(), Some(now + HEARD_WITHIN));
        moves.heard(&on, &[ids(&[4, 5]), ids(&[1, 3, 2])]);
        assert_eq!(moves.order(&on, &ids(&[1, 3, 2])), ids(&[3, 1, 2]));
        moves.answered(7, now);
        assert_eq!(moves.ticket_of(&on, wt(3)), None);
        assert_eq!(moves.order(&on, &ids(&[1, 2, 3])), ids(&[3, 1, 2]));
        moves.heard(&on, &[ids(&[4, 5]), ids(&[3, 1, 2])]);
        assert_eq!(moves.due(), None);
        assert_eq!(moves.order(&on, &ids(&[1, 2, 3])), ids(&[1, 2, 3]));

        moves.ask(on.clone(), 8, up(1));
        assert!(moves.refused(8));
        assert!(!moves.refused(8));
        assert_eq!(moves.order(&on, &ids(&[1, 2, 3])), ids(&[1, 2, 3]));
    }

    #[test]
    fn an_order_never_heard_gives_way_to_luned_s_and_leaves_other_machines_alone() {
        let now = Instant::now();
        let elsewhere = Machine::Remote("box".parse().unwrap());
        let mut moves = FlowMoves::default();
        let first = FlowMove {
            worktree: wt(2),
            to: MoveTo::First,
        };
        moves.ask(Machine::Local, 1, first);
        assert_eq!(moves.order(&elsewhere, &ids(&[1, 2])), ids(&[1, 2]));
        assert!(!moves.expire(now + HEARD_WITHIN), "luned has not answered");
        moves.answered(1, now);
        assert!(!moves.expire(now));
        assert!(moves.expire(now + HEARD_WITHIN));
        assert_eq!(moves.order(&Machine::Local, &ids(&[1, 2])), ids(&[1, 2]));
    }
}

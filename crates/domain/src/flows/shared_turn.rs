use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use lune_protocol::github::{PullNumber, PullPage};

use super::{
    FLOWS_MAX, FlowPhase, FlowRegistry, FlowRun, LandState, PrSnapshot, PushPlace, PushTurn,
    RebaseResume, WaitTurn, same_pull,
};
use crate::projects::WorktreeId;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SharedRepository {
    key: String,
    host_end: usize,
    owner_end: usize,
}

impl SharedRepository {
    pub fn parse(raw: &str) -> Result<SharedRepository, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("shared_turns entry must not be empty".to_owned());
        }
        let without_scheme = trimmed.strip_prefix("https://").unwrap_or(trimmed);
        let without_slash = without_scheme.trim_end_matches('/');
        let parts: Vec<&str> = without_slash.split('/').collect();
        let (host, owner, name) = match parts.as_slice() {
            [owner, name] if !trimmed.starts_with("https://") => ("github.com", *owner, *name),
            [host, owner, name] => (*host, *owner, *name),
            _ => {
                return Err(format!(
                    "shared_turns entry {raw:?} must be \"owner/repo\" or \"host/owner/repo\""
                ));
            }
        };
        let name = name.strip_suffix(".git").unwrap_or(name);
        let page =
            PullPage::parse(&format!("https://{host}/{owner}/{name}/pull/1")).map_err(|_| {
                format!("shared_turns entry {raw:?} must be \"owner/repo\" or \"host/owner/repo\"")
            })?;
        Ok(SharedRepository::of_page(&page))
    }

    #[must_use]
    pub fn of_page(page: &PullPage) -> SharedRepository {
        let key = page.repository_key();
        let host_end = key.find('/').expect("repository_key has host/owner/name");
        let owner_rel = key[host_end + 1..]
            .find('/')
            .expect("repository_key has owner/name");
        let owner_end = host_end + 1 + owner_rel;
        assert!(host_end > 0);
        assert!(owner_end > host_end + 1);
        assert!(owner_end + 1 < key.len());
        SharedRepository {
            key,
            host_end,
            owner_end,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.key
    }

    #[must_use]
    pub fn host(&self) -> &str {
        &self.key[..self.host_end]
    }

    #[must_use]
    pub fn owner(&self) -> &str {
        &self.key[self.host_end + 1..self.owner_end]
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.key[self.owner_end + 1..]
    }
}

impl fmt::Display for SharedRepository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnHolder {
    pub machine: String,
    pub pull: Option<PullNumber>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnWait {
    Asked,
    TakenBy(TurnHolder),
    Unreached(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnStanding {
    Held,
    Waits(TurnWait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedClaim {
    Take,
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnNeed {
    Unshared,
    Shared,
    Unsaid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedAsk {
    pub repository: SharedRepository,
    pub base: String,
    pub worktree: WorktreeId,
    pub pull: PullPage,
    pub claim: SharedClaim,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SharedTurn {
    worktree: WorktreeId,
    base: String,
    standing: TurnStanding,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SharedLines {
    repositories: BTreeSet<SharedRepository>,
    bases: BTreeMap<WorktreeId, (PullPage, String)>,
    turns: BTreeMap<SharedRepository, SharedTurn>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnHeard {
    Unchanged,
    Changed,
    BackInLine,
}

impl FlowRegistry {
    pub fn share_turns_in(&mut self, repositories: BTreeSet<SharedRepository>) -> bool {
        if self.shared.repositories == repositories {
            return false;
        }
        self.shared
            .turns
            .retain(|repository, _| repositories.contains(repository));
        self.shared.repositories = repositories;
        assert!(self.shared.turns.len() <= self.shared.repositories.len());
        true
    }

    #[must_use]
    pub fn repositories_sharing_turns(&self) -> &BTreeSet<SharedRepository> {
        &self.shared.repositories
    }

    pub(super) fn shares_turn(&self, page: &PullPage) -> bool {
        !self.shared.repositories.is_empty()
            && self
                .shared
                .repositories
                .contains(&SharedRepository::of_page(page))
    }

    #[must_use]
    pub fn turn_need(&self, worktree: WorktreeId) -> TurnNeed {
        if self.shared.repositories.is_empty() {
            return TurnNeed::Unshared;
        }
        match self.flows.get(&worktree).map(FlowRun::own_pull) {
            Some(None) => TurnNeed::Unsaid,
            Some(Some(page)) if self.shares_turn(page) => TurnNeed::Shared,
            None | Some(Some(_)) => TurnNeed::Unshared,
        }
    }

    pub(super) fn needs_shared_turn(&self, worktree: WorktreeId) -> bool {
        self.turn_need(worktree) == TurnNeed::Shared
    }

    fn base_of(&self, worktree: WorktreeId, page: &PullPage) -> Option<&str> {
        let (pull, base) = self.shared.bases.get(&worktree)?;
        same_pull(pull, page).then_some(base.as_str())
    }

    pub(super) fn holds_shared_turn(&self, worktree: WorktreeId, page: &PullPage) -> bool {
        self.shared
            .turns
            .get(&SharedRepository::of_page(page))
            .is_some_and(|turn| {
                turn.worktree == worktree
                    && turn.standing == TurnStanding::Held
                    && self.base_of(worktree, page) == Some(turn.base.as_str())
            })
    }

    pub(super) fn awaits_shared_turn(&self, worktree: WorktreeId) -> bool {
        let Some(page) = self.flows.get(&worktree).and_then(FlowRun::own_pull) else {
            return false;
        };
        self.shares_turn(page)
            && self.base_of(worktree, page).is_some()
            && !self.holds_shared_turn(worktree, page)
    }

    pub(super) fn learn_base(&mut self, worktree: WorktreeId, snapshot: &PrSnapshot) {
        if !self.shares_turn(&snapshot.url) {
            return;
        }
        let flows = &self.flows;
        self.shared.bases.retain(|id, _| flows.contains_key(id));
        self.shared
            .bases
            .insert(worktree, (snapshot.url.clone(), snapshot.base_name.clone()));
        assert!(self.shared.bases.len() <= FLOWS_MAX);
    }

    #[must_use]
    pub fn shared_asks(&self) -> Vec<SharedAsk> {
        assert!(self.flows.len() <= FLOWS_MAX);
        if self.shared.repositories.is_empty() {
            return Vec::new();
        }
        let mut asks: BTreeMap<SharedRepository, (u64, SharedAsk)> = BTreeMap::new();
        for (&worktree, run) in &self.flows {
            let Some(page) = run.own_pull().filter(|page| self.shares_turn(page)) else {
                continue;
            };
            let (place, claim) = if run.phase.held_turn().is_some() {
                (0, SharedClaim::Keep)
            } else if run.awaits_turn() && !self.waiting_push_behind_another(worktree) {
                (run.place, SharedClaim::Take)
            } else {
                continue;
            };
            let Some(base) = self.base_of(worktree, page) else {
                continue;
            };
            let repository = SharedRepository::of_page(page);
            if asks
                .get(&repository)
                .is_some_and(|(first, _)| *first <= place)
            {
                continue;
            }
            let ask = SharedAsk {
                repository: repository.clone(),
                base: base.to_owned(),
                worktree,
                pull: page.clone(),
                claim,
            };
            asks.insert(repository, (place, ask));
        }
        assert!(asks.len() <= self.shared.repositories.len());
        assert!(asks.len() <= FLOWS_MAX);
        asks.into_values().map(|(_, ask)| ask).collect()
    }

    #[must_use]
    pub fn shared_ask_for(&self, worktree: WorktreeId) -> Option<SharedAsk> {
        self.shared_asks()
            .into_iter()
            .find(|ask| ask.worktree == worktree)
    }

    #[must_use]
    pub fn shared_base(&self, worktree: WorktreeId) -> Option<(PullPage, String)> {
        let page = self.flows.get(&worktree)?.own_pull()?;
        let base = self.base_of(worktree, page)?;
        Some((page.clone(), base.to_owned()))
    }

    pub fn hear_shared_turn(&mut self, asked: &SharedAsk, standing: TurnStanding) -> TurnHeard {
        let same = |ask: &SharedAsk| {
            ask.repository == asked.repository
                && ask.base == asked.base
                && ask.worktree == asked.worktree
        };
        if !self.shared_asks().iter().any(same) {
            return TurnHeard::Unchanged;
        }
        let lost = matches!(
            standing,
            TurnStanding::Waits(TurnWait::Asked | TurnWait::TakenBy(_))
        );
        let turn = SharedTurn {
            worktree: asked.worktree,
            base: asked.base.clone(),
            standing,
        };
        let changed = self.shared.turns.get(&asked.repository) != Some(&turn);
        self.shared.turns.insert(asked.repository.clone(), turn);
        assert!(self.shared.turns.len() <= self.shared.repositories.len());
        let run = &self.flows[&asked.worktree];
        if lost && Self::waits_on_a_held_turn(run) {
            assert!(self.put_back_in_line(asked.worktree));
            self.assert_turns();
            return TurnHeard::BackInLine;
        }
        if changed {
            TurnHeard::Changed
        } else {
            TurnHeard::Unchanged
        }
    }

    pub(super) fn lose_shared_turn(&mut self, worktree: WorktreeId, wait: TurnWait) {
        let page = self
            .flows
            .get(&worktree)
            .and_then(FlowRun::own_pull)
            .cloned();
        self.put_back_in_line(worktree);
        let Some(page) = page.filter(|page| self.shares_turn(page)) else {
            return;
        };
        let Some(base) = self.base_of(worktree, &page).map(str::to_owned) else {
            return;
        };
        self.shared.turns.insert(
            SharedRepository::of_page(&page),
            SharedTurn {
                worktree,
                base,
                standing: TurnStanding::Waits(wait),
            },
        );
        assert!(self.shared.turns.len() <= self.shared.repositories.len());
    }

    fn waits_on_a_held_turn(run: &FlowRun) -> bool {
        run.phase.held_turn().is_some()
            && matches!(
                run.phase,
                FlowPhase::ConfirmingMerge { .. }
                    | FlowPhase::Landing(
                        LandState::WaitingPr { .. } | LandState::WaitingBatchPr { .. }
                    )
            )
    }

    fn put_back_in_line(&mut self, worktree: WorktreeId) -> bool {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return false;
        };
        let next_phase = match &run.phase {
            FlowPhase::Landing(LandState::Pushing {
                turn: PushTurn::Unasked,
            }) => FlowPhase::Landing(LandState::WaitingPush {
                place: PushPlace::Unplaced { since_secs: None },
            }),
            FlowPhase::Landing(LandState::Pushing {
                turn: PushTurn::Placed(ticket) | PushTurn::Held(ticket),
            }) => FlowPhase::Landing(LandState::WaitingPush {
                place: PushPlace::Placed(ticket.clone()),
            }),
            FlowPhase::Landing(LandState::PushingRebase {
                expected_head,
                turn,
            }) => FlowPhase::Landing(LandState::WaitingTurn {
                resumes: RebaseResume::PushRebase {
                    expected_head: expected_head.clone(),
                },
                turn: turn.clone(),
            }),
            FlowPhase::ConfirmingMerge { turn, .. }
            | FlowPhase::Landing(
                LandState::WaitingPr {
                    turn: WaitTurn::Held(turn),
                    ..
                }
                | LandState::StackingBatch { turn, .. }
                | LandState::WaitingBatchPr { turn, .. }
                | LandState::MergingBatch { turn, .. }
                | LandState::Merging { turn, .. },
            ) => FlowPhase::Landing(LandState::WaitingPush {
                place: PushPlace::Placed(turn.clone()),
            }),
            _ => return false,
        };
        let riders = Self::batch_riders_of_phase(&run.phase);
        run.network_wait = None;
        run.phase = next_phase;
        assert!(run.awaits_turn());
        run.assert_invariants();
        self.release_batch_riders(worktree, &riders);
        true
    }

    pub(super) fn shared_turn_said(&self, run: &FlowRun, ahead_count: usize) -> Option<String> {
        let page = run.own_pull().filter(|page| self.shares_turn(page))?;
        let repository = SharedRepository::of_page(page);
        let turn = self.shared.turns.get(&repository)?;
        let active_holder = self
            .flows
            .get(&turn.worktree)
            .is_some_and(|holder| holder.awaits_turn() || holder.phase.held_turn().is_some());
        if !active_holder {
            return None;
        }
        if ahead_count == 0
            && (turn.worktree != run.worktree
                || self.base_of(run.worktree, page) != Some(turn.base.as_str()))
        {
            return None;
        }
        match &turn.standing {
            TurnStanding::Held | TurnStanding::Waits(TurnWait::Asked) => None,
            TurnStanding::Waits(TurnWait::Unreached(why)) => {
                Some(format!("could not ask for the shared turn: {why}"))
            }
            TurnStanding::Waits(TurnWait::TakenBy(TurnHolder { machine, pull })) => {
                let first = match pull {
                    Some(pull) => format!("{pull} on {machine} lands first"),
                    None => format!("a ship on {machine} lands first"),
                };
                Some(match ahead_count {
                    0 => first,
                    _ => format!("{first}, then {ahead_count} more"),
                })
            }
        }
    }
}

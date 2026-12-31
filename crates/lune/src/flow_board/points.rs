use lune_domain::flows::DependencySummary;
use lune_domain::projects::WorktreeId;
use lune_protocol::github::PullPage;

use super::chart::{Held, NodeKey};
use super::model::{Board, Card, CardKey, Landing, Ties, WaitAsks, folder_name};
use super::tree::verb;
use crate::flow_pick::Waits;
use crate::flow_waits::{Awaited, WaitChange};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointing {
    pub waits: Waits,
    pub source: CardKey,
}

#[derive(Clone, Copy, Debug)]
pub enum Aim<'a> {
    Card(&'a Card),
    Pull(&'a PullPage),
    Unlisted(&'a str),
}

impl<'a> Aim<'a> {
    #[must_use]
    pub fn at(board: &'a Board, held: &'a Held) -> Option<Aim<'a>> {
        Some(match held {
            Held::Card(at) => Aim::Card(board.card(*at)?),
            Held::Pull(pull) => Aim::Pull(pull),
            Held::Unlisted(target) => Aim::Unlisted(target),
        })
    }

    #[must_use]
    pub fn named(&self) -> String {
        match self {
            Aim::Card(card) => card.title.clone(),
            Aim::Pull(pull) => format!("{} in {}", pull.number(), pull.repository()),
            Aim::Unlisted(target) => (*target).to_owned(),
        }
    }
}

const NO_FLOW_YET: &str = "an order of the overnight queue has no flow yet";

pub struct Waiter<'a> {
    card: &'a Card,
    worktree: WorktreeId,
    ties: &'a Ties,
    waits: Waits,
}

impl<'a> Waiter<'a> {
    pub fn of(card: &'a Card, waits: Waits) -> Result<Waiter<'a>, String> {
        let title = &card.title;
        let (Some(worktree), Some(ties)) = (card.worktree(), &card.ties) else {
            return Err(match card.key {
                CardKey::Order(..) => format!("{NO_FLOW_YET}, so it waits on nothing"),
                CardKey::Flow(..) | CardKey::Landed(_) => format!("{title} has already landed"),
            });
        };
        match waits {
            Waits::ToStart if ties.land == Landing::Never => {
                return Err(format!(
                    "only a ship flow can start after another, and {title} is a review"
                ));
            }
            Waits::ToStart if ties.waits_to_start => {}
            Waits::ToStart => {
                return Err(format!(
                    "only a queued flow can start after another, and {title} has started"
                ));
            }
            Waits::ToLand => match ties.land {
                Landing::Ahead | Landing::HeldByHand => {}
                Landing::Underway => {
                    return Err(format!(
                        "{title} is landing already, so what it lands after can't change"
                    ));
                }
                Landing::StopsShort => {
                    return Err(format!(
                        "{title} leaves its pull request open, so nothing holds its landing"
                    ));
                }
                Landing::LeftOpen | Landing::Over => {
                    return Err(format!("{title} has finished"));
                }
                Landing::Never => return Err(format!("{title} is a review: it lands nothing")),
            },
        }
        Ok(Waiter {
            card,
            worktree,
            ties,
            waits,
        })
    }

    const fn kept(&self) -> Option<&'a DependencySummary> {
        self.ties.after(self.waits)
    }

    fn node(&self) -> NodeKey {
        NodeKey::Flow(self.card.on.clone(), self.worktree)
    }

    fn asks(&self, after: Option<Awaited>) -> WaitAsks {
        WaitAsks {
            on: self.card.on.clone(),
            change: WaitChange {
                worktree: self.worktree,
                waits: self.waits,
                after,
            },
        }
    }
}

fn awaited_name(card: &Card, ties: &Ties) -> String {
    let own = ties.pull.as_ref();
    let own = own.filter(|pull| ties.label == Some(pull.number().to_string()));
    let numbered = own
        .map(|pull| format!("#{}", pull.number().get()))
        .or_else(|| ties.label.clone());
    let folder = card.folder.as_deref().and_then(folder_name);
    numbered.unwrap_or_else(|| folder.unwrap_or_else(|| card.called()).to_owned())
}

fn awaited(waiter: &Waiter<'_>, aim: &Aim<'_>) -> Result<Awaited, String> {
    let card = match aim {
        Aim::Unlisted(target) => return Err(format!("{target} is not on this board")),
        Aim::Pull(pull) => return Ok(Awaited::Pull((*pull).clone())),
        Aim::Card(card) => *card,
    };
    let title = &card.title;
    let (CardKey::Flow(on, worktree), Some(ties)) = (&card.key, &card.ties) else {
        return Err(match card.key {
            CardKey::Order(..) => format!("{NO_FLOW_YET} to wait on"),
            CardKey::Flow(..) | CardKey::Landed(_) => {
                format!("{title} has already landed: there is nothing to wait for")
            }
        });
    };
    if card.key == waiter.card.key {
        return Err("a flow can't wait on itself".to_owned());
    }
    let not_named = match ties.land {
        Landing::Ahead | Landing::HeldByHand | Landing::Underway => {
            if *on == waiter.card.on {
                return Ok(Awaited::Flow {
                    worktree: *worktree,
                    target: awaited_name(card, ties),
                });
            }
            "is on another machine"
        }
        Landing::StopsShort | Landing::LeftOpen => "doesn't land by itself",
        Landing::Over => {
            return Err(format!(
                "{title} has finished: there is nothing to wait for"
            ));
        }
        Landing::Never => return Err(format!("{title} is a review: it lands nothing")),
    };
    let pull = ties
        .pull
        .clone()
        .ok_or_else(|| format!("{title} {not_named}: wait until it has a pull request to name"))?;
    Ok(Awaited::Pull(pull))
}

fn aimed_key(aim: &Aim<'_>) -> Option<NodeKey> {
    match aim {
        Aim::Card(card) => NodeKey::of_card(card),
        Aim::Pull(pull) => Some(NodeKey::of_pull(pull)),
        Aim::Unlisted(_) => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointed {
    pub said: String,
    pub asks: WaitAsks,
}

pub fn pointed(
    board: &Board,
    source: &Card,
    waits: Waits,
    aim: &Aim<'_>,
) -> Result<Pointed, String> {
    let waiter = Waiter::of(source, waits)?;
    let after = awaited(&waiter, aim)?;
    let named = aim.named();
    let kept = waiter.kept();
    if kept.is_some_and(|kept| after.is(kept)) {
        return Err(format!("it already {} {named}", verb(waits)));
    }
    let own = waiter.node();
    let is_circle = |awaited: &NodeKey| board.chart.waits_through(awaited, &own);
    if aimed_key(aim).as_ref().is_some_and(is_circle) {
        return Err(format!(
            "{named} already waits on {}, so neither would go first",
            source.title
        ));
    }
    let mut said = format!("{} {} {named}", source.title, verb(waits));
    if let Some(kept) = kept {
        said = format!("{said}, no longer after {}", kept.target);
    } else if waits == Waits::ToLand && waiter.ties.land == Landing::HeldByHand {
        said = format!("{said}, no longer when you say so");
    }
    Ok(Pointed {
        said,
        asks: waiter.asks(Some(after)),
    })
}

#[must_use]
pub fn may_wait(card: &Card) -> Vec<Waits> {
    let all = [Waits::ToStart, Waits::ToLand].into_iter();
    all.filter(|waits| Waiter::of(card, *waits).is_ok())
        .collect()
}

#[must_use]
pub fn kept_waits(card: &Card) -> Vec<Waits> {
    let all = [Waits::ToStart, Waits::ToLand].into_iter();
    all.filter(|waits| {
        let kept = card.ties.as_ref().and_then(|ties| ties.after(*waits));
        kept.is_some()
    })
    .collect()
}

pub fn cleared(card: &Card, waits: Waits) -> Result<WaitAsks, String> {
    let waiter = Waiter::of(card, waits)?;
    if waiter.kept().is_none() {
        return Err(format!("{} {} no other flow", card.title, verb(waits)));
    }
    Ok(waiter.asks(None))
}

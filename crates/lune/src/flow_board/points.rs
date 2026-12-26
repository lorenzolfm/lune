use lune_domain::flows::{AskedDependency, DependencySummary};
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

pub fn may_wait(card: &Card, waits: Waits) -> Result<(), String> {
    let title = &card.title;
    let Some(ties) = &card.ties else {
        return Err(match card.key {
            CardKey::Order(..) => format!("{NO_FLOW_YET}, so it waits on nothing"),
            CardKey::Flow(..) | CardKey::Landed(_) => format!("{title} has already landed"),
        });
    };
    match waits {
        Waits::ToStart if ties.is_queued => Ok(()),
        Waits::ToStart => Err(format!(
            "only a queued flow can start after another, and {title} has started"
        )),
        Waits::ToLand => match ties.land {
            Landing::Ahead | Landing::HeldByHand => Ok(()),
            Landing::Underway => Err(format!(
                "{title} is landing already, so what it lands after can't change"
            )),
            Landing::StopsShort => Err(format!(
                "{title} leaves its pull request open, so nothing holds its landing"
            )),
            Landing::Over => Err(format!("{title} has finished")),
            Landing::Never => Err(format!("{title} is a review: it lands nothing")),
        },
    }
}

fn is_same(kept: &DependencySummary, asked: &DependencySummary) -> bool {
    if kept.worktree.is_some() || asked.worktree.is_some() {
        return kept.worktree == asked.worktree;
    }
    kept.pull.is_some() && kept.pull == asked.pull
}

fn hashed(pull: &PullPage) -> String {
    format!("#{}", pull.number().get())
}

fn awaited_name(card: &Card, ties: &Ties) -> String {
    let own = ties.pull.as_ref();
    let own = own.filter(|pull| ties.label == Some(pull.number().to_string()));
    let numbered = own.map(hashed).or_else(|| ties.label.clone());
    let folder = card.folder.as_deref().and_then(folder_name);
    numbered.unwrap_or_else(|| folder.unwrap_or_else(|| card.called()).to_owned())
}

fn awaited(source: &Card, waits: Waits, aim: &Aim<'_>) -> Result<Awaited, String> {
    let (asked, shown) = match aim {
        Aim::Unlisted(target) => {
            return Err(format!("{target} is not on this board"));
        }
        Aim::Pull(pull) => {
            let shown = DependencySummary {
                target: hashed(pull),
                worktree: None,
                pull: Some((*pull).clone()),
            };
            (AskedDependency::Pr((*pull).clone()), shown)
        }
        Aim::Card(card) => {
            let title = &card.title;
            let CardKey::Flow(on, worktree) = &card.key else {
                return Err(match card.key {
                    CardKey::Order(..) => format!("{NO_FLOW_YET} to wait on"),
                    _ => format!("{title} has already landed: there is nothing to wait for"),
                });
            };
            if card.key == source.key {
                return Err("a flow can't wait on itself".to_owned());
            }
            let ties = card.ties.as_ref().expect("a flow says what it waits on");
            match ties.land {
                Landing::Ahead | Landing::HeldByHand | Landing::Underway | Landing::StopsShort => {}
                Landing::Over => {
                    return Err(format!(
                        "{title} has finished: there is nothing to wait for"
                    ));
                }
                Landing::Never => return Err(format!("{title} is a review: it lands nothing")),
            }
            if *on == source.on {
                let shown = DependencySummary {
                    target: awaited_name(card, ties),
                    worktree: Some(*worktree),
                    pull: None,
                };
                (AskedDependency::Worktree(*worktree), shown)
            } else {
                let pull = ties.pull.clone().ok_or_else(|| {
                    format!(
                        "{title} is on another machine: wait until it has a pull request to name"
                    )
                })?;
                let shown = DependencySummary {
                    target: hashed(&pull),
                    worktree: None,
                    pull: Some(pull.clone()),
                };
                (AskedDependency::Pr(pull), shown)
            }
        }
    };
    let ties = source.ties.as_ref().expect("a flow that may wait has ties");
    if ties.after(waits).is_some_and(|kept| is_same(kept, &shown)) {
        return Err(format!("it already {} {}", verb(waits), aim.named()));
    }
    Ok(Awaited { asked, shown })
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
    may_wait(source, waits)?;
    let after = awaited(source, waits, aim)?;
    let own = NodeKey::of_card(source).expect("a flow that may wait has a node");
    let named = aim.named();
    let is_circle = |awaited: &NodeKey| board.chart.waits_through(awaited, &own);
    if aimed_key(aim).as_ref().is_some_and(is_circle) {
        return Err(format!(
            "{named} already waits on {}, so neither would go first",
            source.title
        ));
    }
    let ties = source.ties.as_ref().expect("a flow that may wait has ties");
    let mut said = format!("{} {} {named}", source.title, verb(waits));
    if let Some(kept) = ties.after(waits) {
        said = format!("{said}, no longer after {}", kept.target);
    } else if waits == Waits::ToLand && ties.land == Landing::HeldByHand {
        said = format!("{said}, no longer when you say so");
    }
    Ok(Pointed {
        said,
        asks: WaitAsks {
            on: source.on.clone(),
            change: WaitChange {
                worktree: source.worktree().expect("a flow has a worktree"),
                waits,
                after: Some(after),
            },
        },
    })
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
    may_wait(card, waits)?;
    Ok(WaitAsks {
        on: card.on.clone(),
        change: WaitChange {
            worktree: card.worktree().expect("a flow has a worktree"),
            waits,
            after: None,
        },
    })
}

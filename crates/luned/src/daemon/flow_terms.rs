use std::num::NonZeroU32;
use std::sync::mpsc::SyncSender;

use lune_domain::flows::{
    AskedDependency, AskedTerms, Dependency, FlowEntry, FlowLabel, HoldReason, LandHold, MoveTo,
    NAME_BYTES_MAX, PrState, StartGate, StartLandHold, StartTerms,
};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::PullPage;

use super::{DaemonError, InvalidRequest, PreconditionFailed, worktree_folder};
use crate::api;
use crate::api::start_flow_request::{Entry, HeldStart, OrderedStart, held_start, ordered_start};
use crate::layouts::{self, Rooted};
use crate::{flows, github};

pub(super) struct AskedStart<'a> {
    pub(super) prompt: Option<&'a str>,
    pub(super) effort: Option<&'a str>,
    pub(super) terms: AskedTerms,
}

pub(super) fn asked_start(entry: Option<&Entry>) -> Result<AskedStart<'_>, InvalidRequest> {
    let plain = |prompt, effort| AskedStart {
        prompt,
        effort,
        terms: AskedTerms::default(),
    };
    match entry {
        Some(Entry::ImplementPrompt(prompt)) => Ok(plain(Some(prompt), None)),
        Some(Entry::PullRequest(())) => Ok(plain(None, None)),
        Some(Entry::ImplementWithEffort(implementation)) => Ok(plain(
            Some(&implementation.prompt),
            Some(&implementation.effort),
        )),
        Some(Entry::PullRequestWithEffort(level)) => Ok(plain(None, Some(level))),
        Some(Entry::HeldStart(held)) => held_terms(held),
        Some(Entry::OrderedStart(ordered)) => ordered_terms(ordered),
        None => Err(InvalidRequest::new(
            "entry: say whether the flow implements a prompt or starts from the pull request",
        )),
    }
}

fn held_terms(held: &HeldStart) -> Result<AskedStart<'_>, InvalidRequest> {
    let land_hold = match &held.hold {
        Some(held_start::Hold::Manual(manual)) => manual_hold(manual.reason.as_deref())?,
        Some(held_start::Hold::AfterPrUrl(url)) => StartLandHold::After(asked_pr(url)?),
        Some(held_start::Hold::AfterPrNumber(number)) => {
            StartLandHold::After(asked_number(*number)?)
        }
        Some(held_start::Hold::AfterWorktree(raw)) => StartLandHold::After(asked_worktree(*raw)?),
        None => {
            return Err(InvalidRequest::new("held_start: specify how to hold land"));
        }
    };
    Ok(AskedStart {
        prompt: held.implement_prompt.as_deref(),
        effort: held.effort.as_deref(),
        terms: AskedTerms {
            land_hold: Some(land_hold),
            ..AskedTerms::default()
        },
    })
}

fn ordered_terms(ordered: &OrderedStart) -> Result<AskedStart<'_>, InvalidRequest> {
    let land_hold = match &ordered.land_hold {
        Some(ordered_start::LandHold::Manual(manual)) => {
            Some(manual_hold(manual.reason.as_deref())?)
        }
        Some(ordered_start::LandHold::LandAfter(after)) => {
            Some(StartLandHold::After(asked_target(after)?))
        }
        None => None,
    };
    Ok(AskedStart {
        prompt: ordered.implement_prompt.as_deref(),
        effort: ordered.effort.as_deref(),
        terms: AskedTerms {
            land_hold,
            start_after: ordered.start_after.as_ref().map(asked_target).transpose()?,
            first: ordered.first,
        },
    })
}

pub(super) enum AskedHold {
    Land(Option<StartLandHold>),
    Start(Option<AskedDependency>),
}

pub(super) fn asked_hold(
    hold: Option<&api::set_flow_hold_request::Hold>,
) -> Result<AskedHold, InvalidRequest> {
    use api::set_flow_hold_request::Hold;
    Ok(match hold {
        Some(Hold::Clear(())) => AskedHold::Land(None),
        Some(Hold::Manual(manual)) => AskedHold::Land(Some(manual_hold(manual.reason.as_deref())?)),
        Some(Hold::AfterPrUrl(url)) => AskedHold::Land(Some(StartLandHold::After(asked_pr(url)?))),
        Some(Hold::AfterPrNumber(number)) => {
            AskedHold::Land(Some(StartLandHold::After(asked_number(*number)?)))
        }
        Some(Hold::AfterWorktree(raw)) => {
            AskedHold::Land(Some(StartLandHold::After(asked_worktree(*raw)?)))
        }
        Some(Hold::StartAfter(after)) => AskedHold::Start(Some(asked_target(after)?)),
        Some(Hold::ClearStartAfter(())) => AskedHold::Start(None),
        None => {
            return Err(InvalidRequest::new("set flow hold request is missing hold"));
        }
    })
}

pub(super) fn asked_move(
    to: Option<&api::move_flow_request::To>,
) -> Result<MoveTo, InvalidRequest> {
    use api::move_flow_request::To;
    let beside = |field, raw: u64| {
        layouts::id(field, raw)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)
    };
    Ok(match to {
        Some(To::First(())) => MoveTo::First,
        Some(To::Last(())) => MoveTo::Last,
        Some(To::BeforeWorktree(raw)) => MoveTo::Before(beside("before_worktree", *raw)?),
        Some(To::AfterWorktree(raw)) => MoveTo::After(beside("after_worktree", *raw)?),
        None => return Err(InvalidRequest::new("to: say where the flow moves")),
    })
}

fn manual_hold(reason: Option<&str>) -> Result<StartLandHold, InvalidRequest> {
    reason
        .map(HoldReason::parse)
        .transpose()
        .map(StartLandHold::Manual)
        .map_err(|why| InvalidRequest::new(format!("hold: {why}")))
}

fn asked_pr(url: &str) -> Result<AskedDependency, InvalidRequest> {
    PullPage::parse(url)
        .map(AskedDependency::Pr)
        .map_err(|why| InvalidRequest::new(format!("after_pr_url: {why}")))
}

fn asked_number(number: u32) -> Result<AskedDependency, InvalidRequest> {
    NonZeroU32::new(number)
        .map(AskedDependency::PrNumber)
        .ok_or_else(|| InvalidRequest::new("after_pr_number: pull request number must be > 0"))
}

fn asked_worktree(raw: u64) -> Result<AskedDependency, InvalidRequest> {
    layouts::id("after_worktree", raw)
        .map(|id| AskedDependency::Worktree(WorktreeId::new(id)))
        .map_err(InvalidRequest::new)
}

fn asked_target(said: &api::FlowTarget) -> Result<AskedDependency, InvalidRequest> {
    AskedDependency::of_api(said).map_err(InvalidRequest::new)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnPr {
    Read,
    NotOpened,
}

impl OwnPr {
    pub(super) const fn of_entry(entry: &FlowEntry) -> OwnPr {
        match entry {
            FlowEntry::PullRequest => OwnPr::Read,
            FlowEntry::Implement { .. } => OwnPr::NotOpened,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waits {
    ToStart,
    ToLand,
}

impl Waits {
    const fn verb(self) -> &'static str {
        match self {
            Waits::ToStart => "start",
            Waits::ToLand => "land",
        }
    }
}

pub(super) struct Resolver<'a> {
    pub(super) layouts: &'a SyncSender<layouts::Command>,
    pub(super) flows: &'a SyncSender<flows::Command>,
    pub(super) worktree: WorktreeId,
    pub(super) folder: &'a Rooted,
    pub(super) own_pr: OwnPr,
}

impl Resolver<'_> {
    pub(super) fn terms(&self, asked: AskedTerms) -> Result<StartTerms, DaemonError> {
        Ok(StartTerms {
            gate: match asked.start_after {
                Some(after) => self.start_gate(Some(after))?,
                None => StartGate::Open,
            },
            land_hold: self.land_hold(asked.land_hold)?,
            first: asked.first,
        })
    }

    pub(super) fn land_hold(
        &self,
        asked: Option<StartLandHold>,
    ) -> Result<Option<LandHold>, DaemonError> {
        Ok(match asked {
            Some(StartLandHold::Manual(reason)) => Some(LandHold::Manual { reason }),
            Some(StartLandHold::After(after)) => {
                self.dependency(after, Waits::ToLand)?.map(LandHold::After)
            }
            None => None,
        })
    }

    pub(super) fn start_gate(
        &self,
        asked: Option<AskedDependency>,
    ) -> Result<StartGate, DaemonError> {
        let Some(after) = asked else {
            return Ok(StartGate::Open);
        };
        Ok(match self.dependency(after, Waits::ToStart)? {
            Some(after) => StartGate::After(after),
            None => StartGate::CatchUp,
        })
    }

    fn dependency(
        &self,
        asked: AskedDependency,
        waits: Waits,
    ) -> Result<Option<Dependency>, DaemonError> {
        match asked {
            AskedDependency::Pr(pr) => self.on_pull(pr, waits),
            AskedDependency::PrNumber(number) => {
                let pr = github::pull_page_of_number(&self.folder.dir, number)
                    .map_err(PreconditionFailed::new)?;
                let implementing = flows::ask(self.flows, |answer| flows::Command::FlowOfIssue {
                    page: pr.clone(),
                    answer,
                })?;
                match implementing {
                    Some(worktree) => self.on_worktree(worktree, waits),
                    None => self.on_pull(pr, waits),
                }
            }
            AskedDependency::Worktree(worktree) => self.on_worktree(worktree, waits),
        }
    }

    fn on_pull(&self, pr: PullPage, waits: Waits) -> Result<Option<Dependency>, DaemonError> {
        if self.opened(&pr) {
            let verb = waits.verb();
            let why = format!("a flow cannot {verb} after its own pull request");
            return Err(PreconditionFailed::new(why).into());
        }
        Ok(Some(Dependency::PullRequest { pr }))
    }

    fn opened(&self, pr: &PullPage) -> bool {
        self.own_pr == OwnPr::Read
            && matches!(
                flows::ops::poll_pr_checked(
                    &self.folder.dir,
                    "flows::dependency",
                    Some(github::client().pr_cache_ttl()),
                ),
                Ok(flows::ops::PrPoll::Found(own))
                    if own.url.same_repository(pr) && own.url.number() == pr.number()
            )
    }

    fn on_worktree(
        &self,
        after: WorktreeId,
        waits: Waits,
    ) -> Result<Option<Dependency>, DaemonError> {
        let verb = waits.verb();
        if after == self.worktree {
            let why = format!("a flow cannot {verb} after itself");
            return Err(PreconditionFailed::new(why).into());
        }
        let after_folder = worktree_folder(self.layouts, after)?;
        let state = flows::ask(self.flows, |answer| flows::Command::DependencyState {
            worktree: after,
            answer,
        })?;
        match state {
            flows::DependencyState::Merged => Ok(None),
            flows::DependencyState::ActiveNonLanding => Err(PreconditionFailed::new(format!(
                "worktree {} runs a flow that does not land",
                after_folder.dir
            ))
            .into()),
            flows::DependencyState::ActiveLanding => Ok(Some(Dependency::Worktree {
                worktree: after,
                label: label_of(&after_folder.dir).map_err(PreconditionFailed::new)?,
            })),
            flows::DependencyState::NoActiveFlow => self.on_pull_of(&after_folder.dir, waits),
        }
    }

    fn on_pull_of(&self, dir: &Dir, waits: Waits) -> Result<Option<Dependency>, DaemonError> {
        let why = match flows::ops::poll_pr_checked(dir, "flows::dependency", None) {
            Ok(flows::ops::PrPoll::Found(pr)) => match pr.state {
                PrState::Merged => return Ok(None),
                PrState::Open | PrState::Draft => return self.on_pull(pr.url, waits),
                PrState::Closed => {
                    format!("{} is already closed without merging", pr.url.url())
                }
            },
            Ok(flows::ops::PrPoll::NoPullRequest | flows::ops::PrPoll::Detached) => format!(
                "worktree {dir} has no active flow or pull request to {} after",
                waits.verb()
            ),
            Ok(flows::ops::PrPoll::Moved | flows::ops::PrPoll::UnreadableSelector { .. }) => {
                format!("cannot read pull request for worktree {dir}")
            }
            Err(why) => format!("cannot check pull request on {dir}: {why}"),
        };
        Err(PreconditionFailed::new(why).into())
    }
}

fn label_of(dir: &Dir) -> Result<FlowLabel, String> {
    let name = dir
        .as_path()
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| dir.as_str());
    let cleaned: String = name.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim();
    let end = cleaned.floor_char_boundary(cleaned.len().min(NAME_BYTES_MAX));
    let label = match cleaned[..end].trim() {
        "" => "worktree",
        label => label,
    };
    FlowLabel::parse("worktree", label)
}

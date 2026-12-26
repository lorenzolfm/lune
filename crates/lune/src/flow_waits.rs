use std::borrow::Cow;

use lune_domain::flows::{
    AskedDependency, DependencySummary, FlowStatus, StartLandHold, same_pull,
};
use lune_domain::projects::WorktreeId;
use lune_domain::rows::FlowRow;
use lune_protocol::github::PullPage;
use luned::api::SetFlowHoldRequest;

use crate::flow_moves::Unheard;
use crate::flow_pick::{HoldChange, Waits};
use crate::machines::Machine;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Awaited {
    Flow {
        worktree: WorktreeId,
        target: String,
    },
    Pull(PullPage),
}

impl Awaited {
    #[must_use]
    pub fn asked(&self) -> AskedDependency {
        match self {
            Awaited::Flow { worktree, .. } => AskedDependency::Worktree(*worktree),
            Awaited::Pull(pull) => AskedDependency::Pr(pull.clone()),
        }
    }

    #[must_use]
    pub fn shown(&self) -> DependencySummary {
        match self {
            Awaited::Flow { worktree, target } => DependencySummary {
                target: target.clone(),
                worktree: Some(*worktree),
                pull: None,
            },
            Awaited::Pull(pull) => DependencySummary {
                target: format!("#{}", pull.number().get()),
                worktree: None,
                pull: Some(pull.clone()),
            },
        }
    }

    #[must_use]
    pub fn is(&self, heard: &DependencySummary) -> bool {
        match self {
            Awaited::Flow { worktree, .. } => heard.worktree == Some(*worktree),
            Awaited::Pull(pull) => {
                let heard = heard.pull.as_ref();
                heard.is_some_and(|heard| same_pull(heard, pull))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitChange {
    pub worktree: WorktreeId,
    pub waits: Waits,
    pub after: Option<Awaited>,
}

impl WaitChange {
    #[must_use]
    pub fn request(&self) -> SetFlowHoldRequest {
        let after = self.after.as_ref().map(Awaited::asked);
        let change = match self.waits {
            Waits::ToStart => HoldChange::Start(after),
            Waits::ToLand => HoldChange::Land(after.map(StartLandHold::After)),
        };
        change.request(self.worktree)
    }

    fn applies_to(&self, row: &FlowRow) -> bool {
        match self.waits {
            Waits::ToStart => row.status == FlowStatus::Queued,
            Waits::ToLand => row.land_hold_editable,
        }
    }

    fn apply_to(&self, row: &mut FlowRow) {
        assert!(self.applies_to(row), "a change is shown where it applies");
        let after = self.after.as_ref().map(Awaited::shown);
        let target = after.as_ref().map(|after| after.target.as_str());
        match self.waits {
            Waits::ToStart => {
                row.detail = target.map(|target| format!("starts after {target} lands"));
                row.start_after = after;
            }
            Waits::ToLand if row.is_held() => {
                row.detail = target.map(|target| format!("waits for {target} to land"));
                row.land_after = after;
            }
            Waits::ToLand => {
                row.pending_land_hold = target.map(|target| format!("lands after {target}"));
                row.land_after = after;
            }
        }
    }

    fn is_heard_in(&self, row: &FlowRow) -> bool {
        let heard = match self.waits {
            Waits::ToStart => &row.start_after,
            Waits::ToLand => &row.land_after,
        };
        match (&self.after, heard) {
            (None, None) => true,
            (Some(after), Some(heard)) => after.is(heard),
            (Some(_), None) | (None, Some(_)) => false,
        }
    }
}

pub type FlowWaits = Unheard<WaitChange>;

impl Unheard<WaitChange> {
    #[must_use]
    pub fn shown<'a>(
        &self,
        on: &Machine,
        worktree: WorktreeId,
        row: &'a FlowRow,
    ) -> Cow<'a, FlowRow> {
        let mut shown = Cow::Borrowed(row);
        for change in self.on(on).filter(|it| it.worktree == worktree) {
            if change.applies_to(&shown) {
                change.apply_to(shown.to_mut());
            }
        }
        shown
    }

    pub fn heard(&mut self, on: &Machine, worktree: WorktreeId, row: &FlowRow) {
        for waits in [Waits::ToStart, Waits::ToLand] {
            let is_same = |it: &WaitChange| it.worktree == worktree && it.waits == waits;
            let latest = self.on(on).filter(|it| is_same(it)).last();
            if latest.is_some_and(|it| it.is_heard_in(row)) {
                self.settle(|of, it| of == on && is_same(it));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use luned::api;

    use super::*;

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn row(status: api::flow_summary::Status) -> FlowRow {
        FlowRow::of_api(&api::FlowSummary {
            worktree: 1,
            flow_name: "ship".to_owned(),
            stage_label: "implement".to_owned(),
            badge: "1/4 implement".to_owned(),
            harness: api::Harness::ClaudeCode.into(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 4,
            status: Some(status),
            land_hold_editable: true,
            ..api::FlowSummary::default()
        })
        .unwrap()
    }

    fn queued() -> FlowRow {
        row(api::flow_summary::Status::Queued(()))
    }

    fn after(waits: Waits, target: u64) -> WaitChange {
        WaitChange {
            worktree: wt(1),
            waits,
            after: Some(Awaited::Flow {
                worktree: wt(target),
                target: format!("#{target}"),
            }),
        }
    }

    fn cleared(waits: Waits) -> WaitChange {
        WaitChange {
            worktree: wt(1),
            waits,
            after: None,
        }
    }

    #[test]
    fn a_wait_reads_at_once_as_luned_will_say_it() {
        let on = Machine::Local;
        let mut waits = FlowWaits::default();
        waits.ask(on.clone(), 1, after(Waits::ToStart, 7));
        waits.ask(on.clone(), 2, after(Waits::ToLand, 8));
        let heard = queued();
        let shown = waits.shown(&on, wt(1), &heard);
        assert_eq!(shown.detail.as_deref(), Some("starts after #7 lands"));
        assert_eq!(shown.pending_land_hold.as_deref(), Some("lands after #8"));
        assert_eq!(
            shown.waits_for().collect::<Vec<_>>(),
            [wt(7), wt(8)],
            "both waits are drawn"
        );
        assert!(matches!(waits.shown(&on, wt(2), &heard), Cow::Borrowed(_)));
        let elsewhere = Machine::Remote("box".parse().unwrap());
        assert!(matches!(
            waits.shown(&elsewhere, wt(1), &heard),
            Cow::Borrowed(_)
        ));
        waits.ask(on.clone(), 3, cleared(Waits::ToStart));
        let shown = waits.shown(&on, wt(1), &heard);
        assert_eq!((&shown.start_after, &shown.detail), (&None, &None));

        let running = row(api::flow_summary::Status::Running(()));
        let shown = waits.shown(&on, wt(1), &running);
        assert_eq!(shown.start_after, None, "it started before the change came");
        assert_eq!(shown.land_after.as_ref().unwrap().target, "#8");
    }

    #[test]
    fn a_wait_goes_once_luned_says_it_too_and_a_refused_one_goes_back() {
        let now = Instant::now();
        let on = Machine::Local;
        let asked = |waits: &FlowWaits| waits.on(&on).count();
        let mut waits = FlowWaits::default();
        waits.ask(on.clone(), 1, after(Waits::ToStart, 7));
        waits.ask(on.clone(), 2, after(Waits::ToStart, 9));
        let mut heard = queued();
        heard.start_after = after(Waits::ToStart, 9).after.map(|it| it.shown());
        waits.answered(1, now);
        waits.heard(&on, wt(1), &heard);
        assert_eq!(asked(&waits), 1, "the last one is unanswered");
        waits.answered(2, now);
        waits.heard(&on, wt(1), &queued());
        assert_eq!(asked(&waits), 1, "luned has not said it yet");
        waits.heard(&on, wt(1), &heard);
        assert_eq!(asked(&waits), 0);

        waits.ask(on.clone(), 3, cleared(Waits::ToLand));
        assert!(waits.refused(3));
        assert_eq!(asked(&waits), 0);
    }

    #[test]
    fn a_wait_on_a_link_is_heard_whatever_its_letters_look_like() {
        let link = |repository: &str| {
            PullPage::parse(&format!("https://github.com/{repository}/pull/5")).unwrap()
        };
        let named = |repository: &str| DependencySummary {
            target: "!5".to_owned(),
            worktree: None,
            pull: Some(link(repository)),
        };
        let change = WaitChange {
            worktree: wt(1),
            waits: Waits::ToLand,
            after: Some(Awaited::Pull(link("acme/lune"))),
        };
        let mut heard = queued();
        assert!(!change.is_heard_in(&heard));
        heard.land_after = Some(named("Acme/Lune"));
        assert!(change.is_heard_in(&heard));
        heard.land_after = Some(named("acme/widget"));
        assert!(!change.is_heard_in(&heard));
    }
}

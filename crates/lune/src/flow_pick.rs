use std::sync::Arc;

use lune_domain::flows::{AskedDependency, StartLandHold};
use lune_domain::projects::WorktreeId;
use luned::api::SetFlowHoldRequest;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::moonlight;
use crate::spots::Spots;
use crate::{flow, menu};

const GAP: usize = 2;

const NO_MATCH: &str = "no active flow matches: type its title, #N, or a pull request link";

const NO_FLOWS: &str = "no other flow is active here: type #N or a pull request link";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveFlow {
    pub worktree: WorktreeId,
    pub title: String,
    pub place: String,
}

impl ActiveFlow {
    fn matches(&self, typed: &str) -> bool {
        let said = format!("{} {}", self.title, self.place).to_lowercase();
        typed
            .to_lowercase()
            .split_whitespace()
            .all(|word| said.contains(word))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Waits {
    ToStart,
    ToLand,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldChange {
    Land(Option<StartLandHold>),
    Start(Option<AskedDependency>),
}

impl HoldChange {
    #[must_use]
    pub fn request(&self, worktree: WorktreeId) -> SetFlowHoldRequest {
        match self {
            HoldChange::Land(hold) => lune_domain::flows::set_hold_request(worktree, hold.as_ref()),
            HoldChange::Start(after) => {
                lune_domain::flows::set_start_after_request(worktree, after.as_ref())
            }
        }
    }

    #[must_use]
    pub const fn done(&self) -> &'static str {
        match self {
            HoldChange::Land(Some(_)) => "flow: land hold updated",
            HoldChange::Land(None) => "flow: land hold cleared",
            HoldChange::Start(Some(_)) => "flow: it starts after the one you picked",
            HoldChange::Start(None) => "flow: it waits only for its turn",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowPick {
    worktree: WorktreeId,
    waits: Waits,
    flows: Arc<[ActiveFlow]>,
    at: usize,
}

impl FlowPick {
    #[must_use]
    pub fn new(worktree: WorktreeId, waits: Waits, active: &[ActiveFlow]) -> FlowPick {
        let others = active.iter().filter(|flow| flow.worktree != worktree);
        FlowPick {
            worktree,
            waits,
            flows: others.cloned().collect(),
            at: 0,
        }
    }

    #[must_use]
    pub const fn worktree(&self) -> WorktreeId {
        self.worktree
    }

    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self.waits {
            Waits::ToStart => "Start after",
            Waits::ToLand => "Land after",
        }
    }

    #[must_use]
    pub fn hint(&self) -> &'static str {
        match (self.flows.is_empty(), self.waits) {
            (true, _) => NO_FLOWS,
            (false, Waits::ToStart) => "it starts once this one lands: a flow, #N, or a link",
            (false, Waits::ToLand) => "it lands once this one lands: a flow, #N, or a link",
        }
    }

    fn matched(&self, typed: &str) -> Vec<&ActiveFlow> {
        if flow::typed_target(typed).is_some() {
            return Vec::new();
        }
        self.flows.iter().filter(|it| it.matches(typed)).collect()
    }

    pub fn typed(&mut self) {
        self.at = 0;
    }

    pub fn step(&mut self, by: isize, typed: &str) {
        let Some(last) = self.matched(typed).len().checked_sub(1) else {
            return;
        };
        self.at = self.at.min(last).saturating_add_signed(by).min(last);
    }

    pub fn light(&mut self, worktree: WorktreeId, typed: &str) -> bool {
        let matched = self.matched(typed);
        let at = matched.iter().position(|it| it.worktree == worktree);
        if let Some(at) = at {
            self.at = at;
        }
        at.is_some()
    }

    pub fn chosen(&self, typed: &str) -> Result<HoldChange, String> {
        let after = if let Some(target) = flow::typed_target(typed) {
            target?
        } else {
            let matched = self.matched(typed);
            let picked = matched.get(self.at).ok_or(NO_MATCH)?;
            AskedDependency::Worktree(picked.worktree)
        };
        Ok(match self.waits {
            Waits::ToStart => HoldChange::Start(Some(after)),
            Waits::ToLand => HoldChange::Land(Some(StartLandHold::After(after))),
        })
    }

    #[must_use]
    pub fn has_matches(&self, typed: &str) -> bool {
        !self.matched(typed).is_empty()
    }

    #[must_use]
    pub fn lines(
        &self,
        typed: &str,
        width: usize,
        rows_max: usize,
    ) -> (Vec<Line<'static>>, Spots<WorktreeId>) {
        self.lines_with_focus(typed, width, rows_max, true)
    }

    #[must_use]
    pub fn lines_with_focus(
        &self,
        typed: &str,
        width: usize,
        rows_max: usize,
        focused: bool,
    ) -> (Vec<Line<'static>>, Spots<WorktreeId>) {
        let matched = self.matched(typed);
        let mut spots = Spots::default();
        if matched.is_empty() || rows_max == 0 {
            return (Vec::new(), spots);
        }
        let lit = self.at.min(matched.len() - 1);
        let drawn: Vec<Vec<Line<'static>>> = matched
            .iter()
            .enumerate()
            .map(|(at, flow)| picked_lines(flow, focused && at == lit, width))
            .collect();
        let mut first = lit;
        let mut taken = drawn[lit].len();
        while let Some(before) = first.checked_sub(1)
            && taken + drawn[before].len() <= rows_max
        {
            first = before;
            taken += drawn[before].len();
        }
        let mut lines = Vec::with_capacity(rows_max);
        for (flow, own) in matched.iter().zip(drawn).skip(first) {
            for line in own {
                if lines.len() == rows_max {
                    break;
                }
                spots.add(lines.len(), 0..width, flow.worktree);
                lines.push(line);
            }
        }
        assert!(lines.len() <= rows_max);
        (lines, spots)
    }
}

fn picked_lines(flow: &ActiveFlow, lit: bool, width: usize) -> Vec<Line<'static>> {
    let state = moonlight::SelectionState::focused_if(lit);
    let inner = width.saturating_sub(moonlight::SELECTION_GUTTER).max(1);
    let name = Style::new().fg(moonlight::TEXT);
    let mut lines = menu::wrap(&flow.title, inner, name);
    if let [only] = lines.as_mut_slice()
        && only.width() + GAP + flow.place.width() <= inner
    {
        only.push_span(Span::raw(" ".repeat(GAP)));
        let dim = Style::new().add_modifier(Modifier::DIM);
        only.push_span(Span::styled(flow.place.clone(), dim));
    }
    moonlight::selection_lines(lines, state, state.box_ground()).collect()
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use ratatui::layout::Position;

    use super::*;

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn active() -> Vec<ActiveFlow> {
        let flow = |id, title: &str, place: &str| ActiveFlow {
            worktree: wt(id),
            title: title.to_owned(),
            place: place.to_owned(),
        };
        vec![
            flow(1, "Order ship flows", "lune · issue-1603"),
            flow(2, "Split the tests check", "lune · issue-1610"),
            flow(3, "Cache proofs between runs", "garimpo · issue-88"),
        ]
    }

    fn said(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim().to_owned())
            .collect()
    }

    #[test]
    fn a_flow_is_picked_by_title_and_never_waits_for_itself() {
        let mut pick = FlowPick::new(wt(1), Waits::ToStart, &active());
        let after = |id| Ok(HoldChange::Start(Some(AskedDependency::Worktree(wt(id)))));
        assert_eq!(pick.chosen(""), after(2));
        pick.step(1, "");
        assert_eq!(pick.chosen(""), after(3));
        pick.step(1, "");
        assert_eq!(pick.chosen(""), after(3), "the last one stays lit");
        pick.typed();
        assert_eq!(pick.chosen("PROOFS garimpo"), after(3));
        assert_eq!(pick.chosen("order ship"), Err(NO_MATCH.to_owned()));
        assert!(pick.light(wt(3), ""));
        assert_eq!(pick.chosen(""), after(3));
        assert!(!pick.light(wt(1), ""));
    }

    #[test]
    fn a_number_or_a_link_is_taken_as_typed() {
        let pick = FlowPick::new(wt(1), Waits::ToLand, &active());
        let land = |after| Ok(HoldChange::Land(Some(StartLandHold::After(after))));
        let number = NonZeroU32::new(1602).unwrap();
        assert_eq!(
            pick.chosen(" #1602 "),
            land(AskedDependency::PrNumber(number))
        );
        let link = pick.chosen("https://github.com/acme/repo/pull/42");
        assert!(matches!(
            link,
            Ok(HoldChange::Land(Some(StartLandHold::After(
                AskedDependency::Pr(_)
            ))))
        ));
        assert!(pick.chosen("#0").is_err());
        assert_eq!(pick.lines("#1602", 40, 8).0, Vec::<Line<'_>>::new());
    }

    #[test]
    fn titles_wrap_whole_and_the_lit_one_stays_in_view() {
        let mut pick = FlowPick::new(wt(9), Waits::ToStart, &active());
        let (lines, _) = pick.lines("", 60, 8);
        assert_eq!(
            said(&lines),
            [
                "▸  Order ship flows  lune · issue-1603",
                "Split the tests check  lune · issue-1610",
                "Cache proofs between runs  garimpo · issue-88",
            ]
            .map(str::to_owned)
        );
        let (narrow, _) = pick.lines("", 16, 20);
        let narrowed = said(&narrow);
        let words = narrowed
            .iter()
            .map(|line| line.trim_start_matches('▸').trim())
            .collect::<Vec<&str>>()
            .join(" ");
        for flow in active() {
            assert!(words.contains(&flow.title), "{words}");
        }
        assert!(narrow.iter().all(|line| line.width() <= 16));
        pick.step(2, "");
        let (short, spots) = pick.lines("", 60, 2);
        assert_eq!(short.len(), 2);
        assert!(short[1].to_string().contains("Cache proofs"));
        assert_eq!(spots.at(Position::new(0, 1)), Some(&wt(3)));
    }
}

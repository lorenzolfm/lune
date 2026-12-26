use std::collections::BTreeMap;
use std::num::NonZeroU32;

use lune_protocol::v1 as api;

use super::{FlowRegistry, FlowRun, RunStageKind};
use crate::projects::{ProjectId, WorktreeId};

pub const LANDING_LINE_BYTES_MAX: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowStageKind {
    Implement,
    Review,
    Land,
}

impl FlowStageKind {
    #[must_use]
    pub const fn to_api(self) -> api::FlowStageKind {
        match self {
            FlowStageKind::Implement => api::FlowStageKind::Implement,
            FlowStageKind::Review => api::FlowStageKind::Review,
            FlowStageKind::Land => api::FlowStageKind::Land,
        }
    }

    #[must_use]
    pub fn of_api(raw: i32) -> Option<FlowStageKind> {
        match api::FlowStageKind::try_from(raw).ok()? {
            api::FlowStageKind::Unspecified => None,
            api::FlowStageKind::Implement => Some(FlowStageKind::Implement),
            api::FlowStageKind::Review => Some(FlowStageKind::Review),
            api::FlowStageKind::Land => Some(FlowStageKind::Land),
        }
    }
}

impl RunStageKind {
    #[must_use]
    pub const fn stage_kind(&self) -> FlowStageKind {
        use super::AgentStage;
        match self {
            RunStageKind::Agent(AgentStage::Implement { .. }) => FlowStageKind::Implement,
            RunStageKind::Agent(AgentStage::ReviewSkill(_))
            | RunStageKind::Review(_)
            | RunStageKind::ReviewFix => FlowStageKind::Review,
            RunStageKind::Land => FlowStageKind::Land,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LandingTurn {
    Holds,
    WithHolder,
    Waits,
}

impl LandingTurn {
    #[must_use]
    pub const fn is_fixed(self) -> bool {
        match self {
            LandingTurn::Holds | LandingTurn::WithHolder => true,
            LandingTurn::Waits => false,
        }
    }

    const fn to_api(self) -> api::FlowLandingTurn {
        match self {
            LandingTurn::Holds => api::FlowLandingTurn::Holds,
            LandingTurn::WithHolder => api::FlowLandingTurn::WithHolder,
            LandingTurn::Waits => api::FlowLandingTurn::Waits,
        }
    }

    fn of_api(raw: i32) -> LandingTurn {
        match api::FlowLandingTurn::try_from(raw) {
            Ok(api::FlowLandingTurn::Holds) => LandingTurn::Holds,
            Ok(api::FlowLandingTurn::WithHolder) => LandingTurn::WithHolder,
            Ok(api::FlowLandingTurn::Waits | api::FlowLandingTurn::Unspecified) | Err(_) => {
                LandingTurn::Waits
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandingPlace {
    pub line: String,
    pub number: NonZeroU32,
    pub turn: LandingTurn,
}

impl LandingPlace {
    #[must_use]
    pub fn to_api(&self) -> api::FlowLandingPlace {
        api::FlowLandingPlace {
            line: self.line.clone(),
            number: self.number.get(),
            turn: self.turn.to_api().into(),
        }
    }

    pub fn of_api(said: &api::FlowLandingPlace) -> Result<LandingPlace, String> {
        if said.line.trim().is_empty() {
            return Err("a flow lands in a line without a name".to_owned());
        }
        if said.line.len() > LANDING_LINE_BYTES_MAX {
            return Err(format!(
                "the line a flow lands in exceeds {LANDING_LINE_BYTES_MAX} bytes"
            ));
        }
        let number = NonZeroU32::new(said.number)
            .ok_or_else(|| "a flow is number 0 in its landing line".to_owned())?;
        Ok(LandingPlace {
            line: said.line.clone(),
            number,
            turn: LandingTurn::of_api(said.turn),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowPlace {
    Start(NonZeroU32),
    Landing(LandingPlace),
}

impl FlowPlace {
    #[must_use]
    pub const fn start(&self) -> Option<NonZeroU32> {
        match self {
            FlowPlace::Start(number) => Some(*number),
            FlowPlace::Landing(_) => None,
        }
    }

    #[must_use]
    pub const fn landing(&self) -> Option<&LandingPlace> {
        match self {
            FlowPlace::Landing(place) => Some(place),
            FlowPlace::Start(_) => None,
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::flow_summary::Place {
        match self {
            FlowPlace::Start(number) => api::flow_summary::Place::StartPlace(number.get()),
            FlowPlace::Landing(place) => api::flow_summary::Place::LandingPlace(place.to_api()),
        }
    }

    pub fn of_api(said: &api::flow_summary::Place) -> Result<FlowPlace, String> {
        match said {
            api::flow_summary::Place::StartPlace(number) => NonZeroU32::new(*number)
                .map(FlowPlace::Start)
                .ok_or_else(|| "a flow starts at place 0".to_owned()),
            api::flow_summary::Place::LandingPlace(place) => {
                LandingPlace::of_api(place).map(FlowPlace::Landing)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LineKey {
    Repository(String),
    Project(ProjectId),
    Alone(WorktreeId),
}

pub(super) type FlowPlaces = BTreeMap<WorktreeId, FlowPlace>;

fn number_of(index: usize) -> NonZeroU32 {
    let number = u32::try_from(index + 1).expect("FLOWS_MAX fits a u32");
    NonZeroU32::new(number).expect("one more than an index is not zero")
}

impl FlowRun {
    fn is_in_landing_line(&self) -> bool {
        self.is_active() && self.landing() && !self.waits_to_start()
    }

    fn landing_turn(&self) -> LandingTurn {
        if self.phase.held_turn().is_some() {
            LandingTurn::Holds
        } else if self.phase.is_in_batch() {
            LandingTurn::WithHolder
        } else {
            LandingTurn::Waits
        }
    }
}

impl FlowRegistry {
    pub(super) fn places(&self) -> FlowPlaces {
        let starting = self.in_order(FlowRun::waits_to_start).into_iter();
        let mut places: FlowPlaces = starting
            .enumerate()
            .map(|(index, worktree)| (worktree, FlowPlace::Start(number_of(index))))
            .collect();
        let repositories = self.repositories_of_projects();
        let mut lines: BTreeMap<LineKey, Vec<WorktreeId>> = BTreeMap::new();
        for worktree in self.in_order(FlowRun::is_in_landing_line) {
            let key = self.line_key(worktree, &repositories);
            lines.entry(key).or_default().push(worktree);
        }
        for mut line in lines.into_values() {
            let turn_of = |worktree: &WorktreeId| self.flows[worktree].landing_turn();
            line.sort_by_key(turn_of);
            let name = self.line_name(&line);
            for (index, worktree) in line.into_iter().enumerate() {
                let place = LandingPlace {
                    line: name.clone(),
                    number: number_of(index),
                    turn: turn_of(&worktree),
                };
                let before = places.insert(worktree, FlowPlace::Landing(place));
                assert_eq!(before, None, "a flow has one place in one line");
            }
        }
        places
    }

    fn repositories_of_projects(&self) -> BTreeMap<ProjectId, String> {
        let known = self.flows.iter().filter_map(|(&worktree, run)| {
            let page = Self::known_pr(run)?;
            Some((self.project_of(worktree)?, page.repository_key()))
        });
        known.collect()
    }

    fn line_key(
        &self,
        worktree: WorktreeId,
        repositories: &BTreeMap<ProjectId, String>,
    ) -> LineKey {
        if let Some(page) = Self::known_pr(&self.flows[&worktree]) {
            return LineKey::Repository(page.repository_key());
        }
        match self.project_of(worktree) {
            Some(project) => match repositories.get(&project) {
                Some(repository) => LineKey::Repository(repository.clone()),
                None => LineKey::Project(project),
            },
            None => LineKey::Alone(worktree),
        }
    }

    fn line_name(&self, line: &[WorktreeId]) -> String {
        let repository = line
            .iter()
            .find_map(|worktree| Self::known_pr(&self.flows[worktree]))
            .map(|page| {
                if page.is_on_github() {
                    page.repository().to_string()
                } else {
                    format!("{}/{}", page.host(), page.repository())
                }
            });
        let project = || {
            let named = line.iter().find_map(|it| self.project_name_of(*it));
            named.map(ToOwned::to_owned)
        };
        let first = line.first().expect("a landing line holds a flow");
        let name = repository
            .or_else(project)
            .filter(|name| !name.trim().is_empty() && name.len() <= LANDING_LINE_BYTES_MAX)
            .unwrap_or_else(|| format!("worktree {first}"));
        assert_ne!(name, "");
        name
    }
}

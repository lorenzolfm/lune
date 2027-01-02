use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::time::SystemTime;

use lune_protocol::program_resume::ReportedAt;
use lune_protocol::said::Said;
use lune_protocol::shell::Doing;
use lune_protocol::v1::{self as api, terminal};

use crate::agent::{FlowHarness, Harness};

use crate::flows::{
    BADGE_BYTES_MAX, DependencySummary, FlowControl, FlowLabel, FlowMode, FlowPlace, FlowStageKind,
    FlowStatus, FlowTitle, REASON_BYTES_MAX, ReviewSkills, SessionId, StepAt, StepLimits,
};
use crate::mux::TerminalKey;
use crate::projects::{
    AskView, Dir, Grouped, ProjectId, ProjectName, Role, SHIP_LOG_NAME, Seen, Subfolder, Used,
    ViewId,
};
use crate::projects::{
    CLONE_WORKTREES_MAX, LAYOUT_VIEWS_MAX, PROJECTS_MAX, VIEWS_MAX, WORKTREES_MAX, WorktreeId,
};

const _: () = assert!(WORKTREES_MAX <= u32::MAX as usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowRow {
    pub harness: Option<Harness>,
    pub harness_next: Option<FlowHarness>,
    pub harness_reason: Option<String>,
    pub flow_name: FlowLabel,
    pub mode: FlowMode,
    pub step: StepAt,
    pub stage_label: FlowLabel,
    pub stage_skills: Option<ReviewSkills>,
    pub badge: String,
    pub status: FlowStatus,
    pub detail: Option<String>,
    pub awaiting_idle: Option<String>,
    pub limit_resets_at: Option<SystemTime>,
    pub active_view: Option<ViewId>,
    pub resume_session: Option<SessionId>,
    pub controls: Vec<FlowControl>,
    pub step_limits: Option<StepLimits>,
    pub landing: bool,
    pub overnight: bool,
    pub pending_land_hold: Option<String>,
    pub land_hold_editable: bool,
    pub since: Option<SystemTime>,
    pub title: Option<FlowTitle>,
    pub up_next: Option<NonZeroU32>,
    pub start_after: Option<DependencySummary>,
    pub land_after: Option<DependencySummary>,
    pub stage_kind: Option<FlowStageKind>,
    pub place: Option<FlowPlace>,
    pub label: Option<FlowLabel>,
}

impl FlowRow {
    #[must_use]
    pub fn title_or<'a>(&'a self, worktree: &'a str) -> &'a str {
        self.title.as_ref().map_or(worktree, FlowTitle::as_str)
    }

    pub fn of_api(said: &api::FlowSummary) -> Result<FlowRow, String> {
        let flow_name = FlowLabel::parse("flow name", &said.flow_name)?;
        let stage_label = FlowLabel::parse("stage label", &said.stage_label)?;
        let stage_skills = ReviewSkills::of_api(&said.stage_skills)?;
        if said.badge.trim().is_empty() {
            return Err("flow has an empty badge".to_owned());
        }
        let paused = match &said.status {
            Some(api::flow_summary::Status::Paused(paused)) => Some(paused),
            _ => None,
        };
        let awaiting_idle = paused.and_then(|paused| paused.awaiting_idle.as_ref());
        let bounded = [
            ("badge", Some(&said.badge), BADGE_BYTES_MAX),
            ("detail", said.detail.as_ref(), REASON_BYTES_MAX),
            (
                "pending land hold",
                said.pending_land_hold.as_ref(),
                REASON_BYTES_MAX,
            ),
            ("awaiting_idle", awaiting_idle, REASON_BYTES_MAX),
            (
                "harness reason",
                said.harness_reason.as_ref(),
                REASON_BYTES_MAX,
            ),
        ];
        for (field, text, bytes_max) in bounded {
            if let Some(text) = text
                && text.len() > bytes_max
            {
                return Err(format!("flow {field} exceeds {bytes_max} bytes"));
            }
        }
        let step = StepAt::of(said.step_number, said.step_total)?;
        let mode = FlowMode::of_api(said.mode)?;
        let status = FlowStatus::of_api_summary(said)?;
        let resume_session = said.resume_session.as_deref().map(SessionId::parse);
        let resume_session = resume_session.transpose()?;
        if said.controls.len() > FlowControl::ALL.len() {
            return Err(format!(
                "flow lists {} controls, exceeding {}",
                said.controls.len(),
                FlowControl::ALL.len()
            ));
        }
        let mut controls = Vec::with_capacity(said.controls.len());
        for &raw in &said.controls {
            let control = FlowControl::of_api(raw)?;
            if controls.contains(&control) {
                return Err(format!("flow lists {} twice", control.label()));
            }
            controls.push(control);
        }
        if controls.contains(&FlowControl::DismissNotice)
            && !matches!(
                status,
                FlowStatus::Paused {
                    notice_dismissed: false,
                    ..
                } | FlowStatus::Held {
                    notice_dismissed: false,
                }
            )
        {
            return Err(
                "Dismiss notice is offered only while a paused or held flow's notice is shown"
                    .to_owned(),
            );
        }
        let active_view = match said.active_view {
            None => None,
            Some(raw) => {
                let id = ViewId::of(raw).ok_or_else(|| "flow active view has id 0".to_owned())?;
                Some(id)
            }
        };
        let step_limits = said
            .step_limits
            .as_ref()
            .map(StepLimits::of_api)
            .transpose()?;
        let since = match said.since_secs {
            None => None,
            Some(secs) => Some(
                SystemTime::UNIX_EPOCH
                    .checked_add(std::time::Duration::from_secs(secs))
                    .ok_or_else(|| format!("flow since {secs}s is past what a clock reads"))?,
            ),
        };
        let up_next = said
            .up_next
            .map(|number| {
                NonZeroU32::new(number).ok_or_else(|| "a flow is number 0 in the order".to_owned())
            })
            .transpose()?;
        if up_next.is_some() && status != FlowStatus::Queued {
            return Err("only a queued flow has a number in the order".to_owned());
        }
        let place = said.place.as_ref().map(FlowPlace::of_api).transpose()?;
        let after = |said: &Option<api::FlowDependency>| {
            let said = said.as_ref();
            said.map(DependencySummary::of_api).transpose()
        };
        let start_after = after(&said.start_after)?;
        if start_after.is_some() && status != FlowStatus::Queued {
            return Err("only a queued flow waits to start after another".to_owned());
        }
        let limit_resets_at = match paused.and_then(|paused| paused.limit_resets_at_secs) {
            Some(secs) => {
                if !status.waits_for_limit() {
                    return Err("only a limit-waiting flow carries a reset time".to_owned());
                }
                Some(
                    SystemTime::UNIX_EPOCH
                        .checked_add(std::time::Duration::from_secs(secs))
                        .ok_or_else(|| {
                            format!("flow limit reset {secs}s is past what a clock reads")
                        })?,
                )
            }
            None => None,
        };
        let awaiting_idle = awaiting_idle
            .map(|text| text.trim())
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let row = FlowRow {
            harness: Harness::said(Some(said.harness)).ok(),
            harness_next: said
                .harness_next
                .and_then(|next| Harness::said(Some(next)).ok())
                .and_then(|next| FlowHarness::of(next).ok()),
            harness_reason: said
                .harness_reason
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
            flow_name,
            mode,
            step,
            stage_label,
            stage_skills,
            badge: said.badge.clone(),
            status,
            detail: said.detail.clone(),
            awaiting_idle,
            limit_resets_at,
            active_view,
            resume_session,
            controls,
            step_limits,
            landing: said.landing,
            overnight: said.overnight,
            pending_land_hold: said
                .pending_land_hold
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
            land_hold_editable: said.land_hold_editable,
            since,
            title: said.title.as_deref().and_then(FlowTitle::folded),
            up_next,
            start_after,
            land_after: after(&said.land_after)?,
            stage_kind: said.stage_kind.and_then(FlowStageKind::of_api),
            place,
            label: said
                .label
                .as_deref()
                .map(|label| FlowLabel::parse("flow label", label))
                .transpose()?,
        };
        assert!(row.controls.len() <= FlowControl::ALL.len());
        assert!(row.limit_resets_at.is_none() || row.status.waits_for_limit());
        assert!(row.awaiting_idle.is_none() || row.is_paused());
        Ok(row)
    }

    #[must_use]
    pub fn is_held(&self) -> bool {
        matches!(self.status, FlowStatus::Held { .. })
    }

    pub fn waits_for(&self) -> impl Iterator<Item = WorktreeId> {
        let after = [self.start_after.as_ref(), self.land_after.as_ref()];
        after.into_iter().flatten().filter_map(|it| it.worktree)
    }

    #[must_use]
    pub fn has_land_hold(&self) -> bool {
        self.is_held() || self.pending_land_hold.is_some()
    }

    #[must_use]
    pub fn pending_hold_said(&self) -> Option<String> {
        let hold = self.pending_land_hold.as_deref();
        let hold = hold.filter(|_| !self.is_held())?;
        Some(match self.land_after {
            Some(_) => hold.to_owned(),
            None => format!("hold: {hold}"),
        })
    }

    #[must_use]
    pub fn active_agent(&self) -> Option<(ViewId, Harness)> {
        Some((self.active_view?, self.harness?))
    }

    #[must_use]
    pub fn harness_said(&self) -> String {
        let now = self.harness.map_or("unknown", Harness::program);
        let chosen = match self.harness_reason.as_deref() {
            Some(why) => format!("{now} ({why})"),
            None => now.to_owned(),
        };
        match self.harness_next {
            Some(next) => format!("{chosen} → {} at its next step", next.program()),
            None => chosen,
        }
    }

    pub fn took_switch(&self, to: FlowHarness) -> Result<(), String> {
        if self.harness == Some(to.harness()) || self.harness_next == Some(to) {
            return Ok(());
        }
        Err(format!(
            "luned left the flow on {}; a luned older than harness switching ignores the \
             switch, so update it",
            self.harness_said()
        ))
    }

    #[must_use]
    pub fn has_control(&self, control: FlowControl) -> bool {
        self.controls.contains(&control)
    }

    #[must_use]
    pub const fn is_paused(&self) -> bool {
        matches!(self.status, FlowStatus::Paused { .. })
    }

    #[must_use]
    pub fn can_switch_active_harness(&self) -> bool {
        !self.is_finished() && !self.is_paused()
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        match self.status {
            FlowStatus::Merged | FlowStatus::PrOpen | FlowStatus::Reviewed => true,
            FlowStatus::Queued
            | FlowStatus::Running
            | FlowStatus::WaitingInteractive
            | FlowStatus::Held { .. }
            | FlowStatus::ConfirmMerge
            | FlowStatus::Paused { .. }
            | FlowStatus::StoppingForTakeOver => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    id: WorktreeId,
    name: Said,
    renamed: bool,
    folder: Dir,
    tab: u32,
    views: Vec<View>,
    used: Option<Used>,
    seen: Seen,
    arranged: Option<Grouped>,
    flow: Option<Box<FlowRow>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NonTerminalKind {
    Welcome,
    Review,
    Findings,
    Dashboard,
    File,
    Board,
}

impl NonTerminalKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            NonTerminalKind::Welcome => "Welcome",
            NonTerminalKind::Review => "Diff",
            NonTerminalKind::Findings => "Findings",
            NonTerminalKind::Dashboard => "Dashboard",
            NonTerminalKind::File => "File",
            NonTerminalKind::Board => "Board",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Terminal(Box<Terminal>),
    NonTerminal { id: ViewId, kind: NonTerminalKind },
}

impl View {
    #[must_use]
    pub fn id(&self) -> ViewId {
        match self {
            View::Terminal(terminal) => terminal.id,
            View::NonTerminal { id, .. } => *id,
        }
    }

    #[must_use]
    pub fn terminal(&self) -> Option<&Terminal> {
        match self {
            View::Terminal(terminal) => Some(terminal),
            View::NonTerminal { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Titled {
    pub topic: Option<Said>,
}

impl Titled {
    pub fn of_api(titled: &api::Titled) -> Result<Self, String> {
        let topic = match &titled.topic {
            None => None,
            Some(topic) => {
                let topic = Said::new(topic.clone()).ok_or("titled: an empty topic")?;
                Some(topic)
            }
        };
        Ok(Titled { topic })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Running {
        key: TerminalKey,
        command: Option<Said>,
        titled: Option<Titled>,
        told: Told,
    },
    Ended {
        key: TerminalKey,
        titled: Option<Titled>,
    },
    Unlisted(TerminalKey),
    Sleeping {
        harness: Harness,
        topic: Option<Said>,
        since: SystemTime,
    },
    Lost,
    Looking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrchestratorState {
    Looking,
    Running,
    Asleep,
    Ended { noted_at: Option<SystemTime> },
}

impl OrchestratorState {
    pub fn of_api(
        state: i32,
        end_noted_at: Option<SystemTime>,
    ) -> Result<Option<OrchestratorState>, String> {
        let state = match api::OrchestratorState::try_from(state) {
            Ok(api::OrchestratorState::Looking) => OrchestratorState::Looking,
            Ok(api::OrchestratorState::Running) => OrchestratorState::Running,
            Ok(api::OrchestratorState::Asleep) => OrchestratorState::Asleep,
            Ok(api::OrchestratorState::Ended) => OrchestratorState::Ended {
                noted_at: end_noted_at,
            },
            Ok(api::OrchestratorState::Unspecified) | Err(_) => return Ok(None),
        };
        if end_noted_at.is_some() && !state.is_ended() {
            return Err("an end is noted of an orchestrator that has not ended".to_owned());
        }
        Ok(Some(state))
    }

    #[must_use]
    pub const fn to_api(self) -> api::OrchestratorState {
        match self {
            OrchestratorState::Looking => api::OrchestratorState::Looking,
            OrchestratorState::Running => api::OrchestratorState::Running,
            OrchestratorState::Asleep => api::OrchestratorState::Asleep,
            OrchestratorState::Ended { .. } => api::OrchestratorState::Ended,
        }
    }

    #[must_use]
    pub const fn end_noted_at(self) -> Option<SystemTime> {
        match self {
            OrchestratorState::Ended { noted_at } => noted_at,
            OrchestratorState::Looking | OrchestratorState::Running | OrchestratorState::Asleep => {
                None
            }
        }
    }

    #[must_use]
    pub const fn is_ended(self) -> bool {
        matches!(self, OrchestratorState::Ended { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrchestratorStatus {
    pub pacing: bool,
    pub last_pass: Option<SystemTime>,
    pub state: Option<OrchestratorState>,
}

impl OrchestratorStatus {
    pub fn of_api(status: &api::OrchestratorStatus) -> Result<OrchestratorStatus, String> {
        let time = |at: Option<prost_types::Timestamp>, what: &str| {
            at.map(SystemTime::try_from)
                .transpose()
                .map_err(|error| format!("orchestrator {what}: {error}"))
        };
        let last_pass = time(status.last_pass, "last_pass")?;
        let end_noted_at = time(status.end_noted_at, "end_noted_at")?;
        Ok(OrchestratorStatus {
            pacing: status.pacing,
            last_pass,
            state: OrchestratorState::of_api(status.state, end_noted_at)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrchestratorTerminal {
    pub role: Role,
    pub status: Option<OrchestratorStatus>,
}

impl OrchestratorTerminal {
    #[must_use]
    pub fn state(&self) -> Option<OrchestratorState> {
        self.status?.state
    }

    #[must_use]
    pub fn is_ended(&self) -> bool {
        self.state().is_some_and(OrchestratorState::is_ended)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    id: ViewId,
    name: Option<Said>,
    cwd: Dir,
    found: Found,
    orchestrator: Option<OrchestratorTerminal>,
    ask: Option<AskView>,
    ship_log: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    Unhooked,
    Unread,
    Doing(Doing),
}

impl Told {
    pub fn of(shell: Option<&api::Shell>) -> Told {
        match shell.map(Doing::of_api) {
            None => Told::Unhooked,
            Some(Err(_)) => Told::Unread,
            Some(Ok(doing)) => Told::Doing(doing),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holds {
    Folder(Worktree),
    Clone {
        worktrees: Vec<Worktree>,
        unopened: Unopened,
    },
    Scratch(Worktree),
    Visit(Worktree),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unopened {
    Listed(Vec<Dir>),
    Unlisted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    id: ProjectId,
    name: ProjectName,
    dir: Dir,
    missing: bool,
    holds: Holds,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed(Vec<Project>);

impl Listed {
    #[must_use]
    pub fn projects(&self) -> &[Project] {
        &self.0
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Project> {
        self.0.iter()
    }

    #[must_use]
    pub fn view_of(&self, terminal: TerminalKey) -> Option<(WorktreeId, ViewId)> {
        self.0.iter().find_map(|project| project.view_of(terminal))
    }

    #[must_use]
    pub fn terminal_key(&self, view: ViewId) -> Option<TerminalKey> {
        self.0.iter().find_map(|project| project.terminal_key(view))
    }
}

impl std::ops::Deref for Listed {
    type Target = [Project];

    fn deref(&self) -> &[Project] {
        &self.0
    }
}

impl<'a> IntoIterator for &'a Listed {
    type Item = &'a Project;
    type IntoIter = std::slice::Iter<'a, Project>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl Terminal {
    #[must_use]
    pub const fn id(&self) -> ViewId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> Option<&Said> {
        self.name.as_ref()
    }

    #[must_use]
    pub fn cwd(&self) -> &Dir {
        &self.cwd
    }

    #[must_use]
    pub fn found(&self) -> &Found {
        &self.found
    }

    #[must_use]
    pub const fn orchestrator(&self) -> Option<OrchestratorTerminal> {
        self.orchestrator
    }

    #[must_use]
    pub fn ask(&self) -> Option<&AskView> {
        self.ask.as_ref()
    }

    #[must_use]
    pub const fn ship_log(&self) -> bool {
        matches!(self.ship_log, Some(true))
    }

    #[must_use]
    pub const fn ship_log_said(&self) -> Option<bool> {
        self.ship_log
    }

    #[must_use]
    pub fn shows_ship_title(&self) -> bool {
        let renamed = self
            .name
            .as_ref()
            .is_some_and(|name| name.as_str() != SHIP_LOG_NAME);
        self.ship_log() && !renamed
    }

    #[must_use]
    pub fn key(&self) -> Option<TerminalKey> {
        match &self.found {
            Found::Running { key, .. } | Found::Ended { key, .. } | Found::Unlisted(key) => {
                Some(*key)
            }
            Found::Lost | Found::Looking | Found::Sleeping { .. } => None,
        }
    }
}

impl Worktree {
    #[must_use]
    pub const fn id(&self) -> WorktreeId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &Said {
        &self.name
    }

    #[must_use]
    pub const fn renamed(&self) -> bool {
        self.renamed
    }

    #[must_use]
    pub fn folder(&self) -> &Dir {
        &self.folder
    }

    #[must_use]
    pub const fn tab(&self) -> u32 {
        self.tab
    }

    #[must_use]
    pub fn views(&self) -> &[View] {
        &self.views
    }

    #[must_use]
    pub const fn used(&self) -> Option<Used> {
        self.used
    }

    #[must_use]
    pub const fn seen(&self) -> Seen {
        self.seen
    }

    #[must_use]
    pub fn arranged(&self) -> Option<&Grouped> {
        self.arranged.as_ref()
    }

    #[must_use]
    pub fn flow(&self) -> Option<&FlowRow> {
        self.flow.as_deref()
    }

    pub fn terminals(&self) -> impl Iterator<Item = &Terminal> {
        self.views.iter().filter_map(View::terminal)
    }

    #[must_use]
    pub fn terminal(&self, view: ViewId) -> Option<&Terminal> {
        self.terminals().find(|it| it.id == view)
    }

    #[must_use]
    pub fn view(&self, view: ViewId) -> Option<&View> {
        self.views.iter().find(|it| it.id() == view)
    }
}

impl Project {
    #[must_use]
    pub const fn id(&self) -> ProjectId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &ProjectName {
        &self.name
    }

    #[must_use]
    pub fn dir(&self) -> &Dir {
        &self.dir
    }

    #[must_use]
    pub const fn missing(&self) -> bool {
        self.missing
    }

    #[must_use]
    pub fn holds(&self) -> &Holds {
        &self.holds
    }

    #[must_use]
    pub fn worktrees(&self) -> &[Worktree] {
        match &self.holds {
            Holds::Folder(own) | Holds::Scratch(own) | Holds::Visit(own) => {
                std::slice::from_ref(own)
            }
            Holds::Clone { worktrees, .. } => worktrees,
        }
    }

    #[must_use]
    pub fn is_persistent(&self) -> bool {
        matches!(self.holds, Holds::Folder(_) | Holds::Clone { .. })
    }

    #[must_use]
    pub fn is_scratch(&self) -> bool {
        matches!(self.holds, Holds::Scratch(_))
    }

    #[must_use]
    pub fn is_visit(&self) -> bool {
        matches!(self.holds, Holds::Visit(_))
    }

    pub fn uses(&self) -> impl Iterator<Item = (WorktreeId, Option<Used>)> + '_ {
        self.worktrees().iter().map(|it| (it.id, it.used))
    }

    #[must_use]
    pub fn terminal_key(&self, view: ViewId) -> Option<TerminalKey> {
        let mut held = self.worktrees().iter().flat_map(Worktree::terminals);
        held.find(|it| it.id == view)?.key()
    }

    #[must_use]
    pub fn first_keyed(&self) -> Option<TerminalKey> {
        let mut held = self.worktrees().iter().flat_map(Worktree::terminals);
        held.find_map(Terminal::key)
    }

    #[must_use]
    pub fn view_of(&self, terminal: TerminalKey) -> Option<(WorktreeId, ViewId)> {
        self.worktrees().iter().find_map(|worktree| {
            let held = worktree.terminals().find(|it| it.key() == Some(terminal))?;
            Some((worktree.id, held.id))
        })
    }
}

pub fn listed(kept: &[api::Project]) -> Result<Listed, String> {
    if kept.len() > PROJECTS_MAX {
        return Err(format!(
            "they hold {} projects, over the {PROJECTS_MAX} kept",
            kept.len()
        ));
    }
    let mut worktree_count: usize = 0;
    let mut view_count: usize = 0;
    for held in kept {
        let Some(worktrees) = held.worktrees() else {
            continue;
        };
        worktree_count = worktree_count.saturating_add(worktrees.len());
        if worktree_count > WORKTREES_MAX {
            return Err(format!(
                "they hold {worktree_count} worktrees, over the {WORKTREES_MAX} kept"
            ));
        }
        for row in worktrees {
            let row_views = if row.listed_views.is_empty() {
                row.terminals.len()
            } else {
                row.listed_views.len()
            };
            if row_views > LAYOUT_VIEWS_MAX {
                return Err(format!(
                    "worktree {} holds {row_views} views, over the {LAYOUT_VIEWS_MAX} a layout holds",
                    row.name
                ));
            }
            view_count = view_count.saturating_add(row_views);
            if view_count > VIEWS_MAX {
                return Err(format!(
                    "they hold {view_count} views, over the {VIEWS_MAX} kept"
                ));
            }
        }
    }
    let projects = kept
        .iter()
        .map(project)
        .collect::<Result<Vec<Project>, String>>()?;
    let worktrees: Vec<&Worktree> = projects.iter().flat_map(Project::worktrees).collect();
    assert!(
        projects.len() <= PROJECTS_MAX,
        "parsed projects stay within the kept bound"
    );
    assert_eq!(
        worktrees.len(),
        worktree_count,
        "parsed worktrees match the counted bound"
    );
    let views: usize = worktrees.iter().map(|it| it.views.len()).sum();
    assert_eq!(views, view_count, "parsed views match the counted bound");
    let mut seen_projects = BTreeSet::new();
    let mut seen_worktrees = BTreeSet::new();
    let mut seen_views = BTreeSet::new();
    let mut main_orchestrators: usize = 0;
    for project in &projects {
        if !seen_projects.insert(project.id) {
            return Err(format!("two projects have id {}", project.id));
        }
        let mut project_orchestrators: usize = 0;
        for worktree in project.worktrees() {
            if !seen_worktrees.insert(worktree.id) {
                return Err(format!("two worktrees share id {}", worktree.id));
            }
            for view in &worktree.views {
                if !seen_views.insert(view.id()) {
                    return Err(format!("two views have id {}", view.id()));
                }
                if let Some(orchestrator) = view.terminal().and_then(|t| t.orchestrator) {
                    project_orchestrators += 1;
                    if orchestrator.role == Role::MainOrchestrator {
                        main_orchestrators += 1;
                    }
                }
            }
        }
        if project_orchestrators > 1 {
            return Err(format!(
                "project {} holds more than one orchestrator view",
                project.name
            ));
        }
    }
    if main_orchestrators > 1 {
        return Err("more than one main orchestrator view is kept".to_owned());
    }
    assert!(
        main_orchestrators <= 1,
        "at most one main orchestrator view is kept"
    );
    assert_eq!(
        seen_projects.len(),
        projects.len(),
        "every project has a distinct id"
    );
    assert_eq!(
        seen_worktrees.len(),
        worktrees.len(),
        "every worktree has a distinct id"
    );
    assert_eq!(seen_views.len(), views, "every view has a distinct id");
    let mut keyed = BTreeSet::new();
    for key in worktrees
        .iter()
        .flat_map(|it| it.terminals())
        .filter_map(Terminal::key)
    {
        if !keyed.insert(key) {
            return Err(format!("two views hold terminal {}", key.id));
        }
    }
    assert!(keyed.len() <= views, "each view holds at most one terminal");
    Ok(Listed(projects))
}

fn command_of(command: Option<&String>) -> Result<Option<Said>, String> {
    match command {
        None => Ok(None),
        Some(command) => Said::new(command.clone())
            .map(Some)
            .ok_or_else(|| "an empty command".to_owned()),
    }
}

fn found_of(terminal: &api::Terminal) -> Result<Found, String> {
    let state = terminal
        .said_state()?
        .ok_or("says not whether it is found")?;
    match &*state {
        terminal::State::Running(running) => {
            let key = running.key.as_ref().ok_or("running terminal has no key")?;
            let key = TerminalKey::of(key)?;
            let command = command_of(running.command.as_ref())?;
            let titled = running.titled.as_ref().map(Titled::of_api).transpose()?;
            let told = Told::of(running.shell.as_ref());
            Ok(Found::Running {
                key,
                command,
                titled,
                told,
            })
        }
        terminal::State::Ended(ended) => {
            let key = ended.key.as_ref().ok_or("ended terminal has no key")?;
            let key = TerminalKey::of(key)?;
            let titled = ended.titled.as_ref().map(Titled::of_api).transpose()?;
            Ok(Found::Ended { key, titled })
        }
        terminal::State::Unlisted(key) => Ok(Found::Unlisted(TerminalKey::of(key)?)),
        terminal::State::StateLost(()) => Ok(Found::Lost),
        terminal::State::StateLooking(()) => Ok(Found::Looking),
        terminal::State::Sleeping(sleeping) => {
            let harness = Harness::said(Some(sleeping.harness))?;
            let topic = match &sleeping.topic {
                None => None,
                Some(topic) => {
                    if topic.trim().is_empty() {
                        return Err("sleeping: an empty topic".to_owned());
                    }
                    let topic = Said::new(topic.clone()).ok_or("sleeping: an empty topic")?;
                    Some(topic)
                }
            };
            let since = sleeping.since.ok_or("sleeping: missing timestamp")?;
            let since = ReportedAt::of_timestamp(since)
                .map_err(|_| "sleeping: bad timestamp")?
                .system_time();
            Ok(Found::Sleeping {
                harness,
                topic,
                since,
            })
        }
    }
}

fn parse_terminal(terminal: &api::Terminal, named: &str) -> Result<Terminal, String> {
    let held = ViewId::of(terminal.id);
    let id = held.ok_or_else(|| format!("a terminal of worktree {named} has id 0"))?;
    let found = found_of(terminal).map_err(|why| format!("terminal {id}: {why}"))?;
    let cwd = Dir::parse(&terminal.folder);
    let cwd = cwd.map_err(|why| format!("terminal {id}'s folder: {why}"))?;
    let role = match terminal.role {
        None => None,
        Some(raw) => match Role::of_api(raw).map_err(|why| format!("terminal {id}: {why}"))? {
            Some(role) => Some(role),
            None => return Err(format!("terminal {id}: terminal role is unspecified")),
        },
    };
    let status = terminal
        .orchestrator
        .as_ref()
        .map(OrchestratorStatus::of_api)
        .transpose()
        .map_err(|why| format!("terminal {id}: {why}"))?;
    let orchestrator = match (role, status) {
        (None, None) => None,
        (None, Some(_)) => {
            return Err(format!(
                "terminal {id}: orchestrator status sent without terminal role"
            ));
        }
        (Some(role), status) => Some(OrchestratorTerminal { role, status }),
    };
    let ask = terminal
        .ask
        .as_ref()
        .map(AskView::of_api)
        .transpose()
        .map_err(|why| format!("terminal {id}: {why}"))?;
    if ask.is_some() && orchestrator.is_some() {
        return Err(format!(
            "terminal {id}: orchestrator terminal cannot also carry ask view metadata"
        ));
    }
    if ask.is_some() && terminal.ship_log == Some(true) {
        return Err(format!(
            "terminal {id}: ship's log cannot also carry ask view metadata"
        ));
    }
    if orchestrator.is_some() && terminal.ship_log == Some(true) {
        return Err(format!(
            "terminal {id}: orchestrator terminal cannot also be a ship's log"
        ));
    }
    let parsed = Terminal {
        id,
        name: terminal.name.clone().and_then(Said::new),
        cwd,
        found,
        orchestrator,
        ask,
        ship_log: terminal.ship_log,
    };
    if parsed.ask.is_some() {
        assert!(parsed.orchestrator.is_none());
        assert!(!parsed.ship_log());
    }
    if parsed.orchestrator.is_some() {
        assert!(!parsed.ship_log());
    }
    Ok(parsed)
}

fn parse_views(worktree: &api::Worktree, named: &str) -> Result<Vec<View>, String> {
    let mut view_ids = BTreeSet::new();
    let views = if worktree.listed_views.is_empty() {
        assert!(
            worktree.terminals.len() <= LAYOUT_VIEWS_MAX,
            "a layout holds at most {LAYOUT_VIEWS_MAX} views"
        );
        let mut views = Vec::with_capacity(worktree.terminals.len());
        for terminal in &worktree.terminals {
            let parsed = parse_terminal(terminal, named)?;
            if !view_ids.insert(parsed.id) {
                return Err(format!(
                    "worktree {named} has two views with id {}",
                    parsed.id
                ));
            }
            views.push(View::Terminal(Box::new(parsed)));
        }
        views
    } else {
        assert!(
            worktree.listed_views.len() <= LAYOUT_VIEWS_MAX,
            "a layout holds at most {LAYOUT_VIEWS_MAX} views"
        );
        let mut views = Vec::with_capacity(worktree.listed_views.len());
        let mut terminals = worktree.terminals.iter();
        for listed_view in &worktree.listed_views {
            let id = ViewId::of(listed_view.id)
                .ok_or_else(|| format!("a view of worktree {named} has id 0"))?;
            let parsed = match listed_view.kind {
                Some(api::listed_view::Kind::Terminal(())) => {
                    let terminal = terminals.next().ok_or_else(|| {
                        format!("worktree {named} lists terminal {id} missing from terminals")
                    })?;
                    let parsed = parse_terminal(terminal, named)?;
                    if parsed.id != id {
                        return Err(format!(
                            "worktree {named} lists terminal {id} where terminals has {}",
                            parsed.id
                        ));
                    }
                    View::Terminal(Box::new(parsed))
                }
                Some(api::listed_view::Kind::Welcome(())) => View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Welcome,
                },
                Some(api::listed_view::Kind::Review(())) => View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Review,
                },
                Some(api::listed_view::Kind::Findings(())) => View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Findings,
                },
                Some(api::listed_view::Kind::Dashboard(())) => View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Dashboard,
                },
                Some(api::listed_view::Kind::File(())) => View::NonTerminal {
                    id,
                    kind: NonTerminalKind::File,
                },
                Some(api::listed_view::Kind::Board(())) => View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Board,
                },
                None => {
                    return Err(format!("view {id} of worktree {named} says no view kind"));
                }
            };
            if !view_ids.insert(parsed.id()) {
                return Err(format!(
                    "worktree {named} has two views with id {}",
                    parsed.id()
                ));
            }
            views.push(parsed);
        }
        if terminals.next().is_some() {
            return Err(format!(
                "worktree {named} has terminals unlisted in listed_views"
            ));
        }
        views
    };
    assert_eq!(
        view_ids.len(),
        views.len(),
        "every view in a worktree has a distinct id"
    );
    Ok(views)
}

fn worktree(worktree: &api::Worktree, tab: u32, of: &str) -> Result<Worktree, String> {
    let id = WorktreeId::of(worktree.id);
    let id = id.ok_or_else(|| format!("worktree {} of project {of} has id 0", worktree.name))?;
    let name = Said::new(worktree.name.clone())
        .ok_or_else(|| format!("worktree {id} of project {of} has an empty name"))?;
    let named = name.as_str();
    let views = parse_views(worktree, named)?;
    let ship_logs = views
        .iter()
        .filter_map(View::terminal)
        .filter(|terminal| terminal.ship_log())
        .count();
    if ship_logs > 1 {
        return Err(format!("worktree {named} holds more than one ship's log"));
    }
    assert!(views.len() <= LAYOUT_VIEWS_MAX);
    assert!(ship_logs <= 1);
    let folder = Dir::parse(&worktree.folder);
    let folder = folder.map_err(|why| format!("worktree {named}'s folder: {why}"))?;
    let used = worktree.used_at.map(Used::of_api).transpose();
    let used = used.map_err(|why| format!("worktree {named}'s last use: {why}"))?;
    let seen = worktree.seen.and_then(Seen::of_api);
    let seen = seen.ok_or_else(|| format!("worktree {named} says no stage lune knows"))?;
    let arranged = arranged_of(worktree).map_err(|why| format!("worktree {named} {why}"))?;
    let flow = worktree
        .flow
        .as_ref()
        .map(|said| {
            let owner = WorktreeId::of(said.worktree).ok_or("flow has no worktree")?;
            if owner != id {
                return Err(format!("flow belongs to worktree {owner}, expected {id}"));
            }
            FlowRow::of_api(said)
        })
        .transpose()
        .map_err(|why| format!("worktree {named}'s flow: {why}"))?
        .map(Box::new);
    Ok(Worktree {
        id,
        name,
        renamed: worktree.renamed,
        folder,
        tab,
        views,
        used,
        seen,
        arranged,
        flow,
    })
}

fn arranged_of(worktree: &api::Worktree) -> Result<Option<Grouped>, String> {
    let tabs = &worktree.tabs;
    if tabs.len() > LAYOUT_VIEWS_MAX {
        return Err(format!("has over {LAYOUT_VIEWS_MAX} tabs"));
    }
    for tab in tabs {
        if tab.views.is_empty() {
            return Err("has an empty tab".to_owned());
        }
    }
    Ok(Grouped::of_tabs(tabs.iter().map(|tab| tab.views.len())))
}

fn unopened(clone: &api::project::Clone, dir: &Dir, open: &[Worktree]) -> Result<Unopened, String> {
    use api::project::clone::Listing;
    let listed = match &clone.listing {
        Some(Listing::Unopened(listed)) => listed,
        Some(Listing::Unlisted(why)) => return Ok(Unopened::Unlisted(why.clone())),
        None => return Ok(Unopened::Unlisted("luned says nothing of them".to_owned())),
    };
    let api::project::Unopened {
        subfolders,
        folders,
    } = listed;
    let (count, max) = (subfolders.len() + folders.len(), CLONE_WORKTREES_MAX);
    if count > max {
        return Err(format!(
            "it lists {count} worktrees not open, over the {max} a clone holds"
        ));
    }
    let open: BTreeSet<&Dir> = open.iter().map(|it| &it.folder).collect();
    let mut unopened = Vec::new();
    let below = subfolders
        .iter()
        .map(|said| (said, Subfolder::parse(said).and_then(|it| dir.try_at(&it))));
    let anywhere = folders.iter().map(|said| (said, Dir::parse(said)));
    for (said, folder) in below.chain(anywhere) {
        let folder = folder.map_err(|why| format!("{said}: {why}"))?;
        if open.contains(&folder) {
            return Err(format!(
                "{said} is said not open, and a worktree is open there"
            ));
        }
        unopened.push(folder);
    }
    assert_eq!(unopened.len(), count, "each folder said is one not open");
    Ok(Unopened::Listed(unopened))
}

fn own_worktree(own: &api::Worktree, dir: &Dir, named: &str) -> Result<Worktree, String> {
    let parsed = worktree(own, 0, named)?;
    if parsed.folder != *dir {
        return Err(format!(
            "worktree {} of project {named} is at {}, not at the project's folder {dir}",
            parsed.name, parsed.folder
        ));
    }
    assert_eq!(parsed.folder, *dir);
    assert_eq!(parsed.tab, 0);
    Ok(parsed)
}

fn project(project: &api::Project) -> Result<Project, String> {
    let named = &project.name;
    let id = ProjectId::of(project.id).ok_or_else(|| format!("project {named} has id 0"))?;
    let dir = Dir::parse(&project.dir).map_err(|why| format!("project {named}'s folder: {why}"))?;
    let holds = match project.holds.as_ref() {
        Some(api::project::Holds::Folder(own)) => Holds::Folder(own_worktree(own, &dir, named)?),
        Some(api::project::Holds::Scratch(own)) => Holds::Scratch(own_worktree(own, &dir, named)?),
        Some(api::project::Holds::Visit(own)) => Holds::Visit(own_worktree(own, &dir, named)?),
        Some(api::project::Holds::Clone(clone)) => {
            assert!(clone.worktrees.len() <= WORKTREES_MAX);
            let rows = clone
                .worktrees
                .iter()
                .zip(0..)
                .map(|(it, tab)| worktree(it, tab, named));
            let worktrees = rows.collect::<Result<Vec<_>, String>>()?;
            let mut open_folders = BTreeSet::new();
            for row in &worktrees {
                if !open_folders.insert(&row.folder) {
                    return Err(format!(
                        "project {named} holds two worktrees at {}",
                        row.folder
                    ));
                }
            }
            assert_eq!(
                open_folders.len(),
                worktrees.len(),
                "every open worktree in a clone has a distinct folder"
            );
            let unopened = unopened(clone, &dir, &worktrees);
            let unopened = unopened.map_err(|why| format!("project {named}'s clone: {why}"))?;
            Holds::Clone {
                worktrees,
                unopened,
            }
        }
        None => return Err(format!("project {named} says not what it holds")),
    };
    let name = ProjectName::parse(&project.name)?;
    Ok(Project {
        id,
        name,
        dir,
        missing: project.missing,
        holds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flows::{LandingPlace, LandingTurn, PauseReason};

    fn key(id: u32) -> api::TerminalKey {
        api::TerminalKey {
            id,
            made_at: Some(prost_types::Timestamp::default()),
        }
    }

    fn keyed(id: u32) -> TerminalKey {
        TerminalKey::of(&key(id)).unwrap()
    }

    fn running_terminal(id: u64, key: api::TerminalKey, topic: Option<&str>) -> api::Terminal {
        let titled = topic.map(|topic| api::Titled {
            topic: Some(topic.to_owned()),
        });
        api::Terminal {
            id,
            folder: "/w/a".to_owned(),
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key),
                command: Some("sleep 600".to_owned()),
                titled,
                shell: None,
            })),
            ..api::Terminal::default()
        }
    }

    fn lost_terminal(id: u64) -> api::Terminal {
        api::Terminal {
            id,
            folder: "/w/a".to_owned(),
            state: Some(terminal::State::StateLost(())),
            ..api::Terminal::default()
        }
    }

    #[test]
    fn an_orchestrators_state_is_read_back_and_only_an_ended_one_has_a_noted_end() {
        let noted = Some(SystemTime::UNIX_EPOCH);
        for state in [
            OrchestratorState::Looking,
            OrchestratorState::Running,
            OrchestratorState::Asleep,
            OrchestratorState::Ended { noted_at: None },
            OrchestratorState::Ended { noted_at: noted },
        ] {
            let said = state.to_api().into();
            let read = OrchestratorState::of_api(said, state.end_noted_at());
            assert_eq!(read, Ok(Some(state)));
            let with_end = OrchestratorState::of_api(said, noted);
            assert_eq!(with_end.is_ok(), state.is_ended(), "{state:?}");
        }
        for unsaid in [api::OrchestratorState::Unspecified.into(), 99] {
            assert_eq!(OrchestratorState::of_api(unsaid, None), Ok(None));
        }
    }

    fn row(id: u64, name: &str) -> api::Worktree {
        api::Worktree {
            id,
            name: name.to_owned(),
            folder: format!("/w/{name}"),
            seen: Some(api::worktree::Seen::Unread(())),
            ..api::Worktree::default()
        }
    }

    fn kept() -> api::Project {
        let first = api::Worktree {
            terminals: vec![
                running_terminal(21, key(4), Some("Fixing")),
                lost_terminal(22),
            ],
            ..row(11, "main")
        };
        let second = api::Worktree {
            terminals: vec![running_terminal(23, key(5), None)],
            ..row(12, "docs")
        };
        api::Project {
            id: 7,
            name: "bitwarden backup".to_owned(),
            dir: "/w".to_owned(),
            holds: Some(api::project::Holds::Clone(api::project::Clone {
                worktrees: vec![first, second],
                listing: None,
            })),
            ..api::Project::default()
        }
    }

    fn read(kept: &api::Project) -> Result<Project, String> {
        let [project] = listed(std::slice::from_ref(kept))?.0.try_into().unwrap();
        Ok(project)
    }

    fn rows(project: &mut api::Project) -> &mut Vec<api::Worktree> {
        let Some(api::project::Holds::Clone(clone)) = &mut project.holds else {
            panic!("the project is a clone");
        };
        &mut clone.worktrees
    }

    fn worktree(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    #[test]
    fn a_view_of_a_project_row_leads_back_to_its_worktree_and_terminal() {
        let project = read(&kept()).unwrap();
        let terminal = ViewId::of(21).unwrap();
        assert_eq!(project.view_of(keyed(4)), Some((worktree(11), terminal)));
        assert_eq!(project.terminal_key(terminal), Some(keyed(4)));
        assert_eq!(
            project.terminal_key(ViewId::of(22).unwrap()),
            None,
            "a lost one is no view"
        );
        assert_eq!(project.first_keyed(), Some(keyed(4)));
    }

    #[test]
    fn a_terminal_made_again_under_an_id_in_use_leads_to_its_own_view() {
        let mut kept = kept();
        let made_at = Some(prost_types::Timestamp {
            seconds: 1,
            nanos: 0,
        });
        let remade = api::TerminalKey { id: 5, made_at };
        rows(&mut kept)[1]
            .terminals
            .push(running_terminal(25, remade, None));
        let project = read(&kept).unwrap();
        let view = |id| Some((worktree(12), ViewId::of(id).unwrap()));
        assert_eq!(project.view_of(keyed(5)), view(23));
        assert_eq!(project.view_of(TerminalKey::of(&remade).unwrap()), view(25));
    }

    #[test]
    fn projects_that_list_one_terminal_in_two_views_are_refused() {
        let mut kept = kept();
        rows(&mut kept)[1]
            .terminals
            .push(running_terminal(24, key(4), None));
        assert_eq!(read(&kept), Err("two views hold terminal 4".to_owned()));
    }

    #[test]
    fn projects_that_duplicate_a_worktree_or_view_id_are_refused() {
        let mut duplicate_worktree = kept();
        rows(&mut duplicate_worktree)[1].id = 11;
        assert_eq!(
            read(&duplicate_worktree),
            Err("two worktrees share id 000000000000000b".to_owned())
        );

        let mut duplicate_view = kept();
        rows(&mut duplicate_view)[0]
            .terminals
            .push(lost_terminal(21));
        assert_eq!(
            read(&duplicate_view),
            Err("worktree main has two views with id 0000000000000015".to_owned())
        );
    }

    #[test]
    fn a_project_worktree_or_terminal_of_id_0_or_a_key_unread_is_refused() {
        let zeroed: [fn(&mut api::Project); 3] = [
            |project| project.id = 0,
            |project| rows(project)[1].id = 0,
            |project| rows(project)[0].terminals[1].id = 0,
        ];
        for zero in zeroed {
            let mut kept = kept();
            zero(&mut kept);
            let refused = read(&kept).unwrap_err();
            assert!(refused.contains("has id 0"), "{refused}");
        }
        let mut kept = kept();
        let unmade = api::TerminalKey {
            id: 4,
            made_at: None,
        };
        rows(&mut kept)[0].terminals[0].state = Some(terminal::State::Running(terminal::Running {
            key: Some(unmade),
            ..terminal::Running::default()
        }));
        let refused = read(&kept).unwrap_err();
        assert!(refused.starts_with("terminal "), "{refused}");
    }

    #[test]
    fn projects_that_list_more_worktrees_than_luned_keeps_are_refused() {
        let listing = |count: usize| {
            let mut kept = kept();
            let each = |id: usize| row(u64::try_from(id).unwrap(), &format!("t{id}"));
            *rows(&mut kept) = (1..=count).map(each).collect();
            read(&kept)
        };
        assert_eq!(
            listing(WORKTREES_MAX).unwrap().worktrees().len(),
            WORKTREES_MAX
        );
        let refused = listing(WORKTREES_MAX + 1).unwrap_err();
        assert!(
            refused.contains(&format!("over the {WORKTREES_MAX} kept")),
            "{refused}"
        );
    }

    #[test]
    fn projects_that_list_more_views_than_luned_keeps_are_refused() {
        let listing = |total: usize| {
            let mut kept = kept();
            let mut next_id = 1u64;
            let mut worktrees = Vec::new();
            let mut remaining = total;
            let mut worktree_index = 1u64;
            while remaining > 0 {
                let take = remaining.min(LAYOUT_VIEWS_MAX);
                let mut entry = row(worktree_index, &format!("t{worktree_index}"));
                entry.terminals = (0..take)
                    .map(|_| {
                        let id = next_id;
                        next_id += 1;
                        lost_terminal(id)
                    })
                    .collect();
                worktrees.push(entry);
                remaining -= take;
                worktree_index += 1;
            }
            *rows(&mut kept) = worktrees;
            read(&kept)
        };
        assert!(listing(VIEWS_MAX).is_ok(), "{VIEWS_MAX} views fit");
        let over = format!(
            "they hold {} views, over the {VIEWS_MAX} kept",
            VIEWS_MAX + 1
        );
        assert_eq!(listing(VIEWS_MAX + 1), Err(over));
    }

    #[test]
    fn a_terminal_reads_its_state_sum_type_and_refuses_illegal_legacy_shapes() {
        let mut typed = kept();
        rows(&mut typed)[0].terminals = vec![
            api::Terminal {
                id: 30,
                folder: "/w/a".to_owned(),
                state: Some(terminal::State::Running(terminal::Running {
                    key: Some(key(8)),
                    command: Some("claude".to_owned()),
                    titled: Some(api::Titled {
                        topic: Some("Fixing".to_owned()),
                    }),
                    shell: Some(Doing::Ready.to_api()),
                })),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 31,
                folder: "/w/a".to_owned(),
                state: Some(terminal::State::Ended(terminal::Ended {
                    key: Some(key(9)),
                    titled: Some(api::Titled {
                        topic: Some("Done".to_owned()),
                    }),
                })),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 32,
                folder: "/w/a".to_owned(),
                state: Some(terminal::State::Unlisted(key(10))),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 33,
                folder: "/w/a".to_owned(),
                state: Some(terminal::State::StateLost(())),
                ..api::Terminal::default()
            },
            api::Terminal {
                id: 34,
                folder: "/w/a".to_owned(),
                state: Some(terminal::State::StateLooking(())),
                ..api::Terminal::default()
            },
        ];
        let project = read(&typed).unwrap();
        let terminals: Vec<&Terminal> = project.worktrees()[0].terminals().collect();
        assert!(matches!(
            &terminals[0].found,
            Found::Running {
                key,
                command: Some(cmd),
                titled: Some(Titled { topic: Some(topic) }),
                told: Told::Doing(Doing::Ready),
            } if *key == keyed(8) && cmd.as_str() == "claude" && topic.as_str() == "Fixing"
        ));
        assert!(matches!(
            &terminals[1].found,
            Found::Ended { key, titled: Some(Titled { topic: Some(topic) }) }
                if *key == keyed(9) && topic.as_str() == "Done"
        ));
        assert_eq!(terminals[2].found, Found::Unlisted(keyed(10)));
        assert_eq!(terminals[3].found, Found::Lost);
        assert_eq!(terminals[4].found, Found::Looking);

        #[expect(
            deprecated,
            reason = "verify legacy terminal fallback decoding and validation for older peers"
        )]
        {
            let mut legacy = kept();
            rows(&mut legacy)[0].terminals = vec![
                api::Terminal {
                    id: 50,
                    found: Some(terminal::Found::Key(key(12))),
                    folder: "/w/a".to_owned(),
                    command: Some("claude".to_owned()),
                    titled: Some(api::Titled {
                        topic: Some("Legacy".to_owned()),
                    }),
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 51,
                    found: Some(terminal::Found::Key(key(13))),
                    folder: "/w/a".to_owned(),
                    titled: Some(api::Titled {
                        topic: Some("Held".to_owned()),
                    }),
                    held: true,
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 52,
                    found: Some(terminal::Found::Lost(())),
                    folder: "/w/a".to_owned(),
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 53,
                    found: Some(terminal::Found::Looking(())),
                    folder: "/w/a".to_owned(),
                    ..api::Terminal::default()
                },
            ];
            let legacy_project = read(&legacy).unwrap();
            let legacy_terminals: Vec<&Terminal> =
                legacy_project.worktrees()[0].terminals().collect();
            assert!(matches!(
                &legacy_terminals[0].found,
                Found::Running {
                    key,
                    command: Some(cmd),
                    titled: Some(Titled { topic: Some(topic) }),
                    ..
                } if *key == keyed(12) && cmd.as_str() == "claude" && topic.as_str() == "Legacy"
            ));
            assert!(matches!(
                &legacy_terminals[1].found,
                Found::Ended { key, titled: Some(Titled { topic: Some(topic) }) }
                    if *key == keyed(13) && topic.as_str() == "Held"
            ));
            assert_eq!(legacy_terminals[2].found, Found::Lost);
            assert_eq!(legacy_terminals[3].found, Found::Looking);

            let refused = [
                api::Terminal {
                    id: 40,
                    folder: "/w/a".to_owned(),
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 40,
                    found: Some(terminal::Found::Lost(())),
                    folder: "/w/a".to_owned(),
                    command: Some("sleep 600".to_owned()),
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 40,
                    found: Some(terminal::Found::Key(key(11))),
                    folder: "/w/a".to_owned(),
                    command: Some("sleep 600".to_owned()),
                    held: true,
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 40,
                    found: Some(terminal::Found::Key(key(11))),
                    folder: "/w/a".to_owned(),
                    command: Some(String::new()),
                    ..api::Terminal::default()
                },
                api::Terminal {
                    id: 40,
                    found: Some(terminal::Found::Key(key(11))),
                    folder: "/w/a".to_owned(),
                    titled: Some(api::Titled {
                        topic: Some(String::new()),
                    }),
                    ..api::Terminal::default()
                },
            ];
            for bad in refused {
                let mut project = kept();
                rows(&mut project)[0].terminals = vec![bad.clone()];
                assert!(read(&project).is_err(), "{bad:?}");
            }
        }
    }

    #[test]
    fn a_project_whose_folder_is_no_absolute_path_is_refused() {
        let mut unrooted = kept();
        unrooted.dir = "w".to_owned();
        let refused = read(&unrooted).unwrap_err();
        assert_eq!(
            refused,
            "project bitwarden backup's folder: \"w\" is no absolute path"
        );
        assert_eq!(read(&kept()).unwrap().dir.as_str(), "/w");
    }

    #[test]
    fn a_project_holds_its_folder_or_its_clone_s_worktrees_and_says_which() {
        let mut folder = kept();
        let mut own = rows(&mut folder).remove(0);
        own.folder = folder.dir.clone();
        folder.holds = Some(api::project::Holds::Folder(own));
        let project = read(&folder).unwrap();
        let Holds::Folder(own) = &project.holds else {
            panic!("a folder holds its own worktree: {:?}", project.holds);
        };
        assert_eq!((own.id, project.worktrees().len()), (worktree(11), 1));
        let clone = read(&kept()).unwrap();
        let ids: Vec<WorktreeId> = clone.worktrees().iter().map(|it| it.id).collect();
        assert_eq!(ids, [worktree(11), worktree(12)]);
        folder.holds = None;
        assert_eq!(
            read(&folder),
            Err("project bitwarden backup says not what it holds".to_owned())
        );
    }

    #[test]
    fn a_worktree_said_with_no_stage_folder_or_arrangement_lune_reads_is_refused() {
        type Broke = fn(&mut api::Worktree);
        let unknown = "worktree docs says no stage lune knows";
        let broken: [(Broke, &str); 5] = [
            (
                |it| it.name = String::new(),
                "worktree 000000000000000c of project bitwarden backup has an empty name",
            ),
            (|it| it.seen = None, unknown),
            (|it| it.seen = Some(api::worktree::Seen::Stage(99)), unknown),
            (
                |it| it.folder = "w/docs".to_owned(),
                "worktree docs's folder: \"w/docs\" is no absolute path",
            ),
            (
                |it| {
                    it.tabs = vec![api::ListedTab { views: Vec::new() }];
                },
                "worktree docs has an empty tab",
            ),
        ];
        for (broke, why) in broken {
            let mut kept = kept();
            broke(&mut rows(&mut kept)[1]);
            assert_eq!(read(&kept), Err(why.to_owned()));
        }
    }

    #[test]
    fn a_terminal_whose_folder_is_no_folder_luned_keeps_is_refused() {
        let unnamed = "a path holds a part that is no name: empty, `.` or `..`";
        let unkept = [
            ("", "\"\" is no absolute path".to_owned()),
            ("w/a", "\"w/a\" is no absolute path".to_owned()),
            ("/w/../a", format!("\"/w/../a\": {unnamed}")),
        ];
        for (folder, why) in unkept {
            let mut kept = kept();
            rows(&mut kept)[0].terminals[1].folder = folder.to_owned();
            let refused = format!("terminal 0000000000000016's folder: {why}");
            assert_eq!(read(&kept), Err(refused), "{folder:?}");
        }
    }

    #[test]
    fn a_clone_lists_the_worktrees_not_open_under_its_folder_or_is_refused() {
        use api::project::clone::Listing;
        let told = |unopened: api::project::Unopened| {
            let mut kept = kept();
            let Some(api::project::Holds::Clone(clone)) = &mut kept.holds else {
                panic!("the project is a clone");
            };
            clone.listing = Some(Listing::Unopened(unopened));
            read(&kept).map(|it| it.holds)
        };
        let listing = |subfolders: Vec<String>| {
            told(api::project::Unopened {
                subfolders,
                folders: Vec::new(),
            })
        };
        let elsewhere = |folders: Vec<String>| {
            told(api::project::Unopened {
                subfolders: Vec::new(),
                folders,
            })
        };
        let unopened = |holds: Holds| {
            let Holds::Clone { unopened, .. } = holds else {
                panic!("a clone: {holds:?}");
            };
            unopened
        };
        let spike = listing(vec!["spike".to_owned()]).map(unopened);
        assert_eq!(
            spike,
            Ok(Unopened::Listed(vec![Dir::parse("/w/spike").unwrap()]))
        );
        let unsaid = unopened(read(&kept()).unwrap().holds);
        assert_eq!(
            unsaid,
            Unopened::Unlisted("luned says nothing of them".to_owned())
        );
        let xdg = "/data/lune/worktrees/app-1/feat".to_owned();
        assert_eq!(
            elsewhere(vec![xdg.clone()]).map(unopened),
            Ok(Unopened::Listed(vec![Dir::parse(&xdg).unwrap()]))
        );
        let clone = "project bitwarden backup's clone";
        let open = format!("{clone}: /w/docs is said not open, and a worktree is open there");
        assert_eq!(elsewhere(vec!["/w/docs".to_owned()]), Err(open));
        assert!(elsewhere(vec!["docs".to_owned()]).is_err());
        assert!(listing(vec![xdg]).is_err());
        let open = format!("{clone}: docs is said not open, and a worktree is open there");
        assert_eq!(listing(vec!["docs".to_owned()]), Err(open));
        let root = format!("{clone}: : a worktree is below its clone's root, and never the root");
        assert_eq!(listing(vec![String::new()]), Err(root));
        let max = CLONE_WORKTREES_MAX;
        let many = |count: usize| (0..count).map(|it| format!("s{it}")).collect();
        assert!(listing(many(max)).is_ok(), "a clone lists {max} not open");
        let over = max + 1;
        let over = format!("it lists {over} worktrees not open, over the {max} a clone holds");
        let over = format!("{clone}: {over}");
        assert_eq!(listing(many(max + 1)), Err(over));
    }

    #[test]
    fn a_flow_row_reads_its_number_and_what_it_waits_for() {
        let said = |status, up_next, start_after: Option<(&str, Option<u64>)>| {
            FlowRow::of_api(&api::FlowSummary {
                worktree: 11,
                flow_name: "ship".to_owned(),
                mode: api::FlowMode::Unattended.into(),
                harness: api::Harness::ClaudeCode.into(),
                step_number: 1,
                step_total: 3,
                stage_label: "implement".to_owned(),
                badge: "queued".to_owned(),
                status: Some(status),
                up_next,
                start_after: start_after.map(|(target, worktree)| api::FlowDependency {
                    target: target.to_owned(),
                    worktree,
                    pr_url: None,
                }),
                land_after: Some(api::FlowDependency {
                    target: "#7".to_owned(),
                    worktree: Some(13),
                    pr_url: Some("https://github.com/acme/lune/pull/7".to_owned()),
                }),
                label: Some("#11".to_owned()),
                ..api::FlowSummary::default()
            })
        };
        let queued = || api::flow_summary::Status::Queued(());
        let running = || api::flow_summary::Status::Running(());

        let row = said(queued(), Some(2), Some(("#1602", Some(12)))).unwrap();
        assert_eq!(row.up_next, NonZeroU32::new(2));
        assert_eq!(row.start_after.as_ref().unwrap().target, "#1602");
        let waits_for: Vec<u64> = row.waits_for().map(WorktreeId::get).collect();
        assert_eq!(waits_for, [12, 13]);
        let pull = row.land_after.as_ref().unwrap().pull.as_ref().unwrap();
        assert_eq!(pull.repository().to_string(), "acme/lune");
        assert_eq!(row.start_after.as_ref().unwrap().pull, None);
        assert_eq!(row.label.as_ref().unwrap().as_str(), "#11");

        let unordered = said(queued(), None, None).unwrap();
        assert_eq!(unordered.status, FlowStatus::Queued);
        assert_eq!(unordered.up_next, None);
        assert_eq!(said(running(), None, None).unwrap().waits_for().count(), 1);

        assert!(said(queued(), Some(0), None).is_err());
        assert!(said(running(), Some(1), None).is_err());
        assert!(said(running(), None, Some(("#1602", None))).is_err());
        assert!(said(queued(), None, Some((" ", None))).is_err());
        assert!(said(queued(), None, Some(("#1602", Some(0)))).is_err());
        let long = "x".repeat(REASON_BYTES_MAX + 1);
        assert!(said(queued(), None, Some((&long, None))).is_err());
    }

    #[test]
    fn a_flow_row_reads_its_stage_kind_and_places_and_refuses_places_that_cannot_be() {
        use api::flow_summary::Place;

        let said = |place: Option<Place>, stage_kind| {
            FlowRow::of_api(&api::FlowSummary {
                worktree: 11,
                flow_name: "default".to_owned(),
                mode: api::FlowMode::Unattended.into(),
                step_number: 1,
                step_total: 4,
                stage_label: "ship it".to_owned(),
                badge: "1/4 ship it".to_owned(),
                status: Some(api::flow_summary::Status::Running(())),
                stage_kind,
                place,
                ..api::FlowSummary::default()
            })
        };
        let lands = |line: &str, number, turn| {
            Some(Place::LandingPlace(api::FlowLandingPlace {
                line: line.to_owned(),
                number,
                turn,
            }))
        };
        let old = said(None, None).unwrap();
        assert_eq!(
            (old.stage_kind, old.place),
            (None, None),
            "a luned that sends none of them is read"
        );
        for (kind, read) in [
            (api::FlowStageKind::Implement, FlowStageKind::Implement),
            (api::FlowStageKind::Review, FlowStageKind::Review),
            (api::FlowStageKind::Land, FlowStageKind::Land),
        ] {
            let row = said(None, Some(kind.into())).unwrap();
            assert_eq!(row.stage_kind, Some(read));
        }
        for unknown in [0, 99] {
            assert_eq!(said(None, Some(unknown)).unwrap().stage_kind, None);
        }
        let holds = api::FlowLandingTurn::Holds.into();
        let row = said(lands("acme/widget", 1, holds), None).unwrap();
        let place = LandingPlace {
            line: "acme/widget".to_owned(),
            number: NonZeroU32::MIN,
            turn: LandingTurn::Holds,
        };
        assert_eq!(row.place, Some(FlowPlace::Landing(place)));
        let row = said(lands("acme/widget", 2, 99), None).unwrap();
        let turn = row.place.as_ref().and_then(FlowPlace::landing);
        let turn = turn.map(|place| place.turn);
        assert_eq!(turn, Some(LandingTurn::Waits), "an unknown turn waits");
        let row = said(Some(Place::StartPlace(3)), None).unwrap();
        assert_eq!(row.place, NonZeroU32::new(3).map(FlowPlace::Start));

        assert!(said(Some(Place::StartPlace(0)), None).is_err());
        assert!(said(lands("acme/widget", 0, holds), None).is_err());
        assert!(said(lands(" ", 1, holds), None).is_err());
        let long = "x".repeat(crate::flows::LANDING_LINE_BYTES_MAX + 1);
        assert!(said(lands(&long, 1, holds), None).is_err());
    }

    #[test]
    fn flow_row_accepts_valid_summary_and_rejects_illegal_wire_values() {
        let valid = || api::FlowSummary {
            worktree: 11,
            flow_name: "default".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            harness: api::Harness::ClaudeCode.into(),
            harness_next: None,
            step_number: 2,
            step_total: 4,
            stage_label: "tigerstyle".to_owned(),
            badge: "2/4 tigerstyle".to_owned(),
            detail: None,
            active_view: Some(21),
            resume_session: None,
            controls: vec![
                api::FlowControl::Pause.into(),
                api::FlowControl::Abort.into(),
            ],
            past_steps: Vec::new(),
            stage_skills: vec!["tigerstyle".to_owned()],
            status: Some(api::flow_summary::Status::Running(())),
            effort: None,
            step_limits: None,
            landing: false,
            overnight: false,
            pending_land_hold: None,
            land_hold_editable: false,
            since_secs: None,
            title: None,
            up_next: None,
            start_after: None,
            land_after: None,
            stage_kind: None,
            place: None,
            label: None,
            harness_reason: None,
        };
        let row = FlowRow::of_api(&valid()).unwrap();
        assert_eq!(row.step, StepAt::of(2, 4).unwrap());
        assert_eq!(row.title, None);
        assert_eq!(row.title_or("issue-7"), "issue-7");
        for (said, shown) in [
            ("Cache proofs between runs", "Cache proofs between runs"),
            (" two\nlines\u{1b}\u{202e} ", "two lines"),
            ("\u{7}\n", "issue-7"),
        ] {
            let mut titled = valid();
            titled.title = Some(said.to_owned());
            let row = FlowRow::of_api(&titled).unwrap();
            assert_eq!(row.title_or("issue-7"), shown, "{said:?}");
        }
        assert_eq!(
            row.stage_skills
                .as_ref()
                .map(ReviewSkills::comma_separated)
                .as_deref(),
            Some("tigerstyle")
        );
        assert!(!row.status.is_taken_over());
        assert_eq!(row.active_view, ViewId::of(21));

        for harness in Harness::ALL {
            let summary = api::FlowSummary {
                harness: harness.to_api().into(),
                ..valid()
            };
            assert_eq!(FlowRow::of_api(&summary).unwrap().harness, Some(harness));
        }
        let unknown = api::FlowSummary {
            harness: 99,
            ..valid()
        };
        assert_eq!(FlowRow::of_api(&unknown).unwrap().harness, None);

        let mut bad_mode = valid();
        bad_mode.mode = api::FlowMode::Unspecified.into();
        assert!(FlowRow::of_api(&bad_mode).is_err());

        let awaiting = |why: &str| {
            let mut paused = valid();
            paused.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::UserPaused.into(),
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: Some(why.to_owned()),
            }));
            FlowRow::of_api(&paused).map(|row| row.awaiting_idle)
        };
        assert_eq!(
            awaiting("  current step is still ending  ")
                .unwrap()
                .as_deref(),
            Some("current step is still ending")
        );
        assert_eq!(awaiting("   ").unwrap(), None);
        assert!(awaiting(&"x".repeat(REASON_BYTES_MAX + 1)).is_err());

        let mut missing_status = valid();
        missing_status.status = None;
        assert!(FlowRow::of_api(&missing_status).is_err());

        let mut with_hold = valid();
        with_hold.pending_land_hold = Some("wait for QA".to_owned());
        assert_eq!(
            FlowRow::of_api(&with_hold)
                .unwrap()
                .pending_land_hold
                .as_deref(),
            Some("wait for QA")
        );

        let mut blank_hold = valid();
        blank_hold.pending_land_hold = Some("   ".to_owned());
        assert_eq!(
            FlowRow::of_api(&blank_hold).unwrap().pending_land_hold,
            None
        );

        let mut huge_hold = valid();
        huge_hold.pending_land_hold = Some("a".repeat(5000));
        assert!(FlowRow::of_api(&huge_hold).is_err());

        let mut zero_view = valid();
        zero_view.active_view = Some(0);
        assert!(FlowRow::of_api(&zero_view).is_err());

        let mut bad_step = valid();
        bad_step.step_number = 5;
        assert!(FlowRow::of_api(&bad_step).is_err());

        let mut too_many_controls = valid();
        too_many_controls.controls =
            vec![api::FlowControl::Pause.into(); FlowControl::ALL.len() + 1];
        assert!(FlowRow::of_api(&too_many_controls).is_err());

        let mut twice = valid();
        twice.controls = vec![api::FlowControl::Pause.into(); 2];
        assert!(FlowRow::of_api(&twice).is_err());

        let mut long_name = valid();
        long_name.flow_name = "n".repeat(crate::flows::NAME_BYTES_MAX + 1);
        assert!(FlowRow::of_api(&long_name).is_err());

        let mut control_label = valid();
        control_label.stage_label = "\x07".to_owned();
        assert!(FlowRow::of_api(&control_label).is_err());

        let mut control_name = valid();
        control_name.flow_name = "bad\x1bname".to_owned();
        assert!(FlowRow::of_api(&control_name).is_err());

        let mut paused = valid();
        paused.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::DirtyTree.into(),
            taken_over: false,
            notice_dismissed: false,
            limit_resets_at_secs: None,
            awaiting_idle: None,
        }));
        let row = FlowRow::of_api(&paused).unwrap();
        assert_eq!(row.status.pause_reason(), Some(PauseReason::DirtyTree));

        let mut confirming = valid();
        confirming.status = Some(api::flow_summary::Status::ConfirmMerge(()));
        assert_eq!(
            FlowRow::of_api(&confirming).unwrap().status,
            FlowStatus::ConfirmMerge
        );

        let mut flag_session = valid();
        flag_session.resume_session = Some("--dangerously-skip-permissions".to_owned());
        assert!(FlowRow::of_api(&flag_session).is_err());

        let mut blank_skill = valid();
        blank_skill.stage_skills = vec![" ".to_owned()];
        assert!(FlowRow::of_api(&blank_skill).is_err());

        let mut multi_skill = valid();
        multi_skill.stage_skills = vec![
            "thermo-nuclear-review".to_owned(),
            "tigerstyle".to_owned(),
            "make-illegal-states-unrepresentable".to_owned(),
        ];
        assert_eq!(
            FlowRow::of_api(&multi_skill)
                .unwrap()
                .stage_skills
                .as_ref()
                .map(ReviewSkills::comma_separated)
                .as_deref(),
            Some("thermo-nuclear-review, tigerstyle, make-illegal-states-unrepresentable")
        );

        let mut duplicate_skills = multi_skill;
        duplicate_skills.stage_skills = vec!["tigerstyle".to_owned(), "tigerstyle".to_owned()];
        assert!(FlowRow::of_api(&duplicate_skills).is_err());

        let mut paused_taken_over = paused.clone();
        paused_taken_over.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::DirtyTree.into(),
            taken_over: true,
            notice_dismissed: false,
            limit_resets_at_secs: None,
            awaiting_idle: None,
        }));
        let row = FlowRow::of_api(&paused_taken_over).unwrap();
        assert!(row.status.is_taken_over());
        assert!(!row.status.is_notice_dismissed());

        let mut running_with_dismiss = valid();
        running_with_dismiss
            .controls
            .push(api::FlowControl::DismissNotice.into());
        assert!(FlowRow::of_api(&running_with_dismiss).is_err());

        let mut paused_with_dismiss = paused.clone();
        paused_with_dismiss
            .controls
            .push(api::FlowControl::DismissNotice.into());
        assert!(
            FlowRow::of_api(&paused_with_dismiss)
                .unwrap()
                .has_control(FlowControl::DismissNotice)
        );

        let mut dismissed_with_dismiss = paused_with_dismiss;
        dismissed_with_dismiss.status =
            Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::DirtyTree.into(),
                taken_over: false,
                notice_dismissed: true,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            }));
        assert!(FlowRow::of_api(&dismissed_with_dismiss).is_err());

        let mut paused_dismissed = paused;
        paused_dismissed.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::DirtyTree.into(),
            taken_over: false,
            notice_dismissed: true,
            limit_resets_at_secs: None,
            awaiting_idle: None,
        }));
        let row = FlowRow::of_api(&paused_dismissed).unwrap();
        assert!(row.status.is_notice_dismissed());
        assert!(!row.status.needs_you());
        assert_eq!(row.status.hue(), lune_protocol::moonlight::Hue::Mute);

        let mut structured = valid();
        structured.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::StepFailed.into(),
            taken_over: true,
            notice_dismissed: true,
            limit_resets_at_secs: None,
            awaiting_idle: None,
        }));
        let structured_row = FlowRow::of_api(&structured).unwrap();
        assert_eq!(
            structured_row.status,
            FlowStatus::Paused {
                reason: crate::flows::PauseReason::StepFailed,
                taken_over: true,
                notice_dismissed: true,
            }
        );

        let mut structured_bad_reason = structured;
        structured_bad_reason.status =
            Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::Unspecified.into(),
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            }));
        assert!(FlowRow::of_api(&structured_bad_reason).is_err());

        let mut limit_waiting = valid();
        limit_waiting.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::AgentQuotaLimited.into(),
            taken_over: false,
            notice_dismissed: false,
            limit_resets_at_secs: Some(1_700_000_000),
            awaiting_idle: None,
        }));
        let limit_row = FlowRow::of_api(&limit_waiting).unwrap();
        assert_eq!(
            limit_row.limit_resets_at,
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        );

        let mut limit_taken_over = valid();
        limit_taken_over.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::AgentQuotaLimited.into(),
            taken_over: true,
            notice_dismissed: false,
            limit_resets_at_secs: Some(1_700_000_000),
            awaiting_idle: None,
        }));
        assert!(FlowRow::of_api(&limit_taken_over).is_err());

        let mut dirty_with_reset = valid();
        dirty_with_reset.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::DirtyTree.into(),
            taken_over: false,
            notice_dismissed: false,
            limit_resets_at_secs: Some(1_700_000_000),
            awaiting_idle: None,
        }));
        assert!(FlowRow::of_api(&dirty_with_reset).is_err());

        let mut stopping_take_over = valid();
        stopping_take_over.status = Some(api::flow_summary::Status::StoppingTakeOver(()));
        let row = FlowRow::of_api(&stopping_take_over).unwrap();
        assert!(row.status.is_stopping_for_take_over());
        assert!(!row.status.is_taken_over());

        let mut held = valid();
        held.badge = "held".to_owned();
        held.detail = Some("waiting for deploy".to_owned());
        held.status = Some(api::flow_summary::Status::Held(api::FlowHeldStatus {
            notice_dismissed: false,
        }));
        held.controls = vec![
            api::FlowControl::Advance.into(),
            api::FlowControl::DismissNotice.into(),
            api::FlowControl::Abort.into(),
        ];
        let held_row = FlowRow::of_api(&held).unwrap();
        assert_eq!(
            held_row.status,
            FlowStatus::Held {
                notice_dismissed: false
            }
        );
        assert!(held_row.status.needs_you());
        assert!(!held_row.is_finished());
        assert!(held_row.has_control(FlowControl::Advance));
        assert!(held_row.has_control(FlowControl::DismissNotice));

        let mut held_dismissed_bad = held.clone();
        held_dismissed_bad.status = Some(api::flow_summary::Status::Held(api::FlowHeldStatus {
            notice_dismissed: true,
        }));
        assert!(FlowRow::of_api(&held_dismissed_bad).is_err());

        let mut held_dismissed = held;
        held_dismissed.status = Some(api::flow_summary::Status::Held(api::FlowHeldStatus {
            notice_dismissed: true,
        }));
        held_dismissed.controls = vec![
            api::FlowControl::Advance.into(),
            api::FlowControl::Abort.into(),
        ];
        let held_dismissed_row = FlowRow::of_api(&held_dismissed).unwrap();
        assert!(held_dismissed_row.status.is_notice_dismissed());
        assert!(!held_dismissed_row.status.needs_you());
        assert_eq!(
            held_dismissed_row.status.hue(),
            lune_protocol::moonlight::Hue::Mute
        );

        let mut bad_limits = valid();
        bad_limits.step_limits = Some(api::FlowStepLimits {
            timeout_secs: 0,
            idle_secs: 120,
        });
        assert!(FlowRow::of_api(&bad_limits).is_err());

        let mut good_limits = valid();
        good_limits.step_limits = Some(api::FlowStepLimits {
            timeout_secs: 3600,
            idle_secs: 300,
        });
        let row = FlowRow::of_api(&good_limits).unwrap();
        assert_eq!(
            row.step_limits,
            Some(crate::flows::StepLimits::of(
                crate::flows::StepTimeout::of(3600).unwrap(),
                crate::flows::StepIdle::of(300).unwrap(),
            ))
        );
    }

    #[test]
    fn view_ids_are_unique_across_worktrees_and_projects_and_a_layout_is_bounded() {
        let mut duplicate_across_worktrees = kept();
        rows(&mut duplicate_across_worktrees)[1].terminals[0].id = 21;
        assert!(
            read(&duplicate_across_worktrees)
                .unwrap_err()
                .contains("two views have id")
        );

        let mut second_project = api::Project {
            id: 8,
            name: "other".to_owned(),
            dir: "/w/other".to_owned(),
            holds: Some(api::project::Holds::Folder(api::Worktree {
                terminals: vec![lost_terminal(23)],
                ..row(99, "other")
            })),
            ..api::Project::default()
        };
        assert!(
            listed(&[kept(), second_project.clone()])
                .unwrap_err()
                .contains("two views have id")
        );
        second_project.id = 7;
        assert!(
            listed(&[kept(), second_project])
                .unwrap_err()
                .contains("two projects have id")
        );

        let mut over_layout = kept();
        let over_per_layout = u64::try_from(LAYOUT_VIEWS_MAX + 1).unwrap();
        rows(&mut over_layout)[0].terminals = (1..=over_per_layout)
            .map(|id| lost_terminal(100 + id))
            .collect();
        assert!(
            read(&over_layout)
                .unwrap_err()
                .contains(&format!("over the {LAYOUT_VIEWS_MAX} a layout holds"))
        );

        let mut overlong_unopened = kept();
        let long_sub = "a".repeat(crate::projects::PATH_BYTES_MAX - 1);
        let Some(api::project::Holds::Clone(clone)) = &mut overlong_unopened.holds else {
            panic!("the project is a clone");
        };
        clone.listing = Some(api::project::clone::Listing::Unopened(
            api::project::Unopened {
                subfolders: vec![long_sub],
                folders: Vec::new(),
            },
        ));
        let refused = read(&overlong_unopened).unwrap_err();
        assert!(refused.contains("longer than"), "{refused}");
    }

    #[test]
    fn sleeping_terminal_requires_timestamp_valid_harness_and_non_blank_topic() {
        let sleeping_row = |sleeping: terminal::Sleeping| {
            let mut project = kept();
            let term = api::Terminal {
                id: 21,
                folder: "/w/lune".to_owned(),
                state: Some(terminal::State::Sleeping(sleeping)),
                ..api::Terminal::default()
            };
            rows(&mut project)[0].terminals = vec![term];
            project
        };

        let missing_since = sleeping_row(terminal::Sleeping {
            harness: api::Harness::ClaudeCode.into(),
            topic: Some("Ready".to_owned()),
            since: None,
        });
        assert!(
            read(&missing_since)
                .unwrap_err()
                .contains("missing timestamp")
        );

        let negative_since = sleeping_row(terminal::Sleeping {
            harness: api::Harness::ClaudeCode.into(),
            topic: None,
            since: Some(prost_types::Timestamp {
                seconds: -1,
                nanos: 0,
            }),
        });
        assert!(read(&negative_since).unwrap_err().contains("bad timestamp"));

        let blank_topic = sleeping_row(terminal::Sleeping {
            harness: api::Harness::ClaudeCode.into(),
            topic: Some("   ".to_owned()),
            since: Some(prost_types::Timestamp {
                seconds: 1_700_000_000,
                nanos: 0,
            }),
        });
        assert!(read(&blank_topic).unwrap_err().contains("empty topic"));

        let valid = sleeping_row(terminal::Sleeping {
            harness: api::Harness::Codex.into(),
            topic: Some("Idle refactor".to_owned()),
            since: Some(prost_types::Timestamp {
                seconds: 1_700_000_000,
                nanos: 0,
            }),
        });
        assert!(read(&valid).is_ok());
    }

    #[test]
    fn listed_views_preserves_layout_order_for_terminals_and_non_terminals_and_refuses_mismatches()
    {
        use api::listed_view::Kind;

        let lv = |id: u64, kind: Option<Kind>| api::ListedView { id, kind };
        let mut mixed = kept();
        rows(&mut mixed)[0].listed_views = vec![
            lv(21, Some(Kind::Terminal(()))),
            lv(90, Some(Kind::Review(()))),
            lv(91, Some(Kind::Welcome(()))),
            lv(22, Some(Kind::Terminal(()))),
            lv(92, Some(Kind::Dashboard(()))),
            lv(93, Some(Kind::Board(()))),
        ];
        let project = read(&mixed).unwrap();
        let wt = &project.worktrees()[0];
        let summary: Vec<(u64, &str)> = wt
            .views
            .iter()
            .map(|view| match view {
                View::Terminal(t) => (t.id.get(), "terminal"),
                View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Review,
                } => (id.get(), "review"),
                View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Welcome,
                } => (id.get(), "welcome"),
                View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Findings,
                } => (id.get(), "findings"),
                View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Dashboard,
                } => (id.get(), "dashboard"),
                View::NonTerminal {
                    id,
                    kind: NonTerminalKind::File,
                } => (id.get(), "file"),
                View::NonTerminal {
                    id,
                    kind: NonTerminalKind::Board,
                } => (id.get(), "board"),
            })
            .collect();
        assert_eq!(
            summary,
            [
                (21, "terminal"),
                (90, "review"),
                (91, "welcome"),
                (22, "terminal"),
                (92, "dashboard"),
                (93, "board"),
            ]
        );
        let terminal_ids: Vec<u64> = wt.terminals().map(|t| t.id.get()).collect();
        assert_eq!(terminal_ids, [21, 22]);

        let mut zero_id = kept();
        rows(&mut zero_id)[0].listed_views = vec![lv(0, Some(Kind::Review(())))];
        assert!(read(&zero_id).unwrap_err().contains("has id 0"));

        let mut missing_kind = kept();
        rows(&mut missing_kind)[0].listed_views = vec![lv(90, None)];
        assert!(read(&missing_kind).unwrap_err().contains("no view kind"));

        let mut wrong_terminal_id = kept();
        rows(&mut wrong_terminal_id)[0].listed_views = vec![
            lv(22, Some(Kind::Terminal(()))),
            lv(21, Some(Kind::Terminal(()))),
        ];
        assert!(
            read(&wrong_terminal_id)
                .unwrap_err()
                .contains("where terminals has")
        );

        let mut extra_terminal_listed = kept();
        rows(&mut extra_terminal_listed)[0].listed_views = vec![
            lv(21, Some(Kind::Terminal(()))),
            lv(22, Some(Kind::Terminal(()))),
            lv(29, Some(Kind::Terminal(()))),
        ];
        assert!(
            read(&extra_terminal_listed)
                .unwrap_err()
                .contains("missing from terminals")
        );

        let mut unlisted_terminal = kept();
        rows(&mut unlisted_terminal)[0].listed_views = vec![lv(21, Some(Kind::Terminal(())))];
        assert!(
            read(&unlisted_terminal)
                .unwrap_err()
                .contains("unlisted in listed_views")
        );

        let mut dup_with_review = kept();
        rows(&mut dup_with_review)[0].listed_views = vec![
            lv(21, Some(Kind::Terminal(()))),
            lv(21, Some(Kind::Review(()))),
            lv(22, Some(Kind::Terminal(()))),
        ];
        assert!(
            read(&dup_with_review)
                .unwrap_err()
                .contains("two views with id")
        );

        let mut dup_across_worktrees = kept();
        rows(&mut dup_across_worktrees)[0].listed_views = vec![
            lv(21, Some(Kind::Terminal(()))),
            lv(23, Some(Kind::Review(()))),
            lv(22, Some(Kind::Terminal(()))),
        ];
        assert!(
            read(&dup_across_worktrees)
                .unwrap_err()
                .contains("two views have id")
        );
    }

    #[test]
    fn duplicate_orchestrators_are_rejected_at_the_wire_boundary() {
        let orch = |id, key_id, role: api::TerminalRole| api::Terminal {
            id,
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(key_id)),
                ..terminal::Running::default()
            })),
            folder: "/w/p".to_owned(),
            role: Some(role.into()),
            ..api::Terminal::default()
        };
        let project = |id, name: &str, wt_id, terminals| api::Project {
            id,
            name: name.to_owned(),
            dir: format!("/w/{name}"),
            holds: Some(api::project::Holds::Folder(api::Worktree {
                terminals,
                ..row(wt_id, name)
            })),
            ..api::Project::default()
        };
        let two_in_one_project = [project(
            1,
            "lune",
            10,
            vec![
                orch(21, 1, api::TerminalRole::ProjectOrchestrator),
                orch(22, 2, api::TerminalRole::ProjectOrchestrator),
            ],
        )];
        let err = listed(&two_in_one_project).unwrap_err();
        assert!(err.contains("more than one orchestrator"), "{err}");

        let two_mains = [
            project(
                1,
                "orch-a",
                10,
                vec![orch(21, 1, api::TerminalRole::MainOrchestrator)],
            ),
            project(
                2,
                "orch-b",
                20,
                vec![orch(22, 2, api::TerminalRole::MainOrchestrator)],
            ),
        ];
        let err = listed(&two_mains).unwrap_err();
        assert!(err.contains("more than one main orchestrator"), "{err}");

        let valid = [
            project(
                1,
                "orch-a",
                10,
                vec![orch(21, 1, api::TerminalRole::MainOrchestrator)],
            ),
            project(
                2,
                "lune",
                20,
                vec![orch(22, 2, api::TerminalRole::ProjectOrchestrator)],
            ),
        ];
        assert_eq!(listed(&valid).unwrap().len(), 2);
    }

    #[test]
    fn flow_row_maps_harness_next() {
        let mut summary = api::FlowSummary {
            worktree: 10,
            harness: api::Harness::ClaudeCode.into(),
            harness_next: Some(api::Harness::Codex.into()),
            flow_name: "pr".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: "1/3 implement".to_owned(),
            status: Some(api::flow_summary::Status::Running(())),
            ..api::FlowSummary::default()
        };
        let mapped = FlowRow::of_api(&summary).unwrap();
        assert_eq!(mapped.harness, Some(Harness::ClaudeCode));
        assert_eq!(mapped.harness_next, Some(FlowHarness::Codex));
        assert_eq!(mapped.harness_said(), "claude → codex at its next step");
        assert_eq!(mapped.took_switch(FlowHarness::Codex), Ok(()));
        assert!(mapped.took_switch(FlowHarness::Pi).is_err());

        summary.harness_next = None;
        let cleared = FlowRow::of_api(&summary).unwrap();
        assert_eq!(cleared.harness_next, None);
        assert_eq!(cleared.harness_said(), "claude");
        assert_eq!(cleared.took_switch(FlowHarness::ClaudeCode), Ok(()));
        let ignored = cleared.took_switch(FlowHarness::Codex).unwrap_err();
        assert!(
            ignored.starts_with("luned left the flow on claude"),
            "{ignored}"
        );

        summary.harness_next = Some(api::Harness::Unspecified.into());
        let unspecified = FlowRow::of_api(&summary).unwrap();
        assert_eq!(unspecified.harness_next, None);
    }

    #[test]
    fn flow_row_maps_overnight_and_harness_eligibility() {
        let mut summary = api::FlowSummary {
            worktree: 10,
            harness: api::Harness::ClaudeCode.into(),
            flow_name: "pr".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: "1/3 implement".to_owned(),
            status: Some(api::flow_summary::Status::Running(())),
            overnight: true,
            ..api::FlowSummary::default()
        };
        let overnight = FlowRow::of_api(&summary).unwrap();
        assert!(overnight.overnight);
        assert!(overnight.can_switch_active_harness());

        summary.overnight = false;
        let regular = FlowRow::of_api(&summary).unwrap();
        assert!(!regular.overnight);

        summary.status = Some(api::flow_summary::Status::Merged(()));
        let finished = FlowRow::of_api(&summary).unwrap();
        assert!(!finished.is_paused());
        assert!(!finished.can_switch_active_harness());

        for reason in [
            api::FlowPauseReason::UserPaused,
            api::FlowPauseReason::AgentQuotaLimited,
            api::FlowPauseReason::GithubRateLimited,
        ] {
            summary.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: reason.into(),
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            }));
            let paused = FlowRow::of_api(&summary).unwrap();
            assert!(paused.is_paused());
            assert!(!paused.can_switch_active_harness());
        }
    }

    #[test]
    fn ask_view_state_machine_and_api_roundtrip() {
        use crate::projects::{AskOutcome, AskState, AskView};

        let one_shot = AskState::Running { keep: false };
        assert_eq!(
            one_shot.on_turn_finished(AskOutcome::Answered),
            AskState::Closing
        );
        assert_eq!(
            one_shot.on_turn_finished(AskOutcome::WaitingOnUser),
            AskState::WaitingOnUser { keep: false }
        );
        assert_eq!(
            one_shot.on_turn_finished(AskOutcome::Failed),
            AskState::Failed { keep: false }
        );
        assert_eq!(
            one_shot.on_turn_finished(AskOutcome::Unanswered),
            AskState::Unanswered { keep: false }
        );
        assert_eq!(
            AskState::WaitingOnUser { keep: false }
                .on_turn_started(false)
                .on_turn_finished(AskOutcome::Answered),
            AskState::Closing
        );
        assert_eq!(
            AskState::WaitingOnUser { keep: false }
                .on_turn_started(true)
                .on_turn_finished(AskOutcome::Answered),
            AskState::Kept
        );

        let kept = AskState::Running { keep: true };
        assert_eq!(kept.on_turn_finished(AskOutcome::Answered), AskState::Kept);
        assert_eq!(
            AskState::Kept
                .on_turn_started(false)
                .on_turn_finished(AskOutcome::Answered),
            AskState::Kept
        );

        let taken = one_shot.on_user_takeover();
        assert_eq!(taken, AskState::TakenOver);
        assert_eq!(
            taken
                .on_turn_started(true)
                .on_turn_finished(AskOutcome::Answered),
            AskState::TakenOver
        );

        for state in [
            AskState::Running { keep: false },
            AskState::Running { keep: true },
            AskState::Closing,
            AskState::Kept,
            AskState::WaitingOnUser { keep: false },
            AskState::WaitingOnUser { keep: true },
            AskState::Failed { keep: false },
            AskState::Failed { keep: true },
            AskState::Unanswered { keep: false },
            AskState::Unanswered { keep: true },
            AskState::TakenOver,
        ] {
            let ask = AskView::parse("lune orchestrator", "check pricing", state).unwrap();
            let roundtrip = AskView::of_api(&ask.to_api()).unwrap();
            assert_eq!(roundtrip, ask);
        }

        assert!(AskState::of_api(api::AskViewState::Closing.into(), true).is_err());
        assert!(AskState::of_api(api::AskViewState::Kept.into(), false).is_err());
        assert!(AskState::of_api(api::AskViewState::TakenOver.into(), true).is_err());
        assert!(AskState::of_api(api::AskViewState::Unspecified.into(), false).is_err());

        assert_eq!(
            AskView::sanitize_field("0123456789\x00", 10, "ask"),
            "0123456789"
        );
        let sanitized = AskView::parse("agent", "first", AskState::Kept)
            .unwrap()
            .with_sanitized_why_and_state("bad\x00input\nsecond line", AskState::Kept);
        assert_eq!(sanitized.why(), "bad input");

        let mut roled_ask = api::Terminal {
            id: 5,
            folder: "/w/lune".to_owned(),
            role: Some(api::TerminalRole::ProjectOrchestrator.into()),
            ask: Some(sanitized.to_api()),
            state: Some(api::terminal::State::Running(api::terminal::Running {
                key: Some(api::TerminalKey {
                    id: 5,
                    made_at: Some(prost_types::Timestamp {
                        seconds: 1,
                        nanos: 0,
                    }),
                }),
                ..Default::default()
            })),
            ..Default::default()
        };
        assert!(
            parse_terminal(&roled_ask, "lune")
                .unwrap_err()
                .contains("orchestrator terminal cannot also carry ask view metadata")
        );
        roled_ask.role = None;
        roled_ask.ship_log = Some(true);
        assert!(
            parse_terminal(&roled_ask, "lune")
                .unwrap_err()
                .contains("ship's log cannot also carry ask view metadata")
        );
    }

    #[test]
    fn listed_preserves_missing_and_renamed_and_exposes_cross_project_lookups() {
        let mut first = kept();
        first.missing = true;
        rows(&mut first)[0].renamed = true;

        let mut second = api::Project {
            id: 8,
            name: "other".to_owned(),
            dir: "/other".to_owned(),
            missing: false,
            holds: Some(api::project::Holds::Folder(api::Worktree {
                folder: "/other".to_owned(),
                terminals: vec![running_terminal(31, key(9), None)],
                ..row(19, "other")
            })),
        };
        second.missing = false;

        let all = listed(&[first, second]).unwrap();
        assert_eq!(all.len(), 2);
        assert!(!all.is_empty());
        assert_eq!(all.projects().len(), 2);
        assert!(all.projects()[0].missing());
        assert!(!all.projects()[1].missing());
        assert!(all.projects()[0].worktrees()[0].renamed());
        assert!(!all.projects()[0].worktrees()[1].renamed());
        assert_eq!(
            all.view_of(keyed(4)),
            Some((worktree(11), ViewId::of(21).unwrap()))
        );
        assert_eq!(
            all.view_of(keyed(9)),
            Some((worktree(19), ViewId::of(31).unwrap()))
        );
        assert_eq!(all.terminal_key(ViewId::of(21).unwrap()), Some(keyed(4)));
        assert_eq!(all.terminal_key(ViewId::of(31).unwrap()), Some(keyed(9)));
        assert_eq!(all.terminal_key(ViewId::of(22).unwrap()), None);
    }

    #[test]
    fn folder_scratch_and_visit_worktrees_must_match_their_project_dir() {
        let kinds: [fn(api::Worktree) -> api::project::Holds; 3] = [
            api::project::Holds::Folder,
            api::project::Holds::Scratch,
            api::project::Holds::Visit,
        ];
        for make_holds in kinds {
            let mut project = kept();
            let mut own = rows(&mut project).remove(0);
            own.folder = "/w".to_owned();
            project.holds = Some(make_holds(own.clone()));
            assert!(read(&project).is_ok());

            own.folder = "/w/elsewhere".to_owned();
            project.holds = Some(make_holds(own));
            let err = read(&project).unwrap_err();
            assert!(
                err.contains("not at the project's folder /w"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn clone_allows_external_git_worktree_folders_and_rejects_duplicate_open_folders() {
        let mut git_clone = kept();
        rows(&mut git_clone)[0].folder = "/w".to_owned();
        rows(&mut git_clone)[1].folder = "/data/lune/worktrees/app-1/feat".to_owned();
        let parsed = read(&git_clone).unwrap();
        assert_eq!(parsed.worktrees()[0].folder().as_str(), "/w");
        assert_eq!(
            parsed.worktrees()[1].folder().as_str(),
            "/data/lune/worktrees/app-1/feat"
        );

        let mut dup_folder = kept();
        rows(&mut dup_folder)[1].folder = rows(&mut dup_folder)[0].folder.clone();
        let err = read(&dup_folder).unwrap_err();
        assert_eq!(
            err,
            "project bitwarden backup holds two worktrees at /w/main"
        );
    }

    #[test]
    fn listed_enforces_projects_max_bound() {
        let empty_clone = |index: usize| api::Project {
            id: u64::try_from(index + 1).unwrap(),
            name: format!("p{index}"),
            dir: format!("/w/p{index}"),
            holds: Some(api::project::Holds::Clone(api::project::Clone {
                worktrees: Vec::new(),
                listing: None,
            })),
            ..api::Project::default()
        };
        let at_limit: Vec<api::Project> = (0..PROJECTS_MAX).map(empty_clone).collect();
        assert_eq!(listed(&at_limit).unwrap().len(), PROJECTS_MAX);

        let over_limit: Vec<api::Project> = (0..=PROJECTS_MAX).map(empty_clone).collect();
        let err = listed(&over_limit).unwrap_err();
        assert!(
            err.contains(&format!("over the {PROJECTS_MAX} kept")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn ship_log_rejects_orchestrator_and_duplicate_ship_logs_and_preserves_tristate() {
        let mut tristate = kept();
        let first = &mut rows(&mut tristate)[0];
        first.terminals[0].ship_log = Some(true);
        first.terminals[1].ship_log = Some(false);
        rows(&mut tristate)[1].terminals[0].ship_log = None;
        let parsed = read(&tristate).unwrap();
        let first_terms: Vec<&Terminal> = parsed.worktrees()[0].terminals().collect();
        assert!(first_terms[0].ship_log());
        assert_eq!(first_terms[0].ship_log_said(), Some(true));
        assert!(!first_terms[1].ship_log());
        assert_eq!(first_terms[1].ship_log_said(), Some(false));
        let second_term = parsed.worktrees()[1].terminals().next().unwrap();
        assert!(!second_term.ship_log());
        assert_eq!(second_term.ship_log_said(), None);

        let mut orch_log = kept();
        let term = &mut rows(&mut orch_log)[0].terminals[0];
        term.role = Some(api::TerminalRole::ProjectOrchestrator.into());
        term.ship_log = Some(true);
        let err = read(&orch_log).unwrap_err();
        assert!(
            err.contains("orchestrator terminal cannot also be a ship's log"),
            "unexpected error: {err}"
        );

        let mut two_logs = kept();
        let first = &mut rows(&mut two_logs)[0];
        first.terminals[0].ship_log = Some(true);
        first.terminals[1].ship_log = Some(true);
        let err = read(&two_logs).unwrap_err();
        assert!(
            err.contains("holds more than one ship's log"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn worktree_rejects_flow_with_zero_or_mismatched_worktree_id() {
        let flow = |worktree_id: u64| api::FlowSummary {
            worktree: worktree_id,
            flow_name: "ship".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            harness: api::Harness::ClaudeCode.into(),
            step_number: 1,
            step_total: 2,
            stage_label: "implement".to_owned(),
            badge: "running".to_owned(),
            status: Some(api::flow_summary::Status::Running(())),
            ..api::FlowSummary::default()
        };

        let mut valid = kept();
        rows(&mut valid)[0].flow = Some(flow(11));
        assert!(read(&valid).is_ok());

        let mut zero_owner = kept();
        rows(&mut zero_owner)[0].flow = Some(flow(0));
        let err = read(&zero_owner).unwrap_err();
        assert!(
            err.contains("flow has no worktree"),
            "unexpected error: {err}"
        );

        let mut wrong_owner = kept();
        rows(&mut wrong_owner)[0].flow = Some(flow(12));
        let err = read(&wrong_owner).unwrap_err();
        assert!(
            err.contains("flow belongs to worktree"),
            "unexpected error: {err}"
        );
    }
}

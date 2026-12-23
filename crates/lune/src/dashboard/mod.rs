mod model;
mod plots;
mod render;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEvent, MouseEventKind};
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use crate::machines::Machine;
use crate::menu::PaneKey;

pub use model::{AutomationDetail, AutomationTarget, Board, Jump, NeedTarget, State, Work};

use render::{
    AutomationOverlayView, FramePlan, LayoutMode, Notch, RowKind, Scroll, SectionPlan,
    draw_automation_overlay, draw_frame, layout_mode, plan_frame, plan_unbounded,
};

pub const TAB: &str = "Dashboard";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Section {
    #[default]
    NeedsYou,
    Flows,
    Agents,
    PullRequests,
    Usage,
    Machines,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::NeedsYou,
        Section::Flows,
        Section::Agents,
        Section::PullRequests,
        Section::Usage,
        Section::Machines,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Section::NeedsYou => 0,
            Section::Flows => 1,
            Section::Agents => 2,
            Section::PullRequests => 3,
            Section::Usage => 4,
            Section::Machines => 5,
        }
    }

    #[must_use]
    pub const fn next(self) -> Section {
        Section::ALL[(self.index() + 1) % Section::ALL.len()]
    }

    #[must_use]
    pub const fn prev(self) -> Section {
        Section::ALL[(self.index() + Section::ALL.len() - 1) % Section::ALL.len()]
    }
}

const _: () = assert!(Section::ALL.len() == 6);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DashboardAction {
    None,
    Redraw,
    Jump(Jump),
    ResolveNeed(NeedTarget),
    ToggleAutomationPause(AutomationTarget),
    RunAutomationNow(AutomationTarget),
    InspectAutomation(AutomationTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    Jump(Jump),
    Need(NeedTarget),
    Automation { on: Machine, id: String },
}

impl Selection {
    fn of(row: &render::RenderedRow) -> Option<Self> {
        match &row.kind {
            RowKind::Jump(jump) => Some(Self::Jump(jump.clone())),
            RowKind::Automation(target) => Some(Self::Automation {
                on: target.on.clone(),
                id: target.id.clone(),
            }),
            kind => kind.need().map(Self::Need),
        }
    }

    fn matches(&self, row: &render::RenderedRow) -> bool {
        match self {
            Self::Jump(jump) => matches!(&row.kind, RowKind::Jump(other) if jump == other),
            Self::Need(target) => row.kind.need().as_ref() == Some(target),
            Self::Automation { on, id } => {
                matches!(&row.kind, RowKind::Automation(target) if target.on == *on && target.id == *id)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chosen {
    section: Section,
    selection: Selection,
    at: usize,
}

impl Chosen {
    fn again(self, rows: &[render::RenderedRow]) -> Option<Chosen> {
        let last = rows.len().checked_sub(1)?;
        if rows
            .get(self.at)
            .is_some_and(|row| self.selection.matches(row))
        {
            return Some(self);
        }
        let nearest = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| self.selection.matches(row))
            .min_by_key(|(at, _)| at.abs_diff(self.at))
            .map(|(at, _)| at);
        chosen_at(self.section, rows, nearest.unwrap_or(self.at.min(last)))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Nav {
    focused: Section,
    rows: [usize; 6],
    box_scroll: [Scroll; 6],
    narrow_scroll: Scroll,
    unfolded: [bool; 6],
    chosen: Option<Chosen>,
    visible_need: Option<NeedTarget>,
    last_area: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FramedPlanKey {
    Wide {
        area: Rect,
        unfolded: [bool; 6],
    },
    Narrow {
        width: u16,
        height: u16,
        focused: Section,
        unfolded: [bool; 6],
    },
}

impl FramedPlanKey {
    const fn of(area: Rect, focused: Section, unfolded: [bool; 6]) -> FramedPlanKey {
        match layout_mode(area) {
            LayoutMode::Wide => FramedPlanKey::Wide { area, unfolded },
            LayoutMode::Narrow => FramedPlanKey::Narrow {
                width: area.width,
                height: area.height,
                focused,
                unfolded,
            },
        }
    }
}

#[derive(Clone, Debug)]
enum CachedPlan {
    Unbounded(Box<[SectionPlan; 6]>),
    Framed {
        key: FramedPlanKey,
        plan: Box<FramePlan>,
    },
}

impl CachedPlan {
    fn build(board: &Board, nav: &Nav) -> CachedPlan {
        let view = board.view();
        match nav.last_area {
            Some(area) => {
                let key = FramedPlanKey::of(area, nav.focused, nav.unfolded);
                let plan = plan_frame(&view, area, nav.focused, nav.unfolded);
                assert_eq!(plan.mode, layout_mode(area));
                CachedPlan::Framed {
                    key,
                    plan: Box::new(plan),
                }
            }
            None => CachedPlan::Unbounded(Box::new(plan_unbounded(&view))),
        }
    }

    fn sections(&self) -> &[SectionPlan; 6] {
        match self {
            CachedPlan::Unbounded(sections) => sections,
            CachedPlan::Framed { plan, .. } => &plan.sections,
        }
    }
}

#[derive(Clone, Debug)]
struct LoadedBoard {
    board: Arc<Board>,
    cached: CachedPlan,
}

impl LoadedBoard {
    fn new(board: Arc<Board>, nav: &Nav) -> LoadedBoard {
        let cached = CachedPlan::build(&board, nav);
        LoadedBoard { board, cached }
    }

    fn sections(&mut self, nav: &Nav) -> &[SectionPlan; 6] {
        if let Some(area) = nav.last_area {
            &self.frame_plan(area, nav.focused, nav.unfolded).sections
        } else {
            if !matches!(self.cached, CachedPlan::Unbounded(_)) {
                self.cached = CachedPlan::Unbounded(Box::new(plan_unbounded(&self.board.view())));
            }
            self.cached.sections()
        }
    }

    fn frame_plan(&mut self, area: Rect, focused: Section, unfolded: [bool; 6]) -> &FramePlan {
        let key = FramedPlanKey::of(area, focused, unfolded);
        let hit = matches!(&self.cached, CachedPlan::Framed { key: cached, .. } if *cached == key);
        if !hit {
            let plan = plan_frame(&self.board.view(), area, focused, unfolded);
            assert_eq!(plan.mode, layout_mode(area));
            self.cached = CachedPlan::Framed {
                key,
                plan: Box::new(plan),
            };
        }
        match &self.cached {
            CachedPlan::Framed { plan, .. } => {
                assert_eq!(plan.mode, layout_mode(area));
                plan
            }
            CachedPlan::Unbounded(_) => unreachable!("framed plan populated above"),
        }
    }
}

impl Nav {
    fn sync_chosen_in(&mut self, plans: &[SectionPlan; 6]) {
        let idx = self.focused.index();
        let rows = plans[idx].rows();
        self.rows[idx] = self.rows[idx].min(rows.len().saturating_sub(1));
        self.chosen = chosen_at(self.focused, rows, self.rows[idx]);
    }

    fn sync_chosen(&mut self, loaded: &mut LoadedBoard) {
        let plans = loaded.sections(self);
        self.sync_chosen_in(plans);
    }

    fn follow_focused(&mut self) -> bool {
        let idx = self.focused.index();
        let held = self.box_scroll[idx].is_held() || self.narrow_scroll.is_held();
        self.box_scroll[idx] = self.box_scroll[idx].follows();
        self.narrow_scroll = self.narrow_scroll.follows();
        held
    }

    fn wheeled(&mut self, plan: &FramePlan, area: Rect, notch: Notch, at: Position) {
        assert!(area.contains(at));
        assert_eq!(plan.mode, layout_mode(area));
        match plan.mode {
            LayoutMode::Wide => {
                let Some(section) = Section::ALL
                    .into_iter()
                    .find(|section| plan.boxes[section.index()].contains(at))
                else {
                    return;
                };
                let idx = section.index();
                let shown = &plan.sections[idx];
                let most = shown.rows().len().saturating_sub(shown.viewport_rows);
                self.box_scroll[idx] = self.box_scroll[idx].wheeled(notch, most);
            }
            LayoutMode::Narrow => {
                let most = plan.narrow_lines().saturating_sub(plan.body_height);
                self.narrow_scroll = self.narrow_scroll.wheeled(notch, most);
            }
        }
    }

    fn navigate(
        &mut self,
        pane_key: PaneKey,
        kind: KeyEventKind,
        loaded: &mut LoadedBoard,
    ) -> DashboardAction {
        let mode = self.last_area.map_or(LayoutMode::Wide, layout_mode);
        let cur_sec = self.focused;
        let cur_idx = cur_sec.index();
        let (cur_len, cur_viewport) = {
            let section = &loaded.sections(self)[cur_idx];
            (section.rows().len(), section.viewport_rows)
        };
        let cur_last = cur_len.saturating_sub(1);
        self.rows[cur_idx] = self.rows[cur_idx].min(cur_last);

        match pane_key {
            PaneKey::Bare(KeyCode::Tab) => {
                self.focused = cur_sec.next();
                self.rows[self.focused.index()] = 0;
                self.sync_chosen(loaded);
                DashboardAction::Redraw
            }
            PaneKey::Bare(KeyCode::BackTab) => {
                self.focused = cur_sec.prev();
                self.rows[self.focused.index()] = 0;
                self.sync_chosen(loaded);
                DashboardAction::Redraw
            }
            PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => {
                if self.rows[cur_idx] < cur_last {
                    self.rows[cur_idx] += 1;
                    self.sync_chosen(loaded);
                    DashboardAction::Redraw
                } else if cur_sec != Section::Machines {
                    self.focused = cur_sec.next();
                    self.rows[self.focused.index()] = 0;
                    self.sync_chosen(loaded);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => {
                if self.rows[cur_idx] > 0 {
                    self.rows[cur_idx] -= 1;
                    self.sync_chosen(loaded);
                    DashboardAction::Redraw
                } else if cur_sec != Section::NeedsYou {
                    self.focused = cur_sec.prev();
                    let prev_idx = self.focused.index();
                    let plans = loaded.sections(self);
                    self.rows[prev_idx] = plans[prev_idx].rows().len().saturating_sub(1);
                    self.sync_chosen_in(plans);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            PaneKey::Bare(KeyCode::Home) | PaneKey::Shortcut('g') => {
                if self.focused == Section::NeedsYou
                    && self.rows[0] == 0
                    && self.box_scroll[0].top() == 0
                    && self.narrow_scroll.top() == 0
                {
                    return DashboardAction::None;
                }
                self.focused = Section::NeedsYou;
                self.rows[0] = 0;
                self.box_scroll[0] = Scroll::default();
                self.narrow_scroll = Scroll::default();
                self.sync_chosen(loaded);
                DashboardAction::Redraw
            }
            PaneKey::Bare(KeyCode::End) | PaneKey::Shortcut('G') => {
                let prev_focus = self.focused;
                let prev_row = self.rows[Section::Machines.index()];
                self.focused = Section::Machines;
                let plans = loaded.sections(self);
                let last = plans[Section::Machines.index()]
                    .rows()
                    .len()
                    .saturating_sub(1);
                if prev_focus == Section::Machines && prev_row == last {
                    return DashboardAction::None;
                }
                self.rows[Section::Machines.index()] = last;
                self.sync_chosen_in(plans);
                DashboardAction::Redraw
            }
            PaneKey::Bare(KeyCode::PageDown) => {
                let page = cur_viewport.max(1);
                if self.rows[cur_idx] < cur_last {
                    self.rows[cur_idx] = (self.rows[cur_idx] + page).min(cur_last);
                    self.sync_chosen(loaded);
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::Machines {
                    self.focused = cur_sec.next();
                    self.rows[self.focused.index()] = 0;
                    self.sync_chosen(loaded);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            PaneKey::Bare(KeyCode::PageUp) => {
                let page = cur_viewport.max(1);
                if self.rows[cur_idx] > 0 {
                    self.rows[cur_idx] = self.rows[cur_idx].saturating_sub(page);
                    self.sync_chosen(loaded);
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::NeedsYou {
                    self.focused = cur_sec.prev();
                    let prev_idx = self.focused.index();
                    let plans = loaded.sections(self);
                    self.rows[prev_idx] = plans[prev_idx].rows().len().saturating_sub(1);
                    self.sync_chosen_in(plans);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            PaneKey::Bare(KeyCode::Enter) => {
                let kind = loaded.sections(self)[cur_idx]
                    .rows()
                    .get(self.rows[cur_idx])
                    .map(|row| row.kind.clone());
                match kind {
                    Some(RowKind::Unfold(section)) => {
                        self.unfolded[section.index()] = true;
                        self.sync_chosen(loaded);
                        DashboardAction::Redraw
                    }
                    Some(RowKind::Jump(jump) | RowKind::Need { jump, .. }) => {
                        DashboardAction::Jump(jump)
                    }
                    Some(RowKind::Automation(target)) => DashboardAction::InspectAutomation(target),
                    Some(RowKind::Decorative | RowKind::Passive) | None => DashboardAction::None,
                }
            }
            PaneKey::Shortcut('r') if kind == KeyEventKind::Press => self
                .chosen_need()
                .cloned()
                .map_or(DashboardAction::None, DashboardAction::ResolveNeed),
            PaneKey::Shortcut('p') if kind == KeyEventKind::Press => {
                let target = loaded.sections(self)[cur_idx]
                    .rows()
                    .get(self.rows[cur_idx])
                    .and_then(|row| row.kind.automation())
                    .cloned();
                target.map_or(
                    DashboardAction::None,
                    DashboardAction::ToggleAutomationPause,
                )
            }
            PaneKey::Shortcut('x') if kind == KeyEventKind::Press => {
                let target = loaded.sections(self)[cur_idx]
                    .rows()
                    .get(self.rows[cur_idx])
                    .and_then(|row| row.kind.automation())
                    .cloned();
                target.map_or(DashboardAction::None, DashboardAction::RunAutomationNow)
            }
            _ => DashboardAction::None,
        }
    }

    fn chosen_need(&self) -> Option<&NeedTarget> {
        let visible = self.visible_need.as_ref()?;
        match &self.chosen {
            Some(Chosen {
                selection: Selection::Need(chosen),
                ..
            }) if chosen == visible => Some(visible),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OverlayState {
    Loading(AutomationTarget),
    Loaded {
        target: AutomationTarget,
        detail: Box<AutomationDetail>,
    },
    Failed {
        target: AutomationTarget,
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutomationOverlay {
    state: OverlayState,
    scroll: usize,
    viewport_rows: usize,
}

impl AutomationOverlay {
    fn loading(target: AutomationTarget) -> AutomationOverlay {
        AutomationOverlay {
            state: OverlayState::Loading(target),
            scroll: 0,
            viewport_rows: 10,
        }
    }

    fn target(&self) -> &AutomationTarget {
        match &self.state {
            OverlayState::Loading(target)
            | OverlayState::Loaded { target, .. }
            | OverlayState::Failed { target, .. } => target,
        }
    }

    fn as_view(&self) -> AutomationOverlayView<'_> {
        match &self.state {
            OverlayState::Loading(target) => AutomationOverlayView::Loading(target),
            OverlayState::Loaded { target, detail } => AutomationOverlayView::Loaded {
                target,
                detail: detail.as_ref(),
            },
            OverlayState::Failed { target, error } => AutomationOverlayView::Failed {
                target,
                error: error.as_str(),
            },
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DashboardPane {
    nav: Nav,
    loaded: Option<LoadedBoard>,
    overlay: Option<AutomationOverlay>,
}

impl PartialEq for DashboardPane {
    fn eq(&self, other: &Self) -> bool {
        self.nav == other.nav
            && self.overlay == other.overlay
            && self.loaded.as_ref().map(|loaded| &loaded.board)
                == other.loaded.as_ref().map(|loaded| &loaded.board)
    }
}

const fn navigates(pane_key: PaneKey) -> bool {
    matches!(
        pane_key,
        PaneKey::Shortcut('j' | 'k' | 'g' | 'G')
            | PaneKey::Bare(
                KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Down
                    | KeyCode::Up
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageDown
                    | KeyCode::PageUp
            )
    )
}

impl Eq for DashboardPane {}

impl DashboardPane {
    pub fn show(&mut self, board: Arc<Board>) {
        if self
            .loaded
            .as_ref()
            .is_some_and(|loaded| Arc::ptr_eq(&loaded.board, &board))
        {
            return;
        }
        let loaded = self.loaded.insert(LoadedBoard::new(board, &self.nav));
        let plans = loaded.cached.sections();
        let focused_idx = self.nav.focused.index();
        let focused_rows = plans[focused_idx].rows();

        if let Some(chosen) = self.nav.chosen.take()
            && chosen.section == self.nav.focused
        {
            if let Some(again) = chosen.again(focused_rows) {
                self.nav.rows[focused_idx] = again.at;
                self.nav.chosen = Some(again);
            } else {
                self.nav.rows[focused_idx] =
                    self.nav.rows[focused_idx].min(focused_rows.len().saturating_sub(1));
                self.nav.chosen =
                    chosen_at(self.nav.focused, focused_rows, self.nav.rows[focused_idx]);
            }
        } else {
            self.nav.rows[focused_idx] =
                self.nav.rows[focused_idx].min(focused_rows.len().saturating_sub(1));
            self.nav.chosen = chosen_at(self.nav.focused, focused_rows, self.nav.rows[focused_idx]);
        }

        for section in Section::ALL {
            let idx = section.index();
            let last = plans[idx].rows().len().saturating_sub(1);
            self.nav.rows[idx] = self.nav.rows[idx].min(last);
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn focused_section(&self) -> Section {
        self.nav.focused
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        self.overlay.is_some()
    }

    pub fn automation_detail_loaded(
        &mut self,
        target: &AutomationTarget,
        result: &Result<AutomationDetail, String>,
    ) -> bool {
        let Some(overlay) = &mut self.overlay else {
            return false;
        };
        let current = overlay.target();
        if current.on != target.on || current.id != target.id {
            return false;
        }
        overlay.state = match result {
            Ok(detail) => OverlayState::Loaded {
                target: target.clone(),
                detail: Box::new(detail.clone()),
            },
            Err(error) => OverlayState::Failed {
                target: target.clone(),
                error: error.clone(),
            },
        };
        overlay.scroll = 0;
        true
    }

    pub fn mouse(&mut self, mouse: MouseEvent, local: Position) {
        let notch = match mouse.kind {
            MouseEventKind::ScrollUp => Notch::Up,
            MouseEventKind::ScrollDown => Notch::Down,
            _ => return,
        };
        if let Some(overlay) = &mut self.overlay {
            overlay.scroll = match notch {
                Notch::Up => overlay.scroll.saturating_sub(3),
                Notch::Down => overlay.scroll.saturating_add(3),
            };
            return;
        }
        let (Some(area), Some(loaded)) = (self.nav.last_area, &mut self.loaded) else {
            return;
        };
        if local.x >= area.width || local.y >= area.height {
            return;
        }
        let at = Position::new(area.x + local.x, area.y + local.y);
        let plan = loaded.frame_plan(area, self.nav.focused, self.nav.unfolded);
        self.nav.wheeled(plan, area, notch, at);
    }

    #[must_use]
    pub fn chosen_need(&self) -> Option<&NeedTarget> {
        self.loaded.as_ref()?;
        self.nav.chosen_need()
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> DashboardAction {
        if key.kind == KeyEventKind::Release {
            return DashboardAction::None;
        }
        let pane_key = PaneKey::of(key, shortcuts);
        if let Some(overlay) = &mut self.overlay {
            let page = overlay.viewport_rows.max(1);
            return match pane_key {
                PaneKey::Bare(KeyCode::Esc) | PaneKey::Shortcut('q') => {
                    self.overlay = None;
                    DashboardAction::Redraw
                }
                PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => {
                    overlay.scroll = overlay.scroll.saturating_add(1);
                    DashboardAction::Redraw
                }
                PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => {
                    overlay.scroll = overlay.scroll.saturating_sub(1);
                    DashboardAction::Redraw
                }
                PaneKey::Bare(KeyCode::PageDown) => {
                    overlay.scroll = overlay.scroll.saturating_add(page);
                    DashboardAction::Redraw
                }
                PaneKey::Bare(KeyCode::PageUp) => {
                    overlay.scroll = overlay.scroll.saturating_sub(page);
                    DashboardAction::Redraw
                }
                PaneKey::Bare(KeyCode::Home) | PaneKey::Shortcut('g') => {
                    overlay.scroll = 0;
                    DashboardAction::Redraw
                }
                PaneKey::Bare(KeyCode::End) | PaneKey::Shortcut('G') => {
                    overlay.scroll = usize::MAX;
                    DashboardAction::Redraw
                }
                _ => DashboardAction::None,
            };
        }
        let Some(loaded) = &mut self.loaded else {
            return DashboardAction::None;
        };
        let action = self.nav.navigate(pane_key, key.kind, loaded);
        if let DashboardAction::InspectAutomation(target) = &action {
            self.overlay = Some(AutomationOverlay::loading(target.clone()));
        }
        let follows = match action {
            DashboardAction::Redraw => true,
            DashboardAction::None => navigates(pane_key),
            DashboardAction::Jump(_)
            | DashboardAction::ResolveNeed(_)
            | DashboardAction::ToggleAutomationPause(_)
            | DashboardAction::RunAutomationNow(_)
            | DashboardAction::InspectAutomation(_) => false,
        };
        if !follows {
            return action;
        }
        let was_held = self.nav.follow_focused();
        if was_held && action == DashboardAction::None {
            return DashboardAction::Redraw;
        }
        action
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<crate::cursor::CursorPlacement> {
        self.nav.visible_need = None;
        if area.is_empty() {
            return None;
        }
        self.nav.last_area = Some(area);
        let Some(loaded) = &mut self.loaded else {
            let style = plots::mute();
            buffer.set_stringn(area.x, area.y, "reading…", usize::from(area.width), style);
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        };
        let plan = loaded.frame_plan(area, self.nav.focused, self.nav.unfolded);
        let drawn = draw_frame(
            plan,
            self.nav.focused,
            &mut self.nav.rows,
            &mut self.nav.box_scroll,
            &mut self.nav.narrow_scroll,
            buffer,
            area,
            focused,
            shortcuts,
        );
        self.nav.visible_need = drawn.need;
        let idx = self.nav.focused.index();
        self.nav.chosen = chosen_at(
            self.nav.focused,
            plan.sections[idx].rows(),
            self.nav.rows[idx],
        );
        if let Some(overlay) = &mut self.overlay {
            let mut scroll = overlay.scroll;
            let view = overlay.as_view();
            let drawn_overlay =
                draw_automation_overlay(&view, &mut scroll, buffer, area, shortcuts);
            overlay.scroll = scroll;
            overlay.viewport_rows = drawn_overlay.viewport_rows;
            return crate::cursor::navigation_on_row(
                buffer,
                drawn_overlay.rect,
                drawn_overlay.rect.y,
            );
        }
        let row = drawn.focused_row.unwrap_or(area);
        crate::cursor::navigation_on_row(buffer, row, row.y)
    }
}

fn chosen_at(section: Section, rows: &[render::RenderedRow], at: usize) -> Option<Chosen> {
    let selection = Selection::of(rows.get(at)?)?;
    Some(Chosen {
        section,
        selection,
        at,
    })
}

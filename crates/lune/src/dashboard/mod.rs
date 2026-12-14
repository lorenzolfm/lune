mod model;
mod plots;
mod render;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

pub use model::{Board, Jump, State, Work};

use render::{
    FramePlan, LayoutMode, Notch, RowKind, Scroll, SectionPlan, draw_frame, layout_mode,
    plan_frame, plan_unbounded,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chosen {
    section: Section,
    jump: Jump,
    at: usize,
}

impl Chosen {
    fn again(self, rows: &[render::RenderedRow]) -> Option<Chosen> {
        let last = rows.len().checked_sub(1)?;
        if rows.get(self.at).and_then(|row| row.kind.jump()) == Some(&self.jump) {
            return Some(self);
        }
        let nearest = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.kind.jump() == Some(&self.jump))
            .min_by_key(|(at, _)| at.abs_diff(self.at))
            .map(|(at, _)| at);
        let at = nearest.unwrap_or(self.at.min(last));
        let jump = rows.get(at).and_then(|row| row.kind.jump())?.clone();
        Some(Chosen {
            section: self.section,
            jump,
            at,
        })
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
    last_area: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlanKey {
    area: Option<Rect>,
    focused: Option<Section>,
    unfolded: [bool; 6],
}

#[derive(Clone, Debug)]
struct CachedPlan {
    key: PlanKey,
    plan: FramePlan,
}

impl Nav {
    fn plan_key(&self) -> PlanKey {
        let focused = match self.last_area.map(layout_mode) {
            Some(LayoutMode::Narrow) => Some(self.focused),
            Some(LayoutMode::Wide) | None => None,
        };
        PlanKey {
            area: self.last_area,
            focused,
            unfolded: self.unfolded,
        }
    }

    fn sync_chosen_in(&mut self, plans: &[SectionPlan; 6]) {
        let idx = self.focused.index();
        let rows = plans[idx].rows();
        self.rows[idx] = self.rows[idx].min(rows.len().saturating_sub(1));
        self.chosen = chosen_at(self.focused, rows, self.rows[idx]);
    }

    fn follow_focused(&mut self) -> bool {
        let idx = self.focused.index();
        let held = self.box_scroll[idx].is_held() || self.narrow_scroll.is_held();
        self.box_scroll[idx] = self.box_scroll[idx].follows();
        self.narrow_scroll = self.narrow_scroll.follows();
        held
    }

    fn wheeled(&mut self, plan: &FramePlan, notch: Notch, at: Position) {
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
}

#[derive(Clone, Debug, Default)]
pub struct DashboardPane {
    nav: Nav,
    board: Option<Arc<Board>>,
    cached_plan: Option<CachedPlan>,
}

impl PartialEq for DashboardPane {
    fn eq(&self, other: &Self) -> bool {
        self.nav == other.nav && self.board == other.board
    }
}

const fn navigates(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Char('j' | 'k' | 'g' | 'G')
            | KeyCode::Down
            | KeyCode::Up
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageDown
            | KeyCode::PageUp
    )
}

impl Eq for DashboardPane {}

impl DashboardPane {
    fn ensure_plan(&mut self) -> Option<&FramePlan> {
        let board = self.board.as_ref()?;
        let key = self.nav.plan_key();
        let hit = self
            .cached_plan
            .as_ref()
            .is_some_and(|cached| cached.key == key);
        if !hit {
            let view = board.view();
            let plan = match self.nav.last_area {
                Some(area) => plan_frame(&view, area, self.nav.focused, self.nav.unfolded),
                None => plan_unbounded(&view),
            };
            self.cached_plan = Some(CachedPlan { key, plan });
        }
        self.cached_plan.as_ref().map(|cached| &cached.plan)
    }

    fn sync_chosen(&mut self) {
        let _ = self.ensure_plan();
        let Some(cached) = self.cached_plan.as_ref() else {
            return;
        };
        self.nav.sync_chosen_in(&cached.plan.sections);
    }

    pub fn show(&mut self, board: Arc<Board>) {
        if self
            .board
            .as_ref()
            .is_some_and(|existing| Arc::ptr_eq(existing, &board))
        {
            return;
        }
        self.board = Some(board);
        self.cached_plan = None;
        let _ = self.ensure_plan();
        let plans = &self
            .cached_plan
            .as_ref()
            .expect("cached plan populated after setting board")
            .plan
            .sections;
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

    pub fn mouse(&mut self, mouse: MouseEvent, local: Position) {
        let notch = match mouse.kind {
            MouseEventKind::ScrollUp => Notch::Up,
            MouseEventKind::ScrollDown => Notch::Down,
            _ => return,
        };
        let Some(area) = self.nav.last_area else {
            return;
        };
        if self.board.is_none() {
            return;
        }
        if local.x >= area.width || local.y >= area.height {
            return;
        }
        let at = Position::new(area.x + local.x, area.y + local.y);
        assert!(area.contains(at));
        let _ = self.ensure_plan();
        let plan = &self
            .cached_plan
            .as_ref()
            .expect("cached plan populated when board is present")
            .plan;
        self.nav.wheeled(plan, notch, at);
    }

    fn navigate(&mut self, key: &KeyEvent) -> DashboardAction {
        let _ = self.ensure_plan();
        let mode = self.nav.last_area.map_or(LayoutMode::Wide, layout_mode);
        let cur_sec = self.nav.focused;
        let cur_idx = cur_sec.index();
        let (cur_len, cur_viewport) = {
            let section = &self
                .cached_plan
                .as_ref()
                .expect("cached plan populated when board is present")
                .plan
                .sections[cur_idx];
            (section.rows().len(), section.viewport_rows)
        };
        let cur_last = cur_len.saturating_sub(1);
        self.nav.rows[cur_idx] = self.nav.rows[cur_idx].min(cur_last);

        match key.code {
            KeyCode::Tab => {
                self.nav.focused = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    cur_sec.prev()
                } else {
                    cur_sec.next()
                };
                self.nav.rows[self.nav.focused.index()] = 0;
                self.sync_chosen();
                DashboardAction::Redraw
            }
            KeyCode::BackTab => {
                self.nav.focused = cur_sec.prev();
                self.nav.rows[self.nav.focused.index()] = 0;
                self.sync_chosen();
                DashboardAction::Redraw
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.nav.rows[cur_idx] < cur_last {
                    self.nav.rows[cur_idx] += 1;
                    self.sync_chosen();
                    DashboardAction::Redraw
                } else if cur_sec != Section::Machines {
                    self.nav.focused = cur_sec.next();
                    self.nav.rows[self.nav.focused.index()] = 0;
                    self.sync_chosen();
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.nav.rows[cur_idx] > 0 {
                    self.nav.rows[cur_idx] -= 1;
                    self.sync_chosen();
                    DashboardAction::Redraw
                } else if cur_sec != Section::NeedsYou {
                    self.nav.focused = cur_sec.prev();
                    let _ = self.ensure_plan();
                    let prev_idx = self.nav.focused.index();
                    let plans = &self
                        .cached_plan
                        .as_ref()
                        .expect("cached plan populated when board is present")
                        .plan
                        .sections;
                    self.nav.rows[prev_idx] = plans[prev_idx].rows().len().saturating_sub(1);
                    self.nav.sync_chosen_in(plans);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if self.nav.focused == Section::NeedsYou
                    && self.nav.rows[0] == 0
                    && self.nav.box_scroll[0].top() == 0
                    && self.nav.narrow_scroll.top() == 0
                {
                    return DashboardAction::None;
                }
                self.nav.focused = Section::NeedsYou;
                self.nav.rows[0] = 0;
                self.nav.box_scroll[0] = Scroll::default();
                self.nav.narrow_scroll = Scroll::default();
                self.sync_chosen();
                DashboardAction::Redraw
            }
            KeyCode::Char('G') | KeyCode::End => {
                let prev_focus = self.nav.focused;
                let prev_row = self.nav.rows[Section::Machines.index()];
                self.nav.focused = Section::Machines;
                let _ = self.ensure_plan();
                let plans = &self
                    .cached_plan
                    .as_ref()
                    .expect("cached plan populated when board is present")
                    .plan
                    .sections;
                let last = plans[Section::Machines.index()]
                    .rows()
                    .len()
                    .saturating_sub(1);
                if prev_focus == Section::Machines && prev_row == last {
                    return DashboardAction::None;
                }
                self.nav.rows[Section::Machines.index()] = last;
                self.nav.sync_chosen_in(plans);
                DashboardAction::Redraw
            }
            KeyCode::PageDown => {
                let page = cur_viewport.max(1);
                if self.nav.rows[cur_idx] < cur_last {
                    self.nav.rows[cur_idx] = (self.nav.rows[cur_idx] + page).min(cur_last);
                    self.sync_chosen();
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::Machines {
                    self.nav.focused = cur_sec.next();
                    self.nav.rows[self.nav.focused.index()] = 0;
                    self.sync_chosen();
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::PageUp => {
                let page = cur_viewport.max(1);
                if self.nav.rows[cur_idx] > 0 {
                    self.nav.rows[cur_idx] = self.nav.rows[cur_idx].saturating_sub(page);
                    self.sync_chosen();
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::NeedsYou {
                    self.nav.focused = cur_sec.prev();
                    let _ = self.ensure_plan();
                    let prev_idx = self.nav.focused.index();
                    let plans = &self
                        .cached_plan
                        .as_ref()
                        .expect("cached plan populated when board is present")
                        .plan
                        .sections;
                    self.nav.rows[prev_idx] = plans[prev_idx].rows().len().saturating_sub(1);
                    self.nav.sync_chosen_in(plans);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Enter => {
                let kind = self
                    .cached_plan
                    .as_ref()
                    .expect("cached plan populated when board is present")
                    .plan
                    .sections[cur_idx]
                    .rows()
                    .get(self.nav.rows[cur_idx])
                    .map(|row| row.kind.clone());
                match kind {
                    Some(RowKind::Unfold(section)) => {
                        self.nav.unfolded[section.index()] = true;
                        self.sync_chosen();
                        DashboardAction::Redraw
                    }
                    Some(RowKind::Jump(jump)) => DashboardAction::Jump(jump),
                    Some(RowKind::Decorative | RowKind::Passive) | None => DashboardAction::None,
                }
            }
            _ => DashboardAction::None,
        }
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent) -> DashboardAction {
        if key.kind == KeyEventKind::Release {
            return DashboardAction::None;
        }
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return DashboardAction::None;
        }
        if self.board.is_none() {
            return DashboardAction::None;
        }
        let action = self.navigate(key);
        let follows = match action {
            DashboardAction::Redraw => true,
            DashboardAction::None => navigates(key.code),
            DashboardAction::Jump(_) => false,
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
    pub fn draw(&mut self, buffer: &mut Buffer, area: Rect, focused: bool) {
        if area.is_empty() {
            return;
        }
        self.nav.last_area = Some(area);
        if self.board.is_none() {
            let style = plots::mute();
            buffer.set_stringn(area.x, area.y, "reading…", usize::from(area.width), style);
            return;
        }
        let _ = self.ensure_plan();
        let plan = &self
            .cached_plan
            .as_ref()
            .expect("cached plan populated when board is present")
            .plan;
        draw_frame(
            plan,
            self.nav.focused,
            &mut self.nav.rows,
            &mut self.nav.box_scroll,
            &mut self.nav.narrow_scroll,
            buffer,
            area,
            focused,
        );
        let idx = self.nav.focused.index();
        self.nav.chosen = chosen_at(
            self.nav.focused,
            plan.sections[idx].rows(),
            self.nav.rows[idx],
        );
    }
}

fn chosen_at(section: Section, rows: &[render::RenderedRow], at: usize) -> Option<Chosen> {
    let jump = rows.get(at).and_then(|row| row.kind.jump())?.clone();
    Some(Chosen { section, jump, at })
}

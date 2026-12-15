mod model;
mod plots;
mod render;
#[cfg(test)]
mod tests;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

pub use model::{Board, Jump, State, Work};

use model::BoardView;
use render::{
    LayoutMode, Notch, RowKind, Scroll, SectionPlan, draw_frame, layout_mode, plan_frame,
    plan_unbounded,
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

impl Nav {
    fn section_plans(&self, view: &BoardView<'_>) -> [SectionPlan; 6] {
        match self.last_area {
            Some(area) => plan_frame(view, area, self.focused, self.unfolded).sections,
            None => plan_unbounded(view),
        }
    }

    fn sync_chosen_in(&mut self, plans: &[SectionPlan; 6]) {
        let idx = self.focused.index();
        let rows = plans[idx].rows();
        self.rows[idx] = self.rows[idx].min(rows.len().saturating_sub(1));
        self.chosen = chosen_at(self.focused, rows, self.rows[idx]);
    }

    fn sync_chosen(&mut self, view: &BoardView<'_>) {
        let plans = self.section_plans(view);
        self.sync_chosen_in(&plans);
    }

    fn follow_focused(&mut self) -> bool {
        let idx = self.focused.index();
        let held = self.box_scroll[idx].is_held() || self.narrow_scroll.is_held();
        self.box_scroll[idx] = self.box_scroll[idx].follows();
        self.narrow_scroll = self.narrow_scroll.follows();
        held
    }

    fn wheeled(&mut self, view: &BoardView<'_>, notch: Notch, at: Position) {
        let Some(area) = self.last_area else {
            return;
        };
        assert!(area.contains(at));
        let plan = plan_frame(view, area, self.focused, self.unfolded);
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

    fn navigate(&mut self, key: &KeyEvent, view: &BoardView<'_>) -> DashboardAction {
        let plans = self.section_plans(view);
        let mode = self.last_area.map_or(LayoutMode::Wide, layout_mode);
        let cur_sec = self.focused;
        let cur_idx = cur_sec.index();
        let cur_len = plans[cur_idx].rows().len();
        let cur_last = cur_len.saturating_sub(1);
        self.rows[cur_idx] = self.rows[cur_idx].min(cur_last);

        match key.code {
            KeyCode::Tab => {
                self.focused = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    cur_sec.prev()
                } else {
                    cur_sec.next()
                };
                self.rows[self.focused.index()] = 0;
                self.sync_chosen(view);
                DashboardAction::Redraw
            }
            KeyCode::BackTab => {
                self.focused = cur_sec.prev();
                self.rows[self.focused.index()] = 0;
                self.sync_chosen(view);
                DashboardAction::Redraw
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.rows[cur_idx] < cur_last {
                    self.rows[cur_idx] += 1;
                    self.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if cur_sec != Section::Machines {
                    self.focused = cur_sec.next();
                    self.rows[self.focused.index()] = 0;
                    self.sync_chosen(view);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.rows[cur_idx] > 0 {
                    self.rows[cur_idx] -= 1;
                    self.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if cur_sec != Section::NeedsYou {
                    self.focused = cur_sec.prev();
                    let next_plans = self.section_plans(view);
                    let prev_idx = self.focused.index();
                    self.rows[prev_idx] = next_plans[prev_idx].rows().len().saturating_sub(1);
                    self.sync_chosen_in(&next_plans);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('g') | KeyCode::Home => {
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
                self.sync_chosen(view);
                DashboardAction::Redraw
            }
            KeyCode::Char('G') | KeyCode::End => {
                let prev_focus = self.focused;
                let prev_row = self.rows[Section::Machines.index()];
                self.focused = Section::Machines;
                let next_plans = self.section_plans(view);
                let last = next_plans[Section::Machines.index()]
                    .rows()
                    .len()
                    .saturating_sub(1);
                if prev_focus == Section::Machines && prev_row == last {
                    return DashboardAction::None;
                }
                self.rows[Section::Machines.index()] = last;
                self.sync_chosen_in(&next_plans);
                DashboardAction::Redraw
            }
            KeyCode::PageDown => {
                let page = plans[cur_idx].viewport_rows.max(1);
                if self.rows[cur_idx] < cur_last {
                    self.rows[cur_idx] = (self.rows[cur_idx] + page).min(cur_last);
                    self.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::Machines {
                    self.focused = cur_sec.next();
                    self.rows[self.focused.index()] = 0;
                    self.sync_chosen(view);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::PageUp => {
                let page = plans[cur_idx].viewport_rows.max(1);
                if self.rows[cur_idx] > 0 {
                    self.rows[cur_idx] = self.rows[cur_idx].saturating_sub(page);
                    self.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::NeedsYou {
                    self.focused = cur_sec.prev();
                    let next_plans = self.section_plans(view);
                    let prev_idx = self.focused.index();
                    self.rows[prev_idx] = next_plans[prev_idx].rows().len().saturating_sub(1);
                    self.sync_chosen_in(&next_plans);
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Enter => match plans[cur_idx]
                .rows()
                .get(self.rows[cur_idx])
                .map(|row| &row.kind)
            {
                Some(RowKind::Unfold(section)) => {
                    self.unfolded[section.index()] = true;
                    self.sync_chosen(view);
                    DashboardAction::Redraw
                }
                Some(RowKind::Jump(jump)) => DashboardAction::Jump(jump.clone()),
                Some(RowKind::Decorative | RowKind::Passive) | None => DashboardAction::None,
            },
            _ => DashboardAction::None,
        }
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DashboardPane {
    nav: Nav,
    board: Option<Board>,
}

impl DashboardPane {
    pub fn show(&mut self, board: Board) {
        let view = board.view();
        let plans = self.nav.section_plans(&view);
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

        self.board = Some(board);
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
        let (Some(board), Some(area)) = (self.board.as_ref(), self.nav.last_area) else {
            return;
        };
        if local.x >= area.width || local.y >= area.height {
            return;
        }
        let at = Position::new(area.x + local.x, area.y + local.y);
        self.nav.wheeled(&board.view(), notch, at);
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent) -> DashboardAction {
        if key.kind == KeyEventKind::Release {
            return DashboardAction::None;
        }
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return DashboardAction::None;
        }
        let Some(board) = self.board.as_ref() else {
            return DashboardAction::None;
        };
        let action = self.nav.navigate(key, &board.view());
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
        let Some(board) = &self.board else {
            let style = plots::mute();
            buffer.set_stringn(area.x, area.y, "reading…", usize::from(area.width), style);
            return;
        };
        let view = board.view();
        let plan = plan_frame(&view, area, self.nav.focused, self.nav.unfolded);
        draw_frame(
            &view,
            &plan,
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

mod model;
mod plots;
mod render;
#[cfg(test)]
mod tests;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

#[cfg(test)]
pub(crate) use model::{AgentLine, Cost, MachineWork, Reach};
pub use model::{Board, Jump, State, Work};

use model::BoardView;
use render::{
    LayoutMode, RowKind, SectionPlan, draw_frame, layout_mode, plan_frame, plan_unbounded,
};

pub const TAB: &str = "Dashboard";
const MOUSE_SCROLL_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ScrollMode {
    #[default]
    FollowCursor,
    Manual,
}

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
    box_scroll: [usize; 6],
    narrow_scroll: usize,
    scroll: ScrollMode,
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
            let max_box = plans[idx]
                .rows()
                .len()
                .saturating_sub(plans[idx].viewport_rows);
            self.nav.box_scroll[idx] = self.nav.box_scroll[idx].min(max_box);
        }
        if let Some(area) = self.nav.last_area {
            let plan = plan_frame(&view, area, self.nav.focused, self.nav.unfolded);
            let max_narrow = plan.narrow_line_count().saturating_sub(plan.body_height);
            self.nav.narrow_scroll = self.nav.narrow_scroll.min(max_narrow);
        }

        self.board = Some(board);
    }

    #[cfg(test)]
    #[must_use]
    pub fn focused_section(&self) -> Section {
        self.nav.focused
    }

    #[cfg(test)]
    #[must_use]
    pub fn top(&self) -> usize {
        let mode = self.nav.last_area.map_or(LayoutMode::Wide, layout_mode);
        match mode {
            LayoutMode::Wide => self.nav.box_scroll[self.nav.focused.index()],
            LayoutMode::Narrow => self.nav.narrow_scroll,
        }
    }

    fn active_viewport_rows(&self, view: &BoardView<'_>) -> usize {
        match self.nav.last_area {
            Some(area) => {
                let plan = plan_frame(view, area, self.nav.focused, self.nav.unfolded);
                match plan.mode {
                    LayoutMode::Wide => plan.sections[self.nav.focused.index()].viewport_rows,
                    LayoutMode::Narrow => plan.body_height,
                }
            }
            None => plan_unbounded(view)[self.nav.focused.index()].viewport_rows,
        }
        .max(1)
    }

    fn scroll_viewport(&mut self, delta: isize) -> bool {
        let Some(board) = self.board.as_ref() else {
            return false;
        };
        let view = board.view();
        if let Some(area) = self.nav.last_area {
            let plan = plan_frame(&view, area, self.nav.focused, self.nav.unfolded);
            match plan.mode {
                LayoutMode::Wide => {
                    let idx = self.nav.focused.index();
                    let max_top = plan.sections[idx]
                        .rows()
                        .len()
                        .saturating_sub(plan.sections[idx].viewport_rows);
                    apply_scroll(
                        &mut self.nav.box_scroll[idx],
                        max_top,
                        delta,
                        &mut self.nav.scroll,
                    )
                }
                LayoutMode::Narrow => {
                    let max_top = plan.narrow_line_count().saturating_sub(plan.body_height);
                    apply_scroll(
                        &mut self.nav.narrow_scroll,
                        max_top,
                        delta,
                        &mut self.nav.scroll,
                    )
                }
            }
        } else {
            let plans = plan_unbounded(&view);
            let idx = self.nav.focused.index();
            let max_top = plans[idx]
                .rows()
                .len()
                .saturating_sub(plans[idx].viewport_rows);
            apply_scroll(
                &mut self.nav.box_scroll[idx],
                max_top,
                delta,
                &mut self.nav.scroll,
            )
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent) {
        let rows = isize::try_from(MOUSE_SCROLL_ROWS).expect("scroll step fits in isize");
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                let _ = self.scroll_viewport(rows);
            }
            MouseEventKind::ScrollUp => {
                let _ = self.scroll_viewport(-rows);
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent) -> DashboardAction {
        if key.kind == KeyEventKind::Release {
            return DashboardAction::None;
        }
        let Some(board) = self.board.as_ref() else {
            return DashboardAction::None;
        };
        if key.modifiers == KeyModifiers::CONTROL {
            let half_page = self.active_viewport_rows(&board.view()).div_ceil(2);
            let rows = isize::try_from(half_page).unwrap_or(isize::MAX);
            let moved = match key.code {
                KeyCode::Char('d') => self.scroll_viewport(rows),
                KeyCode::Char('u') => self.scroll_viewport(-rows),
                _ => false,
            };
            return if moved {
                DashboardAction::Redraw
            } else {
                DashboardAction::None
            };
        }
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return DashboardAction::None;
        }
        let nav = &mut self.nav;
        let view = board.view();
        let plans = nav.section_plans(&view);
        let mode = nav.last_area.map_or(LayoutMode::Wide, layout_mode);
        let cur_sec = nav.focused;
        let cur_idx = cur_sec.index();
        let cur_len = plans[cur_idx].rows().len();
        let cur_last = cur_len.saturating_sub(1);
        nav.rows[cur_idx] = nav.rows[cur_idx].min(cur_last);
        let was_manual = nav.scroll == ScrollMode::Manual;

        match key.code {
            KeyCode::Tab => {
                nav.focused = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    cur_sec.prev()
                } else {
                    cur_sec.next()
                };
                nav.rows[nav.focused.index()] = 0;
                nav.scroll = ScrollMode::FollowCursor;
                nav.sync_chosen(&view);
                DashboardAction::Redraw
            }
            KeyCode::BackTab => {
                nav.focused = cur_sec.prev();
                nav.rows[nav.focused.index()] = 0;
                nav.scroll = ScrollMode::FollowCursor;
                nav.sync_chosen(&view);
                DashboardAction::Redraw
            }
            KeyCode::Char('j') | KeyCode::Down => {
                nav.scroll = ScrollMode::FollowCursor;
                if nav.rows[cur_idx] < cur_last {
                    nav.rows[cur_idx] += 1;
                    nav.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if cur_sec != Section::Machines {
                    nav.focused = cur_sec.next();
                    nav.rows[nav.focused.index()] = 0;
                    nav.sync_chosen(&view);
                    DashboardAction::Redraw
                } else if was_manual {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                nav.scroll = ScrollMode::FollowCursor;
                if nav.rows[cur_idx] > 0 {
                    nav.rows[cur_idx] -= 1;
                    nav.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if cur_sec != Section::NeedsYou {
                    nav.focused = cur_sec.prev();
                    let next_plans = nav.section_plans(&view);
                    let prev_idx = nav.focused.index();
                    nav.rows[prev_idx] = next_plans[prev_idx].rows().len().saturating_sub(1);
                    nav.sync_chosen_in(&next_plans);
                    DashboardAction::Redraw
                } else if was_manual {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if nav.focused == Section::NeedsYou
                    && nav.rows[0] == 0
                    && nav.box_scroll[0] == 0
                    && nav.narrow_scroll == 0
                    && !was_manual
                {
                    return DashboardAction::None;
                }
                nav.focused = Section::NeedsYou;
                nav.rows[0] = 0;
                nav.box_scroll[0] = 0;
                nav.narrow_scroll = 0;
                nav.scroll = ScrollMode::FollowCursor;
                nav.sync_chosen(&view);
                DashboardAction::Redraw
            }
            KeyCode::Char('G') | KeyCode::End => {
                let prev_focus = nav.focused;
                let prev_row = nav.rows[Section::Machines.index()];
                nav.focused = Section::Machines;
                let next_plans = nav.section_plans(&view);
                let last = next_plans[Section::Machines.index()]
                    .rows()
                    .len()
                    .saturating_sub(1);
                if prev_focus == Section::Machines && prev_row == last && !was_manual {
                    return DashboardAction::None;
                }
                nav.rows[Section::Machines.index()] = last;
                nav.scroll = ScrollMode::FollowCursor;
                nav.sync_chosen_in(&next_plans);
                DashboardAction::Redraw
            }
            KeyCode::PageDown => {
                nav.scroll = ScrollMode::FollowCursor;
                let page = plans[cur_idx].viewport_rows.max(1);
                if nav.rows[cur_idx] < cur_last {
                    nav.rows[cur_idx] = (nav.rows[cur_idx] + page).min(cur_last);
                    nav.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::Machines {
                    nav.focused = cur_sec.next();
                    nav.rows[nav.focused.index()] = 0;
                    nav.sync_chosen(&view);
                    DashboardAction::Redraw
                } else if was_manual {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::PageUp => {
                nav.scroll = ScrollMode::FollowCursor;
                let page = plans[cur_idx].viewport_rows.max(1);
                if nav.rows[cur_idx] > 0 {
                    nav.rows[cur_idx] = nav.rows[cur_idx].saturating_sub(page);
                    nav.sync_chosen_in(&plans);
                    DashboardAction::Redraw
                } else if mode == LayoutMode::Narrow && cur_sec != Section::NeedsYou {
                    nav.focused = cur_sec.prev();
                    let next_plans = nav.section_plans(&view);
                    let prev_idx = nav.focused.index();
                    nav.rows[prev_idx] = next_plans[prev_idx].rows().len().saturating_sub(1);
                    nav.sync_chosen_in(&next_plans);
                    DashboardAction::Redraw
                } else if was_manual {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Enter => match plans[cur_idx]
                .rows()
                .get(nav.rows[cur_idx])
                .map(|row| &row.kind)
            {
                Some(RowKind::Unfold(section)) => {
                    nav.unfolded[section.index()] = true;
                    nav.scroll = ScrollMode::FollowCursor;
                    nav.sync_chosen(&view);
                    DashboardAction::Redraw
                }
                Some(RowKind::Jump(jump)) => DashboardAction::Jump(jump.clone()),
                Some(RowKind::Decorative | RowKind::Passive) | None => DashboardAction::None,
            },
            _ => DashboardAction::None,
        }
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
            self.nav.scroll,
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

fn apply_scroll(offset: &mut usize, max_top: usize, delta: isize, mode: &mut ScrollMode) -> bool {
    let next = if delta >= 0 {
        offset.saturating_add(delta.unsigned_abs()).min(max_top)
    } else {
        offset.saturating_sub(delta.unsigned_abs()).min(max_top)
    };
    if next == *offset {
        return false;
    }
    *offset = next;
    *mode = ScrollMode::Manual;
    true
}

fn chosen_at(section: Section, rows: &[render::RenderedRow], at: usize) -> Option<Chosen> {
    let jump = rows.get(at).and_then(|row| row.kind.jump())?.clone();
    Some(Chosen { section, jump, at })
}

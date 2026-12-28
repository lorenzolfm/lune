use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use lune_domain::projects::{Dir, ProjectId};
use luned::repositories::Repository;
use luned::repositories::scratch::ScratchFolder;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::cursor::CursorPlacement;
use crate::machines::Machine;
use crate::moonlight::{self, SelectionState};
use crate::picker::{Housed, Listing};
use crate::sidebar::Place;
use crate::worktrees::Folder;

const MAX_CONTENT_WIDTH: u16 = 78;
const MAX_VISIBLE_ITEMS: usize = 16;
const PROMPT_CHARS_MAX: usize = 4096;

const _: () = assert!(MAX_VISIBLE_ITEMS > 0);
const _: () = assert!(PROMPT_CHARS_MAX > 0);
const _: () = assert!(moonlight::SELECTION_GUTTER <= u16::MAX as usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WelcomeAction {
    None,
    Changed,
    StartScratch { on: Machine, prompt: String },
    OpenProject { on: Machine, place: Place },
    OpenRepository { on: Machine, folder: Folder },
    OpenScratch { on: Machine, dir: Dir },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ItemKind {
    Project {
        on: Machine,
        place: Place,
        name: String,
        detail: String,
    },
    Repository {
        on: Machine,
        folder: Folder,
        name: String,
        detail: String,
    },
    Scratch {
        on: Machine,
        dir: Dir,
        name: String,
        detail: String,
    },
}

impl ItemKind {
    fn is_scratch(&self) -> bool {
        matches!(self, ItemKind::Scratch { .. })
    }

    fn name(&self) -> &str {
        match self {
            ItemKind::Project { name, .. }
            | ItemKind::Repository { name, .. }
            | ItemKind::Scratch { name, .. } => name,
        }
    }

    fn detail(&self) -> &str {
        match self {
            ItemKind::Project { detail, .. }
            | ItemKind::Repository { detail, .. }
            | ItemKind::Scratch { detail, .. } => detail,
        }
    }

    fn matches_query(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let needle = query.to_ascii_lowercase();
        self.name().to_ascii_lowercase().contains(&needle)
            || self.detail().to_ascii_lowercase().contains(&needle)
    }

    fn to_action(&self) -> WelcomeAction {
        match self {
            ItemKind::Project { on, place, .. } => WelcomeAction::OpenProject {
                on: on.clone(),
                place: place.clone(),
            },
            ItemKind::Repository { on, folder, .. } => WelcomeAction::OpenRepository {
                on: on.clone(),
                folder: folder.clone(),
            },
            ItemKind::Scratch { on, dir, .. } => WelcomeAction::OpenScratch {
                on: on.clone(),
                dir: dir.clone(),
            },
        }
    }
}

#[derive(Clone, Debug)]
enum HitTarget {
    Prompt,
    Action(WelcomeAction),
}

#[derive(Clone, Debug)]
struct HitRow {
    y: u16,
    x_start: u16,
    x_end: u16,
    target: HitTarget,
}

#[derive(Clone, Debug, Default)]
pub struct Launcher {
    prompt: String,
    selection: Option<usize>,
    scroll: usize,
    repositories: Vec<(Machine, Repository)>,
    scratch: Vec<(Machine, ScratchFolder)>,
    loaded: bool,
    hit_rows: Vec<HitRow>,
}

impl Launcher {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn needs_load(&self) -> bool {
        !self.loaded
    }

    pub fn mark_loading(&mut self) {
        self.loaded = true;
    }

    pub fn invalidate(&mut self) {
        self.loaded = false;
    }

    pub fn retain_remotes(&mut self, configured: &HashSet<luned::Destination>) {
        let keep = |machine: &Machine| match machine {
            Machine::Local => true,
            Machine::Remote(dest) => configured.contains(dest),
        };
        self.repositories.retain(|(machine, _)| keep(machine));
        self.scratch.retain(|(machine, _)| keep(machine));
    }

    pub fn apply_loaded(
        &mut self,
        on: &Machine,
        repositories: Option<Vec<Repository>>,
        scratch: Option<Vec<ScratchFolder>>,
    ) {
        if let Some(repositories) = repositories {
            self.set_repositories(on, repositories);
        }
        if let Some(scratch) = scratch {
            self.set_scratch(on, scratch);
        }
    }

    pub fn set_repositories(&mut self, on: &Machine, repositories: Vec<Repository>) {
        self.repositories.retain(|(machine, _)| machine != on);
        for repository in repositories {
            self.repositories.push((on.clone(), repository));
        }
    }

    pub fn set_scratch(&mut self, on: &Machine, folders: Vec<ScratchFolder>) {
        self.scratch.retain(|(machine, _)| machine != on);
        for folder in folders {
            self.scratch.push((on.clone(), folder));
        }
    }

    #[must_use]
    pub fn clear_if_active(&mut self) -> bool {
        if self.prompt.is_empty() && self.selection.is_none() {
            return false;
        }
        self.prompt.clear();
        self.selection = None;
        self.scroll = 0;
        true
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let mut count = self.prompt.chars().count();
        let mut added = false;
        for ch in text.chars() {
            if count >= PROMPT_CHARS_MAX {
                break;
            }
            let normalized = if matches!(ch, '\n' | '\r' | '\t') {
                ' '
            } else if ch.is_control() {
                continue;
            } else {
                ch
            };
            self.prompt.push(normalized);
            count += 1;
            added = true;
        }
        if added {
            self.selection = None;
            self.scroll = 0;
        }
        added
    }

    #[cfg(test)]
    #[must_use]
    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    fn items(&self, listing: &Listing) -> Vec<ItemKind> {
        let mut items = Vec::new();
        let mut open_dirs: HashSet<(Machine, String)> = HashSet::new();
        let mut open_projects: HashSet<(Machine, ProjectId)> = HashSet::new();

        for shelf in &listing.shelves {
            for housed in &shelf.projects {
                if !is_persistent_housed(housed) {
                    continue;
                }
                let id = housed.project.id();
                if !open_projects.insert((shelf.on.clone(), id)) {
                    continue;
                }
                open_dirs.insert((shelf.on.clone(), housed.dir.as_str().to_owned()));
                let place = place_of_housed(housed);
                let name = housed.project.listed().name().as_str().to_owned();
                let detail = machine_detail(&shelf.on, housed.dir.as_str());
                items.push(ItemKind::Project {
                    on: shelf.on.clone(),
                    place,
                    name,
                    detail,
                });
            }
        }

        for (on, repo) in &self.repositories {
            let dir_str = repo.path().as_str().to_owned();
            if open_dirs.contains(&(on.clone(), dir_str)) {
                continue;
            }
            let name = repo.name().as_str().to_owned();
            let detail = machine_detail(on, repo.path().as_str());
            items.push(ItemKind::Repository {
                on: on.clone(),
                folder: Folder::from(repo.path()),
                name,
                detail,
            });
        }

        for (on, folder) in &self.scratch {
            let detail = machine_detail(on, folder.path.as_str());
            items.push(ItemKind::Scratch {
                on: on.clone(),
                dir: folder.path.clone(),
                name: folder.name.clone(),
                detail,
            });
        }

        let query = self.prompt.trim();
        items
            .into_iter()
            .filter(|item| item.matches_query(query))
            .collect()
    }

    pub fn key(&mut self, key: &KeyEvent, listing: &Listing) -> WelcomeAction {
        let items = self.items(listing);
        let bare = key.modifiers.is_empty();
        let shift_only = key.modifiers == KeyModifiers::SHIFT;
        let ctrl_only = key.modifiers == KeyModifiers::CONTROL;

        match key.code {
            KeyCode::Down | KeyCode::Tab if bare => {
                self.select_next(items.len());
                WelcomeAction::Changed
            }
            KeyCode::Char('n') if ctrl_only => {
                self.select_next(items.len());
                WelcomeAction::Changed
            }
            KeyCode::Up | KeyCode::BackTab if bare || shift_only => {
                self.select_prev(items.len());
                WelcomeAction::Changed
            }
            KeyCode::Char('p') if ctrl_only => {
                self.select_prev(items.len());
                WelcomeAction::Changed
            }
            KeyCode::Enter if bare => {
                if let Some(idx) = self.selection
                    && let Some(item) = items.get(idx)
                {
                    let action = item.to_action();
                    self.prompt.clear();
                    self.selection = None;
                    self.scroll = 0;
                    return action;
                }
                let prompt = std::mem::take(&mut self.prompt);
                self.selection = None;
                self.scroll = 0;
                WelcomeAction::StartScratch {
                    on: Machine::Local,
                    prompt: prompt.trim().to_owned(),
                }
            }
            KeyCode::Esc if bare => {
                if self.clear_if_active() {
                    WelcomeAction::Changed
                } else {
                    WelcomeAction::None
                }
            }
            KeyCode::Backspace if bare => {
                if self.prompt.pop().is_some() {
                    self.selection = None;
                    self.scroll = 0;
                    WelcomeAction::Changed
                } else {
                    WelcomeAction::None
                }
            }
            KeyCode::Char('u') if ctrl_only => {
                if self.prompt.is_empty() {
                    WelcomeAction::None
                } else {
                    self.prompt.clear();
                    self.selection = None;
                    self.scroll = 0;
                    WelcomeAction::Changed
                }
            }
            KeyCode::Char(ch) if (bare || shift_only) && !ch.is_control() => {
                if self.prompt.chars().count() < PROMPT_CHARS_MAX {
                    self.prompt.push(ch);
                    self.selection = None;
                    self.scroll = 0;
                    WelcomeAction::Changed
                } else {
                    WelcomeAction::None
                }
            }
            _ => WelcomeAction::None,
        }
    }

    fn select_next(&mut self, len: usize) {
        if len == 0 {
            self.selection = None;
            self.scroll = 0;
        } else {
            self.selection = Some(match self.selection {
                Some(idx) if idx + 1 < len => idx + 1,
                None | Some(_) => 0,
            });
        }
    }

    fn select_prev(&mut self, len: usize) {
        self.selection = match self.selection {
            None | Some(0) => None,
            Some(idx) => Some(idx.saturating_sub(1).min(len.saturating_sub(1))),
        };
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> WelcomeAction {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return WelcomeAction::None;
        }
        let hit = self
            .hit_rows
            .iter()
            .find(|row| {
                row.y == mouse.row && mouse.column >= row.x_start && mouse.column < row.x_end
            })
            .map(|row| row.target.clone());
        match hit {
            Some(HitTarget::Prompt) => {
                self.selection = None;
                WelcomeAction::Changed
            }
            Some(HitTarget::Action(action)) => {
                self.prompt.clear();
                self.selection = None;
                self.scroll = 0;
                action
            }
            None => WelcomeAction::None,
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        listing: &Listing,
        focused: bool,
    ) -> Option<CursorPlacement> {
        let base_style = Style::new().fg(moonlight::TEXT).bg(moonlight::INK);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.reset();
                    cell.set_style(base_style);
                }
            }
        }
        self.hit_rows.clear();
        if area.width < 6 || area.height < 4 {
            return None;
        }

        let items = self.items(listing);
        if let Some(idx) = self.selection
            && idx >= items.len()
        {
            self.selection = items.len().checked_sub(1);
        }

        let content_width = area.width.saturating_sub(4).min(MAX_CONTENT_WIDTH);
        let left = area.x + area.width.saturating_sub(content_width) / 2;
        let max_y = area.bottom();

        let title_style = base_style.add_modifier(Modifier::BOLD);
        let muted_style = Style::new().fg(moonlight::MUTE).bg(moonlight::INK);
        let prompt_state = selection_state(self.selection.is_none(), focused);
        let prompt_border_style = match prompt_state {
            SelectionState::Focused => Style::new()
                .fg(moonlight::ACCENT)
                .bg(moonlight::INK)
                .add_modifier(Modifier::BOLD),
            SelectionState::Resting => Style::new().fg(moonlight::ACCENT).bg(moonlight::INK),
            SelectionState::None => muted_style,
        };
        let section_style = muted_style.add_modifier(Modifier::BOLD);

        let mut y = area.y + 1;
        if y < max_y {
            buffer.set_stringn(
                left,
                y,
                "Welcome to Lune",
                usize::from(content_width),
                title_style,
            );
            y += 1;
        }
        if y < max_y {
            buffer.set_stringn(
                left,
                y,
                "Type a prompt and press Enter to start a scratch run, or pick below.",
                usize::from(content_width),
                muted_style,
            );
            y += 2;
        }

        let mut cursor = None;
        if y < max_y {
            let prompt_prefix = "> ";
            let placeholder = "Start a scratch run or filter projects…";
            let text_style = if self.prompt.is_empty() {
                muted_style
            } else {
                base_style
            };
            buffer.set_stringn(
                left,
                y,
                prompt_prefix,
                usize::from(content_width),
                prompt_border_style,
            );
            let after_prefix = left.saturating_add(2);
            let rest_width = content_width.saturating_sub(2);
            if rest_width > 0 {
                let shown = if self.prompt.is_empty() {
                    placeholder
                } else {
                    visible_tail(&self.prompt, usize::from(rest_width))
                };
                buffer.set_stringn(after_prefix, y, shown, usize::from(rest_width), text_style);
                if prompt_state == SelectionState::Focused {
                    let typed_width = if self.prompt.is_empty() {
                        0
                    } else {
                        u16::try_from(shown.width()).unwrap_or(rest_width)
                    };
                    let cursor_x = after_prefix.saturating_add(typed_width.min(rest_width));
                    cursor = CursorPlacement::text_input(Position::new(cursor_x, y), area);
                }
            }
            self.hit_rows.push(HitRow {
                y,
                x_start: left,
                x_end: left.saturating_add(content_width),
                target: HitTarget::Prompt,
            });
            y += 2;
        }

        let has_non_scratch = items.iter().any(|item| !item.is_scratch());
        let has_scratch = items.iter().any(ItemKind::is_scratch);
        let header_rows = match (has_non_scratch, has_scratch) {
            (false, true) => 4,
            (true, true) => 3,
            (true | false, false) => 1,
        };
        let remaining_rows = usize::from(max_y.saturating_sub(y));
        let item_budget = remaining_rows
            .saturating_sub(header_rows)
            .clamp(1, MAX_VISIBLE_ITEMS);

        if let Some(sel) = self.selection {
            if sel < self.scroll {
                self.scroll = sel;
            } else if sel >= self.scroll + item_budget {
                self.scroll = sel + 1 - item_budget;
            }
        } else {
            self.scroll = 0;
        }
        let max_scroll = items.len().saturating_sub(item_budget);
        self.scroll = self.scroll.min(max_scroll);

        let window_end = (self.scroll + item_budget).min(items.len());
        let visible_indices: Vec<usize> = (self.scroll..window_end).collect();
        let project_indices: Vec<usize> = visible_indices
            .iter()
            .copied()
            .filter(|&idx| !items[idx].is_scratch())
            .collect();
        let scratch_indices: Vec<usize> = visible_indices
            .iter()
            .copied()
            .filter(|&idx| items[idx].is_scratch())
            .collect();

        if (!project_indices.is_empty() || !has_non_scratch) && y < max_y {
            buffer.set_stringn(
                left,
                y,
                "Projects & repositories",
                usize::from(content_width),
                section_style,
            );
            y += 1;
            if has_non_scratch {
                for &idx in &project_indices {
                    if y >= max_y {
                        break;
                    }
                    let item = &items[idx];
                    let state = selection_state(self.selection == Some(idx), focused);
                    draw_item_row(buffer, left, y, content_width, item, state);
                    if state == SelectionState::Focused {
                        cursor = crate::cursor::navigation_on_row(buffer, area, y);
                    }
                    self.hit_rows.push(HitRow {
                        y,
                        x_start: left,
                        x_end: left.saturating_add(content_width),
                        target: HitTarget::Action(item.to_action()),
                    });
                    y += 1;
                }
            } else if y < max_y {
                let empty_msg = if self.prompt.is_empty() {
                    "  No projects yet — press Enter above to start a scratch run."
                } else {
                    "  No matching projects or repositories."
                };
                buffer.set_stringn(left, y, empty_msg, usize::from(content_width), muted_style);
                y += 1;
            }
        }

        if !scratch_indices.is_empty() && y < max_y {
            if !project_indices.is_empty() || !has_non_scratch {
                if y + 1 >= max_y {
                    return cursor;
                }
                y += 1;
            }
            buffer.set_stringn(
                left,
                y,
                "Recent scratch",
                usize::from(content_width),
                section_style,
            );
            y += 1;
            for idx in scratch_indices {
                if y >= max_y {
                    break;
                }
                let item = &items[idx];
                let state = selection_state(self.selection == Some(idx), focused);
                draw_item_row(buffer, left, y, content_width, item, state);
                if state == SelectionState::Focused {
                    cursor = crate::cursor::navigation_on_row(buffer, area, y);
                }
                self.hit_rows.push(HitRow {
                    y,
                    x_start: left,
                    x_end: left.saturating_add(content_width),
                    target: HitTarget::Action(item.to_action()),
                });
                y += 1;
            }
        }

        cursor
    }
}

fn visible_tail(text: &str, max_width: usize) -> &str {
    if text.width() <= max_width {
        return text;
    }
    let mut used = 0usize;
    let mut start = text.len();
    for (idx, ch) in text.char_indices().rev() {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > max_width {
            break;
        }
        used += ch_width;
        start = idx;
    }
    &text[start..]
}

const fn selection_state(selected: bool, focused: bool) -> SelectionState {
    match (selected, focused) {
        (true, true) => SelectionState::Focused,
        (true, false) => SelectionState::Resting,
        (false, _) => SelectionState::None,
    }
}

fn draw_item_row(
    buffer: &mut Buffer,
    left: u16,
    y: u16,
    width: u16,
    item: &ItemKind,
    state: SelectionState,
) {
    let gutter = u16::try_from(moonlight::SELECTION_GUTTER).expect("selection gutter fits u16");
    let text_x = left.saturating_add(gutter);
    let text_width = width.saturating_sub(gutter);
    if text_width > 0 {
        buffer.set_stringn(
            text_x,
            y,
            item.name(),
            usize::from(text_width),
            Style::new().fg(moonlight::TEXT).bg(moonlight::INK),
        );
        let name_width = u16::try_from(item.name().width()).unwrap_or(text_width);
        let gap = name_width.saturating_add(2);
        let detail_width = text_width.saturating_sub(gap);
        if detail_width > 0 {
            let detail_x = text_x.saturating_add(gap);
            buffer.set_stringn(
                detail_x,
                y,
                item.detail(),
                usize::from(detail_width),
                Style::new().fg(moonlight::MUTE).bg(moonlight::INK),
            );
        }
    }
    moonlight::paint_selection_row(
        buffer,
        Rect::new(left, y, width, 1),
        state,
        state.pane_ground(),
    );
}

fn is_persistent_housed(housed: &Housed) -> bool {
    matches!(
        housed.holds,
        crate::picker::Holds::Folder(_) | crate::picker::Holds::Clone { .. }
    )
}

fn place_of_housed(housed: &Housed) -> Place {
    let worktrees = match &housed.holds {
        crate::picker::Holds::Folder(own)
        | crate::picker::Holds::Scratch(own)
        | crate::picker::Holds::Visit(own) => std::slice::from_ref(own),
        crate::picker::Holds::Clone { worktrees, .. } => worktrees,
    };
    if let Some(worktree) = worktrees.first() {
        Place::Worktree(crate::sidebar::WorktreePlace {
            project: housed.project.clone(),
            worktree: worktree.id,
        })
    } else {
        Place::Session(housed.project.listed().clone())
    }
}

fn machine_detail(on: &Machine, path: &str) -> String {
    match on {
        Machine::Local => path.to_owned(),
        Machine::Remote(destination) => format!("{destination}:{path}"),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use crate::cursor::CursorRole;
    use crate::moonlight::Look;

    use super::*;

    fn empty_listing() -> Listing {
        Listing::default()
    }

    fn key_char(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
    }

    fn key_code(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if let Some(cell) = buffer.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn enter_on_prompt_starts_scratch_run_with_typed_prompt() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        for ch in "fix auth".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        assert_eq!(launcher.prompt(), "fix auth");
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::StartScratch {
                on: Machine::Local,
                prompt: "fix auth".to_owned(),
            }
        );
        assert_eq!(launcher.prompt(), "");
    }

    #[test]
    fn down_navigation_selects_recent_scratch_and_clears_prompt_on_open() {
        let mut launcher = Launcher::new();
        let dir = Dir::parse("/tmp/lune/.scratch/2026-12-26-notes").unwrap();
        launcher.set_scratch(
            &Machine::Local,
            vec![ScratchFolder {
                path: dir.clone(),
                name: "notes".to_owned(),
                modified_at: None,
            }],
        );
        let listing = empty_listing();
        for ch in "not".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenScratch {
                on: Machine::Local,
                dir,
            }
        );
        assert_eq!(launcher.prompt(), "");
    }

    #[test]
    fn draw_scrolls_to_keep_selected_item_visible_and_places_prompt_cursor() {
        let mut launcher = Launcher::new();
        let folders: Vec<ScratchFolder> = (0..25)
            .map(|i| ScratchFolder {
                path: Dir::parse(&format!("/tmp/lune/.scratch/2026-12-26-item-{i:02}")).unwrap(),
                name: format!("item-{i:02}"),
                modified_at: None,
            })
            .collect();
        launcher.set_scratch(&Machine::Local, folders);
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);

        let cursor = launcher.draw(&mut buffer, area, &listing, true);
        assert_eq!(
            cursor.map(|placed| placed.role),
            Some(CursorRole::TextInput)
        );

        for _ in 0..22 {
            assert_eq!(
                launcher.key(&key_code(KeyCode::Down), &listing),
                WelcomeAction::Changed
            );
        }
        let cursor_selected = launcher.draw(&mut buffer, area, &listing, true);
        let placed = cursor_selected.expect("selected list row places navigation cursor");
        assert_eq!(placed.role, CursorRole::NavigationRow);
        let text = buffer_text(&buffer);
        let selected_row_text = text
            .lines()
            .nth(usize::from(placed.position.y))
            .expect("selected row exists");
        assert!(selected_row_text.contains("▸ item-21"), "{text}");
    }

    #[test]
    fn draw_shows_prompt_projects_and_recent_scratch_and_handles_narrow_area() {
        let mut launcher = Launcher::new();
        let dir = Dir::parse("/tmp/lune/.scratch/2026-12-26-demo").unwrap();
        launcher.set_scratch(
            &Machine::Local,
            vec![ScratchFolder {
                path: dir,
                name: "2026-12-26-demo".to_owned(),
                modified_at: None,
            }],
        );
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 20);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, false);
        let text = buffer_text(&buffer);
        assert!(text.contains("Welcome to Lune"));
        assert!(text.contains("Projects & repositories"));
        assert!(text.contains("Recent scratch"));
        assert!(text.contains("2026-12-26-demo"));

        let narrow = Rect::new(0, 0, 12, 6);
        let mut narrow_buf = Buffer::empty(narrow);
        let _ = launcher.draw(&mut narrow_buf, narrow, &listing, true);
    }

    #[test]
    fn apply_loaded_preserves_existing_items_when_rpc_fails() {
        let mut launcher = Launcher::new();
        let dir = Dir::parse("/tmp/lune/.scratch/2026-12-26-kept").unwrap();
        launcher.apply_loaded(
            &Machine::Local,
            None,
            Some(vec![ScratchFolder {
                path: dir.clone(),
                name: "kept".to_owned(),
                modified_at: None,
            }]),
        );
        launcher.apply_loaded(&Machine::Local, None, None);
        let listing = empty_listing();
        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenScratch {
                on: Machine::Local,
                dir,
            }
        );
    }

    #[test]
    fn draw_meets_moonlight_contrast_across_states_and_themes() {
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 20);

        let mut empty_launcher = Launcher::new();
        for (focused, label) in [
            (true, "welcome empty focused"),
            (false, "welcome empty unfocused"),
        ] {
            let mut buffer = Buffer::empty(area);
            let cursor = empty_launcher.draw(&mut buffer, area, &listing, focused);
            if focused {
                assert_eq!(
                    cursor.map(|placed| placed.role),
                    Some(CursorRole::TextInput)
                );
            } else {
                assert!(cursor.is_none());
            }
            moonlight::assert_buffer_contrast(&buffer, label);
        }

        let mut launcher = Launcher::new();
        launcher.set_repositories(
            &Machine::Local,
            vec![
                Repository::at(
                    Dir::parse("/tmp/projects/alpha-very-long-repository-name").unwrap(),
                )
                .unwrap(),
            ],
        );
        launcher.set_scratch(
            &Machine::Local,
            vec![ScratchFolder {
                path: Dir::parse("/tmp/lune/.scratch/2026-12-26-notes").unwrap(),
                name: "notes".to_owned(),
                modified_at: None,
            }],
        );

        for (focused, label) in [
            (true, "welcome sections focused"),
            (false, "welcome sections unfocused"),
        ] {
            let mut buffer = Buffer::empty(area);
            let _ = launcher.draw(&mut buffer, area, &listing, focused);
            moonlight::assert_buffer_contrast(&buffer, label);
        }

        for ch in "al".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        for (focused, label) in [
            (true, "welcome prompt focused"),
            (false, "welcome prompt unfocused"),
        ] {
            let mut buffer = Buffer::empty(area);
            let _ = launcher.draw(&mut buffer, area, &listing, focused);
            moonlight::assert_buffer_contrast(&buffer, label);
        }

        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );
        for (focused, label) in [
            (true, "welcome selected focused"),
            (false, "welcome selected unfocused"),
        ] {
            let mut buffer = Buffer::empty(area);
            let cursor = launcher.draw(&mut buffer, area, &listing, focused);
            if focused {
                assert_eq!(
                    cursor.map(|placed| placed.role),
                    Some(CursorRole::NavigationRow)
                );
            } else {
                assert!(cursor.is_none());
            }
            moonlight::assert_buffer_contrast(&buffer, label);
        }

        let tiny = Rect::new(0, 0, 5, 3);
        let mut tiny_buf = Buffer::empty(tiny);
        assert!(launcher.draw(&mut tiny_buf, tiny, &listing, true).is_none());
        for pos in tiny.positions() {
            assert_eq!(tiny_buf[pos].bg, moonlight::INK);
            assert_eq!(tiny_buf[pos].fg, moonlight::TEXT);
        }
    }

    #[test]
    fn draw_colourless_resets_every_cell_and_distinguishes_focused_from_resting_selection() {
        let mut launcher = Launcher::new();
        launcher.set_scratch(
            &Machine::Local,
            vec![ScratchFolder {
                path: Dir::parse("/tmp/lune/.scratch/2026-12-26-notes").unwrap(),
                name: "notes".to_owned(),
                modified_at: None,
            }],
        );
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 20);
        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );

        let mut focused_buf = Buffer::empty(area);
        let focused_cursor = launcher
            .draw(&mut focused_buf, area, &listing, true)
            .expect("focused selection places navigation cursor");
        assert_eq!(focused_cursor.role, CursorRole::NavigationRow);
        Look::Colourless.recolour(&mut focused_buf);
        for pos in area.positions() {
            assert_eq!(focused_buf[pos].fg, Color::Reset, "pos={pos:?}");
            assert_eq!(focused_buf[pos].bg, Color::Reset, "pos={pos:?}");
            assert_eq!(
                focused_buf[pos].underline_color,
                Color::Reset,
                "pos={pos:?}"
            );
        }
        let focused_text = buffer_text(&focused_buf);
        let focused_row = focused_text
            .lines()
            .nth(usize::from(focused_cursor.position.y))
            .expect("focused row exists");
        assert!(focused_row.contains("▸ notes"), "{focused_text}");
        assert!(
            focused_buf[focused_cursor.position]
                .modifier
                .contains(Modifier::REVERSED)
        );

        let mut resting_buf = Buffer::empty(area);
        assert!(
            launcher
                .draw(&mut resting_buf, area, &listing, false)
                .is_none()
        );
        Look::Colourless.recolour(&mut resting_buf);
        for pos in area.positions() {
            assert_eq!(resting_buf[pos].fg, Color::Reset, "pos={pos:?}");
            assert_eq!(resting_buf[pos].bg, Color::Reset, "pos={pos:?}");
            assert_eq!(
                resting_buf[pos].underline_color,
                Color::Reset,
                "pos={pos:?}"
            );
        }
        let resting_text = buffer_text(&resting_buf);
        let resting_row = resting_text
            .lines()
            .nth(usize::from(focused_cursor.position.y))
            .expect("resting row exists");
        assert!(resting_row.contains("▹ notes"), "{resting_text}");
        assert!(
            !resting_buf[focused_cursor.position]
                .modifier
                .contains(Modifier::REVERSED)
        );
    }
}

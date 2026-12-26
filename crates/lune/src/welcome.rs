use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use lune_domain::projects::{Dir, ProjectId};
use luned::repositories::Repository;
use luned::repositories::scratch::ScratchFolder;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::machines::Machine;
use crate::picker::{Housed, Listing};
use crate::sidebar::Place;
use crate::worktrees::Folder;

const MAX_CONTENT_WIDTH: u16 = 78;
const MAX_VISIBLE_ITEMS: usize = 16;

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

    fn into_action(self) -> WelcomeAction {
        match self {
            ItemKind::Project { on, place, .. } => WelcomeAction::OpenProject { on, place },
            ItemKind::Repository { on, folder, .. } => WelcomeAction::OpenRepository { on, folder },
            ItemKind::Scratch { on, dir, .. } => WelcomeAction::OpenScratch { on, dir },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    Prompt,
    Item(usize),
}

#[derive(Clone, Debug)]
struct HitRow {
    y: u16,
    x_start: u16,
    x_end: u16,
    target: Selection,
}

#[derive(Clone, Debug, Default)]
pub struct Launcher {
    prompt: String,
    selection: Option<usize>,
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
                if items.is_empty() {
                    self.selection = None;
                } else {
                    self.selection = Some(match self.selection {
                        Some(idx) if idx + 1 < items.len() => idx + 1,
                        None | Some(_) => 0,
                    });
                }
                WelcomeAction::Changed
            }
            KeyCode::Char('n') if ctrl_only => {
                if items.is_empty() {
                    self.selection = None;
                } else {
                    self.selection = Some(match self.selection {
                        Some(idx) if idx + 1 < items.len() => idx + 1,
                        None | Some(_) => 0,
                    });
                }
                WelcomeAction::Changed
            }
            KeyCode::Up | KeyCode::BackTab if bare || shift_only => {
                self.selection = match self.selection {
                    None | Some(0) => None,
                    Some(idx) => Some(idx.saturating_sub(1).min(items.len().saturating_sub(1))),
                };
                WelcomeAction::Changed
            }
            KeyCode::Char('p') if ctrl_only => {
                self.selection = match self.selection {
                    None | Some(0) => None,
                    Some(idx) => Some(idx.saturating_sub(1).min(items.len().saturating_sub(1))),
                };
                WelcomeAction::Changed
            }
            KeyCode::Enter if bare => {
                if let Some(idx) = self.selection
                    && let Some(item) = items.into_iter().nth(idx)
                {
                    self.selection = None;
                    return item.into_action();
                }
                let prompt = std::mem::take(&mut self.prompt);
                self.selection = None;
                WelcomeAction::StartScratch {
                    on: Machine::Local,
                    prompt: prompt.trim().to_owned(),
                }
            }
            KeyCode::Esc if bare => {
                if self.prompt.is_empty() && self.selection.is_none() {
                    return WelcomeAction::None;
                }
                self.prompt.clear();
                self.selection = None;
                WelcomeAction::Changed
            }
            KeyCode::Backspace if bare => {
                if self.prompt.pop().is_some() {
                    self.selection = None;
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
                    WelcomeAction::Changed
                }
            }
            KeyCode::Char(ch) if bare || shift_only => {
                self.prompt.push(ch);
                self.selection = None;
                WelcomeAction::Changed
            }
            _ => WelcomeAction::None,
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent, listing: &Listing) -> WelcomeAction {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return WelcomeAction::None;
        }
        let hit = self
            .hit_rows
            .iter()
            .find(|row| {
                row.y == mouse.row && mouse.column >= row.x_start && mouse.column < row.x_end
            })
            .map(|row| row.target);
        match hit {
            Some(Selection::Prompt) => {
                self.selection = None;
                WelcomeAction::Changed
            }
            Some(Selection::Item(idx)) => {
                let items = self.items(listing);
                if let Some(item) = items.into_iter().nth(idx) {
                    self.selection = None;
                    return item.into_action();
                }
                WelcomeAction::None
            }
            None => WelcomeAction::None,
        }
    }

    pub fn draw(&mut self, buffer: &mut Buffer, area: Rect, listing: &Listing) {
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.reset();
                }
            }
        }
        self.hit_rows.clear();
        if area.width < 6 || area.height < 4 {
            return;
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

        let title_style = Style::new().add_modifier(Modifier::BOLD);
        let dim = Style::new().add_modifier(Modifier::DIM);
        let prompt_border_style = if self.selection.is_none() {
            Style::new().fg(Color::Cyan)
        } else {
            dim
        };
        let selected_style = Style::new().add_modifier(Modifier::REVERSED);
        let section_style = Style::new().add_modifier(Modifier::BOLD | Modifier::DIM);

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
                dim,
            );
            y += 2;
        }

        if y < max_y {
            let prompt_prefix = "> ";
            let placeholder = "Start a scratch run or filter projects…";
            let prompt_line = if self.prompt.is_empty() {
                format!("{prompt_prefix}{placeholder}")
            } else {
                format!("{prompt_prefix}{}", self.prompt)
            };
            let text_style = if self.prompt.is_empty() {
                dim
            } else {
                Style::new()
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
                let text = prompt_line.strip_prefix(prompt_prefix).unwrap_or("");
                buffer.set_stringn(after_prefix, y, text, usize::from(rest_width), text_style);
            }
            self.hit_rows.push(HitRow {
                y,
                x_start: left,
                x_end: left.saturating_add(content_width),
                target: Selection::Prompt,
            });
            y += 2;
        }

        let project_indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.is_scratch())
            .map(|(idx, _)| idx)
            .collect();
        let scratch_indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.is_scratch())
            .map(|(idx, _)| idx)
            .collect();

        let mut drawn_items = 0usize;

        if y < max_y {
            buffer.set_stringn(
                left,
                y,
                "Projects & repositories",
                usize::from(content_width),
                section_style,
            );
            y += 1;
        }

        if project_indices.is_empty() {
            if y < max_y {
                let empty_msg = if self.prompt.is_empty() {
                    "  No projects yet — press Enter above to start a scratch run."
                } else {
                    "  No matching projects or repositories."
                };
                buffer.set_stringn(left, y, empty_msg, usize::from(content_width), dim);
                y += 1;
            }
        } else {
            for idx in project_indices {
                if y >= max_y || drawn_items >= MAX_VISIBLE_ITEMS {
                    break;
                }
                let item = &items[idx];
                let is_selected = self.selection == Some(idx);
                draw_item_row(
                    buffer,
                    left,
                    y,
                    content_width,
                    item,
                    is_selected,
                    selected_style,
                    dim,
                );
                self.hit_rows.push(HitRow {
                    y,
                    x_start: left,
                    x_end: left.saturating_add(content_width),
                    target: Selection::Item(idx),
                });
                y += 1;
                drawn_items += 1;
            }
        }

        if !scratch_indices.is_empty() && y + 1 < max_y {
            y += 1;
            buffer.set_stringn(
                left,
                y,
                "Recent scratch",
                usize::from(content_width),
                section_style,
            );
            y += 1;
            for idx in scratch_indices {
                if y >= max_y || drawn_items >= MAX_VISIBLE_ITEMS {
                    break;
                }
                let item = &items[idx];
                let is_selected = self.selection == Some(idx);
                draw_item_row(
                    buffer,
                    left,
                    y,
                    content_width,
                    item,
                    is_selected,
                    selected_style,
                    dim,
                );
                self.hit_rows.push(HitRow {
                    y,
                    x_start: left,
                    x_end: left.saturating_add(content_width),
                    target: Selection::Item(idx),
                });
                y += 1;
                drawn_items += 1;
            }
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "flat row drawing helper")]
fn draw_item_row(
    buffer: &mut Buffer,
    left: u16,
    y: u16,
    width: u16,
    item: &ItemKind,
    selected: bool,
    selected_style: Style,
    dim: Style,
) {
    let prefix = if selected { "▸ " } else { "  " };
    let line = format!("{prefix}{}  {}", item.name(), item.detail());
    let width_usize = usize::from(width);
    if selected {
        let padded = format!("{line:<width_usize$}");
        buffer.set_stringn(left, y, &padded, width_usize, selected_style);
    } else {
        let head = format!("{prefix}{}", item.name());
        buffer.set_stringn(left, y, &head, width_usize, Style::new());
        let head_len = u16::try_from(head.chars().count()).unwrap_or(width);
        let detail_x = left.saturating_add(head_len).saturating_add(2);
        let detail_width = width.saturating_sub(head_len.saturating_add(2));
        if detail_width > 0 {
            buffer.set_stringn(detail_x, y, item.detail(), usize::from(detail_width), dim);
        }
    }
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
    fn down_navigation_selects_recent_scratch_and_opens_it() {
        let mut launcher = Launcher::new();
        let dir = Dir::parse("/tmp/lune/.scratch/2026-12-26-notes").unwrap();
        launcher.set_scratch(
            &Machine::Local,
            vec![ScratchFolder {
                path: dir.clone(),
                name: "2026-12-26-notes".to_owned(),
                modified_at: None,
            }],
        );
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
        launcher.draw(&mut buffer, area, &listing);
        let text = buffer_text(&buffer);
        assert!(text.contains("Welcome to Lune"));
        assert!(text.contains("Projects & repositories"));
        assert!(text.contains("Recent scratch"));
        assert!(text.contains("2026-12-26-demo"));

        let narrow = Rect::new(0, 0, 12, 6);
        let mut narrow_buf = Buffer::empty(narrow);
        launcher.draw(&mut narrow_buf, narrow, &listing);
    }
}

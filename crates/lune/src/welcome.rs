use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::num::{NonZeroU64, NonZeroUsize};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use lune_domain::projects::{Dir, ProjectId};
use luned::repositories::Repository;
use luned::repositories::scratch::ScratchFolder;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr as _;

use crate::cursor::{CursorPlacement, Field};
use crate::machines::Machine;
use crate::moonlight::{self, SelectionState};
use crate::picker::{Housed, Listing};
use crate::sidebar::Place;
use crate::worktrees::Folder;

const MAX_CONTENT_WIDTH: u16 = 78;
const MAX_VISIBLE_ITEMS: usize = 16;
const PROMPT_CHARS_MAX: usize = 4096;
const PASTE_SCAN_CHARS_MAX: usize = PROMPT_CHARS_MAX * 4;
const LOAD_ERROR_CHARS_MAX: usize = 256;
const LOAD_ERROR_SCAN_CHARS_MAX: usize = LOAD_ERROR_CHARS_MAX * 4;
const UNKNOWN_LOAD_ERROR: &str = "unknown error";
const WHEEL_ROWS: usize = 3;

const _: () = assert!(MAX_VISIBLE_ITEMS > 0);
const _: () = assert!(PROMPT_CHARS_MAX > 0);
const _: () = assert!(PASTE_SCAN_CHARS_MAX >= PROMPT_CHARS_MAX);
const _: () = assert!(LOAD_ERROR_CHARS_MAX > 0);
const _: () = assert!(LOAD_ERROR_SCAN_CHARS_MAX >= LOAD_ERROR_CHARS_MAX);
const _: () = assert!(UNKNOWN_LOAD_ERROR.as_bytes()[0] != 0);
const _: () = assert!(UNKNOWN_LOAD_ERROR.len() <= LOAD_ERROR_CHARS_MAX);
const _: () = assert!(WHEEL_ROWS > 0);
const _: () = assert!(moonlight::SELECTION_GUTTER <= u16::MAX as usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadToken(NonZeroU64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError(String);

impl LoadError {
    #[must_use]
    pub fn new(raw: &str) -> Self {
        let mut out = String::new();
        let mut chars = 0usize;
        let mut pending_space = false;
        for ch in raw.chars().take(LOAD_ERROR_SCAN_CHARS_MAX) {
            if ch.is_control() || ch.is_whitespace() {
                if !out.is_empty() {
                    pending_space = true;
                }
                continue;
            }
            if pending_space {
                if chars + 1 >= LOAD_ERROR_CHARS_MAX {
                    break;
                }
                out.push(' ');
                chars += 1;
                pending_space = false;
            }
            if chars >= LOAD_ERROR_CHARS_MAX {
                break;
            }
            out.push(ch);
            chars += 1;
        }
        let clean = if out.is_empty() {
            UNKNOWN_LOAD_ERROR.to_owned()
        } else {
            out
        };
        assert_ne!(clean, "");
        assert!(!clean.chars().any(char::is_control));
        assert!(clean.chars().count() <= LOAD_ERROR_CHARS_MAX);
        Self(clean)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineLoad {
    Pending(LoadToken),
    Loaded,
    Failed(LoadError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WelcomeAction {
    None,
    Changed,
    RetryLoad,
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
    StartScratch {
        prompt: String,
    },
    RetryLoad,
}

impl ItemKind {
    fn is_project_or_repo(&self) -> bool {
        matches!(self, ItemKind::Project { .. } | ItemKind::Repository { .. })
    }

    fn is_scratch(&self) -> bool {
        matches!(self, ItemKind::Scratch { .. })
    }

    fn is_action(&self) -> bool {
        matches!(self, ItemKind::StartScratch { .. } | ItemKind::RetryLoad)
    }

    fn name(&self) -> &str {
        match self {
            ItemKind::Project { name, .. }
            | ItemKind::Repository { name, .. }
            | ItemKind::Scratch { name, .. } => name,
            ItemKind::StartScratch { .. } => "Start scratch run",
            ItemKind::RetryLoad => "Retry loading",
        }
    }

    fn detail(&self) -> &str {
        match self {
            ItemKind::Project { detail, .. }
            | ItemKind::Repository { detail, .. }
            | ItemKind::Scratch { detail, .. } => detail,
            ItemKind::StartScratch { prompt } => prompt,
            ItemKind::RetryLoad => "Ctrl+R",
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
            ItemKind::StartScratch { prompt } => WelcomeAction::StartScratch {
                on: Machine::Local,
                prompt: prompt.clone(),
            },
            ItemKind::RetryLoad => WelcomeAction::RetryLoad,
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

#[derive(Clone, Copy, Debug)]
struct RenderedList {
    item_count: NonZeroUsize,
    item_budget: NonZeroUsize,
}

#[derive(Clone, Debug)]
struct RenderedLayout {
    hit_rows: Vec<HitRow>,
    list: Option<RenderedList>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Prompt { selected: Option<usize> },
    List { selected: usize },
}

impl Focus {
    const fn is_prompt(self) -> bool {
        matches!(self, Self::Prompt { .. })
    }

    const fn selected(self) -> Option<usize> {
        match self {
            Self::Prompt { selected } => selected,
            Self::List { selected } => Some(selected),
        }
    }

    const fn with_selected(self, index: usize) -> Self {
        match self {
            Self::Prompt { .. } => Self::Prompt {
                selected: Some(index),
            },
            Self::List { .. } => Self::List { selected: index },
        }
    }
}

#[derive(Clone, Debug)]
pub struct Launcher {
    prompt: Field<String>,
    focus: Focus,
    scroll: usize,
    repositories: Vec<(Machine, Repository)>,
    scratch: Vec<(Machine, ScratchFolder)>,
    loads: BTreeMap<Machine, MachineLoad>,
    next_load_token: NonZeroU64,
    rendered: Option<RenderedLayout>,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            prompt: Field::default(),
            focus: Focus::Prompt { selected: None },
            scroll: 0,
            repositories: Vec::new(),
            scratch: Vec::new(),
            loads: BTreeMap::new(),
            next_load_token: NonZeroU64::MIN,
            rendered: None,
        }
    }
}

impl Launcher {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn machines_needing_load(
        &self,
        configured_remotes: &HashSet<luned::Destination>,
    ) -> Vec<Machine> {
        let mut machines = Vec::new();
        if !self.loads.contains_key(&Machine::Local) {
            machines.push(Machine::Local);
        }
        let mut remotes: Vec<&luned::Destination> = configured_remotes.iter().collect();
        remotes.sort();
        let remote_limit = crate::hardware::MACHINES_MAX.saturating_sub(1);
        for remote in remotes.into_iter().take(remote_limit) {
            let machine = Machine::Remote(remote.clone());
            if !self.loads.contains_key(&machine) {
                machines.push(machine);
            }
        }
        assert!(machines.len() <= crate::hardware::MACHINES_MAX);
        assert!(
            machines
                .iter()
                .all(|machine| !self.loads.contains_key(machine))
        );
        machines
    }

    pub fn mark_loading(&mut self, on: &Machine) -> LoadToken {
        let token = LoadToken(self.next_load_token);
        self.next_load_token = self
            .next_load_token
            .checked_add(1)
            .expect("welcome load token does not overflow u64");
        self.loads.insert(on.clone(), MachineLoad::Pending(token));
        assert_eq!(self.loads.get(on), Some(&MachineLoad::Pending(token)));
        token
    }

    pub fn mark_failed(&mut self, on: &Machine, token: LoadToken, reason: &str) -> bool {
        if self.loads.get(on) != Some(&MachineLoad::Pending(token)) {
            return false;
        }
        let error = LoadError::new(reason);
        self.loads.insert(on.clone(), MachineLoad::Failed(error));
        assert!(matches!(self.loads.get(on), Some(MachineLoad::Failed(_))));
        true
    }

    pub fn invalidate(&mut self) {
        self.loads.clear();
        assert!(self.loads.is_empty());
    }

    pub fn invalidate_machine(&mut self, on: &Machine) {
        self.loads.remove(on);
        assert!(!self.loads.contains_key(on));
    }

    pub fn retry_load(&mut self) {
        if self.has_failed() {
            self.loads
                .retain(|_, state| !matches!(state, MachineLoad::Failed(_)));
        } else {
            self.loads
                .retain(|_, state| matches!(state, MachineLoad::Pending(_)));
        }
        assert!(!self.has_failed());
    }

    #[cfg(test)]
    #[must_use]
    pub fn load_state(&self, on: &Machine) -> Option<&MachineLoad> {
        self.loads.get(on)
    }

    fn has_failed(&self) -> bool {
        self.loads
            .values()
            .any(|state| matches!(state, MachineLoad::Failed(_)))
    }

    fn has_query(&self) -> bool {
        !self.prompt.as_str().trim().is_empty()
    }

    fn failed_summary(&self) -> Option<String> {
        let failed: Vec<String> = self
            .loads
            .iter()
            .filter_map(|(machine, state)| match state {
                MachineLoad::Failed(reason) => {
                    Some(format!("{}: {}", machine_label(machine), reason.as_str()))
                }
                MachineLoad::Pending(_) | MachineLoad::Loaded => None,
            })
            .collect();
        if failed.is_empty() {
            None
        } else {
            let summary = format!("Load failed ({})", failed.join("; "));
            assert!(!summary.chars().any(char::is_control));
            Some(summary)
        }
    }

    fn pending_summary(&self, has_non_scratch: bool) -> Option<String> {
        let pending: Vec<String> = self
            .loads
            .iter()
            .filter_map(|(machine, state)| match state {
                MachineLoad::Pending(_) => Some(machine_label(machine)),
                MachineLoad::Loaded | MachineLoad::Failed(_) => None,
            })
            .collect();
        if pending.is_empty() {
            None
        } else if !has_non_scratch
            && matches!(
                self.loads.get(&Machine::Local),
                Some(MachineLoad::Pending(_))
            )
        {
            Some("Loading projects and repositories…".to_owned())
        } else {
            Some(format!("Loading {}…", pending.join(", ")))
        }
    }

    pub fn retain_remotes(&mut self, configured: &HashSet<luned::Destination>) {
        let keep = |machine: &Machine| match machine {
            Machine::Local => true,
            Machine::Remote(dest) => configured.contains(dest),
        };
        self.repositories.retain(|(machine, _)| keep(machine));
        self.scratch.retain(|(machine, _)| keep(machine));
        self.loads.retain(|machine, _| keep(machine));
        assert!(self.loads.keys().all(keep));
    }

    pub fn apply_loaded(
        &mut self,
        on: &Machine,
        token: LoadToken,
        repositories: Result<Vec<Repository>, String>,
        scratch: Result<Vec<ScratchFolder>, String>,
    ) -> bool {
        if self.loads.get(on) != Some(&MachineLoad::Pending(token)) {
            return false;
        }
        let mut errors: Vec<String> = Vec::new();
        match repositories {
            Ok(repositories) => self.set_repositories(on, repositories),
            Err(why) => errors.push(LoadError::new(&why).into_inner()),
        }
        match scratch {
            Ok(scratch) => self.set_scratch(on, scratch),
            Err(why) => {
                let sanitized = LoadError::new(&why).into_inner();
                if !errors.contains(&sanitized) {
                    errors.push(sanitized);
                }
            }
        }
        if errors.is_empty() {
            self.loads.insert(on.clone(), MachineLoad::Loaded);
            assert_eq!(self.loads.get(on), Some(&MachineLoad::Loaded));
        } else {
            let combined = LoadError::new(&errors.join("; "));
            self.loads.insert(on.clone(), MachineLoad::Failed(combined));
            assert!(matches!(self.loads.get(on), Some(MachineLoad::Failed(_))));
        }
        true
    }

    pub(crate) fn repositories_on<'a>(
        &'a self,
        on: &'a Machine,
    ) -> impl Iterator<Item = &'a Repository> {
        self.repositories
            .iter()
            .filter_map(move |(machine, repo)| (machine == on).then_some(repo))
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
        if self.prompt.is_empty()
            && matches!(self.focus, Focus::Prompt { selected: None })
            && self.scroll == 0
        {
            return false;
        }
        self.prompt = Field::default();
        self.focus = Focus::Prompt { selected: None };
        self.scroll = 0;
        true
    }

    fn sync_selection_after_prompt_edit(&mut self) {
        self.focus = Focus::Prompt {
            selected: self.has_query().then_some(0),
        };
        self.scroll = 0;
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let mut count = self.prompt.as_str().chars().count();
        let mut normalized = String::new();
        for ch in text.chars().take(PASTE_SCAN_CHARS_MAX) {
            if count >= PROMPT_CHARS_MAX {
                break;
            }
            let ch = if matches!(ch, '\n' | '\r' | '\t') {
                ' '
            } else if ch.is_control() {
                continue;
            } else {
                ch
            };
            normalized.push(ch);
            count += 1;
        }
        if self.prompt.insert_str(&normalized) {
            self.sync_selection_after_prompt_edit();
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn prompt(&self) -> &str {
        self.prompt.as_str()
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

        let query = self.prompt.as_str().trim();
        let mut filtered: Vec<ItemKind> = items
            .into_iter()
            .filter(|item| item.matches_query(query))
            .collect();
        if !query.is_empty() {
            filtered.push(ItemKind::StartScratch {
                prompt: query.to_owned(),
            });
        }
        if self.has_failed() {
            filtered.push(ItemKind::RetryLoad);
        }
        filtered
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
            KeyCode::Char('r') if ctrl_only => WelcomeAction::RetryLoad,
            KeyCode::PageDown if bare => self.page_down(items.len()),
            KeyCode::PageUp if bare => self.page_up(items.len()),
            KeyCode::Left if bare => self.move_prompt_cursor(Field::move_left),
            KeyCode::Right if bare => self.move_prompt_cursor(Field::move_right),
            KeyCode::Home if bare => self.move_prompt_cursor(Field::move_home),
            KeyCode::End if bare => self.move_prompt_cursor(Field::move_end),
            KeyCode::Char('a') if ctrl_only => self.move_prompt_cursor(Field::move_home),
            KeyCode::Char('e') if ctrl_only => self.move_prompt_cursor(Field::move_end),
            KeyCode::Enter if bare => {
                if let Some(idx) = self.focus.selected()
                    && let Some(item) = items.get(idx)
                {
                    let action = item.to_action();
                    if action == WelcomeAction::RetryLoad {
                        self.focus = Focus::Prompt {
                            selected: self.has_query().then_some(0),
                        };
                    } else {
                        self.prompt = Field::default();
                        self.focus = Focus::Prompt { selected: None };
                        self.scroll = 0;
                    }
                    return action;
                }
                let prompt = std::mem::take(&mut self.prompt).into_buffer();
                self.focus = Focus::Prompt { selected: None };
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
            KeyCode::Backspace if bare => self.edit_prompt(Field::backspace),
            KeyCode::Delete if bare => self.edit_prompt(Field::delete),
            KeyCode::Char('u') if ctrl_only => self.edit_prompt(Field::delete_to_line_start),
            KeyCode::Char('k') if ctrl_only => self.edit_prompt(Field::delete_to_line_end),
            KeyCode::Char('w') if ctrl_only => self.edit_prompt(Field::delete_prev_word),
            KeyCode::Char(ch) if (bare || shift_only) && !ch.is_control() => {
                if self.prompt.as_str().chars().count() < PROMPT_CHARS_MAX {
                    self.prompt.insert_char(ch);
                    self.sync_selection_after_prompt_edit();
                    WelcomeAction::Changed
                } else {
                    WelcomeAction::None
                }
            }
            _ => WelcomeAction::None,
        }
    }

    fn move_prompt_cursor(&mut self, move_fn: impl FnOnce(&mut Field<String>)) -> WelcomeAction {
        let before = self.prompt.cursor();
        let focus_before = self.focus;
        let selected = if self.has_query() {
            self.focus.selected()
        } else {
            None
        };
        self.focus = Focus::Prompt { selected };
        move_fn(&mut self.prompt);
        if self.prompt.cursor() != before || self.focus != focus_before {
            WelcomeAction::Changed
        } else {
            WelcomeAction::None
        }
    }

    fn edit_prompt(&mut self, edit: impl FnOnce(&mut Field<String>) -> bool) -> WelcomeAction {
        if edit(&mut self.prompt) {
            self.sync_selection_after_prompt_edit();
            WelcomeAction::Changed
        } else {
            WelcomeAction::None
        }
    }

    fn page_step(&self) -> usize {
        self.rendered
            .as_ref()
            .and_then(|rendered| rendered.list)
            .map_or(MAX_VISIBLE_ITEMS, |list| list.item_budget.get())
    }

    fn page_down(&mut self, len: usize) -> WelcomeAction {
        if len == 0 {
            return WelcomeAction::None;
        }
        let step = self.page_step();
        if let Some(idx) = self.focus.selected() {
            let current = idx.min(len - 1);
            let next = current.saturating_add(step).min(len - 1);
            if next == current {
                self.focus = self.focus.with_selected(next);
                WelcomeAction::None
            } else {
                self.focus = Focus::List { selected: next };
                WelcomeAction::Changed
            }
        } else {
            let max_scroll = len.saturating_sub(step);
            let current = self.scroll.min(max_scroll);
            let next = current.saturating_add(step).min(max_scroll);
            self.scroll = next;
            if next == current {
                WelcomeAction::None
            } else {
                WelcomeAction::Changed
            }
        }
    }

    fn page_up(&mut self, len: usize) -> WelcomeAction {
        if len == 0 {
            return WelcomeAction::None;
        }
        let step = self.page_step();
        if let Some(idx) = self.focus.selected() {
            let current = idx.min(len - 1);
            let next = current.saturating_sub(step);
            if next == current {
                self.focus = self.focus.with_selected(next);
                WelcomeAction::None
            } else {
                self.focus = Focus::List { selected: next };
                WelcomeAction::Changed
            }
        } else {
            let max_scroll = len.saturating_sub(step);
            let current = self.scroll.min(max_scroll);
            let next = current.saturating_sub(step);
            self.scroll = next;
            if next == current {
                WelcomeAction::None
            } else {
                WelcomeAction::Changed
            }
        }
    }

    fn select_next(&mut self, len: usize) {
        if len == 0 {
            self.focus = Focus::Prompt { selected: None };
            self.scroll = 0;
        } else {
            let next = match self.focus.selected() {
                Some(idx) if idx + 1 < len => idx + 1,
                None | Some(_) => 0,
            };
            self.focus = Focus::List { selected: next };
            assert!(next < len);
        }
    }

    fn select_prev(&mut self, len: usize) {
        if len == 0 {
            self.focus = Focus::Prompt { selected: None };
            self.scroll = 0;
            return;
        }
        match self.focus.selected() {
            None | Some(0) => {
                self.focus = Focus::Prompt {
                    selected: self.has_query().then_some(0),
                };
            }
            Some(idx) => {
                let prev = idx.saturating_sub(1).min(len - 1);
                self.focus = Focus::List { selected: prev };
                assert!(prev < len);
            }
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> WelcomeAction {
        match mouse.kind {
            MouseEventKind::ScrollUp => return self.scroll_wheel_up(),
            MouseEventKind::ScrollDown => return self.scroll_wheel_down(),
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return WelcomeAction::None,
        }
        let hit = self
            .rendered
            .as_ref()
            .and_then(|rendered| {
                rendered.hit_rows.iter().find(|row| {
                    row.y == mouse.row && mouse.column >= row.x_start && mouse.column < row.x_end
                })
            })
            .map(|row| row.target.clone());
        match hit {
            Some(HitTarget::Prompt) => {
                let selected = if self.has_query() {
                    self.focus.selected()
                } else {
                    None
                };
                self.focus = Focus::Prompt { selected };
                WelcomeAction::Changed
            }
            Some(HitTarget::Action(WelcomeAction::RetryLoad)) => WelcomeAction::RetryLoad,
            Some(HitTarget::Action(action)) => {
                self.prompt = Field::default();
                self.focus = Focus::Prompt { selected: None };
                self.scroll = 0;
                action
            }
            None => WelcomeAction::None,
        }
    }

    fn scroll_wheel_up(&mut self) -> WelcomeAction {
        let Some(list) = self.rendered.as_ref().and_then(|rendered| rendered.list) else {
            return WelcomeAction::None;
        };
        let next = self.scroll.saturating_sub(WHEEL_ROWS);
        self.apply_wheel_scroll(next, list)
    }

    fn scroll_wheel_down(&mut self) -> WelcomeAction {
        let Some(list) = self.rendered.as_ref().and_then(|rendered| rendered.list) else {
            return WelcomeAction::None;
        };
        let max_scroll = list.item_count.get().saturating_sub(list.item_budget.get());
        if self.scroll >= max_scroll {
            return WelcomeAction::None;
        }
        let next = self.scroll.saturating_add(WHEEL_ROWS).min(max_scroll);
        self.apply_wheel_scroll(next, list)
    }

    fn apply_wheel_scroll(&mut self, next: usize, list: RenderedList) -> WelcomeAction {
        if next == self.scroll {
            return WelcomeAction::None;
        }
        self.scroll = next;
        if let Some(sel) = self.focus.selected() {
            let item_count = list.item_count.get();
            let window_end = self
                .scroll
                .saturating_add(list.item_budget.get())
                .min(item_count);
            let min_sel = self.scroll.min(item_count - 1);
            let max_sel = window_end.saturating_sub(1);
            if sel < min_sel {
                self.focus = self.focus.with_selected(min_sel);
            } else if sel > max_sel {
                self.focus = self.focus.with_selected(max_sel);
            }
        }
        WelcomeAction::Changed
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
        self.rendered = None;
        if area.width < 6 || area.height < 4 {
            return None;
        }
        let mut hit_rows = Vec::new();

        let items = self.items(listing);
        match self.focus {
            Focus::Prompt {
                selected: Some(idx),
            } if idx >= items.len() => {
                self.focus = Focus::Prompt {
                    selected: items.len().checked_sub(1),
                };
            }
            Focus::List { selected: idx } if idx >= items.len() => {
                self.focus = match items.len().checked_sub(1) {
                    Some(last) => Focus::List { selected: last },
                    None => Focus::Prompt { selected: None },
                };
            }
            _ => {}
        }
        assert!(self.focus.selected().is_none_or(|idx| idx < items.len()));

        let content_width = area.width.saturating_sub(4).min(MAX_CONTENT_WIDTH);
        let left = area.x + area.width.saturating_sub(content_width) / 2;
        let max_y = area.bottom();

        let title_style = base_style.add_modifier(Modifier::BOLD);
        let muted_style = Style::new().fg(moonlight::MUTE).bg(moonlight::INK);
        let error_style = moonlight::on(moonlight::RED, moonlight::INK);
        let prompt_state = selection_state(self.focus.is_prompt(), focused);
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
                if self.prompt.is_empty() {
                    buffer.set_stringn(
                        after_prefix,
                        y,
                        placeholder,
                        usize::from(rest_width),
                        text_style,
                    );
                    if prompt_state == SelectionState::Focused {
                        cursor = CursorPlacement::text_input(Position::new(after_prefix, y), area);
                    }
                } else {
                    let viewport =
                        crate::fuzzy::field_viewport(&self.prompt, usize::from(rest_width));
                    buffer.set_stringn(
                        after_prefix,
                        y,
                        viewport.text,
                        usize::from(rest_width),
                        text_style,
                    );
                    if prompt_state == SelectionState::Focused {
                        let cursor_x = after_prefix
                            .saturating_add(viewport.cursor_col.min(rest_width.saturating_sub(1)));
                        cursor = CursorPlacement::text_input(Position::new(cursor_x, y), area);
                    }
                }
            }
            hit_rows.push(HitRow {
                y,
                x_start: left,
                x_end: left.saturating_add(content_width),
                target: HitTarget::Prompt,
            });
            y += 2;
        }

        let has_query = self.has_query();
        let has_non_scratch = items.iter().any(ItemKind::is_project_or_repo);
        let has_scratch = items.iter().any(ItemKind::is_scratch);
        let has_action = items.iter().any(ItemKind::is_action);
        let failed_summary = self.failed_summary();
        let pending_summary = self.pending_summary(has_non_scratch);
        let inline_status_in_banner = (has_non_scratch || has_query)
            && (failed_summary.is_some() || pending_summary.is_some());
        if inline_status_in_banner && y < max_y {
            if let Some(ref error) = failed_summary {
                buffer.set_stringn(left, y, error, usize::from(content_width), error_style);
                y += 1;
            }
            if let Some(ref pending) = pending_summary
                && y < max_y
            {
                buffer.set_stringn(left, y, pending, usize::from(content_width), muted_style);
                y += 1;
            }
            if y < max_y {
                y += 1;
            }
        }

        let projects_header = if has_non_scratch {
            ProjectsHeader::Items
        } else if has_query {
            ProjectsHeader::Empty { message_rows: 1 }
        } else if failed_summary.is_some() || pending_summary.is_some() {
            ProjectsHeader::Empty {
                message_rows: usize::from(failed_summary.is_some())
                    + usize::from(pending_summary.is_some()),
            }
        } else {
            ProjectsHeader::Empty { message_rows: 1 }
        };
        let header_rows = section_header_rows(projects_header, has_scratch, has_action);
        let remaining_rows = usize::from(max_y.saturating_sub(y));
        let available = remaining_rows.saturating_sub(header_rows);
        let item_budget = if items.len() > available.min(MAX_VISIBLE_ITEMS) {
            available.saturating_sub(2).clamp(1, MAX_VISIBLE_ITEMS)
        } else {
            available.clamp(1, MAX_VISIBLE_ITEMS)
        };
        let item_budget_nz =
            NonZeroUsize::new(item_budget).expect("item_budget is clamped to at least 1");

        if let Some(sel) = self.focus.selected() {
            if sel < self.scroll {
                self.scroll = sel;
            } else if sel >= self.scroll + item_budget {
                self.scroll = sel + 1 - item_budget;
            }
        }
        let max_scroll = items.len().saturating_sub(item_budget);
        self.scroll = self.scroll.min(max_scroll);

        let window_end = (self.scroll + item_budget).min(items.len());
        assert!(self.scroll <= max_scroll);
        assert!(window_end <= items.len());
        let hidden_above = self.scroll;
        let hidden_below = items.len().saturating_sub(window_end);
        let visible_indices: Vec<usize> = (self.scroll..window_end).collect();
        let project_indices: Vec<usize> = visible_indices
            .iter()
            .copied()
            .filter(|&idx| items[idx].is_project_or_repo())
            .collect();
        let scratch_indices: Vec<usize> = visible_indices
            .iter()
            .copied()
            .filter(|&idx| items[idx].is_scratch())
            .collect();
        let action_indices: Vec<usize> = visible_indices
            .iter()
            .copied()
            .filter(|&idx| items[idx].is_action())
            .collect();

        let show_projects_section = !project_indices.is_empty() || !has_non_scratch;
        let visible_projects_header = if show_projects_section {
            projects_header
        } else {
            ProjectsHeader::Hidden
        };
        let visible_header_rows = section_header_rows(
            visible_projects_header,
            !scratch_indices.is_empty(),
            !action_indices.is_empty(),
        );

        if hidden_above > 0
            && remaining_rows > visible_header_rows + visible_indices.len()
            && y < max_y
        {
            let cue = format!("  ↑ {hidden_above} more");
            buffer.set_stringn(left, y, &cue, usize::from(content_width), muted_style);
            y += 1;
        }

        let row_ctx = RowDrawContext {
            area,
            left,
            content_width,
            focused,
            focus: self.focus,
            items: &items,
        };
        let mut drawn_items = 0usize;

        if show_projects_section && y < max_y {
            buffer.set_stringn(
                left,
                y,
                "Projects & repositories",
                usize::from(content_width),
                section_style,
            );
            y += 1;
            if has_non_scratch {
                draw_item_rows(
                    &row_ctx,
                    buffer,
                    &project_indices,
                    &mut y,
                    &mut cursor,
                    &mut hit_rows,
                    &mut drawn_items,
                );
            } else if y < max_y {
                if has_query {
                    buffer.set_stringn(
                        left,
                        y,
                        "  No matching projects or repositories.",
                        usize::from(content_width),
                        muted_style,
                    );
                    y += 1;
                } else if failed_summary.is_some() || pending_summary.is_some() {
                    if let Some(ref error) = failed_summary {
                        let line = format!("  {error}");
                        buffer.set_stringn(left, y, &line, usize::from(content_width), error_style);
                        y += 1;
                    }
                    if let Some(ref pending) = pending_summary
                        && y < max_y
                    {
                        let line = format!("  {pending}");
                        buffer.set_stringn(left, y, &line, usize::from(content_width), muted_style);
                        y += 1;
                    }
                } else {
                    buffer.set_stringn(
                        left,
                        y,
                        "  No projects yet — press Enter above to start a scratch run.",
                        usize::from(content_width),
                        muted_style,
                    );
                    y += 1;
                }
            }
        }

        if !scratch_indices.is_empty() && y < max_y {
            if show_projects_section {
                y += 1;
            }
            if y < max_y {
                buffer.set_stringn(
                    left,
                    y,
                    "Recent scratch",
                    usize::from(content_width),
                    section_style,
                );
                y += 1;
                draw_item_rows(
                    &row_ctx,
                    buffer,
                    &scratch_indices,
                    &mut y,
                    &mut cursor,
                    &mut hit_rows,
                    &mut drawn_items,
                );
            }
        }

        if !action_indices.is_empty() && y < max_y {
            if (show_projects_section || !scratch_indices.is_empty()) && y + 1 < max_y {
                y += 1;
            }
            draw_item_rows(
                &row_ctx,
                buffer,
                &action_indices,
                &mut y,
                &mut cursor,
                &mut hit_rows,
                &mut drawn_items,
            );
        }
        assert!(drawn_items <= visible_indices.len());

        if hidden_below > 0 && y < max_y {
            let cue = format!("  ↓ {hidden_below} more");
            buffer.set_stringn(left, y, &cue, usize::from(content_width), muted_style);
        }

        let list = if drawn_items > 0 {
            NonZeroUsize::new(items.len()).map(|item_count| RenderedList {
                item_count,
                item_budget: item_budget_nz,
            })
        } else {
            None
        };
        self.rendered = Some(RenderedLayout { hit_rows, list });

        cursor
    }
}

struct RowDrawContext<'a> {
    area: Rect,
    left: u16,
    content_width: u16,
    focused: bool,
    focus: Focus,
    items: &'a [ItemKind],
}

#[derive(Clone, Copy)]
enum ProjectsHeader {
    Hidden,
    Items,
    Empty { message_rows: usize },
}

fn section_header_rows(projects: ProjectsHeader, has_scratch: bool, has_action: bool) -> usize {
    let show_projects = !matches!(projects, ProjectsHeader::Hidden);
    let projects_rows = match projects {
        ProjectsHeader::Hidden => 0,
        ProjectsHeader::Items => 1,
        ProjectsHeader::Empty { message_rows } => {
            assert!(message_rows > 0);
            1 + message_rows
        }
    };
    let scratch_rows = if !has_scratch {
        0
    } else if show_projects {
        2
    } else {
        1
    };
    let action_separator = usize::from(has_action && (show_projects || has_scratch));
    projects_rows + scratch_rows + action_separator
}

fn draw_item_rows(
    ctx: &RowDrawContext<'_>,
    buffer: &mut Buffer,
    indices: &[usize],
    y: &mut u16,
    cursor: &mut Option<CursorPlacement>,
    hit_rows: &mut Vec<HitRow>,
    drawn_items: &mut usize,
) {
    let max_y = ctx.area.bottom();
    for &idx in indices {
        if *y >= max_y {
            break;
        }
        assert!(idx < ctx.items.len());
        let item = &ctx.items[idx];
        let state = selection_state(ctx.focus.selected() == Some(idx), ctx.focused);
        draw_item_row(buffer, ctx.left, *y, ctx.content_width, item, state);
        if ctx.focused && matches!(ctx.focus, Focus::List { selected } if selected == idx) {
            *cursor = crate::cursor::navigation_on_row(buffer, ctx.area, *y);
        }
        hit_rows.push(HitRow {
            y: *y,
            x_start: ctx.left,
            x_end: ctx.left.saturating_add(ctx.content_width),
            target: HitTarget::Action(item.to_action()),
        });
        *drawn_items += 1;
        *y += 1;
    }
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

fn machine_label(on: &Machine) -> String {
    match on {
        Machine::Local => "local".to_owned(),
        Machine::Remote(destination) => destination.to_string(),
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
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenScratch {
                on: Machine::Local,
                dir: dir.clone(),
            }
        );
        assert_eq!(launcher.prompt(), "");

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
        let first = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            first,
            Err("repositories unavailable".to_owned()),
            Ok(vec![ScratchFolder {
                path: dir.clone(),
                name: "kept".to_owned(),
                modified_at: None,
            }]),
        ));
        let second = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            second,
            Err("daemon offline".to_owned()),
            Err("daemon offline".to_owned()),
        ));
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

    fn key_ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn numbered_scratch(count: usize) -> Vec<ScratchFolder> {
        (0..count)
            .map(|i| ScratchFolder {
                path: Dir::parse(&format!("/tmp/lune/.scratch/2026-12-26-item-{i:02}")).unwrap(),
                name: format!("item-{i:02}"),
                modified_at: None,
            })
            .collect()
    }

    #[test]
    fn prompt_cursor_navigation_and_editing_keys() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        for ch in "alpha beta gamma".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        assert_eq!(
            launcher.key(&key_code(KeyCode::Right), &listing),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Delete), &listing),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.key(&key_ctrl('a'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Left), &listing),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Backspace), &listing),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Delete), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "lpha beta gamma");
        assert_eq!(
            launcher.key(&key_char('A'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "Alpha beta gamma");

        assert_eq!(
            launcher.key(&key_ctrl('e'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_ctrl('w'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "Alpha beta ");

        assert_eq!(
            launcher.key(&key_code(KeyCode::Home), &listing),
            WelcomeAction::Changed
        );
        for _ in 0..6 {
            assert_eq!(
                launcher.key(&key_code(KeyCode::Right), &listing),
                WelcomeAction::Changed
            );
        }
        assert_eq!(
            launcher.key(&key_ctrl('k'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "Alpha ");

        assert_eq!(
            launcher.key(&key_char('!'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Left), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_ctrl('u'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "!");

        assert_eq!(
            launcher.key(&key_code(KeyCode::End), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Backspace), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "");
    }

    #[test]
    fn paste_inserts_at_cursor_normalizes_controls_and_respects_char_cap() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        assert_eq!(
            launcher.key(&key_char('a'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_char('z'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Left), &listing),
            WelcomeAction::Changed
        );
        assert!(launcher.paste("b\n\r\t\x07c"));
        assert_eq!(launcher.prompt(), "ab   cz");
        assert_eq!(
            launcher.key(&key_char('!'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.prompt(), "ab   c!z");

        let filler = "x".repeat(PROMPT_CHARS_MAX + 50);
        assert!(launcher.paste(&filler));
        assert_eq!(launcher.prompt().chars().count(), PROMPT_CHARS_MAX);
        assert!(!launcher.paste("extra"));
        assert_eq!(launcher.key(&key_char('q'), &listing), WelcomeAction::None);
    }

    #[test]
    fn prompt_viewport_aligns_hardware_cursor_over_active_grapheme() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let area = Rect::new(0, 0, 16, 8);
        let mut buffer = Buffer::empty(area);

        for ch in "0123456789abcdef".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        let cursor_end = launcher.draw(&mut buffer, area, &listing, true).unwrap();
        let content_width = area.width.saturating_sub(4).min(MAX_CONTENT_WIDTH);
        let left = area.x + area.width.saturating_sub(content_width) / 2;
        let after_prefix = left + 2;
        let rest_width = content_width - 2;
        assert_eq!(cursor_end.position.x, after_prefix + rest_width - 1);

        assert_eq!(
            launcher.key(&key_code(KeyCode::Home), &listing),
            WelcomeAction::Changed
        );
        let cursor_home = launcher.draw(&mut buffer, area, &listing, true).unwrap();
        assert_eq!(cursor_home.position.x, after_prefix);
        assert_eq!(buffer.cell(cursor_home.position).unwrap().symbol(), "0");

        for _ in 0..12 {
            assert_eq!(
                launcher.key(&key_code(KeyCode::Right), &listing),
                WelcomeAction::Changed
            );
        }
        let cursor_mid = launcher.draw(&mut buffer, area, &listing, true).unwrap();
        assert_eq!(buffer.cell(cursor_mid.position).unwrap().symbol(), "c");

        assert!(launcher.clear_if_active());
        for ch in "abcdef中ghij".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        for _ in 0..5 {
            assert_eq!(
                launcher.key(&key_code(KeyCode::Left), &listing),
                WelcomeAction::Changed
            );
        }
        let cursor_wide = launcher.draw(&mut buffer, area, &listing, true).unwrap();
        assert_eq!(buffer.cell(cursor_wide.position).unwrap().symbol(), "中");
    }

    #[test]
    fn mouse_wheel_scrolls_decoupled_from_selection_and_esc_resets() {
        let mut launcher = Launcher::new();
        launcher.set_scratch(&Machine::Local, numbered_scratch(25));
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);

        let cursor = launcher.draw(&mut buffer, area, &listing, true);
        assert!(cursor.is_some());
        assert_eq!(launcher.focus.selected(), None);
        assert_eq!(launcher.scroll, 0);

        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollUp, 10, 10)),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10)),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.focus.selected(), None);
        assert_eq!(launcher.scroll, WHEEL_ROWS);

        let cursor_scrolled = launcher.draw(&mut buffer, area, &listing, true);
        assert!(cursor_scrolled.is_some());
        assert_eq!(launcher.scroll, WHEEL_ROWS);

        let max_scroll = 25 - launcher.page_step();
        for _ in 0..20 {
            let _ = launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10));
        }
        assert_eq!(launcher.scroll, max_scroll);
        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10)),
            WelcomeAction::None
        );

        assert_eq!(
            launcher.key(&key_code(KeyCode::Esc), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.scroll, 0);
        assert_eq!(
            launcher.key(&key_code(KeyCode::Esc), &listing),
            WelcomeAction::None
        );

        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10)),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.scroll, WHEEL_ROWS);
        assert_eq!(
            launcher.key(&key_char('i'), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.scroll, 0);
    }

    #[test]
    fn page_up_and_page_down_move_viewport_and_selection_and_clamp() {
        let mut launcher = Launcher::new();
        launcher.set_scratch(&Machine::Local, numbered_scratch(25));
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let budget = launcher.page_step();
        assert!(budget > 0);

        assert_eq!(
            launcher.key(&key_code(KeyCode::PageUp), &listing),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.focus.selected(), None);
        assert_eq!(launcher.scroll, budget);

        for _ in 0..20 {
            let _ = launcher.key(&key_code(KeyCode::PageDown), &listing);
        }
        assert_eq!(launcher.scroll, 25 - budget);
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::None
        );

        for _ in 0..20 {
            let _ = launcher.key(&key_code(KeyCode::PageUp), &listing);
        }
        assert_eq!(launcher.scroll, 0);

        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.focus.selected(), Some(0));
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageUp), &listing),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.focus.selected(), Some(budget));

        for _ in 0..20 {
            let _ = launcher.key(&key_code(KeyCode::PageDown), &listing);
        }
        assert_eq!(launcher.focus.selected(), Some(24));
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::None
        );
    }

    #[test]
    fn overflow_cues_show_hidden_counts_and_disappear_when_all_items_fit() {
        let mut launcher = Launcher::new();
        launcher.set_scratch(&Machine::Local, numbered_scratch(25));
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);

        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let budget = launcher.page_step();
        let top_text = buffer_text(&buffer);
        assert!(!top_text.contains('↑'), "{top_text}");
        assert!(
            top_text.contains(&format!("↓ {} more", 25 - budget)),
            "{top_text}"
        );

        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10)),
            WelcomeAction::Changed
        );
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let mid_text = buffer_text(&buffer);
        assert!(
            mid_text.contains(&format!("↑ {WHEEL_ROWS} more")),
            "{mid_text}"
        );
        assert!(
            mid_text.contains(&format!("↓ {} more", 25 - WHEEL_ROWS - budget)),
            "{mid_text}"
        );

        for _ in 0..20 {
            let _ = launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10));
        }
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let bottom_text = buffer_text(&buffer);
        assert!(
            bottom_text.contains(&format!("↑ {} more", 25 - budget)),
            "{bottom_text}"
        );
        assert!(!bottom_text.contains('↓'), "{bottom_text}");

        launcher.set_scratch(&Machine::Local, numbered_scratch(3));
        let tall_area = Rect::new(0, 0, 80, 20);
        let mut tall_buf = Buffer::empty(tall_area);
        let _ = launcher.draw(&mut tall_buf, tall_area, &listing, true);
        let fits_text = buffer_text(&tall_buf);
        assert!(!fits_text.contains('↑'), "{fits_text}");
        assert!(!fits_text.contains('↓'), "{fits_text}");
    }

    #[test]
    fn tiny_area_clears_rendered_scroll_bounds_and_scroll_down_never_reverses() {
        let mut launcher = Launcher::new();
        launcher.set_scratch(&Machine::Local, numbered_scratch(5));
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);

        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let budget = launcher.page_step();
        assert_eq!(budget, 2);

        launcher.set_scratch(&Machine::Local, numbered_scratch(25));
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.scroll, 4);
        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 10, 10)),
            WelcomeAction::None
        );
        assert_eq!(launcher.scroll, 4);

        let tiny = Rect::new(0, 0, 5, 3);
        let mut tiny_buf = Buffer::empty(tiny);
        assert!(launcher.draw(&mut tiny_buf, tiny, &listing, true).is_none());
        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollDown, 2, 1)),
            WelcomeAction::None
        );
        assert_eq!(
            launcher.mouse(mouse_event(MouseEventKind::ScrollUp, 2, 1)),
            WelcomeAction::None
        );
        assert_eq!(launcher.scroll, 4);
    }

    #[test]
    fn page_navigation_clamps_stale_scroll_and_selection_after_items_shrink() {
        let mut launcher = Launcher::new();
        launcher.set_scratch(&Machine::Local, numbered_scratch(25));
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let budget = launcher.page_step();
        assert_eq!(budget, 2);

        for _ in 0..20 {
            let _ = launcher.key(&key_code(KeyCode::PageDown), &listing);
        }
        assert_eq!(launcher.scroll, 25 - budget);

        launcher.set_scratch(&Machine::Local, numbered_scratch(10));
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::None
        );
        assert_eq!(launcher.scroll, 10 - budget);

        launcher.scroll = 25 - budget;
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageUp), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.scroll, 10 - budget - budget);

        launcher.focus = Focus::List { selected: 24 };
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::None
        );
        assert_eq!(launcher.focus, Focus::List { selected: 9 });

        launcher.focus = Focus::List { selected: 24 };
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageUp), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.focus,
            Focus::List {
                selected: 9 - budget
            }
        );
    }

    #[test]
    fn paste_bounds_scan_on_large_control_only_input() {
        let mut launcher = Launcher::new();
        let control_flood = "\x07".repeat(PASTE_SCAN_CHARS_MAX + 100);
        let payload = format!("{control_flood}tail");
        assert!(!launcher.paste(&payload));
        assert_eq!(launcher.prompt(), "");
    }

    #[test]
    fn short_mixed_section_pane_shows_both_overflow_cues_when_only_projects_visible() {
        let mut launcher = Launcher::new();
        launcher.set_repositories(
            &Machine::Local,
            (0..6)
                .map(|i| {
                    Repository::at(Dir::parse(&format!("/tmp/projects/repo-{i:02}")).unwrap())
                        .unwrap()
                })
                .collect(),
        );
        launcher.set_scratch(&Machine::Local, numbered_scratch(6));
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 10);
        let mut buffer = Buffer::empty(area);

        let _ = launcher.draw(&mut buffer, area, &listing, true);
        assert_eq!(launcher.page_step(), 1);
        assert_eq!(
            launcher.key(&key_code(KeyCode::PageDown), &listing),
            WelcomeAction::Changed
        );
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let text = buffer_text(&buffer);
        assert!(text.contains("↑ 1 more"), "{text}");
        assert!(text.contains("repo-01"), "{text}");
        assert!(text.contains("↓ 10 more"), "{text}");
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

    #[test]
    fn loading_state_suppresses_empty_projects_message_until_loaded() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 16);
        let mut buffer = Buffer::empty(area);

        let token = launcher.mark_loading(&Machine::Local);
        assert_eq!(
            launcher.load_state(&Machine::Local),
            Some(&MachineLoad::Pending(token))
        );
        assert_eq!(
            launcher.machines_needing_load(&HashSet::new()),
            Vec::<Machine>::new()
        );

        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let loading_text = buffer_text(&buffer);
        assert!(
            loading_text.contains("Loading projects and repositories…"),
            "{loading_text}"
        );
        assert!(!loading_text.contains("No projects yet"), "{loading_text}");
        moonlight::assert_buffer_contrast(&buffer, "welcome loading focused");

        assert!(launcher.apply_loaded(&Machine::Local, token, Ok(Vec::new()), Ok(Vec::new())));
        assert_eq!(
            launcher.load_state(&Machine::Local),
            Some(&MachineLoad::Loaded)
        );
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let empty_text = buffer_text(&buffer);
        assert!(empty_text.contains("No projects yet"), "{empty_text}");
    }

    #[test]
    fn failed_load_shows_error_and_retry_via_keyboard_and_mouse() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let area = Rect::new(0, 0, 80, 16);
        let mut buffer = Buffer::empty(area);

        let first = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            first,
            Err("connection refused".to_owned()),
            Err("connection refused".to_owned()),
        ));
        assert_eq!(
            launcher.load_state(&Machine::Local),
            Some(&MachineLoad::Failed(LoadError::new("connection refused")))
        );
        assert_eq!(
            launcher.machines_needing_load(&HashSet::new()),
            Vec::<Machine>::new()
        );

        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let failed_text = buffer_text(&buffer);
        assert!(
            failed_text.contains("Load failed (local: connection refused)"),
            "{failed_text}"
        );
        assert!(failed_text.contains("Retry loading"), "{failed_text}");
        assert!(!failed_text.contains("No projects yet"), "{failed_text}");
        moonlight::assert_buffer_contrast(&buffer, "welcome failed focused");

        assert_eq!(
            launcher.key(&key_ctrl('r'), &listing),
            WelcomeAction::RetryLoad
        );

        let retry_row = failed_text
            .lines()
            .position(|line| line.contains("Retry loading"))
            .expect("retry row is rendered");
        assert_eq!(
            launcher.mouse(mouse_event(
                MouseEventKind::Down(MouseButton::Left),
                10,
                u16::try_from(retry_row).unwrap(),
            )),
            WelcomeAction::RetryLoad
        );

        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::RetryLoad
        );
        assert_eq!(launcher.focus, Focus::Prompt { selected: None });

        launcher.retry_load();
        assert_eq!(
            launcher.machines_needing_load(&HashSet::new()),
            vec![Machine::Local]
        );
        let second = launcher.mark_loading(&Machine::Local);
        let repo = Repository::at(Dir::parse("/tmp/projects/lune").unwrap()).unwrap();
        assert!(launcher.apply_loaded(&Machine::Local, second, Ok(vec![repo]), Ok(Vec::new())));
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let recovered_text = buffer_text(&buffer);
        assert!(recovered_text.contains("lune"), "{recovered_text}");
        assert!(!recovered_text.contains("Load failed"), "{recovered_text}");
        assert!(
            !recovered_text.contains("Retry loading"),
            "{recovered_text}"
        );
    }

    #[test]
    fn partial_remote_failure_keeps_local_items_interactive_and_retain_remotes_clears_error() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let remote: luned::Destination = "dev@box".parse().unwrap();
        let remote_machine = Machine::Remote(remote.clone());
        let repo_dir = Dir::parse("/tmp/projects/alpha").unwrap();
        let repo = Repository::at(repo_dir.clone()).unwrap();

        let local_token = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            local_token,
            Ok(vec![repo]),
            Ok(Vec::new())
        ));
        let remote_token = launcher.mark_loading(&remote_machine);
        assert!(launcher.mark_failed(&remote_machine, remote_token, "ssh timeout"));

        let area = Rect::new(0, 0, 80, 18);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let text = buffer_text(&buffer);
        assert!(text.contains("alpha"), "{text}");
        assert!(
            text.contains("Load failed (dev@box: ssh timeout)"),
            "{text}"
        );
        assert!(text.contains("Retry loading"), "{text}");
        moonlight::assert_buffer_contrast(&buffer, "welcome partial remote failure");

        for ch in "al".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenRepository {
                on: Machine::Local,
                folder: Folder::from(&repo_dir),
            }
        );

        launcher.retain_remotes(&HashSet::new());
        assert_eq!(launcher.load_state(&remote_machine), None);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let cleared_text = buffer_text(&buffer);
        assert!(!cleared_text.contains("Load failed"), "{cleared_text}");
        assert!(!cleared_text.contains("Retry loading"), "{cleared_text}");
    }

    #[test]
    fn typing_pasting_and_editing_auto_select_top_match_and_append_start_scratch_row() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let alpha_dir = Dir::parse("/tmp/projects/alpha").unwrap();
        let beta_dir = Dir::parse("/tmp/projects/beta").unwrap();
        let token = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            token,
            Ok(vec![
                Repository::at(alpha_dir.clone()).unwrap(),
                Repository::at(beta_dir.clone()).unwrap(),
            ]),
            Ok(Vec::new()),
        ));

        for ch in "al".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }
        let area = Rect::new(0, 0, 80, 18);
        let mut buffer = Buffer::empty(area);
        let cursor = launcher.draw(&mut buffer, area, &listing, true);
        assert_eq!(
            cursor.map(|placed| placed.role),
            Some(CursorRole::TextInput)
        );
        let text = buffer_text(&buffer);
        assert!(text.contains("▸ alpha"), "{text}");
        assert!(text.contains("Start scratch run"), "{text}");
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenRepository {
                on: Machine::Local,
                folder: Folder::from(&alpha_dir),
            }
        );

        for ch in "al".chars() {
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
            WelcomeAction::StartScratch {
                on: Machine::Local,
                prompt: "al".to_owned(),
            }
        );

        assert!(launcher.paste("beta"));
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenRepository {
                on: Machine::Local,
                folder: Folder::from(&beta_dir),
            }
        );

        assert!(launcher.paste("betax"));
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let no_match_text = buffer_text(&buffer);
        assert!(
            no_match_text.contains("▸ Start scratch run"),
            "{no_match_text}"
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Backspace), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(
            launcher.key(&key_code(KeyCode::Enter), &listing),
            WelcomeAction::OpenRepository {
                on: Machine::Local,
                folder: Folder::from(&beta_dir),
            }
        );
    }

    #[test]
    fn stale_load_token_cannot_overwrite_invalidated_or_newer_load() {
        let mut launcher = Launcher::new();
        let alpha_dir = Dir::parse("/tmp/projects/alpha").unwrap();
        let stale_dir = Dir::parse("/tmp/projects/stale").unwrap();

        let first = launcher.mark_loading(&Machine::Local);
        launcher.invalidate();
        assert!(!launcher.apply_loaded(
            &Machine::Local,
            first,
            Ok(vec![Repository::at(stale_dir.clone()).unwrap()]),
            Ok(Vec::new()),
        ));
        assert_eq!(launcher.load_state(&Machine::Local), None);

        let second = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            second,
            Ok(vec![Repository::at(alpha_dir.clone()).unwrap()]),
            Ok(Vec::new()),
        ));
        assert!(!launcher.apply_loaded(
            &Machine::Local,
            first,
            Err("stale timeout".to_owned()),
            Err("stale timeout".to_owned()),
        ));
        assert!(!launcher.mark_failed(&Machine::Local, first, "stale failure"));
        assert_eq!(
            launcher.load_state(&Machine::Local),
            Some(&MachineLoad::Loaded)
        );
        assert_eq!(launcher.repositories.len(), 1);
        assert_eq!(launcher.repositories[0].1.path(), &alpha_dir);
    }

    #[test]
    fn load_error_sanitizes_control_characters_blanks_and_bounds_length() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let token = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            token,
            Err("  ssh\x1b[31m\r\nfailed\tbadly  ".to_owned()),
            Err("ssh [31m failed badly".to_owned()),
        ));
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        for pos in area.positions() {
            assert!(
                !buffer[pos].symbol().chars().any(char::is_control),
                "control char leaked at {pos:?}"
            );
        }
        assert_eq!(
            launcher.load_state(&Machine::Local),
            Some(&MachineLoad::Failed(LoadError::new(
                "ssh [31m failed badly"
            )))
        );

        let blank = LoadError::new("  \r\n\t\x1b  ");
        assert_eq!(blank.as_str(), UNKNOWN_LOAD_ERROR);

        let long = LoadError::new(&"x".repeat(LOAD_ERROR_SCAN_CHARS_MAX + 50));
        assert_eq!(long.as_str().chars().count(), LOAD_ERROR_CHARS_MAX);
    }

    #[test]
    fn remote_only_pending_names_remote_instead_of_generic_local_loading() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let remote: luned::Destination = "dev@box".parse().unwrap();
        let remote_machine = Machine::Remote(remote);

        let local_token = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            local_token,
            Ok(Vec::new()),
            Ok(Vec::new())
        ));
        let _remote_token = launcher.mark_loading(&remote_machine);

        let area = Rect::new(0, 0, 80, 16);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let text = buffer_text(&buffer);
        assert!(text.contains("Loading dev@box…"), "{text}");
        assert!(
            !text.contains("Loading projects and repositories…"),
            "{text}"
        );
    }

    #[test]
    fn select_prev_on_empty_list_and_whitespace_only_prompt_stay_consistent() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        launcher.focus = Focus::List { selected: 3 };
        assert_eq!(
            launcher.key(&key_code(KeyCode::Up), &listing),
            WelcomeAction::Changed
        );
        assert_eq!(launcher.focus, Focus::Prompt { selected: None });

        let local_token = launcher.mark_loading(&Machine::Local);
        assert!(launcher.apply_loaded(
            &Machine::Local,
            local_token,
            Ok(Vec::new()),
            Ok(Vec::new())
        ));
        assert_eq!(
            launcher.key(&key_char(' '), &listing),
            WelcomeAction::Changed
        );
        let area = Rect::new(0, 0, 80, 16);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        let text = buffer_text(&buffer);
        assert!(text.contains("No projects yet"), "{text}");
        assert!(
            !text.contains("No matching projects or repositories"),
            "{text}"
        );
    }

    #[test]
    fn short_pane_with_actions_and_dual_status_counts_header_rows_without_overflow() {
        let mut launcher = Launcher::new();
        let listing = empty_listing();
        let remote: luned::Destination = "dev@box".parse().unwrap();
        let remote_machine = Machine::Remote(remote);

        let _local_pending = launcher.mark_loading(&Machine::Local);
        let remote_token = launcher.mark_loading(&remote_machine);
        assert!(launcher.mark_failed(&remote_machine, remote_token, "ssh timeout"));
        for ch in "missing".chars() {
            assert_eq!(
                launcher.key(&key_char(ch), &listing),
                WelcomeAction::Changed
            );
        }

        let tight_area = Rect::new(0, 0, 80, 13);
        let mut tight_buffer = Buffer::empty(tight_area);
        let _ = launcher.draw(&mut tight_buffer, tight_area, &listing, true);
        assert_eq!(launcher.page_step(), 1);
        let tight_text = buffer_text(&tight_buffer);
        assert!(tight_text.contains("Start scratch run"), "{tight_text}");
        assert!(!tight_text.contains("Retry loading"), "{tight_text}");

        assert_eq!(
            launcher.key(&key_code(KeyCode::Down), &listing),
            WelcomeAction::Changed
        );
        let _ = launcher.draw(&mut tight_buffer, tight_area, &listing, true);
        let scrolled_text = buffer_text(&tight_buffer);
        assert!(scrolled_text.contains("Retry loading"), "{scrolled_text}");

        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);
        let _ = launcher.draw(&mut buffer, area, &listing, true);
        assert_eq!(launcher.page_step(), 2);
        let text = buffer_text(&buffer);
        assert!(text.contains("Start scratch run"), "{text}");
        assert!(text.contains("Retry loading"), "{text}");
    }

    #[test]
    fn machines_needing_load_bounds_to_hardware_machines_max() {
        let launcher = Launcher::new();
        let configured: HashSet<luned::Destination> = (0..(crate::hardware::MACHINES_MAX + 10))
            .map(|i| format!("dev@host-{i:03}").parse().unwrap())
            .collect();
        let needed = launcher.machines_needing_load(&configured);
        assert_eq!(needed.len(), crate::hardware::MACHINES_MAX);
        assert_eq!(needed[0], Machine::Local);
    }
}

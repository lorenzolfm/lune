use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use luned::api::update_mux_response::Did;
use luned::api::{BuildsResponse, UpdateMuxResponse, builds_response};
use luned::builds::Installed;
use luned::keys::SingleKeyShortcuts;
use luned::release::{self, Build};
use luned::{Destination, log};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use lune_domain::projects::WorktreeId;
use lune_protocol::copy::{CatalogEntry, UpdateState, format as copy_format};

use crate::brief::BoxRoom;
use crate::daemon::{self, PreUpdateMux};
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::{self, Hint, PaneKey};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::review_findings::wrap_box_text;
use crate::sidebar::{self, ACCENT};
use crate::worktrees;

pub const EVERY: Duration = Duration::from_secs(20);

pub const MACHINES_MAX: usize = 64;

pub const ITEMS_MAX: usize = MACHINES_MAX * 2 + 1;

pub const HOW: &str = "Space u to update";

const _: () = assert!(EVERY.as_secs() >= 1);
const _: () = assert!(MACHINES_MAX >= 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Program {
    Lune,
    Luned,
    Mux,
}

impl Program {
    pub const ALL: [Program; 3] = [Program::Lune, Program::Luned, Program::Mux];

    const PAIRS: [(Program, Program); 2] = [
        (Program::Lune, Program::Luned),
        (Program::Luned, Program::Mux),
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Program::Lune => "lune",
            Program::Luned => "luned",
            Program::Mux => "lune-mux",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Running {
    pub build: Option<Build>,
    pub pid: Option<u32>,
    pub installed: Option<Installed>,
}

impl Running {
    fn of_api(said: Option<&builds_response::Program>) -> Running {
        let Some(said) = said else {
            return Running::default();
        };
        Running {
            build: said.running.as_deref().and_then(Build::parse),
            pid: said.pid,
            installed: said.installed.as_ref().and_then(Installed::of_api),
        }
    }

    fn behind(&self) -> Option<&Installed> {
        let (running, installed) = (self.build?, self.installed.as_ref()?);
        (running < installed.build).then_some(installed)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Builds {
    lune: Running,
    luned: Running,
    mux: Running,
}

impl Builds {
    #[must_use]
    pub fn of_api(said: &BuildsResponse, lune: Option<Build>) -> Builds {
        let mut builds = Builds {
            lune: Running::of_api(said.lune.as_ref()),
            luned: Running::of_api(said.luned.as_ref()),
            mux: Running::of_api(said.lune_mux.as_ref()),
        };
        builds.lune.build = lune;
        builds.lune.pid = None;
        builds
    }

    #[must_use]
    pub fn of(&self, program: Program) -> &Running {
        match program {
            Program::Lune => &self.lune,
            Program::Luned => &self.luned,
            Program::Mux => &self.mux,
        }
    }

    #[must_use]
    pub fn behind(&self) -> Vec<Program> {
        let behind = Program::ALL.into_iter();
        behind
            .filter(|program| self.of(*program).behind().is_some())
            .collect()
    }

    #[must_use]
    pub fn incompatible(&self) -> Option<(Program, Program)> {
        Program::PAIRS.into_iter().find(|(one, other)| {
            let (one, other) = (self.of(*one).build, self.of(*other).build);
            one.zip(other)
                .is_some_and(|(one, other)| !release::talks(one, other))
        })
    }

    #[must_use]
    pub fn plan(&self, chosen: Program) -> Option<Plan> {
        self.of(chosen).behind()?;
        let mut updated = BTreeSet::from([chosen]);
        for _ in Program::ALL {
            let then = |program: Program| {
                let running = self.of(program);
                if updated.contains(&program) {
                    running.installed.as_ref().map(|installed| installed.build)
                } else {
                    running.build
                }
            };
            let joins = Program::PAIRS.into_iter().find_map(|(one, other)| {
                if updated.contains(&one) == updated.contains(&other) {
                    return None;
                }
                let talks = then(one)
                    .zip(then(other))
                    .is_none_or(|(one, other)| release::talks(one, other));
                let left = if updated.contains(&one) { other } else { one };
                let running = self.of(left);
                let can = running
                    .installed
                    .as_ref()
                    .is_some_and(|installed| Some(installed.build) != running.build);
                (!talks && can).then_some(left)
            });
            match joins {
                Some(program) => {
                    updated.insert(program);
                }
                None => break,
            }
        }
        Some(Plan {
            chosen,
            updated,
            builds: self.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    chosen: Program,
    updated: BTreeSet<Program>,
    builds: Builds,
}

impl Plan {
    #[must_use]
    pub fn has(&self, program: Program) -> bool {
        self.updated.contains(&program)
    }

    #[must_use]
    pub fn asks_first(&self) -> bool {
        self.has(Program::Mux)
    }

    #[must_use]
    pub fn installed(&self, program: Program) -> Option<&Installed> {
        self.builds.of(program).installed.as_ref()
    }

    #[must_use]
    pub fn does(&self) -> Vec<String> {
        let mut does = Vec::new();
        for program in &self.updated {
            let to = self
                .installed(*program)
                .map_or_else(String::new, |installed| {
                    format!(" onto {}", installed.build)
                });
            let line = match program {
                Program::Lune => {
                    format!("This Lune restarts{to}, keeping its layout and focus")
                }
                Program::Luned if self.has(Program::Mux) => format!(
                    "{}{to}",
                    copy_format(CatalogEntry::Update(UpdateState::ServiceRestarting)).summary()
                ),
                Program::Luned => format!(
                    "{}{to}",
                    copy_format(CatalogEntry::Update(
                        UpdateState::ServiceRestartingKeepTerminals
                    ))
                    .summary()
                ),
                Program::Mux => format!(
                    "{}{to}",
                    copy_format(CatalogEntry::Update(UpdateState::TerminalsRestarting)).summary()
                ),
            };
            does.push(line);
        }
        for program in &self.updated {
            if *program == self.chosen {
                continue;
            }
            let why = Program::PAIRS.into_iter().find_map(|(one, other)| {
                let other_side = if one == *program {
                    other
                } else if other == *program {
                    one
                } else {
                    return None;
                };
                (self.has(other_side)).then_some(other_side)
            });
            if let Some(by) = why {
                let theirs = self.builds.of(*program).build;
                let new = self.installed(by).map(|installed| installed.build);
                if let (Some(theirs), Some(new)) = (theirs, new) {
                    does.push(format!(
                        "{} {new} works with no {} of build {theirs}, so both update",
                        by.name(),
                        program.name()
                    ));
                }
            }
        }
        does
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    Builds(Box<Builds>),
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub on: Machine,
    pub program: Program,
    pub running: Option<Build>,
    pub installed: Option<Build>,
    pub plan: Option<Plan>,
    pub refused: Option<String>,
}

impl Item {
    #[must_use]
    pub fn title(&self) -> String {
        let place = self
            .on
            .destination()
            .map_or_else(String::new, |destination| format!("{destination}: "));
        let name = match (&self.on, self.program) {
            (Machine::Local, Program::Lune) => "lune (this one)",
            (_, program) => program.name(),
        };
        match (self.running, self.installed) {
            (Some(running), Some(installed)) => {
                format!("{place}{name} {running} → {installed}")
            }
            (Some(running), None) => format!("{place}{name} {running}"),
            (None, _) => format!("{place}{name}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub count: usize,
    pub incompatible: bool,
}

#[derive(Debug, Default)]
struct Asked {
    asking: bool,
    next: Option<Instant>,
}

#[derive(Debug)]
pub struct Updates {
    own: Option<Build>,
    heard: HashMap<Machine, Heard>,
    asked: HashMap<Machine, Asked>,
    told: HashMap<Machine, Build>,
    logged: HashMap<Machine, String>,
}

impl Default for Updates {
    fn default() -> Updates {
        Updates::of(release::own_if_stamped())
    }
}

impl Updates {
    #[must_use]
    pub fn of(own: Option<Build>) -> Updates {
        Updates {
            own,
            heard: HashMap::new(),
            asked: HashMap::new(),
            told: HashMap::new(),
            logged: HashMap::new(),
        }
    }

    #[must_use]
    pub fn ask<'a>(
        &mut self,
        wanted: impl IntoIterator<Item = &'a Machine>,
        now: Instant,
    ) -> Vec<Machine> {
        let wanted: Vec<&Machine> = wanted.into_iter().take(MACHINES_MAX).collect();
        self.asked
            .retain(|on, asked| asked.asking || wanted.contains(&on));
        self.heard
            .retain(|on, heard| matches!(heard, Heard::Refused(_)) || wanted.contains(&on));
        let mut asking = Vec::new();
        for on in wanted {
            let asked = self.asked.entry(on.clone()).or_default();
            if !asked.asking && asked.next.is_none_or(|next| next <= now) {
                asked.asking = true;
                asking.push(on.clone());
            }
        }
        assert!(self.asked.len() <= MACHINES_MAX * 2);
        asking
    }

    pub fn again(&mut self, on: &Machine) {
        if let Some(asked) = self.asked.get_mut(on)
            && !asked.asking
        {
            asked.next = None;
        }
    }

    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        let waiting = self.asked.values().filter(|asked| !asked.asking);
        waiting.filter_map(|asked| asked.next).min()
    }

    pub fn refused(&mut self, refused: BTreeMap<Destination, String>) {
        assert!(refused.len() <= MACHINES_MAX);
        self.heard.retain(|on, heard| match (on, heard) {
            (Machine::Remote(destination), Heard::Refused(_)) => refused.contains_key(destination),
            _ => true,
        });
        for (destination, why) in refused {
            let on = Machine::Remote(destination);
            if let Some(asked) = self.asked.get_mut(&on)
                && !asked.asking
            {
                asked.next = None;
            }
            self.heard.insert(on, Heard::Refused(why));
        }
    }

    #[must_use]
    pub fn heard(
        &mut self,
        on: &Machine,
        said: Result<BuildsResponse, String>,
        now: Instant,
    ) -> Option<String> {
        if let Some(asked) = self.asked.get_mut(on) {
            asked.asking = false;
            asked.next = Some(now + EVERY);
        }
        let said = match said {
            Ok(said) => {
                self.logged.remove(on);
                said
            }
            Err(why) => {
                if self.logged.get(on) != Some(&why) {
                    let machine = on
                        .destination()
                        .map_or_else(|| "this machine".to_owned(), ToString::to_string);
                    log::say(&format!(
                        "the builds that run on {machine} are unread: {why}"
                    ));
                    self.logged.insert(on.clone(), why);
                }
                return None;
            }
        };
        let lune = match on {
            Machine::Local => self.own,
            Machine::Remote(_) => None,
        };
        let builds = Builds::of_api(&said, lune);
        let told = self.tells(on, &builds);
        self.heard
            .insert(on.clone(), Heard::Builds(Box::new(builds)));
        told
    }

    fn tells(&mut self, on: &Machine, builds: &Builds) -> Option<String> {
        let behind = builds.behind();
        let newest = behind
            .iter()
            .filter_map(|program| builds.of(*program).installed.as_ref())
            .map(|installed| installed.build)
            .max()?;
        if self.told.get(on).is_some_and(|told| *told >= newest) {
            return None;
        }
        self.told.insert(on.clone(), newest);
        let names: Vec<&str> = behind
            .iter()
            .map(|program| match (on, program) {
                (Machine::Local, Program::Lune) => "this lune",
                (_, program) => program.name(),
            })
            .collect();
        let runs = if names.len() == 1 { "runs" } else { "run" };
        let place = on
            .destination()
            .map_or_else(String::new, |destination| format!("On {destination}, "));
        Some(format!(
            "{place}lune {newest} is installed: {} {runs} an older build. {HOW}.",
            joined(&names)
        ))
    }

    #[must_use]
    pub fn items(&self) -> Vec<Item> {
        let mut machines: Vec<&Machine> = self.heard.keys().collect();
        machines.sort_by_key(|on| on.destination().map(ToString::to_string));
        let mut items = Vec::new();
        for on in machines {
            match &self.heard[on] {
                Heard::Builds(builds) => {
                    for program in builds.behind() {
                        let running = builds.of(program);
                        items.push(Item {
                            on: on.clone(),
                            program,
                            running: running.build,
                            installed: running.installed.as_ref().map(|it| it.build),
                            plan: builds.plan(program),
                            refused: None,
                        });
                    }
                    if let Some((one, other)) = builds.incompatible()
                        && builds.behind().is_empty()
                    {
                        let why = format!(
                            "{} {} and {} {} do not work together",
                            one.name(),
                            spelled(builds.of(one).build),
                            other.name(),
                            spelled(builds.of(other).build)
                        );
                        items.push(Item {
                            on: on.clone(),
                            program: other,
                            running: builds.of(other).build,
                            installed: None,
                            plan: None,
                            refused: Some(why),
                        });
                    }
                }
                Heard::Refused(why) => items.push(Item {
                    on: on.clone(),
                    program: Program::Luned,
                    running: None,
                    installed: None,
                    plan: None,
                    refused: Some(why.clone()),
                }),
            }
        }
        items.truncate(ITEMS_MAX);
        items
    }

    #[must_use]
    pub fn mark(&self) -> Option<Mark> {
        let items = self.items();
        if items.is_empty() {
            return None;
        }
        Some(Mark {
            count: items.len(),
            incompatible: items.iter().any(|item| item.refused.is_some()),
        })
    }
}

fn spelled(build: Option<Build>) -> String {
    build.map_or_else(|| "of no build".to_owned(), |build| build.to_string())
}

fn joined(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Close,
    Update {
        plan: Box<Plan>,
        on: Machine,
        idle: bool,
    },
}

#[derive(Debug)]
pub struct Modal {
    items: Vec<Item>,
    cursor: usize,
    confirming: bool,
}

impl Modal {
    #[must_use]
    pub fn open(items: Vec<Item>) -> Modal {
        assert!(items.len() <= ITEMS_MAX);
        Modal {
            items,
            cursor: 0,
            confirming: false,
        }
    }

    pub fn heard(&mut self, items: Vec<Item>) {
        if self.confirming {
            return;
        }
        let chosen = self
            .items
            .get(self.cursor)
            .map(|item| (item.on.clone(), item.program));
        self.items = items;
        let found = chosen.and_then(|(on, program)| {
            self.items
                .iter()
                .position(|item| item.on == on && item.program == program)
        });
        self.cursor = found.unwrap_or(0);
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Keyed {
        let pane_key = PaneKey::of(key, shortcuts);
        let chosen = self.items.get(self.cursor);
        if self.confirming {
            if key.kind != KeyEventKind::Press {
                return Keyed::Nothing;
            }
            let Some(item) = chosen else {
                self.confirming = false;
                return Keyed::Nothing;
            };
            let Some(plan) = item.plan.clone() else {
                self.confirming = false;
                return Keyed::Nothing;
            };
            let plan = Box::new(plan);
            let on = item.on.clone();
            return match pane_key {
                PaneKey::Shortcut('y') | PaneKey::Ctrl('y') => Keyed::Update {
                    plan,
                    on,
                    idle: false,
                },
                PaneKey::Shortcut('i') | PaneKey::Ctrl('o') => Keyed::Update {
                    plan,
                    on,
                    idle: true,
                },
                PaneKey::Bare(KeyCode::Esc) | PaneKey::Shortcut('n') => {
                    self.confirming = false;
                    Keyed::Nothing
                }
                _ => Keyed::Nothing,
            };
        }
        match pane_key {
            PaneKey::Bare(KeyCode::Esc) | PaneKey::Shortcut('q') => Keyed::Close,
            PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => {
                if self.cursor + 1 < self.items.len() {
                    self.cursor += 1;
                }
                Keyed::Nothing
            }
            PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => {
                self.cursor = self.cursor.saturating_sub(1);
                Keyed::Nothing
            }
            PaneKey::Bare(KeyCode::Enter) => {
                let Some(item) = chosen else {
                    return Keyed::Close;
                };
                let Some(plan) = item.plan.clone() else {
                    return Keyed::Nothing;
                };
                let plan = Box::new(plan);
                if plan.asks_first() {
                    self.confirming = true;
                    return Keyed::Nothing;
                }
                Keyed::Update {
                    plan,
                    on: item.on.clone(),
                    idle: false,
                }
            }
            _ => Keyed::Nothing,
        }
    }

    fn viewport(&self, inner: usize, room: usize, shortcuts: SingleKeyShortcuts) -> Rendered {
        assert!(room >= 3);
        assert!(inner >= 10);
        let body_room = room - 2;
        let selected = self.items.get(self.cursor);
        let plan = selected.and_then(|item| item.plan.as_ref());
        if self.confirming {
            assert!(plan.is_some_and(Plan::asks_first));
        }

        let indent = "     ";
        let detail_width = inner - indent.len();
        let mut details: Vec<_> = selected
            .into_iter()
            .flat_map(said_of)
            .flat_map(|text| wrap_box_text(&text, detail_width))
            .take(body_room)
            .collect();
        let details_clipped = details.len() == body_room;
        details.truncate(body_room - 1);

        let count = self.items.len();
        let visible_items = count.min(body_room - details.len());
        let start = self
            .cursor
            .saturating_sub(visible_items / 2)
            .min(count - visible_items);
        let active_row = self.cursor - start;
        let mut lines = Vec::new();
        let muted = Style::new().fg(moonlight::MUTE);
        if self.items.is_empty() {
            lines.push(Line::styled(
                " Every program runs the build that is installed.",
                muted,
            ));
        } else {
            assert!(active_row < visible_items);
            let title_room = inner - moonlight::SELECTION_GUTTER;
            for (row, item) in self.items[start..start + visible_items].iter().enumerate() {
                let active = row == active_row;
                let state = moonlight::SelectionState::focused_if(active);
                let fg = if item.refused.is_some() {
                    moonlight::RED
                } else if active {
                    ACCENT
                } else {
                    moonlight::BLUE
                };
                let mut weight = Modifier::empty();
                if active {
                    weight = Modifier::BOLD;
                }
                let title = sidebar::cut(&item.title(), title_room);
                let title = Span::styled(title, Style::new().fg(fg).add_modifier(weight));
                lines.push(moonlight::selection_line(
                    Line::from(title),
                    state,
                    state.box_ground(),
                ));
                if active {
                    lines.extend(
                        details
                            .iter()
                            .map(|text| Line::styled(format!("{indent}{text}"), muted)),
                    );
                }
            }
        }
        let separator = match (details_clipped, self.confirming) {
            (false, _) => Line::default(),
            (true, false) => Line::styled(format!("{indent}…"), muted),
            (true, true) => {
                let warning = sidebar::cut(" All terminals restart", inner);
                Line::styled(warning, Style::new().fg(ACCENT))
            }
        };
        lines.push(separator);
        let tiered: Vec<(Hint, &str, u8)> = if self.confirming {
            vec![
                (
                    menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y')),
                    "Restart now",
                    0,
                ),
                (
                    menu::pane_hint('i', shortcuts).unwrap_or(Hint::Ctrl('o')),
                    "When idle",
                    1,
                ),
                (Hint::Esc, "Cancel", 2),
            ]
        } else if plan.is_some() {
            vec![(Hint::Enter, "Update", 0), (Hint::Esc, "Close", 1)]
        } else {
            vec![(Hint::Esc, "Close", 0)]
        };
        let keys = menu::fit_hints(inner, tiered);
        lines.push(menu::keys_line(inner, &keys));
        assert!(lines.len() <= room);
        Rendered {
            lines,
            active_row,
            visible_items,
        }
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<crate::cursor::CursorPlacement> {
        let box_room = BoxRoom::of(area)?;
        if box_room.inner() < 10 || box_room.room() < 3 {
            return None;
        }
        let rendered = self.viewport(box_room.inner(), box_room.room(), shortcuts);
        let title = "Update";
        let right = match self.items.len() {
            0 => "Up to date".to_owned(),
            count if rendered.visible_items < count => {
                let position = format!("{}/{count}", self.cursor + 1);
                let full = format!("{count} behind · {position}");
                if menu::rule_fits(title, &full, box_room.inner()) {
                    full
                } else {
                    position
                }
            }
            count => format!("{count} behind"),
        };
        let box_area = box_room.draw(buffer, title, &right, &rendered.lines);
        let content_area = crate::cursor::box_content(box_area);
        crate::cursor::navigation_at(buffer, content_area, rendered.active_row)
    }
}

struct Rendered {
    lines: Vec<Line<'static>>,
    active_row: usize,
    visible_items: usize,
}

#[must_use]
pub fn said_of(item: &Item) -> Vec<String> {
    if let Some(why) = &item.refused {
        let command = item.on.destination().map_or_else(
            || "lune update".to_owned(),
            |destination| format!("ssh {destination} lune update"),
        );
        return vec![
            why.clone(),
            format!("Install one build on both, then run `{command}`."),
        ];
    }
    let Some(plan) = &item.plan else {
        return Vec::new();
    };
    let mut said = plan.does();
    if let Some(destination) = item.on.destination() {
        let mux = if plan.has(Program::Mux) { " --mux" } else { "" };
        said.push(format!("Runs `ssh {destination} lune update{mux}`."));
    }
    said
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartServices {
    None,
    Luned(Installed),
    LunedAndMux(Installed),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restart {
    pub lune: PathBuf,
    pub worktree: Option<WorktreeId>,
    pub dir: PathBuf,
    pub services: RestartServices,
}

impl Restart {
    #[must_use]
    pub fn of(plan: &Plan, worktree: Option<WorktreeId>, dir: PathBuf) -> Option<Restart> {
        if !plan.has(Program::Lune) {
            return None;
        }
        if plan.has(Program::Mux) {
            assert!(
                plan.has(Program::Luned),
                "a restart plan with lune-mux always includes luned"
            );
        }
        let lune = plan.installed(Program::Lune)?.path.clone();
        assert!(
            !lune.as_os_str().is_empty(),
            "installed lune path is not empty"
        );
        let services = if plan.has(Program::Luned) {
            let installed = plan.installed(Program::Luned)?.clone();
            if plan.has(Program::Mux) {
                RestartServices::LunedAndMux(installed)
            } else {
                RestartServices::Luned(installed)
            }
        } else {
            RestartServices::None
        };
        Some(Restart {
            lune,
            worktree,
            dir,
            services,
        })
    }

    pub fn exec(self, folder: &Path) -> io::Error {
        assert!(
            !folder.as_os_str().is_empty(),
            "daemon folder path is not empty"
        );
        let dir = self
            .worktree
            .and_then(|worktree| worktrees::folder_of(folder, worktree).ok())
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| self.dir.clone());
        let tasks = luned::tasks::shared();
        self.exec_with(
            &dir,
            || tasks.block_on(daemon::update_mux(folder)),
            |installed| tasks.block_on(daemon::update_luned(folder, installed)),
            || tasks.block_on(daemon::start_and_update_mux(folder)),
            |lune, dir| {
                log::say(&format!(
                    "lune starts again from {} in {}",
                    lune.display(),
                    dir.display()
                ));
                Command::new(lune).current_dir(dir).exec()
            },
        )
    }

    fn exec_with(
        &self,
        dir: &Path,
        update_mux_before: impl FnOnce() -> Result<PreUpdateMux, String>,
        update_luned: impl FnOnce(&Installed) -> Result<String, String>,
        update_mux_after: impl FnOnce() -> Result<Option<MuxUpdated>, String>,
        exec_lune: impl FnOnce(&Path, &Path) -> io::Error,
    ) -> io::Error {
        assert!(
            !self.lune.as_os_str().is_empty(),
            "restart lune path is not empty"
        );
        assert!(
            !dir.as_os_str().is_empty(),
            "restart working dir is not empty"
        );
        match &self.services {
            RestartServices::None => {}
            RestartServices::Luned(installed) => match update_luned(installed) {
                Ok(said) => eprintln!("lune: {said}"),
                Err(why) => return io::Error::other(why),
            },
            RestartServices::LunedAndMux(installed) => {
                let stopped_before = match update_mux_before() {
                    Ok(PreUpdateMux::Updated(updated)) if updated.was_stopped() => {
                        eprintln!("lune: {}", updated.said());
                        true
                    }
                    Ok(
                        PreUpdateMux::Updated(_)
                        | PreUpdateMux::NotRunning
                        | PreUpdateMux::Unimplemented,
                    ) => false,
                    Err(why) => return io::Error::other(why),
                };
                match update_luned(installed) {
                    Ok(said) => eprintln!("lune: {said}"),
                    Err(why) => return io::Error::other(why),
                }
                if !stopped_before {
                    match update_mux_after() {
                        Ok(Some(updated)) => eprintln!("lune: {}", updated.said()),
                        Ok(None) => {}
                        Err(why) => return io::Error::other(why),
                    }
                }
            }
        }
        exec_lune(&self.lune, dir)
    }
}

const REMOTE_LIMIT: Duration = Duration::from_secs(60);

const _: () = assert!(!REMOTE_LIMIT.is_zero());

pub fn fetch(folder: &Path, on: &Machine, events: &Events) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let (folder, on) = (folder.to_owned(), on.clone());
    let asked = on.clone();
    slot.run_due(
        events,
        move |said| Event::Builds { on: asked, said },
        move |due| {
            due.pay(Luned::at(&folder, &on, reach::ANSWER).and_then(|mut luned| luned.builds()));
        },
    );
    Ok(())
}

pub fn perform(folder: &Path, on: &Machine, plan: Plan, events: &Events) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let (folder, on) = (folder.to_owned(), on.clone());
    let asked = on.clone();
    slot.run_due(
        events,
        move |said| Event::Updated { on: asked, said },
        move |due| due.pay(updated(&folder, &on, &plan)),
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum LocalUpdate<'a> {
    Luned(&'a Installed),
    Mux,
    LunedAndMux(&'a Installed),
}

impl<'a> LocalUpdate<'a> {
    fn of(plan: &'a Plan) -> Result<LocalUpdate<'a>, String> {
        assert!(
            !plan.has(Program::Lune),
            "this lune restarts itself as it ends"
        );
        assert!(
            plan.has(Program::Luned) || plan.has(Program::Mux),
            "local update plan updates at least one service"
        );
        if plan.has(Program::Luned) {
            let installed = plan
                .installed(Program::Luned)
                .ok_or_else(|| "no luned is installed".to_owned())?;
            if plan.has(Program::Mux) {
                Ok(LocalUpdate::LunedAndMux(installed))
            } else {
                Ok(LocalUpdate::Luned(installed))
            }
        } else {
            Ok(LocalUpdate::Mux)
        }
    }
}

fn updated(folder: &Path, on: &Machine, plan: &Plan) -> Result<String, String> {
    if let Some(destination) = on.destination() {
        let mut ssh = Command::new("ssh");
        ssh.args(remote_args(plan, destination));
        let ran = luned::program::run(&mut ssh, REMOTE_LIMIT)
            .map_err(|error| format!("ssh {destination}: {error}"))?;
        let said = ran
            .answer()
            .map_err(|why| format!("ssh {destination} lune update: {why}"))?;
        let said = String::from_utf8_lossy(&said);
        let said = said.trim();
        return Ok(format!("{destination}: {said}"));
    }
    let local = LocalUpdate::of(plan)?;
    let tasks = luned::tasks::shared();
    updated_local_with(
        local,
        || tasks.block_on(daemon::update_mux(folder)),
        |installed| tasks.block_on(daemon::update_luned(folder, installed)),
        || tasks.block_on(daemon::current(folder)).map(|_| ()),
        |installed| tasks.block_on(daemon::not_installed(folder, installed)),
        || Luned::at(folder, &Machine::Local, daemon::ASKING)?.update_mux(),
    )
}

fn updated_local_with(
    local: LocalUpdate<'_>,
    update_mux_before: impl FnOnce() -> Result<PreUpdateMux, String>,
    update_luned: impl FnOnce(&Installed) -> Result<String, String>,
    start_luned: impl FnOnce() -> Result<(), String>,
    not_installed: impl FnOnce(Build) -> Option<String>,
    update_mux_after: impl FnOnce() -> Result<MuxUpdated, String>,
) -> Result<String, String> {
    let mut said = Vec::with_capacity(3);
    match local {
        LocalUpdate::Luned(installed) => {
            said.push(update_luned(installed)?);
            start_luned()?;
            if let Some(why) = not_installed(installed.build) {
                said.push(why);
            }
            assert!(matches!(said.len(), 1 | 2));
        }
        LocalUpdate::Mux => {
            let updated = update_mux_after()?;
            said.push(updated.said());
            assert_eq!(said.len(), 1);
        }
        LocalUpdate::LunedAndMux(installed) => {
            let stopped_before = match update_mux_before()? {
                PreUpdateMux::Updated(updated) if updated.was_stopped() => Some(updated),
                PreUpdateMux::Updated(_)
                | PreUpdateMux::NotRunning
                | PreUpdateMux::Unimplemented => None,
            };
            said.push(update_luned(installed)?);
            start_luned()?;
            if let Some(why) = not_installed(installed.build) {
                said.push(why);
            }
            let mux = match stopped_before {
                Some(updated) => updated,
                None => update_mux_after()?,
            };
            said.push(mux.said());
            assert!(said.len() >= 2);
            assert!(said.len() <= 3);
        }
    }
    Ok(said.join("; "))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MuxUpdated {
    Stopped { from: Option<String>, to: String },
    Kept { to: String },
    NoneRan { to: String },
}

impl MuxUpdated {
    pub fn parse(updated: &UpdateMuxResponse) -> Result<MuxUpdated, String> {
        let to = updated.to.trim();
        if to.is_empty() {
            luned::log::say("luned gave no target build for lune-mux update");
            return Err(
                copy_format(CatalogEntry::Update(UpdateState::TerminalsStatusUnknown)).render(),
            );
        }
        let to = to.to_owned();
        match &updated.did {
            Some(Did::Stopped(stopped)) => {
                let from = stopped
                    .from
                    .as_deref()
                    .map(str::trim)
                    .filter(|from| !from.is_empty())
                    .map(str::to_owned);
                Ok(MuxUpdated::Stopped { from, to })
            }
            Some(Did::Kept(())) => Ok(MuxUpdated::Kept { to }),
            Some(Did::NoneRan(())) => Ok(MuxUpdated::NoneRan { to }),
            None => {
                luned::log::say(&format!("luned said not what it did to lune-mux {to}"));
                Err(copy_format(CatalogEntry::Update(UpdateState::TerminalsStatusUnknown)).render())
            }
        }
    }

    #[must_use]
    pub fn was_stopped(&self) -> bool {
        matches!(self, MuxUpdated::Stopped { .. })
    }

    #[must_use]
    pub fn said(&self) -> String {
        match self {
            MuxUpdated::Stopped { from, to } => {
                assert!(
                    !to.trim().is_empty(),
                    "parsed mux target build is not empty"
                );
                if let Some(from) = from {
                    assert!(
                        !from.trim().is_empty(),
                        "parsed mux source build is not empty"
                    );
                }
                let from = from
                    .as_deref()
                    .map_or_else(String::new, |from| format!("{from} → "));
                format!(
                    "{} ({from}{to})",
                    copy_format(CatalogEntry::Update(UpdateState::TerminalsUpdated)).summary()
                )
            }
            MuxUpdated::Kept { to } => {
                assert!(
                    !to.trim().is_empty(),
                    "parsed mux target build is not empty"
                );
                format!(
                    "{} ({to})",
                    copy_format(CatalogEntry::Update(UpdateState::TerminalsUpToDate)).summary()
                )
            }
            MuxUpdated::NoneRan { to } => {
                assert!(
                    !to.trim().is_empty(),
                    "parsed mux target build is not empty"
                );
                format!(
                    "{} ({to})",
                    copy_format(CatalogEntry::Update(UpdateState::TerminalsNotRunning)).summary()
                )
            }
        }
    }
}

#[must_use]
pub fn remote_args(plan: &Plan, destination: &Destination) -> Vec<String> {
    assert!(
        !destination.as_str().is_empty(),
        "remote update destination is not blank"
    );
    assert!(
        !destination.as_str().starts_with('-'),
        "remote update destination cannot be parsed as an ssh option"
    );
    let liveness = luned::ssh_liveness();
    let expected_len = 3 + liveness.len() + 3 + usize::from(plan.has(Program::Mux));
    let mut args = Vec::with_capacity(expected_len);
    args.extend(["-T".to_owned(), "-o".to_owned(), "BatchMode=yes".to_owned()]);
    args.extend(liveness);
    args.extend([
        destination.to_string(),
        "lune".to_owned(),
        "update".to_owned(),
    ]);
    if plan.has(Program::Mux) {
        args.push("--mux".to_owned());
    }
    assert_eq!(args.len(), expected_len);
    args
}

#[must_use]
pub fn remote_refused(remotes: &[luned::api::Remote]) -> BTreeMap<Destination, String> {
    use luned::api::remote::Reached;
    use luned::api::remote::unreached::Stopped;

    let named = crate::machines::named_once(remotes);
    let mut refused = BTreeMap::new();
    for (remote, destination) in remotes.iter().zip(named) {
        let Some(destination) = destination else {
            continue;
        };
        if let Some(Reached::Unreached(unreached)) = &remote.reached
            && matches!(unreached.stopped, Some(Stopped::Incompatible(())))
        {
            refused.insert(destination.clone(), unreached.why.clone());
        }
        if refused.len() >= MACHINES_MAX {
            break;
        }
    }
    refused
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(said: &str) -> Build {
        Build::parse(said).unwrap()
    }

    fn program(running: Option<&str>, installed: Option<&str>) -> builds_response::Program {
        builds_response::Program {
            running: running.map(str::to_owned),
            pid: running.map(|_| 42),
            installed: installed.map(|build| builds_response::Installed {
                build: build.to_owned(),
                path: b"/profile/bin/x".to_vec(),
            }),
        }
    }

    fn said(luned: (&str, &str), mux: (Option<&str>, &str), lune: &str) -> BuildsResponse {
        BuildsResponse {
            luned: Some(program(Some(luned.0), Some(luned.1))),
            lune_mux: Some(program(mux.0, Some(mux.1))),
            lune: Some(program(None, Some(lune))),
        }
    }

    fn here(own: &str, response: &BuildsResponse) -> Builds {
        Builds::of_api(response, Some(build(own)))
    }

    #[test]
    fn what_runs_older_than_installed_is_behind_and_nothing_newer_is() {
        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        assert_eq!(
            here("0.3.0+1", &all_old).behind(),
            vec![Program::Lune, Program::Luned, Program::Mux]
        );
        let same = said(
            ("0.3.0+2", "0.3.0+2"),
            (Some("0.3.0+2"), "0.3.0+2"),
            "0.3.0+2",
        );
        assert_eq!(here("0.3.0+2", &same).behind(), Vec::new());
        let newer = said(("0.3.0+3", "0.3.0+2"), (None, "0.3.0+2"), "0.3.0+2");
        assert!(
            here("0.3.0+3", &newer).behind().is_empty(),
            "a build newer than installed, or no lune-mux, is not behind"
        );
    }

    #[test]
    fn an_update_takes_along_what_could_not_work_with_it() {
        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let builds = here("0.3.0+1", &all_old);
        let plan = builds.plan(Program::Lune).unwrap();
        assert!(
            Program::ALL.iter().all(|program| plan.has(*program)),
            "builds that differ do not work together, so all three go: {plan:?}"
        );
        assert!(plan.asks_first(), "every terminal restarts, so it asks");
        let does = plan.does();
        assert!(
            does.iter()
                .any(|line| line.contains("Terminal sessions restart")),
            "{does:?}"
        );
        assert!(
            does.contains(
                &"lune 0.3.0+2 works with no luned of build 0.3.0+1, so both update".to_owned()
            ),
            "{does:?}"
        );

        let only_lune = said(
            ("0.3.0+2", "0.3.0+2"),
            (Some("0.3.0+2"), "0.3.0+2"),
            "0.3.0+3",
        );
        let plan = here("0.3.0+2", &only_lune).plan(Program::Lune).unwrap();
        assert!(plan.has(Program::Lune));
        assert!(
            !plan.has(Program::Luned),
            "luned runs the build installed, so updating it would change nothing"
        );

        let unknown_mux = said(("0.3.0+1", "0.3.0+2"), (None, "0.3.0+2"), "0.3.0+2");
        let plan = here("0.3.0+1", &unknown_mux).plan(Program::Luned).unwrap();
        assert!(
            !plan.has(Program::Mux),
            "no lune-mux runs, so none restarts"
        );
        assert!(plan.has(Program::Lune));
        assert!(!plan.asks_first());

        assert_eq!(here("0.3.0+2", &only_lune).plan(Program::Mux), None);
    }

    #[test]
    fn one_toast_says_each_new_build_found() {
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let now = Instant::now();
        let asked = updates.ask(&[Machine::Local], now);
        assert_eq!(asked, vec![Machine::Local]);
        let first = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let told = updates.heard(&Machine::Local, Ok(first.clone()), now);
        assert_eq!(
            told.as_deref(),
            Some(
                "lune 0.3.0+2 is installed: this lune, luned and lune-mux run an older build. \
                 Space u to update."
            )
        );
        assert_eq!(updates.heard(&Machine::Local, Ok(first), now), None);
        let next = said(
            ("0.3.0+1", "0.3.0+3"),
            (Some("0.3.0+1"), "0.3.0+3"),
            "0.3.0+3",
        );
        let told = updates.heard(&Machine::Local, Ok(next), now).unwrap();
        assert!(told.starts_with("lune 0.3.0+3 is installed"), "{told}");
        let mark = updates.mark().unwrap();
        assert_eq!(
            mark,
            Mark {
                count: 3,
                incompatible: false
            }
        );
    }

    #[test]
    fn another_machine_says_where_and_one_refused_is_red() {
        let far = Machine::Remote("me@vps".parse().unwrap());
        let mut updates = Updates::of(Some(build("0.3.0+2")));
        let now = Instant::now();
        let _ = updates.ask([&Machine::Local, &far], now);
        let behind = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let told = updates.heard(&far, Ok(behind), now).unwrap();
        assert_eq!(
            told,
            "On me@vps, lune 0.3.0+2 is installed: luned and lune-mux run an older build. \
             Space u to update."
        );
        let items = updates.items();
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].title(), "me@vps: luned 0.3.0+1 → 0.3.0+2");
        let said = said_of(&items[0]);
        assert!(
            said.iter()
                .any(|line| line == "Runs `ssh me@vps lune update --mux`."),
            "{said:?}"
        );
        assert!(!updates.mark().unwrap().incompatible);

        let other: Destination = "box".parse().unwrap();
        let why = "luned 0.2.0 is another build than this one".to_owned();
        updates.refused(BTreeMap::from([(other, why)]));
        let _ = updates.ask([&Machine::Local, &far], now);
        let mark = updates.mark().unwrap();
        assert_eq!(
            mark,
            Mark {
                count: 3,
                incompatible: true
            }
        );
        let said = said_of(&updates.items()[0]);
        assert_eq!(
            said[1],
            "Install one build on both, then run `ssh box lune update`."
        );
        updates.refused(BTreeMap::new());
        assert!(!updates.mark().unwrap().incompatible);
    }

    #[test]
    fn the_lune_mux_update_asks_first_and_can_wait_for_idle() {
        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let _ = updates.ask(&[Machine::Local], Instant::now());
        let _ = updates.heard(&Machine::Local, Ok(all_old), Instant::now());
        let mut modal = Modal::open(updates.items());
        let press = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        assert_eq!(
            modal.key(
                &press(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing,
            "it asks first"
        );
        let shown: String = modal
            .viewport(80, 22, luned::keys::SingleKeyShortcuts::Enabled)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("Restart now"), "{shown}");
        assert!(shown.contains("When idle"), "{shown}");
        assert_eq!(
            shown.matches("keeping its layout and focus").count(),
            1,
            "only the chosen item says what it does: {shown}"
        );
        let Keyed::Update { plan, idle, .. } = modal.key(
            &press(KeyCode::Char('i')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ) else {
            panic!("i updates once no agent works");
        };
        assert!(idle && plan.has(Program::Mux));
        assert_eq!(
            modal.key(
                &press(KeyCode::Esc),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(
                &press(KeyCode::Esc),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn restarting_lune_names_the_installed_lune_and_luned() {
        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let plan = here("0.3.0+1", &all_old).plan(Program::Lune).unwrap();
        let restart = Restart::of(&plan, None, PathBuf::from("/work")).unwrap();
        assert_eq!(
            restart,
            Restart {
                lune: PathBuf::from("/profile/bin/x"),
                worktree: None,
                dir: PathBuf::from("/work"),
                services: RestartServices::LunedAndMux(Installed {
                    build: build("0.3.0+2"),
                    path: PathBuf::from("/profile/bin/x"),
                }),
            }
        );
    }

    #[test]
    fn update_modal_respects_single_key_shortcuts_modes() {
        use crossterm::event::KeyModifiers;
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let _ = updates.ask(&[Machine::Local], Instant::now());
        let _ = updates.heard(&Machine::Local, Ok(all_old), Instant::now());

        let mut modal = Modal::open(updates.items());
        let bare = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);

        assert_eq!(
            modal.key(&KeyEvent::from(KeyCode::Enter), Disabled),
            Keyed::Nothing
        );
        assert_eq!(modal.key(&bare('y'), Disabled), Keyed::Nothing);
        assert_eq!(modal.key(&bare('i'), Disabled), Keyed::Nothing);
        assert_eq!(modal.key(&bare('n'), Disabled), Keyed::Nothing);
        assert_eq!(modal.key(&bare('y'), Alt), Keyed::Nothing);
        assert_eq!(modal.key(&bare('i'), Alt), Keyed::Nothing);

        let alt_shown: String = modal
            .viewport(80, 22, Alt)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(alt_shown.contains("<Alt y>"), "{alt_shown}");
        assert!(alt_shown.contains("<Alt i>"), "{alt_shown}");

        let disabled_shown: String = modal
            .viewport(80, 22, Disabled)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(disabled_shown.contains("<Ctrl y>"), "{disabled_shown}");
        assert!(disabled_shown.contains("<Ctrl o>"), "{disabled_shown}");

        let repeat_y = KeyEvent::new_with_kind(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        );
        assert_eq!(modal.key(&repeat_y, Disabled), Keyed::Nothing);
        assert_eq!(modal.key(&ctrl('i'), Disabled), Keyed::Nothing);
        assert!(matches!(
            modal.key(&ctrl('o'), Disabled),
            Keyed::Update { idle: true, .. }
        ));
        assert_eq!(
            modal.key(&KeyEvent::from(KeyCode::Enter), Alt),
            Keyed::Nothing
        );
        assert!(matches!(
            modal.key(&alt('y'), Alt),
            Keyed::Update { idle: false, .. }
        ));
        assert_eq!(
            modal.key(&KeyEvent::from(KeyCode::Esc), Disabled),
            Keyed::Nothing
        );
        assert_eq!(modal.key(&bare('q'), Disabled), Keyed::Nothing);
        assert_eq!(modal.key(&alt('q'), Alt), Keyed::Close);
        assert_eq!(modal.key(&bare('q'), Enabled), Keyed::Close);
    }

    fn render_modal(modal: &Modal) -> String {
        let area = Rect::new(0, 0, 80, 14);
        let mut buffer = Buffer::empty(area);
        let _ = modal.draw(&mut buffer, area, SingleKeyShortcuts::Enabled);
        buffer_text(&buffer)
    }

    fn footer_of(modal: &Modal) -> String {
        modal
            .viewport(80, 22, SingleKeyShortcuts::Enabled)
            .lines
            .last()
            .expect("footer line")
            .to_string()
    }

    #[test]
    fn empty_modal_hides_enter_update_hint_and_shows_up_to_date_header() {
        let mut modal = Modal::open(Vec::new());
        let footer = footer_of(&modal);
        assert!(footer.contains("Close"), "{footer}");
        assert!(!footer.contains("Update"), "{footer}");

        let rendered = render_modal(&modal);
        assert!(rendered.contains("Up to date"), "{rendered}");
        assert!(!rendered.contains("0 behind"), "{rendered}");
        assert!(
            rendered.contains("Every program runs the build that is installed."),
            "{rendered}"
        );

        assert_eq!(
            modal.key(&KeyEvent::from(KeyCode::Enter), SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn refused_item_hides_enter_update_hint_and_cursor_updates_footer() {
        let far = Machine::Remote("me@vps".parse().unwrap());
        let mut updates = Updates::of(Some(build("0.3.0+2")));
        let now = Instant::now();
        let _ = updates.ask([&Machine::Local, &far], now);
        let behind = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let _ = updates.heard(&far, Ok(behind), now);
        let other: Destination = "box".parse().unwrap();
        let why = "luned 0.2.0 is another build than this one".to_owned();
        updates.refused(BTreeMap::from([(other, why)]));

        let items = updates.items();
        assert_eq!(items.len(), 3, "{items:?}");
        assert!(items[0].plan.is_none());
        assert!(items[1].plan.is_some());

        let mut refused_only = Modal::open(vec![items[0].clone()]);
        let refused_footer = footer_of(&refused_only);
        assert!(refused_footer.contains("Close"), "{refused_footer}");
        assert!(!refused_footer.contains("Update"), "{refused_footer}");
        let refused_rendered = render_modal(&refused_only);
        assert!(refused_rendered.contains("1 behind"), "{refused_rendered}");
        assert_eq!(
            refused_only.key(&KeyEvent::from(KeyCode::Enter), SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );

        let mut modal = Modal::open(items);
        let initial_footer = footer_of(&modal);
        assert!(initial_footer.contains("Close"), "{initial_footer}");
        assert!(!initial_footer.contains("Update"), "{initial_footer}");
        assert_eq!(
            modal.key(&KeyEvent::from(KeyCode::Enter), SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );

        let _ = modal.key(
            &KeyEvent::from(KeyCode::Char('j')),
            SingleKeyShortcuts::Enabled,
        );
        let updatable_footer = footer_of(&modal);
        assert!(updatable_footer.contains("Update"), "{updatable_footer}");
        assert!(updatable_footer.contains("Close"), "{updatable_footer}");

        let _ = modal.key(
            &KeyEvent::from(KeyCode::Char('k')),
            SingleKeyShortcuts::Enabled,
        );
        let back_footer = footer_of(&modal);
        assert!(back_footer.contains("Close"), "{back_footer}");
        assert!(!back_footer.contains("Update"), "{back_footer}");

        let _ = modal.key(&KeyEvent::from(KeyCode::Down), SingleKeyShortcuts::Enabled);
        let down_footer = footer_of(&modal);
        assert!(down_footer.contains("Update"), "{down_footer}");

        let _ = modal.key(&KeyEvent::from(KeyCode::Up), SingleKeyShortcuts::Enabled);
        let up_footer = footer_of(&modal);
        assert!(!up_footer.contains("Update"), "{up_footer}");
    }

    #[test]
    fn heard_refresh_updates_footer_hint_and_empty_header() {
        let only_lune = said(
            ("0.3.0+2", "0.3.0+2"),
            (Some("0.3.0+2"), "0.3.0+2"),
            "0.3.0+3",
        );
        let mut updates = Updates::of(Some(build("0.3.0+2")));
        let now = Instant::now();
        let _ = updates.ask(&[Machine::Local], now);
        let _ = updates.heard(&Machine::Local, Ok(only_lune), now);

        let mut modal = Modal::open(updates.items());
        let updatable_footer = footer_of(&modal);
        assert!(updatable_footer.contains("Update"), "{updatable_footer}");
        let updatable_rendered = render_modal(&modal);
        assert!(
            updatable_rendered.contains("1 behind"),
            "{updatable_rendered}"
        );

        let mut refused_updates = Updates::of(Some(build("0.3.0+2")));
        let other: Destination = "box".parse().unwrap();
        refused_updates.refused(BTreeMap::from([(
            other,
            "luned 0.2.0 is another build than this one".to_owned(),
        )]));
        modal.heard(refused_updates.items());
        let refused_footer = footer_of(&modal);
        assert!(refused_footer.contains("Close"), "{refused_footer}");
        assert!(!refused_footer.contains("Update"), "{refused_footer}");

        modal.heard(Vec::new());
        let empty_footer = footer_of(&modal);
        assert!(empty_footer.contains("Close"), "{empty_footer}");
        assert!(!empty_footer.contains("Update"), "{empty_footer}");
        let empty_rendered = render_modal(&modal);
        assert!(empty_rendered.contains("Up to date"), "{empty_rendered}");
        assert!(!empty_rendered.contains("0 behind"), "{empty_rendered}");
    }

    #[test]
    fn remote_args_include_liveness_options_and_pass_ssh_validation() {
        let behind = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let plan_with_mux = here("0.3.0+2", &behind).plan(Program::Luned).unwrap();
        let destination: Destination = "box".parse().unwrap();
        let args = remote_args(&plan_with_mux, &destination);
        let expected_with_mux = [
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ConnectTimeout=10",
            "box",
            "lune",
            "update",
            "--mux",
        ];
        assert_eq!(args, expected_with_mux);

        let no_mux = said(("0.3.0+1", "0.3.0+2"), (None, "0.3.0+2"), "0.3.0+2");
        let plan_without_mux = here("0.3.0+2", &no_mux).plan(Program::Luned).unwrap();
        assert_eq!(
            remote_args(&plan_without_mux, &destination),
            expected_with_mux[..expected_with_mux.len() - 1]
        );

        let destination_index = args.iter().position(|arg| arg == "box").unwrap();
        let mut ssh = Command::new("ssh");
        ssh.args(["-G", "-F", "/dev/null"]);
        ssh.args(&args[..=destination_index]);
        let read = match ssh.output() {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => panic!("ssh: {error}"),
        };
        let stderr = String::from_utf8_lossy(&read.stderr);
        assert!(read.status.success(), "{stderr}");
        let stdout = String::from_utf8(read.stdout).unwrap();
        for expected in [
            "batchmode yes",
            "serveraliveinterval 5",
            "serveralivecountmax 2",
            "connecttimeout 10",
        ] {
            assert!(
                stdout.lines().any(|line| line == expected),
                "missing {expected:?}"
            );
        }
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer
            .area
            .rows()
            .map(|row| row_text(buffer, row.y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn row_text(buffer: &Buffer, y: u16) -> String {
        (buffer.area.left()..buffer.area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
    }

    fn right_pane(terminal_width: u16, terminal_height: u16) -> Rect {
        let sidebar = sidebar::COLUMNS.min(terminal_width / 2);
        Rect::new(
            sidebar,
            0,
            terminal_width - sidebar,
            terminal_height - crate::statusbar::ROWS,
        )
    }

    fn confirming_restart() -> Modal {
        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let now = Instant::now();
        let _ = updates.ask(&[Machine::Local], now);
        let _ = updates.heard(&Machine::Local, Ok(all_old), now);
        let mut modal = Modal::open(updates.items());
        let mode = SingleKeyShortcuts::Enabled;
        assert_eq!(
            modal.key(&KeyEvent::from(KeyCode::Enter), mode),
            Keyed::Nothing
        );
        modal
    }

    #[test]
    fn short_confirmation_keeps_the_scope_of_the_restart_visible() {
        let modal = confirming_restart();
        let mode = SingleKeyShortcuts::Enabled;
        for height in [6, 8, 10] {
            let area = right_pane(80, height);
            let mut buffer = Buffer::empty(area);
            let cursor = modal.draw(&mut buffer, area, mode).expect("cursor");
            let rendered = buffer_text(&buffer);
            assert!(
                row_text(&buffer, cursor.position.y).contains("lune (this one)"),
                "{rendered}"
            );
            assert!(rendered.contains("All terminals restart"), "{rendered}");
            assert!(rendered.contains("Restart now"), "{rendered}");
        }
    }

    #[test]
    fn clipped_details_are_distinct_from_hidden_items() {
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let now = Instant::now();
        let behind = said(("0.3.0+2", "0.3.0+2"), (None, "0.3.0+2"), "0.3.0+2");
        let _ = updates.ask(&[Machine::Local], now);
        let _ = updates.heard(&Machine::Local, Ok(behind), now);
        let modal = Modal::open(updates.items());
        let area = right_pane(80, 7);
        let mut buffer = Buffer::empty(area);
        let _ = modal.draw(&mut buffer, area, SingleKeyShortcuts::Enabled);
        let rendered = buffer_text(&buffer);
        assert!(rendered.contains("1 behind"), "{rendered}");
        assert!(!rendered.contains("1/1"), "{rendered}");
        assert!(rendered.contains('…'), "{rendered}");
        assert!(rendered.contains("<ENTER>"), "{rendered}");
    }

    #[test]
    fn confirm_hints_stay_readable_across_widths_and_shortcut_modes() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let modal = confirming_restart();
        for width in [80u16, 120, 200] {
            let area = right_pane(width, 24);
            for (mode, restart, idle) in [
                (Enabled, "<y>", "<i>"),
                (Alt, "<Alt y>", "<Alt i>"),
                (Disabled, "<Ctrl y>", "<Ctrl o>"),
            ] {
                let mut buffer = Buffer::empty(area);
                let _ = modal.draw(&mut buffer, area, mode);
                let rendered = buffer_text(&buffer);
                assert!(
                    rendered.contains("Restart now"),
                    "width={width} mode={mode:?}\n{rendered}"
                );
                assert!(
                    rendered.contains("When idle"),
                    "width={width} mode={mode:?}\n{rendered}"
                );
                if width >= 120 || mode == Enabled {
                    assert!(
                        rendered.contains("Cancel"),
                        "width={width} mode={mode:?}\n{rendered}"
                    );
                }
                assert!(rendered.contains(restart), "{rendered}");
                assert!(rendered.contains(idle), "{rendered}");
                assert_eq!(
                    rendered.contains("<ESC>"),
                    rendered.contains("Cancel"),
                    "{rendered}"
                );
                moonlight::assert_buffer_contrast(
                    &buffer,
                    &format!("update modal confirm width={width} mode={mode:?}"),
                );
            }
        }
    }

    #[test]
    fn tall_list_scrolls_to_keep_active_item_details_footer_and_cursor_visible() {
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let now = Instant::now();
        let local_behind = said(("0.3.0+2", "0.3.0+2"), (None, "0.3.0+2"), "0.3.0+2");
        let remote_behind = said(("0.3.0+1", "0.3.0+2"), (None, "0.3.0+2"), "0.3.0+2");
        let mut machines = vec![Machine::Local];
        for index in 1..=23 {
            machines.push(Machine::Remote(format!("host-{index:02}").parse().unwrap()));
        }
        let _ = updates.ask(machines.iter(), now);
        let _ = updates.heard(&Machine::Local, Ok(local_behind), now);
        for machine in &machines[1..] {
            let _ = updates.heard(machine, Ok(remote_behind.clone()), now);
        }

        let items = updates.items();
        assert_eq!(items.len(), 24);
        let mut modal = Modal::open(items);
        let narrow = right_pane(60, 12);
        for index in 1..=23 {
            let _ = modal.key(
                &KeyEvent::from(KeyCode::Char('j')),
                SingleKeyShortcuts::Enabled,
            );
            let mut buffer = Buffer::empty(narrow);
            let cursor = modal
                .draw(&mut buffer, narrow, SingleKeyShortcuts::Enabled)
                .expect("cursor");
            let rendered = buffer_text(&buffer);
            assert!(
                rendered.contains(&format!("{}/24", index + 1)),
                "{rendered}"
            );
            assert!(
                row_text(&buffer, cursor.position.y).contains(&format!("host-{index:02}")),
                "{rendered}"
            );
        }

        for width in [80u16, 120, 200] {
            let area = right_pane(width, 24);
            let mut buffer = Buffer::empty(area);
            let placement = modal
                .draw(&mut buffer, area, SingleKeyShortcuts::Enabled)
                .expect("cursor placement");
            let rendered = buffer_text(&buffer);
            assert!(
                rendered.contains("24 behind · 24/24"),
                "width={width}\n{rendered}"
            );
            assert!(rendered.contains("host-23"), "width={width}\n{rendered}");
            assert!(
                rendered.contains("ssh host-23 lune update"),
                "width={width}\n{rendered}"
            );
            assert!(
                rendered.contains("<ENTER>") && rendered.contains("Close"),
                "width={width}\n{rendered}"
            );
            let cursor_row = row_text(&buffer, placement.position.y);
            assert!(
                cursor_row.contains("▸") && cursor_row.contains("host-23"),
                "width={width} y={} row={cursor_row:?}\n{rendered}",
                placement.position.y
            );
            moonlight::assert_buffer_contrast(
                &buffer,
                &format!("update modal tall list width={width}"),
            );
        }
    }

    #[test]
    fn long_item_title_truncates_with_ellipsis_within_inner_width() {
        let long_host = Machine::Remote("deploy@long-build-host-01.internal".parse().unwrap());
        let mut updates = Updates::of(Some(build("0.3.0+1")));
        let now = Instant::now();
        let all_old = said(("0.14.0+1", "0.15.0+1"), (None, "0.15.0+1"), "0.15.0+1");
        let _ = updates.ask([&Machine::Local, &long_host], now);
        let _ = updates.heard(&Machine::Local, Ok(all_old.clone()), now);
        let _ = updates.heard(&long_host, Ok(all_old), now);

        let modal = Modal::open(updates.items());
        let area = right_pane(80, 24);
        let box_room = BoxRoom::of(area).unwrap();
        let inner = box_room.inner();
        let lines = modal
            .viewport(inner, box_room.room(), SingleKeyShortcuts::Enabled)
            .lines;
        let remote_line = lines
            .iter()
            .map(ToString::to_string)
            .find(|line| line.contains("deploy@long-build-host-01.internal"))
            .expect("remote item line");
        assert!(remote_line.ends_with('…'), "{remote_line:?}");
        assert!(
            unicode_width::UnicodeWidthStr::width(remote_line.as_str()) <= inner,
            "width={} > inner={inner}: {remote_line:?}",
            unicode_width::UnicodeWidthStr::width(remote_line.as_str())
        );

        let mut buffer = Buffer::empty(area);
        let _ = modal.draw(&mut buffer, area, SingleKeyShortcuts::Enabled);
        let rendered = buffer_text(&buffer);
        assert!(rendered.contains('…'), "{rendered}");
        moonlight::assert_buffer_contrast(&buffer, "update modal truncated title");
    }

    #[test]
    fn mux_updated_parse_validates_target_build_and_did_variant() {
        use luned::api::update_mux_response::Stopped;

        let stopped = MuxUpdated::parse(&UpdateMuxResponse {
            to: "0.3.0+2".to_owned(),
            did: Some(Did::Stopped(Stopped {
                from: Some("0.3.0+1".to_owned()),
                pid: 42,
            })),
        })
        .unwrap();
        assert!(stopped.was_stopped());
        assert!(stopped.said().contains("0.3.0+1 → 0.3.0+2"));

        let blank_from = MuxUpdated::parse(&UpdateMuxResponse {
            to: "0.3.0+2".to_owned(),
            did: Some(Did::Stopped(Stopped {
                from: Some("   ".to_owned()),
                pid: 42,
            })),
        })
        .unwrap();
        assert_eq!(
            blank_from,
            MuxUpdated::Stopped {
                from: None,
                to: "0.3.0+2".to_owned()
            }
        );

        let kept = MuxUpdated::parse(&UpdateMuxResponse {
            to: "0.3.0+2".to_owned(),
            did: Some(Did::Kept(())),
        })
        .unwrap();
        assert!(!kept.was_stopped());

        assert!(
            MuxUpdated::parse(&UpdateMuxResponse {
                to: "0.3.0+2".to_owned(),
                did: None,
            })
            .is_err()
        );
        assert!(
            MuxUpdated::parse(&UpdateMuxResponse {
                to: String::new(),
                did: Some(Did::Kept(())),
            })
            .is_err()
        );
    }

    #[test]
    fn local_tui_combined_update_updates_mux_before_stopping_luned_and_captures_snapshots() {
        use std::cell::RefCell;

        struct MockDaemon {
            events: Vec<&'static str>,
            live_terminals: Vec<&'static str>,
            snapshots: Vec<&'static str>,
            mux_running: Option<&'static str>,
        }

        let behind = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let plan = here("0.3.0+2", &behind).plan(Program::Luned).unwrap();
        assert!(plan.has(Program::Luned));
        assert!(plan.has(Program::Mux));
        let local = LocalUpdate::of(&plan).unwrap();

        let state = RefCell::new(MockDaemon {
            events: Vec::new(),
            live_terminals: vec!["agent-1"],
            snapshots: Vec::new(),
            mux_running: Some("0.3.0+1"),
        });

        let summary = updated_local_with(
            local,
            || {
                let mut state = state.borrow_mut();
                state.events.push("update_mux(old)");
                state.snapshots = state.live_terminals.clone();
                let from = state.mux_running.take().map(str::to_owned);
                Ok(PreUpdateMux::Updated(MuxUpdated::Stopped {
                    from,
                    to: "0.3.0+2".to_owned(),
                }))
            },
            |_| {
                let mut state = state.borrow_mut();
                state.events.push("stop_luned");
                state.live_terminals.clear();
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || {
                let mut state = state.borrow_mut();
                state.events.push("start_luned");
                Ok(())
            },
            |_| None,
            || {
                let mut state = state.borrow_mut();
                state.events.push("update_mux(new)");
                unreachable!("must not run fallback when old luned stopped mux")
            },
        )
        .unwrap();

        let state = state.into_inner();
        assert_eq!(
            state.events,
            vec!["update_mux(old)", "stop_luned", "start_luned"]
        );
        assert_eq!(state.snapshots, vec!["agent-1"]);
        assert!(summary.contains("luned 0.3.0+1 → 0.3.0+2"), "{summary}");
        assert!(summary.contains("0.3.0+1 → 0.3.0+2"), "{summary}");
        assert!(summary.contains("Terminal service updated"), "{summary}");
    }

    #[test]
    fn local_tui_combined_update_falls_back_when_old_luned_absent_or_kept() {
        use std::cell::RefCell;

        let behind = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let plan = here("0.3.0+2", &behind).plan(Program::Luned).unwrap();

        let events = RefCell::new(Vec::new());
        let summary = updated_local_with(
            LocalUpdate::of(&plan).unwrap(),
            || {
                events.borrow_mut().push("update_mux(old):absent");
                Ok(PreUpdateMux::NotRunning)
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+2 starts, as none ran".to_owned())
            },
            || {
                events.borrow_mut().push("start_luned");
                Ok(())
            },
            |_| None,
            || {
                events.borrow_mut().push("update_mux(new)");
                Ok(MuxUpdated::NoneRan {
                    to: "0.3.0+2".to_owned(),
                })
            },
        )
        .unwrap();
        assert_eq!(
            events.into_inner(),
            vec![
                "update_mux(old):absent",
                "stop_luned",
                "start_luned",
                "update_mux(new)"
            ]
        );
        assert!(summary.contains("0.3.0+2"), "{summary}");

        let events = RefCell::new(Vec::new());
        let summary = updated_local_with(
            LocalUpdate::of(&plan).unwrap(),
            || {
                events.borrow_mut().push("update_mux(old):kept");
                Ok(PreUpdateMux::Updated(MuxUpdated::Kept {
                    to: "0.3.0+1".to_owned(),
                }))
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || {
                events.borrow_mut().push("start_luned");
                Ok(())
            },
            |_| None,
            || {
                events.borrow_mut().push("update_mux(new)");
                Ok(MuxUpdated::Stopped {
                    from: Some("0.3.0+1".to_owned()),
                    to: "0.3.0+2".to_owned(),
                })
            },
        )
        .unwrap();
        assert_eq!(
            events.into_inner(),
            vec![
                "update_mux(old):kept",
                "stop_luned",
                "start_luned",
                "update_mux(new)"
            ]
        );
        assert!(summary.contains("0.3.0+1 → 0.3.0+2"), "{summary}");
    }

    #[test]
    fn restart_exec_runs_update_mux_before_update_luned_falls_back_and_aborts_on_failure() {
        use std::cell::RefCell;

        let all_old = said(
            ("0.3.0+1", "0.3.0+2"),
            (Some("0.3.0+1"), "0.3.0+2"),
            "0.3.0+2",
        );
        let plan = here("0.3.0+1", &all_old).plan(Program::Lune).unwrap();
        let restart = Restart::of(&plan, None, PathBuf::from("/work")).unwrap();
        assert!(matches!(restart.services, RestartServices::LunedAndMux(_)));

        let events = RefCell::new(Vec::new());
        let exec_called = RefCell::new(false);
        let error = restart.exec_with(
            Path::new("/work"),
            || {
                events.borrow_mut().push("update_mux(old)");
                Ok(PreUpdateMux::Updated(MuxUpdated::Stopped {
                    from: Some("0.3.0+1".to_owned()),
                    to: "0.3.0+2".to_owned(),
                }))
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || unreachable!("must not run fallback when old luned stopped mux"),
            |_, _| {
                *exec_called.borrow_mut() = true;
                events.borrow_mut().push("exec");
                io::Error::other("exec sentinel")
            },
        );
        assert_eq!(error.to_string(), "exec sentinel");
        assert!(*exec_called.borrow());
        assert_eq!(
            events.into_inner(),
            vec!["update_mux(old)", "stop_luned", "exec"]
        );

        let events = RefCell::new(Vec::new());
        let exec_called = RefCell::new(false);
        let error = restart.exec_with(
            Path::new("/work"),
            || {
                events.borrow_mut().push("update_mux(old):unimplemented");
                Ok(PreUpdateMux::Unimplemented)
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || {
                events.borrow_mut().push("update_mux(new)");
                Ok(Some(MuxUpdated::Stopped {
                    from: Some("0.3.0+1".to_owned()),
                    to: "0.3.0+2".to_owned(),
                }))
            },
            |_, _| {
                *exec_called.borrow_mut() = true;
                events.borrow_mut().push("exec");
                io::Error::other("exec sentinel")
            },
        );
        assert_eq!(error.to_string(), "exec sentinel");
        assert!(*exec_called.borrow());
        assert_eq!(
            events.into_inner(),
            vec![
                "update_mux(old):unimplemented",
                "stop_luned",
                "update_mux(new)",
                "exec"
            ]
        );

        let events = RefCell::new(Vec::new());
        let exec_called = RefCell::new(false);
        let error = restart.exec_with(
            Path::new("/work"),
            || {
                events.borrow_mut().push("update_mux(old):kept");
                Ok(PreUpdateMux::Updated(MuxUpdated::Kept {
                    to: "0.3.0+1".to_owned(),
                }))
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || {
                events.borrow_mut().push("update_mux(new)");
                Ok(Some(MuxUpdated::Stopped {
                    from: Some("0.3.0+1".to_owned()),
                    to: "0.3.0+2".to_owned(),
                }))
            },
            |_, _| {
                *exec_called.borrow_mut() = true;
                events.borrow_mut().push("exec");
                io::Error::other("exec sentinel")
            },
        );
        assert_eq!(error.to_string(), "exec sentinel");
        assert!(*exec_called.borrow());
        assert_eq!(
            events.into_inner(),
            vec![
                "update_mux(old):kept",
                "stop_luned",
                "update_mux(new)",
                "exec"
            ]
        );

        let events = RefCell::new(Vec::new());
        let exec_called = RefCell::new(false);
        let error = restart.exec_with(
            Path::new("/work"),
            || {
                events.borrow_mut().push("update_mux(old)");
                Ok(PreUpdateMux::Updated(MuxUpdated::Stopped {
                    from: Some("0.3.0+1".to_owned()),
                    to: "0.3.0+2".to_owned(),
                }))
            },
            |_| {
                events.borrow_mut().push("stop_luned:err");
                Err("luned did not end in 15s".to_owned())
            },
            || unreachable!("must not run fallback after update_luned error"),
            |_, _| {
                *exec_called.borrow_mut() = true;
                io::Error::other("exec must not be called")
            },
        );
        assert_eq!(error.to_string(), "luned did not end in 15s");
        assert!(!*exec_called.borrow());
        assert_eq!(
            events.into_inner(),
            vec!["update_mux(old)", "stop_luned:err"]
        );

        let events = RefCell::new(Vec::new());
        let exec_called = RefCell::new(false);
        let error = restart.exec_with(
            Path::new("/work"),
            || {
                events.borrow_mut().push("update_mux(old):err");
                Err("mux update refused".to_owned())
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || unreachable!("must not run fallback after update_mux error"),
            |_, _| {
                *exec_called.borrow_mut() = true;
                io::Error::other("exec must not be called")
            },
        );
        assert_eq!(error.to_string(), "mux update refused");
        assert!(!*exec_called.borrow());
        assert_eq!(events.into_inner(), vec!["update_mux(old):err"]);

        let events = RefCell::new(Vec::new());
        let exec_called = RefCell::new(false);
        let error = restart.exec_with(
            Path::new("/work"),
            || {
                events.borrow_mut().push("update_mux(old):absent");
                Ok(PreUpdateMux::NotRunning)
            },
            |_| {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || {
                events.borrow_mut().push("update_mux(new):err");
                Err("new luned failed to update mux".to_owned())
            },
            |_, _| {
                *exec_called.borrow_mut() = true;
                io::Error::other("exec must not be called")
            },
        );
        assert_eq!(error.to_string(), "new luned failed to update mux");
        assert!(!*exec_called.borrow());
        assert_eq!(
            events.into_inner(),
            vec![
                "update_mux(old):absent",
                "stop_luned",
                "update_mux(new):err"
            ]
        );
    }
}

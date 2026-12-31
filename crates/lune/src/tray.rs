use std::io;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::projects::{ProjectId, ViewId, WorktreeId};
use lune_domain::rows;
use lune_protocol::said::Said;
use luned::LocalWatch;
use luned::log::{self, Process};
use ratatui::layout::Rect;

use crate::agents::Kept;
use crate::clock::Moment;
use crate::folder_watch::System;
use crate::folds::Folds;
use crate::host::Event;
use crate::machines::{self, Machine};
use crate::news::{self, News};
use crate::peers::{self, Goes};
use crate::sidebar::Sidebar;

#[cfg(any(target_os = "macos", test))]
const UNREACHED: &str = "⊘";

const GAP: &str = "  ";

#[cfg(any(target_os = "macos", test))]
pub const ICON_PIXELS: u32 = 36;

#[cfg(any(target_os = "macos", test))]
const ICON_BYTES: usize = ICON_PIXELS as usize * ICON_PIXELS as usize * 4;

const PIXELS_MAX: u32 = 512;

const SAMPLES: u32 = 4;

const SAMPLES_TOTAL: u32 = SAMPLES * SAMPLES;

#[cfg(any(target_os = "macos", test))]
const _: () = assert!(ICON_PIXELS > 0);
#[cfg(any(target_os = "macos", test))]
const _: () = assert!(ICON_PIXELS <= PIXELS_MAX);
const _: () = assert!(PIXELS_MAX > 0);
const _: () = assert!(SAMPLES > 0);
const _: () = assert!(SAMPLES_TOTAL <= u32::MAX / 255);

const UNPOISONED: &str = "the tray aborts on a panic, so no lock is left poisoned";

const FRAMED: Rect = Rect {
    x: 0,
    y: 0,
    width: 80,
    height: 400,
};

const AGES: Duration = Duration::from_secs(30);

const OPENS_WITHIN: Duration = Duration::from_secs(15);

const AGAIN: Duration = Duration::from_millis(250);

const TRIES: u128 = OPENS_WITHIN.as_millis() / AGAIN.as_millis();

const _: () = assert!(AGAIN.as_millis() > 0);
const _: () = assert!(TRIES > 0);

static OPENING: Opening = Opening::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub on: Machine,
    pub project: ProjectId,
    pub id: WorktreeId,
    pub name: String,
    pub badge: Option<String>,
    pub flow: Option<String>,
    pub waiting: usize,
    pub needs_you: bool,
    pub folder: Option<PathBuf>,
    pub views: Vec<View>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub id: ViewId,
    pub mark: Option<String>,
    pub new: bool,
    pub label: String,
    pub age: Option<String>,
}

impl Worktree {
    fn title(&self) -> String {
        let parts = [
            self.badge.as_deref(),
            Some(&self.name),
            self.flow.as_deref(),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(GAP)
    }

    fn going(&self, view: Option<ViewId>) -> Pick {
        Pick::Go {
            going: Goes {
                on: self.on.clone(),
                project: self.project,
                worktree: self.id,
                view,
            },
            opens: self.folder.clone(),
            need: None,
        }
    }
}

impl View {
    fn title(&self) -> String {
        let new = if self.new { "• " } else { "" };
        let mark = self
            .mark
            .as_deref()
            .map_or_else(String::new, |mark| format!("{mark} "));
        let age = self
            .age
            .as_deref()
            .map_or_else(String::new, |age| format!(" · {age}"));
        format!("{new}{mark}{}{age}", self.label)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Quiet,
    Waiting(NonZeroUsize),
    Lost,
}

impl Badge {
    #[cfg(any(not(target_os = "macos"), test))]
    #[must_use]
    pub const fn needs_attention(self) -> bool {
        !matches!(self, Badge::Quiet)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Orchestrator {
    pub on: Machine,
    pub project: ProjectId,
    pub worktree: WorktreeId,
    pub view: View,
    pub waiting: bool,
    pub folder: Option<PathBuf>,
}

impl Orchestrator {
    fn going(&self) -> Pick {
        Pick::Go {
            going: Goes {
                on: self.on.clone(),
                project: self.project,
                worktree: self.worktree,
                view: Some(self.view.id),
            },
            opens: self.folder.clone(),
            need: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Orchestrator(Orchestrator),
    Worktree(Worktree),
}

impl Item {
    #[must_use]
    pub fn waiting(&self) -> usize {
        match self {
            Item::Orchestrator(orchestrator) => usize::from(orchestrator.waiting),
            Item::Worktree(worktree) => worktree.waiting,
        }
    }

    #[must_use]
    pub fn needs_you(&self) -> bool {
        match self {
            Item::Orchestrator(orchestrator) => orchestrator.waiting,
            Item::Worktree(worktree) => worktree.needs_you,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn worktree(&self) -> Option<&Worktree> {
        match self {
            Item::Worktree(worktree) => Some(worktree),
            Item::Orchestrator(_) => None,
        }
    }

    #[must_use]
    pub fn worktree_mut(&mut self) -> Option<&mut Worktree> {
        match self {
            Item::Worktree(worktree) => Some(worktree),
            Item::Orchestrator(_) => None,
        }
    }

    fn entry(&self, enabled: bool) -> Entry {
        match self {
            Item::Orchestrator(orchestrator) => {
                if enabled {
                    Entry::Pick(orchestrator.view.title(), orchestrator.going())
                } else {
                    Entry::Line(orchestrator.view.title())
                }
            }
            Item::Worktree(worktree) => submenu(worktree, enabled),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    on: Machine,
    id: NonZeroU32,
    title: String,
    orchestrator: Option<NeedView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NeedView {
    project: ProjectId,
    worktree: WorktreeId,
    view: ViewId,
    folder: Option<PathBuf>,
}

impl Ask {
    fn entry(&self) -> Entry {
        let mut entries = Vec::with_capacity(2);
        if let Some(view) = &self.orchestrator {
            let go = Pick::Go {
                going: Goes {
                    on: self.on.clone(),
                    project: view.project,
                    worktree: view.worktree,
                    view: Some(view.view),
                },
                opens: view.folder.clone(),
                need: Some(self.id),
            };
            entries.push(SubEntry::Pick("Go to orchestrator".to_owned(), go));
        }
        entries.push(SubEntry::Pick(
            "Mark done".to_owned(),
            Pick::Done {
                on: self.on.clone(),
                id: self.id,
            },
        ));
        Entry::Sub(self.title.clone(), entries)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Reaching,
    Reached { items: Vec<Item>, asks: Vec<Ask> },
    Lost { why: String, items: Vec<Item> },
}

fn waiting_in(items: &[Item]) -> usize {
    items.iter().map(Item::waiting).sum()
}

fn waiting_on(items: &[Item], asks: &[Ask]) -> usize {
    waiting_in(items) + asks.len()
}

#[must_use]
pub fn asks_of(host: &luned::api::Host) -> Vec<Ask> {
    let mut asks = asks_on(&Machine::Local, &host.needs, host.projects.as_ref());
    let remotes = &host.remotes[..host.remotes.len().min(luned::HOSTS_MAX)];
    for (remote, destination) in remotes.iter().zip(machines::named_once(remotes)) {
        if let Some(luned::api::remote::Reached::Host(far)) = &remote.reached
            && let Some(destination) = destination
        {
            let on = Machine::Remote(destination);
            asks.extend(asks_on(&on, &far.needs, far.projects.as_ref()));
        }
    }
    assert!(asks.len() <= (1 + remotes.len()) * luned::needs::OPEN_MAX);
    asks
}

fn asks_on(
    on: &Machine,
    needs: &[luned::api::Need],
    projects: Option<&luned::api::Projects>,
) -> Vec<Ask> {
    if needs.is_empty() {
        return Vec::new();
    }
    let projects = match projects.and_then(|listed| listed.held.as_ref()) {
        Some(luned::api::projects::Held::Kept(kept)) => rows::listed(&kept.projects)
            .unwrap_or_else(|why| {
                log::say(&format!("tray cannot locate orchestrators: {why}"));
                rows::Listed::default()
            }),
        Some(luned::api::projects::Held::Unkept(_)) | None => rows::Listed::default(),
    };
    lune_protocol::needs::open(needs)
        .map(|(id, need)| {
            let machine = on
                .destination()
                .map_or_else(String::new, |name| format!("{name}: "));
            let said = format!(
                "{machine}{} needs you: {} — do: {}",
                need.project, need.what, need.action
            );
            let title = said
                .chars()
                .map(|character| {
                    if character.is_control() {
                        ' '
                    } else {
                        character
                    }
                })
                .collect();
            let orchestrator = crate::projected::orchestrator(projects.projects(), &need.project)
                .map(|(project, worktree, view)| NeedView {
                    project: project.id(),
                    worktree: worktree.id(),
                    view,
                    folder: matches!(on, Machine::Local)
                        .then(|| PathBuf::from(worktree.folder().as_str())),
                });
            Ask {
                on: on.clone(),
                id,
                title,
                orchestrator,
            }
        })
        .collect()
}

impl Shown {
    #[must_use]
    pub const fn reaching() -> Shown {
        Shown::Reaching
    }

    #[must_use]
    pub fn badge(&self) -> Badge {
        match self {
            Shown::Reaching => Badge::Quiet,
            Shown::Lost { .. } => Badge::Lost,
            Shown::Reached { items, asks } => {
                NonZeroUsize::new(waiting_on(items, asks)).map_or(Badge::Quiet, Badge::Waiting)
            }
        }
    }

    #[cfg(any(target_os = "macos", test))]
    #[must_use]
    pub fn title(&self) -> Option<String> {
        match self.badge() {
            Badge::Lost => Some(UNREACHED.to_owned()),
            Badge::Quiet => None,
            Badge::Waiting(waiting) => Some(waiting.to_string()),
        }
    }

    #[cfg(any(target_os = "macos", test))]
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        self.entries_with_error(None)
    }

    #[must_use]
    pub fn entries_with_error(&self, error: Option<&Said>) -> Vec<Entry> {
        let mut entries = Vec::new();
        if let Some(message) = error {
            entries.push(Entry::Line(format!("Error: {message}")));
            entries.push(Entry::Pick("Clear error".to_owned(), Pick::ClearError));
            entries.push(Entry::Gap);
        }
        let (items, enabled) = match self {
            Shown::Reaching => {
                entries.push(Entry::Line("Reaching luned…".to_owned()));
                entries.push(Entry::Gap);
                entries.push(Entry::Pick("Quit the tray".to_owned(), Pick::Quit));
                return entries;
            }
            Shown::Lost { why, items } => {
                entries.push(Entry::Line(format!("luned is not reached: {why}")));
                entries.push(Entry::Pick("Retry connection".to_owned(), Pick::Retry));
                if !items.is_empty() {
                    entries.push(Entry::Gap);
                }
                (items.as_slice(), false)
            }
            Shown::Reached { items, asks } => {
                entries.extend(asks.iter().map(Ask::entry));
                if !asks.is_empty() {
                    entries.push(Entry::Gap);
                }
                if items.is_empty() {
                    entries.push(Entry::Line("No worktree is open".to_owned()));
                }
                (items.as_slice(), true)
            }
        };
        let (first, rest): (Vec<_>, Vec<_>) = items.iter().partition(|item| item.needs_you());
        entries.extend(first.iter().map(|item| item.entry(enabled)));
        if !first.is_empty() && !rest.is_empty() {
            entries.push(Entry::Gap);
        }
        entries.extend(rest.iter().map(|item| item.entry(enabled)));
        entries.push(Entry::Gap);
        entries.push(Entry::Pick("Quit the tray".to_owned(), Pick::Quit));
        entries
    }
}

fn submenu(worktree: &Worktree, enabled: bool) -> Entry {
    if !enabled {
        let mut entries = vec![DisabledSubEntry::Line(format!("Go to {}", worktree.name))];
        if !worktree.views.is_empty() {
            entries.push(DisabledSubEntry::Gap);
        }
        entries.extend(
            worktree
                .views
                .iter()
                .map(|view| DisabledSubEntry::Line(view.title())),
        );
        return Entry::DisabledSub(worktree.title(), entries);
    }
    let mut entries = vec![SubEntry::Pick(
        format!("Go to {}", worktree.name),
        worktree.going(None),
    )];
    if !worktree.views.is_empty() {
        entries.push(SubEntry::Gap);
    }
    entries.extend(
        worktree
            .views
            .iter()
            .map(|view| SubEntry::Pick(view.title(), worktree.going(Some(view.id)))),
    );
    Entry::Sub(worktree.title(), entries)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Line(String),
    Pick(String, Pick),
    Sub(String, Vec<SubEntry>),
    DisabledSub(String, Vec<DisabledSubEntry>),
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubEntry {
    Pick(String, Pick),
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisabledSubEntry {
    Line(String),
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Go {
        going: Goes,
        opens: Option<PathBuf>,
        need: Option<NonZeroU32>,
    },
    Done {
        on: Machine,
        id: NonZeroU32,
    },
    Retry,
    ClearError,
    Quit,
}

#[cfg(any(target_os = "macos", test))]
impl Pick {
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Pick::Go { going, need, .. } => {
                let route = going.said();
                let route = route.trim_end();
                match need {
                    Some(id) => format!("need:{id}:{route}"),
                    None => route.to_owned(),
                }
            }
            Pick::Done { on, id } => match on {
                Machine::Local => format!("done:local:{id}"),
                Machine::Remote(destination) => format!("done:remote:{destination}:{id}"),
            },
            Pick::Retry => "retry".to_owned(),
            Pick::ClearError => "clear-error".to_owned(),
            Pick::Quit => "quit".to_owned(),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub struct Latest<T> {
    waiting: Mutex<Option<T>>,
}

#[cfg(any(target_os = "macos", test))]
#[must_use]
pub struct Due(());

#[cfg(any(target_os = "macos", test))]
impl<T> Latest<T> {
    #[must_use]
    pub const fn new() -> Self {
        Latest {
            waiting: Mutex::new(None),
        }
    }

    pub fn put(&self, value: T) -> Option<Due> {
        let replaced = self.waiting.lock().expect(UNPOISONED).replace(value);
        replaced.is_none().then_some(Due(()))
    }

    #[must_use]
    pub fn take(&self, Due(()): Due) -> T {
        let taken = self.waiting.lock().expect(UNPOISONED).take();
        taken.expect("only a put that found nothing waiting makes a Due")
    }
}

pub struct Opening {
    going: Mutex<Option<Goes>>,
}

pub enum Told<'a> {
    Went,
    Redirected,
    Opens(Opener<'a>),
}

#[must_use]
pub struct Opener<'a> {
    opening: &'a Opening,
}

pub enum Polled<'a> {
    Told,
    Waiting(Opener<'a>),
}

impl Opening {
    #[must_use]
    pub const fn new() -> Self {
        Opening {
            going: Mutex::new(None),
        }
    }

    pub fn tell(&self, folder: &Path, going: Goes) -> io::Result<Told<'_>> {
        let mut slot = self.going.lock().expect(UNPOISONED);
        if slot.is_some() {
            *slot = Some(going);
            return Ok(Told::Redirected);
        }
        match peers::go(folder, &going) {
            Err(error) if nobody_listens(&error) => {
                *slot = Some(going);
                Ok(Told::Opens(Opener { opening: self }))
            }
            told => told.map(|()| Told::Went),
        }
    }
}

impl<'a> Opener<'a> {
    pub fn poll(self, folder: &Path) -> io::Result<Polled<'a>> {
        let opening = self.opening;
        let mut slot = opening.going.lock().expect(UNPOISONED);
        let going = slot
            .as_ref()
            .expect("an opener's slot holds where its lune goes until it ends");
        let told = match peers::go(folder, going) {
            Err(error) if nobody_listens(&error) => return Ok(Polled::Waiting(self)),
            told => told,
        };
        slot.take();
        drop(slot);
        std::mem::forget(self);
        told.map(|()| Polled::Told)
    }
}

impl Drop for Opener<'_> {
    fn drop(&mut self) {
        self.opening.going.lock().expect(UNPOISONED).take();
    }
}

fn nobody_listens(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

fn start_logging() {
    if let Err(why) = log::start(Process::Lune) {
        eprintln!("lune: the tray keeps no log: {why}");
    }
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        log::panicked(panic);
        report(panic);
        std::process::abort();
    }));
}

enum Link {
    Reaching,
    Reached,
    Lost(String),
}

type Feedback = Arc<dyn Fn(Option<Said>) + Send + Sync>;

fn sanitize_error(message: &str) -> Option<Said> {
    let cleaned: String = message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    Said::new(cleaned.trim().to_owned())
}

fn report_error(feedback: &Feedback, message: &str) {
    log::say(&format!("tray error: {message}"));
    let sanitized = sanitize_error(message);
    let notice = sanitized.as_deref().unwrap_or(message);
    feedback(sanitized.clone());
    crate::desktop::notify_tray_error("lune tray", notice);
}

struct Launched {
    child: Option<Child>,
    name: String,
}

impl Launched {
    fn from_spec(
        spec: &crate::terminal::LaunchSpec,
        configure: impl FnOnce(&mut Command),
    ) -> Result<Self, String> {
        let mut command = Command::new(&spec.program);
        configure(&mut command);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        for (key, value) in &spec.env {
            command.env(key, value);
        }
        for key in &spec.env_remove {
            command.env_remove(key);
        }
        command.args(&spec.args);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = luned::program::spawn(&mut command).map_err(|error| {
            format!(
                "could not launch {}: {error}; check [tray].terminal in config.toml",
                spec.display_name
            )
        })?;
        Ok(Self {
            child: Some(child),
            name: spec.display_name.clone(),
        })
    }

    fn check_startup(&mut self) -> Result<(), String> {
        let Some(child) = self.child.as_mut() else {
            return Ok(());
        };
        match child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) if status.success() => {
                self.child = None;
                Ok(())
            }
            Ok(Some(status)) => {
                self.child = None;
                Err(format!(
                    "{} exited with {status}; check [tray].terminal in config.toml",
                    self.name
                ))
            }
            Err(error) => {
                self.child = None;
                Err(format!("could not wait for {}: {error}", self.name))
            }
        }
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let name = self.name.clone();
            thread::spawn(move || match child.wait() {
                Ok(status) if status.success() => {}
                Ok(status) => log::say(&format!("the tray's {name} exited with {status}")),
                Err(error) => log::say(&format!("the tray could not wait for {name}: {error}")),
            });
        }
    }
}

fn watch(
    folder: PathBuf,
    reconnect: crate::watch::Reconnect,
    mut tell: impl FnMut(Shown) + Send + 'static,
) {
    let (events, heard) = crate::host::events();
    let watch_guard = crate::watch::start_with_reconnect(
        folder.clone(),
        events.to_loop(),
        LocalWatch::Stays,
        reconnect,
    );
    thread::spawn(move || {
        let _watch = watch_guard;
        let news = News::within(&folder);
        let news_watched = news::watch(&System::native(), &news, events.to_loop());
        if let Err(why) = &news_watched {
            log::say(&format!("the tray watches no news: {why}"));
        }
        let this = machines::local_name();
        let mut sidebar = Sidebar::new(
            Folds::default(),
            news,
            Kept::default(),
            this,
            FRAMED,
            Moment::now(),
        );
        let mut link = Link::Reaching;
        let mut asks: Vec<Ask> = Vec::new();
        let mut told: Option<Shown> = None;
        loop {
            let now = Moment::now();
            let wait = sidebar
                .due(now)
                .map_or(AGES, |due| due.saturating_duration_since(now.steady))
                .min(AGES);
            match heard.recv_timeout(wait) {
                Ok(Event::Daemon(Ok(host))) => {
                    asks = asks_of(&host);
                    sidebar.heard(host, SystemTime::now());
                    link = Link::Reached;
                }
                Ok(Event::Daemon(Err(why))) => {
                    let _ = sidebar.lost(why.clone());
                    link = Link::Lost(why);
                }
                Ok(Event::News(update)) => {
                    let _ = sidebar.reread(*update, SystemTime::now());
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    let _ = sidebar.ticked(Moment::now(), false);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    unreachable!("the watch of luned holds a sender for as long as it runs")
                }
            }
            let shown = match &link {
                Link::Reaching => Shown::Reaching,
                Link::Reached => Shown::Reached {
                    items: sidebar.tray(SystemTime::now()),
                    asks: asks.clone(),
                },
                Link::Lost(why) => Shown::Lost {
                    why: why.clone(),
                    items: sidebar.tray(SystemTime::now()),
                },
            };
            if told.as_ref() != Some(&shown) {
                tell(shown.clone());
                told = Some(shown);
            }
        }
    });
}

fn go(
    folder: PathBuf,
    going: Goes,
    opens: Option<PathBuf>,
    activate: fn() -> Result<(), String>,
    launch: fn(Option<&Path>) -> Result<Launched, String>,
    feedback: Feedback,
) {
    let slot = match crate::jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => {
            report_error(
                &feedback,
                &format!("the tray is busy: {busy}; try clicking again in a moment"),
            );
            return;
        }
    };
    slot.run(move || match OPENING.tell(&folder, going) {
        Ok(Told::Went) => match activate() {
            Ok(()) => feedback(None),
            Err(why) => report_error(&feedback, &why),
        },
        Ok(Told::Redirected) => feedback(None),
        Ok(Told::Opens(opener)) => match opened(&folder, opens.as_deref(), opener, launch) {
            Ok(()) => feedback(None),
            Err(why) => report_error(&feedback, &why),
        },
        Err(error) => report_error(&feedback, &format!("could not reach open lune: {error}")),
    });
}

fn mark_done(folder: PathBuf, on: Machine, id: NonZeroU32, feedback: Feedback) {
    let slot = match crate::jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => {
            report_error(
                &feedback,
                &format!("the tray is busy: {busy}; try clicking again in a moment"),
            );
            return;
        }
    };
    slot.run(move || {
        let result = crate::reach::Luned::at(&folder, &on, crate::reach::ANSWER)
            .and_then(|mut luned| luned.need_done(id));
        match result {
            Ok(()) => feedback(None),
            Err(why) => report_error(&feedback, &format!("could not mark need {id} done: {why}")),
        }
    });
}

fn opened(
    folder: &Path,
    opens: Option<&Path>,
    mut opener: Opener<'static>,
    launch: fn(Option<&Path>) -> Result<Launched, String>,
) -> Result<(), String> {
    let mut launched = launch(opens)?;
    launched.check_startup()?;
    for _ in 0..TRIES {
        thread::sleep(AGAIN);
        launched.check_startup()?;
        let polled = opener
            .poll(folder)
            .map_err(|error| format!("the opened lune is not told: {error}"))?;
        match polled {
            Polled::Told => return Ok(()),
            Polled::Waiting(waiting) => opener = waiting,
        }
    }
    launched.check_startup()?;
    Err(format!(
        "lune did not listen within {}s after launch; check [tray].terminal in config.toml",
        OPENS_WITHIN.as_secs()
    ))
}

fn alpha_from_samples(lit_samples: u32) -> u8 {
    assert!(
        lit_samples <= SAMPLES_TOTAL,
        "lit samples cannot exceed total samples per pixel"
    );
    u8::try_from(lit_samples * 255 / SAMPLES_TOTAL)
        .expect("a pixel lit by every sample has an alpha of 255")
}

fn moon_mask(pixels: u32) -> Vec<u8> {
    assert!(pixels > 0, "a moon has positive size");
    assert!(pixels <= PIXELS_MAX, "a moon stays within the pixel bound");
    let side = f64::from(pixels);
    let (radius, centre) = (side * 0.42, side * 0.5);
    let bite = (radius * 0.82, centre + radius * 0.5, centre - radius * 0.32);
    let inside = |x: f64, y: f64, (circle_radius, center_x, center_y): (f64, f64, f64)| {
        (x - center_x).powi(2) + (y - center_y).powi(2) <= circle_radius * circle_radius
    };
    let samples_per_axis = f64::from(SAMPLES);
    let side_usize = usize::try_from(pixels).expect("bounded pixels fits usize");
    let pixels_count = side_usize
        .checked_mul(side_usize)
        .expect("bounded pixel count fits usize");
    let mut mask = Vec::with_capacity(pixels_count);
    for row in 0..pixels {
        for column in 0..pixels {
            let mut lit_samples = 0_u32;
            for sample_y in 0..SAMPLES {
                for sample_x in 0..SAMPLES {
                    let x = f64::from(column) + (f64::from(sample_x) + 0.5) / samples_per_axis;
                    let y = f64::from(row) + (f64::from(sample_y) + 0.5) / samples_per_axis;
                    let lit_here = inside(x, y, (radius, centre, centre)) && !inside(x, y, bite);
                    lit_samples += u32::from(lit_here);
                }
            }
            mask.push(alpha_from_samples(lit_samples));
        }
    }
    assert_eq!(mask.len(), pixels_count, "one alpha byte a pixel");
    mask
}

#[cfg(any(target_os = "macos", test))]
#[must_use]
pub fn moon() -> Vec<u8> {
    let mut rgba = Vec::with_capacity(ICON_BYTES);
    for alpha in moon_mask(ICON_PIXELS) {
        rgba.extend([0, 0, 0, alpha]);
    }
    assert_eq!(rgba.len(), ICON_BYTES, "four bytes a pixel");
    rgba
}

#[cfg(any(not(target_os = "macos"), test))]
mod pixmap {
    use std::num::{NonZeroU32, NonZeroUsize};
    use std::sync::LazyLock;

    use lune_protocol::moonlight::{self, Rgb};

    use super::{Badge, PIXELS_MAX, SAMPLES, alpha_from_samples, moon_mask};

    pub const HEIGHT: u32 = 20;

    pub const MOON_COLOUR: Rgb = moonlight::ACCENT;
    pub const WAITING_COLOUR: Rgb = moonlight::YELLOW;
    pub const UNREACHED_COLOUR: Rgb = moonlight::RED;

    const WIDTH_MAX: u32 = 512;
    const BADGE_GLYPHS_MAX: usize = 20;
    const BADGE_GAP_PX: f64 = 2.0;
    const BADGE_TAIL_PX: f64 = 2.0;
    const GLYPH_TOP_PX: f64 = 4.4;
    const GLYPH_BOTTOM_PX: f64 = 15.6;
    const GLYPH_HEIGHT_PX: f64 = GLYPH_BOTTOM_PX - GLYPH_TOP_PX;
    const GLYPH_MID_PX: f64 = f64::midpoint(GLYPH_TOP_PX, GLYPH_BOTTOM_PX);
    const DIGIT_WIDTH_PX: f64 = 6.6;
    const ONE_WIDTH_PX: f64 = 5.0;
    const DIGIT_SPACING_PX: f64 = 3.2;
    const LOST_WIDTH_PX: f64 = 10.0;
    const STROKE_RADIUS_PX: f64 = 0.85;

    const _: () = assert!(HEIGHT > 0);
    const _: () = assert!(HEIGHT <= PIXELS_MAX);
    const _: () = assert!(WIDTH_MAX >= HEIGHT);
    const _: () = assert!(WIDTH_MAX <= i32::MAX as u32);
    const _: () = assert!(BADGE_GLYPHS_MAX > 0);
    const _: () = assert!((usize::MAX.ilog10() as usize) < BADGE_GLYPHS_MAX);
    const _: () = assert!(GLYPH_BOTTOM_PX > GLYPH_TOP_PX);
    const _: () = assert!(STROKE_RADIUS_PX > 0.0);
    const _: () = assert!(BADGE_GAP_PX > STROKE_RADIUS_PX);
    const _: () = assert!(BADGE_TAIL_PX > STROKE_RADIUS_PX);

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Pixmap {
        width: NonZeroU32,
        height: NonZeroU32,
        argb32: Vec<u8>,
    }

    impl Pixmap {
        #[cfg(test)]
        #[must_use]
        pub const fn width(&self) -> u32 {
            self.width.get()
        }

        #[cfg(test)]
        #[must_use]
        pub const fn height(&self) -> u32 {
            self.height.get()
        }

        #[cfg(test)]
        #[must_use]
        pub fn argb32(&self) -> &[u8] {
            &self.argb32
        }

        #[cfg(not(target_os = "macos"))]
        #[must_use]
        pub fn into_icon(self) -> ksni::Icon {
            ksni::Icon {
                width: i32::try_from(self.width.get()).expect("WIDTH_MAX fits i32"),
                height: i32::try_from(self.height.get()).expect("HEIGHT fits i32"),
                data: self.argb32,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Digit {
        Zero,
        One,
        Two,
        Three,
        Four,
        Five,
        Six,
        Seven,
        Eight,
        Nine,
    }

    const DIGITS: [Digit; 10] = [
        Digit::Zero,
        Digit::One,
        Digit::Two,
        Digit::Three,
        Digit::Four,
        Digit::Five,
        Digit::Six,
        Digit::Seven,
        Digit::Eight,
        Digit::Nine,
    ];

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Glyph {
        Digit(Digit),
        Lost,
    }

    enum BadgeStrip {
        Lost,
        Waiting {
            digits: [Digit; BADGE_GLYPHS_MAX],
            len: NonZeroUsize,
        },
    }

    impl BadgeStrip {
        fn of(badge: Badge) -> Option<Self> {
            match badge {
                Badge::Quiet => None,
                Badge::Lost => Some(Self::Lost),
                Badge::Waiting(count) => {
                    let mut digits = [Digit::Zero; BADGE_GLYPHS_MAX];
                    let mut remaining = count.get();
                    let mut len = 0_usize;
                    for slot in &mut digits {
                        *slot = DIGITS[remaining % 10];
                        len += 1;
                        remaining /= 10;
                        if remaining == 0 {
                            break;
                        }
                    }
                    assert_eq!(remaining, 0, "waiting count fits within BADGE_GLYPHS_MAX");
                    let len = NonZeroUsize::new(len)
                        .expect("NonZeroUsize yields at least one decimal digit");
                    digits[..len.get()].reverse();
                    Some(Self::Waiting { digits, len })
                }
            }
        }

        const fn colour(&self) -> Rgb {
            match self {
                Self::Lost => UNREACHED_COLOUR,
                Self::Waiting { .. } => WAITING_COLOUR,
            }
        }

        fn advance(&self) -> f64 {
            match self {
                Self::Lost => glyph_width(Glyph::Lost),
                Self::Waiting { digits, len } => digits[..len.get()]
                    .iter()
                    .enumerate()
                    .map(|(index, &digit)| {
                        let gap = if index == 0 { 0.0 } else { DIGIT_SPACING_PX };
                        gap + glyph_width(Glyph::Digit(digit))
                    })
                    .sum(),
            }
        }

        fn draw(&self, width: u32, argb32: &mut [u8]) {
            let colour = self.colour();
            let mut cursor_x = f64::from(HEIGHT) + BADGE_GAP_PX;
            match self {
                Self::Lost => {
                    let _ = rasterize_glyph(Glyph::Lost, cursor_x, colour, width, argb32);
                }
                Self::Waiting { digits, len } => {
                    for &digit in &digits[..len.get()] {
                        let advance =
                            rasterize_glyph(Glyph::Digit(digit), cursor_x, colour, width, argb32);
                        cursor_x += advance + DIGIT_SPACING_PX;
                    }
                }
            }
        }
    }

    fn cached_moon_mask() -> &'static [u8] {
        static MASK: LazyLock<Vec<u8>> = LazyLock::new(|| moon_mask(HEIGHT));
        let mask = MASK.as_slice();
        assert_eq!(mask.len(), HEIGHT as usize * HEIGHT as usize);
        mask
    }

    fn put_pixel(argb32: &mut [u8], width: u32, x: u32, y: u32, alpha: u8, colour: Rgb) {
        assert!(x < width, "pixel x must stay within pixmap width");
        assert!(y < HEIGHT, "pixel y must stay within pixmap height");
        let offset = (y as usize * width as usize + x as usize) * 4;
        if alpha > argb32[offset] {
            argb32[offset] = alpha;
            argb32[offset + 1] = colour.red;
            argb32[offset + 2] = colour.green;
            argb32[offset + 3] = colour.blue;
        }
    }

    fn rasterize_glyph(
        glyph: Glyph,
        cursor_x: f64,
        colour: Rgb,
        width: u32,
        argb32: &mut [u8],
    ) -> f64 {
        let advance = glyph_width(glyph);
        let x_start = ((cursor_x - STROKE_RADIUS_PX - 1.0)
            .floor()
            .max(f64::from(HEIGHT))) as u32;
        let x_end = ((cursor_x + advance + STROKE_RADIUS_PX + 1.0)
            .ceil()
            .min(f64::from(width))) as u32;
        assert!(x_start >= HEIGHT, "badge glyph must not overlap the moon");
        assert!(x_start < x_end, "badge glyph must span at least one column");
        assert!(x_end <= width, "badge glyph must stay within pixmap width");

        let samples_per_axis = f64::from(SAMPLES);
        for row in 0..HEIGHT {
            for column in x_start..x_end {
                let mut lit_samples = 0_u32;
                for sample_y in 0..SAMPLES {
                    for sample_x in 0..SAMPLES {
                        let x = f64::from(column) + (f64::from(sample_x) + 0.5) / samples_per_axis
                            - cursor_x;
                        let y = f64::from(row) + (f64::from(sample_y) + 0.5) / samples_per_axis;
                        if glyph_distance(glyph, x, y) <= STROKE_RADIUS_PX {
                            lit_samples += 1;
                        }
                    }
                }
                if lit_samples > 0 {
                    put_pixel(
                        argb32,
                        width,
                        column,
                        row,
                        alpha_from_samples(lit_samples),
                        colour,
                    );
                }
            }
        }
        advance
    }

    #[must_use]
    pub fn render(badge: Badge) -> Pixmap {
        let mask = cached_moon_mask();
        let strip = BadgeStrip::of(badge);
        let width = strip.as_ref().map_or(HEIGHT, |strip| {
            (f64::from(HEIGHT) + BADGE_GAP_PX + strip.advance() + BADGE_TAIL_PX).ceil() as u32
        });
        assert!(width >= HEIGHT);
        assert!(width <= WIDTH_MAX);

        let mut argb32 = vec![0_u8; width as usize * HEIGHT as usize * 4];
        for row in 0..HEIGHT {
            for column in 0..HEIGHT {
                let alpha = mask[(row * HEIGHT + column) as usize];
                if alpha > 0 {
                    put_pixel(&mut argb32, width, column, row, alpha, MOON_COLOUR);
                }
            }
        }

        if let Some(strip) = strip {
            strip.draw(width, &mut argb32);
        }

        assert_eq!(
            argb32.len(),
            width as usize * HEIGHT as usize * 4,
            "four bytes a pixel"
        );
        Pixmap {
            width: NonZeroU32::new(width).expect("width >= HEIGHT > 0"),
            height: const { NonZeroU32::new(HEIGHT).expect("HEIGHT > 0") },
            argb32,
        }
    }

    fn glyph_width(glyph: Glyph) -> f64 {
        let width = match glyph {
            Glyph::Digit(Digit::One) => ONE_WIDTH_PX,
            Glyph::Digit(_) => DIGIT_WIDTH_PX,
            Glyph::Lost => LOST_WIDTH_PX,
        };
        assert!(width > 0.0);
        width
    }

    fn glyph_distance(glyph: Glyph, x: f64, y: f64) -> f64 {
        assert!(x.is_finite());
        assert!(y.is_finite());
        let width = DIGIT_WIDTH_PX;
        let center_x = width * 0.5;
        let top = GLYPH_TOP_PX;
        let bottom = GLYPH_BOTTOM_PX;
        let distance = match glyph {
            Glyph::Digit(Digit::Zero) => {
                let radius = center_x;
                arc_distance(x, y, center_x, top + radius, radius, 180.0, 360.0)
                    .min(arc_distance(
                        x,
                        y,
                        center_x,
                        bottom - radius,
                        radius,
                        0.0,
                        180.0,
                    ))
                    .min(segment_distance(
                        x,
                        y,
                        0.0,
                        top + radius,
                        0.0,
                        bottom - radius,
                    ))
                    .min(segment_distance(
                        x,
                        y,
                        width,
                        top + radius,
                        width,
                        bottom - radius,
                    ))
            }
            Glyph::Digit(Digit::One) => {
                let stem = ONE_WIDTH_PX * 0.55;
                segment_distance(x, y, stem, top, stem, bottom)
                    .min(segment_distance(x, y, stem, top, stem - 2.3, top + 2.2))
                    .min(segment_distance(
                        x,
                        y,
                        stem - 2.2,
                        bottom,
                        stem + 2.1,
                        bottom,
                    ))
            }
            Glyph::Digit(Digit::Two) => {
                let radius = 3.2;
                let center_y = top + radius;
                let end_radians = 28.0_f64.to_radians();
                let end_x = center_x + radius * end_radians.cos();
                let end_y = center_y + radius * end_radians.sin();
                arc_distance(x, y, center_x, center_y, radius, 195.0, 388.0)
                    .min(segment_distance(x, y, end_x, end_y, 0.1, bottom))
                    .min(segment_distance(x, y, 0.1, bottom, width, bottom))
            }
            Glyph::Digit(Digit::Three) => {
                let radius_top = 2.65;
                let radius_bottom = 2.95;
                let mid = top + radius_top * 2.0;
                arc_distance(x, y, center_x, top + radius_top, radius_top, 205.0, 450.0)
                    .min(arc_distance(
                        x,
                        y,
                        center_x,
                        bottom - radius_bottom,
                        radius_bottom,
                        270.0,
                        515.0,
                    ))
                    .min(segment_distance(x, y, center_x - 0.9, mid, center_x, mid))
            }
            Glyph::Digit(Digit::Four) => {
                let stem = width * 0.72;
                let bar = top + GLYPH_HEIGHT_PX * 0.66;
                segment_distance(x, y, stem, top, stem, bottom)
                    .min(segment_distance(x, y, stem, top, 0.0, bar))
                    .min(segment_distance(x, y, 0.0, bar, width, bar))
            }
            Glyph::Digit(Digit::Five) => {
                let radius = 3.25;
                let center_y = bottom - radius;
                let start_radians = 225.0_f64.to_radians();
                let start_x = center_x + radius * start_radians.cos();
                let start_y = center_y + radius * start_radians.sin();
                segment_distance(x, y, 0.6, top, width - 0.2, top)
                    .min(segment_distance(x, y, 0.6, top, start_x, start_y))
                    .min(arc_distance(x, y, center_x, center_y, radius, 225.0, 515.0))
            }
            Glyph::Digit(Digit::Six) => six_distance(x, y),
            Glyph::Digit(Digit::Seven) => segment_distance(x, y, 0.0, top, width, top)
                .min(segment_distance(x, y, width, top, width * 0.30, bottom)),
            Glyph::Digit(Digit::Eight) => {
                let radius_top = 2.6;
                let radius_bottom = 3.0;
                arc_distance(x, y, center_x, top + radius_top, radius_top, 0.0, 360.0).min(
                    arc_distance(
                        x,
                        y,
                        center_x,
                        bottom - radius_bottom,
                        radius_bottom,
                        0.0,
                        360.0,
                    ),
                )
            }
            Glyph::Digit(Digit::Nine) => six_distance(width - x, top + bottom - y),
            Glyph::Lost => {
                let lost_center_x = LOST_WIDTH_PX * 0.5;
                let radius = 4.8;
                let slash = radius * std::f64::consts::FRAC_1_SQRT_2;
                arc_distance(x, y, lost_center_x, GLYPH_MID_PX, radius, 0.0, 360.0).min(
                    segment_distance(
                        x,
                        y,
                        lost_center_x + slash,
                        GLYPH_MID_PX - slash,
                        lost_center_x - slash,
                        GLYPH_MID_PX + slash,
                    ),
                )
            }
        };
        assert!(distance >= 0.0);
        distance
    }

    fn six_distance(x: f64, y: f64) -> f64 {
        assert!(x.is_finite());
        assert!(y.is_finite());
        let center_x = DIGIT_WIDTH_PX * 0.5;
        let radius = 3.15;
        let center_y = GLYPH_BOTTOM_PX - radius;
        let sweep = 8.1;
        arc_distance(x, y, center_x, center_y, radius, 0.0, 360.0).min(arc_distance(
            x,
            y,
            center_x - radius + sweep,
            center_y,
            sweep,
            180.0,
            255.0,
        ))
    }

    fn segment_distance(
        point_x: f64,
        point_y: f64,
        start_x: f64,
        start_y: f64,
        end_x: f64,
        end_y: f64,
    ) -> f64 {
        assert!(point_x.is_finite());
        assert!(point_y.is_finite());
        let delta_x = end_x - start_x;
        let delta_y = end_y - start_y;
        let length_squared = delta_x * delta_x + delta_y * delta_y;
        let distance = if length_squared == 0.0 {
            (point_x - start_x).hypot(point_y - start_y)
        } else {
            let projection = (((point_x - start_x) * delta_x + (point_y - start_y) * delta_y)
                / length_squared)
                .clamp(0.0, 1.0);
            (point_x - (start_x + projection * delta_x))
                .hypot(point_y - (start_y + projection * delta_y))
        };
        assert!(distance >= 0.0);
        distance
    }

    fn arc_distance(
        point_x: f64,
        point_y: f64,
        center_x: f64,
        center_y: f64,
        radius: f64,
        angle_start_degrees: f64,
        angle_end_degrees: f64,
    ) -> f64 {
        assert!(radius > 0.0, "arc radius must be positive");
        assert!(
            angle_end_degrees >= angle_start_degrees,
            "arc end must not precede start"
        );
        assert!(
            angle_end_degrees - angle_start_degrees <= 360.0,
            "arc span must not exceed a full turn"
        );
        let span = (angle_end_degrees - angle_start_degrees).to_radians();
        let start = angle_start_degrees.to_radians();
        let relative = ((point_y - center_y).atan2(point_x - center_x) - start)
            .rem_euclid(std::f64::consts::TAU);
        let distance = if relative <= span {
            ((point_x - center_x).hypot(point_y - center_y) - radius).abs()
        } else {
            let end = angle_end_degrees.to_radians();
            let start_distance = (point_x - (center_x + radius * start.cos()))
                .hypot(point_y - (center_y + radius * start.sin()));
            let end_distance = (point_x - (center_x + radius * end.cos()))
                .hypot(point_y - (center_y + radius * end.sin()));
            start_distance.min(end_distance)
        };
        assert!(distance >= 0.0);
        distance
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn dbusmenu_label(text: &str) -> String {
    text.replace('_', "__")
}

#[cfg(target_os = "macos")]
pub use mac::run;

#[cfg(not(target_os = "macos"))]
pub use linux::run;

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;

    use dispatch2::DispatchQueue;
    use lune_protocol::said::Said;
    use luned::log;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use tray_icon::menu::{
        IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
    };
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::{
        DisabledSubEntry, Due, Entry, Feedback, ICON_PIXELS, Latest, Launched, Pick, Shown,
        SubEntry,
    };
    use crate::desktop;
    use crate::terminal;
    use crate::watch::Reconnect;

    struct Bar {
        tray: TrayIcon,
        picks: HashMap<MenuId, Pick>,
        folder: PathBuf,
        shown: Shown,
        error: Option<Said>,
        reconnect: Reconnect,
    }

    thread_local! {
        static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    }

    static SHOWN: Latest<Shown> = Latest::new();
    static ERROR: Latest<Option<Said>> = Latest::new();

    pub fn run(folder: &Path) -> ExitCode {
        let Some(main) = MainThreadMarker::new() else {
            eprintln!("lune: the tray runs on the main thread");
            return ExitCode::FAILURE;
        };
        super::start_logging();
        let app = NSApplication::sharedApplication(main);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let at = folder.to_owned();
        let reconnect = Reconnect::new();
        DispatchQueue::main().exec_async(move || {
            if let Err(why) = put(at.clone(), reconnect.clone()) {
                eprintln!("lune: the tray: {why}");
                std::process::exit(1);
            }
            super::watch(at, reconnect, tell);
        });
        MenuEvent::set_event_handler(Some(|event: MenuEvent| {
            DispatchQueue::main().exec_async(move || picked(&event.id));
        }));
        app.run();
        ExitCode::SUCCESS
    }

    fn put(folder: PathBuf, reconnect: Reconnect) -> Result<(), String> {
        let icon = Icon::from_rgba(super::moon(), ICON_PIXELS, ICON_PIXELS)
            .map_err(|error| error.to_string())?;
        let shown = Shown::reaching();
        let (menu, picks) = menu_of(&shown.entries())?;
        let tray = TrayIconBuilder::new()
            .with_icon_templated(icon)
            .with_tooltip("lune")
            .with_menu(Box::new(menu))
            .build()
            .map_err(|error| error.to_string())?;
        BAR.with_borrow_mut(|bar| {
            assert!(bar.is_none(), "the bar is put once");
            *bar = Some(Bar {
                tray,
                picks,
                folder,
                shown,
                error: None,
                reconnect,
            });
        });
        Ok(())
    }

    fn tell(shown: Shown) {
        if let Some(due) = SHOWN.put(shown) {
            DispatchQueue::main().exec_async(move || show(due));
        }
    }

    fn tell_error(error: Option<Said>) {
        if let Some(due) = ERROR.put(error) {
            DispatchQueue::main().exec_async(move || show_error(due));
        }
    }

    fn refresh_menu(bar: &mut Bar) {
        match menu_of(&bar.shown.entries_with_error(bar.error.as_ref())) {
            Ok((menu, picks)) => {
                bar.tray.set_menu(Some(Box::new(menu)));
                bar.picks = picks;
            }
            Err(why) => log::say(&format!("the tray's menu: {why}")),
        }
        bar.tray.set_title(bar.shown.title());
    }

    fn show(due: Due) {
        let shown = SHOWN.take(due);
        BAR.with_borrow_mut(|bar| {
            let bar = bar.as_mut().expect("the bar is put before the first show");
            bar.shown = shown;
            refresh_menu(bar);
        });
    }

    fn show_error(due: Due) {
        let error = ERROR.take(due);
        BAR.with_borrow_mut(|bar| {
            let bar = bar
                .as_mut()
                .expect("the bar is put before an error is shown");
            bar.error = error;
            refresh_menu(bar);
        });
    }

    fn picked(id: &MenuId) {
        let (pick, folder, reconnect) = BAR.with_borrow(|bar| {
            let bar = bar
                .as_ref()
                .expect("the bar is put before its menu is clicked");
            (
                bar.picks.get(id).cloned(),
                bar.folder.clone(),
                bar.reconnect.clone(),
            )
        });
        match pick {
            Some(Pick::Go { going, opens, .. }) => {
                let feedback: Feedback = Arc::new(tell_error);
                super::go(folder, going, opens, activate, open, feedback);
            }
            Some(Pick::Done { on, id }) => {
                let feedback: Feedback = Arc::new(tell_error);
                super::mark_done(folder, on, id, feedback);
            }
            Some(Pick::Retry) => reconnect.now(),
            Some(Pick::ClearError) => {
                BAR.with_borrow_mut(|bar| {
                    let bar = bar
                        .as_mut()
                        .expect("the bar is put before clear error is clicked");
                    bar.error = None;
                    refresh_menu(bar);
                });
            }
            Some(Pick::Quit) => quit(),
            None => log::say(&format!("the tray's menu holds no {:?}", id.as_ref())),
        }
    }

    fn quit() {
        let main = MainThreadMarker::new().expect("the tray quits from the main thread");
        NSApplication::sharedApplication(main).terminate(None);
    }

    fn menu_of(entries: &[Entry]) -> Result<(Menu, HashMap<MenuId, Pick>), String> {
        let menu = Menu::new();
        let mut picks = HashMap::new();
        for entry in entries {
            let item: Box<dyn IsMenuItem> = match entry {
                Entry::Line(text) => Box::new(MenuItem::new(text, false, None)),
                Entry::Pick(text, pick) => Box::new(pick_item(text, pick, &mut picks)),
                Entry::Sub(text, inside) => Box::new(submenu_of(text, inside, &mut picks)?),
                Entry::DisabledSub(text, inside) => Box::new(disabled_submenu_of(text, inside)?),
                Entry::Gap => Box::new(PredefinedMenuItem::separator()),
            };
            menu.append(item.as_ref())
                .map_err(|error| error.to_string())?;
        }
        Ok((menu, picks))
    }

    fn submenu_of(
        text: &str,
        entries: &[SubEntry],
        picks: &mut HashMap<MenuId, Pick>,
    ) -> Result<Submenu, String> {
        let submenu = Submenu::new(text, true);
        for entry in entries {
            let appended = match entry {
                SubEntry::Pick(text, pick) => submenu.append(&pick_item(text, pick, picks)),
                SubEntry::Gap => submenu.append(&PredefinedMenuItem::separator()),
            };
            appended.map_err(|error| error.to_string())?;
        }
        Ok(submenu)
    }

    fn disabled_submenu_of(text: &str, entries: &[DisabledSubEntry]) -> Result<Submenu, String> {
        let submenu = Submenu::new(text, false);
        for entry in entries {
            let appended = match entry {
                DisabledSubEntry::Line(text) => submenu.append(&MenuItem::new(text, false, None)),
                DisabledSubEntry::Gap => submenu.append(&PredefinedMenuItem::separator()),
            };
            appended.map_err(|error| error.to_string())?;
        }
        Ok(submenu)
    }

    fn pick_item(text: &str, pick: &Pick, picks: &mut HashMap<MenuId, Pick>) -> MenuItem {
        let item = MenuItem::with_id(pick.key(), text, true, None);
        let replaced = picks.insert(item.id().clone(), pick.clone());
        assert!(
            replaced.is_none(),
            "each pick in a menu has a key of its own"
        );
        item
    }

    fn activate() -> Result<(), String> {
        desktop::raise_window(None)
    }

    fn open(folder: Option<&Path>) -> Result<Launched, String> {
        let lune = std::env::current_exe().map_err(|error| error.to_string())?;
        assert!(
            !lune.as_os_str().is_empty(),
            "current_exe must be non-empty"
        );
        let shell = std::env::var_os("SHELL")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/bin/zsh".into());
        assert!(!shell.is_empty(), "shell path must be non-empty");
        let spec = terminal::launch_spec_for_current_env(&lune, &shell, folder)?;
        Launched::from_spec(&spec, |_| {})
    }
}

#[cfg(not(target_os = "macos"))]
mod linux {
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;

    use ksni::menu::{StandardItem, SubMenu};
    use ksni::{Icon, MenuItem, OfflineReason, Status, Tray, TrayMethods as _};
    use lune_protocol::said::Said;
    use luned::log;

    use super::pixmap;
    use super::{
        Badge, DisabledSubEntry, Entry, Feedback, Launched, Pick, Shown, SubEntry, dbusmenu_label,
        waiting_on,
    };
    use crate::desktop;
    use crate::terminal;
    use crate::watch::Reconnect;

    mod signal {
        use std::sync::{Arc, Mutex};

        use lune_protocol::said::Said;
        use tokio::sync::Notify;

        use super::super::{Shown, UNPOISONED};

        enum ErrorUpdate {
            Unchanged,
            Clear,
            Set(Said),
        }

        impl ErrorUpdate {
            const fn is_pending(&self) -> bool {
                !matches!(self, Self::Unchanged)
            }

            fn take_action(&mut self) -> Option<Action> {
                match std::mem::replace(self, Self::Unchanged) {
                    Self::Unchanged => None,
                    Self::Clear => Some(Action::Error(None)),
                    Self::Set(message) => Some(Action::Error(Some(message))),
                }
            }
        }

        struct Pending {
            shown: Option<Shown>,
            error: ErrorUpdate,
            quit: bool,
        }

        pub(super) enum Action {
            Show(Shown),
            Error(Option<Said>),
            Quit,
        }

        pub(super) struct Signal {
            pending: Mutex<Pending>,
            notify: Notify,
        }

        #[derive(Clone)]
        pub(super) struct QuitHandle(Arc<Signal>);

        #[derive(Clone)]
        pub(super) struct ErrorHandle(Arc<Signal>);

        impl Signal {
            pub(super) fn new() -> Arc<Self> {
                Arc::new(Self {
                    pending: Mutex::new(Pending {
                        shown: None,
                        error: ErrorUpdate::Unchanged,
                        quit: false,
                    }),
                    notify: Notify::new(),
                })
            }

            pub(super) fn quit_handle(self: &Arc<Self>) -> QuitHandle {
                QuitHandle(Arc::clone(self))
            }

            pub(super) fn error_handle(self: &Arc<Self>) -> ErrorHandle {
                ErrorHandle(Arc::clone(self))
            }

            pub(super) fn put(&self, shown: Shown) {
                let mut slot = self.pending.lock().expect(UNPOISONED);
                if slot.quit {
                    return;
                }
                let wake = slot.shown.is_none() && !slot.error.is_pending();
                slot.shown = Some(shown);
                drop(slot);
                if wake {
                    self.notify.notify_one();
                }
            }

            pub(super) fn put_error(&self, error: Option<Said>) {
                let mut slot = self.pending.lock().expect(UNPOISONED);
                if slot.quit {
                    return;
                }
                let wake = slot.shown.is_none() && !slot.error.is_pending();
                slot.error = match error {
                    Some(message) => ErrorUpdate::Set(message),
                    None => ErrorUpdate::Clear,
                };
                drop(slot);
                if wake {
                    self.notify.notify_one();
                }
            }

            pub(super) async fn next(&self) -> Action {
                loop {
                    {
                        let mut slot = self.pending.lock().expect(UNPOISONED);
                        if slot.quit {
                            return Action::Quit;
                        }
                        if let Some(shown) = slot.shown.take() {
                            return Action::Show(shown);
                        }
                        if let Some(action) = slot.error.take_action() {
                            return action;
                        }
                    }
                    self.notify.notified().await;
                }
            }
        }

        impl QuitHandle {
            pub(super) fn quit(&self) {
                let mut slot = self.0.pending.lock().expect(UNPOISONED);
                if !slot.quit {
                    slot.quit = true;
                    slot.shown = None;
                    slot.error = ErrorUpdate::Unchanged;
                    drop(slot);
                    self.0.notify.notify_one();
                }
            }
        }

        impl ErrorHandle {
            pub(super) fn set(&self, error: Option<Said>) {
                self.0.put_error(error);
            }
        }
    }

    mod presented {
        use ksni::Icon;
        use lune_protocol::said::Said;

        use super::super::{Badge, Entry, Shown};
        use super::icon_of;

        pub(super) struct Presented {
            shown: Shown,
            error: Option<Said>,
            badge: Badge,
            icon: Icon,
        }

        impl Presented {
            pub(super) fn new(shown: Shown) -> Self {
                let badge = shown.badge();
                let icon = icon_of(badge);
                Self {
                    shown,
                    error: None,
                    badge,
                    icon,
                }
            }

            pub(super) fn update(&mut self, shown: Shown) {
                let next_badge = shown.badge();
                if next_badge != self.badge {
                    self.icon = icon_of(next_badge);
                    self.badge = next_badge;
                }
                self.shown = shown;
            }

            pub(super) fn update_error(&mut self, error: Option<Said>) {
                self.error = error;
            }

            pub(super) fn shown(&self) -> &Shown {
                &self.shown
            }

            pub(super) fn entries(&self) -> Vec<Entry> {
                self.shown.entries_with_error(self.error.as_ref())
            }

            pub(super) const fn badge(&self) -> Badge {
                self.badge
            }

            pub(super) fn icon(&self) -> &Icon {
                &self.icon
            }
        }
    }

    use presented::Presented;
    use signal::{Action, ErrorHandle, QuitHandle, Signal};

    struct LuneTray {
        presented: Presented,
        folder: PathBuf,
        quit: QuitHandle,
        error: ErrorHandle,
        reconnect: Reconnect,
    }

    impl LuneTray {
        fn new(
            shown: Shown,
            folder: PathBuf,
            quit: QuitHandle,
            error: ErrorHandle,
            reconnect: Reconnect,
        ) -> Self {
            Self {
                presented: Presented::new(shown),
                folder,
                quit,
                error,
                reconnect,
            }
        }

        fn update_shown(&mut self, shown: Shown) {
            self.presented.update(shown);
        }

        fn update_error(&mut self, error: Option<Said>) {
            self.presented.update_error(error);
        }

        fn pick(&mut self, pick: Pick) {
            match pick {
                Pick::Go { going, opens, .. } => {
                    let error = self.error.clone();
                    let feedback: Feedback = Arc::new(move |message| error.set(message));
                    super::go(self.folder.clone(), going, opens, || Ok(()), open, feedback);
                }
                Pick::Done { on, id } => {
                    let error = self.error.clone();
                    let feedback: Feedback = Arc::new(move |message| error.set(message));
                    super::mark_done(self.folder.clone(), on, id, feedback);
                }
                Pick::Retry => self.reconnect.now(),
                Pick::ClearError => {
                    self.presented.update_error(None);
                    self.error.set(None);
                }
                Pick::Quit => self.quit.quit(),
            }
        }
    }

    impl Tray for LuneTray {
        const MENU_ON_ACTIVATE: bool = true;

        fn id(&self) -> String {
            "lune-tray".to_owned()
        }

        fn icon_name(&self) -> String {
            String::new()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            vec![self.presented.icon().clone()]
        }

        fn title(&self) -> String {
            tray_title(self.presented.shown())
        }

        fn status(&self) -> Status {
            if self.presented.badge().needs_attention() {
                Status::NeedsAttention
            } else {
                Status::Active
            }
        }

        fn watcher_online(&self) {
            log::say("the tray host appeared; item registered");
            eprintln!("lune-tray: tray host appeared, item registered");
        }

        fn watcher_offline(&self, reason: OfflineReason) -> bool {
            log::say(&format!("no tray host ({reason:?}), waiting for one"));
            eprintln!("lune-tray: no tray host ({reason:?}), waiting for one");
            true
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            menu_items(&self.presented.entries())
        }
    }

    pub fn run(folder: &Path) -> ExitCode {
        super::start_logging();
        let signal = Signal::new();
        let reconnect = Reconnect::new();
        let tray = LuneTray::new(
            Shown::reaching(),
            folder.to_owned(),
            signal.quit_handle(),
            signal.error_handle(),
            reconnect.clone(),
        );
        luned::tasks::shared().block_on(async move {
            let handle = match tray.assume_sni_available(true).spawn().await {
                Ok(handle) => handle,
                Err(error) => {
                    log::say(&format!("the tray failed to start: {error}"));
                    eprintln!("lune: the tray: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let signal_for_watch = Arc::clone(&signal);
            super::watch(folder.to_owned(), reconnect, move |shown| {
                signal_for_watch.put(shown);
            });
            loop {
                match signal.next().await {
                    Action::Show(shown) => {
                        if handle
                            .update(move |tray| tray.update_shown(shown))
                            .await
                            .is_none()
                        {
                            log::say("the tray service stopped");
                            eprintln!("lune: the tray service stopped");
                            return ExitCode::FAILURE;
                        }
                    }
                    Action::Error(error) => {
                        if handle
                            .update(move |tray| tray.update_error(error))
                            .await
                            .is_none()
                        {
                            log::say("the tray service stopped");
                            eprintln!("lune: the tray service stopped");
                            return ExitCode::FAILURE;
                        }
                    }
                    Action::Quit => {
                        handle.shutdown().await;
                        return ExitCode::SUCCESS;
                    }
                }
            }
        })
    }

    fn icon_of(badge: Badge) -> Icon {
        pixmap::render(badge).into_icon()
    }

    fn tray_title(shown: &Shown) -> String {
        match shown {
            Shown::Reaching => "lune — reaching luned".to_owned(),
            Shown::Lost { why, .. } => format!("lune — {why}"),
            Shown::Reached { items, asks } => match NonZeroUsize::new(waiting_on(items, asks)) {
                Some(count) => format!("lune — {count} waiting"),
                None => "lune — nothing waiting".to_owned(),
            },
        }
    }

    fn menu_items(entries: &[Entry]) -> Vec<MenuItem<LuneTray>> {
        entries.iter().map(entry_item).collect()
    }

    fn entry_item(entry: &Entry) -> MenuItem<LuneTray> {
        match entry {
            Entry::Line(text) => StandardItem {
                label: dbusmenu_label(text),
                enabled: false,
                visible: true,
                ..Default::default()
            }
            .into(),
            Entry::Pick(text, pick) => pick_item(text, pick),
            Entry::Sub(text, inside) => SubMenu {
                label: dbusmenu_label(text),
                enabled: true,
                visible: true,
                submenu: inside.iter().map(sub_entry_item).collect(),
                ..Default::default()
            }
            .into(),
            Entry::DisabledSub(text, inside) => SubMenu {
                label: dbusmenu_label(text),
                enabled: false,
                visible: true,
                submenu: inside.iter().map(disabled_sub_entry_item).collect(),
                ..Default::default()
            }
            .into(),
            Entry::Gap => MenuItem::Separator,
        }
    }

    fn sub_entry_item(entry: &SubEntry) -> MenuItem<LuneTray> {
        match entry {
            SubEntry::Pick(text, pick) => pick_item(text, pick),
            SubEntry::Gap => MenuItem::Separator,
        }
    }

    fn disabled_sub_entry_item(entry: &DisabledSubEntry) -> MenuItem<LuneTray> {
        match entry {
            DisabledSubEntry::Line(text) => StandardItem {
                label: dbusmenu_label(text),
                enabled: false,
                visible: true,
                ..Default::default()
            }
            .into(),
            DisabledSubEntry::Gap => MenuItem::Separator,
        }
    }

    fn pick_item(text: &str, pick: &Pick) -> MenuItem<LuneTray> {
        let pick = pick.clone();
        StandardItem {
            label: dbusmenu_label(text),
            enabled: true,
            visible: true,
            activate: Box::new(move |tray: &mut LuneTray| tray.pick(pick.clone())),
            ..Default::default()
        }
        .into()
    }

    fn open(folder: Option<&Path>) -> Result<Launched, String> {
        let lune = std::env::current_exe().map_err(|error| error.to_string())?;
        assert!(
            !lune.as_os_str().is_empty(),
            "current_exe must be non-empty"
        );
        let shell = std::env::var_os("SHELL")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        assert!(!shell.is_empty(), "shell path must be non-empty");
        let spec = terminal::launch_spec_for_current_env(&lune, &shell, folder)?;
        Launched::from_spec(&spec, |command| {
            if let Some(display) = desktop::wayland_display() {
                command.env(desktop::WAYLAND_DISPLAY, display);
            }
            if let Some(signature) = desktop::hypr_signature() {
                command.env(desktop::HYPRLAND_SIGNATURE, signature);
            }
            if let Some(socket) = desktop::sway_socket() {
                command.env(desktop::SWAY_SOCKET, socket);
            }
            if let Some(socket) = desktop::niri_socket() {
                command.env(desktop::NIRI_SOCKET, socket);
            }
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sample_tray(shown: Shown) -> LuneTray {
            let signal = Signal::new();
            LuneTray::new(
                shown,
                PathBuf::from("/tmp"),
                signal.quit_handle(),
                signal.error_handle(),
                Reconnect::new(),
            )
        }

        fn icon_bytes(icons: &[Icon]) -> (i32, i32, &[u8]) {
            assert_eq!(icons.len(), 1);
            (icons[0].width, icons[0].height, &icons[0].data)
        }

        #[test]
        fn the_sni_item_never_sets_icon_name_or_passive_status() {
            let mut tray = sample_tray(Shown::reaching());
            assert_eq!(tray.id(), "lune-tray");
            assert_eq!(tray.icon_name(), "");
            assert_eq!(tray.status(), Status::Active);
            assert_eq!(tray.title(), "lune — reaching luned");
            let quiet_icons = tray.icon_pixmap();

            tray.update_shown(Shown::Reached {
                items: Vec::new(),
                asks: Vec::new(),
            });
            assert_eq!(tray.icon_name(), "");
            assert_eq!(tray.status(), Status::Active);
            assert_eq!(tray.title(), "lune — nothing waiting");
            assert_eq!(icon_bytes(&tray.icon_pixmap()), icon_bytes(&quiet_icons));

            let items = vec![super::super::Item::Worktree(super::super::Worktree {
                on: crate::machines::Machine::Local,
                project: lune_domain::projects::ProjectId::of(1).expect("a project id"),
                id: lune_domain::projects::WorktreeId::of(2).expect("a worktree id"),
                name: "lune/issue_129".to_owned(),
                badge: Some("●2".to_owned()),
                flow: None,
                waiting: 2,
                needs_you: true,
                folder: None,
                views: Vec::new(),
            })];
            tray.update_shown(Shown::Reached {
                items: items.clone(),
                asks: Vec::new(),
            });
            assert_eq!(tray.status(), Status::NeedsAttention);
            assert_eq!(tray.title(), "lune — 2 waiting");
            assert_ne!(icon_bytes(&tray.icon_pixmap()), icon_bytes(&quiet_icons));

            tray.update_shown(Shown::Lost {
                why: "no socket".to_owned(),
                items,
            });
            assert_eq!(tray.status(), Status::NeedsAttention);
            assert_eq!(tray.title(), "lune — no socket");
            let lost = [icon_of(Badge::Lost)];
            assert_eq!(icon_bytes(&tray.icon_pixmap()), icon_bytes(&lost));
        }

        #[test]
        fn signal_coalesces_updates_and_makes_quit_preemptive_and_terminal() {
            luned::tasks::shared().block_on(async {
                let signal = Signal::new();
                signal.put(Shown::Reaching);
                signal.put(Shown::Reached {
                    items: Vec::new(),
                    asks: Vec::new(),
                });
                assert!(matches!(
                    signal.next().await,
                    Action::Show(Shown::Reached { .. })
                ));

                let mut tray = LuneTray::new(
                    Shown::reaching(),
                    PathBuf::from("/tmp"),
                    signal.quit_handle(),
                    signal.error_handle(),
                    Reconnect::new(),
                );
                signal.put(Shown::Reached {
                    items: Vec::new(),
                    asks: Vec::new(),
                });
                tray.pick(Pick::Quit);
                tray.pick(Pick::Quit);
                signal.put(Shown::Lost {
                    why: "after quit".to_owned(),
                    items: Vec::new(),
                });
                assert!(matches!(signal.next().await, Action::Quit));
                assert!(matches!(signal.next().await, Action::Quit));
            });
        }

        #[test]
        fn dbusmenu_builds_submenus_separators_notes_and_escapes_underscores() {
            let shown = Shown::Reached {
                items: vec![super::super::Item::Worktree(super::super::Worktree {
                    on: crate::machines::Machine::Local,
                    project: lune_domain::projects::ProjectId::of(1).expect("a project id"),
                    id: lune_domain::projects::WorktreeId::of(2).expect("a worktree id"),
                    name: "my_repo/fix_bug".to_owned(),
                    badge: Some("●1".to_owned()),
                    flow: None,
                    waiting: 1,
                    needs_you: true,
                    folder: None,
                    views: vec![super::super::View {
                        id: lune_domain::projects::ViewId::of(5).expect("a view id"),
                        mark: Some("●".to_owned()),
                        new: true,
                        label: "run_tests".to_owned(),
                        age: Some("2m".to_owned()),
                    }],
                })],
                asks: Vec::new(),
            };
            let items = menu_items(&shown.entries());
            assert_eq!(items.len(), 3);
            let MenuItem::SubMenu(sub) = &items[0] else {
                panic!("a worktree is a submenu");
            };
            assert_eq!(sub.label, "●1  my__repo/fix__bug");
            assert_eq!(sub.submenu.len(), 3);
            let MenuItem::Standard(go) = &sub.submenu[0] else {
                panic!("first submenu entry goes to the worktree");
            };
            assert_eq!(go.label, "Go to my__repo/fix__bug");
            assert!(go.enabled);
            assert!(matches!(sub.submenu[1], MenuItem::Separator));
            let MenuItem::Standard(view) = &sub.submenu[2] else {
                panic!("third submenu entry is the view");
            };
            assert_eq!(view.label, "• ● run__tests · 2m");
            assert!(view.enabled);
            assert!(matches!(items[1], MenuItem::Separator));
            let MenuItem::Standard(quit) = &items[2] else {
                panic!("last entry quits the tray");
            };
            assert_eq!(quit.label, "Quit the tray");
            assert!(quit.enabled);
        }

        #[test]
        fn status_lines_are_disabled_in_dbusmenu() {
            let items = menu_items(&Shown::reaching().entries());
            let MenuItem::Standard(note) = &items[0] else {
                panic!("reaching note is a standard item");
            };
            assert_eq!(note.label, "Reaching luned…");
            assert!(!note.enabled);
        }

        #[test]
        fn lost_state_disables_stale_submenus_and_exposes_retry_and_error_clear() {
            let mut tray = sample_tray(Shown::Lost {
                why: "connection refused".to_owned(),
                items: vec![super::super::Item::Worktree(super::super::Worktree {
                    on: crate::machines::Machine::Local,
                    project: lune_domain::projects::ProjectId::of(1).expect("a project id"),
                    id: lune_domain::projects::WorktreeId::of(2).expect("a worktree id"),
                    name: "lune/main".to_owned(),
                    badge: None,
                    flow: None,
                    waiting: 0,
                    needs_you: false,
                    folder: None,
                    views: vec![super::super::View {
                        id: lune_domain::projects::ViewId::of(5).expect("a view id"),
                        mark: None,
                        new: false,
                        label: "shell".to_owned(),
                        age: None,
                    }],
                })],
            });
            tray.update_error(super::super::sanitize_error("no supported terminal found"));
            let items = tray.menu();
            let MenuItem::Standard(err_line) = &items[0] else {
                panic!("first item should be transient error line");
            };
            assert_eq!(err_line.label, "Error: no supported terminal found");
            assert!(!err_line.enabled);

            let MenuItem::Standard(clear) = &items[1] else {
                panic!("second item should be Clear error");
            };
            assert_eq!(clear.label, "Clear error");
            assert!(clear.enabled);

            assert!(matches!(items[2], MenuItem::Separator));

            let MenuItem::Standard(lost_line) = &items[3] else {
                panic!("lost reason line");
            };
            assert_eq!(lost_line.label, "luned is not reached: connection refused");
            assert!(!lost_line.enabled);

            let MenuItem::Standard(retry) = &items[4] else {
                panic!("retry connection item");
            };
            assert_eq!(retry.label, "Retry connection");
            assert!(retry.enabled);

            assert!(matches!(items[5], MenuItem::Separator));

            let MenuItem::SubMenu(stale_sub) = &items[6] else {
                panic!("stale worktree submenu");
            };
            assert!(!stale_sub.enabled);
            let MenuItem::Standard(stale_go) = &stale_sub.submenu[0] else {
                panic!("stale go entry");
            };
            assert!(!stale_go.enabled);

            tray.pick(Pick::ClearError);
            let cleared = tray.menu();
            let MenuItem::Standard(first_after_clear) = &cleared[0] else {
                panic!("lost line should be first after clearing error");
            };
            assert_eq!(
                first_after_clear.label,
                "luned is not reached: connection refused"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: u64, mark: &str, label: &str) -> View {
        View {
            id: ViewId::of(id).expect("a view id"),
            mark: Some(mark.to_owned()),
            new: false,
            label: label.to_owned(),
            age: None,
        }
    }

    fn worktree(id: u64, name: &str, needs_you: bool, views: Vec<View>) -> Worktree {
        Worktree {
            on: Machine::Local,
            project: ProjectId::of(1).expect("a project id"),
            id: WorktreeId::of(id).expect("a worktree id"),
            name: name.to_owned(),
            badge: needs_you.then(|| "●1".to_owned()),
            flow: None,
            waiting: usize::from(needs_you),
            needs_you,
            folder: None,
            views,
        }
    }

    fn titles(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Line(text)
                | Entry::Pick(text, _)
                | Entry::Sub(text, _)
                | Entry::DisabledSub(text, _) => text.clone(),
                Entry::Gap => "─".to_owned(),
            })
            .collect()
    }

    fn sub_titles(entries: &[SubEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                SubEntry::Pick(text, _) => text.clone(),
                SubEntry::Gap => "─".to_owned(),
            })
            .collect()
    }

    #[test]
    fn the_worktrees_that_need_you_come_first_apart_from_the_rest() {
        let shown = Shown::Reached {
            items: vec![
                Item::Worktree(worktree(3, "lune/main", false, Vec::new())),
                Item::Worktree(worktree(
                    2,
                    "lune/issue-129",
                    true,
                    vec![view(5, "●", "fix the tray")],
                )),
            ],
            asks: Vec::new(),
        };
        assert_eq!(
            titles(&shown.entries()),
            ["●1  lune/issue-129", "─", "lune/main", "─", "Quit the tray"]
        );
        let Entry::Sub(_, inside) = &shown.entries()[0] else {
            panic!("a worktree is a submenu");
        };
        assert_eq!(
            sub_titles(inside),
            ["Go to lune/issue-129", "─", "● fix the tray"]
        );
        let SubEntry::Pick(_, Pick::Go { going, .. }) = &inside[2] else {
            panic!("a view's row goes to it");
        };
        assert_eq!(going.view, ViewId::of(5));
        assert_eq!(going.worktree, WorktreeId::of(2).expect("a worktree id"));
    }

    fn keys(entries: &[Entry]) -> Vec<String> {
        let mut keys = Vec::new();
        for entry in entries {
            match entry {
                Entry::Pick(_, pick) => keys.push(pick.key()),
                Entry::Sub(_, inside) => {
                    keys.extend(inside.iter().filter_map(|entry| match entry {
                        SubEntry::Pick(_, pick) => Some(pick.key()),
                        SubEntry::Gap => None,
                    }));
                }
                Entry::Line(_) | Entry::DisabledSub(_, _) | Entry::Gap => {}
            }
        }
        keys
    }

    #[test]
    fn each_pick_keeps_a_key_of_its_own_from_one_menu_to_the_next() {
        let fish = |id| view(id, "$", "fish");
        let shown = Shown::Reached {
            items: vec![
                Item::Worktree(worktree(2, "lune/issue-129", false, vec![fish(5), fish(6)])),
                Item::Worktree(worktree(3, "lune/main", false, vec![fish(5)])),
            ],
            asks: Vec::new(),
        };
        let said = keys(&shown.entries());
        assert_eq!(said, keys(&shown.entries()));
        let distinct: std::collections::HashSet<_> = said.iter().collect();
        assert_eq!(distinct.len(), said.len(), "{said:?}");
        assert_eq!(said.len(), 6);
    }

    #[test]
    fn orchestrators_render_as_direct_picks_with_unique_keys_in_order() {
        let main = Item::Orchestrator(Orchestrator {
            on: Machine::Local,
            project: ProjectId::of(40).expect("a project id"),
            worktree: WorktreeId::of(400).expect("a worktree id"),
            view: View {
                id: ViewId::of(31).expect("a view id"),
                mark: Some("●".to_owned()),
                new: false,
                label: "Main orchestrator".to_owned(),
                age: Some("2m".to_owned()),
            },
            waiting: true,
            folder: None,
        });
        let lune_orch = Item::Orchestrator(Orchestrator {
            on: Machine::Local,
            project: ProjectId::of(1).expect("a project id"),
            worktree: WorktreeId::of(3).expect("a worktree id"),
            view: View {
                id: ViewId::of(13).expect("a view id"),
                mark: Some("⠋".to_owned()),
                new: false,
                label: "lune · Orchestrator".to_owned(),
                age: Some("4m".to_owned()),
            },
            waiting: false,
            folder: None,
        });
        let lune_main =
            Item::Worktree(worktree(3, "lune/main", false, vec![view(12, "$", "fish")]));
        let shown = Shown::Reached {
            items: vec![main, lune_orch, lune_main],
            asks: Vec::new(),
        };
        assert_eq!(
            titles(&shown.entries()),
            [
                "● Main orchestrator · 2m",
                "─",
                "⠋ lune · Orchestrator · 4m",
                "lune/main",
                "─",
                "Quit the tray",
            ]
        );
        let said = keys(&shown.entries());
        let distinct: std::collections::HashSet<_> = said.iter().collect();
        assert_eq!(
            distinct.len(),
            said.len(),
            "orchestrator pick must not collide with its worktree pick: {said:?}"
        );
    }

    #[test]
    fn the_title_counts_what_waits_and_crosses_out_a_lost_luned() {
        let shown = Shown::reaching();
        assert_eq!(shown.title(), None);
        assert_eq!(shown.badge(), Badge::Quiet);
        assert!(!shown.badge().needs_attention());
        assert_eq!(titles(&shown.entries())[0], "Reaching luned…");

        let shown = Shown::Reached {
            items: Vec::new(),
            asks: Vec::new(),
        };
        assert_eq!(
            titles(&shown.entries()),
            ["No worktree is open", "─", "Quit the tray"]
        );

        let mut items = Vec::new();
        let mut waits = |id, waiting| {
            let mut waits = worktree(id, "lune/main", true, Vec::new());
            waits.waiting = waiting;
            items.push(Item::Worktree(waits));
        };
        waits(2, 1);
        waits(3, 2);
        let shown = Shown::Reached {
            items: items.clone(),
            asks: Vec::new(),
        };
        assert_eq!(shown.title().as_deref(), Some("3"));
        assert_eq!(
            shown.badge(),
            Badge::Waiting(NonZeroUsize::new(3).expect("nonzero"))
        );
        assert!(shown.badge().needs_attention());

        let asked = Ask {
            on: Machine::Local,
            id: NonZeroU32::new(7).unwrap(),
            title: "elo needs you: a login — do: gh auth login".to_owned(),
            orchestrator: None,
        };
        let shown = Shown::Reached {
            items: items.clone(),
            asks: vec![asked.clone()],
        };
        assert_eq!(shown.title().as_deref(), Some("4"), "an open need counts");
        assert_eq!(titles(&shown.entries())[..2], [asked.title.as_str(), "─"]);
        let shown = Shown::Reached {
            items: Vec::new(),
            asks: vec![asked],
        };
        assert_eq!(shown.title().as_deref(), Some("1"));

        let shown = Shown::Lost {
            why: "no socket".to_owned(),
            items,
        };
        assert_eq!(shown.title().as_deref(), Some(UNREACHED));
        assert_eq!(shown.badge(), Badge::Lost);
        assert!(shown.badge().needs_attention());
        assert_eq!(
            titles(&shown.entries())[0],
            "luned is not reached: no socket"
        );
    }

    #[test]
    fn a_view_s_title_reads_as_its_sidebar_row() {
        let mut said = view(1, "●", "fix the tray");
        said.new = true;
        said.age = Some("3m".to_owned());
        assert_eq!(said.title(), "• ● fix the tray · 3m");
        said.mark = None;
        said.new = false;
        said.age = None;
        assert_eq!(said.title(), "fix the tray");
    }

    #[test]
    fn only_the_newest_menu_waits_to_be_shown() {
        let latest = Latest::new();
        let due = latest.put(1).expect("the first put asks for a show");
        assert!(latest.put(2).is_none(), "a show is already asked for");
        assert_eq!(latest.take(due), 2);
        let due = latest
            .put(3)
            .expect("after a show, the next put asks again");
        assert_eq!(latest.take(due), 3);
    }

    fn goes(view: u64) -> Goes {
        Goes {
            on: Machine::Local,
            project: ProjectId::of(1).expect("a project id"),
            worktree: WorktreeId::of(2).expect("a worktree id"),
            view: ViewId::of(view),
        }
    }

    #[test]
    fn a_click_while_a_lune_opens_changes_where_its_opener_takes_it() {
        let folder = tempfile::tempdir().expect("a folder");
        let opening = Opening::new();
        let Ok(Told::Opens(opener)) = opening.tell(folder.path(), goes(5)) else {
            panic!("with no lune listening, a click opens one");
        };
        let (events, heard) = crate::host::events();
        peers::listening(&folder.path().join(peers::SOCKET), &events).expect("it listens");
        assert!(
            matches!(opening.tell(folder.path(), goes(6)), Ok(Told::Redirected)),
            "a lune that opens is told by its opener alone"
        );
        let Ok(Polled::Told) = opener.poll(folder.path()) else {
            panic!("the opener tells the lune that listens");
        };
        let gone =
            heard.wait_first(
                lune_waits::Patience::begun(),
                "where to go",
                |event| match event {
                    crate::host::Event::Goes(going) => Some(going),
                    _ => None,
                },
            );
        assert_eq!(gone, goes(6), "the last click decides");
        assert!(
            matches!(opening.tell(folder.path(), goes(7)), Ok(Told::Went)),
            "once its opener ends, the lune is told directly"
        );
    }

    #[test]
    fn an_opener_that_gives_up_leaves_the_next_click_to_open() {
        let folder = tempfile::tempdir().expect("a folder");
        let opening = Opening::new();
        let Ok(Told::Opens(opener)) = opening.tell(folder.path(), goes(5)) else {
            panic!("with no lune listening, a click opens one");
        };
        let Ok(Polled::Waiting(opener)) = opener.poll(folder.path()) else {
            panic!("no lune listens yet");
        };
        drop(opener);
        assert!(
            matches!(opening.tell(folder.path(), goes(6)), Ok(Told::Opens(_))),
            "nothing opens any more, so this click opens a lune"
        );
    }

    #[test]
    fn the_moon_is_a_crescent() {
        let rgba = moon();
        let alpha = |x: u32, y: u32| rgba[((y * ICON_PIXELS + x) * 4 + 3) as usize];
        let middle = ICON_PIXELS / 2;
        assert_eq!(alpha(0, 0), 0, "a corner is clear");
        assert_eq!(alpha(ICON_PIXELS / 6, middle), 255, "the lit limb is solid");
        assert_eq!(
            alpha(middle + ICON_PIXELS / 6, middle - ICON_PIXELS / 8),
            0,
            "the bite is clear"
        );
    }

    #[test]
    fn the_waybar_pixmap_stays_at_icon_height_and_widens_for_badges() {
        let quiet = pixmap::render(Badge::Quiet);
        let one = pixmap::render(Badge::Waiting(NonZeroUsize::new(1).expect("nonzero")));
        let twelve = pixmap::render(Badge::Waiting(NonZeroUsize::new(12).expect("nonzero")));
        let lost = pixmap::render(Badge::Lost);

        assert_eq!(quiet.height(), pixmap::HEIGHT);
        assert_eq!(quiet.width(), pixmap::HEIGHT);
        assert_eq!(one.height(), pixmap::HEIGHT);
        assert_eq!(twelve.height(), pixmap::HEIGHT);
        assert_eq!(lost.height(), pixmap::HEIGHT);
        assert!(one.width() > quiet.width());
        assert!(twelve.width() > one.width());
        assert!(lost.width() > quiet.width());
    }

    #[test]
    fn the_waybar_pixmap_uses_straight_alpha_argb32_and_moonlight_colours() {
        let waiting = pixmap::render(Badge::Waiting(NonZeroUsize::new(3).expect("nonzero")));
        let lost = pixmap::render(Badge::Lost);

        let has_colour = |icon: &pixmap::Pixmap, want: lune_protocol::moonlight::Rgb| {
            icon.argb32().as_chunks::<4>().0.iter().any(|px| {
                px[0] > 128 && px[1] == want.red && px[2] == want.green && px[3] == want.blue
            })
        };
        assert!(has_colour(&waiting, pixmap::MOON_COLOUR));
        assert!(has_colour(&waiting, pixmap::WAITING_COLOUR));
        assert!(!has_colour(&waiting, pixmap::UNREACHED_COLOUR));

        assert!(has_colour(&lost, pixmap::MOON_COLOUR));
        assert!(has_colour(&lost, pixmap::UNREACHED_COLOUR));
        assert!(!has_colour(&lost, pixmap::WAITING_COLOUR));

        let semi_transparent_uses_unpremultiplied_rgb =
            waiting.argb32().as_chunks::<4>().0.iter().any(|px| {
                let a = px[0];
                a > 0
                    && a < 255
                    && ((px[1] == pixmap::MOON_COLOUR.red
                        && px[2] == pixmap::MOON_COLOUR.green
                        && px[3] == pixmap::MOON_COLOUR.blue)
                        || (px[1] == pixmap::WAITING_COLOUR.red
                            && px[2] == pixmap::WAITING_COLOUR.green
                            && px[3] == pixmap::WAITING_COLOUR.blue))
            });
        assert!(
            semi_transparent_uses_unpremultiplied_rgb,
            "anti-aliased pixels carry full RGB with straight alpha"
        );
    }

    #[test]
    fn the_badge_never_draws_over_the_moon() {
        let quiet = pixmap::render(Badge::Quiet);
        for badge in [
            Badge::Waiting(NonZeroUsize::new(1).expect("nonzero")),
            Badge::Waiting(NonZeroUsize::new(123).expect("nonzero")),
            Badge::Lost,
        ] {
            let badged = pixmap::render(badge);
            for y in 0..pixmap::HEIGHT as usize {
                for x in 0..pixmap::HEIGHT as usize {
                    let a = (y * quiet.width() as usize + x) * 4;
                    let b = (y * badged.width() as usize + x) * 4;
                    assert_eq!(
                        quiet.argb32()[a..a + 4],
                        badged.argb32()[b..b + 4],
                        "at {x},{y} for {badge:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_digit_and_lost_glyph_draws_distinct_pixels() {
        let mut rendered = Vec::new();
        for n in [10, 23, 45, 67, 89] {
            let icon = pixmap::render(Badge::Waiting(NonZeroUsize::new(n).expect("nonzero")));
            let width = icon.width() as usize;
            let badge_pixels: usize = (0..icon.height() as usize)
                .flat_map(|y| (pixmap::HEIGHT as usize..width).map(move |x| (y * width + x) * 4))
                .filter(|&offset| icon.argb32()[offset] > 128)
                .count();
            assert!(
                badge_pixels >= 20,
                "badge {n} drew only {badge_pixels} solid pixels"
            );
            rendered.push(icon.argb32().to_vec());
        }
        let distinct: std::collections::HashSet<_> = rendered.iter().collect();
        assert_eq!(distinct.len(), rendered.len());
    }

    #[test]
    fn dbusmenu_escapes_underscores_so_gtk_keeps_them_literal() {
        assert_eq!(dbusmenu_label("issue_129"), "issue__129");
        assert_eq!(dbusmenu_label("plain"), "plain");
        assert_eq!(dbusmenu_label("a_b_c"), "a__b__c");
    }

    #[test]
    fn shown_lost_renders_retry_and_disabled_stale_worktrees_without_picks() {
        let shown = Shown::Lost {
            why: "daemon down".to_owned(),
            items: vec![Item::Worktree(worktree(
                2,
                "lune/main",
                true,
                vec![view(5, "●", "agent")],
            ))],
        };
        let entries = shown.entries();
        assert_eq!(
            titles(&entries),
            [
                "luned is not reached: daemon down",
                "Retry connection",
                "─",
                "●1  lune/main",
                "─",
                "Quit the tray"
            ]
        );
        assert_eq!(
            entries[1],
            Entry::Pick("Retry connection".to_owned(), Pick::Retry)
        );
        let Entry::DisabledSub(_, inside) = &entries[3] else {
            panic!("stale worktree must be a DisabledSub");
        };
        assert_eq!(
            inside,
            &[
                DisabledSubEntry::Line("Go to lune/main".to_owned()),
                DisabledSubEntry::Gap,
                DisabledSubEntry::Line("● agent".to_owned()),
            ]
        );
        assert_eq!(keys(&entries), ["retry", "quit"]);
    }

    #[test]
    fn entries_with_error_prepends_sanitized_error_line_and_clear_action() {
        let shown = Shown::Reached {
            items: Vec::new(),
            asks: Vec::new(),
        };
        let sanitized = sanitize_error("  launch\nfailed\t ").expect("non-empty error");
        assert_eq!(sanitized.as_str(), "launch failed");
        assert_eq!(sanitize_error("  \n\t "), None);

        let entries = shown.entries_with_error(Some(&sanitized));
        assert_eq!(
            titles(&entries),
            [
                "Error: launch failed",
                "Clear error",
                "─",
                "No worktree is open",
                "─",
                "Quit the tray"
            ]
        );
        assert_eq!(
            entries[1],
            Entry::Pick("Clear error".to_owned(), Pick::ClearError)
        );
        assert_eq!(keys(&entries), ["clear-error", "quit"]);
    }

    #[test]
    fn asks_of_builds_orchestrator_and_mark_done_submenus_for_local_and_remote_needs() {
        let project_orch = luned::api::Terminal {
            id: 22,
            folder: "/w/lune/main".to_owned(),
            role: Some(luned::api::TerminalRole::ProjectOrchestrator.into()),
            state: Some(luned::api::terminal::State::Running(
                luned::api::terminal::Running {
                    key: Some(luned::api::TerminalKey {
                        id: 22,
                        made_at: Some(prost_types::Timestamp::default()),
                    }),
                    ..luned::api::terminal::Running::default()
                },
            )),
            ..luned::api::Terminal::default()
        };
        let local_project = luned::api::Project {
            id: 2,
            name: "lune".to_owned(),
            dir: "/w/lune/main".to_owned(),
            holds: Some(luned::api::project::Holds::Folder(luned::api::Worktree {
                id: 20,
                name: "main".to_owned(),
                folder: "/w/lune/main".to_owned(),
                seen: Some(luned::api::worktree::Seen::Unread(())),
                terminals: vec![project_orch],
                ..luned::api::Worktree::default()
            })),
            ..luned::api::Project::default()
        };
        let projects = Some(luned::api::Projects {
            held: Some(luned::api::projects::Held::Kept(
                luned::api::projects::Kept {
                    projects: vec![local_project],
                    version: None,
                },
            )),
        });
        let login = luned::api::Need {
            id: 3,
            project: "lune".to_owned(),
            what: "token expired".to_owned(),
            action: "gh auth login".to_owned(),
            since: None,
        };
        let far_host = luned::api::remote::Host {
            projects: projects.clone(),
            needs: vec![
                luned::api::Need {
                    id: 5,
                    project: "main".to_owned(),
                    what: "disk full".to_owned(),
                    action: "clean /tmp".to_owned(),
                    since: None,
                },
                login.clone(),
            ],
            ..luned::api::remote::Host::default()
        };
        let host = luned::api::Host {
            projects,
            needs: vec![login],
            remotes: vec![luned::api::Remote {
                destination: "devbox".to_owned(),
                reached: Some(luned::api::remote::Reached::Host(far_host)),
            }],
            ..luned::api::Host::default()
        };

        let asks = asks_of(&host);
        assert_eq!(asks.len(), 3);
        let shown = Shown::Reached {
            items: Vec::new(),
            asks,
        };
        assert_eq!(shown.title().as_deref(), Some("3"));
        let entries = shown.entries();
        let Entry::Sub(local_title, local_inside) = &entries[0] else {
            panic!("local ask must be an enabled submenu");
        };
        assert_eq!(
            local_title,
            "lune needs you: token expired — do: gh auth login"
        );
        assert_eq!(local_inside.len(), 2);
        assert_eq!(
            local_inside[0],
            SubEntry::Pick(
                "Go to orchestrator".to_owned(),
                Pick::Go {
                    going: Goes {
                        on: Machine::Local,
                        project: ProjectId::of(2).expect("project id"),
                        worktree: WorktreeId::of(20).expect("worktree id"),
                        view: Some(ViewId::of(22).expect("view id")),
                    },
                    opens: Some(PathBuf::from("/w/lune/main")),
                    need: NonZeroU32::new(3),
                }
            )
        );
        assert_eq!(
            local_inside[1],
            SubEntry::Pick(
                "Mark done".to_owned(),
                Pick::Done {
                    on: Machine::Local,
                    id: NonZeroU32::new(3).unwrap(),
                }
            )
        );

        let Entry::Sub(remote_title, remote_inside) = &entries[1] else {
            panic!("remote ask must be an enabled submenu");
        };
        assert_eq!(
            remote_title,
            "devbox: main needs you: disk full — do: clean /tmp"
        );
        assert_eq!(
            remote_inside,
            &[SubEntry::Pick(
                "Mark done".to_owned(),
                Pick::Done {
                    on: Machine::Remote("devbox".parse().expect("valid destination")),
                    id: NonZeroU32::new(5).unwrap(),
                }
            )]
        );
        let Entry::Sub(_, linked) = &entries[2] else {
            panic!("remote project need must be an enabled submenu");
        };
        let SubEntry::Pick(_, Pick::Go { going, opens, need }) = &linked[0] else {
            panic!("remote project need must jump to its orchestrator");
        };
        assert_eq!(going.on, Machine::Remote("devbox".parse().unwrap()));
        assert_eq!(going.view, ViewId::of(22));
        assert_eq!(*opens, None);
        assert_eq!(*need, NonZeroU32::new(3));
        assert_ne!(
            Pick::Done {
                on: Machine::Local,
                id: NonZeroU32::new(3).unwrap(),
            }
            .key(),
            Pick::Done {
                on: Machine::Remote("here".parse().expect("valid destination")),
                id: NonZeroU32::new(3).unwrap(),
            }
            .key()
        );
    }

    #[test]
    fn needs_sharing_an_orchestrator_keep_distinct_menu_keys() {
        let orchestrator = Orchestrator {
            on: Machine::Local,
            project: ProjectId::of(1).unwrap(),
            worktree: WorktreeId::of(2).unwrap(),
            view: view(3, "●", "Orchestrator"),
            waiting: true,
            folder: None,
        };
        let ask = |id| Ask {
            on: Machine::Local,
            id: NonZeroU32::new(id).unwrap(),
            title: format!("request {id}"),
            orchestrator: Some(NeedView {
                project: orchestrator.project,
                worktree: orchestrator.worktree,
                view: orchestrator.view.id,
                folder: None,
            }),
        };
        let mut asks = vec![ask(1), ask(2)];
        let first = keys(&[asks[0].entry()]);
        asks.reverse();
        let shown = Shown::Reached {
            items: vec![Item::Orchestrator(orchestrator)],
            asks,
        };
        let all = keys(&shown.entries());
        assert_eq!(all.len(), 6);
        assert_eq!(&all[2..4], first);
        assert_eq!(
            all.iter().collect::<std::collections::HashSet<_>>().len(),
            all.len()
        );
    }

    #[test]
    fn opened_fails_fast_when_launched_terminal_exits_non_zero() {
        fn launch_failing(_folder: Option<&Path>) -> Result<Launched, String> {
            let spec = crate::terminal::LaunchSpec {
                program: std::ffi::OsString::from("/bin/sh"),
                args: vec![
                    std::ffi::OsString::from("-c"),
                    std::ffi::OsString::from("exit 7"),
                ],
                cwd: None,
                env: Vec::new(),
                env_remove: Vec::new(),
                display_name: "broken-term".to_owned(),
            };
            Launched::from_spec(&spec, |_| {})
        }

        let folder = tempfile::tempdir().expect("tempdir");
        let opening = Opening::new();
        let Ok(Told::Opens(opener)) = opening.tell(folder.path(), goes(5)) else {
            panic!("with no lune listening, a click opens one");
        };
        let began = lune_waits::Began::now();
        let mut launched = launch_failing(None).expect("spawn failing shell");
        let err = loop {
            match launched.check_startup() {
                Ok(()) => std::thread::yield_now(),
                Err(why) => break why,
            }
            assert!(
                began.lasted().is_under(lune_waits::OUTLASTING),
                "failing process should exit promptly"
            );
        };
        assert!(err.contains("broken-term"), "{err}");
        assert!(err.contains("exited with"), "{err}");
        drop(opener);
        assert!(
            matches!(opening.tell(folder.path(), goes(6)), Ok(Told::Opens(_))),
            "dropping opener after failure frees the slot"
        );
    }
}

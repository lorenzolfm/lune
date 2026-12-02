use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lune_domain::projects::{ProjectId, ViewId, WorktreeId};

use crate::machines::Machine;
use crate::peers::{self, Goes};

const UNREACHED: &str = "⊘";

const GAP: &str = "  ";

pub const ICON_PIXELS: u32 = 36;

const ICON_BYTES: usize = ICON_PIXELS as usize * ICON_PIXELS as usize * 4;

const SAMPLES: u32 = 4;

const _: () = assert!(ICON_PIXELS > 0);
const _: () = assert!(SAMPLES > 0);

const UNPOISONED: &str = "the tray aborts on a panic, so no lock is left poisoned";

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Reaching,
    Reached,
    Lost(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub reach: Reach,
    pub worktrees: Vec<Worktree>,
}

impl Shown {
    #[must_use]
    pub fn reaching() -> Shown {
        Shown {
            reach: Reach::Reaching,
            worktrees: Vec::new(),
        }
    }

    #[must_use]
    pub fn waiting(&self) -> usize {
        self.worktrees.iter().map(|worktree| worktree.waiting).sum()
    }

    #[must_use]
    pub fn title(&self) -> Option<String> {
        match (&self.reach, self.waiting()) {
            (Reach::Lost(_), _) => Some(UNREACHED.to_owned()),
            (Reach::Reaching | Reach::Reached, 0) => None,
            (Reach::Reaching | Reach::Reached, waiting) => Some(waiting.to_string()),
        }
    }

    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        let mut entries = Vec::new();
        match &self.reach {
            Reach::Reaching => entries.push(Entry::Line("Reaching luned…".to_owned())),
            Reach::Lost(why) => entries.push(Entry::Line(format!("luned is not reached: {why}"))),
            Reach::Reached => {}
        }
        if !entries.is_empty() && !self.worktrees.is_empty() {
            entries.push(Entry::Gap);
        }
        let (first, rest): (Vec<_>, Vec<_>) = self
            .worktrees
            .iter()
            .partition(|worktree| worktree.needs_you);
        entries.extend(first.iter().map(|worktree| submenu(worktree)));
        if !first.is_empty() && !rest.is_empty() {
            entries.push(Entry::Gap);
        }
        entries.extend(rest.iter().map(|worktree| submenu(worktree)));
        if self.worktrees.is_empty() && self.reach == Reach::Reached {
            entries.push(Entry::Line("No worktree is open".to_owned()));
        }
        entries.push(Entry::Gap);
        entries.push(Entry::Pick("Quit the tray".to_owned(), Pick::Quit));
        entries
    }
}

fn submenu(worktree: &Worktree) -> Entry {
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
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubEntry {
    Pick(String, Pick),
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Go { going: Goes, opens: Option<PathBuf> },
    Quit,
}

impl Pick {
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Pick::Go { going, .. } => going.said().trim_end().to_owned(),
            Pick::Quit => "quit".to_owned(),
        }
    }
}

pub struct Latest<T> {
    waiting: Mutex<Option<T>>,
}

#[must_use]
pub struct Due(());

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

#[must_use]
pub fn moon() -> Vec<u8> {
    let side = f64::from(ICON_PIXELS);
    let (radius, centre) = (side * 0.42, side * 0.5);
    let bite = (radius * 0.82, centre + radius * 0.5, centre - radius * 0.32);
    let inside =
        |x: f64, y: f64, (r, cx, cy): (f64, f64, f64)| (x - cx).powi(2) + (y - cy).powi(2) <= r * r;
    let per = f64::from(SAMPLES);
    let mut rgba = Vec::with_capacity(ICON_BYTES);
    for row in 0..ICON_PIXELS {
        for column in 0..ICON_PIXELS {
            let mut lit = 0_u32;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = f64::from(column) + (f64::from(sx) + 0.5) / per;
                    let y = f64::from(row) + (f64::from(sy) + 0.5) / per;
                    let lit_here = inside(x, y, (radius, centre, centre)) && !inside(x, y, bite);
                    lit += u32::from(lit_here);
                }
            }
            let alpha = u8::try_from(lit * 255 / (SAMPLES * SAMPLES))
                .expect("a pixel lit by every sample has an alpha of 255");
            rgba.extend([0, 0, 0, alpha]);
        }
    }
    assert_eq!(rgba.len(), ICON_BYTES, "four bytes a pixel");
    rgba
}

#[cfg(target_os = "macos")]
pub use mac::run;

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode, Stdio};
    use std::sync::mpsc::RecvTimeoutError;
    use std::thread;
    use std::time::{Duration, SystemTime};

    use dispatch2::DispatchQueue;
    use luned::LocalWatch;
    use luned::log::{self, Process};
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use ratatui::layout::Rect;
    use tray_icon::menu::{
        IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
    };
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::{
        Due, Entry, ICON_PIXELS, Latest, Opener, Opening, Pick, Polled, Reach, Shown, SubEntry,
        Told,
    };
    use crate::agents::Kept;
    use crate::clock::Moment;
    use crate::desktop::TERMINAL;
    use crate::folds::Folds;
    use crate::host::Event;
    use crate::machines;
    use crate::news::{self, News};
    use crate::peers::Goes;
    use crate::sidebar::Sidebar;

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

    struct Bar {
        tray: TrayIcon,
        picks: HashMap<MenuId, Pick>,
        folder: PathBuf,
    }

    thread_local! {
        static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    }

    static SHOWN: Latest<Shown> = Latest::new();

    static OPENING: Opening = Opening::new();

    pub fn run(folder: &Path) -> ExitCode {
        let Some(main) = MainThreadMarker::new() else {
            eprintln!("lune: the tray runs on the main thread");
            return ExitCode::FAILURE;
        };
        if let Err(why) = log::start(Process::Lune) {
            eprintln!("lune: the tray keeps no log: {why}");
        }
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            log::panicked(panic);
            report(panic);
            std::process::abort();
        }));
        let app = NSApplication::sharedApplication(main);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let at = folder.to_owned();
        DispatchQueue::main().exec_async(move || {
            if let Err(why) = put(at) {
                eprintln!("lune: the tray: {why}");
                std::process::exit(1);
            }
        });
        MenuEvent::set_event_handler(Some(|event: MenuEvent| {
            DispatchQueue::main().exec_async(move || picked(&event.id));
        }));
        watch(folder.to_owned());
        app.run();
        ExitCode::SUCCESS
    }

    fn put(folder: PathBuf) -> Result<(), String> {
        let icon = Icon::from_rgba(super::moon(), ICON_PIXELS, ICON_PIXELS)
            .map_err(|error| error.to_string())?;
        let (menu, picks) = menu_of(&Shown::reaching().entries())?;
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
            });
        });
        Ok(())
    }

    fn tell(shown: Shown) {
        if let Some(due) = SHOWN.put(shown) {
            DispatchQueue::main().exec_async(move || show(due));
        }
    }

    fn show(due: Due) {
        let shown = SHOWN.take(due);
        BAR.with_borrow_mut(|bar| {
            let bar = bar.as_mut().expect("the bar is put before the first show");
            match menu_of(&shown.entries()) {
                Ok((menu, picks)) => {
                    bar.tray.set_menu(Some(Box::new(menu)));
                    bar.picks = picks;
                }
                Err(why) => log::say(&format!("the tray's menu: {why}")),
            }
            bar.tray.set_title(shown.title());
        });
    }

    fn picked(id: &MenuId) {
        let (pick, folder) = BAR.with_borrow(|bar| {
            let bar = bar
                .as_ref()
                .expect("the bar is put before its menu is clicked");
            (bar.picks.get(id).cloned(), bar.folder.clone())
        });
        match pick {
            Some(Pick::Go { going, opens }) => go(folder, going, opens),
            Some(Pick::Quit) => quit(),
            None => log::say(&format!("the tray's menu holds no {:?}", id.as_ref())),
        }
    }

    fn quit() {
        let main = MainThreadMarker::new().expect("the tray quits from the main thread");
        NSApplication::sharedApplication(main).terminate(None);
    }

    fn watch(folder: PathBuf) {
        thread::spawn(move || {
            let (events, heard) = crate::host::events();
            let _watch = crate::watch::start(folder.clone(), events.to_loop(), LocalWatch::Stays);
            let news = News::within(&folder);
            let news_watched = news::watch(&news, events.to_loop());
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
            let mut reach = Reach::Reaching;
            let mut told: Option<Shown> = None;
            loop {
                let now = Moment::now();
                let wait = sidebar
                    .due(now)
                    .map_or(AGES, |due| due.saturating_duration_since(now.steady))
                    .min(AGES);
                match heard.recv_timeout(wait) {
                    Ok(Event::Daemon(Ok(host))) => {
                        sidebar.heard(host, SystemTime::now());
                        reach = Reach::Reached;
                    }
                    Ok(Event::Daemon(Err(why))) => {
                        let _ = sidebar.lost(why.clone());
                        reach = Reach::Lost(why);
                    }
                    Ok(Event::News) => {
                        let _ = sidebar.reread(SystemTime::now());
                    }
                    Ok(_) => {}
                    Err(RecvTimeoutError::Timeout) => {
                        let _ = sidebar.ticked(Moment::now(), false);
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        unreachable!("the watch of luned holds a sender for as long as it runs")
                    }
                }
                let shown = Shown {
                    reach: reach.clone(),
                    worktrees: sidebar.tray(SystemTime::now()),
                };
                if told.as_ref() != Some(&shown) {
                    tell(shown.clone());
                    told = Some(shown);
                }
            }
        });
    }

    fn go(folder: PathBuf, going: Goes, opens: Option<PathBuf>) {
        let slot = match crate::jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                log::say(&format!("the tray tells no lune where to go: {busy}"));
                return;
            }
        };
        slot.run(move || match OPENING.tell(&folder, going) {
            Ok(Told::Went) => activate(),
            Ok(Told::Redirected) => {}
            Ok(Told::Opens(opener)) => {
                if let Err(why) = opened(&folder, opens.as_deref(), opener) {
                    log::say(&format!("the tray opens no lune: {why}"));
                }
            }
            Err(error) => log::say(&format!("the tray tells no lune where to go: {error}")),
        });
    }

    fn opened(
        folder: &Path,
        opens: Option<&Path>,
        mut opener: Opener<'static>,
    ) -> Result<(), String> {
        open(opens)?;
        for _ in 0..TRIES {
            thread::sleep(AGAIN);
            let polled = opener
                .poll(folder)
                .map_err(|error| format!("the opened lune is not told: {error}"))?;
            match polled {
                Polled::Told => return Ok(()),
                Polled::Waiting(waiting) => opener = waiting,
            }
        }
        Err(format!(
            "the opened lune did not listen within {}s",
            OPENS_WITHIN.as_secs()
        ))
    }

    fn menu_of(entries: &[Entry]) -> Result<(Menu, HashMap<MenuId, Pick>), String> {
        let menu = Menu::new();
        let mut picks = HashMap::new();
        for entry in entries {
            let item: Box<dyn IsMenuItem> = match entry {
                Entry::Line(text) => Box::new(MenuItem::new(text, false, None)),
                Entry::Pick(text, pick) => Box::new(pick_item(text, pick, &mut picks)),
                Entry::Sub(text, inside) => Box::new(submenu_of(text, inside, &mut picks)?),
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

    fn pick_item(text: &str, pick: &Pick, picks: &mut HashMap<MenuId, Pick>) -> MenuItem {
        let item = MenuItem::with_id(pick.key(), text, true, None);
        let replaced = picks.insert(item.id().clone(), pick.clone());
        assert!(
            replaced.is_none(),
            "each pick in a menu has a key of its own"
        );
        item
    }

    fn activate() {
        if let Err(why) = ran(Command::new("open").args(["-b", TERMINAL])) {
            log::say(&format!("the tray brings no terminal forward: {why}"));
        }
    }

    fn open(folder: Option<&Path>) -> Result<(), String> {
        let lune = std::env::current_exe().map_err(|error| error.to_string())?;
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
        let quoted = format!("exec '{}'", lune.to_string_lossy().replace('\'', r"'\''"));
        let mut open = Command::new("open");
        open.args(["-n", "-b", TERMINAL, "--args"]);
        if let Some(folder) = folder {
            open.arg(format!("--working-directory={}", folder.display()));
        }
        open.arg("-e").arg(shell).args(["-l", "-c", &quoted]);
        ran(&mut open)
    }

    fn ran(command: &mut Command) -> Result<(), String> {
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| format!("open: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("open {status}"))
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
                Entry::Line(text) | Entry::Pick(text, _) | Entry::Sub(text, _) => text.clone(),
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
        let shown = Shown {
            reach: Reach::Reached,
            worktrees: vec![
                worktree(3, "lune/main", false, Vec::new()),
                worktree(
                    2,
                    "lune/issue-129",
                    true,
                    vec![view(5, "●", "fix the tray")],
                ),
            ],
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
                Entry::Line(_) | Entry::Gap => {}
            }
        }
        keys
    }

    #[test]
    fn each_pick_keeps_a_key_of_its_own_from_one_menu_to_the_next() {
        let fish = |id| view(id, "$", "fish");
        let shown = Shown {
            reach: Reach::Reached,
            worktrees: vec![
                worktree(2, "lune/issue-129", false, vec![fish(5), fish(6)]),
                worktree(3, "lune/main", false, vec![fish(5)]),
            ],
        };
        let said = keys(&shown.entries());
        assert_eq!(said, keys(&shown.entries()));
        let distinct: std::collections::HashSet<_> = said.iter().collect();
        assert_eq!(distinct.len(), said.len(), "{said:?}");
        assert_eq!(said.len(), 6);
    }

    #[test]
    fn the_title_counts_what_waits_and_crosses_out_a_lost_luned() {
        let mut shown = Shown::reaching();
        assert_eq!(shown.title(), None);
        assert_eq!(titles(&shown.entries())[0], "Reaching luned…");
        shown.reach = Reach::Reached;
        assert_eq!(
            titles(&shown.entries()),
            ["No worktree is open", "─", "Quit the tray"]
        );
        let mut waits = |id, waiting| {
            let mut waits = worktree(id, "lune/main", true, Vec::new());
            waits.waiting = waiting;
            shown.worktrees.push(waits);
        };
        waits(2, 1);
        waits(3, 2);
        assert_eq!(shown.title().as_deref(), Some("3"));
        shown.reach = Reach::Lost("no socket".to_owned());
        assert_eq!(shown.title().as_deref(), Some(UNREACHED));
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
            lune_waits::Patience::begun().heard_first("where to go", &heard, |event| match event {
                crate::host::Event::Goes(going) => Some(going),
                _ => None,
            });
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
}

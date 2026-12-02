use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::projects::{ProjectId, ViewId, WorktreeId};
use luned::LocalWatch;
use luned::log::{self, Process};
use ratatui::layout::Rect;

use crate::agents::Kept;
use crate::clock::Moment;
use crate::folds::Folds;
use crate::host::Event;
use crate::machines::{self, Machine};
use crate::news::{self, News};
use crate::peers::{self, Goes};
use crate::sidebar::Sidebar;

const UNREACHED: &str = "⊘";

const GAP: &str = "  ";

#[cfg(any(target_os = "macos", test))]
pub const ICON_PIXELS: u32 = 36;

#[cfg(any(target_os = "macos", test))]
const ICON_BYTES: usize = ICON_PIXELS as usize * ICON_PIXELS as usize * 4;

const SAMPLES: u32 = 4;

#[cfg(any(target_os = "macos", test))]
const _: () = assert!(ICON_PIXELS > 0);
const _: () = assert!(SAMPLES > 0);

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
    pub fn badge(&self) -> Badge {
        match (&self.reach, NonZeroUsize::new(self.waiting())) {
            (Reach::Lost(_), _) => Badge::Lost,
            (Reach::Reaching | Reach::Reached, None) => Badge::Quiet,
            (Reach::Reaching | Reach::Reached, Some(waiting)) => Badge::Waiting(waiting),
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

#[cfg(any(target_os = "macos", test))]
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

fn watch(folder: PathBuf, mut tell: impl FnMut(Shown) + Send + 'static) {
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

fn go(
    folder: PathBuf,
    going: Goes,
    opens: Option<PathBuf>,
    activate: fn(),
    launch: fn(Option<&Path>) -> Result<(), String>,
) {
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
            if let Err(why) = opened(&folder, opens.as_deref(), opener, launch) {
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
    launch: fn(Option<&Path>) -> Result<(), String>,
) -> Result<(), String> {
    launch(opens)?;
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

fn moon_mask(pixels: u32) -> Vec<u8> {
    assert!(pixels > 0, "a moon has positive size");
    let side = f64::from(pixels);
    let (radius, centre) = (side * 0.42, side * 0.5);
    let bite = (radius * 0.82, centre + radius * 0.5, centre - radius * 0.32);
    let inside =
        |x: f64, y: f64, (r, cx, cy): (f64, f64, f64)| (x - cx).powi(2) + (y - cy).powi(2) <= r * r;
    let per = f64::from(SAMPLES);
    let count = pixels as usize * pixels as usize;
    let mut mask = Vec::with_capacity(count);
    for row in 0..pixels {
        for column in 0..pixels {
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
            mask.push(alpha);
        }
    }
    assert_eq!(mask.len(), count, "one alpha byte a pixel");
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
    use lune_protocol::moonlight::{self, Rgb};

    use super::{Badge, SAMPLES, UNREACHED, moon_mask};

    pub const HEIGHT: u32 = 20;

    pub const MOON_COLOUR: Rgb = moonlight::ACCENT;
    pub const WAITING_COLOUR: Rgb = moonlight::YELLOW;
    pub const UNREACHED_COLOUR: Rgb = moonlight::RED;

    const BADGE_GAP: f64 = 2.0;
    const BADGE_TAIL: f64 = 2.0;
    const GLYPH_TOP: f64 = 4.4;
    const GLYPH_BOTTOM: f64 = 15.6;
    const GLYPH_HEIGHT: f64 = GLYPH_BOTTOM - GLYPH_TOP;
    const GLYPH_MID: f64 = f64::midpoint(GLYPH_TOP, GLYPH_BOTTOM);
    const DIGIT_WIDTH: f64 = 6.6;
    const ONE_WIDTH: f64 = 5.0;
    const DIGIT_SPACING: f64 = 3.2;
    const LOST_WIDTH: f64 = 10.0;
    const HALF_STROKE: f64 = 0.85;

    const _: () = assert!(HEIGHT > 0);
    const _: () = assert!(GLYPH_BOTTOM > GLYPH_TOP);

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Pixmap {
        pub width: u32,
        pub height: u32,
        pub argb32: Vec<u8>,
    }

    #[must_use]
    pub fn render(badge: Badge) -> Pixmap {
        let mask = moon_mask(HEIGHT);
        let (text, colour) = match badge {
            Badge::Quiet => (String::new(), WAITING_COLOUR),
            Badge::Waiting(count) => (count.to_string(), WAITING_COLOUR),
            Badge::Lost => (UNREACHED.to_owned(), UNREACHED_COLOUR),
        };
        let glyphs: Vec<char> = text.chars().collect();
        let width = if glyphs.is_empty() {
            HEIGHT
        } else {
            let advance: f64 = glyphs
                .iter()
                .enumerate()
                .map(|(index, &ch)| {
                    let gap = if index == 0 { 0.0 } else { DIGIT_SPACING };
                    gap + glyph_width(ch)
                })
                .sum();
            (f64::from(HEIGHT) + BADGE_GAP + advance + BADGE_TAIL).ceil() as u32
        };

        let mut argb32 = vec![0_u8; width as usize * HEIGHT as usize * 4];
        let mut put = |x: u32, y: u32, alpha: u8, rgb: Rgb| {
            let offset = (y as usize * width as usize + x as usize) * 4;
            if alpha > argb32[offset] {
                argb32[offset] = alpha;
                argb32[offset + 1] = rgb.red;
                argb32[offset + 2] = rgb.green;
                argb32[offset + 3] = rgb.blue;
            }
        };

        for row in 0..HEIGHT {
            for column in 0..HEIGHT {
                let alpha = mask[(row * HEIGHT + column) as usize];
                if alpha > 0 {
                    put(column, row, alpha, MOON_COLOUR);
                }
            }
        }

        if !glyphs.is_empty() {
            let per = f64::from(SAMPLES);
            let mut cursor = f64::from(HEIGHT) + BADGE_GAP;
            for ch in glyphs {
                let gw = glyph_width(ch);
                let x_start = ((cursor - HALF_STROKE - 1.0).floor().max(f64::from(HEIGHT))) as u32;
                let x_end = ((cursor + gw + HALF_STROKE + 1.0)
                    .ceil()
                    .min(f64::from(width))) as u32;
                for row in 0..HEIGHT {
                    for column in x_start..x_end {
                        let mut lit = 0_u32;
                        for sy in 0..SAMPLES {
                            for sx in 0..SAMPLES {
                                let x = f64::from(column) + (f64::from(sx) + 0.5) / per - cursor;
                                let y = f64::from(row) + (f64::from(sy) + 0.5) / per;
                                if glyph_distance(ch, x, y) <= HALF_STROKE {
                                    lit += 1;
                                }
                            }
                        }
                        if lit > 0 {
                            let alpha = u8::try_from(lit * 255 / (SAMPLES * SAMPLES))
                                .expect("a pixel lit by every sample has an alpha of 255");
                            put(column, row, alpha, colour);
                        }
                    }
                }
                cursor += gw + DIGIT_SPACING;
            }
        }

        assert_eq!(
            argb32.len(),
            width as usize * HEIGHT as usize * 4,
            "four bytes a pixel"
        );
        Pixmap {
            width,
            height: HEIGHT,
            argb32,
        }
    }

    fn glyph_width(ch: char) -> f64 {
        match ch {
            '1' => ONE_WIDTH,
            '⊘' => LOST_WIDTH,
            _ => DIGIT_WIDTH,
        }
    }

    fn glyph_distance(ch: char, x: f64, y: f64) -> f64 {
        let w = DIGIT_WIDTH;
        let cx = w * 0.5;
        let top = GLYPH_TOP;
        let bot = GLYPH_BOTTOM;
        match ch {
            '0' => {
                let r = cx;
                dist_arc(x, y, cx, top + r, r, 180.0, 360.0)
                    .min(dist_arc(x, y, cx, bot - r, r, 0.0, 180.0))
                    .min(dist_segment(x, y, 0.0, top + r, 0.0, bot - r))
                    .min(dist_segment(x, y, w, top + r, w, bot - r))
            }
            '1' => {
                let stem = ONE_WIDTH * 0.55;
                dist_segment(x, y, stem, top, stem, bot)
                    .min(dist_segment(x, y, stem, top, stem - 2.3, top + 2.2))
                    .min(dist_segment(x, y, stem - 2.2, bot, stem + 2.1, bot))
            }
            '2' => {
                let r = 3.2;
                let cy = top + r;
                let end = 28.0_f64.to_radians();
                let ex = cx + r * end.cos();
                let ey = cy + r * end.sin();
                dist_arc(x, y, cx, cy, r, 195.0, 388.0)
                    .min(dist_segment(x, y, ex, ey, 0.1, bot))
                    .min(dist_segment(x, y, 0.1, bot, w, bot))
            }
            '3' => {
                let r1 = 2.65;
                let r2 = 2.95;
                let mid = top + r1 * 2.0;
                dist_arc(x, y, cx, top + r1, r1, 205.0, 450.0)
                    .min(dist_arc(x, y, cx, bot - r2, r2, 270.0, 515.0))
                    .min(dist_segment(x, y, cx - 0.9, mid, cx, mid))
            }
            '4' => {
                let stem = w * 0.72;
                let bar = top + GLYPH_HEIGHT * 0.66;
                dist_segment(x, y, stem, top, stem, bot)
                    .min(dist_segment(x, y, stem, top, 0.0, bar))
                    .min(dist_segment(x, y, 0.0, bar, w, bar))
            }
            '5' => {
                let r = 3.25;
                let cy = bot - r;
                let start = 225.0_f64.to_radians();
                let sx = cx + r * start.cos();
                let sy = cy + r * start.sin();
                dist_segment(x, y, 0.6, top, w - 0.2, top)
                    .min(dist_segment(x, y, 0.6, top, sx, sy))
                    .min(dist_arc(x, y, cx, cy, r, 225.0, 515.0))
            }
            '6' => six_distance(x, y),
            '7' => {
                dist_segment(x, y, 0.0, top, w, top).min(dist_segment(x, y, w, top, w * 0.30, bot))
            }
            '8' => {
                let r1 = 2.6;
                let r2 = 3.0;
                dist_arc(x, y, cx, top + r1, r1, 0.0, 360.0).min(dist_arc(
                    x,
                    y,
                    cx,
                    bot - r2,
                    r2,
                    0.0,
                    360.0,
                ))
            }
            '9' => six_distance(w - x, top + bot - y),
            '⊘' => {
                let center_x = LOST_WIDTH * 0.5;
                let r = 4.8;
                let slash = r * std::f64::consts::FRAC_1_SQRT_2;
                dist_arc(x, y, center_x, GLYPH_MID, r, 0.0, 360.0).min(dist_segment(
                    x,
                    y,
                    center_x + slash,
                    GLYPH_MID - slash,
                    center_x - slash,
                    GLYPH_MID + slash,
                ))
            }
            _ => f64::INFINITY,
        }
    }

    fn six_distance(x: f64, y: f64) -> f64 {
        let cx = DIGIT_WIDTH * 0.5;
        let r = 3.15;
        let cy = GLYPH_BOTTOM - r;
        let sweep = 8.1;
        dist_arc(x, y, cx, cy, r, 0.0, 360.0).min(dist_arc(
            x,
            y,
            cx - r + sweep,
            cy,
            sweep,
            180.0,
            255.0,
        ))
    }

    fn dist_segment(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
        let dx = bx - ax;
        let dy = by - ay;
        let len_sq = dx * dx + dy * dy;
        if len_sq == 0.0 {
            return (px - ax).hypot(py - ay);
        }
        let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
        (px - (ax + t * dx)).hypot(py - (ay + t * dy))
    }

    fn dist_arc(px: f64, py: f64, cx: f64, cy: f64, r: f64, start_deg: f64, end_deg: f64) -> f64 {
        let span = (end_deg - start_deg).to_radians();
        let start = start_deg.to_radians();
        let rel = ((py - cy).atan2(px - cx) - start).rem_euclid(std::f64::consts::TAU);
        if rel <= span {
            ((px - cx).hypot(py - cy) - r).abs()
        } else {
            let end = end_deg.to_radians();
            let d0 = (px - (cx + r * start.cos())).hypot(py - (cy + r * start.sin()));
            let d1 = (px - (cx + r * end.cos())).hypot(py - (cy + r * end.sin()));
            d0.min(d1)
        }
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
    use std::process::{Command, ExitCode, Stdio};

    use dispatch2::DispatchQueue;
    use luned::log;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use tray_icon::menu::{
        IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
    };
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::{Due, Entry, ICON_PIXELS, Latest, Pick, Shown, SubEntry};
    use crate::desktop::TERMINAL;

    struct Bar {
        tray: TrayIcon,
        picks: HashMap<MenuId, Pick>,
        folder: PathBuf,
    }

    thread_local! {
        static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    }

    static SHOWN: Latest<Shown> = Latest::new();

    pub fn run(folder: &Path) -> ExitCode {
        let Some(main) = MainThreadMarker::new() else {
            eprintln!("lune: the tray runs on the main thread");
            return ExitCode::FAILURE;
        };
        super::start_logging();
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
        super::watch(folder.to_owned(), tell);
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
            Some(Pick::Go { going, opens }) => super::go(folder, going, opens, activate, open),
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

#[cfg(not(target_os = "macos"))]
mod linux {
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode, Stdio};
    use std::sync::Arc;
    use std::thread;

    use ksni::menu::{StandardItem, SubMenu};
    use ksni::{Icon, MenuItem, OfflineReason, Status, Tray, TrayMethods as _};
    use luned::log;
    use tokio::sync::mpsc::{self, UnboundedSender};

    use super::pixmap::{self, Pixmap};
    use super::{Badge, Due, Entry, Latest, Pick, Reach, Shown, SubEntry, dbusmenu_label};
    use crate::desktop;

    const TERMINAL: &str = "ghostty";

    enum Wake {
        Show(Due),
        Quit,
    }

    struct LuneTray {
        shown: Shown,
        folder: PathBuf,
        wakes: UnboundedSender<Wake>,
    }

    impl LuneTray {
        fn pick(&self, pick: Pick) {
            match pick {
                Pick::Go { going, opens } => {
                    super::go(self.folder.clone(), going, opens, || {}, open);
                }
                Pick::Quit => {
                    let _ = self.wakes.send(Wake::Quit);
                }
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
            vec![icon_of(self.shown.badge())]
        }

        fn title(&self) -> String {
            tray_title(&self.shown)
        }

        fn status(&self) -> Status {
            if self.shown.badge().needs_attention() {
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
            menu_items(&self.shown.entries())
        }
    }

    pub fn run(folder: &Path) -> ExitCode {
        super::start_logging();
        let latest = Arc::new(Latest::new());
        let (wakes, mut waking) = mpsc::unbounded_channel();
        let tray = LuneTray {
            shown: Shown::reaching(),
            folder: folder.to_owned(),
            wakes: wakes.clone(),
        };
        luned::tasks::shared().block_on(async move {
            let handle = match tray.assume_sni_available(true).spawn().await {
                Ok(handle) => handle,
                Err(error) => {
                    eprintln!("lune: the tray: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let updating = Arc::clone(&latest);
            super::watch(folder.to_owned(), move |shown| {
                if let Some(due) = updating.put(shown) {
                    let _ = wakes.send(Wake::Show(due));
                }
            });
            while let Some(wake) = waking.recv().await {
                match wake {
                    Wake::Show(due) => {
                        let shown = latest.take(due);
                        if handle
                            .update(move |tray| tray.shown = shown)
                            .await
                            .is_none()
                        {
                            eprintln!("lune: the tray service stopped");
                            return ExitCode::FAILURE;
                        }
                    }
                    Wake::Quit => {
                        handle.shutdown().await;
                        return ExitCode::SUCCESS;
                    }
                }
            }
            ExitCode::FAILURE
        })
    }

    fn icon_of(badge: Badge) -> Icon {
        let Pixmap {
            width,
            height,
            argb32,
        } = pixmap::render(badge);
        Icon {
            width: i32::try_from(width).expect("icon width fits i32"),
            height: i32::try_from(height).expect("icon height fits i32"),
            data: argb32,
        }
    }

    fn tray_title(shown: &Shown) -> String {
        match &shown.reach {
            Reach::Reaching => "lune — reaching luned".to_owned(),
            Reach::Lost(why) => format!("lune — {why}"),
            Reach::Reached => match shown.badge() {
                Badge::Waiting(count) => format!("lune — {count} waiting"),
                Badge::Quiet | Badge::Lost => "lune — nothing waiting".to_owned(),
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
                ..Default::default()
            }
            .into(),
            Entry::Pick(text, pick) => pick_item(text, pick),
            Entry::Sub(text, inside) => SubMenu {
                label: dbusmenu_label(text),
                enabled: true,
                submenu: inside.iter().map(sub_entry_item).collect(),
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

    fn pick_item(text: &str, pick: &Pick) -> MenuItem<LuneTray> {
        let pick = pick.clone();
        StandardItem {
            label: dbusmenu_label(text),
            enabled: true,
            activate: Box::new(move |tray: &mut LuneTray| tray.pick(pick.clone())),
            ..Default::default()
        }
        .into()
    }

    fn open(folder: Option<&Path>) -> Result<(), String> {
        let lune = std::env::current_exe().map_err(|error| error.to_string())?;
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let quoted = format!("exec '{}'", lune.to_string_lossy().replace('\'', r"'\''"));
        let mut command = Command::new(TERMINAL);
        if let Some(display) = desktop::wayland_display() {
            command.env(desktop::WAYLAND_DISPLAY, display);
        }
        if let Some(signature) = desktop::hypr_signature() {
            command.env(desktop::HYPRLAND_SIGNATURE, signature);
        }
        if let Some(folder) = folder {
            command.arg(format!("--working-directory={}", folder.display()));
        }
        command.arg("-e").arg(shell).args(["-l", "-c", &quoted]);
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("{TERMINAL}: {error}"))?;
        thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sample_tray(shown: Shown) -> LuneTray {
            let (wakes, _) = mpsc::unbounded_channel();
            LuneTray {
                shown,
                folder: PathBuf::from("/tmp"),
                wakes,
            }
        }

        #[test]
        fn the_sni_item_never_sets_icon_name_or_passive_status() {
            let mut tray = sample_tray(Shown::reaching());
            assert_eq!(tray.id(), "lune-tray");
            assert_eq!(tray.icon_name(), "");
            assert_eq!(tray.status(), Status::Active);
            assert_eq!(tray.title(), "lune — reaching luned");

            tray.shown.reach = Reach::Reached;
            assert_eq!(tray.icon_name(), "");
            assert_eq!(tray.status(), Status::Active);
            assert_eq!(tray.title(), "lune — nothing waiting");

            tray.shown.worktrees.push(super::super::Worktree {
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
            });
            assert_eq!(tray.status(), Status::NeedsAttention);
            assert_eq!(tray.title(), "lune — 2 waiting");

            tray.shown.reach = Reach::Lost("no socket".to_owned());
            assert_eq!(tray.status(), Status::NeedsAttention);
            assert_eq!(tray.title(), "lune — no socket");
        }

        #[test]
        fn dbusmenu_builds_submenus_separators_notes_and_escapes_underscores() {
            let shown = Shown {
                reach: Reach::Reached,
                worktrees: vec![super::super::Worktree {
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
                }],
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
        assert_eq!(shown.badge(), Badge::Quiet);
        assert!(!shown.badge().needs_attention());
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
        assert_eq!(
            shown.badge(),
            Badge::Waiting(NonZeroUsize::new(3).expect("nonzero"))
        );
        assert!(shown.badge().needs_attention());
        shown.reach = Reach::Lost("no socket".to_owned());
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

    #[test]
    fn the_waybar_pixmap_stays_at_icon_height_and_widens_for_badges() {
        let quiet = pixmap::render(Badge::Quiet);
        let one = pixmap::render(Badge::Waiting(NonZeroUsize::new(1).expect("nonzero")));
        let twelve = pixmap::render(Badge::Waiting(NonZeroUsize::new(12).expect("nonzero")));
        let lost = pixmap::render(Badge::Lost);

        assert_eq!(quiet.height, pixmap::HEIGHT);
        assert_eq!(quiet.width, pixmap::HEIGHT);
        assert_eq!(one.height, pixmap::HEIGHT);
        assert_eq!(twelve.height, pixmap::HEIGHT);
        assert_eq!(lost.height, pixmap::HEIGHT);
        assert!(one.width > quiet.width);
        assert!(twelve.width > one.width);
        assert!(lost.width > quiet.width);
    }

    #[test]
    fn the_waybar_pixmap_uses_straight_alpha_argb32_and_moonlight_colours() {
        let waiting = pixmap::render(Badge::Waiting(NonZeroUsize::new(3).expect("nonzero")));
        let lost = pixmap::render(Badge::Lost);

        let has_colour = |icon: &pixmap::Pixmap, want: lune_protocol::moonlight::Rgb| {
            icon.argb32.as_chunks::<4>().0.iter().any(|px| {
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
            waiting.argb32.as_chunks::<4>().0.iter().any(|px| {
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
                    let a = (y * quiet.width as usize + x) * 4;
                    let b = (y * badged.width as usize + x) * 4;
                    assert_eq!(
                        quiet.argb32[a..a + 4],
                        badged.argb32[b..b + 4],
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
            let badge_pixels: usize = (0..icon.height as usize)
                .flat_map(|y| {
                    (pixmap::HEIGHT as usize..icon.width as usize)
                        .map(move |x| (y * icon.width as usize + x) * 4)
                })
                .filter(|&offset| icon.argb32[offset] > 128)
                .count();
            assert!(
                badge_pixels >= 20,
                "badge {n} drew only {badge_pixels} solid pixels"
            );
            rendered.push(icon.argb32);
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
}

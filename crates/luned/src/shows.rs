use std::collections::BTreeSet;
use std::iter;
use std::num::NonZeroU64;
use std::pin::pin;

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Arranged, Dir, Opens, Size, ViewId, WorktreeId};
use lune_domain::projects::{FRAME_CELLS, LAYOUT_VIEWS_MAX};
use lune_protocol::diff::RelativePath;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Code, Status};

use crate::api::{self, show_request, show_response};
use crate::folder::Folder;
use crate::remote::Destination;
use crate::streams::{self, Dropped, Inbox, Next, Outbox};
use crate::tasks;

const SAID_MAX: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AskNumber(NonZeroU64);

impl AskNumber {
    pub const HELLO: AskNumber = AskNumber(NonZeroU64::new(1).expect("hello ask number is 1"));

    #[must_use]
    pub const fn of(number: u64) -> Option<AskNumber> {
        match NonZeroU64::new(number) {
            Some(number) => Some(AskNumber(number)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }

    #[must_use]
    pub const fn wire(number: Option<AskNumber>) -> u64 {
        match number {
            Some(number) => number.get(),
            None => 0,
        }
    }

    fn next(self) -> AskNumber {
        let next = self.0.checked_add(1).expect("asks fit in u64");
        assert!(
            next.get() > Self::HELLO.get(),
            "awaited asks count up past hello"
        );
        AskNumber(next)
    }
}

const _: () = assert!(AskNumber::HELLO.get() == 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Echoed {
    Unnumbered,
    Through(AskNumber),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PeerEcho {
    Unheard,
    Unnumbered,
    Numbered(AskNumber),
}

impl PeerEcho {
    fn hear(&mut self, wire: u64, sent_max: AskNumber) -> Result<Echoed, String> {
        match (*self, AskNumber::of(wire)) {
            (PeerEcho::Unheard, None) => {
                *self = PeerEcho::Unnumbered;
                Ok(Echoed::Unnumbered)
            }
            (PeerEcho::Unheard, Some(number)) if number <= sent_max => {
                *self = PeerEcho::Numbered(number);
                Ok(Echoed::Through(number))
            }
            (PeerEcho::Unheard, Some(number)) => Err(format!(
                "luned echoed heard {} past {}",
                number.get(),
                sent_max.get()
            )),
            (PeerEcho::Unnumbered, None) => Ok(Echoed::Unnumbered),
            (PeerEcho::Unnumbered, Some(number)) => Err(format!(
                "luned echoed heard {} after unnumbered response",
                number.get()
            )),
            (PeerEcho::Numbered(last), None) => {
                Err(format!("luned echoed heard 0 after {}", last.get()))
            }
            (PeerEcho::Numbered(last), Some(number)) if number < last => Err(format!(
                "luned echoed heard {} after {}",
                number.get(),
                last.get()
            )),
            (PeerEcho::Numbered(_), Some(number)) if number > sent_max => Err(format!(
                "luned echoed heard {} past {}",
                number.get(),
                sent_max.get()
            )),
            (PeerEcho::Numbered(_), Some(number)) => {
                *self = PeerEcho::Numbered(number);
                Ok(Echoed::Through(number))
            }
        }
    }
}

pub use lune_domain::projects::layout::{Direction, Growth, Order, Rect, Sides, Towards};

pub use crate::layouts::Step;

fn right(rect: Rect) -> u32 {
    u32::from(rect.column) + u32::from(rect.columns)
}

fn bottom(rect: Rect) -> u32 {
    u32::from(rect.row) + u32::from(rect.rows)
}

fn overlaps(one: Rect, other: Rect) -> bool {
    u32::from(one.column) < right(other)
        && u32::from(other.column) < right(one)
        && u32::from(one.row) < bottom(other)
        && u32::from(other.row) < bottom(one)
}

fn cells(rect: Rect) -> u64 {
    u64::from(rect.columns) * u64::from(rect.rows)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Key {
        key: TerminalKey,
        phone_size: Option<Size>,
    },
    Lost,
    Looking,
    Sleeping {
        harness: Harness,
    },
    Welcome,
    Review,
    Findings,
    Dashboard,
    File(RelativePath),
    Board,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub id: ViewId,
    pub rect: Rect,
    pub found: Found,
}

impl View {
    #[must_use]
    pub fn key(&self) -> Option<TerminalKey> {
        match &self.found {
            Found::Key { key, .. } => Some(*key),
            Found::Lost
            | Found::Looking
            | Found::Sleeping { .. }
            | Found::Welcome
            | Found::Review
            | Found::Findings
            | Found::Dashboard
            | Found::File(_)
            | Found::Board => None,
        }
    }

    #[must_use]
    pub fn phone_size(&self) -> Option<Size> {
        match &self.found {
            Found::Key { phone_size, .. } => *phone_size,
            Found::Lost
            | Found::Looking
            | Found::Sleeping { .. }
            | Found::Welcome
            | Found::Review
            | Found::Findings
            | Found::Dashboard
            | Found::File(_)
            | Found::Board => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shows {
    Tiled,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub views: Vec<ViewId>,
    pub focus: ViewId,
    pub full: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Showing {
    before: Vec<View>,
    focused: View,
    after: Vec<View>,
    shows: Shows,
    tabs: Vec<Tab>,
    tab: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeOwnership {
    Owned,
    Other,
    Unknown,
}

impl SizeOwnership {
    #[must_use]
    const fn of_api(owns_size: Option<bool>) -> Self {
        match owns_size {
            Some(true) => Self::Owned,
            Some(false) => Self::Other,
            None => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Laid {
    worktree: WorktreeId,
    size: Size,
    shown: Option<Showing>,
    version: Option<api::Version>,
    size_ownership: SizeOwnership,
}

impl Laid {
    #[must_use]
    pub fn worktree(&self) -> WorktreeId {
        self.worktree
    }

    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    #[must_use]
    pub fn version(&self) -> Option<api::Version> {
        self.version
    }

    #[must_use]
    pub fn size_ownership(&self) -> SizeOwnership {
        self.size_ownership
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shown.is_none()
    }

    pub fn views(&self) -> impl Iterator<Item = &View> {
        self.shown.iter().flat_map(|shown| {
            iter::once(&shown.focused)
                .chain(&shown.before)
                .chain(&shown.after)
        })
    }

    pub fn in_order(&self) -> impl Iterator<Item = &View> {
        self.shown.iter().flat_map(|shown| {
            shown
                .before
                .iter()
                .chain(iter::once(&shown.focused))
                .chain(&shown.after)
        })
    }

    #[must_use]
    pub fn focused(&self) -> Option<&View> {
        self.shown.as_ref().map(|shown| &shown.focused)
    }

    #[must_use]
    pub fn shows(&self) -> Option<Shows> {
        self.shown.as_ref().map(|shown| shown.shows)
    }

    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        self.shown.as_ref().map_or(&[], |shown| &shown.tabs)
    }

    #[must_use]
    pub fn tab(&self) -> Option<usize> {
        self.shown.as_ref().map(|shown| shown.tab)
    }

    pub fn in_tab(&self) -> impl Iterator<Item = &View> {
        let tab = self
            .shown
            .as_ref()
            .map(|shown| &shown.tabs[shown.tab].views);
        self.in_order()
            .filter(move |view| tab.is_some_and(|views| views.contains(&view.id)))
    }

    #[must_use]
    pub fn view(&self, id: ViewId) -> Option<&View> {
        self.views().find(|view| view.id == id)
    }

    #[must_use]
    pub fn focused_at(&self) -> Option<(&View, Rect)> {
        let shown = self.shown.as_ref()?;
        let rect = match shown.shows {
            Shows::Full => self.whole(),
            Shows::Tiled => shown.focused.rect,
        };
        Some((&shown.focused, rect))
    }

    #[must_use]
    pub fn drawn(&self) -> Vec<(&View, Rect)> {
        match self.shows() {
            Some(Shows::Full) => self.focused_at().into_iter().collect(),
            Some(Shows::Tiled) | None => {
                let tab = self
                    .shown
                    .as_ref()
                    .map(|shown| &shown.tabs[shown.tab].views);
                let in_tab = |view: &&View| tab.is_some_and(|views| views.contains(&view.id));
                self.views()
                    .filter(in_tab)
                    .map(|view| (view, view.rect))
                    .collect()
            }
        }
    }

    fn whole(&self) -> Rect {
        Rect::whole(self.size)
    }

    #[must_use]
    pub fn keys(&self) -> BTreeSet<TerminalKey> {
        self.views().filter_map(View::key).collect()
    }

    #[must_use]
    pub fn drawn_keys(&self) -> BTreeSet<TerminalKey> {
        self.drawn()
            .into_iter()
            .filter_map(|(view, _)| view.key())
            .collect()
    }

    pub fn heard(laid: show_response::Laid) -> Result<Laid, String> {
        use show_response::laid::Shown as Said;
        let worktree = WorktreeId::of(laid.worktree).ok_or("a layout of worktree 0")?;
        let size = laid.size.ok_or("a layout of no size")?;
        let size = Size::of(size.columns, size.rows).map_err(|why| format!("a layout's {why}"))?;
        if laid.views.len() > LAYOUT_VIEWS_MAX {
            let count = laid.views.len();
            return Err(format!(
                "a layout of {count} views, over {LAYOUT_VIEWS_MAX}"
            ));
        }
        let version = laid.version;
        let size_ownership = SizeOwnership::of_api(laid.owns_size);
        let said_tabs = laid.tabs;
        let mut before = laid
            .views
            .into_iter()
            .map(heard_view)
            .collect::<Result<Vec<View>, String>>()?;
        let (focused, shows) = match laid.shown {
            None if before.is_empty() => {
                return Ok(Laid {
                    worktree,
                    size,
                    shown: None,
                    version,
                    size_ownership,
                });
            }
            None => return Err("a layout of terminals focuses none".to_owned()),
            Some(Said::Tiled(focused)) => (focused, Shows::Tiled),
            Some(Said::Full(full)) => (full, Shows::Full),
        };
        let at = before.iter().position(|view| view.id.get() == focused);
        let unheld = || format!("a layout focuses terminal {focused:016x}, which it lays out not");
        let at = at.ok_or_else(unheld)?;
        let focused_id = before[at].id;
        let tabs = heard_tabs(said_tabs, &before, focused_id, shows)?;
        let tab = tabs
            .iter()
            .position(|tab| tab.views.contains(&focused_id))
            .expect("every view laid out is in a tab");
        if tabs.iter().any(|tab| tab.full && tab.views.len() == 1) {
            return Err("a tab of one terminal fills itself with it".to_owned());
        }
        if tabs[tab].full != (shows == Shows::Full) {
            return Err("the tab shown is filled, and the layout says otherwise".to_owned());
        }
        for each in &tabs {
            let views: Vec<View> = before
                .iter()
                .filter(|view| each.views.contains(&view.id))
                .cloned()
                .collect();
            tiles(&views, size)?;
        }
        let keys: Vec<TerminalKey> = before.iter().filter_map(View::key).collect();
        let distinct: BTreeSet<&TerminalKey> = keys.iter().collect();
        if distinct.len() != keys.len() {
            return Err("two terminals share lune-mux's terminal".to_owned());
        }
        let after = before.split_off(at + 1);
        let focused = before
            .pop()
            .expect("the focused view is the last before those after it");
        Ok(Laid {
            worktree,
            size,
            shown: Some(Showing {
                before,
                focused,
                after,
                shows,
                tabs,
                tab,
            }),
            version,
            size_ownership,
        })
    }
}

fn heard_view(view: show_response::View) -> Result<View, String> {
    use show_response::view::Found as Said;
    let id = ViewId::of(view.id).ok_or("a layout lays out view 0")?;
    let rect = view.rect.ok_or_else(|| format!("view {id} has no place"))?;
    let side = |cells: u32| u16::try_from(cells).ok();
    let sides = (
        side(rect.column),
        side(rect.row),
        side(rect.columns),
        side(rect.rows),
    );
    let (Some(column), Some(row), Some(columns), Some(rows)) = sides else {
        return Err(format!("view {id} is placed off any screen"));
    };
    let rect = Rect {
        column,
        row,
        columns,
        rows,
    };
    if columns <= 2 * FRAME_CELLS || rows <= 2 * FRAME_CELLS {
        return Err(format!("view {id} has no room inside its frame"));
    }
    let phone_size = view
        .phone_size
        .map(|size| Size::of(size.columns, size.rows).map_err(|why| format!("view {id}: {why}")))
        .transpose()?;
    let found = match view
        .found
        .ok_or_else(|| format!("view {id} is found nowhere"))?
    {
        Said::Key(key) => Found::Key {
            key: TerminalKey::of(&key)?,
            phone_size,
        },
        other => {
            if phone_size.is_some() {
                return Err(format!("view {id} has a phone size without a terminal"));
            }
            match other {
                Said::Lost(()) => Found::Lost,
                Said::Looking(()) => Found::Looking,
                Said::Sleeping(sleeping) => Found::Sleeping {
                    harness: Harness::said(Some(sleeping.harness))
                        .map_err(|why| format!("view {id}: {why}"))?,
                },
                Said::Welcome(()) => Found::Welcome,
                Said::Review(()) => Found::Review,
                Said::Findings(()) => Found::Findings,
                Said::Dashboard(()) => Found::Dashboard,
                Said::File(file) => Found::File(
                    RelativePath::parse(file.path).map_err(|why| format!("view {id}: {why}"))?,
                ),
                Said::Board(()) => Found::Board,
                Said::Key(_) => unreachable!("live terminal handled above"),
            }
        }
    };
    Ok(View { id, rect, found })
}

fn heard_tabs(
    said: Vec<api::LaidTab>,
    views: &[View],
    focused: ViewId,
    shows: Shows,
) -> Result<Vec<Tab>, String> {
    if said.is_empty() {
        let views: Vec<ViewId> = views.iter().map(|view| view.id).collect();
        return Ok(vec![Tab {
            views,
            focus: focused,
            full: shows == Shows::Full,
        }]);
    }
    if said.len() > LAYOUT_VIEWS_MAX {
        return Err(format!("a layout of over {LAYOUT_VIEWS_MAX} tabs"));
    }
    let mut seen = BTreeSet::new();
    let mut tabs = Vec::with_capacity(said.len());
    for tab in said {
        let ids = tab
            .views
            .iter()
            .map(|id| ViewId::of(*id).ok_or("a tab holds view 0"));
        let ids: Vec<ViewId> = ids.collect::<Result<_, _>>()?;
        if ids.is_empty() {
            return Err("a layout holds an empty tab".to_owned());
        }
        for id in &ids {
            if !views.iter().any(|view| view.id == *id) {
                return Err(format!(
                    "a tab holds view {id}, which the layout lays out not"
                ));
            }
            if !seen.insert(*id) {
                return Err(format!("view {id} is in two tabs"));
            }
        }
        let focus = ViewId::of(tab.focus).ok_or("a tab focuses view 0")?;
        if !ids.contains(&focus) {
            return Err(format!("a tab focuses view {focus}, which it holds not"));
        }
        tabs.push(Tab {
            views: ids,
            focus,
            full: tab.full,
        });
    }
    if seen.len() != views.len() {
        return Err("a layout lays out a view in no tab".to_owned());
    }
    Ok(tabs)
}

fn tiles(views: &[View], size: Size) -> Result<(), String> {
    let (columns, rows) = size.get();
    for (at, one) in views.iter().enumerate() {
        if right(one.rect) > u32::from(columns) || bottom(one.rect) > u32::from(rows) {
            return Err(format!("view {} is placed off its layout", one.id));
        }
        for other in &views[at + 1..] {
            if one.id == other.id {
                return Err(format!("a layout lays out view {} twice", one.id));
            }
            if let Some(key) = one.key()
                && other.key() == Some(key)
            {
                let (one, other, id) = (one.id, other.id, key.id);
                return Err(format!(
                    "terminals {one} and {other} share lune-mux's terminal {id}"
                ));
            }
            if overlaps(one.rect, other.rect) {
                return Err(format!("view {} is laid over {}", other.id, one.id));
            }
        }
    }
    let covered: u64 = views.iter().map(|view| cells(view.rect)).sum();
    let whole = u64::from(columns) * u64::from(rows);
    if !views.is_empty() && covered != whole {
        return Err(format!(
            "a layout's terminals cover {covered} of its {whole} cells"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    Laid {
        laid: Laid,
        heard: Echoed,
    },
    Edged {
        worktree: WorktreeId,
        direction: Direction,
        step: NonZeroU64,
        heard: Echoed,
    },
    Sent(WorktreeId),
    Left(WorktreeId),
    Refused {
        why: String,
        heard: Echoed,
    },
    Forgotten(String),
    Lost(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    Alone,
    Largest,
    Focused,
    Towards(Towards),
    Tab,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutAsked {
    Size(Size),
    Resize { sides: Sides, growth: Growth },
    Move(Step),
    Fullscreen,
    Arrange(Arranged),
    TakeBack(ViewId),
    TakeSize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusAsked {
    Go(WorktreeId),
    Open {
        beside: Beside,
        opens: Opens,
    },
    OpenIn {
        folder: Dir,
        opens: Opens,
    },
    Welcome,
    Review,
    Findings,
    Dashboard,
    File(RelativePath),
    Board,
    Close(ViewId),
    Focus(ViewId),
    Step {
        direction: Direction,
        step: NonZeroU64,
    },
    Tab(Order),
}

enum Outgoing {
    Layout(LayoutAsked),
    Focus(AskNumber, FocusAsked),
}

impl Outgoing {
    fn said(self) -> api::ShowRequest {
        use show_request::Event;
        let (asked_number, event) = match self {
            Outgoing::Layout(asked) => {
                let event = match asked {
                    LayoutAsked::Size(size) => Event::Size(size_said(size)),
                    LayoutAsked::Resize { sides, growth } => {
                        let sides = Some(match sides {
                            Sides::One(direction) => show_request::resize::Sides::Direction(
                                direction_said(direction).into(),
                            ),
                            Sides::Every => show_request::resize::Sides::Every(()),
                        });
                        let growth = match growth {
                            Growth::Grow => show_request::Growth::Grow,
                            Growth::Shrink => show_request::Growth::Shrink,
                        };
                        Event::Resize(show_request::Resize {
                            sides,
                            growth: growth.into(),
                        })
                    }
                    LayoutAsked::Move(step) => {
                        let to = match step {
                            Step::Direction(direction) => show_request::r#move::To::Direction(
                                direction_said(direction).into(),
                            ),
                            Step::Order(order) => {
                                show_request::r#move::To::Order(order_said(order).into())
                            }
                        };
                        Event::Move(show_request::Move { to: Some(to) })
                    }
                    LayoutAsked::Fullscreen => Event::Fullscreen(()),
                    LayoutAsked::Arrange(arranged) => Event::Arrange(arranged.to_api().into()),
                    LayoutAsked::TakeBack(view) => Event::TakeBack(view.get()),
                    LayoutAsked::TakeSize => Event::TakeSize(()),
                };
                (None, event)
            }
            Outgoing::Focus(asked_number, asked) => {
                let event = match asked {
                    FocusAsked::Go(worktree) => Event::Go(worktree.get()),
                    FocusAsked::Open { beside, opens } => {
                        use show_request::open::Beside as Said;
                        let beside = match beside {
                            Beside::Alone => Said::Alone(()),
                            Beside::Largest => Said::Largest(()),
                            Beside::Focused => Said::Focused(()),
                            Beside::Towards(towards) => Said::Towards(towards_said(towards).into()),
                            Beside::Tab => Said::Tab(()),
                        };
                        let (beside, opens) = (Some(beside), Some(opens.to_api()));
                        Event::Open(show_request::Open { beside, opens })
                    }
                    FocusAsked::OpenIn { folder, opens } => Event::OpenIn(show_request::OpenIn {
                        folder: folder.to_string(),
                        opens: Some(opens.to_api()),
                    }),
                    FocusAsked::Welcome => Event::Welcome(()),
                    FocusAsked::Review => Event::Review(()),
                    FocusAsked::Findings => Event::Findings(()),
                    FocusAsked::Dashboard => Event::Dashboard(()),
                    FocusAsked::File(path) => Event::File(show_request::File { path: path.into() }),
                    FocusAsked::Board => Event::Board(()),
                    FocusAsked::Close(view) => Event::Close(view.get()),
                    FocusAsked::Focus(view) => {
                        let to = show_request::focus::To::View(view.get());
                        Event::Focus(show_request::Focus {
                            to: Some(to),
                            step: 0,
                        })
                    }
                    FocusAsked::Step { direction, step } => {
                        let to =
                            show_request::focus::To::Direction(direction_said(direction).into());
                        Event::Focus(show_request::Focus {
                            to: Some(to),
                            step: step.get(),
                        })
                    }
                    FocusAsked::Tab(order) => {
                        let order = order_said(order);
                        Event::Focus(show_request::Focus {
                            to: Some(show_request::focus::To::Tab(order.into())),
                            step: 0,
                        })
                    }
                };
                (Some(asked_number), event)
            }
        };
        api::ShowRequest {
            event: Some(event),
            asked: AskNumber::wire(asked_number),
        }
    }
}

fn edged_heard(edged: &show_response::Edged, heard: Echoed) -> Result<Heard, String> {
    let worktree = WorktreeId::of(edged.worktree).ok_or("an edge of worktree 0")?;
    let direction = crate::layouts::direction_of(edged.direction);
    let direction = direction.map_err(|why| format!("an edge: {why}"))?;
    let step = NonZeroU64::new(edged.step).ok_or("an edge of step 0")?;
    Ok(Heard::Edged {
        worktree,
        direction,
        step,
        heard,
    })
}

pub(crate) fn direction_said(direction: Direction) -> show_request::Direction {
    use show_request::Direction as Said;
    match direction {
        Direction::Left => Said::Left,
        Direction::Right => Said::Right,
        Direction::Up => Said::Up,
        Direction::Down => Said::Down,
    }
}

fn towards_said(towards: Towards) -> show_request::Towards {
    match towards {
        Towards::Right => show_request::Towards::Right,
        Towards::Down => show_request::Towards::Down,
    }
}

fn order_said(order: Order) -> show_request::Order {
    match order {
        Order::Next => show_request::Order::Next,
        Order::Previous => show_request::Order::Previous,
    }
}

fn size_said(size: Size) -> show_request::Size {
    let (columns, rows) = size.get();
    show_request::Size {
        columns: columns.into(),
        rows: rows.into(),
    }
}

pub struct Show {
    outbox: Outbox<Outgoing>,
    asked_last: AskNumber,
}

impl Show {
    pub fn ask(&self, asked: LayoutAsked) {
        self.outbox.say(Outgoing::Layout(asked));
    }

    pub fn ask_focus(&mut self, asked: FocusAsked) -> AskNumber {
        let next = self.asked_last.next();
        assert!(next > self.asked_last, "awaited asks climb strictly");
        self.asked_last = next;
        self.outbox.say(Outgoing::Focus(next, asked));
        next
    }
}

fn untaken() -> String {
    format!("luned has yet to take the last {SAID_MAX} words sent its layout")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Where {
    Here { runs_in: Option<TerminalKey> },
    On(Destination),
}

impl Where {
    #[must_use]
    pub fn runs_in(&self) -> Option<TerminalKey> {
        match self {
            Where::Here { runs_in } => *runs_in,
            Where::On(_) => None,
        }
    }
}

pub fn show<Told: FnMut(Heard) + Send + 'static>(
    folder: Folder,
    at: Where,
    worktree: WorktreeId,
    size: Size,
    again: bool,
    mut told: Told,
) -> Show {
    let (outbox, inbox) = streams::boxes(SAID_MAX);
    let size = Some(size_said(size));
    let said = |key: TerminalKey| api::TerminalKey {
        id: key.id.get(),
        made_at: Some(key.made.into()),
    };
    let (runs_in, on) = match at {
        Where::Here { runs_in } => (runs_in.map(said), None),
        Where::On(on) => (
            None,
            Some(api::On {
                destination: on.to_string(),
            }),
        ),
    };
    let hello = show_request::Hello {
        worktree: worktree.get(),
        size,
        runs_in,
        again,
        on,
        machine: None,
    };
    drop(tasks::shared().spawn(async move {
        let mut told_aside = |heard| tokio::task::block_in_place(|| told(heard));
        if let Ok(last) = stream(&folder, hello, inbox, &mut told_aside).await {
            told_aside(last);
        }
    }));
    Show {
        outbox,
        asked_last: AskNumber::HELLO,
    }
}

async fn stream(
    folder: &Folder,
    hello: show_request::Hello,
    inbox: Inbox<Outgoing>,
    told: &mut impl FnMut(Heard),
) -> Result<Heard, Dropped> {
    let daemon = match crate::reach(folder).await {
        Ok(crate::Reached::Matched(daemon)) => daemon,
        Ok(crate::Reached::Incompatible(incompatible)) => {
            return Ok(Heard::Lost(incompatible.to_string()));
        }
        Err(error) => return Ok(Heard::Lost(format!("luned is not reached: {error}"))),
    };
    let (sending, sent) = mpsc::channel(SAID_MAX);
    let mut sent_max = AskNumber::HELLO;
    let mut peer_echo = PeerEcho::Unheard;
    let first = api::ShowRequest {
        event: Some(show_request::Event::Hello(hello)),
        asked: AskNumber::HELLO.get(),
    };
    let said = tokio_stream::once(first).chain(ReceiverStream::new(sent));
    let hearing = match daemon.show(crate::ANSWER, said).await {
        Ok(hearing) => hearing,
        Err(crate::Unasked::Unsent(unsent)) => return Ok(Heard::Lost(unsent.to_string())),
        Err(crate::Unasked::Asked(status)) => return Ok(ended(&status)),
    };
    let mut next = pin!(inbox.merged(hearing));
    loop {
        let said = match next.next().await {
            Some(Next::Heard(Ok(said))) => said,
            Some(Next::Heard(Err(status))) => return Ok(ended(&status)),
            Some(Next::LetGo) | None => {
                return Ok(Heard::Lost("luned let go of lune's layout".to_owned()));
            }
            Some(Next::Untaken) => return Ok(Heard::Lost(untaken())),
            Some(Next::Dropped) => return Err(Dropped),
            Some(Next::Said(outgoing)) => {
                if let Outgoing::Focus(asked_number, _) = &outgoing {
                    assert!(
                        *asked_number > sent_max,
                        "awaited asks climb strictly on one stream",
                    );
                    sent_max = *asked_number;
                }
                if let Err(TrySendError::Full(_)) = sending.try_send(outgoing.said()) {
                    return Ok(Heard::Lost(untaken()));
                }
                continue;
            }
        };
        let heard = match peer_echo.hear(said.heard, sent_max) {
            Ok(heard) => heard,
            Err(why) => {
                return Ok(Heard::Lost(format!(
                    "luned said what lune cannot follow: {why}"
                )));
            }
        };
        match said.event {
            Some(show_response::Event::Laid(laid)) => match Laid::heard(laid) {
                Ok(laid) => told(Heard::Laid { laid, heard }),
                Err(why) => {
                    return Ok(Heard::Lost(format!(
                        "luned said what lune cannot follow: {why}"
                    )));
                }
            },
            Some(show_response::Event::Edged(edged)) => match edged_heard(&edged, heard) {
                Ok(heard) => told(heard),
                Err(why) => {
                    return Ok(Heard::Lost(format!(
                        "luned said what lune cannot follow: {why}"
                    )));
                }
            },
            Some(show_response::Event::Sent(worktree)) => match WorktreeId::of(worktree) {
                Some(worktree) => told(Heard::Sent(worktree)),
                None => {
                    return Ok(Heard::Lost(
                        "luned sent lune's layout to worktree 0".to_owned(),
                    ));
                }
            },
            Some(show_response::Event::Left(worktree)) => match WorktreeId::of(worktree) {
                Some(worktree) => told(Heard::Left(worktree)),
                None => {
                    return Ok(Heard::Lost(
                        "luned said lune's worktree 0 is gone".to_owned(),
                    ));
                }
            },
            Some(show_response::Event::Refused(why)) => told(Heard::Refused { why, heard }),
            None => {
                return Ok(Heard::Lost(
                    "luned said nothing to lune's layout".to_owned(),
                ));
            }
        }
    }
}

pub(crate) fn ended(status: &Status) -> Heard {
    match status.code() {
        Code::NotFound => Heard::Forgotten(refusal(status)),
        _ => Heard::Lost(refusal(status)),
    }
}

fn refusal(status: &Status) -> String {
    match status.message() {
        "" => status.code().description().to_owned(),
        said => said.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use show_response::laid::Shown as Said;

    use super::*;

    fn placed(terminal: u64, rect: (u32, u32, u32, u32), key: Option<u32>) -> show_response::View {
        use show_response::view::Found as Said;
        let (column, row, columns, rows) = rect;
        let found = match key {
            Some(id) => Said::Key(api::TerminalKey {
                id,
                made_at: Some(prost_types::Timestamp::default()),
            }),
            None => Said::Lost(()),
        };
        show_response::View {
            id: terminal,
            rect: Some(show_response::Rect {
                column,
                row,
                columns,
                rows,
            }),
            found: Some(found),
            phone_size: None,
        }
    }

    fn laid(views: Vec<show_response::View>, shown: Option<Said>) -> show_response::Laid {
        show_response::Laid {
            worktree: 9,
            size: Some(show_request::Size {
                columns: 80,
                rows: 24,
            }),
            views,
            shown,
            version: None,
            tabs: Vec::new(),
            owns_size: None,
        }
    }

    fn laid_in_tabs(
        views: Vec<show_response::View>,
        shown: Said,
        tabs: &[&[u64]],
    ) -> show_response::Laid {
        let filled = match shown {
            Said::Full(full) => Some(full),
            Said::Tiled(_) => None,
        };
        let tabs = tabs.iter().map(|views| api::LaidTab {
            views: views.to_vec(),
            focus: filled
                .filter(|full| views.contains(full))
                .unwrap_or(views[0]),
            full: filled.is_some_and(|full| views.contains(&full)),
        });
        show_response::Laid {
            tabs: tabs.collect(),
            ..laid(views, Some(shown))
        }
    }

    fn tiled(terminal: u64) -> Said {
        Said::Tiled(terminal)
    }

    fn full(terminal: u64) -> Said {
        Said::Full(terminal)
    }

    fn halves() -> Vec<show_response::View> {
        vec![
            placed(1, (0, 0, 40, 24), Some(3)),
            placed(2, (40, 0, 40, 24), None),
        ]
    }

    #[test]
    fn a_layout_reads_where_its_terminals_tile_it_and_one_is_focused() {
        let read = Laid::heard(laid(halves(), Some(tiled(2)))).unwrap();
        let terminals: Vec<u64> = read.views().map(|view| view.id.get()).collect();
        assert_eq!(terminals, [2, 1], "the focused terminal first");
        let focused = read.focused().map(|view| (view.id.get(), &view.found));
        assert_eq!(focused, Some((2, &Found::Lost)));
        assert_eq!(read.keys().len(), 1);
        let drawn: Vec<(u64, u16)> = read
            .drawn()
            .iter()
            .map(|(view, rect)| (view.id.get(), rect.columns))
            .collect();
        assert_eq!(
            (read.shows(), drawn),
            (Some(Shows::Tiled), vec![(2, 40), (1, 40)])
        );
        let full = Laid::heard(laid(halves(), Some(full(1)))).unwrap();
        let drawn: Vec<(u64, u16)> = full
            .drawn()
            .iter()
            .map(|(view, rect)| (view.id.get(), rect.columns))
            .collect();
        assert_eq!((full.shows(), drawn), (Some(Shows::Full), vec![(1, 80)]));
        let empty = Laid::heard(laid(Vec::new(), None)).unwrap();
        assert!(empty.is_empty() && empty.focused().is_none() && empty.drawn().is_empty());
    }

    #[test]
    fn tabs_each_tile_the_layout_and_only_the_focused_one_is_drawn() {
        let views = || {
            let mut views = halves();
            views.push(placed(5, (0, 0, 80, 24), Some(4)));
            views
        };
        let tabs: &[&[u64]] = &[&[1, 2], &[5]];
        let drawn = |read: &Laid| -> Vec<(u64, u16)> {
            read.drawn()
                .iter()
                .map(|(view, rect)| (view.id.get(), rect.columns))
                .collect()
        };
        let split = Laid::heard(laid_in_tabs(views(), tiled(2), tabs)).unwrap();
        assert_eq!(split.tabs().len(), 2);
        assert_eq!(split.tab(), Some(0), "the focused view's tab is shown");
        assert_eq!(
            drawn(&split),
            [(2, 40), (1, 40)],
            "a tab draws its panes, focused first"
        );
        let order: Vec<u64> = split.in_order().map(|view| view.id.get()).collect();
        assert_eq!(order, [1, 2, 5], "every tab's views are kept, in order");
        let other = Laid::heard(laid_in_tabs(views(), tiled(5), tabs)).unwrap();
        assert_eq!((other.tab(), drawn(&other)), (Some(1), vec![(5, 80)]));
        let filled = Laid::heard(laid_in_tabs(views(), full(1), tabs)).unwrap();
        assert_eq!(drawn(&filled), [(1, 80)]);
        let mut unsaid = laid_in_tabs(views(), tiled(1), tabs);
        unsaid.tabs[0].full = true;
        let unsaid = Laid::heard(unsaid).unwrap_err();
        assert!(unsaid.contains("says otherwise"), "{unsaid}");
        let lone = Laid::heard(laid_in_tabs(views(), full(5), tabs)).unwrap_err();
        assert!(lone.contains("fills itself"), "{lone}");
        let unheld = Laid::heard(laid_in_tabs(views(), tiled(1), &[&[1, 2]])).unwrap_err();
        assert!(unheld.contains("in no tab"), "{unheld}");
        let astray = Laid::heard(laid_in_tabs(views(), tiled(1), &[&[1, 2], &[5, 9]]));
        assert!(astray.unwrap_err().contains("lays out not"));
        let twice = Laid::heard(laid_in_tabs(views(), tiled(1), &[&[1, 2], &[5, 2]]));
        assert!(twice.unwrap_err().contains("two tabs"));
        let over = Laid::heard(laid_in_tabs(views(), tiled(1), &[&[1, 2, 5]])).unwrap_err();
        assert!(over.contains("laid over"), "{over}");
        let mut shared = views();
        shared[2] = placed(5, (0, 0, 80, 24), Some(3));
        let shared = Laid::heard(laid_in_tabs(shared, tiled(1), tabs)).unwrap_err();
        assert!(shared.contains("share lune-mux's terminal"), "{shared}");
    }

    #[test]
    fn an_edge_reads_with_its_worktree_and_a_direction_it_knows() {
        let edged = |worktree, direction, step| show_response::Edged {
            worktree,
            direction,
            step,
        };
        let left = show_request::Direction::Left.into();
        let ask = Echoed::Through(AskNumber::of(3).unwrap());
        let heard = edged_heard(&edged(2, left, 5), ask);
        let (worktree, step) = (WorktreeId::of(2).unwrap(), NonZeroU64::new(5).unwrap());
        let expected = Heard::Edged {
            worktree,
            direction: Direction::Left,
            step,
            heard: ask,
        };
        assert_eq!(heard, Ok(expected));
        assert!(edged_heard(&edged(0, left, 5), ask).is_err(), "worktree 0");
        assert!(edged_heard(&edged(2, 0, 5), ask).is_err(), "no direction");
        assert!(
            edged_heard(&edged(2, 9, 5), ask).is_err(),
            "an unknown direction"
        );
        assert!(edged_heard(&edged(2, left, 0), ask).is_err(), "step 0");
    }

    #[test]
    fn heard_sequences_stay_monotonic_keep_their_mode_and_never_pass_what_was_sent() {
        let one = AskNumber::HELLO;
        let two = one.next();
        assert_eq!(one.get(), 1);
        assert_eq!(two.get(), 2);
        assert_eq!(AskNumber::wire(None), 0);
        assert_eq!(AskNumber::wire(Some(two)), 2);

        let mut legacy = PeerEcho::Unheard;
        assert_eq!(
            legacy.hear(0, one),
            Ok(Echoed::Unnumbered),
            "older daemon sends 0"
        );
        assert_eq!(
            legacy.hear(0, two),
            Ok(Echoed::Unnumbered),
            "older daemon stays unnumbered"
        );
        assert!(
            legacy.hear(2, two).is_err(),
            "unnumbered peer cannot switch to numbered"
        );

        let mut numbered = PeerEcho::Unheard;
        assert!(
            numbered.hear(2, one).is_err(),
            "first heard cannot pass what was sent"
        );
        assert_eq!(numbered.hear(1, one), Ok(Echoed::Through(one)));
        assert_eq!(
            numbered.hear(1, two),
            Ok(Echoed::Through(one)),
            "unchanged heard is valid"
        );
        assert_eq!(numbered.hear(2, two), Ok(Echoed::Through(two)));
        assert!(numbered.hear(1, two).is_err(), "heard cannot go backward");
        assert!(
            numbered.hear(0, two).is_err(),
            "heard cannot drop back to 0"
        );
        assert!(
            numbered.hear(3, two).is_err(),
            "heard cannot pass what was sent"
        );
    }

    #[test]
    fn a_layout_ends_forgotten_only_when_luned_finds_no_worktree() {
        let forgotten = Status::not_found("worktree 9 is forgotten");
        assert_eq!(
            ended(&forgotten),
            Heard::Forgotten("worktree 9 is forgotten".to_owned())
        );
        let gone = Status::unavailable("the layouts have stopped");
        assert_eq!(
            ended(&gone),
            Heard::Lost("the layouts have stopped".to_owned())
        );
        assert_eq!(
            ended(&Status::internal("")),
            Heard::Lost("Internal error".to_owned())
        );
    }

    #[test]
    fn a_layout_that_does_not_tile_or_focus_as_one_does_is_not_read() {
        let gap = vec![
            placed(1, (0, 0, 40, 24), None),
            placed(2, (41, 0, 39, 24), None),
        ];
        let over = vec![
            placed(1, (0, 0, 41, 24), None),
            placed(2, (40, 0, 40, 24), None),
        ];
        let off = vec![
            placed(1, (0, 0, 40, 24), None),
            placed(2, (40, 0, 41, 24), None),
        ];
        let twice = vec![
            placed(1, (0, 0, 40, 24), None),
            placed(1, (40, 0, 40, 24), None),
        ];
        let shared = vec![
            placed(1, (0, 0, 40, 24), Some(3)),
            placed(2, (40, 0, 40, 24), Some(3)),
        ];
        let unframed = vec![
            placed(1, (0, 0, 2, 24), None),
            placed(2, (2, 0, 78, 24), None),
        ];
        let one = vec![placed(1, (0, 0, 80, 24), None)];
        for refused in [
            laid(gap, Some(tiled(1))),
            laid(over, Some(tiled(1))),
            laid(off, Some(tiled(1))),
            laid(twice, Some(tiled(1))),
            laid(shared, Some(tiled(1))),
            laid(unframed, Some(tiled(1))),
            laid(halves(), None),
            laid(halves(), Some(tiled(3))),
            laid(halves(), Some(full(3))),
            laid(one, Some(full(1))),
            laid(Vec::new(), Some(tiled(1))),
            show_response::Laid {
                worktree: 0,
                ..laid(halves(), Some(tiled(1)))
            },
            show_response::Laid {
                size: None,
                ..laid(halves(), Some(tiled(1)))
            },
        ] {
            assert!(Laid::heard(refused.clone()).is_err(), "{refused:?}");
        }
        let mut remade = placed(2, (40, 0, 40, 24), Some(3));
        if let Some(show_response::view::Found::Key(key)) = &mut remade.found {
            key.made_at = Some(prost_types::Timestamp {
                seconds: 1,
                nanos: 0,
            });
        }
        let one_id = vec![placed(1, (0, 0, 40, 24), Some(3)), remade];
        assert!(
            Laid::heard(laid(one_id, Some(tiled(1)))).is_ok(),
            "frames name the whole key"
        );
    }

    #[test]
    fn phone_size_reads_only_on_a_live_terminal_and_take_back_encodes() {
        let mut held = placed(1, (0, 0, 80, 24), Some(3));
        held.phone_size = Some(show_request::Size {
            columns: 42,
            rows: 20,
        });
        let read = Laid::heard(laid(vec![held], Some(tiled(1)))).unwrap();
        assert_eq!(
            read.focused().unwrap().phone_size(),
            Some(Size::of(42, 20).unwrap())
        );

        let mut on_lost = placed(1, (0, 0, 80, 24), None);
        on_lost.phone_size = Some(show_request::Size {
            columns: 42,
            rows: 20,
        });
        assert!(Laid::heard(laid(vec![on_lost], Some(tiled(1)))).is_err());

        let mut zero_phone = placed(1, (0, 0, 80, 24), Some(3));
        zero_phone.phone_size = Some(show_request::Size {
            columns: 0,
            rows: 20,
        });
        assert!(Laid::heard(laid(vec![zero_phone], Some(tiled(1)))).is_err());

        let word = Outgoing::Layout(LayoutAsked::TakeBack(ViewId::of(7).unwrap())).said();
        assert_eq!(word.event, Some(show_request::Event::TakeBack(7)));
        assert_eq!(word.asked, 0);

        let take_size = Outgoing::Layout(LayoutAsked::TakeSize).said();
        assert_eq!(take_size.event, Some(show_request::Event::TakeSize(())));
        assert_eq!(take_size.asked, 0);

        let unowned = Laid::heard(show_response::Laid {
            owns_size: Some(false),
            ..laid(Vec::new(), None)
        })
        .unwrap();
        assert_eq!(unowned.size_ownership(), SizeOwnership::Other);
        let owned = Laid::heard(show_response::Laid {
            owns_size: Some(true),
            ..laid(halves(), Some(tiled(1)))
        })
        .unwrap();
        assert_eq!(owned.size_ownership(), SizeOwnership::Owned);
        let legacy = Laid::heard(laid(halves(), Some(tiled(1)))).unwrap();
        assert_eq!(legacy.size_ownership(), SizeOwnership::Unknown);
    }

    #[test]
    fn directional_split_resize_move_and_fullscreen_encode_as_daemon_expects() {
        let ask = AskNumber::HELLO.next();
        for (towards, wire) in [
            (Towards::Right, show_request::Towards::Right),
            (Towards::Down, show_request::Towards::Down),
        ] {
            let word = Outgoing::Focus(
                ask,
                FocusAsked::Open {
                    beside: Beside::Towards(towards),
                    opens: Opens::Shell,
                },
            )
            .said();
            assert_eq!(word.asked, ask.get());
            assert_eq!(
                word.event,
                Some(show_request::Event::Open(show_request::Open {
                    beside: Some(show_request::open::Beside::Towards(wire.into())),
                    opens: Some(Opens::Shell.to_api()),
                }))
            );
        }

        let one = Outgoing::Layout(LayoutAsked::Resize {
            sides: Sides::One(Direction::Right),
            growth: Growth::Grow,
        })
        .said();
        assert_eq!(one.asked, 0);
        assert_eq!(
            one.event,
            Some(show_request::Event::Resize(show_request::Resize {
                sides: Some(show_request::resize::Sides::Direction(
                    show_request::Direction::Right.into()
                )),
                growth: show_request::Growth::Grow.into(),
            }))
        );

        let every = Outgoing::Layout(LayoutAsked::Resize {
            sides: Sides::Every,
            growth: Growth::Shrink,
        })
        .said();
        assert_eq!(every.asked, 0);
        assert_eq!(
            every.event,
            Some(show_request::Event::Resize(show_request::Resize {
                sides: Some(show_request::resize::Sides::Every(())),
                growth: show_request::Growth::Shrink.into(),
            }))
        );

        let swapped_dir =
            Outgoing::Layout(LayoutAsked::Move(Step::Direction(Direction::Left))).said();
        assert_eq!(swapped_dir.asked, 0);
        assert_eq!(
            swapped_dir.event,
            Some(show_request::Event::Move(show_request::Move {
                to: Some(show_request::r#move::To::Direction(
                    show_request::Direction::Left.into()
                )),
            }))
        );

        let swapped_ord = Outgoing::Layout(LayoutAsked::Move(Step::Order(Order::Next))).said();
        assert_eq!(swapped_ord.asked, 0);
        assert_eq!(
            swapped_ord.event,
            Some(show_request::Event::Move(show_request::Move {
                to: Some(show_request::r#move::To::Order(
                    show_request::Order::Next.into()
                )),
            }))
        );

        let full = Outgoing::Layout(LayoutAsked::Fullscreen).said();
        assert_eq!(full.asked, 0);
        assert_eq!(full.event, Some(show_request::Event::Fullscreen(())));
    }
}

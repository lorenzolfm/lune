mod chart;
mod chart_pane;
mod layout;
mod model;
mod points;
mod render;
mod strokes;
#[cfg(test)]
mod tests;
mod tree;
mod view;

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use luned::keys::SingleKeyShortcuts;
use luned::links::PageLink;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use crate::cadence::Cadence;
use crate::flow_pick::Waits;
use crate::machines::Machine;
use crate::menu::PaneKey;
use crate::sidebar::SpinnerFrame;

pub use model::{
    Asks, Board, Card, CardKey, LANDED_KIND, LANDED_MAX, Landed, Opens, Source, WaitAsks,
};

use chart::{Held, NodeKey};
use chart_pane::{ChartPane, Go, PAGE_NODES, Pressed};
use model::{At, Column};
use points::{Aim, Pointed, Pointing, Waiter};
use render::{
    Does, Edge, Fitted, Footer, Frame, HeaderTabs, LaneLook, LaneRows, Lit, MoreBanners, Row, Tone,
};

pub const TAB: &str = "Board";

const DOUBLE_CLICK: Duration = Duration::from_millis(500);

const WHEEL_ROWS: usize = 3;

const PAGE_CARDS: isize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoardTab {
    #[default]
    Board,
    Dependencies,
}

impl BoardTab {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            BoardTab::Board => TAB,
            BoardTab::Dependencies => "Dependencies",
        }
    }

    #[must_use]
    pub const fn compact_name(self) -> &'static str {
        match self {
            BoardTab::Board => TAB,
            BoardTab::Dependencies => "Deps",
        }
    }

    const fn other(self) -> BoardTab {
        match self {
            BoardTab::Board => BoardTab::Dependencies,
            BoardTab::Dependencies => BoardTab::Board,
        }
    }

    const fn called(self) -> &'static str {
        match self {
            BoardTab::Board => "board",
            BoardTab::Dependencies => "dependencies",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardAction {
    None,
    Redraw,
    Open(Opens),
    Move(Asks),
    Wait(Box<WaitAsks>),
    Told(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Selected {
    key: CardKey,
    at: At,
    left: Option<(Machine, String)>,
}

impl Selected {
    fn of(at: At, card: &Card) -> Selected {
        Selected {
            key: card.key.clone(),
            at,
            left: card.folder.clone().map(|folder| (card.on.clone(), folder)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Left,
    Right,
}

#[derive(Clone, Debug)]
struct Dragging {
    key: CardKey,
    from: Position,
    over: Option<At>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Clicked {
    Card(CardKey),
    Node(NodeKey),
}

#[derive(Clone, Debug)]
struct Click {
    key: Clicked,
    at: Instant,
}

#[derive(Clone, Debug)]
struct LaidLane {
    column: Column,
    heading: Rect,
    body: Rect,
    top: usize,
    rows: Vec<Row>,
    more: MoreBanners,
}

impl LaidLane {
    fn row_at(&self, at: Position) -> Option<Row> {
        if !self.body.contains(at) {
            return None;
        }
        let row = self.top + usize::from(at.y - self.body.y);
        self.rows.get(row).copied()
    }

    fn spans_column(&self, x: u16) -> bool {
        (self.body.left()..self.body.right()).contains(&x)
    }

    fn drop_at(&self, y: u16) -> At {
        let column = self.column;
        let last = self.rows.len().checked_sub(1);
        let within = usize::from(y.saturating_sub(self.body.y));
        let below = y >= self.body.bottom();
        let row = self.top + within.min(usize::from(self.body.height));
        let row = last.map(|last| if below { last } else { row.min(last) });
        match row.map(|row| self.rows[row]) {
            Some(Row::Gap(at) | Row::Label(at)) => at,
            Some(Row::Card { at, line, lines }) => At {
                index: at.index + usize::from(line * 2 >= lines),
                ..at
            },
            Some(Row::Lead) | None => At {
                column,
                group: 0,
                index: 0,
            },
        }
    }
}

#[derive(Clone, Debug, Default)]
struct LaidBoard {
    lanes: Vec<LaidLane>,
    edges: Vec<Edge>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Reveals {
    #[default]
    Nothing,
    CardThatLeft,
    Card,
}

impl LaidBoard {
    fn lane_at(&self, x: u16) -> Option<&LaidLane> {
        self.lanes.iter().find(|lane| lane.spans_column(x))
    }

    fn nearest_lane(&self, x: u16) -> Option<&LaidLane> {
        self.lanes.iter().min_by_key(|lane| {
            let within = x.clamp(lane.body.x, lane.body.right().max(lane.body.x + 1) - 1);
            within.abs_diff(x)
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct BoardPane {
    tab: BoardTab,
    board: Option<Arc<Board>>,
    selected: Option<Selected>,
    wish: Option<(Machine, String)>,
    tops: [usize; 5],
    first: usize,
    reveals: Reveals,
    spinner: SpinnerFrame,
    dragging: Option<Dragging>,
    clicked: Option<Click>,
    laid: LaidBoard,
    tabs: HeaderTabs,
    chart: ChartPane,
    asks: Asking,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Asking {
    #[default]
    Nothing,
    Points(Pointing),
    Clears(CardKey),
}

enum AskedKey {
    Handled(BoardAction),
    Dismissed,
    Pass,
}

impl Asking {
    const fn source(&self) -> Option<&CardKey> {
        match self {
            Asking::Nothing => None,
            Asking::Points(pointing) => Some(&pointing.source),
            Asking::Clears(source) => Some(source),
        }
    }
}

impl PartialEq for BoardPane {
    fn eq(&self, other: &Self) -> bool {
        self.board == other.board
            && self.selected == other.selected
            && self.tops == other.tops
            && self.first == other.first
            && self.tab == other.tab
            && self.chart == other.chart
            && self.asks == other.asks
    }
}

impl Eq for BoardPane {}

impl BoardPane {
    pub fn turn_to(&mut self, tab: BoardTab) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.dragging = None;
        self.clicked = None;
        let _ = self.dismiss_clear();
        let Some(board) = self.board.clone() else {
            return;
        };
        match tab {
            BoardTab::Dependencies => {
                let card = self.selected.as_ref().and_then(|it| board.card(it.at));
                self.chart.follow(&board, card.and_then(NodeKey::of_card));
            }
            BoardTab::Board => {
                let at = self.chart.card(&board).map(|(at, _)| at);
                if let Some(at) = at.filter(|_| self.chart.is_picked()) {
                    let _ = self.select(at);
                }
            }
        }
    }

    pub fn show(&mut self, board: Arc<Board>, spinner: SpinnerFrame) {
        self.spinner = spinner;
        if let Some(shown) = &self.board
            && Arc::ptr_eq(shown, &board)
        {
            return;
        }
        let was_shown = self
            .selected
            .as_ref()
            .is_some_and(|it| self.is_in_view(it.at));
        let before = self.selected.take();
        let wished = self.wish.as_ref().and_then(|(on, folder)| {
            let (at, card) = board.landed_from(on, folder)?;
            Some(Selected::of(at, card))
        });
        let kept = before.as_ref().and_then(|before| {
            let at = board.find(&before.key)?;
            Some(Selected::of(at, board.card(at)?))
        });
        let landed = before.as_ref().filter(|_| kept.is_none()).and_then(|it| {
            let (on, folder) = it.left.as_ref()?;
            let (at, card) = board.landed_from(on, folder)?;
            Some(Selected::of(at, card))
        });
        let follows = wished.or(kept).or(landed);
        if follows.is_some() {
            self.wish = self
                .wish
                .take()
                .filter(|(on, folder)| board.landed_from(on, folder).is_none());
        } else if let Some(before) = &before {
            self.wish.clone_from(&before.left);
        }
        self.selected = follows.or_else(|| nearest(&board, before.as_ref().map(|it| it.at)));
        let moved = match (&before, &self.selected) {
            (Some(before), Some(now)) => before.at.column != now.at.column || before.key != now.key,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        let reveals = if moved {
            Reveals::Card
        } else if was_shown {
            Reveals::CardThatLeft
        } else {
            Reveals::Nothing
        };
        self.reveals = self.reveals.max(reveals);
        self.chart.show(&board);
        if self
            .asks
            .source()
            .is_some_and(|key| board.find(key).is_none())
        {
            self.asks = Asking::Nothing;
        }
        self.board = Some(board);
        self.assert_selection();
    }

    fn assert_selection(&self) {
        if let (Some(board), Some(selected)) = (&self.board, &self.selected) {
            let held = board.card(selected.at).map(|card| &card.key);
            assert_eq!(held, Some(&selected.key), "the selection is on its card");
        }
    }

    fn is_in_view(&self, at: At) -> bool {
        let mut lanes = self.laid.lanes.iter();
        lanes.any(|lane| {
            let shown = lane.rows.iter().skip(self.tops[lane.column.index()]);
            shown
                .take(usize::from(lane.body.height))
                .any(|row| matches!(row, Row::Card { at: held, line: 0, .. } if *held == at))
        })
    }

    #[must_use]
    pub fn selected(&self) -> Option<&Card> {
        let board = self.board.as_ref()?;
        match self.tab {
            BoardTab::Board => board.card(self.selected.as_ref()?.at),
            BoardTab::Dependencies => self.chart.card(board).map(|(_, card)| card),
        }
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    #[must_use]
    pub fn is_capturing_keys(&self) -> bool {
        self.asks != Asking::Nothing
    }

    #[must_use]
    pub fn cadence(&self) -> Cadence {
        let mut cadence = Cadence::default();
        if let Some(board) = &self.board {
            for (_, card) in board.places() {
                if let Some(since) = card.since {
                    cadence.age(since, board.wall);
                }
                if card.spins {
                    cadence.spin();
                }
            }
        }
        cadence
    }

    fn select(&mut self, at: At) -> BoardAction {
        let Some(board) = &self.board else {
            return BoardAction::None;
        };
        let Some(card) = board.card(at) else {
            return BoardAction::None;
        };
        let selected = Selected::of(at, card);
        let same = self.selected.as_ref() == Some(&selected);
        self.selected = Some(selected);
        self.wish = None;
        self.reveals = Reveals::Card;
        if same {
            BoardAction::None
        } else {
            BoardAction::Redraw
        }
    }

    fn step(&mut self, by: isize) -> BoardAction {
        let (Some(board), Some(selected)) = (&self.board, &self.selected) else {
            return BoardAction::None;
        };
        let column = selected.at.column;
        let places: Vec<At> = board.places_in(column).map(|(at, _)| at).collect();
        let Some(from) = places.iter().position(|at| *at == selected.at) else {
            return BoardAction::None;
        };
        let to = from.saturating_add_signed(by).min(places.len() - 1);
        self.select(places[to])
    }

    fn cross(&mut self, way: Way) -> BoardAction {
        let (Some(board), Some(selected)) = (&self.board, &self.selected) else {
            return BoardAction::None;
        };
        let from = selected.at.column.index();
        let filled = |column: &&Column| board.lane(**column).count() > 0;
        let to = match way {
            Way::Left => Column::ALL[..from].iter().rev().find(filled),
            Way::Right => Column::ALL[from + 1..].iter().find(filled),
        };
        to.map_or(BoardAction::None, |to| self.enter(*to))
    }

    fn enter(&mut self, column: Column) -> BoardAction {
        let Some(board) = &self.board else {
            return BoardAction::None;
        };
        let height = self.selected.as_ref().and_then(|it| self.row_shown(it.at));
        let laid = self.laid.lanes.iter().find(|lane| lane.column == column);
        let beside = height.zip(laid).and_then(|(height, lane)| {
            let shown = lane.rows.iter().enumerate().skip(lane.top);
            shown
                .take(usize::from(lane.body.height))
                .filter_map(|(row, held)| match held {
                    Row::Card { at, line: 0, .. } => Some((row - lane.top, *at)),
                    _ => None,
                })
                .min_by_key(|(row, _)| row.abs_diff(height))
                .map(|(_, at)| at)
        });
        let first = || board.places_in(column).next().map(|(at, _)| at);
        match beside.filter(|at| board.card(*at).is_some()).or_else(first) {
            Some(at) => self.select(at),
            None => BoardAction::None,
        }
    }

    fn row_shown(&self, at: At) -> Option<usize> {
        let lane = self
            .laid
            .lanes
            .iter()
            .find(|lane| lane.column == at.column)?;
        let row = lane
            .rows
            .iter()
            .position(|row| matches!(row, Row::Card { at: held, .. } if *held == at))?;
        row.checked_sub(lane.top)
    }

    fn shift(&self, by: isize) -> BoardAction {
        let (Some(board), Some(selected)) = (&self.board, &self.selected) else {
            return BoardAction::None;
        };
        answered(board.step(selected.at, by))
    }

    fn open(&self) -> BoardAction {
        if let Some(card) = self.selected() {
            return BoardAction::Open(card.opens.clone());
        }
        let held = self.board.as_ref().and_then(|board| self.chart.held(board));
        match held.filter(|_| self.tab == BoardTab::Dependencies) {
            Some(Held::Pull(pull)) => match PageLink::of_pull(&pull) {
                Some(link) => BoardAction::Open(Opens::Browse(link)),
                None => BoardAction::Told(format!("{} has no page to open", pull.url())),
            },
            Some(Held::Unlisted(target)) => {
                BoardAction::Told(format!("{target} is not on this board"))
            }
            Some(Held::Card(_)) | None => BoardAction::None,
        }
    }

    fn turn_other(&mut self) -> BoardAction {
        self.turn_to(self.tab.other());
        BoardAction::Redraw
    }

    fn aim(&self) -> Option<Held> {
        let board = self.board.as_ref()?;
        match self.tab {
            BoardTab::Board => Some(Held::Card(self.selected.as_ref()?.at)),
            BoardTab::Dependencies => self.chart.held(board),
        }
    }

    fn point(&mut self, waits: Waits) -> BoardAction {
        if let Asking::Points(pointing) = &self.asks {
            let source = pointing.source.clone();
            return self.point_from(source, waits);
        }
        match self.selected() {
            Some(card) => {
                let source = card.key.clone();
                self.point_from(source, waits)
            }
            None if self.aim().is_some() => {
                BoardAction::Told("no flow runs for it here, so it waits on nothing".to_owned())
            }
            None => BoardAction::None,
        }
    }

    fn point_from(&mut self, source: CardKey, waits: Waits) -> BoardAction {
        let card = self.board.as_ref().and_then(|board| {
            let at = board.find(&source)?;
            board.card(at)
        });
        let Some(card) = card else {
            return BoardAction::None;
        };
        if let Err(why) = Waiter::of(card, waits) {
            return BoardAction::Told(why);
        }
        self.dragging = None;
        self.asks = Asking::Points(Pointing { waits, source });
        BoardAction::Redraw
    }

    fn pointed(&self, pointing: &Pointing) -> Result<Pointed, String> {
        let gone = || "the flow is gone".to_owned();
        let board = self.board.as_ref().ok_or_else(gone)?;
        let source = board.find(&pointing.source).and_then(|at| board.card(at));
        let held = self.aim().ok_or_else(gone)?;
        let aim = Aim::at(board, &held).ok_or_else(gone)?;
        points::pointed(board, source.ok_or_else(gone)?, pointing.waits, &aim)
    }

    fn set_wait(&mut self, pointing: &Pointing) -> BoardAction {
        match self.pointed(pointing) {
            Ok(pointed) => {
                self.stop_asking();
                BoardAction::Wait(Box::new(pointed.asks))
            }
            Err(why) => BoardAction::Told(why),
        }
    }

    fn stop_asking(&mut self) {
        let Asking::Points(pointing) = std::mem::take(&mut self.asks) else {
            return;
        };
        let Some(board) = self.board.clone() else {
            return;
        };
        let Some(at) = board.find(&pointing.source) else {
            return;
        };
        match self.tab {
            BoardTab::Board => {
                let _ = self.select(at);
            }
            BoardTab::Dependencies => {
                let key = board.card(at).and_then(NodeKey::of_card);
                self.chart.follow(&board, key);
            }
        }
    }

    fn clear(&mut self) -> BoardAction {
        let Some(card) = self.selected() else {
            return BoardAction::Told(
                "no flow runs for it here, so it waits on nothing".to_owned(),
            );
        };
        match points::kept_waits(card).as_slice() {
            [] => BoardAction::Told(format!("{} waits on no flow", card.title)),
            [only] => clears(card, *only),
            _ => {
                self.asks = Asking::Clears(card.key.clone());
                BoardAction::Redraw
            }
        }
    }

    fn clear_one(&mut self, waits: Waits) -> BoardAction {
        let asks = std::mem::take(&mut self.asks);
        let board = self.board.as_ref();
        let card = board.and_then(|board| {
            let at = board.find(asks.source()?)?;
            board.card(at)
        });
        card.map_or(BoardAction::Redraw, |card| clears(card, waits))
    }

    fn asked_key(&mut self, key: PaneKey) -> AskedKey {
        if key == PaneKey::Bare(KeyCode::Esc) && self.asks != Asking::Nothing {
            self.stop_asking();
            return AskedKey::Handled(BoardAction::Redraw);
        }
        match &self.asks {
            Asking::Nothing => AskedKey::Pass,
            Asking::Points(pointing) => match key {
                PaneKey::Bare(KeyCode::Enter) => {
                    let pointing = pointing.clone();
                    AskedKey::Handled(self.set_wait(&pointing))
                }
                PaneKey::Shortcut('x' | 'J' | 'K') => AskedKey::Handled(BoardAction::None),
                _ => AskedKey::Pass,
            },
            Asking::Clears(_) => match key {
                PaneKey::Shortcut('a') => AskedKey::Handled(self.clear_one(Waits::ToStart)),
                PaneKey::Shortcut('A') => AskedKey::Handled(self.clear_one(Waits::ToLand)),
                PaneKey::Other => AskedKey::Pass,
                _ => {
                    self.asks = Asking::Nothing;
                    AskedKey::Dismissed
                }
            },
        }
    }

    fn chart_key(&mut self, key: PaneKey) -> BoardAction {
        let way = match key {
            PaneKey::Shortcut('h') | PaneKey::Bare(KeyCode::Left) => Go::Before,
            PaneKey::Shortcut('l') | PaneKey::Bare(KeyCode::Right) => Go::After,
            PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => Go::Down(1),
            PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => Go::Up(1),
            PaneKey::Shortcut('g') | PaneKey::Bare(KeyCode::Home) => Go::First,
            PaneKey::Shortcut('G') | PaneKey::Bare(KeyCode::End) => Go::Last,
            PaneKey::Bare(KeyCode::PageDown) => Go::Down(PAGE_NODES),
            PaneKey::Bare(KeyCode::PageUp) => Go::Up(PAGE_NODES),
            PaneKey::Shortcut('J' | 'K') => {
                return BoardAction::Told("the board orders its cards: Tab goes there".to_owned());
            }
            PaneKey::Shortcut(_) | PaneKey::Ctrl(_) | PaneKey::Bare(_) | PaneKey::Other => {
                return BoardAction::None;
            }
        };
        let Some(board) = self.board.clone() else {
            return BoardAction::None;
        };
        redrawn(self.chart.go(&board, way))
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> BoardAction {
        if key.kind == KeyEventKind::Release {
            return BoardAction::None;
        }
        self.clicked = None;
        let is_press = key.kind == KeyEventKind::Press;
        let pane_key = PaneKey::of(key, shortcuts);
        let opens_or_ends = matches!(pane_key, PaneKey::Bare(KeyCode::Enter | KeyCode::Esc));
        if opens_or_ends && !is_press {
            return BoardAction::None;
        }
        let dismissed = match self.asked_key(pane_key) {
            AskedKey::Handled(action) => return action,
            AskedKey::Dismissed => true,
            AskedKey::Pass => false,
        };
        let action = self.plain_key(key, pane_key, is_press);
        or_redraw(action, dismissed)
    }

    fn plain_key(&mut self, key: &KeyEvent, pane_key: PaneKey, is_press: bool) -> BoardAction {
        match pane_key {
            PaneKey::Bare(KeyCode::Tab | KeyCode::BackTab) if is_press => {
                return self.turn_other();
            }
            PaneKey::Bare(KeyCode::Enter) => return self.open(),
            PaneKey::Shortcut('a') => return self.point(Waits::ToStart),
            PaneKey::Shortcut('A') => return self.point(Waits::ToLand),
            PaneKey::Shortcut('x') => return self.clear(),
            _ => {}
        }
        let shifts = key.modifiers == KeyModifiers::SHIFT && self.asks == Asking::Nothing;
        let shifted = match key.code {
            KeyCode::Down => Some('J'),
            KeyCode::Up => Some('K'),
            _ => None,
        };
        let pane_key = match shifted.filter(|_| shifts) {
            Some(shifted) => PaneKey::Shortcut(shifted),
            None => pane_key,
        };
        if self.tab == BoardTab::Dependencies {
            return self.chart_key(pane_key);
        }
        match pane_key {
            PaneKey::Shortcut('h') | PaneKey::Bare(KeyCode::Left) => self.cross(Way::Left),
            PaneKey::Shortcut('l') | PaneKey::Bare(KeyCode::Right) => self.cross(Way::Right),
            PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => self.step(1),
            PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => self.step(-1),
            PaneKey::Shortcut('g') | PaneKey::Bare(KeyCode::Home) => self.step(isize::MIN),
            PaneKey::Shortcut('G') | PaneKey::Bare(KeyCode::End) => self.step(isize::MAX),
            PaneKey::Bare(KeyCode::PageDown) => self.step(PAGE_CARDS),
            PaneKey::Bare(KeyCode::PageUp) => self.step(-PAGE_CARDS),
            PaneKey::Shortcut('J') => self.shift(1),
            PaneKey::Shortcut('K') => self.shift(-1),
            PaneKey::Shortcut(_) | PaneKey::Ctrl(_) | PaneKey::Bare(_) | PaneKey::Other => {
                BoardAction::None
            }
        }
    }

    #[must_use]
    pub fn mouse(&mut self, mouse: MouseEvent, local: Position, now: Instant) -> BoardAction {
        if self.tab == BoardTab::Dependencies {
            return self.chart_mouse(mouse, local, now);
        }
        match mouse.kind {
            MouseEventKind::ScrollDown => self.scroll(local, WHEEL_ROWS.cast_signed()),
            MouseEventKind::ScrollUp => self.scroll(local, -WHEEL_ROWS.cast_signed()),
            MouseEventKind::Down(MouseButton::Left) => self.press(local, now),
            MouseEventKind::Drag(MouseButton::Left) => self.drag(local),
            MouseEventKind::Up(MouseButton::Left) => self.release(),
            MouseEventKind::Moved => self.forget_drag(),
            _ => BoardAction::None,
        }
    }

    fn chart_mouse(&mut self, mouse: MouseEvent, local: Position, now: Instant) -> BoardAction {
        let rows = WHEEL_ROWS.cast_signed();
        let across = mouse.modifiers == KeyModifiers::SHIFT;
        match mouse.kind {
            MouseEventKind::ScrollDown if across => redrawn(self.chart.scroll_across(1)),
            MouseEventKind::ScrollUp if across => redrawn(self.chart.scroll_across(-1)),
            MouseEventKind::ScrollRight => redrawn(self.chart.scroll_across(1)),
            MouseEventKind::ScrollLeft => redrawn(self.chart.scroll_across(-1)),
            MouseEventKind::ScrollDown => redrawn(self.chart.scroll(rows)),
            MouseEventKind::ScrollUp => redrawn(self.chart.scroll(-rows)),
            MouseEventKind::Down(MouseButton::Left) => self.press_chart(local, now),
            _ => BoardAction::None,
        }
    }

    fn dismiss_clear(&mut self) -> bool {
        if matches!(self.asks, Asking::Clears(_)) {
            self.asks = Asking::Nothing;
            true
        } else {
            false
        }
    }

    fn press_chart(&mut self, at: Position, now: Instant) -> BoardAction {
        let prior = self.clicked.take();
        let dismissed = self.dismiss_clear();
        let action = self.press_chart_at(at, now, prior);
        or_redraw(action, dismissed)
    }

    fn press_chart_at(&mut self, at: Position, now: Instant, prior: Option<Click>) -> BoardAction {
        if let Some(turned) = self.press_tab(at) {
            return turned;
        }
        let Some(board) = self.board.clone() else {
            return BoardAction::None;
        };
        let key = match self.chart.press(at) {
            Pressed::Nothing => return BoardAction::None,
            Pressed::Scrolled => return BoardAction::Redraw,
            Pressed::On(key) => key,
        };
        self.chart.select(&board, key.clone());
        if self.chart.key() != Some(&key) {
            return BoardAction::None;
        }
        self.click(prior, Clicked::Node(key), now)
            .unwrap_or(BoardAction::Redraw)
    }

    fn press_tab(&mut self, at: Position) -> Option<BoardAction> {
        match self.tabs {
            HeaderTabs::None => None,
            HeaderTabs::Toggle(shown) => shown.contains(at).then(|| self.turn_other()),
            HeaderTabs::Both {
                board,
                dependencies,
            } => {
                let tab = if board.contains(at) {
                    BoardTab::Board
                } else if dependencies.contains(at) {
                    BoardTab::Dependencies
                } else {
                    return None;
                };
                if tab == self.tab {
                    Some(BoardAction::None)
                } else {
                    Some(self.turn_other())
                }
            }
        }
    }

    fn click(&mut self, prior: Option<Click>, key: Clicked, now: Instant) -> Option<BoardAction> {
        let twice = prior.is_some_and(|before| {
            before.key == key && now.saturating_duration_since(before.at) < DOUBLE_CLICK
        });
        if !twice {
            self.clicked = Some(Click { key, at: now });
            return None;
        }
        Some(match &self.asks {
            Asking::Points(pointing) => {
                let pointing = pointing.clone();
                self.set_wait(&pointing)
            }
            Asking::Nothing | Asking::Clears(_) => self.open(),
        })
    }

    fn scroll(&mut self, at: Position, by: isize) -> BoardAction {
        let Some(lane) = self.laid.lane_at(at.x) else {
            return BoardAction::None;
        };
        let most = lane
            .rows
            .len()
            .saturating_sub(usize::from(lane.body.height));
        let top = &mut self.tops[lane.column.index()];
        let scrolled = top.saturating_add_signed(by).min(most);
        self.reveals = Reveals::Nothing;
        if *top == scrolled {
            return BoardAction::None;
        }
        *top = scrolled;
        BoardAction::Redraw
    }

    fn press(&mut self, at: Position, now: Instant) -> BoardAction {
        let prior = self.clicked.take();
        let dismissed = self.dismiss_clear();
        let action = self.press_at(at, now, prior);
        or_redraw(action, dismissed)
    }

    fn press_at(&mut self, at: Position, now: Instant, prior: Option<Click>) -> BoardAction {
        self.dragging = None;
        if let Some(turned) = self.press_tab(at) {
            return turned;
        }
        let mut edges = self.laid.edges.iter();
        if let Some(edge) = edges.find(|edge| edge.at.contains(at)) {
            return self.enter(edge.column);
        }
        let Some(lane) = self.laid.lane_at(at.x) else {
            return BoardAction::None;
        };
        if lane.heading.contains(at) {
            let column = lane.column;
            return self.enter(column);
        }
        if let Some(by) = lane.more.scroll_step_at(at, lane.body.height) {
            return self.scroll(at, by);
        }
        let Some(Row::Card { at: card_at, .. }) = lane.row_at(at) else {
            return BoardAction::None;
        };
        let _ = self.select(card_at);
        let Some(key) = self.selected.as_ref().map(|it| it.key.clone()) else {
            return BoardAction::None;
        };
        if let Some(action) = self.click(prior, Clicked::Card(key.clone()), now) {
            return action;
        }
        if self.asks == Asking::Nothing {
            self.dragging = Some(Dragging {
                key,
                from: at,
                over: None,
            });
        }
        BoardAction::Redraw
    }

    fn drag(&mut self, at: Position) -> BoardAction {
        let Some(dragging) = &mut self.dragging else {
            return BoardAction::None;
        };
        if dragging.over.is_none() && dragging.from == at {
            return BoardAction::None;
        }
        let Some(lane) = self.laid.nearest_lane(at.x) else {
            return BoardAction::None;
        };
        self.clicked = None;
        dragging.over = Some(lane.drop_at(at.y));
        let most = lane
            .rows
            .len()
            .saturating_sub(usize::from(lane.body.height));
        let top = &mut self.tops[lane.column.index()];
        if at.y <= lane.body.y {
            *top = top.saturating_sub(1);
        } else if at.y + 1 >= lane.body.bottom() {
            *top = (*top + 1).min(most);
        }
        BoardAction::Redraw
    }

    fn forget_drag(&mut self) -> BoardAction {
        match self.dragging.take() {
            Some(_) => BoardAction::Redraw,
            None => BoardAction::None,
        }
    }

    fn release(&mut self) -> BoardAction {
        let Some(dragging) = self.dragging.take() else {
            return BoardAction::None;
        };
        let (Some(board), Some(over)) = (&self.board, dragging.over) else {
            return BoardAction::Redraw;
        };
        let Some(from) = board.find(&dragging.key) else {
            return BoardAction::Redraw;
        };
        match answered(board.drop_at(from, over)) {
            BoardAction::None => BoardAction::Redraw,
            action => action,
        }
    }

    fn laid_rows(
        &mut self,
        board: &Board,
        columns: Range<usize>,
        fitted: &Fitted,
        frame: Frame,
    ) -> Vec<LaneRows> {
        let mut lanes = Vec::with_capacity(columns.len());
        for shown in &fitted.shown[columns] {
            let body = frame.body_of(*shown);
            let lane = LaneRows::of(board, shown.column, body.width, self.spinner);
            let room = usize::from(body.height);
            let top = &mut self.tops[shown.column.index()];
            *top = (*top).min(lane.rows.len().saturating_sub(room));
            let selected = self.selected.as_ref().map(|it| it.at);
            let selected = selected.filter(|at| at.column == shown.column);
            let revealed = selected.filter(|at| match self.reveals {
                Reveals::Nothing => false,
                Reveals::CardThatLeft => !lane.starts_in(*at, *top..*top + room),
                Reveals::Card => true,
            });
            if let Some(at) = revealed {
                *top = lane.top_revealing(at, *top, room);
            }
            lanes.push(lane);
        }
        lanes
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focused: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<crate::cursor::CursorPlacement> {
        self.laid = LaidBoard::default();
        self.tabs = HeaderTabs::None;
        if area.is_empty() {
            return None;
        }
        let Some(board) = self.board.clone() else {
            render::draw_loading(buffer, area);
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        };
        let bare = Frame::of(area, false, 0);
        self.tabs = render::draw_header(buffer, bare.header, &board, self.tab).translated(area);
        if board.is_empty() {
            render::draw_empty(buffer, bare.columns, &board);
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        }
        let footer = self.footer(
            &board,
            shortcuts,
            bare.header.width,
            Frame::footer_cap(area.height),
        );
        let footer_rows = footer.rows();
        let cursor = match self.tab {
            BoardTab::Board => self.draw_columns(buffer, area, &board, focused, footer_rows),
            BoardTab::Dependencies => {
                let frame = Frame::of(area, !board.chart.nodes.is_empty(), footer_rows);
                let source = self.asks.source().and_then(|key| board.find(key));
                let source = source.and_then(|at| NodeKey::of_card(board.card(at)?));
                let look = chart_pane::Look {
                    lit: if focused { Lit::Focused } else { Lit::Resting },
                    spinner: self.spinner,
                    source: source.as_ref(),
                    empty: render::nothing_waits(shortcuts),
                };
                self.chart.draw(buffer, area, frame, &board, &look)
            }
        };
        if let Some(at) = Frame::of(area, false, footer_rows).footer {
            render::draw_footer(buffer, at, &footer);
        }
        cursor.or_else(|| crate::cursor::navigation_on_row(buffer, area, area.y))
    }

    fn footer(
        &self,
        board: &Board,
        shortcuts: SingleKeyShortcuts,
        width: u16,
        rows_max: u16,
    ) -> Footer {
        if rows_max == 0 {
            return Footer::default();
        }
        match &self.asks {
            Asking::Nothing => {
                let does = does(board, self.aim().as_ref());
                render::hints(self.tab, &does, shortcuts, width, rows_max)
            }
            Asking::Points(pointing) => {
                let (said, tone) = self.pointing_said(board, pointing);
                let source = board.find(&pointing.source).and_then(|at| board.card(at));
                let waits = source.map(points::may_wait).unwrap_or_default();
                render::pointing_lines(&said, tone, &waits, shortcuts, width, rows_max)
            }
            Asking::Clears(source) => {
                let card = board.find(source).and_then(|at| board.card(at));
                let Some((card, ties)) = card.and_then(|it| Some((it, it.ties.as_ref()?))) else {
                    return Footer::default();
                };
                let kept: Vec<(&str, String)> = [("a", Waits::ToStart), ("A", Waits::ToLand)]
                    .into_iter()
                    .filter_map(|(key, waits)| {
                        let after = ties.after(waits)?;
                        Some((key, format!("{} {}", tree::verb(waits), after.target)))
                    })
                    .collect();
                render::clearing_lines(&card.title, &kept, shortcuts, width)
            }
        }
    }

    fn pointing_said(&self, board: &Board, pointing: &Pointing) -> (String, Tone) {
        let is_source = |held: &Held| {
            let Held::Card(at) = held else {
                return false;
            };
            board
                .card(*at)
                .is_some_and(|card| card.key == pointing.source)
        };
        if self.aim().as_ref().is_some_and(is_source) {
            let source = board.find(&pointing.source).and_then(|at| board.card(at));
            let title = source.map_or("", |card| card.title.as_str());
            let said = format!(
                "{title} {} … move to the one that goes first",
                tree::verb(pointing.waits)
            );
            return (said, Tone::Waits);
        }
        match self.pointed(pointing) {
            Ok(pointed) => (pointed.said, Tone::Sets),
            Err(why) => (why, Tone::Refuses),
        }
    }

    fn draw_columns(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        board: &Board,
        focused: bool,
        footer_rows: u16,
    ) -> Option<crate::cursor::CursorPlacement> {
        let local = |at: Rect| Rect {
            x: at.x - area.x,
            y: at.y - area.y,
            ..at
        };
        let selected = self.selected.as_ref().map(|it| it.at);
        let column = selected.map(|at| at.column);
        let bare = Frame::of(area, false, footer_rows);
        let fitted = render::fitted(board, bare.columns.width, column, self.first);
        let frame = Frame::of(area, fitted.hides(), footer_rows);
        self.first = fitted.before.len();
        if let Some(hidden) = frame.hidden {
            let edges = render::draw_hidden(buffer, hidden, board, &fitted);
            let edges = edges.into_iter().map(|edge| Edge {
                at: local(edge.at),
                ..edge
            });
            self.laid.edges.extend(edges);
        }
        let lanes = self.laid_rows(board, 0..fitted.shown.len(), &fitted, frame);
        self.reveals = Reveals::Nothing;
        let lit = if focused { Lit::Focused } else { Lit::Resting };
        let mut cursor = None;
        for (shown, lane) in fitted.shown.iter().zip(lanes) {
            let body = frame.body_of(*shown);
            let heading = Rect {
                y: frame.columns.y,
                height: body.y - frame.columns.y,
                ..body
            };
            let is_lit = focused && column == Some(shown.column);
            render::draw_heading(buffer, heading, board, shown.column, is_lit);
            let top = self.tops[shown.column.index()];
            let look = LaneLook {
                board,
                selected: selected.and_then(|at| Some((at, board.card(at)?))),
                lit,
                dragged: self.dragged(board),
                drop: self.drop_shown(board),
                source: self.asks.source().and_then(|key| board.find(key)),
            };
            let more = render::draw_lane(buffer, body, &lane, top, &look);
            if let Some(span) = selected.and_then(|at| lane.span_of(at))
                && let Some(row) = span.start.checked_sub(top)
                && row < usize::from(body.height)
            {
                let row = body.y + u16::try_from(row).expect("a row of the body");
                cursor = crate::cursor::navigation_on_row(buffer, body, row);
            }
            self.laid.lanes.push(LaidLane {
                column: shown.column,
                heading: local(heading),
                body: local(body),
                top,
                rows: lane.rows,
                more: more.translated(area),
            });
        }
        cursor
    }

    fn dragged(&self, board: &Board) -> Option<At> {
        let dragging = self.dragging.as_ref()?;
        dragging.over?;
        board.find(&dragging.key)
    }

    fn drop_shown(&self, board: &Board) -> Option<At> {
        let over = self.dragging.as_ref()?.over?;
        let from = self.dragged(board)?;
        matches!(board.drop_at(from, over), Ok(Some(_))).then_some(over)
    }
}

fn clears(card: &Card, waits: Waits) -> BoardAction {
    match points::cleared(card, waits) {
        Ok(asks) => BoardAction::Wait(Box::new(asks)),
        Err(why) => BoardAction::Told(why),
    }
}

const fn redrawn(changed: bool) -> BoardAction {
    if changed {
        BoardAction::Redraw
    } else {
        BoardAction::None
    }
}

fn or_redraw(action: BoardAction, dismissed: bool) -> BoardAction {
    match action {
        BoardAction::None if dismissed => BoardAction::Redraw,
        action => action,
    }
}

fn does(board: &Board, held: Option<&Held>) -> Vec<Does> {
    let Some(held) = held else {
        return Vec::new();
    };
    let (at, card) = match held {
        Held::Card(at) => {
            let Some(card) = board.card(*at) else {
                return Vec::new();
            };
            (*at, card)
        }
        Held::Pull(pull) => {
            return if PageLink::of_pull(pull).is_some() {
                vec![Does::OpensPull]
            } else {
                Vec::new()
            };
        }
        Held::Unlisted(_) => return Vec::new(),
    };
    let done = at.column == Column::Done;
    let opens_pull = done && matches!(card.opens, Opens::Browse(_));
    let relates = || {
        let mut others = board.places();
        others.any(|(_, other)| other.relation_to(card).is_some())
    };
    let ends_wait = || {
        let mut kept = points::kept_waits(card).into_iter();
        kept.any(|waits| points::cleared(card, waits).is_ok())
    };
    let does = [
        (Does::Reorders, board.can_reorder(at)),
        (Does::Relates, relates()),
        (Does::OpensPull, opens_pull),
        (Does::Opens, !opens_pull),
        (Does::EndsWait, ends_wait()),
    ];
    let does = does.into_iter().filter(|(_, holds)| *holds);
    let waits = points::may_wait(card).into_iter().map(Does::Waits);
    does.map(|(does, _)| does).chain(waits).collect()
}

fn answered(asked: Result<Option<Asks>, String>) -> BoardAction {
    match asked {
        Ok(Some(asks)) => BoardAction::Move(asks),
        Ok(None) => BoardAction::None,
        Err(why) => BoardAction::Told(why),
    }
}

fn nearest(board: &Board, was: Option<At>) -> Option<Selected> {
    let in_column = |column: Column, index: usize| {
        let places: Vec<(At, &Card)> = board.places_in(column).collect();
        let at = index.min(places.len().checked_sub(1)?);
        let (at, card) = places[at];
        Some(Selected::of(at, card))
    };
    let beside = was.and_then(|was| {
        let before = board.lane(was.column).groups.iter().take(was.group);
        let index = before.map(|group| group.cards.len()).sum::<usize>() + was.index;
        in_column(was.column, index)
    });
    beside.or_else(|| {
        Column::ALL
            .into_iter()
            .find_map(|column| in_column(column, 0))
    })
}

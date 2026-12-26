mod model;
mod render;
#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use crate::cadence::Cadence;
use crate::machines::Machine;
use crate::menu::PaneKey;
use crate::sidebar::SpinnerFrame;

pub use model::{Asks, Board, Card, CardKey, LANDED_KIND, LANDED_MAX, Landed, Opens, Source};

use model::{At, Column};
use render::{Edge, Fitted, Frame, Hinted, LaneLook, LaneRows, Lit, Row};

pub const TAB: &str = "Board";

const DOUBLE_CLICK: Duration = Duration::from_millis(500);

const WHEEL_ROWS: usize = 3;

const PAGE_CARDS: isize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardAction {
    None,
    Redraw,
    Open(Opens),
    Move(Asks),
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

#[derive(Clone, Debug)]
struct Click {
    key: CardKey,
    at: Instant,
}

#[derive(Clone, Debug)]
struct LaidLane {
    column: Column,
    heading: Rect,
    body: Rect,
    top: usize,
    rows: Vec<Row>,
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
}

impl PartialEq for BoardPane {
    fn eq(&self, other: &Self) -> bool {
        self.board == other.board
            && self.selected == other.selected
            && self.tops == other.tops
            && self.first == other.first
    }
}

impl Eq for BoardPane {}

impl BoardPane {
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
        let selected = self.selected.as_ref()?;
        self.board.as_ref()?.card(selected.at)
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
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
        self.selected().map_or(BoardAction::None, |card| {
            BoardAction::Open(card.opens.clone())
        })
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> BoardAction {
        if key.kind == KeyEventKind::Release {
            return BoardAction::None;
        }
        if key.modifiers == KeyModifiers::SHIFT {
            match key.code {
                KeyCode::Down => return self.shift(1),
                KeyCode::Up => return self.shift(-1),
                _ => {}
            }
        }
        match PaneKey::of(key, shortcuts) {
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
            PaneKey::Bare(KeyCode::Enter) if key.kind == KeyEventKind::Press => self.open(),
            PaneKey::Shortcut(_) | PaneKey::Ctrl(_) | PaneKey::Bare(_) | PaneKey::Other => {
                BoardAction::None
            }
        }
    }

    #[must_use]
    pub fn mouse(&mut self, mouse: MouseEvent, local: Position, now: Instant) -> BoardAction {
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
        self.dragging = None;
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
        let Some(Row::Card { at: card_at, .. }) = lane.row_at(at) else {
            return BoardAction::None;
        };
        let _ = self.select(card_at);
        let Some(key) = self.selected.as_ref().map(|it| it.key.clone()) else {
            return BoardAction::None;
        };
        let twice = self.clicked.take().is_some_and(|before| {
            before.key == key && now.saturating_duration_since(before.at) < DOUBLE_CLICK
        });
        if twice {
            return self.open();
        }
        self.clicked = Some(Click {
            key: key.clone(),
            at: now,
        });
        self.dragging = Some(Dragging {
            key,
            from: at,
            over: None,
        });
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
        if area.is_empty() {
            return None;
        }
        let Some(board) = self.board.clone() else {
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        };
        let selected = self.selected.as_ref().map(|it| it.at);
        let column = selected.map(|at| at.column);
        let bare = Frame::of(area, false);
        render::draw_header(buffer, bare.header, &board);
        if board.is_empty() {
            render::draw_empty(buffer, bare.columns, &board);
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        }
        let fitted = render::fitted(&board, bare.columns.width, column, self.first);
        let frame = Frame::of(area, fitted.hides());
        self.first = fitted.before.len();
        let local = |at: Rect| Rect {
            x: at.x - area.x,
            y: at.y - area.y,
            ..at
        };
        if let Some(hidden) = frame.hidden {
            let edges = render::draw_hidden(buffer, hidden, &board, &fitted);
            let edges = edges.into_iter().map(|edge| Edge {
                at: local(edge.at),
                ..edge
            });
            self.laid.edges.extend(edges);
        }
        let lanes = self.laid_rows(&board, 0..fitted.shown.len(), &fitted, frame);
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
            render::draw_heading(buffer, heading, &board, shown.column, is_lit);
            let top = self.tops[shown.column.index()];
            let look = LaneLook {
                board: &board,
                selected: selected.and_then(|at| Some((at, board.card(at)?))),
                lit,
                dragged: self.dragged(&board),
                drop: self.drop_shown(&board),
            };
            render::draw_lane(buffer, body, &lane, top, &look);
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
            });
        }
        if let Some(footer) = frame.footer {
            render::draw_footer(buffer, footer, hinted(&board, selected), shortcuts);
        }
        cursor.or_else(|| crate::cursor::navigation_on_row(buffer, area, area.y))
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

fn hinted(board: &Board, selected: Option<At>) -> Hinted {
    let card = selected.and_then(|at| board.card(at));
    let related = card.is_some_and(|card| {
        let mut others = board.places();
        others.any(|(_, other)| other.relation_to(card).is_some())
    });
    Hinted {
        ordered: selected.is_some_and(|at| at.column.is_ordered()),
        related,
        done: selected.is_some_and(|at| at.column == Column::Done),
    }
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

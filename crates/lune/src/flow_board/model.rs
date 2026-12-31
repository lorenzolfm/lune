use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::SystemTime;

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{
    DependencySummary, FlowBadgeKind, FlowPlace, FlowStageKind, FlowStatus, LandingPlace,
    LandingTurn, MoveTo, PauseReason,
};
use lune_domain::projects::WorktreeId;
use lune_protocol::github::{GitHubIssuePage, PullPage};
use lune_protocol::moonlight::Hue;
use luned::api::JournalEvent;
use luned::journal::Kind;
use luned::links::PageLink;

use super::chart::Chart;
use crate::flow_moves::FlowMove;
use crate::flow_pick::Waits;
use crate::flow_waits::WaitChange;
use crate::indicators;
use crate::machines::Machine;
use crate::menu;
use crate::sections::{
    FlowEntry, LandHoldEdit, OvernightOrderEntry, OvernightOrderState, Relation, one_line,
};
use crate::sidebar::Place;

pub const LANDED_KIND: &str = Kind::FlowLanded.name();

pub const LANDED_MAX: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Column {
    UpNext,
    Building,
    Review,
    Landing,
    Done,
}

impl Column {
    pub const ALL: [Column; 5] = [
        Column::UpNext,
        Column::Building,
        Column::Review,
        Column::Landing,
        Column::Done,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Column::UpNext => "Up next",
            Column::Building => "Building",
            Column::Review => "Review",
            Column::Landing => "Landing",
            Column::Done => "Done today",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Column::UpNext => 0,
            Column::Building => 1,
            Column::Review => 2,
            Column::Landing => 3,
            Column::Done => 4,
        }
    }

    #[must_use]
    pub fn of(flow: &FlowEntry) -> Column {
        if let Some(FlowPlace::Start(_)) = flow.place {
            return Column::UpNext;
        }
        match flow.status {
            FlowStatus::Queued => Column::UpNext,
            FlowStatus::Merged | FlowStatus::PrOpen | FlowStatus::Reviewed => Column::Done,
            FlowStatus::ConfirmMerge | FlowStatus::Held { .. } => Column::Landing,
            FlowStatus::Running
            | FlowStatus::StoppingForTakeOver
            | FlowStatus::WaitingInteractive
            | FlowStatus::Paused { .. } => match flow.stage_kind {
                Some(FlowStageKind::Implement) => Column::Building,
                Some(FlowStageKind::Review) => Column::Review,
                Some(FlowStageKind::Land) => Column::Landing,
                None => Column::guessed(flow),
            },
        }
    }

    fn guessed(flow: &FlowEntry) -> Column {
        if flow.landing || flow.status.pause_reason().is_some_and(is_of_landing) {
            Column::Landing
        } else if flow.reviews {
            Column::Review
        } else {
            Column::Building
        }
    }
}

const _: () = assert!(Column::ALL.len() == 5);

const fn is_of_landing(reason: PauseReason) -> bool {
    matches!(
        reason,
        PauseReason::PullRequestBlocked
            | PauseReason::PullRequestUnstable
            | PauseReason::ChecksTimedOut
            | PauseReason::ChecksFetchFailed
            | PauseReason::ChecksNeverStarted
            | PauseReason::ChecksUnchangedHead
            | PauseReason::FixChecksAttemptsExhausted
            | PauseReason::RebaseFailed
            | PauseReason::RebasePostConditionFailed
            | PauseReason::RebaseAttemptsExhausted
            | PauseReason::MergeFailed
            | PauseReason::LandAfterFailed
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    pub at: SystemTime,
    pub pr: PullPage,
    pub title: Option<String>,
    pub project: Option<String>,
    pub folder: Option<String>,
}

impl Landed {
    #[must_use]
    pub fn of_api(event: &JournalEvent) -> Option<Landed> {
        if event.kind != LANDED_KIND {
            return None;
        }
        let said = |field: &Option<String>| {
            let said = one_line(field.as_deref()?);
            (!said.is_empty()).then_some(said)
        };
        Some(Landed {
            at: SystemTime::try_from(event.at?).ok()?,
            pr: PullPage::parse(event.pr.as_deref()?).ok()?,
            title: said(&event.title),
            project: said(&event.project),
            folder: said(&event.worktree),
        })
    }

    #[must_use]
    pub fn is_of(&self, project: &str, dir: &Path) -> bool {
        self.project.as_deref() == Some(project)
            || self
                .folder
                .as_deref()
                .is_some_and(|folder| Path::new(folder).starts_with(dir))
    }

    fn headline(&self) -> String {
        match (&self.title, self.folder.as_deref().and_then(folder_name)) {
            (Some(title), _) => title.clone(),
            (None, Some(name)) => name.to_owned(),
            (None, None) => self.pr.number().to_string(),
        }
    }
}

#[must_use]
pub fn folder_name(folder: &str) -> Option<&str> {
    let name = folder.trim_end_matches('/').rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardKey {
    Flow(Machine, WorktreeId),
    Order(Machine, GitHubIssuePage),
    Landed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opens {
    Go { on: Machine, place: Place },
    Browse(PageLink),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    Quiet,
    Stopped,
    NeedsYou,
}

impl Attention {
    #[must_use]
    pub const fn stands_out(self) -> bool {
        !matches!(self, Attention::Quiet)
    }

    fn of(status: FlowStatus) -> Attention {
        if status.needs_you() {
            Attention::NeedsYou
        } else if matches!(status, FlowStatus::Paused { .. } | FlowStatus::Held { .. }) {
            Attention::Stopped
        } else {
            Attention::Quiet
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub key: CardKey,
    pub on: Machine,
    pub title: String,
    pub glyph: &'static str,
    pub spins: bool,
    pub number: Option<NonZeroU32>,
    pub hue: Hue,
    pub attention: Attention,
    pub holds_up: bool,
    pub project: Option<String>,
    pub machine: Option<String>,
    pub harness: Option<Harness>,
    pub harness_next: Option<FlowHarness>,
    pub doing: Option<String>,
    pub since: Option<SystemTime>,
    pub waits: Vec<String>,
    pub turn: Option<LandingTurn>,
    pub folder: Option<String>,
    pub opens: Opens,
    pub ties: Option<Ties>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lands {
    ByItself,
    ByHand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    Ahead,
    HeldByHand,
    Underway,
    StopsShort,
    LeftOpen,
    Over,
    Never,
}

impl Landing {
    fn of(flow: &FlowEntry) -> Landing {
        let column = Column::of(flow);
        let leaves_open = flow.status == FlowStatus::PrOpen;
        if column == Column::Done && !leaves_open {
            return Landing::Over;
        }
        match flow.land_hold {
            LandHoldEdit::NothingToLand => Landing::Never,
            _ if leaves_open => Landing::LeftOpen,
            LandHoldEdit::Free => Landing::Ahead,
            LandHoldEdit::HeldByHand => Landing::HeldByHand,
            LandHoldEdit::Fixed if column == Column::Landing => Landing::Underway,
            LandHoldEdit::Fixed => Landing::StopsShort,
        }
    }

    #[must_use]
    pub const fn lands(self) -> Option<Lands> {
        match self {
            Landing::Ahead | Landing::HeldByHand | Landing::Underway => Some(Lands::ByItself),
            Landing::StopsShort | Landing::LeftOpen => Some(Lands::ByHand),
            Landing::Over | Landing::Never => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ties {
    pub label: Option<String>,
    pub start_after: Option<DependencySummary>,
    pub land_after: Option<DependencySummary>,
    pub pull: Option<PullPage>,
    pub waits_to_start: bool,
    pub land: Landing,
}

impl Ties {
    fn of(flow: &FlowEntry) -> Ties {
        Ties {
            label: flow.label.as_ref().map(ToString::to_string),
            start_after: flow.start_after.clone(),
            land_after: flow.land_after.clone(),
            pull: flow.pull_request.clone(),
            waits_to_start: Column::of(flow) == Column::UpNext,
            land: Landing::of(flow),
        }
    }

    #[must_use]
    pub const fn after(&self, waits: Waits) -> Option<&DependencySummary> {
        match waits {
            Waits::ToStart => self.start_after.as_ref(),
            Waits::ToLand => self.land_after.as_ref(),
        }
    }

    fn waits_on(&self, other: WorktreeId) -> bool {
        let after = [&self.start_after, &self.land_after];
        let mut after = after.into_iter().flatten();
        after.any(|it| it.worktree == Some(other))
    }
}

impl Card {
    #[must_use]
    pub fn worktree(&self) -> Option<WorktreeId> {
        match &self.key {
            CardKey::Flow(_, worktree) => Some(*worktree),
            CardKey::Order(..) | CardKey::Landed(_) => None,
        }
    }

    #[must_use]
    pub fn relation_to(&self, selected: &Card) -> Option<Relation> {
        let (own, other) = (self.worktree()?, selected.worktree()?);
        if self.on != selected.on || own == other {
            return None;
        }
        let waits = |card: &Card, on| card.ties.as_ref().is_some_and(|ties| ties.waits_on(on));
        if waits(selected, own) {
            return Some(Relation::AwaitedBy);
        }
        waits(self, other).then_some(Relation::WaitsOn)
    }

    #[must_use]
    pub fn called(&self) -> &str {
        let label = self.ties.as_ref().and_then(|ties| ties.label.as_deref());
        label.unwrap_or(&self.title)
    }

    fn is_fixed(&self) -> bool {
        self.turn.is_some_and(LandingTurn::is_fixed)
    }

    fn of_flow(
        flow: &FlowEntry,
        landed: Option<&Landed>,
        many_machines: bool,
        wall: SystemTime,
    ) -> Card {
        let column = Column::of(flow);
        let attention = Attention::of(flow.status);
        let is_held = matches!(flow.status, FlowStatus::Held { .. });
        let waits_its_turn = is_held && flow.land_after.is_some();
        let done = column == Column::Done;
        let (glyph, _) = indicators::flow_status_glyph(flow.status.kind());
        let lands = landing_place(flow).filter(|_| column == Column::Landing);
        let number = match column {
            Column::UpNext => flow.up_next,
            Column::Landing => lands.map(|place| place.number),
            Column::Building | Column::Review | Column::Done => None,
        };
        let pull = landed
            .map(|landed| &landed.pr)
            .or(flow.pull_request.as_ref());
        let doing = if done {
            Some(match pull {
                Some(pull) => format!("{} {}", pull.number(), flow.verdict),
                None => flow.verdict.clone(),
            })
        } else if column == Column::UpNext && !attention.stands_out() {
            None
        } else {
            Some(flow.doing())
        };
        let detail = crate::local_time::flow_reset_detail(
            flow.status,
            flow.limit_resets_at,
            flow.detail.as_deref(),
            wall,
        );
        let waits = [detail]
            .into_iter()
            .flatten()
            .chain(flow.notes.iter().cloned())
            .chain(waited_on_said(flow.waited_on_by))
            .map(|said| one_line(&said))
            .filter(|said| !said.is_empty() && !done)
            .collect();
        let browse = pull.filter(|_| done).and_then(PageLink::of_pull);
        Card {
            key: CardKey::Flow(flow.on.clone(), flow.at.worktree),
            on: flow.on.clone(),
            title: one_line(flow.headline()),
            glyph,
            spins: flow.status.kind() == FlowBadgeKind::Running,
            number,
            hue: match attention {
                Attention::NeedsYou => indicators::SemanticStatus::NeedsYou.hue(),
                Attention::Stopped => indicators::SemanticStatus::Held.hue(),
                Attention::Quiet => flow.status.hue(),
            },
            attention,
            holds_up: attention == Attention::NeedsYou && !waits_its_turn,
            project: Some(flow.project.clone()),
            machine: flow.order_of.clone().filter(|_| many_machines),
            harness: flow.harness,
            harness_next: flow.harness_next,
            doing,
            since: flow.since,
            waits,
            turn: lands.map(|place| place.turn),
            folder: Some(flow.folder.as_str().to_owned()),
            opens: match browse {
                Some(link) => Opens::Browse(link),
                None => Opens::Go {
                    on: flow.on.clone(),
                    place: flow.go.clone(),
                },
            },
            ties: Some(Ties::of(flow)),
        }
    }

    fn of_order(order: &OvernightOrderEntry) -> Card {
        let token = indicators::overnight_order_token(&order.state);
        let (attention, why) = match &order.state {
            OvernightOrderState::Queued | OvernightOrderState::Starting => (Attention::Quiet, None),
            OvernightOrderState::Held(why) => (Attention::Stopped, Some(why)),
            OvernightOrderState::Left(why) => (Attention::NeedsYou, Some(why)),
        };
        let doing = match &order.state {
            OvernightOrderState::Queued => "queued",
            OvernightOrderState::Starting => "starting",
            OvernightOrderState::Held(_) => "held",
            OvernightOrderState::Left(_) => "not started",
        };
        let number = order.issue.number().get();
        Card {
            key: CardKey::Order(order.on.clone(), order.issue.clone()),
            on: order.on.clone(),
            title: format!("{} #{number}", order.issue.repository()),
            glyph: token.glyph(),
            spins: false,
            number: None,
            hue: token.hue(),
            attention,
            holds_up: false,
            project: None,
            machine: None,
            harness: None,
            harness_next: None,
            doing: Some(format!("{doing} for {}", order.night)),
            since: None,
            waits: why.into_iter().map(|why| one_line(why)).collect(),
            turn: None,
            folder: None,
            opens: Opens::Browse(menu::overnight_issue_link(&order.issue)),
            ties: None,
        }
    }

    fn of_landed(on: &Machine, landed: &Landed, machine: Option<String>) -> Option<Card> {
        let (glyph, _) = indicators::flow_status_glyph(FlowStatus::Merged.kind());
        let opens = Opens::Browse(PageLink::of_pull(&landed.pr)?);
        let project = landed.project.clone();
        Some(Card {
            key: CardKey::Landed(landed_key(&landed.pr)),
            on: on.clone(),
            title: landed.headline(),
            glyph,
            spins: false,
            number: None,
            hue: FlowStatus::Merged.hue(),
            attention: Attention::Quiet,
            holds_up: false,
            project: project.or_else(|| Some(landed.pr.repository().to_string())),
            machine,
            harness: None,
            harness_next: None,
            doing: Some(format!("{} merged", landed.pr.number())),
            since: Some(landed.at),
            waits: Vec::new(),
            turn: None,
            folder: landed.folder.clone(),
            opens,
            ties: None,
        })
    }
}

fn landing_place(flow: &FlowEntry) -> Option<&LandingPlace> {
    flow.place.as_ref().and_then(FlowPlace::landing)
}

fn waited_on_said(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 flow waits on this".to_owned()),
        count => Some(format!("{count} flows wait on this")),
    }
}

pub fn landed_key(pr: &PullPage) -> String {
    pr.url().to_ascii_lowercase()
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Line {
    Start(Machine),
    Landing(Machine, String),
    Unnumbered,
    Overnight(Machine),
    Unordered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub line: Line,
    pub label: Option<String>,
    pub cards: Vec<Card>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lane {
    pub groups: Vec<Group>,
}

impl Lane {
    pub fn cards(&self) -> impl Iterator<Item = &Card> {
        self.groups.iter().flat_map(|group| &group.cards)
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.groups.iter().map(|group| group.cards.len()).sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub column: Column,
    pub group: usize,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asks {
    pub on: Machine,
    pub asked: FlowMove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitAsks {
    pub on: Machine,
    pub change: WaitChange,
}

pub struct Source<'a> {
    pub flows: Vec<&'a FlowEntry>,
    pub orders: Vec<&'a OvernightOrderEntry>,
    pub landed: Vec<(&'a Machine, &'a Landed)>,
    pub project: Option<String>,
    pub this: &'a str,
    pub many_machines: bool,
    pub day_from: SystemTime,
    pub wall: SystemTime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Board {
    pub project: Option<String>,
    pub flows: usize,
    pub need_you: usize,
    pub wall: SystemTime,
    pub chart: Chart,
    lanes: [Lane; 5],
}

const ONLY_ORDERED: &str = "only the cards of Up next and Landing have an order to change";
const COLUMNS_FOLLOW: &str = "a flow changes column by itself: drag a card only within its column";
const OVERNIGHT_ORDER: &str = "the overnight queue keeps its own order";
const NEVER_PASSES: &str = "a move never takes the landing turn from the flow that holds it";

impl Board {
    #[must_use]
    pub fn of(source: &Source<'_>) -> Board {
        let landed = latest_landed(source);
        let mut lanes: [Lane; 5] = Default::default();
        let mut shown_landed = BTreeSet::new();
        let mut by_column: [Vec<&FlowEntry>; 5] = Default::default();
        for flow in &source.flows {
            by_column[Column::of(flow).index()].push(flow);
        }
        let mut finished = Vec::new();
        for flow in &by_column[Column::Done.index()] {
            if flow.since.is_some_and(|since| since < source.day_from) {
                continue;
            }
            let event = landing_of(flow, &landed);
            shown_landed.extend(event.map(|event| landed_key(&event.pr)));
            finished.push(source.card(flow, event));
        }
        let gone = landed
            .iter()
            .filter(|(key, _)| !shown_landed.contains(*key));
        finished.extend(
            gone.filter_map(|(_, (on, event))| {
                Card::of_landed(on, event, source.machine_shown(on))
            }),
        );
        finished.sort_by_key(|card| Reverse(card.since));
        lanes[Column::UpNext.index()] = source.up_next(&by_column[Column::UpNext.index()]);
        lanes[Column::Landing.index()] = source.landing(&by_column[Column::Landing.index()]);
        for column in [Column::Building, Column::Review] {
            let mut cards: Vec<Card> = by_column[column.index()]
                .iter()
                .map(|flow| source.card(flow, None))
                .collect();
            cards.sort_by_key(|card| match card.attention {
                Attention::NeedsYou => 0,
                Attention::Stopped => 1,
                Attention::Quiet => 2,
            });
            lanes[column.index()] = Lane::unordered(cards);
        }
        lanes[Column::Done.index()] = Lane::unordered(finished);
        let active = |column: &Column| *column != Column::Done;
        let flows = Column::ALL
            .into_iter()
            .filter(active)
            .map(|column| by_column[column.index()].len())
            .sum();
        let need_you = lanes
            .iter()
            .flat_map(Lane::cards)
            .filter(|card| card.attention == Attention::NeedsYou)
            .count();
        let mut board = Board {
            project: source.project.clone(),
            flows,
            need_you,
            wall: source.wall,
            chart: Chart::default(),
            lanes,
        };
        board.chart = Chart::of(&board.places().collect::<Vec<_>>());
        board
    }

    #[must_use]
    pub fn lane(&self, column: Column) -> &Lane {
        &self.lanes[column.index()]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lanes.iter().all(|lane| lane.count() == 0)
    }

    #[must_use]
    pub fn card(&self, at: At) -> Option<&Card> {
        self.lane(at.column)
            .groups
            .get(at.group)?
            .cards
            .get(at.index)
    }

    pub fn places(&self) -> impl Iterator<Item = (At, &Card)> {
        Column::ALL
            .into_iter()
            .flat_map(|column| self.places_in(column))
    }

    pub fn places_in(&self, column: Column) -> impl Iterator<Item = (At, &Card)> {
        let groups = self.lane(column).groups.iter().enumerate();
        groups.flat_map(move |(group, held)| {
            let cards = held.cards.iter().enumerate();
            cards.map(move |(index, card)| {
                let at = At {
                    column,
                    group,
                    index,
                };
                (at, card)
            })
        })
    }

    #[must_use]
    pub fn find(&self, key: &CardKey) -> Option<At> {
        self.places()
            .find_map(|(at, card)| (card.key == *key).then_some(at))
    }

    #[must_use]
    pub fn landed_from(&self, on: &Machine, folder: &str) -> Option<(At, &Card)> {
        self.places_in(Column::Done)
            .find(|(_, card)| card.on == *on && card.folder.as_deref() == Some(folder))
    }

    fn line_of(&self, at: At) -> Result<(&Line, &[Card]), String> {
        let group = &self.lane(at.column).groups[at.group];
        match &group.line {
            Line::Start(_) | Line::Landing(..) => Ok((&group.line, &group.cards)),
            Line::Overnight(_) => Err(OVERNIGHT_ORDER.to_owned()),
            Line::Unordered => Err(ONLY_ORDERED.to_owned()),
            Line::Unnumbered => {
                let on = group.cards[at.index].on.destination();
                let on = on.map_or_else(|| "this machine".to_owned(), ToString::to_string);
                Err(format!(
                    "luned on {on} is too old to number its landing line: update it to move cards"
                ))
            }
        }
    }

    #[must_use]
    pub fn can_reorder(&self, at: At) -> bool {
        let mut ways = [-1, 1].into_iter();
        ways.any(|by| matches!(self.step(at, by), Ok(Some(_))))
    }

    pub fn step(&self, at: At, by: isize) -> Result<Option<Asks>, String> {
        assert_ne!(by, 0, "a card moves up or down");
        let (_, cards) = self.line_of(at)?;
        if cards[at.index].is_fixed() {
            return Err(holds_said(&cards[at.index]));
        }
        let Some(beside) = at
            .index
            .checked_add_signed(by.signum())
            .and_then(|beside| cards.get(beside))
        else {
            return Ok(None);
        };
        if beside.is_fixed() {
            return Err(NEVER_PASSES.to_owned());
        }
        let to = |beside| {
            if by < 0 {
                MoveTo::Before(beside)
            } else {
                MoveTo::After(beside)
            }
        };
        Ok(asks(&cards[at.index], beside, to))
    }

    fn stays(&self, from: At, to: At) -> bool {
        let beside = (to.column, to.group) == (from.column, from.group);
        let count = self.lane(from.column).groups[from.group].cards.len();
        let index = to.index.min(count);
        beside && (index == from.index || index == from.index + 1)
    }

    pub fn drop_at(&self, from: At, to: At) -> Result<Option<Asks>, String> {
        if self.stays(from, to) {
            return Ok(None);
        }
        let (line, cards) = self.line_of(from)?;
        let card = &cards[from.index];
        if to.column != from.column {
            return Err(COLUMNS_FOLLOW.to_owned());
        }
        let Some(target) = self.lane(to.column).groups.get(to.group) else {
            return Ok(None);
        };
        if to.group != from.group {
            return Err(match (line, &target.line) {
                (_, Line::Overnight(_)) => OVERNIGHT_ORDER.to_owned(),
                (Line::Landing(on, _), Line::Landing(other, _)) if on == other => {
                    "each repository lands in its own order".to_owned()
                }
                _ => "each machine orders its own flows".to_owned(),
            });
        }
        if card.is_fixed() {
            return Err(holds_said(card));
        }
        let index = to.index.min(cards.len());
        assert_ne!(index, from.index, "a card that stays was let be");
        let fixed = cards.iter().take_while(|card| card.is_fixed()).count();
        if index < fixed {
            return Err(NEVER_PASSES.to_owned());
        }
        Ok(match cards.get(index) {
            Some(below) => asks(card, below, MoveTo::Before),
            None => asks(card, &cards[index - 1], MoveTo::After),
        })
    }
}

fn holds_said(card: &Card) -> String {
    match card.turn {
        Some(LandingTurn::WithHolder) => {
            "this flow lands together with the one that holds the landing turn".to_owned()
        }
        Some(LandingTurn::Holds | LandingTurn::Waits) | None => {
            "this flow holds the landing turn: it lands first".to_owned()
        }
    }
}

fn asks(card: &Card, beside: &Card, to: impl FnOnce(WorktreeId) -> MoveTo) -> Option<Asks> {
    let (worktree, beside) = (card.worktree()?, beside.worktree()?);
    assert_ne!(worktree, beside, "a flow moves beside another");
    Some(Asks {
        on: card.on.clone(),
        asked: FlowMove {
            worktree,
            to: to(beside),
        },
    })
}

type LandedBy<'a> = BTreeMap<String, (&'a Machine, &'a Landed)>;

fn latest_landed<'a>(source: &Source<'a>) -> LandedBy<'a> {
    let mut latest = LandedBy::new();
    for (on, landed) in &source.landed {
        if landed.at < source.day_from {
            continue;
        }
        latest
            .entry(landed_key(&landed.pr))
            .and_modify(|kept| {
                if kept.1.at < landed.at {
                    *kept = (on, landed);
                }
            })
            .or_insert((on, landed));
    }
    latest
}

fn landing_of<'a>(flow: &FlowEntry, landed: &LandedBy<'a>) -> Option<&'a Landed> {
    if flow.status != FlowStatus::Merged {
        return None;
    }
    let of_pull = flow
        .pull_request
        .as_ref()
        .and_then(|pull| landed.get(&landed_key(pull)));
    let of_folder = || {
        let events = landed.values();
        events
            .filter(|(on, event)| {
                **on == flow.on && event.folder.as_deref() == Some(flow.folder.as_str())
            })
            .max_by_key(|(_, event)| event.at)
    };
    of_pull.or_else(of_folder).map(|(_, event)| *event)
}

impl Lane {
    fn unordered(cards: Vec<Card>) -> Lane {
        let group = (!cards.is_empty()).then_some(Group {
            line: Line::Unordered,
            label: None,
            cards,
        });
        Lane {
            groups: group.into_iter().collect(),
        }
    }
}

impl Source<'_> {
    fn card(&self, flow: &FlowEntry, landed: Option<&Landed>) -> Card {
        Card::of_flow(flow, landed, self.many_machines, self.wall)
    }

    fn named(&self, on: &Machine) -> String {
        on.destination()
            .map_or_else(|| self.this.to_owned(), ToString::to_string)
    }

    fn machine_shown(&self, on: &Machine) -> Option<String> {
        self.many_machines.then(|| self.named(on))
    }

    fn up_next(&self, flows: &[&FlowEntry]) -> Lane {
        let mut by_machine: BTreeMap<&Machine, Vec<&FlowEntry>> = BTreeMap::new();
        for flow in flows {
            by_machine.entry(&flow.on).or_default().push(flow);
        }
        let mut groups = Vec::new();
        for (on, mut flows) in by_machine {
            flows.sort_by_key(|flow| {
                let place = flow.place.as_ref().and_then(FlowPlace::start);
                let place = place.or(flow.up_next);
                (place.is_none(), place, flow.since)
            });
            groups.push(Group {
                line: Line::Start(on.clone()),
                label: self.machine_shown(on),
                cards: flows.iter().map(|flow| self.grouped(flow)).collect(),
            });
        }
        let mut nights: BTreeMap<&Machine, Vec<&OvernightOrderEntry>> = BTreeMap::new();
        for order in &self.orders {
            nights.entry(&order.on).or_default().push(order);
        }
        for (on, orders) in nights {
            groups.push(Group {
                line: Line::Overnight(on.clone()),
                label: Some(match self.machine_shown(on) {
                    Some(machine) => format!("Overnight on {machine}"),
                    None => "Overnight".to_owned(),
                }),
                cards: orders.into_iter().map(Card::of_order).collect(),
            });
        }
        Lane { groups }
    }

    fn grouped(&self, flow: &FlowEntry) -> Card {
        Card {
            machine: None,
            ..self.card(flow, None)
        }
    }

    fn landing(&self, flows: &[&FlowEntry]) -> Lane {
        let mut lines: BTreeMap<Line, Vec<&FlowEntry>> = BTreeMap::new();
        for flow in flows {
            let line = match landing_place(flow) {
                Some(place) => Line::Landing(flow.on.clone(), place.line.clone()),
                None => Line::Unnumbered,
            };
            lines.entry(line).or_default().push(flow);
        }
        let short = |line: &str| line.rsplit('/').next().unwrap_or(line).to_owned();
        let named: Vec<(String, &str)> = lines
            .keys()
            .filter_map(|line| match line {
                Line::Landing(_, name) => Some((short(name), name.as_str())),
                _ => None,
            })
            .collect();
        let shares_name = |name: &str| {
            let short = short(name);
            named
                .iter()
                .any(|(other_short, other)| *other_short == short && *other != name)
        };
        let label_of = |line: &Line| {
            if lines.len() < 2 {
                return None;
            }
            Some(match line {
                Line::Landing(on, name) => {
                    let name = if shares_name(name) {
                        name.clone()
                    } else {
                        short(name)
                    };
                    match self.machine_shown(on) {
                        Some(machine) => format!("{name} on {machine}"),
                        None => name,
                    }
                }
                _ => "Not numbered".to_owned(),
            })
        };
        let labels: Vec<Option<String>> = lines.keys().map(label_of).collect();
        let mut groups: Vec<_> = lines.into_iter().zip(labels).collect();
        groups.sort_by_cached_key(|((line, _), _)| match line {
            Line::Landing(on, name) => (0, Some(on.clone()), short(name).to_lowercase()),
            _ => (1, None, String::new()),
        });
        Lane {
            groups: groups
                .into_iter()
                .map(|((line, mut flows), label)| {
                    flows.sort_by_key(|flow| {
                        let number = landing_place(flow).map(|place| place.number);
                        (number, flow.since)
                    });
                    Group {
                        line,
                        label,
                        cards: flows.iter().map(|flow| self.card(flow, None)).collect(),
                    }
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use lune_protocol::moonlight::{ColorScheme, Contrast};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Style};
    use ratatui::text::{Line as TextLine, Span};

    use super::*;
    use crate::moonlight;

    #[test]
    fn order_cards_match_shared_indicator_tokens_and_recolour_cleanly() {
        let states = [
            OvernightOrderState::Queued,
            OvernightOrderState::Starting,
            OvernightOrderState::Held("frozen".to_owned()),
            OvernightOrderState::Left("needs you".to_owned()),
        ];

        let mut spans = Vec::new();
        for (idx, state) in states.into_iter().enumerate() {
            let expected = indicators::overnight_order_token(&state);
            let order = OvernightOrderEntry {
                on: Machine::Local,
                repo: "/w/lune".to_owned(),
                issue: GitHubIssuePage::parse(&format!(
                    "https://github.com/acme/lune/issues/{}",
                    idx + 1
                ))
                .unwrap(),
                night: "tonight".to_owned(),
                state,
            };
            let card = Card::of_order(&order);
            assert_eq!(card.glyph, expected.glyph());
            assert_eq!(card.hue, expected.hue());
            spans.push(Span::styled(
                format!("{} ", card.glyph),
                Style::new().fg(moonlight::hue(card.hue)),
            ));
        }

        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 1));
        buffer.set_line(0, 0, &TextLine::from(spans), 12);

        let mut light = buffer.clone();
        moonlight::Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut light);
        for x in [0, 2, 4, 6] {
            let dark_fg = buffer.cell((x, 0)).unwrap().fg;
            let light_fg = light.cell((x, 0)).unwrap().fg;
            assert_ne!(light_fg, dark_fg, "light theme recolours col {x}");
        }

        let mut colourless = buffer;
        moonlight::Look::Colourless.recolour(&mut colourless);
        for x in 0..12 {
            let cell = colourless.cell((x, 0)).unwrap();
            assert_eq!(cell.fg, Color::Reset, "colourless resets col {x} fg");
            assert_eq!(cell.bg, Color::Reset, "colourless resets col {x} bg");
        }
    }
}

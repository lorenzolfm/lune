use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::projects::{LAYOUT_VIEWS_MAX, ProjectId, ViewId, WorktreeId};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::fuzzy::SingleLine;
use crate::machines::Machine;
use crate::moonlight;
use crate::sidebar::{SidebarViewPlace, WorktreePlace};

pub const KEY: char = 's';
pub const TARGETS_MAX: usize = 512;
pub const TYPED_BYTES_MAX: usize = 64;
pub const TARGET_NAME_CHARS_MAX: usize = 256;
pub const GUTTER_WIDTH: usize = 3;

const ALPHABET_LEN: usize = 26;
const ALPHABET_MASK: u32 = (1u32 << ALPHABET_LEN) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Letter(u8);

impl Letter {
    const fn from_const(c: char) -> Self {
        assert!(c.is_ascii_lowercase());
        Self((c as u8) - b'a')
    }

    #[must_use]
    pub const fn from_ascii(c: char) -> Option<Self> {
        let lower = c.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            Some(Self((lower as u8) - b'a'))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[must_use]
    pub const fn bit(self) -> u32 {
        1u32 << self.0
    }

    #[must_use]
    pub const fn as_char(self) -> char {
        (b'a' + self.0) as char
    }
}

impl fmt::Display for Letter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_char())
    }
}

const ALPHABET: [Letter; ALPHABET_LEN] = [
    Letter::from_const('a'),
    Letter::from_const('s'),
    Letter::from_const('d'),
    Letter::from_const('f'),
    Letter::from_const('j'),
    Letter::from_const('k'),
    Letter::from_const('l'),
    Letter::from_const('g'),
    Letter::from_const('h'),
    Letter::from_const('w'),
    Letter::from_const('e'),
    Letter::from_const('r'),
    Letter::from_const('u'),
    Letter::from_const('i'),
    Letter::from_const('o'),
    Letter::from_const('q'),
    Letter::from_const('t'),
    Letter::from_const('y'),
    Letter::from_const('p'),
    Letter::from_const('z'),
    Letter::from_const('x'),
    Letter::from_const('c'),
    Letter::from_const('v'),
    Letter::from_const('b'),
    Letter::from_const('n'),
    Letter::from_const('m'),
];

const _: () = {
    assert!(TARGETS_MAX > 0);
    assert!(TYPED_BYTES_MAX > 0);
    assert!(TARGET_NAME_CHARS_MAX >= TYPED_BYTES_MAX);
    assert!(GUTTER_WIDTH == 3);
    let mut seen = 0u32;
    let mut index = 0;
    while index < ALPHABET_LEN {
        let bit = ALPHABET[index].bit();
        assert!(seen & bit == 0);
        seen |= bit;
        index += 1;
    }
    assert!(seen == ALPHABET_MASK);
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TargetId {
    Project(Machine, ProjectId),
    Worktree(Machine, WorktreeId),
    View(Machine, ViewId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Worktree {
        on: Machine,
        place: WorktreePlace,
    },
    SidebarView {
        on: Machine,
        place: SidebarViewPlace,
        view: ViewId,
    },
    Tile {
        on: Machine,
        worktree: WorktreeId,
        view: ViewId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandTarget {
    Project { on: Machine, project: ProjectId },
    Focus(FocusTarget),
}

impl LandTarget {
    #[must_use]
    pub fn id(&self) -> TargetId {
        match self {
            LandTarget::Project { on, project } => TargetId::Project(on.clone(), *project),
            LandTarget::Focus(FocusTarget::Worktree { on, place }) => {
                TargetId::Worktree(on.clone(), place.worktree)
            }
            LandTarget::Focus(
                FocusTarget::SidebarView { on, view, .. } | FocusTarget::Tile { on, view, .. },
            ) => TargetId::View(on.clone(), *view),
        }
    }

    fn land(&self, mode: LandMode) -> Land {
        match self {
            LandTarget::Project { on, project } => Land::UnfoldProject {
                on: on.clone(),
                project: *project,
            },
            LandTarget::Focus(target) => Land::Focus {
                target: target.clone(),
                mode,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RightTile {
    pub machine: Machine,
    pub worktree: WorktreeId,
    pub view: ViewId,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RightTiles(Vec<RightTile>);

impl RightTiles {
    #[must_use]
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    pub fn try_from_vec(tiles: Vec<RightTile>) -> Result<Self, usize> {
        if tiles.len() > LAYOUT_VIEWS_MAX {
            return Err(tiles.len());
        }
        Ok(Self(tiles))
    }

    #[must_use]
    pub fn as_slice(&self) -> &[RightTile] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TieOrder {
    Below(usize),
    Above(usize),
    Tile(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub distance: usize,
    pub tie: TieOrder,
    pub land: LandTarget,
}

impl Target {
    #[must_use]
    pub fn id(&self) -> TargetId {
        self.land.id()
    }
}

#[derive(Clone, Debug, Default)]
pub struct TargetList {
    targets: Vec<Target>,
    seen: HashSet<TargetId>,
}

impl TargetList {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, target: Target) -> bool {
        if !self.seen.insert(target.id()) {
            return false;
        }
        self.targets.push(target);
        true
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    fn into_normalized(mut self) -> Vec<Target> {
        self.targets
            .sort_by_key(|target| (target.distance, target.tie));
        if self.targets.len() > TARGETS_MAX {
            self.targets.truncate(TARGETS_MAX);
        }
        assert!(self.targets.len() <= TARGETS_MAX);
        self.targets
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Label {
    One(Letter),
    Two(Letter, Letter),
}

impl Label {
    #[must_use]
    pub const fn first(self) -> Letter {
        match self {
            Label::One(first) | Label::Two(first, _) => first,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    One(Letter),
    Two(Letter, Letter),
    Second { first: Letter, second: Letter },
}

impl Badge {
    #[must_use]
    pub const fn from_label(label: Label) -> Self {
        match label {
            Label::One(first) => Badge::One(first),
            Label::Two(first, second) => Badge::Two(first, second),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchSpan {
    pub start: usize,
    pub len: usize,
}

impl MatchSpan {
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub fn range(self) -> Range<usize> {
        self.start..self.start + self.len
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowLookup {
    Dimmed,
    Matched {
        badge: Option<Badge>,
        hits: MatchSpan,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileBadgeArea {
    pub views: Rect,
    pub outer: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandMode {
    Normal,
    Insert,
}

impl LandMode {
    const fn from_shifted(shifted: bool) -> Self {
        if shifted { Self::Insert } else { Self::Normal }
    }

    const fn or_shifted(self, shifted: bool) -> Self {
        match (self, shifted) {
            (Self::Insert, _) | (_, true) => Self::Insert,
            (Self::Normal, false) => Self::Normal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Land {
    UnfoldProject { on: Machine, project: ProjectId },
    Focus { target: FocusTarget, mode: LandMode },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Cancel,
    Land(Land),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewStage {
    Typing {
        labels: Vec<(TargetId, Label)>,
    },
    Prefix {
        lead: Letter,
        labels: Vec<(TargetId, Letter)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub typed: String,
    pub stage: ViewStage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Prefix {
    lead: Letter,
    mode: LandMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MatchState {
    Hidden,
    Matched {
        label: Option<Label>,
        hits: MatchSpan,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    target: Target,
    state: MatchState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LabelSplit {
    single_count: usize,
    prefix_count: usize,
}

#[derive(Clone, Debug)]
pub struct Session {
    entries: Vec<Entry>,
    typed: SingleLine<TYPED_BYTES_MAX>,
    prefix: Option<Prefix>,
}

impl Session {
    #[must_use]
    pub fn open(targets: TargetList) -> Self {
        let mut session = Session {
            entries: Vec::new(),
            typed: SingleLine::new(),
            prefix: None,
        };
        session.replace_normalized_targets(targets.into_normalized(), false);
        session
    }

    pub fn sync(&mut self, targets: TargetList) {
        let targets = targets.into_normalized();
        if self.entries.len() == targets.len()
            && self
                .entries
                .iter()
                .zip(&targets)
                .all(|(entry, target)| entry.target == *target)
        {
            return;
        }
        self.replace_normalized_targets(targets, true);
    }

    #[must_use]
    pub fn total_count(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn matched_count(&self) -> usize {
        let matched = self
            .entries
            .iter()
            .filter(|entry| matches!(self.entry_lookup(entry), RowLookup::Matched { .. }))
            .count();
        assert!(matched <= self.entries.len());
        matched
    }

    #[must_use]
    pub fn typed(&self) -> &str {
        self.typed.as_str()
    }

    #[must_use]
    pub fn lead(&self) -> Option<Letter> {
        self.prefix.map(|prefix| prefix.lead)
    }

    #[must_use]
    pub fn label_of(&self, id: &TargetId) -> Option<Badge> {
        match self.row_lookup(id) {
            RowLookup::Matched { badge, .. } => badge,
            RowLookup::Dimmed => None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_matched(&self, id: &TargetId) -> bool {
        matches!(self.row_lookup(id), RowLookup::Matched { .. })
    }

    #[cfg(test)]
    #[must_use]
    pub fn hits_of(&self, id: &TargetId) -> Vec<usize> {
        match self.row_lookup(id) {
            RowLookup::Matched { hits, .. } => hits.range().collect(),
            RowLookup::Dimmed => Vec::new(),
        }
    }

    #[must_use]
    pub fn row_lookup(&self, id: &TargetId) -> RowLookup {
        let Some(entry) = self.entries.iter().find(|entry| entry.target.id() == *id) else {
            return RowLookup::Dimmed;
        };
        self.entry_lookup(entry)
    }

    #[must_use]
    pub fn view(&self) -> View {
        let stage = match self.prefix {
            None => {
                let labels: Vec<(TargetId, Label)> = self
                    .entries
                    .iter()
                    .filter_map(|entry| match entry.state {
                        MatchState::Matched {
                            label: Some(label), ..
                        } => Some((entry.target.id(), label)),
                        _ => None,
                    })
                    .collect();
                assert!(labels.len() <= self.entries.len());
                ViewStage::Typing { labels }
            }
            Some(Prefix { lead, .. }) => {
                let labels: Vec<(TargetId, Letter)> = self
                    .entries
                    .iter()
                    .filter_map(|entry| match entry.state {
                        MatchState::Matched {
                            label: Some(Label::Two(first, second)),
                            ..
                        } if first == lead => Some((entry.target.id(), second)),
                        _ => None,
                    })
                    .collect();
                assert!(labels.len() <= self.entries.len());
                ViewStage::Prefix { lead, labels }
            }
        };
        View {
            typed: self.typed.as_str().to_owned(),
            stage,
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> Outcome {
        if key.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            return Outcome::Cancel;
        }
        if !key.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
            return Outcome::Stay;
        }
        if key.kind == KeyEventKind::Repeat && key.code != KeyCode::Backspace {
            return Outcome::Stay;
        }
        match key.code {
            KeyCode::Esc => Outcome::Cancel,
            KeyCode::Backspace => self.backspace(),
            KeyCode::Enter => self.enter(LandMode::from_shifted(
                key.modifiers.contains(KeyModifiers::SHIFT),
            )),
            KeyCode::Char(letter) => self.typed_char(letter, key.modifiers),
            _ => Outcome::Stay,
        }
    }

    fn entry_lookup(&self, entry: &Entry) -> RowLookup {
        match (self.prefix, &entry.state) {
            (None, MatchState::Matched { label, hits }) => RowLookup::Matched {
                badge: label.map(Badge::from_label),
                hits: *hits,
            },
            (
                Some(Prefix { lead, .. }),
                MatchState::Matched {
                    label: Some(Label::Two(first, second)),
                    hits,
                },
            ) if *first == lead => RowLookup::Matched {
                badge: Some(Badge::Second {
                    first: *first,
                    second: *second,
                }),
                hits: *hits,
            },
            (None, MatchState::Hidden) | (Some(_), _) => RowLookup::Dimmed,
        }
    }

    fn backspace(&mut self) -> Outcome {
        if self.prefix.take().is_some() {
            return Outcome::Stay;
        }
        if !self.typed.pop() {
            return Outcome::Cancel;
        }
        let preserve = !self.typed.is_empty();
        self.recompute(preserve);
        Outcome::Stay
    }

    fn enter(&self, mode: LandMode) -> Outcome {
        if self.prefix.is_some() {
            return Outcome::Stay;
        }
        let Some(entry) = self
            .entries
            .iter()
            .find(|entry| matches!(entry.state, MatchState::Matched { .. }))
        else {
            return Outcome::Stay;
        };
        Outcome::Land(entry.target.land.land(mode))
    }

    fn typed_char(&mut self, letter: char, modifiers: KeyModifiers) -> Outcome {
        let shifted = letter.is_ascii_uppercase() || modifiers.contains(KeyModifiers::SHIFT);
        if let Some(prefix) = self.prefix {
            let Some(second_key) = Letter::from_ascii(letter) else {
                return Outcome::Stay;
            };
            let mode = prefix.mode.or_shifted(shifted);
            let found = self.entries.iter().find(|entry| {
                matches!(
                    entry.state,
                    MatchState::Matched {
                        label: Some(Label::Two(first, second)),
                        ..
                    } if first == prefix.lead && second == second_key
                )
            });
            return match found {
                Some(entry) => Outcome::Land(entry.target.land.land(mode)),
                None => Outcome::Stay,
            };
        }

        if let Some(key_letter) = Letter::from_ascii(letter) {
            if let Some(entry) = self.entries.iter().find(|entry| {
                matches!(
                    entry.state,
                    MatchState::Matched {
                        label: Some(Label::One(label_letter)),
                        ..
                    } if label_letter == key_letter
                )
            }) {
                return Outcome::Land(entry.target.land.land(LandMode::from_shifted(shifted)));
            }
            let has_prefix = self.entries.iter().any(|entry| {
                matches!(
                    entry.state,
                    MatchState::Matched {
                        label: Some(Label::Two(first, _)),
                        ..
                    } if first == key_letter
                )
            });
            if has_prefix {
                self.prefix = Some(Prefix {
                    lead: key_letter,
                    mode: LandMode::from_shifted(shifted),
                });
                return Outcome::Stay;
            }
            if self.typed.push(key_letter.as_char()) {
                self.recompute(true);
            }
            return Outcome::Stay;
        }
        if self.typed.push(letter) {
            self.recompute(true);
        }
        Outcome::Stay
    }

    fn preserved_labels(&self, preserve: bool) -> Vec<(TargetId, Label)> {
        if !preserve {
            return Vec::new();
        }
        let preserved: Vec<(TargetId, Label)> = self
            .entries
            .iter()
            .filter_map(|entry| match entry.state {
                MatchState::Matched {
                    label: Some(label), ..
                } => Some((entry.target.id(), label)),
                _ => None,
            })
            .collect();
        assert!(preserved.len() <= self.entries.len());
        preserved
    }

    fn replace_normalized_targets(&mut self, targets: Vec<Target>, preserve: bool) {
        assert!(targets.len() <= TARGETS_MAX);
        assert!(
            targets
                .windows(2)
                .all(|pair| (pair[0].distance, pair[0].tie) <= (pair[1].distance, pair[1].tie)),
            "normalized flash targets are sorted by distance and tie"
        );
        let previous = self.preserved_labels(preserve);
        self.entries = targets
            .into_iter()
            .map(|target| Entry {
                target,
                state: MatchState::Hidden,
            })
            .collect();
        self.rebuild_labels(&previous);
    }

    fn recompute(&mut self, preserve: bool) {
        let previous = self.preserved_labels(preserve);
        self.rebuild_labels(&previous);
    }

    fn rebuild_labels(&mut self, previous: &[(TargetId, Label)]) {
        assert!(self.entries.len() <= TARGETS_MAX);
        assert!(previous.len() <= TARGETS_MAX);
        let mut matched_indices: Vec<usize> = Vec::with_capacity(self.entries.len());
        let mut excluded = 0u32;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            match prefix_match(&entry.target.name, &self.typed) {
                Some((hits, next_letter)) => {
                    entry.state = MatchState::Matched { label: None, hits };
                    matched_indices.push(index);
                    if let Some(next_letter) = next_letter {
                        excluded |= next_letter.bit();
                    }
                }
                None => {
                    entry.state = MatchState::Hidden;
                }
            }
        }
        let count = matched_indices.len();
        let previous_by_id: HashMap<&TargetId, Label> = previous
            .iter()
            .map(|(previous_id, previous_label)| (previous_id, *previous_label))
            .collect();
        let preserved: Vec<Option<Label>> = if previous_by_id.is_empty() {
            Vec::new()
        } else {
            matched_indices
                .iter()
                .map(|&entry_index| {
                    let id = self.entries[entry_index].target.id();
                    previous_by_id.get(&id).copied()
                })
                .collect()
        };
        let assigned_labels = assign_labels(count, excluded, &preserved);

        assert_eq!(matched_indices.len(), assigned_labels.len());
        for (&entry_index, label) in matched_indices.iter().zip(assigned_labels) {
            if let MatchState::Matched {
                label: slot_label, ..
            } = &mut self.entries[entry_index].state
            {
                *slot_label = label;
            }
        }

        self.reconcile_prefix();
        self.assert_label_invariants(excluded);
    }

    fn reconcile_prefix(&mut self) {
        if let Some(Prefix { lead, .. }) = self.prefix {
            let still_present = self.entries.iter().any(|entry| {
                matches!(
                    entry.state,
                    MatchState::Matched {
                        label: Some(Label::Two(first, _)),
                        ..
                    } if first == lead
                )
            });
            if !still_present {
                self.prefix = None;
            }
        }
    }

    fn assert_label_invariants(&self, excluded: u32) {
        assert!(self.entries.len() <= TARGETS_MAX);
        let mut single_mask = 0u32;
        let mut prefix_mask = 0u32;
        let mut two_masks = [0u32; ALPHABET_LEN];
        for entry in &self.entries {
            let MatchState::Matched {
                label: Some(label), ..
            } = entry.state
            else {
                continue;
            };
            let first = label.first();
            assert_eq!(
                excluded & first.bit(),
                0,
                "flash label never collides with a continuation letter"
            );
            match label {
                Label::One(letter) => {
                    let bit = letter.bit();
                    assert_eq!(single_mask & bit, 0, "single flash labels are unique");
                    single_mask |= bit;
                }
                Label::Two(first, second) => {
                    let first_bit = first.bit();
                    let second_bit = second.bit();
                    assert_eq!(
                        two_masks[first.index()] & second_bit,
                        0,
                        "two-letter labels are unique"
                    );
                    two_masks[first.index()] |= second_bit;
                    prefix_mask |= first_bit;
                }
            }
        }
        assert_eq!(single_mask & prefix_mask, 0, "flash labels are prefix-free");
        if let Some(Prefix { lead, .. }) = self.prefix {
            assert_ne!(
                prefix_mask & lead.bit(),
                0,
                "active prefix always has at least one matching two-letter label"
            );
        }
    }
}

#[must_use]
pub(crate) fn assign_labels(
    count: usize,
    excluded: u32,
    preserved: &[Option<Label>],
) -> Vec<Option<Label>> {
    assert!(count <= TARGETS_MAX);
    assert!(
        preserved.is_empty() || preserved.len() == count,
        "preserved labels either match target count or are empty"
    );
    let mut available = [ALPHABET[0]; ALPHABET_LEN];
    let mut available_len = 0usize;
    for letter in ALPHABET {
        if excluded & letter.bit() == 0 {
            available[available_len] = letter;
            available_len += 1;
        }
    }
    assert!(available_len <= ALPHABET_LEN);
    let available = &available[..available_len];
    let mut assigned_labels = vec![None; count];
    if count == 0 || available.is_empty() {
        return assigned_labels;
    }
    let split = label_split(count, available.len());
    assert_eq!(
        split.single_count + split.prefix_count,
        available.len().min(count),
        "single and prefix slots partition the used alphabet letters"
    );

    let mut used_single_mask = 0u32;
    if !preserved.is_empty() {
        let mut single_taken = 0usize;
        for (rank, previous_label) in preserved.iter().enumerate().take(split.single_count) {
            if let Some(Label::One(letter)) = previous_label
                && available.contains(letter)
                && used_single_mask & letter.bit() == 0
            {
                used_single_mask |= letter.bit();
                assigned_labels[rank] = Some(Label::One(*letter));
                single_taken += 1;
            }
        }
        assert!(
            single_taken <= split.single_count,
            "preserved single labels stay within single budget"
        );
    }

    let mut next_available = 0usize;
    for slot in assigned_labels.iter_mut().take(split.single_count) {
        if slot.is_some() {
            continue;
        }
        while next_available < available.len()
            && used_single_mask & available[next_available].bit() != 0
        {
            next_available += 1;
        }
        if next_available < available.len() {
            let letter = available[next_available];
            next_available += 1;
            used_single_mask |= letter.bit();
            *slot = Some(Label::One(letter));
        } else {
            break;
        }
    }

    if split.prefix_count > 0 {
        let mut used_prefix_mask = 0u32;
        let mut prefix_slot_used = [0u32; ALPHABET_LEN];
        let mut prefixes = [ALPHABET[0]; ALPHABET_LEN];
        let mut prefixes_len = 0usize;
        for &letter in available {
            if used_single_mask & letter.bit() == 0 && prefixes_len < split.prefix_count {
                prefixes[prefixes_len] = letter;
                prefixes_len += 1;
                used_prefix_mask |= letter.bit();
            }
        }
        assert_eq!(
            prefixes_len, split.prefix_count,
            "remaining available letters cover the prefix budget"
        );
        let prefixes = &prefixes[..prefixes_len];
        assert_eq!(
            used_single_mask & used_prefix_mask,
            0,
            "single-letter labels and two-letter prefixes are disjoint"
        );

        if !preserved.is_empty() {
            for (rank, previous_label) in preserved.iter().enumerate().skip(split.single_count) {
                if let Some(Label::Two(first, second)) = previous_label
                    && let Some(prefix_index) = prefixes.iter().position(|prefix| prefix == first)
                    && prefix_slot_used[prefix_index] & second.bit() == 0
                {
                    prefix_slot_used[prefix_index] |= second.bit();
                    assigned_labels[rank] = Some(Label::Two(*first, *second));
                }
            }
        }

        let mut prefix_index = 0usize;
        let mut second_index = 0usize;
        for slot in assigned_labels.iter_mut().skip(split.single_count) {
            if slot.is_some() {
                continue;
            }
            while prefix_index < prefixes.len() {
                while second_index < ALPHABET_LEN
                    && prefix_slot_used[prefix_index] & ALPHABET[second_index].bit() != 0
                {
                    second_index += 1;
                }
                if second_index < ALPHABET_LEN {
                    break;
                }
                prefix_index += 1;
                second_index = 0;
            }
            if prefix_index < prefixes.len() {
                let first = prefixes[prefix_index];
                let second = ALPHABET[second_index];
                prefix_slot_used[prefix_index] |= second.bit();
                second_index += 1;
                *slot = Some(Label::Two(first, second));
            } else {
                break;
            }
        }
    }

    assert_assigned_label_invariants(&assigned_labels, excluded);
    assigned_labels
}

fn assert_assigned_label_invariants(labels: &[Option<Label>], excluded: u32) {
    assert!(labels.len() <= TARGETS_MAX);
    let mut single_mask = 0u32;
    let mut prefix_mask = 0u32;
    let mut two_masks = [0u32; ALPHABET_LEN];
    for label in labels.iter().flatten() {
        let first = label.first();
        assert_eq!(
            excluded & first.bit(),
            0,
            "flash label never collides with a continuation letter"
        );
        match *label {
            Label::One(letter) => {
                let bit = letter.bit();
                assert_eq!(single_mask & bit, 0, "single flash labels are unique");
                single_mask |= bit;
            }
            Label::Two(first, second) => {
                let first_bit = first.bit();
                let second_bit = second.bit();
                assert_eq!(
                    two_masks[first.index()] & second_bit,
                    0,
                    "two-letter labels are unique"
                );
                two_masks[first.index()] |= second_bit;
                prefix_mask |= first_bit;
            }
        }
    }
    assert_eq!(single_mask & prefix_mask, 0, "flash labels are prefix-free");
}

fn label_split(target_count: usize, available_count: usize) -> LabelSplit {
    assert!(target_count > 0);
    assert!(available_count > 0);
    assert!(available_count <= ALPHABET_LEN);
    if target_count <= available_count {
        return LabelSplit {
            single_count: target_count,
            prefix_count: 0,
        };
    }
    let overflow = target_count - available_count;
    let net_per_prefix = ALPHABET_LEN - 1;
    let prefix_count = overflow.div_ceil(net_per_prefix).min(available_count);
    let single_count = available_count - prefix_count;
    assert_eq!(single_count + prefix_count, available_count);
    LabelSplit {
        single_count,
        prefix_count,
    }
}

fn prefix_match(
    name: &str,
    typed: &SingleLine<TYPED_BYTES_MAX>,
) -> Option<(MatchSpan, Option<Letter>)> {
    let leading_whitespace = name
        .chars()
        .take(TARGET_NAME_CHARS_MAX)
        .take_while(|character| character.is_whitespace())
        .count();
    let mut name_chars = name.chars().skip(leading_whitespace);
    let mut matched = 0usize;
    for typed_char in typed.as_str().chars() {
        let name_char = name_chars.next()?;
        if !chars_eq_ignore_case(name_char, typed_char) {
            return None;
        }
        matched += 1;
    }
    let next = name_chars.next().and_then(Letter::from_ascii);
    let hits = if matched == 0 {
        MatchSpan::EMPTY
    } else {
        MatchSpan {
            start: leading_whitespace,
            len: matched,
        }
    };
    Some((hits, next))
}

fn chars_eq_ignore_case(left: char, right: char) -> bool {
    if left.is_ascii() && right.is_ascii() {
        left.eq_ignore_ascii_case(&right)
    } else {
        left.to_lowercase().eq(right.to_lowercase())
    }
}

#[must_use]
pub fn badge_style() -> Style {
    Style::new()
        .fg(moonlight::INK)
        .bg(moonlight::YELLOW)
        .add_modifier(Modifier::BOLD)
}

#[must_use]
pub fn prefix_done_style() -> Style {
    moonlight::on(moonlight::MUTE, moonlight::RAISED)
}

#[must_use]
pub fn gutter_spans(badge: Badge) -> Vec<Span<'static>> {
    let active = badge_style();
    let spans = match badge {
        Badge::One(first) => {
            vec![
                Span::raw(" "),
                Span::styled(first.to_string(), active),
                Span::raw(" "),
            ]
        }
        Badge::Two(first, second) => {
            vec![
                Span::styled(format!("{first}{second}"), active),
                Span::raw(" "),
            ]
        }
        Badge::Second { first, second } => {
            vec![
                Span::styled(first.to_string(), prefix_done_style()),
                Span::styled(second.to_string(), active),
                Span::raw(" "),
            ]
        }
    };
    let width: usize = spans.iter().map(Span::width).sum();
    assert_eq!(
        width, GUTTER_WIDTH,
        "sidebar flash badge fills the three-cell gutter"
    );
    spans
}

pub fn draw_tile_badge(
    buffer: &mut Buffer,
    area: TileBadgeArea,
    title: &str,
    badge: Badge,
    focused: bool,
) {
    let outer = area.outer;
    let views = area.views;
    if outer.is_empty() || outer.width < 3 {
        return;
    }
    let top = outer.top();
    let start = outer.left().saturating_add(1);
    let end = outer
        .right()
        .saturating_sub(1)
        .min(views.right())
        .min(buffer.area.right());
    if start < end
        && views.contains(Position::new(start, top))
        && buffer.area.contains(Position::new(start, top))
    {
        assert!(end <= buffer.area.right());
        let active = badge_style();
        let mut x = start;
        let mut put = |text: &str, style: Style| {
            let room = usize::from(end.saturating_sub(x));
            if room == 0 {
                return;
            }
            buffer.set_stringn(x, top, text, room, style);
            let advanced = u16::try_from(text.width().min(room)).expect("tile span fits in u16");
            x = x.saturating_add(advanced);
            assert!(x <= end);
        };
        match badge {
            Badge::One(first) => {
                put(&format!(" {first} "), active);
            }
            Badge::Two(first, second) => {
                put(&format!(" {first}{second} "), active);
            }
            Badge::Second { first, second } => {
                put(&format!(" {first}"), prefix_done_style());
                put(&format!("{second} "), active);
            }
        }
        let title = crate::attached::printable(title);
        if !title.is_empty() {
            let named = if focused {
                Style::new()
                    .fg(moonlight::TEXT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(moonlight::MUTE)
            };
            put(&format!(" {title} "), named);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter(c: char) -> Letter {
        Letter::from_ascii(c).unwrap()
    }

    fn tile_target(id: u64, name: &str, distance: usize, tie: usize) -> Target {
        let worktree = WorktreeId::of(id).unwrap();
        let view = ViewId::of(id).unwrap();
        Target {
            name: name.to_owned(),
            distance,
            tie: TieOrder::Below(tie),
            land: LandTarget::Focus(FocusTarget::Tile {
                on: Machine::Local,
                worktree,
                view,
            }),
        }
    }

    fn list(targets: Vec<Target>) -> TargetList {
        let mut list = TargetList::new();
        for target in targets {
            assert!(list.push(target), "test targets have unique ids");
        }
        list
    }

    fn key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE)
    }

    fn shifted_key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::SHIFT)
    }

    #[test]
    fn letter_parses_only_ascii_letters() {
        assert_eq!(Letter::from_ascii('a').map(Letter::as_char), Some('a'));
        assert_eq!(Letter::from_ascii('Z').map(Letter::as_char), Some('z'));
        assert_eq!(Letter::from_ascii('\0'), None);
        assert_eq!(Letter::from_ascii('1'), None);
        assert_eq!(Letter::from_ascii('😀'), None);
    }

    #[test]
    fn target_list_rejects_duplicate_ids_without_panicking() {
        let first = tile_target(1, "claude", 0, 0);
        let duplicate = tile_target(1, "duplicate", 5, 1);
        let mut targets = TargetList::new();
        assert!(targets.push(first.clone()));
        assert!(!targets.push(duplicate));
        let session = Session::open(targets);
        assert_eq!(session.total_count(), 1);
        assert!(session.is_matched(&first.id()));
    }

    #[test]
    fn labels_use_home_row_first_and_skip_continuation_letters() {
        let targets = vec![
            tile_target(1, "main", 0, 0),
            tile_target(2, "claude", 1, 1),
            tile_target(3, "fish", 1, 2),
            tile_target(4, "shell", 2, 3),
        ];
        let session = Session::open(list(targets.clone()));
        assert_eq!(
            session.label_of(&targets[0].id()),
            Some(Badge::One(letter('a')))
        );
        assert_eq!(
            session.label_of(&targets[1].id()),
            Some(Badge::One(letter('d')))
        );
        assert_eq!(
            session.label_of(&targets[2].id()),
            Some(Badge::One(letter('j')))
        );
        assert_eq!(
            session.label_of(&targets[3].id()),
            Some(Badge::One(letter('k')))
        );
    }

    #[test]
    fn nearest_targets_get_single_letters_when_overflowing_alphabet() {
        let targets: Vec<Target> = (1..=32u64)
            .map(|id| {
                let distance = usize::try_from(id.abs_diff(16)).unwrap();
                tile_target(
                    id,
                    &format!("0row-{id}"),
                    distance,
                    usize::try_from(id).unwrap(),
                )
            })
            .collect();
        let session = Session::open(list(targets.clone()));
        let near = &targets[15];
        assert!(matches!(session.label_of(&near.id()), Some(Badge::One(_))));
        let singles = targets
            .iter()
            .filter(|target| matches!(session.label_of(&target.id()), Some(Badge::One(_))))
            .count();
        let doubles = targets
            .iter()
            .filter(|target| matches!(session.label_of(&target.id()), Some(Badge::Two(_, _))))
            .count();
        assert_eq!(singles, 25);
        assert_eq!(doubles, 7);
    }

    #[test]
    fn targets_max_truncation_keeps_nearest_targets_appended_last() {
        let total = u64::try_from(TARGETS_MAX + 5).unwrap();
        let mut targets: Vec<Target> = (1..=total)
            .map(|id| {
                tile_target(
                    id,
                    &format!("0row-{id}"),
                    100 + usize::try_from(id).unwrap(),
                    usize::try_from(id).unwrap(),
                )
            })
            .collect();
        let nearest = tile_target(total + 1, "0tile", 0, 0);
        targets.push(nearest.clone());
        let session = Session::open(list(targets));
        assert_eq!(session.total_count(), TARGETS_MAX);
        assert!(
            matches!(session.label_of(&nearest.id()), Some(Badge::One(_))),
            "distance-0 target appended past TARGETS_MAX survives sorting before truncation"
        );
    }

    #[test]
    fn typing_a_name_narrows_and_skips_next_continuation_letter() {
        let targets = vec![
            tile_target(1, "claude", 0, 0),
            tile_target(2, "clean", 1, 1),
            tile_target(3, "fish", 2, 2),
        ];
        let mut session = Session::open(list(targets.clone()));
        assert_eq!(
            session.label_of(&targets[0].id()),
            Some(Badge::One(letter('a')))
        );
        assert_eq!(
            session.label_of(&targets[1].id()),
            Some(Badge::One(letter('s')))
        );
        assert_eq!(
            session.label_of(&targets[2].id()),
            Some(Badge::One(letter('d')))
        );

        assert_eq!(session.key(&key('c')), Outcome::Stay);
        assert_eq!(session.typed(), "c");
        assert_eq!(session.matched_count(), 2);
        assert!(!session.is_matched(&targets[2].id()));
        assert_eq!(
            session.label_of(&targets[0].id()),
            Some(Badge::One(letter('a')))
        );
        assert_eq!(
            session.label_of(&targets[1].id()),
            Some(Badge::One(letter('s')))
        );
        assert_eq!(session.hits_of(&targets[0].id()), vec![0]);

        assert_eq!(session.key(&key('l')), Outcome::Stay);
        assert_eq!(session.typed(), "cl");
        assert_ne!(
            session.label_of(&targets[0].id()),
            Some(Badge::One(letter('a'))),
            "'a' continues claude so it must be skipped"
        );
        assert_ne!(
            session.label_of(&targets[1].id()),
            Some(Badge::One(letter('e'))),
            "'e' continues clean so it must be skipped"
        );
        assert_eq!(
            session.label_of(&targets[1].id()),
            Some(Badge::One(letter('s')))
        );
    }

    #[test]
    fn lowercase_shows_and_uppercase_inserts() {
        let targets = vec![tile_target(1, "main", 0, 0), tile_target(2, "claude", 1, 1)];
        let mut show_session = Session::open(list(targets.clone()));
        assert_eq!(
            show_session.key(&key('a')),
            Outcome::Land(targets[0].land.land(LandMode::Normal))
        );

        let mut insert_session = Session::open(list(targets.clone()));
        assert_eq!(
            insert_session.key(&shifted_key('S')),
            Outcome::Land(targets[1].land.land(LandMode::Insert))
        );
    }

    #[test]
    fn folded_project_lands_as_unfold_for_plain_and_shifted_labels() {
        let project = ProjectId::of(7).unwrap();
        let target = Target {
            name: "docs".to_owned(),
            distance: 0,
            tie: TieOrder::Below(0),
            land: LandTarget::Project {
                on: Machine::Local,
                project,
            },
        };
        let expected = Outcome::Land(Land::UnfoldProject {
            on: Machine::Local,
            project,
        });
        let mut plain = Session::open(list(vec![target.clone()]));
        assert_eq!(plain.key(&key('a')), expected);
        let mut shifted = Session::open(list(vec![target]));
        assert_eq!(shifted.key(&shifted_key('A')), expected);
    }

    #[test]
    fn two_letter_label_prefix_and_backspace_work() {
        let targets: Vec<Target> = (1..=30u64)
            .map(|id| tile_target(id, &format!("0row-{id}"), usize::try_from(id).unwrap(), 0))
            .collect();
        let mut session = Session::open(list(targets.clone()));
        let Some(Badge::Two(first, second)) = session.label_of(&targets[25].id()) else {
            panic!("26th target must get a two-letter label");
        };
        assert_eq!(session.key(&key(first.as_char())), Outcome::Stay);
        assert_eq!(session.lead(), Some(first));
        assert_eq!(
            session.label_of(&targets[25].id()),
            Some(Badge::Second { first, second })
        );
        assert_eq!(session.label_of(&targets[0].id()), None);

        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Outcome::Stay
        );
        assert_eq!(session.lead(), None);
        assert_eq!(
            session.label_of(&targets[25].id()),
            Some(Badge::Two(first, second))
        );

        assert_eq!(
            session.key(&shifted_key(first.as_char().to_ascii_uppercase())),
            Outcome::Stay
        );
        assert_eq!(
            session.key(&key(second.as_char())),
            Outcome::Land(targets[25].land.land(LandMode::Insert))
        );
    }

    #[test]
    fn labels_stay_identical_across_unchanged_reopens_and_syncs() {
        let targets = vec![
            tile_target(1, "main", 0, 0),
            tile_target(2, "claude", 1, 1),
            tile_target(3, "fish", 2, 2),
        ];
        let first = Session::open(list(targets.clone()));
        let second = Session::open(list(targets.clone()));
        assert_eq!(first.view(), second.view());

        let mut synced = first.clone();
        synced.sync(list(targets));
        assert_eq!(first.view(), synced.view());
    }

    #[test]
    fn backspace_on_empty_and_esc_cancel() {
        let targets = vec![tile_target(1, "main", 0, 0)];
        let mut session = Session::open(list(targets.clone()));
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Outcome::Cancel
        );

        let mut session = Session::open(list(targets));
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Outcome::Cancel
        );
    }

    #[test]
    fn enter_lands_on_nearest_matching_target() {
        let targets = vec![tile_target(1, "main", 0, 0), tile_target(2, "claude", 1, 1)];
        let mut session = Session::open(list(targets.clone()));
        assert_eq!(session.key(&key('c')), Outcome::Stay);
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Outcome::Land(targets[1].land.land(LandMode::Normal))
        );
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            Outcome::Land(targets[1].land.land(LandMode::Insert))
        );
    }

    #[test]
    fn draw_tile_badge_paints_badge_and_title_within_tile_border() {
        let views = Rect::new(0, 1, 30, 10);
        let outer = Rect::new(0, 1, 20, 10);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 11));
        draw_tile_badge(
            &mut buffer,
            TileBadgeArea { views, outer },
            "claude",
            Badge::One(letter('a')),
            true,
        );
        let top: String = (0..20)
            .map(|x| buffer.cell((x, 1)).unwrap().symbol())
            .collect();
        assert!(top.contains(" a  claude "), "got {top:?}");
        assert_eq!(buffer.cell((2, 1)).unwrap().bg, moonlight::YELLOW);
    }

    #[test]
    fn draw_tile_badge_ignores_overflowing_or_out_of_bounds_rects() {
        let views = Rect::new(0, 0, 20, 10);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 5));
        draw_tile_badge(
            &mut buffer,
            TileBadgeArea {
                views,
                outer: Rect::new(u16::MAX, 0, 3, 1),
            },
            "claude",
            Badge::One(letter('a')),
            false,
        );
        draw_tile_badge(
            &mut buffer,
            TileBadgeArea {
                views: Rect::new(0, 0, 30, 10),
                outer: Rect::new(12, 0, 10, 5),
            },
            "claude",
            Badge::One(letter('a')),
            false,
        );
    }

    #[test]
    fn draw_tile_badge_strips_control_characters_from_title() {
        let views = Rect::new(0, 0, 20, 4);
        let outer = Rect::new(0, 0, 20, 4);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
        for x in 0..20 {
            buffer.cell_mut((x, 0)).unwrap().set_symbol("─");
        }
        draw_tile_badge(
            &mut buffer,
            TileBadgeArea { views, outer },
            "\x1b\r\n",
            Badge::One(letter('a')),
            false,
        );
        let top: String = (0..10)
            .map(|x| buffer.cell((x, 0)).unwrap().symbol())
            .collect();
        assert_eq!(
            top, "─ a ──────",
            "control-only title paints no trailing padding"
        );
    }

    #[test]
    fn flash_prefix_done_badge_keeps_readable_contrast_in_every_theme() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
        let line = ratatui::text::Line::from(gutter_spans(Badge::Second {
            first: letter('a'),
            second: letter('b'),
        }));
        buffer.set_line(0, 0, &line, 3);
        draw_tile_badge(
            &mut buffer,
            TileBadgeArea {
                views: Rect::new(0, 1, 20, 3),
                outer: Rect::new(0, 1, 20, 3),
            },
            "claude",
            Badge::Second {
                first: letter('a'),
                second: letter('b'),
            },
            true,
        );
        moonlight::assert_buffer_contrast(&buffer, "flash prefix_done_style");
    }
}

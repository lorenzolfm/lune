use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::projects::{ViewId, WorktreeId};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::fuzzy::SingleLine;
use crate::machines::Machine;
use crate::moonlight;
use crate::sidebar::Place;

pub const KEY: char = 's';
pub const TARGETS_MAX: usize = 512;
pub const TYPED_BYTES_MAX: usize = 64;
pub const TARGET_NAME_CHARS_MAX: usize = 256;
pub const GUTTER_WIDTH: usize = 3;

const ALPHABET_LEN: usize = 26;
const ALPHABET_MASK: u32 = (1u32 << ALPHABET_LEN) - 1;

const ALPHABET: [char; ALPHABET_LEN] = [
    'a', 's', 'd', 'f', 'j', 'k', 'l', 'g', 'h', 'w', 'e', 'r', 'u', 'i', 'o', 'q', 't', 'y', 'p',
    'z', 'x', 'c', 'v', 'b', 'n', 'm',
];

const _: () = {
    assert!(TARGETS_MAX > 0);
    assert!(TYPED_BYTES_MAX > 0);
    assert!(TARGET_NAME_CHARS_MAX >= TYPED_BYTES_MAX);
    assert!(GUTTER_WIDTH == 3);
    let mut seen = 0u32;
    let mut index = 0;
    while index < ALPHABET_LEN {
        let letter = ALPHABET[index];
        assert!(letter.is_ascii_lowercase());
        let bit = 1u32 << ((letter as u32) - ('a' as u32));
        assert!(seen & bit == 0);
        seen |= bit;
        index += 1;
    }
    assert!(seen == ALPHABET_MASK);
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TargetId {
    Worktree(Machine, WorktreeId),
    View(Machine, ViewId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandTarget {
    Sidebar {
        on: Machine,
        place: Place,
    },
    Tile {
        on: Machine,
        worktree: WorktreeId,
        view: ViewId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RightTile {
    pub machine: Machine,
    pub worktree: WorktreeId,
    pub view: ViewId,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: TargetId,
    pub name: String,
    pub distance: usize,
    pub tie: usize,
    pub land: LandTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Label {
    One(char),
    Two(char, char),
}

impl Label {
    const fn first(self) -> char {
        match self {
            Label::One(first) | Label::Two(first, _) => first,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    One(char),
    Two(char, char),
    Second { first: char, second: char },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowLookup {
    pub badge: Option<Badge>,
    pub hits: Range<usize>,
    pub matched: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileBadgeArea {
    pub views: Rect,
    pub outer: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandMode {
    Open,
    Select,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Cancel,
    Land { target: LandTarget, mode: LandMode },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub typed: String,
    pub lead: Option<char>,
    pub labels: Vec<(TargetId, Badge)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Typing {
        typed: SingleLine<TYPED_BYTES_MAX>,
    },
    Prefix {
        typed: SingleLine<TYPED_BYTES_MAX>,
        lead: char,
        select_only: bool,
    },
}

impl Stage {
    fn typed(&self) -> &str {
        match self {
            Stage::Typing { typed } | Stage::Prefix { typed, .. } => typed.as_str(),
        }
    }

    fn lead(&self) -> Option<char> {
        match self {
            Stage::Typing { .. } => None,
            Stage::Prefix { lead, .. } => Some(*lead),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MatchState {
    Hidden,
    Matched {
        label: Option<Label>,
        hits: Range<usize>,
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
    stage: Stage,
}

impl Session {
    #[must_use]
    pub fn empty() -> Self {
        Session {
            entries: Vec::new(),
            stage: Stage::Typing {
                typed: SingleLine::new(),
            },
        }
    }

    #[must_use]
    pub fn open(targets: Vec<Target>) -> Self {
        let mut session = Session::empty();
        let targets = normalize_targets(targets);
        session.replace_normalized_targets(targets, false);
        session
    }

    pub fn sync(&mut self, targets: Vec<Target>) {
        let targets = normalize_targets(targets);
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
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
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
            .filter(|entry| self.entry_active(entry))
            .count();
        assert!(matched <= self.entries.len());
        matched
    }

    #[must_use]
    pub fn typed(&self) -> &str {
        self.stage.typed()
    }

    #[must_use]
    pub fn lead(&self) -> Option<char> {
        self.stage.lead()
    }

    #[must_use]
    pub fn label_of(&self, id: &TargetId) -> Option<Badge> {
        let entry = self.entries.iter().find(|entry| entry.target.id == *id)?;
        self.badge_of(entry)
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_matched(&self, id: &TargetId) -> bool {
        self.row_lookup(id).matched
    }

    #[cfg(test)]
    #[must_use]
    pub fn hits_of(&self, id: &TargetId) -> Vec<usize> {
        self.row_lookup(id).hits.collect()
    }

    #[must_use]
    pub fn row_lookup(&self, id: &TargetId) -> RowLookup {
        let Some(entry) = self.entries.iter().find(|entry| entry.target.id == *id) else {
            return RowLookup {
                badge: None,
                hits: 0..0,
                matched: false,
            };
        };
        let matched = self.entry_active(entry);
        let hits = if matched {
            match &entry.state {
                MatchState::Matched { hits, .. } => hits.clone(),
                MatchState::Hidden => 0..0,
            }
        } else {
            0..0
        };
        RowLookup {
            badge: self.badge_of(entry),
            hits,
            matched,
        }
    }

    #[must_use]
    pub fn view(&self) -> View {
        let labels: Vec<(TargetId, Badge)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                self.badge_of(entry)
                    .map(|badge| (entry.target.id.clone(), badge))
            })
            .collect();
        assert!(labels.len() <= self.entries.len());
        View {
            typed: self.typed().to_owned(),
            lead: self.lead(),
            labels,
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
            KeyCode::Enter => self.enter(),
            KeyCode::Char(letter) => self.typed_char(letter, key.modifiers),
            _ => Outcome::Stay,
        }
    }

    fn badge_of(&self, entry: &Entry) -> Option<Badge> {
        let MatchState::Matched {
            label: Some(label), ..
        } = &entry.state
        else {
            return None;
        };
        match (&self.stage, *label) {
            (Stage::Typing { .. }, Label::One(first)) => Some(Badge::One(first)),
            (Stage::Typing { .. }, Label::Two(first, second)) => Some(Badge::Two(first, second)),
            (Stage::Prefix { lead, .. }, Label::Two(first, second)) if first == *lead => {
                Some(Badge::Second { first, second })
            }
            (Stage::Prefix { .. }, _) => None,
        }
    }

    fn entry_active(&self, entry: &Entry) -> bool {
        match (&self.stage, &entry.state) {
            (Stage::Typing { .. }, MatchState::Matched { .. }) => true,
            (
                Stage::Prefix { lead, .. },
                MatchState::Matched {
                    label: Some(Label::Two(first, _)),
                    ..
                },
            ) => *first == *lead,
            (Stage::Typing { .. }, MatchState::Hidden) | (Stage::Prefix { .. }, _) => false,
        }
    }

    fn backspace(&mut self) -> Outcome {
        match &mut self.stage {
            Stage::Prefix { typed, lead, .. } => {
                assert!(lead.is_ascii_lowercase());
                let typed = typed.clone();
                self.stage = Stage::Typing { typed };
                Outcome::Stay
            }
            Stage::Typing { typed } => {
                if !typed.pop() {
                    return Outcome::Cancel;
                }
                let preserve = !typed.is_empty();
                self.recompute(preserve);
                Outcome::Stay
            }
        }
    }

    fn enter(&self) -> Outcome {
        match self.stage {
            Stage::Prefix { .. } => Outcome::Stay,
            Stage::Typing { .. } => {
                let Some(entry) = self
                    .entries
                    .iter()
                    .find(|entry| matches!(entry.state, MatchState::Matched { .. }))
                else {
                    return Outcome::Stay;
                };
                Outcome::Land {
                    target: entry.target.land.clone(),
                    mode: LandMode::Open,
                }
            }
        }
    }

    fn typed_char(&mut self, letter: char, modifiers: KeyModifiers) -> Outcome {
        let shifted = letter.is_ascii_uppercase() || modifiers.contains(KeyModifiers::SHIFT);
        match &mut self.stage {
            Stage::Prefix {
                lead, select_only, ..
            } => {
                assert!(lead.is_ascii_lowercase());
                if !letter.is_ascii_alphabetic() {
                    return Outcome::Stay;
                }
                let lower = letter.to_ascii_lowercase();
                let target_lead = *lead;
                let mode = if *select_only || shifted {
                    LandMode::Select
                } else {
                    LandMode::Open
                };
                let found = self.entries.iter().find(|entry| {
                    matches!(
                        entry.state,
                        MatchState::Matched {
                            label: Some(Label::Two(first, second)),
                            ..
                        } if first == target_lead && second == lower
                    )
                });
                match found {
                    Some(entry) => Outcome::Land {
                        target: entry.target.land.clone(),
                        mode,
                    },
                    None => Outcome::Stay,
                }
            }
            Stage::Typing { typed } => {
                if letter.is_ascii_alphabetic() {
                    let lower = letter.to_ascii_lowercase();
                    if let Some(entry) = self.entries.iter().find(|entry| {
                        matches!(
                            entry.state,
                            MatchState::Matched {
                                label: Some(Label::One(label_char)),
                                ..
                            } if label_char == lower
                        )
                    }) {
                        let mode = if shifted {
                            LandMode::Select
                        } else {
                            LandMode::Open
                        };
                        return Outcome::Land {
                            target: entry.target.land.clone(),
                            mode,
                        };
                    }
                    let has_prefix = self.entries.iter().any(|entry| {
                        matches!(
                            entry.state,
                            MatchState::Matched {
                                label: Some(Label::Two(first, _)),
                                ..
                            } if first == lower
                        )
                    });
                    if has_prefix {
                        assert!(lower.is_ascii_lowercase());
                        let typed = typed.clone();
                        self.stage = Stage::Prefix {
                            typed,
                            lead: lower,
                            select_only: shifted,
                        };
                        return Outcome::Stay;
                    }
                    if typed.push(lower) {
                        self.recompute(true);
                    }
                    return Outcome::Stay;
                }
                if typed.push(letter) {
                    self.recompute(true);
                }
                Outcome::Stay
            }
        }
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
                } => Some((entry.target.id.clone(), label)),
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
        self.assign_with_previous(&previous);
        self.validate_stage();
    }

    fn recompute(&mut self, preserve: bool) {
        let previous = self.preserved_labels(preserve);
        self.assign_with_previous(&previous);
        self.validate_stage();
    }

    fn validate_stage(&mut self) {
        if let Stage::Prefix { typed, lead, .. } = &self.stage {
            let lead = *lead;
            assert!(lead.is_ascii_lowercase());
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
                let typed = typed.clone();
                self.stage = Stage::Typing { typed };
            }
        }
    }

    fn assign_with_previous(&mut self, previous: &[(TargetId, Label)]) {
        assert!(self.entries.len() <= TARGETS_MAX);
        assert!(previous.len() <= TARGETS_MAX);
        let typed = self.stage.typed().to_owned();
        let mut matched_indices: Vec<usize> = Vec::with_capacity(self.entries.len());
        let mut excluded = 0u32;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            match prefix_match(&entry.target.name, &typed) {
                Some((hits, next_char)) => {
                    entry.state = MatchState::Matched { label: None, hits };
                    matched_indices.push(index);
                    if let Some(next_char) = next_char {
                        excluded |= letter_bit(next_char);
                    }
                }
                None => {
                    entry.state = MatchState::Hidden;
                }
            }
        }
        let mut available = ['\0'; ALPHABET_LEN];
        let mut available_len = 0usize;
        for letter in ALPHABET {
            if excluded & letter_bit(letter) == 0 {
                available[available_len] = letter;
                available_len += 1;
            }
        }
        assert!(available_len <= ALPHABET_LEN);
        let available = &available[..available_len];
        let count = matched_indices.len();
        if count == 0 || available.is_empty() {
            self.assert_label_invariants(excluded);
            return;
        }
        let split = label_split(count, available.len());
        assert_eq!(
            split.single_count + split.prefix_count,
            available.len().min(count),
            "single and prefix slots partition the used alphabet letters"
        );

        let previous_by_id: HashMap<&TargetId, Label> = previous
            .iter()
            .map(|(previous_id, previous_label)| (previous_id, *previous_label))
            .collect();
        let mut used_single_mask = 0u32;
        let mut assigned_labels: Vec<Option<Label>> = vec![None; count];

        if !previous_by_id.is_empty() {
            let mut single_taken = 0usize;
            for (rank, &entry_index) in matched_indices.iter().enumerate() {
                if rank >= split.single_count {
                    break;
                }
                let id = &self.entries[entry_index].target.id;
                if let Some(&Label::One(letter)) = previous_by_id.get(id)
                    && available.contains(&letter)
                    && used_single_mask & letter_bit(letter) == 0
                {
                    used_single_mask |= letter_bit(letter);
                    assigned_labels[rank] = Some(Label::One(letter));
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
                && used_single_mask & letter_bit(available[next_available]) != 0
            {
                next_available += 1;
            }
            if next_available < available.len() {
                let letter = available[next_available];
                next_available += 1;
                used_single_mask |= letter_bit(letter);
                *slot = Some(Label::One(letter));
            } else {
                break;
            }
        }

        if split.prefix_count > 0 {
            let mut used_prefix_mask = 0u32;
            let mut prefix_slot_used = [0u32; ALPHABET_LEN];
            let mut prefixes = ['\0'; ALPHABET_LEN];
            let mut prefixes_len = 0usize;
            for &letter in available {
                if used_single_mask & letter_bit(letter) == 0 && prefixes_len < split.prefix_count {
                    prefixes[prefixes_len] = letter;
                    prefixes_len += 1;
                    used_prefix_mask |= letter_bit(letter);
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

            if !previous_by_id.is_empty() {
                for (rank, &entry_index) in
                    matched_indices.iter().enumerate().skip(split.single_count)
                {
                    let id = &self.entries[entry_index].target.id;
                    if let Some(&Label::Two(first, second)) = previous_by_id.get(id)
                        && let Some(prefix_index) =
                            prefixes.iter().position(|&prefix| prefix == first)
                        && prefix_slot_used[prefix_index] & letter_bit(second) == 0
                    {
                        prefix_slot_used[prefix_index] |= letter_bit(second);
                        assigned_labels[rank] = Some(Label::Two(first, second));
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
                        && prefix_slot_used[prefix_index] & letter_bit(ALPHABET[second_index]) != 0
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
                    prefix_slot_used[prefix_index] |= letter_bit(second);
                    second_index += 1;
                    *slot = Some(Label::Two(first, second));
                } else {
                    break;
                }
            }
        }

        assert_eq!(matched_indices.len(), assigned_labels.len());
        for (&entry_index, label) in matched_indices.iter().zip(assigned_labels) {
            if let MatchState::Matched {
                label: slot_label, ..
            } = &mut self.entries[entry_index].state
            {
                *slot_label = label;
            }
        }

        self.assert_label_invariants(excluded);
    }

    fn assert_label_invariants(&self, excluded: u32) {
        assert!(self.entries.len() <= TARGETS_MAX);
        let mut single_mask = 0u32;
        let mut prefix_mask = 0u32;
        let mut two_masks = [0u32; ALPHABET_LEN];
        for entry in &self.entries {
            let MatchState::Matched { label, hits } = &entry.state else {
                continue;
            };
            assert!(hits.start <= hits.end);
            let Some(label) = *label else {
                continue;
            };
            let first = label.first();
            assert!(first.is_ascii_lowercase());
            assert_eq!(
                excluded & letter_bit(first),
                0,
                "flash label never collides with a continuation letter"
            );
            match label {
                Label::One(letter) => {
                    assert!(letter.is_ascii_lowercase());
                    let bit = letter_bit(letter);
                    assert_eq!(single_mask & bit, 0, "single flash labels are unique");
                    single_mask |= bit;
                }
                Label::Two(first, second) => {
                    assert!(first.is_ascii_lowercase());
                    assert!(second.is_ascii_lowercase());
                    let first_bit = letter_bit(first);
                    let letter_index = usize::from((first as u8) - b'a');
                    let second_bit = letter_bit(second);
                    assert_eq!(
                        two_masks[letter_index] & second_bit,
                        0,
                        "two-letter labels are unique"
                    );
                    two_masks[letter_index] |= second_bit;
                    prefix_mask |= first_bit;
                }
            }
        }
        assert_eq!(single_mask & prefix_mask, 0, "flash labels are prefix-free");
    }
}

fn normalize_targets(mut targets: Vec<Target>) -> Vec<Target> {
    targets.sort_by_key(|target| (target.distance, target.tie));
    if targets.len() > TARGETS_MAX {
        targets.truncate(TARGETS_MAX);
    }
    assert!(targets.len() <= TARGETS_MAX);
    let mut seen_ids: HashSet<&TargetId> = HashSet::with_capacity(targets.len());
    for target in &targets {
        assert!(
            seen_ids.insert(&target.id),
            "flash targets have unique target ids"
        );
    }
    targets
}

fn letter_bit(letter: char) -> u32 {
    let lower = letter.to_ascii_lowercase();
    let bit = if lower.is_ascii_lowercase() {
        1u32 << ((lower as u32) - ('a' as u32))
    } else {
        0
    };
    assert_eq!(bit & !ALPHABET_MASK, 0);
    bit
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

fn prefix_match(name: &str, typed: &str) -> Option<(Range<usize>, Option<char>)> {
    assert!(typed.len() <= TYPED_BYTES_MAX);
    let leading_whitespace = name
        .chars()
        .take(TARGET_NAME_CHARS_MAX)
        .take_while(|character| character.is_whitespace())
        .count();
    let mut name_chars = name.chars().skip(leading_whitespace);
    let mut matched = 0usize;
    for typed_char in typed.chars() {
        let name_char = name_chars.next()?;
        if !chars_eq_ignore_case(name_char, typed_char) {
            return None;
        }
        matched += 1;
    }
    let next = name_chars
        .next()
        .map(|character| character.to_ascii_lowercase())
        .filter(char::is_ascii_lowercase);
    let hits = if matched == 0 {
        0..0
    } else {
        leading_whitespace..leading_whitespace + matched
    };
    assert!(hits.start <= hits.end);
    assert_eq!(hits.len(), matched);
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
    Style::new().fg(moonlight::MUTE).bg(moonlight::RAISED)
}

#[must_use]
pub fn gutter_spans(badge: Badge) -> Vec<Span<'static>> {
    let active = badge_style();
    let spans = match badge {
        Badge::One(first) => {
            assert!(first.is_ascii_lowercase());
            vec![
                Span::raw(" "),
                Span::styled(first.to_string(), active),
                Span::raw(" "),
            ]
        }
        Badge::Two(first, second) => {
            assert!(first.is_ascii_lowercase());
            assert!(second.is_ascii_lowercase());
            vec![
                Span::styled(format!("{first}{second}"), active),
                Span::raw(" "),
            ]
        }
        Badge::Second { first, second } => {
            assert!(first.is_ascii_lowercase());
            assert!(second.is_ascii_lowercase());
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
                assert!(first.is_ascii_lowercase());
                put(&format!(" {first} "), active);
            }
            Badge::Two(first, second) => {
                assert!(first.is_ascii_lowercase());
                assert!(second.is_ascii_lowercase());
                put(&format!(" {first}{second} "), active);
            }
            Badge::Second { first, second } => {
                assert!(first.is_ascii_lowercase());
                assert!(second.is_ascii_lowercase());
                put(&format!(" {first}"), prefix_done_style());
                put(&format!("{second} "), active);
            }
        }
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

    fn worktree_target(id: u64, name: &str, distance: usize, tie: usize) -> Target {
        let worktree = WorktreeId::of(id).unwrap();
        Target {
            id: TargetId::Worktree(Machine::Local, worktree),
            name: name.to_owned(),
            distance,
            tie,
            land: LandTarget::Tile {
                on: Machine::Local,
                worktree,
                view: ViewId::of(id).unwrap(),
            },
        }
    }

    fn key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE)
    }

    fn shifted_key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::SHIFT)
    }

    #[test]
    fn labels_use_home_row_first_and_skip_continuation_letters() {
        let targets = vec![
            worktree_target(1, "main", 0, 0),
            worktree_target(2, "claude", 1, 1),
            worktree_target(3, "fish", 1, 2),
            worktree_target(4, "shell", 2, 3),
        ];
        let session = Session::open(targets.clone());
        assert_eq!(session.label_of(&targets[0].id), Some(Badge::One('a')));
        assert_eq!(session.label_of(&targets[1].id), Some(Badge::One('d')));
        assert_eq!(session.label_of(&targets[2].id), Some(Badge::One('j')));
        assert_eq!(session.label_of(&targets[3].id), Some(Badge::One('k')));
    }

    #[test]
    fn nearest_targets_get_single_letters_when_overflowing_alphabet() {
        let targets: Vec<Target> = (1..=32u64)
            .map(|id| {
                let distance = usize::try_from(id.abs_diff(16)).unwrap();
                worktree_target(
                    id,
                    &format!("0row-{id}"),
                    distance,
                    usize::try_from(id).unwrap(),
                )
            })
            .collect();
        let session = Session::open(targets.clone());
        let near = &targets[15];
        assert!(matches!(session.label_of(&near.id), Some(Badge::One(_))));
        let singles = targets
            .iter()
            .filter(|target| matches!(session.label_of(&target.id), Some(Badge::One(_))))
            .count();
        let doubles = targets
            .iter()
            .filter(|target| matches!(session.label_of(&target.id), Some(Badge::Two(_, _))))
            .count();
        assert_eq!(singles, 25);
        assert_eq!(doubles, 7);
    }

    #[test]
    fn targets_max_truncation_keeps_nearest_targets_appended_last() {
        let total = u64::try_from(TARGETS_MAX + 5).unwrap();
        let mut targets: Vec<Target> = (1..=total)
            .map(|id| {
                worktree_target(
                    id,
                    &format!("0row-{id}"),
                    100 + usize::try_from(id).unwrap(),
                    usize::try_from(id).unwrap(),
                )
            })
            .collect();
        let nearest = worktree_target(total + 1, "0tile", 0, 0);
        targets.push(nearest.clone());
        let session = Session::open(targets);
        assert_eq!(session.total_count(), TARGETS_MAX);
        assert!(
            matches!(session.label_of(&nearest.id), Some(Badge::One(_))),
            "distance-0 target appended past TARGETS_MAX survives sorting before truncation"
        );
    }

    #[test]
    fn typing_a_name_narrows_and_skips_next_continuation_letter() {
        let targets = vec![
            worktree_target(1, "claude", 0, 0),
            worktree_target(2, "clean", 1, 1),
            worktree_target(3, "fish", 2, 2),
        ];
        let mut session = Session::open(targets.clone());
        assert_eq!(session.label_of(&targets[0].id), Some(Badge::One('a')));
        assert_eq!(session.label_of(&targets[1].id), Some(Badge::One('s')));
        assert_eq!(session.label_of(&targets[2].id), Some(Badge::One('d')));

        assert_eq!(session.key(&key('c')), Outcome::Stay);
        assert_eq!(session.typed(), "c");
        assert_eq!(session.matched_count(), 2);
        assert!(!session.is_matched(&targets[2].id));
        assert_eq!(session.label_of(&targets[0].id), Some(Badge::One('a')));
        assert_eq!(session.label_of(&targets[1].id), Some(Badge::One('s')));
        assert_eq!(session.hits_of(&targets[0].id), vec![0]);

        assert_eq!(session.key(&key('l')), Outcome::Stay);
        assert_eq!(session.typed(), "cl");
        assert_ne!(
            session.label_of(&targets[0].id),
            Some(Badge::One('a')),
            "'a' continues claude so it must be skipped"
        );
        assert_ne!(
            session.label_of(&targets[1].id),
            Some(Badge::One('e')),
            "'e' continues clean so it must be skipped"
        );
        assert_eq!(session.label_of(&targets[1].id), Some(Badge::One('s')));
    }

    #[test]
    fn lowercase_opens_and_uppercase_selects() {
        let targets = vec![
            worktree_target(1, "main", 0, 0),
            worktree_target(2, "claude", 1, 1),
        ];
        let mut open_session = Session::open(targets.clone());
        assert_eq!(
            open_session.key(&key('a')),
            Outcome::Land {
                target: targets[0].land.clone(),
                mode: LandMode::Open,
            }
        );

        let mut select_session = Session::open(targets.clone());
        assert_eq!(
            select_session.key(&shifted_key('S')),
            Outcome::Land {
                target: targets[1].land.clone(),
                mode: LandMode::Select,
            }
        );
    }

    #[test]
    fn two_letter_label_prefix_and_backspace_work() {
        let targets: Vec<Target> = (1..=30u64)
            .map(|id| worktree_target(id, &format!("0row-{id}"), usize::try_from(id).unwrap(), 0))
            .collect();
        let mut session = Session::open(targets.clone());
        let Some(Badge::Two(first, second)) = session.label_of(&targets[25].id) else {
            panic!("26th target must get a two-letter label");
        };
        assert_eq!(session.key(&key(first)), Outcome::Stay);
        assert_eq!(session.lead(), Some(first));
        assert_eq!(
            session.label_of(&targets[25].id),
            Some(Badge::Second { first, second })
        );
        assert_eq!(session.label_of(&targets[0].id), None);

        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Outcome::Stay
        );
        assert_eq!(session.lead(), None);
        assert_eq!(
            session.label_of(&targets[25].id),
            Some(Badge::Two(first, second))
        );

        assert_eq!(
            session.key(&shifted_key(first.to_ascii_uppercase())),
            Outcome::Stay
        );
        assert_eq!(
            session.key(&key(second)),
            Outcome::Land {
                target: targets[25].land.clone(),
                mode: LandMode::Select,
            }
        );
    }

    #[test]
    fn labels_stay_identical_across_unchanged_reopens_and_syncs() {
        let targets = vec![
            worktree_target(1, "main", 0, 0),
            worktree_target(2, "claude", 1, 1),
            worktree_target(3, "fish", 2, 2),
        ];
        let first = Session::open(targets.clone());
        let second = Session::open(targets.clone());
        assert_eq!(first.view(), second.view());

        let mut synced = first.clone();
        synced.sync(targets);
        assert_eq!(first.view(), synced.view());
    }

    #[test]
    fn backspace_on_empty_and_esc_cancel() {
        let targets = vec![worktree_target(1, "main", 0, 0)];
        let mut session = Session::open(targets.clone());
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Outcome::Cancel
        );

        let mut session = Session::open(targets);
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Outcome::Cancel
        );
    }

    #[test]
    fn enter_lands_on_nearest_matching_target() {
        let targets = vec![
            worktree_target(1, "main", 0, 0),
            worktree_target(2, "claude", 1, 1),
        ];
        let mut session = Session::open(targets.clone());
        assert_eq!(session.key(&key('c')), Outcome::Stay);
        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Outcome::Land {
                target: targets[1].land.clone(),
                mode: LandMode::Open,
            }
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
            Badge::One('a'),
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
            Badge::One('a'),
            false,
        );
        draw_tile_badge(
            &mut buffer,
            TileBadgeArea {
                views: Rect::new(0, 0, 30, 10),
                outer: Rect::new(12, 0, 10, 5),
            },
            "claude",
            Badge::One('a'),
            false,
        );
    }
}

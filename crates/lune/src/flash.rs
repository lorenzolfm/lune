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

const ALPHABET_LEN: usize = 26;

const ALPHABET: [char; ALPHABET_LEN] = [
    'a', 's', 'd', 'f', 'j', 'k', 'l', 'g', 'h', 'w', 'e', 'r', 'u', 'i', 'o', 'q', 't', 'y', 'p',
    'z', 'x', 'c', 'v', 'b', 'n', 'm',
];

const _: () = {
    assert!(TARGETS_MAX > 0);
    assert!(TYPED_BYTES_MAX > 0);
    let mut seen = 0u32;
    let mut i = 0;
    while i < ALPHABET_LEN {
        let c = ALPHABET[i];
        assert!(c.is_ascii_lowercase());
        let bit = 1u32 << ((c as u32) - ('a' as u32));
        assert!(seen & bit == 0);
        seen |= bit;
        i += 1;
    }
    assert!(seen == (1u32 << ALPHABET_LEN) - 1);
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
            Label::One(a) | Label::Two(a, _) => a,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    One(char),
    Two(char, char),
    Second { lead: char, next: char },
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
        session.replace_targets(targets, false);
        session
    }

    pub fn sync(&mut self, mut targets: Vec<Target>) {
        if targets.len() > TARGETS_MAX {
            targets.truncate(TARGETS_MAX);
        }
        targets.sort_by_key(|target| (target.distance, target.tie));
        if self.entries.len() == targets.len()
            && self
                .entries
                .iter()
                .zip(&targets)
                .all(|(entry, target)| entry.target == *target)
        {
            return;
        }
        self.replace_targets(targets, true);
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
        self.entries
            .iter()
            .filter(|entry| self.entry_active(entry))
            .count()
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
        let MatchState::Matched {
            label: Some(label), ..
        } = &entry.state
        else {
            return None;
        };
        match (&self.stage, *label) {
            (Stage::Typing { .. }, Label::One(a)) => Some(Badge::One(a)),
            (Stage::Typing { .. }, Label::Two(a, b)) => Some(Badge::Two(a, b)),
            (Stage::Prefix { lead, .. }, Label::Two(a, b)) if a == *lead => {
                Some(Badge::Second { lead: a, next: b })
            }
            (Stage::Prefix { .. }, _) => None,
        }
    }

    #[must_use]
    pub fn is_matched(&self, id: &TargetId) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.target.id == *id)
            .is_some_and(|entry| self.entry_active(entry))
    }

    #[must_use]
    pub fn hits_of(&self, id: &TargetId) -> Vec<usize> {
        let Some(entry) = self.entries.iter().find(|entry| entry.target.id == *id) else {
            return Vec::new();
        };
        if !self.entry_active(entry) {
            return Vec::new();
        }
        match &entry.state {
            MatchState::Matched { hits, .. } => hits.clone().collect(),
            MatchState::Hidden => Vec::new(),
        }
    }

    #[must_use]
    pub fn view(&self) -> View {
        let labels = self
            .entries
            .iter()
            .filter_map(|entry| {
                self.label_of(&entry.target.id)
                    .map(|badge| (entry.target.id.clone(), badge))
            })
            .collect();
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
            KeyCode::Char(c) => self.typed_char(c, key.modifiers),
            _ => Outcome::Stay,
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
            Stage::Prefix { typed, .. } => {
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

    fn typed_char(&mut self, c: char, modifiers: KeyModifiers) -> Outcome {
        let shifted = c.is_ascii_uppercase() || modifiers.contains(KeyModifiers::SHIFT);
        match &mut self.stage {
            Stage::Prefix {
                lead, select_only, ..
            } => {
                if !c.is_ascii_alphabetic() {
                    return Outcome::Stay;
                }
                let lower = c.to_ascii_lowercase();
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
                if c.is_ascii_alphabetic() {
                    let lower = c.to_ascii_lowercase();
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
                        let typed = typed.clone();
                        self.stage = Stage::Prefix {
                            typed,
                            lead: lower,
                            select_only: shifted,
                        };
                        return Outcome::Stay;
                    }
                    let pushed = typed.push(lower);
                    if pushed {
                        self.recompute(true);
                    }
                    return Outcome::Stay;
                }
                if typed.push(c) {
                    self.recompute(true);
                }
                Outcome::Stay
            }
        }
    }

    fn replace_targets(&mut self, mut targets: Vec<Target>, preserve: bool) {
        if targets.len() > TARGETS_MAX {
            targets.truncate(TARGETS_MAX);
        }
        targets.sort_by_key(|target| (target.distance, target.tie));
        let previous: Vec<(TargetId, Label)> = if preserve {
            self.entries
                .iter()
                .filter_map(|entry| match entry.state {
                    MatchState::Matched {
                        label: Some(label), ..
                    } => Some((entry.target.id.clone(), label)),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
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
        let previous: Vec<(TargetId, Label)> = if preserve {
            self.entries
                .iter()
                .filter_map(|entry| match entry.state {
                    MatchState::Matched {
                        label: Some(label), ..
                    } => Some((entry.target.id.clone(), label)),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        self.assign_with_previous(&previous);
        self.validate_stage();
    }

    fn validate_stage(&mut self) {
        if let Stage::Prefix { typed, lead, .. } = &self.stage {
            let lead = *lead;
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
        let mut available = [0 as char; ALPHABET_LEN];
        let mut available_len = 0usize;
        for c in ALPHABET {
            if excluded & letter_bit(c) == 0 {
                available[available_len] = c;
                available_len += 1;
            }
        }
        let available = &available[..available_len];
        let count = matched_indices.len();
        if count == 0 || available.is_empty() {
            return;
        }
        let (single_count, prefix_count) = label_split(count, available.len());
        assert_eq!(
            single_count + prefix_count,
            available.len().min(count),
            "single and prefix slots partition the used alphabet letters"
        );
        let mut used_single_mask = 0u32;
        let mut used_prefix_mask = 0u32;
        let mut prefix_slot_used = [0u32; ALPHABET_LEN];
        let mut assigned_labels: Vec<Option<Label>> = vec![None; count];

        if !previous.is_empty() {
            let mut single_taken = 0usize;
            for (rank, &entry_index) in matched_indices.iter().enumerate() {
                if rank >= single_count {
                    break;
                }
                let id = &self.entries[entry_index].target.id;
                let prev = previous
                    .iter()
                    .find(|(prev_id, _)| prev_id == id)
                    .map(|(_, label)| *label);
                if let Some(Label::One(c)) = prev
                    && available.contains(&c)
                    && used_single_mask & letter_bit(c) == 0
                {
                    used_single_mask |= letter_bit(c);
                    assigned_labels[rank] = Some(Label::One(c));
                    single_taken += 1;
                }
            }
            assert!(
                single_taken <= single_count,
                "preserved single labels stay within single budget"
            );
        }

        let mut next_avail = 0usize;
        for slot in assigned_labels.iter_mut().take(single_count) {
            if slot.is_some() {
                continue;
            }
            while next_avail < available.len()
                && used_single_mask & letter_bit(available[next_avail]) != 0
            {
                next_avail += 1;
            }
            if next_avail >= available.len() {
                break;
            }
            let c = available[next_avail];
            next_avail += 1;
            used_single_mask |= letter_bit(c);
            *slot = Some(Label::One(c));
        }

        if prefix_count > 0 {
            let mut prefixes = [0 as char; ALPHABET_LEN];
            let mut prefixes_len = 0usize;
            for &c in available {
                if used_single_mask & letter_bit(c) == 0 && prefixes_len < prefix_count {
                    prefixes[prefixes_len] = c;
                    prefixes_len += 1;
                    used_prefix_mask |= letter_bit(c);
                }
            }
            let prefixes = &prefixes[..prefixes_len];
            assert_eq!(
                used_single_mask & used_prefix_mask,
                0,
                "single-letter labels and two-letter prefixes are disjoint"
            );

            if !previous.is_empty() {
                for (rank, &entry_index) in matched_indices.iter().enumerate().skip(single_count) {
                    let id = &self.entries[entry_index].target.id;
                    let prev = previous
                        .iter()
                        .find(|(prev_id, _)| prev_id == id)
                        .map(|(_, label)| *label);
                    if let Some(Label::Two(first, second)) = prev
                        && let Some(p_idx) = prefixes.iter().position(|&p| p == first)
                        && prefix_slot_used[p_idx] & letter_bit(second) == 0
                    {
                        prefix_slot_used[p_idx] |= letter_bit(second);
                        assigned_labels[rank] = Some(Label::Two(first, second));
                    }
                }
            }

            let mut p_idx = 0usize;
            let mut s_idx = 0usize;
            for slot in assigned_labels.iter_mut().skip(single_count) {
                if slot.is_some() {
                    continue;
                }
                while p_idx < prefixes.len() {
                    while s_idx < ALPHABET_LEN
                        && prefix_slot_used[p_idx] & letter_bit(ALPHABET[s_idx]) != 0
                    {
                        s_idx += 1;
                    }
                    if s_idx < ALPHABET_LEN {
                        break;
                    }
                    p_idx += 1;
                    s_idx = 0;
                }
                if p_idx >= prefixes.len() {
                    break;
                }
                let first = prefixes[p_idx];
                let second = ALPHABET[s_idx];
                prefix_slot_used[p_idx] |= letter_bit(second);
                s_idx += 1;
                *slot = Some(Label::Two(first, second));
            }
        }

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
                excluded & letter_bit(first),
                0,
                "flash label never collides with a continuation letter"
            );
            match label {
                Label::One(c) => {
                    let bit = letter_bit(c);
                    assert_eq!(single_mask & bit, 0, "single flash labels are unique");
                    single_mask |= bit;
                }
                Label::Two(a, b) => {
                    let a_bit = letter_bit(a);
                    let a_idx = usize::from((a as u8) - b'a');
                    let b_bit = letter_bit(b);
                    assert_eq!(two_masks[a_idx] & b_bit, 0, "two-letter labels are unique");
                    two_masks[a_idx] |= b_bit;
                    prefix_mask |= a_bit;
                }
            }
        }
        assert_eq!(single_mask & prefix_mask, 0, "flash labels are prefix-free");
    }
}

fn letter_bit(c: char) -> u32 {
    let lower = c.to_ascii_lowercase();
    if !lower.is_ascii_lowercase() {
        return 0;
    }
    1u32 << ((lower as u32) - ('a' as u32))
}

fn label_split(target_count: usize, available_count: usize) -> (usize, usize) {
    assert!(target_count > 0);
    assert!(available_count > 0);
    if target_count <= available_count {
        return (target_count, 0);
    }
    let overflow = target_count - available_count;
    let net_per_prefix = ALPHABET_LEN - 1;
    let prefix_count = overflow.div_ceil(net_per_prefix).min(available_count);
    let single_count = available_count - prefix_count;
    assert_eq!(single_count + prefix_count, available_count);
    (single_count, prefix_count)
}

fn prefix_match(name: &str, typed: &str) -> Option<(Range<usize>, Option<char>)> {
    let lead_ws = name.chars().take_while(|c| c.is_whitespace()).count();
    let mut name_chars = name.chars().skip(lead_ws);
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
        .map(|c| c.to_ascii_lowercase())
        .filter(char::is_ascii_lowercase);
    let hits = if matched == 0 {
        0..0
    } else {
        lead_ws..lead_ws + matched
    };
    Some((hits, next))
}

fn chars_eq_ignore_case(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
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
        Badge::One(a) => vec![
            Span::raw(" "),
            Span::styled(a.to_string(), active),
            Span::raw(" "),
        ],
        Badge::Two(a, b) => vec![Span::styled(format!("{a}{b}"), active), Span::raw(" ")],
        Badge::Second { lead, next } => vec![
            Span::styled(lead.to_string(), prefix_done_style()),
            Span::styled(next.to_string(), active),
            Span::raw(" "),
        ],
    };
    let width: usize = spans.iter().map(Span::width).sum();
    assert_eq!(width, 3, "sidebar flash badge fills the three-cell gutter");
    spans
}

pub fn draw_tile_badge(
    buffer: &mut Buffer,
    views: Rect,
    outer: Rect,
    title: &str,
    badge: Badge,
    focused: bool,
) {
    if outer.is_empty() || outer.width < 3 {
        return;
    }
    let top = outer.top();
    let start = outer.left() + 1;
    let end = outer.right().saturating_sub(1).min(views.right());
    if start >= end || !views.contains(Position::new(start, top)) {
        return;
    }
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
    };
    match badge {
        Badge::One(a) => put(&format!(" {a} "), active),
        Badge::Two(a, b) => put(&format!(" {a}{b} "), active),
        Badge::Second { lead, next } => {
            put(&format!(" {lead}"), prefix_done_style());
            put(&format!("{next} "), active);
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

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn shifted_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)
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
            .filter(|t| matches!(session.label_of(&t.id), Some(Badge::One(_))))
            .count();
        let doubles = targets
            .iter()
            .filter(|t| matches!(session.label_of(&t.id), Some(Badge::Two(_, _))))
            .count();
        assert_eq!(singles, 25);
        assert_eq!(doubles, 7);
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
        let Some(Badge::Two(lead, next)) = session.label_of(&targets[25].id) else {
            panic!("26th target must get a two-letter label");
        };
        assert_eq!(session.key(&key(lead)), Outcome::Stay);
        assert_eq!(session.lead(), Some(lead));
        assert_eq!(
            session.label_of(&targets[25].id),
            Some(Badge::Second { lead, next })
        );
        assert_eq!(session.label_of(&targets[0].id), None);

        assert_eq!(
            session.key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Outcome::Stay
        );
        assert_eq!(session.lead(), None);
        assert_eq!(
            session.label_of(&targets[25].id),
            Some(Badge::Two(lead, next))
        );

        assert_eq!(
            session.key(&shifted_key(lead.to_ascii_uppercase())),
            Outcome::Stay
        );
        assert_eq!(
            session.key(&key(next)),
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
        draw_tile_badge(&mut buffer, views, outer, "claude", Badge::One('a'), true);
        let top: String = (0..20)
            .map(|x| buffer.cell((x, 1)).unwrap().symbol())
            .collect();
        assert!(top.contains(" a  claude "), "got {top:?}");
        assert_eq!(buffer.cell((2, 1)).unwrap().bg, moonlight::YELLOW);
    }
}

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyModifiers};
use luned::api::say::Does;
use luned::api::{Saying, Utterance};
use luned::sayings::STALE;
use luned::transcripts::one_line;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr as _;

use crate::brief::Asking;
use crate::host::Events;
use crate::machines::{self, Machine};
use crate::models::Fetched;
use crate::sidebar::{ACCENT, NAME, cut};
use crate::spots::Spots;
use crate::voice::{self, Reading, Voice};
use crate::voiced::{Echo, Voiced};

mod speed;

pub use speed::{Bound, Change, Changed, Percent, Speed};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    Toggle,
    Hush,
    Stop,
    Speed(Change),
}

pub const TOGGLE: (KeyCode, KeyModifiers) = (KeyCode::Char('p'), KeyModifiers::ALT);

pub const KEY: (KeyCode, KeyModifiers) = (KeyCode::Char('u'), KeyModifiers::ALT);

pub const STOPS: (KeyCode, KeyModifiers) = (
    KeyCode::Char('u'),
    KeyModifiers::ALT.union(KeyModifiers::SHIFT),
);

pub fn stops((code, modifiers): (KeyCode, KeyModifiers)) -> bool {
    matches!(code, KeyCode::Char('u' | 'U')) && modifiers == STOPS.1
}

pub const MARK: &str = "\u{f057e}";

pub const PAUSE: &str = "\u{f03e4}";

pub const PLAY: &str = "\u{f040a}";

pub const STOP: &str = "\u{f04db}";

const BUTTON: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Pause,
    GoOn,
    Stop,
}

impl Button {
    fn icon(self) -> &'static str {
        match self {
            Button::Pause => PAUSE,
            Button::GoOn => PLAY,
            Button::Stop => STOP,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NothingToRead;

impl fmt::Display for NothingToRead {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("nothing to read aloud: select some text in a view first")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NothingPlaying;

impl fmt::Display for NothingPlaying {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("nothing is reading aloud")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    Nothing(NothingToRead),
    Refused(String),
}

const WAITING: usize = 16;

const SHOWN_CHARS: usize = 200;

const _: () = assert!(SHOWN_CHARS > 0);

#[derive(Debug, PartialEq, Eq)]
pub struct Snippet(String);

impl Snippet {
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let mut chars = text
            .split(|c: char| c.is_control() || c.is_whitespace())
            .filter(|word| !word.is_empty())
            .flat_map(|word| std::iter::once(' ').chain(word.chars()))
            .skip(1);
        let mut line: String = chars.by_ref().take(SHOWN_CHARS).collect();
        if line.is_empty() {
            return None;
        }
        if chars.next().is_some() {
            line.pop();
            line.push('…');
        }
        assert!(line.chars().count() <= SHOWN_CHARS);
        assert!(!line.contains(char::is_control));
        Some(Self(line))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRead {
    Queue,
    OrToggle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentName(String);

impl AgentName {
    #[must_use]
    pub fn of(name: &str) -> Self {
        let cleaned: String = name
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let label = one_line(&cleaned, SHOWN_CHARS);
        let label = if label.is_empty() {
            "agent".to_owned()
        } else {
            label
        };
        assert!(!label.is_empty(), "agent voice label is non-empty");
        assert!(
            !label.chars().any(char::is_control),
            "agent voice label has no control characters"
        );
        Self(label)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Whose {
    Selection,
    Brief,
    Ask,
    Agent(AgentName),
    Said { on: Machine },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    Reading {
        whose: Whose,
        text: String,
        speed: Percent,
        paused: bool,
    },
    Fetching {
        got: u64,
        paused: bool,
    },
}

impl Shown {
    pub fn paused(&self) -> bool {
        match self {
            Shown::Reading { paused, .. } | Shown::Fetching { paused, .. } => *paused,
        }
    }

    pub fn line(&self, width: usize) -> (Line<'static>, Spots<Button>) {
        let room = width.saturating_sub(2 * BUTTON);
        let badge = match self {
            Shown::Reading { speed, .. } => Some(speed.label()),
            Shown::Fetching { .. } => None,
        };
        let badge_slot = badge.as_ref().map_or(0, |label| label.width() + 1);
        let show_badge = badge_slot > 0 && room >= 2 + badge_slot;
        let said_room = if show_badge { room - badge_slot } else { room };
        let mut line = self.said(said_room);
        let mut used = drawn_width(&line, width);
        if let Some(label) = badge
            && show_badge
            && used + badge_slot <= room
        {
            let gap = room - badge_slot - used;
            line.spans.push(Span::raw(" ".repeat(gap + 1)));
            line.spans.push(Span::styled(label, Style::new().fg(NAME)));
            used = room;
        }
        let toggle = if self.paused() {
            Button::GoOn
        } else {
            Button::Pause
        };
        let from = room.max(used);
        let filler = " ".repeat(from - used);
        let buttons = format!("{filler} {}  {} ", toggle.icon(), Button::Stop.icon());
        line.spans
            .push(Span::styled(buttons, Style::new().fg(ACCENT)));
        let mut spots = Spots::default();
        for (at, button) in [(from, toggle), (from + BUTTON, Button::Stop)] {
            if at + 1 < width {
                spots.add(0, at..at + BUTTON, button);
            }
        }
        (line, spots)
    }

    fn said(&self, width: usize) -> Line<'static> {
        const PAUSED: &str = "paused";
        const SEPARATOR: &str = " · ";
        let paused = self.paused();
        let dim = Style::new().fg(crate::moonlight::MUTE);
        let mark_style = if paused { dim } else { Style::new().fg(ACCENT) };
        let mark = Span::styled(MARK, mark_style);
        let room = width.saturating_sub(2);
        let cue_width = PAUSED.width() + SEPARATOR.width();
        if paused && room <= cue_width {
            return Line::from(vec![
                mark,
                Span::raw(" "),
                Span::styled(cut(PAUSED, room), dim),
            ]);
        }
        match self {
            Shown::Fetching { got, .. } => {
                let (got, of) = (got / 1_000_000, voice::BYTES / 1_000_000);
                let status = if paused {
                    format!("{PAUSED}{SEPARATOR}voice: {got} of {of} MB")
                } else {
                    format!("voice: {got} of {of} MB")
                };
                let said = cut(&status, room);
                Line::from(vec![mark, Span::raw(" "), Span::styled(said, dim)])
            }
            Shown::Reading { whose, text, .. } => {
                let who = match whose {
                    Whose::Selection => "selection".to_owned(),
                    Whose::Brief => "brief".to_owned(),
                    Whose::Ask => "ask".to_owned(),
                    Whose::Agent(name) => name.as_str().to_owned(),
                    Whose::Said { on: Machine::Local } => machines::local_name(),
                    Whose::Said {
                        on: Machine::Remote(on),
                    } => on.to_string(),
                };
                let name_room = if paused { room - cue_width } else { room };
                let who = cut(&who, name_room);
                let rest = name_room.saturating_sub(who.width() + SEPARATOR.width());
                let name_style = if paused { dim } else { Style::new().fg(NAME) };
                let name = Span::styled(who, name_style);
                let mut said = vec![mark, Span::raw(" "), name];
                if paused {
                    said.push(Span::styled(format!("{SEPARATOR}{PAUSED}"), dim));
                }
                if rest > 0 && !(paused && text.is_empty()) {
                    said.push(Span::styled(format!("{SEPARATOR}{}", cut(text, rest)), dim));
                }
                Line::from(said)
            }
        }
    }
}

fn drawn_width(line: &Line<'_>, width: usize) -> usize {
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, 1));
    usize::from(buffer.set_line(0, 0, line, width).0)
}

#[derive(Debug)]
struct Waiting {
    whose: Whose,
    text: String,
    came: Option<Instant>,
}

impl Waiting {
    fn stale(&self, now: Instant) -> bool {
        self.came.is_some_and(|came| {
            now.checked_duration_since(came)
                .expect("steady clock does not move backwards")
                > STALE
        })
    }
}

#[derive(Debug)]
struct Now {
    number: u64,
    whose: Whose,
    text: Option<Snippet>,
    _reading: Reading,
}

#[derive(Debug, PartialEq)]
struct Next {
    spoken: String,
    whose: Whose,
}

#[derive(Debug, Default)]
struct Queue {
    at_once: Option<Waiting>,
    in_turn: VecDeque<Waiting>,
    now: Option<Now>,
    numbered: u64,
    heard: HashMap<Machine, Option<(u32, u64)>>,
    paused: bool,
}

impl Queue {
    fn hear(&mut self, machines: Vec<(Machine, Option<Vec<Saying>>)>, read: bool, now: Instant) {
        let watched: HashSet<&Machine> = machines.iter().map(|(on, _)| on).collect();
        self.heard.retain(|on, _| watched.contains(on));
        for (on, sayings) in machines {
            let Some(sayings) = sayings else {
                continue;
            };
            let last = sayings.last().map(|last| (last.pid, last.number));
            let Some(&seen) = self.heard.get(&on) else {
                self.heard.insert(on, last);
                continue;
            };
            if let Some(last) = last {
                self.heard.insert(on.clone(), Some(last));
            }
            if !read {
                continue;
            }
            for saying in sayings.into_iter().filter(|saying| later(saying, seen)) {
                self.take(&on, saying, now);
            }
        }
    }

    fn take(&mut self, on: &Machine, saying: Saying, now: Instant) {
        let does = saying.say.and_then(|say| say.does);
        let waiting = |utterance: Utterance| {
            let Utterance { text } = utterance;
            Waiting {
                whose: Whose::Said { on: on.clone() },
                text,
                came: Some(now),
            }
        };
        match does {
            Some(Does::InTurn(utterance)) => self.after(waiting(utterance)),
            Some(Does::Now(utterance)) => self.first(waiting(utterance)),
            Some(Does::Stop(())) => {
                let _ = self.stop();
            }
            None => {}
        }
    }

    fn after(&mut self, mut waiting: Waiting) {
        if self.in_turn.back().is_some_and(|last| last.came.is_none()) {
            waiting.came = None;
        }
        self.in_turn.push_back(waiting);
        if self.in_turn.len() > WAITING {
            self.in_turn.pop_front();
        }
    }

    fn first(&mut self, waiting: Waiting) {
        self.at_once = Some(waiting);
        self.now = None;
    }

    fn stop(&mut self) -> bool {
        let active = self.busy() || self.paused;
        self.now = None;
        self.at_once = None;
        self.in_turn.clear();
        self.paused = false;
        active
    }

    fn pause(&mut self, now: Instant) -> bool {
        if !self.paused {
            self.at_once.take_if(|waiting| waiting.stale(now));
            self.in_turn.retain(|waiting| !waiting.stale(now));
            self.paused = self.busy();
            return self.paused;
        }
        false
    }

    fn unpause(&mut self) -> bool {
        if self.paused {
            self.paused = false;
            let waiting = self.at_once.iter_mut().chain(&mut self.in_turn);
            waiting.for_each(|waiting| waiting.came = None);
            return true;
        }
        false
    }

    fn waits(&self) -> bool {
        self.at_once.is_some() || !self.in_turn.is_empty()
    }

    fn busy(&self) -> bool {
        self.now.is_some() || self.waits()
    }

    fn next(&mut self, now: Instant) -> Option<Next> {
        assert!(
            self.in_turn.len() <= WAITING,
            "queued utterances stay within WAITING"
        );
        loop {
            let next = self.at_once.take().or_else(|| self.in_turn.pop_front())?;
            if !self.paused && next.stale(now) {
                continue;
            }
            let Waiting { whose, text, .. } = next;
            return Some(Next {
                spoken: text,
                whose,
            });
        }
    }

    fn speaking(&mut self, number: u64, text: Snippet) -> bool {
        let Some(now) = &mut self.now else {
            return false;
        };
        if now.number != number {
            return false;
        }
        if now.text.as_ref() == Some(&text) {
            return false;
        }
        now.text = Some(text);
        true
    }

    fn ended(&mut self, number: u64) -> bool {
        let reading = self.now.as_ref().is_some_and(|now| now.number == number);
        if reading {
            self.now = None;
            self.paused = self.paused && self.waits();
        }
        reading
    }
}

fn later(saying: &Saying, seen: Option<(u32, u64)>) -> bool {
    seen.is_none_or(|(pid, number)| saying.pid != pid || saying.number > number)
}

fn drawn(c: char) -> bool {
    matches!(u32::from(c),
        0x2190..=0x21FF | 0x2300..=0x23FF
        | 0x2500..=0x25FF
        | 0x2600..=0x28FF
        | 0xE000..=0xF8FF | 0xF0000..=0xF_FFFD)
}

const SENTENCE_ENDS: [char; 6] = ['.', '!', '?', ':', ';', ','];

fn say_words<'a>(said: &mut String, words: impl Iterator<Item = &'a str>) {
    for word in words {
        if !said.is_empty() {
            said.push(' ');
        }
        said.push_str(word);
    }
}

fn end_sentence(said: &mut String) {
    assert!(!said.is_empty(), "only something said ends a sentence");
    if !said.ends_with(SENTENCE_ENDS) {
        said.push('.');
    }
}

fn plain(selected: &str) -> String {
    let mut plain = String::new();
    for line in selected.lines() {
        let said: String = line.chars().filter(|c| !drawn(*c)).collect();
        say_words(&mut plain, said.split_whitespace());
        let boxed = line.contains(|c| matches!(u32::from(c), 0x2500..=0x259F));
        let ends = said.trim().is_empty() || boxed;
        if ends && !plain.is_empty() {
            end_sentence(&mut plain);
        }
    }
    plain
}

const LIST_MARKS: [&str; 4] = ["- ", "* ", "+ ", "• "];

fn sentences(written: &str) -> String {
    let mut sentences = String::new();
    for line in written.lines() {
        let said: String = line
            .replace("**", "")
            .chars()
            .filter(|c| !drawn(*c) && *c != '`')
            .collect();
        let said = said.trim_start();
        let said = match said.trim_start_matches('#') {
            unheaded if unheaded.is_empty() || unheaded.starts_with(' ') => unheaded,
            _ => said,
        };
        let said = LIST_MARKS
            .iter()
            .find_map(|mark| said.strip_prefix(mark))
            .unwrap_or(said);
        let mut words = said.split_whitespace().peekable();
        if words.peek().is_some() {
            say_words(&mut sentences, words);
            end_sentence(&mut sentences);
        }
    }
    assert!(
        !sentences.contains(['\n', '`']),
        "{sentences:?} is one line without code marks"
    );
    assert_eq!(
        sentences.trim(),
        sentences,
        "no space leads or trails what is said"
    );
    if !sentences.is_empty() {
        assert!(
            sentences.ends_with(SENTENCE_ENDS),
            "{sentences:?} ends a sentence"
        );
    }
    sentences
}

const ID_CHARS_MIN: usize = 7;

const LONG_WORD_CHARS_MIN: usize = 20;

const WRAPS: &[char] = &['(', ')', '[', ']', '<', '>', '"', '\'', '`', '*', '_'];

const FENCE_CHARS_MIN: usize = 3;

const _: () = assert!(LONG_WORD_CHARS_MIN > ID_CHARS_MIN);
const _: () = assert!(FENCE_CHARS_MIN >= 3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FenceKind {
    Backtick,
    Tilde,
}

impl FenceKind {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            b'`' => Some(Self::Backtick),
            b'~' => Some(Self::Tilde),
            _ => None,
        }
    }

    fn byte(self) -> u8 {
        match self {
            Self::Backtick => b'`',
            Self::Tilde => b'~',
        }
    }

    fn char(self) -> char {
        char::from(self.byte())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fence {
    kind: FenceKind,
    count: usize,
}

impl Fence {
    fn open(line: &str) -> Option<Self> {
        let trimmed = line.trim_start();
        let kind = FenceKind::from_byte(*trimmed.as_bytes().first()?)?;
        let marker = kind.char();
        let rest = trimmed.trim_start_matches(marker);
        let count = trimmed.len() - rest.len();
        if count < FENCE_CHARS_MIN {
            return None;
        }
        if kind == FenceKind::Backtick && rest.contains(marker) {
            return None;
        }
        assert!(count >= FENCE_CHARS_MIN);
        Some(Self { kind, count })
    }

    fn closed_by(self, line: &str) -> bool {
        assert!(self.count >= FENCE_CHARS_MIN);
        let trimmed = line.trim();
        let marker = self.kind.byte();
        trimmed.len() >= self.count && trimmed.bytes().all(|byte| byte == marker)
    }
}

pub fn heard(written: &str, bytes_max: usize) -> String {
    assert!(bytes_max > 0, "something may be said");
    let mut kept = String::with_capacity(written.len());
    let mut fence: Option<Fence> = None;
    for line in written.lines() {
        if let Some(open) = fence {
            if open.closed_by(line) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = Fence::open(line) {
            fence = Some(open);
            continue;
        }
        let line = unlinked(line);
        let mut said = String::with_capacity(line.len());
        let mut open_parentheses = Vec::new();
        for word in line.split_whitespace() {
            match unspeakable(word) {
                None => {
                    if !said.is_empty() {
                        said.push(' ');
                    }
                    for (index, bracket) in word.match_indices(['(', ')']) {
                        if bracket == "(" {
                            open_parentheses.push(said.len() + index);
                        } else {
                            open_parentheses.clear();
                        }
                    }
                    said.push_str(word);
                }
                Some(ends) => {
                    if word.contains(')')
                        && let Some(open) = open_parentheses.pop()
                    {
                        said.truncate(open);
                        said.truncate(said.trim_end().len());
                    }
                    if !said.is_empty() && !said.ends_with(SENTENCE_ENDS) {
                        said.extend(ends);
                    }
                }
            }
        }
        if said.contains(char::is_alphanumeric) {
            kept.push_str(&said);
        }
        kept.push('\n');
    }
    let spoken = sentences(&kept);
    let spoken = within(&spoken, bytes_max);
    assert!(spoken.len() <= bytes_max);
    assert!(!spoken.contains("://"), "{spoken:?} says no link");
    spoken.to_owned()
}

fn unlinked(line: &str) -> String {
    let mut kept = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, target)) = rest.split_once("](") {
        let Some((prefix, label)) = before
            .rsplit_once('[')
            .filter(|(_, label)| !label.contains(']'))
        else {
            kept.push_str(before);
            kept.push_str("](");
            rest = target;
            continue;
        };
        let Some((_, after)) = target.split_once(')') else {
            break;
        };
        kept.push_str(prefix);
        kept.push_str(label);
        rest = after;
    }
    kept.push_str(rest);
    kept
}

fn unspeakable(word: &str) -> Option<Vec<char>> {
    let wrap = |c: char| WRAPS.contains(&c) || SENTENCE_ENDS.contains(&c);
    let core = word.trim_matches(wrap);
    let bare: String = word
        .chars()
        .filter(|c| !matches!(c, '*' | '`') && !drawn(*c))
        .collect();
    if !(bare.contains("://") || core.starts_with("www.") || long_id(core) || path(core)) {
        return None;
    }
    let trailing = &word[word.trim_end_matches(wrap).len()..];
    Some(
        trailing
            .chars()
            .filter(|c| SENTENCE_ENDS.contains(c))
            .collect(),
    )
}

fn long_id(word: &str) -> bool {
    let chars = word.chars().count();
    let digits = word.chars().any(|c| c.is_ascii_digit());
    let hex = word.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && word.chars().any(|c| c.is_ascii_alphabetic());
    digits && ((hex && chars >= ID_CHARS_MIN) || chars >= LONG_WORD_CHARS_MIN)
}

fn path(word: &str) -> bool {
    let named = word.contains(char::is_alphabetic);
    let home = word.starts_with("~/");
    let nested = word.matches('/').count() >= 2;
    named && (home || nested)
}

pub const REST_ON_SCREEN: &str = "The rest is on screen.";

pub fn heard_first(written: &str, bytes_max: usize) -> String {
    assert!(
        bytes_max > REST_ON_SCREEN.len() + ". ".len(),
        "the first part and its end fit"
    );
    let whole = heard(written, usize::MAX);
    if whole.len() <= bytes_max {
        return whole;
    }
    let room = bytes_max - REST_ON_SCREEN.len() - ". ".len();
    let first = first_part(&whole, room);
    assert!(first.len() <= room);
    assert!(whole.starts_with(first), "the first part is read as it is");
    let mut spoken = first.to_owned();
    if !spoken.is_empty() {
        end_sentence(&mut spoken);
        spoken.push(' ');
    }
    spoken.push_str(REST_ON_SCREEN);
    assert!(spoken.len() <= bytes_max);
    spoken
}

fn first_part(whole: &str, bytes_max: usize) -> &str {
    assert!(whole.len() > bytes_max, "only what does not fit is parted");
    assert!(
        !whole.contains("  "),
        "{whole:?} parts words with one space"
    );
    let mut word_end = 0;
    let mut sentence_end = None;
    for (at, _) in whole.match_indices(' ') {
        if at > bytes_max {
            break;
        }
        word_end = at;
        if whole[..at].ends_with(['.', '!', '?']) {
            sentence_end = Some(at);
        }
    }
    match sentence_end {
        Some(end) => &whole[..end],
        None => whole[..word_end].trim_end_matches([',', ';', ':', ' ']),
    }
}

fn within(spoken: &str, bytes_max: usize) -> &str {
    if spoken.len() <= bytes_max {
        return spoken;
    }
    let mut end = bytes_max;
    while !spoken.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &spoken[..end];
    let sentence = cut.rfind(['.', '!', '?']).map_or(end, |at| at + 1);
    cut[..sentence].trim_end()
}

pub struct Aloud {
    voiced: Voiced,
    queue: Queue,
    pub speed: Speed,
    voice: Option<Voice>,
    model: VoiceModel,
    dictating: bool,
    held: Arc<AtomicBool>,
    echo: Echo,
    events: Events,
}

enum VoiceModel {
    Unfetched,
    Fetching(Fetching),
    Fetched,
}

struct Fetching {
    _asking: Asking,
    got: u64,
}

impl Aloud {
    pub fn new(voiced: Voiced, echo: Echo, events: Events) -> Aloud {
        Aloud {
            voiced,
            queue: Queue::default(),
            speed: Speed::default(),
            voice: None,
            model: VoiceModel::Unfetched,
            dictating: false,
            held: Arc::default(),
            echo,
            events,
        }
    }

    #[must_use]
    pub fn hear(
        &mut self,
        machines: Vec<(Machine, Option<Vec<Saying>>)>,
        read: bool,
    ) -> Option<String> {
        self.queue.hear(machines, read, Instant::now());
        self.go_on()
    }

    pub fn key(&mut self, selected: Option<&str>) -> Result<(), Unread> {
        if self.queue.busy() {
            self.toggle();
            return Ok(());
        }
        let selected = selected.map(plain).filter(|text| !text.is_empty());
        let text = selected.ok_or(Unread::Nothing(NothingToRead))?;
        let came = Some(Instant::now());
        self.queue.after(Waiting {
            whose: Whose::Selection,
            text,
            came,
        });
        if let Some(why) = self.go_on() {
            return Err(Unread::Refused(why));
        }
        Ok(())
    }

    pub fn brief(&mut self, written: &str) -> Result<(), Unread> {
        self.read_written(Whose::Brief, written)
    }

    pub fn ask(&mut self, written: &str) -> Result<(), Unread> {
        self.read_written(Whose::Ask, written)
    }

    pub fn agent(&mut self, name: &str, written: &str, mode: AgentRead) -> Result<(), Unread> {
        if mode == AgentRead::OrToggle && self.queue.busy() {
            self.toggle();
            return Ok(());
        }
        self.read_written(Whose::Agent(AgentName::of(name)), written)
    }

    fn read_written(&mut self, whose: Whose, written: &str) -> Result<(), Unread> {
        let text = heard(written, usize::MAX);
        if text.is_empty() {
            return Err(Unread::Nothing(NothingToRead));
        }
        let _ = self.queue.unpause();
        let came = Some(Instant::now());
        self.queue.after(Waiting { whose, text, came });
        if let Some(why) = self.go_on() {
            return Err(Unread::Refused(why));
        }
        Ok(())
    }

    pub fn toggle(&mut self) -> bool {
        self.press(if self.queue.paused {
            Button::GoOn
        } else {
            Button::Pause
        })
    }

    pub fn paused(&self) -> bool {
        self.queue.paused
    }

    pub fn press(&mut self, button: Button) -> bool {
        let changed = match button {
            Button::Pause => self.queue.pause(Instant::now()),
            Button::GoOn => self.queue.unpause(),
            Button::Stop => self.queue.stop(),
        };
        self.keep_held();
        changed
    }

    pub fn hold(&mut self, dictating: bool) {
        self.dictating = dictating;
        self.keep_held();
    }

    fn keep_held(&self) {
        self.held
            .store(self.dictating || self.queue.paused, Ordering::Release);
    }

    #[must_use]
    pub fn speaking(&mut self, number: u64, text: Snippet) -> bool {
        self.queue.speaking(number, text)
    }

    #[must_use]
    pub fn ended(&mut self, number: u64, ended: Result<(), String>) -> Option<String> {
        let reading = self.queue.ended(number);
        let refused = self.go_on();
        ended.err().filter(|_| reading).or(refused)
    }

    #[must_use]
    pub fn fetch_went(&mut self, fetched: Fetched) -> Option<String> {
        match fetched {
            Fetched::Got(got) => {
                if let VoiceModel::Fetching(fetching) = &mut self.model {
                    fetching.got = got;
                }
                None
            }
            Fetched::Ended(ended) => match ended {
                Ok(()) => {
                    self.model = VoiceModel::Fetched;
                    self.go_on()
                }
                Err(why) => {
                    self.model = VoiceModel::Unfetched;
                    let _ = self.press(Button::Stop);
                    Some(format!("the voice did not come: {why}"))
                }
            },
        }
    }

    #[must_use]
    fn go_on(&mut self) -> Option<String> {
        let refused = self.read_next();
        self.keep_held();
        refused
    }

    #[must_use]
    fn read_next(&mut self) -> Option<String> {
        if self.queue.now.is_some() || !self.queue.waits() {
            return None;
        }
        let voiced = self.voiced;
        if matches!(self.model, VoiceModel::Unfetched) && voice::fetched() {
            self.model = VoiceModel::Fetched;
        }
        match self.model {
            VoiceModel::Unfetched => match voice::fetch(voiced, &self.events) {
                Ok(asking) => {
                    self.model = VoiceModel::Fetching(Fetching {
                        _asking: asking,
                        got: 0,
                    });
                    return None;
                }
                Err(busy) => {
                    let _ = self.press(Button::Stop);
                    return Some(format!("the voice did not come: {busy}"));
                }
            },
            VoiceModel::Fetching(_) => return None,
            VoiceModel::Fetched => {}
        }
        let Next { spoken, whose } = self.queue.next(Instant::now())?;
        let held = &self.held;
        let echo = &self.echo;
        let voice = self
            .voice
            .get_or_insert_with(|| Voice::start(voiced, Arc::clone(held), echo.clone()));
        self.queue.numbered += 1;
        let number = self.queue.numbered;
        let text = Snippet::new(&spoken);
        let reading = voice.read(number, spoken, self.speed.clone(), &self.events);
        self.queue.now = Some(Now {
            number,
            whose,
            text,
            _reading: reading,
        });
        None
    }

    #[cfg(all(test, feature = "voice"))]
    pub fn test_reading(&mut self) -> crate::voiced::Quiet {
        let (reading, quiet) = Reading::new(Arc::clone(&self.held));
        let whose = Whose::Selection;
        self.queue.now = Some(Now {
            number: 1,
            whose,
            text: None,
            _reading: reading,
        });
        quiet
    }

    pub fn active(&self) -> bool {
        self.queue.busy()
    }

    pub fn shown(&self) -> Option<Shown> {
        let paused = self.queue.paused;
        if let Some(Now { whose, text, .. }) = &self.queue.now {
            return Some(Shown::Reading {
                whose: whose.clone(),
                text: text
                    .as_ref()
                    .map_or_else(String::new, |snippet| snippet.0.clone()),
                speed: self.speed.current(),
                paused,
            });
        }
        if let VoiceModel::Fetching(fetching) = &self.model
            && self.queue.waits()
        {
            return Some(Shown::Fetching {
                got: fetching.got,
                paused,
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::time::Duration;

    use luned::Destination;
    use luned::api::Say;
    use ratatui::layout::Position;

    use super::*;
    use crate::sidebar::COLUMNS;
    use crate::voiced::Quiet;

    const PID: u32 = 7;

    fn at(seconds: u64) -> Instant {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        *START + Duration::from_secs(seconds)
    }

    fn far() -> Machine {
        let far: Destination = "far".parse().unwrap();
        Machine::Remote(far)
    }

    fn saying(number: u64, does: Does) -> Saying {
        Saying {
            pid: PID,
            number,
            say: Some(Say { does: Some(does) }),
        }
    }

    fn utterance(text: &str) -> Utterance {
        Utterance {
            text: text.to_owned(),
        }
    }

    fn in_turn(number: u64, text: &str) -> Saying {
        saying(number, Does::InTurn(utterance(text)))
    }

    fn here(sayings: Vec<Saying>) -> Vec<(Machine, Option<Vec<Saying>>)> {
        vec![(Machine::Local, Some(sayings))]
    }

    fn hearing() -> Queue {
        let mut queue = Queue::default();
        let quiet = vec![
            (Machine::Local, Some(Vec::new())),
            (far(), Some(Vec::new())),
        ];
        queue.hear(quiet, true, at(0));
        queue
    }

    fn spoken(queue: &mut Queue, now: Instant) -> Vec<String> {
        std::iter::from_fn(|| queue.next(now))
            .map(|next| next.spoken)
            .collect()
    }

    fn reading(queue: &mut Queue, number: u64) -> Quiet {
        let (reading, quiet) = Reading::new(Arc::default());
        let whose = Whose::Selection;
        queue.now = Some(Now {
            number,
            whose,
            text: None,
            _reading: reading,
        });
        quiet
    }

    #[test]
    fn what_a_machine_said_before_its_first_answer_says_nothing() {
        let mut queue = Queue::default();
        queue.hear(here(vec![in_turn(1, "before")]), true, at(0));
        assert!(!queue.busy());
        queue.hear(
            here(vec![in_turn(1, "before"), in_turn(2, "after")]),
            true,
            at(1),
        );
        assert_eq!(spoken(&mut queue, at(1)), ["after"]);
    }

    #[test]
    fn what_was_heard_is_read_once() {
        let mut queue = hearing();
        let one = in_turn(1, "one");
        queue.hear(here(vec![one.clone()]), true, at(1));
        queue.hear(here(vec![one.clone(), in_turn(2, "two")]), true, at(2));
        queue.hear(here(vec![one, in_turn(2, "two")]), true, at(3));
        assert_eq!(spoken(&mut queue, at(3)), ["one", "two"]);
    }

    #[test]
    fn a_daemon_started_again_counts_afresh_and_is_heard() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(5, "old")]), true, at(1));
        let again = Saying {
            pid: PID + 1,
            ..in_turn(1, "new")
        };
        queue.hear(here(vec![again]), true, at(2));
        assert_eq!(spoken(&mut queue, at(2)), ["old", "new"]);
    }

    #[test]
    fn a_machine_away_keeps_its_place_and_one_forgotten_begins_again() {
        let mut queue = hearing();
        let far_said = |sayings| vec![(Machine::Local, Some(Vec::new())), (far(), sayings)];
        queue.hear(far_said(None), true, at(1));
        queue.hear(far_said(Some(vec![in_turn(1, "while away")])), true, at(2));
        assert_eq!(spoken(&mut queue, at(2)), ["while away"]);
        queue.hear(here(Vec::new()), true, at(3));
        queue.hear(
            far_said(Some(vec![in_turn(2, "gone a while")])),
            true,
            at(4),
        );
        assert!(!queue.busy());
    }

    #[test]
    fn a_lune_that_does_not_read_leaves_behind_what_it_heard() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(1, "for the other")]), false, at(1));
        assert!(!queue.busy());
        let both = vec![in_turn(1, "for the other"), in_turn(2, "for this")];
        queue.hear(here(both), true, at(2));
        assert_eq!(spoken(&mut queue, at(2)), ["for this"]);
    }

    #[test]
    fn past_the_most_that_wait_the_oldest_goes() {
        let mut queue = hearing();
        let many = (1..=WAITING as u64 + 2)
            .map(|n| in_turn(n, &n.to_string()))
            .collect();
        queue.hear(here(many), true, at(1));
        let read = spoken(&mut queue, at(1));
        assert_eq!(read.len(), WAITING);
        assert_eq!(read[0], "3");
    }

    #[test]
    fn now_goes_first_and_cuts_off_what_plays() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(1, "next")]), true, at(1));
        let quiet = reading(&mut queue, 1);
        let now = saying(2, Does::Now(utterance("first")));
        queue.hear(here(vec![now]), true, at(2));
        assert!(quiet.cut.load(Ordering::Relaxed));
        assert_eq!(spoken(&mut queue, at(2)), ["first", "next"]);
    }

    #[test]
    fn past_the_most_that_wait_what_goes_first_stays() {
        let mut queue = hearing();
        let mut said = vec![saying(1, Does::Now(utterance("first")))];
        said.extend((2..=WAITING as u64 + 2).map(|n| in_turn(n, &n.to_string())));
        queue.hear(here(said), true, at(1));
        let read = spoken(&mut queue, at(1));
        assert_eq!(read.len(), WAITING + 1);
        assert_eq!(read[0], "first");
        assert_eq!(read[1], "3");
    }

    #[test]
    fn what_goes_first_takes_the_place_of_one_that_has_not_begun() {
        let mut queue = hearing();
        let said = vec![
            in_turn(1, "next"),
            saying(2, Does::Now(utterance("cut off"))),
            saying(3, Does::Now(utterance("first"))),
        ];
        queue.hear(here(said), true, at(1));
        assert_eq!(spoken(&mut queue, at(1)), ["first", "next"]);
    }

    #[test]
    fn stop_lets_go_of_what_was_to_go_first_too() {
        let mut queue = hearing();
        let said = vec![
            saying(1, Does::Now(utterance("first"))),
            saying(2, Does::Stop(())),
        ];
        queue.hear(here(said), true, at(1));
        assert!(!queue.busy());
    }

    #[test]
    fn what_was_to_go_first_goes_once_it_has_waited_too_long() {
        let mut queue = hearing();
        queue.hear(
            here(vec![saying(1, Does::Now(utterance("early")))]),
            true,
            at(1),
        );
        queue.hear(here(vec![in_turn(2, "late")]), true, at(1) + STALE);
        assert_eq!(
            queue.next(at(2) + STALE).map(|next| next.spoken).as_deref(),
            Some("late")
        );
    }

    #[test]
    fn stop_stops_and_clears_in_the_order_said() {
        let mut queue = hearing();
        let quiet = reading(&mut queue, 1);
        let said = vec![
            in_turn(1, "gone"),
            saying(2, Does::Stop(())),
            in_turn(3, "after the stop"),
        ];
        queue.hear(here(said), true, at(1));
        assert!(quiet.cut.load(Ordering::Relaxed));
        assert_eq!(spoken(&mut queue, at(1)), ["after the stop"]);
    }

    #[test]
    fn what_has_waited_too_long_is_not_read() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(1, "early")]), true, at(1));
        queue.hear(here(vec![in_turn(2, "late")]), true, at(1) + STALE);
        let next = queue.next(at(2) + STALE).unwrap();
        assert_eq!(next.spoken, "late");
        assert_eq!(queue.next(at(2) + STALE), None);
    }

    #[test]
    fn what_waits_for_exactly_stale_is_read_and_one_nanosecond_past_is_dropped() {
        let mut fresh = hearing();
        fresh.hear(here(vec![in_turn(1, "in time")]), true, at(1));
        assert_eq!(
            fresh.next(at(1) + STALE).map(|next| next.spoken).as_deref(),
            Some("in time")
        );

        let mut old = hearing();
        old.hear(here(vec![in_turn(1, "too late")]), true, at(1));
        assert_eq!(old.next(at(1) + STALE + Duration::from_nanos(1)), None);
    }

    #[test]
    #[should_panic(expected = "steady clock does not move backwards")]
    fn checking_staleness_before_an_utterance_arrived_panics() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(1, "later")]), true, at(2));
        let _ = queue.next(at(1));
    }

    #[test]
    fn only_what_is_being_read_ending_moves_on() {
        let mut queue = hearing();
        drop(reading(&mut queue, 2));
        assert!(!queue.ended(1), "stopped before it ended");
        assert!(queue.busy());
        assert!(queue.ended(2));
        assert!(!queue.busy());
    }

    #[cfg(feature = "voice")]
    fn voiced() -> Voiced {
        crate::voiced::VOICE.expect("voice feature is enabled")
    }

    #[cfg(feature = "voice")]
    fn aloud_reading() -> (Aloud, Quiet) {
        let mut aloud = Aloud::new(voiced(), Echo::default(), crate::host::events().0);
        let quiet = aloud.test_reading();
        (aloud, quiet)
    }

    #[cfg(feature = "voice")]
    #[test]
    fn the_key_pauses_what_plays_and_has_it_go_on() {
        let (mut aloud, quiet) = aloud_reading();
        aloud.key(Some("selected")).expect("it pauses");
        assert!(quiet.held.load(Ordering::Relaxed));
        assert!(matches!(
            aloud.shown(),
            Some(Shown::Reading { paused: true, .. })
        ));
        aloud.key(Some("selected")).expect("it goes on");
        assert!(!quiet.held.load(Ordering::Relaxed));
        assert!(matches!(
            aloud.shown(),
            Some(Shown::Reading { paused: false, .. })
        ));
        assert!(!quiet.cut.load(Ordering::Relaxed));
        assert!(!aloud.queue.waits());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_pause_and_dictating_each_hold_what_plays_until_both_are_over() {
        let (mut aloud, quiet) = aloud_reading();
        let held = || quiet.held.load(Ordering::Relaxed);
        aloud.press(Button::Pause);
        aloud.hold(true);
        aloud.hold(false);
        assert!(held(), "it is still paused");
        aloud.hold(true);
        aloud.press(Button::GoOn);
        assert!(held(), "you still dictate");
        aloud.hold(false);
        assert!(!held());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn stopping_a_paused_reading_cuts_it_and_only_new_text_can_follow() {
        let (mut aloud, quiet) = aloud_reading();
        aloud.queue.hear(here(Vec::new()), true, at(0));
        aloud.toggle();
        aloud
            .queue
            .hear(here(vec![in_turn(1, "waiting")]), true, at(1));
        assert!(aloud.queue.waits());
        assert!(quiet.held.load(Ordering::Relaxed));
        aloud.press(Button::Stop);
        assert!(quiet.cut.load(Ordering::Relaxed));
        assert!(!aloud.paused());
        assert!(!aloud.queue.busy());
        aloud.toggle();
        aloud.queue.hear(here(vec![in_turn(2, "new")]), true, at(2));
        assert!(!aloud.paused());
        assert_eq!(spoken(&mut aloud.queue, at(2)), ["new"]);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_pause_ends_with_what_it_paused() {
        let ended: [fn(&mut Aloud); 3] = [
            |aloud| {
                let _ = aloud.press(Button::Stop);
            },
            |aloud| drop(aloud.ended(1, Ok(()))),
            |aloud| {
                let _ = aloud.hear(here(Vec::new()), true);
                let _ = aloud.hear(here(vec![saying(1, Does::Stop(()))]), true);
            },
        ];
        for ends in ended {
            let (mut aloud, quiet) = aloud_reading();
            aloud.press(Button::Pause);
            ends(&mut aloud);
            assert!(!quiet.held.load(Ordering::Relaxed));
            assert_eq!(aloud.shown(), None);
            assert!(!aloud.queue.busy());
            assert!(!aloud.queue.paused);
        }
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_button_with_nothing_left_to_do_does_nothing() {
        let mut aloud = Aloud::new(voiced(), Echo::default(), crate::host::events().0);
        assert!(!aloud.toggle());
        for button in [Button::Pause, Button::GoOn, Button::Stop] {
            assert!(!aloud.press(button));
            assert!(!aloud.queue.paused);
            assert!(!aloud.queue.busy());
        }
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_button_drawn_before_a_change_does_what_it_shows_or_nothing() {
        let (mut aloud, quiet) = aloud_reading();
        assert!(!aloud.press(Button::GoOn));
        assert!(!quiet.held.load(Ordering::Relaxed), "what plays plays on");
        assert!(aloud.press(Button::Pause));
        assert!(!aloud.press(Button::Pause));
        assert!(
            quiet.held.load(Ordering::Relaxed),
            "what is paused stays paused"
        );
        assert!(aloud.press(Button::GoOn));
        assert!(aloud.press(Button::Stop));
        assert!(!aloud.press(Button::Stop));
    }

    #[test]
    fn what_is_said_after_a_stop_is_not_paused() {
        let mut queue = hearing();
        drop(reading(&mut queue, 1));
        queue.pause(at(1));
        let said = vec![saying(1, Does::Stop(())), in_turn(2, "after the stop")];
        queue.hear(here(said), true, at(2));
        assert!(!queue.paused);
        assert_eq!(spoken(&mut queue, at(2)), ["after the stop"]);
    }

    #[test]
    fn what_goes_first_does_not_end_a_pause() {
        let mut queue = hearing();
        let quiet = reading(&mut queue, 1);
        queue.pause(at(1));
        queue.hear(
            here(vec![saying(1, Does::Now(utterance("first")))]),
            true,
            at(2),
        );
        assert!(quiet.cut.load(Ordering::Relaxed));
        assert!(queue.paused);
        assert_eq!(spoken(&mut queue, at(2)), ["first"]);
    }

    #[test]
    fn what_waited_through_a_pause_is_all_read_however_long_it_takes() {
        let mut queue = hearing();
        drop(reading(&mut queue, 1));
        queue.pause(at(1));
        queue.hear(
            here(vec![saying(1, Does::Now(utterance("first")))]),
            true,
            at(1),
        );
        let last = WAITING as u64 + 1;
        let rest = (2..=last).map(|n| in_turn(n, &n.to_string())).collect();
        queue.hear(here(rest), true, at(2));
        queue.unpause();
        let mut clock = at(3) + STALE * 5;
        let read: Vec<String> = std::iter::from_fn(|| {
            clock += STALE * 2;
            queue.next(clock)
        })
        .map(|next| next.spoken)
        .collect();
        assert_eq!(read.len(), WAITING + 1);
        assert_eq!(read[0], "first");
        assert_eq!(read[WAITING], last.to_string());
    }

    #[test]
    fn what_comes_behind_what_waited_through_a_pause_is_read_too() {
        let mut queue = hearing();
        drop(reading(&mut queue, 1));
        queue.hear(here(vec![in_turn(1, "waited")]), true, at(1));
        queue.pause(at(1));
        queue.unpause();
        queue.hear(here(vec![in_turn(2, "behind")]), true, at(2));
        let late = at(2) + STALE * 5;
        assert_eq!(
            queue.next(late).map(|next| next.spoken).as_deref(),
            Some("waited")
        );
        assert_eq!(
            queue.next(late).map(|next| next.spoken).as_deref(),
            Some("behind")
        );
        queue.hear(here(vec![in_turn(3, "after")]), true, at(3));
        assert_eq!(queue.next(late), None, "it waited on nothing of yours");
    }

    #[test]
    fn a_pause_does_not_bring_back_what_had_waited_too_long() {
        let mut queue = hearing();
        let early = vec![
            saying(1, Does::Now(utterance("first"))),
            in_turn(2, "early"),
        ];
        queue.hear(here(early), true, at(1));
        queue.hear(here(vec![in_turn(3, "late")]), true, at(1) + STALE);
        drop(reading(&mut queue, 1));
        queue.pause(at(2) + STALE);
        queue.unpause();
        let later = at(3) + STALE * 5;
        assert_eq!(
            queue.next(later).map(|next| next.spoken).as_deref(),
            Some("late")
        );
        assert_eq!(queue.next(later), None);
    }

    #[test]
    fn a_pause_of_only_what_had_waited_too_long_is_none() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(1, "early")]), true, at(1));
        queue.pause(at(2) + STALE);
        assert!(!queue.paused);
        assert!(!queue.busy());
    }

    #[test]
    fn pausing_what_is_paused_lets_go_of_nothing() {
        let mut queue = hearing();
        drop(reading(&mut queue, 1));
        queue.hear(here(vec![in_turn(1, "rest")]), true, at(1));
        queue.pause(at(1));
        queue.pause(at(2) + STALE * 5);
        assert!(queue.paused);
        assert_eq!(queue.in_turn.len(), 1);
    }

    #[test]
    fn nothing_goes_stale_during_a_pause() {
        let mut queue = hearing();
        drop(reading(&mut queue, 1));
        queue.hear(here(vec![in_turn(1, "rest")]), true, at(1));
        queue.pause(at(1));
        assert!(queue.ended(1));
        assert!(queue.paused, "what waits is what you paused too");
        assert_eq!(
            queue
                .next(at(2) + STALE * 5)
                .map(|next| next.spoken)
                .as_deref(),
            Some("rest")
        );
    }

    #[test]
    fn going_on_with_nothing_paused_gives_what_waits_no_more_time() {
        let mut queue = hearing();
        queue.hear(here(vec![in_turn(1, "early")]), true, at(1));
        queue.unpause();
        assert_eq!(queue.next(at(2) + STALE), None);
    }

    #[test]
    fn a_click_hits_the_icon_it_is_on_at_any_width_and_of_any_text() {
        let texts = [
            "the tests pass",
            "\u{1b}[31mFAIL\u{1b}[0m",
            "a\u{7}b\u{7}c",
            "\u{1b}\u{1b}\u{1b}x",
            "\u{85}\u{9b}x",
            "日本語のテキストです",
            "لا لا لا لا",
            "",
        ];
        for text in texts {
            for width in 0..=48 {
                for (paused, toggle) in [(false, Button::Pause), (true, Button::GoOn)] {
                    let (whose, text) = (Whose::Selection, one_line(text, SHOWN_CHARS));
                    let (line, spots) = Shown::Reading {
                        whose,
                        text,
                        speed: Percent::parse("125").unwrap(),
                        paused,
                    }
                    .line(width.into());
                    let area = Rect::new(0, 0, width, 1);
                    let mut buffer = Buffer::empty(area);
                    buffer.set_line(0, 0, &line, width);
                    let spots = spots.placed(area);
                    for button in [toggle, Button::Stop] {
                        let icon = (0..width).find(|x| buffer[(*x, 0)].symbol() == button.icon());
                        let hit = |x| spots.at(Position::new(x, 0)) == Some(&button);
                        let spot = (0..width).any(hit);
                        assert_eq!(icon.is_some(), spot, "{button:?} in {width} of {line:?}");
                        if let Some(icon) = icon {
                            assert!(hit(icon), "{button:?} at {icon} in {width} of {line:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn what_is_not_drawn_does_not_push_the_buttons_along() {
        for text in ["\u{1b}[31mFAIL\u{1b}[0m", "a\u{7}b\u{7}c"] {
            let (whose, text) = (Whose::Selection, text.to_owned());
            let (line, spots) = Shown::Reading {
                whose,
                text,
                speed: Percent::NORMAL,
                paused: false,
            }
            .line(31);
            let area = Rect::new(0, 0, 31, 1);
            let mut buffer = Buffer::empty(area);
            buffer.set_line(0, 0, &line, 31);
            assert_eq!(buffer[(29, 0)].symbol(), STOP);
            assert_eq!(
                spots.placed(area).at(Position::new(29, 0)),
                Some(&Button::Stop)
            );
        }
    }

    #[test]
    fn the_fetch_says_how_far_it_got_at_the_width_the_sidebar_starts_at() {
        let shown = Shown::Fetching {
            got: 12_000_000,
            paused: false,
        };
        let (line, _) = shown.line(usize::from(COLUMNS) - 1);
        let said: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        let far = format!("12 of {} MB", voice::BYTES / 1_000_000);
        assert!(said.contains(&far), "{said}");
    }

    #[test]
    fn alt_shift_u_stops_as_either_kind_of_terminal_says_it() {
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        assert!(stops((KeyCode::Char('u'), both)));
        assert!(stops((KeyCode::Char('U'), both)));
        assert!(!stops(KEY));
        assert!(!stops((KeyCode::Char('U'), KeyModifiers::SHIFT)));
        assert!(!stops((KeyCode::Char('i'), both)));
    }

    #[test]
    fn a_view_s_frames_and_marks_are_not_read() {
        let selected = "⏺ The fix is in. The daemon keeps what\n  was said.\n\n  ⎿  ok\n";
        assert_eq!(
            plain(selected),
            "The fix is in. The daemon keeps what was said. ok"
        );
        assert_eq!(
            plain("✳ Thinking… (esc to interrupt)"),
            "Thinking… (esc to interrupt)"
        );
        assert_eq!(plain("\u{f057e} ● a"), "a");
        assert_eq!(plain("──────\n│ │\n"), "");
    }

    #[test]
    fn a_paragraph_or_a_row_of_a_box_ends_a_sentence() {
        assert_eq!(plain("Summary\n\nIt works"), "Summary. It works");
        assert_eq!(plain("Asked:\n\nIt works"), "Asked: It works");
        let table = "┌──────┬─────┐\n│ name │ age │\n├──────┼─────┤\n│ a    │ 2   │\n└─────┘";
        assert_eq!(plain(table), "name age. a 2.");
    }

    #[test]
    fn a_brief_is_read_a_sentence_a_line_without_its_marks() {
        let brief = "You have 3 sessions open:\n\
                     - cipher: an agent is waiting for CI to finish\n\
                     * **lune**: the `sidebar` folds; it waits for your review\n\n\
                     ## Next\n\
                     • dotfiles on nixos: no agents\n";
        assert_eq!(
            sentences(brief),
            "You have 3 sessions open: cipher: an agent is waiting for CI to finish. lune: the \
             sidebar folds; it waits for your review. Next. dotfiles on nixos: no agents."
        );
        assert_eq!(sentences("──────\n\n- \n"), "");
        assert_eq!(
            sentences("#255 is merged\n- the glob `*.rs` stays\n"),
            "#255 is merged. the glob *.rs stays."
        );
    }

    #[test]
    fn talk_s_brief_is_heard_in_its_three_parts_without_links_or_long_ids() {
        let brief = "## Done\n\
                     - [#1154](https://github.com/o/lune/pull/1183) merged as f3ba9a55.\n\
                     - Filed #1190: https://github.com/o/lune/issues/1190\n\n\
                     ## Needs you\n\
                     1. **elo #159** is paused: run `gh auth refresh -s workflow` \
                     (flow 0c5a2f3b-1d2e-4f00-9a8b-7c6d5e4f3a21).\n\n\
                     ## Next\n\
                     - Start #1176 on agy, 40% of its quota left <https://x.y/z>.\n\
                     - See /home/u/.local/state/lune/flows-run/1176.log\n";
        assert_eq!(
            heard(brief, 4096),
            "Done. #1154 merged as. Filed #1190: Needs you. 1. elo #159 is paused: run gh auth \
             refresh -s workflow. Next. Start #1176 on agy, 40% of its quota left. See."
        );
        assert_eq!(heard("https://x.y/z\n- (f3ba9a55)\n", 4096), "");
        assert_eq!(
            heard(
                "Issue 1175 on 2026-12-13, branch issue-1175, [the PR](u).",
                4096
            ),
            "Issue 1175 on 2026-12-13, branch issue-1175, the PR."
        );
        assert_eq!(
            heard("[x] done, [y](http://y) too", 4096),
            "[x] done, y too."
        );
        assert_eq!(
            heard(
                "Edit crates/lune/src/talk.rs (see ~/.config/lune) and/or lorenzolfm/lune.",
                4096
            ),
            "Edit and/or lorenzolfm/lune."
        );
    }

    #[test]
    fn repeated_brackets_and_parentheses_preserve_only_the_spoken_parts() {
        let brackets = "[".repeat(32_768);
        assert_eq!(
            unlinked(&format!("{brackets}[label](url)")),
            format!("{brackets}label")
        );
        assert_eq!(
            unlinked("[x] stray](text) [keep](url) [unfinished](target"),
            "[x] stray](text) keep [unfinished](target"
        );
        assert_eq!(
            heard("Done (outer (inner f3ba9a55) f3ba9a55).", 100),
            "Done."
        );
        assert_eq!(
            heard("Keep (this) and (that) f3ba9a55).", 100),
            "Keep (this) and (that)."
        );
    }

    #[test]
    fn a_scheme_s_mark_alone_is_left_out_too() {
        assert_eq!(
            heard("The `://` part, (://) or **:**//, ends.", 4096),
            "The part, or, ends."
        );
    }

    #[test]
    fn what_is_heard_ends_on_a_sentence_within_its_bytes() {
        let long = "One sentence here. Another one there. A third.";
        assert_eq!(heard(long, 40), "One sentence here. Another one there.");
        assert_eq!(heard(long, 10), "One senten");
        assert_eq!(heard("ééé", 3), "é");
    }

    #[test]
    fn a_long_answer_is_heard_up_to_a_sentence_and_the_rest_is_left_on_screen() {
        let short = "## Done\n- [#1154](https://x.y/1183) merged.\n";
        assert_eq!(heard_first(short, 64), heard(short, 64));
        let long = "One sentence here. Another one there. A third one.";
        assert_eq!(
            heard_first(long, long.len() - 1),
            format!("One sentence here. {REST_ON_SCREEN}")
        );
        assert_eq!(heard_first(long, long.len()), long);
        let unbroken = "words without an end ".repeat(4);
        assert_eq!(
            heard_first(&unbroken, 48),
            format!("words without an end. {REST_ON_SCREEN}"),
            "a sentence too long to fit is cut between words"
        );
        assert_eq!(
            heard_first(&"x".repeat(80), 30),
            REST_ON_SCREEN,
            "a first word too long to fit leaves only the pointer"
        );
        let dotted = "It took 1.5 hours to read lune.log and more after that, then a good while longer than we thought.";
        assert_eq!(
            heard_first(dotted, 79),
            format!("It took 1.5 hours to read lune.log and more after that. {REST_ON_SCREEN}"),
            "a dot inside a word ends no sentence, and a comma before the cut gives way to a stop"
        );
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_brief_waits_its_turn_behind_what_plays_and_pauses_nothing() {
        let (mut aloud, quiet) = aloud_reading();
        assert_eq!(aloud.brief("- lune: done"), Ok(()));
        assert!(!quiet.held.load(Ordering::Relaxed));
        assert!(!quiet.cut.load(Ordering::Relaxed));
        assert!(!aloud.queue.paused);
        let next = aloud.queue.next(Instant::now()).expect("the brief waits");
        assert_eq!(next.whose, Whose::Brief);
        assert_eq!(next.spoken, "lune: done.");
        assert_eq!(aloud.brief("──"), Err(Unread::Nothing(NothingToRead)));
        assert!(
            !aloud.queue.waits(),
            "a brief with nothing to say waits for nothing"
        );
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_brief_asked_while_reading_is_paused_goes_on_and_plays_after_it() {
        let (mut aloud, quiet) = aloud_reading();
        aloud.press(Button::Pause);
        assert!(quiet.held.load(Ordering::Relaxed));
        assert_eq!(aloud.brief("- lune: done"), Ok(()));
        assert!(!aloud.queue.paused, "the brief isn't left behind a pause");
        assert!(!quiet.held.load(Ordering::Relaxed));
        assert!(
            !quiet.cut.load(Ordering::Relaxed),
            "what was paused goes on"
        );
        let next = aloud.queue.next(Instant::now()).expect("the brief waits");
        assert_eq!(next.whose, Whose::Brief);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn an_ask_answer_waits_its_turn_with_markdown_cleaned_and_rejects_empty() {
        let (mut aloud, quiet) = aloud_reading();
        assert_eq!(aloud.ask("- answer: **ready**"), Ok(()));
        assert!(!quiet.held.load(Ordering::Relaxed));
        assert!(!quiet.cut.load(Ordering::Relaxed));
        assert!(!aloud.queue.paused);
        let next = aloud.queue.next(Instant::now()).expect("the answer waits");
        assert_eq!(next.whose, Whose::Ask);
        assert_eq!(next.spoken, "answer: ready.");
        assert_eq!(aloud.ask("──"), Err(Unread::Nothing(NothingToRead)));
        assert!(
            !aloud.queue.waits(),
            "an ask answer with nothing to say waits for nothing"
        );
    }

    #[test]
    fn what_is_being_read_has_a_line_of_whose_it_is_and_what_it_says() {
        let line = |whose| {
            let text = "the tests pass".to_owned();
            let line = Shown::Reading {
                whose,
                text,
                speed: Percent::NORMAL,
                paused: false,
            }
            .said(40);
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(
            line(Whose::Selection),
            format!("{MARK} selection · the tests pass")
        );
        assert_eq!(
            line(Whose::Said { on: far() }),
            format!("{MARK} far · the tests pass")
        );
        assert_eq!(line(Whose::Brief), format!("{MARK} brief · the tests pass"));
        assert_eq!(line(Whose::Ask), format!("{MARK} ask · the tests pass"));
        assert_eq!(
            line(Whose::Agent(AgentName::of("claude"))),
            format!("{MARK} claude · the tests pass")
        );
    }

    #[test]
    fn agent_name_normalizes_whitespace_control_chars_and_empty_input() {
        assert_eq!(AgentName::of("  claude · fix  ").as_str(), "claude · fix");
        assert_eq!(AgentName::of("foo\nbar\t\x1b[31m").as_str(), "foo bar [31m");
        assert_eq!(AgentName::of(" \n\t ").as_str(), "agent");
        assert_eq!(
            AgentName::of(&"a".repeat(SHOWN_CHARS + 20))
                .as_str()
                .chars()
                .count(),
            SHOWN_CHARS
        );
    }

    #[test]
    fn fenced_code_blocks_are_skipped_by_heard() {
        let reply = "Fixed the issue:\n\
                     ```rust\n\
                     fn main() { println!(\"debug\"); }\n\
                     ```\n\
                     All tests pass.\n\
                     ~~~\n\
                     echo skipped\n\
                     ~~~\n\
                     ````markdown\n\
                     ```rust\n\
                     nested\n\
                     ```\n\
                     ````\n\
                     Inline ```code``` stays.";
        assert_eq!(
            heard(reply, 4096),
            "Fixed the issue: All tests pass. Inline code stays."
        );
        assert_eq!(heard("```rust\nlet x = 1;\n```\n", 4096), "");
    }

    #[cfg(feature = "voice")]
    #[test]
    fn an_agent_reply_waits_with_its_name_and_empty_name_falls_back() {
        let (mut aloud, _quiet) = aloud_reading();
        assert_eq!(
            aloud.agent("claude", "All checks passed.", AgentRead::Queue),
            Ok(())
        );
        let next = aloud.queue.next(Instant::now()).expect("agent waits");
        assert_eq!(next.whose, Whose::Agent(AgentName::of("claude")));
        assert_eq!(next.spoken, "All checks passed.");
        assert_eq!(aloud.agent("   ", "Done.", AgentRead::Queue), Ok(()));
        let next = aloud.queue.next(Instant::now()).expect("fallback waits");
        assert_eq!(next.whose, Whose::Agent(AgentName::of("agent")));
        assert_eq!(next.spoken, "Done.");
    }

    #[cfg(feature = "voice")]
    #[test]
    fn agent_or_toggle_pauses_active_speech_instead_of_queueing() {
        let (mut aloud, quiet) = aloud_reading();
        assert!(!aloud.paused());
        assert_eq!(
            aloud.agent("claude", "Should not queue.", AgentRead::OrToggle),
            Ok(())
        );
        assert!(aloud.paused());
        assert!(quiet.held.load(Ordering::Relaxed));
        assert!(!aloud.queue.waits());
    }

    #[test]
    fn reading_line_shows_speed_and_truncates_snippet_before_speed_or_buttons() {
        let speed = Percent::parse("125").unwrap();
        let shown = Shown::Reading {
            whose: Whose::Selection,
            text: "a long sentence that should truncate before the speed badge".to_owned(),
            speed,
            paused: false,
        };
        for width in [20u16, 28, 40] {
            let (line, spots) = shown.line(usize::from(width));
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            buffer.set_line(0, 0, &line, width);
            let row: String = (0..width).map(|x| buffer[(x, 0)].symbol()).collect();
            assert!(row.contains("1.25x"), "width {width}: {row:?}");
            let placed = spots.placed(area);
            let pause_x = (0..width)
                .find(|x| buffer[(*x, 0)].symbol() == PAUSE)
                .expect("pause icon drawn");
            let stop_x = (0..width)
                .find(|x| buffer[(*x, 0)].symbol() == STOP)
                .expect("stop icon drawn");
            assert_eq!(placed.at(Position::new(pause_x, 0)), Some(&Button::Pause));
            assert_eq!(placed.at(Position::new(stop_x, 0)), Some(&Button::Stop));
        }
    }

    #[cfg(feature = "voice")]
    #[test]
    fn written_readings_strip_fences_links_urls_paths_and_hex_ids() {
        let written = "## Summary\n\
                       - Fixed [issue #1034](https://github.com/lorenzolfm/lune/issues/1034) in \
                       crates/lune/src/aloud.rs as f3ba9a55.\n\
                       - See https://example.com/logs for details.\n\
                       ```rust\n\
                       fn ignored() {}\n\
                       ```\n\
                       Ready to ship.\n";
        let expected = "Summary. Fixed issue #1034 in as. See for details. Ready to ship.";

        let (mut aloud, _quiet) = aloud_reading();
        assert_eq!(aloud.brief(written), Ok(()));
        let next = aloud.queue.next(Instant::now()).expect("brief waits");
        assert_eq!(next.whose, Whose::Brief);
        assert_eq!(next.spoken, expected);

        assert_eq!(aloud.ask(written), Ok(()));
        let next = aloud.queue.next(Instant::now()).expect("ask waits");
        assert_eq!(next.whose, Whose::Ask);
        assert_eq!(next.spoken, expected);

        assert_eq!(aloud.agent("claude", written, AgentRead::Queue), Ok(()));
        let next = aloud.queue.next(Instant::now()).expect("agent waits");
        assert_eq!(next.whose, Whose::Agent(AgentName::of("claude")));
        assert_eq!(next.spoken, expected);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_written_answer_keeps_speaking_past_the_talk_limit() {
        let (mut aloud, _quiet) = aloud_reading();
        let answer = "Read the whole answer. ".repeat(64);
        assert!(answer.len() > crate::talk::HEARD_BYTES_MAX);
        assert_eq!(aloud.ask(&answer), Ok(()));
        let next = aloud.queue.next(Instant::now()).expect("ask waits");
        assert_eq!(next.spoken, answer.trim_end());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn unsayable_brief_or_ask_returns_nothing_without_queueing_or_unpausing() {
        let unsayable = [
            "```rust\nlet x = 1;\n```\n",
            "https://github.com/lorenzolfm/lune/issues/1034",
            "crates/lune/src/aloud.rs f3ba9a55",
        ];
        for input in unsayable {
            let (mut aloud, quiet) = aloud_reading();
            aloud.press(Button::Pause);
            assert!(aloud.paused());
            assert!(quiet.held.load(Ordering::Relaxed));

            assert_eq!(aloud.brief(input), Err(Unread::Nothing(NothingToRead)));
            assert!(aloud.paused());
            assert!(quiet.held.load(Ordering::Relaxed));
            assert!(!aloud.queue.waits());

            assert_eq!(aloud.ask(input), Err(Unread::Nothing(NothingToRead)));
            assert!(aloud.paused());
            assert!(quiet.held.load(Ordering::Relaxed));
            assert!(!aloud.queue.waits());
        }
    }

    #[test]
    fn paused_said_shows_paused_cue_and_muted_style_for_reading_and_fetching() {
        let muted = Style::new().fg(crate::moonlight::MUTE);

        let reading = Shown::Reading {
            whose: Whose::Brief,
            text: "the tests pass".to_owned(),
            speed: Percent::NORMAL,
            paused: true,
        }
        .said(40);
        let reading_text: String = reading
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            reading_text,
            format!("{MARK} brief · paused · the tests pass")
        );
        assert_eq!(reading.spans[0].style, muted);
        assert_eq!(reading.spans[2].style, muted);

        let empty_reading = Shown::Reading {
            whose: Whose::Ask,
            text: String::new(),
            speed: Percent::NORMAL,
            paused: true,
        }
        .said(40);
        let empty_text: String = empty_reading
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(empty_text, format!("{MARK} ask · paused"));
        assert_eq!(empty_reading.spans[0].style, muted);
        assert_eq!(empty_reading.spans[2].style, muted);

        let fetching = Shown::Fetching {
            got: 12_000_000,
            paused: true,
        }
        .said(40);
        let fetching_text: String = fetching
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            fetching_text,
            format!(
                "{MARK} paused · voice: 12 of {} MB",
                voice::BYTES / 1_000_000
            )
        );
        assert_eq!(fetching.spans[0].style, muted);
        assert_eq!(fetching.spans[2].style, muted);
    }

    #[test]
    fn paused_line_keeps_go_on_and_stop_hit_targets_aligned_across_widths() {
        let speed = Percent::parse("125").unwrap();
        let cases = [
            Shown::Reading {
                whose: Whose::Selection,
                text: "a long sentence that truncates cleanly when paused".to_owned(),
                speed,
                paused: true,
            },
            Shown::Fetching {
                got: 12_000_000,
                paused: true,
            },
        ];
        for shown in cases {
            for width in 0u16..=48 {
                let (line, spots) = shown.line(usize::from(width));
                let area = Rect::new(0, 0, width, 1);
                let mut buffer = Buffer::empty(area);
                buffer.set_line(0, 0, &line, width);
                let row: String = (0..width).map(|x| buffer[(x, 0)].symbol()).collect();
                let minimum = match shown {
                    Shown::Reading { .. } => 20,
                    Shown::Fetching { .. } => 14,
                };
                if width >= minimum {
                    assert!(row.contains("paused"), "width {width}: {row:?}");
                }
                let placed = spots.placed(area);
                for button in [Button::GoOn, Button::Stop] {
                    let icon = (0..width).find(|x| buffer[(*x, 0)].symbol() == button.icon());
                    let hit = |x| placed.at(Position::new(x, 0)) == Some(&button);
                    let spot = (0..width).any(hit);
                    assert_eq!(icon.is_some(), spot, "{button:?} in {width}: {row:?}");
                    if let Some(icon) = icon {
                        assert!(hit(icon), "{button:?} at {icon} in {width}: {row:?}");
                    }
                }
            }
        }
    }

    fn snippet(text: &str) -> Snippet {
        Snippet::new(text).expect("nonblank speech")
    }

    #[test]
    fn snippets_bound_the_display_text_before_delivery() {
        assert_eq!(Snippet::new("  \n\t\x1b\0 "), None);
        assert_eq!(snippet("one\x1b\x07two\nthree").0, "one two three");
        let exact = "é".repeat(SHOWN_CHARS);
        assert_eq!(snippet(&exact).0, exact);
        let long = format!("{exact} more");
        assert_eq!(snippet(&long).0, one_line(&long, SHOWN_CHARS));
    }

    #[test]
    fn speaking_updates_matching_utterance_and_sanitizes_text() {
        let mut queue = Queue::default();
        let _quiet = reading(&mut queue, 7);
        assert!(queue.speaking(7, snippet("  first\n\tsegment  ")));
        assert_eq!(
            queue.now.as_ref().unwrap().text,
            Some(snippet("first segment"))
        );
        assert!(
            !queue.speaking(7, snippet("first segment")),
            "identical segment should not mark dirty"
        );
        assert_eq!(
            queue.now.as_ref().unwrap().text,
            Some(snippet("first segment"))
        );

        let long = "x".repeat(SHOWN_CHARS + 20);
        assert!(queue.speaking(7, snippet(&long)));
        assert_eq!(queue.now.as_ref().unwrap().text, Some(snippet(&long)));
    }

    #[test]
    fn speaking_ignores_stale_or_stopped_utterance_numbers() {
        let mut queue = Queue::default();
        assert!(!queue.speaking(1, snippet("nothing playing")));

        let _quiet = reading(&mut queue, 3);
        assert!(queue.speaking(3, snippet("active segment")));
        assert!(!queue.speaking(2, snippet("late segment")));
        assert!(!queue.speaking(4, snippet("future segment")));
        assert_eq!(
            queue.now.as_ref().unwrap().text,
            Some(snippet("active segment"))
        );

        assert!(queue.stop());
        assert!(!queue.speaking(3, snippet("after stop")));
        assert!(queue.now.is_none());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn aloud_speaking_updates_shown_text_and_keeps_buttons_aligned() {
        let (mut aloud, _quiet) = aloud_reading();
        assert!(!aloud.speaking(99, snippet("wrong number")));
        for segment in [
            "Short.",
            "A medium spoken sentence with punctuation!",
            "A much longer spoken clause that must truncate cleanly before the speed badge and buttons on narrow bars.",
        ] {
            assert!(aloud.speaking(1, snippet(segment)));
            let shown = aloud.shown().expect("reading is shown");
            assert!(matches!(
                &shown,
                Shown::Reading { text, .. } if text == segment
            ));
            for width in [16u16, 28, 48] {
                let (line, spots) = shown.line(usize::from(width));
                let area = Rect::new(0, 0, width, 1);
                let mut buffer = Buffer::empty(area);
                buffer.set_line(0, 0, &line, width);
                let placed = spots.placed(area);
                for button in [Button::Pause, Button::Stop] {
                    let icon = (0..width).find(|x| buffer[(*x, 0)].symbol() == button.icon());
                    let hit = |x| placed.at(Position::new(x, 0)) == Some(&button);
                    assert_eq!(icon.is_some(), (0..width).any(hit));
                    if let Some(icon) = icon {
                        assert!(hit(icon));
                    }
                }
            }
        }
    }
}

use std::cell::RefCell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use frizbee::{Config, Matcher, Scoring};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::cursor::Field;
use crate::menu;
use crate::sweep::cells;

pub type Score = u16;

const TYPED_PER_TYPO: usize = 4;

pub const TERM_BYTES_MAX: usize = 256;

const _: () = assert!(TERM_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SingleLineViewport<'a> {
    pub text: &'a str,
    pub cursor_col: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SingleLine<const BYTES_MAX: usize>(Field<String>);

impl<const BYTES_MAX: usize> SingleLine<BYTES_MAX> {
    const CHECK: () = assert!(BYTES_MAX > 0);
    pub const PASTE_CHARS_MAX: usize = BYTES_MAX.saturating_mul(4);

    #[must_use]
    pub fn new() -> Self {
        let () = Self::CHECK;
        Self(Field::default())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0 = Field::default();
    }

    pub fn push(&mut self, c: char) -> bool {
        self.0.move_end();
        self.insert(c)
    }

    pub fn push_str(&mut self, text: &str) -> bool {
        self.0.move_end();
        self.insert_str(text)
    }

    pub fn pop(&mut self) -> bool {
        self.0.move_end();
        self.0.backspace()
    }

    fn insert(&mut self, c: char) -> bool {
        self.insert_str(c.encode_utf8(&mut [0; 4]))
    }

    pub fn insert_str(&mut self, text: &str) -> bool {
        let () = Self::CHECK;
        let room = BYTES_MAX - self.as_str().len();
        let mut fitting = String::new();
        for c in text.chars().take(Self::PASTE_CHARS_MAX) {
            if c.is_control() {
                continue;
            }
            if fitting.len() + c.len_utf8() > room {
                break;
            }
            fitting.push(c);
        }
        let changed = self.0.insert_str(&fitting);
        assert!(self.as_str().len() <= BYTES_MAX);
        changed
    }

    pub fn edit(&mut self, key: &KeyEvent) -> bool {
        let bare = menu::bare(key);
        let control = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Left if bare => self.0.move_left(),
            KeyCode::Right if bare => self.0.move_right(),
            KeyCode::Home if bare => self.0.move_home(),
            KeyCode::End if bare => self.0.move_end(),
            KeyCode::Char('a') if control => self.0.move_home(),
            KeyCode::Char('e') if control => self.0.move_end(),
            KeyCode::Backspace => return self.0.backspace(),
            KeyCode::Delete if bare => return self.0.delete(),
            KeyCode::Char('u') if control => return self.0.delete_to_line_start(),
            KeyCode::Char('k') if control => return self.0.delete_to_line_end(),
            KeyCode::Char('w') if control => return self.0.delete_prev_word(),
            KeyCode::Char(c) if bare => return self.insert(c),
            _ => {}
        }
        false
    }

    #[must_use]
    pub fn viewport(&self, width: usize) -> SingleLineViewport<'_> {
        field_viewport(&self.0, width)
    }
}

#[must_use]
pub(crate) fn field_viewport(field: &Field<String>, width: usize) -> SingleLineViewport<'_> {
    let (before, after) = field.split_at_cursor();
    let under_cursor = after.graphemes(true).next().map_or(1, cells).max(1);
    let room = width.saturating_sub(under_cursor);

    let mut start = before.len();
    let mut cursor_col = 0;
    for (at, grapheme) in before.grapheme_indices(true).rev() {
        let col = cursor_col + cells(grapheme);
        if col > room {
            break;
        }
        start = at;
        cursor_col = col;
    }

    let mut end = before.len();
    let mut shown = cursor_col;
    for grapheme in after.graphemes(true) {
        shown += cells(grapheme);
        if shown > width {
            break;
        }
        end += grapheme.len();
    }

    SingleLineViewport {
        text: &field.as_str()[start..end],
        cursor_col: u16::try_from(cursor_col).unwrap_or(u16::MAX),
    }
}

impl<const BYTES_MAX: usize> std::fmt::Display for SingleLine<BYTES_MAX> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typos {
    None,
    Forgiven,
}

impl Typos {
    pub fn found<T>(mut find: impl FnMut(Typos) -> Vec<T>) -> Vec<T> {
        let found = find(Typos::None);
        if found.is_empty() {
            find(Typos::Forgiven)
        } else {
            found
        }
    }

    fn allowed(self, term: &str) -> u16 {
        assert!(
            term.len() <= TERM_BYTES_MAX,
            "a longer term is matched by no one"
        );
        match self {
            Typos::None => 0,
            Typos::Forgiven => {
                let typos = term.chars().count().div_euclid(TYPED_PER_TYPO);
                u16::try_from(typos).expect("a bounded term's typos fit a u16")
            }
        }
    }
}

pub enum Fuzzy {
    Matching(Box<RefCell<Matcher>>),
    TooLong,
}

impl Fuzzy {
    pub fn new(term: &str, typos: Typos) -> Self {
        Self::scored(term, typos, Scoring::default())
    }

    pub fn anywhere(term: &str, typos: Typos) -> Self {
        let scoring = Scoring::default();
        let at_start = Scoring {
            prefix_bonus: scoring.delimiter_bonus,
            exact_match_bonus: 0,
            matching_case_bonus: 0,
            ..scoring
        };
        Self::scored(term, typos, at_start)
    }

    fn scored(term: &str, typos: Typos, scoring: Scoring) -> Self {
        if term.len() > TERM_BYTES_MAX {
            return Fuzzy::TooLong;
        }
        let config = Config::default()
            .max_typos(Some(typos.allowed(term)))
            .scoring(scoring);
        Fuzzy::Matching(Box::new(RefCell::new(Matcher::new(term, &config))))
    }

    pub fn score(&self, text: &str) -> Option<Score> {
        match self {
            Fuzzy::Matching(matcher) => Some(matcher.borrow_mut().match_one(text, 0)?.score),
            Fuzzy::TooLong => None,
        }
    }

    pub fn hits(&self, text: &str) -> Option<(Score, Vec<usize>)> {
        let found = match self {
            Fuzzy::Matching(matcher) => matcher.borrow_mut().match_one_indices(text, 0)?,
            Fuzzy::TooLong => return None,
        };
        let byte = |at: &u32| usize::try_from(*at).expect("a text's byte is a usize");
        let lit: Vec<usize> = found.indices.iter().map(byte).collect();
        assert!(
            lit.iter().all(|byte| *byte < text.len()),
            "frizbee lights the text's own bytes"
        );
        let hit = |(at, c): &(usize, char)| {
            let bytes = *at..at + c.len_utf8();
            lit.iter().any(|byte| bytes.contains(byte))
        };
        let hits = text.char_indices().enumerate().filter(|(_, at)| hit(at));
        Some((found.score, hits.map(|(at, _)| at).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typo_in_every_four_typed_is_forgiven_and_only_then() {
        assert!(Fuzzy::new("lnue", Typos::None).score("lune").is_none());
        assert!(Fuzzy::new("lnue", Typos::Forgiven).score("lune").is_some());
        assert!(Fuzzy::new("lnu", Typos::Forgiven).score("lune").is_none());
    }

    #[test]
    fn typos_are_forgiven_only_where_nothing_is_found_without() {
        let texts = ["lune", "lune-main"];
        let find = |typed: &str| {
            Typos::found(|typos| {
                let fuzzy = Fuzzy::new(typed, typos);
                texts
                    .into_iter()
                    .filter(|text| fuzzy.score(text).is_some())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(find("lune-m"), ["lune-main"]);
        assert_eq!(find("lnue"), ["lune", "lune-main"]);
        assert_eq!(find("zzz"), Vec::<&str>::new());
    }

    #[test]
    fn a_term_past_its_bound_finds_nothing() {
        let long = "a".repeat(TERM_BYTES_MAX + 1);
        assert!(Fuzzy::new(&long, Typos::Forgiven).hits(&long).is_none());
        let longest = "a".repeat(TERM_BYTES_MAX);
        assert!(
            Fuzzy::new(&longest, Typos::Forgiven)
                .hits(&longest)
                .is_some()
        );
    }

    #[test]
    fn the_hits_are_characters_not_bytes() {
        let hits = |typed: &str, text: &str| {
            Fuzzy::new(typed, Typos::None)
                .hits(text)
                .map(|(_, hits)| hits)
        };
        assert_eq!(hits("fe", "café-fe"), Some(vec![5, 6]));
        assert_eq!(hits("é", "café"), Some(vec![3]));
    }

    #[test]
    fn anywhere_weighs_a_text_s_start_as_a_word_s() {
        let (start, word) = ("review-code", "code-review");
        let plain = Fuzzy::new("rev", Typos::None);
        assert!(plain.score(start) > plain.score(word));
        let anywhere = Fuzzy::anywhere("rev", Typos::None);
        assert_eq!(anywhere.score(start), anywhere.score(word));
        let anywhere = Fuzzy::anywhere("review", Typos::None);
        assert_eq!(anywhere.score("review"), anywhere.score("docs (review:4)"));
        assert_eq!(anywhere.score("review"), anywhere.score("docs (Review:4)"));
    }

    fn line<const BYTES_MAX: usize>(before: &str, after: &str) -> SingleLine<BYTES_MAX> {
        let mut line = SingleLine::new();
        assert!(line.is_empty() && line.insert_str(after) != after.is_empty());
        line.edit(&KeyEvent::from(KeyCode::Home));
        assert_ne!(line.insert_str(before), before.is_empty());
        assert_eq!(line.0.split_at_cursor(), (before, after));
        line
    }

    fn control(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn single_line_keys_edit_at_the_cursor_and_report_only_changed_text() {
        let (left, right) = (KeyCode::Left.into(), KeyCode::Right.into());
        let (home, end) = (KeyCode::Home.into(), KeyCode::End.into());
        let (backspace, delete) = (KeyCode::Backspace.into(), KeyCode::Delete.into());
        let alt_backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT);
        let super_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::SUPER);
        let cases: [(KeyEvent, (&str, &str), bool); 16] = [
            (left, ("one tw", "o six"), false),
            (right, ("one two ", "six"), false),
            (home, ("", "one two six"), false),
            (control('a'), ("", "one two six"), false),
            (end, ("one two six", ""), false),
            (control('e'), ("one two six", ""), false),
            (backspace, ("one tw", " six"), true),
            (alt_backspace, ("one tw", " six"), true),
            (delete, ("one two", "six"), true),
            (control('u'), ("", " six"), true),
            (control('k'), ("one two", ""), true),
            (control('w'), ("one ", " six"), true),
            (KeyCode::Char('!').into(), ("one two!", " six"), true),
            (KeyCode::Char('\n').into(), ("one two", " six"), false),
            (super_k, ("one two", " six"), false),
            (KeyCode::Up.into(), ("one two", " six"), false),
        ];
        for (key, split, changed) in cases {
            let mut line = line::<64>("one two", " six");
            assert_eq!(line.edit(&key), changed, "{key:?}");
            assert_eq!(line.0.split_at_cursor(), split, "{key:?}");
        }
        for key in [left, home, backspace, control('u'), control('w')] {
            let mut line = line::<64>("", "one");
            assert!(!line.edit(&key), "{key:?}");
            assert_eq!(line.0.split_at_cursor(), ("", "one"), "{key:?}");
        }
        for key in [right, end, delete, control('k')] {
            let mut line = line::<64>("one", "");
            assert!(!line.edit(&key), "{key:?}");
            assert_eq!(line.0.split_at_cursor(), ("one", ""), "{key:?}");
        }
    }

    #[test]
    fn single_line_inserts_stay_on_one_line_and_within_its_bytes() {
        let mut line = line::<6>("a", "b");
        assert!(line.insert_str("\né\t"));
        assert_eq!(line.0.split_at_cursor(), ("aé", "b"));
        assert!(!line.insert_str("\n\t"));
        assert!(line.insert_str("céd"));
        assert_eq!(line.0.split_at_cursor(), ("aéc", "b"));
        assert!(line.edit(&KeyCode::Char('d').into()));
        assert!(!line.edit(&KeyCode::Char('e').into()));
        assert!(!line.insert_str("e"));
        assert_eq!(line.0.split_at_cursor(), ("aécd", "b"));
    }

    #[test]
    fn single_line_appends_and_pops_at_its_end_wherever_the_cursor_is() {
        let mut line = line::<64>("a", "b");
        assert!(line.push('c'));
        assert_eq!(line.0.split_at_cursor(), ("abc", ""));
        line.edit(&KeyCode::Home.into());
        assert!(line.push_str("de"));
        assert_eq!(line.0.split_at_cursor(), ("abcde", ""));
        line.edit(&KeyCode::Home.into());
        assert!(line.pop());
        assert_eq!(line.0.split_at_cursor(), ("abcd", ""));
    }

    #[test]
    fn single_line_viewport_keeps_the_cursor_in_view() {
        let cases = [
            (("", ""), 0, "", 0),
            (("ab", "c"), 0, "", 0),
            (("0123456789", ""), 5, "6789", 4),
            (("012345678", "9"), 5, "56789", 4),
            (("", "0123456789"), 5, "01234", 0),
            (("01", "23456789"), 5, "01234", 2),
            (("a中中b", ""), 5, "中b", 3),
            (("a中", "中b"), 5, "a中中", 3),
            (("", "中"), 1, "", 0),
            (("a", "👩\u{200d}💻b"), 4, "a👩\u{200d}💻b", 1),
            (("a👩\u{200d}💻", "b"), 4, "a👩\u{200d}💻b", 3),
            (("a👩\u{200d}💻", "bc"), 3, "👩\u{200d}💻b", 2),
            (("❤\u{fe0f}", ""), 4, "❤\u{fe0f}", 2),
            (("cafe\u{301}", "s"), 8, "cafe\u{301}s", 4),
        ];
        for ((before, after), width, text, cursor_col) in cases {
            assert_eq!(
                line::<64>(before, after).viewport(width),
                SingleLineViewport { text, cursor_col },
                "{before:?} | {after:?} at {width}"
            );
        }
    }
}

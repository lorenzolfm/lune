use std::cell::RefCell;

use frizbee::{Config, Matcher, Scoring};
use unicode_width::UnicodeWidthChar;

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
pub struct SingleLine<const BYTES_MAX: usize> {
    text: String,
    cursor: usize,
}

impl<const BYTES_MAX: usize> SingleLine<BYTES_MAX> {
    const CHECK: () = assert!(BYTES_MAX > 0);
    pub const PASTE_CHARS_MAX: usize = BYTES_MAX.saturating_mul(4);

    #[must_use]
    pub fn new() -> Self {
        let () = Self::CHECK;
        Self {
            text: String::new(),
            cursor: 0,
        }
    }

    fn assert_invariants(&self) {
        assert!(self.text.len() <= BYTES_MAX);
        assert!(self.cursor <= self.text.len());
        assert!(self.text.is_char_boundary(self.cursor));
    }

    fn prev_char_boundary(&self, at: usize) -> usize {
        assert!(at <= self.text.len());
        assert!(self.text.is_char_boundary(at));
        self.text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx)
    }

    fn next_char_boundary(&self, at: usize) -> usize {
        assert!(at <= self.text.len());
        assert!(self.text.is_char_boundary(at));
        self.text[at..]
            .chars()
            .next()
            .map_or(self.text.len(), |c| at + c.len_utf8())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.assert_invariants();
    }

    pub fn push(&mut self, c: char) -> bool {
        let () = Self::CHECK;
        if c.is_control() || self.text.len().saturating_add(c.len_utf8()) > BYTES_MAX {
            self.assert_invariants();
            return false;
        }
        self.text.push(c);
        self.cursor = self.text.len();
        self.assert_invariants();
        true
    }

    pub fn push_str(&mut self, text: &str) -> bool {
        let () = Self::CHECK;
        let before = self.text.len();
        for c in text.chars().take(Self::PASTE_CHARS_MAX) {
            if c.is_control() {
                continue;
            }
            if self.text.len().saturating_add(c.len_utf8()) > BYTES_MAX {
                break;
            }
            self.text.push(c);
        }
        let changed = self.text.len() != before;
        if changed {
            self.cursor = self.text.len();
        }
        self.assert_invariants();
        changed
    }

    pub fn pop(&mut self) -> bool {
        let popped = self.text.pop().is_some();
        if popped {
            self.cursor = self.cursor.min(self.text.len());
        }
        self.assert_invariants();
        popped
    }

    pub fn insert(&mut self, c: char) -> bool {
        let () = Self::CHECK;
        self.assert_invariants();
        if c.is_control() || self.text.len().saturating_add(c.len_utf8()) > BYTES_MAX {
            return false;
        }
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.assert_invariants();
        true
    }

    pub fn insert_str(&mut self, text: &str) -> bool {
        let () = Self::CHECK;
        self.assert_invariants();
        let room = BYTES_MAX.saturating_sub(self.text.len());
        let mut chunk = String::new();
        for c in text.chars().take(Self::PASTE_CHARS_MAX) {
            if c.is_control() {
                continue;
            }
            if chunk.len().saturating_add(c.len_utf8()) > room {
                break;
            }
            chunk.push(c);
        }
        if chunk.is_empty() {
            return false;
        }
        self.text.insert_str(self.cursor, &chunk);
        self.cursor += chunk.len();
        self.assert_invariants();
        true
    }

    pub fn backspace(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == 0 {
            return false;
        }
        let prev = self.prev_char_boundary(self.cursor);
        assert!(prev < self.cursor);
        self.text.drain(prev..self.cursor);
        self.cursor = prev;
        self.assert_invariants();
        true
    }

    pub fn delete(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == self.text.len() {
            return false;
        }
        let next = self.next_char_boundary(self.cursor);
        assert!(next > self.cursor);
        self.text.drain(self.cursor..next);
        self.assert_invariants();
        true
    }

    pub fn move_left(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == 0 {
            return false;
        }
        self.cursor = self.prev_char_boundary(self.cursor);
        self.assert_invariants();
        true
    }

    pub fn move_right(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == self.text.len() {
            return false;
        }
        self.cursor = self.next_char_boundary(self.cursor);
        self.assert_invariants();
        true
    }

    pub fn move_home(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == 0 {
            return false;
        }
        self.cursor = 0;
        self.assert_invariants();
        true
    }

    pub fn move_end(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == self.text.len() {
            return false;
        }
        self.cursor = self.text.len();
        self.assert_invariants();
        true
    }

    pub fn delete_to_start(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == 0 {
            return false;
        }
        self.text.drain(..self.cursor);
        self.cursor = 0;
        self.assert_invariants();
        true
    }

    pub fn delete_to_end(&mut self) -> bool {
        self.assert_invariants();
        if self.cursor == self.text.len() {
            return false;
        }
        self.text.truncate(self.cursor);
        self.assert_invariants();
        true
    }

    pub fn delete_word_backward(&mut self) -> bool {
        self.assert_invariants();
        let mut at = self.cursor;
        while at > 0 {
            let prev = self.prev_char_boundary(at);
            assert!(prev < at);
            let ch = self.text[prev..at].chars().next().unwrap_or(' ');
            if !ch.is_whitespace() {
                break;
            }
            at = prev;
        }
        while at > 0 {
            let prev = self.prev_char_boundary(at);
            assert!(prev < at);
            let ch = self.text[prev..at].chars().next().unwrap_or(' ');
            if ch.is_whitespace() {
                break;
            }
            at = prev;
        }
        if at == self.cursor {
            return false;
        }
        self.text.drain(at..self.cursor);
        self.cursor = at;
        self.assert_invariants();
        true
    }

    #[must_use]
    pub fn viewport(&self, width: usize) -> SingleLineViewport<'_> {
        self.assert_invariants();
        if width == 0 {
            return SingleLineViewport {
                text: "",
                cursor_col: 0,
            };
        }
        let char_width = |c: char| UnicodeWidthChar::width(c).unwrap_or(0);
        let cursor_char_width = self.text[self.cursor..]
            .chars()
            .next()
            .map_or(1, char_width)
            .max(1)
            .min(width);
        let max_before = width - cursor_char_width;

        let mut start = 0;
        let mut before_width: usize = self.text[..self.cursor].chars().map(char_width).sum();
        if before_width > max_before {
            for (idx, c) in self.text[..self.cursor].char_indices() {
                start = idx + c.len_utf8();
                before_width -= char_width(c);
                if before_width <= max_before {
                    break;
                }
            }
        }
        assert!(self.text.is_char_boundary(start));
        assert!(start <= self.cursor);
        assert!(before_width <= max_before);

        let mut end = start;
        let mut shown_width = 0;
        for (rel, c) in self.text[start..].char_indices() {
            let cw = char_width(c);
            if shown_width + cw > width {
                break;
            }
            shown_width += cw;
            end = start + rel + c.len_utf8();
        }
        assert!(self.text.is_char_boundary(end));
        assert!(end >= start);
        assert!(shown_width <= width);

        SingleLineViewport {
            text: &self.text[start..end],
            cursor_col: u16::try_from(before_width).unwrap_or(u16::MAX),
        }
    }
}

impl<const BYTES_MAX: usize> std::fmt::Display for SingleLine<BYTES_MAX> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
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

    #[test]
    fn single_line_supports_cursor_movement_and_mid_line_editing() {
        let mut line = SingleLine::<64>::new();
        assert_eq!(line.as_str(), "");
        assert_eq!(line.cursor(), 0);
        assert!(!line.backspace());
        assert!(!line.delete());
        assert!(!line.move_left());
        assert!(!line.move_right());
        assert!(!line.move_home());
        assert!(!line.move_end());

        assert!(line.insert_str("ac"));
        assert_eq!(line.as_str(), "ac");
        assert_eq!(line.cursor(), 2);

        assert!(line.move_left());
        assert_eq!(line.cursor(), 1);
        assert!(line.insert('b'));
        assert_eq!(line.as_str(), "abc");
        assert_eq!(line.cursor(), 2);

        assert!(line.move_home());
        assert_eq!(line.cursor(), 0);
        assert!(line.insert('!'));
        assert_eq!(line.as_str(), "!abc");
        assert_eq!(line.cursor(), 1);

        assert!(line.delete());
        assert_eq!(line.as_str(), "!bc");
        assert_eq!(line.cursor(), 1);

        assert!(line.move_right());
        assert_eq!(line.cursor(), 2);
        assert!(line.backspace());
        assert_eq!(line.as_str(), "!c");
        assert_eq!(line.cursor(), 1);

        assert!(line.move_end());
        assert_eq!(line.cursor(), 2);
        assert!(line.insert_str("de\n\tf"));
        assert_eq!(line.as_str(), "!cdef");
        assert_eq!(line.cursor(), 5);
    }

    #[test]
    fn single_line_supports_line_and_word_deletions() {
        let mut line = SingleLine::<64>::new();
        assert!(line.insert_str("one two   three four"));
        assert!(line.move_left());
        assert!(line.move_left());
        assert!(line.move_left());
        assert!(line.move_left());
        assert_eq!(line.cursor(), 16);

        assert!(line.delete_to_end());
        assert_eq!(line.as_str(), "one two   three ");
        assert_eq!(line.cursor(), 16);
        assert!(!line.delete_to_end());

        assert!(line.delete_word_backward());
        assert_eq!(line.as_str(), "one two   ");
        assert_eq!(line.cursor(), 10);

        assert!(line.delete_word_backward());
        assert_eq!(line.as_str(), "one ");
        assert_eq!(line.cursor(), 4);

        assert!(line.insert_str("tail"));
        assert!(line.move_left());
        assert!(line.move_left());
        assert!(line.delete_to_start());
        assert_eq!(line.as_str(), "il");
        assert_eq!(line.cursor(), 0);
        assert!(!line.delete_to_start());
        assert!(!line.delete_word_backward());
    }

    #[test]
    fn single_line_respects_utf8_boundaries_and_byte_limits() {
        let mut line = SingleLine::<6>::new();
        assert!(line.insert_str("aéb"));
        assert_eq!(line.as_str(), "aéb");
        assert_eq!(line.cursor(), 4);

        assert!(line.move_left());
        assert_eq!(line.cursor(), 3);
        assert!(line.move_left());
        assert_eq!(line.cursor(), 1);

        assert!(!line.insert('\n'));
        assert!(line.insert('é'));
        assert_eq!(line.as_str(), "aééb");
        assert_eq!(line.cursor(), 3);

        assert!(!line.insert('x'));
        assert!(!line.insert_str("xy"));
        assert_eq!(line.as_str(), "aééb");

        assert!(line.delete());
        assert_eq!(line.as_str(), "aéb");
        assert_eq!(line.cursor(), 3);

        assert!(line.backspace());
        assert_eq!(line.as_str(), "ab");
        assert_eq!(line.cursor(), 1);
    }

    #[test]
    fn single_line_viewport_scrolls_horizontally_and_handles_wide_chars() {
        let mut line = SingleLine::<64>::new();
        assert_eq!(
            line.viewport(0),
            SingleLineViewport {
                text: "",
                cursor_col: 0,
            }
        );
        assert!(line.insert_str("0123456789"));
        assert_eq!(
            line.viewport(5),
            SingleLineViewport {
                text: "6789",
                cursor_col: 4,
            }
        );

        assert!(line.move_left());
        assert_eq!(
            line.viewport(5),
            SingleLineViewport {
                text: "56789",
                cursor_col: 4,
            }
        );

        assert!(line.move_home());
        assert_eq!(
            line.viewport(5),
            SingleLineViewport {
                text: "01234",
                cursor_col: 0,
            }
        );

        assert!(line.move_right());
        assert!(line.move_right());
        assert_eq!(
            line.viewport(5),
            SingleLineViewport {
                text: "01234",
                cursor_col: 2,
            }
        );

        let mut wide = SingleLine::<64>::new();
        assert!(wide.insert_str("a中中b"));
        assert_eq!(
            wide.viewport(5),
            SingleLineViewport {
                text: "中b",
                cursor_col: 3,
            }
        );
        assert!(wide.move_left());
        assert!(wide.move_left());
        assert_eq!(
            wide.viewport(5),
            SingleLineViewport {
                text: "a中中",
                cursor_col: 3,
            }
        );
    }
}

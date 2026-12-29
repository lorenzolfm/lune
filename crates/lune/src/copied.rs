use std::fmt;
#[cfg(test)]
use std::io;
use std::num::NonZeroUsize;
use std::ops::Deref;

use base64::Engine as _;
use lune_protocol::clipboard::ClipboardText;
use luned::issues::Filed;
use luned::links::{LinkLabel, PageLink};
use luned::transcripts::SuggestedCommand;

use crate::sidebar::cut;
use crate::sweep::cells;

const SHOWN_CHARS_MAX: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Excerpt(String);

#[derive(Clone, PartialEq, Eq)]
pub enum Clip {
    Link(PageLink),
    Filed(Filed),
    Excerpt(Excerpt),
    Secret { text: String, label: &'static str },
}

impl fmt::Debug for Clip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(link) => f.debug_tuple("Link").field(link).finish(),
            Self::Filed(filed) => f.debug_tuple("Filed").field(filed).finish(),
            Self::Excerpt(excerpt) => f.debug_tuple("Excerpt").field(excerpt).finish(),
            Self::Secret { label, .. } => f
                .debug_struct("Secret")
                .field("text", &"<redacted>")
                .field("label", label)
                .finish(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Copies {
    excerpt: Option<Excerpt>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Copied {
    Link(LinkLabel),
    Text(Text),
    Secret(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    lines: NonZeroUsize,
    first: Option<String>,
}

impl Excerpt {
    pub fn of(text: String) -> Option<Excerpt> {
        (!text.is_empty()).then_some(Excerpt(text))
    }
}

impl From<ClipboardText> for Excerpt {
    fn from(text: ClipboardText) -> Self {
        Excerpt(text.into_string())
    }
}

impl From<SuggestedCommand> for Excerpt {
    fn from(command: SuggestedCommand) -> Self {
        Excerpt(command.into_string())
    }
}

impl Deref for Excerpt {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Osc52(String);

impl Osc52 {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl Copies {
    pub fn prepare(&mut self, clip: Clip) -> (Osc52, String, Option<Copied>) {
        match clip {
            Clip::Link(link) => {
                let text = link.url();
                (Osc52(osc52(&text)), text, Some(Copied::Link(link.label())))
            }
            Clip::Filed(filed) => {
                let text = filed.link().url();
                (Osc52(osc52(&text)), text, None)
            }
            Clip::Excerpt(excerpt) => {
                let text = excerpt.0.clone();
                let bytes = Osc52(osc52(&text));
                let copied = Copied::text(&excerpt);
                self.excerpt = Some(excerpt);
                (bytes, text, Some(copied))
            }
            Clip::Secret { text, label } => {
                assert_ne!(text, "");
                assert_ne!(label, "");
                let bytes = Osc52(osc52(&text));
                (bytes, text, Some(Copied::Secret(label)))
            }
        }
    }

    #[cfg(test)]
    pub fn clip(&mut self, out: &mut impl io::Write, clip: Clip) -> io::Result<Option<Copied>> {
        match clip {
            Clip::Link(link) => {
                write(out, &link.url())?;
                Ok(Some(Copied::Link(link.label())))
            }
            Clip::Filed(filed) => {
                write(out, &filed.link().url())?;
                Ok(None)
            }
            Clip::Excerpt(excerpt) => {
                write(out, &excerpt)?;
                let copied = Copied::text(&excerpt);
                self.excerpt = Some(excerpt);
                Ok(Some(copied))
            }
            Clip::Secret { text, label } => {
                assert_ne!(text, "");
                assert_ne!(label, "");
                write(out, &text)?;
                Ok(Some(Copied::Secret(label)))
            }
        }
    }

    pub fn excerpt(&self) -> Option<&str> {
        self.excerpt.as_deref()
    }
}

#[cfg(test)]
fn write(out: &mut impl io::Write, text: &str) -> io::Result<()> {
    out.write_all(osc52(text).as_bytes())?;
    out.flush()
}

fn osc52(text: &str) -> String {
    let text = base64::engine::general_purpose::STANDARD.encode(text);
    let spelled = |byte: u8| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte);
    assert!(
        text.bytes().all(spelled),
        "a copy can't end its escape early"
    );
    format!("\x1b]52;c;{text}\x07")
}

impl Copied {
    pub fn text(excerpt: &Excerpt) -> Copied {
        Copied::Text(Text::of(excerpt))
    }

    pub fn said(&self, room: usize) -> String {
        match self {
            Copied::Link(number) => format!("copied {number}"),
            Copied::Text(text) => text.said(room),
            Copied::Secret(label) => format!("copied {label}"),
        }
    }
}

impl Text {
    fn of(excerpt: &Excerpt) -> Text {
        let lines = NonZeroUsize::new(excerpt.lines().count()).expect("an excerpt has a line");
        let first = excerpt.lines().map(shown).find(|line| !line.is_empty());
        let fits = |first: &str| first.chars().count() <= SHOWN_CHARS_MAX;
        assert!(
            first.as_deref().is_none_or(fits),
            "a note keeps only what it can show"
        );
        let drawn = |first: &str| !first.chars().any(char::is_control);
        assert!(
            first.as_deref().is_none_or(drawn),
            "a note draws no control character"
        );
        Text { lines, first }
    }

    fn said(&self, room: usize) -> String {
        let lines = self.lines.get();
        let Some(first) = &self.first else {
            return match lines {
                1 => "copied 1 blank line".to_owned(),
                _ => format!("copied {lines} blank lines"),
            };
        };
        let counted = match lines {
            1 => "copied".to_owned(),
            _ => format!("copied {lines} lines"),
        };
        let quoted = |kept: &str| format!("{counted} \"{kept}\"");
        let Some(left) = room.checked_sub(cells(&quoted(""))) else {
            return counted;
        };
        let kept = cut(first, left);
        if quotes_some(&kept, first) {
            let said = quoted(&kept);
            assert!(cells(&said) <= room, "a quote is cut to the cells it has");
            said
        } else {
            counted
        }
    }
}

fn quotes_some(kept: &str, first: &str) -> bool {
    if kept == first {
        return true;
    }
    kept.strip_suffix('…')
        .is_some_and(|before| !before.is_empty())
}

fn shown(line: &str) -> String {
    let spaced: String = line
        .chars()
        .map(|it| if it.is_control() { ' ' } else { it })
        .collect();
    spaced.trim().chars().take(SHOWN_CHARS_MAX).collect()
}

#[cfg(test)]
mod tests {
    use ratatui::style::Style;

    use super::*;
    use crate::sidebar::wrapped;

    fn excerpt(text: &str) -> Excerpt {
        Excerpt::of(text.to_owned()).expect("a test excerpts some text")
    }

    fn noted(text: &str) -> Copied {
        Copied::text(&excerpt(text))
    }

    fn link() -> PageLink {
        PageLink::GitHub(
            luned::links::Link::parse("https://github.com/o/r/pull/246")
                .expect("a link on github.com"),
        )
    }

    #[test]
    fn what_to_copy_goes_out_as_osc_52() {
        let mut out = Vec::new();
        let mut copies = Copies::default();
        let note = copies.clip(&mut out, Clip::Link(link())).unwrap();
        assert_eq!(note, Some(Copied::Link(link().label())));
        let spelled = "aHR0cHM6Ly9naXRodWIuY29tL28vci9wdWxsLzI0Ng==";
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("\x1b]52;c;{spelled}\x07")
        );
    }

    #[test]
    fn prepare_returns_plain_utf8_text_alongside_osc_52_and_notice() {
        let mut copies = Copies::default();

        let (osc, text, note) = copies.prepare(Clip::Link(link()));
        assert_eq!(text, "https://github.com/o/r/pull/246");
        assert_eq!(
            osc.as_bytes(),
            b"\x1b]52;c;aHR0cHM6Ly9naXRodWIuY29tL28vci9wdWxsLzI0Ng==\x07"
        );
        assert_eq!(note, Some(Copied::Link(link().label())));
        assert_eq!(copies.excerpt(), None);

        let filed = Filed::page("https://github.com/o/r/issues/7", "Red").expect("an issue's page");
        let (osc, text, note) = copies.prepare(Clip::Filed(filed));
        assert_eq!(text, "https://github.com/o/r/issues/7");
        assert!(osc.as_bytes().starts_with(b"\x1b]52;c;"));
        assert_eq!(note, None);
        assert_eq!(copies.excerpt(), None);

        let (osc, text, note) = copies.prepare(Clip::Excerpt(excerpt("hello 日本語")));
        assert_eq!(text, "hello 日本語");
        assert!(osc.as_bytes().starts_with(b"\x1b]52;c;"));
        assert_eq!(note, Some(noted("hello 日本語")));
        assert_eq!(copies.excerpt(), Some("hello 日本語"));

        let secret = Clip::Secret {
            text: "lune://pair?host=mac.tail1.ts.net&token=secret123".to_owned(),
            label: "pairing link",
        };
        assert!(!format!("{secret:?}").contains("secret123"));
        let (osc, text, note) = copies.prepare(secret);
        assert_eq!(text, "lune://pair?host=mac.tail1.ts.net&token=secret123");
        assert!(osc.as_bytes().starts_with(b"\x1b]52;c;"));
        assert_eq!(note, Some(Copied::Secret("pairing link")));
        assert_eq!(note.unwrap().said(80), "copied pairing link");
        assert_eq!(copies.excerpt(), Some("hello 日本語"));
    }

    #[test]
    fn alt_u_reads_only_an_excerpt_of_the_screen() {
        let mut copies = Copies::default();
        let mut out = Vec::new();
        let pull = Some(Copied::Link(link().label()));
        let mut clip = |copies: &mut Copies, clip| copies.clip(&mut out, clip).unwrap();
        assert_eq!(clip(&mut copies, Clip::Link(link())), pull);
        assert_eq!(copies.excerpt(), None, "a link lune made is not read");
        assert_eq!(
            clip(&mut copies, Clip::Excerpt(excerpt("swept"))),
            Some(noted("swept"))
        );
        assert_eq!(copies.excerpt(), Some("swept"));
        assert_eq!(clip(&mut copies, Clip::Link(link())), pull);
        assert_eq!(
            copies.excerpt(),
            Some("swept"),
            "a pull request's link leaves it"
        );
        let filed = Filed::page("https://github.com/o/r/issues/7", "Red").expect("an issue's page");
        let filed = clip(&mut copies, Clip::Filed(filed));
        assert_eq!(filed, None, "a filed issue says so in its own note");
        assert_eq!(
            copies.excerpt(),
            Some("swept"),
            "a filed issue's link leaves it"
        );
        let selected = clip(&mut copies, Clip::Excerpt(excerpt("selected")));
        assert_eq!(selected, Some(noted("selected")));
        assert_eq!(
            copies.excerpt(),
            Some("selected"),
            "the next excerpt replaces it"
        );
        let written = String::from_utf8(out).unwrap();
        assert_eq!(
            written.matches("\x1b]52;c;").count(),
            5,
            "every copy goes to the clipboard"
        );
    }

    #[test]
    fn an_empty_text_is_no_excerpt() {
        assert_eq!(Excerpt::of(String::new()), None);
        assert_eq!(Excerpt::of(" ".to_owned()).as_deref(), Some(" "));
    }

    #[test]
    fn a_pull_request_link_and_an_issue_link_are_said_differently() {
        let number = std::num::NonZeroU32::new(246).unwrap();
        let pull = Copied::Link(LinkLabel::Work(lune_protocol::github::WorkNumber::pull(
            number,
        )));
        let issue = Copied::Link(LinkLabel::Work(lune_protocol::github::WorkNumber::issue(
            number,
        )));
        let linear = Copied::Link(LinkLabel::Linear(
            lune_protocol::linear::LinearKey::parse("ENG-42").unwrap(),
        ));
        assert_eq!(pull.said(30), "copied !246");
        assert_eq!(issue.said(30), "copied #246");
        assert_eq!(linear.said(30), "copied ENG-42");
    }

    #[test]
    fn a_line_is_said_in_quotes_and_cut_to_fit() {
        let copied = noted("cargo nextest run");
        assert_eq!(copied.said(30), "copied \"cargo nextest run\"");
        assert_eq!(copied.said(26), "copied \"cargo nextest run\"");
        assert_eq!(copied.said(25), "copied \"cargo nextest r…\"");
        assert_eq!(cells(&copied.said(25)), 25);
        assert_eq!(copied.said(11), "copied \"c…\"");
        assert_eq!(copied.said(10), "copied");
        assert_eq!(copied.said(0), "copied");
    }

    #[test]
    fn a_line_of_one_character_is_said_whole_where_it_fits() {
        let copied = noted("a");
        assert_eq!(copied.said(10), "copied \"a\"");
        assert_eq!(copied.said(9), "copied");
    }

    #[test]
    fn more_lines_are_counted_and_the_first_with_words_is_said() {
        let copied = noted("\n   \n  fn main() {\n      run();\n  }\n");
        assert_eq!(
            copied,
            Copied::Text(Text {
                lines: NonZeroUsize::new(5).unwrap(),
                first: Some("fn main() {".to_owned())
            })
        );
        assert_eq!(copied.said(40), "copied 5 lines \"fn main() {\"");
        assert_eq!(copied.said(24), "copied 5 lines \"fn mai…\"");
        assert_eq!(copied.said(18), "copied 5 lines");
    }

    #[test]
    fn blanks_are_said_as_blank_lines() {
        assert_eq!(noted("   ").said(30), "copied 1 blank line");
        assert_eq!(noted(" \n\t\n").said(30), "copied 2 blank lines");
    }

    #[test]
    fn control_characters_are_said_as_spaces() {
        assert_eq!(
            noted("\x1b[1mbold\x07\tafter").said(40),
            "copied \"[1mbold  after\""
        );
    }

    #[test]
    fn a_long_line_keeps_only_what_a_note_can_show() {
        let long = "a".repeat(SHOWN_CHARS_MAX * 2);
        let Copied::Text(Text { first, .. }) = noted(&long) else {
            panic!("a text is copied as text");
        };
        assert_eq!(first, Some("a".repeat(SHOWN_CHARS_MAX)));
    }

    #[test]
    fn a_wide_line_is_cut_by_the_columns_it_takes() {
        let copied = noted("日本語のテキスト");
        assert_eq!(copied.said(20), "copied \"日本語のテ…\"");
        assert!(cells(&copied.said(20)) <= 20);
    }

    #[test]
    fn a_wide_character_with_no_room_beside_its_ellipsis_leaves_only_the_count() {
        let copied = noted("日本語のテキスト");
        assert_eq!(copied.said(11), "copied");
        assert_eq!(copied.said(12), "copied \"日…\"");
    }

    #[test]
    fn a_quote_never_runs_past_its_room() {
        let lines = [
            "\u{200b}",
            "\u{fe0f}x",
            "e\u{301}e\u{301}e\u{301}",
            "❤\u{fe0f} red",
            "👨\u{200d}👩\u{200d}👧 family",
            "لا لا لا",
            "ｶﾞｶﾞｶﾞ",
            "日本語のテキスト",
            "🏻\u{200d}🧑",
            "🇦🇦\u{200d}🏴\u{ad}",
            "ᨀ……🏴\u{200d}#\u{fe0f}",
        ];
        for line in lines {
            let copied = noted(line);
            for room in 0..40 {
                let said = copied.said(room);
                if said.contains('"') {
                    assert!(cells(&said) <= room, "{said:?} is past {room}");
                    let drawn = wrapped(&said, room + 2, Style::new());
                    assert_eq!(drawn.len(), 1, "{said:?} wraps in {room}");
                }
            }
        }
    }
}

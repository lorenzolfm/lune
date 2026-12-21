use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::cadence::Cadence;
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::notices::{Level, Mark, Notice, Notices};
use crate::sidebar;

const WIDTH_MAX: u16 = 100;

const WIDTH_MIN: u16 = 24;

const HEIGHT_MIN: u16 = 5;

const MARGIN: u16 = 1;

const BORDERS: u16 = 2;

const CHROME: u16 = 3;

const AGE_WIDTH: usize = 3;

const LEVEL_WIDTH: usize = 5;

const _: () = assert!(HEIGHT_MIN > CHROME, "the window has room for a notice");

#[derive(Debug, Default)]
pub struct LogWindow {
    cursor: Option<Mark>,
    errors_only: bool,
    top: Option<Mark>,
    scroll: Scroll,
    above: usize,
    below: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Scroll {
    #[default]
    Top,
    Bottom,
    Down(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogCommand {
    Open,
    Close,
    Yank,
    Dismiss,
    TogglePause,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Close,
    Yank(String),
}

#[must_use]
pub fn fits(over: Rect) -> bool {
    over.width >= WIDTH_MIN && over.height >= HEIGHT_MIN + 2 * MARGIN
}

impl LogWindow {
    pub fn key(&mut self, key: &KeyEvent, notices: &Notices) -> Keyed {
        if key.kind == KeyEventKind::Release {
            return Keyed::Nothing;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Keyed::Close,
            KeyCode::Char('y') => {
                return self.yank(notices).map_or(Keyed::Nothing, Keyed::Yank);
            }
            KeyCode::Down | KeyCode::Char('j') if self.below > 0 => {
                self.above += 1;
                self.below -= 1;
                self.scroll = Scroll::Down(self.above);
            }
            KeyCode::Up | KeyCode::Char('k') if self.above > 0 => {
                self.above -= 1;
                self.below += 1;
                self.scroll = Scroll::Down(self.above);
            }
            KeyCode::Down | KeyCode::Char('j') => self.step(notices, 1),
            KeyCode::Up | KeyCode::Char('k') => self.step(notices, -1),
            KeyCode::Home | KeyCode::Char('g') => self.first(notices),
            KeyCode::End | KeyCode::Char('G') => self.last(notices),
            KeyCode::Char('e') => {
                self.errors_only = !self.errors_only;
                self.unscroll();
            }
            _ => {}
        }
        Keyed::Nothing
    }

    #[must_use]
    pub fn yank(&self, notices: &Notices) -> Option<String> {
        let shown = self.shown(notices);
        let at = self.at(&shown)?;
        Some(shown[at].line())
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        over: Rect,
        notices: &Notices,
        wall: SystemTime,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        assert!(fits(over), "the log is open only where it fits");
        let width = over.width.min(WIDTH_MAX);
        let height = over.height - 2 * MARGIN;
        let area = Rect::new(
            over.x + (over.width - width) / 2,
            over.y + MARGIN,
            width,
            height,
        );
        let inner = usize::from(width - BORDERS);
        let room = usize::from(height - CHROME);
        let shown = self.shown(notices);
        let (mut lines, active_row) = match self.at(&shown) {
            None => {
                self.unscroll();
                let nothing = if self.errors_only {
                    "no errors in this lune"
                } else {
                    "no notices in this lune yet"
                };
                (
                    menu::wrap(nothing, inner, Style::new().fg(moonlight::MUTE)),
                    0usize,
                )
            }
            Some(at) => self.page(&shown, at, inner, room, wall, &mut cadence),
        };
        assert!(lines.len() <= room, "the window's lines fit its room");
        lines.resize(room, Line::default());
        let filter = if self.errors_only {
            "All"
        } else {
            "Errors only"
        };
        lines.push(menu::keys_line(
            inner,
            &[
                (Hint::Moves, "Move"),
                (Hint::Char('e'), filter),
                (Hint::Char('y'), "Yank"),
                (Hint::Esc, "Close"),
            ],
        ));
        let title = if self.errors_only {
            "Log · errors"
        } else {
            "Log"
        };
        let count = match shown.len() {
            1 => "1 notice".to_owned(),
            count => format!("{count} notices"),
        };
        menu::boxed(buffer, area, &menu::rule(title, &count, inner), &lines);
        let content_area = crate::cursor::box_content(area);
        let cursor = crate::cursor::navigation_at(buffer, content_area, active_row);
        (cadence, cursor)
    }

    fn page(
        &mut self,
        shown: &[&Notice],
        at: usize,
        inner: usize,
        room: usize,
        wall: SystemTime,
        cadence: &mut Cadence,
    ) -> (Vec<Line<'static>>, usize) {
        assert!(at < shown.len(), "the cursor is on a shown notice");
        assert!(room > 0, "the window has room for a notice");
        let entry_width = inner.saturating_sub(moonlight::SELECTION_GUTTER);
        let under = entry(shown[at], entry_width, wall);
        if under.len() > room {
            let hidden = under.len() - room;
            let skipped = match self.scroll {
                Scroll::Top => 0,
                Scroll::Bottom => hidden,
                Scroll::Down(lines) => lines.min(hidden),
            };
            self.scroll = Scroll::Down(skipped);
            (self.above, self.below) = (skipped, hidden - skipped);
            self.top = Some(shown[at].mark());
            cadence.age(shown[at].at().system, wall);
            let lines: Vec<Line<'static>> = under
                .into_iter()
                .skip(skipped)
                .take(room)
                .enumerate()
                .map(|(offset, line)| {
                    let state = if offset == 0 {
                        moonlight::SelectionState::Focused
                    } else {
                        moonlight::SelectionState::None
                    };
                    moonlight::selection_line(line, state, menu::BOX_HIGHLIGHT)
                })
                .collect();
            assert_eq!(lines.len(), room, "a tall entry fills the window");
            return (lines, 0);
        }
        self.unscroll();
        let top = self
            .top
            .and_then(|mark| shown.iter().position(|notice| notice.mark() == mark))
            .unwrap_or(0)
            .min(at);
        let mut above = vec![under];
        let mut taken = above[0].len();
        let mut first = at;
        while first > top {
            let before = entry(shown[first - 1], entry_width, wall);
            if taken + before.len() > room {
                break;
            }
            taken += before.len();
            above.push(before);
            first -= 1;
        }
        assert!(
            above.len() <= room,
            "each entry above the cursor takes a line"
        );
        self.top = Some(shown[first].mark());
        let mut lines: Vec<Line<'static>> = Vec::with_capacity(room);
        let mut active_row = 0usize;
        for (index, entry) in (first..=at).zip(above.into_iter().rev()) {
            cadence.age(shown[index].at().system, wall);
            assert!(
                lines.len() + entry.len() <= room,
                "an entry above the cursor shows whole"
            );
            if index == at {
                active_row = lines.len();
            }
            for (offset, line) in entry.into_iter().enumerate() {
                let (state, ground) = if index == at {
                    (
                        if offset == 0 {
                            moonlight::SelectionState::Focused
                        } else {
                            moonlight::SelectionState::None
                        },
                        menu::BOX_HIGHLIGHT,
                    )
                } else {
                    (
                        moonlight::SelectionState::None,
                        ratatui::style::Color::Reset,
                    )
                };
                lines.push(moonlight::selection_line(line, state, ground));
            }
        }
        for notice in shown.iter().skip(at + 1) {
            let below = entry(notice, entry_width, wall);
            if lines.len() + below.len() > room {
                break;
            }
            cadence.age(notice.at().system, wall);
            lines.extend(below.into_iter().map(|line| {
                moonlight::selection_line(
                    line,
                    moonlight::SelectionState::None,
                    ratatui::style::Color::Reset,
                )
            }));
        }
        assert!(lines.len() <= room, "the page fits the window's room");
        (lines, active_row)
    }

    fn shown<'n>(&self, notices: &'n Notices) -> Vec<&'n Notice> {
        notices
            .log()
            .filter(|notice| !self.errors_only || notice.level() == Level::Error)
            .collect()
    }

    fn at(&self, shown: &[&Notice]) -> Option<usize> {
        if shown.is_empty() {
            return None;
        }
        let kept = self
            .cursor
            .and_then(|mark| shown.iter().position(|notice| notice.mark() == mark));
        Some(kept.unwrap_or(0))
    }

    fn unscroll(&mut self) {
        self.scroll = Scroll::Top;
        (self.above, self.below) = (0, 0);
    }

    fn step(&mut self, notices: &Notices, by: isize) {
        let shown = self.shown(notices);
        let Some(at) = self.at(&shown) else {
            return;
        };
        let to = at.saturating_add_signed(by).min(shown.len() - 1);
        assert!(
            to.abs_diff(at) <= by.unsigned_abs(),
            "the cursor moves no further than asked"
        );
        if to == at {
            return;
        }
        self.unscroll();
        self.cursor = Some(shown[to].mark());
        if to < at {
            self.scroll = Scroll::Bottom;
        }
        assert_eq!(
            self.at(&shown),
            Some(to),
            "the cursor lands where it stepped"
        );
    }

    fn first(&mut self, notices: &Notices) {
        self.unscroll();
        let shown = self.shown(notices);
        self.cursor = shown.first().map(|notice| notice.mark());
        let first = (!shown.is_empty()).then_some(0);
        assert_eq!(self.at(&shown), first, "the cursor is on the newest");
    }

    fn last(&mut self, notices: &Notices) {
        self.unscroll();
        let shown = self.shown(notices);
        self.cursor = shown.last().map(|notice| notice.mark());
        let last = shown.len().checked_sub(1);
        assert_eq!(self.at(&shown), last, "the cursor is on the oldest");
    }
}

fn entry(notice: &Notice, inner: usize, wall: SystemTime) -> Vec<Line<'static>> {
    let age = sidebar::age(notice.at().system, wall);
    let level = notice.level();
    let head = vec![
        Span::styled(
            format!(" {age:>AGE_WIDTH$} "),
            Style::new().fg(moonlight::MUTE),
        ),
        Span::styled(
            format!("{:<LEVEL_WIDTH$}", level.name()),
            Style::new().fg(level.colour()).add_modifier(Modifier::BOLD),
        ),
    ];
    let indent: usize = head.iter().map(|span| span.content.width()).sum();
    let text = menu::wrap(
        notice.text(),
        inner.saturating_sub(indent).max(3),
        Style::new().fg(moonlight::TEXT),
    );
    let mut lines = Vec::with_capacity(text.len());
    for (at, line) in text.into_iter().enumerate() {
        let lead = if at == 0 {
            head.clone()
        } else {
            vec![Span::raw(" ".repeat(indent))]
        };
        lines.push(Line::from([lead, line.spans].concat()));
    }
    assert!(!lines.is_empty(), "a notice says something");
    lines
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use crossterm::event::KeyModifiers;

    use super::*;
    use crate::clock::Moment;

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    fn moment(seconds: u64) -> Moment {
        let by = Duration::from_secs(seconds);
        Moment {
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000) + by,
            steady: *START + by,
        }
    }

    fn said(text: &str) -> lune_protocol::said::Said {
        lune_protocol::said::Said::new(text.to_owned()).unwrap()
    }

    fn notices() -> Notices {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Warn, said("folds: unread"));
        notices.clock(moment(10));
        notices.push(Level::Error, said("width: denied"));
        notices.clock(moment(20));
        notices.push(Level::Info, said("nothing needs you"));
        notices
    }

    fn press(window: &mut LogWindow, notices: &Notices, code: KeyCode) -> Keyed {
        window.key(&KeyEvent::new(code, KeyModifiers::NONE), notices)
    }

    fn drawn(window: &mut LogWindow, notices: &Notices, area: Rect) -> Vec<String> {
        let mut buffer = Buffer::empty(area);
        let _ = window.draw(&mut buffer, area, notices, moment(30).system);
        (area.y..area.bottom())
            .map(|y| {
                let row = (area.x..area.right()).map(|x| buffer[(x, y)].symbol());
                row.collect::<String>().trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn selected_notice_stands_out_from_the_next_entry() {
        let area = Rect::new(0, 0, 60, 10);
        let mut buffer = Buffer::empty(area);
        let _ = LogWindow::default().draw(&mut buffer, area, &notices(), moment(30).system);
        assert_ne!(buffer[(5, 2)].bg, buffer[(5, 3)].bg);
        moonlight::assert_buffer_contrast(&buffer, "log entries");
    }

    #[test]
    fn the_log_lists_every_notice_newest_first_with_age_and_level() {
        let notices = notices();
        let lines = drawn(&mut LogWindow::default(), &notices, Rect::new(0, 0, 60, 10));
        let said: Vec<&str> = lines
            .iter()
            .map(|line| line.trim_matches(|c| c == '│' || c == ' '))
            .filter(|line| line.contains(':') || line.contains("needs"))
            .collect();
        assert_eq!(
            said,
            [
                "▸  10s info  nothing needs you",
                "20s error width: denied",
                "30s warn  folds: unread",
            ],
            "{lines:#?}"
        );
        assert!(lines[1].contains("Log"), "{lines:#?}");
        assert!(lines[1].contains("3 notices"), "{lines:#?}");
    }

    #[test]
    fn y_yanks_the_entry_under_the_cursor() {
        let notices = notices();
        let mut window = LogWindow::default();
        assert_eq!(
            press(&mut window, &notices, KeyCode::Char('y')),
            Keyed::Yank("2023-11-14T22:13:40.000Z info nothing needs you".to_owned())
        );
        assert_eq!(
            press(&mut window, &notices, KeyCode::Char('j')),
            Keyed::Nothing
        );
        assert_eq!(
            window.yank(&notices).as_deref(),
            Some("2023-11-14T22:13:30.000Z error width: denied")
        );
        let _ = press(&mut window, &notices, KeyCode::Char('G'));
        let _ = press(&mut window, &notices, KeyCode::Down);
        assert_eq!(
            window.yank(&notices).as_deref(),
            Some("2023-11-14T22:13:20.000Z warn folds: unread")
        );
        let _ = press(&mut window, &notices, KeyCode::Char('g'));
        let _ = press(&mut window, &notices, KeyCode::Up);
        assert_eq!(
            window.yank(&notices).as_deref(),
            Some("2023-11-14T22:13:40.000Z info nothing needs you")
        );
    }

    #[test]
    fn e_shows_errors_only_and_back() {
        let notices = notices();
        let mut window = LogWindow::default();
        let _ = press(&mut window, &notices, KeyCode::Char('e'));
        let lines = drawn(&mut window, &notices, Rect::new(0, 0, 60, 10)).join("\n");
        assert!(lines.contains("width: denied"), "{lines}");
        assert!(!lines.contains("folds: unread"), "{lines}");
        assert!(!lines.contains("nothing needs you"), "{lines}");
        assert_eq!(
            window.yank(&notices).as_deref(),
            Some("2023-11-14T22:13:30.000Z error width: denied")
        );
        let _ = press(&mut window, &notices, KeyCode::Char('e'));
        let lines = drawn(&mut window, &notices, Rect::new(0, 0, 60, 10)).join("\n");
        assert!(lines.contains("folds: unread"), "{lines}");
    }

    #[test]
    fn esc_and_q_close_the_window() {
        let notices = notices();
        for code in [KeyCode::Esc, KeyCode::Char('q')] {
            assert_eq!(
                press(&mut LogWindow::default(), &notices, code),
                Keyed::Close
            );
        }
    }

    #[test]
    fn an_empty_log_says_so_and_yanks_nothing() {
        let notices = Notices::new(moment(0));
        let mut window = LogWindow::default();
        assert_eq!(
            press(&mut window, &notices, KeyCode::Char('y')),
            Keyed::Nothing
        );
        let lines = drawn(&mut window, &notices, Rect::new(0, 0, 60, 10)).join("\n");
        assert!(lines.contains("no notices in this lune yet"), "{lines}");
    }

    #[test]
    fn the_window_scrolls_to_keep_the_cursor_shown() {
        let mut notices = Notices::new(moment(0));
        for n in 0..20 {
            notices.push(Level::Error, said(&format!("failure {n}")));
        }
        let mut window = LogWindow::default();
        let _ = press(&mut window, &notices, KeyCode::Char('G'));
        let lines = drawn(&mut window, &notices, Rect::new(0, 0, 60, 10)).join("\n");
        assert!(lines.contains("failure 0"), "{lines}");
        assert!(!lines.contains("failure 19"), "{lines}");
    }

    #[test]
    fn an_entry_taller_than_the_window_scrolls_rather_than_being_cut() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Warn, said("folds: unread"));
        let words: Vec<String> = (0..40).map(|n| format!("word{n:02}")).collect();
        notices.push(Level::Error, said(&words.join(" ")));
        let mut window = LogWindow::default();
        let area = Rect::new(0, 0, 30, 10);
        let mut seen = String::new();
        let mut presses = 0;
        loop {
            let lines = drawn(&mut window, &notices, area).join("\n");
            seen.push_str(&lines);
            if lines.contains("folds: unread") {
                break;
            }
            assert!(presses < 40, "j reaches the next entry: {lines}");
            let _ = press(&mut window, &notices, KeyCode::Char('j'));
            presses += 1;
        }
        assert!(presses > 1, "the tall entry scrolled line by line");
        for word in &words {
            assert!(seen.contains(word.as_str()), "{word} shows: {seen}");
        }
        let _ = press(&mut window, &notices, KeyCode::Char('k'));
        let back = drawn(&mut window, &notices, area).join("\n");
        assert!(
            back.contains("word39"),
            "k comes back to its last line: {back}"
        );
        assert!(!back.contains("word00"), "{back}");
        assert_eq!(
            window.yank(&notices).map(|line| line.ends_with("word39")),
            Some(true),
            "y yanks the whole entry"
        );
    }

    #[test]
    fn the_window_fits_only_where_it_has_room() {
        assert!(fits(Rect::new(0, 0, WIDTH_MIN, HEIGHT_MIN + 2 * MARGIN)));
        assert!(!fits(Rect::new(0, 0, WIDTH_MIN - 1, 40)));
        assert!(!fits(Rect::new(0, 0, 80, HEIGHT_MIN + 2 * MARGIN - 1)));
    }

    #[test]
    fn a_notice_said_while_the_log_is_open_leaves_its_page_in_place() {
        let mut notices = Notices::new(moment(0));
        for n in 0..20 {
            notices.push(Level::Error, said(&format!("failure {n}")));
        }
        let mut window = LogWindow::default();
        let area = Rect::new(0, 0, 60, 10);
        let _ = press(&mut window, &notices, KeyCode::Char('G'));
        let _ = drawn(&mut window, &notices, area);
        let _ = press(&mut window, &notices, KeyCode::Char('k'));
        let _ = press(&mut window, &notices, KeyCode::Char('k'));
        let before = drawn(&mut window, &notices, area).join("\n");
        assert!(before.contains("failure 0"), "{before}");
        assert!(!before.contains("failure 5"), "{before}");
        notices.push(Level::Error, said("failure 20"));
        let after = drawn(&mut window, &notices, area).join("\n");
        assert!(after.contains("failure 0"), "{after}");
        assert!(!after.contains("failure 5"), "{after}");
        assert_eq!(
            window
                .yank(&notices)
                .map(|line| line.ends_with(" failure 2")),
            Some(true)
        );
    }
}

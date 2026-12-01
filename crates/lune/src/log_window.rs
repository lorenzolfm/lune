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

const CHROME: u16 = 3;

const AGE_WIDTH: usize = 3;

const LEVEL_WIDTH: usize = 5;

const _: () = assert!(HEIGHT_MIN > CHROME, "the window has room for a notice");

#[derive(Debug, Default)]
pub struct LogWindow {
    cursor: Option<Mark>,
    errors_only: bool,
    top: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogCommand {
    Open,
    Close,
    Yank,
    Dismiss,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Close,
    Yank(String),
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
            KeyCode::Down | KeyCode::Char('j') => self.step(notices, 1),
            KeyCode::Up | KeyCode::Char('k') => self.step(notices, -1),
            KeyCode::Home | KeyCode::Char('g') => self.end(notices, false),
            KeyCode::End | KeyCode::Char('G') => self.end(notices, true),
            KeyCode::Char('e') => self.errors_only = !self.errors_only,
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
    ) -> Cadence {
        let mut cadence = Cadence::default();
        let width = over.width.min(WIDTH_MAX);
        let height = over.height.saturating_sub(2 * MARGIN);
        if width < WIDTH_MIN || height < HEIGHT_MIN {
            return cadence;
        }
        let area = Rect::new(
            over.x + (over.width - width) / 2,
            over.y + MARGIN,
            width,
            height,
        );
        let inner = usize::from(width - 2);
        let room = usize::from(height - CHROME);
        let shown = self.shown(notices);
        let entries: Vec<Vec<Line<'static>>> = shown
            .iter()
            .map(|notice| entry(notice, inner, wall))
            .collect();
        let mut lines: Vec<Line<'static>> = Vec::new();
        match self.at(&shown) {
            None => {
                let nothing = if self.errors_only {
                    "no errors in this lune"
                } else {
                    "no notices in this lune yet"
                };
                lines.extend(menu::wrap(nothing, inner, Style::new().fg(moonlight::MUTE)));
            }
            Some(at) => {
                self.top = self.top.min(at);
                while self.top < at && taken(&entries[self.top..=at]) > room {
                    self.top += 1;
                }
                for (index, entry) in entries.iter().enumerate().skip(self.top) {
                    let fits = lines.len() + entry.len() <= room;
                    if !fits && index != at {
                        break;
                    }
                    cadence.age(shown[index].at().system, wall);
                    let lit = index == at;
                    for line in entry.iter().take(room - lines.len()) {
                        let line = line.clone();
                        lines.push(if lit {
                            line.patch_style(Style::new().bg(sidebar::LIT))
                        } else {
                            line
                        });
                    }
                    if !fits {
                        break;
                    }
                }
            }
        }
        assert!(
            lines.len() <= room.max(1),
            "the window's lines fit its room"
        );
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
        cadence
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

    fn step(&mut self, notices: &Notices, by: isize) {
        let shown = self.shown(notices);
        let Some(at) = self.at(&shown) else {
            return;
        };
        let to = at.saturating_add_signed(by).min(shown.len() - 1);
        self.cursor = Some(shown[to].mark());
    }

    fn end(&mut self, notices: &Notices, last: bool) {
        let shown = self.shown(notices);
        let end = if last { shown.last() } else { shown.first() };
        self.cursor = end.map(|notice| notice.mark());
    }
}

fn taken(entries: &[Vec<Line<'static>>]) -> usize {
    entries.iter().map(Vec::len).sum()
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

    fn notices() -> Notices {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Warn, "folds: unread".to_owned());
        notices.clock(moment(10));
        notices.push(Level::Error, "width: denied".to_owned());
        notices.clock(moment(20));
        notices.push(Level::Info, "nothing needs you".to_owned());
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
                "10s info  nothing needs you",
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
            notices.push(Level::Error, format!("failure {n}"));
        }
        let mut window = LogWindow::default();
        let _ = press(&mut window, &notices, KeyCode::Char('G'));
        let lines = drawn(&mut window, &notices, Rect::new(0, 0, 60, 10)).join("\n");
        assert!(lines.contains("failure 0"), "{lines}");
        assert!(!lines.contains("failure 19"), "{lines}");
    }
}

use std::path::Path;
use std::time::SystemTime;

use luned::keys::SingleKeyShortcuts;
use luned::program::Wanted;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use crate::brief::{self, Asking, BoxRoom};
use crate::cadence::Cadence;
use crate::cursor::{self, CursorPlacement};
use crate::host::{Event, Events};
use crate::jobs::{self, Job};
use crate::machines::Machine;
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{self, ACCENT, ERROR};

const FOOTER_LINES: usize = 2;

const _: () = assert!(FOOTER_LINES == 2);

#[must_use]
pub fn dim() -> Style {
    Style::new().fg(moonlight::MUTE)
}

#[must_use]
pub fn accent_bold() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

#[must_use]
pub fn warn() -> Style {
    Style::new().fg(moonlight::YELLOW)
}

#[must_use]
pub fn ok() -> Style {
    Style::new().fg(moonlight::GREEN)
}

#[must_use]
pub fn error() -> Style {
    Style::new().fg(ERROR)
}

#[must_use]
pub fn y_hint(shortcuts: SingleKeyShortcuts) -> Hint {
    menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y'))
}

#[must_use]
pub fn yank_footer(shortcuts: SingleKeyShortcuts) -> Vec<(Hint, &'static str)> {
    vec![(y_hint(shortcuts), "Yank link"), (Hint::Esc, "Close")]
}

fn target_header(target: &str, on: &Machine) -> String {
    match on {
        Machine::Local => target.to_owned(),
        Machine::Remote(machine) => format!("{target} on {machine}"),
    }
}

fn fit_lines(
    mut header: Vec<Line<'static>>,
    mut body: Vec<Line<'static>>,
    room: usize,
) -> Vec<Line<'static>> {
    let header_room = header.len().min(room);
    header.truncate(header_room);
    assert!(header.len() <= room);
    let body_room = room.saturating_sub(header.len());
    body.truncate(body_room);
    let mut lines = Vec::with_capacity(header.len() + body.len());
    lines.extend(header);
    lines.extend(body);
    assert!(lines.len() <= room);
    lines
}

enum Interaction {
    Navigation,
    Spinner,
    TextCursor { row: usize, column: u16 },
}

#[must_use]
pub struct Content {
    lines: Vec<Line<'static>>,
    interaction: Interaction,
}

pub struct Frame {
    box_room: BoxRoom,
    target: String,
    right: String,
}

impl Frame {
    #[must_use]
    pub fn open(over: Rect, target: String, on: &Machine) -> Option<Self> {
        let box_room = BoxRoom::of(over)?;
        let right = target_header(&target, on);
        Some(Self {
            box_room,
            target,
            right,
        })
    }

    #[must_use]
    pub const fn inner(&self) -> usize {
        self.box_room.inner()
    }

    #[must_use]
    pub const fn content_room(&self) -> usize {
        self.box_room.room().saturating_sub(FOOTER_LINES)
    }

    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    #[must_use]
    pub fn right(&self) -> &str {
        &self.right
    }

    fn is_spinner_visible(&self, body: &[Line<'static>], header_len: usize) -> bool {
        self.inner() > 0 && !body.is_empty() && self.content_room() > header_len
    }

    pub fn waiting(&self, message: &str, wall: SystemTime) -> Content {
        let header = menu::wrap(&self.right, self.inner(), accent_bold());
        self.waiting_lines(header, message, wall)
    }

    pub fn waiting_headed(&self, header_text: &str, message: &str, wall: SystemTime) -> Content {
        let header = menu::wrap(header_text, self.inner(), accent_bold());
        self.waiting_lines(header, message, wall)
    }

    fn waiting_lines(
        &self,
        header: Vec<Line<'static>>,
        message: &str,
        wall: SystemTime,
    ) -> Content {
        let body = menu::waiting(message, self.inner(), dim(), sidebar::frame(wall));
        let spinner_visible = self.is_spinner_visible(&body, header.len());
        let lines = fit_lines(header, body, self.content_room());
        let interaction = if spinner_visible {
            assert!(self.inner() > 0);
            assert_ne!(lines.len(), 0);
            Interaction::Spinner
        } else {
            Interaction::Navigation
        };
        Content { lines, interaction }
    }

    pub fn failed(&self, why: &str) -> Content {
        let header = menu::wrap(&self.right, self.inner(), accent_bold());
        let body = brief::paragraphs(why, self.inner(), error());
        self.fitted(header, body)
    }

    pub fn fitted(&self, header: Vec<Line<'static>>, body: Vec<Line<'static>>) -> Content {
        let lines = fit_lines(header, body, self.content_room());
        Content {
            lines,
            interaction: Interaction::Navigation,
        }
    }

    pub fn fitted_with_cursor(
        &self,
        header: Vec<Line<'static>>,
        mut body: Vec<Line<'static>>,
        mut trailing: Vec<Line<'static>>,
        caret_row: usize,
        caret_column: u16,
    ) -> Content {
        if body.is_empty() {
            assert_eq!(caret_row, 0);
        } else {
            assert!(caret_row < body.len());
        }
        let content_room = self.content_room();
        let header_len = header.len().min(content_room);
        trailing.truncate(content_room.saturating_sub(header_len + 1));
        assert!(header_len + trailing.len() <= content_room);
        let body_room = content_room - header_len - trailing.len();
        let dropped = body.len().saturating_sub(body_room).min(caret_row);
        body.drain(..dropped);
        let mut lines = fit_lines(header, body, header_len + body_room);
        lines.extend(trailing);
        assert!(lines.len() <= content_room);
        Content {
            lines,
            interaction: Interaction::TextCursor {
                row: header_len + caret_row - dropped,
                column: caret_column,
            },
        }
    }

    pub fn finish(
        self,
        buffer: &mut Buffer,
        title: &str,
        content: Content,
        keys: &[(Hint, &str)],
    ) -> (Cadence, Option<CursorPlacement>) {
        assert!(content.lines.len() <= self.content_room());
        if matches!(content.interaction, Interaction::Spinner) {
            assert!(self.inner() > 0);
            assert_ne!(content.lines.len(), 0);
        }
        let mut lines = content.lines;
        lines.push(Line::default());
        lines.push(menu::keys_line(self.inner(), keys));
        if self.box_room.room() >= FOOTER_LINES {
            assert!(lines.len() <= self.box_room.room());
        }
        let box_area = self.box_room.draw(buffer, title, &self.right, &lines);
        let mut cadence = Cadence::default();
        let content_area = cursor::box_content(box_area);
        let cursor = match content.interaction {
            Interaction::Navigation => {
                cursor::navigation_on_row(buffer, content_area, content_area.y)
            }
            Interaction::Spinner => {
                cadence.spin();
                cursor::navigation_on_row(buffer, content_area, content_area.y)
            }
            Interaction::TextCursor { row, column } => {
                CursorPlacement::text_input_at(content_area, row, column)
            }
        };
        (cadence, cursor)
    }
}

pub trait UnpostedOutcome: Sized + Send + 'static {
    fn refused(why: String) -> Self;
    fn in_doubt(why: String) -> Self;
}

impl UnpostedOutcome for luned::ack::Unposted {
    fn refused(why: String) -> Self {
        Self::Refused(why)
    }

    fn in_doubt(why: String) -> Self {
        Self::InDoubt(why)
    }
}

impl UnpostedOutcome for luned::review_post::Unposted {
    fn refused(why: String) -> Self {
        Self::Refused(why)
    }

    fn in_doubt(why: String) -> Self {
        Self::InDoubt(why)
    }
}

pub fn inspect_on_slot<Request, T, A, W>(
    request: Request,
    luned: &Path,
    events: &Events,
    start: impl FnOnce(Request) -> (Machine, A, W),
) -> Result<Asking, (Request, jobs::Busy)>
where
    T: 'static,
    A: FnOnce(Result<T, String>) -> Event + Send + 'static,
    W: FnOnce(&mut Luned, &Wanted) -> Option<Result<T, String>> + Send + 'static,
{
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Err((request, busy)),
    };
    let (on, answer, work) = start(request);
    let luned = luned.to_path_buf();
    Ok(Asking::on_slot_due(
        slot,
        events,
        answer,
        move |wanted, due| {
            let Some(connected) = Luned::at_wanted(&luned, &on, reach::ANSWER, wanted) else {
                due.forgone();
                return;
            };
            let inspected = match connected {
                Ok(mut daemon) => {
                    let Some(inspected) = work(&mut daemon, wanted) else {
                        due.forgone();
                        return;
                    };
                    inspected
                }
                Err(why) => Err(why),
            };
            due.pay(inspected);
        },
    ))
}

pub fn submit_on_slot<Request, T, E, A, W>(
    request: Request,
    luned: &Path,
    events: &Events,
    start: impl FnOnce(Request) -> (Machine, A, W),
) -> Result<Job, (Request, jobs::Busy)>
where
    T: 'static,
    E: UnpostedOutcome,
    A: FnOnce(Result<T, E>) -> Event + Send + 'static,
    W: FnOnce(&mut Luned) -> Result<T, E> + Send + 'static,
{
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Err((request, busy)),
    };
    let (on, answer, work) = start(request);
    let luned = luned.to_path_buf();
    Ok(slot.run_due(
        events,
        move |posted: Result<Result<T, E>, String>| {
            let posted = posted.unwrap_or_else(|why| Err(E::in_doubt(why)));
            answer(posted)
        },
        move |due| {
            let posted = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut daemon) => work(&mut daemon),
                Err(why) => Err(E::refused(why)),
            };
            due.pay(Ok(posted));
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::CursorRole;

    fn lines(count: usize, prefix: &str) -> Vec<Line<'static>> {
        (0..count)
            .map(|index| Line::from(format!("{prefix}{index}")))
            .collect()
    }

    fn buffer_text(buffer: &Buffer, area: Rect) -> String {
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn fit_lines_truncates_header_and_body_within_room() {
        let fitted = fit_lines(lines(2, "h"), lines(5, "b"), 4);
        assert_eq!(fitted.len(), 4);
        assert_eq!(fitted[0].to_string(), "h0");
        assert_eq!(fitted[1].to_string(), "h1");
        assert_eq!(fitted[2].to_string(), "b0");
        assert_eq!(fitted[3].to_string(), "b1");

        let header_only = fit_lines(lines(5, "h"), lines(3, "b"), 2);
        assert_eq!(header_only.len(), 2);
        assert_eq!(header_only[0].to_string(), "h0");
        assert_eq!(header_only[1].to_string(), "h1");

        let zero_room = fit_lines(lines(2, "h"), lines(2, "b"), 0);
        assert_eq!(zero_room.len(), 0);
    }

    #[test]
    fn waiting_spins_only_when_spinner_fits_within_frame() {
        let normal_area = Rect::new(0, 0, 80, 12);
        let frame = Frame::open(normal_area, "owner/repo#1".to_owned(), &Machine::Local)
            .expect("normal area opens");
        let content = frame.waiting("Checking…", SystemTime::UNIX_EPOCH);
        let mut buffer = Buffer::empty(normal_area);
        let (cadence, cursor) =
            frame.finish(&mut buffer, "Test", content, &[(Hint::Esc, "Cancel")]);
        assert!(cadence.spinning());
        assert_eq!(
            cursor.expect("navigation cursor").role,
            CursorRole::NavigationRow
        );

        let tight_width_area = Rect::new(0, 0, 2, 12);
        let tight_width = Frame::open(tight_width_area, "owner/repo#1".to_owned(), &Machine::Local)
            .expect("width 2 opens");
        let content = tight_width.waiting("Checking…", SystemTime::UNIX_EPOCH);
        let mut buffer = Buffer::empty(tight_width_area);
        let (cadence, _) =
            tight_width.finish(&mut buffer, "Test", content, &[(Hint::Esc, "Cancel")]);
        assert!(!cadence.spinning());

        let tight_height_area = Rect::new(0, 0, 80, 5);
        let tight_height = Frame::open(
            tight_height_area,
            "owner/repo#1".to_owned(),
            &Machine::Local,
        )
        .expect("height 5 opens with 1 content row");
        assert_eq!(tight_height.content_room(), 1);
        let content = tight_height.waiting("Checking…", SystemTime::UNIX_EPOCH);
        let mut buffer = Buffer::empty(tight_height_area);
        let (cadence, _) =
            tight_height.finish(&mut buffer, "Test", content, &[(Hint::Esc, "Cancel")]);
        assert!(!cadence.spinning());
    }

    #[test]
    fn fitted_with_cursor_keeps_footer_visible_and_places_text_cursor() {
        let area = Rect::new(0, 0, 80, 10);
        let frame =
            Frame::open(area, "owner/repo#1".to_owned(), &Machine::Local).expect("area opens");
        assert_eq!(frame.content_room(), 6);
        let content = frame.fitted_with_cursor(
            lines(1, "h"),
            lines(10, "b"),
            vec![Line::default(), Line::from("err")],
            8,
            4,
        );
        let mut buffer = Buffer::empty(area);
        let (cadence, cursor) =
            frame.finish(&mut buffer, "Test", content, &[(Hint::Esc, "Cancel")]);
        assert!(!cadence.spinning());
        let cursor = cursor.expect("text cursor placed");
        assert_eq!(cursor.role, CursorRole::TextInput);
        let rendered = buffer_text(&buffer, area);
        assert!(rendered.contains("err"), "{rendered}");
        assert!(rendered.contains("Cancel"), "{rendered}");

        let tiny_area = Rect::new(0, 0, 80, 4);
        let tiny_frame = Frame::open(tiny_area, "owner/repo#1".to_owned(), &Machine::Local)
            .expect("height 4 opens with zero content room");
        assert_eq!(tiny_frame.content_room(), 0);
        let content =
            tiny_frame.fitted_with_cursor(lines(2, "h"), lines(5, "b"), lines(2, "e"), 3, 2);
        let mut tiny_buffer = Buffer::empty(tiny_area);
        let (_, _) = tiny_frame.finish(&mut tiny_buffer, "Test", content, &[(Hint::Esc, "Cancel")]);
        let rendered = buffer_text(&tiny_buffer, tiny_area);
        assert!(rendered.contains("Cancel"), "{rendered}");
    }

    #[test]
    fn y_hint_and_yank_footer_fall_back_when_single_key_shortcuts_disabled() {
        assert_eq!(y_hint(SingleKeyShortcuts::Enabled), Hint::Char('y'));
        assert_eq!(y_hint(SingleKeyShortcuts::Alt), Hint::Alt('y'));
        assert_eq!(y_hint(SingleKeyShortcuts::Disabled), Hint::Ctrl('y'));

        assert_eq!(
            yank_footer(SingleKeyShortcuts::Enabled),
            vec![(Hint::Char('y'), "Yank link"), (Hint::Esc, "Close")]
        );
        assert_eq!(
            yank_footer(SingleKeyShortcuts::Alt),
            vec![(Hint::Alt('y'), "Yank link"), (Hint::Esc, "Close")]
        );
        assert_eq!(
            yank_footer(SingleKeyShortcuts::Disabled),
            vec![(Hint::Ctrl('y'), "Yank link"), (Hint::Esc, "Close")]
        );
    }

    #[test]
    fn frame_open_handles_zero_height_and_tight_width() {
        assert!(
            Frame::open(
                Rect::new(0, 0, 80, 0),
                "owner/repo#1".to_owned(),
                &Machine::Local
            )
            .is_none()
        );
        assert!(
            Frame::open(
                Rect::new(0, 0, 80, 1),
                "owner/repo#1".to_owned(),
                &Machine::Local
            )
            .is_none()
        );
        assert!(
            Frame::open(
                Rect::new(0, 0, 1, 20),
                "owner/repo#1".to_owned(),
                &Machine::Local
            )
            .is_none()
        );

        let tight_width = Frame::open(
            Rect::new(0, 0, 2, 20),
            "owner/repo#1".to_owned(),
            &Machine::Local,
        )
        .expect("width 2 opens with zero inner width");
        assert_eq!(tight_width.inner(), 0);

        let tight_height = Frame::open(
            Rect::new(0, 0, 80, 2),
            "owner/repo#1".to_owned(),
            &Machine::Local,
        )
        .expect("height 2 opens with zero content room");
        assert_eq!(tight_height.content_room(), 0);
    }

    #[test]
    fn slot_helpers_return_request_without_starting_when_pool_is_full() {
        type InspectAnswer = fn(Result<(), String>) -> Event;
        type InspectWork = fn(&mut Luned, &Wanted) -> Option<Result<(), String>>;
        type SubmitAnswer = fn(Result<(), luned::ack::Unposted>) -> Event;
        type SubmitWork = fn(&mut Luned) -> Result<(), luned::ack::Unposted>;

        let (events, _heard) = crate::host::events();
        let path = Path::new("/nonexistent");

        let inspect_err = jobs::with_full_pool(|| {
            inspect_on_slot(
                42_u64,
                path,
                &events,
                |_| -> (Machine, InspectAnswer, InspectWork) {
                    unreachable!("start is not called when pool is full")
                },
            )
        })
        .expect_err("full pool rejects inspect");
        assert_eq!(inspect_err.0, 42);

        let submit_result = jobs::with_full_pool(|| {
            submit_on_slot(
                99_u64,
                path,
                &events,
                |_| -> (Machine, SubmitAnswer, SubmitWork) {
                    unreachable!("start is not called when pool is full")
                },
            )
        });
        assert_eq!(submit_result.err().map(|(request, _)| request), Some(99));
    }
}

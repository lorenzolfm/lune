use std::path::Path;
use std::time::SystemTime;

use luned::keys::SingleKeyShortcuts;
use luned::program::Wanted;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use crate::brief::{self, Asking};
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
pub fn target_header(target: &str, on: &Machine) -> String {
    match on {
        Machine::Local => target.to_owned(),
        Machine::Remote(machine) => format!("{target} on {machine}"),
    }
}

#[must_use]
pub fn y_hint(shortcuts: SingleKeyShortcuts) -> Hint {
    menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y'))
}

#[must_use]
pub fn yank_footer(shortcuts: SingleKeyShortcuts) -> Vec<(Hint, &'static str)> {
    vec![(y_hint(shortcuts), "Yank link"), (Hint::Esc, "Close")]
}

#[must_use]
pub fn is_spinner_visible(
    inner: usize,
    body: &[Line<'static>],
    content_room: usize,
    header_len: usize,
) -> bool {
    inner > 0 && !body.is_empty() && content_room > header_len
}

pub fn append_fitted(
    out: &mut Vec<Line<'static>>,
    mut header: Vec<Line<'static>>,
    mut body: Vec<Line<'static>>,
    room: usize,
) {
    let initial_len = out.len();
    let header_room = header.len().min(room);
    header.truncate(header_room);
    assert!(header.len() <= room);
    let body_room = room.saturating_sub(header.len());
    body.truncate(body_room);
    out.extend(header);
    out.extend(body);
    assert!(out.len() <= initial_len + room);
}

pub struct Frame {
    over: Rect,
    inner: usize,
    content_room: usize,
    target: String,
    right: String,
    lines: Vec<Line<'static>>,
    spinner_visible: bool,
    text_cursor: Option<(usize, u16)>,
}

impl Frame {
    #[must_use]
    pub fn open(over: Rect, target: String, on: &Machine) -> Option<Self> {
        let (inner, room) = brief::room(over)?;
        let content_room = room.saturating_sub(FOOTER_LINES);
        let right = target_header(&target, on);
        Some(Self {
            over,
            inner,
            content_room,
            target,
            right,
            lines: Vec::new(),
            spinner_visible: false,
            text_cursor: None,
        })
    }

    #[must_use]
    pub fn inner(&self) -> usize {
        self.inner
    }

    #[must_use]
    pub fn content_room(&self) -> usize {
        self.content_room
    }

    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    #[must_use]
    pub fn right(&self) -> &str {
        &self.right
    }

    pub fn push_waiting(&mut self, message: &str, wall: SystemTime) {
        let header = menu::wrap(&self.right, self.inner, accent_bold());
        self.push_waiting_lines(header, message, wall);
    }

    pub fn push_waiting_headed(&mut self, header_text: &str, message: &str, wall: SystemTime) {
        let header = menu::wrap(header_text, self.inner, accent_bold());
        self.push_waiting_lines(header, message, wall);
    }

    fn push_waiting_lines(&mut self, header: Vec<Line<'static>>, message: &str, wall: SystemTime) {
        let body = menu::waiting(message, self.inner, dim(), sidebar::frame(wall));
        self.spinner_visible =
            is_spinner_visible(self.inner, &body, self.content_room, header.len());
        append_fitted(&mut self.lines, header, body, self.content_room);
    }

    pub fn push_failed(&mut self, why: &str) {
        let header = menu::wrap(&self.right, self.inner, accent_bold());
        let body = brief::paragraphs(why, self.inner, error());
        append_fitted(&mut self.lines, header, body, self.content_room);
    }

    pub fn push_fitted(&mut self, header: Vec<Line<'static>>, body: Vec<Line<'static>>) {
        append_fitted(&mut self.lines, header, body, self.content_room);
    }

    pub fn push_fitted_in(
        &mut self,
        header: Vec<Line<'static>>,
        body: Vec<Line<'static>>,
        room: usize,
    ) {
        append_fitted(&mut self.lines, header, body, room);
    }

    pub fn extend_lines(&mut self, extra: Vec<Line<'static>>) {
        self.lines.extend(extra);
    }

    pub fn set_text_cursor(&mut self, row: usize, col: u16) {
        self.text_cursor = Some((row, col));
    }

    pub fn finish(
        mut self,
        buffer: &mut Buffer,
        title: &str,
        keys: &[(Hint, &str)],
    ) -> (Cadence, Option<CursorPlacement>) {
        self.lines.push(Line::default());
        self.lines.push(menu::keys_line(self.inner, keys));
        let box_area = brief::boxed(buffer, self.over, title, &self.right, &self.lines);
        let mut cadence = Cadence::default();
        if self.spinner_visible {
            cadence.spin();
        }
        let cursor = box_area.and_then(|area| {
            let content_area = cursor::box_content(area);
            if let Some((row, col)) = self.text_cursor {
                CursorPlacement::text_input_at(content_area, row, col)
            } else {
                cursor::navigation_on_row(buffer, content_area, content_area.y)
            }
        });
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

pub fn inspect_on_slot<Req, T, A, W>(
    request: Req,
    luned: &Path,
    events: &Events,
    start: impl FnOnce(Req) -> (Machine, A, W),
) -> Result<Asking, (Req, jobs::Busy)>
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
            let inspected = match Luned::at(&luned, &on, reach::ANSWER) {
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

pub fn submit_on_slot<Req, T, E, A, W>(
    request: Req,
    luned: &Path,
    events: &Events,
    start: impl FnOnce(Req) -> (Machine, A, W),
) -> Result<Job, (Req, jobs::Busy)>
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

    fn lines(count: usize, prefix: &str) -> Vec<Line<'static>> {
        (0..count)
            .map(|idx| Line::from(format!("{prefix}{idx}")))
            .collect()
    }

    #[test]
    fn append_fitted_truncates_header_and_body_within_room() {
        let mut out = vec![Line::from("existing")];
        append_fitted(&mut out, lines(2, "h"), lines(5, "b"), 4);
        assert_eq!(out.len(), 5);
        assert_eq!(out[0].to_string(), "existing");
        assert_eq!(out[1].to_string(), "h0");
        assert_eq!(out[2].to_string(), "h1");
        assert_eq!(out[3].to_string(), "b0");
        assert_eq!(out[4].to_string(), "b1");

        let mut header_only = Vec::new();
        append_fitted(&mut header_only, lines(5, "h"), lines(3, "b"), 2);
        assert_eq!(header_only.len(), 2);
        assert_eq!(header_only[0].to_string(), "h0");
        assert_eq!(header_only[1].to_string(), "h1");

        let mut zero_room = vec![Line::from("keep")];
        append_fitted(&mut zero_room, lines(2, "h"), lines(2, "b"), 0);
        assert_eq!(zero_room.len(), 1);
        assert_eq!(zero_room[0].to_string(), "keep");
    }

    #[test]
    fn is_spinner_visible_checks_width_body_and_remaining_room() {
        let empty = Vec::new();
        let one = lines(1, "s");

        assert!(!is_spinner_visible(0, &one, 5, 1));
        assert!(!is_spinner_visible(40, &empty, 5, 1));
        assert!(!is_spinner_visible(40, &one, 0, 0));
        assert!(!is_spinner_visible(40, &one, 2, 2));
        assert!(!is_spinner_visible(40, &one, 2, 3));
        assert!(is_spinner_visible(40, &one, 3, 2));
        assert!(is_spinner_visible(1, &one, 1, 0));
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
}

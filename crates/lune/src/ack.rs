use std::num::NonZeroU64;
use std::path::Path;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_protocol::github::PullPage;
use luned::ack::{
    AckKind, AckNote, InspectedAck, Inspection, NOTE_BYTES_MAX, PostedAck, Submission, Unposted,
    format_body, is_allowed_note_char, short_sha,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::brief::{self, Asking};
use crate::cadence::Cadence;
use crate::host::{Event, Events};
use crate::jobs::{self, Job};
use crate::machines::Machine;
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{self, ACCENT, ERROR};

const TITLE: &str = "ACK pull request";

const CHECKING: &str = "Reading pull request head from GitHub…";

const PASTE_SCAN_BYTES_MAX: usize = NOTE_BYTES_MAX * 4;

const _: () = assert!(PASTE_SCAN_BYTES_MAX >= NOTE_BYTES_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AckId(NonZeroU64);

impl AckId {
    #[must_use]
    pub fn next(previous: Option<AckId>) -> AckId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(previous) => previous.0.checked_add(1).expect("ack ids do not wrap"),
        };
        AckId(id)
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> AckId {
        AckId(NonZeroU64::new(number).expect("test ack id is non-zero"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Post,
    Yank(String),
    Close,
}

#[derive(Debug)]
pub struct Inspecting {
    number: AckId,
    on: Machine,
    inspection: Inspection,
}

impl Inspecting {
    #[must_use]
    pub fn number(&self) -> AckId {
        self.number
    }

    #[must_use]
    pub fn into_failed(self, why: String) -> Event {
        Event::AckInspected {
            number: self.number,
            inspected: Err(why),
        }
    }
}

#[derive(Debug)]
pub struct Submitting {
    number: AckId,
    on: Machine,
    submission: Submission,
}

impl Submitting {
    #[cfg(test)]
    #[must_use]
    pub fn kind(&self) -> AckKind {
        self.submission.kind()
    }

    #[cfg(test)]
    #[must_use]
    pub fn body(&self) -> String {
        self.submission.body()
    }

    #[must_use]
    pub fn into_refused(self, why: String) -> Event {
        Event::AckPosted {
            number: self.number,
            page: self.submission.page().clone(),
            kind: self.submission.kind(),
            posted: Err(Unposted::Refused(why)),
        }
    }
}

pub fn inspect(
    inspecting: Inspecting,
    luned: &Path,
    events: &Events,
) -> Result<Asking, (Inspecting, jobs::Busy)> {
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Err((inspecting, busy)),
    };
    let Inspecting {
        number,
        on,
        inspection,
    } = inspecting;
    let luned = luned.to_owned();
    Ok(Asking::on_slot_due(
        slot,
        events,
        move |inspected: Result<InspectedAck, String>| Event::AckInspected { number, inspected },
        move |wanted, due| {
            let inspected = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => {
                    let Some(inspected) = luned.inspect_pull_ack(&inspection, wanted) else {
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

pub fn post(
    submitting: Submitting,
    luned: &Path,
    events: &Events,
) -> Result<Job, (Submitting, jobs::Busy)> {
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Err((submitting, busy)),
    };
    let Submitting {
        number,
        on,
        submission,
    } = submitting;
    let page = submission.page().clone();
    let kind = submission.kind();
    let luned = luned.to_owned();
    Ok(slot.run_due(
        events,
        move |posted: Result<Result<PostedAck, Unposted>, String>| {
            let posted = posted.unwrap_or_else(|why| Err(Unposted::InDoubt(why)));
            Event::AckPosted {
                number,
                page,
                kind,
                posted,
            }
        },
        move |due| {
            let posted = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => luned.post_pull_ack(&submission),
                Err(why) => Err(Unposted::Refused(why)),
            };
            due.pay(Ok(posted));
        },
    ))
}

#[derive(Debug)]
struct Draft {
    head: GitOid,
    moved_from: Option<GitOid>,
    kind: AckKind,
    note: String,
}

impl Draft {
    fn new(head: GitOid, moved_from: Option<GitOid>) -> Draft {
        Draft {
            head,
            moved_from,
            kind: AckKind::Ack,
            note: String::new(),
        }
    }

    fn take_owned(&mut self) -> Draft {
        Draft {
            head: self.head.clone(),
            moved_from: self.moved_from.clone(),
            kind: self.kind,
            note: std::mem::take(&mut self.note),
        }
    }
}

#[derive(Debug)]
enum Stage {
    Checking,
    Failed(String),
    HeadMoved { head: GitOid, local_head: GitOid },
    Compose { draft: Draft, error: Option<String> },
    Posting(Draft),
    Posted { posted: PostedAck, yanked: bool },
}

#[derive(Clone, Copy)]
enum Overflow {
    KeepTop,
    KeepBottom,
}

#[derive(Debug)]
pub struct Ack {
    number: AckId,
    on: Machine,
    page: PullPage,
    stage: Stage,
}

impl Ack {
    #[must_use]
    pub fn new(number: AckId, on: Machine, page: PullPage, dir: Dir) -> (Ack, Inspecting) {
        let inspecting = Inspecting {
            number,
            on: on.clone(),
            inspection: Inspection::new(page.clone(), Some(dir)),
        };
        let ack = Ack {
            number,
            on,
            page,
            stage: Stage::Checking,
        };
        (ack, inspecting)
    }

    #[must_use]
    pub fn number(&self) -> AckId {
        self.number
    }

    #[must_use]
    pub fn checking(&self) -> bool {
        matches!(self.stage, Stage::Checking)
    }

    pub fn inspected(&mut self, inspected: Result<InspectedAck, String>) -> bool {
        let Stage::Checking = self.stage else {
            return false;
        };
        self.stage = match inspected {
            Ok(inspected) => {
                assert_eq!(inspected.page, self.page);
                match inspected.head_moved().cloned() {
                    Some(local_head) => {
                        assert_ne!(local_head, inspected.head);
                        Stage::HeadMoved {
                            head: inspected.head,
                            local_head,
                        }
                    }
                    None => Stage::Compose {
                        draft: Draft::new(inspected.head, None),
                        error: None,
                    },
                }
            }
            Err(why) => Stage::Failed(why),
        };
        true
    }

    pub fn start_post(&mut self) -> Option<Submitting> {
        let Stage::Compose { draft, error } = &mut self.stage else {
            return None;
        };
        assert!(draft.note.len() <= NOTE_BYTES_MAX);
        let parsed = match AckNote::parse(&draft.note) {
            Ok(parsed) => parsed,
            Err(why) => {
                *error = Some(why);
                return None;
            }
        };
        let submission = Submission::new(self.page.clone(), draft.head.clone(), draft.kind, parsed);
        assert_eq!(submission.page(), &self.page);
        assert_eq!(submission.head(), &draft.head);
        let draft = draft.take_owned();
        self.stage = Stage::Posting(draft);
        Some(Submitting {
            number: self.number,
            on: self.on.clone(),
            submission,
        })
    }

    pub fn posted(&mut self, posted: Result<PostedAck, Unposted>) {
        let Stage::Posting(draft) = &mut self.stage else {
            return;
        };
        let draft = draft.take_owned();
        self.stage = match posted {
            Ok(posted) => {
                assert_eq!(posted.page, self.page);
                assert_eq!(posted.head, draft.head);
                assert_eq!(posted.kind, draft.kind);
                Stage::Posted {
                    posted,
                    yanked: false,
                }
            }
            Err(Unposted::Refused(why)) => Stage::Compose {
                draft,
                error: Some(why),
            },
            Err(Unposted::InDoubt(why)) => {
                Stage::Failed(format!("ACK may have been posted: {why}"))
            }
        };
    }

    pub fn key(&mut self, key: &KeyEvent) -> Keyed {
        let bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let control = key.modifiers == KeyModifiers::CONTROL;
        if key.code == KeyCode::Char('c') && control {
            return Keyed::Close;
        }
        match &mut self.stage {
            Stage::Checking | Stage::Posting(_) => {
                if key.code == KeyCode::Esc && bare {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            }
            Stage::Failed(_) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) && bare {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            }
            Stage::HeadMoved { head, local_head } => match key.code {
                KeyCode::Char('y' | 'Y') if bare => {
                    let head = head.clone();
                    let local_head = local_head.clone();
                    self.stage = Stage::Compose {
                        draft: Draft::new(head, Some(local_head)),
                        error: None,
                    };
                    Keyed::Nothing
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc if bare => Keyed::Close,
                _ => Keyed::Nothing,
            },
            Stage::Compose { draft, error } => {
                assert!(draft.note.len() <= NOTE_BYTES_MAX);
                if key.code == KeyCode::Esc && bare {
                    return Keyed::Close;
                }
                let newline_key = key.code == KeyCode::Enter
                    && (key.modifiers == KeyModifiers::SHIFT || key.modifiers == KeyModifiers::ALT);
                if newline_key {
                    if draft.note.len() < NOTE_BYTES_MAX {
                        *error = None;
                        draft.note.push('\n');
                    } else {
                        *error = Some(format!("note exceeds {NOTE_BYTES_MAX} bytes"));
                    }
                    assert!(draft.note.len() <= NOTE_BYTES_MAX);
                    return Keyed::Nothing;
                }
                match key.code {
                    KeyCode::Enter if key.modifiers.is_empty() => return Keyed::Post,
                    KeyCode::Tab | KeyCode::BackTab if bare => {
                        draft.kind = draft.kind.toggle();
                    }
                    KeyCode::Backspace if bare => {
                        *error = None;
                        draft.note.pop();
                    }
                    KeyCode::Char('u') if control => {
                        *error = None;
                        draft.note.clear();
                    }
                    KeyCode::Char(c) if bare && is_allowed_note_char(c) => {
                        if draft.note.len() + c.len_utf8() <= NOTE_BYTES_MAX {
                            *error = None;
                            draft.note.push(c);
                        } else {
                            *error = Some(format!("note exceeds {NOTE_BYTES_MAX} bytes"));
                        }
                    }
                    _ => {}
                }
                assert!(draft.note.len() <= NOTE_BYTES_MAX);
                Keyed::Nothing
            }
            Stage::Posted { posted, yanked } => match key.code {
                KeyCode::Char('y' | 'Y') if bare => {
                    *yanked = true;
                    Keyed::Yank(posted.review_url.url().to_owned())
                }
                KeyCode::Enter | KeyCode::Esc if bare => Keyed::Close,
                _ => Keyed::Nothing,
            },
        }
    }

    pub fn paste(&mut self, text: &str) {
        let Stage::Compose { draft, error } = &mut self.stage else {
            return;
        };
        assert!(draft.note.len() <= NOTE_BYTES_MAX);
        let mut appended = false;
        let mut scanned_bytes: usize = 0;
        let mut previous_cr = false;
        for ch in text.chars() {
            scanned_bytes += ch.len_utf8();
            if scanned_bytes > PASTE_SCAN_BYTES_MAX {
                break;
            }
            if previous_cr && ch == '\n' {
                previous_cr = false;
                continue;
            }
            previous_cr = ch == '\r';
            let normalized = if ch == '\r' { '\n' } else { ch };
            if !is_allowed_note_char(normalized) {
                continue;
            }
            if draft.note.len() + normalized.len_utf8() > NOTE_BYTES_MAX {
                break;
            }
            draft.note.push(normalized);
            appended = true;
        }
        if appended {
            *error = None;
        }
        assert!(draft.note.len() <= NOTE_BYTES_MAX);
    }

    pub fn draw(&self, buffer: &mut Buffer, over: Rect, wall: SystemTime) -> Cadence {
        let mut cadence = Cadence::default();
        let Some((inner, room)) = brief::room(over) else {
            return cadence;
        };
        let dim = Style::new().add_modifier(Modifier::DIM);
        let accent_bold = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let warn_style = Style::new().fg(moonlight::YELLOW);
        let ok_style = Style::new().fg(moonlight::GREEN);
        let footer_lines = 2;
        let content_room = room.saturating_sub(footer_lines);
        let target = format!("{}{}", self.page.repository(), self.page.number());
        let right = match &self.on {
            Machine::Local => target.clone(),
            Machine::Remote(machine) => format!("{target} on {machine}"),
        };
        let mut lines = Vec::new();

        let (keys, spinner_visible): (Vec<(Hint, &'static str)>, bool) = match &self.stage {
            Stage::Checking => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = menu::waiting(CHECKING, inner, dim, sidebar::frame(wall));
                let visible = is_spinner_visible(inner, &body, content_room, header.len());
                append_fitted(&mut lines, header, body, content_room, Overflow::KeepTop);
                (vec![(Hint::Esc, "Cancel")], visible)
            }
            Stage::Failed(why) => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = brief::paragraphs(why, inner, Style::new().fg(ERROR));
                append_fitted(&mut lines, header, body, content_room, Overflow::KeepTop);
                (vec![(Hint::Esc, "Close")], false)
            }
            Stage::HeadMoved { head, local_head } => {
                let header = menu::wrap(&right, inner, accent_bold);
                let mut body = Vec::new();
                body.push(Line::default());
                body.extend(brief::paragraphs(
                    "You reviewed one commit and would ACK another.",
                    inner,
                    warn_style.add_modifier(Modifier::BOLD),
                ));
                body.push(Line::default());
                body.extend(brief::paragraphs(
                    &format!(
                        "Worktree is on {} ({local_head}), but {} on GitHub is on {} ({head}).",
                        short_sha(local_head),
                        self.page.number(),
                        short_sha(head),
                    ),
                    inner,
                    warn_style,
                ));
                body.push(Line::default());
                body.extend(brief::paragraphs(
                    &format!("Continue to ACK {}?", short_sha(head)),
                    inner,
                    Style::new(),
                ));
                append_fitted(&mut lines, header, body, content_room, Overflow::KeepTop);
                (
                    vec![(Hint::Char('y'), "Continue"), (Hint::Esc, "Cancel")],
                    false,
                )
            }
            Stage::Compose { draft, error } => {
                let mut header = menu::wrap(
                    &format!("{right}  ({})", short_sha(&draft.head)),
                    inner,
                    accent_bold,
                );
                if let Some(local) = &draft.moved_from {
                    header.extend(menu::wrap(
                        &format!(
                            "Warning: worktree is on {}, ACKing PR head {}.",
                            short_sha(local),
                            short_sha(&draft.head),
                        ),
                        inner,
                        warn_style,
                    ));
                }
                let mut body = Vec::new();
                body.push(Line::default());
                body.push(kind_selector(draft.kind));
                body.push(Line::default());
                if draft.note.is_empty() {
                    body.extend(menu::wrap("› _  (optional note)", inner, dim));
                } else {
                    body.extend(menu::wrap(
                        &format!("› {}_", draft.note),
                        inner,
                        Style::new().fg(ACCENT),
                    ));
                }
                body.push(Line::default());
                body.extend(menu::wrap("COMMENT review:", inner, dim));
                let parsed_note = AckNote::parse(&draft.note)
                    .expect("compose note obeys AckNote bounds and character rules");
                let preview = format_body(draft.kind, &draft.head, parsed_note.as_ref());
                body.extend(brief::paragraphs(&preview, inner, Style::new()));
                if let Some(why) = error {
                    body.push(Line::default());
                    body.extend(brief::paragraphs(why, inner, Style::new().fg(ERROR)));
                }
                append_fitted(&mut lines, header, body, content_room, Overflow::KeepBottom);
                (
                    vec![
                        (Hint::Tab, "ACK / utACK"),
                        (Hint::Enter, "Post COMMENT"),
                        (Hint::Esc, "Cancel"),
                    ],
                    false,
                )
            }
            Stage::Posting(draft) => {
                let header = menu::wrap(
                    &format!("{right}  ({})", short_sha(&draft.head)),
                    inner,
                    accent_bold,
                );
                let message = format!("Posting {} COMMENT review on {target}…", draft.kind);
                let body = menu::waiting(&message, inner, dim, sidebar::frame(wall));
                let visible = is_spinner_visible(inner, &body, content_room, header.len());
                append_fitted(&mut lines, header, body, content_room, Overflow::KeepTop);
                (vec![(Hint::Esc, "Close")], visible)
            }
            Stage::Posted { posted, yanked } => {
                let header = menu::wrap(
                    &format!("Posted {} COMMENT review on {target}", posted.kind),
                    inner,
                    ok_style.add_modifier(Modifier::BOLD),
                );
                let mut body = Vec::new();
                body.push(Line::default());
                body.extend(menu::wrap(
                    &format!("{} {}", posted.kind, posted.head),
                    inner,
                    Style::new(),
                ));
                body.push(Line::default());
                body.extend(menu::wrap(
                    posted.review_url.url(),
                    inner,
                    Style::new().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
                ));
                if *yanked {
                    body.push(Line::default());
                    body.extend(menu::wrap("Link yanked to clipboard.", inner, ok_style));
                }
                append_fitted(&mut lines, header, body, content_room, Overflow::KeepTop);
                (
                    vec![(Hint::Char('y'), "Yank link"), (Hint::Esc, "Close")],
                    false,
                )
            }
        };

        lines.push(Line::default());
        lines.push(menu::keys_line(inner, &keys));
        brief::boxed(buffer, over, TITLE, &right, &lines);
        if spinner_visible {
            cadence.spin();
        }
        cadence
    }
}

fn is_spinner_visible(
    inner: usize,
    body: &[Line<'static>],
    content_room: usize,
    header_len: usize,
) -> bool {
    inner > 0 && !body.is_empty() && content_room > header_len
}

fn kind_selector(kind: AckKind) -> Line<'static> {
    let active = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let inactive = Style::new().add_modifier(Modifier::DIM);
    let (ack_mark, ack_style, utack_mark, utack_style) = match kind {
        AckKind::Ack => ("●", active, "○", inactive),
        AckKind::UtAck => ("○", inactive, "●", active),
    };
    Line::from(vec![
        Span::styled(format!("[{ack_mark}] ACK"), ack_style),
        Span::raw("    "),
        Span::styled(format!("[{utack_mark}] utACK (untested)"), utack_style),
    ])
}

fn append_fitted(
    out: &mut Vec<Line<'static>>,
    mut header: Vec<Line<'static>>,
    mut body: Vec<Line<'static>>,
    room: usize,
    overflow: Overflow,
) {
    let initial_len = out.len();
    let header_room = header.len().min(room);
    header.truncate(header_room);
    assert!(header.len() <= room);
    let body_room = room.saturating_sub(header.len());
    if body.len() > body_room {
        match overflow {
            Overflow::KeepTop => body.truncate(body_room),
            Overflow::KeepBottom => {
                let drop = body.len() - body_room;
                body.drain(..drop);
            }
        }
    }
    out.extend(header);
    out.extend(body);
    assert!(out.len() <= initial_len + room);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn page() -> PullPage {
        PullPage::parse("https://github.com/owner/repo/pull/42").unwrap()
    }

    fn dir() -> Dir {
        Dir::parse("/tmp/worktree").unwrap()
    }

    fn render(ack: &Ack) -> String {
        let area = Rect::new(0, 0, 90, 24);
        let mut buffer = Buffer::empty(area);
        let _ = ack.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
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
    fn matching_head_goes_straight_to_compose_and_toggles_utack_with_note() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        assert!(ack.checking());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(InspectedAck {
            page: page(),
            head: sha.clone(),
            local_head: Some(sha.clone()),
        })));
        assert!(!ack.checking());

        let screen = render(&ack);
        assert!(screen.contains(&format!("ACK {SHA_A}")), "{screen}");
        assert!(!screen.contains("reviewed one commit"), "{screen}");

        assert_eq!(ack.key(&key(KeyCode::Tab)), Keyed::Nothing);
        for ch in "read diff".chars() {
            assert_eq!(ack.key(&key(KeyCode::Char(ch))), Keyed::Nothing);
        }
        let screen = render(&ack);
        assert!(screen.contains("read diff"), "{screen}");
        assert!(screen.contains(&format!("utACK {SHA_A}")), "{screen}");

        assert_eq!(ack.key(&key(KeyCode::Enter)), Keyed::Post);
        let submitting = ack.start_post().expect("starts post");
        assert_eq!(submitting.kind(), AckKind::UtAck);
        assert_eq!(
            submitting.submission.body(),
            format!("read diff\n\nutACK {SHA_A}")
        );
    }

    #[test]
    fn moved_head_shows_warning_and_requires_confirmation_before_compose() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let local = GitOid::parse(SHA_A).unwrap();
        let remote = GitOid::parse(SHA_B).unwrap();
        assert!(ack.inspected(Ok(InspectedAck {
            page: page(),
            head: remote.clone(),
            local_head: Some(local),
        })));

        let screen = render(&ack);
        assert!(
            screen.contains("You reviewed one commit and would ACK another"),
            "{screen}"
        );
        assert!(screen.contains(short_sha(&remote)), "{screen}");

        assert_eq!(ack.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert!(ack.start_post().is_none());

        assert_eq!(ack.key(&key(KeyCode::Char('y'))), Keyed::Nothing);
        let screen = render(&ack);
        assert!(screen.contains(&format!("ACK {SHA_B}")), "{screen}");
        assert_eq!(ack.key(&key(KeyCode::Enter)), Keyed::Post);
        let submitting = ack.start_post().expect("starts post after confirmation");
        assert_eq!(submitting.submission.body(), format!("ACK {SHA_B}"));
    }

    #[test]
    fn posted_review_shows_link_and_yanks_on_y() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        ack.inspected(Ok(InspectedAck {
            page: page(),
            head: sha.clone(),
            local_head: Some(sha.clone()),
        }));
        let _ = ack.start_post().unwrap();
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-999";
        ack.posted(Ok(PostedAck {
            page: page(),
            kind: AckKind::Ack,
            head: sha,
            review_url: luned::ack::ReviewLink::parse(review_url).unwrap(),
        }));

        let screen = render(&ack);
        assert!(screen.contains(review_url), "{screen}");
        assert_eq!(
            ack.key(&key(KeyCode::Char('y'))),
            Keyed::Yank(review_url.to_owned())
        );
        let screen = render(&ack);
        assert!(screen.contains("Link yanked"), "{screen}");
        assert_eq!(ack.key(&key(KeyCode::Esc)), Keyed::Close);
    }

    #[test]
    fn key_rejects_control_chars_and_paste_bounds_note_in_one_pass() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(InspectedAck {
            page: page(),
            head: sha.clone(),
            local_head: Some(sha),
        })));

        assert_eq!(ack.key(&key(KeyCode::Char('\x1b'))), Keyed::Nothing);
        assert_eq!(ack.key(&key(KeyCode::Char('o'))), Keyed::Nothing);
        assert_eq!(ack.key(&key(KeyCode::Char('\0'))), Keyed::Nothing);
        assert_eq!(ack.key(&key(KeyCode::Char('k'))), Keyed::Nothing);
        ack.paste("\r\nline\x07 2\rline 3");

        let screen = render(&ack);
        assert!(screen.contains("ok"), "{screen}");
        assert!(screen.contains("line 2"), "{screen}");
        let submitting = ack.start_post().expect("note remains valid for AckNote");
        assert_eq!(
            submitting.submission.body(),
            format!("ok\nline 2\nline 3\n\nACK {SHA_A}")
        );

        ack.posted(Err(Unposted::Refused("rate limited".to_owned())));
        ack.paste(&"z".repeat(NOTE_BYTES_MAX * 2));
        let Stage::Compose { draft, error } = &ack.stage else {
            panic!("expected Stage::Compose after refusal");
        };
        assert_eq!(draft.note.len(), NOTE_BYTES_MAX);
        assert!(error.is_none());

        let _ = ack.start_post().expect("starts post at NOTE_BYTES_MAX");
        ack.posted(Err(Unposted::Refused("still refused".to_owned())));
        ack.paste("extra");
        let Stage::Compose { draft, error } = &ack.stage else {
            panic!("expected Stage::Compose after second refusal");
        };
        assert_eq!(draft.note.len(), NOTE_BYTES_MAX);
        assert_eq!(error.as_deref(), Some("still refused"));
    }

    #[test]
    fn moved_head_warning_stays_visible_in_short_viewport() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let local = GitOid::parse(SHA_A).unwrap();
        let remote = GitOid::parse(SHA_B).unwrap();
        assert!(ack.inspected(Ok(InspectedAck {
            page: page(),
            head: remote,
            local_head: Some(local),
        })));

        let area = Rect::new(0, 0, 90, 10);
        let mut buffer = Buffer::empty(area);
        let _ = ack.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
        let screen: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("You reviewed one commit and would ACK another"),
            "{screen}"
        );
    }
}

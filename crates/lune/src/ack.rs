use std::num::NonZeroU64;
use std::path::Path;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_protocol::github::PullPage;
use luned::ack::{
    AckKind, AckNote, InspectedAck, Inspection, NOTE_BYTES_MAX, PostedAck, Submission, Unposted,
    format_body, short_sha,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AckId(NonZeroU64);

impl AckId {
    #[must_use]
    pub fn next(previous: Option<AckId>) -> AckId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("ack ids do not wrap"),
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
        move |inspected: Result<Result<InspectedAck, String>, String>| Event::AckInspected {
            number,
            inspected: inspected.and_then(|inspected| inspected),
        },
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
            due.pay(Ok(inspected));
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
enum Stage {
    Checking,
    Failed(String),
    HeadMoved {
        head: GitOid,
        local_head: GitOid,
    },
    Compose {
        head: GitOid,
        moved_from: Option<GitOid>,
        kind: AckKind,
        note: String,
        error: Option<String>,
    },
    Posting {
        head: GitOid,
        moved_from: Option<GitOid>,
        kind: AckKind,
        note: String,
    },
    Posted {
        posted: PostedAck,
        yanked: bool,
    },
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
        if !matches!(self.stage, Stage::Checking) {
            return false;
        }
        self.stage = match inspected {
            Ok(inspected) => match inspected.head_moved().cloned() {
                Some(local_head) => {
                    assert_ne!(local_head, inspected.head);
                    Stage::HeadMoved {
                        head: inspected.head,
                        local_head,
                    }
                }
                None => Stage::Compose {
                    head: inspected.head,
                    moved_from: None,
                    kind: AckKind::Ack,
                    note: String::new(),
                    error: None,
                },
            },
            Err(why) => Stage::Failed(why),
        };
        true
    }

    pub fn start_post(&mut self) -> Option<Submitting> {
        let Stage::Compose {
            head,
            moved_from,
            kind,
            note,
            error,
        } = &mut self.stage
        else {
            return None;
        };
        let parsed = match AckNote::parse(note) {
            Ok(parsed) => parsed,
            Err(why) => {
                *error = Some(why);
                return None;
            }
        };
        let head = head.clone();
        let moved_from = moved_from.clone();
        let kind = *kind;
        let kept_note = std::mem::take(note);
        let submission = Submission::new(self.page.clone(), head.clone(), kind, parsed);
        self.stage = Stage::Posting {
            head,
            moved_from,
            kind,
            note: kept_note,
        };
        Some(Submitting {
            number: self.number,
            on: self.on.clone(),
            submission,
        })
    }

    pub fn posted(&mut self, posted: Result<PostedAck, Unposted>) -> bool {
        let Stage::Posting {
            head,
            moved_from,
            kind,
            note,
        } = &mut self.stage
        else {
            return false;
        };
        let head = head.clone();
        let moved_from = moved_from.clone();
        let kind = *kind;
        let note = std::mem::take(note);
        self.stage = match posted {
            Ok(posted) => Stage::Posted {
                posted,
                yanked: false,
            },
            Err(Unposted::Refused(why)) => Stage::Compose {
                head,
                moved_from,
                kind,
                note,
                error: Some(why),
            },
            Err(Unposted::InDoubt(why)) => {
                Stage::Failed(format!("ACK may have been posted: {why}"))
            }
        };
        true
    }

    pub fn key(&mut self, key: &KeyEvent) -> Keyed {
        let bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let control = key.modifiers == KeyModifiers::CONTROL;
        if key.code == KeyCode::Char('c') && control {
            return Keyed::Close;
        }
        match &mut self.stage {
            Stage::Checking | Stage::Posting { .. } => {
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
                        head,
                        moved_from: Some(local_head),
                        kind: AckKind::Ack,
                        note: String::new(),
                        error: None,
                    };
                    Keyed::Nothing
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc if bare => Keyed::Close,
                _ => Keyed::Nothing,
            },
            Stage::Compose {
                kind, note, error, ..
            } => {
                if key.code == KeyCode::Esc && bare {
                    return Keyed::Close;
                }
                let newline_key = key.code == KeyCode::Enter
                    && (key.modifiers == KeyModifiers::SHIFT || key.modifiers == KeyModifiers::ALT);
                if newline_key {
                    if note.len() < NOTE_BYTES_MAX {
                        *error = None;
                        note.push('\n');
                    }
                    return Keyed::Nothing;
                }
                match key.code {
                    KeyCode::Enter if key.modifiers.is_empty() => return Keyed::Post,
                    KeyCode::Tab | KeyCode::BackTab if bare => {
                        *kind = kind.toggle();
                    }
                    KeyCode::Backspace if bare => {
                        *error = None;
                        note.pop();
                    }
                    KeyCode::Char('u') if control => {
                        *error = None;
                        note.clear();
                    }
                    KeyCode::Char(c) if bare && note.len() + c.len_utf8() <= NOTE_BYTES_MAX => {
                        *error = None;
                        note.push(c);
                    }
                    _ => {}
                }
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
        let Stage::Compose { note, error, .. } = &mut self.stage else {
            return;
        };
        let clean = sanitize_paste(text);
        if clean.is_empty() {
            return;
        }
        *error = None;
        for ch in clean.chars() {
            if note.len() + ch.len_utf8() > NOTE_BYTES_MAX {
                break;
            }
            note.push(ch);
        }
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
        let mut spinner_visible = false;

        let keys: Vec<(Hint, &'static str)> = match &self.stage {
            Stage::Checking => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = menu::waiting(CHECKING, inner, dim, sidebar::frame(wall));
                spinner_visible = inner > 0 && !body.is_empty() && content_room > header.len();
                append_fitted(&mut lines, header, body, content_room);
                vec![(Hint::Esc, "Cancel")]
            }
            Stage::Failed(why) => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = brief::paragraphs(why, inner, Style::new().fg(ERROR));
                append_fitted(&mut lines, header, body, content_room);
                vec![(Hint::Esc, "Close")]
            }
            Stage::HeadMoved { head, local_head } => {
                let header = menu::wrap(&right, inner, accent_bold);
                let mut body = Vec::new();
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
                    "You reviewed one commit and would ACK another.",
                    inner,
                    warn_style.add_modifier(Modifier::BOLD),
                ));
                body.push(Line::default());
                body.extend(brief::paragraphs(
                    &format!("Continue to ACK {}?", short_sha(head)),
                    inner,
                    Style::new(),
                ));
                append_fitted(&mut lines, header, body, content_room);
                vec![(Hint::Char('y'), "Continue"), (Hint::Esc, "Cancel")]
            }
            Stage::Compose {
                head,
                moved_from,
                kind,
                note,
                error,
            } => {
                let mut header = menu::wrap(
                    &format!("{right}  ({})", short_sha(head)),
                    inner,
                    accent_bold,
                );
                if let Some(local) = moved_from {
                    header.extend(menu::wrap(
                        &format!(
                            "Warning: worktree is on {}, ACKing PR head {}.",
                            short_sha(local),
                            short_sha(head),
                        ),
                        inner,
                        warn_style,
                    ));
                }
                let mut body = Vec::new();
                body.push(Line::default());
                body.push(kind_selector(*kind));
                body.push(Line::default());
                if note.is_empty() {
                    body.extend(menu::wrap("› _  (optional note)", inner, dim));
                } else {
                    body.extend(menu::wrap(
                        &format!("› {note}_"),
                        inner,
                        Style::new().fg(ACCENT),
                    ));
                }
                body.push(Line::default());
                body.extend(menu::wrap("COMMENT review:", inner, dim));
                let preview = match AckNote::parse(note) {
                    Ok(parsed) => format_body(*kind, head, parsed.as_ref()),
                    Err(_) => format_body(*kind, head, None),
                };
                body.extend(brief::paragraphs(&preview, inner, Style::new()));
                if let Some(why) = error {
                    body.push(Line::default());
                    body.extend(brief::paragraphs(why, inner, Style::new().fg(ERROR)));
                }
                append_fitted(&mut lines, header, body, content_room);
                vec![
                    (Hint::Tab, "ACK / utACK"),
                    (Hint::Enter, "Post COMMENT"),
                    (Hint::Esc, "Cancel"),
                ]
            }
            Stage::Posting { head, kind, .. } => {
                let header = menu::wrap(
                    &format!("{right}  ({})", short_sha(head)),
                    inner,
                    accent_bold,
                );
                let msg = format!("Posting {kind} COMMENT review on {target}…");
                let body = menu::waiting(&msg, inner, dim, sidebar::frame(wall));
                spinner_visible = inner > 0 && !body.is_empty() && content_room > header.len();
                append_fitted(&mut lines, header, body, content_room);
                vec![(Hint::Esc, "Close")]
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
                append_fitted(&mut lines, header, body, content_room);
                vec![(Hint::Char('y'), "Yank link"), (Hint::Esc, "Close")]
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

fn kind_selector(kind: AckKind) -> Line<'static> {
    let active = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let inactive = Style::new().add_modifier(Modifier::DIM);
    let (ack_mark, ack_style, ut_mark, ut_style) = match kind {
        AckKind::Ack => ("●", active, "○", inactive),
        AckKind::UtAck => ("○", inactive, "●", active),
    };
    Line::from(vec![
        Span::styled(format!("[{ack_mark}] ACK"), ack_style),
        Span::raw("    "),
        Span::styled(format!("[{ut_mark}] utACK (untested)"), ut_style),
    ])
}

fn append_fitted(
    out: &mut Vec<Line<'static>>,
    mut header: Vec<Line<'static>>,
    mut body: Vec<Line<'static>>,
    room: usize,
) {
    let header_room = header.len().min(room);
    header.truncate(header_room);
    let body_room = room.saturating_sub(header.len());
    if body.len() > body_room {
        let drop = body.len() - body_room;
        body.drain(..drop);
    }
    out.extend(header);
    out.extend(body);
}

fn sanitize_paste(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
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

        // Toggle to utACK and type an optional note.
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

        // Pressing Enter does not skip the moved-head warning.
        assert_eq!(ack.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert!(ack.start_post().is_none());

        // Pressing 'y' proceeds to compose for the new remote head.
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
        assert!(ack.posted(Ok(PostedAck {
            page: page(),
            kind: AckKind::Ack,
            head: sha,
            review_url: luned::ack::ReviewLink::parse(review_url).unwrap(),
        })));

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
}

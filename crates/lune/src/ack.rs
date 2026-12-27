use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_protocol::github::PullPage;
use luned::ack::{
    AckKind, CheckedWorktree, InspectedAck, Inspection, MovedHead, NOTE_BYTES_MAX, NoteBuffer,
    ReviewLink, Submission, Unposted, format_body, is_allowed_note_char, short_sha,
};
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::brief::{self, Asking};
use crate::cadence::Cadence;
use crate::cursor::{Field, drawn};
use crate::host::{Event, Events};
use crate::jobs::{self, Job};
use crate::machines::Machine;
use crate::menu::{self, Hint, PaneKey};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{self, ACCENT, ERROR};

const TITLE: &str = "ACK pull request";

const PROMPT: &str = "› ";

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
    state_dir: Option<PathBuf>,
}

impl Inspecting {
    #[must_use]
    pub fn number(&self) -> AckId {
        self.number
    }

    #[cfg(test)]
    #[must_use]
    pub fn load_prefill_for_test(&self) -> Option<AckPrefill> {
        let dir = self.state_dir.as_deref()?;
        if self.on != Machine::Local {
            return None;
        }
        load_prefill(dir, self.inspection.page())
    }

    #[must_use]
    pub fn into_failed(self, why: String) -> Event {
        Event::AckInspected {
            number: self.number,
            inspected: Err(why),
            prefill: None,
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
    #[must_use]
    pub fn number(&self) -> AckId {
        self.number
    }

    #[must_use]
    pub fn on(&self) -> &Machine {
        &self.on
    }

    #[must_use]
    pub fn page(&self) -> &PullPage {
        self.submission.page()
    }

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

#[must_use]
pub fn load_prefill(state_dir: &Path, page: &PullPage) -> Option<AckPrefill> {
    let gh_page = lune_protocol::github::GitHubPullPage::of(page.clone()).ok()?;
    let (saved, report, _) =
        luned::flows::review_store::latest_loaded_review_for_pull(state_dir, &gh_page).ok()??;
    prefill_from_report(saved.head_sha, &report)
}

fn prefill_from_report(
    head: GitOid,
    report: &lune_domain::reviews::ReviewReport,
) -> Option<AckPrefill> {
    let draft_ack = report.draft_ack().filter(|ack| !ack.is_posted())?;
    let kind = match draft_ack.kind() {
        lune_domain::reviews::DraftAckKind::Ack => AckKind::Ack,
        lune_domain::reviews::DraftAckKind::UtAck => AckKind::UtAck,
    };
    Some(AckPrefill {
        head,
        kind,
        note: draft_ack.note_str().map(str::to_owned),
    })
}

fn load_remote_prefill(luned: &mut Luned, page: &PullPage) -> Option<AckPrefill> {
    let gh_page = lune_protocol::github::GitHubPullPage::of(page.clone()).ok()?;
    match luned
        .read_review_findings(&gh_page, &luned::review_findings::ReadReviewTarget::Latest)
        .ok()?
    {
        luned::review_findings::ReadReviewOutcome::Loaded(loaded) => {
            prefill_from_report(loaded.head_sha, &loaded.report)
        }
        luned::review_findings::ReadReviewOutcome::Absent
        | luned::review_findings::ReadReviewOutcome::Failed(_) => None,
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
        state_dir,
    } = inspecting;
    let luned = luned.to_owned();
    Ok(Asking::on_slot_due(
        slot,
        events,
        move |result: Result<(CheckedWorktree, Option<AckPrefill>), String>| match result {
            Ok((checked, prefill)) => Event::AckInspected {
                number,
                inspected: Ok(checked),
                prefill,
            },
            Err(why) => Event::AckInspected {
                number,
                inspected: Err(why),
                prefill: None,
            },
        },
        move |wanted, due| {
            let inspected = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => {
                    let Some(inspected) = luned.inspect_pull_ack(&inspection, wanted) else {
                        due.forgone();
                        return;
                    };
                    inspected
                        .and_then(InspectedAck::into_checked)
                        .map(|checked| {
                            let prefill = if on == Machine::Local {
                                state_dir
                                    .as_deref()
                                    .and_then(|dir| load_prefill(dir, inspection.page()))
                            } else {
                                load_remote_prefill(&mut luned, inspection.page())
                            };
                            (checked, prefill)
                        })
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
        move |posted: Result<Result<ReviewLink, Unposted>, String>| {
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

#[derive(Clone, Debug)]
enum AckTarget {
    Matched(GitOid),
    MovedConfirmed(MovedHead),
}

impl AckTarget {
    fn head(&self) -> &GitOid {
        match self {
            AckTarget::Matched(head) => head,
            AckTarget::MovedConfirmed(moved) => moved.head(),
        }
    }

    fn moved_from(&self) -> Option<&GitOid> {
        match self {
            AckTarget::Matched(_) => None,
            AckTarget::MovedConfirmed(moved) => Some(moved.local_head()),
        }
    }
}

#[derive(Debug)]
struct Draft {
    target: AckTarget,
    kind: AckKind,
    note: Field<NoteBuffer>,
}

impl Draft {
    fn new(target: AckTarget) -> Draft {
        Draft {
            target,
            kind: AckKind::Ack,
            note: Field::default(),
        }
    }

    fn with_prefill(target: AckTarget, prefill: Option<&AckPrefill>) -> Draft {
        let mut draft = Draft::new(target);
        if let Some(prefill) = prefill
            && *draft.head() == prefill.head
        {
            draft.kind = prefill.kind;
            if let Some(text) = &prefill.note {
                draft.note.paste(text, PASTE_SCAN_BYTES_MAX);
            }
        }
        draft
    }

    fn head(&self) -> &GitOid {
        self.target.head()
    }

    fn take_owned(&mut self) -> Draft {
        Draft {
            target: self.target.clone(),
            kind: self.kind,
            note: std::mem::take(&mut self.note),
        }
    }
}

#[derive(Debug)]
enum Stage {
    Checking,
    Failed(String),
    HeadMoved(MovedHead),
    Compose {
        draft: Draft,
        error: Option<String>,
        confirm_discard: bool,
    },
    Posting(Draft),
    Posted {
        head: GitOid,
        kind: AckKind,
        review_url: ReviewLink,
        yanked: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AckPrefill {
    pub head: GitOid,
    pub kind: AckKind,
    pub note: Option<String>,
}

#[derive(Debug)]
pub struct Ack {
    number: AckId,
    on: Machine,
    page: PullPage,
    prefill: Option<AckPrefill>,
    stage: Stage,
}

impl Ack {
    #[cfg(test)]
    #[must_use]
    pub fn new(number: AckId, on: Machine, page: PullPage, dir: Dir) -> (Ack, Inspecting) {
        Ack::new_with_draft(number, on, page, dir, None)
    }

    #[must_use]
    pub fn new_with_state_dir(
        number: AckId,
        on: Machine,
        page: PullPage,
        dir: Dir,
        state_dir: Option<PathBuf>,
    ) -> (Ack, Inspecting) {
        let inspecting = Inspecting {
            number,
            on: on.clone(),
            inspection: Inspection::new(page.clone(), Some(dir)),
            state_dir,
        };
        let ack = Ack {
            number,
            on,
            page,
            prefill: None,
            stage: Stage::Checking,
        };
        (ack, inspecting)
    }

    #[cfg(test)]
    #[must_use]
    pub fn new_with_draft(
        number: AckId,
        on: Machine,
        page: PullPage,
        dir: Dir,
        prefill: Option<AckPrefill>,
    ) -> (Ack, Inspecting) {
        let inspecting = Inspecting {
            number,
            on: on.clone(),
            inspection: Inspection::new(page.clone(), Some(dir)),
            state_dir: None,
        };
        let ack = Ack {
            number,
            on,
            page,
            prefill,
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

    pub fn inspected(
        &mut self,
        inspected: Result<CheckedWorktree, String>,
        prefill: Option<AckPrefill>,
    ) -> bool {
        let Stage::Checking = self.stage else {
            return false;
        };
        if prefill.is_some() {
            self.prefill = prefill;
        }
        self.stage = match inspected {
            Ok(CheckedWorktree::Moved(moved)) => Stage::HeadMoved(moved),
            Ok(CheckedWorktree::Matched(head)) => Stage::Compose {
                draft: Draft::with_prefill(AckTarget::Matched(head), self.prefill.as_ref()),
                error: None,
                confirm_discard: false,
            },
            Err(why) => Stage::Failed(why),
        };
        true
    }

    pub fn start_post(&mut self) -> Option<Submitting> {
        let Stage::Compose { draft, .. } = &mut self.stage else {
            return None;
        };
        let parsed = draft.note.buffer().to_ack_note();
        let submission =
            Submission::new(self.page.clone(), draft.head().clone(), draft.kind, parsed);
        let draft = draft.take_owned();
        self.stage = Stage::Posting(draft);
        Some(Submitting {
            number: self.number,
            on: self.on.clone(),
            submission,
        })
    }

    pub fn posted(&mut self, posted: Result<ReviewLink, Unposted>) {
        let Stage::Posting(draft) = &mut self.stage else {
            return;
        };
        let draft = draft.take_owned();
        self.stage = match posted {
            Ok(review_url) => Stage::Posted {
                head: draft.head().clone(),
                kind: draft.kind,
                review_url,
                yanked: false,
            },
            Err(Unposted::Refused(why)) => Stage::Compose {
                draft,
                error: Some(why),
                confirm_discard: false,
            },
            Err(Unposted::InDoubt(why)) => {
                Stage::Failed(format!("ACK may have been posted: {why}"))
            }
        };
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Keyed {
        let bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let control = key.modifiers == KeyModifiers::CONTROL;
        let pane_key = PaneKey::of(key, shortcuts);
        if key.code == KeyCode::Char('c') && control {
            return Keyed::Close;
        }
        match &mut self.stage {
            Stage::Checking | Stage::Posting(_) => {
                if pane_key == PaneKey::Bare(KeyCode::Esc) {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            }
            Stage::Failed(_) => {
                if matches!(pane_key, PaneKey::Bare(KeyCode::Esc | KeyCode::Enter)) {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            }
            Stage::HeadMoved(moved) => {
                if key.kind != KeyEventKind::Press {
                    return Keyed::Nothing;
                }
                match pane_key {
                    PaneKey::Shortcut('y' | 'Y') | PaneKey::Ctrl('y') => {
                        let moved = moved.clone();
                        self.stage = Stage::Compose {
                            draft: Draft::with_prefill(
                                AckTarget::MovedConfirmed(moved),
                                self.prefill.as_ref(),
                            ),
                            error: None,
                            confirm_discard: false,
                        };
                        Keyed::Nothing
                    }
                    PaneKey::Shortcut('n' | 'N') | PaneKey::Bare(KeyCode::Esc) => Keyed::Close,
                    _ => Keyed::Nothing,
                }
            }
            Stage::Compose {
                draft,
                error,
                confirm_discard,
            } => {
                if key.code == KeyCode::Esc && bare {
                    if key.kind == KeyEventKind::Repeat {
                        return Keyed::Nothing;
                    }
                    if draft.note.is_empty() || *confirm_discard {
                        return Keyed::Close;
                    }
                    *confirm_discard = true;
                    return Keyed::Nothing;
                }
                *confirm_discard = false;
                let exact_bare = key.modifiers.is_empty();
                let newline_key = key.code == KeyCode::Enter
                    && (key.modifiers == KeyModifiers::SHIFT || key.modifiers == KeyModifiers::ALT);
                if newline_key {
                    *error = draft.note.insert_char('\n').err();
                    return Keyed::Nothing;
                }
                match key.code {
                    KeyCode::Enter if exact_bare => return Keyed::Post,
                    KeyCode::Tab | KeyCode::BackTab if bare => {
                        draft.kind = draft.kind.toggle();
                    }
                    KeyCode::Left if exact_bare => draft.note.move_left(),
                    KeyCode::Right if exact_bare => draft.note.move_right(),
                    KeyCode::Up if exact_bare => draft.note.move_up(),
                    KeyCode::Down if exact_bare => draft.note.move_down(),
                    KeyCode::Home if exact_bare => draft.note.move_home(),
                    KeyCode::End if exact_bare => draft.note.move_end(),
                    KeyCode::Char('a') if control => draft.note.move_home(),
                    KeyCode::Char('e') if control => draft.note.move_end(),
                    KeyCode::Backspace if bare => {
                        draft.note.backspace();
                        *error = None;
                    }
                    KeyCode::Delete if exact_bare => {
                        draft.note.delete();
                        *error = None;
                    }
                    KeyCode::Char('u') if control => {
                        draft.note.delete_to_line_start();
                        *error = None;
                    }
                    KeyCode::Char('w') if control => {
                        draft.note.delete_prev_word();
                        *error = None;
                    }
                    KeyCode::Char(c) if bare && is_allowed_note_char(c) => {
                        *error = draft.note.insert_char(c).err();
                    }
                    _ => {}
                }
                Keyed::Nothing
            }
            Stage::Posted {
                review_url, yanked, ..
            } => match pane_key {
                PaneKey::Shortcut('y' | 'Y') | PaneKey::Ctrl('y') => {
                    *yanked = true;
                    Keyed::Yank(review_url.url().to_owned())
                }
                PaneKey::Bare(KeyCode::Enter | KeyCode::Esc) => Keyed::Close,
                _ => Keyed::Nothing,
            },
        }
    }

    pub fn paste(&mut self, text: &str) {
        let Stage::Compose {
            draft,
            error,
            confirm_discard,
        } = &mut self.stage
        else {
            return;
        };
        *confirm_discard = false;
        if draft.note.paste(text, PASTE_SCAN_BYTES_MAX) {
            *error = None;
        }
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        over: Rect,
        wall: SystemTime,
        shortcuts: SingleKeyShortcuts,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        let Some((inner, room)) = brief::room(over) else {
            return (cadence, None);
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
        let mut text_cursor: Option<(usize, u16)> = None;

        let (keys, spinner_visible): (Vec<(Hint, &'static str)>, bool) = match &self.stage {
            Stage::Checking => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = menu::waiting(CHECKING, inner, dim, sidebar::frame(wall));
                let visible = is_spinner_visible(inner, &body, content_room, header.len());
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Cancel")], visible)
            }
            Stage::Failed(why) => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = brief::paragraphs(why, inner, Style::new().fg(ERROR));
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Close")], false)
            }
            Stage::HeadMoved(moved) => {
                let head = moved.head();
                let local_head = moved.local_head();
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
                append_fitted(&mut lines, header, body, content_room);
                (
                    vec![
                        (
                            menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y')),
                            "Continue",
                        ),
                        (Hint::Esc, "Cancel"),
                    ],
                    false,
                )
            }
            Stage::Compose {
                draft,
                error,
                confirm_discard,
            } => {
                let mut header = menu::wrap(
                    &format!("{right}  ({})", short_sha(draft.head())),
                    inner,
                    accent_bold,
                );
                if let Some(local) = draft.target.moved_from() {
                    header.extend(menu::wrap(
                        &format!(
                            "Warning: worktree is on {}, ACKing PR head {}.",
                            short_sha(local),
                            short_sha(draft.head()),
                        ),
                        inner,
                        warn_style,
                    ));
                }
                let mut body = Vec::new();
                body.push(Line::default());
                body.push(kind_selector(draft.kind));
                body.push(Line::default());
                let note_start = body.len();
                if draft.note.is_empty() {
                    body.extend(menu::wrap("›  (optional note)", inner, dim));
                } else {
                    let yours = Style::new().fg(ACCENT);
                    body.extend(wrap_note_lines(draft.note.as_str(), inner, yours));
                }
                let caret = draft.note.caret(PROMPT, inner);
                let caret_row = note_start + caret.row;
                body.push(Line::default());
                body.extend(menu::wrap("COMMENT review:", inner, dim));
                let parsed_note = draft.note.buffer().to_ack_note();
                let preview = format_body(draft.kind, draft.head(), parsed_note.as_ref());
                body.extend(brief::paragraphs(&preview, inner, Style::new()));
                let mut wrong = Vec::new();
                if let Some(why) = error {
                    wrong.push(Line::default());
                    wrong.extend(brief::paragraphs(why, inner, Style::new().fg(ERROR)));
                }
                let header_len = header.len().min(content_room);
                wrong.truncate(content_room.saturating_sub(header_len + 1));
                let body_room = content_room - header_len - wrong.len();
                let dropped = body.len().saturating_sub(body_room).min(caret_row);
                body.drain(..dropped);
                text_cursor = Some((header_len + caret_row - dropped, caret.column));
                append_fitted(&mut lines, header, body, header_len + body_room);
                lines.extend(wrong);
                let keys = if *confirm_discard {
                    vec![(Hint::Esc, "Press again to discard")]
                } else {
                    vec![
                        (Hint::Tab, "ACK / utACK"),
                        (Hint::Enter, "Post COMMENT"),
                        (Hint::Esc, "Cancel"),
                    ]
                };
                (keys, false)
            }
            Stage::Posting(draft) => {
                let header = menu::wrap(
                    &format!("{right}  ({})", short_sha(draft.head())),
                    inner,
                    accent_bold,
                );
                let message = format!("Posting {} COMMENT review on {target}…", draft.kind);
                let body = menu::waiting(&message, inner, dim, sidebar::frame(wall));
                let visible = is_spinner_visible(inner, &body, content_room, header.len());
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Close")], visible)
            }
            Stage::Posted {
                head,
                kind,
                review_url,
                yanked,
            } => {
                let header = menu::wrap(
                    &format!("Posted {kind} COMMENT review on {target}"),
                    inner,
                    ok_style.add_modifier(Modifier::BOLD),
                );
                let mut body = Vec::new();
                body.push(Line::default());
                body.extend(menu::wrap(&format!("{kind} {head}"), inner, Style::new()));
                body.push(Line::default());
                body.extend(menu::wrap(
                    review_url.url(),
                    inner,
                    Style::new().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
                ));
                if *yanked {
                    body.push(Line::default());
                    body.extend(menu::wrap("Link yanked to clipboard.", inner, ok_style));
                }
                append_fitted(&mut lines, header, body, content_room);
                (
                    vec![
                        (
                            menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y')),
                            "Yank link",
                        ),
                        (Hint::Esc, "Close"),
                    ],
                    false,
                )
            }
        };

        lines.push(Line::default());
        lines.push(menu::keys_line(inner, &keys));
        let box_area = brief::boxed(buffer, over, TITLE, &right, &lines);
        if spinner_visible {
            cadence.spin();
        }
        let cursor = box_area.and_then(|area| {
            let content_area = crate::cursor::box_content(area);
            if let Some((row, col)) = text_cursor {
                crate::cursor::CursorPlacement::text_input_at(content_area, row, col)
            } else {
                crate::cursor::navigation_on_row(buffer, content_area, content_area.y)
            }
        });
        (cadence, cursor)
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

fn wrap_note_lines(note: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (line_index, segment) in drawn(note).split('\n').enumerate() {
        if line_index == 0 {
            lines.extend(menu::wrap(&format!("{PROMPT}{segment}"), width, style));
        } else if segment.is_empty() {
            lines.push(Line::styled(" ", style));
        } else if segment.trim_matches(' ').is_empty() {
            lines.extend(sidebar::wrapped(segment, width, style));
        } else {
            lines.extend(menu::wrap(segment, width, style));
        }
    }
    lines
}

fn append_fitted(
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
        let _ = ack.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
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
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha.clone())), None));
        assert!(!ack.checking());

        let screen = render(&ack);
        assert!(screen.contains(&format!("ACK {SHA_A}")), "{screen}");
        assert!(!screen.contains("reviewed one commit"), "{screen}");

        assert_eq!(
            ack.key(&key(KeyCode::Tab), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        for ch in "read diff".chars() {
            assert_eq!(
                ack.key(
                    &key(KeyCode::Char(ch)),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
        }
        let screen = render(&ack);
        assert!(screen.contains("read diff"), "{screen}");
        assert!(screen.contains(&format!("utACK {SHA_A}")), "{screen}");

        assert_eq!(
            ack.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Post
        );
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
        let moved = MovedHead::compare(remote.clone(), local).unwrap_err();
        assert!(ack.inspected(Ok(CheckedWorktree::Moved(moved)), None));

        let screen = render(&ack);
        assert!(
            screen.contains("You reviewed one commit and would ACK another"),
            "{screen}"
        );
        assert!(screen.contains(short_sha(&remote)), "{screen}");

        assert_eq!(
            ack.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert!(ack.start_post().is_none());

        assert_eq!(
            ack.key(
                &key(KeyCode::Char('y')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let screen = render(&ack);
        assert!(screen.contains(&format!("ACK {SHA_B}")), "{screen}");
        assert_eq!(
            ack.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Post
        );
        let submitting = ack.start_post().expect("starts post after confirmation");
        assert_eq!(submitting.submission.body(), format!("ACK {SHA_B}"));
    }

    #[test]
    fn posted_review_shows_link_and_yanks_on_y() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        ack.inspected(Ok(CheckedWorktree::Matched(sha)), None);
        let _ = ack.start_post().unwrap();
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-999";
        ack.posted(Ok(ReviewLink::parse_for_pull(review_url, &page()).unwrap()));

        let screen = render(&ack);
        assert!(screen.contains(review_url), "{screen}");
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('y')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Yank(review_url.to_owned())
        );
        let screen = render(&ack);
        assert!(screen.contains("Link yanked"), "{screen}");
        assert_eq!(
            ack.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn a_typed_space_moves_the_hardware_cursor() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha)), None));
        let area = Rect::new(0, 0, 90, 24);
        let column = |ack: &Ack| {
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = ack.draw(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            cursor.expect("a note takes typing").position.x
        };
        let empty = column(&ack);
        for (count, typed) in (1..).zip("ok ".chars()) {
            assert_eq!(
                ack.key(
                    &key(KeyCode::Char(typed)),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
            assert_eq!(column(&ack), empty + count);
        }
    }

    #[test]
    fn key_rejects_control_chars_and_paste_bounds_note_in_one_pass() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha)), None));

        assert_eq!(
            ack.key(
                &key(KeyCode::Char('\x1b')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('o')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('\0')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('k')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        ack.paste("\r\nline\x07 2\rline 3");

        let screen = render(&ack);
        assert!(screen.contains("› ok"), "{screen}");
        assert!(!screen.contains("› okline 2"), "{screen}");
        assert!(screen.contains("line 2"), "{screen}");
        assert!(screen.contains("line 3"), "{screen}");
        assert!(!screen.contains("line 3_"), "{screen}");
        let area = Rect::new(0, 0, 90, 24);
        let mut before_buf = Buffer::empty(area);
        let (_, before_cursor) = ack.draw(
            &mut before_buf,
            area,
            SystemTime::UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let before_cursor = before_cursor.expect("typing note reports hardware cursor");
        assert_eq!(before_cursor.role, crate::cursor::CursorRole::TextInput);
        assert_eq!(
            ack.key(
                &KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let after_newline = render(&ack);
        assert!(!after_newline.contains("│ _"), "{after_newline}");
        let mut after_buf = Buffer::empty(area);
        let (_, after_cursor) = ack.draw(
            &mut after_buf,
            area,
            SystemTime::UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let after_cursor = after_cursor.expect("trailing newline reports hardware cursor");
        assert_eq!(after_cursor.role, crate::cursor::CursorRole::TextInput);
        let row_at = |y: u16| -> String {
            (0..area.width)
                .map(|x| after_buf[(x, y)].symbol())
                .collect()
        };
        assert!(
            row_at(after_cursor.position.y.saturating_sub(1)).contains("line 3"),
            "Shift+Enter moves cursor onto the line below line 3:\n{after_newline}"
        );
        assert!(
            after_cursor.position.x < before_cursor.position.x,
            "Shift+Enter resets cursor column to start of new line"
        );
        let submitting = ack.start_post().expect("note remains valid for AckNote");
        assert_eq!(
            submitting.submission.body(),
            format!("ok\nline 2\nline 3\n\nACK {SHA_A}")
        );

        ack.posted(Err(Unposted::Refused("rate limited".to_owned())));
        ack.paste(&"z".repeat(NOTE_BYTES_MAX * 2));
        let Stage::Compose { draft, error, .. } = &ack.stage else {
            panic!("expected Stage::Compose after refusal");
        };
        assert_eq!(draft.note.as_str().len(), NOTE_BYTES_MAX);
        assert!(error.is_none());

        let _ = ack.start_post().expect("starts post at NOTE_BYTES_MAX");
        ack.posted(Err(Unposted::Refused("still refused".to_owned())));
        ack.paste("extra");
        let Stage::Compose { draft, error, .. } = &ack.stage else {
            panic!("expected Stage::Compose after second refusal");
        };
        assert_eq!(draft.note.as_str().len(), NOTE_BYTES_MAX);
        assert_eq!(error.as_deref(), Some("still refused"));
    }

    #[test]
    fn moved_head_warning_stays_visible_in_short_viewport() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let local = GitOid::parse(SHA_A).unwrap();
        let remote = GitOid::parse(SHA_B).unwrap();
        let moved = MovedHead::compare(remote, local).unwrap_err();
        assert!(ack.inspected(Ok(CheckedWorktree::Moved(moved)), None));

        let area = Rect::new(0, 0, 90, 10);
        let mut buffer = Buffer::empty(area);
        let _ = ack.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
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

    #[test]
    fn multiline_cursor_editing_navigation_paste_and_placement() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha)), None));

        for ch in "café".chars() {
            assert_eq!(
                ack.key(
                    &key(KeyCode::Char(ch)),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
        }
        assert_eq!(
            ack.key(
                &KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        for ch in "second".chars() {
            assert_eq!(
                ack.key(
                    &key(KeyCode::Char(ch)),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
        }

        let area = Rect::new(0, 0, 90, 24);
        let cursor_at = |ack: &Ack| {
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = ack.draw(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            cursor.expect("compose reports hardware cursor")
        };
        let line2_end = cursor_at(&ack);

        assert_eq!(
            ack.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let line2_mid = cursor_at(&ack);
        assert_eq!(line2_mid.position.y, line2_end.position.y);
        assert_eq!(line2_mid.position.x, line2_end.position.x - 2);

        assert_eq!(
            ack.key(&key(KeyCode::Up), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        let line1_cursor = cursor_at(&ack);
        assert_eq!(line1_cursor.position.y, line2_end.position.y - 1);

        ack.paste(" ok");
        assert_eq!(
            ack.key(
                &key(KeyCode::Home),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let line1_home = cursor_at(&ack);
        assert_eq!(line1_home.position.y, line1_cursor.position.y);
        assert!(line1_home.position.x < line1_cursor.position.x);

        assert_eq!(
            ack.key(
                &key(KeyCode::Delete),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &key(KeyCode::Down),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('2')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let Stage::Compose { draft, .. } = &ack.stage else {
            panic!("expected Stage::Compose");
        };
        assert_eq!(draft.note.as_str(), "afé ok\n2");

        assert_eq!(
            ack.key(
                &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let Stage::Compose { draft, .. } = &ack.stage else {
            panic!("expected Stage::Compose");
        };
        assert_eq!(draft.note.as_str(), "afé ok\n");
    }

    #[test]
    fn the_cursor_stays_on_its_character_where_the_note_overflows() {
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha)), None));
        let lines: Vec<String> = (0..30).map(|at| format!("l{at}\tnote")).collect();
        let text = lines.join("\n");
        ack.paste(&text);
        let area = Rect::new(0, 0, 90, 24);
        for (at, expected) in text.char_indices().rev() {
            assert_eq!(
                ack.key(
                    &key(KeyCode::Left),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = ack.draw(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            let cursor = cursor.expect("compose reports hardware cursor");
            let expected = match expected {
                '\n' => continue,
                '\t' => " ".to_owned(),
                shown => shown.to_string(),
            };
            assert_eq!(buffer[cursor.position].symbol(), expected, "at {at}");
        }

        let _ = ack.start_post().expect("a composed note posts");
        ack.posted(Err(Unposted::Refused("rate limited".to_owned())));
        let screen = render(&ack);
        assert!(screen.contains("l0 note"), "{screen}");
        assert!(screen.contains("rate limited"), "{screen}");
    }

    #[test]
    fn a_held_esc_asks_before_it_discards_and_shift_esc_does_as_esc() {
        let held = KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
        let (mut ack, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha)), None));
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('x')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(&held, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(&held, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(
                &KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn esc_discard_guard_requires_second_esc_for_non_empty_note() {
        let (mut empty, _) = Ack::new(AckId::of(1), Machine::Local, page(), dir());
        let sha = GitOid::parse(SHA_A).unwrap();
        assert!(empty.inspected(Ok(CheckedWorktree::Matched(sha.clone())), None));
        assert_eq!(
            empty.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );

        let (mut ack, _) = Ack::new(AckId::of(2), Machine::Local, page(), dir());
        assert!(ack.inspected(Ok(CheckedWorktree::Matched(sha.clone())), None));
        assert_eq!(
            ack.key(
                &key(KeyCode::Char('x')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        let armed = render(&ack);
        assert!(
            armed.contains("Press again to discard"),
            "footer hint should ask for second Esc:\n{armed}"
        );

        assert_eq!(
            ack.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let disarmed = render(&ack);
        assert!(
            !disarmed.contains("Press again to discard"),
            "another key disarms confirmation:\n{disarmed}"
        );

        assert_eq!(
            ack.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            ack.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );

        let (mut ctrl_c, _) = Ack::new(AckId::of(3), Machine::Local, page(), dir());
        assert!(ctrl_c.inspected(Ok(CheckedWorktree::Matched(sha)), None));
        assert_eq!(
            ctrl_c.key(
                &key(KeyCode::Char('x')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            ctrl_c.key(
                &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn ack_respects_single_key_shortcuts_and_preserves_compose_typing() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let render_in = |ack: &Ack, mode| {
            let area = Rect::new(0, 0, 90, 20);
            let mut buffer = Buffer::empty(area);
            let _ = ack.draw(&mut buffer, area, SystemTime::UNIX_EPOCH, mode);
            let mut text = String::new();
            for y in 0..area.height {
                for x in 0..area.width {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            text
        };

        let sha_a = GitOid::parse(SHA_A).unwrap();
        let sha_b = GitOid::parse(SHA_B).unwrap();
        let moved_head = MovedHead::compare(sha_b.clone(), sha_a.clone()).unwrap_err();
        let (mut moved, _) = Ack::new(AckId::of(10), Machine::Local, page(), dir());
        assert!(moved.inspected(Ok(CheckedWorktree::Moved(moved_head)), None));
        assert_eq!(
            moved.key(&key(KeyCode::Char('y')), Disabled),
            Keyed::Nothing
        );
        assert_eq!(
            moved.key(&key(KeyCode::Char('n')), Disabled),
            Keyed::Nothing
        );
        assert_eq!(moved.key(&key(KeyCode::Char('y')), Alt), Keyed::Nothing);
        assert!(render_in(&moved, Alt).contains("<Alt y>"));
        assert!(render_in(&moved, Disabled).contains("<Ctrl y>"));
        let repeat_ctrl_y = KeyEvent::new_with_kind(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        );
        assert_eq!(moved.key(&repeat_ctrl_y, Disabled), Keyed::Nothing);
        assert!(matches!(moved.stage, Stage::HeadMoved(_)));
        assert_eq!(
            moved.key(
                &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                Disabled
            ),
            Keyed::Nothing
        );
        for mode in [Enabled, Alt, Disabled] {
            assert_eq!(moved.key(&key(KeyCode::Char('y')), mode), Keyed::Nothing);
        }
        assert!(render_in(&moved, Disabled).contains("yyy"));

        let (mut posted, _) = Ack::new(AckId::of(11), Machine::Local, page(), dir());
        assert!(posted.inspected(Ok(CheckedWorktree::Matched(sha_a)), None));
        assert_eq!(posted.key(&key(KeyCode::Enter), Disabled), Keyed::Post);
        let _ = posted.start_post().unwrap();
        let url = "https://github.com/owner/repo/pull/42#pullrequestreview-77";
        posted.posted(Ok(ReviewLink::parse_for_pull(url, &page()).unwrap()));
        assert!(render_in(&posted, Alt).contains("<Alt y>"));
        assert!(render_in(&posted, Disabled).contains("<Ctrl y>"));
        assert_eq!(
            posted.key(&key(KeyCode::Char('y')), Disabled),
            Keyed::Nothing
        );
        assert_eq!(
            posted.key(
                &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                Disabled
            ),
            Keyed::Yank(url.to_owned())
        );
    }
}

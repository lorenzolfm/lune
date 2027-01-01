use std::borrow::Cow;
use std::sync::Arc;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::git::ShortBranch;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::Dir;
use luned::keys::SingleKeyShortcuts;
use luned::program::{self, Cancel, Wanted};
use luned::source_control::{
    Committed, CreatedPullRequest, Divergence, DraftKind, DraftedText, FileState, ManualPush,
    PushOutcome, StageChange, StagePaths, StageTarget, Uncommitted, Uncreated, WorktreeFile,
    WorktreeStatus,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::agents::Harness;
use crate::brief::{self, BoxRoom};
use crate::cadence::Cadence;
use crate::cursor::{self, CursorPlacement, Field};
use crate::menu::{self, DiscardGuard, DiscardOutcome, Hint, PaneKey, SourceControlIntent};
use crate::moonlight;
use crate::notices::Level;
use crate::reach::Luned;
use crate::review_findings::{
    sanitize_display, sanitize_draft_input, short_sha, wrap_editable_lines,
};
use crate::sidebar::{self, ACCENT, cut};
use crate::sweep::cells;

const TEXT_BYTES_MAX: usize = 64 * 1024;
const PASTE_SCAN_BYTES_MAX: usize = TEXT_BYTES_MAX * 2;
const MODAL_KEYS_A_ROW: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPull {
    pub title: String,
    pub body: String,
    pub base: Option<String>,
    pub draft: bool,
}

#[derive(Clone, Debug)]
pub struct DraftRequest {
    kind: DraftKind,
    cancel: Arc<Cancel>,
    wanted: Wanted,
}

impl DraftRequest {
    fn new(kind: DraftKind) -> Self {
        let (cancel, wanted) = program::cancel();
        Self {
            kind,
            cancel: Arc::new(cancel),
            wanted,
        }
    }
}

impl PartialEq for DraftRequest {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cancel, &other.cancel)
    }
}

impl Eq for DraftRequest {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceControlAsk {
    Status,
    Stage {
        target: StageTarget,
        change: StageChange,
    },
    Commit {
        message: String,
        amend: bool,
    },
    FixCommit {
        agent: TerminalKey,
        label: String,
        prompt: String,
    },
    Push(ManualPush),
    CreatePull(NewPull),
    Draft(DraftRequest),
}

#[derive(Debug)]
pub enum SourceControlAnswer {
    Status(Result<WorktreeStatus, String>),
    Staged(Result<Vec<WorktreeFile>, String>),
    Committed(Result<Committed, Uncommitted>),
    FixSent {
        label: String,
        sent: Result<(), String>,
    },
    Pushed(Result<PushOutcome, String>),
    PullCreated(Result<CreatedPullRequest, Uncreated>),
    Drafted(DraftRequest, Result<DraftedText, String>),
}

impl SourceControlAsk {
    pub fn wanted(&self) -> Wanted {
        match self {
            SourceControlAsk::Draft(request) => request.wanted.clone(),
            _ => Wanted::always(),
        }
    }

    const fn label(&self) -> &'static str {
        match self {
            SourceControlAsk::Status => "reading status…",
            SourceControlAsk::Stage {
                change: StageChange::Stage,
                ..
            } => "staging…",
            SourceControlAsk::Stage {
                change: StageChange::Unstage,
                ..
            } => "unstaging…",
            SourceControlAsk::Commit { amend: false, .. } => "committing…",
            SourceControlAsk::Commit { amend: true, .. } => "amending…",
            SourceControlAsk::FixCommit { .. } => "sending to the agent…",
            SourceControlAsk::Push(ManualPush::FastForward) => "pushing…",
            SourceControlAsk::Push(ManualPush::ForceWithLease { .. }) => {
                "pushing with --force-with-lease…"
            }
            SourceControlAsk::CreatePull(_) => "creating the PR…",
            SourceControlAsk::Draft(_) => "drafting…",
        }
    }

    fn failed(
        &self,
        why: String,
        uncreated: impl FnOnce(String) -> Uncreated,
    ) -> SourceControlAnswer {
        match self {
            SourceControlAsk::Status => SourceControlAnswer::Status(Err(why)),
            SourceControlAsk::Stage { .. } => SourceControlAnswer::Staged(Err(why)),
            SourceControlAsk::Commit { .. } => {
                SourceControlAnswer::Committed(Err(Uncommitted::Other(why)))
            }
            SourceControlAsk::FixCommit { label, .. } => SourceControlAnswer::FixSent {
                label: label.clone(),
                sent: Err(why),
            },
            SourceControlAsk::Push(_) => SourceControlAnswer::Pushed(Err(why)),
            SourceControlAsk::CreatePull(_) => {
                SourceControlAnswer::PullCreated(Err(uncreated(why)))
            }
            SourceControlAsk::Draft(request) => {
                SourceControlAnswer::Drafted(request.clone(), Err(why))
            }
        }
    }

    #[must_use]
    pub fn unsent(&self, why: String) -> SourceControlAnswer {
        self.failed(why, Uncreated::Refused)
    }

    #[must_use]
    pub fn lost(&self, why: String) -> SourceControlAnswer {
        self.failed(why, Uncreated::InDoubt)
    }

    #[must_use]
    pub fn answered_by(
        self,
        luned: &mut Luned,
        dir: &Dir,
        harness: Harness,
    ) -> Option<SourceControlAnswer> {
        Some(match self {
            SourceControlAsk::Status => SourceControlAnswer::Status(luned.git_status(dir)),
            SourceControlAsk::Stage { target, change } => {
                SourceControlAnswer::Staged(luned.git_stage(dir, target, change))
            }
            SourceControlAsk::Commit { message, amend } => {
                SourceControlAnswer::Committed(luned.git_commit(dir, message, amend))
            }
            SourceControlAsk::FixCommit {
                agent,
                label,
                prompt,
            } => SourceControlAnswer::FixSent {
                label,
                sent: luned.typed(agent, &prompt),
            },
            SourceControlAsk::Push(push) => SourceControlAnswer::Pushed(luned.git_push(dir, push)),
            SourceControlAsk::CreatePull(NewPull {
                title,
                body,
                base,
                draft,
            }) => SourceControlAnswer::PullCreated(
                luned.create_pull_request(dir, title, body, base, draft),
            ),
            SourceControlAsk::Draft(request) => {
                let drafted =
                    luned.draft_source_control(dir, request.kind, harness, &request.wanted)?;
                SourceControlAnswer::Drafted(request, drafted)
            }
        })
    }
}

impl SourceControlAnswer {
    #[must_use]
    pub const fn changed_files(&self) -> bool {
        matches!(self, SourceControlAnswer::Staged(Ok(_))) || self.changed_branch()
    }

    #[must_use]
    pub const fn changed_branch(&self) -> bool {
        matches!(
            self,
            SourceControlAnswer::Committed(Ok(_))
                | SourceControlAnswer::Pushed(Ok(PushOutcome::Pushed { .. }))
                | SourceControlAnswer::PullCreated(Ok(_))
        )
    }

    #[must_use]
    pub fn news(&self) -> Option<(Level, String)> {
        match self {
            SourceControlAnswer::Status(Ok(_))
            | SourceControlAnswer::Staged(Ok(_))
            | SourceControlAnswer::Drafted(..) => None,
            SourceControlAnswer::Status(Err(why)) => {
                Some((Level::Error, format!("git status: {why}")))
            }
            SourceControlAnswer::Staged(Err(why)) => {
                Some((Level::Error, format!("git stage: {why}")))
            }
            SourceControlAnswer::Committed(Ok(Committed { oid, summary })) => Some((
                Level::Info,
                format!("committed {}: {summary}", short_sha(oid)),
            )),
            SourceControlAnswer::Committed(Err(why)) => {
                Some((Level::Error, format!("git commit: {why}")))
            }
            SourceControlAnswer::FixSent {
                label,
                sent: Ok(()),
            } => Some((Level::Info, format!("sent the commit failure to {label}"))),
            SourceControlAnswer::FixSent {
                label,
                sent: Err(why),
            } => Some((Level::Error, format!("send to {label}: {why}"))),
            SourceControlAnswer::Pushed(Ok(PushOutcome::Pushed {
                branch,
                oid,
                forced_with_lease,
            })) => {
                let forced = if *forced_with_lease {
                    " with --force-with-lease"
                } else {
                    ""
                };
                Some((
                    Level::Info,
                    format!("pushed {branch} ({}){forced}", short_sha(oid)),
                ))
            }
            SourceControlAnswer::Pushed(Ok(PushOutcome::NeedsForceWithLease {
                branch,
                reason,
                ..
            })) => Some((
                Level::Warn,
                format!("{branch} was not pushed, as it needs --force-with-lease: {reason}"),
            )),
            SourceControlAnswer::Pushed(Err(why)) => {
                Some((Level::Error, format!("git push: {why}")))
            }
            SourceControlAnswer::PullCreated(Ok(created)) => Some((
                Level::Info,
                format!("created pull request: {}", created.url),
            )),
            SourceControlAnswer::PullCreated(Err(uncreated)) => {
                Some((Level::Error, format!("create PR: {}", explained(uncreated))))
            }
        }
    }
}

fn explained(uncreated: &Uncreated) -> String {
    match uncreated {
        Uncreated::Refused(why) => why.clone(),
        Uncreated::InDoubt(why) => {
            format!("{why}. GitHub may have the PR: look there before a retry")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PullField {
    Title,
    Body,
    Base,
}

impl PullField {
    const fn next(self) -> Self {
        match self {
            PullField::Title => PullField::Body,
            PullField::Body => PullField::Base,
            PullField::Base => PullField::Title,
        }
    }

    const fn previous(self) -> Self {
        match self {
            PullField::Title => PullField::Base,
            PullField::Body => PullField::Title,
            PullField::Base => PullField::Body,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Trouble {
    Commit(String),
    Other(String),
}

impl Trouble {
    fn why(&self) -> &str {
        match self {
            Trouble::Commit(why) | Trouble::Other(why) => why,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Modal {
    Commit {
        message: Field<String>,
        initial_message: String,
        amend: bool,
        scroll: usize,
        trouble: Option<Trouble>,
        discard: DiscardGuard,
    },
    CreatePull {
        title: Field<String>,
        body: Field<String>,
        base: Field<String>,
        draft: bool,
        initial: PullDraft,
        focus: PullField,
        scroll: usize,
        trouble: Option<String>,
        discard: DiscardGuard,
    },
    ConfirmForcePush {
        branch: ShortBranch,
        local_head: GitOid,
        reason: String,
    },
}

impl Modal {
    fn edited(&mut self) -> Option<(&mut Field<String>, bool)> {
        match self {
            Modal::Commit { message, .. } => Some((message, true)),
            Modal::CreatePull {
                title,
                body,
                base,
                focus,
                ..
            } => Some(match focus {
                PullField::Title => (title, false),
                PullField::Body => (body, true),
                PullField::Base => (base, false),
            }),
            Modal::ConfirmForcePush { .. } => None,
        }
    }

    const fn scroll_mut(&mut self) -> Option<&mut usize> {
        match self {
            Modal::Commit { scroll, .. } | Modal::CreatePull { scroll, .. } => Some(scroll),
            Modal::ConfirmForcePush { .. } => None,
        }
    }

    fn told(&mut self, why: String) {
        match self {
            Modal::Commit { trouble, .. } => *trouble = Some(Trouble::Other(why)),
            Modal::CreatePull { trouble, .. } => *trouble = Some(why),
            Modal::ConfirmForcePush { .. } => {}
        }
    }

    fn insert(&mut self, text: &str) -> bool {
        self.disarm();
        let Some((slot, multiline)) = self.edited() else {
            return false;
        };
        let room = TEXT_BYTES_MAX.saturating_sub(slot.as_str().len());
        let (clean, cut) = sanitize_draft_input(text, room, PASTE_SCAN_BYTES_MAX);
        if multiline {
            slot.insert_str(&clean);
        } else {
            slot.insert_str(&clean.replace('\n', " "));
        }
        assert!(
            slot.as_str().len() <= TEXT_BYTES_MAX,
            "typed text stays within its bound"
        );
        if cut {
            self.told(format!("the text was cut at {TEXT_BYTES_MAX} bytes"));
        }
        true
    }

    #[must_use]
    fn is_dirty(&self) -> bool {
        match self {
            Modal::Commit {
                message,
                initial_message,
                ..
            } => message.as_str() != initial_message,
            Modal::CreatePull {
                title,
                body,
                base,
                draft,
                initial,
                ..
            } => {
                title.as_str() != initial.title
                    || body.as_str() != initial.body
                    || base.as_str() != initial.base
                    || *draft != initial.draft
            }
            Modal::ConfirmForcePush { .. } => false,
        }
    }

    #[must_use]
    const fn is_armed(&self) -> bool {
        match self {
            Modal::Commit { discard, .. } | Modal::CreatePull { discard, .. } => discard.is_armed(),
            Modal::ConfirmForcePush { .. } => false,
        }
    }

    fn on_esc(&mut self, kind: KeyEventKind) -> DiscardOutcome {
        let dirty = self.is_dirty();
        match self {
            Modal::Commit { discard, .. } | Modal::CreatePull { discard, .. } => {
                discard.on_esc(kind, dirty)
            }
            Modal::ConfirmForcePush { .. } => {
                if kind == KeyEventKind::Press {
                    DiscardOutcome::Close
                } else {
                    DiscardOutcome::Ignore
                }
            }
        }
    }

    fn on_non_esc(&mut self, kind: KeyEventKind) {
        match self {
            Modal::Commit { discard, .. } | Modal::CreatePull { discard, .. } => {
                discard.on_non_esc(kind);
            }
            Modal::ConfirmForcePush { .. } => {}
        }
    }

    fn disarm(&mut self) {
        match self {
            Modal::Commit { discard, .. } | Modal::CreatePull { discard, .. } => {
                discard.disarm();
            }
            Modal::ConfirmForcePush { .. } => {}
        }
    }
}

fn field_edit(key: &KeyEvent) -> Option<fn(&mut Field<String>)> {
    Some(match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Left) => Field::move_left,
        (KeyModifiers::NONE, KeyCode::Right) => Field::move_right,
        (KeyModifiers::NONE, KeyCode::Up) => Field::move_up,
        (KeyModifiers::NONE, KeyCode::Down) => Field::move_down,
        (KeyModifiers::NONE, KeyCode::Home) => Field::move_home,
        (KeyModifiers::NONE, KeyCode::End) | (KeyModifiers::CONTROL, KeyCode::Char('e')) => {
            Field::move_end
        }
        (KeyModifiers::NONE | KeyModifiers::CONTROL, KeyCode::Backspace) => |field| {
            field.backspace();
        },
        (KeyModifiers::NONE, KeyCode::Delete) => |field| {
            field.delete();
        },
        (KeyModifiers::CONTROL, KeyCode::Char('u')) => |field| {
            field.delete_to_line_start();
        },
        (KeyModifiers::CONTROL, KeyCode::Char('w')) => |field| {
            field.delete_prev_word();
        },
        _ => return None,
    })
}

fn first_message(status: Option<&WorktreeStatus>, amend: bool) -> String {
    let head = status
        .filter(|_| amend)
        .and_then(|status| status.head_message.as_deref())
        .unwrap_or_default();
    let (message, cut) = sanitize_draft_input(head, TEXT_BYTES_MAX, PASTE_SCAN_BYTES_MAX);
    if cut { String::new() } else { message }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PullDraft {
    title: String,
    body: String,
    base: String,
    draft: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawerFooterState {
    ReloadOnly,
    Failed,
    Clean,
    Populated(StageChange),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrawerAction {
    None,
    Ask(SourceControlAsk),
    FixCommitWithAgent(String),
}

#[derive(Debug, Default)]
enum Reading {
    #[default]
    Idle,
    InFlight,
    Failed(String),
}

#[derive(Debug, Default)]
pub struct SourceControlDrawer {
    open: bool,
    reading: Reading,
    in_flight: Option<SourceControlAsk>,
    status: Option<WorktreeStatus>,
    selected: usize,
    modal: Option<Modal>,
    unsent_message: String,
    unsent_pull: PullDraft,
}

impl Drop for SourceControlDrawer {
    fn drop(&mut self) {
        if let Some(SourceControlAsk::Draft(request)) = &self.in_flight {
            request.cancel.give_up();
        }
    }
}

impl SourceControlDrawer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    #[must_use]
    pub const fn has_modal(&self) -> bool {
        self.modal.is_some()
    }

    #[must_use]
    pub fn hand_off(&mut self, agent: TerminalKey, label: String, prompt: String) -> DrawerAction {
        self.begin(SourceControlAsk::FixCommit {
            agent,
            label,
            prompt,
        })
    }

    fn close_modal(&mut self) {
        let closed = self.modal.take();
        match closed {
            Some(Modal::Commit { message, amend, .. })
                if message.as_str() != first_message(self.status.as_ref(), amend) =>
            {
                self.unsent_message = message.into_buffer();
            }
            Some(Modal::CreatePull {
                title,
                body,
                base,
                draft,
                ..
            }) => {
                self.unsent_pull = PullDraft {
                    title: title.into_buffer(),
                    body: body.into_buffer(),
                    base: base.into_buffer(),
                    draft,
                };
            }
            Some(Modal::Commit { .. } | Modal::ConfirmForcePush { .. }) | None => {}
        }
    }

    #[must_use]
    pub fn selected_path(&self) -> Option<&str> {
        self.status
            .as_ref()
            .and_then(|status| status.files.get(self.selected))
            .map(|file| file.path.as_str())
    }

    #[must_use]
    pub fn open(&mut self) -> DrawerAction {
        self.open = true;
        self.read_status()
    }

    fn read_status(&mut self) -> DrawerAction {
        self.reading = Reading::InFlight;
        DrawerAction::Ask(SourceControlAsk::Status)
    }

    #[must_use]
    pub fn start(&mut self, intent: SourceControlIntent) -> DrawerAction {
        assert!(self.open, "source control starts in an open drawer");
        if self.modal.is_some() {
            return DrawerAction::None;
        }
        match intent {
            SourceControlIntent::Inspect => {}
            SourceControlIntent::Commit => return self.compose_commit(false),
            SourceControlIntent::CreatePull => self.compose_pull(),
            SourceControlIntent::Push => {
                return self.begin(SourceControlAsk::Push(ManualPush::FastForward));
            }
            SourceControlIntent::StageAll => {
                return self.begin(SourceControlAsk::Stage {
                    target: StageTarget::All,
                    change: StageChange::Stage,
                });
            }
            SourceControlIntent::UnstageAll => {
                return self.begin(SourceControlAsk::Stage {
                    target: StageTarget::All,
                    change: StageChange::Unstage,
                });
            }
            SourceControlIntent::Refresh => return self.read_status(),
        }
        DrawerAction::None
    }

    fn begin(&mut self, ask: SourceControlAsk) -> DrawerAction {
        if self.in_flight.is_some() {
            return DrawerAction::None;
        }
        self.in_flight = Some(ask.clone());
        DrawerAction::Ask(ask)
    }

    fn compose_commit(&mut self, amend: bool) -> DrawerAction {
        if self.in_flight.is_some() {
            return DrawerAction::None;
        }
        let mut message = std::mem::take(&mut self.unsent_message);
        if message.is_empty() {
            message = first_message(self.status.as_ref(), amend);
        }
        self.modal = Some(Modal::Commit {
            initial_message: message.clone(),
            message: Field::new(message),
            amend,
            scroll: 0,
            trouble: None,
            discard: DiscardGuard::new(),
        });
        if amend {
            self.read_status()
        } else {
            DrawerAction::None
        }
    }

    fn toggle_amend(&mut self) -> DrawerAction {
        let Some(Modal::Commit {
            message,
            initial_message,
            amend,
            discard,
            ..
        }) = &mut self.modal
        else {
            return DrawerAction::None;
        };
        let status = self.status.as_ref();
        let untouched = message.as_str() == first_message(status, *amend);
        *amend = !*amend;
        if untouched {
            let next = first_message(status, *amend);
            *message = Field::new(next.clone());
            *initial_message = next;
        }
        discard.disarm();
        if *amend {
            self.read_status()
        } else {
            DrawerAction::None
        }
    }

    fn compose_pull(&mut self) {
        if self.in_flight.is_some() {
            return;
        }
        let PullDraft {
            title,
            body,
            mut base,
            draft,
        } = std::mem::take(&mut self.unsent_pull);
        if base.is_empty() {
            base = self
                .status
                .as_ref()
                .and_then(|status| status.base_branch.clone())
                .unwrap_or_default();
        }
        let initial = PullDraft {
            title: title.clone(),
            body: body.clone(),
            base: base.clone(),
            draft,
        };
        self.modal = Some(Modal::CreatePull {
            title: Field::new(title),
            body: Field::new(body),
            base: Field::new(base),
            draft,
            initial,
            focus: PullField::Title,
            scroll: 0,
            trouble: None,
            discard: DiscardGuard::new(),
        });
    }

    fn keep_selected_in(&mut self, files: usize) {
        self.selected = self.selected.min(files.saturating_sub(1));
    }

    fn status_read(&mut self, read: Result<WorktreeStatus, String>) {
        match read {
            Ok(status) => {
                self.reading = Reading::Idle;
                match &mut self.modal {
                    Some(Modal::CreatePull {
                        base,
                        initial,
                        discard,
                        ..
                    }) if base.is_empty()
                        && let Some(default) = &status.base_branch =>
                    {
                        if initial.base.is_empty() {
                            initial.base.clone_from(default);
                        }
                        *base = Field::new(default.clone());
                        discard.disarm();
                    }
                    Some(Modal::Commit {
                        message,
                        initial_message,
                        amend,
                        discard,
                        ..
                    }) => {
                        let before = first_message(self.status.as_ref(), *amend);
                        let now = first_message(Some(&status), *amend);
                        if message.as_str() == before && before != now {
                            let was_clean = message.as_str() == *initial_message;
                            *message = Field::new(now.clone());
                            if was_clean {
                                *initial_message = now;
                            }
                            discard.disarm();
                        }
                    }
                    Some(Modal::CreatePull { .. } | Modal::ConfirmForcePush { .. }) | None => {}
                }
                self.keep_selected_in(status.files.len());
                self.status = Some(status);
            }
            Err(why) => self.reading = Reading::Failed(why),
        }
    }

    #[must_use]
    pub fn answered(&mut self, answer: SourceControlAnswer) -> bool {
        match answer {
            SourceControlAnswer::Status(read) => {
                self.status_read(read);
                false
            }
            SourceControlAnswer::Staged(staged) => {
                self.in_flight
                    .take_if(|ask| matches!(ask, SourceControlAsk::Stage { .. }));
                if let (Ok(files), Some(status)) = (staged, &mut self.status) {
                    let count = files.len();
                    status.files = files;
                    self.keep_selected_in(count);
                }
                false
            }
            SourceControlAnswer::Committed(committed) => {
                let asked = self
                    .in_flight
                    .take_if(|ask| matches!(ask, SourceControlAsk::Commit { .. }));
                let Some(SourceControlAsk::Commit { message, amend }) = asked else {
                    return false;
                };
                self.unsent_message.clear();
                if committed.is_ok()
                    && let Some(status) = &mut self.status
                {
                    status.head_message = None;
                }
                let failed = committed.err().map(|uncommitted| Modal::Commit {
                    initial_message: message.clone(),
                    message: Field::new(message),
                    amend,
                    scroll: 0,
                    trouble: Some(match uncommitted {
                        Uncommitted::Rejected(why) => Trouble::Commit(why),
                        Uncommitted::Other(why) => Trouble::Other(why),
                    }),
                    discard: DiscardGuard::new(),
                });
                self.show_failure(failed)
            }
            SourceControlAnswer::FixSent { sent, .. } => {
                let asked = self
                    .in_flight
                    .take_if(|ask| matches!(ask, SourceControlAsk::FixCommit { .. }));
                if asked.is_some() {
                    if sent.is_ok() {
                        self.close_modal();
                    } else if let Some(modal) = &mut self.modal {
                        modal.disarm();
                    }
                }
                false
            }
            SourceControlAnswer::Pushed(pushed) => {
                let asked = self
                    .in_flight
                    .take_if(|ask| matches!(ask, SourceControlAsk::Push(_)));
                match pushed {
                    Ok(PushOutcome::NeedsForceWithLease {
                        branch,
                        local_head,
                        reason,
                    }) if asked.is_some() => self.show_failure(Some(Modal::ConfirmForcePush {
                        branch,
                        local_head,
                        reason,
                    })),
                    Ok(_) | Err(_) => false,
                }
            }
            SourceControlAnswer::PullCreated(created) => {
                let asked = self
                    .in_flight
                    .take_if(|ask| matches!(ask, SourceControlAsk::CreatePull(_)));
                let Some(SourceControlAsk::CreatePull(asked)) = asked else {
                    return false;
                };
                self.unsent_pull = PullDraft::default();
                let failed = created.err().map(|uncreated| {
                    let base = asked.base.unwrap_or_default();
                    let initial = PullDraft {
                        title: asked.title.clone(),
                        body: asked.body.clone(),
                        base: base.clone(),
                        draft: asked.draft,
                    };
                    Modal::CreatePull {
                        title: Field::new(asked.title),
                        body: Field::new(asked.body),
                        base: Field::new(base),
                        draft: asked.draft,
                        initial,
                        focus: PullField::Title,
                        scroll: 0,
                        trouble: Some(explained(&uncreated)),
                        discard: DiscardGuard::new(),
                    }
                });
                self.show_failure(failed)
            }
            SourceControlAnswer::Drafted(request, drafted) => {
                if let Some(SourceControlAsk::Draft(active)) = &self.in_flight
                    && *active == request
                {
                    self.in_flight = None;
                    self.drafted(request.kind, drafted);
                }
                true
            }
        }
    }

    fn show_failure(&mut self, failed: Option<Modal>) -> bool {
        self.modal = failed;
        self.open |= self.modal.is_some();
        self.modal.is_some()
    }

    fn drafted(&mut self, kind: DraftKind, drafted: Result<DraftedText, String>) {
        let Some(modal) = &mut self.modal else {
            return;
        };
        modal.disarm();
        let DraftedText { title, body } = match drafted {
            Ok(drafted) => drafted,
            Err(why) => return modal.told(why),
        };
        match (kind, modal) {
            (
                DraftKind::Commit | DraftKind::Amend,
                Modal::Commit {
                    message, trouble, ..
                },
            ) => {
                let combined = if body.is_empty() {
                    title
                } else {
                    format!("{title}\n\n{body}")
                };
                let (clean, _) =
                    sanitize_draft_input(&combined, TEXT_BYTES_MAX, PASTE_SCAN_BYTES_MAX);
                *message = Field::new(clean);
                *trouble = None;
            }
            (
                DraftKind::PullRequest,
                Modal::CreatePull {
                    title: shown_title,
                    body: shown_body,
                    trouble,
                    ..
                },
            ) => {
                let (clean_title, _) =
                    sanitize_draft_input(&title, TEXT_BYTES_MAX, PASTE_SCAN_BYTES_MAX);
                let (clean_body, _) =
                    sanitize_draft_input(&body, TEXT_BYTES_MAX, PASTE_SCAN_BYTES_MAX);
                *shown_title = Field::new(clean_title.replace('\n', " "));
                *shown_body = Field::new(clean_body);
                *trouble = None;
            }
            (
                DraftKind::Commit | DraftKind::Amend | DraftKind::PullRequest,
                Modal::Commit { .. } | Modal::CreatePull { .. } | Modal::ConfirmForcePush { .. },
            ) => {}
        }
    }

    pub fn paste(&mut self, text: &str) -> bool {
        match &mut self.modal {
            Some(modal) if self.in_flight.is_none() => modal.insert(text),
            Some(_) | None => false,
        }
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> DrawerAction {
        if key.kind == KeyEventKind::Release {
            return DrawerAction::None;
        }
        if self.modal.is_some() {
            return self.modal_key(key, shortcuts);
        }
        let files = self.status.as_ref().map_or(0, |s| s.files.len());
        let pane_key = PaneKey::of(key, shortcuts);
        match pane_key {
            PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => {
                self.selected += 1;
                self.keep_selected_in(files);
                return DrawerAction::None;
            }
            PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => {
                self.selected = self.selected.saturating_sub(1);
                return DrawerAction::None;
            }
            _ if key.kind != KeyEventKind::Press => return DrawerAction::None,
            _ => {}
        }
        match pane_key {
            PaneKey::Shortcut('s') | PaneKey::Bare(KeyCode::Esc) => self.open = false,
            PaneKey::Shortcut('r') => return self.read_status(),
            PaneKey::Bare(KeyCode::Enter) => return self.toggle_selected(),
            PaneKey::Shortcut('a') => {
                return self.begin(SourceControlAsk::Stage {
                    target: StageTarget::All,
                    change: StageChange::Stage,
                });
            }
            PaneKey::Shortcut('U') => {
                return self.begin(SourceControlAsk::Stage {
                    target: StageTarget::All,
                    change: StageChange::Unstage,
                });
            }
            PaneKey::Shortcut('c') => return self.compose_commit(false),
            PaneKey::Shortcut('A') => return self.compose_commit(true),
            PaneKey::Shortcut('p') => {
                return self.begin(SourceControlAsk::Push(ManualPush::FastForward));
            }
            PaneKey::Shortcut('P') => self.compose_pull(),
            _ => {}
        }
        DrawerAction::None
    }

    fn selected_change(&self) -> Option<(&WorktreeFile, StageChange)> {
        let file = self.status.as_ref()?.files.get(self.selected)?;
        let change = match file.state {
            FileState::Staged => StageChange::Unstage,
            FileState::Untracked | FileState::Unstaged | FileState::PartlyStaged => {
                StageChange::Stage
            }
        };
        Some((file, change))
    }

    fn toggle_selected(&mut self) -> DrawerAction {
        let Some((file, change)) = self.selected_change() else {
            return DrawerAction::None;
        };
        match StagePaths::parse(vec![file.path.clone()]) {
            Ok(paths) => self.begin(SourceControlAsk::Stage {
                target: StageTarget::Paths(paths),
                change,
            }),
            Err(why) => {
                self.reading = Reading::Failed(why);
                DrawerAction::None
            }
        }
    }

    fn modal_key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> DrawerAction {
        let bare = key.modifiers.is_empty();
        let pressed = key.kind == KeyEventKind::Press;
        if bare && key.code == KeyCode::Esc {
            let Some(modal) = self.modal.as_mut() else {
                return DrawerAction::None;
            };
            match &self.in_flight {
                Some(_) if !pressed => {}
                Some(SourceControlAsk::Draft(request)) => {
                    request.cancel.give_up();
                    modal.disarm();
                    self.in_flight = None;
                }
                Some(_) => self.close_modal(),
                None => match modal.on_esc(key.kind) {
                    DiscardOutcome::Close => self.close_modal(),
                    DiscardOutcome::Ignore | DiscardOutcome::Armed => {}
                },
            }
            return DrawerAction::None;
        }
        if let Some(modal) = self.modal.as_mut() {
            modal.on_non_esc(key.kind);
        }
        if self.in_flight.is_some() {
            return DrawerAction::None;
        }
        let Some(modal) = self.modal.as_mut() else {
            return DrawerAction::None;
        };
        if let Modal::ConfirmForcePush { local_head, .. } = modal {
            if !pressed {
                return DrawerAction::None;
            }
            let push = match PaneKey::of(key, shortcuts) {
                PaneKey::Shortcut('y') | PaneKey::Ctrl('y') => Some(ManualPush::ForceWithLease {
                    confirmed_head: Some(local_head.clone()),
                }),
                PaneKey::Shortcut('n') => None,
                _ => return DrawerAction::None,
            };
            self.modal = None;
            return push.map_or(DrawerAction::None, |push| {
                self.begin(SourceControlAsk::Push(push))
            });
        }
        if let Some(edit) = field_edit(key) {
            if let Some((field, _)) = modal.edited() {
                edit(field);
            }
            return DrawerAction::None;
        }
        if key.modifiers == KeyModifiers::CONTROL {
            return match key.code {
                KeyCode::Char(ch) if pressed => self.modal_ctrl(ch),
                _ => DrawerAction::None,
            };
        }
        match (key.code, &mut *modal) {
            (KeyCode::Tab, Modal::CreatePull { focus, .. }) if bare => *focus = focus.next(),
            (KeyCode::BackTab, Modal::CreatePull { focus, .. })
            | (KeyCode::Tab, Modal::CreatePull { focus, .. })
                if key.code == KeyCode::BackTab || key.modifiers == KeyModifiers::SHIFT =>
            {
                *focus = focus.previous();
            }
            (
                KeyCode::Enter,
                Modal::CreatePull {
                    focus: focus @ (PullField::Title | PullField::Base),
                    ..
                },
            ) if bare => *focus = focus.next(),
            (KeyCode::Enter, _) if bare => {
                modal.insert("\n");
            }
            (KeyCode::Char(ch), _) if bare || key.modifiers == KeyModifiers::SHIFT => {
                modal.insert(ch.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
        DrawerAction::None
    }

    fn modal_ctrl(&mut self, ch: char) -> DrawerAction {
        assert!(
            self.modal.as_ref().is_none_or(|modal| !modal.is_armed()),
            "control shortcuts run only after discard confirmation is disarmed"
        );
        let ask = match (ch, self.modal.as_mut()) {
            ('a', Some(Modal::Commit { .. })) => return self.toggle_amend(),
            ('a', Some(modal @ Modal::CreatePull { .. })) => {
                if let Some((field, _)) = modal.edited() {
                    field.move_home();
                }
                return DrawerAction::None;
            }
            ('d', Some(Modal::CreatePull { draft, .. })) => {
                *draft = !*draft;
                return DrawerAction::None;
            }
            ('g', Some(Modal::Commit { amend: false, .. })) => {
                SourceControlAsk::Draft(DraftRequest::new(DraftKind::Commit))
            }
            ('g', Some(Modal::Commit { amend: true, .. })) => {
                SourceControlAsk::Draft(DraftRequest::new(DraftKind::Amend))
            }
            ('g', Some(Modal::CreatePull { .. })) => {
                SourceControlAsk::Draft(DraftRequest::new(DraftKind::PullRequest))
            }
            (
                'f',
                Some(Modal::Commit {
                    trouble: Some(Trouble::Commit(why)),
                    ..
                }),
            ) => {
                return DrawerAction::FixCommitWithAgent(why.clone());
            }
            (
                's',
                Some(Modal::Commit {
                    message,
                    amend,
                    trouble,
                    ..
                }),
            ) => {
                if message.as_str().trim().is_empty() {
                    *trouble = Some(Trouble::Other("the commit message is empty".to_owned()));
                    return DrawerAction::None;
                }
                *trouble = None;
                SourceControlAsk::Commit {
                    message: message.as_str().to_owned(),
                    amend: *amend,
                }
            }
            (
                's',
                Some(Modal::CreatePull {
                    title,
                    body,
                    base,
                    draft,
                    trouble,
                    ..
                }),
            ) => {
                if title.as_str().trim().is_empty() {
                    *trouble = Some("the PR title is empty".to_owned());
                    return DrawerAction::None;
                }
                *trouble = None;
                let base = base.as_str().trim();
                SourceControlAsk::CreatePull(NewPull {
                    title: title.as_str().trim().to_owned(),
                    body: body.as_str().to_owned(),
                    base: (!base.is_empty()).then(|| base.to_owned()),
                    draft: *draft,
                })
            }
            _ => return DrawerAction::None,
        };
        self.begin(ask)
    }

    #[must_use]
    pub fn split_body(&self, body: Rect) -> (Rect, Rect) {
        if !self.open || body.height < 4 {
            return (body, Rect::default());
        }
        let drawer_height = (body.height / 2).clamp(4, 12).min(body.height - 1);
        let diff_height = body.height - drawer_height;
        let diff_area = Rect::new(body.x, body.y, body.width, diff_height);
        let drawer_area = Rect::new(body.x, body.y + diff_height, body.width, drawer_height);
        (diff_area, drawer_area)
    }

    pub(crate) fn footer_state(&self) -> DrawerFooterState {
        match (&self.reading, &self.in_flight, &self.status) {
            (Reading::Failed(_), _, _) => DrawerFooterState::Failed,
            (Reading::InFlight, _, _) | (_, Some(_), _) | (_, _, None) => {
                DrawerFooterState::ReloadOnly
            }
            (Reading::Idle, None, Some(status)) => {
                if let Some((_, change)) = self.selected_change() {
                    DrawerFooterState::Populated(change)
                } else {
                    assert!(
                        status.files.is_empty(),
                        "a populated drawer has a selected file"
                    );
                    DrawerFooterState::Clean
                }
            }
        }
    }

    fn header(&self, width: usize) -> String {
        const TITLE: &str = " Source Control";
        const SHORT: &str = " Git";
        const SEPARATOR: &str = " · ";

        if width == 0 {
            return String::new();
        }
        let detail = match (&self.in_flight, &self.reading, &self.status) {
            (Some(ask), _, _) => Cow::Borrowed(ask.label()),
            (_, Reading::InFlight, _) => Cow::Borrowed(SourceControlAsk::Status.label()),
            (_, _, Some(status)) => Cow::Owned(counts(status)),
            (_, _, None) => {
                return if cells(TITLE) <= width {
                    TITLE.to_owned()
                } else {
                    format!(" {}", cut("Git", width - 1))
                };
            }
        };
        let separator_width = cells(SEPARATOR);
        let suffix_width = separator_width + cells(&detail);
        if let Some(status) = &self.status {
            let branch = sanitize_display(status.branch.as_deref().unwrap_or("detached"));
            for title in [TITLE, SHORT] {
                let overhead = cells(title) + separator_width + suffix_width;
                if overhead < width {
                    let name = cut(&branch, width - overhead);
                    if name != "…" || branch == "…" {
                        let fitted = format!("{title}{SEPARATOR}{name}{SEPARATOR}{detail}");
                        assert!(cells(&fitted) <= width, "branch leaves room for status");
                        return fitted;
                    }
                }
            }
        }
        let title = if self.status.is_none() && cells(TITLE) + suffix_width <= width {
            TITLE
        } else {
            SHORT
        };
        let fitted = if cells(title) + suffix_width <= width {
            format!("{title}{SEPARATOR}{detail}")
        } else {
            format!(" {}", cut(&detail, width - 1))
        };
        assert!(cells(&fitted) <= width, "drawer status fits its header");
        fitted
    }

    fn empty_note(&self, shortcuts: SingleKeyShortcuts) -> Option<(String, Style)> {
        let dim = Style::new().fg(moonlight::MUTE);
        match (&self.reading, &self.status) {
            (Reading::Failed(why), None) => {
                let suffix = menu::pane_key_label('r', shortcuts)
                    .map_or_else(String::new, |retry| format!(" · {retry} retry"));
                Some((format!(" {why}{suffix}"), Style::new().fg(moonlight::RED)))
            }
            (Reading::Idle | Reading::InFlight, None) => {
                Some((" reading git status…".to_owned(), dim))
            }
            (_, Some(status)) if status.files.is_empty() => {
                Some((" working tree clean".to_owned(), dim))
            }
            (_, Some(_)) => None,
        }
    }

    pub fn draw_drawer(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<CursorPlacement> {
        if area.is_empty() {
            return None;
        }
        let header_style = Style::new()
            .bg(moonlight::HEADER)
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD);
        for x in area.left()..area.right() {
            buffer[(x, area.y)].set_symbol(" ").set_style(header_style);
        }
        buffer.set_line(
            area.x,
            area.y,
            &Line::styled(self.header(usize::from(area.width)), header_style),
            area.width,
        );
        if area.height <= 1 {
            return cursor::navigation_on_row(buffer, area, area.y);
        }
        let list_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        if let Some((note, style)) = self.empty_note(shortcuts) {
            let lines = brief::paragraphs(&note, usize::from(list_area.width), style);
            for (y, line) in (list_area.top()..list_area.bottom()).zip(&lines) {
                buffer.set_line(list_area.x, y, line, list_area.width);
            }
            return cursor::navigation_on_row(buffer, list_area, list_area.y);
        }
        let files = self.status.as_ref().map_or(&[][..], |s| &s.files);
        let start = (self.selected + 1).saturating_sub(usize::from(list_area.height));
        let rows = (list_area.top()..list_area.bottom()).zip(files.iter().enumerate().skip(start));
        let mut selected_y = area.y;
        for (y, (index, file)) in rows {
            let selected = index == self.selected;
            let row_style = if selected {
                selected_y = y;
                Style::new().bg(moonlight::CURSOR)
            } else {
                Style::new()
            };
            for x in list_area.left()..list_area.right() {
                buffer[(x, y)].set_symbol(" ").set_style(row_style);
            }
            let (badge, badge_color) = match file.state {
                FileState::Untracked => ("[?] ", moonlight::MUTE),
                FileState::PartlyStaged => ("[±] ", moonlight::YELLOW),
                FileState::Staged => ("[S] ", moonlight::GREEN),
                FileState::Unstaged => ("[M] ", moonlight::RED),
            };
            let line = Line::from(vec![
                Span::styled(if selected { "▸" } else { " " }, row_style.fg(ACCENT)),
                Span::styled(badge, row_style.fg(badge_color)),
                Span::styled(sanitize_display(&file.path), row_style.fg(moonlight::TEXT)),
            ]);
            buffer.set_line(list_area.x, y, &line, list_area.width);
        }
        cursor::navigation_on_row(buffer, area, selected_y)
    }

    pub fn draw_modal(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        wall: SystemTime,
        has_free_agent: bool,
        shortcuts: SingleKeyShortcuts,
    ) -> (Cadence, Option<CursorPlacement>) {
        let Some(modal) = self.modal.as_mut() else {
            return (Cadence::default(), None);
        };
        let Some(box_room) = BoxRoom::of(area) else {
            return (Cadence::default(), None);
        };
        let (inner, room) = (box_room.inner(), box_room.room());
        if inner < 4 || room < 4 {
            return (Cadence::default(), None);
        }
        let busy = self.in_flight.is_some();
        let dim = Style::new().fg(moonlight::MUTE);
        let (title, content, caret) = match modal {
            Modal::Commit { message, amend, .. } => {
                let title = if *amend { "Amend commit" } else { "Commit" };
                if busy {
                    let lines = if message.is_empty() {
                        vec![Line::styled(" (empty)", dim)]
                    } else {
                        brief::paragraphs(message.as_str(), inner, dim)
                    };
                    (title, lines, None)
                } else {
                    let (lines, row, column) = editor(message, inner);
                    let caret = ModalCaret {
                        row,
                        column,
                        shown_from: row,
                    };
                    (title, lines, Some(caret))
                }
            }
            Modal::CreatePull {
                title,
                body,
                base,
                draft,
                focus,
                ..
            } => {
                let heading = if *draft {
                    "Create draft PR"
                } else {
                    "Create PR"
                };
                let fields = [
                    (PullField::Title, "Title", &*title),
                    (PullField::Body, "Body", &*body),
                    (PullField::Base, "Base", &*base),
                ];
                let (lines, caret) = pull_fields(&fields, (!busy).then_some(*focus), inner);
                (heading, lines, caret)
            }
            Modal::ConfirmForcePush {
                branch,
                local_head,
                reason,
            } => {
                let text = format!("{branch} is at {}.\n{reason}", short_sha(local_head));
                let lines = brief::paragraphs(&text, inner, Style::new());
                ("Push with --force-with-lease?", lines, None)
            }
        };
        let footer = match &self.in_flight {
            Some(ask) => {
                assert!(caret.is_none(), "a busy modal cannot show an edit cursor");
                assert!(
                    !modal.is_armed(),
                    "a busy modal cannot offer to discard edits"
                );
                busy_footer(ask, box_room, wall)
            }
            None => modal_footer(modal, inner, room, has_free_agent, shortcuts),
        };
        let content_room = room.saturating_sub(footer.len()).max(1);
        let start = match (modal.scroll_mut(), caret) {
            (Some(scroll), Some(caret)) => {
                *scroll = caret.scrolled(*scroll, content_room, content.len());
                *scroll
            }
            (Some(scroll), None) => {
                *scroll = (*scroll).min(content.len().saturating_sub(content_room));
                *scroll
            }
            (None, _) => 0,
        };
        let mut lines: Vec<Line<'static>> =
            content.into_iter().skip(start).take(content_room).collect();
        lines.extend(footer);
        let right: Cow<'_, str> = if let Some(ask) = &self.in_flight {
            Cow::Borrowed(ask.label())
        } else if matches!(modal, Modal::Commit { .. }) {
            match (&self.reading, &self.status) {
                (_, Some(status)) => Cow::Owned(staged_summary(status)),
                (Reading::InFlight, None) => Cow::Borrowed(SourceControlAsk::Status.label()),
                (_, None) => Cow::Borrowed(""),
            }
        } else {
            Cow::Borrowed("")
        };
        let drawn = box_room.draw(buffer, title, &right, &lines);
        let shown = cursor::box_content(drawn);
        let mut cadence = Cadence::default();
        if busy {
            cadence.spin();
        }
        let cursor = match caret {
            Some(ModalCaret { row, column, .. }) => {
                CursorPlacement::text_input_at(shown, row - start, column)
            }
            None => cursor::navigation_on_row(buffer, shown, shown.y),
        };
        (cadence, cursor)
    }
}

fn staged_summary(status: &WorktreeStatus) -> String {
    let staged = status.files.iter().filter(|file| file.state.is_staged());
    format!("{}/{} staged", staged.count(), status.files.len())
}

fn counts(status: &WorktreeStatus) -> String {
    let mut parts = vec![staged_summary(status)];
    if let Some(Divergence { ahead, behind }) = status.upstream {
        if ahead > 0 {
            parts.push(format!("↑{ahead}"));
        }
        if behind > 0 {
            parts.push(format!("↓{behind}"));
        }
    }
    if let Some(operation) = status.in_progress {
        parts.push(format!("!{operation}"));
    }
    parts.join(" ")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ModalCaret {
    row: usize,
    column: u16,
    shown_from: usize,
}

impl ModalCaret {
    fn scrolled(self, scroll: usize, room: usize, rows: usize) -> usize {
        assert!(room > 0, "the caret has a row to stand on");
        assert!(self.shown_from <= self.row && self.row < rows);
        let start = scroll
            .min(self.shown_from)
            .max((self.row + 1).saturating_sub(room))
            .min(rows.saturating_sub(room));
        assert!((start..start + room).contains(&self.row));
        start
    }
}

fn editor(field: &Field<String>, inner: usize) -> (Vec<Line<'static>>, usize, u16) {
    wrap_editable_lines(
        field.as_str(),
        field.cursor(),
        inner.saturating_sub(2).max(1),
    )
}

fn pull_fields(
    fields: &[(PullField, &str, &Field<String>); 3],
    focus: Option<PullField>,
    inner: usize,
) -> (Vec<Line<'static>>, Option<ModalCaret>) {
    let mut lines = Vec::new();
    let mut caret = None;
    let dim = Style::new().fg(moonlight::MUTE);
    let value_style = if focus.is_none() { dim } else { Style::new() };
    for (field, label, text) in fields {
        let focused = focus == Some(*field);
        let (mark, style) = if focused {
            ("▸", Style::new().fg(ACCENT))
        } else {
            (" ", dim)
        };
        let label_row = lines.len();
        lines.push(Line::styled(format!("{mark}{label}"), style));
        if focused {
            let (written, row_in_field, column) = editor(text, inner);
            let row = lines.len() + row_in_field;
            caret = Some(ModalCaret {
                row,
                column,
                shown_from: if row_in_field == 0 { label_row } else { row },
            });
            lines.extend(written);
        } else if text.is_empty() {
            lines.push(Line::styled(" (empty)", style));
        } else {
            lines.extend(brief::paragraphs(text.as_str(), inner, value_style));
        }
    }
    assert_eq!(
        caret.is_some(),
        focus.is_some(),
        "only an editable field has a caret"
    );
    (lines, caret)
}

fn busy_footer(ask: &SourceControlAsk, area: BoxRoom, wall: SystemTime) -> Vec<Line<'static>> {
    let (inner, room) = (area.inner(), area.room());
    assert!(room >= 4, "a modal has space for content, status and Esc");
    let waiting = |text: &str| {
        menu::waiting(
            text,
            inner,
            Style::new().fg(moonlight::MUTE),
            sidebar::frame(wall),
        )
    };
    let status_rows = room - 2;
    let (mut status, action) = if let SourceControlAsk::Draft(_) = ask {
        let action = if inner >= cells(" <ESC> Cancel draft") {
            "Cancel draft"
        } else {
            "Cancel"
        };
        (waiting(ask.label()), action)
    } else {
        let mut status = waiting(&format!("{} · closing leaves it running", ask.label()));
        if status.len() > status_rows {
            status = waiting("Keeps running");
        }
        (status, "Close")
    };
    status.truncate(status_rows);
    let mut lines = Vec::with_capacity(status.len() + 2);
    if status.len() < status_rows {
        lines.push(Line::default());
    }
    lines.extend(status);
    lines.push(menu::keys_line(inner, &[(Hint::Esc, action)]));
    assert!(
        lines.len() < room,
        "the footer leaves a row for the submitted text"
    );
    lines
}

fn modal_footer(
    modal: &Modal,
    inner: usize,
    room: usize,
    has_free_agent: bool,
    shortcuts: SingleKeyShortcuts,
) -> Vec<Line<'static>> {
    let confirm_push_keys = [
        (
            menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y')),
            "Push",
        ),
        (Hint::Esc, "Cancel"),
    ];
    let (trouble, keys): (Option<&str>, &[(Hint, &str)]) = match modal {
        Modal::Commit {
            trouble, discard, ..
        } if discard.is_armed() => (trouble.as_ref().map(Trouble::why), &[DiscardGuard::HINT]),
        Modal::CreatePull {
            trouble, discard, ..
        } if discard.is_armed() => (trouble.as_deref(), &[DiscardGuard::HINT]),
        Modal::Commit {
            trouble: Some(trouble @ Trouble::Commit(_)),
            ..
        } if has_free_agent => (
            Some(trouble.why()),
            &[
                (Hint::Ctrl('s'), "Retry"),
                (Hint::Ctrl('f'), "Fix with agent"),
                (Hint::Ctrl('a'), "Amend"),
                (Hint::Ctrl('g'), "AI draft"),
                (Hint::Esc, "Cancel"),
            ],
        ),
        Modal::Commit {
            trouble: Some(trouble @ Trouble::Commit(_)),
            ..
        } => (
            Some(trouble.why()),
            &[
                (Hint::Ctrl('s'), "Retry"),
                (Hint::Ctrl('a'), "Amend"),
                (Hint::Ctrl('g'), "AI draft"),
                (Hint::Esc, "Cancel"),
            ],
        ),
        Modal::Commit { trouble, .. } => (
            trouble.as_ref().map(Trouble::why),
            &[
                (Hint::Ctrl('s'), "Commit"),
                (Hint::Ctrl('a'), "Amend"),
                (Hint::Ctrl('g'), "AI draft"),
                (Hint::Esc, "Cancel"),
            ],
        ),
        Modal::CreatePull { trouble, .. } => (
            trouble.as_deref(),
            &[
                (Hint::Ctrl('s'), "Create"),
                (Hint::Tab, "Field"),
                (Hint::Ctrl('d'), "Draft"),
                (Hint::Ctrl('g'), "AI draft"),
                (Hint::Esc, "Cancel"),
            ],
        ),
        Modal::ConfirmForcePush { .. } => (None, &confirm_push_keys),
    };
    let mut lines = vec![Line::default()];
    if let Some(why) = trouble {
        let key_rows = keys.len().div_ceil(MODAL_KEYS_A_ROW);
        let told_max = (room / 2).min(room.saturating_sub(key_rows + 2)).max(1);
        let mut told = brief::paragraphs(why, inner, Style::new().fg(moonlight::RED));
        lines.extend(told.split_off(told.len().saturating_sub(told_max)));
    }
    lines.extend(
        keys.chunks(MODAL_KEYS_A_ROW)
            .map(|row| menu::keys_line(inner, row)),
    );
    lines
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::Duration;

    use lune_domain::mux::OwnMade;
    use ratatui::buffer::Cell;

    use super::*;

    const ON: SingleKeyShortcuts = SingleKeyShortcuts::Enabled;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn typed(drawer: &mut SourceControlDrawer, text: &str) {
        for ch in text.chars() {
            assert_eq!(
                drawer.key(&press(KeyCode::Char(ch)), ON),
                DrawerAction::None
            );
        }
    }

    fn feat() -> ShortBranch {
        ShortBranch::parse("feat").unwrap()
    }

    fn oid() -> GitOid {
        GitOid::parse(&"0123456789".repeat(4)).unwrap()
    }

    fn status(state: FileState) -> WorktreeStatus {
        WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: Some("main".to_owned()),
            upstream: Some(Divergence {
                ahead: 1,
                behind: 0,
            }),
            files: vec![WorktreeFile {
                path: "src/lib.rs".to_owned(),
                state,
            }],
            in_progress: None,
            head_message: None,
        }
    }

    fn opened() -> SourceControlDrawer {
        let mut drawer = SourceControlDrawer::new();
        assert_eq!(drawer.open(), DrawerAction::Ask(SourceControlAsk::Status));
        assert!(!drawer.answered(SourceControlAnswer::Status(Ok(status(FileState::Unstaged)))));
        drawer
    }

    fn start_draft(drawer: &mut SourceControlDrawer, kind: DraftKind) -> DraftRequest {
        let DrawerAction::Ask(SourceControlAsk::Draft(request)) = drawer.key(&ctrl('g'), ON) else {
            panic!("Ctrl G starts a draft");
        };
        assert_eq!(request.kind, kind);
        assert!(request.wanted.still());
        request
    }

    fn commit_of(message: &str) -> DrawerAction {
        DrawerAction::Ask(SourceControlAsk::Commit {
            message: message.to_owned(),
            amend: false,
        })
    }

    fn hook_failed() -> SourceControlAnswer {
        SourceControlAnswer::Committed(Err(Uncommitted::Rejected("hook: rustfmt".to_owned())))
    }

    fn failed_commit(drawer: &mut SourceControlDrawer, message: &str) {
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(drawer, message);
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of(message));
        assert!(drawer.answered(hook_failed()));
    }

    fn handed_off(drawer: &mut SourceControlDrawer) -> SourceControlAsk {
        assert_eq!(
            drawer.key(&ctrl('f'), ON),
            DrawerAction::FixCommitWithAgent("hook: rustfmt".to_owned())
        );
        let agent = TerminalKey {
            id: NonZeroU32::MIN,
            made: OwnMade::from_nanos(0),
        };
        match drawer.hand_off(agent, "claude".to_owned(), "fix it".to_owned()) {
            DrawerAction::Ask(ask) => ask,
            action => panic!("the fix is asked for, not {action:?}"),
        }
    }

    fn fix_sent() -> SourceControlAnswer {
        SourceControlAnswer::FixSent {
            label: "claude".to_owned(),
            sent: Ok(()),
        }
    }

    fn text_of(buffer: &Buffer) -> String {
        buffer.content().iter().map(Cell::symbol).collect()
    }

    fn shown_modal(drawer: &mut SourceControlDrawer, area: Rect, has_free_agent: bool) -> String {
        let mut buffer = Buffer::empty(area);
        drawer.draw_drawer(&mut buffer, area, ON);
        let _ = drawer.draw_modal(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            has_free_agent,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        text_of(&buffer)
    }

    fn shown(drawer: &mut SourceControlDrawer, area: Rect) -> String {
        shown_modal(drawer, area, true)
    }

    fn shown_with(
        drawer: &SourceControlDrawer,
        area: Rect,
        shortcuts: SingleKeyShortcuts,
    ) -> String {
        let mut buffer = Buffer::empty(area);
        drawer.draw_drawer(&mut buffer, area, shortcuts);
        text_of(&buffer)
    }

    #[test]
    fn enter_toggles_the_stage_of_the_selected_file() {
        let mut drawer = opened();
        let paths = StagePaths::parse(vec!["src/lib.rs".to_owned()]).unwrap();
        let asks = |change| {
            DrawerAction::Ask(SourceControlAsk::Stage {
                target: StageTarget::Paths(paths.clone()),
                change,
            })
        };
        let enter = press(KeyCode::Enter);
        assert_eq!(drawer.key(&enter, ON), asks(StageChange::Stage));
        assert_eq!(drawer.key(&enter, ON), DrawerAction::None);
        let files = status(FileState::Staged).files;
        assert!(!drawer.answered(SourceControlAnswer::Staged(Ok(files))));
        assert_eq!(drawer.key(&enter, ON), asks(StageChange::Unstage));
    }

    #[test]
    fn a_failed_commit_keeps_its_message_through_retry_and_handoff() {
        let mut drawer = opened();
        failed_commit(&mut drawer, "Add it");
        assert!(shown(&mut drawer, Rect::new(0, 0, 72, 20)).contains("hook: rustfmt"));

        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
        assert!(drawer.answered(hook_failed()));
        handed_off(&mut drawer);
        assert!(drawer.has_modal());
        assert_eq!(drawer.key(&ctrl('f'), ON), DrawerAction::None);
        assert!(!drawer.answered(fix_sent()));
        assert!(!drawer.has_modal());
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
    }

    #[test]
    fn a_handoff_that_fails_keeps_the_commit_error_to_send_again() {
        let mut drawer = opened();
        failed_commit(&mut drawer, "Add it");
        let lost = handed_off(&mut drawer).lost("terminal 1 shows a menu".to_owned());
        assert_eq!(
            lost.news(),
            Some((
                Level::Error,
                "send to claude: terminal 1 shows a menu".to_owned()
            ))
        );
        assert!(!drawer.answered(lost), "the host tells why");
        let text = shown(&mut drawer, Rect::new(0, 0, 72, 20));
        assert!(text.contains("hook: rustfmt"), "{text}");
        assert!(text.contains("Add it"), "{text}");
        handed_off(&mut drawer);
    }

    #[test]
    fn a_handoff_left_with_esc_keeps_the_message_and_closes_no_later_modal() {
        let mut drawer = opened();
        failed_commit(&mut drawer, "Add it");
        handed_off(&mut drawer);
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());
        assert!(!drawer.answered(fix_sent()));
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert!(!drawer.answered(fix_sent()));
        assert!(drawer.has_modal());
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
    }

    #[test]
    fn a_commit_in_flight_is_sent_once_and_comes_back_when_it_fails_unseen() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Add it");
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
        assert_eq!(drawer.key(&ctrl('s'), ON), DrawerAction::None);
        typed(&mut drawer, "lost");
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());
        assert_eq!(
            drawer.key(&press(KeyCode::Char('p')), ON),
            DrawerAction::None
        );
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert!(!drawer.has_modal());

        assert!(drawer.answered(hook_failed()));
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
    }

    #[test]
    fn an_answer_to_an_ask_of_an_earlier_panel_leaves_what_is_typed() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "New");
        let committed = Committed {
            oid: oid(),
            summary: "Old".to_owned(),
        };
        assert!(!drawer.answered(SourceControlAnswer::Committed(Ok(committed))));
        assert!(!drawer.answered(hook_failed()));
        let needs = PushOutcome::NeedsForceWithLease {
            branch: feat(),
            local_head: oid(),
            reason: "diverged".to_owned(),
        };
        assert!(!drawer.answered(SourceControlAnswer::Pushed(Ok(needs))));
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("New"));
    }

    #[test]
    fn a_force_push_takes_a_y_and_no_enter() {
        let mut drawer = opened();
        let push = |push| DrawerAction::Ask(SourceControlAsk::Push(push));
        assert_eq!(
            drawer.key(&press(KeyCode::Char('p')), ON),
            push(ManualPush::FastForward)
        );
        let needs = PushOutcome::NeedsForceWithLease {
            branch: feat(),
            local_head: oid(),
            reason: "diverged after rebase".to_owned(),
        };
        assert!(drawer.answered(SourceControlAnswer::Pushed(Ok(needs))));
        assert_eq!(drawer.key(&press(KeyCode::Enter), ON), DrawerAction::None);
        assert!(drawer.has_modal());
        assert_eq!(
            drawer.key(&press(KeyCode::Char('y')), ON),
            push(ManualPush::ForceWithLease {
                confirmed_head: Some(oid()),
            })
        );
        assert!(!drawer.has_modal());
    }

    #[test]
    fn a_pull_request_keeps_its_fields_when_gh_fails() {
        let mut drawer = opened();
        assert_eq!(
            drawer.start(SourceControlIntent::CreatePull),
            DrawerAction::None
        );
        let request = start_draft(&mut drawer, DraftKind::PullRequest);
        let drafted = DraftedText {
            title: "Add source control".to_owned(),
            body: "Summary".to_owned(),
        };
        let answer = SourceControlAnswer::Drafted(request, Ok(drafted));
        assert!(drawer.answered(answer));
        drawer.key(&ctrl('d'), ON);
        let asked = DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
            title: "Add source control".to_owned(),
            body: "Summary".to_owned(),
            base: Some("main".to_owned()),
            draft: true,
        }));
        assert_eq!(drawer.key(&ctrl('s'), ON), asked);
        let doubt = Uncreated::InDoubt("gh: it did not answer in time".to_owned());
        assert!(drawer.answered(SourceControlAnswer::PullCreated(Err(doubt))));
        let text = shown(&mut drawer, Rect::new(0, 0, 90, 24));
        assert!(text.contains("GitHub may have the PR"), "{text}");
        assert_eq!(drawer.key(&ctrl('s'), ON), asked);
    }

    #[test]
    fn a_draft_left_with_esc_writes_over_nothing() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        let request = start_draft(&mut drawer, DraftKind::Commit);
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(drawer.has_modal());
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Mine");
        let drafted = DraftedText {
            title: "Late".to_owned(),
            body: String::new(),
        };
        let late = SourceControlAnswer::Drafted(request, Ok(drafted));
        assert!(drawer.answered(late));
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Mine"));
    }

    #[test]
    fn single_keys_follow_the_shortcuts_setting() {
        let p = press(KeyCode::Char('p'));
        let alt_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT);
        for (mode, pushes, leaves) in [
            (SingleKeyShortcuts::Enabled, Some(&p), &alt_o),
            (SingleKeyShortcuts::Alt, Some(&alt_o), &p),
            (SingleKeyShortcuts::Disabled, None, &p),
        ] {
            let mut drawer = opened();
            assert_eq!(drawer.key(leaves, mode), DrawerAction::None, "{mode:?}");
            if let Some(key) = pushes {
                assert_eq!(
                    drawer.key(key, mode),
                    DrawerAction::Ask(SourceControlAsk::Push(ManualPush::FastForward)),
                    "{mode:?}"
                );
            }
            assert_eq!(drawer.key(&press(KeyCode::Esc), mode), DrawerAction::None);
            assert!(!drawer.is_open(), "{mode:?}");
        }
    }

    #[test]
    fn a_failed_read_says_why_and_stops_loading() {
        let mut drawer = SourceControlDrawer::new();
        let _ = drawer.open();
        assert!(!drawer.answered(SourceControlAnswer::Status(Err("no repository".to_owned()))));
        let text = shown(&mut drawer, Rect::new(0, 0, 60, 6));
        assert!(text.contains("no repository · r retry"), "{text}");
        assert!(!text.contains("reading"), "{text}");
        assert!(!text.contains("detached"), "{text}");

        let alt_text = shown_with(&drawer, Rect::new(0, 0, 60, 6), SingleKeyShortcuts::Alt);
        assert!(
            alt_text.contains("no repository · Alt R retry"),
            "{alt_text}"
        );

        let disabled_text = shown_with(
            &drawer,
            Rect::new(0, 0, 60, 6),
            SingleKeyShortcuts::Disabled,
        );
        assert!(disabled_text.contains("no repository"), "{disabled_text}");
        assert!(!disabled_text.contains("retry"), "{disabled_text}");
    }

    #[test]
    fn inspect_intent_leaves_drawer_open_without_modal_or_action() {
        let mut drawer = opened();
        assert_eq!(
            drawer.start(SourceControlIntent::Inspect),
            DrawerAction::None
        );
        assert!(drawer.is_open());
        assert!(!drawer.has_modal());
        assert_eq!(drawer.selected_path(), Some("src/lib.rs"));
    }

    #[test]
    fn a_long_message_shows_its_end_its_keys_and_the_cursor() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert!(drawer.paste(&"line\r\n".repeat(60)));
        assert!(drawer.paste("the\x1b end"));
        let area = Rect::new(0, 0, 60, 12);
        let mut buffer = Buffer::empty(area);
        let (cadence, cursor) = drawer.draw_modal(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            true,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert!(!cadence.spinning());
        let cursor = cursor.unwrap();
        assert_eq!(cursor.role, cursor::CursorRole::TextInput);
        let text = shown(&mut drawer, area);
        assert!(text.contains("the end"), "{text}");
        for does in ["Commit", "Amend", "AI draft", "Cancel"] {
            assert!(text.contains(does), "{does} in {text}");
        }
        assert_eq!(
            buffer[(cursor.position.x - 1, cursor.position.y)].symbol(),
            "d"
        );
    }

    #[test]
    fn typed_text_is_bounded() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert!(drawer.paste(&"x".repeat(TEXT_BYTES_MAX + 1)));
        typed(&mut drawer, "y");
        let DrawerAction::Ask(SourceControlAsk::Commit { message, .. }) =
            drawer.key(&ctrl('s'), ON)
        else {
            panic!("the bounded message is committed");
        };
        assert_eq!(message.len(), TEXT_BYTES_MAX);
    }

    #[test]
    fn commit_modal_supports_cursor_editing_and_paste_at_cursor() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "hello café");
        for _ in 0..4 {
            drawer.key(&press(KeyCode::Left), ON);
        }
        assert!(drawer.paste("world "));
        drawer.key(&press(KeyCode::Home), ON);
        drawer.key(&press(KeyCode::Delete), ON);
        typed(&mut drawer, "H");
        drawer.key(&ctrl('e'), ON);
        typed(&mut drawer, " extra");
        drawer.key(&ctrl('w'), ON);
        drawer.key(&press(KeyCode::Backspace), ON);
        drawer.key(&press(KeyCode::Enter), ON);
        typed(&mut drawer, "drop me");
        drawer.key(&ctrl('u'), ON);
        typed(&mut drawer, "line two");
        drawer.key(&press(KeyCode::Up), ON);
        drawer.key(&press(KeyCode::End), ON);
        typed(&mut drawer, "!");
        drawer.key(&press(KeyCode::Down), ON);
        drawer.key(&press(KeyCode::End), ON);
        typed(&mut drawer, ".");
        assert_eq!(
            drawer.key(&ctrl('s'), ON),
            commit_of("Hello world café!\nline two.")
        );
    }

    #[test]
    fn create_pull_modal_supports_cursor_editing_and_ctrl_a_line_start() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('P')), ON);
        typed(&mut drawer, "fix bug");
        drawer.key(&ctrl('a'), ON);
        typed(&mut drawer, "feat: ");
        drawer.key(&press(KeyCode::Tab), ON);
        typed(&mut drawer, "first");
        drawer.key(&press(KeyCode::Enter), ON);
        typed(&mut drawer, "second");
        drawer.key(&press(KeyCode::Up), ON);
        drawer.key(&press(KeyCode::End), ON);
        assert!(drawer.paste("!"));
        assert_eq!(
            drawer.key(&ctrl('s'), ON),
            DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
                title: "feat: fix bug".to_owned(),
                body: "first!\nsecond".to_owned(),
                base: Some("main".to_owned()),
                draft: false,
            }))
        );
    }

    #[test]
    fn long_modal_scrolls_back_to_earlier_lines_when_cursor_moves_up() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        let lines = (1..=20)
            .map(|n| format!("line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(drawer.paste(&lines));
        let area = Rect::new(0, 0, 60, 10);
        let bottom = shown(&mut drawer, area);
        assert!(bottom.contains("line 20"), "{bottom}");
        assert!(!bottom.contains("line 01"), "{bottom}");

        for _ in 0..20 {
            drawer.key(&press(KeyCode::Up), ON);
        }
        let top = shown(&mut drawer, area);
        assert!(top.contains("line 01"), "{top}");
        assert!(!top.contains("line 20"), "{top}");

        for _ in 0..20 {
            drawer.key(&press(KeyCode::Down), ON);
        }
        let back_to_bottom = shown(&mut drawer, area);
        assert!(back_to_bottom.contains("line 20"), "{back_to_bottom}");
    }

    #[test]
    fn esc_preserves_commit_and_pr_drafts_until_submit_succeeds() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "wip commit");
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(drawer.has_modal());
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());

        drawer.key(&press(KeyCode::Char('c')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("wip commit"));
        let committed = Committed {
            oid: oid(),
            summary: "wip commit".to_owned(),
        };
        assert!(!drawer.answered(SourceControlAnswer::Committed(Ok(committed))));

        drawer.key(&press(KeyCode::Char('c')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), DrawerAction::None);
        drawer.key(&press(KeyCode::Esc), ON);

        drawer.key(&press(KeyCode::Char('P')), ON);
        typed(&mut drawer, "My PR");
        drawer.key(&press(KeyCode::Tab), ON);
        typed(&mut drawer, "Details");
        drawer.key(&press(KeyCode::Tab), ON);
        drawer.key(&ctrl('u'), ON);
        typed(&mut drawer, "develop");
        drawer.key(&ctrl('d'), ON);
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(drawer.has_modal());
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());

        drawer.key(&press(KeyCode::Char('P')), ON);
        let expected_pull = DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
            title: "My PR".to_owned(),
            body: "Details".to_owned(),
            base: Some("develop".to_owned()),
            draft: true,
        }));
        assert_eq!(drawer.key(&ctrl('s'), ON), expected_pull);
        let created = CreatedPullRequest {
            url: "https://github.com/example/repo/pull/1".to_owned(),
            title: "My PR".to_owned(),
            draft: true,
        };
        assert!(!drawer.answered(SourceControlAnswer::PullCreated(Ok(created))));

        drawer.key(&press(KeyCode::Char('P')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), DrawerAction::None);
        typed(&mut drawer, "Fresh");
        assert_eq!(
            drawer.key(&ctrl('s'), ON),
            DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
                title: "Fresh".to_owned(),
                body: String::new(),
                base: Some("main".to_owned()),
                draft: false,
            }))
        );
    }

    fn status_of_head(message: &str) -> WorktreeStatus {
        WorktreeStatus {
            head_message: Some(message.to_owned()),
            ..status(FileState::Staged)
        }
    }

    fn opened_at(head_message: &str) -> SourceControlDrawer {
        let mut drawer = SourceControlDrawer::new();
        let _ = drawer.open();
        reads(&mut drawer, head_message);
        drawer
    }

    fn reads(drawer: &mut SourceControlDrawer, head_message: &str) {
        let status = status_of_head(head_message);
        assert!(!drawer.answered(SourceControlAnswer::Status(Ok(status))));
    }

    fn amend_of(message: &str) -> DrawerAction {
        DrawerAction::Ask(SourceControlAsk::Commit {
            message: message.to_owned(),
            amend: true,
        })
    }

    fn message_of(drawer: &SourceControlDrawer) -> &str {
        match &drawer.modal {
            Some(Modal::Commit { message, .. }) => message.as_str(),
            modal => panic!("a commit is composed, not {modal:?}"),
        }
    }

    const HEAD: &str = "Original subject\n\nOriginal body";
    const READS: DrawerAction = DrawerAction::Ask(SourceControlAsk::Status);

    #[test]
    fn an_amend_starts_from_the_message_of_head() {
        let mut drawer = opened_at(HEAD);
        assert_eq!(drawer.key(&press(KeyCode::Char('A')), ON), READS);
        assert_eq!(drawer.key(&ctrl('s'), ON), amend_of(HEAD));

        let mut late = SourceControlDrawer::new();
        let _ = late.open();
        late.key(&press(KeyCode::Char('A')), ON);
        assert_eq!(message_of(&late), "");
        reads(&mut late, HEAD);
        assert_eq!(late.key(&ctrl('s'), ON), amend_of(HEAD));
    }

    #[test]
    fn a_message_of_head_that_was_not_edited_never_reaches_a_new_commit() {
        let mut drawer = opened_at(HEAD);
        drawer.key(&press(KeyCode::Char('A')), ON);
        drawer.key(&press(KeyCode::Esc), ON);
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert_eq!(message_of(&drawer), "");

        assert_eq!(drawer.key(&ctrl('a'), ON), READS);
        assert_eq!(message_of(&drawer), HEAD);
        assert_eq!(drawer.key(&ctrl('a'), ON), DrawerAction::None);
        assert_eq!(message_of(&drawer), "");
    }

    #[test]
    fn an_amend_that_was_not_edited_follows_head() {
        let mut drawer = opened_at(HEAD);
        drawer.key(&press(KeyCode::Char('A')), ON);
        drawer.key(&press(KeyCode::Home), ON);
        reads(&mut drawer, HEAD);
        typed(&mut drawer, "* ");
        assert_eq!(message_of(&drawer), "Original subject\n\n* Original body");
        for _ in 0..2 {
            drawer.key(&press(KeyCode::Backspace), ON);
        }

        reads(&mut drawer, "Pushed by an agent");
        assert_eq!(message_of(&drawer), "Pushed by an agent");
        drawer.key(&press(KeyCode::Esc), ON);
        reads(&mut drawer, "Pushed again");
        drawer.key(&press(KeyCode::Char('A')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), amend_of("Pushed again"));

        let committed = Committed {
            oid: oid(),
            summary: "Pushed again".to_owned(),
        };
        assert!(!drawer.answered(SourceControlAnswer::Committed(Ok(committed))));
        drawer.key(&press(KeyCode::Char('A')), ON);
        assert_eq!(message_of(&drawer), "", "HEAD is not read since the commit");
        reads(&mut drawer, "Rewritten by a hook");
        assert_eq!(message_of(&drawer), "Rewritten by a hook");
    }

    #[test]
    fn an_edited_message_is_kept_from_head() {
        let mut drawer = opened_at(HEAD);
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Mine");
        drawer.key(&ctrl('a'), ON);
        reads(&mut drawer, "Another");
        assert_eq!(message_of(&drawer), "Mine");
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(drawer.has_modal());
        drawer.key(&press(KeyCode::Esc), ON);
        drawer.key(&press(KeyCode::Char('A')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), amend_of("Mine"));

        let mut emptied = opened_at("Subject");
        emptied.key(&press(KeyCode::Char('A')), ON);
        emptied.key(&ctrl('u'), ON);
        reads(&mut emptied, "Subject");
        assert_eq!(message_of(&emptied), "", "an emptied message stays empty");
    }

    #[test]
    fn a_message_of_head_too_long_to_edit_whole_is_left_out() {
        let mut drawer = opened_at(&"x".repeat(TEXT_BYTES_MAX + 1));
        drawer.key(&press(KeyCode::Char('A')), ON);
        assert_eq!(message_of(&drawer), "");
    }

    #[test]
    fn dropping_the_drawer_cancels_only_its_own_draft() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        let first = start_draft(&mut drawer, DraftKind::Commit);
        let late = SourceControlAsk::Draft(first.clone()).lost("late failure".to_owned());
        drop(drawer);
        assert!(!first.wanted.still());

        let mut reopened = opened();
        reopened.key(&press(KeyCode::Char('c')), ON);
        let current = start_draft(&mut reopened, DraftKind::Commit);
        assert!(reopened.answered(late));
        assert!(current.wanted.still());
        assert_eq!(reopened.in_flight, Some(SourceControlAsk::Draft(current)));
    }

    #[test]
    fn a_draft_of_an_amend_never_lands_in_a_new_commit() {
        let mut drawer = opened_at(HEAD);
        let drafted = |request, title: &str| {
            let text = DraftedText {
                title: title.to_owned(),
                body: String::new(),
            };
            SourceControlAnswer::Drafted(request, Ok(text))
        };
        drawer.key(&press(KeyCode::Char('A')), ON);
        let amend = start_draft(&mut drawer, DraftKind::Amend);
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(drawer.has_modal());
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());
        drawer.key(&press(KeyCode::Char('c')), ON);
        let commit = start_draft(&mut drawer, DraftKind::Commit);
        assert!(drawer.answered(drafted(amend, "Late")));
        assert_eq!(message_of(&drawer), "");
        assert!(drawer.answered(drafted(commit, "Wanted")));
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Wanted"));
    }

    #[test]
    fn an_edit_takes_a_whole_grapheme_and_shows_it_under_the_cursor() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert!(drawer.paste("a👩\u{200d}💻b"));
        drawer.key(&press(KeyCode::Left), ON);
        drawer.key(&press(KeyCode::Left), ON);
        let area = Rect::new(0, 0, 60, 12);
        let mut buffer = Buffer::empty(area);
        let (_, cursor) = drawer.draw_modal(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            true,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let cursor = cursor.unwrap();
        assert_eq!(buffer[cursor.position].symbol(), "👩\u{200d}💻");
        drawer.key(&press(KeyCode::Delete), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("ab"));
    }

    #[test]
    fn the_first_line_of_a_field_scrolls_back_with_its_label() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('P')), ON);
        typed(&mut drawer, "My PR");
        drawer.key(&press(KeyCode::Tab), ON);
        assert!(drawer.paste(&"line\n".repeat(40)));
        let area = Rect::new(0, 0, 60, 12);
        let at_end = shown(&mut drawer, area);
        assert!(!at_end.contains("Title"), "{at_end}");
        drawer.key(&press(KeyCode::BackTab), ON);
        let at_title = shown(&mut drawer, area);
        assert!(at_title.contains("▸Title"), "{at_title}");
        assert!(at_title.contains("My PR"), "{at_title}");
    }

    #[test]
    fn the_caret_stays_on_a_drawn_row() {
        for rows in 1..8usize {
            for room in 1..8 {
                for scroll in 0..10 {
                    for row in 0..rows {
                        for shown_from in [row, row.saturating_sub(1)] {
                            let caret = ModalCaret {
                                row,
                                column: 1,
                                shown_from,
                            };
                            let start = caret.scrolled(scroll, room, rows);
                            assert!(start + room <= rows.max(room), "no row past the end");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_commit_error_offers_a_free_agent_and_keeps_the_other_keys() {
        let mut drawer = opened();
        failed_commit(&mut drawer, "Fix it");

        let area = Rect::new(0, 0, 72, 20);
        for has_free_agent in [true, false] {
            let text = shown_modal(&mut drawer, area, has_free_agent);
            assert_eq!(text.contains("Fix with agent"), has_free_agent, "{text}");
            for shown in [
                "hook: rustfmt",
                "Fix it",
                "Retry",
                "Amend",
                "AI draft",
                "Cancel",
            ] {
                assert!(text.contains(shown), "{shown} in {text}");
            }
        }
    }

    #[test]
    fn a_long_commit_error_leaves_room_for_every_key() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Add it");
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
        let why = "warning: unused\n".repeat(40) + "the cause";
        assert!(
            drawer.answered(SourceControlAnswer::Committed(Err(Uncommitted::Rejected(
                why
            ))))
        );
        for height in 7..=24 {
            let text = shown_modal(&mut drawer, Rect::new(0, 0, 90, height), true);
            for shown in ["the cause", "Retry", "Fix with agent", "AI draft", "Cancel"] {
                assert!(text.contains(shown), "{shown} at {height} rows in {text}");
            }
        }
    }

    #[test]
    fn the_commit_modal_counts_the_staged_files() {
        for (state, count) in [
            (FileState::Untracked, "0/1 staged"),
            (FileState::Unstaged, "0/1 staged"),
            (FileState::PartlyStaged, "1/1 staged"),
            (FileState::Staged, "1/1 staged"),
        ] {
            let mut drawer = SourceControlDrawer::new();
            let _ = drawer.open();
            assert_eq!(
                drawer.start(SourceControlIntent::Commit),
                DrawerAction::None
            );
            let mut buffer = Buffer::empty(Rect::new(0, 0, 72, 20));
            let area = buffer.area;
            let _ = drawer.draw_modal(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                true,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            assert!(!text_of(&buffer).contains("staged"), "{state:?}");

            assert!(!drawer.answered(SourceControlAnswer::Status(Ok(status(state)))));
            let _ = drawer.draw_modal(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                true,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            let text = text_of(&buffer);
            assert!(text.contains(count), "{state:?}: {text}");
        }
    }

    #[test]
    fn a_commit_that_no_hook_rejected_goes_to_no_agent_and_keeps_its_message_past_esc() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Add it");
        assert_eq!(
            drawer.key(&ctrl('s'), ON),
            commit_of("Add it"),
            "a file staged since the last read is committed"
        );
        let unstaged = Uncommitted::Other("nothing is staged".to_owned());
        assert!(drawer.answered(SourceControlAnswer::Committed(Err(unstaged))));
        let text = shown(&mut drawer, Rect::new(0, 0, 72, 20));
        assert!(text.contains("nothing is staged"), "{text}");
        assert!(!text.contains("Fix with agent"), "{text}");
        assert_eq!(drawer.key(&ctrl('f'), ON), DrawerAction::None);

        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());
        assert!(matches!(
            drawer.key(&press(KeyCode::Char('a')), ON),
            DrawerAction::Ask(SourceControlAsk::Stage { .. })
        ));
        let files = status(FileState::Staged).files;
        assert!(!drawer.answered(SourceControlAnswer::Staged(Ok(files))));
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
    }

    #[test]
    fn a_commit_that_was_never_sent_goes_to_no_agent() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Add it");
        let DrawerAction::Ask(ask) = drawer.key(&ctrl('s'), ON) else {
            panic!("the commit is asked for");
        };
        assert!(drawer.answered(ask.unsent("no luned".to_owned())));
        assert_eq!(drawer.key(&ctrl('f'), ON), DrawerAction::None);
    }

    fn buffer_with_bg(area: Rect, bg: ratatui::style::Color) -> Buffer {
        let mut buffer = Buffer::empty(area);
        for pos in area.positions() {
            buffer[pos].set_style(Style::new().bg(bg));
        }
        buffer
    }

    #[test]
    fn drawer_list_and_header_meet_contrast_across_all_themes() {
        let mut drawer = SourceControlDrawer::new();
        assert_eq!(drawer.open(), DrawerAction::Ask(SourceControlAsk::Status));
        let worktree = WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: Some("main".to_owned()),
            upstream: Some(Divergence {
                ahead: 2,
                behind: 1,
            }),
            files: vec![
                WorktreeFile {
                    path: "src/untracked.rs".to_owned(),
                    state: FileState::Untracked,
                },
                WorktreeFile {
                    path: "src/partly.rs".to_owned(),
                    state: FileState::PartlyStaged,
                },
                WorktreeFile {
                    path: "src/staged.rs".to_owned(),
                    state: FileState::Staged,
                },
                WorktreeFile {
                    path: "src/unstaged.rs".to_owned(),
                    state: FileState::Unstaged,
                },
            ],
            in_progress: None,
            head_message: None,
        };
        assert!(!drawer.answered(SourceControlAnswer::Status(Ok(worktree))));

        let area = Rect::new(0, 0, 60, 6);
        for step in 0..4 {
            if step > 0 {
                assert_eq!(
                    drawer.key(&press(KeyCode::Char('j')), ON),
                    DrawerAction::None
                );
            }
            let mut default_buf = Buffer::empty(area);
            drawer.draw_drawer(&mut default_buf, area, ON);
            moonlight::assert_buffer_contrast(
                &default_buf,
                "source control drawer over default background",
            );

            let mut surface_buf = buffer_with_bg(area, moonlight::SURFACE);
            drawer.draw_drawer(&mut surface_buf, area, ON);
            moonlight::assert_buffer_contrast(
                &surface_buf,
                "source control drawer over surface background",
            );

            let mut colourless = default_buf.clone();
            moonlight::Look::Colourless.recolour(&mut colourless);
            for pos in area.positions() {
                assert_eq!(
                    (colourless[pos].fg, colourless[pos].bg),
                    (ratatui::style::Color::Reset, ratatui::style::Color::Reset)
                );
            }
            assert!(colourless[(1, 0)].modifier.contains(Modifier::BOLD));
            let selected_y = 1 + u16::try_from(step).unwrap();
            assert!(
                colourless[(1, selected_y)]
                    .modifier
                    .contains(Modifier::BOLD | Modifier::UNDERLINED)
            );
            let unselected_y = if step == 0 { 2 } else { 1 };
            assert!(
                !colourless[(1, unselected_y)]
                    .modifier
                    .contains(Modifier::UNDERLINED)
            );
        }
    }

    #[test]
    fn drawer_notes_meet_contrast_across_all_themes() {
        let area = Rect::new(0, 0, 60, 6);
        let check = |drawer: &SourceControlDrawer, label: &str| {
            let mut default_buf = Buffer::empty(area);
            drawer.draw_drawer(&mut default_buf, area, ON);
            moonlight::assert_buffer_contrast(&default_buf, label);

            let mut surface_buf = buffer_with_bg(area, moonlight::SURFACE);
            drawer.draw_drawer(&mut surface_buf, area, ON);
            moonlight::assert_buffer_contrast(&surface_buf, label);
        };

        let mut loading = SourceControlDrawer::new();
        let _ = loading.open();
        check(&loading, "source control drawer loading note");

        let mut clean = SourceControlDrawer::new();
        let _ = clean.open();
        let mut empty = status(FileState::Staged);
        empty.files.clear();
        assert!(!clean.answered(SourceControlAnswer::Status(Ok(empty))));
        check(&clean, "source control drawer clean note");

        let mut failed = SourceControlDrawer::new();
        let _ = failed.open();
        assert!(!failed.answered(SourceControlAnswer::Status(Err("no repository".to_owned()))));
        check(&failed, "source control drawer failed note");
    }

    #[test]
    fn drawer_modals_meet_contrast_across_all_themes() {
        let area = Rect::new(0, 0, 72, 20);
        let check = |drawer: &mut SourceControlDrawer, label: &str| {
            let mut buffer = Buffer::empty(area);
            drawer.draw_drawer(&mut buffer, area, ON);
            let _ = drawer.draw_modal(
                &mut buffer,
                area,
                SystemTime::UNIX_EPOCH,
                true,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            moonlight::assert_buffer_contrast(&buffer, label);
        };

        let mut commit = opened();
        commit.key(&press(KeyCode::Char('c')), ON);
        typed(&mut commit, "Fix contrast");
        check(&mut commit, "source control commit modal");
        assert_eq!(commit.key(&ctrl('s'), ON), commit_of("Fix contrast"));
        check(&mut commit, "source control commit busy modal");
        assert!(commit.answered(hook_failed()));
        check(&mut commit, "source control commit error modal");

        let mut pull = opened();
        assert_eq!(
            pull.start(SourceControlIntent::CreatePull),
            DrawerAction::None
        );
        typed(&mut pull, "Fix drawer contrast");
        assert_eq!(pull.key(&press(KeyCode::Tab), ON), DrawerAction::None);
        check(&mut pull, "source control create pull request modal");
        start_draft(&mut pull, DraftKind::PullRequest);
        check(&mut pull, "source control create pull request draft modal");
        pull.key(&press(KeyCode::Esc), ON);
        assert_eq!(pull.key(&ctrl('d'), ON), DrawerAction::None);
        let _ = pull.key(&ctrl('s'), ON);
        check(&mut pull, "source control create pull request busy modal");
        let doubt = Uncreated::InDoubt("gh: it did not answer in time".to_owned());
        assert!(pull.answered(SourceControlAnswer::PullCreated(Err(doubt))));
        check(&mut pull, "source control create pull request error modal");

        let mut push = opened();
        let _ = push.key(&press(KeyCode::Char('p')), ON);
        let needs = PushOutcome::NeedsForceWithLease {
            branch: feat(),
            local_head: oid(),
            reason: "diverged after rebase".to_owned(),
        };
        assert!(push.answered(SourceControlAnswer::Pushed(Ok(needs))));
        check(&mut push, "source control force push confirmation modal");
    }

    #[test]
    fn confirm_force_push_and_intents_respect_single_key_shortcuts_modes() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let mut drawer = opened();
        assert_eq!(
            drawer.start(SourceControlIntent::StageAll),
            DrawerAction::Ask(SourceControlAsk::Stage {
                target: StageTarget::All,
                change: StageChange::Stage,
            })
        );
        let mut drawer = opened();
        assert_eq!(
            drawer.start(SourceControlIntent::UnstageAll),
            DrawerAction::Ask(SourceControlAsk::Stage {
                target: StageTarget::All,
                change: StageChange::Unstage,
            })
        );
        let mut drawer = opened();
        assert_eq!(
            drawer.start(SourceControlIntent::Refresh),
            DrawerAction::Ask(SourceControlAsk::Status)
        );

        let mut commit = opened();
        assert_eq!(
            commit.start(SourceControlIntent::Commit),
            DrawerAction::None
        );
        for mode in [Enabled, Alt, Disabled] {
            assert_eq!(
                commit.key(&press(KeyCode::Char('y')), mode),
                DrawerAction::None
            );
        }
        assert_eq!(commit.key(&ctrl('s'), Disabled), commit_of("yyy"));

        let mut push = opened();
        let _ = push.key(&press(KeyCode::Char('p')), ON);
        let needs = PushOutcome::NeedsForceWithLease {
            branch: feat(),
            local_head: oid(),
            reason: "diverged after rebase".to_owned(),
        };
        assert!(push.answered(SourceControlAnswer::Pushed(Ok(needs))));

        for mode in [Enabled, Alt, Disabled] {
            assert_eq!(
                push.key(&press(KeyCode::Enter), mode),
                DrawerAction::None,
                "bare Enter never confirms force push"
            );
        }
        assert_eq!(
            push.key(&press(KeyCode::Char('y')), Disabled),
            DrawerAction::None
        );
        assert_eq!(
            push.key(&press(KeyCode::Char('n')), Disabled),
            DrawerAction::None
        );
        assert_eq!(
            push.key(&press(KeyCode::Char('y')), Alt),
            DrawerAction::None
        );

        let render_modal = |drawer: &mut SourceControlDrawer, mode| {
            let area = Rect::new(0, 0, 72, 20);
            let mut buffer = Buffer::empty(area);
            let _ = drawer.draw_modal(&mut buffer, area, SystemTime::UNIX_EPOCH, true, mode);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(render_modal(&mut push, Alt).contains("<Alt y>"));
        assert!(render_modal(&mut push, Disabled).contains("<Ctrl y>"));

        assert!(matches!(
            push.key(&ctrl('y'), Disabled),
            DrawerAction::Ask(SourceControlAsk::Push { .. })
        ));
    }

    #[test]
    fn commit_and_pull_modals_guard_modified_text_ai_drafts_and_esc_repeats() {
        let area = Rect::new(0, 0, 72, 20);
        let repeat_esc =
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
        let render = |drawer: &mut SourceControlDrawer| {
            let mut buffer = Buffer::empty(area);
            let _ = drawer.draw_modal(&mut buffer, area, SystemTime::UNIX_EPOCH, true, ON);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        drawer.key(&repeat_esc, ON);
        assert!(drawer.has_modal());
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());

        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "draft commit");
        drawer.key(&repeat_esc, ON);
        assert!(drawer.has_modal());
        assert!(!render(&mut drawer).contains("Press again to discard"));

        drawer.key(&press(KeyCode::Esc), ON);
        assert!(drawer.has_modal());
        assert!(render(&mut drawer).contains("Press again to discard"));
        drawer.key(&repeat_esc, ON);
        assert!(drawer.has_modal());
        assert!(render(&mut drawer).contains("Press again to discard"));

        assert!(drawer.paste("!"));
        assert!(!render(&mut drawer).contains("Press again to discard"));

        drawer.key(&press(KeyCode::Esc), ON);
        assert!(render(&mut drawer).contains("Press again to discard"));
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!drawer.has_modal());

        let mut pull = opened();
        pull.key(&press(KeyCode::Char('P')), ON);
        pull.key(&repeat_esc, ON);
        assert!(pull.has_modal());
        pull.key(&press(KeyCode::Esc), ON);
        assert!(!pull.has_modal());

        pull.key(&press(KeyCode::Char('P')), ON);
        start_draft(&mut pull, DraftKind::PullRequest);
        pull.key(&repeat_esc, ON);
        assert!(pull.has_modal());
        assert!(pull.in_flight.is_some());
        pull.key(&press(KeyCode::Esc), ON);
        assert!(pull.has_modal());
        assert!(pull.in_flight.is_none());
        assert!(!render(&mut pull).contains("Press again to discard"));
        pull.key(&press(KeyCode::Char('a')), ON);
        pull.key(&press(KeyCode::Esc), ON);
        assert!(render(&mut pull).contains("Press again to discard"));
        pull.key(&press(KeyCode::Esc), ON);
        assert!(!pull.has_modal());
        assert!(pull.in_flight.is_none());

        let mut force_push = opened();
        let _ = force_push.key(&press(KeyCode::Char('p')), ON);
        let needs = PushOutcome::NeedsForceWithLease {
            branch: feat(),
            local_head: oid(),
            reason: "diverged".to_owned(),
        };
        assert!(force_push.answered(SourceControlAnswer::Pushed(Ok(needs))));
        force_push.key(&repeat_esc, ON);
        assert!(force_push.has_modal());
        force_push.key(&press(KeyCode::Esc), ON);
        assert!(!force_push.has_modal());
    }

    #[test]
    fn closing_modal_while_submitting_preserves_unsent_drafts_until_settled() {
        let mut commit = opened();
        commit.key(&press(KeyCode::Char('c')), ON);
        typed(&mut commit, "Pending commit");
        assert_eq!(commit.key(&ctrl('s'), ON), commit_of("Pending commit"));
        commit.key(&press(KeyCode::Esc), ON);
        assert!(!commit.has_modal());
        assert!(commit.in_flight.is_some());
        assert_eq!(commit.unsent_message, "Pending commit");

        let committed = Committed {
            oid: oid(),
            summary: "Pending commit".to_owned(),
        };
        assert!(!commit.answered(SourceControlAnswer::Committed(Ok(committed))));
        assert_eq!(commit.unsent_message, "");

        let mut pull = opened();
        pull.key(&press(KeyCode::Char('P')), ON);
        typed(&mut pull, "Pending PR");
        pull.key(&press(KeyCode::Tab), ON);
        typed(&mut pull, "PR body");
        assert_eq!(
            pull.key(&ctrl('s'), ON),
            DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
                title: "Pending PR".to_owned(),
                body: "PR body".to_owned(),
                base: Some("main".to_owned()),
                draft: false,
            }))
        );
        pull.key(&press(KeyCode::Esc), ON);
        assert!(!pull.has_modal());
        assert!(pull.in_flight.is_some());
        assert_eq!(pull.unsent_pull.title, "Pending PR");
        assert_eq!(pull.unsent_pull.body, "PR body");

        let created = CreatedPullRequest {
            url: "https://github.com/example/repo/pull/9".to_owned(),
            title: "Pending PR".to_owned(),
            draft: false,
        };
        assert!(!pull.answered(SourceControlAnswer::PullCreated(Ok(created))));
        assert_eq!(pull.unsent_pull.title, "");
        assert_eq!(pull.unsent_pull.body, "");
    }

    #[test]
    fn settled_drafts_status_updates_and_repeat_edits_disarm_discard_guard() {
        let area = Rect::new(0, 0, 72, 20);
        let render = |drawer: &mut SourceControlDrawer| {
            let mut buffer = Buffer::empty(area);
            let _ = drawer.draw_modal(&mut buffer, area, SystemTime::UNIX_EPOCH, true, ON);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let mut commit = opened();
        commit.key(&press(KeyCode::Char('c')), ON);
        let request = start_draft(&mut commit, DraftKind::Commit);
        assert!(commit.answered(SourceControlAnswer::Drafted(
            request,
            Ok(DraftedText {
                title: "Generated message".to_owned(),
                body: String::new(),
            }),
        )));
        assert!(!render(&mut commit).contains("Press again to discard"));
        commit.key(&press(KeyCode::Esc), ON);
        assert!(commit.has_modal());
        assert!(render(&mut commit).contains("Press again to discard"));
        let repeat_backspace =
            KeyEvent::new_with_kind(KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Repeat);
        commit.key(&repeat_backspace, ON);
        assert!(!render(&mut commit).contains("Press again to discard"));

        let mut failed_draft = opened();
        failed_draft.key(&press(KeyCode::Char('c')), ON);
        let failed = start_draft(&mut failed_draft, DraftKind::Commit);
        assert!(failed_draft.answered(SourceControlAnswer::Drafted(
            failed,
            Err("draft failed".to_owned()),
        )));
        assert!(!render(&mut failed_draft).contains("Press again to discard"));
        failed_draft.key(&press(KeyCode::Esc), ON);
        assert!(!failed_draft.has_modal());

        let mut pull = opened();
        pull.key(&press(KeyCode::Char('P')), ON);
        pull.key(&press(KeyCode::Tab), ON);
        pull.key(&press(KeyCode::Tab), ON);
        for _ in 0..4 {
            pull.key(&press(KeyCode::Backspace), ON);
        }
        pull.key(&press(KeyCode::Esc), ON);
        assert!(render(&mut pull).contains("Press again to discard"));
        assert!(
            !pull.answered(SourceControlAnswer::Status(Ok(WorktreeStatus {
                branch: Some("feat".to_owned()),
                base_branch: Some("main".to_owned()),
                upstream: None,
                files: Vec::new(),
                in_progress: None,
                head_message: None,
            })))
        );
        assert!(!render(&mut pull).contains("Press again to discard"));
        pull.key(&press(KeyCode::Esc), ON);
        assert!(!pull.has_modal());
    }

    #[test]
    fn busy_modals_spin_hide_text_caret_dim_fields_and_show_truthful_footer() {
        let area = Rect::new(0, 0, 72, 20);
        let draw_at = |drawer: &mut SourceControlDrawer, wall: SystemTime| {
            let mut buffer = Buffer::empty(area);
            let (cadence, cursor) = drawer.draw_modal(&mut buffer, area, wall, true, ON);
            let text = text_of(&buffer);
            assert!(cadence.spinning());
            assert_eq!(cursor.unwrap().role, cursor::CursorRole::NavigationRow);
            for hidden in ["<Ctrl ", "<TAB>", "▸"] {
                assert!(!text.contains(hidden), "{hidden} in {text}");
            }
            (buffer, text)
        };

        let mut commit = opened();
        commit.key(&press(KeyCode::Char('c')), ON);
        typed(&mut commit, "Ship busy state");
        assert_eq!(commit.key(&ctrl('s'), ON), commit_of("Ship busy state"));
        let (buffer, commit_text) = draw_at(&mut commit, SystemTime::UNIX_EPOCH);
        let (_, next_frame) = draw_at(
            &mut commit,
            SystemTime::UNIX_EPOCH + Duration::from_millis(100),
        );
        assert_ne!(commit_text, next_frame);
        assert!(commit_text.contains("Ship busy state"), "{commit_text}");
        assert!(
            commit_text.contains("committing… · closing leaves it running"),
            "{commit_text}"
        );
        assert!(commit_text.contains("<ESC> - Close"), "{commit_text}");
        assert!(!commit_text.contains("<ESC> - Cancel"), "{commit_text}");
        let dimmed_fg = moonlight::on(moonlight::MUTE, moonlight::LIFTED)
            .fg
            .unwrap();
        let dimmed_cell = area
            .positions()
            .find(|&pos| buffer[pos].symbol() == "S" && buffer[pos].fg == dimmed_fg);
        assert!(dimmed_cell.is_some(), "commit text is dimmed while busy");

        let mut pull = opened();
        pull.key(&press(KeyCode::Char('P')), ON);
        typed(&mut pull, "Add busy modal");
        assert_eq!(
            pull.key(&ctrl('s'), ON),
            DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
                title: "Add busy modal".to_owned(),
                body: String::new(),
                base: Some("main".to_owned()),
                draft: false,
            }))
        );
        let (_, pull_text) = draw_at(&mut pull, SystemTime::UNIX_EPOCH);
        assert!(pull_text.contains("Add busy modal"), "{pull_text}");
        assert!(
            pull_text.contains("creating the PR… · closing leaves it running"),
            "{pull_text}"
        );
        assert!(pull_text.contains("<ESC> - Close"), "{pull_text}");
        assert!(!pull_text.contains("<ESC> - Cancel"), "{pull_text}");

        let mut fix = opened();
        failed_commit(&mut fix, "Broken hook");
        handed_off(&mut fix);
        let (_, fix_text) = draw_at(&mut fix, SystemTime::UNIX_EPOCH);
        assert!(
            fix_text.contains("sending to the agent… · closing leaves it running"),
            "{fix_text}"
        );
        assert!(fix_text.contains("<ESC> - Close"), "{fix_text}");
        assert!(!fix_text.contains("<ESC> - Cancel"), "{fix_text}");

        let mut draft = opened();
        draft.key(&press(KeyCode::Char('c')), ON);
        typed(&mut draft, "Existing draft");
        start_draft(&mut draft, DraftKind::Commit);
        let (_, draft_text) = draw_at(&mut draft, SystemTime::UNIX_EPOCH);
        assert!(draft_text.contains("Existing draft"), "{draft_text}");
        assert!(draft_text.contains("drafting…"), "{draft_text}");
        assert!(draft_text.contains("<ESC> - Cancel draft"), "{draft_text}");
        assert!(
            !draft_text.contains("closing leaves it running"),
            "{draft_text}"
        );
        assert!(!draft_text.contains("<ESC> - Close"), "{draft_text}");
    }

    #[test]
    fn short_busy_modals_keep_the_esc_action_and_submission_warning() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Mine");
        let request = start_draft(&mut drawer, DraftKind::Commit);
        let area = Rect::new(0, 0, 20, 6);
        let drafting = shown(&mut drawer, area);
        assert!(drafting.contains("<ESC> - Cancel"), "{drafting}");
        drawer.key(&press(KeyCode::Esc), ON);
        assert!(!request.wanted.still());
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Mine"));
        let submitting = shown(&mut drawer, area);
        assert!(submitting.contains("Mine"), "{submitting}");
        assert!(submitting.contains("Keeps running"), "{submitting}");
        assert!(submitting.contains("<ESC> - Close"), "{submitting}");
    }

    #[test]
    fn single_esc_closes_submissions_without_discard_guard_and_failure_restores_editing() {
        let area = Rect::new(0, 0, 72, 20);
        let repeat_esc =
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);

        let mut commit = opened();
        commit.key(&press(KeyCode::Char('c')), ON);
        typed(&mut commit, "Pending commit");
        assert_eq!(commit.key(&ctrl('s'), ON), commit_of("Pending commit"));
        commit.key(&repeat_esc, ON);
        assert!(commit.has_modal());
        commit.key(&press(KeyCode::Esc), ON);
        assert!(!commit.has_modal());
        assert!(commit.in_flight.is_some());
        assert_eq!(commit.unsent_message, "Pending commit");

        assert!(commit.answered(hook_failed()));
        assert!(commit.has_modal());
        assert!(commit.in_flight.is_none());
        let mut buffer = Buffer::empty(area);
        let (cadence, cursor) =
            commit.draw_modal(&mut buffer, area, SystemTime::UNIX_EPOCH, true, ON);
        assert!(!cadence.spinning());
        assert_eq!(cursor.unwrap().role, cursor::CursorRole::TextInput);
        let text = text_of(&buffer);
        assert!(text.contains("hook: rustfmt"), "{text}");
        assert!(text.contains("Retry"), "{text}");
        assert!(text.contains("<ESC> - Cancel"), "{text}");
    }

    #[test]
    fn esc_during_ai_draft_cancels_in_place_and_keeps_prior_text() {
        let area = Rect::new(0, 0, 72, 20);
        let mut commit = opened();
        commit.key(&press(KeyCode::Char('c')), ON);
        typed(&mut commit, "Keep my message");
        let original = start_draft(&mut commit, DraftKind::Commit);
        commit.key(&press(KeyCode::Esc), ON);
        assert!(commit.has_modal());
        assert!(commit.in_flight.is_none());
        assert_eq!(message_of(&commit), "Keep my message");

        let mut buffer = Buffer::empty(area);
        let (cadence, cursor) =
            commit.draw_modal(&mut buffer, area, SystemTime::UNIX_EPOCH, true, ON);
        assert!(!cadence.spinning());
        assert_eq!(cursor.unwrap().role, cursor::CursorRole::TextInput);
        let text = text_of(&buffer);
        assert!(text.contains("Commit"), "{text}");
        assert!(!text.contains("Press again to discard"), "{text}");

        typed(&mut commit, "!");
        assert!(!original.wanted.still());
        let retry = start_draft(&mut commit, DraftKind::Commit);
        let late = SourceControlAnswer::Drafted(
            original,
            Ok(DraftedText {
                title: "Stale AI draft".to_owned(),
                body: String::new(),
            }),
        );
        assert!(commit.answered(late));
        assert_eq!(message_of(&commit), "Keep my message!");
        assert_eq!(commit.key(&ctrl('s'), ON), DrawerAction::None);
        assert!(retry.wanted.still());
        assert!(commit.answered(SourceControlAnswer::Drafted(
            retry,
            Ok(DraftedText {
                title: "Fresh".to_owned(),
                body: String::new(),
            })
        )));
        assert_eq!(commit.key(&ctrl('s'), ON), commit_of("Fresh"));

        let mut pull = opened();
        pull.key(&press(KeyCode::Char('P')), ON);
        typed(&mut pull, "Keep my PR");
        let original_pull = start_draft(&mut pull, DraftKind::PullRequest);
        pull.key(&press(KeyCode::Esc), ON);
        assert!(pull.has_modal());
        assert!(pull.in_flight.is_none());
        let text = shown(&mut pull, area);
        assert!(text.contains("▸Title"), "{text}");
        assert!(text.contains("Keep my PR"), "{text}");
        assert!(!original_pull.wanted.still());
        let late_pr = SourceControlAnswer::Drafted(
            original_pull,
            Ok(DraftedText {
                title: "Stale PR draft".to_owned(),
                body: "Stale body".to_owned(),
            }),
        );
        assert!(pull.answered(late_pr));
        assert_eq!(
            pull.key(&ctrl('s'), ON),
            DrawerAction::Ask(SourceControlAsk::CreatePull(NewPull {
                title: "Keep my PR".to_owned(),
                body: String::new(),
                base: Some("main".to_owned()),
                draft: false,
            }))
        );
    }

    #[test]
    fn unicode_branch_leaves_the_last_status_cell_visible() {
        let mut drawer = opened();
        let branches = ["ｶﾞｷﾞｸﾞｹﾞｺﾞ", "لالالالالا", "日本語", "👩‍💻/e\u{301}"];
        for branch in branches {
            let mut worktree = status(FileState::Staged);
            worktree.branch = Some(branch.to_owned());
            assert!(!drawer.answered(SourceControlAnswer::Status(Ok(worktree))));
            for width in 14..=crate::diff_panel::PANEL_WIDTH_MAX {
                let area = Rect::new(0, 0, width, 1);
                let mut buffer = Buffer::empty(area);
                let _ = drawer.draw_drawer(&mut buffer, area, ON);
                let shown = text_of(&buffer);
                assert!(
                    shown.trim_end().ends_with("1/1 staged ↑1"),
                    "{branch} at {width}: {shown}"
                );
            }
        }
    }

    #[test]
    fn drawer_footer_state_and_header_fit_across_widths() {
        let render_header = |drawer: &SourceControlDrawer, width: u16| {
            let area = Rect::new(0, 0, width, 4);
            let mut buffer = Buffer::empty(area);
            let _ = drawer.draw_drawer(&mut buffer, area, ON);
            (0..width)
                .map(|x| buffer[(x, 0)].symbol())
                .collect::<String>()
        };

        let mut drawer = SourceControlDrawer::new();
        assert_eq!(drawer.footer_state(), DrawerFooterState::ReloadOnly);
        assert_eq!(drawer.open(), DrawerAction::Ask(SourceControlAsk::Status));
        assert_eq!(drawer.footer_state(), DrawerFooterState::ReloadOnly);
        assert_eq!(render_header(&drawer, 23), " Git · reading status… ");

        assert!(!drawer.answered(SourceControlAnswer::Status(Err(
            "not a git repository".to_owned()
        ))));
        assert_eq!(drawer.footer_state(), DrawerFooterState::Failed);
        assert_eq!(render_header(&drawer, 23).trim_end(), " Source Control");
        assert_eq!(render_header(&drawer, 10).trim_end(), " Git");

        assert!(
            !drawer.answered(SourceControlAnswer::Status(Ok(WorktreeStatus {
                branch: Some("feat/checkout-retry-handling".to_owned()),
                base_branch: Some("main".to_owned()),
                upstream: Some(Divergence {
                    ahead: 1,
                    behind: 2,
                }),
                files: Vec::new(),
                in_progress: None,
                head_message: None,
            })))
        );
        assert_eq!(drawer.footer_state(), DrawerFooterState::Clean);

        assert!(
            !drawer.answered(SourceControlAnswer::Status(Ok(WorktreeStatus {
                branch: Some("feat/checkout-retry-handling".to_owned()),
                base_branch: Some("main".to_owned()),
                upstream: Some(Divergence {
                    ahead: 1,
                    behind: 2,
                }),
                files: vec![
                    WorktreeFile {
                        path: "src/a.rs".to_owned(),
                        state: FileState::Staged,
                    },
                    WorktreeFile {
                        path: "src/b.rs".to_owned(),
                        state: FileState::PartlyStaged,
                    },
                    WorktreeFile {
                        path: "src/c.rs".to_owned(),
                        state: FileState::Unstaged,
                    },
                    WorktreeFile {
                        path: "src/d.rs".to_owned(),
                        state: FileState::Unstaged,
                    },
                    WorktreeFile {
                        path: "src/e.rs".to_owned(),
                        state: FileState::Untracked,
                    },
                ],
                in_progress: None,
                head_message: None,
            })))
        );
        assert_eq!(
            drawer.footer_state(),
            DrawerFooterState::Populated(StageChange::Unstage)
        );

        assert_eq!(render_header(&drawer, 23), " Git · 2/5 staged ↑1 ↓2");
        assert_eq!(
            render_header(&drawer, 43),
            " Source Control · feat/… · 2/5 staged ↑1 ↓2"
        );
        assert_eq!(
            render_header(&drawer, 83).trim_end(),
            " Source Control · feat/checkout-retry-handling · 2/5 staged ↑1 ↓2"
        );
        assert_eq!(
            render_header(&drawer, 95).trim_end(),
            " Source Control · feat/checkout-retry-handling · 2/5 staged ↑1 ↓2"
        );
        let ultra_narrow = render_header(&drawer, 14);
        assert_eq!(ultra_narrow, " 2/5 staged ↑…");
        let tiny = render_header(&drawer, 1);
        assert_eq!(tiny, " ");
    }
}

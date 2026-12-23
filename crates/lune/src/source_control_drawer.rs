use std::borrow::Cow;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::git::ShortBranch;
use lune_domain::projects::Dir;
use luned::keys::SingleKeyShortcuts;
use luned::source_control::{
    Committed, CreatedPullRequest, Divergence, DraftKind, DraftedText, FileState, ManualPush,
    PushOutcome, StageChange, StagePaths, StageTarget, Uncreated, WorktreeFile, WorktreeStatus,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::agents::Harness;
use crate::brief::{self, BoxRoom};
use crate::cursor::{self, CursorPlacement};
use crate::menu::{self, Hint, PaneKey, SourceControlIntent};
use crate::moonlight;
use crate::notices::Level;
use crate::reach::Luned;
use crate::review_findings::{
    sanitize_display, sanitize_draft_input, short_sha, wrap_editable_lines,
};
use crate::sidebar::ACCENT;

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
    Push(ManualPush),
    CreatePull(NewPull),
    Draft(DraftKind),
}

#[derive(Debug)]
pub enum SourceControlAnswer {
    Status(Result<WorktreeStatus, String>),
    Staged(Result<Vec<WorktreeFile>, String>),
    Committed(Result<Committed, String>),
    Pushed(Result<PushOutcome, String>),
    PullCreated(Result<CreatedPullRequest, Uncreated>),
    Drafted(DraftKind, Result<DraftedText, String>),
}

impl SourceControlAsk {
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
            SourceControlAsk::Commit { .. } => SourceControlAnswer::Committed(Err(why)),
            SourceControlAsk::Push(_) => SourceControlAnswer::Pushed(Err(why)),
            SourceControlAsk::CreatePull(_) => {
                SourceControlAnswer::PullCreated(Err(uncreated(why)))
            }
            SourceControlAsk::Draft(kind) => SourceControlAnswer::Drafted(*kind, Err(why)),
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
    ) -> SourceControlAnswer {
        match self {
            SourceControlAsk::Status => SourceControlAnswer::Status(luned.git_status(dir)),
            SourceControlAsk::Stage { target, change } => {
                SourceControlAnswer::Staged(luned.git_stage(dir, target, change))
            }
            SourceControlAsk::Commit { message, amend } => {
                SourceControlAnswer::Committed(luned.git_commit(dir, message, amend))
            }
            SourceControlAsk::Push(push) => SourceControlAnswer::Pushed(luned.git_push(dir, push)),
            SourceControlAsk::CreatePull(NewPull {
                title,
                body,
                base,
                draft,
            }) => SourceControlAnswer::PullCreated(
                luned.create_pull_request(dir, title, body, base, draft),
            ),
            SourceControlAsk::Draft(kind) => {
                SourceControlAnswer::Drafted(kind, luned.draft_source_control(dir, kind, harness))
            }
        }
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
        message: String,
        amend: bool,
        trouble: Option<Trouble>,
    },
    CreatePull {
        title: String,
        body: String,
        base: String,
        draft: bool,
        focus: PullField,
        trouble: Option<String>,
    },
    ConfirmForcePush {
        branch: ShortBranch,
        local_head: GitOid,
        reason: String,
    },
}

impl Modal {
    fn edited(&mut self) -> Option<(&mut String, bool)> {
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

    fn told(&mut self, why: String) {
        match self {
            Modal::Commit { trouble, .. } => *trouble = Some(Trouble::Other(why)),
            Modal::CreatePull { trouble, .. } => *trouble = Some(why),
            Modal::ConfirmForcePush { .. } => {}
        }
    }

    fn insert(&mut self, text: &str) -> bool {
        let Some((slot, multiline)) = self.edited() else {
            return false;
        };
        let room = TEXT_BYTES_MAX.saturating_sub(slot.len());
        let (clean, cut) = sanitize_draft_input(text, room, PASTE_SCAN_BYTES_MAX);
        if multiline {
            slot.push_str(&clean);
        } else {
            slot.push_str(&clean.replace('\n', " "));
        }
        assert!(
            slot.len() <= TEXT_BYTES_MAX,
            "typed text stays within its bound"
        );
        if cut {
            self.told(format!("the text was cut at {TEXT_BYTES_MAX} bytes"));
        }
        true
    }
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

    pub fn finish_commit_handoff(&mut self) {
        if let Some(Modal::Commit { message, .. }) = &mut self.modal {
            self.unsent_message = std::mem::take(message);
            self.modal = None;
        }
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
            SourceControlIntent::Commit => self.compose_commit(false),
            SourceControlIntent::CreatePull => self.compose_pull(),
            SourceControlIntent::Push => {
                return self.begin(SourceControlAsk::Push(ManualPush::FastForward));
            }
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

    fn compose_commit(&mut self, amend: bool) {
        if self.in_flight.is_none() {
            self.modal = Some(Modal::Commit {
                message: std::mem::take(&mut self.unsent_message),
                amend,
                trouble: None,
            });
        }
    }

    fn compose_pull(&mut self) {
        if self.in_flight.is_none() {
            let base = self.status.as_ref().and_then(|s| s.base_branch.clone());
            self.modal = Some(Modal::CreatePull {
                title: String::new(),
                body: String::new(),
                base: base.unwrap_or_default(),
                draft: false,
                focus: PullField::Title,
                trouble: None,
            });
        }
    }

    fn keep_selected_in(&mut self, files: usize) {
        self.selected = self.selected.min(files.saturating_sub(1));
    }

    fn status_read(&mut self, read: Result<WorktreeStatus, String>) {
        match read {
            Ok(status) => {
                self.reading = Reading::Idle;
                if let Some(Modal::CreatePull { base, .. }) = &mut self.modal
                    && base.is_empty()
                    && let Some(default) = &status.base_branch
                {
                    base.clone_from(default);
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
                let failed = committed.err().map(|why| Modal::Commit {
                    message,
                    amend,
                    trouble: Some(commit_trouble(why)),
                });
                self.show_failure(failed)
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
                let failed = created.err().map(|uncreated| Modal::CreatePull {
                    title: asked.title,
                    body: asked.body,
                    base: asked.base.unwrap_or_default(),
                    draft: asked.draft,
                    focus: PullField::Title,
                    trouble: Some(explained(&uncreated)),
                });
                self.show_failure(failed)
            }
            SourceControlAnswer::Drafted(kind, drafted) => {
                let asked = self
                    .in_flight
                    .take_if(|ask| *ask == SourceControlAsk::Draft(kind));
                if asked.is_some() {
                    self.drafted(kind, drafted);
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
        let DraftedText { title, body } = match drafted {
            Ok(drafted) => drafted,
            Err(why) => return modal.told(why),
        };
        match (kind, modal) {
            (
                DraftKind::Commit,
                Modal::Commit {
                    message, trouble, ..
                },
            ) => {
                *message = if body.is_empty() {
                    title
                } else {
                    format!("{title}\n\n{body}")
                };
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
                *shown_title = title;
                *shown_body = body;
                *trouble = None;
            }
            (
                DraftKind::Commit | DraftKind::PullRequest,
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
            return self.modal_key(key);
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
            PaneKey::Shortcut('c') => self.compose_commit(false),
            PaneKey::Shortcut('A') => self.compose_commit(true),
            PaneKey::Shortcut('p') => {
                return self.begin(SourceControlAsk::Push(ManualPush::FastForward));
            }
            PaneKey::Shortcut('P') => self.compose_pull(),
            _ => {}
        }
        DrawerAction::None
    }

    fn toggle_selected(&mut self) -> DrawerAction {
        let status = self.status.as_ref();
        let Some(file) = status.and_then(|s| s.files.get(self.selected)) else {
            return DrawerAction::None;
        };
        let change = match file.state {
            FileState::Staged => StageChange::Unstage,
            FileState::Untracked | FileState::Unstaged | FileState::PartlyStaged => {
                StageChange::Stage
            }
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

    fn modal_key(&mut self, key: &KeyEvent) -> DrawerAction {
        let bare = key.modifiers.is_empty();
        let pressed = key.kind == KeyEventKind::Press;
        if bare && key.code == KeyCode::Esc {
            self.modal = None;
            self.in_flight
                .take_if(|ask| matches!(ask, SourceControlAsk::Draft(_)));
            return DrawerAction::None;
        }
        if self.in_flight.is_some() {
            return DrawerAction::None;
        }
        let Some(modal) = self.modal.as_mut() else {
            return DrawerAction::None;
        };
        if key.modifiers == KeyModifiers::CONTROL {
            return match key.code {
                KeyCode::Char(ch) if pressed => self.modal_ctrl(ch),
                _ => DrawerAction::None,
            };
        }
        if let Modal::ConfirmForcePush { local_head, .. } = modal {
            let push = match key.code {
                KeyCode::Char('y') if bare && pressed => Some(ManualPush::ForceWithLease {
                    confirmed_head: Some(local_head.clone()),
                }),
                KeyCode::Char('n') if bare && pressed => None,
                _ => return DrawerAction::None,
            };
            self.modal = None;
            return push.map_or(DrawerAction::None, |push| {
                self.begin(SourceControlAsk::Push(push))
            });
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
            (KeyCode::Backspace, _) if bare => {
                if let Some((text, _)) = modal.edited() {
                    text.pop();
                }
            }
            (KeyCode::Char(ch), _) if bare || key.modifiers == KeyModifiers::SHIFT => {
                modal.insert(ch.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
        DrawerAction::None
    }

    fn modal_ctrl(&mut self, ch: char) -> DrawerAction {
        let ask = match (ch, self.modal.as_mut()) {
            ('a', Some(Modal::Commit { amend, .. })) => {
                *amend = !*amend;
                return DrawerAction::None;
            }
            ('d', Some(Modal::CreatePull { draft, .. })) => {
                *draft = !*draft;
                return DrawerAction::None;
            }
            ('g', Some(Modal::Commit { .. })) => SourceControlAsk::Draft(DraftKind::Commit),
            ('g', Some(Modal::CreatePull { .. })) => {
                SourceControlAsk::Draft(DraftKind::PullRequest)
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
                }),
            ) => {
                if message.trim().is_empty() {
                    *trouble = Some(Trouble::Other("the commit message is empty".to_owned()));
                    return DrawerAction::None;
                }
                if !*amend
                    && self
                        .status
                        .as_ref()
                        .is_some_and(|status| staged_count(status) == 0)
                {
                    *trouble = Some(Trouble::Other(
                        "nothing is staged to commit; press Esc and stage files first".to_owned(),
                    ));
                    return DrawerAction::None;
                }
                *trouble = None;
                SourceControlAsk::Commit {
                    message: message.clone(),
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
                if title.trim().is_empty() {
                    *trouble = Some("the PR title is empty".to_owned());
                    return DrawerAction::None;
                }
                *trouble = None;
                let base = base.trim();
                SourceControlAsk::CreatePull(NewPull {
                    title: title.trim().to_owned(),
                    body: body.clone(),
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

    fn header(&self) -> String {
        let mut parts = vec!["Source Control".to_owned()];
        if let Some(status) = &self.status {
            parts.push(sanitize_display(
                status.branch.as_deref().unwrap_or("detached"),
            ));
        }
        if let Some(ask) = &self.in_flight {
            parts.push(ask.label().to_owned());
        } else if matches!(self.reading, Reading::InFlight) {
            parts.push(SourceControlAsk::Status.label().to_owned());
        } else if let Some(status) = &self.status {
            parts.push(counts(status));
        }
        format!(" {}", parts.join(" · "))
    }

    fn empty_note(&self) -> Option<(String, Style)> {
        let dim = Style::new().fg(moonlight::MUTE);
        match (&self.reading, &self.status) {
            (Reading::Failed(why), None) => {
                Some((format!(" {why}"), Style::new().fg(moonlight::RED)))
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

    pub fn draw_drawer(&self, buffer: &mut Buffer, area: Rect) -> Option<CursorPlacement> {
        if area.is_empty() {
            return None;
        }
        let header_style = Style::new()
            .bg(moonlight::HEADER)
            .fg(moonlight::INK)
            .add_modifier(Modifier::BOLD);
        for x in area.left()..area.right() {
            buffer[(x, area.y)].set_symbol(" ").set_style(header_style);
        }
        buffer.set_line(
            area.x,
            area.y,
            &Line::styled(self.header(), header_style),
            area.width,
        );
        if area.height <= 1 {
            return cursor::navigation_on_row(buffer, area, area.y);
        }
        let list_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        if let Some((note, style)) = self.empty_note() {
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
                Span::styled(sanitize_display(&file.path), row_style.fg(moonlight::INK)),
            ]);
            buffer.set_line(list_area.x, y, &line, list_area.width);
        }
        cursor::navigation_on_row(buffer, area, selected_y)
    }

    pub fn draw_modal(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        has_free_agent: bool,
    ) -> Option<CursorPlacement> {
        let modal = self.modal.as_ref()?;
        let box_room = BoxRoom::of(area)?;
        let (inner, room) = (box_room.inner(), box_room.room());
        if inner < 4 || room < 4 {
            return None;
        }
        let (title, content, text_cursor) = match modal {
            Modal::Commit { message, amend, .. } => {
                let title = if *amend { "Amend commit" } else { "Commit" };
                let (lines, row, column) = editor(message, inner);
                (title, lines, Some((row, column)))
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
                    (PullField::Title, "Title", title),
                    (PullField::Body, "Body", body),
                    (PullField::Base, "Base", base),
                ];
                let (lines, at) = pull_fields(&fields, *focus, inner);
                (heading, lines, Some(at))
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
        let footer = modal_footer(modal, inner, room, has_free_agent);
        let content_room = room.saturating_sub(footer.len()).max(1);
        let cursor_row = text_cursor.map_or(0, |(row, _)| row);
        let start = (cursor_row + 1).saturating_sub(content_room);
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
        match text_cursor {
            Some((row, column)) => CursorPlacement::text_input_at(shown, row - start, column),
            None => cursor::navigation_on_row(buffer, shown, shown.y),
        }
    }
}

fn commit_trouble(why: String) -> Trouble {
    if is_precondition_commit_error(&why) {
        Trouble::Other(why)
    } else {
        Trouble::Commit(why)
    }
}

fn is_precondition_commit_error(why: &str) -> bool {
    why.contains("nothing to commit")
        || why.contains("nothing added to commit")
        || why.contains("no changes added to commit")
        || why.contains("cannot commit while a git ")
}

fn staged_count(status: &WorktreeStatus) -> usize {
    status
        .files
        .iter()
        .filter(|file| matches!(file.state, FileState::Staged | FileState::PartlyStaged))
        .count()
}

fn staged_summary(status: &WorktreeStatus) -> String {
    format!("{}/{} staged", staged_count(status), status.files.len())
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

fn editor(text: &str, inner: usize) -> (Vec<Line<'static>>, usize, u16) {
    wrap_editable_lines(text, text.len(), inner.saturating_sub(2).max(1))
}

fn pull_fields(
    fields: &[(PullField, &str, &String); 3],
    focus: PullField,
    inner: usize,
) -> (Vec<Line<'static>>, (usize, u16)) {
    let mut lines = Vec::new();
    let mut at = (0, 0);
    for (field, label, text) in fields {
        let focused = *field == focus;
        let (mark, style) = if focused {
            ("▸", Style::new().fg(ACCENT))
        } else {
            (" ", Style::new().fg(moonlight::MUTE))
        };
        lines.push(Line::styled(format!("{mark}{label}"), style));
        if focused {
            let (written, row, column) = editor(text, inner);
            at = (lines.len() + row, column);
            lines.extend(written);
        } else if text.is_empty() {
            lines.push(Line::styled(" (empty)", style));
        } else {
            lines.extend(brief::paragraphs(text, inner, Style::new()));
        }
    }
    (lines, at)
}

fn modal_footer(
    modal: &Modal,
    inner: usize,
    room: usize,
    has_free_agent: bool,
) -> Vec<Line<'static>> {
    let (trouble, keys): (Option<&str>, &[(Hint, &str)]) = match modal {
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
        Modal::ConfirmForcePush { .. } => {
            (None, &[(Hint::Char('y'), "Push"), (Hint::Esc, "Cancel")])
        }
    };
    let mut lines = vec![Line::default()];
    if let Some(why) = trouble {
        let mut told = brief::paragraphs(why, inner, Style::new().fg(moonlight::RED));
        lines.extend(told.split_off(told.len().saturating_sub(room / 2)));
    }
    lines.extend(
        keys.chunks(MODAL_KEYS_A_ROW)
            .map(|row| menu::keys_line(inner, row)),
    );
    lines
}

#[cfg(test)]
mod tests {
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
        }
    }

    fn opened_with(state: FileState) -> SourceControlDrawer {
        let mut drawer = SourceControlDrawer::new();
        assert_eq!(drawer.open(), DrawerAction::Ask(SourceControlAsk::Status));
        assert!(!drawer.answered(SourceControlAnswer::Status(Ok(status(state)))));
        drawer
    }

    fn opened() -> SourceControlDrawer {
        opened_with(FileState::Unstaged)
    }

    fn opened_staged() -> SourceControlDrawer {
        opened_with(FileState::Staged)
    }

    fn commit_of(message: &str) -> DrawerAction {
        DrawerAction::Ask(SourceControlAsk::Commit {
            message: message.to_owned(),
            amend: false,
        })
    }

    fn hook_failed() -> SourceControlAnswer {
        SourceControlAnswer::Committed(Err("hook: rustfmt".to_owned()))
    }

    fn shown_modal(drawer: &SourceControlDrawer, area: Rect, has_free_agent: bool) -> String {
        let mut buffer = Buffer::empty(area);
        drawer.draw_drawer(&mut buffer, area);
        drawer.draw_modal(&mut buffer, area, has_free_agent);
        buffer
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn shown(drawer: &SourceControlDrawer, area: Rect) -> String {
        shown_modal(drawer, area, true)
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
        let mut drawer = opened_staged();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Add it");
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
        assert!(drawer.answered(hook_failed()));
        assert!(shown(&drawer, Rect::new(0, 0, 72, 20)).contains("hook: rustfmt"));

        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
        assert!(drawer.answered(hook_failed()));
        assert_eq!(
            drawer.key(&ctrl('f'), ON),
            DrawerAction::FixCommitWithAgent("hook: rustfmt".to_owned())
        );
        assert!(drawer.has_modal());
        drawer.finish_commit_handoff();
        assert!(!drawer.has_modal());
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Add it"));
    }

    #[test]
    fn a_commit_in_flight_is_sent_once_and_comes_back_when_it_fails_unseen() {
        let mut drawer = opened_staged();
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
        let mut drawer = opened_staged();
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
        assert_eq!(
            drawer.key(&ctrl('g'), ON),
            DrawerAction::Ask(SourceControlAsk::Draft(DraftKind::PullRequest))
        );
        let drafted = DraftedText {
            title: "Add source control".to_owned(),
            body: "Summary".to_owned(),
        };
        let answer = SourceControlAnswer::Drafted(DraftKind::PullRequest, Ok(drafted));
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
        let text = shown(&drawer, Rect::new(0, 0, 90, 24));
        assert!(text.contains("GitHub may have the PR"), "{text}");
        assert_eq!(drawer.key(&ctrl('s'), ON), asked);
    }

    #[test]
    fn a_draft_left_with_esc_writes_over_nothing() {
        let mut drawer = opened_staged();
        drawer.key(&press(KeyCode::Char('c')), ON);
        drawer.key(&ctrl('g'), ON);
        drawer.key(&press(KeyCode::Esc), ON);
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Mine");
        let drafted = DraftedText {
            title: "Late".to_owned(),
            body: String::new(),
        };
        let late = SourceControlAnswer::Drafted(DraftKind::Commit, Ok(drafted));
        assert!(drawer.answered(late));
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Mine"));
    }

    #[test]
    fn single_keys_follow_the_shortcuts_setting() {
        let p = press(KeyCode::Char('p'));
        let alt_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT);
        for (mode, pushes, leaves) in [
            (SingleKeyShortcuts::Enabled, Some(&p), &alt_p),
            (SingleKeyShortcuts::Alt, Some(&alt_p), &p),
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
        let text = shown(&drawer, Rect::new(0, 0, 60, 6));
        assert!(text.contains("no repository"), "{text}");
        assert!(!text.contains("reading"), "{text}");
        assert!(!text.contains("detached"), "{text}");
    }

    #[test]
    fn a_long_message_shows_its_end_its_keys_and_the_cursor() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        assert!(drawer.paste(&"line\r\n".repeat(60)));
        assert!(drawer.paste("the\x1b end"));
        let area = Rect::new(0, 0, 60, 12);
        let mut buffer = Buffer::empty(area);
        let cursor = drawer.draw_modal(&mut buffer, area, true).unwrap();
        assert_eq!(cursor.role, cursor::CursorRole::TextInput);
        let text = shown(&drawer, area);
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
        let mut drawer = opened_staged();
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
    fn rejected_commit_handoff_preserves_modal_and_error_text() {
        let mut drawer = opened_staged();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Keep me");
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Keep me"));
        assert!(drawer.answered(hook_failed()));

        assert_eq!(
            drawer.key(&ctrl('f'), ON),
            DrawerAction::FixCommitWithAgent("hook: rustfmt".to_owned())
        );
        assert!(drawer.has_modal());
        let text = shown_modal(&drawer, Rect::new(0, 0, 72, 20), false);
        assert!(text.contains("hook: rustfmt"), "{text}");
        assert!(text.contains("Keep me"), "{text}");
        assert_eq!(
            drawer.key(&ctrl('f'), ON),
            DrawerAction::FixCommitWithAgent("hook: rustfmt".to_owned())
        );
    }

    #[test]
    fn commit_error_footer_gates_agent_hint_and_keeps_active_shortcuts() {
        let mut drawer = opened_staged();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Fix it");
        assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Fix it"));
        assert!(drawer.answered(hook_failed()));

        let area = Rect::new(0, 0, 72, 20);
        let with_agent = shown_modal(&drawer, area, true);
        for hint in ["Retry", "Fix with agent", "Amend", "AI draft", "Cancel"] {
            assert!(with_agent.contains(hint), "{hint} in {with_agent}");
        }

        let without_agent = shown_modal(&drawer, area, false);
        assert!(!without_agent.contains("Fix with agent"), "{without_agent}");
        for hint in ["Retry", "Amend", "AI draft", "Cancel"] {
            assert!(without_agent.contains(hint), "{hint} in {without_agent}");
        }
    }

    #[test]
    fn commit_modal_shows_staged_count_and_guards_empty_staging() {
        let mut drawer = opened();
        drawer.key(&press(KeyCode::Char('c')), ON);
        typed(&mut drawer, "Nothing staged");
        let area = Rect::new(0, 0, 72, 20);
        let before = shown_modal(&drawer, area, true);
        assert!(before.contains("0/1 staged"), "{before}");

        assert_eq!(drawer.key(&ctrl('s'), ON), DrawerAction::None);
        assert!(drawer.has_modal());
        let blocked = shown_modal(&drawer, area, true);
        assert!(blocked.contains("Esc"), "{blocked}");
        assert!(blocked.contains("stage"), "{blocked}");
        assert!(!blocked.contains("Fix with agent"), "{blocked}");
        for hint in ["Commit", "Amend", "AI draft", "Cancel"] {
            assert!(blocked.contains(hint), "{hint} in {blocked}");
        }
        assert_eq!(drawer.key(&ctrl('f'), ON), DrawerAction::None);

        assert_eq!(drawer.key(&ctrl('a'), ON), DrawerAction::None);
        assert_eq!(
            drawer.key(&ctrl('s'), ON),
            DrawerAction::Ask(SourceControlAsk::Commit {
                message: "Nothing staged".to_owned(),
                amend: true,
            })
        );
    }

    #[test]
    fn commit_without_loaded_status_submits_and_classifies_precondition_errors() {
        for error in [
            "git commit failed: On branch feat\nnothing to commit, working tree clean",
            "git commit failed: nothing added to commit but untracked files present",
            "git commit failed: no changes added to commit (use \"git add\")",
            "cannot commit while a git rebase is in progress in /tmp/repo; finish or abort it first",
        ] {
            let mut drawer = SourceControlDrawer::new();
            let _ = drawer.open();
            let _ = drawer.start(SourceControlIntent::Commit);
            typed(&mut drawer, "Try commit");
            assert_eq!(drawer.key(&ctrl('s'), ON), commit_of("Try commit"));
            assert!(drawer.answered(SourceControlAnswer::Committed(Err(error.to_owned()))));
            assert_eq!(drawer.key(&ctrl('f'), ON), DrawerAction::None);
            let text = shown_modal(&drawer, Rect::new(0, 0, 72, 20), true);
            assert!(!text.contains("Fix with agent"), "{error}: {text}");
            for hint in ["Commit", "Amend", "AI draft", "Cancel"] {
                assert!(text.contains(hint), "{hint} in {text}");
            }
        }
    }
}

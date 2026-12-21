use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use luned::source_control::{DraftKind, DraftedText, FileStatus, WorktreeStatus};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::moonlight;
use crate::review_findings::{sanitize_display, wrap_box_text};
use crate::sidebar::ACCENT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrField {
    Title,
    Body,
    Base,
}

impl PrField {
    const fn next(self) -> Self {
        match self {
            PrField::Title => PrField::Body,
            PrField::Body => PrField::Base,
            PrField::Base => PrField::Title,
        }
    }

    const fn prev(self) -> Self {
        match self {
            PrField::Title => PrField::Base,
            PrField::Body => PrField::Title,
            PrField::Base => PrField::Body,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceControlModal {
    Commit {
        message: String,
        amend: bool,
        error: Option<String>,
    },
    CreatePr {
        title: String,
        body: String,
        base: String,
        draft: bool,
        focus: PrField,
        error: Option<String>,
    },
    ConfirmForcePush {
        branch: String,
        local_head: String,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrawerAction {
    None,
    RefreshStatus,
    ToggleStage {
        path: String,
        unstage: bool,
    },
    StageAll {
        unstage: bool,
    },
    Commit {
        message: String,
        amend: bool,
    },
    Push {
        force_with_lease: bool,
        expected_head: Option<String>,
    },
    CreatePr {
        title: String,
        body: String,
        base: Option<String>,
        draft: bool,
    },
    Draft(DraftKind),
    FixHookWithAgent(String),
}

#[derive(Debug, Default)]
pub struct SourceControlDrawer {
    open: bool,
    loading: bool,
    busy: Option<String>,
    status: Option<WorktreeStatus>,
    selected: usize,
    modal: Option<SourceControlModal>,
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
    pub const fn is_capturing_keys(&self) -> bool {
        self.modal.is_some()
    }

    #[must_use]
    pub const fn has_modal(&self) -> bool {
        self.modal.is_some()
    }

    pub fn open(&mut self) {
        self.open = true;
        self.loading = true;
    }

    pub fn open_commit(&mut self, amend: bool) {
        self.open = true;
        self.modal = Some(SourceControlModal::Commit {
            message: String::new(),
            amend,
            error: None,
        });
    }

    pub fn open_create_pr(&mut self) {
        self.open = true;
        let base = self
            .status
            .as_ref()
            .and_then(|s| s.base_branch.clone())
            .unwrap_or_default();
        self.modal = Some(SourceControlModal::CreatePr {
            title: String::new(),
            body: String::new(),
            base,
            draft: false,
            focus: PrField::Title,
            error: None,
        });
    }

    pub fn prompt_force_with_lease(&mut self, branch: String, local_head: String, reason: String) {
        self.open = true;
        self.busy = None;
        self.modal = Some(SourceControlModal::ConfirmForcePush {
            branch,
            local_head,
            reason,
        });
    }

    pub fn set_busy(&mut self, label: impl Into<String>) {
        self.busy = Some(label.into());
    }

    pub fn clear_busy(&mut self) {
        self.busy = None;
    }

    pub fn set_status(&mut self, status: WorktreeStatus) {
        self.loading = false;
        let len = status.files.len();
        if let Some(SourceControlModal::CreatePr { base, .. }) = &mut self.modal
            && base.is_empty()
            && let Some(default_base) = &status.base_branch
        {
            base.clone_from(default_base);
        }
        self.status = Some(status);
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn set_files(&mut self, files: Vec<FileStatus>) {
        self.busy = None;
        let len = files.len();
        if let Some(status) = &mut self.status {
            status.files = files;
        } else {
            self.status = Some(WorktreeStatus {
                branch: None,
                base_branch: None,
                ahead: 0,
                behind: 0,
                files,
                in_progress: None,
                has_upstream: false,
            });
        }
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn on_commit_succeeded(&mut self) {
        self.busy = None;
        if matches!(self.modal, Some(SourceControlModal::Commit { .. })) {
            self.modal = None;
        }
    }

    pub fn on_commit_failed(&mut self, error: String) {
        self.busy = None;
        if let Some(SourceControlModal::Commit { error: slot, .. }) = &mut self.modal {
            *slot = Some(error);
        } else {
            self.open = true;
            self.modal = Some(SourceControlModal::Commit {
                message: String::new(),
                amend: false,
                error: Some(error),
            });
        }
    }

    pub fn on_push_succeeded(&mut self) {
        self.busy = None;
        if matches!(
            self.modal,
            Some(SourceControlModal::ConfirmForcePush { .. })
        ) {
            self.modal = None;
        }
    }

    pub fn on_push_failed(&mut self) {
        self.busy = None;
        if matches!(
            self.modal,
            Some(SourceControlModal::ConfirmForcePush { .. })
        ) {
            self.modal = None;
        }
    }

    pub fn on_create_pr_succeeded(&mut self) {
        self.busy = None;
        if matches!(self.modal, Some(SourceControlModal::CreatePr { .. })) {
            self.modal = None;
        }
    }

    pub fn on_create_pr_failed(&mut self, error: String) {
        self.busy = None;
        if let Some(SourceControlModal::CreatePr { error: slot, .. }) = &mut self.modal {
            *slot = Some(error);
        } else {
            self.open = true;
            self.modal = Some(SourceControlModal::CreatePr {
                title: String::new(),
                body: String::new(),
                base: self
                    .status
                    .as_ref()
                    .and_then(|s| s.base_branch.clone())
                    .unwrap_or_default(),
                draft: false,
                focus: PrField::Title,
                error: Some(error),
            });
        }
    }

    pub fn apply_draft(&mut self, kind: DraftKind, drafted: DraftedText) {
        self.busy = None;
        match (kind, &mut self.modal) {
            (DraftKind::Commit, Some(SourceControlModal::Commit { message, error, .. })) => {
                *message = if drafted.body.trim().is_empty() {
                    drafted.title
                } else {
                    format!("{}\n\n{}", drafted.title, drafted.body)
                };
                *error = None;
            }
            (
                DraftKind::PullRequest,
                Some(SourceControlModal::CreatePr {
                    title, body, error, ..
                }),
            ) => {
                *title = drafted.title;
                *body = drafted.body;
                *error = None;
            }
            _ => {}
        }
    }

    pub fn on_draft_failed(&mut self, error: String) {
        self.busy = None;
        if let Some(
            SourceControlModal::Commit { error: slot, .. }
            | SourceControlModal::CreatePr { error: slot, .. },
        ) = &mut self.modal
        {
            *slot = Some(error);
        }
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let Some(modal) = &mut self.modal else {
            return false;
        };
        match modal {
            SourceControlModal::Commit { message, .. } => {
                message.push_str(text);
                true
            }
            SourceControlModal::CreatePr {
                title,
                body,
                base,
                focus,
                ..
            } => {
                match focus {
                    PrField::Title => title.push_str(&text.replace(['\r', '\n'], " ")),
                    PrField::Body => body.push_str(text),
                    PrField::Base => base.push_str(&text.replace(['\r', '\n'], "")),
                }
                true
            }
            SourceControlModal::ConfirmForcePush { .. } => false,
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> DrawerAction {
        if key.kind == KeyEventKind::Release {
            return DrawerAction::None;
        }
        if self.modal.is_some() {
            return self.modal_key(key);
        }
        let bare = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        match key.code {
            KeyCode::Esc | KeyCode::Char('s') if bare => {
                self.open = false;
                DrawerAction::None
            }
            KeyCode::Char('r') if bare && key.kind == KeyEventKind::Press => {
                self.loading = true;
                DrawerAction::RefreshStatus
            }
            KeyCode::Char('j') | KeyCode::Down if bare => {
                let len = self.status.as_ref().map_or(0, |s| s.files.len());
                if len > 0 && self.selected + 1 < len {
                    self.selected += 1;
                }
                DrawerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up if bare => {
                self.selected = self.selected.saturating_sub(1);
                DrawerAction::None
            }
            KeyCode::Char(' ') | KeyCode::Enter if bare && key.kind == KeyEventKind::Press => {
                let Some(file) = self
                    .status
                    .as_ref()
                    .and_then(|s| s.files.get(self.selected))
                else {
                    return DrawerAction::None;
                };
                let unstage = file.staged && !file.unstaged && !file.untracked;
                self.busy = Some(if unstage {
                    "unstaging…".to_owned()
                } else {
                    "staging…".to_owned()
                });
                DrawerAction::ToggleStage {
                    path: file.path.clone(),
                    unstage,
                }
            }
            KeyCode::Char('a') if bare && key.kind == KeyEventKind::Press => {
                self.busy = Some("staging all…".to_owned());
                DrawerAction::StageAll { unstage: false }
            }
            KeyCode::Char('U') if (bare || shift) && key.kind == KeyEventKind::Press => {
                self.busy = Some("unstaging all…".to_owned());
                DrawerAction::StageAll { unstage: true }
            }
            KeyCode::Char('c') if bare && key.kind == KeyEventKind::Press => {
                self.open_commit(false);
                DrawerAction::None
            }
            KeyCode::Char('A') if (bare || shift) && key.kind == KeyEventKind::Press => {
                self.open_commit(true);
                DrawerAction::None
            }
            KeyCode::Char('p') if bare && key.kind == KeyEventKind::Press => {
                self.busy = Some("pushing…".to_owned());
                DrawerAction::Push {
                    force_with_lease: false,
                    expected_head: None,
                }
            }
            KeyCode::Char('P') if (bare || shift) && key.kind == KeyEventKind::Press => {
                self.open_create_pr();
                DrawerAction::None
            }
            _ => DrawerAction::None,
        }
    }

    fn modal_key(&mut self, key: &KeyEvent) -> DrawerAction {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let bare = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        match self.modal.as_mut() {
            Some(SourceControlModal::ConfirmForcePush { local_head, .. }) => match key.code {
                KeyCode::Esc | KeyCode::Char('n') if bare => {
                    self.modal = None;
                    DrawerAction::None
                }
                KeyCode::Enter | KeyCode::Char('y') if bare && key.kind == KeyEventKind::Press => {
                    let expected_head = Some(local_head.clone());
                    self.busy = Some("pushing --force-with-lease…".to_owned());
                    DrawerAction::Push {
                        force_with_lease: true,
                        expected_head,
                    }
                }
                _ => DrawerAction::None,
            },
            Some(SourceControlModal::Commit {
                message,
                amend,
                error,
            }) => match key.code {
                KeyCode::Esc if bare => {
                    self.modal = None;
                    DrawerAction::None
                }
                KeyCode::Char('a') if ctrl && key.kind == KeyEventKind::Press => {
                    *amend = !*amend;
                    DrawerAction::None
                }
                KeyCode::Char('g') if ctrl && key.kind == KeyEventKind::Press => {
                    self.busy = Some("drafting commit…".to_owned());
                    DrawerAction::Draft(DraftKind::Commit)
                }
                KeyCode::Char('f') if ctrl && key.kind == KeyEventKind::Press => {
                    if let Some(err) = error.clone() {
                        self.modal = None;
                        DrawerAction::FixHookWithAgent(err)
                    } else {
                        DrawerAction::None
                    }
                }
                KeyCode::Char('s') if ctrl && key.kind == KeyEventKind::Press => {
                    if message.trim().is_empty() {
                        *error = Some("commit message must not be empty".to_owned());
                        return DrawerAction::None;
                    }
                    let msg = message.clone();
                    let is_amend = *amend;
                    self.busy = Some(if is_amend {
                        "amending…".to_owned()
                    } else {
                        "committing…".to_owned()
                    });
                    DrawerAction::Commit {
                        message: msg,
                        amend: is_amend,
                    }
                }
                KeyCode::Enter if bare => {
                    message.push('\n');
                    DrawerAction::None
                }
                KeyCode::Backspace if bare => {
                    message.pop();
                    DrawerAction::None
                }
                KeyCode::Char(ch) if bare || shift => {
                    message.push(ch);
                    DrawerAction::None
                }
                _ => DrawerAction::None,
            },
            Some(SourceControlModal::CreatePr {
                title,
                body,
                base,
                draft,
                focus,
                error,
            }) => match key.code {
                KeyCode::Esc if bare => {
                    self.modal = None;
                    DrawerAction::None
                }
                KeyCode::Tab if bare => {
                    *focus = focus.next();
                    DrawerAction::None
                }
                KeyCode::BackTab => {
                    *focus = focus.prev();
                    DrawerAction::None
                }
                KeyCode::Char('d') if ctrl && key.kind == KeyEventKind::Press => {
                    *draft = !*draft;
                    DrawerAction::None
                }
                KeyCode::Char('g') if ctrl && key.kind == KeyEventKind::Press => {
                    self.busy = Some("drafting PR…".to_owned());
                    DrawerAction::Draft(DraftKind::PullRequest)
                }
                KeyCode::Char('s') if ctrl && key.kind == KeyEventKind::Press => {
                    if title.trim().is_empty() {
                        *error = Some("pull request title must not be empty".to_owned());
                        return DrawerAction::None;
                    }
                    let pr_title = title.clone();
                    let pr_body = body.clone();
                    let pr_base = (!base.trim().is_empty()).then(|| base.trim().to_owned());
                    let pr_draft = *draft;
                    self.busy = Some("creating PR…".to_owned());
                    DrawerAction::CreatePr {
                        title: pr_title,
                        body: pr_body,
                        base: pr_base,
                        draft: pr_draft,
                    }
                }
                KeyCode::Enter if bare => {
                    match focus {
                        PrField::Title => *focus = PrField::Body,
                        PrField::Body => body.push('\n'),
                        PrField::Base => *focus = PrField::Title,
                    }
                    DrawerAction::None
                }
                KeyCode::Backspace if bare => {
                    match focus {
                        PrField::Title => {
                            title.pop();
                        }
                        PrField::Body => {
                            body.pop();
                        }
                        PrField::Base => {
                            base.pop();
                        }
                    }
                    DrawerAction::None
                }
                KeyCode::Char(ch) if bare || shift => {
                    match focus {
                        PrField::Title => title.push(ch),
                        PrField::Body => body.push(ch),
                        PrField::Base => base.push(ch),
                    }
                    DrawerAction::None
                }
                _ => DrawerAction::None,
            },
            None => DrawerAction::None,
        }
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

    pub fn draw_drawer(
        &self,
        buffer: &mut Buffer,
        area: Rect,
    ) -> Option<crate::cursor::CursorPlacement> {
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
        let branch = self
            .status
            .as_ref()
            .and_then(|s| s.branch.as_deref())
            .unwrap_or("detached");
        let counts = self.status.as_ref().map_or_else(String::new, |s| {
            let staged = s.files.iter().filter(|f| f.staged).count();
            let total = s.files.len();
            let mut parts = vec![format!("{staged}/{total} staged")];
            if s.ahead > 0 {
                parts.push(format!("↑{}", s.ahead));
            }
            if s.behind > 0 {
                parts.push(format!("↓{}", s.behind));
            }
            if let Some(op) = &s.in_progress {
                parts.push(format!("!{op}"));
            }
            parts.join(" ")
        });
        let title = if let Some(busy) = &self.busy {
            format!(" Source Control · {branch} · {busy}")
        } else if self.loading {
            format!(" Source Control · {branch} · loading…")
        } else if counts.is_empty() {
            format!(" Source Control · {branch}")
        } else {
            format!(" Source Control · {branch} · {counts}")
        };
        buffer.set_line(
            area.x,
            area.y,
            &Line::from(Span::styled(sanitize_display(&title), header_style)),
            area.width,
        );
        if area.height <= 1 {
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        }
        let list_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        let Some(status) = &self.status else {
            buffer.set_line(
                list_area.x,
                list_area.y,
                &Line::from(Span::styled(
                    " reading git status…",
                    Style::new().fg(moonlight::MUTE),
                )),
                list_area.width,
            );
            return crate::cursor::navigation_on_row(buffer, list_area, list_area.y);
        };
        if status.files.is_empty() {
            buffer.set_line(
                list_area.x,
                list_area.y,
                &Line::from(Span::styled(
                    " working tree clean · p push · P create PR · A amend",
                    Style::new().fg(moonlight::MUTE),
                )),
                list_area.width,
            );
            return crate::cursor::navigation_on_row(buffer, list_area, list_area.y);
        }
        let visible = usize::from(list_area.height);
        let start = if self.selected >= visible {
            self.selected + 1 - visible
        } else {
            0
        };
        let mut selected_y = None;
        for (offset, file) in status.files.iter().skip(start).take(visible).enumerate() {
            let idx = start + offset;
            let y = list_area.y + u16::try_from(offset).expect("offset fits u16");
            let selected = idx == self.selected;
            if selected {
                selected_y = Some(y);
            }
            let row_style = if selected {
                Style::new().bg(moonlight::CURSOR)
            } else {
                Style::new()
            };
            for x in list_area.left()..list_area.right() {
                buffer[(x, y)].set_symbol(" ").set_style(row_style);
            }
            let (badge, badge_color) = if file.untracked {
                ("[?] ", moonlight::MUTE)
            } else if file.staged && file.unstaged {
                ("[±] ", moonlight::YELLOW)
            } else if file.staged {
                ("[S] ", moonlight::GREEN)
            } else {
                ("[M] ", moonlight::RED)
            };
            let line = Line::from(vec![
                Span::styled(if selected { "▸" } else { " " }, row_style.fg(ACCENT)),
                Span::styled(badge, row_style.fg(badge_color)),
                Span::styled(sanitize_display(&file.path), row_style.fg(moonlight::INK)),
            ]);
            buffer.set_line(list_area.x, y, &line, list_area.width);
        }
        selected_y
            .and_then(|y| crate::cursor::navigation_on_row(buffer, list_area, y))
            .or_else(|| crate::cursor::navigation_on_row(buffer, area, area.y))
    }

    pub fn draw_modal(
        &self,
        buffer: &mut Buffer,
        area: Rect,
    ) -> Option<crate::cursor::CursorPlacement> {
        let modal = self.modal.as_ref()?;
        if area.width < 12 || area.height < 6 {
            return None;
        }
        let box_width = area.width.saturating_sub(2).min(72);
        let box_height = area.height.saturating_sub(2).min(18);
        let x = area.x + (area.width.saturating_sub(box_width)) / 2;
        let y = area.y + (area.height.saturating_sub(box_height)) / 2;
        let rect = Rect::new(x, y, box_width, box_height);

        let bg = Style::new().bg(moonlight::HEADER).fg(moonlight::INK);
        let border = Style::new().bg(moonlight::HEADER).fg(ACCENT);
        for row in rect.top()..rect.bottom() {
            for col in rect.left()..rect.right() {
                buffer[(col, row)].set_symbol(" ").set_style(bg);
            }
        }
        for col in rect.left()..rect.right() {
            buffer[(col, rect.top())].set_symbol("─").set_style(border);
            buffer[(col, rect.bottom() - 1)]
                .set_symbol("─")
                .set_style(border);
        }
        for row in rect.top()..rect.bottom() {
            buffer[(rect.left(), row)].set_symbol("│").set_style(border);
            buffer[(rect.right() - 1, row)]
                .set_symbol("│")
                .set_style(border);
        }
        buffer[(rect.left(), rect.top())]
            .set_symbol("┌")
            .set_style(border);
        buffer[(rect.right() - 1, rect.top())]
            .set_symbol("┐")
            .set_style(border);
        buffer[(rect.left(), rect.bottom() - 1)]
            .set_symbol("└")
            .set_style(border);
        buffer[(rect.right() - 1, rect.bottom() - 1)]
            .set_symbol("┘")
            .set_style(border);

        let inner = Rect::new(
            rect.x + 1,
            rect.y + 1,
            rect.width.saturating_sub(2),
            rect.height.saturating_sub(2),
        );
        let max_cols = usize::from(inner.width).max(1);
        let mut lines: Vec<Line<'static>> = Vec::new();
        match modal {
            SourceControlModal::Commit {
                message,
                amend,
                error,
            } => {
                let heading = if *amend {
                    "Amend Commit"
                } else {
                    "Commit Changes"
                };
                lines.push(Line::from(Span::styled(
                    heading.to_owned(),
                    bg.add_modifier(Modifier::BOLD),
                )));
                if let Some(busy) = &self.busy {
                    lines.push(Line::from(Span::styled(
                        busy.clone(),
                        bg.fg(moonlight::YELLOW),
                    )));
                }
                let shown = if message.is_empty() {
                    "(type commit message…)"
                } else {
                    message.as_str()
                };
                for wrapped in wrap_box_text(shown, max_cols) {
                    lines.push(Line::from(Span::styled(
                        wrapped,
                        if message.is_empty() {
                            bg.fg(moonlight::MUTE)
                        } else {
                            bg
                        },
                    )));
                }
                if let Some(err) = error {
                    for wrapped in wrap_box_text(&format!("Error: {err}"), max_cols) {
                        lines.push(Line::from(Span::styled(wrapped, bg.fg(moonlight::RED))));
                    }
                    lines.push(Line::from(Span::styled(
                        "Ctrl+S retry · Ctrl+F fix with agent · Esc close".to_owned(),
                        bg.fg(moonlight::MUTE),
                    )));
                } else {
                    lines.push(Line::from(Span::styled(
                        "Ctrl+S commit · Ctrl+A amend · Ctrl+G AI draft · Esc cancel".to_owned(),
                        bg.fg(moonlight::MUTE),
                    )));
                }
            }
            SourceControlModal::CreatePr {
                title,
                body,
                base,
                draft,
                focus,
                error,
            } => {
                let heading = if *draft {
                    "Create Draft PR"
                } else {
                    "Create Pull Request"
                };
                lines.push(Line::from(Span::styled(
                    heading.to_owned(),
                    bg.add_modifier(Modifier::BOLD),
                )));
                if let Some(busy) = &self.busy {
                    lines.push(Line::from(Span::styled(
                        busy.clone(),
                        bg.fg(moonlight::YELLOW),
                    )));
                }
                let title_prefix = if *focus == PrField::Title {
                    "▸ Title: "
                } else {
                    "  Title: "
                };
                lines.push(Line::from(Span::styled(
                    format!("{title_prefix}{}", sanitize_display(title)),
                    bg,
                )));
                let base_prefix = if *focus == PrField::Base {
                    "▸ Base:  "
                } else {
                    "  Base:  "
                };
                lines.push(Line::from(Span::styled(
                    format!(
                        "{base_prefix}{}",
                        if base.is_empty() {
                            "(default)"
                        } else {
                            base.as_str()
                        }
                    ),
                    bg,
                )));
                let body_prefix = if *focus == PrField::Body {
                    "▸ Body:"
                } else {
                    "  Body:"
                };
                lines.push(Line::from(Span::styled(body_prefix.to_owned(), bg)));
                for wrapped in wrap_box_text(body, max_cols) {
                    lines.push(Line::from(Span::styled(wrapped, bg)));
                }
                if let Some(err) = error {
                    for wrapped in wrap_box_text(&format!("Error: {err}"), max_cols) {
                        lines.push(Line::from(Span::styled(wrapped, bg.fg(moonlight::RED))));
                    }
                }
                lines.push(Line::from(Span::styled(
                    "Ctrl+S create · Tab field · Ctrl+D draft · Ctrl+G AI · Esc cancel".to_owned(),
                    bg.fg(moonlight::MUTE),
                )));
            }
            SourceControlModal::ConfirmForcePush {
                branch,
                local_head,
                reason,
            } => {
                lines.push(Line::from(Span::styled(
                    "Confirm --force-with-lease Push".to_owned(),
                    bg.fg(moonlight::YELLOW).add_modifier(Modifier::BOLD),
                )));
                let short = &local_head[..local_head.len().min(7)];
                lines.push(Line::from(Span::styled(
                    format!("Branch: {branch} ({short})"),
                    bg,
                )));
                for wrapped in wrap_box_text(reason, max_cols) {
                    lines.push(Line::from(Span::styled(wrapped, bg)));
                }
                lines.push(Line::from(Span::styled(
                    "y/Enter confirm --force-with-lease · n/Esc cancel".to_owned(),
                    bg.fg(moonlight::MUTE),
                )));
            }
        }
        for (idx, line) in lines
            .into_iter()
            .take(usize::from(inner.height))
            .enumerate()
        {
            let row = inner.y + u16::try_from(idx).expect("row fits u16");
            buffer.set_line(inner.x, row, &line, inner.width);
        }
        crate::cursor::navigation_on_row(buffer, inner, inner.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    #[test]
    fn toggles_staging_and_preserves_draft_on_hook_error_with_retry_and_handoff() {
        let mut drawer = SourceControlDrawer::new();
        drawer.open();
        drawer.set_status(WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: Some("main".to_owned()),
            ahead: 1,
            behind: 0,
            files: vec![FileStatus {
                path: "src/lib.rs".to_owned(),
                staged: false,
                unstaged: true,
                untracked: false,
                status: " M".to_owned(),
            }],
            in_progress: None,
            has_upstream: true,
        });

        assert_eq!(
            drawer.key(&press(KeyCode::Char(' '))),
            DrawerAction::ToggleStage {
                path: "src/lib.rs".to_owned(),
                unstage: false,
            }
        );

        assert_eq!(drawer.key(&press(KeyCode::Char('c'))), DrawerAction::None);
        assert!(drawer.is_capturing_keys());
        for ch in "Add feature".chars() {
            assert_eq!(drawer.key(&press(KeyCode::Char(ch))), DrawerAction::None);
        }
        assert_eq!(
            drawer.key(&ctrl('s')),
            DrawerAction::Commit {
                message: "Add feature".to_owned(),
                amend: false,
            }
        );

        drawer.on_commit_failed("pre-commit hook failed: rustfmt".to_owned());
        assert!(drawer.is_capturing_keys());
        assert_eq!(
            drawer.key(&ctrl('s')),
            DrawerAction::Commit {
                message: "Add feature".to_owned(),
                amend: false,
            }
        );

        drawer.on_commit_failed("pre-commit hook failed: rustfmt".to_owned());
        assert_eq!(
            drawer.key(&ctrl('f')),
            DrawerAction::FixHookWithAgent("pre-commit hook failed: rustfmt".to_owned())
        );
        assert!(!drawer.is_capturing_keys());
    }

    #[test]
    fn confirms_force_with_lease_push_explicitly() {
        let mut drawer = SourceControlDrawer::new();
        drawer.prompt_force_with_lease(
            "feat".to_owned(),
            "0123456789abcdef0123456789abcdef01234567".to_owned(),
            "diverged after rebase".to_owned(),
        );
        assert!(drawer.is_capturing_keys());
        assert_eq!(
            drawer.key(&press(KeyCode::Char('y'))),
            DrawerAction::Push {
                force_with_lease: true,
                expected_head: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
            }
        );
    }

    #[test]
    fn create_pr_preserves_fields_on_gh_error_and_applies_ai_draft() {
        let mut drawer = SourceControlDrawer::new();
        drawer.open_create_pr();
        assert_eq!(
            drawer.key(&ctrl('g')),
            DrawerAction::Draft(DraftKind::PullRequest)
        );
        drawer.apply_draft(
            DraftKind::PullRequest,
            DraftedText {
                title: "Add source control".to_owned(),
                body: "Summary body".to_owned(),
            },
        );
        assert_eq!(drawer.key(&ctrl('d')), DrawerAction::None);
        assert_eq!(
            drawer.key(&ctrl('s')),
            DrawerAction::CreatePr {
                title: "Add source control".to_owned(),
                body: "Summary body".to_owned(),
                base: None,
                draft: true,
            }
        );
        drawer.on_create_pr_failed("gh: not logged into github.com".to_owned());
        assert!(drawer.is_capturing_keys());
        assert_eq!(
            drawer.key(&ctrl('s')),
            DrawerAction::CreatePr {
                title: "Add source control".to_owned(),
                body: "Summary body".to_owned(),
                base: None,
                draft: true,
            }
        );
    }
}

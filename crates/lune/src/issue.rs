use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::Path;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use lune_domain::projects::Dir;
use lune_protocol::github::GitHubOwner;
use luned::headless::{self, Harness};
use luned::issues::{
    self, Creation, DraftIssue, Filed, Filing, ListedRemotes, OnGitHub, Remote, Unfiled,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use crate::brief::{self, Asking};
use crate::cadence::Cadence;
use crate::host::{Event, Events};
use crate::jobs::{self, Job};
use crate::machines::Machine;
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{self, ACCENT, ERROR, LIT};

const TITLE: &str = "File issue";

const LISTING: &str = "Finding the remotes on GitHub…";

const WHICH: &str = "Which repository on GitHub is it for?";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub on: Machine,
    pub dir: Dir,
    pub home: String,
    pub name: String,
}

impl Repository {
    fn is(&self, other: &Repository) -> bool {
        self.on == other.on && self.home == other.home
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IssueId(NonZeroU64);

impl IssueId {
    #[must_use]
    pub fn next(previous: Option<IssueId>) -> IssueId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("issue ids do not wrap"),
        };
        IssueId(id)
    }

    #[must_use]
    pub fn get(self) -> u64 {
        self.0.get()
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> IssueId {
        IssueId(NonZeroU64::new(number).expect("test issue id is non-zero"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DraftId(NonZeroU64);

impl DraftId {
    #[must_use]
    pub fn next(previous: Option<DraftId>) -> DraftId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("draft ids do not wrap"),
        };
        DraftId(id)
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> DraftId {
        DraftId(NonZeroU64::new(number).expect("test draft id is non-zero"))
    }
}

#[derive(Debug, Default)]
pub struct Kept(BTreeMap<IssueId, (Repository, OnGitHub, String)>);

impl Kept {
    pub fn keep(&mut self, number: IssueId, repository: Repository, to: OnGitHub, words: String) {
        self.0.insert(number, (repository, to, words));
    }

    fn oldest(&self, repository: &Repository) -> Option<(IssueId, OnGitHub, String)> {
        let mut kept = self.0.iter();
        let (number, (_, to, words)) = kept.find(|(_, (of, ..))| of.is(repository))?;
        Some((*number, to.clone(), words.clone()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Draft,
    CancelDraft,
    File,
    Close,
}

#[derive(Debug)]
pub struct Drafting {
    number: IssueId,
    attempt: DraftId,
    on: Machine,
    filing: Filing,
}

impl Drafting {
    #[must_use]
    pub fn number(&self) -> IssueId {
        self.number
    }

    #[cfg(test)]
    #[must_use]
    pub fn attempt(&self) -> DraftId {
        self.attempt
    }

    #[cfg(test)]
    #[must_use]
    pub fn to(&self) -> &OnGitHub {
        self.filing.on()
    }

    #[cfg(test)]
    #[must_use]
    pub fn words(&self) -> &str {
        self.filing.words()
    }

    #[must_use]
    pub fn into_failed(self, why: String) -> Event {
        Event::Drafted {
            number: self.number,
            attempt: self.attempt,
            drafted: Err(why),
        }
    }
}

#[derive(Debug)]
pub struct Prepared {
    number: IssueId,
    repository: Repository,
    creation: Creation,
    words: String,
}

impl Prepared {
    #[must_use]
    pub fn number(&self) -> IssueId {
        self.number
    }

    #[must_use]
    pub fn to(&self) -> &OnGitHub {
        self.creation.on()
    }

    #[cfg(test)]
    #[must_use]
    pub fn words(&self) -> &str {
        &self.words
    }

    #[cfg(test)]
    #[must_use]
    pub fn draft(&self) -> &DraftIssue {
        self.creation.draft()
    }

    #[must_use]
    pub fn into_refused(self, why: String) -> Event {
        let to = self.creation.on().clone();
        Event::Filed {
            number: self.number,
            repository: self.repository,
            to,
            words: self.words,
            filed: Err(Unfiled::Refused(why)),
        }
    }
}

pub fn list_remotes(
    number: IssueId,
    on: Machine,
    dir: Dir,
    luned: &Path,
    events: &Events,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let luned = luned.to_owned();
    slot.run_due(
        events,
        move |remotes: Result<Result<ListedRemotes, String>, String>| Event::Remotes {
            number,
            remotes: remotes.and_then(|remotes| remotes),
        },
        move |due| {
            let remotes = Luned::at(&luned, &on, reach::ANSWER)
                .and_then(|mut luned| luned.issue_remotes(&dir));
            due.pay(Ok(remotes));
        },
    );
    Ok(())
}

pub fn draft(
    drafting: Drafting,
    luned: &Path,
    events: &Events,
) -> Result<Asking, (Drafting, jobs::Busy)> {
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Err((drafting, busy)),
    };
    let Drafting {
        number,
        attempt,
        on,
        filing,
    } = drafting;
    let luned = luned.to_owned();
    Ok(Asking::on_slot_due(
        slot,
        events,
        move |drafted: Result<Result<DraftIssue, String>, String>| Event::Drafted {
            number,
            attempt,
            drafted: drafted.and_then(|drafted| drafted),
        },
        move |wanted, due| {
            let drafted = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => {
                    let Some(drafted) = luned.draft_issue(&filing, wanted) else {
                        return;
                    };
                    drafted
                }
                Err(why) => Err(why),
            };
            due.pay(Ok(drafted));
        },
    ))
}

pub fn start(
    prepared: Prepared,
    luned: &Path,
    events: &Events,
) -> Result<Job, (Prepared, jobs::Busy)> {
    let slot = match jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Err((prepared, busy)),
    };
    let Prepared {
        number,
        repository,
        creation,
        words,
    } = prepared;
    let on = repository.on.clone();
    let luned = luned.to_owned();
    let sent_to = creation.on().clone();
    Ok(slot.run_due(
        events,
        move |filed: Result<Result<Filed, Unfiled>, String>| {
            let filed = filed.unwrap_or_else(|why| Err(Unfiled::InDoubt(why)));
            Event::Filed {
                number,
                repository,
                to: sent_to,
                words,
                filed,
            }
        },
        move |due| {
            let filed = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => luned.create_issue(&creation),
                Err(why) => Err(Unfiled::Refused(why)),
            };
            due.pay(Ok(filed));
        },
    ))
}

#[derive(Debug)]
enum Stage {
    Listing,
    Nowhere(String),
    Picking {
        remotes: Vec<Remote>,
        at: usize,
    },
    Typing {
        remotes: Vec<Remote>,
        at: usize,
        error: Option<String>,
    },
    Writing {
        remotes: Vec<Remote>,
        at: usize,
        attempt: DraftId,
    },
    Review {
        remotes: Vec<Remote>,
        at: usize,
        draft: DraftIssue,
        scroll: usize,
        max_scroll: usize,
        page: usize,
    },
}

#[derive(Debug)]
pub struct Issue {
    number: IssueId,
    repository: Repository,
    harness: Harness,
    typed: String,
    kept: Option<IssueId>,
    sent_to: Option<OnGitHub>,
    gh_user: Option<GitHubOwner>,
    drafts: Option<DraftId>,
    stage: Stage,
}

impl Issue {
    pub fn new(number: IssueId, repository: Repository, harness: Harness, kept: &Kept) -> Self {
        let (kept, sent_to, typed) = match kept.oldest(&repository) {
            Some((number, to, words)) => (Some(number), Some(to), words),
            None => (None, None, String::new()),
        };
        Issue {
            number,
            repository,
            harness,
            typed,
            kept,
            sent_to,
            gh_user: None,
            drafts: None,
            stage: Stage::Listing,
        }
    }

    #[must_use]
    pub fn number(&self) -> IssueId {
        self.number
    }

    #[cfg(test)]
    #[must_use]
    pub fn turning(&self) -> bool {
        matches!(self.stage, Stage::Listing | Stage::Writing { .. })
    }

    #[must_use]
    pub fn writing(&self) -> bool {
        matches!(self.stage, Stage::Writing { .. })
    }

    #[must_use]
    pub fn accepts_dictation(&self) -> bool {
        matches!(self.stage, Stage::Listing | Stage::Typing { .. })
    }

    pub fn listed(&mut self, remotes: Result<ListedRemotes, String>) {
        if !matches!(self.stage, Stage::Listing) {
            return;
        }
        self.stage = match remotes {
            Err(why) => Stage::Nowhere(why),
            Ok(ListedRemotes { remotes, .. }) if remotes.is_empty() => {
                Stage::Nowhere(format!("{} has no remote on GitHub.", self.repository.name))
            }
            Ok(ListedRemotes { remotes, gh_user }) => {
                self.gh_user = gh_user;
                let sent_to = self.sent_to.as_ref();
                let sent = |remote: &Remote| sent_to == Some(&remote.on);
                let at = remotes.iter().position(sent).unwrap_or(0);
                if remotes.len() > 1 {
                    Stage::Picking { remotes, at }
                } else {
                    Stage::Typing {
                        remotes,
                        at,
                        error: None,
                    }
                }
            }
        };
    }

    pub fn drafted(&mut self, attempt: DraftId, drafted: Result<DraftIssue, String>) -> bool {
        let Stage::Writing {
            attempt: current, ..
        } = &self.stage
        else {
            return false;
        };
        if *current != attempt {
            return false;
        }
        let Stage::Writing { remotes, at, .. } = std::mem::replace(&mut self.stage, Stage::Listing)
        else {
            unreachable!("Writing stage was just matched");
        };
        self.stage = match drafted {
            Ok(draft) => Stage::Review {
                remotes,
                at,
                draft,
                scroll: 0,
                max_scroll: 0,
                page: 1,
            },
            Err(why) => Stage::Typing {
                remotes,
                at,
                error: Some(why),
            },
        };
        true
    }

    fn picked(&self) -> Option<&OnGitHub> {
        match &self.stage {
            Stage::Typing { remotes, at, .. }
            | Stage::Writing { remotes, at, .. }
            | Stage::Review { remotes, at, .. } => Some(&remotes[*at].on),
            Stage::Listing | Stage::Nowhere(_) | Stage::Picking { .. } => None,
        }
    }

    #[must_use]
    pub fn ready(&self) -> bool {
        matches!(self.stage, Stage::Typing { .. }) && !self.typed.trim().is_empty()
    }

    pub fn close(self, kept: &mut Kept) {
        let Some(number) = self.kept else {
            return;
        };
        let typed = self.typed.trim();
        match kept.0.get_mut(&number) {
            Some((_, _, words)) if !typed.is_empty() => typed.clone_into(words),
            Some(_) => {
                kept.0.remove(&number);
            }
            None => {}
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> Keyed {
        let bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let control = key.modifiers == KeyModifiers::CONTROL;
        if key.code == KeyCode::Char('c') && control {
            return Keyed::Close;
        }
        match &mut self.stage {
            Stage::Listing | Stage::Nowhere(_) => {
                if key.code == KeyCode::Esc && bare {
                    return Keyed::Close;
                }
                Keyed::Nothing
            }
            Stage::Picking { .. } => {
                if key.code == KeyCode::Esc && bare {
                    return Keyed::Close;
                }
                let Stage::Picking { remotes, at } = &mut self.stage else {
                    unreachable!("Picking stage was just matched");
                };
                let last = remotes.len() - 1;
                let mut picked = false;
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') if bare => *at = at.saturating_sub(1),
                    KeyCode::Char('p') if control => *at = at.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') if bare => *at = (*at + 1).min(last),
                    KeyCode::Char('n') if control => *at = (*at + 1).min(last),
                    KeyCode::Enter if bare => picked = true,
                    KeyCode::Char(digit @ '1'..='9') if bare => {
                        let number = digit
                            .to_digit(10)
                            .and_then(|digit| usize::try_from(digit).ok());
                        if let Some(number) = number.filter(|number| *number <= remotes.len()) {
                            *at = number - 1;
                            picked = true;
                        }
                    }
                    _ => {}
                }
                if picked {
                    let Stage::Picking { remotes, at } =
                        std::mem::replace(&mut self.stage, Stage::Listing)
                    else {
                        unreachable!("Picking stage was just matched");
                    };
                    self.stage = Stage::Typing {
                        remotes,
                        at,
                        error: None,
                    };
                }
                Keyed::Nothing
            }
            Stage::Typing { .. } => {
                if key.code == KeyCode::Esc && bare {
                    return Keyed::Close;
                }
                let ready = self.ready();
                let Stage::Typing { remotes, at, error } = &mut self.stage else {
                    unreachable!("Typing stage was just matched");
                };
                match key.code {
                    KeyCode::Enter if bare && ready => return Keyed::Draft,
                    KeyCode::Tab if bare && remotes.len() > 1 => {
                        let Stage::Typing { remotes, at, .. } =
                            std::mem::replace(&mut self.stage, Stage::Listing)
                        else {
                            unreachable!("Typing stage was just matched");
                        };
                        self.stage = Stage::Picking { remotes, at };
                    }
                    KeyCode::Backspace if bare => {
                        *error = None;
                        self.typed.pop();
                    }
                    KeyCode::Char('u') if control => {
                        *error = None;
                        self.typed.clear();
                    }
                    KeyCode::Char(c) if bare => {
                        *error = None;
                        self.typed.push(c);
                    }
                    _ => {
                        let _ = at;
                    }
                }
                Keyed::Nothing
            }
            Stage::Writing { .. } => {
                if key.code == KeyCode::Esc && bare {
                    let Stage::Writing { remotes, at, .. } =
                        std::mem::replace(&mut self.stage, Stage::Listing)
                    else {
                        unreachable!("Writing stage was just matched");
                    };
                    self.stage = Stage::Typing {
                        remotes,
                        at,
                        error: None,
                    };
                    return Keyed::CancelDraft;
                }
                Keyed::Nothing
            }
            Stage::Review {
                scroll,
                max_scroll,
                page,
                ..
            } => {
                if key.code == KeyCode::Esc && bare {
                    let Stage::Review { remotes, at, .. } =
                        std::mem::replace(&mut self.stage, Stage::Listing)
                    else {
                        unreachable!("Review stage was just matched");
                    };
                    self.stage = Stage::Typing {
                        remotes,
                        at,
                        error: None,
                    };
                    return Keyed::Nothing;
                }
                if key.code == KeyCode::Enter && bare {
                    return Keyed::File;
                }
                let half = (*page / 2).max(1);
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') if bare => *scroll = scroll.saturating_sub(1),
                    KeyCode::Char('p') if control => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') if bare => {
                        *scroll = scroll.saturating_add(1).min(*max_scroll);
                    }
                    KeyCode::Char('n') if control => {
                        *scroll = scroll.saturating_add(1).min(*max_scroll);
                    }
                    KeyCode::PageUp if bare => *scroll = scroll.saturating_sub(*page),
                    KeyCode::PageDown if bare => {
                        *scroll = scroll.saturating_add(*page).min(*max_scroll);
                    }
                    KeyCode::Char('u') if control => *scroll = scroll.saturating_sub(half),
                    KeyCode::Char('d') if control => {
                        *scroll = scroll.saturating_add(half).min(*max_scroll);
                    }
                    KeyCode::Home | KeyCode::Char('g') if bare => *scroll = 0,
                    KeyCode::End | KeyCode::Char('G') if bare => *scroll = *max_scroll,
                    _ => {}
                }
                Keyed::Nothing
            }
        }
    }

    pub fn scroll(&mut self, delta: isize) {
        let Stage::Review {
            scroll, max_scroll, ..
        } = &mut self.stage
        else {
            return;
        };
        if delta < 0 {
            *scroll = scroll.saturating_sub(delta.unsigned_abs());
        } else {
            *scroll = scroll.saturating_add(delta.unsigned_abs()).min(*max_scroll);
        }
    }

    pub fn paste(&mut self, text: &str) {
        match &mut self.stage {
            Stage::Listing => self.typed.push_str(&plain(text)),
            Stage::Typing { error, .. } => {
                *error = None;
                self.typed.push_str(&plain(text));
            }
            Stage::Nowhere(_)
            | Stage::Picking { .. }
            | Stage::Writing { .. }
            | Stage::Review { .. } => {}
        }
    }

    pub fn dictated(&mut self, text: &str) {
        if !self.accepts_dictation() {
            return;
        }
        if let Stage::Typing { error, .. } = &mut self.stage {
            *error = None;
        }
        let text = plain(text);
        if !self.typed.is_empty() && !self.typed.ends_with(' ') && !text.is_empty() {
            self.typed.push(' ');
        }
        self.typed.push_str(&text);
    }

    pub fn start_draft(&mut self) -> Option<Drafting> {
        if !self.ready() {
            return None;
        }
        let words = self.typed.trim();
        let to = self.picked()?.clone();
        let filing = Filing::new(self.repository.dir.clone(), to, words)
            .ok()?
            .run_in(self.harness);
        let attempt = DraftId::next(self.drafts);
        self.drafts = Some(attempt);
        let Stage::Typing { remotes, at, .. } = std::mem::replace(&mut self.stage, Stage::Listing)
        else {
            unreachable!("ready() implies Typing stage");
        };
        self.stage = Stage::Writing {
            remotes,
            at,
            attempt,
        };
        Some(Drafting {
            number: self.number,
            attempt,
            on: self.repository.on.clone(),
            filing,
        })
    }

    pub fn prepare(self, kept: &mut Kept) -> Option<Prepared> {
        let Stage::Review {
            remotes, at, draft, ..
        } = self.stage
        else {
            self.close(kept);
            return None;
        };
        let to = remotes[at].on.clone();
        let creation = Creation::new(self.repository.dir.clone(), to, draft);
        if let Some(number) = self.kept {
            kept.0.remove(&number);
        }
        let words = self.typed.trim().to_owned();
        Some(Prepared {
            number: self.number,
            repository: self.repository,
            creation,
            words,
        })
    }

    pub fn draw(&mut self, buffer: &mut Buffer, over: Rect, wall: SystemTime) -> Cadence {
        let mut cadence = Cadence::default();
        let Some((inner, room)) = brief::room(over) else {
            return cadence;
        };
        let dim = Style::new().add_modifier(Modifier::DIM);
        let accent_bold = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let typed_dim = menu::wrap(&format!("› {}", self.typed), inner, dim);
        let footer_lines = 2;
        let content_room = room.saturating_sub(footer_lines);
        let mut lines = Vec::new();
        let mut spinner_visible = false;
        let right = match self.picked() {
            Some(on) => named_target(&self.repository.on, &on.to_string()),
            None => named_target(&self.repository.on, &self.repository.name),
        };
        let machine = &self.repository.on;
        let repo_name = &self.repository.name;
        let gh_user = self.gh_user.as_ref();
        let harness = self.harness;
        let typed = &self.typed;
        let keys: Vec<(Hint, &'static str)> = match &mut self.stage {
            Stage::Listing => {
                let header = menu::wrap(&named_target(machine, repo_name), inner, accent_bold);
                let mut body = menu::waiting(LISTING, inner, dim, sidebar::frame(wall));
                let spinner = (!body.is_empty()).then_some(0);
                if !typed.is_empty() {
                    body.push(Line::default());
                    body.extend(typed_dim);
                }
                let (drawn_header, drawn_body, drained) = fit_tail(header, body, content_room);
                spinner_visible =
                    inner > 0 && !drawn_body.is_empty() && spinner.is_some_and(|at| at >= drained);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                vec![(Hint::Esc, "Close")]
            }
            Stage::Nowhere(why) => {
                let header = menu::wrap(&named_target(machine, repo_name), inner, accent_bold);
                let body = brief::paragraphs(why, inner, Style::new());
                let (drawn_header, drawn_body, _) = fit_tail(header, body, content_room);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                vec![(Hint::Esc, "Close")]
            }
            Stage::Picking { remotes, at } => {
                let header = brief::paragraphs(WHICH, inner, dim);
                let mut body = Vec::new();
                for (number, remote) in remotes.iter().enumerate() {
                    let named = format!("{} {}  {}", number + 1, remote.on, remote.name);
                    let named = menu::wrap(&named, inner, Style::new()).into_iter();
                    let lit = |line: Line<'static>| line.patch_style(Style::new().bg(LIT));
                    body.extend(named.map(|line| if number == *at { lit(line) } else { line }));
                }
                if !typed.is_empty() {
                    body.push(Line::default());
                    body.extend(typed_dim);
                }
                let (drawn_header, drawn_body, _) = fit_tail(header, body, content_room);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                vec![
                    (Hint::Moves, "Move"),
                    (Hint::Enter, "Pick"),
                    (Hint::Esc, "Close"),
                ]
            }
            Stage::Typing { remotes, at, error } => {
                let on = &remotes[*at].on;
                let multiple = remotes.len() > 1;
                let header = target_header(machine, gh_user, on, inner);
                let says = format!(
                    "{} writes a draft as {on} does; review before gh files it.",
                    headless::writer(harness, issues::MODEL),
                );
                let mut body = brief::paragraphs(&says, inner, dim);
                if let Some(why) = error {
                    body.push(Line::default());
                    body.extend(brief::paragraphs(why, inner, Style::new().fg(ERROR)));
                }
                body.push(Line::default());
                let typing = format!("› {typed}_");
                body.extend(menu::wrap(&typing, inner, Style::new().fg(ACCENT)));
                let (drawn_header, drawn_body, _) = fit_tail(header, body, content_room);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                let mut keys = vec![(Hint::Enter, "Draft"), (Hint::Alt('r'), "Dictate")];
                if multiple {
                    keys.push((Hint::Tab, "Remote"));
                }
                keys.push((Hint::Esc, "Close"));
                keys
            }
            Stage::Writing { remotes, at, .. } => {
                let on = &remotes[*at].on;
                let header = target_header(machine, gh_user, on, inner);
                let writing = format!(
                    "{} is writing the issue…",
                    headless::writer(harness, issues::MODEL),
                );
                let mut body = menu::waiting(&writing, inner, dim, sidebar::frame(wall));
                let spinner = (!body.is_empty()).then_some(0);
                if !typed.is_empty() {
                    body.push(Line::default());
                    body.extend(typed_dim);
                }
                let (drawn_header, drawn_body, drained) = fit_tail(header, body, content_room);
                spinner_visible =
                    inner > 0 && !drawn_body.is_empty() && spinner.is_some_and(|at| at >= drained);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                vec![(Hint::Esc, "Back")]
            }
            Stage::Review {
                remotes,
                at,
                draft,
                scroll,
                max_scroll,
                page,
            } => {
                let on = &remotes[*at].on;
                let mut header = target_header(machine, gh_user, on, inner);
                header.push(Line::default());
                let title_style = Style::new().add_modifier(Modifier::BOLD);
                let mut body = menu::wrap(draft.title(), inner, title_style);
                if let Some(label) = draft.label() {
                    body.extend(menu::wrap(&format!("label: {label}"), inner, dim));
                }
                if !draft.body().is_empty() {
                    body.push(Line::default());
                    body.extend(brief::paragraphs(draft.body(), inner, Style::new()));
                }
                let header_room = header.len().min(content_room);
                header.truncate(header_room);
                let body_room = content_room.saturating_sub(header.len());
                *page = body_room.max(1);
                *max_scroll = body.len().saturating_sub(body_room);
                *scroll = (*scroll).min(*max_scroll);
                let end = (*scroll + body_room).min(body.len());
                let scrollable = *max_scroll > 0;
                lines.extend(header);
                lines.extend(body.drain(*scroll..end));
                let mut keys = vec![(Hint::Enter, "File")];
                if scrollable {
                    keys.push((Hint::Moves, "Scroll"));
                }
                keys.push((Hint::Esc, "Back"));
                keys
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

fn named_target(on: &Machine, name: &str) -> String {
    match on {
        Machine::Local => name.to_owned(),
        Machine::Remote(machine) => format!("{name} on {machine}"),
    }
}

fn owner_warning(gh_user: Option<&GitHubOwner>, on: &OnGitHub) -> Option<String> {
    let user = gh_user?;
    (on.owner() != user).then(|| format!("Warning: owned by {}, not {user}.", on.owner()))
}

fn target_header(
    machine: &Machine,
    gh_user: Option<&GitHubOwner>,
    on: &OnGitHub,
    inner: usize,
) -> Vec<Line<'static>> {
    let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut header = menu::wrap(&named_target(machine, &on.to_string()), inner, accent);
    if let Some(warning) = owner_warning(gh_user, on) {
        let warn = Style::new().fg(moonlight::YELLOW);
        header.extend(menu::wrap(&warning, inner, warn));
    }
    header
}

fn fit_tail(
    mut header: Vec<Line<'static>>,
    mut body: Vec<Line<'static>>,
    room: usize,
) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
    let header_room = header.len().min(room);
    header.truncate(header_room);
    let body_room = room.saturating_sub(header.len());
    let drained = body.len().saturating_sub(body_room);
    if drained > 0 {
        body.drain(..drained);
    }
    (header, body, drained)
}

pub fn on_quit(to: &OnGitHub, words: &str, filed: &Result<Filed, Unfiled>) -> String {
    match filed {
        Ok(filed) => {
            let (number, title, url) = (filed.number(), filed.title(), filed.link().url());
            format!("lune: filed {number} in {to}: {title}\n{url}")
        }
        Err(Unfiled::Refused(why)) => {
            format!("lune: the issue in {to} is not filed: {why}. Its words:\n{words}")
        }
        Err(Unfiled::InDoubt(why)) => {
            let doubt = format!("lune: the issue in {to} may be filed: {why}");
            format!("{doubt}. Look first. Its words:\n{words}")
        }
    }
}

fn plain(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::moonlight;

    fn repository(on: Machine) -> Repository {
        in_worktree(on, "main")
    }

    fn in_worktree(on: Machine, subfolder: &str) -> Repository {
        let dir = Dir::parse(&format!("/w/lune/{subfolder}")).unwrap();
        Repository {
            on,
            dir,
            home: "/w/lune".to_owned(),
            name: "lune".to_owned(),
        }
    }

    fn remote(name: &str, on: &str) -> Remote {
        Remote {
            name: lune_protocol::said::Said::new(name.to_owned()).unwrap(),
            on: github(on),
        }
    }

    fn github(on: &str) -> OnGitHub {
        OnGitHub::parse(on).unwrap()
    }

    fn owner(name: &str) -> GitHubOwner {
        GitHubOwner::parse(name).unwrap()
    }

    fn listed(remotes: Vec<Remote>, gh_user: Option<&str>) -> ListedRemotes {
        ListedRemotes {
            remotes,
            gh_user: gh_user.map(owner),
        }
    }

    fn fork() -> Vec<Remote> {
        vec![
            remote("upstream", "cashubtc/lune"),
            remote("origin", "me/lune"),
        ]
    }

    fn open_as(
        number: u64,
        repository: &Repository,
        kept: &Kept,
        remotes: Vec<Remote>,
        gh_user: Option<&str>,
    ) -> Issue {
        let mut issue = Issue::new(
            IssueId::of(number),
            repository.clone(),
            Harness::ClaudeCode,
            kept,
        );
        issue.listed(Ok(listed(remotes, gh_user)));
        issue
    }

    fn open(number: u64, repository: &Repository, kept: &Kept, remotes: Vec<Remote>) -> Issue {
        open_as(number, repository, kept, remotes, None)
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn typed(issue: &mut Issue, text: &str) {
        for c in text.chars() {
            assert_eq!(issue.key(&key(KeyCode::Char(c))), Keyed::Nothing);
        }
    }

    fn draw_buffer(issue: &mut Issue, width: u16, height: u16) -> Buffer {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        for row in area.rows() {
            buffer.set_string(row.x, row.y, "z".repeat(usize::from(width)), Style::new());
        }
        issue.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
        for cell in buffer.content().iter().filter(|cell| cell.symbol() != "z") {
            assert!(
                moonlight::all().contains(&cell.fg),
                "{:?} in {:?}",
                cell.symbol(),
                cell.fg
            );
        }
        buffer
    }

    fn lines_of(buffer: &Buffer) -> Vec<String> {
        let area = buffer.area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn shown(issue: &mut Issue, width: u16, height: u16) -> Vec<String> {
        lines_of(&draw_buffer(issue, width, height))
    }

    fn row_fg(buffer: &Buffer, y: u16, needle: &str) -> ratatui::style::Color {
        let line: String = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        let char_col = line[..line.find(needle).expect("needle in rendered row")]
            .chars()
            .count();
        buffer[(u16::try_from(char_col).unwrap(), y)].fg
    }

    fn sample_draft() -> DraftIssue {
        DraftIssue::new(
            "A red button",
            "It is red.\n\nToo red.",
            Some("enhancement"),
        )
        .unwrap()
    }

    #[test]
    fn target_repository_is_the_first_line_in_accent_colour() {
        let only = vec![remote("origin", "lorenzolfm/lune")];
        let mut issue = Issue::new(
            IssueId::of(1),
            repository(Machine::Local),
            Harness::Pi,
            &Kept::default(),
        );
        issue.listed(Ok(listed(only, Some("lorenzolfm"))));
        let buffer = draw_buffer(&mut issue, 54, 10);
        let lines = lines_of(&buffer);
        let top = lines.iter().position(|line| line.starts_with('┌')).unwrap();
        let target_row = u16::try_from(top + 1).unwrap();
        assert_eq!(
            lines[top + 1],
            "│ lorenzolfm/lune                                    │"
        );
        assert_eq!(row_fg(&buffer, target_row, "lorenzolfm/lune"), ACCENT);
        assert!(lines[top + 2].contains("pi writes a draft as lorenzolfm/lune does;"));
        assert!(
            !lines.iter().any(|line| line.contains("Warning:")),
            "no warning when target owner matches signed-in gh user: {lines:?}"
        );
    }

    #[test]
    fn target_owned_by_someone_else_shows_warning_in_warning_colour() {
        let mut issue = open_as(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            fork(),
            Some("Me"),
        );
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Nothing);
        let buffer = draw_buffer(&mut issue, 60, 11);
        let lines = lines_of(&buffer);
        let top = lines.iter().position(|line| line.starts_with('┌')).unwrap();
        let target_row = u16::try_from(top + 1).unwrap();
        let warn_row = u16::try_from(top + 2).unwrap();
        assert_eq!(row_fg(&buffer, target_row, "cashubtc/lune"), ACCENT);
        assert!(
            lines[top + 2].contains("Warning: owned by cashubtc, not Me."),
            "{lines:?}"
        );
        assert_eq!(row_fg(&buffer, warn_row, "Warning:"), moonlight::YELLOW);

        assert_eq!(issue.key(&key(KeyCode::Tab)), Keyed::Nothing);
        typed(&mut issue, "2");
        let own_lines = shown(&mut issue, 60, 11);
        assert!(
            !own_lines.iter().any(|line| line.contains("Warning:")),
            "case-insensitive owner match clears warning: {own_lines:?}"
        );
    }

    #[test]
    fn typing_drafts_then_reviews_before_filing_and_esc_keeps_words() {
        let only = vec![remote("origin", "blindpaylabs/blindpay-v2")];
        let mut issue = open_as(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            only,
            Some("lorenzolfm"),
        );
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Nothing);
        typed(&mut issue, "a red button x");
        assert_eq!(issue.key(&key(KeyCode::Backspace)), Keyed::Nothing);
        issue.paste("that\n is\x1b[31m");
        issue.dictated("too red.");
        assert_eq!(issue.typed, "a red button that is [31m too red.");
        let line_back = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(issue.key(&line_back), Keyed::Nothing);
        issue.dictated("A red button.");
        assert_eq!(issue.key(&key(KeyCode::Tab)), Keyed::Nothing);
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Draft);

        let drafting = issue
            .start_draft()
            .expect("ready issue starts drafting instead of filing");
        assert!(issue.writing());
        assert!(issue.turning());
        assert!(!issue.accepts_dictation());
        assert_eq!(drafting.to(), &github("blindpaylabs/blindpay-v2"));
        assert_eq!(drafting.words(), "A red button.");

        let writing_lines = shown(&mut issue, 60, 11);
        assert!(
            writing_lines
                .iter()
                .any(|line| line.contains("sonnet is writing the issue…")),
            "{writing_lines:?}"
        );
        assert!(
            writing_lines
                .iter()
                .any(|line| line.contains("Warning: owned by blindpaylabs, not lorenzolfm.")),
            "{writing_lines:?}"
        );

        assert!(issue.drafted(drafting.attempt(), Ok(sample_draft())));
        assert!(!issue.writing());
        assert!(!issue.accepts_dictation());
        let review_buf = draw_buffer(&mut issue, 60, 14);
        let review_lines = lines_of(&review_buf);
        let top = review_lines
            .iter()
            .position(|line| line.starts_with('┌'))
            .unwrap();
        assert_eq!(
            row_fg(
                &review_buf,
                u16::try_from(top + 1).unwrap(),
                "blindpaylabs/blindpay-v2"
            ),
            ACCENT
        );
        assert_eq!(
            row_fg(&review_buf, u16::try_from(top + 2).unwrap(), "Warning:"),
            moonlight::YELLOW
        );
        assert!(
            review_lines
                .iter()
                .any(|line| line.contains("A red button")),
            "{review_lines:?}"
        );
        assert!(
            review_lines
                .iter()
                .any(|line| line.contains("label: enhancement")),
            "{review_lines:?}"
        );
        assert!(
            review_lines.iter().any(|line| line.contains("It is red.")),
            "{review_lines:?}"
        );
        assert!(
            review_lines.iter().any(|line| line.contains("Too red.")),
            "{review_lines:?}"
        );
        assert!(
            review_lines
                .iter()
                .any(|line| line.contains("<ENTER> - File") && line.contains("<ESC> - Back")),
            "{review_lines:?}"
        );

        assert_eq!(issue.key(&key(KeyCode::Esc)), Keyed::Nothing);
        assert_eq!(issue.typed, "A red button.");
        assert!(issue.ready());

        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Draft);
        let second = issue.start_draft().unwrap();
        assert!(!issue.drafted(drafting.attempt(), Ok(sample_draft())));
        assert!(issue.drafted(second.attempt(), Ok(sample_draft())));
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::File);
        let prepared = issue
            .prepare(&mut Kept::default())
            .expect("review prepares creation for filing");
        assert_eq!(prepared.to(), &github("blindpaylabs/blindpay-v2"));
        assert_eq!(prepared.words(), "A red button.");
        assert_eq!(prepared.draft().title(), "A red button");
        assert_eq!(prepared.draft().body(), "It is red.\n\nToo red.");
        assert_eq!(prepared.draft().label(), Some("enhancement"));
    }

    #[test]
    fn cancelling_or_failing_draft_returns_to_typing_with_words_kept() {
        let only = vec![remote("origin", "o/lune")];
        let mut issue = open(1, &repository(Machine::Local), &Kept::default(), only);
        typed(&mut issue, "keep these words");
        let first = issue.start_draft().unwrap();
        assert_eq!(issue.key(&key(KeyCode::Esc)), Keyed::CancelDraft);
        assert!(!issue.writing());
        assert_eq!(issue.typed, "keep these words");
        assert!(!issue.drafted(first.attempt(), Ok(sample_draft())));

        let second = issue.start_draft().unwrap();
        assert!(issue.drafted(second.attempt(), Err("claude failed: offline".to_owned())));
        assert!(!issue.writing());
        assert_eq!(issue.typed, "keep these words");
        let lines = shown(&mut issue, 54, 11);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("claude failed: offline")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("keep these words")),
            "{lines:?}"
        );
    }

    #[test]
    fn review_keeps_target_pinned_while_scrolling_a_long_body() {
        let only = vec![remote("origin", "org/lune")];
        let mut issue = open_as(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            only,
            Some("me"),
        );
        typed(&mut issue, "long body");
        let attempt = issue.start_draft().unwrap().attempt();
        let long_body = (1..=20)
            .map(|i| format!("Paragraph line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let draft = DraftIssue::new("Long title", &long_body, None).unwrap();
        assert!(issue.drafted(attempt, Ok(draft)));

        let first = shown(&mut issue, 54, 10);
        let top = first.iter().position(|line| line.starts_with('┌')).unwrap();
        assert!(first[top + 1].contains("org/lune"), "{first:?}");
        assert!(
            first[top + 2].contains("Warning: owned by org, not me."),
            "{first:?}"
        );
        assert!(first.iter().any(|line| line.contains("Long title")));
        assert!(first.iter().any(|line| line.contains("Scroll")));

        assert_eq!(issue.key(&key(KeyCode::Char('G'))), Keyed::Nothing);
        let bottom = shown(&mut issue, 54, 10);
        let top = bottom
            .iter()
            .position(|line| line.starts_with('┌'))
            .unwrap();
        assert!(bottom[top + 1].contains("org/lune"), "{bottom:?}");
        assert!(
            bottom[top + 2].contains("Warning: owned by org, not me."),
            "{bottom:?}"
        );
        assert!(
            bottom.iter().any(|line| line.contains("Paragraph line 20")),
            "{bottom:?}"
        );
    }

    #[test]
    fn you_pick_the_repository_on_github_where_the_remotes_name_more_than_one() {
        let mut issue = open(1, &repository(Machine::Local), &Kept::default(), fork());
        assert_eq!(
            shown(&mut issue, 50, 7),
            [
                "┌─ File issue ──────────────────────────── lune ─┐",
                "│ Which repository on GitHub is it for?          │",
                "│ 1 cashubtc/lune  upstream                      │",
                "│ 2 me/lune  origin                              │",
                "│                                                │",
                "│ <↓↑> - Move, <ENTER> - Pick, <ESC> - Close     │",
                "└────────────────────────────────────────────────┘",
            ]
        );
        typed(&mut issue, "kjjk");
        assert_eq!((issue.typed.as_str(), issue.picked()), ("", None));
        let down = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(issue.key(&down), Keyed::Nothing);
        assert_eq!(issue.key(&key(KeyCode::Down)), Keyed::Nothing);
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(issue.picked(), Some(&github("me/lune")));
        typed(&mut issue, "red");
        let lines = shown(&mut issue, 64, 10);
        assert!(
            lines.iter().any(|line| line.contains("─ me/lune ─┐")),
            "{lines:?}"
        );
        let keys = "│ <ENTER> Draft  <Alt r> Dictate  <TAB> Remote  <ESC> Close│";
        assert!(lines.iter().any(|line| line.contains(keys)), "{lines:?}");
        assert_eq!(issue.key(&key(KeyCode::Tab)), Keyed::Nothing);
        assert_eq!(issue.picked(), None);
        assert!(!issue.ready());
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(issue.key(&key(KeyCode::Tab)), Keyed::Nothing);
        let up = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        assert_eq!(issue.key(&up), Keyed::Nothing);
        typed(&mut issue, "9");
        assert_eq!(issue.picked(), None);
        typed(&mut issue, "1");
        assert_eq!(issue.picked(), Some(&github("cashubtc/lune")));
        assert_eq!(issue.typed, "red");
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Draft);
    }

    #[test]
    fn the_box_waits_for_the_remotes_and_says_where_none_is_on_github() {
        let mut issue = Issue::new(
            IssueId::of(1),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        assert!(issue.turning());
        typed(&mut issue, "red");
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Nothing);
        issue.paste("a red button");
        let lines = shown(&mut issue, 50, 8);
        assert_eq!(
            lines[1],
            "│ lune                                           │"
        );
        assert_eq!(
            lines[2],
            "│ ⠋ Finding the remotes on GitHub…               │"
        );
        assert_eq!(
            lines[4],
            "│ › a red button                                 │"
        );
        assert_eq!(
            lines[6],
            "│ <ESC> - Close                                  │"
        );
        issue.listed(Ok(listed(Vec::new(), None)));
        assert!(!issue.turning());
        let nowhere = shown(&mut issue, 50, 6);
        assert_eq!(
            nowhere[1],
            "│ lune                                           │"
        );
        assert_eq!(
            nowhere[2],
            "│ lune has no remote on GitHub.                  │"
        );
        typed(&mut issue, "x");
        assert_eq!(issue.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(issue.key(&key(KeyCode::Esc)), Keyed::Close);
        issue.listed(Ok(listed(fork(), None)));
        assert_eq!(issue.picked(), None);

        let mut unsaid = Issue::new(
            IssueId::of(2),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        unsaid.listed(Err("git did not say".to_owned()));
        let unsaid_lines = shown(&mut unsaid, 50, 6);
        assert_eq!(
            unsaid_lines[2],
            "│ git did not say                                │"
        );
    }

    #[test]
    fn a_filing_lune_quit_during_says_how_it_ended_and_keeps_words_not_surely_filed() {
        let to = github("me/lune");
        let filed = Filed::page("https://github.com/me/lune/issues/12", "Red button").unwrap();
        assert_eq!(
            on_quit(&to, "a red button", &Ok(filed)),
            "lune: filed #12 in me/lune: Red button\nhttps://github.com/me/lune/issues/12"
        );
        let refused = Err(Unfiled::Refused("gh is not logged in".to_owned()));
        assert_eq!(
            on_quit(&to, "a red button", &refused),
            "lune: the issue in me/lune is not filed: gh is not logged in. Its words:\n\
             a red button"
        );
        let doubt = Err(Unfiled::InDoubt("gh did not answer in time".to_owned()));
        assert_eq!(
            on_quit(&to, "a red button", &doubt),
            "lune: the issue in me/lune may be filed: gh did not answer in time. Look first. \
             Its words:\na red button"
        );
    }

    #[test]
    fn nothing_typed_sends_nothing() {
        let mut issue = open(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            fork()[..1].to_vec(),
        );
        assert!(issue.start_draft().is_none());
        assert!(issue.prepare(&mut Kept::default()).is_none());
        let mut unpicked = open(2, &repository(Machine::Local), &Kept::default(), fork());
        unpicked.paste("a red button");
        assert!(!unpicked.ready());
        assert!(unpicked.start_draft().is_none());
        assert!(unpicked.prepare(&mut Kept::default()).is_none());
    }

    fn typed_in(issue: &Issue) -> &str {
        &issue.typed
    }

    #[test]
    fn the_words_of_an_issue_not_filed_stay_with_its_repository_until_sent() {
        let here = repository(Machine::Local);
        let elsewhere = Repository {
            home: "/w/zed".to_owned(),
            ..repository(Machine::Local)
        };
        let far = repository(Machine::Remote("vps".parse().unwrap()));
        let mut kept = Kept::default();
        let picked = |number, repository: &Repository, kept: &Kept| {
            let mut issue = open(number, repository, kept, fork());
            issue.key(&key(KeyCode::Enter));
            issue
        };

        let blank = picked(3, &here, &kept);
        kept.keep(
            IssueId::of(1),
            here.clone(),
            github("me/lune"),
            "first".to_owned(),
        );
        kept.keep(
            IssueId::of(2),
            here.clone(),
            github("cashubtc/lune"),
            "second".to_owned(),
        );
        assert!(blank.prepare(&mut kept).is_none());
        for other in [&elsewhere, &far] {
            assert_eq!(typed_in(&open(4, other, &kept, fork())), "");
        }
        let mut edited = open(5, &in_worktree(Machine::Local, "feat"), &kept, fork());
        assert_eq!(typed_in(&edited), "first");
        assert_eq!(edited.key(&key(KeyCode::Enter)), Keyed::Nothing);
        assert_eq!(edited.picked(), Some(&github("me/lune")));
        typed(&mut edited, " again");
        edited.close(&mut kept);
        let mut early = picked(6, &here, &Kept::default());
        typed(&mut early, "sent while they were kept");
        let attempt = early.start_draft().unwrap().attempt();
        assert!(early.drafted(attempt, Ok(sample_draft())));
        let prepared = early
            .prepare(&mut kept)
            .expect("expected an issue to prepare for filing");
        assert_eq!(
            (prepared.number(), prepared.to()),
            (IssueId::of(6), &github("cashubtc/lune"))
        );
        assert_eq!(typed_in(&open(7, &here, &kept, fork())), "first again");

        let mut restored = picked(8, &here, &kept);
        let attempt = restored.start_draft().unwrap().attempt();
        assert!(restored.drafted(attempt, Ok(sample_draft())));
        assert!(restored.prepare(&mut kept).is_some());
        let mut cleared = picked(9, &here, &kept);
        assert_eq!(typed_in(&cleared), "second");
        let line_back = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(cleared.key(&line_back), Keyed::Nothing);
        cleared.close(&mut kept);
        assert_eq!(typed_in(&open(10, &here, &kept, fork())), "");
    }
}

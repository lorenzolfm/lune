use std::collections::BTreeMap;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_domain::reviews::{FindingId, IssueLink};
use lune_protocol::github::GitHubOwner;
use lune_protocol::said::Said;
use luned::headless::{self, Harness};
use luned::issues::{
    self, Creation, DraftIssue, Filed, Filing, ListedRemotes, NonEmptyRemotes, OnGitHub, Remote,
    Unfiled,
};
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use crate::brief::{self, Asking};
use crate::cadence::Cadence;
use crate::cursor::Field;
use crate::host::{Event, Events};
use crate::jobs::{self, Job};
use crate::machines::Machine;
use crate::menu::{self, Hint, PaneKey};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::review_findings::ReviewSource;
use crate::sidebar::{self, ACCENT, ERROR};

const TITLE: &str = "File issue";

const FOLLOWUP_TITLE: &str = "File follow-up issue";

const PROMPT: &str = "› ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowUpTarget {
    pub source: ReviewSource,
    pub head_sha: GitOid,
    pub finding_id: FindingId,
}

#[derive(Debug)]
pub struct FiledFollowUp {
    pub filed: Filed,
    pub recorded: Result<(), String>,
}

#[derive(Debug)]
pub enum FilingOutcome {
    Issue(Result<Filed, Unfiled>),
    FollowUp {
        target: FollowUpTarget,
        filed: Result<FiledFollowUp, Unfiled>,
    },
}

impl FilingOutcome {
    pub fn filed_result(&self) -> Result<Filed, Unfiled> {
        match self {
            FilingOutcome::Issue(filed) => filed.clone(),
            FilingOutcome::FollowUp { filed, .. } => filed
                .as_ref()
                .map(|done| done.filed.clone())
                .map_err(Clone::clone),
        }
    }
}

pub fn record_followup_filed(
    target: &FollowUpTarget,
    filed: &Filed,
    luned: Option<&Path>,
) -> Result<(), String> {
    let link = IssueLink::on_github(filed.repository().clone(), filed.number());
    match &target.source {
        ReviewSource::Local(dir) => luned::flows::review_store::record_finding_issue(
            dir,
            &target.head_sha,
            &target.finding_id,
            link,
        )
        .map(|_| ()),
        ReviewSource::Remote { on, pr } => {
            let folder = luned.ok_or_else(|| format!("could not reach {on}"))?;
            let machine = Machine::Remote(on.clone());
            let mut client = Luned::at_remote_review(folder, &machine, reach::ANSWER)
                .map_err(|error| error.format_notice(on.as_str()))?;
            client
                .record_review_finding_issue(pr, &target.head_sha, &target.finding_id, &link)
                .map(|_| ())
                .map_err(|error| error.format_notice(on.as_str()))
        }
    }
}

fn verify_followup_fileable(target: &FollowUpTarget, luned: &Path) -> Result<(), String> {
    match &target.source {
        ReviewSource::Local(dir) => {
            match luned::flows::review_store::load_review_dir(dir, &target.head_sha) {
                luned::flows::review_store::LoadReviewOutcome::Loaded { report, .. } => report
                    .check_finding_fileable(&target.finding_id)
                    .map(|_| ())
                    .map_err(|blocked| blocked.message(&target.finding_id)),
                luned::flows::review_store::LoadReviewOutcome::Absent => {
                    Err("review findings no longer exist for this review".to_owned())
                }
                luned::flows::review_store::LoadReviewOutcome::Failed(why) => {
                    Err(format!("could not read review findings: {why}"))
                }
            }
        }
        ReviewSource::Remote { on, pr } => {
            let machine = Machine::Remote(on.clone());
            let mut client = Luned::at_remote_review(luned, &machine, reach::ANSWER)
                .map_err(|error| error.format_notice(on.as_str()))?;
            let target_read =
                luned::review_findings::ReadReviewTarget::Exact(target.head_sha.clone());
            match client
                .read_review_findings(pr, &target_read)
                .map_err(|error| error.format_notice(on.as_str()))?
            {
                luned::review_findings::ReadReviewOutcome::Loaded(loaded) => loaded
                    .report
                    .check_finding_fileable(&target.finding_id)
                    .map(|_| ())
                    .map_err(|blocked| blocked.message(&target.finding_id)),
                luned::review_findings::ReadReviewOutcome::Absent => {
                    Err("review findings no longer exist for this review".to_owned())
                }
                luned::review_findings::ReadReviewOutcome::Failed(why) => {
                    Err(format!("could not read review findings: {why}"))
                }
            }
        }
    }
}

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
pub struct Kept(BTreeMap<IssueId, (Repository, OnGitHub, Said)>);

impl Kept {
    pub fn keep(&mut self, number: IssueId, repository: Repository, to: OnGitHub, words: Said) {
        self.0.insert(number, (repository, to, words));
    }

    fn oldest(&self, repository: &Repository) -> Option<(IssueId, OnGitHub, String)> {
        let mut kept = self.0.iter();
        let (number, (_, to, words)) = kept.find(|(_, (of, ..))| of.is(repository))?;
        Some((*number, to.clone(), words.as_str().to_owned()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Draft,
    CancelDraft(DraftId),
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
    words: Said,
    followup: Option<FollowUpTarget>,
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

    #[must_use]
    pub fn followup(&self) -> Option<&FollowUpTarget> {
        self.followup.as_ref()
    }

    #[cfg(test)]
    #[must_use]
    pub fn words(&self) -> &str {
        self.words.as_str()
    }

    #[cfg(test)]
    #[must_use]
    pub fn draft(&self) -> &DraftIssue {
        self.creation.draft()
    }

    #[must_use]
    pub fn into_refused(self, why: String) -> Event {
        let to = self.creation.on().clone();
        let outcome = match self.followup {
            Some(target) => FilingOutcome::FollowUp {
                target,
                filed: Err(Unfiled::Refused(why)),
            },
            None => FilingOutcome::Issue(Err(Unfiled::Refused(why))),
        };
        Event::Filed {
            number: self.number,
            repository: self.repository,
            to,
            words: self.words,
            outcome,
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
                        due.forgone();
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
        followup,
    } = prepared;
    let on = repository.on.clone();
    let luned = luned.to_owned();
    let sent_to = creation.on().clone();
    let followup_for_cancel = followup.clone();
    Ok(slot.run_due(
        events,
        move |outcome: Result<FilingOutcome, String>| {
            let outcome = outcome.unwrap_or_else(|why| match followup_for_cancel {
                Some(target) => FilingOutcome::FollowUp {
                    target,
                    filed: Err(Unfiled::InDoubt(why)),
                },
                None => FilingOutcome::Issue(Err(Unfiled::InDoubt(why))),
            });
            Event::Filed {
                number,
                repository,
                to: sent_to,
                words,
                outcome,
            }
        },
        move |due| {
            let Some(target) = followup else {
                let filed = match Luned::at(&luned, &on, reach::ANSWER) {
                    Ok(mut luned) => luned.create_issue(&creation),
                    Err(why) => Err(Unfiled::Refused(why)),
                };
                due.pay(Ok(FilingOutcome::Issue(filed)));
                return;
            };
            if let Err(why) = verify_followup_fileable(&target, &luned) {
                due.pay(Ok(FilingOutcome::FollowUp {
                    target,
                    filed: Err(Unfiled::Refused(why)),
                }));
                return;
            }
            let filed = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut luned) => luned.create_issue(&creation),
                Err(why) => Err(Unfiled::Refused(why)),
            };
            let result = match filed {
                Ok(filed) => {
                    let recorded = record_followup_filed(&target, &filed, Some(&luned));
                    Ok(FiledFollowUp { filed, recorded })
                }
                Err(unfiled) => Err(unfiled),
            };
            due.pay(Ok(FilingOutcome::FollowUp {
                target,
                filed: result,
            }));
        },
    ))
}

#[derive(Debug)]
struct Remotes {
    before: Vec<Remote>,
    selected: Remote,
    after: Vec<Remote>,
}

impl Remotes {
    fn new(remotes: NonEmptyRemotes, prefer: Option<&OnGitHub>) -> Remotes {
        let mut list = remotes.into_vec();
        let at = prefer
            .and_then(|to| list.iter().position(|remote| &remote.on == to))
            .unwrap_or(0);
        let mut after = list.split_off(at);
        let selected = after.remove(0);
        Remotes {
            before: list,
            selected,
            after,
        }
    }

    fn selected(&self) -> &OnGitHub {
        &self.selected.on
    }

    fn multiple(&self) -> bool {
        !self.before.is_empty() || !self.after.is_empty()
    }

    fn len(&self) -> usize {
        self.before.len() + 1 + self.after.len()
    }

    fn selected_index(&self) -> usize {
        self.before.len()
    }

    fn iter(&self) -> impl Iterator<Item = &Remote> {
        self.before
            .iter()
            .chain(std::iter::once(&self.selected))
            .chain(self.after.iter())
    }

    fn step_up(&mut self) {
        if let Some(prev) = self.before.pop() {
            let current = std::mem::replace(&mut self.selected, prev);
            self.after.insert(0, current);
        }
    }

    fn step_down(&mut self) {
        if !self.after.is_empty() {
            let next = self.after.remove(0);
            let current = std::mem::replace(&mut self.selected, next);
            self.before.push(current);
        }
    }

    fn select_number(&mut self, number: usize) -> bool {
        let Some(target) = number.checked_sub(1) else {
            return false;
        };
        if target >= self.len() {
            return false;
        }
        while self.before.len() > target {
            self.step_up();
        }
        while self.before.len() < target {
            self.step_down();
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewScroll {
    FromTop(usize),
    FromBottom(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewViewport {
    Undrawn,
    Drawn {
        scroll_max: usize,
        page_lines: NonZeroUsize,
    },
}

#[derive(Debug)]
struct ReviewState {
    draft: DraftIssue,
    words: Said,
    scroll: ReviewScroll,
    viewport: ReviewViewport,
}

impl ReviewState {
    fn new(draft: DraftIssue, words: Said) -> ReviewState {
        ReviewState {
            draft,
            words,
            scroll: ReviewScroll::FromTop(0),
            viewport: ReviewViewport::Undrawn,
        }
    }

    fn page_lines(&self) -> usize {
        match self.viewport {
            ReviewViewport::Undrawn => 1,
            ReviewViewport::Drawn { page_lines, .. } => page_lines.get(),
        }
    }

    fn half_page_lines(&self) -> usize {
        self.page_lines().div_ceil(2)
    }

    fn scrollable(&self) -> bool {
        matches!(
            self.viewport,
            ReviewViewport::Drawn { scroll_max, .. } if scroll_max > 0
        )
    }

    fn scroll_up(&mut self, lines: usize) {
        self.scroll = match (self.viewport, self.scroll) {
            (ReviewViewport::Undrawn, ReviewScroll::FromTop(offset)) => {
                ReviewScroll::FromTop(offset.saturating_sub(lines))
            }
            (ReviewViewport::Undrawn, ReviewScroll::FromBottom(up)) => {
                ReviewScroll::FromBottom(up.saturating_add(lines))
            }
            (ReviewViewport::Drawn { scroll_max, .. }, scroll) => {
                let current = match scroll {
                    ReviewScroll::FromTop(offset) => offset.min(scroll_max),
                    ReviewScroll::FromBottom(up) => scroll_max.saturating_sub(up),
                };
                ReviewScroll::FromTop(current.saturating_sub(lines))
            }
        };
    }

    fn scroll_down(&mut self, lines: usize) {
        self.scroll = match (self.viewport, self.scroll) {
            (ReviewViewport::Undrawn, ReviewScroll::FromTop(offset)) => {
                ReviewScroll::FromTop(offset.saturating_add(lines))
            }
            (ReviewViewport::Undrawn, ReviewScroll::FromBottom(up)) => {
                ReviewScroll::FromBottom(up.saturating_sub(lines))
            }
            (ReviewViewport::Drawn { scroll_max, .. }, scroll) => {
                let current = match scroll {
                    ReviewScroll::FromTop(offset) => offset.min(scroll_max),
                    ReviewScroll::FromBottom(up) => scroll_max.saturating_sub(up),
                };
                ReviewScroll::FromTop(current.saturating_add(lines).min(scroll_max))
            }
        };
    }

    fn clamp_for_draw(&mut self, body_len: usize, body_room: usize) -> (usize, usize) {
        let page_lines = NonZeroUsize::new(body_room).unwrap_or(NonZeroUsize::MIN);
        let scroll_max = body_len.saturating_sub(body_room);
        self.viewport = ReviewViewport::Drawn {
            scroll_max,
            page_lines,
        };
        let start = match self.scroll {
            ReviewScroll::FromTop(offset) => {
                let clamped = offset.min(scroll_max);
                self.scroll = ReviewScroll::FromTop(clamped);
                clamped
            }
            ReviewScroll::FromBottom(up) => scroll_max.saturating_sub(up),
        };
        let end = start.saturating_add(body_room).min(body_len);
        (start, end)
    }
}

#[derive(Debug)]
enum FoundStep {
    Picking,
    Typing {
        error: Option<String>,
        confirm_discard: bool,
    },
    Writing {
        attempt: DraftId,
        words: Said,
    },
    Review(ReviewState),
}

impl FoundStep {
    const fn typing(error: Option<String>) -> FoundStep {
        FoundStep::Typing {
            error,
            confirm_discard: false,
        }
    }
}

#[derive(Debug)]
struct Found {
    remotes: Remotes,
    gh_user: Option<GitHubOwner>,
    drafts: Option<DraftId>,
    step: FoundStep,
}

#[derive(Debug)]
struct FollowUpModal {
    target_repo: OnGitHub,
    gh_user: Option<GitHubOwner>,
    followup: FollowUpTarget,
    review: ReviewState,
}

#[derive(Debug)]
enum Stage {
    Listing { prefer: Option<OnGitHub> },
    Nowhere(String),
    Found(Box<Found>),
    FollowUp(Box<FollowUpModal>),
}

#[derive(Debug)]
pub struct Issue {
    number: IssueId,
    repository: Repository,
    harness: Harness,
    typed: Field<String>,
    kept: Option<IssueId>,
    stage: Stage,
}

impl Issue {
    pub fn new(number: IssueId, repository: Repository, harness: Harness, kept: &Kept) -> Self {
        let (kept, prefer, typed) = match kept.oldest(&repository) {
            Some((number, to, words)) => (Some(number), Some(to), words),
            None => (None, None, String::new()),
        };
        Issue {
            number,
            repository,
            harness,
            typed: Field::new(typed),
            kept,
            stage: Stage::Listing { prefer },
        }
    }

    #[must_use]
    pub fn for_followup(
        number: IssueId,
        repository: Repository,
        harness: Harness,
        target_repo: OnGitHub,
        draft: DraftIssue,
        followup: FollowUpTarget,
    ) -> Self {
        let words = Said::new(draft.title().to_owned()).expect("DraftIssue title is non-empty");
        Issue {
            number,
            repository,
            harness,
            typed: Field::default(),
            kept: None,
            stage: Stage::FollowUp(Box::new(FollowUpModal {
                target_repo,
                gh_user: None,
                followup,
                review: ReviewState::new(draft, words),
            })),
        }
    }

    #[must_use]
    pub fn number(&self) -> IssueId {
        self.number
    }

    #[cfg(test)]
    #[must_use]
    pub fn turning(&self) -> bool {
        match &self.stage {
            Stage::Listing { .. } => true,
            Stage::Found(found) => matches!(found.step, FoundStep::Writing { .. }),
            Stage::Nowhere(_) | Stage::FollowUp(_) => false,
        }
    }

    #[must_use]
    pub fn writing_attempt(&self) -> Option<DraftId> {
        match &self.stage {
            Stage::Found(found) => match found.step {
                FoundStep::Writing { attempt, .. } => Some(attempt),
                FoundStep::Picking | FoundStep::Typing { .. } | FoundStep::Review(_) => None,
            },
            Stage::Listing { .. } | Stage::Nowhere(_) | Stage::FollowUp(_) => None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn writing(&self) -> bool {
        self.writing_attempt().is_some()
    }

    #[must_use]
    pub fn accepts_dictation(&self) -> bool {
        match &self.stage {
            Stage::Listing { .. } => true,
            Stage::Found(found) => {
                matches!(found.step, FoundStep::Picking | FoundStep::Typing { .. })
            }
            Stage::Nowhere(_) | Stage::FollowUp(_) => false,
        }
    }

    pub fn listed(&mut self, remotes: Result<ListedRemotes, String>) {
        match &mut self.stage {
            Stage::FollowUp(modal) => {
                if let Ok(ListedRemotes::Found { gh_user, .. }) = remotes {
                    modal.gh_user = gh_user;
                }
            }
            Stage::Listing { prefer } => {
                let prefer = prefer.take();
                self.stage = match remotes {
                    Err(why) => Stage::Nowhere(why),
                    Ok(ListedRemotes::None) => {
                        Stage::Nowhere(format!("{} has no remote on GitHub.", self.repository.name))
                    }
                    Ok(ListedRemotes::Found { remotes, gh_user }) => {
                        let remotes = Remotes::new(remotes, prefer.as_ref());
                        let step = if remotes.multiple() {
                            FoundStep::Picking
                        } else {
                            FoundStep::typing(None)
                        };
                        Stage::Found(Box::new(Found {
                            remotes,
                            gh_user,
                            drafts: None,
                            step,
                        }))
                    }
                };
            }
            Stage::Nowhere(_) | Stage::Found(_) => {}
        }
    }

    pub fn drafted(&mut self, attempt: DraftId, drafted: Result<DraftIssue, String>) -> bool {
        let Stage::Found(found) = &mut self.stage else {
            return false;
        };
        let step = &mut found.step;
        let matches = matches!(
            step,
            FoundStep::Writing { attempt: current, .. } if *current == attempt
        );
        if !matches {
            return false;
        }
        let FoundStep::Writing { words, .. } = std::mem::replace(step, FoundStep::typing(None))
        else {
            return false;
        };
        *step = match drafted {
            Ok(draft) => FoundStep::Review(ReviewState::new(draft, words)),
            Err(why) => FoundStep::typing(Some(why)),
        };
        true
    }

    fn picked(&self) -> Option<&OnGitHub> {
        match &self.stage {
            Stage::Found(found) => match found.step {
                FoundStep::Typing { .. } | FoundStep::Writing { .. } | FoundStep::Review(_) => {
                    Some(found.remotes.selected())
                }
                FoundStep::Picking => None,
            },
            Stage::FollowUp(modal) => Some(&modal.target_repo),
            Stage::Listing { .. } | Stage::Nowhere(_) => None,
        }
    }

    #[must_use]
    pub fn ready(&self) -> bool {
        matches!(&self.stage, Stage::Found(found) if matches!(found.step, FoundStep::Typing { .. }))
            && !self.typed.as_str().trim().is_empty()
    }

    pub fn close(self, kept: &mut Kept) {
        let Some(number) = self.kept else {
            return;
        };
        match Said::new(self.typed.as_str().trim().to_owned()) {
            Some(words) => {
                if let Some((_, _, saved)) = kept.0.get_mut(&number) {
                    *saved = words;
                }
            }
            None => {
                kept.0.remove(&number);
            }
        }
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Keyed {
        let bare = key.modifiers.is_empty();
        let shift_or_bare = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let control = key.modifiers == KeyModifiers::CONTROL;
        let pane_key = PaneKey::of(key, shortcuts);
        if key.code == KeyCode::Char('c') && control {
            return Keyed::Close;
        }
        match &mut self.stage {
            Stage::Listing { .. } | Stage::Nowhere(_) => {
                if pane_key == PaneKey::Bare(KeyCode::Esc) {
                    return Keyed::Close;
                }
                Keyed::Nothing
            }
            Stage::Found(found) => {
                let Found { remotes, step, .. } = found.as_mut();
                match step {
                    FoundStep::Picking => {
                        if pane_key == PaneKey::Bare(KeyCode::Esc) {
                            return Keyed::Close;
                        }
                        let mut picked = false;
                        match pane_key {
                            PaneKey::Bare(KeyCode::Up)
                            | PaneKey::Shortcut('k')
                            | PaneKey::Ctrl('p') => remotes.step_up(),
                            PaneKey::Bare(KeyCode::Down)
                            | PaneKey::Shortcut('j')
                            | PaneKey::Ctrl('n') => {
                                remotes.step_down();
                            }
                            PaneKey::Bare(KeyCode::Enter) => picked = true,
                            PaneKey::Shortcut(digit @ '1'..='9') => {
                                let number = digit
                                    .to_digit(10)
                                    .and_then(|digit| usize::try_from(digit).ok());
                                if let Some(number) = number {
                                    picked = remotes.select_number(number);
                                }
                            }
                            _ => {}
                        }
                        if picked {
                            *step = FoundStep::typing(None);
                        }
                        Keyed::Nothing
                    }
                    FoundStep::Typing {
                        error,
                        confirm_discard,
                    } => {
                        if key.code == KeyCode::Esc && shift_or_bare {
                            if key.kind == KeyEventKind::Repeat {
                                return Keyed::Nothing;
                            }
                            if self.typed.is_empty() || *confirm_discard {
                                return Keyed::Close;
                            }
                            *confirm_discard = true;
                            return Keyed::Nothing;
                        }
                        *confirm_discard = false;
                        let ready = !self.typed.as_str().trim().is_empty();
                        match key.code {
                            KeyCode::Enter if shift_or_bare && ready => return Keyed::Draft,
                            KeyCode::Tab if shift_or_bare && remotes.multiple() => {
                                *step = FoundStep::Picking;
                            }
                            KeyCode::Backspace if shift_or_bare => {
                                *error = None;
                                self.typed.backspace();
                            }
                            KeyCode::Delete if bare => {
                                *error = None;
                                self.typed.delete();
                            }
                            KeyCode::Left if bare => self.typed.move_left(),
                            KeyCode::Right if bare => self.typed.move_right(),
                            KeyCode::Home if bare => self.typed.move_home(),
                            KeyCode::End if bare => self.typed.move_end(),
                            KeyCode::Char('a') if control => self.typed.move_home(),
                            KeyCode::Char('e') if control => self.typed.move_end(),
                            KeyCode::Char('u') if control => {
                                *error = None;
                                self.typed.delete_to_line_start();
                            }
                            KeyCode::Char('w') if control => {
                                *error = None;
                                self.typed.delete_prev_word();
                            }
                            KeyCode::Char(c) if shift_or_bare && !c.is_control() => {
                                *error = None;
                                self.typed.insert_char(c);
                            }
                            _ => {}
                        }
                        Keyed::Nothing
                    }
                    FoundStep::Writing { attempt, .. } => {
                        if key.code == KeyCode::Esc && shift_or_bare {
                            let cancelled = *attempt;
                            *step = FoundStep::typing(None);
                            return Keyed::CancelDraft(cancelled);
                        }
                        Keyed::Nothing
                    }
                    FoundStep::Review(review) => {
                        if pane_key == PaneKey::Bare(KeyCode::Esc) {
                            *step = FoundStep::typing(None);
                            return Keyed::Nothing;
                        }
                        if pane_key == PaneKey::Bare(KeyCode::Enter) {
                            return Keyed::File;
                        }
                        handle_review_scroll_key(review, pane_key);
                        Keyed::Nothing
                    }
                }
            }
            Stage::FollowUp(modal) => {
                if pane_key == PaneKey::Bare(KeyCode::Esc) {
                    return Keyed::Close;
                }
                if pane_key == PaneKey::Bare(KeyCode::Enter) {
                    return Keyed::File;
                }
                handle_review_scroll_key(&mut modal.review, pane_key);
                Keyed::Nothing
            }
        }
    }

    pub fn scroll(&mut self, delta: isize) {
        let review = match &mut self.stage {
            Stage::Found(found) => match &mut found.step {
                FoundStep::Review(review) => review,
                FoundStep::Picking | FoundStep::Typing { .. } | FoundStep::Writing { .. } => {
                    return;
                }
            },
            Stage::FollowUp(modal) => &mut modal.review,
            Stage::Listing { .. } | Stage::Nowhere(_) => return,
        };
        let lines = delta.unsigned_abs();
        if delta < 0 {
            review.scroll_up(lines);
        } else {
            review.scroll_down(lines);
        }
    }

    pub fn paste(&mut self, text: &str) {
        match &mut self.stage {
            Stage::Listing { .. } => {}
            Stage::Found(found) => match &mut found.step {
                FoundStep::Picking => {}
                step @ FoundStep::Typing { .. } => *step = FoundStep::typing(None),
                FoundStep::Writing { .. } | FoundStep::Review(_) => return,
            },
            Stage::Nowhere(_) | Stage::FollowUp(_) => return,
        }
        self.typed.insert_str(&plain(text));
    }

    pub fn dictated(&mut self, text: &str) {
        if !self.accepts_dictation() {
            return;
        }
        if let Stage::Found(found) = &mut self.stage
            && let step @ FoundStep::Typing { .. } = &mut found.step
        {
            *step = FoundStep::typing(None);
        }
        self.typed.insert_dictated(&plain(text));
    }

    pub fn start_draft(&mut self) -> Option<Drafting> {
        let Stage::Found(found) = &mut self.stage else {
            return None;
        };
        let Found {
            remotes,
            drafts,
            step: step @ FoundStep::Typing { .. },
            ..
        } = found.as_mut()
        else {
            return None;
        };
        let words = Said::new(self.typed.as_str().trim().to_owned())?;
        let filing = Filing::new(
            self.repository.dir.clone(),
            remotes.selected().clone(),
            words.as_str(),
        )
        .ok()?
        .run_in(self.harness);
        let attempt = DraftId::next(*drafts);
        *drafts = Some(attempt);
        *step = FoundStep::Writing { attempt, words };
        Some(Drafting {
            number: self.number,
            attempt,
            on: self.repository.on.clone(),
            filing,
        })
    }

    pub fn prepare(self, kept: &mut Kept) -> Result<Prepared, Self> {
        match self.stage {
            Stage::FollowUp(modal) => {
                let FollowUpModal {
                    target_repo,
                    followup,
                    review,
                    ..
                } = *modal;
                assert!(self.kept.is_none());
                let creation =
                    Creation::new(self.repository.dir.clone(), target_repo, review.draft);
                Ok(Prepared {
                    number: self.number,
                    repository: self.repository,
                    creation,
                    words: review.words,
                    followup: Some(followup),
                })
            }
            Stage::Found(found) => {
                let Found {
                    remotes,
                    gh_user,
                    drafts,
                    step,
                } = *found;
                let FoundStep::Review(review) = step else {
                    return Err(Issue {
                        stage: Stage::Found(Box::new(Found {
                            remotes,
                            gh_user,
                            drafts,
                            step,
                        })),
                        ..self
                    });
                };
                let to = remotes.selected().clone();
                let creation = Creation::new(self.repository.dir.clone(), to, review.draft);
                if let Some(number) = self.kept {
                    kept.0.remove(&number);
                }
                Ok(Prepared {
                    number: self.number,
                    repository: self.repository,
                    creation,
                    words: review.words,
                    followup: None,
                })
            }
            Stage::Listing { .. } | Stage::Nowhere(_) => Err(self),
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        over: Rect,
        wall: SystemTime,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        let Some((inner, room)) = brief::room(over) else {
            return (cadence, None);
        };
        let dim = Style::new().add_modifier(Modifier::DIM);
        let accent_bold = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let footer_lines = 2;
        let content_room = room.saturating_sub(footer_lines);
        let mut lines = Vec::new();
        let mut spinner_visible = false;
        let mut text_cursor: Option<(usize, u16)> = None;
        let mut active_row: usize = 0;
        let (title, right) = match &self.stage {
            Stage::FollowUp(modal) => (
                FOLLOWUP_TITLE,
                format!(
                    "{} · {}",
                    named_target(&self.repository.on, &modal.target_repo.to_string()),
                    modal.followup.finding_id.as_str()
                ),
            ),
            Stage::Listing { .. } | Stage::Nowhere(_) | Stage::Found(_) => {
                let right = match self.picked() {
                    Some(on) => named_target(&self.repository.on, &on.to_string()),
                    None => named_target(&self.repository.on, &self.repository.name),
                };
                (TITLE, right)
            }
        };
        let machine = &self.repository.on;
        let repository_name = &self.repository.name;
        let harness = self.harness;
        let typed = self.typed.as_str();
        let append_typed_dim = |body: &mut Vec<Line<'static>>| {
            if !typed.is_empty() {
                body.push(Line::default());
                body.extend(menu::wrap(&format!("{PROMPT}{typed}"), inner, dim));
            }
        };
        let keys: Vec<(Hint, &'static str)> = match &mut self.stage {
            Stage::Listing { .. } => {
                let header =
                    menu::wrap(&named_target(machine, repository_name), inner, accent_bold);
                let mut body = menu::waiting(LISTING, inner, dim, sidebar::frame(wall));
                let spinner = (!body.is_empty()).then_some(0);
                append_typed_dim(&mut body);
                let (drawn_header, drawn_body, drained) = fit_tail(header, body, content_room);
                spinner_visible =
                    inner > 0 && !drawn_body.is_empty() && spinner.is_some_and(|at| at >= drained);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                vec![(Hint::Esc, "Close")]
            }
            Stage::Nowhere(why) => {
                let header =
                    menu::wrap(&named_target(machine, repository_name), inner, accent_bold);
                let body = brief::paragraphs(why, inner, Style::new());
                let (drawn_header, drawn_body, _) = fit_tail(header, body, content_room);
                lines.extend(drawn_header);
                lines.extend(drawn_body);
                vec![(Hint::Esc, "Close")]
            }
            Stage::FollowUp(modal) => draw_review_confirmation(
                &mut lines,
                machine,
                modal.gh_user.as_ref(),
                &modal.target_repo,
                &mut modal.review,
                inner,
                content_room,
                dim,
                "Cancel",
            ),
            Stage::Found(found) => {
                let Found {
                    remotes,
                    gh_user,
                    step,
                    ..
                } = found.as_mut();
                match step {
                    FoundStep::Picking => {
                        let header = brief::paragraphs(WHICH, inner, dim);
                        let mut body = Vec::new();
                        let selected_index = remotes.selected_index();
                        let mut selected_body_row = 0usize;
                        let row_width = inner.saturating_sub(moonlight::SELECTION_GUTTER);
                        for (number, remote) in remotes.iter().enumerate() {
                            let row_state =
                                moonlight::SelectionState::focused_if(number == selected_index);
                            if number == selected_index {
                                selected_body_row = body.len();
                            }
                            let named = format!("{} {}  {}", number + 1, remote.on, remote.name);
                            let wrapped = menu::wrap(&named, row_width, Style::new());
                            body.extend(moonlight::selection_lines(
                                wrapped,
                                row_state,
                                row_state.box_ground(),
                            ));
                        }
                        append_typed_dim(&mut body);
                        let (drawn_header, drawn_body, drained) =
                            fit_tail(header, body, content_room);
                        active_row = drawn_header.len() + selected_body_row.saturating_sub(drained);
                        lines.extend(drawn_header);
                        lines.extend(drawn_body);
                        vec![
                            (Hint::Moves, "Move"),
                            (Hint::Enter, "Pick"),
                            (Hint::Esc, "Close"),
                        ]
                    }
                    FoundStep::Typing {
                        error,
                        confirm_discard,
                    } => {
                        let on = remotes.selected();
                        let multiple = remotes.multiple();
                        let header = target_header(machine, gh_user.as_ref(), on, inner);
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
                        let prompt_start = body.len();
                        let typing = format!("{PROMPT}{typed}");
                        body.extend(menu::wrap(&typing, inner, Style::new().fg(ACCENT)));
                        let caret = self.typed.caret(PROMPT, inner);
                        let caret_row = prompt_start + caret.row;
                        body.truncate(caret_row + content_room.saturating_sub(header.len()));
                        let (drawn_header, drawn_body, drained) =
                            fit_tail(header, body, content_room);
                        let cursor_row = drawn_header.len() + caret_row.saturating_sub(drained);
                        lines.extend(drawn_header);
                        lines.extend(drawn_body);
                        if !lines.is_empty() {
                            text_cursor = Some((cursor_row.min(lines.len() - 1), caret.column));
                        }
                        if *confirm_discard {
                            vec![(Hint::Esc, "Press again to discard")]
                        } else {
                            let mut keys =
                                vec![(Hint::Enter, "Draft"), (Hint::Alt('r'), "Dictate")];
                            if multiple {
                                keys.push((Hint::Tab, "Remote"));
                            }
                            keys.push((Hint::Esc, "Close"));
                            keys
                        }
                    }
                    FoundStep::Writing { .. } => {
                        let on = remotes.selected();
                        let header = target_header(machine, gh_user.as_ref(), on, inner);
                        let writing = format!(
                            "{} is writing the issue…",
                            headless::writer(harness, issues::MODEL),
                        );
                        let mut body = menu::waiting(&writing, inner, dim, sidebar::frame(wall));
                        let spinner = (!body.is_empty()).then_some(0);
                        append_typed_dim(&mut body);
                        let (drawn_header, drawn_body, drained) =
                            fit_tail(header, body, content_room);
                        spinner_visible = inner > 0
                            && !drawn_body.is_empty()
                            && spinner.is_some_and(|at| at >= drained);
                        lines.extend(drawn_header);
                        lines.extend(drawn_body);
                        vec![(Hint::Esc, "Back")]
                    }
                    FoundStep::Review(review) => draw_review_confirmation(
                        &mut lines,
                        machine,
                        gh_user.as_ref(),
                        remotes.selected(),
                        review,
                        inner,
                        content_room,
                        dim,
                        "Back",
                    ),
                }
            }
        };
        lines.push(Line::default());
        lines.push(menu::keys_line(inner, &keys));
        let box_area = brief::boxed(buffer, over, title, &right, &lines);
        if spinner_visible {
            cadence.spin();
        }
        let cursor = box_area.and_then(|area| {
            let content_area = crate::cursor::box_content(area);
            if let Some((row, col)) = text_cursor {
                crate::cursor::CursorPlacement::text_input_at(content_area, row, col)
            } else {
                crate::cursor::navigation_at(buffer, content_area, active_row)
            }
        });
        (cadence, cursor)
    }
}

fn handle_review_scroll_key(review: &mut ReviewState, pane_key: PaneKey) {
    let half_page = review.half_page_lines();
    let page = review.page_lines();
    match pane_key {
        PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') | PaneKey::Ctrl('p') => {
            review.scroll_up(1);
        }
        PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') | PaneKey::Ctrl('n') => {
            review.scroll_down(1);
        }
        PaneKey::Bare(KeyCode::PageUp) => review.scroll_up(page),
        PaneKey::Bare(KeyCode::PageDown) => review.scroll_down(page),
        PaneKey::Ctrl('u') => review.scroll_up(half_page),
        PaneKey::Ctrl('d') => review.scroll_down(half_page),
        PaneKey::Bare(KeyCode::Home) | PaneKey::Shortcut('g') => {
            review.scroll = ReviewScroll::FromTop(0);
        }
        PaneKey::Bare(KeyCode::End) | PaneKey::Shortcut('G') => {
            review.scroll = ReviewScroll::FromBottom(0);
        }
        _ => {}
    }
}

fn draw_review_confirmation(
    lines: &mut Vec<Line<'static>>,
    machine: &Machine,
    gh_user: Option<&GitHubOwner>,
    on: &OnGitHub,
    review: &mut ReviewState,
    inner: usize,
    content_room: usize,
    dim: Style,
    cancel_label: &'static str,
) -> Vec<(Hint, &'static str)> {
    let mut header = target_header(machine, gh_user, on, inner);
    header.push(Line::default());
    let title_style = Style::new().add_modifier(Modifier::BOLD);
    let mut body = brief::paragraphs(review.draft.title(), inner, title_style);
    if let Some(label) = review.draft.label() {
        body.extend(menu::wrap(&format!("label: {label}"), inner, dim));
    }
    if !review.draft.body().is_empty() {
        body.push(Line::default());
        body.extend(brief::paragraphs(review.draft.body(), inner, Style::new()));
    }
    let header_room = header.len().min(content_room);
    header.truncate(header_room);
    let body_room = content_room.saturating_sub(header.len());
    let (start, end) = review.clamp_for_draw(body.len(), body_room);
    let scrollable = review.scrollable();
    lines.extend(header);
    lines.extend(body.drain(start..end));
    let mut keys = vec![(Hint::Enter, "File")];
    if scrollable {
        keys.push((Hint::Moves, "Scroll"));
    }
    keys.push((Hint::Esc, cancel_label));
    keys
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
    assert!(header.len() <= room);
    assert!(header.len() + body.len() <= room);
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
        if remotes.is_empty() {
            ListedRemotes::None
        } else {
            ListedRemotes::Found {
                remotes: NonEmptyRemotes::try_new(remotes).unwrap(),
                gh_user: gh_user.map(owner),
            }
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
            assert_eq!(
                issue.key(
                    &key(KeyCode::Char(c)),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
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
        let top = lines.iter().position(|line| line.starts_with('╭')).unwrap();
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
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let buffer = draw_buffer(&mut issue, 60, 11);
        let lines = lines_of(&buffer);
        let top = lines.iter().position(|line| line.starts_with('╭')).unwrap();
        let target_row = u16::try_from(top + 1).unwrap();
        let warn_row = u16::try_from(top + 2).unwrap();
        assert_eq!(row_fg(&buffer, target_row, "cashubtc/lune"), ACCENT);
        assert!(
            lines[top + 2].contains("Warning: owned by cashubtc, not Me."),
            "{lines:?}"
        );
        assert_eq!(row_fg(&buffer, warn_row, "Warning:"), moonlight::YELLOW);

        assert_eq!(
            issue.key(&key(KeyCode::Tab), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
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
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        typed(&mut issue, "a red button x");
        assert_eq!(
            issue.key(
                &key(KeyCode::Backspace),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        issue.paste("that\n is\x1b[31m");
        issue.dictated("too red.");
        assert_eq!(issue.typed.as_str(), "a red button that is [31m too red.");
        let line_back = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            issue.key(&line_back, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        issue.dictated("A red button.");
        assert_eq!(
            issue.key(&key(KeyCode::Tab), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Draft
        );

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
            .position(|line| line.starts_with('╭'))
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

        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(issue.typed.as_str(), "A red button.");
        assert!(issue.ready());

        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Draft
        );
        let second = issue.start_draft().unwrap();
        assert!(!issue.drafted(drafting.attempt(), Ok(sample_draft())));
        assert!(issue.drafted(second.attempt(), Ok(sample_draft())));
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::File
        );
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
        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::CancelDraft(first.attempt())
        );
        assert!(!issue.writing());
        assert_eq!(issue.typed.as_str(), "keep these words");
        assert!(!issue.drafted(first.attempt(), Ok(sample_draft())));

        let second = issue.start_draft().unwrap();
        assert!(issue.drafted(second.attempt(), Err("claude failed: offline".to_owned())));
        assert!(!issue.writing());
        assert_eq!(issue.typed.as_str(), "keep these words");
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
        let top = first.iter().position(|line| line.starts_with('╭')).unwrap();
        assert!(first[top + 1].contains("org/lune"), "{first:?}");
        assert!(
            first[top + 2].contains("Warning: owned by org, not me."),
            "{first:?}"
        );
        assert!(first.iter().any(|line| line.contains("Long title")));
        assert!(first.iter().any(|line| line.contains("Scroll")));

        assert_eq!(
            issue.key(
                &key(KeyCode::Char('G')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let bottom = shown(&mut issue, 54, 10);
        let top = bottom
            .iter()
            .position(|line| line.starts_with('╭'))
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
                "╭─ File issue ──────────────────────────── lune ─╮",
                "│ Which repository on GitHub is it for?          │",
                "│▸  1 cashubtc/lune  upstream                    │",
                "│   2 me/lune  origin                            │",
                "│                                                │",
                "│ <↓↑> - Move, <ENTER> - Pick, <ESC> - Close     │",
                "╰────────────────────────────────────────────────╯",
            ]
        );
        typed(&mut issue, "kjjk");
        assert_eq!((issue.typed.as_str(), issue.picked()), ("", None));
        let down = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(
            issue.key(&down, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &key(KeyCode::Down),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(issue.picked(), Some(&github("me/lune")));
        typed(&mut issue, "red");
        let lines = shown(&mut issue, 64, 10);
        assert!(
            lines.iter().any(|line| line.contains("─ me/lune ─╮")),
            "{lines:?}"
        );
        let keys = "│ <ENTER> Draft  <Alt r> Dictate  <TAB> Remote  <ESC> Close│";
        assert!(lines.iter().any(|line| line.contains(keys)), "{lines:?}");
        assert_eq!(
            issue.key(&key(KeyCode::Tab), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(issue.picked(), None);
        assert!(!issue.ready());
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(&key(KeyCode::Tab), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        let up = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        assert_eq!(
            issue.key(&up, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        typed(&mut issue, "9");
        assert_eq!(issue.picked(), None);
        typed(&mut issue, "1");
        assert_eq!(issue.picked(), Some(&github("cashubtc/lune")));
        assert_eq!(issue.typed.as_str(), "red");
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Draft
        );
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
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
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
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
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
        assert!(issue.prepare(&mut Kept::default()).is_err());
        let mut unpicked = open(2, &repository(Machine::Local), &Kept::default(), fork());
        unpicked.paste("a red button");
        assert!(!unpicked.ready());
        assert!(unpicked.start_draft().is_none());
        assert!(unpicked.prepare(&mut Kept::default()).is_err());
    }

    fn typed_in(issue: &Issue) -> &str {
        issue.typed.as_str()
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
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            issue
        };

        let blank = picked(3, &here, &kept);
        kept.keep(
            IssueId::of(1),
            here.clone(),
            github("me/lune"),
            Said::new("first".to_owned()).unwrap(),
        );
        kept.keep(
            IssueId::of(2),
            here.clone(),
            github("cashubtc/lune"),
            Said::new("second".to_owned()).unwrap(),
        );
        assert!(blank.prepare(&mut kept).is_err());
        for other in [&elsewhere, &far] {
            assert_eq!(typed_in(&open(4, other, &kept, fork())), "");
        }
        let mut edited = open(5, &in_worktree(Machine::Local, "feat"), &kept, fork());
        assert_eq!(typed_in(&edited), "first");
        assert_eq!(
            edited.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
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
        assert!(restored.prepare(&mut kept).is_ok());
        let mut cleared = picked(9, &here, &kept);
        assert_eq!(typed_in(&cleared), "second");
        let line_back = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            cleared.key(&line_back, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        cleared.close(&mut kept);
        assert_eq!(typed_in(&open(10, &here, &kept, fork())), "");
    }

    #[test]
    fn review_scroll_before_first_draw_is_not_dropped() {
        let only = vec![remote("origin", "org/lune")];
        let mut issue = open(1, &repository(Machine::Local), &Kept::default(), only);
        typed(&mut issue, "scroll before draw");
        let attempt = issue.start_draft().unwrap().attempt();
        let long_body = (1..=20)
            .map(|i| format!("Body line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let draft = DraftIssue::new("Title", &long_body, None).unwrap();
        assert!(issue.drafted(attempt, Ok(draft)));

        assert_eq!(
            issue.key(
                &key(KeyCode::Char('G')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let bottom = shown(&mut issue, 54, 10);
        assert!(
            bottom.iter().any(|line| line.contains("Body line 20")),
            "pressing G before first draw should scroll to bottom: {bottom:?}"
        );

        let only = vec![remote("origin", "org/lune")];
        let mut up_from_bottom = open(2, &repository(Machine::Local), &Kept::default(), only);
        typed(&mut up_from_bottom, "scroll up from bottom before draw");
        let attempt = up_from_bottom.start_draft().unwrap().attempt();
        let draft = DraftIssue::new("Title", &long_body, None).unwrap();
        assert!(up_from_bottom.drafted(attempt, Ok(draft)));

        assert_eq!(
            up_from_bottom.key(
                &key(KeyCode::Char('G')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            up_from_bottom.key(
                &key(KeyCode::Char('k')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let near_bottom = shown(&mut up_from_bottom, 54, 10);
        assert!(
            near_bottom.iter().any(|line| line.contains("Body line 19"))
                && !near_bottom.iter().any(|line| line.contains("Body line 1 ")),
            "pressing G then k before first draw should stay near bottom, not jump to top: {near_bottom:?}"
        );

        let only = vec![remote("origin", "org/lune")];
        let mut writing = open(3, &repository(Machine::Local), &Kept::default(), only);
        typed(&mut writing, "in flight");
        let attempt = writing.start_draft().unwrap().attempt();
        let returned = writing
            .prepare(&mut Kept::default())
            .expect_err("prepare outside Review must return Err(self)");
        assert_eq!(returned.writing_attempt(), Some(attempt));
    }

    #[test]
    fn dictation_and_paste_survive_listing_to_picking_transition() {
        let mut issue = Issue::new(
            IssueId::of(1),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        assert!(issue.accepts_dictation());
        issue.listed(Ok(listed(fork(), None)));
        assert!(
            issue.accepts_dictation(),
            "Picking must accept dictation so words spoken while remotes load are not dropped"
        );
        issue.dictated("spoken while remotes loaded");
        assert!(
            !issue.ready(),
            "Picking is not ready to draft until a remote is chosen"
        );
        issue.paste("and pasted");
        let picking_lines = shown(&mut issue, 54, 10);
        assert!(
            picking_lines
                .iter()
                .any(|line| line.contains("spoken while remotes loaded")),
            "dictated words should remain visible while picking a remote: {picking_lines:?}"
        );

        assert_eq!(
            issue.key(
                &key(KeyCode::Char('1')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert!(issue.ready());
        let drafting = issue.start_draft().unwrap();
        assert_eq!(drafting.words(), "spoken while remotes loadedand pasted");
    }

    #[test]
    fn followup_issue_modal_opens_in_confirmation_cancels_on_esc_and_updates_owner_warning() {
        let draft = DraftIssue::new(
            "Add retry jitter",
            "Use bounded jitter.\n\n### Context\n- **Pull request**: https://github.com/cashubtc/lune/pull/42 (`1111111`)",
            None,
        )
        .unwrap();
        let target = FollowUpTarget {
            source: ReviewSource::Local(std::path::PathBuf::from(
                "/tmp/reviews/cashubtc/lune/42/1111111111111111111111111111111111111111",
            )),
            head_sha: GitOid::parse(&"1".repeat(40)).unwrap(),
            finding_id: FindingId::parse("f2").unwrap(),
        };
        let mut issue = Issue::for_followup(
            IssueId::of(7),
            repository(Machine::Local),
            Harness::ClaudeCode,
            github("cashubtc/lune"),
            draft.clone(),
            target.clone(),
        );
        assert!(!issue.turning());
        assert!(!issue.accepts_dictation());

        let initial = shown(&mut issue, 72, 14);
        let initial_text = initial.join("\n");
        assert!(
            initial_text.contains("File follow-up issue"),
            "{initial_text}"
        );
        assert!(initial_text.contains("cashubtc/lune"), "{initial_text}");
        assert!(initial_text.contains("Add retry jitter"), "{initial_text}");
        assert!(initial_text.contains("File"), "{initial_text}");
        assert!(initial_text.contains("Cancel"), "{initial_text}");
        assert!(!initial_text.contains("Warning:"), "{initial_text}");

        issue.listed(Ok(listed(fork(), Some("lorenzolfm"))));
        let warned = shown(&mut issue, 72, 14).join("\n");
        assert!(
            warned.contains("Warning: owned by cashubtc, not lorenzolfm."),
            "{warned}"
        );

        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
        let mut kept = Kept::default();
        issue.close(&mut kept);
        assert!(kept.0.is_empty());

        let mut confirm = Issue::for_followup(
            IssueId::of(8),
            repository(Machine::Local),
            Harness::ClaudeCode,
            github("cashubtc/lune"),
            draft.clone(),
            target.clone(),
        );
        assert_eq!(
            confirm.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::File
        );
        let prepared = confirm.prepare(&mut kept).unwrap();
        assert_eq!(prepared.followup(), Some(&target));
        assert_eq!(prepared.to(), &github("cashubtc/lune"));
        assert_eq!(prepared.draft(), &draft);
    }

    #[test]
    fn remote_picker_marks_selected_row_with_accent_glyph_selection_box_and_passes_contrast() {
        let mut issue = open(1, &repository(Machine::Local), &Kept::default(), fork());
        let buffer = draw_buffer(&mut issue, 50, 7);
        let lines = lines_of(&buffer);
        let top = lines.iter().position(|line| line.starts_with('╭')).unwrap();
        let active_y = u16::try_from(top + 2).unwrap();
        let inactive_y = u16::try_from(top + 3).unwrap();

        assert_eq!(buffer[(1, active_y)].symbol(), "▸");
        assert_eq!(buffer[(1, active_y)].fg, ACCENT);
        assert_eq!(buffer[(1, active_y)].bg, moonlight::SELECTION_BOX);
        assert_eq!(buffer[(4, active_y)].symbol(), "1");
        assert_eq!(buffer[(4, active_y)].bg, moonlight::SELECTION_BOX);

        assert_eq!(buffer[(1, inactive_y)].symbol(), " ");
        assert_eq!(buffer[(1, inactive_y)].bg, moonlight::LIFTED);
        assert_eq!(buffer[(4, inactive_y)].symbol(), "2");
        assert_eq!(buffer[(4, inactive_y)].bg, moonlight::LIFTED);

        moonlight::assert_buffer_contrast(&buffer, "issue remote picker");

        let mut colourless = buffer.clone();
        moonlight::Look::Colourless.recolour(&mut colourless);
        assert!(
            colourless[(1, active_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            colourless[(4, active_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            !colourless[(1, inactive_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            !colourless[(4, inactive_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn remote_picker_keeps_focus_glyph_only_on_first_line_of_wrapped_selected_remote() {
        let long_remotes = vec![
            remote(
                "upstream-mirror",
                "very-long-organization-name/very-long-repository-name",
            ),
            remote("origin", "me/lune"),
        ];
        let mut issue = open(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            long_remotes,
        );
        let buffer = draw_buffer(&mut issue, 44, 10);
        let lines = lines_of(&buffer);
        let first_y = u16::try_from(
            lines
                .iter()
                .position(|line| line.contains("▸  1 "))
                .expect("first wrapped line of active remote"),
        )
        .unwrap();
        let second_y = first_y + 1;
        let inactive_y = u16::try_from(
            lines
                .iter()
                .position(|line| line.contains("   2 me/lune"))
                .expect("inactive remote row"),
        )
        .unwrap();
        assert!(
            second_y < inactive_y,
            "selected remote should wrap: {lines:?}"
        );

        assert_eq!(buffer[(1, first_y)].symbol(), "▸");
        assert_eq!(buffer[(1, first_y)].fg, ACCENT);
        assert_eq!(buffer[(1, first_y)].bg, moonlight::SELECTION_BOX);

        assert_eq!(buffer[(1, second_y)].symbol(), " ");
        assert_eq!(buffer[(1, second_y)].bg, moonlight::SELECTION_BOX);
        assert_ne!(buffer[(4, second_y)].symbol(), " ");
        assert_eq!(buffer[(4, second_y)].bg, moonlight::SELECTION_BOX);

        assert_eq!(buffer[(1, inactive_y)].symbol(), " ");
        assert_eq!(buffer[(1, inactive_y)].bg, moonlight::LIFTED);

        moonlight::assert_buffer_contrast(&buffer, "issue remote picker wrapped");
    }

    #[test]
    fn cursor_editing_paste_dictation_and_wrapped_cursor_placement() {
        let mut issue = Issue::new(
            IssueId::of(1),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        issue.listed(Ok(listed(fork(), None)));
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        typed(&mut issue, "café bug");

        let area = Rect::new(0, 0, 50, 14);
        let cursor_at = |issue: &mut Issue| {
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = issue.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
            cursor.expect("typing reports hardware cursor")
        };
        let end_cursor = cursor_at(&mut issue);

        assert_eq!(
            issue.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let left_cursor = cursor_at(&mut issue);
        assert_eq!(left_cursor.position.y, end_cursor.position.y);
        assert_eq!(left_cursor.position.x, end_cursor.position.x - 3);

        issue.paste("red");
        assert_eq!(
            issue.key(
                &key(KeyCode::Char(' ')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(issue.typed.as_str(), "café red bug");

        assert_eq!(
            issue.key(
                &key(KeyCode::Home),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let home_cursor = cursor_at(&mut issue);
        assert_eq!(home_cursor.position.y, end_cursor.position.y);
        assert_eq!(home_cursor.position.x, end_cursor.position.x - 8);

        issue.dictated("fix");
        assert_eq!(issue.typed.as_str(), "fix café red bug");

        assert_eq!(
            issue.key(&key(KeyCode::End), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(issue.typed.as_str(), "fix café red ");
        assert_eq!(
            issue.key(
                &KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &key(KeyCode::Delete),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(issue.typed.as_str(), "ix café red ");
        assert_eq!(
            issue.key(
                &KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(issue.typed.as_str(), "");
    }

    #[test]
    fn the_cursor_stays_on_its_character_where_the_prompt_overflows() {
        let mut issue = open(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            fork()[..1].to_vec(),
        );
        let words: Vec<String> = (0..160).map(|at| format!("w{at}")).collect();
        let text = words.join(" ");
        issue.paste(&text);
        let area = Rect::new(0, 0, 40, 12);
        for (at, expected) in text.char_indices().rev() {
            assert_eq!(
                issue.key(
                    &key(KeyCode::Left),
                    luned::keys::SingleKeyShortcuts::Enabled
                ),
                Keyed::Nothing
            );
            let mut buffer = Buffer::empty(area);
            let (_, cursor) = issue.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
            let cursor = cursor.expect("typing reports hardware cursor");
            if expected != ' ' {
                assert_eq!(
                    buffer[cursor.position].symbol(),
                    expected.to_string(),
                    "at {at}"
                );
            }
        }
    }

    #[test]
    fn a_held_esc_asks_before_it_discards_and_shift_esc_does_as_esc() {
        let held = KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
        let mut issue = open(
            1,
            &repository(Machine::Local),
            &Kept::default(),
            fork()[..1].to_vec(),
        );
        typed(&mut issue, "draft");
        assert_eq!(
            issue.key(&held, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(&held, luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(
                &KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn esc_discard_guard_requires_second_esc_for_non_empty_draft() {
        let mut empty = Issue::new(
            IssueId::of(1),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        empty.listed(Ok(listed(fork(), None)));
        assert_eq!(
            empty.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            empty.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );

        let mut issue = Issue::new(
            IssueId::of(2),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        issue.listed(Ok(listed(fork(), None)));
        assert_eq!(
            issue.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        typed(&mut issue, "draft");
        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        let armed = shown(&mut issue, 50, 12);
        assert!(
            armed
                .iter()
                .any(|line| line.contains("Press again to discard")),
            "footer hint should ask for second Esc: {armed:#?}"
        );

        assert_eq!(
            issue.key(
                &key(KeyCode::Left),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let disarmed = shown(&mut issue, 50, 12);
        assert!(
            !disarmed
                .iter()
                .any(|line| line.contains("Press again to discard")),
            "another key disarms confirmation: {disarmed:#?}"
        );

        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            issue.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );

        let mut ctrl_c = Issue::new(
            IssueId::of(3),
            repository(Machine::Local),
            Harness::ClaudeCode,
            &Kept::default(),
        );
        ctrl_c.listed(Ok(listed(fork(), None)));
        assert_eq!(
            ctrl_c.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        typed(&mut ctrl_c, "draft");
        assert_eq!(
            ctrl_c.key(
                &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn issue_respects_single_key_shortcuts_modes_and_preserves_typing() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let mut issue = open(12, &repository(Machine::Local), &Kept::default(), fork());
        for ch in ['j', 'k', '1', '2'] {
            assert_eq!(issue.key(&key(KeyCode::Char(ch)), Disabled), Keyed::Nothing);
        }
        assert_eq!(issue.picked(), None);
        assert_eq!(issue.key(&key(KeyCode::Char('1')), Alt), Keyed::Nothing);
        assert_eq!(issue.picked(), None);
        assert_eq!(
            issue.key(&KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT), Alt,),
            Keyed::Nothing
        );
        assert_eq!(issue.picked(), Some(&github("me/lune")));

        for mode in [Enabled, Alt, Disabled] {
            assert_eq!(issue.key(&key(KeyCode::Char('j')), mode), Keyed::Nothing);
        }
        assert_eq!(issue.typed.as_str(), "jjj");

        let long_body = (1..=20)
            .map(|i| format!("Body line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let target = FollowUpTarget {
            source: ReviewSource::Local(std::path::PathBuf::from(
                "/tmp/reviews/cashubtc/lune/42/1111111111111111111111111111111111111111",
            )),
            head_sha: GitOid::parse(&"1".repeat(40)).unwrap(),
            finding_id: FindingId::parse("f1").unwrap(),
        };
        let draft = DraftIssue::new("Title", &long_body, None).unwrap();
        let mut followup = Issue::for_followup(
            IssueId::of(13),
            repository(Machine::Local),
            Harness::ClaudeCode,
            github("cashubtc/lune"),
            draft,
            target,
        );
        let initial = shown(&mut followup, 54, 10);
        assert_eq!(
            followup.key(
                &KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
                Disabled
            ),
            Keyed::Nothing
        );
        assert_eq!(shown(&mut followup, 54, 10), initial);
        assert_eq!(followup.key(&key(KeyCode::End), Disabled), Keyed::Nothing);
        let bottom = shown(&mut followup, 54, 10);
        assert!(
            bottom.iter().any(|line| line.contains("Body line 20")),
            "{bottom:?}"
        );
        assert_eq!(
            followup.key(&KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT), Alt),
            Keyed::Nothing
        );
        assert_eq!(shown(&mut followup, 54, 10), initial);
        assert_eq!(followup.key(&key(KeyCode::Enter), Disabled), Keyed::File);
    }
}

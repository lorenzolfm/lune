use std::num::NonZeroU64;
use std::path::Path;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_domain::reviews::CommentCounts;
use lune_protocol::copy::{CatalogEntry, ReviewPostState, format as copy_format};
use lune_protocol::github::GitHubPullPage;
use luned::keys::SingleKeyShortcuts;
use luned::review_post::{
    InspectedReviewPost, Inspection, PostOutcome, PostedReview, ReadyToPost, Submission, Unposted,
    short_sha,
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
use crate::menu::{self, Hint, PaneKey};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{self, ACCENT, ERROR};

const TITLE: &str = "Post review comments";

fn checking_copy() -> String {
    format!(
        "{}…",
        copy_format(CatalogEntry::ReviewPost(ReviewPostState::Checking)).summary()
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReviewPostId(NonZeroU64);

impl ReviewPostId {
    #[must_use]
    pub fn next(previous: Option<ReviewPostId>) -> ReviewPostId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("review post ids do not wrap"),
        };
        ReviewPostId(id)
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> ReviewPostId {
        ReviewPostId(NonZeroU64::new(number).expect("test review post id is non-zero"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Post(Submitting),
    Yank(String),
    Close,
}

#[derive(Debug)]
pub struct Inspecting {
    number: ReviewPostId,
    on: Machine,
    inspection: Inspection,
}

impl Inspecting {
    #[must_use]
    pub fn number(&self) -> ReviewPostId {
        self.number
    }

    #[must_use]
    pub fn into_failed(self, why: String) -> Event {
        Event::ReviewPostInspected {
            number: self.number,
            inspected: Err(why),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Submitting {
    number: ReviewPostId,
    on: Machine,
    submission: Submission,
}

impl Submitting {
    #[cfg(test)]
    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        self.submission.reviewed_head()
    }

    #[cfg(test)]
    #[must_use]
    pub const fn head_policy(&self) -> luned::review_post::PostHeadPolicy {
        self.submission.head_policy()
    }

    #[must_use]
    pub fn into_refused(self, why: String) -> Event {
        Event::ReviewPostSubmitted {
            number: self.number,
            page: self.submission.page().clone(),
            outcome: Err(Unposted::Refused(why)),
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
    let luned = luned.to_path_buf();
    Ok(Asking::on_slot_due(
        slot,
        events,
        move |inspected: Result<Result<InspectedReviewPost, String>, String>| {
            Event::ReviewPostInspected {
                number,
                inspected: inspected.and_then(|inspected| inspected),
            }
        },
        move |wanted, due| {
            let inspected = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut daemon) => {
                    let Some(inspected) = daemon.inspect_review_post(&inspection, wanted) else {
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

pub fn start(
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
    let luned = luned.to_path_buf();
    Ok(slot.run_due(
        events,
        move |outcome: Result<Result<PostOutcome, Unposted>, String>| {
            let outcome = outcome.unwrap_or_else(|why| Err(Unposted::InDoubt(why)));
            Event::ReviewPostSubmitted {
                number,
                page,
                outcome,
            }
        },
        move |due| {
            let outcome = match Luned::at(&luned, &on, reach::ANSWER) {
                Ok(mut daemon) => daemon.post_review_comments(&submission),
                Err(why) => Err(Unposted::Refused(why)),
            };
            due.pay(Ok(outcome));
        },
    ))
}

#[derive(Debug)]
enum Stage {
    Checking,
    Failed(String),
    NothingToPost {
        reviewed_head: GitOid,
        counts: CommentCounts,
        already_posted_replies: u32,
    },
    Confirm {
        ready: ReadyToPost,
        scroll: usize,
    },
    Posting {
        ready: ReadyToPost,
    },
    Posted {
        posted: PostedReview,
        yanked: bool,
    },
}

#[derive(Debug)]
pub struct ReviewPost {
    number: ReviewPostId,
    on: Machine,
    page: GitHubPullPage,
    dir: Dir,
    stage: Stage,
}

impl ReviewPost {
    #[must_use]
    pub fn new(
        number: ReviewPostId,
        on: Machine,
        page: GitHubPullPage,
        dir: Dir,
    ) -> (ReviewPost, Inspecting) {
        let inspecting = Inspecting {
            number,
            on: on.clone(),
            inspection: Inspection::new(page.clone(), Some(dir.clone())),
        };
        let modal = ReviewPost {
            number,
            on,
            page,
            dir,
            stage: Stage::Checking,
        };
        (modal, inspecting)
    }

    #[must_use]
    pub fn number(&self) -> ReviewPostId {
        self.number
    }

    #[must_use]
    pub fn checking(&self) -> bool {
        matches!(self.stage, Stage::Checking)
    }

    pub fn inspected(&mut self, inspected: Result<InspectedReviewPost, String>) -> bool {
        let Stage::Checking = self.stage else {
            return false;
        };
        self.stage = match inspected {
            Ok(InspectedReviewPost::NothingToPost {
                page,
                head,
                counts,
                already_posted_replies,
                ..
            }) => {
                assert_eq!(page, self.page);
                Stage::NothingToPost {
                    reviewed_head: head.reviewed_head().clone(),
                    counts,
                    already_posted_replies,
                }
            }
            Ok(InspectedReviewPost::Ready(ready)) => {
                assert_eq!(ready.page(), &self.page);
                Stage::Confirm { ready, scroll: 0 }
            }
            Err(why) => Stage::Failed(why),
        };
        true
    }

    fn begin_submit(&mut self) -> Option<Submitting> {
        let Stage::Confirm { ready, .. } = &self.stage else {
            return None;
        };
        let ready = ready.clone();
        let submission = ready.submission(Some(self.dir.clone()));
        self.stage = Stage::Posting { ready };
        Some(Submitting {
            number: self.number,
            on: self.on.clone(),
            submission,
        })
    }

    pub fn posted(&mut self, outcome: Result<PostOutcome, Unposted>) {
        let Stage::Posting { ready } = &self.stage else {
            return;
        };
        let ready = ready.clone();
        self.stage = match outcome {
            Ok(PostOutcome::Posted(posted)) => {
                assert_eq!(posted.page(), &self.page);
                Stage::Posted {
                    posted,
                    yanked: false,
                }
            }
            Ok(PostOutcome::HeadMoved(moved)) => {
                if ready.head_moved() {
                    Stage::Failed(
                        copy_format(CatalogEntry::ReviewPost(
                            ReviewPostState::HeadMovedAfterConfirm,
                        ))
                        .render(),
                    )
                } else {
                    match ready.with_moved_head(moved) {
                        Ok(updated) => Stage::Confirm {
                            ready: updated,
                            scroll: 0,
                        },
                        Err(why) => Stage::Failed(format!("Review may have been posted: {why}")),
                    }
                }
            }
            Ok(PostOutcome::Changed) => {
                let copy = copy_format(CatalogEntry::ReviewPost(ReviewPostState::ReviewChanged));
                Stage::Failed(format!(
                    "{}.\n{}\n\nEvery finding remains unposted.",
                    copy.summary(),
                    copy.hint()
                ))
            }
            Err(Unposted::Refused(why)) => {
                Stage::Failed(format!("{why}\n\nEvery finding remains unposted."))
            }
            Err(Unposted::InDoubt(why)) => {
                Stage::Failed(format!("Review may have been posted: {why}"))
            }
        };
    }

    pub fn mark_yanked(&mut self) {
        if let Stage::Posted { yanked, .. } = &mut self.stage {
            *yanked = true;
        }
    }

    pub fn scroll(&mut self, by: isize) {
        let Stage::Confirm { ready, scroll } = &mut self.stage else {
            return;
        };
        let count = ready.total_items();
        assert!(*scroll < count);
        let scroll_max = count - 1;
        *scroll = scroll.saturating_add_signed(by).min(scroll_max);
        assert!(*scroll < count);
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Keyed {
        let pane_key = PaneKey::of(key, shortcuts);
        if pane_key == PaneKey::Ctrl('c') {
            return Keyed::Close;
        }
        match &self.stage {
            Stage::Checking | Stage::Posting { .. } => {
                if pane_key == PaneKey::Bare(KeyCode::Esc) {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            }
            Stage::Failed(_) | Stage::NothingToPost { .. } => {
                if matches!(pane_key, PaneKey::Bare(KeyCode::Esc | KeyCode::Enter)) {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            }
            Stage::Confirm { .. } => match pane_key {
                PaneKey::Shortcut('y' | 'Y') | PaneKey::Ctrl('y')
                    if key.kind == KeyEventKind::Press =>
                {
                    self.begin_submit().map_or(Keyed::Nothing, Keyed::Post)
                }
                PaneKey::Shortcut('n' | 'N') | PaneKey::Bare(KeyCode::Esc)
                    if key.kind == KeyEventKind::Press =>
                {
                    Keyed::Close
                }
                PaneKey::Shortcut('j') | PaneKey::Bare(KeyCode::Down) => {
                    self.scroll(1);
                    Keyed::Nothing
                }
                PaneKey::Shortcut('k') | PaneKey::Bare(KeyCode::Up) => {
                    self.scroll(-1);
                    Keyed::Nothing
                }
                _ => Keyed::Nothing,
            },
            Stage::Posted { posted, .. } => match pane_key {
                PaneKey::Shortcut('y' | 'Y') | PaneKey::Ctrl('y') => {
                    Keyed::Yank(posted.review_url().url().to_owned())
                }
                PaneKey::Bare(KeyCode::Enter | KeyCode::Esc) => Keyed::Close,
                _ => Keyed::Nothing,
            },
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

        let (keys, spinner_visible): (Vec<(Hint, &'static str)>, bool) = match &self.stage {
            Stage::Checking => {
                let header = menu::wrap(&right, inner, accent_bold);
                let checking = checking_copy();
                let body = menu::waiting(&checking, inner, dim, sidebar::frame(wall));
                let visible =
                    is_spinner_visible(inner, &body, content_room.saturating_sub(header.len()));
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Cancel")], visible)
            }
            Stage::Failed(why) => {
                let header = menu::wrap(&right, inner, accent_bold);
                let body = brief::paragraphs(why, inner, Style::new().fg(ERROR));
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Close")], false)
            }
            Stage::NothingToPost {
                reviewed_head,
                counts,
                already_posted_replies,
            } => {
                let header = menu::wrap(
                    &format!("{right}  ({})", short_sha(reviewed_head)),
                    inner,
                    accent_bold,
                );
                let total_already = counts
                    .already_posted
                    .saturating_add(*already_posted_replies);
                let message = if total_already > 0 {
                    format!(
                        "All {total_already} comment/reply item(s) on {target} are already posted."
                    )
                } else if counts.skipped > 0 {
                    format!(
                        "No unposted comment findings to post for {target} ({} skipped).",
                        counts.skipped
                    )
                } else {
                    format!("No unposted comments or replies to post for {target}.")
                };
                let mut body = Vec::new();
                body.push(Line::default());
                body.extend(brief::paragraphs(&message, inner, Style::new()));
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Close")], false)
            }
            Stage::Confirm { ready, scroll } => {
                let count = ready.total_items();
                assert!(*scroll < count);
                let phrase = items_phrase(ready.candidates().len(), ready.replies().len());
                let mut header = menu::wrap(
                    &format!(
                        "Post {phrase} on {right}  ({})",
                        short_sha(ready.reviewed_head())
                    ),
                    inner,
                    accent_bold,
                );
                if ready.head_moved() {
                    header.extend(brief::paragraphs(
                        &format!(
                            "Warning: PR head moved since review (reviewed {}, now {}). \
                             Posting on {} will show comments as outdated on GitHub.",
                            short_sha(ready.reviewed_head()),
                            short_sha(ready.live_head()),
                            short_sha(ready.reviewed_head()),
                        ),
                        inner,
                        warn_style.add_modifier(Modifier::BOLD),
                    ));
                }
                let body_room = content_room.saturating_sub(header.len());
                let mut body = Vec::new();
                let counts = ready.counts();
                let already = counts
                    .already_posted
                    .saturating_add(ready.already_posted_replies());
                if already > 0 || counts.skipped > 0 {
                    let mut parts = Vec::new();
                    if already > 0 {
                        parts.push(format!("{already} already posted"));
                    }
                    if counts.skipped > 0 {
                        parts.push(format!("{} skipped", counts.skipped));
                    }
                    body.extend(menu::wrap(&parts.join(" · "), inner, dim));
                }
                body.push(Line::default());
                let mut entries: Vec<String> = Vec::with_capacity(count);
                for candidate in ready.candidates() {
                    let location = match candidate.start_line() {
                        Some(start) => format!("{}:{start}-{}", candidate.path(), candidate.line()),
                        None => format!("{}:{}", candidate.path(), candidate.line()),
                    };
                    entries.push(format!(
                        "{}. {location} [{}] — {}",
                        entries.len() + 1,
                        candidate.side(),
                        candidate.summary()
                    ));
                }
                for reply in ready.replies() {
                    let location = match (reply.path(), reply.line()) {
                        (Some(path), Some(line)) => format!("{path}:{line}"),
                        (Some(path), None) => path.to_string(),
                        (None, _) => format!("comment #{}", reply.comment_id()),
                    };
                    entries.push(format!(
                        "{}. reply {location} — {}",
                        entries.len() + 1,
                        reply.body()
                    ));
                }
                for entry in entries.iter().skip(*scroll) {
                    if body.len() >= body_room {
                        break;
                    }
                    body.extend(brief::paragraphs(entry, inner, Style::new()));
                }
                append_fitted(&mut lines, header, body, content_room);
                let confirm_label = if ready.head_moved() {
                    "Post outdated"
                } else {
                    "Post"
                };
                (
                    vec![
                        (
                            menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y')),
                            confirm_label,
                        ),
                        (Hint::Esc, "Cancel"),
                    ],
                    false,
                )
            }
            Stage::Posting { ready } => {
                let phrase = items_phrase(ready.candidates().len(), ready.replies().len());
                let header = menu::wrap(
                    &format!("{right}  ({})", short_sha(ready.reviewed_head())),
                    inner,
                    accent_bold,
                );
                let message = format!("Posting {phrase} on {target}…");
                let body = menu::waiting(&message, inner, dim, sidebar::frame(wall));
                let visible =
                    is_spinner_visible(inner, &body, content_room.saturating_sub(header.len()));
                append_fitted(&mut lines, header, body, content_room);
                (vec![(Hint::Esc, "Close")], visible)
            }
            Stage::Posted { posted, yanked } => {
                let phrase = items_phrase(
                    usize::try_from(posted.comments_count()).unwrap_or(0),
                    usize::try_from(posted.replies_count()).unwrap_or(0),
                );
                let header = menu::wrap(
                    &format!("Posted {phrase} on {target}"),
                    inner,
                    ok_style.add_modifier(Modifier::BOLD),
                );
                let mut body = Vec::new();
                body.push(Line::default());
                body.extend(menu::wrap(
                    posted.review_url().url(),
                    inner,
                    Style::new().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
                ));
                if let Some(warning) = posted.save_warning() {
                    body.push(Line::default());
                    body.extend(brief::paragraphs(warning.as_str(), inner, warn_style));
                }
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
            crate::cursor::navigation_on_row(buffer, content_area, content_area.y)
        });
        (cadence, cursor)
    }
}

fn items_phrase(comments: usize, replies: usize) -> String {
    match (comments, replies) {
        (0, r) => format!("{r} {}", if r == 1 { "reply" } else { "replies" }),
        (c, 0) => format!("{c} {}", if c == 1 { "comment" } else { "comments" }),
        (c, r) => format!(
            "{c} {} and {r} {}",
            if c == 1 { "comment" } else { "comments" },
            if r == 1 { "reply" } else { "replies" }
        ),
    }
}

fn is_spinner_visible(inner: usize, body: &[Line<'static>], remaining_room: usize) -> bool {
    inner > 0 && !body.is_empty() && remaining_room > 0
}

fn append_fitted(
    lines: &mut Vec<Line<'static>>,
    header: Vec<Line<'static>>,
    body: Vec<Line<'static>>,
    room: usize,
) {
    let header_len = header.len().min(room);
    lines.extend(header.into_iter().take(header_len));
    let remaining = room.saturating_sub(header_len);
    lines.extend(body.into_iter().take(remaining));
}

fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[must_use]
pub fn on_quit(page: &GitHubPullPage, outcome: &Result<PostOutcome, Unposted>) -> String {
    let target = format!("{}{}", page.repository(), page.number());
    match outcome {
        Ok(PostOutcome::Posted(posted)) => {
            let count = posted.posted_count().get();
            let noun = if count == 1 { "comment" } else { "comments" };
            let url = posted.review_url().url();
            match posted.save_warning() {
                Some(warning) => format!(
                    "lune: posted {count} {noun} on {target}: {url}\nlune: warning: {}",
                    plain(warning.as_str())
                ),
                None => format!("lune: posted {count} {noun} on {target}: {url}"),
            }
        }
        Ok(PostOutcome::HeadMoved(moved)) => format!(
            "lune: post comments on {target} stopped: PR head moved ({} -> {}); nothing posted",
            short_sha(moved.reviewed()),
            short_sha(moved.live()),
        ),
        Ok(PostOutcome::Changed) => format!(
            "lune: post comments on {target} stopped: {}",
            copy_format(CatalogEntry::ReviewPost(ReviewPostState::ReviewChanged)).render()
        ),
        Err(Unposted::Refused(why)) => format!(
            "lune: post comments on {target} refused: {} (every finding remains unposted)",
            plain(why)
        ),
        Err(Unposted::InDoubt(why)) => format!(
            "lune: post comments on {target} may have succeeded: {}",
            plain(why)
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use lune_domain::reviews::{
        DiffSide, FindingBody, FindingId, FindingSummary, LineSpan, ReportDigest, ReviewPath,
    };
    use luned::review_post::{
        HeadState, MovedHead, PostCandidate, PostCandidates, PostHeadPolicy, PostedCount,
        ReviewLink, SaveWarning,
    };

    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn page() -> GitHubPullPage {
        GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap()
    }

    fn dir() -> Dir {
        Dir::parse("/w/widget/pr-42").unwrap()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
    }

    fn rendered(modal: &ReviewPost) -> String {
        let area = Rect::new(0, 0, 100, 24);
        let mut buffer = Buffer::empty(area);
        let _ = modal.draw(
            &mut buffer,
            area,
            SystemTime::UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let mut text = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    fn inspected(reviewed: &str, live: &str, count: usize) -> InspectedReviewPost {
        let head = HeadState::of(
            GitOid::parse(reviewed).unwrap(),
            GitOid::parse(live).unwrap(),
        );
        let digest = ReportDigest::parse(DIGEST_A).unwrap();
        let counts = CommentCounts {
            already_posted: 0,
            skipped: 0,
        };
        if count == 0 {
            return InspectedReviewPost::NothingToPost {
                page: page(),
                head,
                digest,
                counts,
                already_posted_replies: 0,
            };
        }
        let candidates: Vec<PostCandidate> = (0..count)
            .map(|i| {
                PostCandidate::new(
                    FindingId::parse(&format!("f{}", i + 1)).unwrap(),
                    ReviewPath::parse("src/lib.rs").unwrap(),
                    LineSpan::Single(NonZeroU32::new((i + 10) as u32).unwrap()),
                    DiffSide::Right,
                    FindingSummary::parse(&format!("finding {}", i + 1)).unwrap(),
                    FindingBody::parse(&format!("body {}", i + 1)).unwrap(),
                )
            })
            .collect();
        InspectedReviewPost::Ready(
            ReadyToPost::new(
                page(),
                head,
                digest,
                PostCandidates::new(candidates).unwrap(),
                counts,
            )
            .unwrap(),
        )
    }

    fn expect_post(keyed: Keyed) -> Submitting {
        let Keyed::Post(submitting) = keyed else {
            panic!("expected Keyed::Post, got {keyed:?}");
        };
        submitting
    }

    #[test]
    fn confirms_posts_and_yanks_review_link() {
        let (mut modal, _) = ReviewPost::new(ReviewPostId::of(1), Machine::Local, page(), dir());
        assert!(modal.checking());
        assert!(modal.inspected(Ok(inspected(SHA_A, SHA_A, 2))));
        let screen = rendered(&modal);
        assert!(
            screen.contains("Post 2 comments on acme/widget!42"),
            "{screen}"
        );
        assert!(screen.contains("src/lib.rs:10"), "{screen}");

        let submitting = expect_post(modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(submitting.reviewed_head().as_str(), SHA_A);
        assert_eq!(submitting.head_policy(), PostHeadPolicy::RequireCurrent);

        let url = "https://github.com/acme/widget/pull/42#pullrequestreview-99";
        modal.posted(Ok(PostOutcome::Posted(PostedReview::new(
            page(),
            GitOid::parse(SHA_A).unwrap(),
            ReviewLink::parse_for_pull(url, &page()).unwrap(),
            PostedCount::of(2).unwrap(),
            None,
        ))));
        let posted_screen = rendered(&modal);
        assert!(
            posted_screen.contains("Posted 2 comments"),
            "{posted_screen}"
        );
        assert!(posted_screen.contains(url), "{posted_screen}");

        assert_eq!(
            modal.key(
                &key(KeyCode::Char('y')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Yank(url.to_owned())
        );
        modal.mark_yanked();
        let yanked_screen = rendered(&modal);
        assert!(yanked_screen.contains("Link yanked"), "{yanked_screen}");
        assert_eq!(
            modal.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn head_moved_warns_and_allows_outdated_only_after_confirm() {
        let (mut modal, _) = ReviewPost::new(ReviewPostId::of(2), Machine::Local, page(), dir());
        assert!(modal.inspected(Ok(inspected(SHA_A, SHA_B, 1))));
        let screen = rendered(&modal);
        assert!(screen.contains("PR head moved"), "{screen}");
        assert!(screen.contains("outdated"), "{screen}");

        let submitting = expect_post(modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(submitting.reviewed_head().as_str(), SHA_A);
        assert_eq!(submitting.head_policy(), PostHeadPolicy::AllowOutdated);

        modal.posted(Ok(PostOutcome::HeadMoved(
            MovedHead::new(GitOid::parse(SHA_A).unwrap(), GitOid::parse(SHA_B).unwrap()).unwrap(),
        )));
        assert!(rendered(&modal).contains("Review may have been posted"));
    }

    #[test]
    fn head_moved_race_returns_to_confirm_and_refused_or_changed_reports_unposted() {
        let (mut modal, _) = ReviewPost::new(ReviewPostId::of(3), Machine::Local, page(), dir());
        assert!(modal.inspected(Ok(inspected(SHA_A, SHA_A, 1))));
        let first = expect_post(modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(first.head_policy(), PostHeadPolicy::RequireCurrent);

        modal.posted(Ok(PostOutcome::HeadMoved(
            MovedHead::new(GitOid::parse(SHA_A).unwrap(), GitOid::parse(SHA_B).unwrap()).unwrap(),
        )));
        let moved_screen = rendered(&modal);
        assert!(moved_screen.contains("PR head moved"), "{moved_screen}");

        let second = expect_post(modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(second.head_policy(), PostHeadPolicy::AllowOutdated);

        modal.posted(Err(Unposted::Refused(
            "gh api: Line could not be resolved".to_owned(),
        )));
        let refused_screen = rendered(&modal);
        assert!(
            refused_screen.contains("Line could not be resolved"),
            "{refused_screen}"
        );
        assert!(
            refused_screen.contains("Every finding remains unposted"),
            "{refused_screen}"
        );
        assert_eq!(
            modal.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );

        let (mut changed_modal, _) =
            ReviewPost::new(ReviewPostId::of(8), Machine::Local, page(), dir());
        assert!(changed_modal.inspected(Ok(inspected(SHA_A, SHA_A, 1))));
        let _ = expect_post(changed_modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        changed_modal.posted(Ok(PostOutcome::Changed));
        let changed_screen = rendered(&changed_modal);
        assert!(
            changed_screen.contains("Review findings changed"),
            "{changed_screen}"
        );
        assert!(
            changed_screen.contains("Every finding remains unposted"),
            "{changed_screen}"
        );
        assert_eq!(
            lune_protocol::copy::has_banned_term(&changed_screen),
            None,
            "{changed_screen}"
        );
    }

    #[test]
    fn nothing_to_post_does_not_submit() {
        let (mut modal, _) = ReviewPost::new(ReviewPostId::of(4), Machine::Local, page(), dir());
        let empty = InspectedReviewPost::NothingToPost {
            page: page(),
            head: HeadState::Current(GitOid::parse(SHA_A).unwrap()),
            digest: ReportDigest::parse(DIGEST_A).unwrap(),
            counts: CommentCounts {
                already_posted: 3,
                skipped: 0,
            },
            already_posted_replies: 0,
        };
        assert!(modal.inspected(Ok(empty)));
        let screen = rendered(&modal);
        assert!(screen.contains("already posted"), "{screen}");
        assert_eq!(
            modal.key(
                &key(KeyCode::Char('y')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(&key(KeyCode::Esc), luned::keys::SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn handles_inspection_failure_in_doubt_save_warning_and_scroll_bounds() {
        let (mut failed_modal, _) =
            ReviewPost::new(ReviewPostId::of(5), Machine::Local, page(), dir());
        assert!(failed_modal.inspected(Err("no review found".to_owned())));
        assert!(rendered(&failed_modal).contains("no review found"));
        assert_eq!(
            failed_modal.key(
                &key(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );

        let (mut modal, _) = ReviewPost::new(ReviewPostId::of(6), Machine::Local, page(), dir());
        assert!(modal.inspected(Ok(inspected(SHA_A, SHA_A, 3))));
        modal.scroll(-5);
        assert_eq!(
            modal.key(
                &key(KeyCode::Char('j')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(
                &key(KeyCode::Char('j')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(
                &key(KeyCode::Char('j')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        modal.scroll(100);
        assert_eq!(
            modal.key(
                &key(KeyCode::Char('k')),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );

        let _ = expect_post(modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        modal.posted(Err(Unposted::InDoubt("gh api timed out".to_owned())));
        assert!(rendered(&modal).contains("Review may have been posted"));

        let (mut warn_modal, _) =
            ReviewPost::new(ReviewPostId::of(7), Machine::Local, page(), dir());
        assert!(warn_modal.inspected(Ok(inspected(SHA_A, SHA_A, 1))));
        let _ = expect_post(warn_modal.key(
            &key(KeyCode::Char('y')),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let url = "https://github.com/acme/widget/pull/42#pullrequestreview-11";
        warn_modal.posted(Ok(PostOutcome::Posted(PostedReview::new(
            page(),
            GitOid::parse(SHA_A).unwrap(),
            ReviewLink::parse_for_pull(url, &page()).unwrap(),
            PostedCount::of(1).unwrap(),
            Some(SaveWarning::parse("review.json could not be updated: disk full").unwrap()),
        ))));
        let warn_screen = rendered(&warn_modal);
        assert!(warn_screen.contains("disk full"), "{warn_screen}");
    }

    #[test]
    fn review_post_respects_single_key_shortcuts_modes() {
        use crossterm::event::KeyModifiers;
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled};

        let render_in = |modal: &ReviewPost, mode| {
            let area = Rect::new(0, 0, 100, 24);
            let mut buffer = Buffer::empty(area);
            let _ = modal.draw(&mut buffer, area, SystemTime::UNIX_EPOCH, mode);
            let mut text = String::new();
            for y in 0..area.height {
                for x in 0..area.width {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            text
        };

        let (mut modal, _) = ReviewPost::new(ReviewPostId::of(8), Machine::Local, page(), dir());
        assert!(modal.inspected(Ok(inspected(SHA_A, SHA_A, 2))));

        assert_eq!(
            modal.key(&key(KeyCode::Char('y')), Disabled),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(&key(KeyCode::Char('n')), Disabled),
            Keyed::Nothing
        );
        assert_eq!(modal.key(&key(KeyCode::Char('y')), Alt), Keyed::Nothing);
        assert!(render_in(&modal, Alt).contains("<Alt y>"));
        assert!(render_in(&modal, Disabled).contains("<Ctrl y>"));

        let repeat_ctrl_y = KeyEvent::new_with_kind(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        );
        assert_eq!(modal.key(&repeat_ctrl_y, Disabled), Keyed::Nothing);

        let ctrl_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        let _ = expect_post(modal.key(&ctrl_y, Disabled));

        let url = "https://github.com/acme/widget/pull/42#pullrequestreview-99";
        modal.posted(Ok(PostOutcome::Posted(PostedReview::new(
            page(),
            GitOid::parse(SHA_A).unwrap(),
            ReviewLink::parse_for_pull(url, &page()).unwrap(),
            PostedCount::of(2).unwrap(),
            None,
        ))));
        assert!(render_in(&modal, Alt).contains("<Alt y>"));
        assert!(render_in(&modal, Disabled).contains("<Ctrl y>"));
        assert_eq!(
            modal.key(&key(KeyCode::Char('y')), Disabled),
            Keyed::Nothing
        );
        assert_eq!(modal.key(&ctrl_y, Disabled), Keyed::Yank(url.to_owned()));
        let alt_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT);
        assert_eq!(modal.key(&alt_y, Alt), Keyed::Yank(url.to_owned()));
    }
}

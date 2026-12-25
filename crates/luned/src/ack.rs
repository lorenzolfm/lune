use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_domain::reviews::{
    REVIEW_JSON_BYTES_MAX, REVIEW_JSON_FILE, ReviewLink as DomainReviewLink, ReviewReport,
    review_dir,
};
use lune_protocol::github::{
    GitHubPullPage, PULL_PAGE_BYTES_MAX, PullNumber, PullPage, WorkNumber,
};
use lune_protocol::status::RefusalScope;
use serde::{Deserialize, Serialize};
use tonic::Code;

use crate::api::inspect_pull_ack_response::Worktree as WireWorktree;
use crate::api::{
    AckKind as WireAckKind, InspectPullAckRequest, InspectPullAckResponse, On, PostPullAckRequest,
    PostPullAckResponse,
};
use crate::flows::store;
use crate::git;
use crate::github::{self, Resource};
use crate::journal::{Kind, Noted};
use crate::links::{self, Link, Remotes};
use crate::program::{self, Ran, Wanted};
use crate::state;

pub const GH: Duration = Duration::from_mins(1);

const GIT: Duration = Duration::from_secs(30);

pub const INSPECTING: Duration = GH.saturating_add(GIT);

pub const POSTING: Duration = GH.saturating_mul(2).saturating_add(Duration::from_secs(30));

pub const NOTE_BYTES_MAX: usize = 8 * 1024;

pub const REVIEW_URL_BYTES_MAX: usize = PULL_PAGE_BYTES_MAX + 64;

pub const SHORT_SHA_BYTES: usize = 12;

const GH_UNAUTHENTICATED: i32 = 4;

const _: () = assert!(GH.as_secs() > 0);
const _: () = assert!(GIT.as_secs() > 0);
const _: () = assert!(INSPECTING.as_secs() > GH.as_secs());
const _: () = assert!(POSTING.as_secs() > GH.saturating_mul(2).as_secs());
const _: () = assert!(NOTE_BYTES_MAX > 0);
const _: () = assert!(REVIEW_URL_BYTES_MAX > PULL_PAGE_BYTES_MAX);
const _: () = assert!(SHORT_SHA_BYTES > 0);
const _: () = assert!(SHORT_SHA_BYTES <= 40);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AckKind {
    Ack,
    UtAck,
}

impl AckKind {
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            AckKind::Ack => "ACK",
            AckKind::UtAck => "utACK",
        }
    }

    #[must_use]
    pub const fn toggle(self) -> AckKind {
        match self {
            AckKind::Ack => AckKind::UtAck,
            AckKind::UtAck => AckKind::Ack,
        }
    }

    #[must_use]
    pub const fn to_api(self) -> WireAckKind {
        match self {
            AckKind::Ack => WireAckKind::Ack,
            AckKind::UtAck => WireAckKind::UtAck,
        }
    }

    pub fn of_api(said: i32) -> Result<AckKind, String> {
        match WireAckKind::try_from(said) {
            Ok(WireAckKind::Ack) => Ok(AckKind::Ack),
            Ok(WireAckKind::UtAck) => Ok(AckKind::UtAck),
            Ok(WireAckKind::Unspecified) | Err(_) => Err(format!("unknown ack kind {said}")),
        }
    }
}

impl fmt::Display for AckKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

#[must_use]
pub fn is_allowed_note_char(c: char) -> bool {
    !c.is_control() || matches!(c, '\n' | '\t')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AckNote(String);

impl AckNote {
    pub fn parse(raw: &str) -> Result<Option<AckNote>, String> {
        if raw.len() > NOTE_BYTES_MAX {
            return Err(format!("note exceeds {NOTE_BYTES_MAX} bytes"));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed
            .chars()
            .any(|c| !is_allowed_note_char(c) && c != '\r')
        {
            return Err("note may not contain control characters".to_owned());
        }
        let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
        Ok(Some(AckNote(normalized)))
    }

    pub fn parse_present(raw: &str) -> Result<AckNote, String> {
        AckNote::parse(raw)?.ok_or_else(|| "note: must not be blank when present".to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AckNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteBuffer(String);

impl NoteBuffer {
    #[must_use]
    pub fn new() -> NoteBuffer {
        NoteBuffer(String::new())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn push_char(&mut self, c: char) -> Result<(), String> {
        let end = self.0.len();
        self.insert_char(end, c).map(|_| ())
    }

    pub fn insert_char(&mut self, at: usize, c: char) -> Result<usize, String> {
        if !is_allowed_note_char(c) {
            return Err("note may not contain control characters".to_owned());
        }
        if self.0.len() + c.len_utf8() > NOTE_BYTES_MAX {
            return Err(format!("note exceeds {NOTE_BYTES_MAX} bytes"));
        }
        assert!(at <= self.0.len());
        assert!(self.0.is_char_boundary(at));
        self.0.insert(at, c);
        Ok(at + c.len_utf8())
    }

    pub fn push_newline(&mut self) -> Result<(), String> {
        self.push_char('\n')
    }

    pub fn insert_newline(&mut self, at: usize) -> Result<usize, String> {
        self.insert_char(at, '\n')
    }

    pub fn pop(&mut self) {
        self.0.pop();
    }

    pub fn remove_range(&mut self, range: std::ops::Range<usize>) -> bool {
        assert!(range.start <= range.end);
        assert!(range.end <= self.0.len());
        assert!(self.0.is_char_boundary(range.start));
        assert!(self.0.is_char_boundary(range.end));
        if range.is_empty() {
            return false;
        }
        self.0.drain(range);
        true
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn paste(&mut self, text: &str, scan_bytes_max: usize) -> bool {
        let end = self.0.len();
        self.paste_at(end, text, scan_bytes_max) > 0
    }

    pub fn paste_at(&mut self, at: usize, text: &str, scan_bytes_max: usize) -> usize {
        assert!(at <= self.0.len());
        assert!(self.0.is_char_boundary(at));
        let budget = NOTE_BYTES_MAX.saturating_sub(self.0.len());
        let mut filtered = String::new();
        let mut scanned_bytes: usize = 0;
        let mut previous_cr = false;
        for ch in text.chars() {
            scanned_bytes += ch.len_utf8();
            if scanned_bytes > scan_bytes_max {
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
            if filtered.len() + normalized.len_utf8() > budget {
                break;
            }
            filtered.push(normalized);
        }
        if !filtered.is_empty() {
            self.0.insert_str(at, &filtered);
        }
        filtered.len()
    }

    #[must_use]
    pub fn to_ack_note(&self) -> Option<AckNote> {
        let trimmed = self.0.trim();
        (!trimmed.is_empty()).then(|| AckNote(trimmed.to_owned()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLink(String);

impl ReviewLink {
    pub fn parse_for_pull(raw: &str, page: &PullPage) -> Result<ReviewLink, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("gh returned an empty review url".to_owned());
        }
        if trimmed.len() > REVIEW_URL_BYTES_MAX {
            return Err(format!(
                "gh returned a review url over {REVIEW_URL_BYTES_MAX} bytes"
            ));
        }
        if trimmed
            .chars()
            .any(|c| c.is_control() || c.is_ascii_whitespace())
        {
            return Err(format!("gh returned {trimmed:?}, not a valid review url"));
        }
        let (base, fragment) = match trimmed.split_once('#') {
            Some((base, fragment)) => (base, Some(fragment)),
            None => (trimmed, None),
        };
        if fragment == Some("") {
            return Err(format!("gh returned {trimmed:?}, not a valid review url"));
        }
        let review_page = PullPage::parse(base)
            .map_err(|_| format!("gh returned {trimmed:?}, not a valid review url"))?;
        if !review_page.same_repository(page) || review_page.number() != page.number() {
            return Err(format!(
                "gh returned review url {trimmed:?}, expected a review for {}",
                page.url()
            ));
        }
        Ok(ReviewLink(trimmed.to_owned()))
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn answer(self) -> PostPullAckResponse {
        PostPullAckResponse { review_url: self.0 }
    }

    pub fn of_answer(page: &PullPage, answer: &PostPullAckResponse) -> Result<ReviewLink, String> {
        ReviewLink::parse_for_pull(&answer.review_url, page)
    }
}

impl fmt::Display for ReviewLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[must_use]
pub fn short_sha(oid: &GitOid) -> &str {
    let raw = oid.as_str();
    assert!(raw.len() >= SHORT_SHA_BYTES);
    &raw[..SHORT_SHA_BYTES]
}

#[must_use]
pub fn ack_line(kind: AckKind, head: &GitOid) -> String {
    format!("{} {}", kind.tag(), head.as_str())
}

#[must_use]
pub fn format_body(kind: AckKind, head: &GitOid, note: Option<&AckNote>) -> String {
    let tail = ack_line(kind, head);
    match note {
        Some(note) => format!("{}\n\n{tail}", note.as_str()),
        None => tail,
    }
}

enum PullUrlError {
    Issue,
    Invalid,
}

fn unprefixed_host(host: &str) -> &str {
    match host.get(..4) {
        Some(prefix)
            if prefix.eq_ignore_ascii_case("www.")
                && host.len() > 4
                && !host[4..].starts_with('-') =>
        {
            &host[4..]
        }
        _ => host,
    }
}

fn gh_host(page: &PullPage) -> String {
    unprefixed_host(page.host()).to_ascii_lowercase()
}

fn gh_pull_url(page: &PullPage) -> String {
    format!(
        "https://{}/{}/pull/{}",
        gh_host(page),
        page.repository(),
        page.number().get()
    )
}

pub fn parse_pull_link(raw: &str) -> Result<PullPage, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("expected a GitHub pull request link".to_owned());
    }
    if let Some(link) = Link::parse(trimmed) {
        return match link.label() {
            WorkNumber::Pull(_) => PullPage::parse(&link.url()),
            WorkNumber::Issue(_) => {
                Err(format!("{trimmed:?} is an issue link, not a pull request"))
            }
        };
    }
    let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let after_scheme = if clean
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        &clean[8..]
    } else if clean
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        &clean[7..]
    } else {
        clean
    };
    let canonical = match canonical_pull_url(after_scheme) {
        Ok(canonical) => canonical,
        Err(PullUrlError::Issue) => {
            return Err(format!("{trimmed:?} is an issue link, not a pull request"));
        }
        Err(PullUrlError::Invalid) => {
            return Err(format!("{trimmed:?} is no GitHub pull request link"));
        }
    };
    PullPage::parse(&canonical).map_err(|_| format!("{trimmed:?} is no GitHub pull request link"))
}

fn canonical_pull_url(after_scheme: &str) -> Result<String, PullUrlError> {
    let mut parts = after_scheme.split('/');
    let host = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or(PullUrlError::Invalid)?;
    let host = unprefixed_host(host).to_ascii_lowercase();
    let owner = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or(PullUrlError::Invalid)?;
    let repository = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or(PullUrlError::Invalid)?;
    let kind = parts.next().ok_or(PullUrlError::Invalid)?;
    let number = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or(PullUrlError::Invalid)?;
    if kind == "issues" {
        return Err(PullUrlError::Issue);
    }
    if kind != "pull" {
        return Err(PullUrlError::Invalid);
    }
    Ok(format!("https://{host}/{owner}/{repository}/pull/{number}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedHead {
    head: GitOid,
    local_head: GitOid,
}

impl MovedHead {
    pub fn compare(head: GitOid, local_head: GitOid) -> Result<GitOid, MovedHead> {
        if head == local_head {
            Ok(head)
        } else {
            Err(MovedHead { head, local_head })
        }
    }

    #[must_use]
    pub fn head(&self) -> &GitOid {
        &self.head
    }

    #[must_use]
    pub fn local_head(&self) -> &GitOid {
        &self.local_head
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeHead {
    Unchecked,
    Matched,
    Moved(MovedHead),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckedWorktree {
    Matched(GitOid),
    Moved(MovedHead),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    page: PullPage,
    dir: Option<Dir>,
}

impl Inspection {
    #[must_use]
    pub fn new(page: PullPage, dir: Option<Dir>) -> Inspection {
        Inspection { page, dir }
    }

    pub fn of(request: InspectPullAckRequest) -> Result<(Option<On>, Inspection), String> {
        let InspectPullAckRequest { on, url, dir } = request;
        let page = PullPage::parse(&url).map_err(|why| format!("url: {why}"))?;
        let dir = dir
            .map(|dir| Dir::parse(&dir).map_err(|why| format!("dir: {why}")))
            .transpose()?;
        Ok((on, Inspection { page, dir }))
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>) -> InspectPullAckRequest {
        InspectPullAckRequest {
            on,
            url: self.page.url().to_owned(),
            dir: self.dir.as_ref().map(ToString::to_string),
        }
    }

    #[must_use]
    pub fn page(&self) -> &PullPage {
        &self.page
    }

    #[must_use]
    pub fn dir(&self) -> Option<&Dir> {
        self.dir.as_ref()
    }

    #[must_use]
    pub fn inspect_while(&self, wanted: &Wanted) -> Option<Result<InspectedAck, String>> {
        if !wanted.still() {
            return None;
        }
        let head = match read_pull_head_while(&self.page, wanted)? {
            Ok(head) => head,
            Err(why) => return Some(Err(why)),
        };
        if !wanted.still() {
            return None;
        }
        let inspected = match &self.dir {
            Some(dir) => match git::head_oid(dir) {
                Ok(local_head) => InspectedAck::checked(head, local_head),
                Err(why) => return Some(Err(why)),
            },
            None => InspectedAck::unchecked(head),
        };
        Some(Ok(inspected))
    }

    pub fn inspect(&self) -> Result<InspectedAck, String> {
        self.inspect_while(&Wanted::always())
            .expect("Wanted::always() never cancels ack inspection")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedAck {
    head: GitOid,
    worktree: WorktreeHead,
}

impl InspectedAck {
    #[must_use]
    pub fn unchecked(head: GitOid) -> InspectedAck {
        InspectedAck {
            head,
            worktree: WorktreeHead::Unchecked,
        }
    }

    #[must_use]
    pub fn checked(head: GitOid, local_head: GitOid) -> InspectedAck {
        match MovedHead::compare(head, local_head) {
            Ok(head) => InspectedAck {
                head,
                worktree: WorktreeHead::Matched,
            },
            Err(moved) => InspectedAck {
                head: moved.head().clone(),
                worktree: WorktreeHead::Moved(moved),
            },
        }
    }

    #[must_use]
    pub fn head(&self) -> &GitOid {
        &self.head
    }

    #[must_use]
    pub fn worktree(&self) -> &WorktreeHead {
        &self.worktree
    }

    pub fn into_checked(self) -> Result<CheckedWorktree, String> {
        match self.worktree {
            WorktreeHead::Unchecked => Err("luned omitted worktree head".to_owned()),
            WorktreeHead::Matched => Ok(CheckedWorktree::Matched(self.head)),
            WorktreeHead::Moved(moved) => Ok(CheckedWorktree::Moved(moved)),
        }
    }

    #[must_use]
    pub fn answer(self) -> InspectPullAckResponse {
        let worktree = match self.worktree {
            WorktreeHead::Unchecked => WireWorktree::Unchecked(()),
            WorktreeHead::Matched => WireWorktree::Matched(()),
            WorktreeHead::Moved(moved) => WireWorktree::MovedFromOid(moved.local_head.into()),
        };
        InspectPullAckResponse {
            head_oid: self.head.into(),
            worktree: Some(worktree),
        }
    }

    pub fn of(
        expects_local_head: bool,
        answer: InspectPullAckResponse,
    ) -> Result<InspectedAck, String> {
        let InspectPullAckResponse { head_oid, worktree } = answer;
        let head = GitOid::parse(&head_oid).map_err(|why| format!("head_oid: {why}"))?;
        let worktree = match worktree {
            None => return Err("worktree: missing".to_owned()),
            Some(WireWorktree::Unchecked(())) => {
                if expects_local_head {
                    return Err("worktree: luned omitted worktree head".to_owned());
                }
                WorktreeHead::Unchecked
            }
            Some(WireWorktree::Matched(())) => {
                if !expects_local_head {
                    return Err("worktree: unexpected worktree head".to_owned());
                }
                WorktreeHead::Matched
            }
            Some(WireWorktree::MovedFromOid(raw)) => {
                if !expects_local_head {
                    return Err("worktree: unexpected worktree head".to_owned());
                }
                let local = GitOid::parse(&raw).map_err(|why| format!("moved_from_oid: {why}"))?;
                match MovedHead::compare(head.clone(), local) {
                    Ok(_) => {
                        return Err("moved_from_oid: matches head_oid".to_owned());
                    }
                    Err(moved) => WorktreeHead::Moved(moved),
                }
            }
        };
        Ok(InspectedAck { head, worktree })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PostKey {
    repository: String,
    number: PullNumber,
    head: GitOid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    page: PullPage,
    head: GitOid,
    kind: AckKind,
    note: Option<AckNote>,
}

impl Submission {
    #[must_use]
    pub fn new(page: PullPage, head: GitOid, kind: AckKind, note: Option<AckNote>) -> Submission {
        Submission {
            page,
            head,
            kind,
            note,
        }
    }

    pub fn of(request: PostPullAckRequest) -> Result<(Option<On>, Submission), String> {
        let PostPullAckRequest {
            on,
            url,
            head_oid,
            kind,
            note,
        } = request;
        let page = PullPage::parse(&url).map_err(|why| format!("url: {why}"))?;
        let head = GitOid::parse(&head_oid).map_err(|why| format!("head_oid: {why}"))?;
        let kind = AckKind::of_api(kind)?;
        let note = note.map(|raw| AckNote::parse_present(&raw)).transpose()?;
        Ok((
            on,
            Submission {
                page,
                head,
                kind,
                note,
            },
        ))
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>) -> PostPullAckRequest {
        PostPullAckRequest {
            on,
            url: self.page.url().to_owned(),
            head_oid: self.head.as_str().to_owned(),
            kind: self.kind.to_api().into(),
            note: self.note.as_ref().map(|note| note.as_str().to_owned()),
        }
    }

    #[must_use]
    pub fn page(&self) -> &PullPage {
        &self.page
    }

    #[must_use]
    pub fn head(&self) -> &GitOid {
        &self.head
    }

    #[must_use]
    pub fn kind(&self) -> AckKind {
        self.kind
    }

    #[must_use]
    pub fn post_key(&self) -> PostKey {
        PostKey {
            repository: self.page.repository_key(),
            number: self.page.number(),
            head: self.head.clone(),
        }
    }

    #[must_use]
    pub fn body(&self) -> String {
        format_body(self.kind, &self.head, self.note.as_ref())
    }

    pub fn post(&self) -> Result<ReviewLink, Unposted> {
        post_review(&self.page, &self.head, self.kind, self.note.as_ref())
    }

    #[must_use]
    pub fn noted(&self, link: &ReviewLink) -> Noted {
        Noted::of(Kind::AckPosted)
            .pr(self.page.url())
            .detail(&format!(
                "{} at {}",
                ack_line(self.kind, &self.head),
                link.url()
            ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unposted {
    Refused(String),
    InDoubt(String),
}

impl Unposted {
    #[must_use]
    pub fn of(why: String, code: Option<Code>) -> Unposted {
        match code {
            Some(code) if RefusalScope::Filings.is_refusal_i32(code as i32) => {
                Unposted::Refused(why)
            }
            _ => Unposted::InDoubt(why),
        }
    }

    #[must_use]
    pub fn why(&self) -> &str {
        match self {
            Unposted::Refused(why) | Unposted::InDoubt(why) => why,
        }
    }
}

impl fmt::Display for Unposted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.why())
    }
}

impl std::error::Error for Unposted {}

pub fn record_draft_ack_posted(page: &PullPage, head: &GitOid, review_url: &ReviewLink) {
    let state_dir = match state::folder() {
        Ok(dir) => dir,
        Err(why) => {
            crate::log::say(&format!(
                "ack: could not locate state folder to record posted draft ACK for {}: {why}",
                page.url()
            ));
            return;
        }
    };
    if let Err(why) = record_draft_ack_posted_at(&state_dir, page, head, review_url) {
        crate::log::say(&format!(
            "ack: could not record posted draft ACK for {}: {why}",
            page.url()
        ));
    }
}

pub fn record_draft_ack_posted_at(
    state_dir: &Path,
    page: &PullPage,
    head: &GitOid,
    review_url: &ReviewLink,
) -> Result<bool, String> {
    let Ok(gh_page) = GitHubPullPage::of(page.clone()) else {
        return Ok(false);
    };
    let folder = review_dir(state_dir, &gh_page, head)?;
    if !folder.is_dir() {
        return Ok(false);
    }
    let _lock = store::lock_review_dir(&folder).map_err(|error| match error {
        store::ReviewLockError::MissingDir(why) | store::ReviewLockError::Io(why) => why,
        store::ReviewLockError::Busy => "review directory lock busy".to_owned(),
    })?;
    let path = folder.join(REVIEW_JSON_FILE);
    let Some(raw) = store::read_bounded_nofollow(&path, REVIEW_JSON_BYTES_MAX)? else {
        return Ok(false);
    };
    let mut report = ReviewReport::parse(&raw)?;
    report.validate_for_pull(&gh_page, head)?;
    if report
        .draft_ack()
        .is_none_or(lune_domain::reviews::DraftAck::is_posted)
    {
        return Ok(false);
    }
    let link = DomainReviewLink::parse_for_pull(review_url.url(), &gh_page)?;
    report.mark_draft_ack_posted(link)?;
    let mut encoded = serde_json::to_string_pretty(&report)
        .map_err(|error| format!("could not encode review.json: {error}"))?;
    encoded.push('\n');
    store::write_atomic(
        &path,
        encoded.as_bytes(),
        REVIEW_JSON_BYTES_MAX,
        ".review.json.",
    )?;
    Ok(true)
}

pub fn inspect_for_cli(page: &PullPage, cwd: Option<&Dir>) -> Result<InspectedAck, String> {
    let dir = match cwd {
        Some(dir) if cwd_matches_repo(dir, page)? => Some(dir.clone()),
        Some(_) | None => None,
    };
    Inspection::new(page.clone(), dir).inspect()
}

pub fn cwd_matches_repo(dir: &Dir, page: &PullPage) -> Result<bool, String> {
    let listed = match links::remotes_gh_reads(dir) {
        Remotes::Listed(listed) => listed,
        Remotes::InBare(_) | Remotes::Unlisted => return Ok(false),
        Remotes::Unsaid(why) => {
            return Err(format!("git did not say the remotes of {dir}: {why}"));
        }
    };
    let host = gh_host(page);
    let target = (
        host.as_str(),
        page.repository().owner(),
        page.repository().name(),
    );
    for line in listed.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some(key) = key.strip_prefix("remote.") else {
            continue;
        };
        if key.strip_suffix(".url").is_none() {
            continue;
        }
        if links::remote_is_of(value.trim(), target) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GhPullState {
    Open,
    Closed,
    Merged,
}

impl GhPullState {
    const fn label(self) -> &'static str {
        match self {
            GhPullState::Open => "open",
            GhPullState::Closed => "closed",
            GhPullState::Merged => "merged",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewedPull {
    state: GhPullState,
    #[serde(with = "lune_domain::flows::git_oid")]
    head_ref_oid: GitOid,
}

fn read_pull_head_while(page: &PullPage, wanted: &Wanted) -> Option<Result<GitOid, String>> {
    let url = gh_pull_url(page);
    let asked = format!("gh pr view {url}");
    let mut gh = Command::new("gh");
    git::local(gh.args(["pr", "view", &url, "--json", "state,headRefOid"]));
    let said = match github::client().run_gh_while(
        Resource::GraphQl,
        "ack::read_pull_head",
        &mut gh,
        &asked,
        GH,
        wanted,
    )? {
        Ok(said) => said,
        Err(error) => return Some(Err(error.to_string())),
    };
    let viewed: ViewedPull = match serde_json::from_slice(&said) {
        Ok(viewed) => viewed,
        Err(why) => {
            return Some(Err(format!(
                "gh pr view {url} said what does not read: {why}"
            )));
        }
    };
    if viewed.state != GhPullState::Open {
        return Some(Err(format!(
            "{} is {} now",
            page.number(),
            viewed.state.label()
        )));
    }
    Some(Ok(viewed.head_ref_oid))
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewEvent {
    Comment,
}

#[derive(Serialize)]
struct ReviewPayload<'a> {
    commit_id: &'a str,
    event: ReviewEvent,
    body: &'a str,
}

#[derive(Deserialize)]
struct CreatedReview {
    html_url: String,
}

fn post_review(
    page: &PullPage,
    head: &GitOid,
    kind: AckKind,
    note: Option<&AckNote>,
) -> Result<ReviewLink, Unposted> {
    let live_head = read_pull_head_while(page, &Wanted::always())
        .expect("Wanted::always() never cancels ack pre-check")
        .map_err(Unposted::Refused)?;
    if live_head != *head {
        return Err(Unposted::Refused(format!(
            "{} moved from {} to {} on GitHub; inspect again before ACKing",
            page.number(),
            short_sha(head),
            short_sha(&live_head),
        )));
    }
    let body = format_body(kind, head, note);
    let payload = ReviewPayload {
        commit_id: head.as_str(),
        event: ReviewEvent::Comment,
        body: &body,
    };
    let json = serde_json::to_string(&payload).map_err(|error| {
        Unposted::Refused(format!("review payload could not be built: {error}"))
    })?;
    let endpoint = format!(
        "repos/{}/pulls/{}/reviews",
        page.repository(),
        page.number().get()
    );
    let host = gh_host(page);
    let mut gh = Command::new("gh");
    gh.args([
        "api",
        "--hostname",
        &host,
        &endpoint,
        "--method",
        "POST",
        "--input",
        "-",
    ]);
    git::local(&mut gh);
    let stdin = program::saying(&json)
        .map_err(|error| Unposted::Refused(format!("gh could not be told: {error}")))?;
    let ran = program::run_reading(&mut gh, GH, stdin).map_err(|error| {
        let why = format!("gh api {endpoint} could not be run: {error}");
        match error.kind() {
            io::ErrorKind::NotFound => Unposted::Refused(why),
            _ => Unposted::InDoubt(why),
        }
    })?;
    let said = match ran {
        Ran::Stuck => {
            return Err(Unposted::InDoubt(
                "gh: it did not answer in time".to_owned(),
            ));
        }
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended { status, stderr, .. } => {
            let why = first_error_line(&stderr, status);
            let body = why.strip_prefix("gh: ").unwrap_or(&why);
            let said = format!("gh: {body}");
            return Err(if posted_none(&why, status) {
                Unposted::Refused(said)
            } else {
                Unposted::InDoubt(said)
            });
        }
    };
    let created: CreatedReview = serde_json::from_slice(&said).map_err(|error| {
        Unposted::InDoubt(format!(
            "gh api {endpoint} said what does not read: {error}"
        ))
    })?;
    ReviewLink::parse_for_pull(&created.html_url, page).map_err(Unposted::InDoubt)
}

fn first_error_line(stderr: &[u8], status: ExitStatus) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| status.to_string(), str::to_owned)
}

fn posted_none(why: &str, status: ExitStatus) -> bool {
    let body = why.strip_prefix("gh: ").unwrap_or(why);
    status.code() == Some(GH_UNAUTHENTICATED)
        || body.starts_with("HTTP 4")
        || body.contains("(HTTP 4")
        || body.starts_with("GraphQL: ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn format_body_places_ack_or_utack_on_the_last_line() {
        let head = GitOid::parse(SHA_A).unwrap();
        assert_eq!(
            format_body(AckKind::Ack, &head, None),
            format!("ACK {SHA_A}")
        );
        assert_eq!(
            format_body(AckKind::UtAck, &head, None),
            format!("utACK {SHA_A}")
        );

        let note = AckNote::parse("  tested the retry path\nwith fake gh  ")
            .unwrap()
            .unwrap();
        let body = format_body(AckKind::Ack, &head, Some(&note));
        assert_eq!(
            body,
            format!("tested the retry path\nwith fake gh\n\nACK {SHA_A}")
        );
        assert_eq!(body.lines().last(), Some(format!("ACK {SHA_A}").as_str()));

        let ut_body = format_body(AckKind::UtAck, &head, Some(&note));
        assert_eq!(
            ut_body.lines().last(),
            Some(format!("utACK {SHA_A}").as_str())
        );
    }

    #[test]
    fn ack_note_rejects_control_chars_bounds_raw_size_and_blank_rpc_presence() {
        assert_eq!(AckNote::parse("   \n\t  ").unwrap(), None);
        assert!(AckNote::parse_present("   \n\t  ").is_err());
        assert!(AckNote::parse_present("").is_err());
        assert!(AckNote::parse("ok\x1b[31mred").is_err());
        assert!(AckNote::parse("ok\0nul").is_err());
        let ok = "a".repeat(NOTE_BYTES_MAX);
        assert!(AckNote::parse(&ok).unwrap().is_some());
        assert!(AckNote::parse_present(&ok).is_ok());
        let too_big = "a".repeat(NOTE_BYTES_MAX + 1);
        assert!(AckNote::parse(&too_big).is_err());
        let padded_too_big = format!("{}ok", " ".repeat(NOTE_BYTES_MAX));
        assert!(AckNote::parse(&padded_too_big).is_err());

        let request = PostPullAckRequest {
            on: None,
            url: "https://github.com/owner/repo/pull/42".to_owned(),
            head_oid: SHA_A.to_owned(),
            kind: WireAckKind::Ack.into(),
            note: Some("   ".to_owned()),
        };
        assert!(Submission::of(request).is_err());
    }

    #[test]
    fn note_buffer_enforces_bounds_and_converts_infallibly() {
        let mut buf = NoteBuffer::new();
        assert_eq!(buf.to_ack_note(), None);
        assert!(buf.push_char('\x1b').is_err());
        assert!(buf.push_char('\0').is_err());
        assert!(buf.push_char('o').is_ok());
        assert!(buf.push_char('k').is_ok());
        assert!(buf.push_newline().is_ok());
        assert!(buf.paste("\r\nline\x07 2\rline 3", NOTE_BYTES_MAX * 4));
        assert_eq!(buf.to_ack_note().unwrap().as_str(), "ok\n\nline 2\nline 3");
        buf.clear();
        assert!(buf.paste(&"z".repeat(NOTE_BYTES_MAX * 2), NOTE_BYTES_MAX * 4));
        assert_eq!(buf.len(), NOTE_BYTES_MAX);
        assert!(buf.push_char('x').is_err());
        assert!(buf.push_newline().is_err());
        assert!(!buf.paste("extra", NOTE_BYTES_MAX * 4));
    }

    #[test]
    fn note_buffer_mid_buffer_edits_enforce_bounds_and_reject_controls() {
        let mut buf = NoteBuffer::new();
        assert_eq!(buf.paste_at(0, "hello world", NOTE_BYTES_MAX * 4), 11);
        assert_eq!(buf.as_str(), "hello world");

        assert!(buf.insert_char(5, '\x1b').is_err());
        assert!(buf.insert_char(5, '\0').is_err());
        assert!(buf.insert_char(5, '\x07').is_err());
        assert_eq!(buf.as_str(), "hello world");

        let after_comma = buf.insert_char(5, ',').unwrap();
        assert_eq!(after_comma, 6);
        assert_eq!(buf.as_str(), "hello, world");

        let after_nl = buf.insert_newline(6).unwrap();
        assert_eq!(after_nl, 7);
        assert_eq!(buf.as_str(), "hello,\n world");

        assert!(buf.remove_range(5..8));
        assert_eq!(buf.as_str(), "helloworld");
        assert!(!buf.remove_range(5..5));

        let pasted = buf.paste_at(5, " \x07café\r\n", NOTE_BYTES_MAX * 4);
        assert_eq!(pasted, " café\n".len());
        assert_eq!(buf.as_str(), "hello café\nworld");

        let mut full = NoteBuffer::new();
        let payload = "a".repeat(NOTE_BYTES_MAX - 2);
        assert_eq!(
            full.paste_at(0, &payload, NOTE_BYTES_MAX * 4),
            payload.len()
        );
        assert!(full.insert_char(1, 'é').is_ok());
        assert_eq!(full.len(), NOTE_BYTES_MAX);
        assert!(full.insert_char(1, 'x').is_err());
        assert!(full.insert_newline(1).is_err());
        assert_eq!(full.paste_at(1, "xy", NOTE_BYTES_MAX * 4), 0);
        assert_eq!(full.len(), NOTE_BYTES_MAX);
    }

    #[test]
    fn parse_pull_link_accepts_github_and_subpaths_and_rejects_issues() {
        for raw in [
            "https://github.com/owner/repo/pull/42",
            "github.com/owner/repo/pull/42",
            "https://github.com/owner/repo/pull/42/files",
            "https://github.com/owner/repo/pull/42#issuecomment-99",
            "https://ghe.example/owner/repo/pull/42/commits",
            "https://www.GitHub.com/owner/repo/pull/42",
            "HTTPS://WWW.GITHUB.COM/owner/repo/pull/42",
            "https://WWW.ghe.example/owner/repo/pull/42",
        ] {
            let page = parse_pull_link(raw).unwrap();
            assert_eq!(page.number().get().get(), 42);
            assert_eq!(page.repository().to_string(), "owner/repo");
            assert!(!page.host().starts_with("www."), "{raw} -> {}", page.host());
            assert_eq!(page.host(), page.host().to_ascii_lowercase());
        }
        let dash_after_www = PullPage::parse("https://www.-flag/owner/repo/pull/42").unwrap();
        assert!(!gh_host(&dash_after_www).starts_with('-'));
        let ghe_owner_pull =
            parse_pull_link("https://ghe.example/pull/repo/pull/42/files").unwrap();
        assert_eq!(ghe_owner_pull.repository().to_string(), "pull/repo");
        assert_eq!(ghe_owner_pull.number().get().get(), 42);

        let ghe_repo_pull = parse_pull_link("https://ghe.example/owner/pull/pull/42").unwrap();
        assert_eq!(ghe_repo_pull.repository().to_string(), "owner/pull");
        assert_eq!(ghe_repo_pull.number().get().get(), 42);

        assert!(parse_pull_link("https://github.com/owner/repo/issues/42").is_err());
        let ghe_issue = parse_pull_link("https://ghe.example/owner/repo/issues/42").unwrap_err();
        assert!(ghe_issue.contains("issue link"), "{ghe_issue}");
        assert!(parse_pull_link("https://--flag/owner/repo/pull/42").is_err());
        assert!(parse_pull_link("not a link").is_err());
        assert!(parse_pull_link("").is_err());
    }

    #[test]
    fn inspected_ack_distinguishes_unchecked_matched_moved_and_validates_wire() {
        let a = GitOid::parse(SHA_A).unwrap();
        let b = GitOid::parse(SHA_B).unwrap();

        let matched = InspectedAck::checked(a.clone(), a.clone());
        assert_eq!(matched.worktree(), &WorktreeHead::Matched);
        let wire = matched.clone().answer();
        assert_eq!(InspectedAck::of(true, wire.clone()).unwrap(), matched);
        assert!(InspectedAck::of(false, wire).is_err());

        let moved = InspectedAck::checked(b.clone(), a.clone());
        assert!(matches!(
            moved.worktree(),
            WorktreeHead::Moved(m) if m.head() == &b && m.local_head() == &a
        ));
        let wire = moved.clone().answer();
        assert_eq!(InspectedAck::of(true, wire.clone()).unwrap(), moved);
        assert!(InspectedAck::of(false, wire).is_err());

        let unchecked = InspectedAck::unchecked(b.clone());
        assert_eq!(unchecked.worktree(), &WorktreeHead::Unchecked);
        let wire = unchecked.clone().answer();
        assert_eq!(InspectedAck::of(false, wire.clone()).unwrap(), unchecked);
        assert!(InspectedAck::of(true, wire).is_err());
        assert!(unchecked.into_checked().is_err());

        let equal_moved = InspectPullAckResponse {
            head_oid: SHA_A.to_owned(),
            worktree: Some(WireWorktree::MovedFromOid(SHA_A.to_owned())),
        };
        assert!(InspectedAck::of(true, equal_moved).is_err());

        let missing = InspectPullAckResponse {
            head_oid: SHA_A.to_owned(),
            worktree: None,
        };
        assert!(InspectedAck::of(true, missing).is_err());
    }

    #[test]
    fn review_link_validates_target_pull_host_www_and_rejects_other_pulls() {
        let page = PullPage::parse("https://github.com/owner/repo/pull/42").unwrap();
        let valid = "https://github.com/owner/repo/pull/42#pullrequestreview-12345";
        assert_eq!(
            ReviewLink::parse_for_pull(valid, &page).unwrap().url(),
            valid
        );

        let www_page = PullPage::parse("https://www.github.com/owner/repo/pull/42").unwrap();
        assert_eq!(
            ReviewLink::parse_for_pull(valid, &www_page).unwrap().url(),
            valid
        );

        let mixed_case = "https://GitHub.com/Owner/Repo/pull/42#pullrequestreview-12345";
        assert!(ReviewLink::parse_for_pull(mixed_case, &page).is_ok());

        for bad in [
            "",
            "https://",
            "https:///owner/repo/pull/42",
            "https://github.com",
            "https://github.com/",
            "http://github.com/owner/repo/pull/42",
            "https://github.com/owner/repo/pull/42#",
            "https://github.com/owner/repo/pull/42 bad",
            "https://github.com/owner/repo/pull/42\x1b",
            "https://evil.example/owner/repo/pull/42#pullrequestreview-1",
            "https://github.com/other/repo/pull/42#pullrequestreview-1",
            "https://github.com/owner/repo/pull/43#pullrequestreview-1",
            "https://github.com/settings/tokens",
        ] {
            assert!(ReviewLink::parse_for_pull(bad, &page).is_err(), "{bad}");
        }
    }

    #[test]
    fn posted_none_distinguishes_refusals_from_ambiguous_server_failures() {
        use std::os::unix::process::ExitStatusExt as _;

        let failed = ExitStatus::from_raw(1 << 8);
        let unauthenticated = ExitStatus::from_raw(4 << 8);
        for why in [
            "gh: Resource not accessible by integration (HTTP 403)",
            "gh: Unprocessable Entity (HTTP 422)",
            "HTTP 404: Not Found",
            "GraphQL: Could not resolve to a PullRequest",
        ] {
            assert!(posted_none(why, failed), "{why}");
        }
        assert!(posted_none(
            "To get started with GitHub CLI, please run: gh auth login",
            unauthenticated
        ));
        for why in [
            "gh: Bad Gateway (HTTP 502)",
            "gh: Gateway Timeout (HTTP 504)",
            "gh: Internal Server Error (HTTP 500)",
            r#"Post "https://api.github.com/repos/o/r/pulls/1/reviews": connection reset by peer"#,
            "exit status: 1",
        ] {
            assert!(!posted_none(why, failed), "{why}");
        }
        let killed = ExitStatus::from_raw(9);
        assert!(!posted_none(&killed.to_string(), killed));
    }

    #[test]
    fn cwd_matches_repo_supports_ghe_ignores_non_git_and_bare_repos() {
        let scratch = tempfile::tempdir().unwrap();
        let non_git = Dir::parse(&scratch.path().display().to_string()).unwrap();
        let ghe_page = PullPage::parse("https://ghe.example/owner/repo/pull/42").unwrap();
        assert!(!cwd_matches_repo(&non_git, &ghe_page).unwrap());

        let bare = scratch.path().join("bare.git");
        std::fs::create_dir_all(&bare).unwrap();
        git::scratch(&bare, &["init", "-q", "--bare"]).unwrap();
        git::scratch(
            &bare,
            &[
                "--git-dir=.",
                "remote",
                "add",
                "origin",
                "https://ghe.example/owner/repo.git",
            ],
        )
        .unwrap();
        let bare_dir = Dir::parse(&bare.display().to_string()).unwrap();
        assert!(!cwd_matches_repo(&bare_dir, &ghe_page).unwrap());

        let work = scratch.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        git::scratch(&work, &["init", "-q", "-b", "feat"]).unwrap();
        git::scratch(
            &work,
            &[
                "remote",
                "add",
                "origin",
                "https://ghe.example/owner/repo.git",
            ],
        )
        .unwrap();
        let work_dir = Dir::parse(&work.display().to_string()).unwrap();
        assert!(cwd_matches_repo(&work_dir, &ghe_page).unwrap());
        let www_ghe_page = PullPage::parse("https://WWW.ghe.example/owner/repo/pull/42").unwrap();
        assert!(cwd_matches_repo(&work_dir, &www_ghe_page).unwrap());

        let other_page = PullPage::parse("https://github.com/owner/repo/pull/42").unwrap();
        assert!(!cwd_matches_repo(&work_dir, &other_page).unwrap());
    }

    #[test]
    fn viewed_pull_rejects_unknown_states_and_invalid_oids() {
        assert!(
            serde_json::from_str::<ViewedPull>(&format!(
                r#"{{"state":"","headRefOid":"{SHA_A}"}}"#
            ))
            .is_err()
        );
        assert!(
            serde_json::from_str::<ViewedPull>(&format!(
                r#"{{"state":"DRAFT","headRefOid":"{SHA_A}"}}"#
            ))
            .is_err()
        );
        assert!(
            serde_json::from_str::<ViewedPull>(r#"{"state":"OPEN","headRefOid":"not-a-sha"}"#)
                .is_err()
        );
        let parsed: ViewedPull =
            serde_json::from_str(&format!(r#"{{"state":"OPEN","headRefOid":"{SHA_A}"}}"#)).unwrap();
        assert_eq!(parsed.state, GhPullState::Open);
        assert_eq!(parsed.head_ref_oid.as_str(), SHA_A);
    }

    #[test]
    fn fake_gh_inspects_posts_comment_review_and_detects_moved_head_and_errors() {
        use std::env;
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;

        const INNER: &str = "LUNE_ACK_FAKE_GH_INNER";
        const PR_URL: &str = "https://github.com/owner/repo/pull/42";
        const REVIEW_URL: &str = "https://github.com/owner/repo/pull/42#pullrequestreview-555";

        if let Ok(config) = env::var(INNER) {
            let mut parts = config.lines();
            let work = Dir::parse(parts.next().unwrap()).unwrap();
            let head_file = std::path::PathBuf::from(parts.next().unwrap());
            let state_file = std::path::PathBuf::from(parts.next().unwrap());
            let posts_file = std::path::PathBuf::from(parts.next().unwrap());
            let status_file = std::path::PathBuf::from(parts.next().unwrap());
            let page = PullPage::parse(PR_URL).unwrap();

            let local_sha = git::head_oid(&work).unwrap();
            fs::write(&head_file, local_sha.as_str()).unwrap();
            fs::write(&state_file, "OPEN").unwrap();
            fs::write(&status_file, "200").unwrap();

            let inspected = Inspection::new(page.clone(), Some(work.clone()))
                .inspect()
                .unwrap();
            assert_eq!(inspected.head(), &local_sha);
            assert_eq!(inspected.worktree(), &WorktreeHead::Matched);

            let note = AckNote::parse("checked `$var` & `code`\nline 2")
                .unwrap()
                .unwrap();
            let posted = Submission::new(
                page.clone(),
                inspected.head().clone(),
                AckKind::UtAck,
                Some(note),
            )
            .post()
            .unwrap();
            assert_eq!(posted.url(), REVIEW_URL);

            let new_sha = GitOid::parse(SHA_B).unwrap();
            fs::write(&head_file, new_sha.as_str()).unwrap();
            let inspected2 = Inspection::new(page.clone(), Some(work.clone()))
                .inspect()
                .unwrap();
            assert_eq!(inspected2.head(), &new_sha);
            assert!(matches!(
                inspected2.worktree(),
                WorktreeHead::Moved(moved) if moved.local_head() == &local_sha
            ));

            let stale_err = Submission::new(page.clone(), local_sha.clone(), AckKind::Ack, None)
                .post()
                .unwrap_err();
            assert!(matches!(stale_err, Unposted::Refused(_)), "{stale_err:?}");

            let www_page = PullPage::parse("https://www.github.com/owner/repo/pull/42").unwrap();
            let posted2 = Submission::new(www_page, inspected2.head().clone(), AckKind::Ack, None)
                .post()
                .unwrap();
            assert_eq!(posted2.url(), REVIEW_URL);

            let logged = fs::read_to_string(&posts_file).unwrap();
            let payloads: Vec<serde_json::Value> = logged
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(payloads.len(), 2);
            assert_eq!(payloads[0]["event"], "COMMENT");
            assert_eq!(payloads[0]["commit_id"], local_sha.as_str());
            assert_eq!(
                payloads[0]["body"],
                format!(
                    "checked `$var` & `code`\nline 2\n\nutACK {}",
                    local_sha.as_str()
                )
            );
            assert_eq!(payloads[1]["event"], "COMMENT");
            assert_eq!(payloads[1]["commit_id"], SHA_B);
            assert_eq!(payloads[1]["body"], format!("ACK {SHA_B}"));

            fs::write(&state_file, "MERGED").unwrap();
            let merged_err = Inspection::new(page.clone(), Some(work))
                .inspect()
                .unwrap_err();
            assert!(merged_err.contains("merged"), "{merged_err}");

            let merged_post_err =
                Submission::new(page.clone(), new_sha.clone(), AckKind::Ack, None)
                    .post()
                    .unwrap_err();
            assert!(
                matches!(merged_post_err, Unposted::Refused(ref why) if why.contains("merged")),
                "{merged_post_err:?}"
            );

            fs::write(&state_file, "OPEN").unwrap();
            fs::write(&status_file, "403").unwrap();
            let err = Submission::new(page, new_sha, AckKind::Ack, None)
                .post()
                .unwrap_err();
            assert!(
                matches!(err, Unposted::Refused(ref why) if why.starts_with("gh: Resource") && !why.starts_with("gh: gh:")),
                "{err:?}"
            );
            return;
        }

        let scratch = tempfile::tempdir().unwrap();
        let work = scratch.path().join("work");
        let bin = scratch.path().join("bin");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&bin).unwrap();

        git::scratch(&work, &["init", "-q", "-b", "feat"]).unwrap();
        fs::write(work.join("file.txt"), "hello\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();

        let head_file = scratch.path().join("head");
        let state_file = scratch.path().join("state");
        let posts_file = scratch.path().join("posts.jsonl");
        let status_file = scratch.path().join("status");

        let gh_script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = 'pr' ] && [ \"$2\" = 'view' ] && [ \"$3\" = '{PR_URL}' ] && [ \"$4\" = '--json' ] && [ \"$5\" = 'state,headRefOid' ]; then\n\
                 head=$(cat '{head}')\n\
                 state=$(cat '{state}')\n\
                 printf '{{\"state\":\"%s\",\"headRefOid\":\"%s\"}}\\n' \"$state\" \"$head\"\n\
                 exit 0\n\
             fi\n\
             if [ \"$1\" = 'api' ] && [ \"$2\" = '--hostname' ] && [ \"$3\" = 'github.com' ] && [ \"$4\" = 'repos/owner/repo/pulls/42/reviews' ] && [ \"$5\" = '--method' ] && [ \"$6\" = 'POST' ] && [ \"$7\" = '--input' ] && [ \"$8\" = '-' ]; then\n\
                 code=$(cat '{status}')\n\
                 if [ \"$code\" = '403' ]; then\n\
                     printf 'gh: Resource not accessible by integration (HTTP 403)\\n' >&2\n\
                     exit 1\n\
                 fi\n\
                 payload=$(cat)\n\
                 printf '%s\\n' \"$payload\" >> '{posts}'\n\
                 printf '{{\"html_url\":\"{REVIEW_URL}\"}}\\n'\n\
                 exit 0\n\
             fi\n\
             printf 'unexpected gh args: %s\\n' \"$*\" >&2\n\
             exit 2\n",
            head = head_file.display(),
            state = state_file.display(),
            posts = posts_file.display(),
            status = status_file.display(),
        );
        let gh = bin.join("gh");
        fs::write(&gh, gh_script).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();

        let current_path = env::var_os("PATH").unwrap_or_default();
        let path =
            env::join_paths(std::iter::once(bin).chain(env::split_paths(&current_path))).unwrap();
        let test_name =
            "ack::tests::fake_gh_inspects_posts_comment_review_and_detects_moved_head_and_errors";
        let ran = Command::new(env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env("PATH", path)
            .env(
                INNER,
                format!(
                    "{}\n{}\n{}\n{}\n{}",
                    work.display(),
                    head_file.display(),
                    state_file.display(),
                    posts_file.display(),
                    status_file.display()
                ),
            )
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&ran.stdout);
        let stderr = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
        assert!(
            stdout.contains("1 passed"),
            "stdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

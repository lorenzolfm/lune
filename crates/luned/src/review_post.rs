use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
pub use lune_domain::reviews::ReviewLink;
use lune_domain::reviews::{
    CommentCounts, DiffSide, FINDINGS_MAX, FindingBody, FindingId, FindingSummary, LineSpan,
    PendingPost, REVIEW_JSON_BYTES_MAX, REVIEW_JSON_FILE, ReportDigest, ReviewFinding, ReviewPath,
    ReviewReport, THREAD_REPLIES_MAX, ThreadReply, pr_reviews_dir, review_dir,
};
use lune_protocol::github::{GitHubPullPage, PullPage, WorkNumber};
use lune_protocol::status::RefusalScope;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::{Builder as TempFileBuilder, NamedTempFile};
use tonic::Code;

use crate::api::{
    InspectReviewPostRequest, InspectReviewPostResponse, On, PostHeadPolicy as ApiPostHeadPolicy,
    PostReviewCommentsRequest, PostReviewCommentsResponse, ReviewDiffSide, ReviewPostCandidate,
    ReviewReplyCandidate, post_review_comments_response,
};
use crate::flows::store;
use crate::journal::{Kind, Noted};
use crate::links::Link;
use crate::program::{self, Ran, Wanted};
use crate::{git, log, state};

pub const GH: Duration = Duration::from_mins(1);

const GIT: Duration = Duration::from_secs(30);

pub const INSPECTING: Duration = GH.saturating_add(GIT);

pub const POSTING: Duration = GH.saturating_mul(3).saturating_add(GIT);

pub const SHORT_SHA_BYTES: usize = 12;

pub const REVIEW_EVENT: &str = "COMMENT";

pub const REVIEW_DIRS_MAX: usize = 256;

pub const POSTED_COMMENTS_MAX: usize = FINDINGS_MAX * 4;

const REVIEW_COMMENT_PAGES_MAX: usize = 64;

const GITHUB_API_ERRORS_MAX: usize = 4;

const REPLY_WORKERS_MAX: usize = 4;

pub const SAVE_WARNING_BYTES_MAX: usize = 2048;

const GH_UNAUTHENTICATED: i32 = 4;
const GH_HOSTNAME: &str = "github.com";

const _: () = assert!(GH.as_secs() > 0);
const _: () = assert!(INSPECTING.as_secs() > GH.as_secs());
const _: () = assert!(POSTING.as_secs() > GH.saturating_mul(3).as_secs());
const _: () = assert!(SHORT_SHA_BYTES > 0);
const _: () = assert!(SHORT_SHA_BYTES <= 40);
const _: () = assert!(REVIEW_DIRS_MAX > 0);
const _: () = assert!(POSTED_COMMENTS_MAX >= FINDINGS_MAX);
const _: () = assert!(REVIEW_COMMENT_PAGES_MAX > 0);
const _: () = assert!(GITHUB_API_ERRORS_MAX > 0);
const _: () = assert!(REPLY_WORKERS_MAX >= 1);
const _: () = assert!(REPLY_WORKERS_MAX <= THREAD_REPLIES_MAX);
const _: () = assert!(SAVE_WARNING_BYTES_MAX > 0);

#[must_use]
pub fn short_sha(oid: &GitOid) -> &str {
    let raw = oid.as_str();
    assert!(raw.len() >= SHORT_SHA_BYTES);
    &raw[..SHORT_SHA_BYTES]
}

pub fn parse_pull_link(raw: &str) -> Result<GitHubPullPage, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("give a GitHub pull request link".to_owned());
    }
    if let Ok(page) = PullPage::parse(trimmed) {
        return GitHubPullPage::of(page);
    }
    if let Some(link) = Link::parse(trimmed)
        && let WorkNumber::Pull(_) = link.label()
        && let Some(page) = link.pull_page()
    {
        return Ok(page);
    }
    Err(format!("{trimmed:?} is not a GitHub pull request link"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostHeadPolicy {
    RequireCurrent,
    AllowOutdated,
}

impl PostHeadPolicy {
    #[must_use]
    pub const fn to_api(self) -> ApiPostHeadPolicy {
        match self {
            PostHeadPolicy::RequireCurrent => ApiPostHeadPolicy::RequireCurrent,
            PostHeadPolicy::AllowOutdated => ApiPostHeadPolicy::AllowOutdated,
        }
    }

    pub fn of_api(raw: i32) -> Result<PostHeadPolicy, String> {
        match ApiPostHeadPolicy::try_from(raw) {
            Ok(ApiPostHeadPolicy::RequireCurrent) => Ok(PostHeadPolicy::RequireCurrent),
            Ok(ApiPostHeadPolicy::AllowOutdated) => Ok(PostHeadPolicy::AllowOutdated),
            Ok(ApiPostHeadPolicy::Unspecified) | Err(_) => {
                Err(format!("unknown post head policy {raw}"))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedHead {
    reviewed: GitOid,
    live: GitOid,
}

impl MovedHead {
    pub fn new(reviewed: GitOid, live: GitOid) -> Result<MovedHead, String> {
        if reviewed == live {
            return Err("moved head requires distinct reviewed and live commits".to_owned());
        }
        Ok(MovedHead { reviewed, live })
    }

    #[must_use]
    pub fn reviewed(&self) -> &GitOid {
        &self.reviewed
    }

    #[must_use]
    pub fn live(&self) -> &GitOid {
        &self.live
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadState {
    Current(GitOid),
    Moved(MovedHead),
}

impl HeadState {
    #[must_use]
    pub fn of(reviewed: GitOid, live: GitOid) -> HeadState {
        if reviewed == live {
            HeadState::Current(reviewed)
        } else {
            HeadState::Moved(MovedHead { reviewed, live })
        }
    }

    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        match self {
            HeadState::Current(head) => head,
            HeadState::Moved(moved) => moved.reviewed(),
        }
    }

    #[must_use]
    pub fn live_head(&self) -> &GitOid {
        match self {
            HeadState::Current(head) => head,
            HeadState::Moved(moved) => moved.live(),
        }
    }

    #[must_use]
    pub const fn is_moved(&self) -> bool {
        matches!(self, HeadState::Moved(_))
    }

    #[must_use]
    pub const fn post_policy(&self) -> PostHeadPolicy {
        match self {
            HeadState::Current(_) => PostHeadPolicy::RequireCurrent,
            HeadState::Moved(_) => PostHeadPolicy::AllowOutdated,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostCandidate {
    id: FindingId,
    path: ReviewPath,
    span: LineSpan,
    side: DiffSide,
    summary: FindingSummary,
    body: FindingBody,
}

impl PostCandidate {
    #[must_use]
    pub fn new(
        id: FindingId,
        path: ReviewPath,
        span: LineSpan,
        side: DiffSide,
        summary: FindingSummary,
        body: FindingBody,
    ) -> PostCandidate {
        PostCandidate {
            id,
            path,
            span,
            side,
            summary,
            body,
        }
    }

    #[must_use]
    pub fn id(&self) -> &FindingId {
        &self.id
    }

    #[must_use]
    pub fn path(&self) -> &ReviewPath {
        &self.path
    }

    #[must_use]
    pub const fn span(&self) -> LineSpan {
        self.span
    }

    #[must_use]
    pub const fn line(&self) -> NonZeroU32 {
        self.span.line()
    }

    #[must_use]
    pub const fn start_line(&self) -> Option<NonZeroU32> {
        self.span.start_line()
    }

    #[must_use]
    pub const fn side(&self) -> DiffSide {
        self.side
    }

    #[must_use]
    pub fn summary(&self) -> &FindingSummary {
        &self.summary
    }

    #[must_use]
    pub fn body(&self) -> &FindingBody {
        &self.body
    }

    fn from_postable(finding: &ReviewFinding) -> PostCandidate {
        assert!(finding.is_postable());
        let body = finding
            .comment_body()
            .expect("every postable finding is a comment with a body")
            .clone();
        PostCandidate {
            id: finding.id().clone(),
            path: finding.path().clone(),
            span: finding.span(),
            side: finding.side(),
            summary: finding.summary().clone(),
            body,
        }
    }

    #[must_use]
    pub fn to_api(&self) -> ReviewPostCandidate {
        ReviewPostCandidate {
            id: self.id.as_str().to_owned(),
            path: self.path.as_str().to_owned(),
            line: self.span.line().get(),
            start_line: self.span.start_line().map(NonZeroU32::get),
            side: diff_side_to_api(self.side).into(),
            summary: self.summary.as_str().to_owned(),
            body: self.body.as_str().to_owned(),
        }
    }

    pub fn of_api(raw: &ReviewPostCandidate) -> Result<PostCandidate, String> {
        let id = FindingId::parse(&raw.id)?;
        let path = ReviewPath::parse(&raw.path)?;
        let line = NonZeroU32::new(raw.line)
            .ok_or_else(|| format!("candidate {id}: line must be positive"))?;
        let start_line = raw
            .start_line
            .map(|start| {
                NonZeroU32::new(start)
                    .ok_or_else(|| format!("candidate {id}: start_line must be positive"))
            })
            .transpose()?;
        let span =
            LineSpan::of(line, start_line).map_err(|why| format!("candidate {id}: {why}"))?;
        let side = diff_side_of_api(raw.side)?;
        let summary =
            FindingSummary::parse(&raw.summary).map_err(|why| format!("candidate {id}: {why}"))?;
        let body = FindingBody::parse(&raw.body).map_err(|why| format!("candidate {id}: {why}"))?;
        Ok(PostCandidate {
            id,
            path,
            span,
            side,
            summary,
            body,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostCandidates(Vec<PostCandidate>);

impl PostCandidates {
    pub fn new(candidates: Vec<PostCandidate>) -> Result<PostCandidates, String> {
        if candidates.is_empty() {
            return Err("candidates must not be empty".to_owned());
        }
        PostCandidates::from_vec(candidates)
    }

    #[must_use]
    pub fn empty() -> PostCandidates {
        PostCandidates(Vec::new())
    }

    pub fn from_vec(candidates: Vec<PostCandidate>) -> Result<PostCandidates, String> {
        if candidates.len() > FINDINGS_MAX {
            return Err(format!(
                "listed {} candidates, exceeding {FINDINGS_MAX}",
                candidates.len()
            ));
        }
        let mut seen = BTreeSet::new();
        for candidate in &candidates {
            if !seen.insert(candidate.id().as_str()) {
                return Err(format!(
                    "duplicate candidate id {:?}",
                    candidate.id().as_str()
                ));
            }
        }
        Ok(PostCandidates(candidates))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn as_slice(&self) -> &[PostCandidate] {
        &self.0
    }

    pub fn iter(&self) -> std::slice::Iter<'_, PostCandidate> {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a PostCandidates {
    type Item = &'a PostCandidate;
    type IntoIter = std::slice::Iter<'a, PostCandidate>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

const fn diff_side_to_api(side: DiffSide) -> ReviewDiffSide {
    match side {
        DiffSide::Right => ReviewDiffSide::Right,
        DiffSide::Left => ReviewDiffSide::Left,
    }
}

fn diff_side_of_api(raw: i32) -> Result<DiffSide, String> {
    match ReviewDiffSide::try_from(raw) {
        Ok(ReviewDiffSide::Right) => Ok(DiffSide::Right),
        Ok(ReviewDiffSide::Left) => Ok(DiffSide::Left),
        Ok(ReviewDiffSide::Unspecified) | Err(_) => Err(format!("unknown diff side {raw}")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    page: GitHubPullPage,
    dir: Option<Dir>,
}

impl Inspection {
    #[must_use]
    pub fn new(page: GitHubPullPage, dir: Option<Dir>) -> Inspection {
        Inspection { page, dir }
    }

    #[must_use]
    pub fn page(&self) -> &GitHubPullPage {
        &self.page
    }

    #[must_use]
    pub fn dir(&self) -> Option<&Dir> {
        self.dir.as_ref()
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>) -> InspectReviewPostRequest {
        InspectReviewPostRequest {
            on,
            url: self.page.url().to_owned(),
            dir: self.dir.as_ref().map(|dir| dir.as_str().to_owned()),
        }
    }

    pub fn of(request: InspectReviewPostRequest) -> Result<(Option<On>, Inspection), String> {
        let page = parse_pull_link(&request.url)?;
        let dir = request.dir.map(|raw| Dir::parse(&raw)).transpose()?;
        Ok((request.on, Inspection { page, dir }))
    }

    #[must_use]
    pub fn inspect_while(&self, wanted: &Wanted) -> Option<Result<InspectedReviewPost, String>> {
        let state_dir = match state::folder() {
            Ok(dir) => dir,
            Err(why) => return Some(Err(why.to_string())),
        };
        inspect_at_while(&state_dir, &self.page, self.dir.as_ref(), wanted)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyCandidate {
    id: FindingId,
    comment_id: NonZeroU64,
    path: Option<ReviewPath>,
    line: Option<NonZeroU32>,
    body: FindingBody,
}

impl ReplyCandidate {
    #[must_use]
    pub fn new(
        id: FindingId,
        comment_id: NonZeroU64,
        path: Option<ReviewPath>,
        line: Option<NonZeroU32>,
        body: FindingBody,
    ) -> ReplyCandidate {
        ReplyCandidate {
            id,
            comment_id,
            path,
            line,
            body,
        }
    }

    #[must_use]
    pub fn id(&self) -> &FindingId {
        &self.id
    }

    #[must_use]
    pub const fn comment_id(&self) -> NonZeroU64 {
        self.comment_id
    }

    #[must_use]
    pub fn path(&self) -> Option<&ReviewPath> {
        self.path.as_ref()
    }

    #[must_use]
    pub const fn line(&self) -> Option<NonZeroU32> {
        self.line
    }

    #[must_use]
    pub fn body(&self) -> &FindingBody {
        &self.body
    }

    fn from_postable(reply: &ThreadReply) -> ReplyCandidate {
        assert!(reply.is_postable());
        let body = reply
            .body()
            .expect("every postable reply has a body")
            .clone();
        ReplyCandidate {
            id: reply.id().clone(),
            comment_id: reply.comment_id(),
            path: Some(reply.path().clone()),
            line: reply.line(),
            body,
        }
    }

    #[must_use]
    pub fn to_api(&self) -> ReviewReplyCandidate {
        ReviewReplyCandidate {
            id: self.id.as_str().to_owned(),
            comment_id: self.comment_id.get(),
            path: self
                .path
                .as_ref()
                .map(|path| path.as_str().to_owned())
                .unwrap_or_default(),
            line: self.line.map(NonZeroU32::get),
            body: self.body.as_str().to_owned(),
        }
    }

    pub fn of_api(raw: &ReviewReplyCandidate) -> Result<ReplyCandidate, String> {
        let id = FindingId::parse(&raw.id)?;
        let comment_id = NonZeroU64::new(raw.comment_id)
            .ok_or_else(|| format!("reply {id}: comment_id must be positive"))?;
        let path = if raw.path.trim().is_empty() {
            None
        } else {
            Some(ReviewPath::parse(&raw.path).map_err(|why| format!("reply {id}: {why}"))?)
        };
        let line = raw
            .line
            .map(|line| {
                NonZeroU32::new(line).ok_or_else(|| format!("reply {id}: line must be positive"))
            })
            .transpose()?;
        let body = FindingBody::parse(&raw.body).map_err(|why| format!("reply {id}: {why}"))?;
        Ok(ReplyCandidate {
            id,
            comment_id,
            path,
            line,
            body,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyToPost {
    page: GitHubPullPage,
    head: HeadState,
    digest: ReportDigest,
    candidates: PostCandidates,
    replies: Vec<ReplyCandidate>,
    counts: CommentCounts,
    already_posted_replies: u32,
}

impl ReadyToPost {
    pub fn new(
        page: GitHubPullPage,
        head: HeadState,
        digest: ReportDigest,
        candidates: PostCandidates,
        counts: CommentCounts,
    ) -> Result<ReadyToPost, String> {
        ReadyToPost::with_replies(page, head, digest, candidates, Vec::new(), counts, 0)
    }

    pub fn with_replies(
        page: GitHubPullPage,
        head: HeadState,
        digest: ReportDigest,
        candidates: PostCandidates,
        replies: Vec<ReplyCandidate>,
        counts: CommentCounts,
        already_posted_replies: u32,
    ) -> Result<ReadyToPost, String> {
        validate_comment_totals(candidates.len(), counts)?;
        validate_reply_totals(&replies, already_posted_replies)?;
        if candidates.is_empty() && replies.is_empty() {
            return Err("candidates and replies must not both be empty".to_owned());
        }
        Ok(ReadyToPost {
            page,
            head,
            digest,
            candidates,
            replies,
            counts,
            already_posted_replies,
        })
    }

    #[must_use]
    pub fn page(&self) -> &GitHubPullPage {
        &self.page
    }

    #[must_use]
    pub fn head(&self) -> &HeadState {
        &self.head
    }

    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        self.head.reviewed_head()
    }

    #[must_use]
    pub fn live_head(&self) -> &GitOid {
        self.head.live_head()
    }

    #[must_use]
    pub const fn head_moved(&self) -> bool {
        self.head.is_moved()
    }

    #[must_use]
    pub fn digest(&self) -> &ReportDigest {
        &self.digest
    }

    #[must_use]
    pub fn candidates(&self) -> &PostCandidates {
        &self.candidates
    }

    #[must_use]
    pub fn replies(&self) -> &[ReplyCandidate] {
        &self.replies
    }

    #[must_use]
    pub const fn counts(&self) -> CommentCounts {
        self.counts
    }

    #[must_use]
    pub const fn already_posted_replies(&self) -> u32 {
        self.already_posted_replies
    }

    #[must_use]
    pub fn total_items(&self) -> usize {
        self.candidates.len() + self.replies.len()
    }

    #[must_use]
    pub fn submission(&self, dir: Option<Dir>) -> Submission {
        Submission::new(
            self.page.clone(),
            dir,
            self.reviewed_head().clone(),
            self.head.post_policy(),
            self.digest.clone(),
        )
    }

    pub fn with_moved_head(mut self, moved: MovedHead) -> Result<ReadyToPost, String> {
        if moved.reviewed() != self.reviewed_head() {
            return Err(format!(
                "moved head reviewed commit ({}) disagrees with {}",
                moved.reviewed(),
                self.reviewed_head()
            ));
        }
        self.head = HeadState::Moved(moved);
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectedReviewPost {
    NothingToPost {
        page: GitHubPullPage,
        head: HeadState,
        digest: ReportDigest,
        counts: CommentCounts,
        already_posted_replies: u32,
    },
    Ready(ReadyToPost),
}

impl InspectedReviewPost {
    #[must_use]
    pub fn page(&self) -> &GitHubPullPage {
        match self {
            InspectedReviewPost::NothingToPost { page, .. } => page,
            InspectedReviewPost::Ready(ready) => ready.page(),
        }
    }

    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        match self {
            InspectedReviewPost::NothingToPost { head, .. } => head.reviewed_head(),
            InspectedReviewPost::Ready(ready) => ready.reviewed_head(),
        }
    }

    #[must_use]
    pub fn live_head(&self) -> &GitOid {
        match self {
            InspectedReviewPost::NothingToPost { head, .. } => head.live_head(),
            InspectedReviewPost::Ready(ready) => ready.live_head(),
        }
    }

    #[must_use]
    pub const fn head_moved(&self) -> bool {
        match self {
            InspectedReviewPost::NothingToPost { head, .. } => head.is_moved(),
            InspectedReviewPost::Ready(ready) => ready.head_moved(),
        }
    }

    #[must_use]
    pub fn answer(self) -> InspectReviewPostResponse {
        match self {
            InspectedReviewPost::NothingToPost {
                head,
                digest,
                counts,
                already_posted_replies,
                ..
            } => InspectReviewPostResponse {
                reviewed_head: head.reviewed_head().to_string(),
                live_head: head.live_head().to_string(),
                candidates: Vec::new(),
                already_posted_count: counts.already_posted,
                skipped_count: counts.skipped,
                report_digest: digest.to_string(),
                replies: Vec::new(),
                already_posted_replies_count: already_posted_replies,
            },
            InspectedReviewPost::Ready(ready) => InspectReviewPostResponse {
                reviewed_head: ready.reviewed_head().to_string(),
                live_head: ready.live_head().to_string(),
                candidates: ready.candidates.iter().map(PostCandidate::to_api).collect(),
                already_posted_count: ready.counts.already_posted,
                skipped_count: ready.counts.skipped,
                report_digest: ready.digest.to_string(),
                replies: ready.replies.iter().map(ReplyCandidate::to_api).collect(),
                already_posted_replies_count: ready.already_posted_replies,
            },
        }
    }

    pub fn of(
        page: GitHubPullPage,
        response: &InspectReviewPostResponse,
    ) -> Result<InspectedReviewPost, String> {
        let reviewed_head = GitOid::parse(&response.reviewed_head)
            .map_err(|why| format!("reviewed_head: {why}"))?;
        let live_head =
            GitOid::parse(&response.live_head).map_err(|why| format!("live_head: {why}"))?;
        let digest = ReportDigest::parse(&response.report_digest)
            .map_err(|why| format!("report_digest: {why}"))?;
        let head = HeadState::of(reviewed_head, live_head);
        let counts = CommentCounts {
            already_posted: response.already_posted_count,
            skipped: response.skipped_count,
        };
        let already_posted_replies = response.already_posted_replies_count;
        validate_comment_totals(response.candidates.len(), counts)?;
        let mut decoded_replies = Vec::with_capacity(response.replies.len());
        for raw in &response.replies {
            decoded_replies.push(ReplyCandidate::of_api(raw)?);
        }
        validate_reply_totals(&decoded_replies, already_posted_replies)?;
        if response.candidates.is_empty() && decoded_replies.is_empty() {
            return Ok(InspectedReviewPost::NothingToPost {
                page,
                head,
                digest,
                counts,
                already_posted_replies,
            });
        }
        let mut decoded = Vec::with_capacity(response.candidates.len());
        for raw in &response.candidates {
            decoded.push(PostCandidate::of_api(raw)?);
        }
        let candidates = PostCandidates::from_vec(decoded).map_err(|why| format!("luned {why}"))?;
        let ready = ReadyToPost::with_replies(
            page,
            head,
            digest,
            candidates,
            decoded_replies,
            counts,
            already_posted_replies,
        )?;
        Ok(InspectedReviewPost::Ready(ready))
    }
}

fn validate_comment_totals(candidates_len: usize, counts: CommentCounts) -> Result<(), String> {
    if candidates_len > FINDINGS_MAX {
        return Err(format!(
            "luned listed {candidates_len} candidates, exceeding {FINDINGS_MAX}"
        ));
    }
    let already_posted = usize::try_from(counts.already_posted)
        .map_err(|_| "already_posted_count out of range".to_owned())?;
    let skipped =
        usize::try_from(counts.skipped).map_err(|_| "skipped_count out of range".to_owned())?;
    let total_comments = candidates_len
        .saturating_add(already_posted)
        .saturating_add(skipped);
    if total_comments > FINDINGS_MAX {
        return Err(format!(
            "luned reported {total_comments} comment findings, exceeding {FINDINGS_MAX}"
        ));
    }
    Ok(())
}

fn validate_reply_totals(
    replies: &[ReplyCandidate],
    already_posted_replies: u32,
) -> Result<(), String> {
    if replies.len() > THREAD_REPLIES_MAX {
        return Err(format!(
            "luned listed {} replies, exceeding {THREAD_REPLIES_MAX}",
            replies.len()
        ));
    }
    let mut seen = BTreeSet::new();
    let mut seen_comments = BTreeSet::new();
    for reply in replies {
        if !seen.insert(reply.id().as_str()) {
            return Err(format!(
                "luned duplicate reply id {:?}",
                reply.id().as_str()
            ));
        }
        if !seen_comments.insert(reply.comment_id()) {
            return Err(format!(
                "luned duplicate reply comment_id {}",
                reply.comment_id()
            ));
        }
    }
    let already = usize::try_from(already_posted_replies)
        .map_err(|_| "already_posted_replies_count out of range".to_owned())?;
    let total = replies.len().saturating_add(already);
    if total > THREAD_REPLIES_MAX {
        return Err(format!(
            "luned reported {total} thread replies, exceeding {THREAD_REPLIES_MAX}"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    page: GitHubPullPage,
    dir: Option<Dir>,
    reviewed_head: GitOid,
    head_policy: PostHeadPolicy,
    digest: ReportDigest,
}

impl Submission {
    #[must_use]
    pub fn new(
        page: GitHubPullPage,
        dir: Option<Dir>,
        reviewed_head: GitOid,
        head_policy: PostHeadPolicy,
        digest: ReportDigest,
    ) -> Submission {
        Submission {
            page,
            dir,
            reviewed_head,
            head_policy,
            digest,
        }
    }

    #[must_use]
    pub fn page(&self) -> &GitHubPullPage {
        &self.page
    }

    #[must_use]
    pub fn dir(&self) -> Option<&Dir> {
        self.dir.as_ref()
    }

    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        &self.reviewed_head
    }

    #[must_use]
    pub const fn head_policy(&self) -> PostHeadPolicy {
        self.head_policy
    }

    #[must_use]
    pub fn digest(&self) -> &ReportDigest {
        &self.digest
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>) -> PostReviewCommentsRequest {
        PostReviewCommentsRequest {
            on,
            url: self.page.url().to_owned(),
            dir: self.dir.as_ref().map(|dir| dir.as_str().to_owned()),
            reviewed_head: self.reviewed_head.as_str().to_owned(),
            head_policy: self.head_policy.to_api().into(),
            report_digest: self.digest.as_str().to_owned(),
        }
    }

    pub fn of(request: PostReviewCommentsRequest) -> Result<(Option<On>, Submission), String> {
        let page = parse_pull_link(&request.url)?;
        let dir = request.dir.map(|raw| Dir::parse(&raw)).transpose()?;
        let reviewed_head =
            GitOid::parse(&request.reviewed_head).map_err(|why| format!("reviewed_head: {why}"))?;
        let head_policy = PostHeadPolicy::of_api(request.head_policy)?;
        let digest = ReportDigest::parse(&request.report_digest)
            .map_err(|why| format!("report_digest: {why}"))?;
        Ok((
            request.on,
            Submission {
                page,
                dir,
                reviewed_head,
                head_policy,
                digest,
            },
        ))
    }

    pub fn post(&self) -> Result<PostOutcome, Unposted> {
        let state_dir = state::folder().map_err(|why| Unposted::Refused(why.to_string()))?;
        post_at(
            &state_dir,
            &self.page,
            self.dir.as_ref(),
            &self.reviewed_head,
            self.head_policy,
            &self.digest,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostedCount(NonZeroU32);

impl PostedCount {
    pub fn of(count: u32) -> Result<PostedCount, String> {
        let non_zero =
            NonZeroU32::new(count).ok_or_else(|| "luned reported 0 posted comments".to_owned())?;
        if usize::try_from(count).is_ok_and(|n| n <= FINDINGS_MAX + THREAD_REPLIES_MAX) {
            Ok(PostedCount(non_zero))
        } else {
            Err(format!(
                "luned reported {count} posted items, exceeding {}",
                FINDINGS_MAX + THREAD_REPLIES_MAX
            ))
        }
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveWarning(String);

impl SaveWarning {
    pub fn parse(raw: &str) -> Result<SaveWarning, String> {
        if raw.trim().is_empty() {
            return Err("save_warning must not be empty".to_owned());
        }
        if raw.len() > SAVE_WARNING_BYTES_MAX {
            return Err(format!(
                "save_warning exceeds {SAVE_WARNING_BYTES_MAX} bytes"
            ));
        }
        if raw.as_bytes().contains(&0) {
            return Err("save_warning must not contain NUL bytes".to_owned());
        }
        Ok(SaveWarning(raw.to_owned()))
    }

    fn clamped(text: &str) -> SaveWarning {
        let cleaned = text.replace('\0', "\u{FFFD}");
        let bounded = if cleaned.len() <= SAVE_WARNING_BYTES_MAX {
            cleaned
        } else {
            let end = cleaned.floor_char_boundary(SAVE_WARNING_BYTES_MAX);
            cleaned[..end].to_owned()
        };
        assert_ne!(bounded.trim(), "");
        assert!(bounded.len() <= SAVE_WARNING_BYTES_MAX);
        SaveWarning(bounded)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SaveWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedReview {
    page: GitHubPullPage,
    reviewed_head: GitOid,
    review_url: ReviewLink,
    comments_count: u32,
    replies_count: u32,
    posted_count: PostedCount,
    save_warning: Option<SaveWarning>,
}

impl PostedReview {
    #[must_use]
    pub fn new(
        page: GitHubPullPage,
        reviewed_head: GitOid,
        review_url: ReviewLink,
        posted_count: PostedCount,
        save_warning: Option<SaveWarning>,
    ) -> PostedReview {
        assert!(review_url.belongs_to(&page));
        PostedReview {
            page,
            reviewed_head,
            review_url,
            comments_count: posted_count.get(),
            replies_count: 0,
            posted_count,
            save_warning,
        }
    }

    pub fn with_counts(
        page: GitHubPullPage,
        reviewed_head: GitOid,
        review_url: ReviewLink,
        comments_count: u32,
        replies_count: u32,
        save_warning: Option<SaveWarning>,
    ) -> Result<PostedReview, String> {
        assert!(review_url.belongs_to(&page));
        if usize::try_from(comments_count).map_or(true, |n| n > FINDINGS_MAX) {
            return Err(format!(
                "luned reported {comments_count} posted comments, exceeding {FINDINGS_MAX}"
            ));
        }
        if usize::try_from(replies_count).map_or(true, |n| n > THREAD_REPLIES_MAX) {
            return Err(format!(
                "luned reported {replies_count} posted replies, exceeding {THREAD_REPLIES_MAX}"
            ));
        }
        let total = comments_count
            .checked_add(replies_count)
            .ok_or_else(|| "posted count overflow".to_owned())?;
        let posted_count = PostedCount::of(total)?;
        Ok(PostedReview {
            page,
            reviewed_head,
            review_url,
            comments_count,
            replies_count,
            posted_count,
            save_warning,
        })
    }

    #[must_use]
    pub fn page(&self) -> &GitHubPullPage {
        &self.page
    }

    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        &self.reviewed_head
    }

    #[must_use]
    pub fn review_url(&self) -> &ReviewLink {
        &self.review_url
    }

    #[must_use]
    pub const fn posted_count(&self) -> PostedCount {
        self.posted_count
    }

    #[must_use]
    pub const fn comments_count(&self) -> u32 {
        self.comments_count
    }

    #[must_use]
    pub const fn replies_count(&self) -> u32 {
        self.replies_count
    }

    #[must_use]
    pub fn save_warning(&self) -> Option<&SaveWarning> {
        self.save_warning.as_ref()
    }

    #[must_use]
    pub fn said(&self) -> String {
        format!(
            "review posted on {} at {}: {}",
            self.page.url(),
            self.review_url.url(),
            self.counted()
        )
    }

    #[must_use]
    pub fn noted(&self, dir: Option<&Dir>) -> Noted {
        let noted = Noted::of(Kind::ReviewPosted)
            .pr(self.page.url())
            .detail(&format!("{} at {}", self.counted(), self.review_url.url()));
        match dir {
            Some(dir) => noted.worktree(dir.as_str()),
            None => noted,
        }
    }

    fn counted(&self) -> String {
        format!(
            "{} comment(s), {} reply(ies)",
            self.comments_count, self.replies_count
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostOutcome {
    Posted(PostedReview),
    HeadMoved(MovedHead),
    Changed,
}

impl PostOutcome {
    #[must_use]
    pub fn answer(self) -> PostReviewCommentsResponse {
        match self {
            PostOutcome::Posted(posted) => PostReviewCommentsResponse {
                outcome: Some(post_review_comments_response::Outcome::Posted(
                    post_review_comments_response::Posted {
                        review_url: posted.review_url.url().to_owned(),
                        posted_count: posted.comments_count,
                        save_warning: posted.save_warning.map(|w| w.as_str().to_owned()),
                        posted_replies_count: posted.replies_count,
                    },
                )),
            },
            PostOutcome::HeadMoved(moved) => PostReviewCommentsResponse {
                outcome: Some(post_review_comments_response::Outcome::HeadMoved(
                    post_review_comments_response::HeadMoved {
                        reviewed_head: moved.reviewed().to_string(),
                        live_head: moved.live().to_string(),
                    },
                )),
            },
            PostOutcome::Changed => PostReviewCommentsResponse {
                outcome: Some(post_review_comments_response::Outcome::Changed(())),
            },
        }
    }

    pub fn of(
        page: GitHubPullPage,
        reviewed_head: GitOid,
        head_policy: PostHeadPolicy,
        response: PostReviewCommentsResponse,
    ) -> Result<PostOutcome, String> {
        match response.outcome {
            Some(post_review_comments_response::Outcome::Posted(posted)) => {
                let review_url = ReviewLink::parse_for_pull(&posted.review_url, &page)?;
                let save_warning = posted
                    .save_warning
                    .as_deref()
                    .map(SaveWarning::parse)
                    .transpose()?;
                let review = PostedReview::with_counts(
                    page,
                    reviewed_head,
                    review_url,
                    posted.posted_count,
                    posted.posted_replies_count,
                    save_warning,
                )?;
                Ok(PostOutcome::Posted(review))
            }
            Some(post_review_comments_response::Outcome::HeadMoved(moved)) => {
                if head_policy == PostHeadPolicy::AllowOutdated {
                    return Err("luned reported head moved despite AllowOutdated policy".to_owned());
                }
                let returned_reviewed = GitOid::parse(&moved.reviewed_head)
                    .map_err(|why| format!("reviewed_head: {why}"))?;
                let live_head =
                    GitOid::parse(&moved.live_head).map_err(|why| format!("live_head: {why}"))?;
                if returned_reviewed != reviewed_head {
                    return Err(format!(
                        "luned returned reviewed_head {returned_reviewed}, expected {reviewed_head}"
                    ));
                }
                let moved = MovedHead::new(reviewed_head, live_head)
                    .map_err(|_| "luned reported head moved with identical commits".to_owned())?;
                Ok(PostOutcome::HeadMoved(moved))
            }
            Some(post_review_comments_response::Outcome::Changed(())) => Ok(PostOutcome::Changed),
            None => Err("luned omitted PostReviewComments outcome".to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unposted {
    Refused(String),
    InDoubt(String),
}

impl Unposted {
    #[must_use]
    pub fn of(said: String, code: Option<Code>) -> Unposted {
        match code {
            Some(code) if RefusalScope::Filings.is_refusal_i32(code as i32) => {
                Unposted::Refused(said)
            }
            _ => Unposted::InDoubt(said),
        }
    }
}

impl fmt::Display for Unposted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unposted::Refused(why) | Unposted::InDoubt(why) => f.write_str(why),
        }
    }
}

pub fn inspect_at(
    state_dir: &Path,
    page: &GitHubPullPage,
    dir: Option<&Dir>,
) -> Result<InspectedReviewPost, String> {
    let wanted = Wanted::always();
    inspect_at_while(state_dir, page, dir, &wanted)
        .expect("Wanted::always never cancels inspection")
}

#[must_use]
pub fn inspect_at_while(
    state_dir: &Path,
    page: &GitHubPullPage,
    dir: Option<&Dir>,
    wanted: &Wanted,
) -> Option<Result<InspectedReviewPost, String>> {
    let live_head = match fetch_live_head_while(page, dir, wanted)? {
        Ok(head) => head,
        Err(why) => return Some(Err(why)),
    };
    let (reviewed_head, _path, report) =
        match locate_review_report(state_dir, page, &live_head, dir) {
            Ok(found) => found,
            Err(why) => return Some(Err(why)),
        };
    if report.mode().is_own_pr() {
        return Some(Err(
            "this review is on your own pull request — fix the picked findings locally instead of posting comments"
                .to_owned(),
        ));
    }
    if report.pending_post().is_some() {
        return Some(Err(pending_post_message(page, &reviewed_head)));
    }
    let head = HeadState::of(reviewed_head, live_head);
    let digest = report.postable_digest();
    let counts = report.comment_counts();
    let already_posted_replies = report.already_posted_replies_count();
    let candidates: Vec<PostCandidate> = report
        .postable_comments()
        .map(PostCandidate::from_postable)
        .collect();
    let replies: Vec<ReplyCandidate> = report
        .postable_replies()
        .map(ReplyCandidate::from_postable)
        .collect();
    if candidates.is_empty() && replies.is_empty() {
        return Some(Ok(InspectedReviewPost::NothingToPost {
            page: page.clone(),
            head,
            digest,
            counts,
            already_posted_replies,
        }));
    }
    let candidates = match PostCandidates::from_vec(candidates) {
        Ok(candidates) => candidates,
        Err(why) => return Some(Err(why)),
    };
    match ReadyToPost::with_replies(
        page.clone(),
        head,
        digest,
        candidates,
        replies,
        counts,
        already_posted_replies,
    ) {
        Ok(ready) => Some(Ok(InspectedReviewPost::Ready(ready))),
        Err(why) => Some(Err(why)),
    }
}

pub fn post_at(
    state_dir: &Path,
    page: &GitHubPullPage,
    dir: Option<&Dir>,
    reviewed_head: &GitOid,
    head_policy: PostHeadPolicy,
    expected_digest: &ReportDigest,
) -> Result<PostOutcome, Unposted> {
    let review_folder = review_dir(state_dir, page, reviewed_head).map_err(Unposted::Refused)?;
    let review_path = review_folder.join(REVIEW_JSON_FILE);
    let _lock = acquire_review_lock(&review_folder)?;

    let mut report =
        read_review_report(&review_path, page, reviewed_head).map_err(Unposted::Refused)?;
    if report.mode().is_own_pr() {
        return Err(Unposted::Refused(
            "this review is on your own pull request — fix the picked findings locally instead of posting comments"
                .to_owned(),
        ));
    }
    if report.pending_post().is_some() {
        return Err(Unposted::Refused(pending_post_message(page, reviewed_head)));
    }
    if report.postable_digest() != *expected_digest {
        return Ok(PostOutcome::Changed);
    }

    let postable: Vec<PostCandidate> = report
        .postable_comments()
        .map(PostCandidate::from_postable)
        .collect();
    let postable_replies: Vec<ReplyCandidate> = report
        .postable_replies()
        .map(ReplyCandidate::from_postable)
        .collect();
    if postable.is_empty() && postable_replies.is_empty() {
        let CommentCounts { already_posted, .. } = report.comment_counts();
        let already_replies = report.already_posted_replies_count();
        let target = format!("{}{}", page.repository(), page.number());
        let why = if already_posted > 0 || already_replies > 0 {
            format!(
                "all {} item(s) on {target} are already posted",
                already_posted.saturating_add(already_replies)
            )
        } else {
            format!("no unposted comments or replies to post for {target}")
        };
        return Err(Unposted::Refused(why));
    }

    if head_policy == PostHeadPolicy::RequireCurrent {
        let live_head = fetch_live_head(page, dir).map_err(Unposted::Refused)?;
        if let Ok(moved) = MovedHead::new(reviewed_head.clone(), live_head) {
            return Ok(PostOutcome::HeadMoved(moved));
        }
    }

    let review_payload_file = if postable.is_empty() {
        None
    } else {
        let payload = build_review_payload(reviewed_head, &postable);
        Some(write_payload_tempfile(&payload)?)
    };

    let mut reply_payload_files = Vec::with_capacity(postable_replies.len());
    for reply in &postable_replies {
        let payload = ReplyPayload {
            body: reply.body().as_str(),
        };
        reply_payload_files.push(write_payload_tempfile(&payload)?);
    }

    let finding_ids: Vec<FindingId> = postable.iter().map(|c| c.id().clone()).collect();
    let reply_ids: Vec<FindingId> = postable_replies.iter().map(|r| r.id().clone()).collect();
    report
        .begin_post_items(finding_ids, reply_ids)
        .map_err(Unposted::Refused)?;
    write_review_report(&review_path, &report).map_err(Unposted::Refused)?;

    let mut first_review_url: Option<ReviewLink> = None;
    let mut matched_findings = BTreeMap::new();
    let mut matched_replies = BTreeMap::new();
    let mut any_posted = false;

    if let Some(payload_file) = review_payload_file.as_ref() {
        let created = match submit_review_file(page, dir, payload_file.path()) {
            Ok(created) => created,
            Err(Unposted::Refused(why)) => {
                clear_refused_pending_post(
                    &review_path,
                    page,
                    reviewed_head,
                    PostKind::Review,
                    &why,
                );
                return Err(Unposted::Refused(why));
            }
            Err(Unposted::InDoubt(why)) => return Err(Unposted::InDoubt(why)),
        };

        let review_url =
            ReviewLink::parse_for_pull(&created.html_url, page).map_err(Unposted::InDoubt)?;
        matched_findings = match created.id {
            Some(review_id) => match fetch_review_comments(page, dir, review_id) {
                Ok(comments) => match_comment_urls(&postable, &comments, page, &review_url),
                Err(why) => {
                    log::say(&format!(
                        "review posted at {}, but fetching comment URLs failed: {why}",
                        review_url.url()
                    ));
                    fallback_urls(&postable, &review_url)
                }
            },
            None => fallback_urls(&postable, &review_url),
        };
        assert_eq!(matched_findings.len(), postable.len());
        first_review_url = Some(review_url);
        any_posted = true;
    }

    if !postable_replies.is_empty() {
        let outcomes = submit_replies_with(
            &postable_replies,
            &reply_payload_files,
            |reply, payload_path| {
                submit_reply_file(page, dir, reply.comment_id().get(), payload_path)
            },
        );
        let context = ReplyPostContext {
            review_path: &review_path,
            page,
            reviewed_head,
            matched_findings: &matched_findings,
        };
        reduce_reply_outcomes(
            &context,
            &postable_replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )?;
    }

    let review_url = first_review_url.expect("at least one comment or reply was posted");
    let comments_count = u32::try_from(postable.len()).expect("FINDINGS_MAX fits in u32");
    let replies_count =
        u32::try_from(postable_replies.len()).expect("THREAD_REPLIES_MAX fits in u32");

    let save_warning = match persist_posted_items(
        &review_path,
        page,
        reviewed_head,
        &matched_findings,
        &matched_replies,
        None,
    ) {
        Ok(()) => None,
        Err(why) => {
            log::say(&format!(
                "review posted at {}, but {} could not be updated: {why}",
                review_url.url(),
                review_path.display()
            ));
            Some(SaveWarning::clamped(&format!(
                "review posted, but review.json could not be updated: {why}"
            )))
        }
    };

    let posted = PostedReview::with_counts(
        page.clone(),
        reviewed_head.clone(),
        review_url,
        comments_count,
        replies_count,
        save_warning,
    )
    .expect("posted counts are bounded and non-zero");

    Ok(PostOutcome::Posted(posted))
}

struct ReplyPostContext<'a> {
    review_path: &'a Path,
    page: &'a GitHubPullPage,
    reviewed_head: &'a GitOid,
    matched_findings: &'a BTreeMap<FindingId, ReviewLink>,
}

fn submit_replies_with<F>(
    replies: &[ReplyCandidate],
    payload_files: &[NamedTempFile],
    submit: F,
) -> Vec<Option<Result<RawCreatedReply, Unposted>>>
where
    F: Fn(&ReplyCandidate, &Path) -> Result<RawCreatedReply, Unposted> + Sync,
{
    submit_replies_with_workers(replies, payload_files, REPLY_WORKERS_MAX, submit)
}

fn submit_replies_with_workers<F>(
    replies: &[ReplyCandidate],
    payload_files: &[NamedTempFile],
    workers_max: usize,
    submit: F,
) -> Vec<Option<Result<RawCreatedReply, Unposted>>>
where
    F: Fn(&ReplyCandidate, &Path) -> Result<RawCreatedReply, Unposted> + Sync,
{
    assert_eq!(replies.len(), payload_files.len());
    assert!(replies.len() <= THREAD_REPLIES_MAX);
    assert!(workers_max >= 1);
    assert!(workers_max <= REPLY_WORKERS_MAX);

    let count = replies.len();
    let workers = count.min(workers_max);
    let next = Mutex::new(0_usize);
    let stop = AtomicBool::new(false);
    let results: Mutex<Vec<Option<Result<RawCreatedReply, Unposted>>>> =
        Mutex::new((0..count).map(|_| None).collect());

    thread::scope(|scope| {
        for _ in 0..workers {
            let next_ref = &next;
            let stop_ref = &stop;
            let results_ref = &results;
            let submit_ref = &submit;
            scope.spawn(move || {
                for _ in 0..count {
                    if stop_ref.load(Ordering::Acquire) {
                        return;
                    }
                    let index = {
                        let mut guard = next_ref.lock().unwrap_or_else(PoisonError::into_inner);
                        if stop_ref.load(Ordering::Acquire) {
                            return;
                        }
                        let at = *guard;
                        if at < count {
                            *guard = at + 1;
                            at
                        } else {
                            return;
                        }
                    };
                    let outcome = submit_ref(&replies[index], payload_files[index].path());
                    if outcome.is_err() {
                        stop_ref.store(true, Ordering::Release);
                    }
                    let mut out = results_ref.lock().unwrap_or_else(PoisonError::into_inner);
                    out[index] = Some(outcome);
                }
            });
        }
    });

    let outcomes = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(outcomes.len(), count);
    outcomes
}

fn reduce_reply_outcomes(
    context: &ReplyPostContext<'_>,
    postable_replies: &[ReplyCandidate],
    outcomes: Vec<Option<Result<RawCreatedReply, Unposted>>>,
    first_review_url: &mut Option<ReviewLink>,
    matched_replies: &mut BTreeMap<FindingId, ReviewLink>,
    any_posted: &mut bool,
) -> Result<(), Unposted> {
    assert_eq!(outcomes.len(), postable_replies.len());

    let mut in_doubt_ids = Vec::new();
    let mut first_in_doubt: Option<(FindingId, String)> = None;
    let mut first_refused: Option<(FindingId, String)> = None;

    for (reply, outcome) in postable_replies.iter().zip(outcomes) {
        let Some(outcome) = outcome else {
            continue;
        };
        match outcome {
            Ok(created) => match ReviewLink::parse_for_pull(&created.html_url, context.page) {
                Ok(reply_url) => {
                    if first_review_url.is_none() {
                        *first_review_url = Some(reply_url.clone());
                    }
                    matched_replies.insert(reply.id().clone(), reply_url);
                    *any_posted = true;
                }
                Err(why) => {
                    if let Some(fallback) = first_review_url.clone() {
                        log::say(&format!(
                            "ignoring invalid posted reply URL for {}: {why}",
                            reply.id()
                        ));
                        matched_replies.insert(reply.id().clone(), fallback);
                        *any_posted = true;
                    } else {
                        in_doubt_ids.push(reply.id().clone());
                        if first_in_doubt.is_none() {
                            first_in_doubt = Some((reply.id().clone(), why));
                        }
                    }
                }
            },
            Err(Unposted::Refused(why)) => {
                if first_refused.is_none() {
                    first_refused = Some((reply.id().clone(), why));
                }
            }
            Err(Unposted::InDoubt(why)) => {
                in_doubt_ids.push(reply.id().clone());
                if first_in_doubt.is_none() {
                    first_in_doubt = Some((reply.id().clone(), why));
                }
            }
        }
    }

    if let Some((reply_id, why)) = first_in_doubt {
        if *any_posted {
            let remaining = PendingPost::of(Vec::new(), in_doubt_ids).ok();
            if let Err(save_err) = persist_posted_items(
                context.review_path,
                context.page,
                context.reviewed_head,
                context.matched_findings,
                matched_replies,
                remaining,
            ) {
                log::say(&format!(
                    "partial review post save failed while reply {reply_id} is in doubt ({why}): {save_err}"
                ));
            }
        }
        return Err(Unposted::InDoubt(why));
    }

    if let Some((reply_id, why)) = first_refused {
        if !*any_posted {
            clear_refused_pending_post(
                context.review_path,
                context.page,
                context.reviewed_head,
                PostKind::Reply,
                &why,
            );
            return Err(Unposted::Refused(why));
        }
        if let Err(save_err) = persist_posted_items(
            context.review_path,
            context.page,
            context.reviewed_head,
            context.matched_findings,
            matched_replies,
            None,
        ) {
            log::say(&format!(
                "partial review post saved failed after reply {reply_id} was refused ({why}): {save_err}"
            ));
        }
        return Err(Unposted::InDoubt(why));
    }

    assert_eq!(matched_replies.len(), postable_replies.len());
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostKind {
    Review,
    Reply,
}

impl PostKind {
    const fn label(self) -> &'static str {
        match self {
            PostKind::Review => "review",
            PostKind::Reply => "reply",
        }
    }

    const fn tempfile_prefix(self) -> &'static str {
        match self {
            PostKind::Review => "lune-review-post-",
            PostKind::Reply => "lune-review-reply-",
        }
    }
}

trait PostPayload: Serialize {
    const KIND: PostKind;
}

fn write_payload_tempfile<T: PostPayload>(payload: &T) -> Result<NamedTempFile, Unposted> {
    let kind = T::KIND.label();
    let payload_bytes = serde_json::to_vec(payload)
        .map_err(|error| Unposted::Refused(format!("could not encode {kind} payload: {error}")))?;
    let mut payload_file = TempFileBuilder::new()
        .prefix(T::KIND.tempfile_prefix())
        .suffix(".json")
        .tempfile()
        .map_err(|error| {
            Unposted::Refused(format!("could not create temporary {kind} file: {error}"))
        })?;
    payload_file
        .write_all(&payload_bytes)
        .and_then(|()| payload_file.flush())
        .map_err(|error| {
            Unposted::Refused(format!("could not write {kind} payload file: {error}"))
        })?;
    Ok(payload_file)
}

fn clear_refused_pending_post(
    review_path: &Path,
    page: &GitHubPullPage,
    reviewed_head: &GitOid,
    kind: PostKind,
    why: &str,
) {
    let result = read_review_report(review_path, page, reviewed_head).and_then(|mut report| {
        if report.pending_post().is_none() {
            return Ok(());
        }
        report.clear_pending_post();
        write_review_report(review_path, &report)
    });
    if let Err(clear_err) = result {
        log::say(&format!(
            "{} post was refused ({why}), and clearing pending_post in {} failed: {clear_err}",
            kind.label(),
            review_path.display()
        ));
    }
}

fn acquire_review_lock(review_folder: &Path) -> Result<File, Unposted> {
    store::lock_review_dir(review_folder).map_err(|error| match error {
        store::ReviewLockError::MissingDir(why) | store::ReviewLockError::Io(why) => {
            Unposted::Refused(why)
        }
        store::ReviewLockError::Busy => {
            Unposted::Refused("another review post is already running for this commit".to_owned())
        }
    })
}

pub(crate) fn pending_post_message(page: &GitHubPullPage, reviewed_head: &GitOid) -> String {
    format!(
        "a previous review post for {}{} ({}) ended in doubt; verify on {} and clear `pending_post` in review.json before posting again",
        page.repository(),
        page.number(),
        short_sha(reviewed_head),
        page.url(),
    )
}

#[derive(Serialize)]
struct ReviewPayload<'a> {
    commit_id: &'a str,
    event: &'static str,
    body: &'static str,
    comments: Vec<ReviewCommentPayload<'a>>,
}

impl PostPayload for ReviewPayload<'_> {
    const KIND: PostKind = PostKind::Review;
}

#[derive(Serialize)]
struct ReviewCommentPayload<'a> {
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_side: Option<&'static str>,
    line: u32,
    side: &'static str,
    body: &'a str,
}

fn build_review_payload<'a>(
    reviewed_head: &'a GitOid,
    candidates: &'a [PostCandidate],
) -> ReviewPayload<'a> {
    assert_ne!(candidates, []);
    let body = if candidates.len() == 1 {
        "a comment"
    } else {
        "some comments"
    };
    let comments = candidates
        .iter()
        .map(|candidate| ReviewCommentPayload {
            path: candidate.path().as_str(),
            start_line: candidate.start_line().map(NonZeroU32::get),
            start_side: candidate.start_line().map(|_| candidate.side().as_str()),
            line: candidate.line().get(),
            side: candidate.side().as_str(),
            body: candidate.body().as_str(),
        })
        .collect();
    ReviewPayload {
        commit_id: reviewed_head.as_str(),
        event: REVIEW_EVENT,
        body,
        comments,
    }
}

#[derive(Serialize)]
struct ReplyPayload<'a> {
    body: &'a str,
}

impl PostPayload for ReplyPayload<'_> {
    const KIND: PostKind = PostKind::Reply;
}

#[derive(Deserialize)]
struct RawCreatedReply {
    html_url: String,
}

#[derive(Deserialize)]
struct RawPullHead {
    #[serde(rename = "headRefOid")]
    head_ref_oid: String,
}

#[derive(Deserialize)]
struct RawCreatedReview {
    #[serde(default)]
    id: Option<u64>,
    html_url: String,
}

#[derive(Clone, Debug, Deserialize)]
struct RawPostedComment {
    path: String,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    original_line: Option<u32>,
    #[serde(default)]
    side: Option<String>,
    body: String,
    html_url: String,
}

fn gh_command(dir: Option<&Dir>) -> Command {
    let mut gh = Command::new("gh");
    git::local(&mut gh);
    if let Some(dir) = dir {
        gh.current_dir(dir.as_str());
    }
    gh
}

fn fetch_live_head(page: &GitHubPullPage, dir: Option<&Dir>) -> Result<GitOid, String> {
    let wanted = Wanted::always();
    fetch_live_head_while(page, dir, &wanted).expect("Wanted::always never cancels")
}

fn fetch_live_head_while(
    page: &GitHubPullPage,
    dir: Option<&Dir>,
    wanted: &Wanted,
) -> Option<Result<GitOid, String>> {
    let mut gh = gh_command(dir);
    gh.args(["pr", "view", page.url(), "--json", "headRefOid"]);
    let ran = match program::run_while(&mut gh, GH, wanted) {
        Ok(Some(ran)) => ran,
        Ok(None) => return None,
        Err(error) => return Some(Err(unrun("gh", &gh, &error))),
    };
    let stdout = match ran {
        Ran::Stuck => {
            return Some(Err("gh pr view did not answer in time".to_owned()));
        }
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended {
            status,
            stdout,
            stderr,
        } => {
            let why = gh_error_detail(GhOutput {
                stdout: &stdout,
                stderr: &stderr,
                status,
            });
            return Some(Err(format!("gh pr view: {why}")));
        }
    };
    let parsed: RawPullHead = match serde_json::from_slice(&stdout) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Some(Err(format!("gh pr view returned unreadable JSON: {error}")));
        }
    };
    Some(GitOid::parse(&parsed.head_ref_oid).map_err(|why| format!("gh pr view headRefOid: {why}")))
}

fn submit_post_file<T: DeserializeOwned>(
    endpoint: &str,
    dir: Option<&Dir>,
    payload_path: &Path,
    response_kind: &str,
) -> Result<T, Unposted> {
    let mut gh = gh_command(dir);
    gh.args([
        "api",
        "--hostname",
        GH_HOSTNAME,
        endpoint,
        "--method",
        "POST",
        "--input",
    ])
    .arg(payload_path);
    let ran = program::run(&mut gh, GH).map_err(|error| {
        let why = unrun("gh", &gh, &error);
        match error.kind() {
            io::ErrorKind::NotFound => Unposted::Refused(why),
            _ => Unposted::InDoubt(why),
        }
    })?;
    let stdout = match ran {
        Ran::Stuck => {
            return Err(Unposted::InDoubt(
                "gh api did not answer in time".to_owned(),
            ));
        }
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended {
            status,
            stdout,
            stderr,
        } => {
            let why = gh_error_detail(GhOutput {
                stdout: &stdout,
                stderr: &stderr,
                status,
            });
            let said = format!("gh api: {why}");
            return Err(if posted_none(&stderr, status) {
                Unposted::Refused(said)
            } else {
                Unposted::InDoubt(said)
            });
        }
    };
    serde_json::from_slice(&stdout).map_err(|error| {
        Unposted::InDoubt(format!(
            "gh api returned unreadable {response_kind} response: {error}"
        ))
    })
}

fn submit_review_file(
    page: &GitHubPullPage,
    dir: Option<&Dir>,
    payload_path: &Path,
) -> Result<RawCreatedReview, Unposted> {
    let endpoint = format!(
        "repos/{}/{}/pulls/{}/reviews",
        page.repository().owner(),
        page.repository().name(),
        page.number().get()
    );
    submit_post_file(&endpoint, dir, payload_path, "review")
}

fn submit_reply_file(
    page: &GitHubPullPage,
    dir: Option<&Dir>,
    comment_id: u64,
    payload_path: &Path,
) -> Result<RawCreatedReply, Unposted> {
    let endpoint = format!(
        "repos/{}/{}/pulls/{}/comments/{comment_id}/replies",
        page.repository().owner(),
        page.repository().name(),
        page.number().get()
    );
    submit_post_file(&endpoint, dir, payload_path, "reply")
}

fn fetch_review_comments(
    page: &GitHubPullPage,
    dir: Option<&Dir>,
    review_id: u64,
) -> Result<Vec<RawPostedComment>, String> {
    let endpoint = format!(
        "repos/{}/{}/pulls/{}/reviews/{review_id}/comments",
        page.repository().owner(),
        page.repository().name(),
        page.number().get()
    );
    let mut gh = gh_command(dir);
    gh.args(["api", "--hostname", GH_HOSTNAME, "--paginate", &endpoint]);
    let ran = program::run(&mut gh, GH).map_err(|error| unrun("gh", &gh, &error))?;
    let stdout = match ran {
        Ran::Stuck => return Err("gh api did not answer in time".to_owned()),
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended {
            status,
            stdout,
            stderr,
        } => {
            return Err(gh_error_detail(GhOutput {
                stdout: &stdout,
                stderr: &stderr,
                status,
            }));
        }
    };
    parse_paginated_comments(&stdout)
}

fn parse_paginated_comments(raw: &[u8]) -> Result<Vec<RawPostedComment>, String> {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut comments = Vec::new();
    let stream = serde_json::Deserializer::from_str(trimmed).into_iter::<Vec<RawPostedComment>>();
    for page in stream.take(REVIEW_COMMENT_PAGES_MAX) {
        let batch = page.map_err(|error| format!("unreadable review comments JSON: {error}"))?;
        for comment in batch {
            if comments.len() >= POSTED_COMMENTS_MAX {
                assert_eq!(comments.len(), POSTED_COMMENTS_MAX);
                return Ok(comments);
            }
            comments.push(comment);
        }
    }
    assert!(comments.len() <= POSTED_COMMENTS_MAX);
    Ok(comments)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyMatch {
    Exact,
    NormalizedNewlines,
}

fn match_comment_urls(
    candidates: &[PostCandidate],
    comments: &[RawPostedComment],
    page: &GitHubPullPage,
    review_url: &ReviewLink,
) -> BTreeMap<FindingId, ReviewLink> {
    assert!(candidates.len() <= FINDINGS_MAX);
    assert!(comments.len() <= POSTED_COMMENTS_MAX);
    let mut used = vec![false; comments.len()];
    let mut matched = BTreeMap::new();

    for candidate in candidates {
        if let Some(index) = find_comment_index(candidate, comments, &used, BodyMatch::Exact) {
            used[index] = true;
            let link =
                parse_posted_comment_link(&comments[index].html_url, page, candidate, review_url);
            matched.insert(candidate.id().clone(), link);
        }
    }

    for candidate in candidates {
        if matched.contains_key(candidate.id()) {
            continue;
        }
        if let Some(index) =
            find_comment_index(candidate, comments, &used, BodyMatch::NormalizedNewlines)
        {
            used[index] = true;
            let link =
                parse_posted_comment_link(&comments[index].html_url, page, candidate, review_url);
            matched.insert(candidate.id().clone(), link);
        }
    }

    if matched.len() < candidates.len() && comments.len() == candidates.len() {
        for (index, candidate) in candidates.iter().enumerate() {
            if matched.contains_key(candidate.id()) || used[index] {
                continue;
            }
            used[index] = true;
            let link =
                parse_posted_comment_link(&comments[index].html_url, page, candidate, review_url);
            matched.insert(candidate.id().clone(), link);
        }
    }

    for candidate in candidates {
        matched
            .entry(candidate.id().clone())
            .or_insert_with(|| review_url.clone());
    }
    assert_eq!(matched.len(), candidates.len());
    matched
}

fn parse_posted_comment_link(
    raw: &str,
    page: &GitHubPullPage,
    candidate: &PostCandidate,
    fallback: &ReviewLink,
) -> ReviewLink {
    match ReviewLink::parse_for_pull(raw, page) {
        Ok(link) => link,
        Err(why) => {
            log::say(&format!(
                "ignoring invalid posted comment URL for {}: {why}",
                candidate.id()
            ));
            fallback.clone()
        }
    }
}

fn find_comment_index(
    candidate: &PostCandidate,
    comments: &[RawPostedComment],
    used: &[bool],
    mode: BodyMatch,
) -> Option<usize> {
    assert_eq!(comments.len(), used.len());
    assert!(comments.len() <= POSTED_COMMENTS_MAX);
    let want_line = candidate.line().get();
    let want_side = candidate.side().as_str();
    for (index, comment) in comments.iter().enumerate() {
        if used[index] {
            continue;
        }
        if comment.path != candidate.path().as_str() {
            continue;
        }
        let line_matches =
            comment.line == Some(want_line) || comment.original_line == Some(want_line);
        if !line_matches {
            continue;
        }
        match mode {
            BodyMatch::Exact => {
                let side_matches = comment
                    .side
                    .as_deref()
                    .is_none_or(|side| side.eq_ignore_ascii_case(want_side));
                if !side_matches {
                    continue;
                }
                if comment.body != candidate.body().as_str() {
                    continue;
                }
            }
            BodyMatch::NormalizedNewlines => {
                if !bodies_match_normalized(&comment.body, candidate.body().as_str()) {
                    continue;
                }
            }
        }
        return Some(index);
    }
    None
}

fn bodies_match_normalized(left: &str, right: &str) -> bool {
    normalized_lines(left).eq(normalized_lines(right))
}

fn normalized_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').flat_map(|segment| {
        let stripped = segment.strip_suffix('\r').unwrap_or(segment);
        stripped.split('\r')
    })
}

fn fallback_urls(
    candidates: &[PostCandidate],
    review_url: &ReviewLink,
) -> BTreeMap<FindingId, ReviewLink> {
    candidates
        .iter()
        .map(|candidate| (candidate.id().clone(), review_url.clone()))
        .collect()
}

fn locate_review_report(
    state_dir: &Path,
    page: &GitHubPullPage,
    live_head: &GitOid,
    dir: Option<&Dir>,
) -> Result<(GitOid, PathBuf, ReviewReport), String> {
    let pr_dir = pr_reviews_dir(state_dir, page)?;
    let live_path = review_dir(state_dir, page, live_head)?.join(REVIEW_JSON_FILE);
    if let Some(report) = read_review_report_if_present(&live_path, page, live_head)? {
        return Ok((live_head.clone(), live_path, report));
    }

    if let Some(dir) = dir
        && let Ok(local_head) = git::head_oid(dir)
        && local_head != *live_head
    {
        let local_path = review_dir(state_dir, page, &local_head)?.join(REVIEW_JSON_FILE);
        if let Some(report) = read_review_report_if_present(&local_path, page, &local_head)? {
            return Ok((local_head, local_path, report));
        }
    }

    let entries = match fs::read_dir(&pr_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(no_review_found(page));
        }
        Err(error) => {
            return Err(format!("{}: {error}", pr_dir.display()));
        }
    };

    let mut seen = 0usize;
    let mut best: Option<(SystemTime, GitOid, PathBuf)> = None;
    for entry in entries.take(REVIEW_DIRS_MAX + 1) {
        seen += 1;
        if seen > REVIEW_DIRS_MAX {
            return Err(format!(
                "{} has more than {REVIEW_DIRS_MAX} entries",
                pr_dir.display()
            ));
        }
        let entry = entry.map_err(|error| format!("{}: {error}", pr_dir.display()))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(sha) = GitOid::parse(&name) else {
            continue;
        };
        let entry_path = entry.path();
        let entry_meta = match fs::symlink_metadata(&entry_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!("{}: {error}", entry_path.display()));
            }
        };
        if !entry_meta.file_type().is_dir() {
            continue;
        }
        let candidate_path = entry_path.join(REVIEW_JSON_FILE);
        let metadata = match fs::symlink_metadata(&candidate_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!("{}: {error}", candidate_path.display()));
            }
        };
        if !metadata.file_type().is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        let replace = match &best {
            None => true,
            Some((best_time, best_sha, _)) => {
                (modified, sha.as_str()) > (*best_time, best_sha.as_str())
            }
        };
        if replace {
            best = Some((modified, sha, candidate_path));
        }
    }

    let Some((_, reviewed_head, path)) = best else {
        return Err(no_review_found(page));
    };
    let report = read_review_report(&path, page, &reviewed_head)?;
    Ok((reviewed_head, path, report))
}

fn no_review_found(page: &GitHubPullPage) -> String {
    format!(
        "no review found for {}{}; run `lune review {}` first",
        page.repository(),
        page.number(),
        page.url()
    )
}

fn read_review_report_if_present(
    path: &Path,
    page: &GitHubPullPage,
    expected_head: &GitOid,
) -> Result<Option<ReviewReport>, String> {
    let Some(raw) = store::read_bounded_nofollow(path, REVIEW_JSON_BYTES_MAX)? else {
        return Ok(None);
    };
    assert!(raw.len() <= REVIEW_JSON_BYTES_MAX);
    let report = ReviewReport::parse(&raw)?;
    report.validate_for_pull(page, expected_head)?;
    Ok(Some(report))
}

fn read_review_report(
    path: &Path,
    page: &GitHubPullPage,
    expected_head: &GitOid,
) -> Result<ReviewReport, String> {
    read_review_report_if_present(path, page, expected_head)?
        .ok_or_else(|| format!("{}: file not found", path.display()))
}

fn write_review_report(path: &Path, report: &ReviewReport) -> Result<(), String> {
    let mut content = serde_json::to_string_pretty(report)
        .map_err(|error| format!("could not encode review.json: {error}"))?;
    content.push('\n');
    store::write_atomic(
        path,
        content.as_bytes(),
        REVIEW_JSON_BYTES_MAX,
        ".review.json.",
    )
}

fn persist_posted_items(
    path: &Path,
    page: &GitHubPullPage,
    expected_head: &GitOid,
    posted_findings: &BTreeMap<FindingId, ReviewLink>,
    posted_replies: &BTreeMap<FindingId, ReviewLink>,
    remaining_pending: Option<PendingPost>,
) -> Result<(), String> {
    assert!(!posted_findings.is_empty() || !posted_replies.is_empty());
    let mut report = read_review_report(path, page, expected_head)?;
    let updated = report.mark_posted_items_with_pending(
        posted_findings,
        posted_replies,
        remaining_pending,
    )?;
    let expected = posted_findings.len().saturating_add(posted_replies.len());
    if updated < expected {
        log::say(&format!(
            "{}: updated {updated} of {expected} posted items (some ids were removed concurrently)",
            path.display(),
        ));
    }
    report.validate_for_pull(page, expected_head)?;
    write_review_report(path, &report)
}

#[derive(Clone, Copy)]
struct GhOutput<'a> {
    stdout: &'a [u8],
    stderr: &'a [u8],
    status: ExitStatus,
}

fn gh_error_detail(output: GhOutput<'_>) -> String {
    let stderr_line = String::from_utf8_lossy(output.stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned);
    let api_detail = extract_github_api_error(output.stdout);
    match (stderr_line, api_detail) {
        (Some(err), Some(detail)) if !err.contains(&detail) => format!("{err}: {detail}"),
        (Some(err), _) => err,
        (None, Some(detail)) => detail,
        (None, None) => output.status.to_string(),
    }
}

fn extract_github_api_error(stdout: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stdout).ok()?;
    let mut parts = Vec::new();
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        for item in errors.iter().take(GITHUB_API_ERRORS_MAX) {
            if let Some(text) = item.as_str()
                && !text.trim().is_empty()
            {
                parts.push(text.trim().to_owned());
            } else if let Some(text) = item.get("message").and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                parts.push(text.trim().to_owned());
            }
        }
    }
    if !parts.is_empty() {
        return Some(parts.join("; "));
    }
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn posted_none(stderr: &[u8], status: ExitStatus) -> bool {
    if status.code() == Some(GH_UNAUTHENTICATED) {
        return true;
    }
    let stderr = String::from_utf8_lossy(stderr);
    let Some(line) = stderr.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return false;
    };
    let body = line.strip_prefix("gh: ").unwrap_or(line);
    body.starts_with("HTTP 4") || body.contains("(HTTP 4")
}

fn unrun(program: &str, command: &Command, error: &io::Error) -> String {
    if error.kind() != io::ErrorKind::NotFound {
        return format!("{program} could not be run: {error}");
    }
    match command.get_current_dir().filter(|cwd| !cwd.is_dir()) {
        Some(cwd) => format!("{} is gone", cwd.display()),
        None => format!("{program} is not on the PATH"),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn sample_page() -> GitHubPullPage {
        GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap()
    }

    fn sample_candidate(
        id: &str,
        path: &str,
        line: u32,
        start: Option<u32>,
        side: DiffSide,
        body: &str,
    ) -> PostCandidate {
        let span = LineSpan::of(
            NonZeroU32::new(line).unwrap(),
            start.map(|n| NonZeroU32::new(n).unwrap()),
        )
        .unwrap();
        PostCandidate::new(
            FindingId::parse(id).unwrap(),
            ReviewPath::parse(path).unwrap(),
            span,
            side,
            FindingSummary::parse(&format!("summary for {id}")).unwrap(),
            FindingBody::parse(body).unwrap(),
        )
    }

    #[test]
    fn parses_github_pull_links_and_rejects_issues_and_other_hosts() {
        assert_eq!(
            parse_pull_link("https://github.com/acme/widget/pull/42").unwrap(),
            sample_page()
        );
        assert_eq!(
            parse_pull_link("github.com/acme/widget/pull/42").unwrap(),
            sample_page()
        );
        assert!(parse_pull_link("https://github.com/acme/widget/issues/42").is_err());
        assert!(parse_pull_link("https://ghe.example.com/acme/widget/pull/42").is_err());
        assert!(parse_pull_link("   ").is_err());
    }

    #[test]
    fn validates_review_and_comment_urls_against_target_pull_request() {
        let page = sample_page();
        assert!(
            ReviewLink::parse_for_pull(
                "https://github.com/acme/widget/pull/42#pullrequestreview-10",
                &page
            )
            .is_ok()
        );
        assert!(
            ReviewLink::parse_for_pull(
                "https://github.com/acme/widget/pull/42#discussion_r999",
                &page
            )
            .is_ok()
        );
        assert!(
            ReviewLink::parse_for_pull(
                "https://github.com/acme/widget/pull/420#pullrequestreview-10",
                &page
            )
            .is_err()
        );
        assert!(
            ReviewLink::parse_for_pull(
                "https://evil.example/acme/widget/pull/42#pullrequestreview-10",
                &page
            )
            .is_err()
        );
    }

    #[test]
    fn payload_preserves_backticks_dollars_newlines_and_multiline_ranges() {
        let sha = GitOid::parse(SHA_A).unwrap();
        let candidates = vec![
            sample_candidate(
                "f1",
                "src/a.rs",
                20,
                Some(18),
                DiffSide::Right,
                "use `foo` not `$BAR`\nsecond line",
            ),
            sample_candidate("f2", "src/b.rs", 7, None, DiffSide::Left, "removed"),
        ];
        let payload = build_review_payload(&sha, &candidates);
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["commit_id"], SHA_A);
        assert_eq!(value["event"], "COMMENT");
        assert_eq!(value["body"], "some comments");
        let comments = value["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0]["start_line"], 18);
        assert_eq!(comments[0]["start_side"], "RIGHT");
        assert_eq!(comments[0]["line"], 20);
        assert_eq!(comments[0]["side"], "RIGHT");
        assert_eq!(comments[0]["body"], "use `foo` not `$BAR`\nsecond line");
        assert!(comments[1].get("start_line").is_none());
        assert!(comments[1].get("start_side").is_none());
        assert_eq!(comments[1]["line"], 7);
        assert_eq!(comments[1]["side"], "LEFT");
    }

    #[test]
    fn parses_paginated_comments_and_matches_urls_with_fallback() {
        let page = sample_page();
        let review_url = ReviewLink::parse_for_pull(
            "https://github.com/acme/widget/pull/42#pullrequestreview-5",
            &page,
        )
        .unwrap();
        let paginated = concat!(
            r#"[{"path":"src/a.rs","line":10,"side":"RIGHT","body":"first\r\nline","html_url":"https://github.com/acme/widget/pull/42#discussion_r1"}]"#,
            r#"[{"path":"src/b.rs","original_line":20,"side":"LEFT","body":"second","html_url":"https://github.com/acme/widget/pull/42#discussion_r2"}]"#
        );
        let comments = parse_paginated_comments(paginated.as_bytes()).unwrap();
        assert_eq!(comments.len(), 2);

        let candidates = vec![
            sample_candidate("f1", "src/a.rs", 10, None, DiffSide::Right, "first\nline"),
            sample_candidate("f2", "src/b.rs", 20, None, DiffSide::Left, "second"),
            sample_candidate("f3", "src/c.rs", 30, None, DiffSide::Right, "unmatched"),
        ];
        let matched = match_comment_urls(&candidates, &comments, &page, &review_url);
        assert_eq!(
            matched
                .get(&FindingId::parse("f1").unwrap())
                .map(ReviewLink::url),
            Some("https://github.com/acme/widget/pull/42#discussion_r1")
        );
        assert_eq!(
            matched
                .get(&FindingId::parse("f2").unwrap())
                .map(ReviewLink::url),
            Some("https://github.com/acme/widget/pull/42#discussion_r2")
        );
        assert_eq!(
            matched
                .get(&FindingId::parse("f3").unwrap())
                .map(ReviewLink::url),
            Some(review_url.url())
        );
    }

    #[test]
    fn classifies_4xx_and_auth_failures_as_refused_and_5xx_as_in_doubt() {
        let exit1 = ExitStatus::from_raw(1 << 8);
        let exit4 = ExitStatus::from_raw(GH_UNAUTHENTICATED << 8);
        let detail = gh_error_detail(GhOutput {
            stdout: br#"{"message":"Unprocessable Entity","errors":[{"message":"Line could not be resolved"}]}"#,
            stderr: b"gh: Unprocessable Entity (HTTP 422)\n",
            status: exit1,
        });
        assert!(detail.contains("Line could not be resolved"), "{detail}");
        assert!(posted_none(b"gh: Unprocessable Entity (HTTP 422)\n", exit1));
        assert!(posted_none(
            b"gh: Resource not accessible (HTTP 403)\n",
            exit1
        ));
        assert!(posted_none(b"HTTP 404: Not Found\n", exit1));
        assert!(posted_none(
            b"To get started with GitHub CLI, please run:  gh auth login\n",
            exit4
        ));
        assert!(!posted_none(
            b"gh: Internal Server Error (HTTP 500)\n",
            exit1
        ));
        assert!(!posted_none(b"dial tcp: i/o timeout\n", exit1));
        assert!(!posted_none(
            b"Post \"https://api.github.com/repos/acme/permissions-not-found/pulls/7/reviews\": read tcp: connection reset by peer\n",
            exit1
        ));
        assert!(!posted_none(b"", exit1));
    }

    #[test]
    fn wire_types_round_trip_inspected_and_outcomes() {
        let page = sample_page();
        let sha_a = GitOid::parse(SHA_A).unwrap();
        let sha_b = GitOid::parse(SHA_B).unwrap();
        let digest = ReportDigest::parse(DIGEST_A).unwrap();
        let ready = ReadyToPost::new(
            page.clone(),
            HeadState::of(sha_a.clone(), sha_b.clone()),
            digest,
            PostCandidates::new(vec![sample_candidate(
                "f1",
                "src/a.rs",
                42,
                None,
                DiffSide::Right,
                "check this",
            )])
            .unwrap(),
            CommentCounts {
                already_posted: 1,
                skipped: 2,
            },
        )
        .unwrap();
        let inspected = InspectedReviewPost::Ready(ready);
        assert!(inspected.head_moved());
        let decoded = InspectedReviewPost::of(page.clone(), &inspected.clone().answer()).unwrap();
        assert_eq!(decoded, inspected);

        let moved = PostOutcome::HeadMoved(MovedHead::new(sha_a.clone(), sha_b).unwrap());
        let decoded_moved = PostOutcome::of(
            page.clone(),
            sha_a.clone(),
            PostHeadPolicy::RequireCurrent,
            moved.clone().answer(),
        )
        .unwrap();
        assert_eq!(decoded_moved, moved);

        assert!(
            PostOutcome::of(
                page.clone(),
                sha_a.clone(),
                PostHeadPolicy::AllowOutdated,
                moved.answer(),
            )
            .is_err(),
            "AllowOutdated must reject HeadMoved on the wire"
        );

        let changed = PostOutcome::Changed;
        assert_eq!(
            PostOutcome::of(
                page.clone(),
                sha_a.clone(),
                PostHeadPolicy::RequireCurrent,
                changed.answer(),
            )
            .unwrap(),
            PostOutcome::Changed
        );

        let posted = PostOutcome::Posted(PostedReview::new(
            page.clone(),
            sha_a.clone(),
            ReviewLink::parse_for_pull(
                "https://github.com/acme/widget/pull/42#pullrequestreview-99",
                &page,
            )
            .unwrap(),
            PostedCount::of(1).unwrap(),
            None,
        ));
        let decoded_posted = PostOutcome::of(
            page,
            sha_a,
            PostHeadPolicy::RequireCurrent,
            posted.clone().answer(),
        )
        .unwrap();
        assert_eq!(decoded_posted, posted);
    }

    #[test]
    fn wire_validators_reject_nul_bytes_duplicate_ids_empty_warnings_and_count_overflow() {
        let page = sample_page();
        let sha_a = GitOid::parse(SHA_A).unwrap();
        let mut bad_candidate =
            sample_candidate("f1", "src/a.rs", 10, None, DiffSide::Right, "ok").to_api();
        bad_candidate.body = "bad\0body".to_owned();
        assert!(PostCandidate::of_api(&bad_candidate).is_err());

        let mut bad_side =
            sample_candidate("f1", "src/a.rs", 10, None, DiffSide::Right, "ok").to_api();
        bad_side.side = ReviewDiffSide::Unspecified.into();
        assert!(PostCandidate::of_api(&bad_side).is_err());

        let dup = InspectReviewPostResponse {
            reviewed_head: SHA_A.to_owned(),
            live_head: SHA_A.to_owned(),
            candidates: vec![
                sample_candidate("f1", "src/a.rs", 10, None, DiffSide::Right, "one").to_api(),
                sample_candidate("f1", "src/b.rs", 20, None, DiffSide::Right, "two").to_api(),
            ],
            already_posted_count: 0,
            skipped_count: 0,
            report_digest: DIGEST_A.to_owned(),
            replies: Vec::new(),
            already_posted_replies_count: 0,
        };
        assert!(InspectedReviewPost::of(page.clone(), &dup).is_err());

        let overflow_counts = InspectReviewPostResponse {
            reviewed_head: SHA_A.to_owned(),
            live_head: SHA_A.to_owned(),
            candidates: vec![
                sample_candidate("f1", "src/a.rs", 10, None, DiffSide::Right, "one").to_api(),
            ],
            already_posted_count: u32::try_from(FINDINGS_MAX).unwrap(),
            skipped_count: 0,
            report_digest: DIGEST_A.to_owned(),
            replies: Vec::new(),
            already_posted_replies_count: 0,
        };
        assert!(InspectedReviewPost::of(page.clone(), &overflow_counts).is_err());

        let huge_posted = PostReviewCommentsResponse {
            outcome: Some(post_review_comments_response::Outcome::Posted(
                post_review_comments_response::Posted {
                    review_url: "https://github.com/acme/widget/pull/42#pullrequestreview-99"
                        .to_owned(),
                    posted_count: u32::try_from(FINDINGS_MAX + 1).unwrap(),
                    save_warning: None,
                    posted_replies_count: 0,
                },
            )),
        };
        assert!(
            PostOutcome::of(
                page.clone(),
                sha_a.clone(),
                PostHeadPolicy::RequireCurrent,
                huge_posted
            )
            .is_err()
        );

        let empty_warning = PostReviewCommentsResponse {
            outcome: Some(post_review_comments_response::Outcome::Posted(
                post_review_comments_response::Posted {
                    review_url: "https://github.com/acme/widget/pull/42#pullrequestreview-99"
                        .to_owned(),
                    posted_count: 1,
                    save_warning: Some("   ".to_owned()),
                    posted_replies_count: 0,
                },
            )),
        };
        assert!(
            PostOutcome::of(page, sha_a, PostHeadPolicy::RequireCurrent, empty_warning).is_err()
        );
    }

    #[test]
    fn paginated_comments_bound_empty_pages_and_invalid_urls_do_not_mispair() {
        let many_empty = "[]".repeat(REVIEW_COMMENT_PAGES_MAX * 4);
        assert!(
            parse_paginated_comments(many_empty.as_bytes())
                .unwrap()
                .is_empty()
        );

        let page = sample_page();
        let review_url = ReviewLink::parse_for_pull(
            "https://github.com/acme/widget/pull/42#pullrequestreview-5",
            &page,
        )
        .unwrap();
        let candidates = vec![
            sample_candidate("f1", "src/a.rs", 10, None, DiffSide::Right, "same"),
            sample_candidate("f2", "src/a.rs", 10, None, DiffSide::Right, "same"),
        ];
        let comments = vec![
            RawPostedComment {
                path: "src/a.rs".to_owned(),
                line: Some(10),
                original_line: None,
                side: Some("RIGHT".to_owned()),
                body: "same".to_owned(),
                html_url: "https://evil.example/acme/widget/pull/42#discussion_r1".to_owned(),
            },
            RawPostedComment {
                path: "src/a.rs".to_owned(),
                line: Some(10),
                original_line: None,
                side: Some("RIGHT".to_owned()),
                body: "same".to_owned(),
                html_url: "https://github.com/acme/widget/pull/42#discussion_r2".to_owned(),
            },
        ];
        let matched = match_comment_urls(&candidates, &comments, &page, &review_url);
        assert_eq!(
            matched
                .get(&FindingId::parse("f1").unwrap())
                .map(ReviewLink::url),
            Some(review_url.url())
        );
        assert_eq!(
            matched
                .get(&FindingId::parse("f2").unwrap())
                .map(ReviewLink::url),
            Some("https://github.com/acme/widget/pull/42#discussion_r2")
        );
    }

    #[test]
    fn persist_posted_urls_refuses_to_clobber_corrupted_or_deleted_review_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(REVIEW_JSON_FILE);
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let mut urls = BTreeMap::new();
        urls.insert(
            FindingId::parse("f1").unwrap(),
            ReviewLink::parse_for_pull(
                "https://github.com/acme/widget/pull/42#discussion_r1",
                &page,
            )
            .unwrap(),
        );
        assert!(persist_posted_items(&path, &page, &sha, &urls, &BTreeMap::new(), None).is_err());
        assert!(!path.exists());

        let corrupted = "{ user mid-edit";
        fs::write(&path, corrupted).unwrap();
        assert!(persist_posted_items(&path, &page, &sha, &urls, &BTreeMap::new(), None).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), corrupted);
    }

    #[test]
    fn post_at_enforces_lock_digest_cas_and_pending_post_guard() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let folder = review_dir(dir.path(), &page, &sha).unwrap();
        fs::create_dir_all(&folder).unwrap();
        let review_path = folder.join(REVIEW_JSON_FILE);
        let raw = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/a.rs","line":10,"side":"RIGHT","summary":"bug","body":"fix?"}}]}}"#
        );
        fs::write(&review_path, &raw).unwrap();
        let report = ReviewReport::parse(&raw).unwrap();
        let digest = report.postable_digest();
        let wrong_digest = ReportDigest::parse(DIGEST_A).unwrap();
        assert_ne!(digest, wrong_digest);

        let changed = post_at(
            dir.path(),
            &page,
            None,
            &sha,
            PostHeadPolicy::AllowOutdated,
            &wrong_digest,
        )
        .unwrap();
        assert_eq!(changed, PostOutcome::Changed);

        let held = acquire_review_lock(&folder).unwrap();
        let locked = post_at(
            dir.path(),
            &page,
            None,
            &sha,
            PostHeadPolicy::AllowOutdated,
            &digest,
        );
        assert!(matches!(locked, Err(Unposted::Refused(why)) if why.contains("already running")));
        drop(held);

        let mut with_pending = report;
        with_pending
            .begin_post_items(vec![FindingId::parse("f1").unwrap()], Vec::new())
            .unwrap();
        write_review_report(&review_path, &with_pending).unwrap();
        let blocked = post_at(
            dir.path(),
            &page,
            None,
            &sha,
            PostHeadPolicy::AllowOutdated,
            &digest,
        );
        assert!(matches!(blocked, Err(Unposted::Refused(why)) if why.contains("in doubt")));
    }

    #[test]
    fn review_lock_and_report_reads_reject_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let folder = review_dir(dir.path(), &page, &sha).unwrap();
        fs::create_dir_all(&folder).unwrap();

        let outside = dir.path().join("outside-lock");
        std::os::unix::fs::symlink(
            &outside,
            folder.join(lune_domain::reviews::REVIEW_LOCK_FILE),
        )
        .unwrap();
        let lock_err = acquire_review_lock(&folder).unwrap_err();
        assert!(
            matches!(lock_err, Unposted::Refused(ref why) if why.contains("symlink")),
            "expected symlink refusal on review.lock, got {lock_err:?}"
        );
        assert!(
            !outside.exists(),
            "dangling symlink at review.lock must not create target file"
        );

        let outside_json = dir.path().join("outside.json");
        fs::write(
            &outside_json,
            format!(r#"{{"head_sha":"{SHA_A}","findings":[]}}"#),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside_json, folder.join(REVIEW_JSON_FILE)).unwrap();
        let read_err = read_review_report(&folder.join(REVIEW_JSON_FILE), &page, &sha).unwrap_err();
        assert!(read_err.contains("symlink"), "{read_err}");
    }

    #[test]
    fn post_at_refuses_own_pr_reviews() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let folder = review_dir(dir.path(), &page, &sha).unwrap();
        fs::create_dir_all(&folder).unwrap();
        let report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":5,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}}]}}"#
        ))
        .unwrap();
        let digest = ReportDigest::parse(DIGEST_A).unwrap();
        write_review_report(&folder.join(REVIEW_JSON_FILE), &report).unwrap();

        let refused = post_at(
            dir.path(),
            &page,
            None,
            &sha,
            PostHeadPolicy::AllowOutdated,
            &digest,
        );
        assert!(
            matches!(refused, Err(Unposted::Refused(ref why)) if why.contains("own pull request")),
            "expected own-PR refusal, got {refused:?}"
        );
    }

    #[test]
    fn submit_post_file_refuses_when_dir_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing-dir");
        let missing_dir = Dir::parse(missing.to_str().unwrap()).unwrap();
        let payload_path = tmp.path().join("payload.json");
        fs::write(&payload_path, "{}").unwrap();
        let page = sample_page();

        let Err(review_err) = submit_review_file(&page, Some(&missing_dir), &payload_path) else {
            panic!("expected missing-dir refusal for review submission");
        };
        assert!(
            matches!(review_err, Unposted::Refused(ref why) if why.contains("is gone")),
            "expected missing-dir refusal for review submission, got {review_err:?}"
        );

        let Err(reply_err) = submit_reply_file(&page, Some(&missing_dir), 7, &payload_path) else {
            panic!("expected missing-dir refusal for reply submission");
        };
        assert!(
            matches!(reply_err, Unposted::Refused(ref why) if why.contains("is gone")),
            "expected missing-dir refusal for reply submission, got {reply_err:?}"
        );
    }

    #[test]
    fn write_payload_tempfile_writes_json_and_maps_encode_errors_to_refused() {
        struct FailingPayload;
        impl Serialize for FailingPayload {
            fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                Err(serde::ser::Error::custom("serialization boom"))
            }
        }
        impl PostPayload for FailingPayload {
            const KIND: PostKind = PostKind::Review;
        }

        let sha = GitOid::parse(SHA_A).unwrap();
        let candidates = vec![sample_candidate(
            "f1",
            "src/lib.rs",
            12,
            None,
            DiffSide::Right,
            "use checked_add",
        )];
        let review_payload = build_review_payload(&sha, &candidates);
        let review_file = write_payload_tempfile(&review_payload).unwrap();
        let review_name = review_file.path().file_name().unwrap().to_str().unwrap();
        assert!(review_name.starts_with("lune-review-post-"));
        assert!(
            std::path::Path::new(review_name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        );
        let parsed_review: Value =
            serde_json::from_str(&fs::read_to_string(review_file.path()).unwrap()).unwrap();
        assert_eq!(parsed_review["commit_id"], SHA_A);
        assert_eq!(parsed_review["event"], REVIEW_EVENT);
        assert_eq!(parsed_review["comments"][0]["body"], "use checked_add");

        let reply_payload = ReplyPayload {
            body: "addressed in next commit",
        };
        let reply_file = write_payload_tempfile(&reply_payload).unwrap();
        let reply_name = reply_file.path().file_name().unwrap().to_str().unwrap();
        assert!(reply_name.starts_with("lune-review-reply-"));
        assert!(
            std::path::Path::new(reply_name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        );
        let parsed_reply: Value =
            serde_json::from_str(&fs::read_to_string(reply_file.path()).unwrap()).unwrap();
        assert_eq!(parsed_reply["body"], "addressed in next commit");

        let err = write_payload_tempfile(&FailingPayload).unwrap_err();
        assert!(
            matches!(err, Unposted::Refused(ref why) if why.contains("could not encode review payload") && why.contains("serialization boom")),
            "expected Unposted::Refused for encode failure, got {err:?}"
        );
    }

    #[test]
    fn clear_refused_pending_post_clears_and_refuses_to_recreate_or_clobber() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let mut report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":5,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}}]}}"#
        ))
        .unwrap();
        report
            .begin_post_items(vec![FindingId::parse("f1").unwrap()], Vec::new())
            .unwrap();
        write_review_report(&review_path, &report).unwrap();
        assert!(report.pending_post().is_some());

        clear_refused_pending_post(&review_path, &page, &sha, PostKind::Review, "HTTP 422");
        let saved = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert!(saved.pending_post().is_none());

        let missing_dir = dir.path().join("missing-subdir");
        let missing_path = missing_dir.join(REVIEW_JSON_FILE);
        clear_refused_pending_post(&missing_path, &page, &sha, PostKind::Reply, "HTTP 403");
        assert!(!missing_path.exists());
        assert!(!missing_dir.exists());

        let corrupted = "{ user mid-edit";
        fs::write(&review_path, corrupted).unwrap();
        clear_refused_pending_post(&review_path, &page, &sha, PostKind::Reply, "HTTP 403");
        assert_eq!(fs::read_to_string(&review_path).unwrap(), corrupted);
    }

    fn sample_reply_candidate(id: &str, comment_id: u64, body: &str) -> ReplyCandidate {
        ReplyCandidate::new(
            FindingId::parse(id).unwrap(),
            NonZeroU64::new(comment_id).unwrap(),
            Some(ReviewPath::parse("src/lib.rs").unwrap()),
            NonZeroU32::new(10),
            FindingBody::parse(body).unwrap(),
        )
    }

    fn sample_reply_files(replies: &[ReplyCandidate]) -> Vec<NamedTempFile> {
        replies
            .iter()
            .map(|reply| {
                write_payload_tempfile(&ReplyPayload {
                    body: reply.body().as_str(),
                })
                .unwrap()
            })
            .collect()
    }

    fn write_reply_report_with_pending(
        review_path: &Path,
        replies: &[ReplyCandidate],
    ) -> ReviewReport {
        let items: Vec<String> = replies
            .iter()
            .map(|reply| {
                format!(
                    r#"{{"id":"{}","comment_id":{},"path":"src/lib.rs","line":10,"status":"addressed","reason":"fixed","body":"{}"}}"#,
                    reply.id().as_str(),
                    reply.comment_id().get(),
                    reply.body().as_str()
                )
            })
            .collect();
        let raw = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[],"thread_replies":[{}]}}"#,
            items.join(",")
        );
        let mut report = ReviewReport::parse(&raw).unwrap();
        let reply_ids: Vec<FindingId> = replies.iter().map(|r| r.id().clone()).collect();
        report.begin_post_items(Vec::new(), reply_ids).unwrap();
        write_review_report(review_path, &report).unwrap();
        report
    }

    #[test]
    fn submit_replies_with_runs_workers_in_parallel_up_to_reply_workers_max() {
        let replies: Vec<ReplyCandidate> = (0..REPLY_WORKERS_MAX)
            .map(|i| {
                sample_reply_candidate(
                    &format!("r{}", i + 1),
                    u64::try_from(i + 100).unwrap(),
                    "looks good",
                )
            })
            .collect();
        let files = sample_reply_files(&replies);
        let barrier = std::sync::Barrier::new(REPLY_WORKERS_MAX);
        let entered = std::sync::atomic::AtomicUsize::new(0);

        let outcomes = submit_replies_with(&replies, &files, |reply, payload_path| {
            assert!(payload_path.is_file());
            entered.fetch_add(1, Ordering::SeqCst);
            barrier.wait();
            Ok(RawCreatedReply {
                html_url: format!(
                    "https://github.com/acme/widget/pull/42#discussion_r{}",
                    reply.comment_id().get()
                ),
            })
        });

        assert_eq!(entered.load(Ordering::SeqCst), REPLY_WORKERS_MAX);
        assert_eq!(outcomes.len(), REPLY_WORKERS_MAX);
        for (reply, outcome) in replies.iter().zip(outcomes) {
            let created = outcome.unwrap().unwrap();
            assert_eq!(
                created.html_url,
                format!(
                    "https://github.com/acme/widget/pull/42#discussion_r{}",
                    reply.comment_id().get()
                )
            );
        }
    }

    #[test]
    fn submit_replies_with_benchmark_cuts_wall_clock_time_vs_serial() {
        let count = REPLY_WORKERS_MAX * 2;
        let delay = Duration::from_millis(50);
        let replies: Vec<ReplyCandidate> = (0..count)
            .map(|i| {
                sample_reply_candidate(
                    &format!("r{}", i + 1),
                    u64::try_from(i + 200).unwrap(),
                    "reply body",
                )
            })
            .collect();
        let files = sample_reply_files(&replies);

        let serial_start = std::time::Instant::now();
        let serial = submit_replies_with_workers(&replies, &files, 1, |reply, _| {
            thread::sleep(delay);
            Ok(RawCreatedReply {
                html_url: format!(
                    "https://github.com/acme/widget/pull/42#discussion_r{}",
                    reply.comment_id().get()
                ),
            })
        });
        let serial_elapsed = serial_start.elapsed();

        let concurrent_start = std::time::Instant::now();
        let concurrent = submit_replies_with(&replies, &files, |reply, _| {
            thread::sleep(delay);
            Ok(RawCreatedReply {
                html_url: format!(
                    "https://github.com/acme/widget/pull/42#discussion_r{}",
                    reply.comment_id().get()
                ),
            })
        });
        let concurrent_elapsed = concurrent_start.elapsed();

        assert_eq!(serial.len(), count);
        assert_eq!(concurrent.len(), count);
        eprintln!(
            "reply benchmark ({count}x{delay:?}): 1 worker = {serial_elapsed:?}, {REPLY_WORKERS_MAX} workers = {concurrent_elapsed:?}"
        );
        assert!(
            concurrent_elapsed < serial_elapsed,
            "expected concurrent ({concurrent_elapsed:?}) < serial ({serial_elapsed:?})"
        );
    }

    #[test]
    fn submit_replies_with_stops_claiming_queued_replies_after_error() {
        let count = REPLY_WORKERS_MAX * 3;
        let replies: Vec<ReplyCandidate> = (0..count)
            .map(|i| {
                sample_reply_candidate(
                    &format!("r{}", i + 1),
                    u64::try_from(i + 300).unwrap(),
                    "reply body",
                )
            })
            .collect();
        let files = sample_reply_files(&replies);
        let barrier = std::sync::Barrier::new(REPLY_WORKERS_MAX);
        let attempted = std::sync::atomic::AtomicUsize::new(0);

        let outcomes = submit_replies_with(&replies, &files, |reply, _| {
            attempted.fetch_add(1, Ordering::SeqCst);
            barrier.wait();
            if reply.comment_id().get() == 300 {
                Err(Unposted::Refused("HTTP 422 stop".to_owned()))
            } else {
                thread::sleep(Duration::from_millis(20));
                Ok(RawCreatedReply {
                    html_url: format!(
                        "https://github.com/acme/widget/pull/42#discussion_r{}",
                        reply.comment_id().get()
                    ),
                })
            }
        });

        assert_eq!(attempted.load(Ordering::SeqCst), REPLY_WORKERS_MAX);
        assert_eq!(outcomes.len(), count);
        assert!(outcomes[..REPLY_WORKERS_MAX].iter().all(Option::is_some));
        assert!(outcomes[REPLY_WORKERS_MAX..].iter().all(Option::is_none));
    }

    #[test]
    fn reduce_reply_outcomes_picks_deterministic_first_review_url_under_reversed_completion() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let replies = vec![
            sample_reply_candidate("r1", 101, "first"),
            sample_reply_candidate("r2", 102, "second"),
            sample_reply_candidate("r3", 103, "third"),
            sample_reply_candidate("r4", 104, "fourth"),
        ];
        write_reply_report_with_pending(&review_path, &replies);
        let files = sample_reply_files(&replies);
        let barrier = std::sync::Barrier::new(replies.len());

        let outcomes = submit_replies_with(&replies, &files, |reply, _| {
            barrier.wait();
            let sleep_ms = match reply.comment_id().get() {
                101 => 60,
                102 => 40,
                103 => 20,
                _ => 0,
            };
            if sleep_ms > 0 {
                thread::sleep(Duration::from_millis(sleep_ms));
            }
            Ok(RawCreatedReply {
                html_url: format!(
                    "https://github.com/acme/widget/pull/42#discussion_r{}",
                    reply.comment_id().get()
                ),
            })
        });

        let matched_findings = BTreeMap::new();
        let context = ReplyPostContext {
            review_path: &review_path,
            page: &page,
            reviewed_head: &sha,
            matched_findings: &matched_findings,
        };
        let mut first_review_url = None;
        let mut matched_replies = BTreeMap::new();
        let mut any_posted = false;

        reduce_reply_outcomes(
            &context,
            &replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )
        .unwrap();

        assert!(any_posted);
        assert_eq!(
            first_review_url.as_ref().map(ReviewLink::url),
            Some("https://github.com/acme/widget/pull/42#discussion_r101")
        );
        assert_eq!(matched_replies.len(), 4);
    }

    #[test]
    fn reduce_reply_outcomes_clears_pending_post_when_all_refused() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let replies = vec![
            sample_reply_candidate("r1", 101, "first"),
            sample_reply_candidate("r2", 102, "second"),
        ];
        write_reply_report_with_pending(&review_path, &replies);

        let outcomes = vec![
            Some(Err(Unposted::Refused("HTTP 422 first".to_owned()))),
            Some(Err(Unposted::Refused("HTTP 422 second".to_owned()))),
        ];
        let matched_findings = BTreeMap::new();
        let context = ReplyPostContext {
            review_path: &review_path,
            page: &page,
            reviewed_head: &sha,
            matched_findings: &matched_findings,
        };
        let mut first_review_url = None;
        let mut matched_replies = BTreeMap::new();
        let mut any_posted = false;

        let err = reduce_reply_outcomes(
            &context,
            &replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )
        .unwrap_err();

        assert!(matches!(err, Unposted::Refused(ref why) if why == "HTTP 422 first"));
        let saved = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert!(saved.pending_post().is_none());
        assert_eq!(saved.already_posted_replies_count(), 0);
    }

    #[test]
    fn reduce_reply_outcomes_persists_partial_posted_and_clears_pending_on_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let replies = vec![
            sample_reply_candidate("r1", 101, "first"),
            sample_reply_candidate("r2", 102, "second"),
            sample_reply_candidate("r3", 103, "third"),
        ];
        write_reply_report_with_pending(&review_path, &replies);

        let outcomes = vec![
            Some(Ok(RawCreatedReply {
                html_url: "https://github.com/acme/widget/pull/42#discussion_r101".to_owned(),
            })),
            Some(Err(Unposted::Refused("HTTP 422 rejected".to_owned()))),
            None,
        ];
        let matched_findings = BTreeMap::new();
        let context = ReplyPostContext {
            review_path: &review_path,
            page: &page,
            reviewed_head: &sha,
            matched_findings: &matched_findings,
        };
        let mut first_review_url = None;
        let mut matched_replies = BTreeMap::new();
        let mut any_posted = false;

        let err = reduce_reply_outcomes(
            &context,
            &replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )
        .unwrap_err();

        assert!(matches!(err, Unposted::InDoubt(ref why) if why == "HTTP 422 rejected"));
        let saved = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert!(saved.pending_post().is_none());
        assert_eq!(saved.already_posted_replies_count(), 1);
    }

    #[test]
    fn reduce_reply_outcomes_persists_multi_id_pending_post_on_partial_in_doubt() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let replies = vec![
            sample_reply_candidate("r1", 101, "first"),
            sample_reply_candidate("r2", 102, "second"),
            sample_reply_candidate("r3", 103, "third"),
            sample_reply_candidate("r4", 104, "fourth"),
        ];
        write_reply_report_with_pending(&review_path, &replies);

        let outcomes = vec![
            Some(Ok(RawCreatedReply {
                html_url: "https://github.com/acme/widget/pull/42#discussion_r101".to_owned(),
            })),
            Some(Err(Unposted::InDoubt("timeout on r2".to_owned()))),
            Some(Err(Unposted::InDoubt("timeout on r3".to_owned()))),
            None,
        ];
        let matched_findings = BTreeMap::new();
        let context = ReplyPostContext {
            review_path: &review_path,
            page: &page,
            reviewed_head: &sha,
            matched_findings: &matched_findings,
        };
        let mut first_review_url = None;
        let mut matched_replies = BTreeMap::new();
        let mut any_posted = false;

        let err = reduce_reply_outcomes(
            &context,
            &replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )
        .unwrap_err();

        assert!(matches!(err, Unposted::InDoubt(ref why) if why == "timeout on r2"));
        let saved = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert_eq!(saved.already_posted_replies_count(), 1);
        let pending = saved.pending_post().unwrap();
        let pending_reply_ids: Vec<&str> =
            pending.reply_ids().iter().map(FindingId::as_str).collect();
        assert_eq!(pending_reply_ids, vec!["r2", "r3"]);
    }

    #[test]
    fn reduce_reply_outcomes_treats_unparseable_url_without_fallback_as_in_doubt() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let replies = vec![
            sample_reply_candidate("r1", 101, "first"),
            sample_reply_candidate("r2", 102, "second"),
        ];
        write_reply_report_with_pending(&review_path, &replies);

        let outcomes = vec![
            Some(Ok(RawCreatedReply {
                html_url: "https://evil.example/acme/widget/pull/42#discussion_r101".to_owned(),
            })),
            Some(Ok(RawCreatedReply {
                html_url: "https://github.com/acme/widget/pull/42#discussion_r102".to_owned(),
            })),
        ];
        let matched_findings = BTreeMap::new();
        let context = ReplyPostContext {
            review_path: &review_path,
            page: &page,
            reviewed_head: &sha,
            matched_findings: &matched_findings,
        };
        let mut first_review_url = None;
        let mut matched_replies = BTreeMap::new();
        let mut any_posted = false;

        let err = reduce_reply_outcomes(
            &context,
            &replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )
        .unwrap_err();

        assert!(matches!(err, Unposted::InDoubt(_)));
        let saved = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert_eq!(saved.already_posted_replies_count(), 1);
        let pending = saved.pending_post().unwrap();
        let pending_reply_ids: Vec<&str> =
            pending.reply_ids().iter().map(FindingId::as_str).collect();
        assert_eq!(pending_reply_ids, vec!["r1"]);
    }

    #[test]
    fn reduce_reply_outcomes_leaves_pending_post_intact_when_none_posted_and_in_doubt() {
        let dir = tempfile::tempdir().unwrap();
        let page = sample_page();
        let sha = GitOid::parse(SHA_A).unwrap();
        let review_path = dir.path().join(REVIEW_JSON_FILE);
        let replies = vec![
            sample_reply_candidate("r1", 101, "first"),
            sample_reply_candidate("r2", 102, "second"),
        ];
        write_reply_report_with_pending(&review_path, &replies);

        let outcomes = vec![
            Some(Err(Unposted::Refused("HTTP 422 first".to_owned()))),
            Some(Err(Unposted::InDoubt("timeout second".to_owned()))),
        ];
        let matched_findings = BTreeMap::new();
        let context = ReplyPostContext {
            review_path: &review_path,
            page: &page,
            reviewed_head: &sha,
            matched_findings: &matched_findings,
        };
        let mut first_review_url = None;
        let mut matched_replies = BTreeMap::new();
        let mut any_posted = false;

        let err = reduce_reply_outcomes(
            &context,
            &replies,
            outcomes,
            &mut first_review_url,
            &mut matched_replies,
            &mut any_posted,
        )
        .unwrap_err();

        assert!(matches!(err, Unposted::InDoubt(ref why) if why == "timeout second"));
        let saved = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert_eq!(saved.already_posted_replies_count(), 0);
        let pending = saved.pending_post().unwrap();
        let pending_reply_ids: Vec<&str> =
            pending.reply_ids().iter().map(FindingId::as_str).collect();
        assert_eq!(pending_reply_ids, vec!["r1", "r2"]);
    }
}

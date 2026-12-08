use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_domain::reviews::{
    DiffSide, FINDING_BODY_BYTES_MAX, FINDING_SUMMARY_BYTES_MAX, FINDINGS_MAX, FindingId,
    POSTED_URL_BYTES_MAX, REVIEW_JSON_BYTES_MAX, REVIEW_JSON_FILE, ReviewFinding, ReviewPath,
    ReviewReport, pr_reviews_dir, review_dir,
};
use lune_protocol::github::{PullPage, WorkNumber};
use lune_protocol::status::RefusalScope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::Builder as TempFileBuilder;
use tonic::Code;

use crate::api::{
    InspectReviewPostRequest, InspectReviewPostResponse, On, PostReviewCommentsRequest,
    PostReviewCommentsResponse, ReviewPostCandidate, post_review_comments_response,
};
use crate::links::Link;
use crate::program::{self, Ran, Wanted};
use crate::{git, log, state};

pub const GH: Duration = Duration::from_mins(1);

const GIT: Duration = Duration::from_secs(30);

pub const INSPECTING: Duration = GH.saturating_add(GIT);

pub const POSTING: Duration = GH.saturating_mul(3);

pub const SHORT_SHA_LEN: usize = 12;

pub const REVIEW_EVENT: &str = "COMMENT";

pub const REVIEW_DIRS_MAX: usize = 256;

pub const POSTED_COMMENTS_MAX: usize = FINDINGS_MAX * 4;

pub const SAVE_WARNING_BYTES_MAX: usize = 2048;

const GH_UNAUTHENTICATED: i32 = 4;

const _: () = assert!(GH.as_secs() > 0);
const _: () = assert!(INSPECTING.as_secs() > GH.as_secs());
const _: () = assert!(POSTING.as_secs() > GH.as_secs());
const _: () = assert!(SHORT_SHA_LEN > 0 && SHORT_SHA_LEN <= 40);
const _: () = assert!(REVIEW_DIRS_MAX > 0);
const _: () = assert!(POSTED_COMMENTS_MAX >= FINDINGS_MAX);
const _: () = assert!(SAVE_WARNING_BYTES_MAX > 0);

#[must_use]
pub fn short_sha(oid: &GitOid) -> &str {
    let raw = oid.as_str();
    assert!(raw.len() >= SHORT_SHA_LEN);
    &raw[..SHORT_SHA_LEN]
}

pub fn parse_pull_link(raw: &str) -> Result<PullPage, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("give a GitHub pull request link".to_owned());
    }
    let page = PullPage::parse(trimmed)
        .ok()
        .or_else(|| {
            let link = Link::parse(trimmed)?;
            match link.label() {
                WorkNumber::Pull(_) => link.pull_page(),
                WorkNumber::Issue(_) => None,
            }
        })
        .ok_or_else(|| format!("{trimmed:?} is not a GitHub pull request link"))?;
    if !page.is_on_github() {
        return Err(format!(
            "only pull requests on github.com are reviewed, not {}",
            page.url()
        ));
    }
    Ok(page)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLink(String);

impl ReviewLink {
    pub fn parse(raw: &str, page: &PullPage) -> Result<ReviewLink, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("gh returned an empty review URL".to_owned());
        }
        if trimmed.len() > POSTED_URL_BYTES_MAX {
            return Err(format!("review URL exceeds {POSTED_URL_BYTES_MAX} bytes"));
        }
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(format!(
                "review URL {trimmed:?} contains invalid characters"
            ));
        }
        let expected_prefix = page.url();
        let matches_pull = trimmed == expected_prefix
            || trimmed
                .strip_prefix(expected_prefix)
                .is_some_and(|rest| rest.starts_with('#') || rest.starts_with('/'));
        if !matches_pull {
            return Err(format!(
                "gh returned review URL {trimmed:?}, which does not belong to {expected_prefix}"
            ));
        }
        Ok(ReviewLink(trimmed.to_owned()))
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ReviewLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostCandidate {
    pub id: FindingId,
    pub path: ReviewPath,
    pub line: NonZeroU32,
    pub start_line: Option<NonZeroU32>,
    pub side: DiffSide,
    pub summary: String,
    pub body: String,
}

impl PostCandidate {
    fn from_finding(finding: &ReviewFinding) -> Result<PostCandidate, String> {
        assert!(finding.is_postable());
        let body = finding
            .body
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "finding {}: comment finding has no draft body",
                    finding.id.as_str()
                )
            })?;
        Ok(PostCandidate {
            id: finding.id.clone(),
            path: finding.path.clone(),
            line: finding.line,
            start_line: finding.start_line,
            side: finding.side,
            summary: finding.summary.clone(),
            body: body.to_owned(),
        })
    }

    #[must_use]
    pub fn to_api(&self) -> ReviewPostCandidate {
        ReviewPostCandidate {
            id: self.id.as_str().to_owned(),
            path: self.path.as_str().to_owned(),
            line: self.line.get(),
            start_line: self.start_line.map(NonZeroU32::get),
            side: self.side.as_str().to_owned(),
            summary: self.summary.clone(),
            body: self.body.clone(),
        }
    }

    pub fn of_api(raw: ReviewPostCandidate) -> Result<PostCandidate, String> {
        let id = FindingId::parse(&raw.id)?;
        let path = ReviewPath::parse(&raw.path)?;
        let line = NonZeroU32::new(raw.line)
            .ok_or_else(|| format!("candidate {id}: line must be positive"))?;
        let start_line = match raw.start_line {
            None => None,
            Some(start) => {
                let start = NonZeroU32::new(start)
                    .ok_or_else(|| format!("candidate {id}: start_line must be positive"))?;
                if start >= line {
                    return Err(format!(
                        "candidate {id}: start_line ({start}) must be less than line ({line})"
                    ));
                }
                Some(start)
            }
        };
        let side = parse_diff_side(&raw.side)?;
        if raw.summary.trim().is_empty() || raw.summary.len() > FINDING_SUMMARY_BYTES_MAX {
            return Err(format!("candidate {id}: invalid summary"));
        }
        if raw.body.trim().is_empty() || raw.body.len() > FINDING_BODY_BYTES_MAX {
            return Err(format!("candidate {id}: invalid body"));
        }
        Ok(PostCandidate {
            id,
            path,
            line,
            start_line,
            side,
            summary: raw.summary,
            body: raw.body,
        })
    }
}

fn parse_diff_side(raw: &str) -> Result<DiffSide, String> {
    match raw.trim() {
        "RIGHT" => Ok(DiffSide::Right),
        "LEFT" => Ok(DiffSide::Left),
        other => Err(format!("unknown diff side {other:?}")),
    }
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

    #[must_use]
    pub fn page(&self) -> &PullPage {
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
pub struct InspectedReviewPost {
    pub page: PullPage,
    pub reviewed_head: GitOid,
    pub live_head: GitOid,
    pub candidates: Vec<PostCandidate>,
    pub already_posted: u32,
    pub skipped: u32,
}

impl InspectedReviewPost {
    #[must_use]
    pub fn head_moved(&self) -> bool {
        self.reviewed_head != self.live_head
    }

    #[must_use]
    pub fn answer(self) -> InspectReviewPostResponse {
        InspectReviewPostResponse {
            reviewed_head: self.reviewed_head.to_string(),
            live_head: self.live_head.to_string(),
            candidates: self.candidates.iter().map(PostCandidate::to_api).collect(),
            already_posted: self.already_posted,
            skipped: self.skipped,
        }
    }

    pub fn of(
        page: PullPage,
        response: InspectReviewPostResponse,
    ) -> Result<InspectedReviewPost, String> {
        let reviewed_head = GitOid::parse(&response.reviewed_head)
            .map_err(|why| format!("reviewed_head: {why}"))?;
        let live_head =
            GitOid::parse(&response.live_head).map_err(|why| format!("live_head: {why}"))?;
        if response.candidates.len() > FINDINGS_MAX {
            return Err(format!(
                "luned listed {} candidates, exceeding {FINDINGS_MAX}",
                response.candidates.len()
            ));
        }
        let mut candidates = Vec::with_capacity(response.candidates.len());
        for raw in response.candidates {
            candidates.push(PostCandidate::of_api(raw)?);
        }
        assert!(candidates.len() <= FINDINGS_MAX);
        Ok(InspectedReviewPost {
            page,
            reviewed_head,
            live_head,
            candidates,
            already_posted: response.already_posted,
            skipped: response.skipped,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    page: PullPage,
    dir: Option<Dir>,
    reviewed_head: GitOid,
    allow_outdated: bool,
}

impl Submission {
    #[must_use]
    pub fn new(
        page: PullPage,
        dir: Option<Dir>,
        reviewed_head: GitOid,
        allow_outdated: bool,
    ) -> Submission {
        Submission {
            page,
            dir,
            reviewed_head,
            allow_outdated,
        }
    }

    #[must_use]
    pub fn page(&self) -> &PullPage {
        &self.page
    }

    #[must_use]
    pub fn reviewed_head(&self) -> &GitOid {
        &self.reviewed_head
    }

    #[must_use]
    pub const fn allow_outdated(&self) -> bool {
        self.allow_outdated
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>) -> PostReviewCommentsRequest {
        PostReviewCommentsRequest {
            on,
            url: self.page.url().to_owned(),
            dir: self.dir.as_ref().map(|dir| dir.as_str().to_owned()),
            reviewed_head: self.reviewed_head.as_str().to_owned(),
            allow_outdated: self.allow_outdated,
        }
    }

    pub fn of(request: PostReviewCommentsRequest) -> Result<(Option<On>, Submission), String> {
        let page = parse_pull_link(&request.url)?;
        let dir = request.dir.map(|raw| Dir::parse(&raw)).transpose()?;
        let reviewed_head =
            GitOid::parse(&request.reviewed_head).map_err(|why| format!("reviewed_head: {why}"))?;
        Ok((
            request.on,
            Submission {
                page,
                dir,
                reviewed_head,
                allow_outdated: request.allow_outdated,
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
            self.allow_outdated,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedReview {
    pub page: PullPage,
    pub reviewed_head: GitOid,
    pub review_url: ReviewLink,
    pub posted_count: u32,
    pub save_warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostOutcome {
    Posted(PostedReview),
    HeadMoved {
        reviewed_head: GitOid,
        live_head: GitOid,
    },
}

impl PostOutcome {
    #[must_use]
    pub fn answer(self) -> PostReviewCommentsResponse {
        match self {
            PostOutcome::Posted(posted) => PostReviewCommentsResponse {
                outcome: Some(post_review_comments_response::Outcome::Posted(
                    post_review_comments_response::Posted {
                        review_url: posted.review_url.url().to_owned(),
                        posted_count: posted.posted_count,
                        save_warning: posted.save_warning,
                    },
                )),
            },
            PostOutcome::HeadMoved {
                reviewed_head,
                live_head,
            } => PostReviewCommentsResponse {
                outcome: Some(post_review_comments_response::Outcome::HeadMoved(
                    post_review_comments_response::HeadMoved {
                        reviewed_head: reviewed_head.to_string(),
                        live_head: live_head.to_string(),
                    },
                )),
            },
        }
    }

    pub fn of(
        page: PullPage,
        reviewed_head: GitOid,
        response: PostReviewCommentsResponse,
    ) -> Result<PostOutcome, String> {
        match response.outcome {
            Some(post_review_comments_response::Outcome::Posted(posted)) => {
                let review_url = ReviewLink::parse(&posted.review_url, &page)?;
                if posted.posted_count == 0 {
                    return Err("luned reported 0 posted comments".to_owned());
                }
                let save_warning = match posted.save_warning {
                    None => None,
                    Some(warning) => {
                        if warning.len() > SAVE_WARNING_BYTES_MAX {
                            return Err(format!(
                                "save_warning exceeds {SAVE_WARNING_BYTES_MAX} bytes"
                            ));
                        }
                        Some(warning)
                    }
                };
                Ok(PostOutcome::Posted(PostedReview {
                    page,
                    reviewed_head,
                    review_url,
                    posted_count: posted.posted_count,
                    save_warning,
                }))
            }
            Some(post_review_comments_response::Outcome::HeadMoved(moved)) => {
                let returned_reviewed = GitOid::parse(&moved.reviewed_head)
                    .map_err(|why| format!("reviewed_head: {why}"))?;
                let live_head =
                    GitOid::parse(&moved.live_head).map_err(|why| format!("live_head: {why}"))?;
                if returned_reviewed != reviewed_head {
                    return Err(format!(
                        "luned returned reviewed_head {returned_reviewed}, expected {reviewed_head}"
                    ));
                }
                if live_head == reviewed_head {
                    return Err("luned reported head moved with identical commits".to_owned());
                }
                Ok(PostOutcome::HeadMoved {
                    reviewed_head,
                    live_head,
                })
            }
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
    page: &PullPage,
    dir: Option<&Dir>,
) -> Result<InspectedReviewPost, String> {
    let wanted = Wanted::always();
    inspect_at_while(state_dir, page, dir, &wanted)
        .expect("Wanted::always never cancels inspection")
}

#[must_use]
pub fn inspect_at_while(
    state_dir: &Path,
    page: &PullPage,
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
    let mut candidates = Vec::new();
    for finding in report.postable_comments() {
        match PostCandidate::from_finding(finding) {
            Ok(candidate) => candidates.push(candidate),
            Err(why) => return Some(Err(why)),
        }
    }
    let (already_posted, skipped) = report.comment_counts();
    assert!(candidates.len() <= FINDINGS_MAX);
    Some(Ok(InspectedReviewPost {
        page: page.clone(),
        reviewed_head,
        live_head,
        candidates,
        already_posted,
        skipped,
    }))
}

pub fn post_at(
    state_dir: &Path,
    page: &PullPage,
    dir: Option<&Dir>,
    reviewed_head: &GitOid,
    allow_outdated: bool,
) -> Result<PostOutcome, Unposted> {
    let review_path = review_dir(state_dir, page, reviewed_head)
        .map_err(Unposted::Refused)?
        .join(REVIEW_JSON_FILE);
    let report = read_review_report(&review_path, reviewed_head).map_err(Unposted::Refused)?;

    let mut postable = Vec::new();
    for finding in report.postable_comments() {
        let candidate = PostCandidate::from_finding(finding).map_err(Unposted::Refused)?;
        postable.push(candidate);
    }
    if postable.is_empty() {
        let (already_posted, _skipped) = report.comment_counts();
        let target = format!("{}{}", page.repository(), page.number());
        let why = if already_posted > 0 {
            format!("all {already_posted} comment finding(s) on {target} are already posted")
        } else {
            format!("no unposted comment findings to post for {target}")
        };
        return Err(Unposted::Refused(why));
    }

    if !allow_outdated {
        let live_head = fetch_live_head(page, dir).map_err(Unposted::Refused)?;
        if live_head != *reviewed_head {
            return Ok(PostOutcome::HeadMoved {
                reviewed_head: reviewed_head.clone(),
                live_head,
            });
        }
    }

    let payload = build_review_payload(reviewed_head, &postable);
    let payload_bytes = serde_json::to_vec(&payload)
        .map_err(|error| Unposted::Refused(format!("could not encode review payload: {error}")))?;
    let mut payload_file = TempFileBuilder::new()
        .prefix("lune-review-post-")
        .suffix(".json")
        .tempfile()
        .map_err(|error| {
            Unposted::Refused(format!("could not create temporary payload file: {error}"))
        })?;
    payload_file
        .write_all(&payload_bytes)
        .and_then(|()| payload_file.flush())
        .map_err(|error| {
            Unposted::Refused(format!("could not write review payload file: {error}"))
        })?;

    let created = submit_review_file(page, dir, payload_file.path())?;
    let review_url = ReviewLink::parse(&created.html_url, page).map_err(Unposted::InDoubt)?;

    let matched_urls = match created.id {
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

    assert_eq!(matched_urls.len(), postable.len());
    let posted_count = u32::try_from(postable.len()).expect("postable count fits in u32");

    let save_warning =
        match persist_posted_urls(&review_path, reviewed_head, &report, &matched_urls) {
            Ok(()) => None,
            Err(why) => {
                log::say(&format!(
                    "review posted at {}, but {} could not be updated: {why}",
                    review_url.url(),
                    review_path.display()
                ));
                Some(clamp_warning(&format!(
                    "review posted, but review.json could not be updated: {why}"
                )))
            }
        };

    Ok(PostOutcome::Posted(PostedReview {
        page: page.clone(),
        reviewed_head: reviewed_head.clone(),
        review_url,
        posted_count,
        save_warning,
    }))
}

#[derive(Serialize)]
struct ReviewPayload<'a> {
    commit_id: &'a str,
    event: &'static str,
    body: &'static str,
    comments: Vec<ReviewCommentPayload<'a>>,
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
            path: candidate.path.as_str(),
            start_line: candidate.start_line.map(NonZeroU32::get),
            start_side: candidate.start_line.map(|_| candidate.side.as_str()),
            line: candidate.line.get(),
            side: candidate.side.as_str(),
            body: candidate.body.as_str(),
        })
        .collect();
    ReviewPayload {
        commit_id: reviewed_head.as_str(),
        event: REVIEW_EVENT,
        body,
        comments,
    }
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
    if let Some(dir) = dir
        && Path::new(dir.as_str()).is_dir()
    {
        gh.current_dir(dir.as_str());
    }
    gh
}

fn fetch_live_head(page: &PullPage, dir: Option<&Dir>) -> Result<GitOid, String> {
    let wanted = Wanted::always();
    fetch_live_head_while(page, dir, &wanted).expect("Wanted::always never cancels")
}

fn fetch_live_head_while(
    page: &PullPage,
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
            let why = gh_error_detail(&stdout, &stderr, status);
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

fn submit_review_file(
    page: &PullPage,
    dir: Option<&Dir>,
    payload_path: &Path,
) -> Result<RawCreatedReview, Unposted> {
    let endpoint = format!(
        "repos/{}/{}/pulls/{}/reviews",
        page.repository().owner(),
        page.repository().name(),
        page.number().get()
    );
    let mut gh = gh_command(dir);
    gh.args(["api", &endpoint, "--method", "POST", "--input"])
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
            let why = gh_error_detail(&stdout, &stderr, status);
            let said = format!("gh api: {why}");
            return Err(if posted_none(&why, status) {
                Unposted::Refused(said)
            } else {
                Unposted::InDoubt(said)
            });
        }
    };
    serde_json::from_slice(&stdout).map_err(|error| {
        Unposted::InDoubt(format!(
            "gh api returned unreadable review response: {error}"
        ))
    })
}

fn fetch_review_comments(
    page: &PullPage,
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
    gh.args(["api", "--paginate", &endpoint]);
    let ran = program::run(&mut gh, GH).map_err(|error| unrun("gh", &gh, &error))?;
    let stdout = match ran {
        Ran::Stuck => return Err("gh api did not answer in time".to_owned()),
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended {
            status,
            stdout,
            stderr,
        } => return Err(gh_error_detail(&stdout, &stderr, status)),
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
    for page in stream {
        let batch = page.map_err(|error| format!("unreadable review comments JSON: {error}"))?;
        for comment in batch {
            if comments.len() >= POSTED_COMMENTS_MAX {
                return Ok(comments);
            }
            comments.push(comment);
        }
    }
    Ok(comments)
}

fn match_comment_urls(
    candidates: &[PostCandidate],
    comments: &[RawPostedComment],
    page: &PullPage,
    review_url: &ReviewLink,
) -> BTreeMap<FindingId, String> {
    let mut used = vec![false; comments.len()];
    let mut matched = BTreeMap::new();

    for candidate in candidates {
        if let Some(index) = find_comment_index(candidate, comments, &used, true) {
            used[index] = true;
            if let Ok(link) = ReviewLink::parse(&comments[index].html_url, page) {
                matched.insert(candidate.id.clone(), link.url().to_owned());
            }
        }
    }

    for candidate in candidates {
        if matched.contains_key(&candidate.id) {
            continue;
        }
        if let Some(index) = find_comment_index(candidate, comments, &used, false) {
            used[index] = true;
            if let Ok(link) = ReviewLink::parse(&comments[index].html_url, page) {
                matched.insert(candidate.id.clone(), link.url().to_owned());
            }
        }
    }

    if matched.len() < candidates.len() && comments.len() == candidates.len() {
        for (index, candidate) in candidates.iter().enumerate() {
            if matched.contains_key(&candidate.id) || used[index] {
                continue;
            }
            if let Ok(link) = ReviewLink::parse(&comments[index].html_url, page) {
                used[index] = true;
                matched.insert(candidate.id.clone(), link.url().to_owned());
            }
        }
    }

    for candidate in candidates {
        matched
            .entry(candidate.id.clone())
            .or_insert_with(|| review_url.url().to_owned());
    }
    assert_eq!(matched.len(), candidates.len());
    matched
}

fn find_comment_index(
    candidate: &PostCandidate,
    comments: &[RawPostedComment],
    used: &[bool],
    strict: bool,
) -> Option<usize> {
    assert_eq!(comments.len(), used.len());
    let want_line = candidate.line.get();
    let want_side = candidate.side.as_str();
    for (index, comment) in comments.iter().enumerate() {
        if used[index] {
            continue;
        }
        if comment.path != candidate.path.as_str() {
            continue;
        }
        let line_matches =
            comment.line == Some(want_line) || comment.original_line == Some(want_line);
        if !line_matches {
            continue;
        }
        if strict {
            let side_matches = comment
                .side
                .as_deref()
                .is_none_or(|side| side.eq_ignore_ascii_case(want_side));
            if !side_matches {
                continue;
            }
            if comment.body != candidate.body {
                continue;
            }
        } else if normalize_newlines(&comment.body) != normalize_newlines(&candidate.body) {
            continue;
        }
        return Some(index);
    }
    None
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn fallback_urls(
    candidates: &[PostCandidate],
    review_url: &ReviewLink,
) -> BTreeMap<FindingId, String> {
    candidates
        .iter()
        .map(|candidate| (candidate.id.clone(), review_url.url().to_owned()))
        .collect()
}

fn locate_review_report(
    state_dir: &Path,
    page: &PullPage,
    live_head: &GitOid,
    dir: Option<&Dir>,
) -> Result<(GitOid, PathBuf, ReviewReport), String> {
    let pr_dir = pr_reviews_dir(state_dir, page)?;
    let live_path = review_dir(state_dir, page, live_head)?.join(REVIEW_JSON_FILE);
    if live_path.is_file() {
        let report = read_review_report(&live_path, live_head)?;
        return Ok((live_head.clone(), live_path, report));
    }

    if let Some(dir) = dir
        && let Ok(local_head) = git::head_oid(dir)
        && local_head != *live_head
    {
        let local_path = review_dir(state_dir, page, &local_head)?.join(REVIEW_JSON_FILE);
        if local_path.is_file() {
            let report = read_review_report(&local_path, &local_head)?;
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

    let mut best: Option<(SystemTime, GitOid, PathBuf)> = None;
    for entry in entries.take(REVIEW_DIRS_MAX) {
        let Ok(entry) = entry else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(sha) = GitOid::parse(&name) else {
            continue;
        };
        let candidate_path = entry.path().join(REVIEW_JSON_FILE);
        let Ok(metadata) = fs::metadata(&candidate_path) else {
            continue;
        };
        if !metadata.is_file() {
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
    let report = read_review_report(&path, &reviewed_head)?;
    Ok((reviewed_head, path, report))
}

fn no_review_found(page: &PullPage) -> String {
    format!(
        "no review found for {}{}; run `lune review {}` first",
        page.repository(),
        page.number(),
        page.url()
    )
}

fn read_review_report(path: &Path, expected_head: &GitOid) -> Result<ReviewReport, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.len() > REVIEW_JSON_BYTES_MAX as u64 {
        return Err(format!(
            "{} exceeds {REVIEW_JSON_BYTES_MAX} bytes",
            path.display()
        ));
    }
    let raw = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let report = ReviewReport::parse(&raw)?;
    report.validate_for_head(expected_head)?;
    Ok(report)
}

fn persist_posted_urls(
    path: &Path,
    expected_head: &GitOid,
    fallback: &ReviewReport,
    posted_urls: &BTreeMap<FindingId, String>,
) -> Result<(), String> {
    let mut report = read_review_report(path, expected_head).unwrap_or_else(|_| fallback.clone());
    for finding in &mut report.findings {
        if let Some(url) = posted_urls.get(&finding.id) {
            finding.posted_url = Some(url.clone());
        }
    }
    report.validate_for_head(expected_head)?;
    let encoded = serde_json::to_string_pretty(&report)
        .map_err(|error| format!("could not encode review.json: {error}"))?;
    let mut content = encoded;
    content.push('\n');
    atomic_write(path, content.as_bytes())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let tmp = TempFileBuilder::new()
        .prefix(".review.json.")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|error| format!("{}: {error}", parent.display()))?;
    let write_result: io::Result<()> = (|| {
        let mut file: &File = tmp.as_file();
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        return Err(format!("{}: {error}", path.display()));
    }
    tmp.persist(path)
        .map(|_| ())
        .map_err(|error| format!("{}: {}", path.display(), error.error))
}

fn gh_error_detail(stdout: &[u8], stderr: &[u8], status: ExitStatus) -> String {
    let stderr_line = String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned);
    let api_detail = extract_github_api_error(stdout);
    match (stderr_line, api_detail) {
        (Some(err), Some(detail)) if !err.contains(&detail) => format!("{err}: {detail}"),
        (Some(err), _) => err,
        (None, Some(detail)) => detail,
        (None, None) => status.to_string(),
    }
}

fn extract_github_api_error(stdout: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stdout).ok()?;
    let mut parts = Vec::new();
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        for item in errors.iter().take(4) {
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

fn posted_none(why: &str, status: ExitStatus) -> bool {
    if status.code() == Some(GH_UNAUTHENTICATED) {
        return true;
    }
    let lower = why.to_ascii_lowercase();
    let definite_4xx = [
        "http 400",
        "http 401",
        "http 403",
        "http 404",
        "http 422",
        "line could not be resolved",
        "unprocessable entity",
        "validation failed",
        "resource not accessible",
        "not found",
        "forbidden",
        "unauthorized",
        "not logged into",
        "authentication",
        "permission",
    ];
    definite_4xx.iter().any(|needle| lower.contains(needle))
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

fn clamp_warning(text: &str) -> String {
    if text.len() <= SAVE_WARNING_BYTES_MAX {
        return text.to_owned();
    }
    let mut end = SAVE_WARNING_BYTES_MAX;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn sample_page() -> PullPage {
        PullPage::parse("https://github.com/acme/widget/pull/42").unwrap()
    }

    fn sample_candidate(
        id: &str,
        path: &str,
        line: u32,
        start: Option<u32>,
        side: DiffSide,
        body: &str,
    ) -> PostCandidate {
        PostCandidate {
            id: FindingId::parse(id).unwrap(),
            path: ReviewPath::parse(path).unwrap(),
            line: NonZeroU32::new(line).unwrap(),
            start_line: start.map(|n| NonZeroU32::new(n).unwrap()),
            side,
            summary: format!("summary for {id}"),
            body: body.to_owned(),
        }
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
            ReviewLink::parse(
                "https://github.com/acme/widget/pull/42#pullrequestreview-10",
                &page
            )
            .is_ok()
        );
        assert!(
            ReviewLink::parse(
                "https://github.com/acme/widget/pull/42#discussion_r999",
                &page
            )
            .is_ok()
        );
        assert!(
            ReviewLink::parse(
                "https://github.com/acme/widget/pull/420#pullrequestreview-10",
                &page
            )
            .is_err()
        );
        assert!(
            ReviewLink::parse(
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
        let review_url = ReviewLink::parse(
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
                .map(String::as_str),
            Some("https://github.com/acme/widget/pull/42#discussion_r1")
        );
        assert_eq!(
            matched
                .get(&FindingId::parse("f2").unwrap())
                .map(String::as_str),
            Some("https://github.com/acme/widget/pull/42#discussion_r2")
        );
        assert_eq!(
            matched
                .get(&FindingId::parse("f3").unwrap())
                .map(String::as_str),
            Some(review_url.url())
        );
    }

    #[test]
    fn classifies_4xx_and_auth_failures_as_refused_and_5xx_as_in_doubt() {
        let exit1 = ExitStatus::from_raw(1 << 8);
        let exit4 = ExitStatus::from_raw(GH_UNAUTHENTICATED << 8);
        let detail = gh_error_detail(
            br#"{"message":"Unprocessable Entity","errors":[{"message":"Line could not be resolved"}]}"#,
            b"gh: Unprocessable Entity (HTTP 422)\n",
            exit1,
        );
        assert!(detail.contains("Line could not be resolved"), "{detail}");
        assert!(posted_none(&detail, exit1));
        assert!(posted_none("Resource not accessible (HTTP 403)", exit1));
        assert!(posted_none("not logged in", exit4));
        assert!(!posted_none("gh: Internal Server Error (HTTP 500)", exit1));
        assert!(!posted_none("dial tcp: i/o timeout", exit1));
    }

    #[test]
    fn wire_types_round_trip_inspected_and_outcomes() {
        let page = sample_page();
        let sha_a = GitOid::parse(SHA_A).unwrap();
        let sha_b = GitOid::parse(SHA_B).unwrap();
        let inspected = InspectedReviewPost {
            page: page.clone(),
            reviewed_head: sha_a.clone(),
            live_head: sha_b.clone(),
            candidates: vec![sample_candidate(
                "f1",
                "src/a.rs",
                42,
                None,
                DiffSide::Right,
                "check this",
            )],
            already_posted: 1,
            skipped: 2,
        };
        assert!(inspected.head_moved());
        let decoded = InspectedReviewPost::of(page.clone(), inspected.clone().answer()).unwrap();
        assert_eq!(decoded, inspected);

        let moved = PostOutcome::HeadMoved {
            reviewed_head: sha_a.clone(),
            live_head: sha_b,
        };
        let decoded_moved =
            PostOutcome::of(page.clone(), sha_a.clone(), moved.clone().answer()).unwrap();
        assert_eq!(decoded_moved, moved);

        let posted = PostOutcome::Posted(PostedReview {
            page: page.clone(),
            reviewed_head: sha_a.clone(),
            review_url: ReviewLink::parse(
                "https://github.com/acme/widget/pull/42#pullrequestreview-99",
                &page,
            )
            .unwrap(),
            posted_count: 1,
            save_warning: None,
        });
        let decoded_posted = PostOutcome::of(page, sha_a, posted.clone().answer()).unwrap();
        assert_eq!(decoded_posted, posted);
    }
}

use std::fmt;
use std::io;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_protocol::github::{PULL_PAGE_BYTES_MAX, PullPage, WorkNumber};
use lune_protocol::status::RefusalScope;
use serde::{Deserialize, Serialize};
use tonic::Code;

use crate::api::{
    AckKind as WireAckKind, InspectPullAckRequest, InspectPullAckResponse, On, PostPullAckRequest,
    PostPullAckResponse,
};
use crate::links::Link;
use crate::program::{self, Ran, Wanted};
use crate::{git, issues};

pub const GH: Duration = Duration::from_mins(1);

const GIT: Duration = Duration::from_secs(30);

pub const INSPECTING: Duration = GH.saturating_add(GIT);

pub const POSTING: Duration = GH.saturating_mul(2);

pub const NOTE_BYTES_MAX: usize = 8 * 1024;

pub const REVIEW_URL_BYTES_MAX: usize = PULL_PAGE_BYTES_MAX + 64;

pub const SHORT_SHA_LEN: usize = 12;

pub const REVIEW_EVENT: &str = "COMMENT";

const GH_UNAUTHENTICATED: i32 = 4;

const _: () = assert!(GH.as_secs() > 0);
const _: () = assert!(INSPECTING.as_secs() > GH.as_secs());
const _: () = assert!(POSTING.as_secs() > GH.as_secs());
const _: () = assert!(NOTE_BYTES_MAX > 0);
const _: () = assert!(REVIEW_URL_BYTES_MAX > PULL_PAGE_BYTES_MAX);
const _: () = assert!(SHORT_SHA_LEN > 0 && SHORT_SHA_LEN <= 40);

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AckNote(String);

impl AckNote {
    pub fn parse(raw: &str) -> Result<Option<AckNote>, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed.len() > NOTE_BYTES_MAX {
            return Err(format!("note exceeds {NOTE_BYTES_MAX} bytes"));
        }
        if trimmed
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err("note may not contain control characters".to_owned());
        }
        let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
        let normalized = normalized.trim().to_owned();
        if normalized.is_empty() {
            return Ok(None);
        }
        assert!(normalized.len() <= NOTE_BYTES_MAX);
        Ok(Some(AckNote(normalized)))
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLink(String);

impl ReviewLink {
    pub fn parse(raw: &str) -> Result<ReviewLink, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("gh returned an empty review url".to_owned());
        }
        if !trimmed.starts_with("https://") {
            return Err(format!("gh returned {trimmed:?}, not an https review url"));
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
        assert!(trimmed.starts_with("https://"));
        assert!(trimmed.len() <= REVIEW_URL_BYTES_MAX);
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

#[must_use]
pub fn short_sha(oid: &GitOid) -> &str {
    let raw = oid.as_str();
    assert!(raw.len() >= SHORT_SHA_LEN);
    &raw[..SHORT_SHA_LEN]
}

#[must_use]
pub fn ack_line(kind: AckKind, head: &GitOid) -> String {
    format!("{} {}", kind.tag(), head.as_str())
}

#[must_use]
pub fn format_body(kind: AckKind, head: &GitOid, note: Option<&AckNote>) -> String {
    let tail = ack_line(kind, head);
    let body = match note {
        Some(note) => format!("{}\n\n{tail}", note.as_str()),
        None => tail.clone(),
    };
    assert_eq!(body.lines().last(), Some(tail.as_str()));
    assert!(body.ends_with(&tail));
    body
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
    let with_scheme = if clean.starts_with("https://") {
        clean.to_owned()
    } else if let Some(rest) = clean.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        format!("https://{clean}")
    };
    // Strip trailing PR sub-paths like /files, /commits, /checks.
    let canonical = strip_pull_subpath(&with_scheme);
    PullPage::parse(canonical).map_err(|_| format!("{trimmed:?} is no GitHub pull request link"))
}

fn strip_pull_subpath(url: &str) -> &str {
    let Some(pull_at) = url.find("/pull/") else {
        return url;
    };
    let after_pull = pull_at + "/pull/".len();
    match url[after_pull..].find('/') {
        Some(slash) => &url[..after_pull + slash],
        None => url,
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
    pub fn inspect_while(&self, wanted: &Wanted) -> Option<Result<InspectedAck, String>> {
        if !wanted.still() {
            return None;
        }
        let head = match read_pr_head_while(&self.page, wanted)? {
            Ok(head) => head,
            Err(why) => return Some(Err(why)),
        };
        if !wanted.still() {
            return None;
        }
        let local_head = match &self.dir {
            Some(dir) => match git::head_oid(dir) {
                Ok(oid) => Some(oid),
                Err(why) => return Some(Err(why)),
            },
            None => None,
        };
        Some(Ok(InspectedAck {
            page: self.page.clone(),
            head,
            local_head,
        }))
    }

    pub fn inspect(&self) -> Result<InspectedAck, String> {
        self.inspect_while(&Wanted::always())
            .expect("Wanted::always() never cancels ack inspection")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedAck {
    pub page: PullPage,
    pub head: GitOid,
    pub local_head: Option<GitOid>,
}

impl InspectedAck {
    #[must_use]
    pub fn head_moved(&self) -> Option<&GitOid> {
        self.local_head
            .as_ref()
            .filter(|local| *local != &self.head)
    }

    #[must_use]
    pub fn answer(self) -> InspectPullAckResponse {
        InspectPullAckResponse {
            head_oid: self.head.into(),
            local_head_oid: self.local_head.map(String::from),
        }
    }

    pub fn of(page: PullPage, answer: InspectPullAckResponse) -> Result<InspectedAck, String> {
        let InspectPullAckResponse {
            head_oid,
            local_head_oid,
        } = answer;
        let head = GitOid::parse(&head_oid).map_err(|why| format!("head_oid: {why}"))?;
        let local_head = local_head_oid
            .map(|oid| GitOid::parse(&oid).map_err(|why| format!("local_head_oid: {why}")))
            .transpose()?;
        Ok(InspectedAck {
            page,
            head,
            local_head,
        })
    }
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
        let note = match note {
            Some(raw) => AckNote::parse(&raw)?,
            None => None,
        };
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
    pub fn body(&self) -> String {
        format_body(self.kind, &self.head, self.note.as_ref())
    }

    pub fn post(&self) -> Result<PostedAck, Unposted> {
        post_review(&self.page, &self.head, self.kind, self.note.as_ref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedAck {
    pub page: PullPage,
    pub kind: AckKind,
    pub head: GitOid,
    pub review_url: ReviewLink,
}

impl PostedAck {
    #[must_use]
    pub fn answer(self) -> PostPullAckResponse {
        PostPullAckResponse {
            review_url: self.review_url.url().to_owned(),
        }
    }

    pub fn of(
        page: PullPage,
        kind: AckKind,
        head: GitOid,
        answer: &PostPullAckResponse,
    ) -> Result<PostedAck, String> {
        let review_url = ReviewLink::parse(&answer.review_url)?;
        Ok(PostedAck {
            page,
            kind,
            head,
            review_url,
        })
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

pub fn inspect_for_cli(page: &PullPage, cwd: Option<&Dir>) -> Result<InspectedAck, String> {
    let dir = cwd.filter(|dir| cwd_matches_repo(dir, page)).cloned();
    Inspection::new(page.clone(), dir).inspect()
}

fn cwd_matches_repo(dir: &Dir, page: &PullPage) -> bool {
    if !page.is_on_github() {
        return false;
    }
    let Ok(remotes) = issues::remotes(dir) else {
        return false;
    };
    remotes
        .iter()
        .any(|remote| remote.on.repository() == page.repository())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewedPull {
    state: String,
    head_ref_oid: String,
}

fn read_pr_head_while(page: &PullPage, wanted: &Wanted) -> Option<Result<GitOid, String>> {
    let url = page.url();
    let mut gh = Command::new("gh");
    git::local(gh.args(["pr", "view", url, "--json", "state,headRefOid"]));
    let ran = match program::run_while(&mut gh, GH, wanted) {
        Ok(Some(ran)) => ran,
        Ok(None) => return None,
        Err(error) => {
            return Some(Err(format!("gh pr view {url} could not be run: {error}")));
        }
    };
    let said = match ran.answer() {
        Ok(said) => said,
        Err(why) => return Some(Err(format!("gh pr view {url}: {why}"))),
    };
    let viewed: ViewedPull = match serde_json::from_slice(&said) {
        Ok(viewed) => viewed,
        Err(why) => {
            return Some(Err(format!(
                "gh pr view {url} said what does not read: {why}"
            )));
        }
    };
    if viewed.state != "OPEN" {
        return Some(Err(format!(
            "{} is {} now",
            page.number(),
            viewed.state.to_lowercase()
        )));
    }
    let head = match GitOid::parse(&viewed.head_ref_oid) {
        Ok(head) => head,
        Err(why) => {
            return Some(Err(format!(
                "gh pr view {url} returned an invalid headRefOid: {why}"
            )));
        }
    };
    Some(Ok(head))
}

#[derive(Serialize)]
struct ReviewPayload<'a> {
    commit_id: &'a str,
    event: &'static str,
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
) -> Result<PostedAck, Unposted> {
    let body = format_body(kind, head, note);
    let payload = ReviewPayload {
        commit_id: head.as_str(),
        event: REVIEW_EVENT,
        body: &body,
    };
    assert_eq!(payload.event, "COMMENT");
    let json = serde_json::to_string(&payload).map_err(|error| {
        Unposted::Refused(format!("review payload could not be built: {error}"))
    })?;
    let endpoint = format!(
        "repos/{}/pulls/{}/reviews",
        page.repository(),
        page.number().get()
    );
    let mut gh = Command::new("gh");
    gh.args([
        "api",
        "--hostname",
        page.host(),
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
            let said = format!("gh: {why}");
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
    let review_url = ReviewLink::parse(&created.html_url).map_err(Unposted::InDoubt)?;
    Ok(PostedAck {
        page: page.clone(),
        kind,
        head: head.clone(),
        review_url,
    })
}

fn first_error_line(stderr: &[u8], status: ExitStatus) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| status.to_string(), str::to_owned)
}

fn posted_none(why: &str, status: ExitStatus) -> bool {
    status.code() == Some(GH_UNAUTHENTICATED)
        || why.starts_with("gh: ")
        || why.starts_with("HTTP 4")
        || why.contains("(HTTP 4")
        || why.starts_with("GraphQL: ")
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
    fn ack_note_rejects_control_chars_and_bounds_size() {
        assert_eq!(AckNote::parse("   \n\t  ").unwrap(), None);
        assert!(AckNote::parse("ok\x1b[31mred").is_err());
        assert!(AckNote::parse("ok\0nul").is_err());
        let ok = "a".repeat(NOTE_BYTES_MAX);
        assert!(AckNote::parse(&ok).unwrap().is_some());
        let too_big = "a".repeat(NOTE_BYTES_MAX + 1);
        assert!(AckNote::parse(&too_big).is_err());
    }

    #[test]
    fn parse_pull_link_accepts_github_and_subpaths_and_rejects_issues() {
        for raw in [
            "https://github.com/owner/repo/pull/42",
            "github.com/owner/repo/pull/42",
            "https://github.com/owner/repo/pull/42/files",
            "https://github.com/owner/repo/pull/42#issuecomment-99",
            "https://ghe.example/owner/repo/pull/42/commits",
        ] {
            let page = parse_pull_link(raw).unwrap();
            assert_eq!(page.number().get().get(), 42);
            assert_eq!(page.repository().to_string(), "owner/repo");
        }
        assert!(parse_pull_link("https://github.com/owner/repo/issues/42").is_err());
        assert!(parse_pull_link("not a link").is_err());
        assert!(parse_pull_link("").is_err());
    }

    #[test]
    fn inspected_ack_reports_head_moved_only_when_commits_differ() {
        let page = PullPage::parse("https://github.com/owner/repo/pull/7").unwrap();
        let a = GitOid::parse(SHA_A).unwrap();
        let b = GitOid::parse(SHA_B).unwrap();

        let same = InspectedAck {
            page: page.clone(),
            head: a.clone(),
            local_head: Some(a.clone()),
        };
        assert_eq!(same.head_moved(), None);

        let moved = InspectedAck {
            page: page.clone(),
            head: b.clone(),
            local_head: Some(a.clone()),
        };
        assert_eq!(moved.head_moved(), Some(&a));

        let no_local = InspectedAck {
            page,
            head: b,
            local_head: None,
        };
        assert_eq!(no_local.head_moved(), None);
    }

    #[test]
    fn review_link_validates_https_and_rejects_whitespace_or_control() {
        let valid = "https://github.com/owner/repo/pull/42#pullrequestreview-12345";
        assert_eq!(ReviewLink::parse(valid).unwrap().url(), valid);
        assert!(ReviewLink::parse("").is_err());
        assert!(ReviewLink::parse("http://github.com/owner/repo/pull/42").is_err());
        assert!(ReviewLink::parse("https://github.com/owner/repo/pull/42 bad").is_err());
        assert!(ReviewLink::parse("https://github.com/owner/repo/pull/42\x1b").is_err());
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

            // 1. Matching head: inspect sees no head movement; post sends COMMENT review.
            let inspected = Inspection::new(page.clone(), Some(work.clone()))
                .inspect()
                .unwrap();
            assert_eq!(inspected.head, local_sha);
            assert_eq!(inspected.head_moved(), None);

            let note = AckNote::parse("checked `$var` & `code`\nline 2")
                .unwrap()
                .unwrap();
            let posted = Submission::new(
                page.clone(),
                inspected.head.clone(),
                AckKind::UtAck,
                Some(note),
            )
            .post()
            .unwrap();
            assert_eq!(posted.review_url.url(), REVIEW_URL);

            // 2. Re-push on GitHub moves head while worktree stays on local_sha.
            let new_sha = GitOid::parse(SHA_B).unwrap();
            fs::write(&head_file, new_sha.as_str()).unwrap();
            let inspected2 = Inspection::new(page.clone(), Some(work.clone()))
                .inspect()
                .unwrap();
            assert_eq!(inspected2.head, new_sha);
            assert_eq!(inspected2.head_moved(), Some(&local_sha));

            let posted2 =
                Submission::new(page.clone(), inspected2.head.clone(), AckKind::Ack, None)
                    .post()
                    .unwrap();
            assert_eq!(posted2.review_url.url(), REVIEW_URL);

            // Verify both payloads sent to fake gh.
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

            // 3. Merged PR is refused by inspect.
            fs::write(&state_file, "MERGED").unwrap();
            let merged_err = Inspection::new(page.clone(), Some(work))
                .inspect()
                .unwrap_err();
            assert!(merged_err.contains("merged"), "{merged_err}");

            // 4. HTTP 403 from gh api maps to Unposted::Refused.
            fs::write(&status_file, "403").unwrap();
            let err = Submission::new(page, new_sha, AckKind::Ack, None)
                .post()
                .unwrap_err();
            assert!(matches!(err, Unposted::Refused(_)), "{err:?}");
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

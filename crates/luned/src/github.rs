use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::flows::{FlowTitle, GitOid, PullNamed, PullTitle};
use lune_domain::projects::Dir;
use lune_protocol::github::{
    GitHubIssuePage, GitHubOwner, Issue, IssuePage, IssueState, Mergeability, NameWithOwner,
    Others, PullNumber, PullPage, PullRequest, State, Verdict,
};
use lune_protocol::linear::LinearIssuePage;
use lune_protocol::said;
use lune_protocol::telemetry::parse_rfc3339_utc;
use serde::Deserialize;

use crate::checks;
use crate::core;
use crate::fetches;
use crate::flows;
use crate::git::{self, BranchPush, NamedHead, OsDir};
use crate::journal::{self, Kind, Noted};
use crate::links::{self, Remotes};
use crate::log;
use crate::panics::{self, Panicked};
use crate::program;
use crate::review_watch;
use crate::watch::Troubles;

pub mod client;
pub mod quota;
mod streams;

pub use client::{
    BatchOutcome, BranchPulls, BranchPullsOutcome, GitHubClient, GitHubError, PollTier,
    RateLimitHit, Resource,
};
pub use streams::Listeners;

use streams::{Priority, Streams, Wanted};

#[must_use]
pub fn client() -> &'static GitHubClient {
    client::shared()
}

pub(crate) const LIMIT: Duration = Duration::from_secs(30);

pub(crate) const ASKS_AT_ONCE: usize = 4;

const NONE: [&str; 2] = [
    "no pull requests found",
    "GraphQL: Could not resolve to a PullRequest",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    branch: String,
    pull_request: Option<PullRequest>,
    issue: Option<Issue>,
}

impl Found {
    #[must_use]
    pub fn of(
        branch: String,
        pull_request: Option<PullRequest>,
        issue: Option<Issue>,
    ) -> Option<Found> {
        if pull_request.is_none() && issue.is_none() {
            return None;
        }
        Some(Found {
            branch,
            pull_request,
            issue,
        })
    }

    #[must_use]
    pub fn branch(&self) -> &str {
        &self.branch
    }

    #[must_use]
    pub fn pull_request(&self) -> Option<&PullRequest> {
        self.pull_request.as_ref()
    }

    #[must_use]
    pub fn issue(&self) -> Option<&Issue> {
        self.issue.as_ref()
    }
}

const VIEWED: &str = concat!(
    "state,isDraft,url,baseRefName,headRefName,headRefOid,author,headRepository,",
    "headRepositoryOwner,statusCheckRollup,mergeable,mergeStateStatus,reviewDecision,",
    "closingIssuesReferences,title,comments,reviews",
);

pub const PULL_POSTS_MAX: usize = 20;

const POST_ID_BYTES_MAX: usize = 128;

const POST_URL_BYTES_MAX: usize = 512;

const POST_AUTHOR_BYTES_MAX: usize = 64;

const OWN_POSTS_MAX: usize = 512;

const _: () = assert!(PULL_POSTS_MAX > 0);
const _: () = assert!(POST_ID_BYTES_MAX > 0);
const _: () = assert!(POST_URL_BYTES_MAX > 0);
const _: () = assert!(POST_AUTHOR_BYTES_MAX > 0);
const _: () = assert!(OWN_POSTS_MAX > 0);

const STORED_ISSUE: &str = "lune-issue";

const CLOSES_MAX: usize = Others::MAX as usize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewed {
    state: Stands,
    is_draft: bool,
    url: String,
    base_ref_name: String,
    head_ref_name: String,
    #[serde(with = "lune_domain::flows::git_oid")]
    head_ref_oid: GitOid,
    author: Option<Owner>,
    head_repository: Option<HeadRepository>,
    head_repository_owner: Option<Owner>,
    #[serde(default)]
    status_check_rollup: Option<serde_json::Value>,
    #[serde(default)]
    mergeable: Option<GhMergeability>,
    #[serde(default)]
    merge_state_status: Option<GhMergeState>,
    #[serde(default)]
    review_decision: Option<GhReviewDecision>,
    #[serde(default)]
    closing_issues_references: Vec<ClosingIssue>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    comments: Vec<GhPullComment>,
    #[serde(default)]
    reviews: Vec<GhPullReview>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PullPostKind {
    Comment,
    Review,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullPost {
    pub kind: PullPostKind,
    pub id: String,
    pub author: String,
    pub url: String,
    pub created_at: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum GhAuthorAssociation {
    Owner,
    Member,
    Collaborator,
    #[serde(other)]
    Other,
}

impl GhAuthorAssociation {
    const fn can_write(self) -> bool {
        matches!(
            self,
            GhAuthorAssociation::Owner
                | GhAuthorAssociation::Member
                | GhAuthorAssociation::Collaborator
        )
    }
}

#[derive(Deserialize)]
struct GhPostAuthor {
    #[serde(default, rename = "__typename")]
    typename: Option<String>,
    #[serde(default, alias = "isBot")]
    is_bot: Option<bool>,
    #[serde(default)]
    login: String,
}

impl GhPostAuthor {
    fn human_login(&self) -> Option<String> {
        if self
            .typename
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("User"))
        {
            return None;
        }
        if self.is_bot == Some(true) {
            return None;
        }
        sanitize_author_login(&self.login)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GhPullComment {
    #[serde(default)]
    id: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    author: Option<GhPostAuthor>,
    #[serde(default)]
    author_association: Option<GhAuthorAssociation>,
    #[serde(default)]
    created_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GhPullReview {
    #[serde(default)]
    id: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    author: Option<GhPostAuthor>,
    #[serde(default)]
    author_association: Option<GhAuthorAssociation>,
    #[serde(default)]
    submitted_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
}

fn sanitize_author_login(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > POST_AUTHOR_BYTES_MAX {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("app/") || lower.ends_with("[bot]") {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn sanitize_post_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > POST_ID_BYTES_MAX {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_valid_post_fragment(fragment: &str) -> bool {
    !fragment.is_empty()
        && fragment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn validated_post_url(raw: Option<&str>, page: &PullPage) -> String {
    let Some(raw) = raw.map(str::trim) else {
        return page.url().to_owned();
    };
    if raw.is_empty()
        || raw.len() > POST_URL_BYTES_MAX
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        return page.url().to_owned();
    }
    let (base, fragment) = match raw.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (raw, None),
    };
    if fragment.is_some_and(|frag| !is_valid_post_fragment(frag)) {
        return page.url().to_owned();
    }
    match PullPage::parse(base) {
        Ok(parsed) if parsed.same_repository(page) && parsed.number() == page.number() => {
            raw.to_owned()
        }
        _ => page.url().to_owned(),
    }
}

pub(crate) fn collect_pull_posts(
    page: &PullPage,
    comments: Vec<GhPullComment>,
    reviews: Vec<GhPullReview>,
) -> Vec<PullPost> {
    let mut posts = Vec::new();
    let comment_skip = comments.len().saturating_sub(PULL_POSTS_MAX);
    for comment in comments.into_iter().skip(comment_skip) {
        if !comment
            .author_association
            .is_some_and(GhAuthorAssociation::can_write)
        {
            continue;
        }
        let Some(author) = comment.author.as_ref().and_then(GhPostAuthor::human_login) else {
            continue;
        };
        let Some(id) = sanitize_post_id(&comment.id) else {
            continue;
        };
        let url = validated_post_url(comment.url.as_deref(), page);
        let created_at = comment.created_at.as_deref().and_then(parse_rfc3339_utc);
        posts.push(PullPost {
            kind: PullPostKind::Comment,
            id,
            author,
            url,
            created_at,
        });
    }
    let review_skip = reviews.len().saturating_sub(PULL_POSTS_MAX);
    for review in reviews.into_iter().skip(review_skip) {
        if review
            .state
            .as_deref()
            .is_some_and(|state| state.eq_ignore_ascii_case("PENDING"))
        {
            continue;
        }
        if !review
            .author_association
            .is_some_and(GhAuthorAssociation::can_write)
        {
            continue;
        }
        let Some(author) = review.author.as_ref().and_then(GhPostAuthor::human_login) else {
            continue;
        };
        let Some(id) = sanitize_post_id(&review.id) else {
            continue;
        };
        let url = validated_post_url(review.url.as_deref(), page);
        let created_at = review
            .submitted_at
            .as_deref()
            .or(review.created_at.as_deref())
            .and_then(parse_rfc3339_utc);
        posts.push(PullPost {
            kind: PullPostKind::Review,
            id,
            author,
            url,
            created_at,
        });
    }
    assert!(posts.len() <= PULL_POSTS_MAX * 2);
    posts
}

#[derive(Default)]
struct OwnPosts {
    keys: VecDeque<String>,
    set: HashSet<String>,
}

impl OwnPosts {
    fn insert(&mut self, key: String) {
        if key.is_empty() || !self.set.insert(key.clone()) {
            return;
        }
        if self.keys.len() >= OWN_POSTS_MAX
            && let Some(oldest) = self.keys.pop_front()
        {
            self.set.remove(&oldest);
        }
        self.keys.push_back(key);
        assert!(self.keys.len() <= OWN_POSTS_MAX);
        assert_eq!(self.keys.len(), self.set.len());
    }

    fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }
}

static OWN_POSTS: LazyLock<Mutex<OwnPosts>> = LazyLock::new(|| Mutex::new(OwnPosts::default()));

fn normalize_post_url_key(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((base, fragment)) = trimmed.split_once('#') {
        format!("url:{}#{}", base.to_ascii_lowercase(), fragment)
    } else {
        format!("url:{}", trimmed.to_ascii_lowercase())
    }
}

fn node_id_key(id: &str) -> String {
    format!("id:{}", id.trim())
}

pub fn note_own_post(node_id: Option<&str>, url: &str) {
    let mut own = locked(&OWN_POSTS);
    if let Some(id) = node_id.and_then(sanitize_post_id) {
        own.insert(node_id_key(&id));
    }
    let trimmed = url.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= POST_URL_BYTES_MAX
        && !trimmed
            .chars()
            .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        own.insert(normalize_post_url_key(trimmed));
    }
}

fn is_own_post(post: &PullPost) -> bool {
    let own = locked(&OWN_POSTS);
    own.contains(&node_id_key(&post.id)) || own.contains(&normalize_post_url_key(&post.url))
}

pub(crate) fn format_post_detail(author: &str, url: &str, page_url: &str) -> String {
    if url == page_url {
        format!("by {author}")
    } else {
        format!("by {author} at {url}")
    }
}

pub(crate) fn parse_post_detail(detail: &str, page_url: Option<&str>) -> Option<(String, String)> {
    let rest = detail.trim().strip_prefix("by ")?;
    let (raw_author, raw_url) = match rest.split_once(" at ") {
        Some((author, url)) => (author, Some(url)),
        None => (rest, None),
    };
    let author = sanitize_author_login(raw_author)?;
    let link = match (raw_url, page_url) {
        (Some(url), Some(page_raw)) => {
            if let Ok(page) = PullPage::parse(page_raw) {
                validated_post_url(Some(url), &page)
            } else {
                return None;
            }
        }
        (Some(url), None) => {
            let trimmed = url.trim();
            let (base, fragment) = match trimmed.split_once('#') {
                Some((base, fragment)) => (base, Some(fragment)),
                None => (trimmed, None),
            };
            if !trimmed.is_empty()
                && trimmed.len() <= POST_URL_BYTES_MAX
                && !trimmed
                    .chars()
                    .any(|c| c.is_control() || c.is_ascii_whitespace())
                && fragment.is_none_or(is_valid_post_fragment)
                && PullPage::parse(base).is_ok()
            {
                trimmed.to_owned()
            } else {
                return None;
            }
        }
        (None, Some(page_raw)) => PullPage::parse(page_raw).ok()?.url().to_owned(),
        (None, None) => return None,
    };
    Some((author, link))
}

#[derive(Deserialize)]
struct ClosingIssue {
    url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum GhMergeState {
    Behind,
    Blocked,
    Clean,
    Dirty,
    Draft,
    HasHooks,
    Unstable,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum GhReviewDecision {
    ReviewRequired,
    ChangesRequested,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum GhMergeability {
    Mergeable,
    Conflicting,
    Unknown,
}

impl GhMergeability {
    pub(crate) fn into_protocol(self) -> Mergeability {
        match self {
            GhMergeability::Mergeable => Mergeability::Mergeable,
            GhMergeability::Conflicting => Mergeability::Conflicting,
            GhMergeability::Unknown => Mergeability::Unknown,
        }
    }
}

#[derive(Deserialize)]
struct HeadRepository {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum Stands {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pulled {
    pub pull_request: PullRequest,
    pub base_name: String,
    pub head_name: String,
    pub head: GitOid,
    pub author: Option<String>,
    pub head_repository: Option<RepositoryName>,
    pub mergeable: lune_domain::flows::Mergeable,
    pub merge_state: lune_domain::flows::MergeStateStatus,
    pub closes: Closes,
    pub statuses_pending: bool,
    pub title: Option<FlowTitle>,
    pub posts: Vec<PullPost>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryName {
    host: said::Said,
    repository: NameWithOwner,
}

impl RepositoryName {
    pub fn parse(host: &str, owner: &str, name: &str) -> Result<RepositoryName, String> {
        let host = said::Said::new(host.to_owned())
            .filter(|host| {
                !host.contains('/') && !host.chars().any(|c| c.is_control() || c.is_whitespace())
            })
            .ok_or_else(|| format!("{host:?} names no host"))?;
        let repository = NameWithOwner::parse(owner, name)?;
        Ok(RepositoryName { host, repository })
    }

    #[must_use]
    pub fn of_page(page: &PullPage) -> RepositoryName {
        let host = page.host();
        assert!(
            !host.contains('/') && !host.chars().any(|c| c.is_control() || c.is_whitespace()),
            "a PullPage host is always a valid host"
        );
        let host = said::Said::new(host.to_owned()).expect("a PullPage host is always non-empty");
        RepositoryName {
            host,
            repository: page.repository().clone(),
        }
    }

    #[must_use]
    pub fn host(&self) -> &str {
        self.host.as_str()
    }

    #[must_use]
    pub fn owner(&self) -> &str {
        self.repository.owner()
    }

    #[must_use]
    pub fn github_owner(&self) -> &GitHubOwner {
        self.repository.github_owner()
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.repository.name()
    }

    #[must_use]
    pub fn is_at(&self, url: &str) -> bool {
        links::remote_is_of(url, (self.host(), self.owner(), self.name()))
    }
}

impl fmt::Display for RepositoryName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.repository)
    }
}

fn repository_of_url(url: &str) -> Result<RepositoryName, String> {
    let Some((_, rest)) = url.split_once("://") else {
        return Err(format!("{url} is no page"));
    };
    let rest = rest.trim_end_matches('/');
    let parts: Vec<&str> = rest.split('/').collect();
    let [host, owner, name] = parts.as_slice() else {
        return Err(format!("{url} is no page"));
    };
    RepositoryName::parse(host, owner, name)
}

pub(crate) fn parse(said: &[u8]) -> Result<Pulled, String> {
    let viewed: Viewed = serde_json::from_slice(said).map_err(|error| error.to_string())?;
    let rollup = checks::rolled_up(viewed.status_check_rollup);
    let statuses_pending = rollup.is_none_or(|rollup| rollup.statuses_pending);
    let state = match viewed.state {
        Stands::Open => State::Open {
            draft: viewed.is_draft,
            checks: rollup.map(|rollup| rollup.checks),
            mergeability: viewed.mergeable.map(GhMergeability::into_protocol),
        },
        Stands::Merged => State::Merged,
        Stands::Closed => State::Closed,
    };
    let page = PullPage::parse(&viewed.url)?;
    let host = page.host();
    let owner = viewed.head_repository_owner.map(|owner| owner.login);
    let name = viewed.head_repository.map(|repository| repository.name);
    let head_repository = match (owner, name) {
        (Some(owner), Some(name)) => RepositoryName::parse(host, &owner, &name).ok(),
        _ => None,
    };
    let mergeable = flow_mergeable(viewed.mergeable);
    let merge_state = flow_merge_state(viewed.merge_state_status, viewed.review_decision);
    let closing: Vec<&str> = viewed
        .closing_issues_references
        .iter()
        .map(|closing| closing.url.as_str())
        .collect();
    let closes = Closes::read(&closing);
    let posts = collect_pull_posts(&page, viewed.comments, viewed.reviews);
    Ok(Pulled {
        pull_request: PullRequest {
            page,
            state,
            stale: false,
        },
        base_name: viewed.base_ref_name,
        head_name: viewed.head_ref_name,
        head: viewed.head_ref_oid,
        author: viewed
            .author
            .map(|author| author.login)
            .filter(|login| !login.is_empty()),
        head_repository,
        mergeable,
        merge_state,
        closes,
        statuses_pending,
        title: FlowTitle::folded(&viewed.title),
        posts,
    })
}

pub(crate) fn flow_mergeable(said: Option<GhMergeability>) -> lune_domain::flows::Mergeable {
    use lune_domain::flows::Mergeable;
    match said {
        Some(GhMergeability::Mergeable) => Mergeable::Mergeable,
        Some(GhMergeability::Conflicting) => Mergeable::Conflicting,
        Some(GhMergeability::Unknown) | None => Mergeable::Unknown,
    }
}

pub(crate) fn flow_merge_state(
    merge_state: Option<GhMergeState>,
    review: Option<GhReviewDecision>,
) -> lune_domain::flows::MergeStateStatus {
    use lune_domain::flows::{Blocker, MergeStateStatus};
    match merge_state {
        Some(GhMergeState::Behind) => MergeStateStatus::Behind,
        Some(GhMergeState::Blocked) => MergeStateStatus::Blocked(match review {
            Some(GhReviewDecision::ReviewRequired) => Blocker::ReviewRequired,
            Some(GhReviewDecision::ChangesRequested) => Blocker::ChangesRequested,
            Some(GhReviewDecision::Other) | None => Blocker::Unsaid,
        }),
        Some(GhMergeState::Clean) => MergeStateStatus::Clean,
        Some(GhMergeState::Dirty) => MergeStateStatus::Dirty,
        Some(GhMergeState::Draft) => MergeStateStatus::Draft,
        Some(GhMergeState::HasHooks) => MergeStateStatus::HasHooks,
        Some(GhMergeState::Unstable) => MergeStateStatus::Unstable,
        Some(GhMergeState::Unknown) | None => MergeStateStatus::Unknown,
    }
}

const REPOSITORY: &str = "parent,url,defaultBranchRef";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    default_branch_ref: BranchRef,
    parent: Option<Parent>,
    url: String,
}

#[derive(Deserialize)]
struct BranchRef {
    name: String,
}

#[derive(Deserialize)]
struct Parent {
    name: String,
    owner: Owner,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fork {
    pub(crate) parent: RepositoryName,
}

impl Fork {
    pub(crate) fn parent_may_have(&self, head: &NamedHead) -> bool {
        match head {
            NamedHead::OnRemote => true,
            NamedHead::PullRef { remote_url } => self.parent.is_at(remote_url),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewedRepository {
    pub(crate) own: RepositoryName,
    pub(crate) default_branch: String,
    pub(crate) fork: Option<Fork>,
}

fn repository_of(said: &[u8]) -> Result<ViewedRepository, String> {
    let repository: Repository = serde_json::from_slice(said).map_err(|error| error.to_string())?;
    let own = repository_of_url(&repository.url)?;
    let fork = match repository.parent {
        Some(Parent {
            name,
            owner: Owner { login },
        }) => {
            let parent = RepositoryName::parse(own.host(), &login, &name)?;
            Some(Fork { parent })
        }
        None => None,
    };
    Ok(ViewedRepository {
        own,
        default_branch: repository.default_branch_ref.name,
        fork,
    })
}

#[cfg(test)]
fn fork_of(said: &[u8]) -> Result<Option<Fork>, String> {
    repository_of(said).map(|viewed| viewed.fork)
}

enum Answer {
    Stayed(Option<Pulled>),
    Partly { own: Option<Pulled>, why: String },
    Moved,
}

enum BranchAnswer {
    Answer(Box<Answer>),
    UnreadableSelector,
}

const BRANCH_NAME_BYTES_MAX: usize = {
    assert!(git::HEAD_NAME_BYTES_MAX <= usize::MAX as u64);
    git::HEAD_NAME_BYTES_MAX as usize
};
const _: () = assert!(BRANCH_NAME_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectorError {
    TooLong { len: usize },
    Ambiguous,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ViewSelector {
    Bare(String),
    Qualified(String),
    Pull(PullNumber),
}

impl ViewSelector {
    fn bare(branch: &said::Said) -> Result<Self, SelectorError> {
        let name = branch.as_str();
        if name.len() > BRANCH_NAME_BYTES_MAX {
            return Err(SelectorError::TooLong { len: name.len() });
        }
        if ambiguous_branch_selector(name) {
            return Err(SelectorError::Ambiguous);
        }
        Ok(Self::Bare(name.to_owned()))
    }

    fn qualified(owner: &GitHubOwner, branch: &said::Said) -> Result<Self, SelectorError> {
        let name = branch.as_str();
        if name.len() > BRANCH_NAME_BYTES_MAX {
            return Err(SelectorError::TooLong { len: name.len() });
        }
        if name.contains(':') || name.chars().any(char::is_control) || name.starts_with("//") {
            return Err(SelectorError::Ambiguous);
        }
        Ok(Self::Qualified(format!("{}:{name}", owner.as_str())))
    }

    fn as_arg(&self) -> String {
        match self {
            ViewSelector::Bare(name) | ViewSelector::Qualified(name) => name.clone(),
            ViewSelector::Pull(number) => number.get().to_string(),
        }
    }
}

enum TargetQuery {
    CurrentBranch,
    Selector(ViewSelector),
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RebasingTarget<'a> {
    PullRef {
        local_branch: &'a said::Said,
        number: PullNumber,
        remote_url: String,
    },
    Branch {
        local_branch: &'a said::Said,
        remote_branch: said::Said,
        remote_url: Option<String>,
    },
}

impl<'a> RebasingTarget<'a> {
    fn local_branch(&self) -> &'a said::Said {
        match self {
            RebasingTarget::PullRef { local_branch, .. }
            | RebasingTarget::Branch { local_branch, .. } => local_branch,
        }
    }

    fn remote_branch(&self) -> &str {
        match self {
            RebasingTarget::PullRef { local_branch, .. } => local_branch.as_str(),
            RebasingTarget::Branch { remote_branch, .. } => remote_branch.as_str(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BranchTarget<'a> {
    CheckedOut(&'a said::Said),
    Rebasing(RebasingTarget<'a>),
}

impl<'a> BranchTarget<'a> {
    fn branch(&self) -> &'a str {
        match self {
            BranchTarget::CheckedOut(branch) => branch.as_str(),
            BranchTarget::Rebasing(rebasing) => rebasing.local_branch().as_str(),
        }
    }

    fn remote_branch(&self) -> &str {
        match self {
            BranchTarget::CheckedOut(branch) => branch.as_str(),
            BranchTarget::Rebasing(rebasing) => rebasing.remote_branch(),
        }
    }

    fn stays(&self, dir: &Dir) -> Result<bool, String> {
        match self {
            BranchTarget::CheckedOut(branch) => {
                Ok(git::branch(dir)?.as_deref() == Some(branch.as_str()))
            }
            BranchTarget::Rebasing(rebasing) => {
                Ok(git::branch_or_rebasing(dir)?.is_some_and(|worktree| {
                    worktree.name().as_str() == rebasing.local_branch().as_str()
                }))
            }
        }
    }
}

pub(crate) fn check_local_worktree_selector(
    dir: &Dir,
) -> Result<Option<LocalWorktreeIssue>, String> {
    let Some(branch) = git::branch_or_rebasing(dir)? else {
        return Ok(Some(LocalWorktreeIssue::Detached));
    };
    let git::WorktreeBranch::Rebasing(branch) = branch else {
        return Ok(None);
    };
    match git::branch_push(dir, &branch)? {
        BranchPush::PullRef { .. } => Ok(None),
        BranchPush::Branch {
            remote_branch,
            remote_url: None,
        } => match ViewSelector::bare(&remote_branch) {
            Ok(_) => Ok(None),
            Err(SelectorError::Ambiguous) => Ok(Some(LocalWorktreeIssue::UnreadableSelector {
                branch: branch.clone(),
            })),
            Err(SelectorError::TooLong { len }) => Err(selector_too_long(len)),
        },
        BranchPush::Branch {
            remote_branch,
            remote_url: Some(url),
        } => {
            if let Remotes::Listed(listed) | Remotes::InBare(listed) = links::remotes_gh_reads(dir)
                && links::single_remote_url(&listed) == Some(url.as_str())
            {
                return match ViewSelector::bare(&remote_branch) {
                    Ok(_) => Ok(None),
                    Err(SelectorError::Ambiguous) => {
                        Ok(Some(LocalWorktreeIssue::UnreadableSelector {
                            branch: branch.clone(),
                        }))
                    }
                    Err(SelectorError::TooLong { len }) => Err(selector_too_long(len)),
                };
            }
            Ok(None)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LocalWorktreeIssue {
    Detached,
    UnreadableSelector { branch: said::Said },
}

const LOCAL_REPO_CACHE_TTL: Duration = Duration::from_secs(30);
const LOCAL_REPO_CACHE_MAX: usize = 256;
const GIT_POINTER_BYTES_MAX: usize = lune_domain::projects::PATH_BYTES_MAX + "gitdir: \r\n".len();

const _: () = assert!(!LOCAL_REPO_CACHE_TTL.is_zero());
const _: () = assert!(LOCAL_REPO_CACHE_MAX > 0);

enum LocalRepository {
    Shared(Option<RepositoryName>),
    Uncached(Option<RepositoryName>),
}

impl LocalRepository {
    fn into_repo(self) -> Option<RepositoryName> {
        match self {
            Self::Shared(repo) | Self::Uncached(repo) => repo,
        }
    }
}

enum CachedRepository {
    Shared(Option<RepositoryName>),
    Uncached,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ConfigStamp {
    modified: SystemTime,
    inode: u64,
    changed: (i64, i64),
}

impl ConfigStamp {
    fn read(common_dir: &OsDir) -> Option<Self> {
        let meta = fs::metadata(common_dir.as_path().join("config")).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(Self {
            modified: meta.modified().ok()?,
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

struct LocalRepoEntry {
    config: ConfigStamp,
    cached_at: Instant,
    repo: OnceLock<CachedRepository>,
}

struct LocalRepositoryCache {
    entries: Mutex<HashMap<OsDir, Arc<LocalRepoEntry>>>,
    ttl: Duration,
    max_entries: usize,
}

impl LocalRepositoryCache {
    fn new(ttl: Duration, max_entries: usize) -> Self {
        assert!(max_entries > 0);
        assert!(!ttl.is_zero());
        Self {
            entries: Mutex::new(HashMap::new()),
            ttl,
            max_entries,
        }
    }

    fn entry(&self, common_dir: &OsDir, config: ConfigStamp, now: Instant) -> Arc<LocalRepoEntry> {
        let mut entries = locked(&self.entries);
        let fresh =
            |entry: &LocalRepoEntry| now.saturating_duration_since(entry.cached_at) < self.ttl;
        if let Some(entry) = entries.get(common_dir)
            && fresh(entry)
            && entry.config == config
        {
            return Arc::clone(entry);
        }
        if entries.len() == self.max_entries && !entries.contains_key(common_dir) {
            entries.retain(|_, entry| fresh(entry));
            if entries.len() == self.max_entries {
                let oldest = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.cached_at)
                    .expect("a full cache contains at least one repository")
                    .0
                    .clone();
                entries.remove(&oldest);
            }
        }
        let entry = Arc::new(LocalRepoEntry {
            config,
            cached_at: now,
            repo: OnceLock::new(),
        });
        entries.insert(common_dir.clone(), Arc::clone(&entry));
        assert!(entries.len() <= self.max_entries);
        entry
    }

    fn get_or_load_at(
        &self,
        common_dir: &OsDir,
        now: Instant,
        load: impl Fn() -> LocalRepository,
    ) -> Option<RepositoryName> {
        let Some(config) = ConfigStamp::read(common_dir) else {
            return load().into_repo();
        };
        let entry = self.entry(common_dir, config, now);
        let mut unshared = None;
        let cached = entry.repo.get_or_init(|| match load() {
            LocalRepository::Shared(repo) if ConfigStamp::read(common_dir) == Some(config) => {
                CachedRepository::Shared(repo)
            }
            other => {
                unshared = Some(other);
                CachedRepository::Uncached
            }
        });
        if let CachedRepository::Shared(repo) = cached {
            return repo.clone();
        }
        {
            let mut entries = locked(&self.entries);
            if entries
                .get(common_dir)
                .is_some_and(|current| Arc::ptr_eq(current, &entry))
            {
                entries.remove(common_dir);
            }
        }
        unshared.unwrap_or_else(load).into_repo()
    }

    fn retain(&self, keep: impl Fn(&OsDir) -> bool) {
        locked(&self.entries).retain(|repository, _| keep(repository));
    }
}

fn local_repositories() -> &'static LocalRepositoryCache {
    static CACHE: LazyLock<LocalRepositoryCache> =
        LazyLock::new(|| LocalRepositoryCache::new(LOCAL_REPO_CACHE_TTL, LOCAL_REPO_CACHE_MAX));
    &CACHE
}

fn git_common_dir_fast(dir: &Path) -> Option<OsDir> {
    let dot_git = dir.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    let gitdir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let contents =
            flows::store::read_bounded_nofollow(&dot_git, GIT_POINTER_BYTES_MAX).ok()??;
        let path = contents
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("gitdir: ")?;
        if path.is_empty() {
            return None;
        }
        dir.join(path)
    } else {
        return None;
    };
    if !gitdir.join("HEAD").is_file() {
        return None;
    }
    let common =
        match flows::store::read_bounded_nofollow(&gitdir.join("commondir"), GIT_POINTER_BYTES_MAX)
            .ok()?
        {
            Some(contents) => {
                let path = contents.trim_end_matches(['\r', '\n']);
                if path.is_empty() {
                    return None;
                }
                gitdir.join(path)
            }
            None => gitdir,
        };
    let canonical = fs::canonicalize(common).ok()?;
    OsDir::parse(canonical.to_str()?).ok()
}

fn repository_from_url(url: &str) -> Option<RepositoryName> {
    let repo = links::github_repository_of(url, links::ssh_host)?;
    RepositoryName::parse("github.com", repo.owner(), repo.name()).ok()
}

fn repository_from_config(listed: &str) -> LocalRepository {
    assert_ne!(listed, "");
    let entries = listed
        .split_terminator('\0')
        .map(|entry| entry.split_once('\n').unwrap_or((entry, "")));
    let shared = entries.clone().all(|(key, _)| key.starts_with("remote."));
    let mut urls = entries.filter(|(key, _)| key.starts_with("remote."));
    let origin = urls.clone().find(|(key, _)| *key == "remote.origin.url");
    let selected = origin.or_else(|| {
        let only = urls.next()?;
        urls.next().is_none().then_some(only)
    });
    let repo = selected.and_then(|(_, url)| repository_from_url(url));
    if shared {
        LocalRepository::Shared(repo)
    } else {
        LocalRepository::Uncached(repo)
    }
}

fn uncached_local_repository(dir: &Dir) -> LocalRepository {
    match links::repository_config(dir) {
        links::RepositoryConfig::Listed(listed) => repository_from_config(&listed),
        links::RepositoryConfig::SharedEmpty => LocalRepository::Shared(None),
        links::RepositoryConfig::UnsharedEmpty | links::RepositoryConfig::Unread => {
            LocalRepository::Uncached(None)
        }
    }
}

fn local_repository_in(common_dir: &OsDir, dir: &Dir) -> Option<RepositoryName> {
    local_repositories().get_or_load_at(common_dir, Instant::now(), || {
        uncached_local_repository(dir)
    })
}

pub(crate) fn local_repository(dir: &Dir) -> Option<RepositoryName> {
    match git_common_dir_fast(dir.as_path()) {
        Some(common_dir) => local_repository_in(&common_dir, dir),
        None => uncached_local_repository(dir).into_repo(),
    }
}

enum CacheLookup {
    Hit(Option<Box<Pulled>>),
    Miss,
}

fn branch_cache_key<'a>(
    selector: Option<&'a ViewSelector>,
    branch_hint: Option<&'a str>,
) -> Option<&'a str> {
    match selector {
        Some(ViewSelector::Bare(name) | ViewSelector::Qualified(name)) => Some(name.as_str()),
        Some(ViewSelector::Pull(_)) => None,
        None => branch_hint,
    }
}

fn cached_find_with(
    client: &GitHubClient,
    repo_hint: Option<&RepositoryName>,
    selector: Option<&ViewSelector>,
    branch_hint: Option<&str>,
    max_age: Duration,
) -> Result<CacheLookup, GitHubError> {
    if let (Some(repo), Some(key)) = (repo_hint, branch_cache_key(selector, branch_hint))
        && let Some(cached) = client.cached_pull_by_branch(repo, key, max_age)
    {
        return match cached {
            client::CachedPull::Found {
                pulled,
                suites_checked,
            } => {
                let item = client::CachedPagePull {
                    pulled: *pulled,
                    suites_checked,
                };
                resolve_batch_pull_with(client, item).map(|p| CacheLookup::Hit(Some(Box::new(p))))
            }
            client::CachedPull::Missing => Ok(CacheLookup::Hit(None)),
        };
    }
    if let (Some(repo), Some(ViewSelector::Pull(number))) = (repo_hint, selector)
        && let Ok(page) = PullPage::parse(&format!(
            "https://{}/{}/{}/pull/{}",
            repo.host(),
            repo.owner(),
            repo.name(),
            number.get()
        ))
        && let Some(cached) = client.cached_pull_by_page(&page, max_age)
    {
        return resolve_batch_pull_with(client, cached)
            .map(|p| CacheLookup::Hit(Some(Box::new(p))));
    }
    Ok(CacheLookup::Miss)
}

fn find(
    dir: &Dir,
    selector: Option<&ViewSelector>,
    base: Option<&RepositoryName>,
    caller: &str,
    cache_max_age: Option<Duration>,
    branch_hint: Option<&str>,
) -> Result<Option<Pulled>, GitHubError> {
    let repo_hint = base.cloned().or_else(|| local_repository(dir));
    let cache_key = branch_cache_key(selector, branch_hint);
    if let Some(max_age) = cache_max_age
        && let CacheLookup::Hit(found) =
            cached_find_with(client(), repo_hint.as_ref(), selector, branch_hint, max_age)?
    {
        return Ok(found.map(|pulled| *pulled));
    }
    let mut gh = Command::new("gh");
    git::local(gh.args(["pr", "view", "--json", VIEWED]).current_dir(dir));
    let target = selector.map(ViewSelector::as_arg);
    if let Some(target) = target.as_deref() {
        gh.args(["--", target]);
    }
    let asked = match (target.as_deref(), base) {
        (Some(target), Some(base)) => {
            gh.env("GH_REPO", base.to_string());
            format!("gh pr view {target} of {base} in {dir}")
        }
        (Some(target), None) => format!("gh pr view {target} in {dir}"),
        (None, Some(base)) => {
            gh.env("GH_REPO", base.to_string());
            format!("gh pr view of {base} in {dir}")
        }
        (None, None) => format!("gh pr view in {dir}"),
    };
    let said = match client().run_gh(Resource::GraphQl, caller, &mut gh, &asked, LIMIT) {
        Ok(said) => said,
        Err(GitHubError::Failed(why))
            if why
                .strip_prefix(&format!("{asked}: "))
                .is_some_and(|rest| NONE.iter().any(|none| rest.starts_with(none))) =>
        {
            if let (Some(repo), Some(key)) = (&repo_hint, cache_key) {
                client().cache_branch_pull(repo, key, None);
            }
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let pulled = parse(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked} said what does not read: {why}")))?;
    let pulled = if suites_may_pend(&pulled) {
        let unfinished = checks::asked_suites_checked(&pulled.pull_request.page, &pulled.head)?;
        with_unfinished_suites(pulled, unfinished)
    } else {
        pulled
    };
    client().cache_pulled(&pulled);
    if let (Some(repo), Some(key)) = (&repo_hint, cache_key) {
        client().cache_branch_pull(repo, key, Some(pulled.clone()));
    }
    Ok(Some(pulled))
}

pub(crate) enum MergeConfirmation {
    Merged,
    Pending,
    NotMerged,
}

pub(crate) fn confirm_merge(
    page: &PullPage,
    head: &GitOid,
) -> Result<MergeConfirmation, GitHubError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct MergeStatus {
        state: Stands,
        url: String,
        #[serde(with = "lune_domain::flows::git_oid")]
        head_ref_oid: GitOid,
    }

    let repo = RepositoryName::of_page(page);
    let number = page.number().get().to_string();
    let asked = format!("gh pr view {number} of {repo}");
    let mut gh = Command::new("gh");
    git::local(gh.args([
        "pr",
        "view",
        "--json",
        "state,url,headRefOid",
        "--",
        &number,
    ]))
    .env("GH_REPO", repo.to_string());
    let said = match client().run_gh(
        Resource::GraphQl,
        "flows::confirm_merge",
        &mut gh,
        &asked,
        LIMIT,
    ) {
        Ok(said) => said,
        Err(GitHubError::Failed(why))
            if why
                .strip_prefix(&format!("{asked}: "))
                .is_some_and(|message| NONE.iter().any(|none| message.starts_with(none))) =>
        {
            return Ok(MergeConfirmation::NotMerged);
        }
        Err(error) => return Err(error),
    };
    let status: MergeStatus = serde_json::from_slice(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked}: {why}")))?;
    let found = PullPage::parse(&status.url).map_err(GitHubError::Failed)?;
    if page.same_repository(&found) && page.number() == found.number() {
        client().note_pull_state(
            &found,
            client::PullStanding::of_open(matches!(status.state, Stands::Open)),
        );
    }
    if !page.same_repository(&found)
        || page.number() != found.number()
        || status.head_ref_oid != *head
    {
        return Ok(MergeConfirmation::NotMerged);
    }
    Ok(match status.state {
        Stands::Open => MergeConfirmation::Pending,
        Stands::Closed => MergeConfirmation::NotMerged,
        Stands::Merged => MergeConfirmation::Merged,
    })
}

pub(crate) fn pull_state_checked(
    page: &PullPage,
    caller: &str,
    cache_max_age: Option<Duration>,
) -> Result<Option<lune_domain::flows::PrState>, GitHubError> {
    use lune_domain::flows::PrState;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PullStatus {
        state: Stands,
        #[serde(default)]
        is_draft: bool,
        url: String,
    }

    if let Some(max_age) = cache_max_age
        && let Some(cached) = client().cached_pull_by_page(page, max_age)
    {
        let state = match cached.pulled.pull_request.state {
            State::Merged => PrState::Merged,
            State::Closed => PrState::Closed,
            State::Open { draft: true, .. } => PrState::Draft,
            State::Open { draft: false, .. } => PrState::Open,
        };
        return Ok(Some(state));
    }

    let repo = RepositoryName::of_page(page);
    let number = page.number().get().to_string();
    let asked = format!("gh pr view {number} of {repo}");
    let mut gh = Command::new("gh");
    git::local(gh.args(["pr", "view", "--json", "state,isDraft,url", "--", &number]))
        .env("GH_REPO", repo.to_string());
    let said = match client().run_gh(Resource::GraphQl, caller, &mut gh, &asked, LIMIT) {
        Ok(said) => said,
        Err(GitHubError::Failed(why))
            if why
                .strip_prefix(&format!("{asked}: "))
                .is_some_and(|message| NONE.iter().any(|none| message.starts_with(none))) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let status: PullStatus = serde_json::from_slice(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked}: {why}")))?;
    let found = PullPage::parse(&status.url).map_err(GitHubError::Failed)?;
    if !page.same_repository(&found) || page.number() != found.number() {
        return Ok(None);
    }
    client().note_pull_state(
        &found,
        client::PullStanding::of_open(matches!(status.state, Stands::Open)),
    );
    Ok(Some(match status.state {
        Stands::Merged => PrState::Merged,
        Stands::Closed => PrState::Closed,
        Stands::Open if status.is_draft => PrState::Draft,
        Stands::Open => PrState::Open,
    }))
}

pub(crate) fn pull_page_of_number(
    dir: &Dir,
    number: std::num::NonZeroU32,
) -> Result<PullPage, String> {
    #[derive(Deserialize)]
    struct PullUrl {
        url: String,
    }

    if let Some(repo) = local_repository(dir) {
        let url = format!("https://{}/{}/pull/{number}", repo.host(), repo.repository);
        return PullPage::parse(&url);
    }

    let num = number.get().to_string();
    let asked = format!("gh pr view {num} in {dir}");
    let mut gh = Command::new("gh");
    git::local(
        gh.args(["pr", "view", "--json", "url", "--", &num])
            .current_dir(dir),
    );
    let said = client()
        .run_gh(
            Resource::GraphQl,
            "flows::dependency",
            &mut gh,
            &asked,
            LIMIT,
        )
        .map_err(|error| error.to_string())?;
    let viewed: PullUrl = serde_json::from_slice(&said).map_err(|why| format!("{asked}: {why}"))?;
    PullPage::parse(&viewed.url)
}

fn suites_may_pend(pulled: &Pulled) -> bool {
    match pulled.pull_request.state {
        State::Open {
            checks: Some(checks),
            ..
        } => checks.pending == 0,
        State::Open { checks: None, .. } | State::Merged | State::Closed => false,
    }
}

pub(crate) fn with_unfinished_suites(mut pulled: Pulled, unfinished: u32) -> Pulled {
    set_unfinished_suites(&mut pulled, unfinished);
    pulled
}

fn set_unfinished_suites(pulled: &mut Pulled, unfinished: u32) {
    assert!(
        suites_may_pend(pulled),
        "only a pull request with no pending check counts suites"
    );
    if let State::Open {
        checks: Some(checks),
        ..
    } = &mut pulled.pull_request.state
    {
        checks.pending = unfinished;
    }
}

fn viewed_repository(
    dir: &Dir,
    repository: &OsDir,
    forks: &Forks,
) -> Result<Option<ViewedRepository>, GitHubError> {
    let remotes = match links::remotes_gh_reads(dir) {
        Remotes::Listed(listed) | Remotes::InBare(listed) => listed,
        Remotes::Unlisted => return Ok(None),
        Remotes::Unsaid(why) => {
            return Err(GitHubError::Failed(format!(
                "git did not say the remotes of {dir}: {why}"
            )));
        }
    };
    let lineage = forks.of(repository);
    let mut lineage = unpoisoned(&lineage);
    if let Some(known) = lineage.as_ref()
        && known.remotes == remotes
    {
        return Ok(Some(known.viewed.clone()));
    }
    let asked = format!("gh repo view in {dir}");
    let mut gh = Command::new("gh");
    git::local(
        gh.args(["repo", "view", "--json", REPOSITORY])
            .current_dir(dir),
    );
    let said = client().run_gh(
        Resource::GraphQl,
        "github::viewed_repository",
        &mut gh,
        &asked,
        LIMIT,
    )?;
    let viewed = repository_of(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked} said what does not read: {why}")))?;
    *lineage = Some(Lineage {
        remotes,
        viewed: viewed.clone(),
    });
    Ok(Some(viewed))
}

fn ambiguous_branch_selector(name: &str) -> bool {
    if name.contains(':') || name.chars().any(char::is_control) {
        return true;
    }
    let without_hash = name.strip_prefix('#').unwrap_or(name);
    let digits = without_hash
        .strip_prefix('+')
        .or_else(|| without_hash.strip_prefix('-'))
        .unwrap_or(without_hash);
    if digits.is_empty() {
        return false;
    }
    digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn selector_too_long(len: usize) -> String {
    format!("rebasing branch length {len} exceeds bound {BRANCH_NAME_BYTES_MAX}")
}

fn own_query(
    dir: &Dir,
    repository: &OsDir,
    target: &BranchTarget<'_>,
    forks: &Forks,
) -> Result<Result<TargetQuery, SelectorError>, GitHubError> {
    let BranchTarget::Rebasing(rebasing) = target else {
        return Ok(Ok(TargetQuery::CurrentBranch));
    };
    match rebasing {
        RebasingTarget::PullRef {
            number, remote_url, ..
        } => match viewed_repository(dir, repository, forks)? {
            Some(viewed) if !viewed.own.is_at(remote_url) => Ok(Ok(TargetQuery::Skip)),
            Some(_) | None => Ok(Ok(TargetQuery::Selector(ViewSelector::Pull(*number)))),
        },
        RebasingTarget::Branch {
            remote_branch,
            remote_url: None,
            ..
        } => Ok(ViewSelector::bare(remote_branch).map(TargetQuery::Selector)),
        RebasingTarget::Branch {
            remote_branch,
            remote_url: Some(url),
            ..
        } => {
            if let Remotes::Listed(listed) | Remotes::InBare(listed) = links::remotes_gh_reads(dir)
                && links::single_remote_url(&listed) == Some(url.as_str())
            {
                return Ok(ViewSelector::bare(remote_branch).map(TargetQuery::Selector));
            }
            match viewed_repository(dir, repository, forks)? {
                None => Ok(ViewSelector::bare(remote_branch).map(TargetQuery::Selector)),
                Some(viewed) if viewed.own.is_at(url) => {
                    Ok(ViewSelector::bare(remote_branch).map(TargetQuery::Selector))
                }
                Some(_) => {
                    let Some(owner) = links::remote_owner_of(url) else {
                        return Ok(Ok(TargetQuery::Skip));
                    };
                    Ok(ViewSelector::qualified(&owner, remote_branch).map(TargetQuery::Selector))
                }
            }
        }
    }
}

fn parent_query(
    target: &BranchTarget<'_>,
    viewed: &ViewedRepository,
    fork: &Fork,
) -> Result<TargetQuery, SelectorError> {
    let BranchTarget::Rebasing(rebasing) = target else {
        return Ok(TargetQuery::CurrentBranch);
    };
    match rebasing {
        RebasingTarget::PullRef { number, .. } => {
            Ok(TargetQuery::Selector(ViewSelector::Pull(*number)))
        }
        RebasingTarget::Branch {
            remote_branch,
            remote_url,
            ..
        } => {
            if remote_url
                .as_deref()
                .is_some_and(|url| fork.parent.is_at(url))
            {
                return ViewSelector::bare(remote_branch).map(TargetQuery::Selector);
            }
            let owner = remote_url
                .as_deref()
                .and_then(links::remote_owner_of)
                .unwrap_or_else(|| viewed.own.github_owner().clone());
            ViewSelector::qualified(&owner, remote_branch).map(TargetQuery::Selector)
        }
    }
}

fn run_query(
    dir: &Dir,
    query: TargetQuery,
    base: Option<&RepositoryName>,
    caller: &str,
    cache_max_age: Option<Duration>,
    branch_hint: Option<&str>,
) -> Result<Option<Pulled>, GitHubError> {
    match query {
        TargetQuery::CurrentBranch => find(dir, None, base, caller, cache_max_age, branch_hint),
        TargetQuery::Selector(selector) => find(
            dir,
            Some(&selector),
            base,
            caller,
            cache_max_age,
            branch_hint,
        ),
        TargetQuery::Skip => Ok(None),
    }
}

enum ParentLookup {
    Found(Box<Pulled>),
    None,
    UnreadableSelector,
}

fn in_parent(
    dir: &Dir,
    repository: &OsDir,
    target: &BranchTarget<'_>,
    forks: &Forks,
    caller: &str,
    cache_max_age: Option<Duration>,
) -> Result<ParentLookup, GitHubError> {
    let head = match target {
        BranchTarget::Rebasing(RebasingTarget::PullRef { remote_url, .. }) => {
            Some(NamedHead::PullRef {
                remote_url: remote_url.clone(),
            })
        }
        BranchTarget::CheckedOut(_) | BranchTarget::Rebasing(RebasingTarget::Branch { .. }) => {
            git::named_head(dir, target.branch()).map_err(GitHubError::Failed)?
        }
    };
    let Some(head) = head else {
        return Ok(ParentLookup::None);
    };
    let Some(viewed) = viewed_repository(dir, repository, forks)? else {
        return Ok(ParentLookup::None);
    };
    let Some(fork) = viewed
        .fork
        .as_ref()
        .filter(|fork| fork.parent_may_have(&head))
    else {
        return Ok(ParentLookup::None);
    };
    let query = match parent_query(target, &viewed, fork) {
        Ok(query) => query,
        Err(SelectorError::Ambiguous) => return Ok(ParentLookup::UnreadableSelector),
        Err(SelectorError::TooLong { len }) => {
            return Err(GitHubError::Failed(selector_too_long(len)));
        }
    };
    let done = |found: &Pulled| !found.pull_request.is_open();
    let stale = |found: &Pulled| done(found) && target.remote_branch() == viewed.default_branch;
    let branch_hint = Some(target.remote_branch());
    Ok(
        match run_query(
            dir,
            query,
            Some(&fork.parent),
            caller,
            cache_max_age,
            branch_hint,
        )?
        .filter(|found| !stale(found))
        {
            Some(found) => ParentLookup::Found(Box::new(found)),
            None => ParentLookup::None,
        },
    )
}

fn view_branch(
    dir: &Dir,
    repository: &OsDir,
    target: &BranchTarget<'_>,
    forks: &Forks,
    caller: &str,
    cache_max_age: Option<Duration>,
) -> Result<BranchAnswer, GitHubError> {
    if !target.stays(dir).map_err(GitHubError::Failed)? {
        return Ok(BranchAnswer::Answer(Box::new(Answer::Moved)));
    }
    let query = match own_query(dir, repository, target, forks)? {
        Ok(query) => query,
        Err(SelectorError::Ambiguous) => return Ok(BranchAnswer::UnreadableSelector),
        Err(SelectorError::TooLong { len }) => {
            return Err(GitHubError::Failed(selector_too_long(len)));
        }
    };
    let branch_hint = Some(target.remote_branch());
    let own = run_query(dir, query, None, caller, cache_max_age, branch_hint)?;
    let settled = own
        .as_ref()
        .is_some_and(|found| found.pull_request.state != State::Closed);
    let beyond = if settled {
        Ok(ParentLookup::None)
    } else {
        in_parent(dir, repository, target, forks, caller, cache_max_age)
    };
    if !target.stays(dir).map_err(GitHubError::Failed)? {
        return Ok(BranchAnswer::Answer(Box::new(Answer::Moved)));
    }
    Ok(match beyond {
        Ok(ParentLookup::Found(beyond)) => {
            BranchAnswer::Answer(Box::new(Answer::Stayed(Some(*beyond))))
        }
        Ok(ParentLookup::None) => BranchAnswer::Answer(Box::new(Answer::Stayed(own))),
        Ok(ParentLookup::UnreadableSelector) => BranchAnswer::UnreadableSelector,
        Err(GitHubError::RateLimited(hit)) => return Err(GitHubError::RateLimited(hit)),
        Err(GitHubError::Failed(why)) => {
            BranchAnswer::Answer(Box::new(Answer::Partly { own, why }))
        }
    })
}

fn view(
    dir: &Dir,
    repository: &OsDir,
    branch: &said::Said,
    forks: &Forks,
    caller: &str,
    cache_max_age: Option<Duration>,
) -> Result<Answer, GitHubError> {
    match view_branch(
        dir,
        repository,
        &BranchTarget::CheckedOut(branch),
        forks,
        caller,
        cache_max_age,
    )? {
        BranchAnswer::Answer(answer) => Ok(*answer),
        BranchAnswer::UnreadableSelector => {
            unreachable!("checked-out lookups take no branch selector")
        }
    }
}

fn standing(was: Option<PullRequest>, own: Option<PullRequest>) -> Option<PullRequest> {
    match (was, own) {
        (Some(was), Some(own)) if was.page == own.page => Some(own),
        (was, own) => was.or(own),
    }
}

type Branch = (OsDir, said::Said);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PullLookup {
    Found(Box<Pulled>),
    None,
    Moved,
    UnreadableSelector,
}

#[derive(Clone, Default)]
pub struct Asker {
    forks: Arc<Forks>,
}

impl Asker {
    pub(crate) fn viewed_repository(
        &self,
        dir: &Dir,
        repository: &OsDir,
    ) -> Result<Option<ViewedRepository>, GitHubError> {
        viewed_repository(dir, repository, &self.forks)
    }

    pub(crate) fn pull_of_checked(
        &mut self,
        dir: &Dir,
        repository: &OsDir,
        branch: &said::Said,
        caller: &str,
        cache_max_age: Option<Duration>,
    ) -> Result<Option<Pulled>, GitHubError> {
        match view(dir, repository, branch, &self.forks, caller, cache_max_age)? {
            Answer::Stayed(found) => Ok(found),
            Answer::Partly { why, .. } => Err(GitHubError::Failed(why)),
            Answer::Moved => Err(GitHubError::Failed(format!("{dir} is not on {branch}"))),
        }
    }

    pub(crate) fn pull_of_worktree_checked(
        &mut self,
        dir: &Dir,
        repository: &OsDir,
        branch: &git::WorktreeBranch,
        caller: &str,
        cache_max_age: Option<Duration>,
    ) -> Result<PullLookup, GitHubError> {
        let target = match branch {
            git::WorktreeBranch::CheckedOut(branch) => BranchTarget::CheckedOut(branch),
            git::WorktreeBranch::Rebasing(branch) => {
                match git::branch_push(dir, branch).map_err(GitHubError::Failed)? {
                    BranchPush::PullRef { number, remote_url } => {
                        BranchTarget::Rebasing(RebasingTarget::PullRef {
                            local_branch: branch,
                            number,
                            remote_url,
                        })
                    }
                    BranchPush::Branch {
                        remote_branch,
                        remote_url,
                    } => BranchTarget::Rebasing(RebasingTarget::Branch {
                        local_branch: branch,
                        remote_branch,
                        remote_url,
                    }),
                }
            }
        };
        match view_branch(dir, repository, &target, &self.forks, caller, cache_max_age)? {
            BranchAnswer::Answer(answer) => match *answer {
                Answer::Stayed(Some(found)) => Ok(PullLookup::Found(Box::new(found))),
                Answer::Stayed(None) => Ok(PullLookup::None),
                Answer::Partly { why, .. } => Err(GitHubError::Failed(why)),
                Answer::Moved => Ok(PullLookup::Moved),
            },
            BranchAnswer::UnreadableSelector => Ok(PullLookup::UnreadableSelector),
        }
    }

    pub(crate) fn open_on_parent(
        &mut self,
        dir: &Dir,
        repository: &OsDir,
        branch: &said::Said,
    ) -> Result<Option<PullNumber>, GitHubError> {
        let found = match in_parent(
            dir,
            repository,
            &BranchTarget::CheckedOut(branch),
            &self.forks,
            "github::open_on_parent",
            None,
        )? {
            ParentLookup::Found(found) => Some(*found),
            ParentLookup::None => None,
            ParentLookup::UnreadableSelector => {
                unreachable!("checked-out lookups take no branch selector")
            }
        };
        let open = |found: &Pulled| found.pull_request.is_open();
        Ok(found.filter(open).map(|found| found.pull_request.number()))
    }
}

pub(crate) fn pushes_by_name_to(
    repository: &RepositoryName,
    dir: &Dir,
    branch: &said::Said,
) -> Result<bool, String> {
    Ok(match git::branch_push(dir, branch)? {
        BranchPush::PullRef { .. } => false,
        BranchPush::Branch {
            remote_branch,
            remote_url,
        } => remote_branch == *branch && remote_url.is_none_or(|url| repository.is_at(&url)),
    })
}

pub(crate) fn branch_pulls(
    repository: &RepositoryName,
    branches: &[&str],
) -> Result<BranchPullsOutcome, GitHubError> {
    client().branch_pulls(repository, branches, "github::branch_pulls", LIMIT)
}

pub(crate) fn default_branch(dir: &Dir) -> Result<String, GitHubError> {
    let asked = format!("gh repo view in {dir}");
    let mut gh = Command::new("gh");
    git::local(
        gh.args(["repo", "view", "--json", REPOSITORY])
            .current_dir(dir),
    );
    let said = client().run_gh(
        Resource::GraphQl,
        "github::default_branch",
        &mut gh,
        &asked,
        LIMIT,
    )?;
    parse_default_branch(dir, &said).map_err(GitHubError::Failed)
}

fn parse_default_branch(dir: &Dir, said: &[u8]) -> Result<String, String> {
    let repository: Repository = serde_json::from_slice(said)
        .map_err(|why| format!("gh repo view in {dir} said what does not read: {why}"))?;
    let name = repository.default_branch_ref.name;
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(format!("gh repo view in {dir} named no default branch"));
    }
    Ok(name)
}

#[derive(Deserialize)]
struct Numbered {
    number: NonZeroU32,
    state: Stands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Based {
    Open(PullNumber),
    Merged(PullNumber),
    Neither,
}

pub(crate) fn based_on(
    dir: &Dir,
    repository: &RepositoryName,
    branch: &str,
) -> Result<Based, GitHubError> {
    let asked = format!("gh pr list of {repository} based on {branch}");
    let mut gh = Command::new("gh");
    gh.args([
        "pr", "list", "--base", branch, "--state", "all", "--limit", "100",
    ]);
    gh.args(["--json", "number,state"])
        .current_dir(dir)
        .env("GH_REPO", repository.to_string());
    git::local(&mut gh);
    let said = client().run_gh(
        Resource::GraphQl,
        "github::based_on",
        &mut gh,
        &asked,
        LIMIT,
    )?;
    let listed: Vec<Numbered> = serde_json::from_slice(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked} said what does not read: {why}")))?;
    let open = listed
        .iter()
        .find(|pull| matches!(pull.state, Stands::Open));
    let merged = listed
        .iter()
        .find(|pull| matches!(pull.state, Stands::Merged));
    Ok(match (open, merged) {
        (Some(open), _) => Based::Open(PullNumber::new(open.number)),
        (None, Some(merged)) => Based::Merged(PullNumber::new(merged.number)),
        (None, None) => Based::Neither,
    })
}

fn stored_issue_key(branch: &str) -> String {
    format!("branch.{branch}.{STORED_ISSUE}")
}

pub fn remember_issue(dir: &Dir, branch: &str, issue: &IssuePage) -> Result<(), String> {
    let key = stored_issue_key(branch);
    git::says(
        dir,
        "config",
        &["--local", "--replace-all"],
        &[key.as_str(), issue.url()],
    )?;
    Ok(())
}

pub(crate) fn stored_issue(dir: &Dir, branch: &str) -> Result<Option<IssuePage>, String> {
    let key = stored_issue_key(branch);
    let mut git = git::Git::at(dir, "config");
    git.args(["--local", "-z", "--get-all"]);
    let ran = git.named([key.as_str()]).run(LIMIT).map_err(|error| {
        format!("git config --local --get-all in {dir} could not be run: {error}")
    })?;
    if let program::Ran::Ended { status, stderr, .. } = &ran
        && status.code() == Some(1)
        && stderr.is_empty()
    {
        return Ok(None);
    }
    let said = ran
        .answer()
        .map_err(|why| format!("git config --local --get-all in {dir}: {why}"))?;
    let said = String::from_utf8_lossy(&said);
    let values: Vec<&str> = said
        .strip_suffix('\0')
        .unwrap_or(&said)
        .split('\0')
        .collect();
    let [only] = values.as_slice() else {
        return Err(format!("{key} in {dir} names {} issues", values.len()));
    };
    if only.is_empty() {
        return Err(format!("{key} in {dir} is empty"));
    }
    IssuePage::parse(only)
        .map(Some)
        .map_err(|why| format!("{key} in {dir} names no issue: {why}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitHubKept {
    page: GitHubIssuePage,
    state: IssueState,
    at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IssueFailure {
    why: String,
    at: Instant,
    wait: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GitHubHeard {
    Fresh(GitHubKept),
    Failed {
        kept: Option<GitHubKept>,
        failed: IssueFailure,
    },
}

impl GitHubHeard {
    fn kept(&self) -> Option<&GitHubKept> {
        match self {
            GitHubHeard::Fresh(kept) => Some(kept),
            GitHubHeard::Failed { kept, .. } => kept.as_ref(),
        }
    }

    fn parts(self) -> (Option<GitHubKept>, Option<IssueFailure>) {
        match self {
            GitHubHeard::Fresh(kept) => (Some(kept), None),
            GitHubHeard::Failed { kept, failed } => (kept, Some(failed)),
        }
    }

    fn trouble(&self) -> Option<&str> {
        match self {
            GitHubHeard::Fresh(_) => None,
            GitHubHeard::Failed { failed, .. } => Some(failed.why.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitHubIssueHeard {
    asked: GitHubIssuePage,
    others: Others,
    heard: GitHubHeard,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum IssueHeard {
    #[default]
    None,
    Linear {
        page: LinearIssuePage,
        others: Others,
    },
    GitHub(Box<GitHubIssueHeard>),
    ConfigError(String),
}

impl IssueHeard {
    fn github(asked: GitHubIssuePage, others: Others, heard: GitHubHeard) -> IssueHeard {
        IssueHeard::GitHub(Box::new(GitHubIssueHeard {
            asked,
            others,
            heard,
        }))
    }

    fn issue(&self) -> Option<Issue> {
        match self {
            IssueHeard::None | IssueHeard::ConfigError(_) => None,
            IssueHeard::Linear { page, others } => Some(Issue::linear(page.clone(), *others)),
            IssueHeard::GitHub(github) => {
                let kept = github.heard.kept()?;
                Some(Issue::github(kept.page.clone(), kept.state, github.others))
            }
        }
    }

    fn trouble(&self) -> Option<&str> {
        match self {
            IssueHeard::None | IssueHeard::Linear { .. } => None,
            IssueHeard::GitHub(github) => github.heard.trouble(),
            IssueHeard::ConfigError(why) => Some(why.as_str()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Closes {
    pages: Vec<GitHubIssuePage>,
    unread: usize,
}

static CLOSES_NOTHING: Closes = Closes {
    pages: Vec::new(),
    unread: 0,
};

impl Closes {
    pub(crate) fn read(urls: &[&str]) -> Closes {
        let pages: Vec<GitHubIssuePage> = urls
            .iter()
            .take(CLOSES_MAX)
            .filter_map(|url| GitHubIssuePage::parse(url).ok())
            .collect();
        let unread = urls.len() - pages.len();
        Closes { pages, unread }
    }

    fn first(&self) -> Option<&GitHubIssuePage> {
        self.pages.first()
    }

    fn others_than(&self, shown: &IssuePage) -> Others {
        let others = match shown {
            IssuePage::GitHub(shown) => self.pages.iter().filter(|page| *page != shown).count(),
            IssuePage::Linear(_) => self.pages.len(),
        };
        u32::try_from(others)
            .ok()
            .and_then(Others::new)
            .expect("a pull request's closed issues are at most Others::MAX")
    }
}

fn shown(stored: Option<IssuePage>, closes: &Closes) -> Option<(IssuePage, Others)> {
    let shown = stored.or_else(|| closes.first().cloned().map(IssuePage::GitHub))?;
    let others = closes.others_than(&shown);
    Some((shown, others))
}

fn closes_of(pulled: Option<&Pulled>) -> &Closes {
    let closes = |pulled: &Pulled| pulled.pull_request.state != State::Closed;
    pulled
        .filter(|pulled| closes(pulled))
        .map_or(&CLOSES_NOTHING, |pulled| &pulled.closes)
}

#[derive(Debug, PartialEq, Eq)]
enum IssueStep {
    Heard(IssueHeard),
    Ask(Box<IssueAsking>),
}

#[derive(Debug, PartialEq, Eq)]
struct IssueAsking {
    asked: GitHubIssuePage,
    others: Others,
    kept: Option<GitHubKept>,
    failed: Option<IssueFailure>,
}

impl IssueAsking {
    fn heard(
        self,
        said: Result<(GitHubIssuePage, IssueState), String>,
        now: Instant,
        rests: Rests,
    ) -> IssueHeard {
        let IssueAsking {
            asked,
            others,
            kept,
            failed,
        } = self;
        let heard = match said {
            Ok((page, state)) => GitHubHeard::Fresh(GitHubKept {
                page,
                state,
                at: now,
            }),
            Err(why) => {
                let longer = |failed: IssueFailure| {
                    let wait = failed.wait.saturating_mul(2);
                    wait.clamp(rests.pending(), rests.settled())
                };
                let failed = IssueFailure {
                    why,
                    at: now,
                    wait: failed.map_or(rests.pending(), longer),
                };
                GitHubHeard::Failed { kept, failed }
            }
        };
        IssueHeard::github(asked, others, heard)
    }
}

fn issue_step(
    stored: Result<Option<IssuePage>, String>,
    closes: &Closes,
    was: IssueHeard,
    (now, rests): (Instant, Rests),
) -> IssueStep {
    let stored = match stored {
        Ok(stored) => stored,
        Err(why) => return IssueStep::Heard(IssueHeard::ConfigError(why)),
    };
    let Some((asked, others)) = shown(stored, closes) else {
        return IssueStep::Heard(IssueHeard::None);
    };
    let asked_github = match asked {
        IssuePage::Linear(page) => {
            return IssueStep::Heard(IssueHeard::Linear { page, others });
        }
        IssuePage::GitHub(page) => page,
    };
    let (kept, failed) = match was {
        IssueHeard::GitHub(github) if github.asked == asked_github => github.heard.parts(),
        IssueHeard::None
        | IssueHeard::Linear { .. }
        | IssueHeard::GitHub(_)
        | IssueHeard::ConfigError(_) => (None, None),
    };
    let fresh = |kept: &&GitHubKept| now.duration_since(kept.at) < rests.settled();
    if let Some(kept) = kept.as_ref().filter(fresh) {
        return IssueStep::Heard(IssueHeard::github(
            asked_github,
            others,
            GitHubHeard::Fresh(kept.clone()),
        ));
    }
    let waiting = |failed: &IssueFailure| now.duration_since(failed.at) < failed.wait;
    if let Some(failed) = failed.as_ref().filter(|failed| waiting(failed)) {
        return IssueStep::Heard(IssueHeard::github(
            asked_github,
            others,
            GitHubHeard::Failed {
                kept,
                failed: failed.clone(),
            },
        ));
    }
    IssueStep::Ask(Box::new(IssueAsking {
        asked: asked_github,
        others,
        kept,
        failed,
    }))
}

fn issued_local(stored: Result<Option<IssuePage>, String>, was: IssueHeard) -> IssueHeard {
    match stored {
        Ok(Some(IssuePage::Linear(page))) => {
            let others = match was {
                IssueHeard::Linear {
                    page: was_page,
                    others,
                } if was_page == page => others,
                IssueHeard::None
                | IssueHeard::Linear { .. }
                | IssueHeard::GitHub { .. }
                | IssueHeard::ConfigError(_) => Others::NONE,
            };
            IssueHeard::Linear { page, others }
        }
        Ok(Some(IssuePage::GitHub(page))) => match was {
            IssueHeard::GitHub(ref github) if github.asked == page => was,
            IssueHeard::None
            | IssueHeard::Linear { .. }
            | IssueHeard::GitHub(_)
            | IssueHeard::ConfigError(_) => IssueHeard::None,
        },
        Ok(None) => match was {
            IssueHeard::GitHub(_) => was,
            IssueHeard::None | IssueHeard::Linear { .. } | IssueHeard::ConfigError(_) => {
                IssueHeard::None
            }
        },
        Err(why) => IssueHeard::ConfigError(why),
    }
}

fn issued(
    dir: &Dir,
    branch: &str,
    check: &IssueCheck,
    was: IssueHeard,
    rests: Rests,
) -> IssueHeard {
    let stored = stored_issue(dir, branch);
    match check {
        IssueCheck::LocalOnly => issued_local(stored, was),
        IssueCheck::WithCloses(closes) => {
            match issue_step(stored, closes, was, (Instant::now(), rests)) {
                IssueStep::Heard(heard) => heard,
                IssueStep::Ask(asking) => {
                    let said = issue_state(dir, &asking.asked);
                    asking.heard(said, Instant::now(), rests)
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct IssueViewed {
    url: String,
    state: IssueStands,
}

#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum IssueStands {
    Open,
    Closed,
}

fn issue_viewed(said: &[u8]) -> Result<(GitHubIssuePage, IssueState), String> {
    let viewed: IssueViewed = serde_json::from_slice(said).map_err(|error| error.to_string())?;
    let page = GitHubIssuePage::parse(&viewed.url)?;
    let state = match viewed.state {
        IssueStands::Open => IssueState::Open,
        IssueStands::Closed => IssueState::Closed,
    };
    Ok((page, state))
}

pub(crate) fn issue_state(
    dir: &Dir,
    issue: &GitHubIssuePage,
) -> Result<(GitHubIssuePage, IssueState), String> {
    let asked = format!("gh issue view {}", issue.url());
    let mut gh = Command::new("gh");
    git::local(
        gh.args(["issue", "view", issue.url(), "--json", "url,state"])
            .current_dir(dir),
    );
    let said = client()
        .run_gh(
            Resource::GraphQl,
            "github::issue_state",
            &mut gh,
            &asked,
            LIMIT,
        )
        .map_err(|error| error.to_string())?;
    issue_viewed(&said).map_err(|why| format!("{asked} said what does not read: {why}"))
}

#[derive(Deserialize)]
struct IssueTitleViewed {
    title: String,
}

pub(crate) fn issue_title(dir: &Dir, issue: &GitHubIssuePage) -> Result<FlowTitle, String> {
    let asked = format!("gh issue view {}", issue.url());
    let mut gh = Command::new("gh");
    git::local(
        gh.args(["issue", "view", issue.url(), "--json", "title"])
            .current_dir(dir),
    );
    let said = client()
        .run_gh(
            Resource::GraphQl,
            "github::issue_title",
            &mut gh,
            &asked,
            LIMIT,
        )
        .map_err(|error| error.to_string())?;
    let viewed: IssueTitleViewed = serde_json::from_slice(&said)
        .map_err(|why| format!("{asked} said what does not read: {why}"))?;
    FlowTitle::folded(&viewed.title)
        .ok_or_else(|| format!("{asked} said a title that shows nothing"))
}

fn closes_wanted(said: &Result<Answer, String>) -> Option<Closes> {
    match said {
        Ok(Answer::Stayed(pulled) | Answer::Partly { own: pulled, .. }) => {
            Some(closes_of(pulled.as_ref()).clone())
        }
        Ok(Answer::Moved) | Err(_) => None,
    }
}

enum IssueCheck {
    WithCloses(Closes),
    LocalOnly,
}

#[derive(Default)]
struct IssueAsk {
    heard: IssueHeard,
    wanted: Option<IssueCheck>,
    asking: bool,
}

pub fn logged_in(host: &str) -> Result<String, String> {
    logged_in_within(host, LIMIT)
}

pub fn logged_in_within(host: &str, limit: Duration) -> Result<String, String> {
    assert!(!host.is_empty(), "github host name must be non-empty");
    assert!(!limit.is_zero(), "gh login timeout must be positive");
    let mut gh = Command::new("gh");
    git::local(gh.args(["api", "user", "--hostname", host, "--jq", ".login"]));
    let said = client()
        .run_gh(
            Resource::Rest,
            "github::logged_in",
            &mut gh,
            "gh api user",
            limit,
        )
        .map_err(|error| error.to_string())?;
    let login = String::from_utf8_lossy(&said).trim().to_owned();
    if login.is_empty() {
        return Err("gh api user named no one".to_owned());
    }
    Ok(login)
}

struct Lineage {
    remotes: String,
    viewed: ViewedRepository,
}

#[derive(Default)]
struct Forks(Mutex<HashMap<OsDir, Arc<Mutex<Option<Lineage>>>>>);

impl Forks {
    fn of(&self, repository: &OsDir) -> Arc<Mutex<Option<Lineage>>> {
        Arc::clone(locked(&self.0).entry(repository.clone()).or_default())
    }

    fn retain(&self, keep: impl Fn(&OsDir) -> bool) {
        locked(&self.0).retain(|repository, _| keep(repository));
    }
}

fn unpoisoned(lineage: &Mutex<Option<Lineage>>) -> MutexGuard<'_, Option<Lineage>> {
    lineage.lock().unwrap_or_else(|poisoned| {
        let mut unknown = poisoned.into_inner();
        *unknown = None;
        lineage.clear_poison();
        unknown
    })
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

const FINISHED_PULL_REQUEST_DEFAULT: Duration = Duration::from_hours(24);
const QUOTA_PROBE_INTERVAL: Duration = Duration::from_secs(60);
const REFRESH_DIRS_MAX: usize = 256;

const _: () = assert!(REFRESH_DIRS_MAX > 0);
const _: () = assert!(!QUOTA_PROBE_INTERVAL.is_zero());

#[derive(Clone)]
pub struct Wake {
    dirs: Arc<Mutex<VecDeque<Dir>>>,
    wake: SyncSender<()>,
}

impl Wake {
    fn new(wake: SyncSender<()>) -> Self {
        Self {
            dirs: Arc::new(Mutex::new(VecDeque::new())),
            wake,
        }
    }

    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        let (wake, _) = mpsc::sync_channel(1);
        Self::new(wake)
    }

    pub(crate) fn nudge_dir(&self, dir: &Dir) {
        if let Some(repo) = local_repository(dir) {
            client().invalidate_repo(&repo);
        }
        {
            let mut dirs = locked(&self.dirs);
            if !dirs.contains(dir) {
                if dirs.len() >= REFRESH_DIRS_MAX {
                    dirs.pop_front();
                }
                dirs.push_back(dir.clone());
            }
            assert!(dirs.len() <= REFRESH_DIRS_MAX);
        }
        let _ = self.wake.try_send(());
    }

    fn take_dirs(&self) -> Vec<Dir> {
        locked(&self.dirs).drain(..).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rests {
    pending: Duration,
    settled: Duration,
    streamed: Duration,
    finished: Duration,
}

impl Rests {
    #[must_use]
    pub const fn try_new(pending: Duration, settled: Duration, streamed: Duration) -> Option<Self> {
        if pending.as_nanos() > settled.as_nanos() {
            return None;
        }
        if settled.as_nanos() > streamed.as_nanos() {
            return None;
        }
        let finished = if streamed.as_nanos() > FINISHED_PULL_REQUEST_DEFAULT.as_nanos() {
            streamed
        } else {
            FINISHED_PULL_REQUEST_DEFAULT
        };
        Some(Self {
            pending,
            settled,
            streamed,
            finished,
        })
    }

    #[must_use]
    pub const fn with_finished(self, finished: Duration) -> Option<Self> {
        if finished.as_nanos() < self.streamed.as_nanos() {
            return None;
        }
        Some(Self { finished, ..self })
    }

    #[must_use]
    pub const fn pending(self) -> Duration {
        self.pending
    }

    #[must_use]
    pub const fn settled(self) -> Duration {
        self.settled
    }

    #[must_use]
    pub const fn streamed(self) -> Duration {
        self.streamed
    }

    #[must_use]
    pub const fn finished(self) -> Duration {
        self.finished
    }

    fn after_failures(self, failed: u32) -> Duration {
        assert!(failed > 0);
        let doubled = 2_u32.saturating_pow(failed - 1);
        self.pending.saturating_mul(doubled).min(self.settled)
    }
}

const HEAD_SETTLES: Duration = Duration::from_mins(1);

struct Said {
    at: Instant,
    found: Option<PullRequestAt>,
    statuses_pending: bool,
    head_moved_at: Option<Instant>,
    settling: bool,
}

impl Said {
    fn pull_request(&self) -> Option<&PullRequest> {
        self.found.as_ref().map(|found| &found.pull_request)
    }
}

#[derive(Clone)]
struct PullRequestAt {
    pull_request: PullRequest,
    head: GitOid,
    title: Option<FlowTitle>,
    posts: Vec<PullPost>,
}

impl PullRequestAt {
    fn of(pulled: Pulled) -> PullRequestAt {
        PullRequestAt {
            pull_request: pulled.pull_request,
            head: pulled.head,
            title: pulled.title,
            posts: pulled.posts,
        }
    }
}

struct Asked {
    answered_at: Instant,
    rest: Duration,
    said: Option<Said>,
    failed: u32,
    trouble: Option<String>,
}

impl Asked {
    fn known(&self) -> Option<Known> {
        let said = self.said.as_ref()?;
        Some(match said.found.as_ref() {
            Some(found) => Known::Pull {
                pull: found.pull_request.clone(),
                posts: found.posts.clone(),
            },
            None => Known::NoPull,
        })
    }

    fn found(&self) -> Option<PullRequest> {
        let found = self.said.as_ref()?.found.as_ref()?.pull_request.clone();
        Some(PullRequest {
            stale: self.failed > 0,
            ..found
        })
    }

    fn named(&self) -> Option<PullNamed> {
        let found = self.said.as_ref()?.found.as_ref()?;
        Some(PullNamed {
            title: PullTitle::new(found.pull_request.page.clone(), found.title.clone()?),
            open: found.pull_request.is_open(),
        })
    }

    fn head(&self) -> Option<&GitOid> {
        Some(&self.said.as_ref()?.found.as_ref()?.head)
    }

    fn page(&self) -> Option<&PullPage> {
        let found = self.said.as_ref()?.pull_request()?;
        Some(&found.page)
    }

    fn told_by_events(&self) -> bool {
        if self.failed > 0 {
            return false;
        }
        let Some(said) = self.said.as_ref() else {
            return false;
        };
        if said.statuses_pending || said.settling {
            return false;
        }
        let settled = |found: &PullRequest| found.verdict().is_some() && !found.is_pending();
        said.pull_request().is_some_and(settled)
    }

    fn is_finished(&self) -> bool {
        self.failed == 0
            && self
                .said
                .as_ref()
                .and_then(Said::pull_request)
                .is_some_and(|found| !found.is_open())
    }

    fn next(&self, listening: bool, rests: Rests) -> Instant {
        if listening && self.told_by_events() {
            let interval = self.rest.max(rests.streamed());
            return self.answered_at + interval;
        }
        self.answered_at + self.rest
    }
}

#[cfg(test)]
fn next_of(asked: &Asked, listening: bool, nudged: Option<Instant>, rests: Rests) -> Instant {
    let polled = asked.next(listening, rests);
    nudged.map_or(polled, |nudged| polled.min(nudged))
}

fn next_paced(
    asked: &Asked,
    listening: bool,
    nudged: Option<Instant>,
    rests: Rests,
    pace_client: &GitHubClient,
    active_background: usize,
) -> Instant {
    let base = asked.next(listening, rests);
    let polled = if asked.is_finished() {
        base
    } else {
        let base_wait = base.saturating_duration_since(asked.answered_at);
        let paced = pace_client.poll_interval(PollTier::Background, base_wait, active_background);
        asked.answered_at + paced
    };
    assert!(polled >= base);
    nudged.map_or(polled, |nudged| polled.min(nudged))
}

enum Ask {
    Resting(Asked),
    Asking(Option<Asked>),
}

impl Ask {
    fn asked(&self) -> Option<&Asked> {
        match self {
            Ask::Resting(asked) => Some(asked),
            Ask::Asking(was) => was.as_ref(),
        }
    }

    fn into_asked(self) -> Option<Asked> {
        match self {
            Ask::Resting(asked) => Some(asked),
            Ask::Asking(was) => was,
        }
    }
}

enum Answered {
    Pull {
        branch: Branch,
        said: Box<Result<Answer, String>>,
    },
    Issue {
        branch: Branch,
        heard: IssueHeard,
    },
    Stream {
        id: streams::Id,
        heard: streams::Heard,
    },
    StreamCleaned {
        kind: streams::CleanKind,
        deleted: usize,
    },
}

fn troubled(trouble: Option<String>, why: String) -> String {
    match trouble {
        Some(trouble) => format!("{trouble}; {why}"),
        None => why,
    }
}

fn closes_unread(said: &Result<Answer, String>) -> Option<String> {
    let pulled = match said {
        Ok(Answer::Stayed(pulled) | Answer::Partly { own: pulled, .. }) => pulled.as_ref()?,
        Ok(Answer::Moved) | Err(_) => return None,
    };
    let (unread, url) = (pulled.closes.unread, pulled.pull_request.page.url());
    (unread > 0).then(|| format!("{unread} of the issues {url} closes went unread"))
}

fn answered(was: Option<Asked>, said: Result<Answer, String>, rests: Rests) -> Asked {
    answered_at(was, said, rests, Instant::now())
}

fn answered_at(
    was: Option<Asked>,
    said: Result<Answer, String>,
    rests: Rests,
    now: Instant,
) -> Asked {
    let unread = closes_unread(&said);
    let moved = matches!(said, Ok(Answer::Moved));
    let (before, failed, rested) = match was {
        Some(was) => (was.said, was.failed, Some(was.rest)),
        None => (None, 0, None),
    };
    let fresh = |pulled: Option<Pulled>, trouble| {
        let statuses_pending = pulled
            .as_ref()
            .is_some_and(|pulled| pulled.statuses_pending);
        let found = pulled.map(PullRequestAt::of);
        let pull_request = found.as_ref().map(|found| &found.pull_request);
        let change = |was| checks_changed(was, pull_request, failed, now);
        if let Some(change) = before.as_ref().and_then(change) {
            log::say(&change);
        }
        let new = before
            .as_ref()
            .is_none_or(|was| was.pull_request() != pull_request);
        let head_moved_at = head_moved_at(before.as_ref(), found.as_ref(), now);
        let settling = settling(before.as_ref(), found.as_ref(), head_moved_at, now);
        let said = Said {
            at: now,
            found,
            statuses_pending,
            head_moved_at,
            settling,
        };
        (Some(said), trouble, 0, new)
    };
    let (said, trouble, failed, new) = match said {
        Ok(Answer::Stayed(found)) => fresh(found, None),
        Ok(Answer::Moved) => (before, None, failed, false),
        Ok(Answer::Partly { own, why }) => {
            let pull_request = own.as_ref().map(|found| found.pull_request.clone());
            let was = before.as_ref().and_then(Said::pull_request).cloned();
            if standing(was, pull_request.clone()) == pull_request {
                fresh(own, Some(why))
            } else {
                (before, Some(why), failed.saturating_add(1), false)
            }
        }
        Err(why) => (before, Some(why), failed.saturating_add(1), false),
    };
    let pending = said
        .as_ref()
        .and_then(Said::pull_request)
        .is_some_and(PullRequest::is_pending);
    let finished = failed == 0
        && said
            .as_ref()
            .and_then(Said::pull_request)
            .is_some_and(|found| !found.is_open());
    let settling = said.as_ref().is_some_and(|said| said.settling);
    let rest = match rested {
        _ if moved || settling => rests.pending(),
        _ if finished => rests.finished(),
        _ if !pending && failed > 0 => rests.after_failures(failed),
        _ if !pending => rests.settled(),
        Some(rested) if !new => rested
            .saturating_mul(2)
            .max(rests.pending())
            .min(rests.settled()),
        _ => rests.pending(),
    };
    assert!(rest <= rests.finished());
    let trouble = match unread {
        Some(unread) => Some(troubled(trouble, unread)),
        None => trouble,
    };
    Asked {
        answered_at: now,
        rest,
        said,
        failed,
        trouble,
    }
}

fn head_moved_at(
    before: Option<&Said>,
    found: Option<&PullRequestAt>,
    now: Instant,
) -> Option<Instant> {
    let (before, found) = (before?, found?);
    let Some(was) = before.found.as_ref() else {
        return Some(now);
    };
    if was.pull_request.page != found.pull_request.page {
        return Some(now);
    }
    if was.head == found.head {
        return before.head_moved_at;
    }
    Some(now)
}

fn settling(
    before: Option<&Said>,
    found: Option<&PullRequestAt>,
    head_moved_at: Option<Instant>,
    now: Instant,
) -> bool {
    let Some(found) = found.filter(|found| found.pull_request.is_open()) else {
        return false;
    };
    let fresh = head_moved_at.is_some_and(|at| now.saturating_duration_since(at) < HEAD_SETTLES);
    let was = before.and_then(Said::pull_request);
    let turned = was.is_some_and(|was| {
        was.page == found.pull_request.page && was.verdict() != found.pull_request.verdict()
    });
    fresh || turned
}

fn head_said(said: &Result<Answer, String>) -> Option<&GitOid> {
    let pulled = match said {
        Ok(Answer::Stayed(pulled) | Answer::Partly { own: pulled, .. }) => pulled.as_ref(),
        Ok(Answer::Moved) | Err(_) => None,
    };
    pulled.map(|pulled| &pulled.head)
}

#[derive(Clone, Copy)]
struct Heads<'a> {
    was: Option<&'a GitOid>,
    said: Option<&'a GitOid>,
}

fn moved_past_tracking(dir: &Dir, branch: &said::Said, heads: Heads<'_>) -> Result<bool, String> {
    let Some(head) = heads.said else {
        return Ok(false);
    };
    if heads.was == Some(head) {
        return Ok(false);
    }
    let tracked = git::upstream_oid(dir, branch.as_str())?;
    Ok(tracked.as_ref() != Some(head))
}

fn wake_fetches(fetches: &fetches::Wake, dir: &Dir, name: &said::Said, heads: Heads<'_>) {
    let moved = || moved_past_tracking(dir, name, heads);
    let moved =
        panics::contained(moved).unwrap_or_else(|Panicked| Err("the check panicked".to_owned()));
    let fetch_now = moved.unwrap_or_else(|why| {
        log::say(&format!(
            "luned could not tell whether gh's head of {name} in {dir} moved past its \
             remote-tracking ref, so it fetches: {why}",
            dir = dir.as_str()
        ));
        true
    });
    if fetch_now && panics::contained(|| fetches.head_moved(dir, name)).is_err() {
        log::say(&format!(
            "luned's wake of the fetches for {name} in {dir} panicked: the sweep fetches it",
            dir = dir.as_str()
        ));
    }
}

fn checks_changed(
    was: &Said,
    now: Option<&PullRequest>,
    failed: u32,
    at: Instant,
) -> Option<String> {
    let (said, was, now) = (was.at, was.pull_request()?, now?);
    if was.page != now.page || !was.is_open() || !now.is_open() {
        return None;
    }
    let (before, after) = (was.verdict(), now.verdict());
    if before == after {
        return None;
    }
    let word = |verdict| match verdict {
        Some(Verdict::Failing) => "failing",
        Some(Verdict::Pending) => "pending",
        Some(Verdict::Passing) => "passing",
        None => "no checks",
    };
    let named = now.page.url();
    let said = at.duration_since(said).as_secs();
    let failed = match failed {
        0 => String::new(),
        1 => ", failing once in between".to_owned(),
        failed => format!(", failing {failed} times in between"),
    };
    let (before, after) = (word(before), word(after));
    let said = format!(", {said}s after gh last said them");
    Some(format!(
        "the checks of {named} went from {before} to {after}{said}{failed}"
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Known {
    NoPull,
    Pull {
        pull: PullRequest,
        posts: Vec<PullPost>,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct PullChange {
    kind: Kind,
    page: PullPage,
    said: Option<String>,
    detail: Option<String>,
}

impl PullChange {
    fn of(kind: Kind, page: &PullPage) -> PullChange {
        PullChange {
            kind,
            page: page.clone(),
            said: None,
            detail: None,
        }
    }

    fn said(self, said: String) -> PullChange {
        PullChange {
            said: Some(said),
            ..self
        }
    }

    fn with_detail(self, detail: String) -> PullChange {
        PullChange {
            detail: Some(detail),
            ..self
        }
    }

    fn noted(&self, branch: &Branch, dir: Option<&Dir>) -> Noted {
        let (repository, name) = branch;
        let worktree = dir.map_or_else(|| repository.as_str(), Dir::as_str);
        let detail = self
            .detail
            .clone()
            .unwrap_or_else(|| format!("on {}", name.as_str()));
        Noted::of(self.kind)
            .worktree(worktree)
            .pr(self.page.url())
            .detail(&detail)
    }

    fn say(self, branch: &Branch, dir: Option<&Dir>) {
        let noted = self.noted(branch, dir);
        match &self.said {
            Some(said) => journal::say(said, noted),
            None => journal::note(noted),
        }
    }
}

fn pull_changes(was: Option<&Known>, now: Option<&Known>) -> Vec<PullChange> {
    pull_changes_checking_own(was, now, is_own_post)
}

fn pull_changes_checking_own(
    was: Option<&Known>,
    now: Option<&Known>,
    own_post: impl Fn(&PullPost) -> bool,
) -> Vec<PullChange> {
    let (
        Some(was),
        Some(Known::Pull {
            pull: now,
            posts: now_posts,
        }),
    ) = (was, now)
    else {
        return Vec::new();
    };
    assert!(now_posts.len() <= PULL_POSTS_MAX * 2);
    let page = now.page.url();
    let same = match was {
        Known::Pull {
            pull: was,
            posts: was_posts,
        } if was.page == now.page => Some((was, was_posts)),
        Known::Pull { .. } | Known::NoPull => None,
    };
    let Some((was, was_posts)) = same else {
        if !now.is_open() {
            return Vec::new();
        }
        let opened = PullChange::of(Kind::PrOpened, &now.page);
        return vec![opened.said(format!("{page} is open"))];
    };
    let mut changes = Vec::new();
    match (&was.state, &now.state) {
        (State::Open { .. }, State::Merged) => {
            let merged = PullChange::of(Kind::PrMerged, &now.page);
            changes.push(merged.said(format!("{page} was merged")));
        }
        (State::Open { .. }, State::Closed) => {
            let closed = PullChange::of(Kind::PrClosed, &now.page);
            changes.push(closed.said(format!("{page} was closed")));
        }
        (State::Merged | State::Closed, State::Open { .. }) => {
            let opened = PullChange::of(Kind::PrOpened, &now.page);
            changes.push(opened.said(format!("{page} is open again")));
        }
        _ => {}
    }
    if was.is_open() && now.is_open() && was.verdict() != now.verdict() {
        match now.verdict() {
            Some(Verdict::Failing) => changes.push(PullChange::of(Kind::ChecksFailing, &now.page)),
            Some(Verdict::Passing) => changes.push(PullChange::of(Kind::ChecksPassing, &now.page)),
            Some(Verdict::Pending) | None => {}
        }
    }
    if was.is_open() && now.is_open() {
        let seen_ids: HashSet<(PullPostKind, &str)> = was_posts
            .iter()
            .map(|post| (post.kind, post.id.as_str()))
            .collect();
        let oldest_of = |kind: PullPostKind| {
            was_posts
                .iter()
                .filter(|post| post.kind == kind)
                .filter_map(|post| post.created_at)
                .min()
        };
        let oldest_comment = oldest_of(PullPostKind::Comment);
        let oldest_review = oldest_of(PullPostKind::Review);
        for post in now_posts {
            if seen_ids.contains(&(post.kind, post.id.as_str())) {
                continue;
            }
            let oldest = match post.kind {
                PullPostKind::Comment => oldest_comment,
                PullPostKind::Review => oldest_review,
            };
            if let (Some(at), Some(oldest)) = (post.created_at, oldest)
                && at < oldest
            {
                continue;
            }
            if own_post(post) {
                continue;
            }
            let kind = match post.kind {
                PullPostKind::Comment => Kind::PrCommented,
                PullPostKind::Review => Kind::PrReviewed,
            };
            let detail = format_post_detail(&post.author, &post.url, now.page.url());
            changes.push(PullChange::of(kind, &now.page).with_detail(detail));
        }
    }
    assert!(changes.len() <= 2 + PULL_POSTS_MAX * 2);
    changes
}

pub fn follow(
    core: SyncSender<core::Command>,
    (wake, woken): (SyncSender<()>, Receiver<()>),
    rests: Rests,
    fetches: fetches::Wake,
    review_watch: Option<review_watch::Wake>,
    flow_wake: Option<flows::Wake>,
) -> io::Result<(Listeners, Wake)> {
    let (answer, answers) = mpsc::channel();
    let mut streams = Streams::new(answer.clone(), wake.clone());
    let listeners = streams.listeners();
    let refresh_wake = Wake::new(wake.clone());
    let refresh_reader = refresh_wake.clone();
    thread::Builder::new()
        .name("gh".to_owned())
        .spawn(move || {
            let mut asked: HashMap<Branch, Ask> = HashMap::new();
            let mut issues: HashMap<Branch, IssueAsk> = HashMap::new();
            let mut nudged: HashMap<Branch, Nudge> = HashMap::new();
            let mut seen_dir_heads: HashMap<Dir, (said::Said, Option<GitOid>)> = HashMap::new();
            let quota_probe_in_flight = Arc::new(AtomicBool::new(false));
            let mut last_quota_probe: Option<Instant> = None;
            let forks = Arc::new(Forks::default());
            let mut troubles = Troubles::default();
            let mut locations = Locations::new(rests);
            loop {
                let Some(branch_heads) = core::ask(&core, core::Command::Branches) else {
                    return;
                };
                let on = &locations.on;
                while let Ok(heard) = answers.try_recv() {
                    match heard {
                        Answered::Pull { branch, said } => {
                            let said = *said;
                            if let Some(closes) = closes_wanted(&said) {
                                issues.entry(branch.clone()).or_default().wanted =
                                    Some(IssueCheck::WithCloses(closes));
                            } else if said.is_err() {
                                let ask = issues.entry(branch.clone()).or_default();
                                if ask.wanted.is_none() {
                                    ask.wanted = Some(IssueCheck::LocalOnly);
                                }
                            }
                            let was = asked.remove(&branch).and_then(Ask::into_asked);
                            let was_head = was.as_ref().and_then(Asked::head).cloned();
                            let was_open =
                                was.as_ref().and_then(Asked::found).map(|pr| pr.is_open());
                            let was_known = was.as_ref().and_then(Asked::known);
                            let next = answered(was, said, rests);
                            let dir = on.get(&branch).and_then(|dirs| dirs.first());
                            for change in pull_changes(was_known.as_ref(), next.known().as_ref()) {
                                change.say(&branch, dir);
                            }
                            if let Some(found) = next.found()
                                && (next.head() != was_head.as_ref()
                                    || Some(found.is_open()) != was_open)
                            {
                                if let Some(watch) = &review_watch {
                                    watch.event_on(&found.page);
                                }
                                if let Some(flows) = &flow_wake {
                                    flows.event_on(&found.page);
                                }
                            }
                            asked.insert(branch, Ask::Resting(next));
                        }
                        Answered::Issue { branch, heard } => {
                            let ask = issues.entry(branch).or_default();
                            (ask.heard, ask.asking) = (heard, false);
                        }
                        Answered::Stream { id, heard } => {
                            let now = Instant::now();
                            if let Some(page) = streams.heard(id, heard, now) {
                                nudge(&mut nudged, on, &asked, &page, now + streams::GATHER);
                                if let Some(watch) = &review_watch {
                                    watch.event_on(&page);
                                }
                                if let Some(flows) = &flow_wake {
                                    flows.event_on(&page);
                                }
                            }
                        }
                        Answered::StreamCleaned { kind, deleted } => {
                            streams.cleaned(kind, deleted, Instant::now());
                        }
                    }
                }
                let now = Instant::now();
                let explicit_dirs = refresh_reader.take_dirs();
                let mut head_moved_dirs: Vec<Dir> = Vec::new();
                let mut branches: BTreeMap<Dir, said::Said> = BTreeMap::new();
                for (dir, info) in branch_heads {
                    if let Some((prev_name, prev_head)) = seen_dir_heads.get(&dir)
                        && *prev_name == info.name
                        && info.head.is_some()
                        && info.head != *prev_head
                    {
                        head_moved_dirs.push(dir.clone());
                    }
                    seen_dir_heads.insert(dir.clone(), (info.name.clone(), info.head));
                    branches.insert(dir, info.name);
                }
                seen_dir_heads.retain(|dir, _| branches.contains_key(dir));
                for dir in &explicit_dirs {
                    nudge_matching_dir(
                        &mut nudged,
                        &locations.on,
                        &branches,
                        &asked,
                        dir,
                        now,
                        NudgeScope::Any,
                    );
                }
                let mut unnudged_head_moves = Vec::new();
                for dir in head_moved_dirs {
                    if nudge_matching_dir(
                        &mut nudged,
                        &locations.on,
                        &branches,
                        &asked,
                        &dir,
                        now,
                        NudgeScope::FinishedOnly,
                    ) {
                        if let Some(repo) = local_repository(&dir) {
                            client().invalidate_repo(&repo);
                        }
                    } else {
                        unnudged_head_moves.push(dir);
                    }
                }
                let plan = Plan::of(&streams, &nudged, rests, client(), &asked);
                let mut due = locations.polls(
                    branches,
                    &asked,
                    now,
                    |branch, ask| plan.next(branch, ask),
                    git::common,
                );
                let on = &locations.on;
                for dir in &explicit_dirs {
                    nudge_after_update(
                        &mut nudged,
                        &mut due,
                        on,
                        &asked,
                        dir,
                        now,
                        NudgeScope::Any,
                    );
                }
                for dir in &unnudged_head_moves {
                    if nudge_after_update(
                        &mut nudged,
                        &mut due,
                        on,
                        &asked,
                        dir,
                        now,
                        NudgeScope::FinishedOnly,
                    ) && let Some(repo) = local_repository(dir)
                    {
                        client().invalidate_repo(&repo);
                    }
                }
                let asking = |ask: &Ask| matches!(ask, Ask::Asking(_));
                asked.retain(|branch, ask| on.contains_key(branch) || asking(ask));
                issues.retain(|branch, ask| on.contains_key(branch) || ask.asking);
                nudged.retain(|branch, _| on.contains_key(branch));
                forks.retain(|repository| on.keys().any(|(of, _)| of == repository));
                local_repositories().retain(|repository| on.keys().any(|(of, _)| of == repository));
                let extra_watched = review_watch
                    .as_ref()
                    .map_or_else(Vec::new, review_watch::Wake::watched_pulls);
                let flow_watched = flow_wake
                    .as_ref()
                    .map_or_else(Vec::new, flows::Wake::watched_pulls);
                streams.want(&streamed(on, &asked, &extra_watched, &flow_watched), now);
                if let Some(flows) = &flow_wake {
                    flows.name_pulls(pulls_named(on, &asked));
                }
                if !tell(&core, on, &asked, &issues) {
                    return;
                }
                let free = |asked: &HashMap<Branch, Ask>| {
                    ASKS_AT_ONCE.saturating_sub(asked.values().filter(|ask| asking(ask)).count())
                };
                if client().backoff_remaining(Resource::GraphQl).is_none() {
                    let batched = dispatch_follow_batches(
                        &due,
                        on,
                        &mut asked,
                        &mut nudged,
                        &forks,
                        (&answer, &wake),
                        &fetches,
                        rests,
                    );
                    let remaining_slots = free(&asked);
                    let singles: Vec<Branch> = due
                        .into_iter()
                        .filter(|branch| !batched.contains(branch))
                        .take(remaining_slots)
                        .collect();
                    for branch in singles {
                        if let Some(nudge) = nudged.remove(&branch)
                            && nudge.kind == NudgeKind::Event
                        {
                            let page = asked
                                .get(&branch)
                                .and_then(Ask::asked)
                                .and_then(Asked::page);
                            if let Some(page) = page {
                                log::say(&format!(
                                    "gh is asked about {} of {} after an event on it",
                                    branch.1,
                                    page.url()
                                ));
                            }
                        }
                        let dir = on[&branch][0].clone();
                        let (of, forks) = (branch.clone(), Arc::clone(&forks));
                        let (answer, wake) = (answer.clone(), wake.clone());
                        let was = asked.remove(&branch).and_then(Ask::into_asked);
                        let head_was = was.as_ref().and_then(Asked::head).cloned();
                        let fetches = fetches.clone();
                        let asks =
                            thread::Builder::new()
                                .name("gh ask".to_owned())
                                .spawn(move || {
                                    let said = panics::contained(|| {
                                        view(&dir, &of.0, &of.1, &forks, "github::follow", None)
                                            .map_err(|error| error.to_string())
                                    })
                                    .unwrap_or_else(|Panicked| {
                                        Err(format!("gh's ask about {} panicked", of.1))
                                    });
                                    let (name, head_now) =
                                        (of.1.clone(), head_said(&said).cloned());
                                    let told = Answered::Pull {
                                        branch: of,
                                        said: Box::new(said),
                                    };
                                    if answer.send(told).is_ok() {
                                        let _ = wake.try_send(());
                                    }
                                    let heads = Heads {
                                        was: head_was.as_ref(),
                                        said: head_now.as_ref(),
                                    };
                                    wake_fetches(&fetches, &dir, &name, heads);
                                });
                        let ask = match asks {
                            Ok(_) => Ask::Asking(was),
                            Err(error) => {
                                let why =
                                    format!("gh could not be asked about {}: {error}", branch.1);
                                Ask::Resting(answered(was, Err(why), rests))
                            }
                        };
                        asked.insert(branch, ask);
                    }
                    ask_issues(&mut issues, on, (&answer, &wake), rests);
                }
                if client().should_probe_graphql_quota(QUOTA_PROBE_INTERVAL)
                    && last_quota_probe
                        .is_none_or(|at| now.saturating_duration_since(at) >= QUOTA_PROBE_INTERVAL)
                    && !quota_probe_in_flight.swap(true, Ordering::AcqRel)
                {
                    last_quota_probe = Some(now);
                    let in_flight = Arc::clone(&quota_probe_in_flight);
                    let wake = wake.clone();
                    let spawned =
                        thread::Builder::new()
                            .name("gh quota".to_owned())
                            .spawn(move || {
                                match panics::contained(|| quota::read_within(quota::READ_SOON)) {
                                    Ok(Ok(quotas)) => client().observe_quotas(quotas),
                                    Ok(Err(_)) => {}
                                    Err(Panicked) => {
                                        log::say("gh api rate_limit quota probe panicked");
                                    }
                                }
                                in_flight.store(false, Ordering::Release);
                                let _ = wake.try_send(());
                            });
                    if let Err(error) = spawned {
                        quota_probe_in_flight.store(false, Ordering::Release);
                        log::say(&format!("gh quota probe could not start: {error}"));
                    }
                }
                let pulls = asked
                    .values()
                    .filter_map(|ask| ask.asked()?.trouble.clone());
                let of_issues = issues.values().filter_map(|ask| ask.heard.trouble());
                let of_streams = streams.troubles();
                let said = of_issues.chain(of_streams).map(str::to_owned);
                for trouble in pulls.chain(said).collect::<Vec<_>>() {
                    troubles.say(trouble);
                }
                troubles.done();
                let now = Instant::now();
                let plan = Plan::of(&streams, &nudged, rests, client(), &asked);
                let backoff_wait = client().backoff_remaining(Resource::GraphQl);
                let streams_wait = streams
                    .next()
                    .map(|next| next.saturating_duration_since(now));
                let polls_wait = if free(&asked) > 0 {
                    let planned = asked
                        .iter()
                        .filter_map(|(branch, ask)| plan.next(branch, ask))
                        .map(|next| next.saturating_duration_since(now))
                        .min();
                    match (planned, backoff_wait) {
                        (Some(p), Some(b)) => Some(p.max(b)),
                        (Some(p), None) => Some(p),
                        (None, Some(b)) if !issues.is_empty() => Some(b),
                        (None, _) => None,
                    }
                } else {
                    None
                };
                let lookup_wait = locations
                    .retry_at
                    .map(|at| at.saturating_duration_since(now));
                let quota_probe_wait = if quota_probe_in_flight.load(Ordering::Acquire) {
                    None
                } else {
                    client()
                        .graphql_quota_probe_wait(QUOTA_PROBE_INTERVAL)
                        .map(|wait| {
                            let retry_wait = last_quota_probe.map_or(Duration::ZERO, |at| {
                                QUOTA_PROBE_INTERVAL
                                    .saturating_sub(now.saturating_duration_since(at))
                            });
                            wait.max(retry_wait)
                        })
                };
                let next = [polls_wait, streams_wait, lookup_wait, quota_probe_wait]
                    .into_iter()
                    .flatten()
                    .min();
                match woken.recv_timeout(next.unwrap_or(rests.settled())) {
                    Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        })?;
    Ok((listeners, refresh_wake))
}

struct BatchBranchTask {
    branch: Branch,
    dir: Dir,
    head_was: Option<GitOid>,
    had_known_pr: bool,
}

enum BatchFollowUp {
    CheckSuites(Box<client::CachedPagePull>),
    View(&'static str),
}

fn deliver_batch_answer(
    task: BatchBranchTask,
    said: Result<Answer, String>,
    answer: &mpsc::Sender<Answered>,
    wake: &SyncSender<()>,
    fetches: &fetches::Wake,
) {
    let head_now = head_said(&said).cloned();
    let name = task.branch.1.clone();
    let told = Answered::Pull {
        branch: task.branch,
        said: Box::new(said),
    };
    if answer.send(told).is_ok() {
        let _ = wake.try_send(());
    }
    let heads = Heads {
        was: task.head_was.as_ref(),
        said: head_now.as_ref(),
    };
    wake_fetches(fetches, &task.dir, &name, heads);
}

fn run_batch_follow_ups(
    follow_ups: Vec<(BatchBranchTask, BatchFollowUp)>,
    worker_limit: usize,
    run: impl Fn(BatchBranchTask, BatchFollowUp) + Sync,
) {
    let count = follow_ups.len();
    assert!(count <= core::FOLLOW_DIRS_MAX);
    assert!((1..=ASKS_AT_ONCE).contains(&worker_limit));
    let workers = count.min(worker_limit);
    if workers == 0 {
        return;
    }
    let queue = Mutex::new(follow_ups.into_iter());
    let drain = || {
        for _ in 0..count {
            let next = locked(&queue).next();
            let Some((task, action)) = next else {
                break;
            };
            run(task, action);
        }
    };
    if workers == 1 {
        drain();
        return;
    }
    thread::scope(|scope| {
        for _ in 1..workers {
            let spawned = thread::Builder::new()
                .name("gh batch worker".to_owned())
                .spawn_scoped(scope, drain);
            if let Err(error) = spawned {
                log::say(&format!("could not spawn gh batch worker: {error}"));
                break;
            }
        }
        drain();
    });
}

fn execute_follow_batch(
    client: &GitHubClient,
    repo: &RepositoryName,
    tasks: Vec<BatchBranchTask>,
    worker_limit: usize,
    forks: &Forks,
    (answer, wake): (&mpsc::Sender<Answered>, &SyncSender<()>),
    fetches: &fetches::Wake,
    run_view: impl Fn(&BatchBranchTask, &str) -> Result<Answer, GitHubError> + Sync,
) {
    assert!((1..=core::FOLLOW_DIRS_MAX).contains(&tasks.len()));
    assert!((1..=tasks.len()).contains(&worker_limit));
    let batch = panics::contained(|| client.batch_open_pulls(repo, "github::follow_batch", LIMIT))
        .unwrap_or_else(|Panicked| {
            Err(GitHubError::Failed(format!(
                "gh batch query for {repo} panicked"
            )))
        });
    let mut follow_ups = Vec::with_capacity(tasks.len());
    for task in tasks {
        let said = match &batch {
            Ok(BatchOutcome::Fetched { pulls, has_more }) => {
                let matched = pulls.iter().find(|item| {
                    client::is_same_repo_head(&item.pulled)
                        && item.pulled.head_name == task.branch.1.as_str()
                });
                match matched {
                    Some(item) if item.suites_checked || !suites_may_pend(&item.pulled) => {
                        Ok(Answer::Stayed(Some(item.pulled.clone())))
                    }
                    Some(item) => {
                        follow_ups.push((task, BatchFollowUp::CheckSuites(Box::new(item.clone()))));
                        continue;
                    }
                    None if !has_more
                        && !task.had_known_pr
                        && unpoisoned(&forks.of(&task.branch.0))
                            .as_ref()
                            .is_some_and(|lineage| lineage.viewed.fork.is_none()) =>
                    {
                        Ok(Answer::Stayed(None))
                    }
                    None => {
                        follow_ups
                            .push((task, BatchFollowUp::View("github::follow_batch_fallback")));
                        continue;
                    }
                }
            }
            Ok(BatchOutcome::Unsupported) => {
                follow_ups.push((task, BatchFollowUp::View("github::follow")));
                continue;
            }
            Err(error) => Err(error.to_string()),
        };
        deliver_batch_answer(task, said, answer, wake, fetches);
    }
    run_batch_follow_ups(follow_ups, worker_limit, |task, action| {
        let said = panics::contained(|| match action {
            BatchFollowUp::CheckSuites(item) => {
                resolve_batch_pull_with(client, *item).map(|pulled| Answer::Stayed(Some(pulled)))
            }
            BatchFollowUp::View(caller) => run_view(&task, caller),
        })
        .map_or_else(
            |Panicked| Err(format!("gh's ask about {} panicked", task.branch.1)),
            |result| result.map_err(|error| error.to_string()),
        );
        deliver_batch_answer(task, said, answer, wake, fetches);
    });
}

fn resolve_batch_pull_with(
    client: &GitHubClient,
    item: client::CachedPagePull,
) -> Result<Pulled, GitHubError> {
    if item.suites_checked || !suites_may_pend(&item.pulled) {
        return Ok(item.pulled);
    }
    let requested_at = Instant::now();
    let unfinished = checks::asked_suites_checked_with(
        client,
        &item.pulled.pull_request.page,
        &item.pulled.head,
    )?;
    client.cache_unfinished_suites(&item.pulled, unfinished, requested_at);
    Ok(with_unfinished_suites(item.pulled, unfinished))
}

fn allocate_batches(
    mut by_repo: BTreeMap<String, (RepositoryName, Vec<Branch>)>,
    mut slots: usize,
) -> impl Iterator<Item = (RepositoryName, Vec<Branch>, usize)> {
    assert!(slots <= ASKS_AT_ONCE);
    by_repo.retain(|_, (_, branches)| branches.len() >= 2);
    let mut batches = by_repo.into_values().take(slots);
    std::iter::from_fn(move || {
        let (repo, branches) = batches.next()?;
        let workers = slots.div_ceil(batches.len() + 1).min(branches.len());
        assert!((1..=slots).contains(&workers));
        slots -= workers;
        Some((repo, branches, workers))
    })
}

fn dispatch_follow_batches(
    due: &[Branch],
    on: &BTreeMap<Branch, Vec<Dir>>,
    asked: &mut HashMap<Branch, Ask>,
    nudged: &mut HashMap<Branch, Nudge>,
    forks: &Arc<Forks>,
    (answer, wake): (&mpsc::Sender<Answered>, &SyncSender<()>),
    fetches: &fetches::Wake,
    rests: Rests,
) -> std::collections::HashSet<Branch> {
    let mut handled = std::collections::HashSet::new();
    let asking_count = asked
        .values()
        .filter(|ask| matches!(ask, Ask::Asking(_)))
        .count();
    let slots = ASKS_AT_ONCE.saturating_sub(asking_count);
    if slots == 0 || due.len() < 2 {
        return handled;
    }
    let mut by_repo: BTreeMap<String, (RepositoryName, Vec<Branch>)> = BTreeMap::new();
    for branch in due {
        if asked
            .get(branch)
            .and_then(Ask::asked)
            .is_some_and(Asked::is_finished)
            && !nudged.contains_key(branch)
        {
            continue;
        }
        let Some(dirs) = on.get(branch) else {
            continue;
        };
        let Some(repo) = local_repository_in(&branch.0, &dirs[0]) else {
            continue;
        };
        let key = client::repo_name_key(&repo);
        by_repo
            .entry(key)
            .or_insert_with(|| (repo, Vec::new()))
            .1
            .push(branch.clone());
    }
    for (repo, branches, workers) in allocate_batches(by_repo, slots) {
        let mut tasks = Vec::with_capacity(branches.len());
        let mut batch_branches = Vec::with_capacity(branches.len());
        for branch in branches {
            nudged.remove(&branch);
            let dir = on[&branch][0].clone();
            let was = asked.remove(&branch).and_then(Ask::into_asked);
            let head_was = was.as_ref().and_then(Asked::head).cloned();
            let had_known_pr = was.as_ref().and_then(Asked::found).is_some();
            asked.insert(branch.clone(), Ask::Asking(was));
            handled.insert(branch.clone());
            batch_branches.push(branch.clone());
            tasks.push(BatchBranchTask {
                branch,
                dir,
                head_was,
                had_known_pr,
            });
        }
        let forks = Arc::clone(forks);
        let (answer, wake) = (answer.clone(), wake.clone());
        let fetches = fetches.clone();
        let repo_for_thread = repo.clone();
        let spawned = thread::Builder::new()
            .name("gh batch".to_owned())
            .spawn(move || {
                execute_follow_batch(
                    client(),
                    &repo_for_thread,
                    tasks,
                    workers,
                    &forks,
                    (&answer, &wake),
                    &fetches,
                    |task, caller| {
                        view(
                            &task.dir,
                            &task.branch.0,
                            &task.branch.1,
                            &forks,
                            caller,
                            None,
                        )
                    },
                );
            });
        if let Err(error) = spawned {
            let why = format!("gh batch could not be started for {repo}: {error}");
            for branch in batch_branches {
                let was = asked.remove(&branch).and_then(Ask::into_asked);
                asked.insert(branch, Ask::Resting(answered(was, Err(why.clone()), rests)));
            }
        }
    }
    handled
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NudgeKind {
    Event,
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Nudge {
    at: Instant,
    kind: NudgeKind,
}

impl Nudge {
    const fn event(at: Instant) -> Self {
        Self {
            at,
            kind: NudgeKind::Event,
        }
    }

    const fn refresh(at: Instant) -> Self {
        Self {
            at,
            kind: NudgeKind::Refresh,
        }
    }

    fn merge(self, other: Self) -> Self {
        Self {
            at: self.at.min(other.at),
            kind: match (self.kind, other.kind) {
                (NudgeKind::Event, _) | (_, NudgeKind::Event) => NudgeKind::Event,
                (NudgeKind::Refresh, NudgeKind::Refresh) => NudgeKind::Refresh,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NudgeScope {
    Any,
    FinishedOnly,
}

fn record_nudge(nudged: &mut HashMap<Branch, Nudge>, branch: Branch, incoming: Nudge) {
    nudged
        .entry(branch)
        .and_modify(|existing| *existing = existing.merge(incoming))
        .or_insert(incoming);
}

fn scope_allows(scope: NudgeScope, asked: &HashMap<Branch, Ask>, branch: &Branch) -> bool {
    match scope {
        NudgeScope::Any => true,
        NudgeScope::FinishedOnly => asked
            .get(branch)
            .and_then(Ask::asked)
            .is_some_and(Asked::is_finished),
    }
}

struct Plan<'a> {
    streams: &'a Streams,
    nudged: &'a HashMap<Branch, Nudge>,
    rests: Rests,
    pace_client: &'a GitHubClient,
    active_background: usize,
}

impl<'a> Plan<'a> {
    fn of(
        streams: &'a Streams,
        nudged: &'a HashMap<Branch, Nudge>,
        rests: Rests,
        pace_client: &'a GitHubClient,
        asked: &HashMap<Branch, Ask>,
    ) -> Self {
        let active_background = asked
            .values()
            .filter_map(Ask::asked)
            .filter(|rested| !rested.is_finished())
            .filter(|rested| {
                !rested
                    .page()
                    .is_some_and(|page| streams.listening(page) && rested.told_by_events())
            })
            .count();
        Plan {
            streams,
            nudged,
            rests,
            pace_client,
            active_background,
        }
    }

    fn next(&self, branch: &Branch, ask: &Ask) -> Option<Instant> {
        let Ask::Resting(rested) = ask else {
            return None;
        };
        let listening = rested
            .page()
            .is_some_and(|page| self.streams.listening(page));
        let nudged = self.nudged.get(branch).map(|nudge| nudge.at);
        Some(next_paced(
            rested,
            listening,
            nudged,
            self.rests,
            self.pace_client,
            self.active_background,
        ))
    }
}

#[cfg(test)]
fn nudge_dir(
    nudged: &mut HashMap<Branch, Nudge>,
    on: &BTreeMap<Branch, Vec<Dir>>,
    dir: &Dir,
    at: Instant,
) {
    for (branch, dirs) in on {
        if dirs.iter().any(|candidate| candidate == dir) {
            record_nudge(nudged, branch.clone(), Nudge::refresh(at));
        }
    }
}

fn nudge_matching_dir(
    nudged: &mut HashMap<Branch, Nudge>,
    on: &BTreeMap<Branch, Vec<Dir>>,
    branches: &BTreeMap<Dir, said::Said>,
    asked: &HashMap<Branch, Ask>,
    dir: &Dir,
    at: Instant,
    scope: NudgeScope,
) -> bool {
    let Some(expected_branch) = branches.get(dir) else {
        return false;
    };
    let mut matched = false;
    for (branch, dirs) in on {
        if &branch.1 == expected_branch
            && dirs.iter().any(|candidate| candidate == dir)
            && scope_allows(scope, asked, branch)
        {
            record_nudge(nudged, branch.clone(), Nudge::refresh(at));
            matched = true;
        }
    }
    matched
}

fn nudge_after_update(
    nudged: &mut HashMap<Branch, Nudge>,
    due: &mut Vec<Branch>,
    on: &BTreeMap<Branch, Vec<Dir>>,
    asked: &HashMap<Branch, Ask>,
    dir: &Dir,
    at: Instant,
    scope: NudgeScope,
) -> bool {
    let mut matched = false;
    for (branch, dirs) in on {
        if dirs.iter().any(|candidate| candidate == dir) && scope_allows(scope, asked, branch) {
            record_nudge(nudged, branch.clone(), Nudge::refresh(at));
            if matches!(asked.get(branch), Some(Ask::Resting(_))) && !due.contains(branch) {
                due.push(branch.clone());
            }
            matched = true;
        }
    }
    matched
}

fn nudge(
    nudged: &mut HashMap<Branch, Nudge>,
    on: &BTreeMap<Branch, Vec<Dir>>,
    asked: &HashMap<Branch, Ask>,
    page: &PullPage,
    at: Instant,
) {
    let of_page = |branch: &&Branch| {
        let asked = asked.get(*branch).and_then(Ask::asked);
        asked
            .and_then(Asked::page)
            .is_some_and(|asked| asked.url() == page.url())
    };
    for branch in on.keys().filter(of_page) {
        record_nudge(nudged, branch.clone(), Nudge::event(at));
    }
}

fn streamed(
    on: &BTreeMap<Branch, Vec<Dir>>,
    asked: &HashMap<Branch, Ask>,
    extra_watched: &[PullPage],
    flow_watched: &[(PullPage, bool)],
) -> Vec<Wanted> {
    let found = |branch| {
        asked
            .get(branch)
            .and_then(Ask::asked)
            .and_then(Asked::found)
    };
    let mut wanted: Vec<Wanted> = on
        .keys()
        .filter_map(found)
        .filter(PullRequest::is_open)
        .map(|found| Wanted {
            priority: if found.is_pending() {
                Priority::PendingChecks
            } else {
                Priority::Watched
            },
            page: found.page,
        })
        .collect();
    for (page, active) in flow_watched {
        let priority = if *active {
            Priority::Landing
        } else {
            Priority::FlowWaiting
        };
        if let Some(existing) = wanted.iter_mut().find(|item| item.page.url() == page.url()) {
            if priority > existing.priority {
                existing.priority = priority;
            }
        } else {
            wanted.push(Wanted {
                priority,
                page: page.clone(),
            });
        }
    }
    for page in extra_watched {
        if !wanted.iter().any(|item| item.page.url() == page.url()) {
            wanted.push(Wanted {
                priority: Priority::Watched,
                page: page.clone(),
            });
        }
    }
    wanted
}

fn ask_issues(
    issues: &mut HashMap<Branch, IssueAsk>,
    on: &BTreeMap<Branch, Vec<Dir>>,
    (answer, wake): (&mpsc::Sender<Answered>, &SyncSender<()>),
    rests: Rests,
) {
    let asking = issues.values().filter(|ask| ask.asking).count();
    let wanted = |(branch, ask): &(&Branch, &IssueAsk)| {
        !ask.asking && ask.wanted.is_some() && on.contains_key(*branch)
    };
    let wanted: Vec<Branch> = issues
        .iter()
        .filter(wanted)
        .map(|(branch, _)| branch.clone())
        .take(ASKS_AT_ONCE.saturating_sub(asking))
        .collect();
    for branch in wanted {
        let ask = issues
            .get_mut(&branch)
            .expect("an issue wanted is one luned holds");
        let closes = ask
            .wanted
            .take()
            .expect("an issue wanted says what its pull request closes");
        let dir = on[&branch][0].clone();
        let (was, of) = (ask.heard.clone(), branch.clone());
        let (answer, wake) = (answer.clone(), wake.clone());
        let asks = thread::Builder::new()
            .name("gh issue".to_owned())
            .spawn(move || {
                let heard = panics::contained(|| issued(&dir, of.1.as_str(), &closes, was, rests))
                    .unwrap_or_else(|Panicked| {
                        let why = format!("gh's ask about the issue of {} panicked", of.1);
                        IssueHeard::ConfigError(why)
                    });
                if answer.send(Answered::Issue { branch: of, heard }).is_ok() {
                    let _ = wake.try_send(());
                }
            });
        match asks {
            Ok(_) => ask.asking = true,
            Err(error) => {
                let why = format!(
                    "gh could not be asked about the issue of {}: {error}",
                    branch.1
                );
                ask.heard = IssueHeard::ConfigError(why);
            }
        }
    }
}

const LOCATION_DUE_TTL: Duration = LOCAL_REPO_CACHE_TTL;

const _: () = assert!(!LOCATION_DUE_TTL.is_zero());

struct Locations {
    rests: Rests,
    seen: BTreeMap<Dir, said::Said>,
    on: BTreeMap<Branch, Vec<Dir>>,
    checked_while_due: HashMap<Branch, Instant>,
    failed: BTreeMap<Dir, u32>,
    retry_at: Option<Instant>,
}

impl Locations {
    fn new(rests: Rests) -> Self {
        Self {
            rests,
            seen: BTreeMap::new(),
            on: BTreeMap::new(),
            checked_while_due: HashMap::new(),
            failed: BTreeMap::new(),
            retry_at: None,
        }
    }

    fn polls(
        &mut self,
        branches: BTreeMap<Dir, said::Said>,
        asked: &HashMap<Branch, Ask>,
        now: Instant,
        next: impl Fn(&Branch, &Ask) -> Option<Instant>,
        common: impl FnMut(&Dir) -> git::Common,
    ) -> Vec<Branch> {
        let due_at: HashMap<_, _> = asked
            .iter()
            .filter_map(|(branch, ask)| {
                let at = next(branch, ask)?;
                (at <= now).then_some((branch, at))
            })
            .collect();
        let due = |branch: &Branch| !asked.contains_key(branch) || due_at.contains_key(branch);
        self.update(branches, due, now, common);
        let mut polls: Vec<_> = self
            .on
            .keys()
            .filter(|branch| due(branch))
            .cloned()
            .collect();
        polls.sort_by_key(|branch| due_at.get(branch));
        polls
    }

    fn update(
        &mut self,
        branches: BTreeMap<Dir, said::Said>,
        due: impl Fn(&Branch) -> bool,
        now: Instant,
        mut common: impl FnMut(&Dir) -> git::Common,
    ) {
        assert!(branches.len() <= core::FOLLOW_DIRS_MAX);
        assert!(self.checked_while_due.len() <= self.on.len());
        debug_assert!(
            self.checked_while_due
                .keys()
                .all(|branch| self.on.contains_key(branch))
        );
        self.checked_while_due.retain(|branch, &mut at| {
            due(branch) && now.saturating_duration_since(at) < LOCATION_DUE_TTL
        });
        let needs_refresh =
            |branch: &Branch| due(branch) && !self.checked_while_due.contains_key(branch);
        let groups = self.on.len();
        self.on.retain(|branch, _| !needs_refresh(branch));
        if self.on.len() == groups
            && branches == self.seen
            && self.retry_at.is_none_or(|at| now < at)
        {
            return;
        }

        let cached: HashMap<_, _> = self
            .on
            .iter()
            .flat_map(|(branch, dirs)| dirs.iter().map(move |dir| (dir, branch)))
            .collect();
        let mut on: BTreeMap<Branch, Vec<Dir>> = BTreeMap::new();
        let mut failed: BTreeMap<Dir, u32> = BTreeMap::new();
        for (dir, name) in &branches {
            let branch = match cached.get(dir) {
                Some(&branch) if &branch.1 == name => branch.clone(),
                _ => match common(dir) {
                    git::Common::Of(repository) => {
                        let branch = (repository, name.clone());
                        if due(&branch) {
                            self.checked_while_due.entry(branch.clone()).or_insert(now);
                        }
                        branch
                    }
                    git::Common::NoRepository
                    | git::Common::BareUnread(_)
                    | git::Common::Gone
                    | git::Common::Unsaid(_) => {
                        let before = self.failed.get(dir).copied().unwrap_or(0);
                        failed.insert(dir.clone(), before.saturating_add(1));
                        continue;
                    }
                },
            };
            on.entry(branch).or_default().push(dir.clone());
        }
        self.checked_while_due
            .retain(|branch, _| on.contains_key(branch));
        let fewest = failed.values().min();
        self.retry_at = fewest.map(|&failed| Instant::now() + self.rests.after_failures(failed));
        self.failed = failed;
        self.on = on;
        self.seen = branches;
        assert!(self.on.len() <= self.seen.len());
        assert!(self.checked_while_due.len() <= self.on.len());
        debug_assert!(
            self.checked_while_due
                .keys()
                .all(|branch| self.on.contains_key(branch))
        );
    }
}

fn pulls_named(
    on: &BTreeMap<Branch, Vec<Dir>>,
    asked: &HashMap<Branch, Ask>,
) -> BTreeMap<Dir, PullNamed> {
    let mut named = BTreeMap::new();
    for (branch, dirs) in on {
        let asked = asked.get(branch).and_then(Ask::asked);
        if let Some(pull) = asked.and_then(Asked::named) {
            named.extend(dirs.iter().map(|dir| (dir.clone(), pull.clone())));
        }
    }
    named
}

fn tell(
    core: &SyncSender<core::Command>,
    on: &BTreeMap<Branch, Vec<Dir>>,
    asked: &HashMap<Branch, Ask>,
    issues: &HashMap<Branch, IssueAsk>,
) -> bool {
    let mut found = BTreeMap::new();
    for (branch, dirs) in on {
        let pull_request = asked
            .get(branch)
            .and_then(Ask::asked)
            .and_then(Asked::found);
        let issue = issues.get(branch).and_then(|ask| ask.heard.issue());
        let Some(of) = Found::of(branch.1.clone().into(), pull_request, issue) else {
            continue;
        };
        found.extend(dirs.iter().map(|dir| (dir.clone(), of.clone())));
    }
    core.send(core::Command::OnGitHub(found)).is_ok()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::fs;
    use std::panic;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use lune_domain::flows::GitOid;
    use lune_domain::projects::Dir;
    use lune_protocol::github::{
        Checks, GitHubOwner, Mergeability, PullNumber, PullPage, PullRequest, State, Verdict,
    };
    use lune_protocol::said;

    use lune_protocol::github::{GitHubIssuePage, Issue, IssueKind, IssuePage, IssueState};
    use lune_protocol::linear::LinearIssuePage;

    use super::{
        ASKS_AT_ONCE, Answer, Answered, Asked, BRANCH_NAME_BYTES_MAX, BatchBranchTask,
        BatchOutcome, CLOSES_MAX, CacheLookup, Closes, ConfigStamp, Forks, GitHubClient,
        GitHubHeard, GitHubKept, HEAD_SETTLES, Heads, IssueAsking, IssueHeard, IssueStep, Known,
        Lineage, LocalRepositoryCache, Locations, Others, PullRequestAt, Pulled, RepositoryName,
        Rests, Said, SelectorError, ViewSelector, ViewedRepository, answered, cached_find_with,
        checks_changed, client, closes_of, closes_wanted, execute_follow_batch, fork_of,
        git_common_dir_fast, head_said, issue_step, issue_viewed, issued_local,
        moved_past_tracking, next_of, parse, pull_changes, remember_issue, resolve_batch_pull_with,
        shown, standing, stored_issue, suites_may_pend, unpoisoned, with_unfinished_suites,
    };
    use crate::checks;
    use crate::fetches;
    use crate::git::{self, OsDir};
    use crate::journal::Kind;

    #[test]
    fn view_selector_validates_bare_qualified_and_pull_selectors() {
        let said = |name: &str| lune_protocol::said::Said::new(name.to_owned()).unwrap();
        let owner = GitHubOwner::parse("me").unwrap();
        for ambiguous in [
            "123",
            "#42",
            "#+42",
            "#-1",
            "+7",
            "-1",
            "0",
            "https://github.com/o/r/pull/1",
            "a:b",
            "feat\nmain",
        ] {
            let branch = said(ambiguous);
            assert_eq!(
                ViewSelector::bare(&branch),
                Err(SelectorError::Ambiguous),
                "{ambiguous:?}"
            );
        }
        let oversized = said(&"a".repeat(BRANCH_NAME_BYTES_MAX + 1));
        assert_eq!(
            ViewSelector::bare(&oversized),
            Err(SelectorError::TooLong {
                len: BRANCH_NAME_BYTES_MAX + 1
            })
        );
        assert_eq!(
            ViewSelector::qualified(&owner, &oversized),
            Err(SelectorError::TooLong {
                len: BRANCH_NAME_BYTES_MAX + 1
            })
        );
        for clear in [
            "feat",
            "issue-1067",
            "123-fix",
            "fix/123",
            "#feat",
            "#",
            "+",
            "-",
            "#+",
            "#-",
        ] {
            let branch = said(clear);
            assert_eq!(
                ViewSelector::bare(&branch).map(|selector| selector.as_arg()),
                Ok(clear.to_owned()),
                "{clear:?}"
            );
        }
        for valid_qualified in ["feat", "123", "#42", "fix/123"] {
            let branch = said(valid_qualified);
            assert_eq!(
                ViewSelector::qualified(&owner, &branch).map(|selector| selector.as_arg()),
                Ok(format!("me:{valid_qualified}")),
                "{valid_qualified:?}"
            );
        }
        for invalid_qualified in ["a:b", "feat\nmain", "//github.com/o/r/pull/1"] {
            let branch = said(invalid_qualified);
            assert_eq!(
                ViewSelector::qualified(&owner, &branch),
                Err(SelectorError::Ambiguous),
                "{invalid_qualified:?}"
            );
        }
        assert_eq!(
            ViewSelector::Pull(PullNumber::of(42).unwrap()).as_arg(),
            "42"
        );
    }

    #[test]
    fn repository_name_rejects_empty_or_invalid_parts() {
        assert!(RepositoryName::parse("github.com", "owner", "repo").is_ok());
        assert!(RepositoryName::parse("", "owner", "repo").is_err());
        assert!(RepositoryName::parse("github.com/x", "owner", "repo").is_err());
        assert!(RepositoryName::parse("github .com", "owner", "repo").is_err());
        assert!(RepositoryName::parse("github.com", "", "repo").is_err());
        assert!(RepositoryName::parse("github.com", "owner", "").is_err());
        assert!(RepositoryName::parse("github.com", "bad/owner", "repo").is_err());
        assert!(PullPage::parse("https://bad host/owner/repo/pull/1").is_err());
        assert!(PullPage::parse("https://bad\thost/owner/repo/pull/1").is_err());
        let page = PullPage::parse("https://github.com/owner/repo/pull/1").unwrap();
        assert_eq!(
            RepositoryName::of_page(&page),
            RepositoryName::parse("github.com", "owner", "repo").unwrap()
        );
    }

    #[test]
    fn rests_refuse_pending_longer_than_settled() {
        let secs = Duration::from_secs;
        assert!(Rests::try_new(secs(15), secs(120), secs(600)).is_some());
        assert!(Rests::try_new(secs(15), secs(15), secs(15)).is_some());
        assert_eq!(Rests::try_new(secs(16), secs(15), secs(600)), None);
        assert_eq!(
            Rests::try_new(Duration::from_millis(1001), secs(1), secs(600)),
            None
        );
        assert_eq!(Rests::try_new(secs(15), secs(120), secs(119)), None);
        assert_eq!(
            Rests::try_new(secs(15), secs(1), Duration::from_millis(999)),
            None
        );
    }

    #[test]
    fn a_lineage_whose_ask_panicked_halfway_is_known_no_more() {
        let lineage = Mutex::new(None);
        let torn = panic::catch_unwind(|| {
            let mut known = unpoisoned(&lineage);
            *known = Some(Lineage {
                remotes: "origin".to_owned(),
                viewed: ViewedRepository {
                    own: RepositoryName::parse("github.com", "o", "r").unwrap(),
                    default_branch: "main".to_owned(),
                    fork: None,
                },
            });
            panic!("gh's answer about the fork does not read");
        });
        assert!(torn.is_err(), "the ask panicked");
        assert!(lineage.is_poisoned(), "and left its lineage poisoned");
        assert!(
            unpoisoned(&lineage).is_none(),
            "what it left is not read as known"
        );
        assert!(!lineage.is_poisoned(), "and the next ask finds it whole");
    }

    fn pull(repository: &str, number: u32, state: State) -> PullRequest {
        let page = PullPage::parse(&format!("https://github.com/{repository}/pull/{number}"));
        PullRequest {
            page: page.unwrap(),
            state,
            stale: false,
        }
    }

    fn open_state(checks: Option<Checks>, mergeability: Option<Mergeability>) -> State {
        State::Open {
            draft: false,
            checks,
            mergeability,
        }
    }

    fn pulled(pull_request: PullRequest) -> Pulled {
        Pulled {
            pull_request,
            base_name: "main".to_owned(),
            head_name: "fix".to_owned(),
            head: GitOid::parse("abcabcabcabcabcabcabcabcabcabcabcabcabca").unwrap(),
            author: None,
            head_repository: None,
            mergeable: lune_domain::flows::Mergeable::Unknown,
            merge_state: lune_domain::flows::MergeStateStatus::Unknown,
            closes: Closes::default(),
            statuses_pending: false,
            title: None,
            posts: Vec::new(),
        }
    }

    #[test]
    fn what_gh_failed_to_say_again_stands_as_stale() {
        let rests = Rests::try_new(
            Duration::from_secs(1),
            Duration::from_hours(1),
            Duration::from_hours(1),
        )
        .unwrap();
        let pending = Some(Checks {
            pending: 1,
            failed: 0,
            passed: 0,
        });
        let parent_s = pull("upstream/repo", 5, open_state(pending, None));
        let at = Instant::now();
        let was = |found: &PullRequest| Asked {
            answered_at: at,
            rest: rests.pending(),
            said: Some(Said {
                at,
                found: Some(PullRequestAt::of(pulled(found.clone()))),
                statuses_pending: false,
                head_moved_at: None,
                settling: false,
            }),
            failed: 1,
            trouble: None,
        };
        let partly = |own| {
            Ok(Answer::Partly {
                own,
                why: "the parent did not say".to_owned(),
            })
        };
        let said = |asked: &Asked| asked.said.as_ref().map(|said| said.at);

        let asked = answered(Some(was(&parent_s)), partly(None), rests);
        let stale = PullRequest {
            stale: true,
            ..parent_s.clone()
        };
        assert_eq!(
            (asked.found(), said(&asked), asked.failed),
            (Some(stale), Some(at), 2)
        );
        assert_eq!(asked.trouble.as_deref(), Some("the parent did not say"));

        let closed = pull("owner/repo", 4, State::Closed);
        let fork_s = pull("owner/repo", 4, open_state(pending, None));
        let asked = answered(
            Some(was(&fork_s)),
            partly(Some(pulled(closed.clone()))),
            rests,
        );
        assert_eq!((asked.found(), asked.failed), (Some(closed), 0));
        assert!(said(&asked).is_some_and(|now| now > at));
        assert_eq!(asked.rest, rests.finished());

        let asked = answered(Some(was(&fork_s)), Ok(Answer::Moved), rests);
        let stale = PullRequest {
            stale: true,
            ..fork_s
        };
        assert_eq!(
            (asked.found(), asked.trouble, asked.failed),
            (Some(stale), None, 1)
        );
    }

    #[test]
    fn a_folder_off_its_branch_is_asked_again_after_the_short_rest() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let first = answered(None, Ok(Answer::Moved), rests);
        assert_eq!((first.found(), first.failed), (None, 0));
        assert_eq!(first.rest, rests.pending());

        let open = pull("owner/repo", 7, open_state(None, None));
        let heard = answered(None, Ok(Answer::Stayed(Some(pulled(open.clone())))), rests);
        assert_eq!(heard.rest, rests.settled());
        let moved = answered(Some(heard), Ok(Answer::Moved), rests);
        assert_eq!((moved.found(), moved.rest), (Some(open), rests.pending()));
    }

    #[test]
    fn an_ask_that_fails_is_made_again_soon_and_then_ever_less_often() {
        let secs = Duration::from_secs;
        let rests = Rests::try_new(secs(15), secs(120), secs(600)).unwrap();
        let failed = || Err("git did not answer".to_owned());
        let stayed = || Ok(Answer::Stayed(None));
        let mut asked = answered(None, stayed(), rests);
        assert_eq!(asked.rest, rests.settled());
        for rest in [15, 30, 60, 120, 120] {
            asked = answered(Some(asked), failed(), rests);
            assert_eq!(asked.rest, secs(rest));
        }
        let heard = answered(Some(asked), stayed(), rests);
        assert_eq!((heard.failed, heard.rest), (0, rests.settled()));
        assert_eq!(answered(None, failed(), rests).rest, rests.pending());
        assert_eq!(rests.after_failures(u32::MAX), rests.settled());
    }

    #[test]
    fn checks_that_stay_pending_are_asked_about_less_and_less_often() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let checks = |pending, passed| {
            Some(Checks {
                pending,
                failed: 0,
                passed,
            })
        };
        let stayed = |checks| {
            let pull_request = pull("owner/repo", 7, open_state(checks, None));
            Ok(Answer::Stayed(Some(pulled(pull_request))))
        };
        let failed = || Err("gh failed".to_owned());
        let mut asked = answered(None, stayed(checks(2, 0)), rests);
        let mut rested = vec![asked.rest];
        let said = [
            stayed(checks(2, 0)),
            failed(),
            stayed(checks(2, 0)),
            stayed(checks(2, 0)),
            stayed(checks(1, 1)),
            failed(),
            stayed(checks(0, 2)),
            stayed(checks(0, 2)),
        ];
        for said in said {
            asked = answered(Some(asked), said, rests);
            rested.push(asked.rest);
        }
        let secs = Duration::from_secs;
        let rests = [15, 30, 60, 120, 120, 15, 30, 15, 120].map(secs);
        assert_eq!(rested, rests);
    }

    #[test]
    fn a_new_head_or_a_turned_verdict_is_asked_about_soon_before_events_are_trusted() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let checks = |pending, passed| {
            Some(Checks {
                pending,
                failed: 0,
                passed,
            })
        };
        let of = |number, head: &str, checks| {
            let known = Some(Mergeability::Mergeable);
            let pull_request = pull("owner/repo", number, open_state(checks, known));
            let head = GitOid::parse(&head.repeat(40)).unwrap();
            Ok(Answer::Stayed(Some(Pulled {
                head,
                ..pulled(pull_request)
            })))
        };
        let at = |head: &str, checks| of(7, head, checks);
        let after =
            |asked: &Asked| next_of(asked, true, None, rests).duration_since(asked.answered_at);

        let first = answered(None, at("a", checks(0, 1)), rests);
        assert_eq!(after(&first), rests.streamed());
        let moved = answered(Some(first), at("b", checks(0, 1)), rests);
        assert_eq!(
            after(&moved),
            rests.pending(),
            "GitHub may not have made a just-pushed head's suites yet"
        );
        let mut still = answered(Some(moved), at("b", checks(0, 1)), rests);
        assert_eq!(after(&still), rests.pending());
        let said = still.said.as_mut().unwrap();
        said.head_moved_at = said.head_moved_at.unwrap().checked_sub(HEAD_SETTLES);
        let settled = answered(Some(still), at("b", checks(0, 1)), rests);
        assert_eq!(after(&settled), rests.streamed());

        let pending = answered(Some(settled), at("b", checks(1, 1)), rests);
        assert_eq!(after(&pending), rests.pending());
        let passed = answered(Some(pending), at("b", checks(0, 2)), rests);
        assert_eq!(
            after(&passed),
            rests.pending(),
            "a verdict that just turned stands only once a second ask says it again"
        );
        let stayed = answered(Some(passed), at("b", checks(0, 2)), rests);
        assert_eq!(after(&stayed), rests.streamed());

        let none = answered(Some(stayed), Ok(Answer::Stayed(None)), rests);
        let opened = answered(Some(none), at("b", checks(0, 2)), rests);
        assert_eq!(
            after(&opened),
            rests.pending(),
            "GitHub may not have made a just-opened pull request's suites yet"
        );
        let mut opened = answered(Some(opened), at("b", checks(0, 2)), rests);
        let said = opened.said.as_mut().unwrap();
        said.head_moved_at = said.head_moved_at.unwrap().checked_sub(HEAD_SETTLES);
        let settled = answered(Some(opened), at("b", checks(0, 2)), rests);
        assert_eq!(after(&settled), rests.streamed());
        let another = answered(Some(settled), of(8, "b", checks(0, 2)), rests);
        assert_eq!(
            after(&another),
            rests.pending(),
            "a pull request opened in place of another is as new"
        );
    }

    #[test]
    fn a_suite_github_has_not_run_yet_keeps_a_passing_rollup_pending() {
        let viewed = serde_json::json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/lorenzolfm/lune/pull/1136",
            "baseRefName": "main",
            "headRefName": "issue-1133",
            "headRefOid": "ba0d2b39d218e33b0a99f7db2a2820d90c4c032e",
            "mergeable": "MERGEABLE",
            "statusCheckRollup": [{
                "__typename": "CheckRun",
                "name": "title",
                "workflowName": "title",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "startedAt": "2026-12-12T12:44:43Z",
                "completedAt": "2026-12-12T12:44:46Z"
            }]
        });
        let rolled = parse(viewed.to_string().as_bytes()).unwrap();
        assert_eq!(rolled.pull_request.verdict(), Some(Verdict::Passing));
        assert!(suites_may_pend(&rolled));
        let rolled = with_unfinished_suites(rolled, 1);
        assert_eq!(rolled.pull_request.verdict(), Some(Verdict::Pending));
        assert!(!suites_may_pend(&rolled), "a pending rollup asks no more");

        let merged = pull("owner/repo", 7, State::Merged);
        assert!(!suites_may_pend(&pulled(merged)));
        let unread = pull("owner/repo", 7, open_state(None, None));
        assert!(
            !suites_may_pend(&pulled(unread)),
            "an unread rollup stands as it is"
        );
    }

    #[test]
    fn a_settled_pull_request_is_polled_seldom_while_its_stream_listens() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let checks = |pending, failed, passed| {
            Some(Checks {
                pending,
                failed,
                passed,
            })
        };
        let stayed = |checks, mergeability, statuses_pending| {
            let pull_request = pull("owner/repo", 7, open_state(checks, mergeability));
            let pulled = Pulled {
                statuses_pending,
                ..pulled(pull_request)
            };
            Ok(Answer::Stayed(Some(pulled)))
        };
        let known = Some(Mergeability::Mergeable);
        let after = |asked: &Asked, listening, nudged| {
            next_of(asked, listening, nudged, rests).duration_since(asked.answered_at)
        };

        let passed = answered(None, stayed(checks(0, 0, 1), known, false), rests);
        assert_eq!(after(&passed, false, None), rests.settled());
        assert_eq!(after(&passed, true, None), rests.streamed());
        let nudged = passed.answered_at + Duration::from_secs(1);
        assert_eq!(after(&passed, true, Some(nudged)), Duration::from_secs(1));
        assert_eq!(after(&passed, false, Some(nudged)), Duration::from_secs(1));

        let failing = answered(None, stayed(checks(1, 1, 0), known, false), rests);
        assert_eq!(after(&failing, true, None), rests.streamed());

        let running = answered(None, stayed(checks(1, 0, 1), known, false), rests);
        assert_eq!(
            after(&running, true, None),
            rests.pending(),
            "a check that runs ends with no event until its whole suite does"
        );
        let statuses = answered(None, stayed(checks(1, 1, 0), known, true), rests);
        assert_eq!(
            after(&statuses, true, None),
            rests.settled(),
            "no event tells of a commit status"
        );
        let unchecked = answered(None, stayed(checks(0, 0, 0), known, false), rests);
        assert_eq!(
            after(&unchecked, true, None),
            rests.settled(),
            "no event tells when a pushed head's checks start"
        );
        let unrolled = answered(None, stayed(None, known, false), rests);
        assert_eq!(after(&unrolled, true, None), rests.settled());
        let unknown = Some(Mergeability::Unknown);
        let unknown = answered(None, stayed(checks(0, 0, 1), unknown, false), rests);
        assert_eq!(
            after(&unknown, true, None),
            rests.pending(),
            "no event tells when GitHub knows whether it merges"
        );
        let failed = answered(Some(passed), Err("gh failed".to_owned()), rests);
        assert_eq!(
            after(&failed, true, None),
            failed.rest,
            "what gh failed to say is asked again as before"
        );
    }

    #[test]
    fn a_change_in_the_checks_says_how_long_gh_took_to_see_it() {
        let checks = |pending, failed, passed| {
            Some(Checks {
                pending,
                failed,
                passed,
            })
        };
        let open = |checks| pull("owner/repo", 7, open_state(checks, None));
        let at = Instant::now();
        let said = |found: Option<PullRequest>| Said {
            at: at.checked_sub(Duration::from_secs(62)).unwrap(),
            found: found.map(|found| PullRequestAt::of(pulled(found))),
            statuses_pending: false,
            head_moved_at: None,
            settling: false,
        };
        let changed = |was: &PullRequest, now: &PullRequest, failed| {
            checks_changed(&said(Some(was.clone())), Some(now), failed, at)
        };
        let of = "the checks of https://github.com/owner/repo/pull/7 went from";
        assert_eq!(
            changed(&open(checks(1, 0, 2)), &open(checks(0, 0, 3)), 0),
            Some(format!(
                "{of} pending to passing, 62s after gh last said them"
            ))
        );
        assert_eq!(
            changed(&open(checks(0, 0, 0)), &open(checks(0, 1, 0)), 3),
            Some(format!(
                "{of} no checks to failing, 62s after gh last said them, failing 3 times in between"
            ))
        );
        assert_eq!(
            changed(&open(checks(2, 0, 1)), &open(checks(1, 0, 2)), 0),
            None
        );
        let other = pull("owner/repo", 8, open_state(checks(0, 0, 3), None));
        assert_eq!(changed(&open(checks(1, 0, 0)), &other, 0), None);
        assert_eq!(checks_changed(&said(None), Some(&other), 0, at), None);
        let merged = pull("owner/repo", 7, State::Merged);
        let closed = pull("owner/repo", 7, State::Closed);
        assert_eq!(changed(&open(checks(0, 0, 3)), &merged, 0), None);
        assert_eq!(changed(&open(checks(0, 1, 0)), &closed, 0), None);
        assert_eq!(changed(&closed, &open(checks(0, 0, 3)), 0), None);
    }

    #[test]
    fn a_pull_request_s_changes_are_told_as_they_happen_and_not_at_first_sight() {
        let checks = |pending, failed, passed| {
            Some(Checks {
                pending,
                failed,
                passed,
            })
        };
        let open = |number, checks| pull("owner/repo", number, open_state(checks, None));
        let kinds = |was: Option<Known>, now: Option<Known>| {
            pull_changes(was.as_ref(), now.as_ref())
                .into_iter()
                .map(|change| change.kind)
                .collect::<Vec<Kind>>()
        };
        let seen = |pull: PullRequest| {
            Some(Known::Pull {
                pull,
                posts: Vec::new(),
            })
        };
        let none = Some(Known::NoPull);

        assert_eq!(kinds(None, seen(open(7, None))), []);
        assert_eq!(kinds(none.clone(), seen(open(7, None))), [Kind::PrOpened]);
        assert_eq!(kinds(seen(open(7, None)), seen(open(7, None))), []);
        assert_eq!(kinds(seen(open(7, None)), None), []);
        assert_eq!(kinds(seen(open(7, None)), none.clone()), []);
        assert_eq!(
            kinds(seen(open(7, None)), seen(open(8, None))),
            [Kind::PrOpened]
        );
        let merged = pull("owner/repo", 7, State::Merged);
        let closed = pull("owner/repo", 7, State::Closed);
        assert_eq!(kinds(none.clone(), seen(merged.clone())), []);
        assert_eq!(
            kinds(seen(open(7, None)), seen(merged.clone())),
            [Kind::PrMerged]
        );
        assert_eq!(
            kinds(seen(open(7, None)), seen(closed.clone())),
            [Kind::PrClosed]
        );
        assert_eq!(kinds(seen(merged.clone()), seen(merged)), []);
        assert_eq!(kinds(seen(closed), seen(open(7, None))), [Kind::PrOpened]);

        let pending = open(7, checks(2, 0, 1));
        let failing = open(7, checks(1, 1, 1));
        let passing = open(7, checks(0, 0, 3));
        assert_eq!(
            kinds(seen(pending.clone()), seen(failing.clone())),
            [Kind::ChecksFailing]
        );
        assert_eq!(kinds(seen(failing.clone()), seen(failing.clone())), []);
        assert_eq!(kinds(seen(failing.clone()), seen(pending.clone())), []);
        assert_eq!(
            kinds(seen(pending.clone()), seen(passing.clone())),
            [Kind::ChecksPassing]
        );
        assert_eq!(
            kinds(seen(failing), seen(passing.clone())),
            [Kind::ChecksPassing]
        );
        assert_eq!(kinds(none, seen(passing)), [Kind::PrOpened]);
    }

    #[test]
    fn a_parent_that_does_not_say_leaves_its_own_and_takes_news_of_the_fork_s() {
        let open = open_state(None, None);
        let fork_s = |state| pull("owner/repo", 5, state);
        let parent_s = || pull("upstream/repo", 5, open);
        let closed = || fork_s(State::Closed);
        assert_eq!(standing(Some(fork_s(open)), Some(closed())), Some(closed()));
        assert_eq!(standing(Some(parent_s()), None), Some(parent_s()));
        assert_eq!(standing(Some(parent_s()), Some(closed())), Some(parent_s()));
        assert_eq!(standing(None, Some(closed())), Some(closed()));
        assert_eq!(standing(None, None), None);
    }

    #[test]
    fn a_fork_s_parent_reads_as_gh_writes_it_on_the_fork_s_host() {
        let parent = r#"{"id":"R","name":"cdk","owner":{"id":"O","login":"cashubtc"}}"#;
        let default = r#""defaultBranchRef":{"name":"trunk"}"#;
        let forked = |url: &str| format!(r#"{{{default},"parent":{parent},"url":"{url}"}}"#);
        let read = |said: &str| fork_of(said.as_bytes());
        let parent_of =
            |said: &str| read(said).map(|fork| fork.map(|fork| fork.parent.to_string()));
        let on = |host: &str| Ok(Some(format!("{host}/cashubtc/cdk")));
        assert_eq!(
            parent_of(&forked("https://github.com/lorenzolfm/cdk")),
            on("github.com")
        );
        assert_eq!(
            parent_of(&forked("https://git.example.com/lorenzolfm/cdk")),
            on("git.example.com")
        );
        let default_branch =
            super::repository_of(forked("https://github.com/lorenzolfm/cdk").as_bytes())
                .map(|viewed| viewed.default_branch);
        assert_eq!(default_branch, Ok("trunk".to_owned()));
        let none =
            format!(r#"{{{default},"parent":null,"url":"https://github.com/lorenzolfm/lune"}}"#);
        assert_eq!(read(&none), Ok(None));
        let unnamed = |name: &str, login: &str| {
            let parent = format!(r#"{{"name":"{name}","owner":{{"login":"{login}"}}}}"#);
            format!(r#"{{{default},"parent":{parent},"url":"https://github.com/lorenzolfm/cdk"}}"#)
        };
        let unread = [
            forked("nowhere"),
            forked("no/where/at"),
            forked("https:///lorenzolfm/cdk"),
            unnamed("", "cashubtc"),
            unnamed("cdk", ""),
            unnamed("cdk", "cashu/btc"),
            format!(r#"{{"parent":{parent},"url":"https://github.com/lorenzolfm/cdk"}}"#),
            String::new(),
        ];
        for unread in unread {
            assert!(read(&unread).is_err(), "{unread:?}");
        }
    }

    #[test]
    fn default_branch_rejects_empty_and_control_names() {
        let json = |name: &str| {
            format!(
                r#"{{"defaultBranchRef":{{"name":{name:?}}},"parent":null,"url":"https://github.com/o/r"}}"#
            )
        };
        let repo = Dir::parse("/repo").unwrap();
        assert_eq!(
            super::parse_default_branch(&repo, json("main").as_bytes()),
            Ok("main".to_owned())
        );
        assert_eq!(
            super::parse_default_branch(&repo, json("refs/main").as_bytes()),
            Ok("refs/main".to_owned())
        );
        for bad in ["", "main\n", "main\0"] {
            assert!(
                super::parse_default_branch(&repo, json(bad).as_bytes()).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_pull_request_names_every_folder_on_its_branch() {
        let viewed = |state: &str, title: &str| {
            let said = format!(
                r#"{{"isDraft":false,"state":"{state}","baseRefName":"main","headRefName":"fix",
                "headRefOid":"abcabcabcabcabcabcabcabcabcabcabcabcabca","author":null,
                "headRepository":null,"headRepositoryOwner":null{title},
                "url":"https://github.com/o/r/pull/7"}}"#
            );
            parse(said.as_bytes()).unwrap()
        };
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let common = OsDir::parse("/r/.bare").unwrap();
        let branch = (common, said::Said::new("fix".to_owned()).unwrap());
        let dirs = ["/r/one", "/r/two"].map(|dir| Dir::parse(dir).unwrap());
        let on = BTreeMap::from([(branch.clone(), dirs.to_vec())]);
        let named = |pulled: Option<Pulled>| {
            let asked = answered(None, Ok(Answer::Stayed(pulled)), rests);
            super::pulls_named(
                &on,
                &std::collections::HashMap::from([(branch.clone(), super::Ask::Resting(asked))]),
            )
        };

        let open = named(Some(viewed("OPEN", r#","title":" Lead with\nthe work ""#)));
        assert_eq!(open.keys().cloned().collect::<Vec<_>>(), dirs);
        for pull in open.values() {
            assert_eq!(pull.title.title().as_str(), "Lead with the work");
            assert!(pull.open);
        }
        let merged = named(Some(viewed("MERGED", r#","title":"Lead with the work""#)));
        assert!(merged.values().all(|pull| !pull.open));
        assert_eq!(merged.len(), dirs.len());

        for unnamed in [
            named(Some(viewed("OPEN", ""))),
            named(Some(viewed("OPEN", r#","title":" ""#))),
            named(None),
            super::pulls_named(&on, &std::collections::HashMap::new()),
        ] {
            assert_eq!(unnamed, BTreeMap::new());
        }
    }

    #[test]
    fn a_pull_request_says_whose_head_it_is() {
        let viewed = |author: &str, repository: &str, owner: &str| {
            let said = format!(
                r#"{{"isDraft":false,"state":"MERGED","baseRefName":"main","headRefName":"fix",
                "headRefOid":"abcabcabcabcabcabcabcabcabcabcabcabcabca","author":{author},"headRepository":{repository},
                "headRepositoryOwner":{owner},"url":"https://git.example.com/up/repo/pull/1"}}"#
            );
            parse(said.as_bytes()).unwrap()
        };
        let me = r#"{"id":"U","is_bot":false,"login":"me","name":"Me"}"#;
        let repository = r#"{"id":"R","name":"repo"}"#;
        let Pulled {
            head_name,
            head,
            author,
            head_repository,
            ..
        } = viewed(me, repository, me);
        assert_eq!(
            (head_name.as_str(), head.as_str()),
            ("fix", "abcabcabcabcabcabcabcabcabcabcabcabcabca")
        );
        assert_eq!(author.as_deref(), Some("me"));
        let name =
            |host: &str, owner: &str, name: &str| RepositoryName::parse(host, owner, name).unwrap();
        assert_eq!(head_repository, Some(name("git.example.com", "me", "repo")));
        let gone = viewed(r#"{"login":""}"#, "null", "null");
        assert_eq!((gone.author, gone.head_repository), (None, None));
        let unnamed = viewed(me, r#"{"id":"","name":""}"#, r#"{"id":"","login":""}"#);
        assert_eq!(unnamed.head_repository, None);
    }

    #[test]
    fn a_pull_request_says_whether_a_commit_status_is_pending() {
        let head = r#""baseRefName":"main","headRefName":"fold","headRefOid":"abcabcabcabcabcabcabcabcabcabcabcabcabca""#;
        let url = "https://github.com/owner/repo/pull/126";
        let rolled = |rollup: &str| {
            let said = format!(
                r#"{{"isDraft":false,"state":"OPEN",{head},"url":"{url}","statusCheckRollup":{rollup}}}"#
            );
            parse(said.as_bytes()).map(|pulled| pulled.statuses_pending)
        };
        let status = r#"{"__typename":"StatusContext","context":"ci","state":"PENDING"}"#;
        let run = r#"{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS"}"#;
        assert_eq!(rolled(&format!("[{status}]")), Ok(true));
        assert_eq!(rolled(&format!("[{run}]")), Ok(false));
        assert_eq!(rolled("null"), Ok(false));
        let unread = r#"[{"__typename":"CheckRun","name":1}]"#;
        assert_eq!(rolled(unread), Ok(true), "what does not read is polled");
    }

    #[test]
    fn a_pull_request_reads_as_gh_writes_it() {
        let read = |said: &str| parse(said.as_bytes()).map(|pulled| pulled.pull_request);
        let state = |said: &str| read(said).map(|pull_request| pull_request.state);
        let url = "https://github.com/owner/repo/pull/126";
        let head = r#""baseRefName":"main","headRefName":"fold","headRefOid":"abcabcabcabcabcabcabcabcabcabcabcabcabca""#;
        let open = format!(r#""isDraft":false,"state":"OPEN",{head}"#);
        assert_eq!(
            read(&format!(r#"{{{open},"url":"{url}"}}"#)),
            Ok(PullRequest {
                page: PullPage::parse(url).unwrap(),
                state: State::Open {
                    draft: false,
                    checks: Some(Checks::default()),
                    mergeability: None,
                },
                stale: false,
            })
        );
        let page = format!(r#"{head},"url":"https://github.com/owner/repo/pull/1""#);
        let viewed = |fields: &str| format!("{{{fields},{page}}}");
        let draft = viewed(r#""isDraft":true,"state":"OPEN""#);
        assert_eq!(
            state(&draft),
            Ok(State::Open {
                draft: true,
                checks: Some(Checks::default()),
                mergeability: None,
            })
        );
        let merged = viewed(r#""isDraft":true,"state":"MERGED""#);
        assert_eq!(state(&merged), Ok(State::Merged));
        let closed = viewed(r#""isDraft":true,"state":"CLOSED""#);
        assert_eq!(state(&closed), Ok(State::Closed));

        let mergeable = |fields: &str| {
            let parsed = parse(viewed(fields).as_bytes()).unwrap();
            (
                parsed.pull_request.mergeability(),
                parsed.pull_request.has_conflicts(),
                parsed.pull_request.is_pending(),
            )
        };
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"OPEN","mergeable":"CONFLICTING""#),
            (Some(Mergeability::Conflicting), true, false)
        );
        assert_eq!(
            mergeable(r#""isDraft":true,"state":"OPEN","mergeable":"CONFLICTING""#),
            (Some(Mergeability::Conflicting), true, false)
        );
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"OPEN","mergeable":"MERGEABLE""#),
            (Some(Mergeability::Mergeable), false, false)
        );
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"OPEN","mergeable":"UNKNOWN""#),
            (Some(Mergeability::Unknown), false, true)
        );
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"OPEN","mergeable":null"#),
            (None, false, false)
        );
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"MERGED","mergeable":"CONFLICTING""#),
            (None, false, false)
        );
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"MERGED","mergeable":"UNKNOWN""#),
            (None, false, false)
        );
        assert_eq!(
            mergeable(r#""isDraft":false,"state":"CLOSED","mergeable":"CONFLICTING""#),
            (None, false, false)
        );
        let unread = [
            viewed(r#""isDraft":false,"state":"QUEUED""#),
            viewed(r#""isDraft":false,"state":"OPEN","mergeable":"DIRTY""#),
            viewed(r#""isDraft":false,"state":"OPEN","mergeable":"conflicting""#),
            viewed(r#""state":"OPEN""#),
            format!(r#"{{"isDraft":false,"state":"OPEN",{head}}}"#),
            format!(r#"{{"isDraft":false,"state":"OPEN",{head},"url":"nowhere"}}"#),
            format!(r#"{{{open},"url":"https://github.com/owner/repo/issues/1"}}"#),
            format!(r#"{{{open},"url":"https://github.com/owner/repo/pull/0"}}"#),
            r#"{"isDraft":false,"state":"OPEN","url":"https://x/1"}"#.to_owned(),
            String::new(),
        ];
        for said in unread {
            assert!(read(&said).is_err(), "{said:?}");
        }
    }

    #[test]
    fn pull_request_parses_mergeable_and_merge_state_status() {
        use lune_domain::flows::{Blocker, MergeStateStatus, Mergeable};

        let sample = |mergeable: &str, merge_state: &str| {
            format!(
                r#"{{"isDraft":false,"state":"OPEN","baseRefName":"main","headRefName":"feat",
                "headRefOid":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef","url":"https://github.com/owner/repo/pull/9",
                "mergeable":"{mergeable}","mergeStateStatus":"{merge_state}"}}"#
            )
        };
        let parsed = parse(sample("MERGEABLE", "CLEAN").as_bytes()).unwrap();
        assert_eq!(parsed.mergeable, Mergeable::Mergeable);
        assert_eq!(parsed.merge_state, MergeStateStatus::Clean);

        let parsed = parse(sample("CONFLICTING", "DIRTY").as_bytes()).unwrap();
        assert_eq!(parsed.mergeable, Mergeable::Conflicting);
        assert_eq!(parsed.merge_state, MergeStateStatus::Dirty);

        let parsed = parse(sample("UNKNOWN", "BEHIND").as_bytes()).unwrap();
        assert_eq!(parsed.mergeable, Mergeable::Unknown);
        assert_eq!(parsed.merge_state, MergeStateStatus::Behind);

        let parsed = parse(sample("MERGEABLE", "HAS_HOOKS").as_bytes()).unwrap();
        assert_eq!(parsed.merge_state, MergeStateStatus::HasHooks);

        let parsed = parse(sample("MERGEABLE", "BLOCKED").as_bytes()).unwrap();
        assert_eq!(
            parsed.merge_state,
            MergeStateStatus::Blocked(Blocker::Unsaid)
        );

        let parsed = parse(sample("MERGEABLE", "SOMETHING_NEW").as_bytes()).unwrap();
        assert_eq!(parsed.merge_state, MergeStateStatus::Unknown);
    }

    #[test]
    fn a_blocked_pull_request_says_whether_a_review_blocks_it() {
        use lune_domain::flows::{Blocker, MergeStateStatus};

        let blocked = |review: &str| {
            let said = format!(
                r#"{{"isDraft":false,"state":"OPEN","baseRefName":"main","headRefName":"feat",
                "headRefOid":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef","url":"https://github.com/owner/repo/pull/9",
                "mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":{review}}}"#
            );
            parse(said.as_bytes()).unwrap().merge_state
        };
        assert_eq!(
            blocked(r#""REVIEW_REQUIRED""#),
            MergeStateStatus::Blocked(Blocker::ReviewRequired)
        );
        assert_eq!(
            blocked(r#""CHANGES_REQUESTED""#),
            MergeStateStatus::Blocked(Blocker::ChangesRequested)
        );
        assert_eq!(
            blocked(r#""APPROVED""#),
            MergeStateStatus::Blocked(Blocker::Unsaid)
        );
        assert_eq!(blocked(r#""""#), MergeStateStatus::Blocked(Blocker::Unsaid));
        assert_eq!(blocked("null"), MergeStateStatus::Blocked(Blocker::Unsaid));
    }

    #[test]
    fn unknown_mergeability_is_asked_about_again_soon_and_backs_off() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let passing = Some(Checks {
            pending: 0,
            failed: 0,
            passed: 1,
        });
        let stayed = |mergeability| {
            let pull_request = pull("owner/repo", 7, open_state(passing, mergeability));
            Ok(Answer::Stayed(Some(pulled(pull_request))))
        };
        let mut asked = answered(None, stayed(Some(Mergeability::Mergeable)), rests);
        let mut rested = vec![asked.rest];
        for said in [
            stayed(Some(Mergeability::Unknown)),
            stayed(Some(Mergeability::Unknown)),
            stayed(Some(Mergeability::Unknown)),
            stayed(Some(Mergeability::Conflicting)),
        ] {
            asked = answered(Some(asked), said, rests);
            rested.push(asked.rest);
        }
        let secs = Duration::from_secs;
        assert_eq!(rested, [120, 15, 30, 60, 120].map(secs));
        assert!(asked.found().is_some_and(|found| found.has_conflicts()));
    }

    fn github_issue(number: u32) -> GitHubIssuePage {
        GitHubIssuePage::parse(&format!("https://github.com/owner/repo/issues/{number}")).unwrap()
    }

    fn issue(number: u32) -> IssuePage {
        IssuePage::GitHub(github_issue(number))
    }

    fn linear_issue(key: &str) -> LinearIssuePage {
        LinearIssuePage::parse(&format!("https://linear.app/acme/issue/{key}")).unwrap()
    }

    fn closes(numbers: &[u32]) -> Closes {
        let urls: Vec<String> = numbers.iter().map(|n| issue(*n).url().to_owned()).collect();
        Closes::read(&urls.iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn others(count: u32) -> Others {
        Others::new(count).unwrap()
    }

    #[test]
    fn gh_says_which_issues_a_pull_request_closes() {
        let said = r#"{"isDraft":false,"state":"OPEN","baseRefName":"main","headRefName":"fix",
            "headRefOid":"abcabcabcabcabcabcabcabcabcabcabcabcabca","url":"https://github.com/owner/repo/pull/328",
            "closingIssuesReferences":[
                {"id":"I_1","number":299,"url":"https://github.com/owner/repo/issues/299",
                 "repository":{"id":"R","name":"repo","owner":{"id":"U","login":"owner"}}},
                {"number":5,"url":"https://github.com/owner/repo/pull/5"}]}"#;
        let pulled = parse(said.as_bytes()).unwrap();
        assert_eq!(
            pulled.closes.pages,
            [github_issue(299)],
            "a page of no issue is no issue"
        );
        assert_eq!(pulled.closes.unread, 1, "and is counted as unread");
        let unsaid = said.replace("closingIssuesReferences", "unasked");
        let unsaid = parse(unsaid.as_bytes()).unwrap();
        assert_eq!(unsaid.closes, Closes::default());
    }

    #[test]
    fn a_pull_request_closes_at_most_as_many_issues_as_a_row_counts() {
        let urls: Vec<String> = (1..=Others::MAX + 2)
            .map(|number| issue(number).url().to_owned())
            .collect();
        let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
        let most = Closes::read(&urls);
        assert_eq!((most.pages.len(), most.unread), (CLOSES_MAX, 2));
        assert_eq!(most.others_than(&issue(1)), others(Others::MAX - 1));
        assert_eq!(most.others_than(&issue(7_000)), others(Others::MAX));
    }

    #[test]
    fn the_issue_shown_is_the_one_kept_else_the_first_closed() {
        let closes = closes(&[300, 299, 301]);
        let none = Closes::default();
        assert_eq!(
            shown(Some(issue(299)), &closes),
            Some((issue(299), others(2)))
        );
        assert_eq!(shown(Some(issue(7)), &closes), Some((issue(7), others(3))));
        assert_eq!(shown(None, &closes), Some((issue(300), others(2))));
        assert_eq!(shown(Some(issue(7)), &none), Some((issue(7), Others::NONE)));
        assert_eq!(shown(None, &none), None);
        let shouted = IssuePage::parse("https://github.com/OWNER/Repo/issues/299").unwrap();
        assert_eq!(
            shown(Some(shouted.clone()), &closes),
            Some((shouted, others(2))),
            "an issue kept in another case is the one closed"
        );
    }

    #[test]
    fn issues_a_pull_request_closes_that_went_unread_are_a_trouble() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let unread = Pulled {
            closes: Closes::read(&["https://github.com/owner/repo/pull/5", "not a page"]),
            ..pulled(pull("owner/repo", 328, State::Merged))
        };
        let asked = answered(None, Ok(Answer::Stayed(Some(unread))), rests);
        assert_eq!(
            asked.trouble.as_deref(),
            Some("2 of the issues https://github.com/owner/repo/pull/328 closes went unread")
        );
        let read = pulled(pull("owner/repo", 328, State::Merged));
        let asked = answered(None, Ok(Answer::Stayed(Some(read))), rests);
        assert_eq!(asked.trouble, None);
    }

    #[test]
    fn only_a_pull_request_not_closed_unmerged_says_what_it_closes() {
        let with = |state| Pulled {
            closes: closes(&[299]),
            ..pulled(pull("owner/repo", 328, state))
        };
        let open = with(open_state(None, None));
        assert_eq!(closes_of(Some(&open)), &closes(&[299]));
        assert_eq!(closes_of(Some(&with(State::Merged))), &closes(&[299]));
        assert_eq!(closes_of(Some(&with(State::Closed))), &Closes::default());
        assert_eq!(closes_of(None), &Closes::default());
    }

    #[test]
    fn gh_says_where_an_issue_stands() {
        let url = "https://github.com/owner/repo/issues/299";
        let said = |state: &str| format!(r#"{{"state":"{state}","url":"{url}"}}"#);
        assert_eq!(
            issue_viewed(said("OPEN").as_bytes()),
            Ok((github_issue(299), IssueState::Open))
        );
        assert_eq!(
            issue_viewed(said("CLOSED").as_bytes()),
            Ok((github_issue(299), IssueState::Closed))
        );
        assert!(issue_viewed(said("MERGED").as_bytes()).is_err());
        let pull = r#"{"state":"OPEN","url":"https://github.com/owner/repo/pull/5"}"#;
        assert!(issue_viewed(pull.as_bytes()).is_err());
    }

    #[test]
    fn a_branch_keeps_the_issue_it_was_made_for_in_its_config() {
        let dir = tempfile::tempdir().unwrap();
        let dir = Dir::parse(dir.path().to_str().unwrap()).unwrap();
        git::scratch(&dir, &["init", "--quiet", "-b", "main"]).unwrap();
        assert_eq!(stored_issue(&dir, "issue-299"), Ok(None));
        remember_issue(&dir, "issue-299", &issue(299)).unwrap();
        assert_eq!(stored_issue(&dir, "issue-299"), Ok(Some(issue(299))));
        assert_eq!(stored_issue(&dir, "issue-300"), Ok(None));
        let key = "branch.issue-300.lune-issue";
        git::scratch(&dir, &["config", key, ""]).unwrap();
        let empty = stored_issue(&dir, "issue-300").unwrap_err();
        assert!(empty.contains("is empty"), "{empty}");
        git::scratch(&dir, &["config", key, "not a page"]).unwrap();
        let read = stored_issue(&dir, "issue-300").unwrap_err();
        assert!(
            read.starts_with(&format!("{key} in {dir} names no issue")),
            "{read}"
        );
        git::scratch(&dir, &["config", "--add", key, issue(7).url()]).unwrap();
        let multi = stored_issue(&dir, "issue-300").unwrap_err();
        assert!(multi.contains("names 2 issues"), "{multi}");
        remember_issue(&dir, "issue-300", &issue(300)).unwrap();
        let kept = git::scratch(&dir, &["config", "--get-all", key]).unwrap();
        let kept = String::from_utf8(kept).unwrap();
        assert_eq!(
            kept.trim(),
            issue(300).url(),
            "one issue, whatever was kept"
        );
    }

    #[test]
    fn only_a_head_that_moved_past_the_remote_tracking_ref_wakes_the_fetches() {
        let dirs = tempfile::tempdir().unwrap();
        let at = |name: &str| dirs.path().join(name).to_str().unwrap().to_owned();
        let (origin, tree, elsewhere) = (at("origin.git"), at("tree"), at("elsewhere"));
        let top = dirs.path().to_str().unwrap();
        git::scratch(top, &["init", "-q", "--bare", "-b", "main", &origin]).unwrap();
        git::scratch(top, &["clone", "-q", &origin, &elsewhere]).unwrap();
        let commit = |dir: &str, message: &str| {
            let dir = Dir::parse(dir).unwrap();
            git::scratch(&dir, &["commit", "-q", "--allow-empty", "-m", message]).unwrap();
            git::scratch(&dir, &["push", "-q", "origin", "HEAD:main"]).unwrap();
            git::head_oid(&dir).unwrap()
        };
        let first = commit(&elsewhere, "first");
        git::scratch(top, &["clone", "-q", &origin, &tree]).unwrap();
        let headed = |head: &GitOid| {
            let pull_request = pull("owner/repo", 7, open_state(None, None));
            let head = head.clone();
            Ok(Answer::Stayed(Some(Pulled {
                head,
                ..pulled(pull_request)
            })))
        };
        let tree = Dir::parse(&tree).unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let moved = |was: Option<&GitOid>, said: Result<Answer, String>| {
            let heads = Heads {
                was,
                said: head_said(&said),
            };
            moved_past_tracking(&tree, &main, heads).unwrap()
        };

        let theirs = commit(&elsewhere, "pushed from elsewhere");
        assert!(
            moved(Some(&first), headed(&theirs)),
            "pushed from elsewhere"
        );
        assert!(
            moved(None, headed(&theirs)),
            "first heard of, or opened, from elsewhere"
        );
        assert!(!moved(Some(&theirs), headed(&theirs)), "unmoved");
        assert!(!moved(Some(&first), Ok(Answer::Moved)), "switched off");
        let failed = Err("gh failed".to_owned());
        assert!(!moved(Some(&first), failed), "gh failed");
        let partly = |head: &GitOid| match headed(head) {
            Ok(Answer::Stayed(own)) => Ok(Answer::Partly {
                own,
                why: "the parent did not say".to_owned(),
            }),
            _ => unreachable!("a head is heard as stayed"),
        };
        assert!(moved(Some(&first), partly(&theirs)), "heard of on its own");

        git::scratch(tree.as_str(), &["pull", "-q", "--ff-only"]).unwrap();
        let ours = commit(tree.as_str(), "pushed from here");
        assert!(!moved(Some(&theirs), headed(&ours)), "pushed from here");
        assert!(
            !moved(None, headed(&ours)),
            "first heard of, or opened, from here"
        );
        let gone = Dir::parse(&at("gone")).unwrap();
        let heads = Heads {
            was: Some(&first),
            said: Some(&theirs),
        };
        let unread = moved_past_tracking(&gone, &main, heads);
        assert!(unread.is_err(), "a worktree gone has no ref to read");
    }

    fn issue_rests() -> Rests {
        Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap()
    }

    fn kept_at(number: u32, state: IssueState, at: Instant) -> GitHubKept {
        GitHubKept {
            page: github_issue(number),
            state,
            at,
        }
    }

    fn github_heard(number: u32, state: IssueState, others: Others, at: Instant) -> IssueHeard {
        IssueHeard::github(
            github_issue(number),
            others,
            GitHubHeard::Fresh(kept_at(number, state, at)),
        )
    }

    fn asking(step: IssueStep) -> IssueAsking {
        match step {
            IssueStep::Ask(asking) => *asking,
            IssueStep::Heard(heard) => panic!("gh is not asked, as {heard:?} stands"),
        }
    }

    #[test]
    fn only_a_pull_request_heard_says_which_issue_to_ask_of() {
        assert_eq!(closes_wanted(&Err("gh failed".to_owned())), None);
        assert_eq!(closes_wanted(&Ok(Answer::Moved)), None);
        assert_eq!(
            closes_wanted(&Ok(Answer::Stayed(None))),
            Some(Closes::default())
        );
    }

    #[test]
    fn an_issue_asked_of_lately_is_not_asked_of_again() {
        let rests = issue_rests();
        let at = Instant::now();
        let heard = github_heard(299, IssueState::Closed, Others::NONE, at);
        let soon = (at + Duration::from_secs(1), rests);
        let kept = issue_step(Ok(None), &closes(&[299, 300]), heard.clone(), soon);
        let wanted = github_heard(299, IssueState::Closed, others(1), at);
        assert_eq!(
            kept,
            IssueStep::Heard(wanted),
            "the state stands, the count is new"
        );
        let none = issue_step(Ok(None), &Closes::default(), heard.clone(), soon);
        assert_eq!(none, IssueStep::Heard(IssueHeard::None));
        let late = (at + rests.settled(), rests);
        let asked = asking(issue_step(Ok(None), &closes(&[299]), heard, late));
        assert_eq!(asked.asked, github_issue(299));
    }

    #[test]
    fn an_issue_gh_failed_on_is_asked_of_ever_less_often_and_kept_meanwhile() {
        let rests = issue_rests();
        let at = Instant::now();
        let was = kept_at(299, IssueState::Open, at);
        let mut heard = github_heard(299, IssueState::Open, Others::NONE, at);
        let step = |heard: &IssueHeard, now| {
            let kept = Ok(Some(issue(299)));
            issue_step(kept, &Closes::default(), heard.clone(), (now, rests))
        };
        let mut now = at + rests.settled();
        let mut waits = Vec::new();
        for _ in 0..5 {
            let asked = asking(step(&heard, now));
            heard = asked.heard(Err("gh issue view failed".to_owned()), now, rests);
            let IssueHeard::GitHub(github) = &heard else {
                panic!("expected failed GitHub issue: {heard:?}");
            };
            let GitHubHeard::Failed { kept, failed } = &github.heard else {
                panic!("expected failed GitHub issue: {heard:?}");
            };
            assert_eq!(kept.as_ref(), Some(&was), "a failed ask keeps it");
            assert_eq!(heard.trouble(), Some("gh issue view failed"));
            let wait = failed.wait;
            waits.push(wait.as_secs());
            assert_eq!(
                step(&heard, now + wait.saturating_sub(Duration::from_secs(1))),
                IssueStep::Heard(heard.clone()),
                "gh is not asked again within the wait"
            );
            now += wait;
        }
        assert_eq!(waits, [15, 30, 60, 120, 120]);
        let asked = asking(step(&heard, now));
        let heard = asked.heard(Ok((github_issue(299), IssueState::Closed)), now, rests);
        assert_eq!(heard.trouble(), None, "an answer ends the trouble");
        let state = heard.issue().and_then(|issue| match issue.kind {
            IssueKind::GitHub { state, .. } => Some(state),
            IssueKind::Linear(_) => None,
        });
        assert_eq!(state, Some(IssueState::Closed));
    }

    #[test]
    fn an_issue_no_longer_shown_or_unread_is_let_go() {
        let rests = issue_rests();
        let at = Instant::now();
        let heard = github_heard(299, IssueState::Open, Others::NONE, at);
        let later = (at + rests.settled(), rests);
        let none = Closes::default();
        let other = asking(issue_step(
            Ok(Some(issue(300))),
            &none,
            heard.clone(),
            later,
        ));
        let failed = other.heard(Err("gh issue view failed".to_owned()), later.0, rests);
        assert_eq!(failed.issue(), None, "a failed ask of another shows none");
        let unread = issue_step(
            Err("names no issue".to_owned()),
            &none,
            heard.clone(),
            later,
        );
        let IssueStep::Heard(unread) = unread else {
            panic!("a stored link that does not read asks gh nothing");
        };
        assert_eq!(
            (unread.issue(), unread.trouble()),
            (None, Some("names no issue"))
        );
        assert_eq!(
            issue_step(Ok(None), &none, heard, later),
            IssueStep::Heard(IssueHeard::None),
            "an issue no longer shown is let go"
        );
    }

    #[test]
    fn a_stored_linear_issue_shows_without_asking_gh_and_counts_closed_github_issues() {
        let dir = tempfile::tempdir().unwrap();
        let dir = Dir::parse(dir.path().to_str().unwrap()).unwrap();
        git::scratch(&dir, &["init", "--quiet", "-b", "main"]).unwrap();
        let page = linear_issue("ENG-123");
        let issue_page = IssuePage::Linear(page.clone());
        remember_issue(&dir, "eng-123", &issue_page).unwrap();
        assert_eq!(stored_issue(&dir, "eng-123"), Ok(Some(issue_page.clone())));

        let rests = issue_rests();
        let now = Instant::now();
        let closes = closes(&[299, 300]);
        let step = issue_step(
            Ok(Some(issue_page.clone())),
            &closes,
            IssueHeard::None,
            (now, rests),
        );
        let IssueStep::Heard(heard) = step else {
            panic!("a Linear issue never asks gh");
        };
        assert_eq!(
            heard.issue(),
            Some(Issue::linear(page.clone(), others(2))),
            "stored Linear issue stays primary and counts PR-closed GitHub issues as others"
        );

        let local = issued_local(Ok(Some(issue_page.clone())), heard.clone());
        assert_eq!(
            local.issue(),
            Some(Issue::linear(page.clone(), others(2))),
            "local-only check keeps a Linear issue when gh fails"
        );
        let switched_to_github = issued_local(Ok(Some(issue(299))), local.clone());
        assert_eq!(
            switched_to_github,
            IssueHeard::None,
            "local-only check clears a stale Linear issue when config switches to GitHub"
        );
        let cleared = issued_local(Ok(None), local);
        assert_eq!(cleared, IssueHeard::None);

        let kept_github = github_heard(299, IssueState::Open, Others::NONE, now);
        assert_eq!(
            issued_local(Ok(Some(issue(299))), kept_github.clone()),
            kept_github,
            "local-only check never wipes the same stored GitHub issue when gh fails"
        );
        assert_eq!(
            issued_local(Ok(Some(issue(300))), kept_github),
            IssueHeard::None,
            "local-only check clears a stale GitHub issue when config switches to a different GitHub issue"
        );

        let config_error = issued_local(Err("names no issue".to_owned()), IssueHeard::None);
        assert_eq!(config_error.trouble(), Some("names no issue"));
        assert_eq!(
            issued_local(Ok(None), config_error.clone()),
            IssueHeard::None,
            "local-only check clears a repaired config error when unset"
        );
        assert_eq!(
            issued_local(Ok(Some(issue(299))), config_error),
            IssueHeard::None,
            "local-only check clears a repaired config error when changed to GitHub"
        );
    }

    #[test]
    fn located_caches_repositories_and_refreshes_only_due_directories() {
        let repo = OsDir::parse("/tmp/repo/.git").unwrap();
        let dirs: Vec<Dir> = (0..32)
            .map(|i| Dir::parse(&format!("/tmp/worktree-{i:02}")).unwrap())
            .collect();
        let branches: BTreeMap<Dir, said::Said> = dirs
            .iter()
            .enumerate()
            .map(|(i, dir)| {
                (
                    dir.clone(),
                    said::Said::new(format!("feature-{i:02}")).unwrap(),
                )
            })
            .collect();

        let mut locations = Locations::new(issue_rests());
        let now = Instant::now();
        let mut lookups = 0usize;
        locations.update(
            branches.clone(),
            |_| false,
            now,
            |_| {
                lookups += 1;
                git::Common::Of(repo.clone())
            },
        );
        assert_eq!(lookups, dirs.len());
        assert_eq!(locations.on.len(), dirs.len());
        let initial = locations.on.clone();

        let mut cycle_lookups = 0usize;
        for dir in &dirs {
            let name = &branches[dir];
            let mut touched = Vec::new();
            locations.update(
                branches.clone(),
                |(_, branch)| branch == name,
                now,
                |target| {
                    cycle_lookups += 1;
                    touched.push(target.clone());
                    git::Common::Of(repo.clone())
                },
            );
            assert_eq!(touched, vec![dir.clone()]);
            assert_eq!(locations.on, initial);
        }
        assert_eq!(cycle_lookups, dirs.len());
    }

    #[test]
    fn due_branches_waiting_for_a_slot_are_not_reprobed_every_poll() {
        let count = 32usize;
        let dirs: Vec<Dir> = (0..count)
            .map(|i| Dir::parse(&format!("/tmp/due-wait-{i:02}")).unwrap())
            .collect();
        let repos: Vec<OsDir> = (0..count)
            .map(|i| OsDir::parse(&format!("/tmp/due-wait-{i:02}/.git")).unwrap())
            .collect();
        let repo_of: HashMap<Dir, OsDir> =
            dirs.iter().cloned().zip(repos.iter().cloned()).collect();
        let branches: BTreeMap<Dir, said::Said> = dirs
            .iter()
            .enumerate()
            .map(|(i, dir)| (dir.clone(), said::Said::new(format!("b{i:02}")).unwrap()))
            .collect();
        let now = Instant::now();
        let mut locations = Locations::new(issue_rests());
        locations.update(
            branches.clone(),
            |_| false,
            now,
            |dir| git::Common::Of(repo_of[dir].clone()),
        );

        let mut asked: HashMap<super::Branch, super::Ask> = locations
            .on
            .keys()
            .map(|branch| {
                let resting =
                    super::Ask::Resting(answered(None, Ok(Answer::Stayed(None)), issue_rests()));
                (branch.clone(), resting)
            })
            .collect();
        let next = |_: &super::Branch, ask: &super::Ask| match ask {
            super::Ask::Resting(_) => Some(now),
            super::Ask::Asking(_) => None,
        };

        let mut lookups = 0usize;
        for round in 0..(count / ASKS_AT_ONCE) {
            let polls = locations.polls(branches.clone(), &asked, now, next, |dir| {
                lookups += 1;
                git::Common::Of(repo_of[dir].clone())
            });
            assert_eq!(polls.len(), count - round * ASKS_AT_ONCE);
            for branch in polls.into_iter().take(ASKS_AT_ONCE) {
                asked.insert(branch, super::Ask::Asking(None));
            }
        }
        assert_eq!(lookups, count);

        let first = (repos[0].clone(), branches[&dirs[0]].clone());
        asked.insert(
            first.clone(),
            super::Ask::Resting(answered(None, Ok(Answer::Stayed(None)), issue_rests())),
        );
        let polls = locations.polls(branches, &asked, now, next, |dir| {
            lookups += 1;
            git::Common::Of(repo_of[dir].clone())
        });
        assert_eq!(polls, vec![first]);
        assert_eq!(lookups, count + 1);
    }

    #[test]
    fn due_branch_location_refreshes_after_ttl_even_when_sibling_worktree_joins() {
        let old_repo = OsDir::parse("/tmp/ttl-old/.git").unwrap();
        let new_repo = OsDir::parse("/tmp/ttl-new/.git").unwrap();
        let dir_a = Dir::parse("/tmp/ttl-a").unwrap();
        let dir_b = Dir::parse("/tmp/ttl-b").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let t0 = Instant::now();
        let mut locations = Locations::new(issue_rests());

        let only_a = BTreeMap::from([(dir_a.clone(), main.clone())]);
        let mut probed = Vec::new();
        locations.update(
            only_a,
            |_| true,
            t0,
            |dir| {
                probed.push(dir.clone());
                git::Common::Of(old_repo.clone())
            },
        );
        assert_eq!(probed, vec![dir_a.clone()]);

        let t1 = t0 + super::LOCATION_DUE_TTL / 2;
        let both = BTreeMap::from([(dir_a.clone(), main.clone()), (dir_b.clone(), main.clone())]);
        probed.clear();
        locations.update(
            both.clone(),
            |_| true,
            t1,
            |dir| {
                probed.push(dir.clone());
                git::Common::Of(old_repo.clone())
            },
        );
        assert_eq!(probed, vec![dir_b.clone()]);

        let t2 = t0 + super::LOCATION_DUE_TTL;
        probed.clear();
        locations.update(
            both,
            |_| true,
            t2,
            |dir| {
                probed.push(dir.clone());
                if dir == &dir_a {
                    git::Common::Of(new_repo.clone())
                } else {
                    git::Common::Of(old_repo.clone())
                }
            },
        );
        assert_eq!(probed, vec![dir_a.clone(), dir_b.clone()]);
        assert_eq!(
            locations.on,
            BTreeMap::from([
                ((new_repo, main.clone()), vec![dir_a]),
                ((old_repo, main), vec![dir_b]),
            ])
        );
    }

    #[test]
    fn located_refreshes_branch_changes_and_evicts_removed_directories() {
        let repo_a = OsDir::parse("/tmp/repo-a/.git").unwrap();
        let repo_b = OsDir::parse("/tmp/repo-b/.git").unwrap();
        let dir_a = Dir::parse("/tmp/wt-a").unwrap();
        let dir_b = Dir::parse("/tmp/wt-b").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let feat = said::Said::new("feat".to_owned()).unwrap();

        let initial =
            BTreeMap::from([(dir_a.clone(), main.clone()), (dir_b.clone(), main.clone())]);
        let mut locations = Locations::new(issue_rests());
        let now = Instant::now();
        locations.update(
            initial,
            |_| false,
            now,
            |dir| {
                if dir == &dir_a {
                    git::Common::Of(repo_a.clone())
                } else {
                    git::Common::Of(repo_b.clone())
                }
            },
        );
        assert_eq!(
            locations.on,
            BTreeMap::from([
                ((repo_a.clone(), main.clone()), vec![dir_a.clone()]),
                ((repo_b.clone(), main.clone()), vec![dir_b.clone()]),
            ])
        );

        let moved = BTreeMap::from([(dir_a.clone(), feat.clone()), (dir_b.clone(), main.clone())]);
        let mut looked_up = Vec::new();
        locations.update(
            moved.clone(),
            |_| false,
            now,
            |dir| {
                looked_up.push(dir.clone());
                git::Common::Of(repo_a.clone())
            },
        );
        assert_eq!(looked_up, vec![dir_a.clone()]);
        assert_eq!(
            locations.on,
            BTreeMap::from([
                ((repo_a.clone(), feat.clone()), vec![dir_a.clone()]),
                ((repo_b.clone(), main.clone()), vec![dir_b.clone()]),
            ])
        );

        let shrunk = BTreeMap::from([(dir_a.clone(), feat.clone())]);
        let mut looked_up = Vec::new();
        locations.update(
            shrunk,
            |_| false,
            now,
            |dir| {
                looked_up.push(dir.clone());
                git::Common::Of(repo_a.clone())
            },
        );
        assert_eq!(looked_up, Vec::<Dir>::new());
        assert_eq!(
            locations.on,
            BTreeMap::from([((repo_a.clone(), feat.clone()), vec![dir_a.clone()])])
        );

        let mut looked_up = Vec::new();
        locations.update(
            moved,
            |_| false,
            now,
            |dir| {
                looked_up.push(dir.clone());
                git::Common::Of(repo_b.clone())
            },
        );
        assert_eq!(looked_up, vec![dir_b.clone()]);
        assert_eq!(
            locations.on,
            BTreeMap::from([((repo_a, feat), vec![dir_a]), ((repo_b, main), vec![dir_b]),])
        );
    }

    #[test]
    fn located_detects_repository_replacement_on_due_directory() {
        let old_repo = OsDir::parse("/tmp/old/.git").unwrap();
        let new_repo = OsDir::parse("/tmp/new/.git").unwrap();
        let dir_a = Dir::parse("/tmp/wt-a").unwrap();
        let dir_b = Dir::parse("/tmp/wt-b").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();

        let branches =
            BTreeMap::from([(dir_a.clone(), main.clone()), (dir_b.clone(), main.clone())]);
        let mut locations = Locations::new(issue_rests());
        let now = Instant::now();
        locations.update(
            branches.clone(),
            |_| false,
            now,
            |_| git::Common::Of(old_repo.clone()),
        );
        assert_eq!(
            locations.on,
            BTreeMap::from([(
                (old_repo.clone(), main.clone()),
                vec![dir_a.clone(), dir_b.clone()],
            )])
        );

        locations.update(
            branches,
            |(repo, name)| repo == &old_repo && name == &main,
            now,
            |dir| {
                if dir == &dir_a {
                    git::Common::Of(new_repo.clone())
                } else {
                    git::Common::Of(old_repo.clone())
                }
            },
        );
        assert_eq!(
            locations.on,
            BTreeMap::from([
                ((new_repo, main.clone()), vec![dir_a]),
                ((old_repo, main), vec![dir_b]),
            ])
        );
    }

    #[test]
    fn a_failed_repository_lookup_retries_even_when_no_branch_is_due() {
        let repo = OsDir::parse("/tmp/repo/.git").unwrap();
        let bare = OsDir::parse("/tmp/bare.git").unwrap();
        let dir = Dir::parse("/tmp/wt").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let branches = BTreeMap::from([(dir.clone(), main.clone())]);
        let now = Instant::now();
        let rests = issue_rests();

        for failure in [
            git::Common::NoRepository,
            git::Common::BareUnread(bare),
            git::Common::Gone,
            git::Common::Unsaid("failed".to_owned()),
        ] {
            let mut locations = Locations::new(rests);
            locations.update(
                branches.clone(),
                |_| false,
                now,
                |_| git::Common::Of(repo.clone()),
            );
            locations.update(branches.clone(), |_| true, now, |_| failure.clone());
            assert!(locations.on.is_empty());
            let retry_at = locations.retry_at.unwrap();
            assert!(retry_at >= now + rests.pending());

            locations.update(
                branches.clone(),
                |_| false,
                retry_at.checked_sub(Duration::from_nanos(1)).unwrap(),
                |_| panic!("unrelated wake retried Git early"),
            );
            assert!(locations.on.is_empty());
            assert_eq!(locations.retry_at, Some(retry_at));

            locations.update(
                branches.clone(),
                |_| false,
                retry_at,
                |_| git::Common::Of(repo.clone()),
            );
            assert_eq!(
                locations.on,
                BTreeMap::from([((repo.clone(), main.clone()), vec![dir.clone()])])
            );
            assert_eq!(locations.retry_at, None);
        }
    }

    #[test]
    fn a_folder_whose_repository_stays_unread_is_looked_up_ever_less_often() {
        let secs = Duration::from_secs;
        let slow = Dir::parse("/tmp/slow").unwrap();
        let added = Dir::parse("/tmp/added").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let mut branches = BTreeMap::from([(slow, main.clone())]);
        let mut locations = Locations::new(issue_rests());
        let mut rests_after = |branches: &BTreeMap<Dir, said::Said>| {
            let began = Instant::now();
            let due = locations.retry_at.unwrap_or(began);
            let unread = |_: &Dir| git::Common::Unsaid("no answer".to_owned());
            locations.update(branches.clone(), |_| false, due, unread);
            let ended = Instant::now();
            let retry_at = locations.retry_at.unwrap();
            move |rest| retry_at >= began + rest && retry_at <= ended + rest
        };
        for rest in [15, 30, 60, 120, 120] {
            assert!(rests_after(&branches)(secs(rest)), "{rest}");
        }
        branches.insert(added, main);
        for rest in [15, 30, 60, 120, 120] {
            assert!(rests_after(&branches)(secs(rest)), "{rest} once added");
        }
    }

    #[test]
    fn a_lookup_retry_probes_only_missing_worktrees() {
        let repo = OsDir::parse("/tmp/repo/.git").unwrap();
        let first = Dir::parse("/tmp/a").unwrap();
        let second = Dir::parse("/tmp/b").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let branches = BTreeMap::from([
            (first.clone(), main.clone()),
            (second.clone(), main.clone()),
        ]);
        let mut locations = Locations::new(issue_rests());
        locations.update(
            branches.clone(),
            |_| false,
            Instant::now(),
            |dir| {
                if dir == &first {
                    git::Common::Gone
                } else {
                    git::Common::Of(repo.clone())
                }
            },
        );
        let key = (repo.clone(), main);
        assert_eq!(locations.on[&key].as_slice(), std::slice::from_ref(&second));

        locations.update(
            branches,
            |_| false,
            locations.retry_at.unwrap(),
            |dir| {
                assert_eq!(dir, &first);
                git::Common::Of(repo.clone())
            },
        );
        assert_eq!(locations.on[&key], [first, second]);
        assert_eq!(locations.retry_at, None);
    }

    #[test]
    fn a_branch_that_becomes_due_during_lookup_is_relocated_before_dispatch() {
        use std::cell::Cell;
        use std::collections::HashMap;

        let dir = Dir::parse("/tmp/worktree").unwrap();
        let added = Dir::parse("/tmp/added").unwrap();
        let main = said::Said::new("main".to_owned()).unwrap();
        let feature = said::Said::new("feature".to_owned()).unwrap();
        let old_repo = OsDir::parse("/tmp/old/.git").unwrap();
        let new_repo = OsDir::parse("/tmp/new/.git").unwrap();
        let mut branches = BTreeMap::from([(dir.clone(), main.clone())]);
        let now = Instant::now();
        let mut locations = Locations::new(issue_rests());
        locations.update(
            branches.clone(),
            |_| false,
            now,
            |_| git::Common::Of(old_repo.clone()),
        );
        let resting = super::Ask::Resting(answered(None, Ok(Answer::Stayed(None)), issue_rests()));
        let mut asked = HashMap::from([((old_repo.clone(), main.clone()), resting)]);
        let deadline = Cell::new(now + Duration::from_secs(60));
        let next = |_: &super::Branch, ask: &super::Ask| match ask {
            super::Ask::Resting(_) => Some(deadline.get()),
            super::Ask::Asking(_) => None,
        };
        branches.insert(added.clone(), feature.clone());

        let polls = locations.polls(branches.clone(), &asked, now, next, |lookup| {
            assert_eq!(lookup, &added);
            deadline.set(now);
            git::Common::Of(old_repo.clone())
        });
        let added_branch = (old_repo, feature);
        assert_eq!(polls.as_slice(), std::slice::from_ref(&added_branch));
        asked.insert(added_branch, super::Ask::Asking(None));
        let polls = locations.polls(branches, &asked, now, next, |lookup| {
            assert_eq!(lookup, &dir);
            git::Common::Of(new_repo.clone())
        });
        assert_eq!(polls, [(new_repo, main)]);
    }

    struct RecordingBatchTransport {
        graphql_payload: String,
        rest_payload: String,
        graphql_calls: Mutex<usize>,
        rest_paths: Mutex<Vec<String>>,
    }

    impl client::Transport for RecordingBatchTransport {
        fn execute(
            &self,
            request: &client::RestRequest<'_>,
            _limit: Duration,
        ) -> Result<client::RawResponse, String> {
            match request {
                client::RestRequest::GraphQl { .. } => {
                    *self.graphql_calls.lock().unwrap() += 1;
                    Ok(client::RawResponse {
                        status: Some(200),
                        headers: client::ResponseHeaders::default(),
                        body: self.graphql_payload.as_bytes().to_vec(),
                        stderr: Vec::new(),
                        success: true,
                    })
                }
                client::RestRequest::Get { path, .. } => {
                    self.rest_paths.lock().unwrap().push((*path).to_owned());
                    Ok(client::RawResponse {
                        status: Some(200),
                        headers: client::ResponseHeaders::default(),
                        body: self.rest_payload.as_bytes().to_vec(),
                        stderr: Vec::new(),
                        success: true,
                    })
                }
            }
        }
    }

    fn batch_pr_node(n: u32, branch: &str, check_suites: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "number": n,
            "state": "OPEN",
            "isDraft": false,
            "url": format!("https://github.com/acme/widget/pull/{n}"),
            "baseRefName": "main",
            "headRefName": branch,
            "headRefOid": format!("{n:040x}"),
            "author": { "login": "lorenzo" },
            "headRepository": { "name": "widget" },
            "headRepositoryOwner": { "login": "acme" },
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "APPROVED",
            "closingIssuesReferences": { "nodes": [] },
            "commits": {
                "nodes": [{
                    "commit": {
                        "oid": format!("{n:040x}"),
                        "statusCheckRollup": {
                            "contexts": {
                                "pageInfo": { "hasNextPage": false },
                                "nodes": [{
                                    "__typename": "CheckRun",
                                    "name": "test",
                                    "status": "COMPLETED",
                                    "conclusion": "SUCCESS",
                                    "detailsUrl": format!("https://github.com/acme/widget/actions/runs/{n}/job/{n}"),
                                    "startedAt": "2026-12-14T08:00:00Z",
                                    "completedAt": "2026-12-14T08:01:00Z",
                                    "checkSuite": { "workflowRun": { "workflow": { "name": "CI" } } }
                                }]
                            }
                        },
                        "checkSuites": check_suites
                    }
                }]
            }
        })
    }

    #[test]
    fn settled_batch_open_prs_perform_one_graphql_call_and_zero_rest_suite_calls() {
        let count = 5_u32;
        let nodes: Vec<serde_json::Value> = (1..=count)
            .map(|n| {
                batch_pr_node(
                    n,
                    &format!("settled-{n}"),
                    &serde_json::json!({
                        "totalCount": 1,
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "status": "COMPLETED",
                            "app": { "databaseId": 15368, "slug": "github-actions" },
                            "checkRuns": { "totalCount": 1 }
                        }]
                    }),
                )
            })
            .collect();
        let graphql_payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": nodes
                    }
                }
            }
        })
        .to_string();
        let transport = Arc::new(RecordingBatchTransport {
            graphql_payload,
            rest_payload: r#"{"total_count":0,"check_suites":[]}"#.to_owned(),
            graphql_calls: Mutex::new(0),
            rest_paths: Mutex::new(Vec::new()),
        });
        let client = GitHubClient::new(
            client::BudgetConfig::default(),
            Arc::clone(&transport) as Arc<dyn client::Transport>,
        );
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        let BatchOutcome::Fetched { pulls, has_more } = client
            .batch_open_pulls(&repo, "github::follow_batch", Duration::from_secs(5))
            .unwrap()
        else {
            panic!("expected BatchOutcome::Fetched");
        };
        assert!(!has_more);
        assert_eq!(pulls.len(), count as usize);

        for n in 1..=count {
            let branch = said::Said::new(format!("settled-{n}")).unwrap();
            let selector = ViewSelector::bare(&branch).unwrap();
            let CacheLookup::Hit(Some(found)) = cached_find_with(
                &client,
                Some(&repo),
                Some(&selector),
                None,
                Duration::from_secs(15),
            )
            .unwrap() else {
                panic!("branch must hit cache");
            };
            assert_eq!(
                found.pull_request.state,
                State::Open {
                    draft: false,
                    checks: Some(lune_protocol::github::Checks {
                        pending: 0,
                        failed: 0,
                        passed: 1,
                    }),
                    mergeability: Some(Mergeability::Mergeable),
                }
            );
        }

        for item in pulls {
            assert!(item.suites_checked);
            let resolved = resolve_batch_pull_with(&client, item).unwrap();
            assert_eq!(
                resolved.pull_request.state,
                State::Open {
                    draft: false,
                    checks: Some(lune_protocol::github::Checks {
                        pending: 0,
                        failed: 0,
                        passed: 1,
                    }),
                    mergeability: Some(Mergeability::Mergeable),
                }
            );
        }

        assert_eq!(*transport.graphql_calls.lock().unwrap(), 1);
        assert!(
            transport.rest_paths.lock().unwrap().is_empty(),
            "settled PRs with inline checkSuites must make zero REST check-suites calls"
        );
    }

    #[test]
    fn truncated_check_suites_fall_back_to_rest_and_update_pending() {
        let graphql_payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [
                            batch_pr_node(
                                1,
                                "truncated-find",
                                &serde_json::json!({
                                    "totalCount": 2,
                                    "pageInfo": { "hasNextPage": true },
                                    "nodes": [{
                                        "status": "COMPLETED",
                                        "app": { "databaseId": 15368, "slug": "github-actions" },
                                        "checkRuns": { "totalCount": 1 }
                                    }]
                                }),
                            ),
                            batch_pr_node(
                                2,
                                "truncated-follow",
                                &serde_json::json!({
                                    "totalCount": checks::SUITES_MAX + 1,
                                    "pageInfo": { "hasNextPage": false },
                                    "nodes": [{
                                        "status": "COMPLETED",
                                        "app": { "databaseId": 15368, "slug": "github-actions" },
                                        "checkRuns": { "totalCount": 1 }
                                    }]
                                }),
                            ),
                        ]
                    }
                }
            }
        })
        .to_string();
        let rest_payload = serde_json::json!({
            "total_count": 2,
            "check_suites": [
                {
                    "status": "completed",
                    "latest_check_runs_count": 1,
                    "app": { "id": 15368, "slug": "github-actions" }
                },
                {
                    "status": "queued",
                    "latest_check_runs_count": 0,
                    "app": { "id": 15368, "slug": "github-actions" }
                }
            ]
        })
        .to_string();
        let transport = Arc::new(RecordingBatchTransport {
            graphql_payload,
            rest_payload,
            graphql_calls: Mutex::new(0),
            rest_paths: Mutex::new(Vec::new()),
        });
        let client = GitHubClient::new(
            client::BudgetConfig::default(),
            Arc::clone(&transport) as Arc<dyn client::Transport>,
        );
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        let BatchOutcome::Fetched { pulls, .. } = client
            .batch_open_pulls(&repo, "github::follow_batch", Duration::from_secs(5))
            .unwrap()
        else {
            panic!("expected BatchOutcome::Fetched");
        };
        assert_eq!(pulls.len(), 2);
        assert!(!pulls[0].suites_checked);
        assert!(!pulls[1].suites_checked);

        let branch = said::Said::new("truncated-find".to_owned()).unwrap();
        let selector = ViewSelector::bare(&branch).unwrap();
        let CacheLookup::Hit(Some(found)) = cached_find_with(
            &client,
            Some(&repo),
            Some(&selector),
            None,
            Duration::from_secs(15),
        )
        .unwrap() else {
            panic!("PR 1 must hit cache and fall back to REST");
        };
        assert_eq!(
            found.pull_request.state,
            State::Open {
                draft: false,
                checks: Some(lune_protocol::github::Checks {
                    pending: 1,
                    failed: 0,
                    passed: 1,
                }),
                mergeability: Some(Mergeability::Mergeable),
            }
        );

        let follow_resolved = resolve_batch_pull_with(&client, pulls[1].clone()).unwrap();
        assert_eq!(
            follow_resolved.pull_request.state,
            State::Open {
                draft: false,
                checks: Some(lune_protocol::github::Checks {
                    pending: 1,
                    failed: 0,
                    passed: 1,
                }),
                mergeability: Some(Mergeability::Mergeable),
            }
        );

        let selector = ViewSelector::Pull(found.pull_request.number());
        let CacheLookup::Hit(Some(by_page)) = cached_find_with(
            &client,
            Some(&repo),
            Some(&selector),
            None,
            Duration::from_secs(15),
        )
        .unwrap() else {
            panic!("resolved suites must be cached by PR number")
        };
        assert_eq!(by_page, found);

        let old = &pulls[1].pulled;
        let page = &old.pull_request.page;
        client.cache_unfinished_suites(old, 2, Instant::now());
        assert_eq!(
            client
                .cached_pull_by_page(page, Duration::from_secs(15))
                .unwrap()
                .pulled,
            follow_resolved
        );
        client.invalidate_pull(page);
        client.cache_unfinished_suites(old, 2, Instant::now());
        assert!(
            client
                .cached_pull_by_page(page, Duration::from_secs(15))
                .is_none()
        );
        assert!(
            client
                .cached_pull_by_branch(&repo, &old.head_name, Duration::from_secs(15))
                .is_none()
        );

        assert_eq!(*transport.graphql_calls.lock().unwrap(), 1);
        let rest_paths = transport.rest_paths.lock().unwrap();
        assert_eq!(rest_paths.len(), 2);
        assert!(rest_paths[0].contains("/check-suites?per_page=100"));
        assert!(rest_paths[1].contains("/check-suites?per_page=100"));
    }

    fn make_worktrees_sharing_repo(
        count: usize,
        origin: &str,
    ) -> (tempfile::TempDir, OsDir, Vec<Dir>) {
        let root = tempfile::tempdir().unwrap();
        let main_path = root.path().join("main");
        fs::create_dir(&main_path).unwrap();
        crate::git::scratch(&main_path, &["init", "-q", "-b", "main"]).unwrap();
        crate::git::scratch(&main_path, &["config", "user.email", "test@example.com"]).unwrap();
        crate::git::scratch(&main_path, &["config", "user.name", "Test User"]).unwrap();
        crate::git::scratch(&main_path, &["remote", "add", "origin", origin]).unwrap();
        crate::git::scratch(&main_path, &["commit", "-q", "--allow-empty", "-m", "init"]).unwrap();
        let main_dir = Dir::parse(main_path.to_str().unwrap()).unwrap();
        let common = crate::git::common_dir(&main_dir).unwrap();
        let mut dirs = vec![main_dir];
        for idx in 1..count {
            let wt_path = root.path().join(format!("wt-{idx}"));
            let branch = format!("branch-{idx}");
            crate::git::scratch(
                &main_path,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &branch,
                    wt_path.to_str().unwrap(),
                ],
            )
            .unwrap();
            dirs.push(Dir::parse(wt_path.to_str().unwrap()).unwrap());
        }
        (root, common, dirs)
    }

    fn sample_pulled(n: u32, branch: &str) -> Pulled {
        let page = PullPage::parse(&format!("https://github.com/acme/widget/pull/{n}")).unwrap();
        let head = GitOid::parse(&format!("{n:040x}")).unwrap();
        Pulled {
            pull_request: PullRequest {
                page,
                state: State::Open {
                    draft: false,
                    checks: Some(lune_protocol::github::Checks {
                        pending: 0,
                        failed: 0,
                        passed: 1,
                    }),
                    mergeability: Some(Mergeability::Mergeable),
                },
                stale: false,
            },
            base_name: "main".to_owned(),
            head_name: branch.to_owned(),
            head,
            author: Some("lorenzo".to_owned()),
            head_repository: Some(RepositoryName::parse("github.com", "acme", "widget").unwrap()),
            mergeable: lune_domain::flows::Mergeable::Mergeable,
            merge_state: lune_domain::flows::MergeStateStatus::Clean,
            closes: Closes::default(),
            statuses_pending: false,
            title: None,
            posts: Vec::new(),
        }
    }

    #[test]
    fn repository_cache_deduplicates_worktrees_and_invalidates_on_mtime_ttl_and_retain() {
        let (_root, common, dirs) =
            make_worktrees_sharing_repo(8, "https://github.com/acme/widget.git");
        let expected = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        for dir in &dirs {
            assert_eq!(git_common_dir_fast(dir.as_path()), Some(common.clone()));
        }

        let cache = LocalRepositoryCache::new(Duration::from_secs(30), 8);
        let lookups = AtomicUsize::new(0);
        let lookup = |dir: &Dir, now| {
            cache.get_or_load_at(&common, now, || {
                lookups.fetch_add(1, Ordering::SeqCst);
                let raw = git::scratch(
                    dir,
                    &[
                        "config",
                        "--null",
                        "--get-regexp",
                        crate::links::REPOSITORY_CONFIG_KEYS,
                    ],
                )
                .unwrap();
                super::repository_from_config(std::str::from_utf8(&raw).unwrap())
            })
        };
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(5);
        for now in [t0, t1] {
            for dir in &dirs {
                assert_eq!(lookup(dir, now).as_ref(), Some(&expected));
            }
            assert_eq!(lookups.load(Ordering::SeqCst), 1);
        }

        crate::git::scratch(
            dirs[0].as_path(),
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/renamed.git",
            ],
        )
        .unwrap();
        let config_path = common.as_path().join("config");
        let next_mtime = ConfigStamp::read(&common)
            .unwrap()
            .modified
            .checked_add(Duration::from_secs(2))
            .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&config_path)
            .unwrap()
            .set_modified(next_mtime)
            .unwrap();

        let renamed = RepositoryName::parse("github.com", "acme", "renamed").unwrap();
        for dir in &dirs {
            assert_eq!(lookup(dir, t1).as_ref(), Some(&renamed));
        }
        assert_eq!(lookups.load(Ordering::SeqCst), 2);
        let expired = t1 + Duration::from_secs(30);
        assert_eq!(lookup(&dirs[0], expired).as_ref(), Some(&renamed));
        assert_eq!(lookups.load(Ordering::SeqCst), 3);
        cache.retain(|repository| repository != &common);
        assert_eq!(lookup(&dirs[0], expired), Some(renamed));
        assert_eq!(lookups.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn concurrent_lookups_share_success_but_retry_failed_and_evicted_entries() {
        let (_root, common, _) =
            make_worktrees_sharing_repo(1, "https://github.com/acme/widget.git");
        let cache = LocalRepositoryCache::new(Duration::from_secs(30), 1);
        let expected = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        let now = Instant::now();
        let failed = cache.get_or_load_at(&common, now, || super::LocalRepository::Uncached(None));
        assert_eq!(failed, None);
        let loads = AtomicUsize::new(0);
        let lookup = || {
            let repo = cache.get_or_load_at(&common, now, || {
                loads.fetch_add(1, Ordering::SeqCst);
                super::LocalRepository::Shared(Some(expected.clone()))
            });
            assert_eq!(repo.as_ref(), Some(&expected));
        };
        thread::scope(|scope| {
            for _ in 0..ASKS_AT_ONCE {
                scope.spawn(lookup);
            }
        });
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        let (_other, other, _) =
            make_worktrees_sharing_repo(1, "https://github.com/acme/other.git");
        let name = RepositoryName::parse("github.com", "acme", "other").unwrap();
        assert_eq!(
            cache.get_or_load_at(&other, now, || {
                super::LocalRepository::Shared(Some(name.clone()))
            }),
            Some(name)
        );
        lookup();
        assert_eq!(loads.load(Ordering::SeqCst), 2);
        cache.retain(|_| false);
        let loaded = cache.get_or_load_at(&common, now, || {
            cache.retain(|_| false);
            super::LocalRepository::Shared(Some(expected.clone()))
        });
        assert_eq!(loaded.as_ref(), Some(&expected));
        lookup();
        assert_eq!(loads.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn fast_lookup_defers_to_git_on_ambiguous_or_oversized_metadata() {
        let (root, common, dirs) =
            make_worktrees_sharing_repo(1, "https://github.com/acme/widget.git");
        let nested = dirs[0].as_path().join("nested");
        fs::create_dir(&nested).unwrap();
        assert_eq!(git_common_dir_fast(&nested), None);
        let pointer = nested.join(".git");
        let gitdir = common.as_str();
        fs::write(&pointer, format!("gitdir:{gitdir}\n")).unwrap();
        assert_eq!(git_common_dir_fast(&nested), None);
        fs::write(
            &pointer,
            format!(
                "gitdir: {gitdir} {}\n",
                " ".repeat(super::GIT_POINTER_BYTES_MAX)
            ),
        )
        .unwrap();
        assert_eq!(git_common_dir_fast(&nested), None);
        fs::write(&pointer, "gitdir: ../.git\n").unwrap();
        assert_eq!(git_common_dir_fast(&nested).as_ref(), Some(&common));
        let marker = common.as_path().join("commondir");
        fs::write(&marker, "").unwrap();
        assert_eq!(git_common_dir_fast(&nested), None);
        fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(root.path().join("missing"), &marker).unwrap();
        assert_eq!(git_common_dir_fast(&nested), None);
    }

    #[test]
    fn linked_worktrees_can_resolve_different_remotes() {
        let (_root, common, dirs) =
            make_worktrees_sharing_repo(2, "https://github.com/acme/widget.git");
        git::scratch(&dirs[0], &["remote", "remove", "origin"]).unwrap();
        git::scratch(&dirs[0], &["config", "extensions.worktreeConfig", "true"]).unwrap();
        for (dir, name) in dirs.iter().zip(["first", "second"]) {
            let url = format!("https://github.com/acme/{name}.git");
            git::scratch(dir, &["config", "--worktree", "remote.origin.url", &url]).unwrap();
        }
        for (dir, name) in dirs.iter().zip(["first", "second"]) {
            let expected = RepositoryName::parse("github.com", "acme", name).unwrap();
            assert_eq!(
                super::local_repository_in(&common, dir),
                Some(expected.clone())
            );
            assert_eq!(super::local_repository(dir), Some(expected));
        }
    }

    #[test]
    fn conditional_remotes_do_not_leak_between_branches() {
        let (root, common, dirs) =
            make_worktrees_sharing_repo(2, "https://github.com/acme/widget.git");
        git::scratch(&dirs[0], &["remote", "remove", "origin"]).unwrap();
        let include = root.path().join("branch-config");
        fs::write(
            &include,
            "[remote \"origin\"]\nurl = https://github.com/acme/other.git\n",
        )
        .unwrap();
        git::scratch(
            &dirs[0],
            &[
                "config",
                "includeIf.onbranch:branch-1.path",
                include.to_str().unwrap(),
            ],
        )
        .unwrap();
        let other = RepositoryName::parse("github.com", "acme", "other").unwrap();
        assert_eq!(super::local_repository(&dirs[1]), Some(other));
        assert_eq!(super::local_repository_in(&common, &dirs[0]), None);
    }

    #[test]
    fn repository_cache_caches_empty_and_non_github_repos_until_config_changes() {
        let (_root, common, dirs) =
            make_worktrees_sharing_repo(2, "https://github.com/acme/widget.git");
        git::scratch(&dirs[0], &["remote", "remove", "origin"]).unwrap();

        let cache = LocalRepositoryCache::new(Duration::from_secs(30), 8);
        let lookups = AtomicUsize::new(0);
        let lookup = |dir: &Dir, now| {
            cache.get_or_load_at(&common, now, || {
                lookups.fetch_add(1, Ordering::SeqCst);
                super::uncached_local_repository(dir)
            })
        };
        let t0 = Instant::now();
        assert_eq!(lookup(&dirs[0], t0), None);
        assert_eq!(lookup(&dirs[1], t0), None);
        assert_eq!(lookups.load(Ordering::SeqCst), 1);

        let bump_config = |common: &OsDir| {
            let config_path = common.as_path().join("config");
            let next_mtime = ConfigStamp::read(common)
                .unwrap()
                .modified
                .checked_add(Duration::from_secs(2))
                .unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&config_path)
                .unwrap()
                .set_modified(next_mtime)
                .unwrap();
        };

        git::scratch(
            &dirs[0],
            &[
                "remote",
                "add",
                "origin",
                "https://ghe.example.com/acme/widget.git",
            ],
        )
        .unwrap();
        bump_config(&common);
        assert_eq!(lookup(&dirs[0], t0), None);
        assert_eq!(lookup(&dirs[1], t0), None);
        assert_eq!(lookups.load(Ordering::SeqCst), 2);

        git::scratch(
            &dirs[0],
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/widget.git",
            ],
        )
        .unwrap();
        bump_config(&common);
        let expected = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        assert_eq!(lookup(&dirs[0], t0), Some(expected));
        assert_eq!(lookups.load(Ordering::SeqCst), 3);

        let (cond_root, cond_common, cond_dirs) =
            make_worktrees_sharing_repo(2, "https://github.com/acme/widget.git");
        git::scratch(&cond_dirs[0], &["remote", "remove", "origin"]).unwrap();
        let include = cond_root.path().join("branch-config");
        fs::write(
            &include,
            "[remote \"origin\"]\nurl = https://github.com/acme/other.git\n",
        )
        .unwrap();
        git::scratch(
            &cond_dirs[0],
            &[
                "config",
                "includeIf.onbranch:branch-1.path",
                include.to_str().unwrap(),
            ],
        )
        .unwrap();
        let cond_lookups = AtomicUsize::new(0);
        let cond_lookup = |dir: &Dir| {
            cache.get_or_load_at(&cond_common, t0, || {
                cond_lookups.fetch_add(1, Ordering::SeqCst);
                super::uncached_local_repository(dir)
            })
        };
        assert_eq!(cond_lookup(&cond_dirs[0]), None);
        assert_eq!(cond_lookup(&cond_dirs[0]), None);
        assert_eq!(cond_lookups.load(Ordering::SeqCst), 2);
        let other = RepositoryName::parse("github.com", "acme", "other").unwrap();
        assert_eq!(cond_lookup(&cond_dirs[1]), Some(other));

        let (_wt_root, wt_common, wt_dirs) =
            make_worktrees_sharing_repo(2, "https://github.com/acme/widget.git");
        git::scratch(&wt_dirs[0], &["remote", "remove", "origin"]).unwrap();
        git::scratch(
            &wt_dirs[0],
            &["config", "extensions.worktreeConfig", "true"],
        )
        .unwrap();
        git::scratch(
            &wt_dirs[1],
            &[
                "config",
                "--worktree",
                "remote.origin.url",
                "https://github.com/acme/worktree-only.git",
            ],
        )
        .unwrap();
        let wt_lookups = AtomicUsize::new(0);
        let wt_lookup = |dir: &Dir| {
            cache.get_or_load_at(&wt_common, t0, || {
                wt_lookups.fetch_add(1, Ordering::SeqCst);
                super::uncached_local_repository(dir)
            })
        };
        assert_eq!(wt_lookup(&wt_dirs[0]), None);
        assert_eq!(wt_lookup(&wt_dirs[0]), None);
        assert_eq!(wt_lookups.load(Ordering::SeqCst), 2);
        let wt_only = RepositoryName::parse("github.com", "acme", "worktree-only").unwrap();
        assert_eq!(wt_lookup(&wt_dirs[1]), Some(wt_only));
    }

    #[test]
    fn follow_batches_share_only_the_available_slots() {
        let allocate = |counts: &[usize], slots| {
            let groups = counts
                .iter()
                .enumerate()
                .map(|(index, &count)| {
                    let key = format!("repo-{index}");
                    let repo = RepositoryName::parse("github.com", "acme", &key).unwrap();
                    let common = OsDir::parse(&format!("/tmp/{key}/.git")).unwrap();
                    let branches = (0..count)
                        .map(|n| (common.clone(), said::Said::new(format!("b-{n}")).unwrap()))
                        .collect();
                    (key, (repo, branches))
                })
                .collect();
            super::allocate_batches(groups, slots)
                .map(|(_, _, workers)| workers)
                .collect::<Vec<_>>()
        };
        assert_eq!(allocate(&[1, 8], ASKS_AT_ONCE), [ASKS_AT_ONCE]);
        assert_eq!(allocate(&[8, 8], 4), [2, 2]);
        assert_eq!(allocate(&[8, 8], 3), [2, 1]);
        assert_eq!(allocate(&[8, 8, 8], 2), [1, 1]);
        assert_eq!(allocate(&[8], 0), Vec::<usize>::new());
    }

    #[derive(Default)]
    struct Concurrency {
        active: AtomicUsize,
        peak: AtomicUsize,
    }

    impl Concurrency {
        fn meet(&self, workers: usize) {
            let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(current, Ordering::SeqCst);
            lune_waits::eventually("all batch workers started", || {
                (self.peak.load(Ordering::SeqCst) >= workers).then_some(())
            });
            self.active.fetch_sub(1, Ordering::SeqCst);
        }

        fn check(&self, workers: usize) {
            assert_eq!(self.peak.load(Ordering::SeqCst), workers);
            assert_eq!(self.active.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn batch_check_suite_follow_ups_run_concurrently_up_to_asks_at_once() {
        struct SuitesTransport {
            graphql_payload: String,
            rest_payload: String,
            concurrency: Concurrency,
            rest_calls: AtomicUsize,
        }

        impl client::Transport for SuitesTransport {
            fn execute(
                &self,
                request: &client::RestRequest<'_>,
                _limit: Duration,
            ) -> Result<client::RawResponse, String> {
                match request {
                    client::RestRequest::GraphQl { .. } => Ok(client::RawResponse {
                        status: Some(200),
                        headers: client::ResponseHeaders::default(),
                        body: self.graphql_payload.as_bytes().to_vec(),
                        stderr: Vec::new(),
                        success: true,
                    }),
                    client::RestRequest::Get { .. } => {
                        self.concurrency.meet(ASKS_AT_ONCE);
                        self.rest_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(client::RawResponse {
                            status: Some(200),
                            headers: client::ResponseHeaders::default(),
                            body: self.rest_payload.as_bytes().to_vec(),
                            stderr: Vec::new(),
                            success: true,
                        })
                    }
                }
            }
        }

        let count = ASKS_AT_ONCE * 2;
        let nodes: Vec<serde_json::Value> = (1..=u32::try_from(count).unwrap())
            .map(|n| {
                batch_pr_node(
                    n,
                    &format!("suite-{n}"),
                    &serde_json::json!({
                        "totalCount": 2,
                        "pageInfo": { "hasNextPage": true },
                        "nodes": [{
                            "status": "COMPLETED",
                            "app": { "databaseId": 15368, "slug": "github-actions" },
                            "checkRuns": { "totalCount": 1 }
                        }]
                    }),
                )
            })
            .collect();
        let graphql_payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": nodes
                    }
                }
            }
        })
        .to_string();
        let rest_payload = serde_json::json!({
            "total_count": 2,
            "check_suites": [
                {
                    "status": "completed",
                    "latest_check_runs_count": 1,
                    "app": { "id": 15368, "slug": "github-actions" }
                },
                {
                    "status": "queued",
                    "latest_check_runs_count": 0,
                    "app": { "id": 15368, "slug": "github-actions" }
                }
            ]
        })
        .to_string();
        let transport = Arc::new(SuitesTransport {
            graphql_payload,
            rest_payload,
            concurrency: Concurrency::default(),
            rest_calls: AtomicUsize::new(0),
        });
        let client = GitHubClient::new(
            client::BudgetConfig::default(),
            Arc::clone(&transport) as Arc<dyn client::Transport>,
        );
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        let common = OsDir::parse("/tmp/acme-widget/.git").unwrap();
        let dir = Dir::parse("/tmp/acme-widget").unwrap();
        let tasks: Vec<BatchBranchTask> = (1..=count)
            .map(|n| BatchBranchTask {
                branch: (
                    common.clone(),
                    said::Said::new(format!("suite-{n}")).unwrap(),
                ),
                dir: dir.clone(),
                head_was: Some(GitOid::parse(&format!("{n:040x}")).unwrap()),
                had_known_pr: true,
            })
            .collect();
        let forks = Forks::default();
        let (answer_tx, answer_rx) = mpsc::channel();
        let (wake_tx, _wake_rx) = mpsc::sync_channel(count * 2);
        let (fetches, woke) = fetches::Wake::test_wake();

        execute_follow_batch(
            &client,
            &repo,
            tasks,
            ASKS_AT_ONCE,
            &forks,
            (&answer_tx, &wake_tx),
            &fetches,
            |_, _| panic!("matched PRs must not fall back to view"),
        );

        assert_eq!(woke(), Vec::new());
        assert_eq!(transport.rest_calls.load(Ordering::SeqCst), count);
        transport.concurrency.check(ASKS_AT_ONCE);

        let mut seen = BTreeMap::new();
        for _ in 0..count {
            let Answered::Pull { branch, said } = answer_rx.try_recv().unwrap() else {
                panic!("expected Answered::Pull");
            };
            let Ok(Answer::Stayed(Some(pulled))) = *said else {
                panic!("expected matched pull request");
            };
            assert_eq!(
                pulled.pull_request.state,
                State::Open {
                    draft: false,
                    checks: Some(lune_protocol::github::Checks {
                        pending: 1,
                        failed: 0,
                        passed: 1,
                    }),
                    mergeability: Some(Mergeability::Mergeable),
                }
            );
            seen.insert(
                branch.1.as_str().to_owned(),
                pulled.pull_request.number().get(),
            );
        }
        assert_eq!(seen.len(), count);
    }

    #[test]
    fn batch_immediate_matches_deliver_before_parallel_fallback_views_and_unsupported_matches() {
        struct UnsupportedTransport;

        impl client::Transport for UnsupportedTransport {
            fn execute(
                &self,
                _request: &client::RestRequest<'_>,
                _limit: Duration,
            ) -> Result<client::RawResponse, String> {
                Ok(client::RawResponse {
                    status: Some(404),
                    headers: client::ResponseHeaders::default(),
                    body: Vec::new(),
                    stderr: b"HTTP 404: Not Found".to_vec(),
                    success: false,
                })
            }
        }

        let immediate_count = 2usize;
        let fallback_count = ASKS_AT_ONCE * 2;
        let nodes: Vec<serde_json::Value> = (1..=u32::try_from(immediate_count).unwrap())
            .map(|n| {
                batch_pr_node(
                    n,
                    &format!("direct-{n}"),
                    &serde_json::json!({
                        "totalCount": 1,
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "status": "COMPLETED",
                            "app": { "databaseId": 15368, "slug": "github-actions" },
                            "checkRuns": { "totalCount": 1 }
                        }]
                    }),
                )
            })
            .collect();
        let graphql_payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": true },
                        "nodes": nodes
                    }
                }
            }
        })
        .to_string();
        let transport = Arc::new(RecordingBatchTransport {
            graphql_payload,
            rest_payload: r#"{"total_count":0,"check_suites":[]}"#.to_owned(),
            graphql_calls: Mutex::new(0),
            rest_paths: Mutex::new(Vec::new()),
        });
        let client = GitHubClient::new(
            client::BudgetConfig::default(),
            Arc::clone(&transport) as Arc<dyn client::Transport>,
        );
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        let root = tempfile::tempdir().unwrap();
        let dir = Dir::parse(root.path().to_str().unwrap()).unwrap();
        let common = OsDir::from(&dir);
        let unsupported = GitHubClient::new(
            client::BudgetConfig::default(),
            Arc::new(UnsupportedTransport),
        );

        for (client, caller, direct, workers) in [
            (
                &client,
                "github::follow_batch_fallback",
                immediate_count,
                ASKS_AT_ONCE,
            ),
            (&unsupported, "github::follow", 0, 2),
        ] {
            let names = (1..=fallback_count)
                .map(|n| format!("fallback-{n}"))
                .chain((1..=direct).map(|n| format!("direct-{n}")));
            let tasks = names
                .clone()
                .map(|name| BatchBranchTask {
                    branch: (common.clone(), said::Said::new(name).unwrap()),
                    dir: dir.clone(),
                    head_was: None,
                    had_known_pr: false,
                })
                .collect();
            let (answer_tx, answer_rx) = mpsc::channel();
            let (wake_tx, wake_rx) = mpsc::sync_channel(fallback_count + direct);
            let (fetches, woke) = fetches::Wake::test_wake();
            let concurrency = Concurrency::default();
            execute_follow_batch(
                client,
                &repo,
                tasks,
                workers,
                &Forks::default(),
                (&answer_tx, &wake_tx),
                &fetches,
                |task, observed| {
                    assert_eq!(observed, caller);
                    concurrency.meet(workers);
                    let branch = task.branch.1.as_str();
                    let num: u32 = branch.strip_prefix("fallback-").unwrap().parse().unwrap();
                    Ok(Answer::Stayed(Some(sample_pulled(100 + num, branch))))
                },
            );
            concurrency.check(workers);
            let mut seen = BTreeMap::new();
            for (index, answer) in answer_rx.try_iter().enumerate() {
                let Answered::Pull { branch, said } = answer else {
                    panic!("expected a pull response");
                };
                let Ok(Answer::Stayed(Some(pulled))) = *said else {
                    panic!("expected a pull request");
                };
                assert_eq!(branch.0, common);
                assert_eq!(branch.1.as_str(), pulled.head_name);
                assert_eq!(branch.1.as_str().starts_with("direct-"), index < direct);
                assert!(
                    seen.insert(pulled.head_name, pulled.pull_request.number().get())
                        .is_none()
                );
            }
            assert_eq!(seen.len(), fallback_count + direct);
            for n in 1..=u32::try_from(fallback_count).unwrap() {
                assert_eq!(seen[&format!("fallback-{n}")].get(), 100 + n);
            }
            assert_eq!(wake_rx.try_iter().count(), seen.len());
            let mut heads: Vec<_> = woke()
                .into_iter()
                .map(|(at, name)| {
                    assert_eq!(at, dir);
                    name.as_str().to_owned()
                })
                .collect();
            heads.sort();
            let mut expected: Vec<_> = names.collect();
            expected.sort();
            assert_eq!(heads, expected);
        }
    }

    #[test]
    fn hundred_worktrees_with_merged_pull_requests_cost_at_most_hundred_requests_a_day() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap()
        .with_finished(Duration::from_hours(24))
        .unwrap();

        let common = OsDir::parse("/tmp/acme-merged/.git").unwrap();
        let mut branches: BTreeMap<Dir, said::Said> = BTreeMap::new();
        for n in 1..=100_u32 {
            let dir = Dir::parse(&format!("/tmp/acme-merged/wt-{n}")).unwrap();
            let name = said::Said::new(format!("merged-{n}")).unwrap();
            branches.insert(dir, name);
        }

        let mut locations = Locations::new(rests);
        let mut asked: HashMap<super::Branch, super::Ask> = HashMap::new();
        let mut nudged: HashMap<super::Branch, super::Nudge> = HashMap::new();
        let start = Instant::now();
        let mut total_requests = 0usize;

        let step = Duration::from_mins(2);
        let day = Duration::from_hours(24);
        let mut passed = Duration::ZERO;
        while passed < day {
            let now = start + passed;
            let due = locations.polls(
                branches.clone(),
                &asked,
                now,
                |branch, ask| {
                    let super::Ask::Resting(rested) = ask else {
                        return None;
                    };
                    Some(next_of(
                        rested,
                        false,
                        nudged.get(branch).map(|nudge| nudge.at),
                        rests,
                    ))
                },
                |_| git::Common::Of(common.clone()),
            );
            for branch in due {
                nudged.remove(&branch);
                total_requests += 1;
                let number: u32 = branch
                    .1
                    .as_str()
                    .strip_prefix("merged-")
                    .unwrap()
                    .parse()
                    .unwrap();
                let pr = pull("acme/repo", number, State::Merged);
                let was = asked.remove(&branch).and_then(super::Ask::into_asked);
                let next =
                    super::answered_at(was, Ok(Answer::Stayed(Some(pulled(pr)))), rests, now);
                assert_eq!(next.rest, rests.finished());
                asked.insert(branch, super::Ask::Resting(next));
            }
            passed += step;
        }

        assert_eq!(
            total_requests, 100,
            "100 merged worktrees over a full day must cost at most 100 requests"
        );

        let moved_dir = Dir::parse("/tmp/acme-merged/wt-7").unwrap();
        let mid_day = start + Duration::from_hours(3);
        super::nudge_dir(&mut nudged, &locations.on, &moved_dir, mid_day);
        let due_after_nudge = locations.polls(
            branches.clone(),
            &asked,
            mid_day,
            |branch, ask| {
                let super::Ask::Resting(rested) = ask else {
                    return None;
                };
                Some(next_of(
                    rested,
                    false,
                    nudged.get(branch).map(|nudge| nudge.at),
                    rests,
                ))
            },
            |_| git::Common::Of(common.clone()),
        );
        assert_eq!(due_after_nudge.len(), 1);
        assert_eq!(due_after_nudge[0].1.as_str(), "merged-7");

        nudged.clear();
        let next_day = start + day;
        let due_next_day = locations.polls(
            branches,
            &asked,
            next_day,
            |branch, ask| {
                let super::Ask::Resting(rested) = ask else {
                    return None;
                };
                Some(next_of(
                    rested,
                    false,
                    nudged.get(branch).map(|nudge| nudge.at),
                    rests,
                ))
            },
            |_| git::Common::Of(common.clone()),
        );
        assert_eq!(
            due_next_day.len(),
            100,
            "finished pull requests re-check once a day in case one was reopened"
        );
    }

    #[test]
    fn streamed_prioritizes_landing_flows_ahead_of_watched_pull_requests() {
        let common = OsDir::parse("/tmp/acme-prio/.git").unwrap();
        let dir = Dir::parse("/tmp/acme-prio").unwrap();
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap();
        let pending_pr = pull(
            "acme/repo",
            1,
            open_state(
                Some(Checks {
                    pending: 1,
                    failed: 0,
                    passed: 0,
                }),
                None,
            ),
        );
        let settled_pr = pull("acme/repo", 2, open_state(None, None));
        let landing_pr = PullPage::parse("https://github.com/acme/repo/pull/3").unwrap();
        let waiting_pr = PullPage::parse("https://github.com/acme/repo/pull/4").unwrap();
        let review_pr = PullPage::parse("https://github.com/acme/repo/pull/5").unwrap();

        let b1 = (common.clone(), said::Said::new("b1".to_owned()).unwrap());
        let b2 = (common, said::Said::new("b2".to_owned()).unwrap());
        let on = BTreeMap::from([(b1.clone(), vec![dir.clone()]), (b2.clone(), vec![dir])]);
        let asked = HashMap::from([
            (
                b1,
                super::Ask::Resting(answered(
                    None,
                    Ok(Answer::Stayed(Some(pulled(pending_pr.clone())))),
                    rests,
                )),
            ),
            (
                b2,
                super::Ask::Resting(answered(
                    None,
                    Ok(Answer::Stayed(Some(pulled(settled_pr.clone())))),
                    rests,
                )),
            ),
        ]);
        let wanted = super::streamed(
            &on,
            &asked,
            std::slice::from_ref(&review_pr),
            &[
                (landing_pr.clone(), true),
                (waiting_pr.clone(), false),
                (settled_pr.page.clone(), true),
            ],
        );
        let by_url: HashMap<&str, super::Priority> = wanted
            .iter()
            .map(|item| (item.page.url(), item.priority))
            .collect();
        assert_eq!(by_url[landing_pr.url()], super::Priority::Landing);
        assert_eq!(by_url[settled_pr.page.url()], super::Priority::Landing);
        assert_eq!(by_url[waiting_pr.url()], super::Priority::FlowWaiting);
        assert_eq!(
            by_url[pending_pr.page.url()],
            super::Priority::PendingChecks
        );
        assert_eq!(by_url[review_pr.url()], super::Priority::Watched);
    }

    #[test]
    fn nudge_on_switched_branch_wakes_new_finished_branch_without_nudging_old() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap()
        .with_finished(Duration::from_hours(24))
        .unwrap();
        let common = OsDir::parse("/tmp/acme-switch/.git").unwrap();
        let dir_a = Dir::parse("/tmp/acme-switch/wt-a").unwrap();
        let dir_b = Dir::parse("/tmp/acme-switch/wt-b").unwrap();
        let old_name = said::Said::new("old-branch".to_owned()).unwrap();
        let new_name = said::Said::new("merged-branch".to_owned()).unwrap();
        let old_branch = (common.clone(), old_name.clone());
        let new_branch = (common.clone(), new_name.clone());
        let start = Instant::now();

        let mut locations = Locations::new(rests);
        let mut asked = HashMap::from([
            (
                old_branch.clone(),
                super::Ask::Resting(super::answered_at(
                    None,
                    Ok(Answer::Stayed(Some(pulled(pull(
                        "acme/repo",
                        1,
                        open_state(None, None),
                    ))))),
                    rests,
                    start,
                )),
            ),
            (
                new_branch.clone(),
                super::Ask::Resting(super::answered_at(
                    None,
                    Ok(Answer::Stayed(Some(pulled(pull(
                        "acme/repo",
                        2,
                        State::Merged,
                    ))))),
                    rests,
                    start,
                )),
            ),
        ]);
        let initial_branches = BTreeMap::from([
            (dir_a.clone(), old_name.clone()),
            (dir_b.clone(), new_name.clone()),
        ]);
        let _ = locations.polls(
            initial_branches,
            &asked,
            start,
            |_, ask| {
                let super::Ask::Resting(rested) = ask else {
                    return None;
                };
                Some(next_of(rested, false, None, rests))
            },
            |_| git::Common::Of(common.clone()),
        );

        let now = start + Duration::from_secs(30);
        let switched_branches =
            BTreeMap::from([(dir_a.clone(), new_name.clone()), (dir_b, new_name)]);
        let mut nudged: HashMap<super::Branch, super::Nudge> = HashMap::new();
        super::nudge_matching_dir(
            &mut nudged,
            &locations.on,
            &switched_branches,
            &asked,
            &dir_a,
            now,
            super::NudgeScope::Any,
        );
        assert!(
            !nudged.contains_key(&old_branch),
            "switching branches must not nudge the previous branch"
        );
        let mut due = locations.polls(
            switched_branches,
            &asked,
            now,
            |branch, ask| {
                let super::Ask::Resting(rested) = ask else {
                    return None;
                };
                Some(next_of(
                    rested,
                    false,
                    nudged.get(branch).map(|nudge| nudge.at),
                    rests,
                ))
            },
            |_| git::Common::Of(common.clone()),
        );
        super::nudge_after_update(
            &mut nudged,
            &mut due,
            &locations.on,
            &asked,
            &dir_a,
            now,
            super::NudgeScope::Any,
        );
        assert!(!nudged.contains_key(&old_branch));
        assert_eq!(nudged.get(&new_branch), Some(&super::Nudge::refresh(now)));
        assert!(due.contains(&new_branch));
        asked.clear();
    }

    #[test]
    fn head_move_nudges_finished_branch_without_nudging_open_branch_or_marking_event() {
        let rests = Rests::try_new(
            Duration::from_secs(15),
            Duration::from_mins(2),
            Duration::from_mins(10),
        )
        .unwrap()
        .with_finished(Duration::from_hours(24))
        .unwrap();
        let common = OsDir::parse("/tmp/acme-head-move/.git").unwrap();
        let open_dir = Dir::parse("/tmp/acme-head-move/open").unwrap();
        let finished_dir = Dir::parse("/tmp/acme-head-move/finished").unwrap();
        let open_name = said::Said::new("open-branch".to_owned()).unwrap();
        let finished_name = said::Said::new("merged-branch".to_owned()).unwrap();
        let open_branch = (common.clone(), open_name.clone());
        let finished_branch = (common.clone(), finished_name.clone());
        let start = Instant::now();

        let mut locations = Locations::new(rests);
        let asked = HashMap::from([
            (
                open_branch.clone(),
                super::Ask::Resting(super::answered_at(
                    None,
                    Ok(Answer::Stayed(Some(pulled(pull(
                        "acme/repo",
                        1,
                        open_state(None, None),
                    ))))),
                    rests,
                    start,
                )),
            ),
            (
                finished_branch.clone(),
                super::Ask::Resting(super::answered_at(
                    None,
                    Ok(Answer::Stayed(Some(pulled(pull(
                        "acme/repo",
                        2,
                        State::Merged,
                    ))))),
                    rests,
                    start,
                )),
            ),
        ]);
        let branches = BTreeMap::from([
            (open_dir.clone(), open_name),
            (finished_dir.clone(), finished_name),
        ]);
        let _ = locations.polls(
            branches.clone(),
            &asked,
            start,
            |_, ask| {
                let super::Ask::Resting(rested) = ask else {
                    return None;
                };
                Some(next_of(rested, false, None, rests))
            },
            |_| git::Common::Of(common.clone()),
        );

        let now = start + Duration::from_secs(30);
        let mut nudged: HashMap<super::Branch, super::Nudge> = HashMap::new();
        assert!(!super::nudge_matching_dir(
            &mut nudged,
            &locations.on,
            &branches,
            &asked,
            &open_dir,
            now,
            super::NudgeScope::FinishedOnly,
        ));
        assert!(super::nudge_matching_dir(
            &mut nudged,
            &locations.on,
            &branches,
            &asked,
            &finished_dir,
            now,
            super::NudgeScope::FinishedOnly,
        ));
        let mut due = locations.polls(
            branches,
            &asked,
            now,
            |branch, ask| {
                let super::Ask::Resting(rested) = ask else {
                    return None;
                };
                Some(next_of(
                    rested,
                    false,
                    nudged.get(branch).map(|nudge| nudge.at),
                    rests,
                ))
            },
            |_| git::Common::Of(common.clone()),
        );
        assert!(!super::nudge_after_update(
            &mut nudged,
            &mut due,
            &locations.on,
            &asked,
            &open_dir,
            now,
            super::NudgeScope::FinishedOnly,
        ));
        assert!(!nudged.contains_key(&open_branch));
        assert!(!due.contains(&open_branch));
        assert_eq!(
            nudged.get(&finished_branch),
            Some(&super::Nudge::refresh(now))
        );
        assert!(due.contains(&finished_branch));

        let later = now + Duration::from_secs(5);
        assert_eq!(
            super::Nudge::event(later).merge(super::Nudge::refresh(now)),
            super::Nudge::event(now)
        );
        assert_eq!(
            super::Nudge::refresh(now).merge(super::Nudge::event(later)),
            super::Nudge::event(now)
        );
        assert_eq!(
            super::Nudge::refresh(later).merge(super::Nudge::refresh(now)),
            super::Nudge::refresh(now)
        );
    }

    #[test]
    fn pull_posts_keep_only_human_writers_ignore_bots_own_posts_and_never_leak_body() {
        let json = r#"{
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/owner/repo/pull/42",
            "baseRefName": "main",
            "headRefName": "feat",
            "headRefOid": "abcabcabcabcabcabcabcabcabcabcabcabcabca",
            "comments": [
                {
                    "id": "IC_owner",
                    "url": "https://github.com/owner/repo/pull/42#issuecomment-1",
                    "createdAt": "2027-01-02T10:00:00Z",
                    "authorAssociation": "OWNER",
                    "author": { "__typename": "User", "login": "alice" },
                    "body": "SECRET_COMMENT_BODY_DO_NOT_LEAK"
                },
                {
                    "id": "IC_bot_type",
                    "url": "https://github.com/owner/repo/pull/42#issuecomment-2",
                    "createdAt": "2027-01-02T10:01:00Z",
                    "authorAssociation": "COLLABORATOR",
                    "author": { "__typename": "Bot", "login": "helper" },
                    "body": "bot comment"
                },
                {
                    "id": "IC_bot_login",
                    "url": "https://github.com/owner/repo/pull/42#issuecomment-3",
                    "createdAt": "2027-01-02T10:02:00Z",
                    "authorAssociation": "COLLABORATOR",
                    "author": { "login": "app/dependabot" },
                    "body": "app bot comment"
                },
                {
                    "id": "IC_bot_suffix",
                    "url": "https://github.com/owner/repo/pull/42#issuecomment-4",
                    "createdAt": "2027-01-02T10:02:30Z",
                    "authorAssociation": "MEMBER",
                    "author": { "login": "codecov[bot]" },
                    "body": "suffix bot comment"
                },
                {
                    "id": "IC_non_writer",
                    "url": "https://github.com/owner/repo/pull/42#issuecomment-5",
                    "createdAt": "2027-01-02T10:03:00Z",
                    "authorAssociation": "CONTRIBUTOR",
                    "author": { "__typename": "User", "login": "outsider" },
                    "body": "drive-by comment"
                }
            ],
            "reviews": [
                {
                    "id": "PRR_collab",
                    "url": "https://github.com/owner/repo/pull/42#pullrequestreview-10",
                    "state": "CHANGES_REQUESTED",
                    "submittedAt": "2027-01-02T10:04:00Z",
                    "authorAssociation": "COLLABORATOR",
                    "author": { "__typename": "User", "login": "bob" },
                    "body": "SECRET_REVIEW_BODY_DO_NOT_LEAK"
                },
                {
                    "id": "PRR_pending",
                    "url": "https://github.com/owner/repo/pull/42#pullrequestreview-11",
                    "state": "PENDING",
                    "submittedAt": "2027-01-02T10:05:00Z",
                    "authorAssociation": "OWNER",
                    "author": { "__typename": "User", "login": "alice" },
                    "body": "draft review"
                },
                {
                    "id": "PRR_own",
                    "url": "https://github.com/owner/repo/pull/42#pullrequestreview-12",
                    "state": "COMMENTED",
                    "submittedAt": "2027-01-02T10:06:00Z",
                    "authorAssociation": "OWNER",
                    "author": { "__typename": "User", "login": "alice" },
                    "body": "ACK abc"
                }
            ]
        }"#;
        let parsed = parse(json.as_bytes()).unwrap();
        assert_eq!(parsed.posts.len(), 3);
        assert_eq!(parsed.posts[0].author, "alice");
        assert_eq!(parsed.posts[0].kind, super::PullPostKind::Comment);
        assert_eq!(parsed.posts[1].author, "bob");
        assert_eq!(parsed.posts[1].kind, super::PullPostKind::Review);
        assert_eq!(parsed.posts[2].id, "PRR_own");

        let was = Known::Pull {
            pull: parsed.pull_request.clone(),
            posts: Vec::new(),
        };
        let now = Known::Pull {
            pull: parsed.pull_request.clone(),
            posts: parsed.posts.clone(),
        };
        let changes =
            super::pull_changes_checking_own(Some(&was), Some(&now), |post| post.id == "PRR_own");
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].kind, Kind::PrCommented);
        assert_eq!(changes[1].kind, Kind::PrReviewed);

        let repo = OsDir::parse("/tmp/repo").unwrap();
        let branch = (repo, said::Said::new("feat".to_owned()).unwrap());
        let dir = Dir::parse("/tmp/repo/feat").unwrap();
        let mut pending = crate::orchestrators::store::PendingEvents::default();
        for change in &changes {
            let noted = change.noted(&branch, Some(&dir)).project("lune");
            let event = crate::orchestrators::pacer::pending_event_from_noted(
                &noted,
                std::time::UNIX_EPOCH + Duration::from_secs(1_765_000_000),
            )
            .unwrap();
            pending.push(event);
        }
        let prompt = crate::orchestrators::pacer::format_pass_prompt(&pending);
        assert!(
            prompt.contains(
                "pr comment by alice: https://github.com/owner/repo/pull/42#issuecomment-1"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "pr review by bob: https://github.com/owner/repo/pull/42#pullrequestreview-10"
            ),
            "{prompt}"
        );
        assert!(
            !prompt.contains("SECRET_COMMENT_BODY_DO_NOT_LEAK"),
            "{prompt}"
        );
        assert!(
            !prompt.contains("SECRET_REVIEW_BODY_DO_NOT_LEAK"),
            "{prompt}"
        );
        assert!(!prompt.contains("pullrequestreview-12"), "{prompt}");
    }

    #[test]
    fn deleted_recent_comment_does_not_resurface_older_comment() {
        let open = pull("owner/repo", 9, open_state(None, None));
        let post = |id: &str, secs: u64| super::PullPost {
            kind: super::PullPostKind::Comment,
            id: id.to_owned(),
            author: "alice".to_owned(),
            url: format!("https://github.com/owner/repo/pull/9#issuecomment-{secs}"),
            created_at: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        };
        let was = Known::Pull {
            pull: open.clone(),
            posts: vec![post("c2", 200), post("c3", 300)],
        };
        let now = Known::Pull {
            pull: open,
            posts: vec![post("c1", 100), post("c2", 200)],
        };
        let changes = super::pull_changes_checking_own(Some(&was), Some(&now), |_| false);
        assert!(changes.is_empty(), "{changes:?}");
    }

    #[test]
    fn post_url_validation_rejects_empty_or_non_identifier_fragments() {
        let page = PullPage::parse("https://github.com/owner/repo/pull/9").unwrap();
        assert_eq!(
            super::validated_post_url(
                Some("https://github.com/owner/repo/pull/9#issuecomment-42"),
                &page,
            ),
            "https://github.com/owner/repo/pull/9#issuecomment-42"
        );
        for bad in [
            "https://github.com/owner/repo/pull/9#",
            "https://github.com/owner/repo/pull/9#evil?foo=bar",
            "https://github.com/owner/repo/pull/9#inject/path",
            "https://github.com/owner/repo/pull/9#bad%20frag",
        ] {
            assert_eq!(super::validated_post_url(Some(bad), &page), page.url());
            assert_eq!(
                super::parse_post_detail(&format!("by alice at {bad}"), None),
                None
            );
        }
    }
}

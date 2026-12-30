use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::hash::BuildHasher as _;
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{GitOid, ReviewContext};
use lune_domain::projects::Dir;
use lune_domain::review_watch::{
    OTHER_EVENTS_MAX, PrActivitySnapshot, PullActivityState, QUIET_WINDOW_SECS, SetHiddenOutcome,
    THREAD_ACTIVITIES_MAX, THREAD_ID_BYTES_MAX, ThreadActivity, WATCH_JSON_BYTES_MAX,
    WATCH_POLL_INTERVAL_SECS, WATCHED_PRS_MAX, WATCHED_REVIEWS_FILE, WatchEffect, WatchRegistry,
    WatchedPr,
};
use lune_domain::reviews::{ReviewMode, review_dir};
use lune_protocol::github::{GitHubPullPage, PullPage};
use lune_protocol::telemetry::parse_rfc3339_utc;
use serde::Deserialize;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::api;
use crate::core;
use crate::flows::{self, review_store, store};
use crate::git::{self, Git};
use crate::github;
use crate::links::{self, Link};
use crate::log;
use crate::panics::{self, Panicked};
use crate::state;

const COMMANDS_MAX: usize = 64;

const WORKERS_MAX: usize = 4;

const WORKER_QUEUE_MAX: usize = 32;

const WAKE_QUEUE_MAX: usize = 32;

const ASK_PATIENCE: Duration = Duration::from_secs(10);

const AGENT_FILE: &str = "agent";

const AGENT_FILE_BYTES_MAX: u64 = 64;

const FETCH_TIMEOUT: Duration = Duration::from_mins(1);

const DEFAULT_BRANCH_TIMEOUT: Duration = Duration::from_secs(10);

const NO_HOOKS: [(&str, &str); 1] = [("core.hooksPath", "/dev/null")];

const GRAPHQL_QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
    rateLimit { limit remaining resetAt cost } \
    viewer { login } \
    repository(owner: $owner, name: $name) { \
        pullRequest(number: $number) { \
            state \
            headRefOid \
            baseRefName \
            reviews(last: 50) { \
                nodes { \
                    databaseId \
                    author { login } \
                    state \
                } \
            } \
            comments(last: 50) { \
                nodes { \
                    databaseId \
                    author { login } \
                } \
            } \
            reviewThreads(last: 100) { \
                nodes { \
                    id \
                    isResolved \
                    resolvedBy { login } \
                    isOutdated \
                    path \
                    line \
                    originalLine \
                    comments(first: 100) { \
                        nodes { \
                            databaseId \
                            author { login } \
                            body \
                        } \
                    } \
                } \
            } \
        } \
    } \
}";

const _: () = assert!(COMMANDS_MAX > 0);
const _: () = assert!(WORKERS_MAX > 0);
const _: () = assert!(WORKER_QUEUE_MAX > 0);
const _: () = assert!(WAKE_QUEUE_MAX > 0);
const _: () = assert!(ASK_PATIENCE.as_secs() > 0);
const _: () = assert!(FETCH_TIMEOUT.as_secs() > 0);

#[derive(Clone, Debug)]
pub struct WatchConfig {
    pub quiet_window_secs: u64,
    pub poll_interval: Duration,
    pub gh_program: PathBuf,
}

impl Default for WatchConfig {
    fn default() -> WatchConfig {
        WatchConfig {
            quiet_window_secs: QUIET_WINDOW_SECS,
            poll_interval: Duration::from_secs(WATCH_POLL_INTERVAL_SECS),
            gh_program: PathBuf::from("gh"),
        }
    }
}

impl WatchConfig {
    #[cfg(test)]
    #[must_use]
    pub fn for_test(gh_program: PathBuf) -> WatchConfig {
        WatchConfig {
            quiet_window_secs: 1,
            poll_interval: Duration::from_millis(50),
            gh_program,
        }
    }
}

pub enum Command {
    UserPosted {
        pr: GitHubPullPage,
        reviewed_head: GitOid,
        dir: Option<Dir>,
        answer: oneshot::Sender<Result<(), String>>,
    },
    Unwatch {
        pr: GitHubPullPage,
        answer: oneshot::Sender<bool>,
    },
    SetHidden {
        pr: GitHubPullPage,
        hidden: bool,
        answer: oneshot::Sender<SetHiddenOutcome>,
    },
    FlowFinished {
        pr: GitHubPullPage,
        reviewed_head: GitOid,
    },
    FlowStopped {
        pr: GitHubPullPage,
    },
    EventOn(GitHubPullPage),
}

#[derive(Clone)]
pub struct Wake {
    commands: SyncSender<Command>,
    watched: Arc<Mutex<Vec<PullPage>>>,
}

impl Wake {
    pub fn event_on(&self, page: &PullPage) {
        let Ok(pr) = GitHubPullPage::of(page.clone()) else {
            return;
        };
        match self.commands.try_send(Command::EventOn(pr)) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                log::say(&format!(
                    "review watch holds {COMMANDS_MAX} commands already: {} waits for poll",
                    page.url()
                ));
            }
        }
    }

    #[must_use]
    pub fn watched_pulls(&self) -> Vec<PullPage> {
        locked(&self.watched).clone()
    }
}

pub fn ask<T>(
    watch: &SyncSender<Command>,
    question: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> Result<T, String> {
    let (answer, answered) = oneshot::channel();
    watch
        .send(question(answer))
        .map_err(|_| "the review watch actor has stopped".to_owned())?;
    let waited = Handle::current().block_on(tokio::time::timeout(ASK_PATIENCE, answered));
    match waited {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err("the review watch actor stopped before answering".to_owned()),
        Err(_) => Err(format!(
            "the review watch actor did not answer within {}s",
            ASK_PATIENCE.as_secs()
        )),
    }
}

pub fn notify_user_posted(
    watch: &SyncSender<Command>,
    pr: &GitHubPullPage,
    reviewed_head: GitOid,
    dir: Option<Dir>,
) {
    let (answer, _) = oneshot::channel();
    if watch
        .try_send(Command::UserPosted {
            pr: pr.clone(),
            reviewed_head,
            dir,
            answer,
        })
        .is_err()
    {
        log::say(&format!(
            "review watch could not record posted review on {}",
            pr.url()
        ));
    }
}

#[must_use]
pub fn notify_flow_finished(
    watch: &SyncSender<Command>,
    pr: &GitHubPullPage,
    reviewed_head: GitOid,
) -> bool {
    match watch.try_send(Command::FlowFinished {
        pr: pr.clone(),
        reviewed_head,
    }) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => true,
        Err(TrySendError::Full(_)) => {
            log::say(&format!(
                "review watch command queue full; deferring finished cycle notice for {}",
                pr.url()
            ));
            false
        }
    }
}

#[must_use]
pub fn notify_flow_stopped(watch: &SyncSender<Command>, pr: &GitHubPullPage) -> bool {
    match watch.try_send(Command::FlowStopped { pr: pr.clone() }) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => true,
        Err(TrySendError::Full(_)) => {
            log::say(&format!(
                "review watch command queue full; deferring stopped cycle notice for {}",
                pr.url()
            ));
            false
        }
    }
}

pub fn record_user_posted_at(
    state_dir: &Path,
    pr: GitHubPullPage,
    reviewed_head: GitOid,
    dir: Option<Dir>,
) -> Result<(), String> {
    let store = WatchStore::new(state_dir.to_path_buf());
    let mut registry = match store.load() {
        Ok(reg) => reg,
        Err(why) => {
            log::say(&format!(
                "review watch state unreadable while recording post ({why}); starting fresh"
            ));
            WatchRegistry::default()
        }
    };
    let harness = harness_to_record(state_dir);
    registry.on_user_posted(pr, reviewed_head, dir, harness)?;
    store.save(&registry)
}

#[derive(Clone, Debug)]
pub struct UserThreadDetail {
    pub thread_id: String,
    pub root_comment_id: u64,
    pub path: String,
    pub line: Option<u32>,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<UserThreadComment>,
}

#[derive(Clone, Debug)]
pub struct UserThreadComment {
    pub id: u64,
    pub author: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct FetchedPullActivity {
    pub viewer: String,
    pub snapshot: PrActivitySnapshot,
    pub user_threads: Vec<UserThreadDetail>,
}

#[derive(Deserialize)]
struct GraphqlEnvelope {
    data: Option<GraphqlData>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlRateLimit {
    limit: u32,
    remaining: u32,
    reset_at: String,
    #[serde(default)]
    cost: Option<u32>,
}

impl GraphqlRateLimit {
    fn quota(&self) -> Option<github::client::QuotaInfo> {
        let reset = parse_rfc3339_utc(&self.reset_at)?;
        let reset_secs = reset.duration_since(UNIX_EPOCH).ok()?.as_secs();
        github::client::QuotaInfo::try_new(self.limit, self.remaining, reset_secs)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlData {
    #[serde(default)]
    rate_limit: Option<GraphqlRateLimit>,
    viewer: Option<GraphqlActor>,
    repository: Option<GraphqlRepository>,
}

#[derive(Deserialize)]
struct GraphqlActor {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlRepository {
    pull_request: Option<GraphqlPullRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlPullRequest {
    state: GraphqlPrState,
    head_ref_oid: String,
    #[serde(default)]
    reviews: GraphqlNodeList<GraphqlReview>,
    #[serde(default)]
    comments: GraphqlNodeList<GraphqlIssueComment>,
    #[serde(default)]
    review_threads: GraphqlNodeList<GraphqlReviewThread>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GraphqlPrState {
    Open,
    Merged,
    Closed,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct GraphqlNodeList<T> {
    #[serde(default)]
    nodes: Vec<Option<T>>,
}

impl<T> Default for GraphqlNodeList<T> {
    fn default() -> GraphqlNodeList<T> {
        GraphqlNodeList { nodes: Vec::new() }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlReview {
    database_id: Option<u64>,
    author: Option<GraphqlActor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlIssueComment {
    database_id: Option<u64>,
    author: Option<GraphqlActor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlReviewThread {
    id: String,
    is_resolved: bool,
    resolved_by: Option<GraphqlActor>,
    #[serde(default)]
    is_outdated: bool,
    #[serde(default)]
    path: String,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    original_line: Option<u32>,
    #[serde(default)]
    comments: GraphqlNodeList<GraphqlThreadComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlThreadComment {
    database_id: Option<u64>,
    author: Option<GraphqlActor>,
    #[serde(default)]
    body: String,
}

pub fn fetch_pull_activity(
    dir: Option<&Dir>,
    pr: &GitHubPullPage,
) -> Result<FetchedPullActivity, String> {
    fetch_pull_activity_with(Path::new("gh"), dir, pr)
}

fn fetch_pull_activity_with(
    gh_program: &Path,
    dir: Option<&Dir>,
    pr: &GitHubPullPage,
) -> Result<FetchedPullActivity, String> {
    let mut gh = ProcessCommand::new(gh_program);
    let owner_arg = format!("owner={}", pr.repository().owner());
    let name_arg = format!("name={}", pr.repository().name());
    let number_arg = format!("number={}", pr.number().get());
    gh.args([
        "api",
        "graphql",
        "--hostname",
        "github.com",
        "-F",
        &owner_arg,
        "-F",
        &name_arg,
        "-F",
        &number_arg,
        "-f",
        &format!("query={GRAPHQL_QUERY}"),
    ]);
    git::local(&mut gh);
    if let Some(dir) = dir
        && dir.as_path().is_dir()
    {
        gh.current_dir(dir.as_str());
    }
    let asked = format!("gh api graphql for {}", pr.url());
    let stdout = github::client()
        .run_gh(
            github::Resource::GraphQl,
            "review_watch::fetch_pull_activity",
            &mut gh,
            &asked,
            github::LIMIT,
        )
        .map_err(|error| error.to_string())?;
    let (fetched, rate_limit) = parse_pull_activity_with_rate_limit(&stdout, pr)?;
    if let Some(rate_limit) = rate_limit {
        if let Some(quota) = rate_limit.quota() {
            github::client().observe_graphql_quota(quota);
        }
        if let Some(cost) = rate_limit.cost
            && cost > 1
        {
            github::client().add_graphql_points("review_watch::fetch_pull_activity", cost - 1);
        }
    }
    github::client().note_pull_state(
        pr.as_pull_page(),
        github::client::PullStanding::of_open(fetched.snapshot.state == PullActivityState::Open),
    );
    Ok(fetched)
}

pub fn parse_pull_activity(raw: &[u8], pr: &GitHubPullPage) -> Result<FetchedPullActivity, String> {
    parse_pull_activity_with_rate_limit(raw, pr).map(|(fetched, _)| fetched)
}

fn parse_pull_activity_with_rate_limit(
    raw: &[u8],
    pr: &GitHubPullPage,
) -> Result<(FetchedPullActivity, Option<GraphqlRateLimit>), String> {
    let envelope: GraphqlEnvelope = serde_json::from_slice(raw).map_err(|error| {
        format!(
            "gh api graphql for {} returned unreadable JSON: {error}",
            pr.url()
        )
    })?;
    if !envelope.errors.is_empty() {
        let first = &envelope.errors[0].message;
        return Err(format!("gh api graphql for {}: {first}", pr.url()));
    }
    let data = envelope
        .data
        .ok_or_else(|| format!("gh api graphql for {} returned no data", pr.url()))?;
    let rate_limit = data.rate_limit;
    let viewer = data
        .viewer
        .map(|actor| actor.login.trim().to_owned())
        .filter(|login| !login.is_empty())
        .ok_or_else(|| format!("gh api graphql for {} omitted viewer login", pr.url()))?;
    let pull = data
        .repository
        .and_then(|repo| repo.pull_request)
        .ok_or_else(|| {
            format!(
                "gh api graphql for {} did not find the pull request",
                pr.url()
            )
        })?;
    let head_sha = GitOid::parse(pull.head_ref_oid.trim())
        .map_err(|why| format!("gh api graphql headRefOid: {why}"))?;
    let state = match pull.state {
        GraphqlPrState::Open => PullActivityState::Open,
        GraphqlPrState::Merged => PullActivityState::Merged,
        GraphqlPrState::Closed => PullActivityState::Closed,
    };

    let mut other_review_ids = BTreeSet::new();
    for review in pull.reviews.nodes.into_iter().flatten() {
        if other_review_ids.len() >= OTHER_EVENTS_MAX {
            break;
        }
        let Some(id) = review.database_id else {
            continue;
        };
        let author = review
            .author
            .as_ref()
            .map_or("", |actor| actor.login.trim());
        if !author.eq_ignore_ascii_case(&viewer) {
            other_review_ids.insert(id);
        }
    }

    let mut other_comment_ids = BTreeSet::new();
    for comment in pull.comments.nodes.into_iter().flatten() {
        if other_comment_ids.len() >= OTHER_EVENTS_MAX {
            break;
        }
        let Some(id) = comment.database_id else {
            continue;
        };
        let author = comment
            .author
            .as_ref()
            .map_or("", |actor| actor.login.trim());
        if !author.eq_ignore_ascii_case(&viewer) {
            other_comment_ids.insert(id);
        }
    }

    let mut user_threads_map = BTreeMap::new();
    let mut user_threads = Vec::new();
    for thread in pull.review_threads.nodes.into_iter().flatten() {
        if user_threads_map.len() >= THREAD_ACTIVITIES_MAX {
            break;
        }
        let comments: Vec<GraphqlThreadComment> =
            thread.comments.nodes.into_iter().flatten().collect();
        let Some(first) = comments.first() else {
            continue;
        };
        let Some(root_comment_id) = first.database_id else {
            continue;
        };
        let first_author = first.author.as_ref().map_or("", |actor| actor.login.trim());
        if !first_author.eq_ignore_ascii_case(&viewer) {
            continue;
        }
        let resolved_by_viewer = thread.is_resolved
            && thread
                .resolved_by
                .as_ref()
                .is_some_and(|actor| actor.login.trim().eq_ignore_ascii_case(&viewer));
        let mut other_reply_ids = BTreeSet::new();
        let mut detail_comments = Vec::with_capacity(comments.len());
        for comment in comments {
            let Some(cid) = comment.database_id else {
                continue;
            };
            let author = comment
                .author
                .map_or_else(|| "unknown".to_owned(), |actor| actor.login);
            if cid != root_comment_id
                && !author.trim().eq_ignore_ascii_case(&viewer)
                && other_reply_ids.len() < OTHER_EVENTS_MAX
            {
                other_reply_ids.insert(cid);
            }
            detail_comments.push(UserThreadComment {
                id: cid,
                author,
                body: comment.body,
            });
        }
        let thread_id = truncate_utf8_bytes(&thread.id, THREAD_ID_BYTES_MAX).to_owned();
        assert!(thread_id.len() <= THREAD_ID_BYTES_MAX);
        user_threads_map.insert(
            root_comment_id,
            ThreadActivity {
                thread_id: thread_id.clone(),
                root_comment_id,
                is_resolved: thread.is_resolved,
                resolved_by_viewer,
                other_reply_ids,
            },
        );
        user_threads.push(UserThreadDetail {
            thread_id,
            root_comment_id,
            path: thread.path,
            line: thread.line.or(thread.original_line).filter(|&n| n > 0),
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            comments: detail_comments,
        });
    }

    let snapshot = PrActivitySnapshot {
        state,
        head_sha,
        user_threads: user_threads_map,
        other_review_ids,
        other_comment_ids,
    };
    snapshot.validate()?;
    Ok((
        FetchedPullActivity {
            viewer,
            snapshot,
            user_threads,
        },
        rate_limit,
    ))
}

fn harness_to_record(state_dir: &Path) -> Option<FlowHarness> {
    match read_last_flow_harness(state_dir) {
        Ok(harness) => Some(harness),
        Err(why) => {
            log::say(&format!(
                "review watch: no harness recorded for the posted review: {why}"
            ));
            None
        }
    }
}

pub fn read_last_flow_harness(state_dir: &Path) -> Result<FlowHarness, String> {
    let path = state_dir.join(AGENT_FILE);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(FlowHarness::ClaudeCode),
        Err(error) => {
            return Err(format!(
                "could not read {}: {error}; switch to claude, pi, agy, or codex",
                path.display()
            ));
        }
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(AGENT_FILE_BYTES_MAX + 1).read_to_end(&mut bytes) {
        return Err(format!(
            "could not read {}: {error}; switch to claude, pi, agy, or codex",
            path.display()
        ));
    }
    if u64::try_from(bytes.len()).is_ok_and(|len| len > AGENT_FILE_BYTES_MAX) {
        return Err(format!(
            "{} is too large to name an agent; switch to claude, pi, agy, or codex",
            path.display()
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        format!(
            "{} is not valid UTF-8; switch to claude, pi, agy, or codex",
            path.display()
        )
    })?;
    let trimmed = text.trim();
    let harness = Harness::from_program(trimmed).ok_or_else(|| {
        format!(
            "unrecognized agent {trimmed:?} in {}; switch to claude, pi, agy, or codex",
            path.display()
        )
    })?;
    FlowHarness::of(harness).map_err(|why| format!("{why}; switch to claude, pi, agy, or codex"))
}

pub fn update_worktree_to_head(
    dir: &Dir,
    pr: &GitHubPullPage,
    previous_head: &GitOid,
    target_head: &GitOid,
) -> Result<(), String> {
    let current = git::head_oid(dir)?;
    if current == *target_head {
        return Ok(());
    }
    if !git::is_clean(dir)? {
        return Err(format!(
            "{dir} has uncommitted changes; skipping automatic update to {target_head}"
        ));
    }
    let link = Link::pull(pr.repository().clone(), pr.number());
    if let Ok(synced) = links::sync::to_head(dir, &link, None)
        && synced == *target_head
    {
        return Ok(());
    }
    let remote = matching_github_remote(dir, pr).unwrap_or_else(|| "origin".to_owned());
    let refspec = format!("+refs/pull/{}/head", pr.number().get());
    let mut fetch = Git::at(dir, "fetch");
    fetch.configured(&NO_HOOKS).arg("--no-tags");
    let ran = fetch
        .named([remote.as_str(), refspec.as_str()])
        .run_alone(FETCH_TIMEOUT)
        .map_err(|error| format!("git fetch in {dir} could not be run: {error}"))?;
    ran.answer()
        .map_err(|why| format!("git fetch {refspec} in {dir}: {why}"))?;

    let mut rev_parse = Git::at(dir, "rev-parse");
    rev_parse.args(["--verify", "FETCH_HEAD"]);
    let fetched_ran = rev_parse
        .run(DEFAULT_BRANCH_TIMEOUT)
        .map_err(|error| format!("git rev-parse FETCH_HEAD could not be run: {error}"))?;
    let fetched_bytes = fetched_ran
        .answer()
        .map_err(|why| format!("git rev-parse FETCH_HEAD: {why}"))?;
    let fetched_oid = GitOid::parse(String::from_utf8_lossy(&fetched_bytes).trim())
        .map_err(|why| format!("FETCH_HEAD is not a valid commit sha: {why}"))?;
    if fetched_oid != *target_head {
        return Err(format!(
            "fetched {refspec} at {fetched_oid}, expected {target_head}"
        ));
    }
    if let Some(branch) = git::branch(dir)? {
        let default = git::default_branch(dir, DEFAULT_BRANCH_TIMEOUT).map_err(|why| {
            format!(
                "{dir} is on branch {branch} and default branch could not be determined ({why}); refusing to reset"
            )
        })?;
        if default.branch() == branch.as_str() {
            return Err(format!(
                "{dir} is checked out on default branch {branch}; refusing to reset it to PR head"
            ));
        }
    }
    if current != *previous_head
        && !is_ancestor(dir, &current, target_head)
        && !is_reachable_from_remote(dir, &current)
    {
        return Err(format!(
            "{dir} is at {current}, which is not on any remote and not {previous_head}; refusing to discard local commits"
        ));
    }
    let mut reset = Git::at(dir, "reset");
    reset.configured(&NO_HOOKS).arg("--hard");
    let reset_ran = reset
        .named([target_head.as_str()])
        .run(DEFAULT_BRANCH_TIMEOUT)
        .map_err(|error| format!("git reset --hard could not be run: {error}"))?;
    reset_ran
        .answer()
        .map_err(|why| format!("git reset --hard {target_head} in {dir}: {why}"))?;
    let updated = git::head_oid(dir)?;
    if updated != *target_head {
        return Err(format!(
            "{dir} is at {updated} after updating, expected {target_head}"
        ));
    }
    Ok(())
}

fn is_ancestor(dir: &Dir, ancestor: &GitOid, descendant: &GitOid) -> bool {
    let mut cmd = Git::at(dir, "merge-base");
    cmd.arg("--is-ancestor");
    cmd.named([ancestor.as_str(), descendant.as_str()])
        .run(DEFAULT_BRANCH_TIMEOUT)
        .is_ok_and(|ran| ran.answer().is_ok())
}

fn is_reachable_from_remote(dir: &Dir, oid: &GitOid) -> bool {
    let mut cmd = Git::at(dir, "branch");
    cmd.args(["-r", "--contains"]);
    cmd.named([oid.as_str()])
        .run(DEFAULT_BRANCH_TIMEOUT)
        .ok()
        .and_then(|ran| ran.answer().ok())
        .is_some_and(|out| !String::from_utf8_lossy(&out).trim().is_empty())
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn matching_github_remote(dir: &Dir, pr: &GitHubPullPage) -> Option<String> {
    let listed = links::remotes(dir).ok().flatten()?;
    links::first_remote(&listed, |url| {
        links::github_repository_of(url, links::ssh_host).as_ref() == Some(pr.repository())
    })
}

struct WatchStore {
    state_dir: PathBuf,
}

impl WatchStore {
    fn new(state_dir: PathBuf) -> WatchStore {
        WatchStore { state_dir }
    }

    fn path(&self) -> PathBuf {
        self.state_dir.join(WATCHED_REVIEWS_FILE)
    }

    fn load(&self) -> Result<WatchRegistry, String> {
        let Some(raw) = store::read_bounded(&self.path(), WATCH_JSON_BYTES_MAX)? else {
            return Ok(WatchRegistry::default());
        };
        WatchRegistry::parse_json(&raw)
    }

    fn save(&self, registry: &WatchRegistry) -> Result<(), String> {
        let encoded = registry.to_json()?;
        store::write_file_atomic(&self.path(), encoded.as_bytes())
    }
}

enum WorkerDone {
    Polled {
        pr: GitHubPullPage,
        result: Result<PrActivitySnapshot, String>,
    },
    CycleStartFailed {
        pr: GitHubPullPage,
        why: String,
    },
    CycleStarted {
        pr: GitHubPullPage,
        dir: Dir,
    },
}

pub fn start(
    core: SyncSender<core::Command>,
    flows: SyncSender<flows::Command>,
    wake_github: SyncSender<()>,
) -> io::Result<(SyncSender<Command>, Wake)> {
    let state_dir = match state::folder() {
        Ok(dir) => dir,
        Err(why) => {
            log::say(&format!(
                "review watch has no state folder ({why}); watching stays off"
            ));
            let (send, rx) = mpsc::sync_channel(COMMANDS_MAX);
            thread::Builder::new()
                .name("review-watch-off".to_owned())
                .spawn(move || {
                    for cmd in rx {
                        match cmd {
                            Command::UserPosted { answer, .. } => {
                                let _ = answer.send(Err(why.to_string()));
                            }
                            Command::Unwatch { answer, .. } => {
                                let _ = answer.send(false);
                            }
                            Command::SetHidden { answer, .. } => {
                                let _ = answer.send(SetHiddenOutcome::NotWatched);
                            }
                            Command::FlowFinished { .. }
                            | Command::FlowStopped { .. }
                            | Command::EventOn(_) => {}
                        }
                    }
                })?;
            let wake = Wake {
                commands: send.clone(),
                watched: Arc::new(Mutex::new(Vec::new())),
            };
            return Ok((send, wake));
        }
    };
    start_at(state_dir, WatchConfig::default(), core, flows, wake_github)
}

pub fn start_at(
    state_dir: PathBuf,
    config: WatchConfig,
    core: SyncSender<core::Command>,
    flows: SyncSender<flows::Command>,
    wake_github: SyncSender<()>,
) -> io::Result<(SyncSender<Command>, Wake)> {
    let store = WatchStore::new(state_dir.clone());
    let mut registry = match store.load() {
        Ok(reg) => reg,
        Err(why) => {
            log::say(&format!(
                "review watch state unreadable ({why}); starting empty"
            ));
            WatchRegistry::default()
        }
    };
    registry.set_quiet_window_secs(config.quiet_window_secs);
    let watched_shared = Arc::new(Mutex::new(watched_pages(&registry)));
    let (send, commands) = mpsc::sync_channel(COMMANDS_MAX);
    let wake = Wake {
        commands: send.clone(),
        watched: Arc::clone(&watched_shared),
    };
    let actor = Actor {
        state_dir,
        store,
        config,
        registry,
        core,
        flows,
        wake_github,
        watched_shared,
        last_poll: HashMap::new(),
        cycle_workers: 0,
        poll_due_now: HashSet::new(),
        in_flight_polls: HashMap::new(),
        told_core: None,
        dirty: false,
    };
    thread::Builder::new()
        .name("review-watch".to_owned())
        .spawn(move || run(actor, &commands))?;
    Ok((send, wake))
}

const POLL_RETRY_MAX: Duration = Duration::from_mins(30);

struct LastPoll {
    completed: Instant,
    failure: Option<PollFailure>,
}

struct PollFailure {
    delay: Duration,
    reason_hash: u64,
}

#[derive(PartialEq, Eq)]
enum PollStatus {
    Current,
    Superseded,
}

struct Actor {
    state_dir: PathBuf,
    store: WatchStore,
    config: WatchConfig,
    registry: WatchRegistry,
    core: SyncSender<core::Command>,
    flows: SyncSender<flows::Command>,
    wake_github: SyncSender<()>,
    watched_shared: Arc<Mutex<Vec<PullPage>>>,
    last_poll: HashMap<GitHubPullPage, LastPoll>,
    cycle_workers: usize,
    poll_due_now: HashSet<GitHubPullPage>,
    in_flight_polls: HashMap<GitHubPullPage, PollStatus>,
    told_core: Option<Vec<api::WatchedReview>>,
    dirty: bool,
}

impl Actor {
    fn sync_outputs(&mut self) {
        if self.dirty {
            if let Err(why) = self.store.save(&self.registry) {
                log::say(&format!("review watch state not saved: {why}"));
            } else {
                self.dirty = false;
            }
        }
        let pages = watched_pages(&self.registry);
        let pages_changed = {
            let mut slot = locked(&self.watched_shared);
            if *slot == pages {
                false
            } else {
                *slot = pages;
                true
            }
        };
        if pages_changed {
            let _ = self.wake_github.try_send(());
        }
        let wire: Vec<api::WatchedReview> = self.registry.iter().map(WatchedPr::to_api).collect();
        if self.told_core.as_ref() != Some(&wire)
            && self
                .core
                .send(core::Command::WatchedReviews(wire.clone()))
                .is_ok()
        {
            self.told_core = Some(wire);
        }
    }

    fn handle_command(&mut self, command: Command) {
        match command {
            Command::UserPosted {
                pr,
                reviewed_head,
                dir,
                answer,
            } => {
                let harness = harness_to_record(&self.state_dir);
                let result = self
                    .registry
                    .on_user_posted(pr.clone(), reviewed_head, dir, harness);
                if result.is_ok() {
                    self.supersede_poll(&pr);
                    self.poll_due_now.insert(pr.clone());
                    self.dirty = true;
                    log::say(&format!("review watch: watching {}", pr.url()));
                }
                let _ = answer.send(result);
            }
            Command::Unwatch { pr, answer } => {
                let removed = self.registry.unwatch(&pr);
                if removed {
                    self.last_poll.remove(&pr);
                    self.poll_due_now.remove(&pr);
                    self.supersede_poll(&pr);
                    self.dirty = true;
                    log::say(&format!("review watch: unwatched {}", pr.url()));
                }
                let _ = answer.send(removed);
            }
            Command::SetHidden { pr, hidden, answer } => {
                let outcome = self.registry.set_hidden(&pr, hidden);
                if outcome == SetHiddenOutcome::Changed {
                    self.dirty = true;
                    let verb = if hidden { "hid" } else { "showed" };
                    log::say(&format!("review watch: {verb} {}", pr.url()));
                }
                let _ = answer.send(outcome);
            }
            Command::FlowFinished { pr, reviewed_head } => {
                let step = read_cycle_step(&self.state_dir, &pr, &reviewed_head);
                if self
                    .registry
                    .on_cycle_finished(&pr, reviewed_head.clone(), step)
                {
                    self.dirty = true;
                    match step {
                        Some(ready) => log::say(&format!(
                            "review watch: cycle finished — {}",
                            ready.notice_text(&pr)
                        )),
                        None => log::say(&format!(
                            "review watch: cycle finished for {} with no step to take",
                            pr.url()
                        )),
                    }
                }
            }
            Command::FlowStopped { pr } => {
                if self.registry.on_cycle_failed(&pr) {
                    self.dirty = true;
                    log::say(&format!(
                        "review watch: cycle stopped without finishing for {}",
                        pr.url()
                    ));
                }
            }
            Command::EventOn(pr) => {
                if self.registry.get(&pr).is_some() {
                    self.poll_due_now.insert(pr);
                }
            }
        }
    }

    fn supersede_poll(&mut self, pr: &GitHubPullPage) {
        if let Some(status) = self.in_flight_polls.get_mut(pr) {
            *status = PollStatus::Superseded;
        }
    }

    fn record_poll(&mut self, pr: &GitHubPullPage, now: Instant, error: Option<&str>) {
        assert!(self.registry.get(pr).is_some());
        assert!(!self.in_flight_polls.contains_key(pr));
        let previous = self
            .last_poll
            .get(pr)
            .and_then(|poll| poll.failure.as_ref());
        let interval = self.config.poll_interval;
        let failure = if let Some(why) = error {
            let reason_hash = self.last_poll.hasher().hash_one(why);
            if previous.is_none_or(|failure| failure.reason_hash != reason_hash) {
                log::say(&format!("review watch poll failed for {pr}: {why}"));
            }
            let delay = previous.map_or(interval, |failure| {
                failure
                    .delay
                    .saturating_mul(2)
                    .min(POLL_RETRY_MAX)
                    .max(interval)
            });
            Some(PollFailure { delay, reason_hash })
        } else {
            if previous.is_some() {
                log::say(&format!("review watch poll recovered for {pr}"));
            }
            None
        };
        self.last_poll.insert(
            pr.clone(),
            LastPoll {
                completed: now,
                failure,
            },
        );
        assert!(self.last_poll.len() <= WATCHED_PRS_MAX);
    }

    fn handle_worker(&mut self, done: WorkerDone, now: Instant) {
        match done {
            WorkerDone::Polled { pr, result } => {
                if self.in_flight_polls.remove(&pr) != Some(PollStatus::Current) {
                    return;
                }
                match result {
                    Ok(snapshot) => {
                        self.record_poll(&pr, now, None);
                        let (effects, changed) =
                            self.registry
                                .observe_snapshot(&pr, snapshot, unix_now_secs());
                        if changed {
                            self.dirty = true;
                        }
                        for effect in effects {
                            if let WatchEffect::Unwatched { pr, reason } = effect {
                                self.last_poll.remove(&pr);
                                self.poll_due_now.remove(&pr);
                                log::say(&format!(
                                    "review watch: unwatched {} ({reason})",
                                    pr.url()
                                ));
                            }
                        }
                    }
                    Err(why) => self.record_poll(&pr, now, Some(&why)),
                }
            }
            WorkerDone::CycleStarted { pr, dir } => {
                self.cycle_workers -= 1;
                if self.registry.update_worktree_dir(&pr, dir) {
                    self.dirty = true;
                }
            }
            WorkerDone::CycleStartFailed { pr, why } => {
                self.cycle_workers -= 1;
                log::say(&format!(
                    "review watch could not start cycle for {}: {why}",
                    pr.url()
                ));
                if self.registry.on_cycle_failed(&pr) {
                    self.dirty = true;
                }
            }
        }
    }

    fn poll_wait(&self, pr: &GitHubPullPage, now: Instant, backoff: Duration) -> Option<Duration> {
        if self.in_flight_polls.len() >= WORKERS_MAX || self.in_flight_polls.contains_key(pr) {
            return None;
        }
        let base_interval = github::client().poll_interval(
            github::PollTier::Background,
            self.config.poll_interval,
            self.registry.len(),
        );
        let remaining = match self.last_poll.get(pr) {
            Some(poll) if !self.poll_due_now.contains(pr) => poll
                .failure
                .as_ref()
                .map_or(base_interval, |failure| failure.delay.max(base_interval))
                .saturating_sub(now.saturating_duration_since(poll.completed)),
            _ => Duration::ZERO,
        };
        Some(remaining.max(backoff))
    }

    fn dispatch_due_polls(
        &mut self,
        worker_tx: &SyncSender<WorkerDone>,
        now: Instant,
        backoff: Duration,
    ) {
        assert!(self.in_flight_polls.len() <= WORKERS_MAX);
        let room = WORKERS_MAX - self.in_flight_polls.len();
        let due: Vec<_> = self
            .registry
            .iter()
            .filter(|item| self.poll_wait(item.pr(), now, backoff) == Some(Duration::ZERO))
            .take(room)
            .map(|item| (item.pr().clone(), item.worktree_dir().cloned()))
            .collect();
        for (key, dir) in due {
            self.poll_due_now.remove(&key);
            let previous = self
                .in_flight_polls
                .insert(key.clone(), PollStatus::Current);
            assert!(previous.is_none());
            let pr = key.clone();
            let tx = worker_tx.clone();
            let gh_program = self.config.gh_program.clone();
            let spawned = thread::Builder::new()
                .name("review-watch-poll".to_owned())
                .spawn(move || {
                    let result = panics::contained(|| {
                        fetch_pull_activity_with(&gh_program, dir.as_ref(), &pr)
                    })
                    .unwrap_or_else(|Panicked| Err("review watch poll panicked".to_owned()))
                    .map(|fetched| fetched.snapshot);
                    let _ = tx.send(WorkerDone::Polled { pr, result });
                });
            if let Err(error) = spawned {
                self.in_flight_polls.remove(&key);
                self.record_poll(&key, now, Some(&format!("could not spawn poll: {error}")));
            }
        }
    }

    fn dispatch_due_cycles(&mut self, worker_tx: &SyncSender<WorkerDone>) {
        let effects = self.registry.tick(unix_now_secs());
        if effects.is_empty() {
            return;
        }
        self.dirty = true;
        for effect in effects {
            let WatchEffect::StartCycle {
                pr,
                worktree_dir,
                harness,
                previous_head,
                target_head,
            } = effect
            else {
                continue;
            };
            let core = self.core.clone();
            let flows = self.flows.clone();
            let state_dir = self.state_dir.clone();
            let tx = worker_tx.clone();
            let pr_for_err = pr.clone();
            let spawned = thread::Builder::new()
                .name("review-watch-cycle".to_owned())
                .spawn(move || {
                    let started = panics::contained(|| {
                        start_cycle_worker(
                            &core,
                            &flows,
                            &state_dir,
                            &pr,
                            worktree_dir.as_ref(),
                            harness,
                            &previous_head,
                            &target_head,
                        )
                    })
                    .unwrap_or_else(|Panicked| Err("review cycle starter panicked".to_owned()));
                    let msg = match started {
                        Ok(dir) => WorkerDone::CycleStarted { pr, dir },
                        Err(why) => WorkerDone::CycleStartFailed { pr, why },
                    };
                    let _ = tx.send(msg);
                });
            if let Err(error) = spawned {
                log::say(&format!(
                    "review watch could not spawn cycle for {}: {error}",
                    pr_for_err.url()
                ));
                self.registry.on_cycle_failed(&pr_for_err);
            } else {
                self.cycle_workers += 1;
            }
        }
    }

    fn next_wait(&self, now: Instant, backoff: Duration) -> Duration {
        let mut wait = self
            .registry
            .iter()
            .filter_map(|item| self.poll_wait(item.pr(), now, backoff))
            .min()
            .unwrap_or(self.config.poll_interval);
        if self.dirty || self.cycle_workers > 0 || !self.in_flight_polls.is_empty() {
            wait = wait
                .min(self.config.poll_interval)
                .min(Duration::from_secs(5));
        }
        if let Some(deadline) = self.registry.next_deadline_secs() {
            let remaining = deadline.saturating_sub(unix_now_secs());
            wait = wait.min(Duration::from_secs(remaining.max(1)));
        }
        wait.max(Duration::from_millis(50))
    }
}

fn start_cycle_worker(
    core: &SyncSender<core::Command>,
    flows: &SyncSender<flows::Command>,
    state_dir: &Path,
    pr: &GitHubPullPage,
    hint_dir: Option<&Dir>,
    recorded_harness: Option<FlowHarness>,
    previous_head: &GitOid,
    target_head: &GitOid,
) -> Result<Dir, String> {
    let harness = match recorded_harness {
        Some(harness) => harness,
        None => read_last_flow_harness(state_dir)?,
    };
    let found = core::ask(core, |answer| core::Command::WorktreeForPull {
        pr: pr.clone(),
        hint_dir: hint_dir.cloned(),
        answer,
    })
    .ok_or_else(|| "core stopped while resolving worktree for watched pull request".to_owned())?;
    let Some((worktree, folder)) = found else {
        return Err(format!(
            "no open worktree found for {}; open the PR in lune to run review cycles",
            pr.url()
        ));
    };
    let dir = folder.dir.clone();
    update_worktree_to_head(&dir, pr, previous_head, target_head)?;
    let review = ReviewContext::follow_up(
        pr.clone(),
        target_head.clone(),
        previous_head.clone(),
        ReviewMode::OthersPr,
    );
    let (answer, answered) = oneshot::channel();
    flows
        .send(flows::Command::StartReview {
            worktree,
            folder,
            harness,
            review,
            review_skills: None,
            answer,
        })
        .map_err(|_| "flows actor stopped before starting review cycle".to_owned())?;
    let result = answered
        .blocking_recv()
        .map_err(|_| "flows actor dropped start-review reply".to_owned())?;
    let _summary = result?;
    Ok(dir)
}

fn read_cycle_step(
    state_dir: &Path,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
) -> Option<lune_domain::review_watch::CycleStepReady> {
    let dir = review_dir(state_dir, pr, head_sha).ok()?;
    match review_store::load_review_dir(&dir, head_sha) {
        review_store::LoadReviewOutcome::Loaded { report, .. } => report.cycle_step_ready(),
        review_store::LoadReviewOutcome::Absent | review_store::LoadReviewOutcome::Failed(_) => {
            None
        }
    }
}

fn watched_pages(registry: &WatchRegistry) -> Vec<PullPage> {
    assert!(registry.len() <= WATCHED_PRS_MAX);
    registry
        .iter()
        .filter_map(|item| PullPage::parse(item.pr().url()).ok())
        .collect()
}

fn graphql_backoff() -> Duration {
    github::client()
        .backoff_remaining(github::Resource::GraphQl)
        .unwrap_or_default()
}

fn run(mut actor: Actor, commands: &Receiver<Command>) {
    let (worker_tx, worker_rx) = mpsc::sync_channel::<WorkerDone>(WORKER_QUEUE_MAX);
    actor.sync_outputs();
    loop {
        while let Ok(done) = worker_rx.try_recv() {
            actor.handle_worker(done, Instant::now());
        }
        actor.dispatch_due_polls(&worker_tx, Instant::now(), graphql_backoff());
        actor.dispatch_due_cycles(&worker_tx);
        actor.sync_outputs();

        let wait = actor.next_wait(Instant::now(), graphql_backoff());
        match commands.recv_timeout(wait) {
            Ok(cmd) => actor.handle_command(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                actor.sync_outputs();
                return;
            }
        }
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_graphql_activity_separating_viewer_from_others() {
        let pr = GitHubPullPage::parse("https://github.com/cashubtc/cdk/pull/2736").unwrap();
        let head = "a".repeat(40);
        let raw = format!(
            r#"{{
              "data": {{
                "viewer": {{ "login": "lorenzolfm" }},
                "repository": {{
                  "pullRequest": {{
                    "state": "OPEN",
                    "headRefOid": "{head}",
                    "baseRefName": "main",
                    "reviews": {{
                      "nodes": [
                        {{ "databaseId": 1, "author": {{ "login": "lorenzolfm" }}, "state": "COMMENTED" }},
                        {{ "databaseId": 2, "author": {{ "login": "alice" }}, "state": "COMMENTED" }}
                      ]
                    }},
                    "comments": {{
                      "nodes": [
                        {{ "databaseId": 10, "author": {{ "login": "lorenzolfm" }} }},
                        {{ "databaseId": 11, "author": {{ "login": "author" }} }}
                      ]
                    }},
                    "reviewThreads": {{
                      "nodes": [
                        {{
                          "id": "PRRT_1",
                          "isResolved": true,
                          "resolvedBy": {{ "login": "author" }},
                          "isOutdated": false,
                          "path": "src/lib.rs",
                          "line": 12,
                          "originalLine": 12,
                          "comments": {{
                            "nodes": [
                              {{ "databaseId": 100, "author": {{ "login": "lorenzolfm" }}, "body": "check overflow?" }},
                              {{ "databaseId": 101, "author": {{ "login": "author" }}, "body": "fixed in abc" }},
                              {{ "databaseId": 102, "author": {{ "login": "lorenzolfm" }}, "body": "ty" }}
                            ]
                          }}
                        }},
                        {{
                          "id": "PRRT_2",
                          "isResolved": false,
                          "resolvedBy": null,
                          "isOutdated": false,
                          "path": "src/other.rs",
                          "line": 5,
                          "originalLine": 5,
                          "comments": {{
                            "nodes": [
                              {{ "databaseId": 200, "author": {{ "login": "alice" }}, "body": "someone else thread" }}
                            ]
                          }}
                        }}
                      ]
                    }}
                  }}
                }}
              }}
            }}"#
        );
        let parsed = parse_pull_activity(raw.as_bytes(), &pr).unwrap();
        assert_eq!(parsed.viewer, "lorenzolfm");
        assert_eq!(parsed.snapshot.state, PullActivityState::Open);
        assert_eq!(parsed.snapshot.head_sha.as_str(), head);
        assert_eq!(parsed.snapshot.other_review_ids, BTreeSet::from([2]));
        assert_eq!(parsed.snapshot.other_comment_ids, BTreeSet::from([11]));
        assert_eq!(parsed.snapshot.user_threads.len(), 1);
        let t = parsed.snapshot.user_threads.get(&100).unwrap();
        assert!(t.is_resolved);
        assert!(!t.resolved_by_viewer);
        assert_eq!(t.other_reply_ids, BTreeSet::from([101]));
        assert_eq!(parsed.user_threads.len(), 1);
        assert_eq!(parsed.user_threads[0].comments.len(), 3);
    }

    #[test]
    fn reads_last_picked_flow_harness_from_state_agent_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_last_flow_harness(dir.path()),
            Ok(FlowHarness::ClaudeCode),
            "nobody picked another agent, so the one lune starts with runs"
        );
        std::fs::write(dir.path().join("agent"), "claude\n").unwrap();
        assert_eq!(
            read_last_flow_harness(dir.path()),
            Ok(FlowHarness::ClaudeCode)
        );
        std::fs::write(dir.path().join("agent"), "pi\n").unwrap();
        assert_eq!(read_last_flow_harness(dir.path()), Ok(FlowHarness::Pi));
        std::fs::write(dir.path().join("agent"), "agy\n").unwrap();
        assert_eq!(
            read_last_flow_harness(dir.path()),
            Ok(FlowHarness::Antigravity)
        );
        std::fs::write(dir.path().join("agent"), "codex\n").unwrap();
        assert_eq!(read_last_flow_harness(dir.path()), Ok(FlowHarness::Codex));
        std::fs::write(dir.path().join("agent"), "unknown\n").unwrap();
        let unknown = read_last_flow_harness(dir.path()).unwrap_err();
        assert!(unknown.contains("unknown"), "{unknown}");
        assert!(
            unknown.contains("claude")
                && unknown.contains("pi")
                && unknown.contains("agy")
                && unknown.contains("codex"),
            "{unknown}"
        );
    }

    fn write_executable(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn watch_for_polling(root: &Path) -> (Actor, GitHubPullPage, GitOid) {
        let gh_program = root.join("gh");
        write_executable(
            &gh_program,
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\necho poll >> calls\nif test -f response; then cat response; else echo 'Could not resolve to a Repository' >&2; exit 1; fi\n",
        );
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let mut registry = WatchRegistry::default();
        registry
            .on_user_posted(pr.clone(), head.clone(), None, None)
            .unwrap();
        let actor = Actor {
            state_dir: root.to_owned(),
            store: WatchStore::new(root.to_owned()),
            config: WatchConfig {
                gh_program,
                ..WatchConfig::default()
            },
            registry,
            core: mpsc::sync_channel(1).0,
            flows: mpsc::sync_channel(1).0,
            wake_github: mpsc::sync_channel(1).0,
            watched_shared: Arc::default(),
            last_poll: HashMap::new(),
            cycle_workers: 0,
            poll_due_now: HashSet::new(),
            in_flight_polls: HashMap::new(),
            told_core: None,
            dirty: false,
        };
        (actor, pr, head)
    }

    fn poll_at(actor: &mut Actor, now: Instant, backoff: Duration) -> bool {
        let (tx, rx) = mpsc::sync_channel(1);
        actor.dispatch_due_polls(&tx, now, backoff);
        if actor.in_flight_polls.is_empty() {
            return false;
        }
        let done = lune_waits::heard("review watch poll completes", &rx);
        actor.handle_worker(done, now);
        actor.sync_outputs();
        true
    }

    #[test]
    fn unresolved_repository_without_baseline_backs_off_over_an_hour() {
        let temp = tempfile::tempdir().unwrap();
        let (mut actor, pr, _) = watch_for_polling(temp.path());
        let start = Instant::now();
        let mut polls = Vec::new();
        for second in 0..3600 {
            let now = start + Duration::from_secs(second);
            if poll_at(&mut actor, now, Duration::ZERO) {
                polls.push(second);
                assert!(actor.registry.get(&pr).unwrap().needs_baseline());
                assert!(polls.len() <= 5);
            }
            assert!(actor.next_wait(now, Duration::ZERO) >= Duration::from_secs(1));
        }
        assert_eq!(polls, [0, 120, 360, 840, 1800]);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("calls"))
                .unwrap()
                .lines()
                .count(),
            polls.len()
        );
        assert_eq!(
            actor.next_wait(start + Duration::from_mins(30), Duration::ZERO),
            POLL_RETRY_MAX
        );
    }

    #[test]
    fn successful_retry_establishes_baseline_and_resets_poll_interval() {
        let temp = tempfile::tempdir().unwrap();
        let (mut actor, pr, head) = watch_for_polling(temp.path());
        let now = Instant::now();
        let normal_delay = actor.config.poll_interval;
        assert!(poll_at(&mut actor, now, Duration::ZERO));
        assert_eq!(actor.next_wait(now, Duration::ZERO), normal_delay);
        assert!(poll_at(&mut actor, now + normal_delay, Duration::ZERO));
        assert_eq!(
            actor.next_wait(now + normal_delay, Duration::ZERO),
            2 * normal_delay
        );
        let response = temp.path().join("response");
        std::fs::write(&response, graphql_payload("OPEN", &head, &[], &[], false)).unwrap();
        let recovered = now + 3 * normal_delay;
        assert!(poll_at(&mut actor, recovered, Duration::ZERO));
        assert!(!actor.registry.get(&pr).unwrap().needs_baseline());
        assert_eq!(actor.next_wait(recovered, Duration::ZERO), normal_delay);
        std::fs::remove_file(response).unwrap();
        assert!(poll_at(
            &mut actor,
            recovered + normal_delay,
            Duration::ZERO
        ));
        assert_eq!(
            actor.next_wait(recovered + normal_delay, Duration::ZERO),
            normal_delay
        );
        assert!(poll_at(
            &mut actor,
            recovered + 2 * normal_delay,
            Duration::ZERO
        ));
        assert_eq!(
            actor.next_wait(recovered + 2 * normal_delay, Duration::ZERO),
            2 * normal_delay
        );
    }

    #[test]
    fn rewatch_waits_for_the_old_worker_and_discards_its_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let (mut actor, pr, head) = watch_for_polling(temp.path());
        let now = Instant::now();
        let (tx, rx) = mpsc::sync_channel(1);
        std::fs::write(
            temp.path().join("response"),
            graphql_payload("CLOSED", &head, &[], &[], false),
        )
        .unwrap();
        actor.dispatch_due_polls(&tx, now, Duration::ZERO);
        let done = lune_waits::heard("old watch poll completes", &rx);
        actor.handle_command(Command::Unwatch {
            pr: pr.clone(),
            answer: oneshot::channel().0,
        });
        actor.handle_command(Command::UserPosted {
            pr: pr.clone(),
            reviewed_head: head,
            dir: None,
            answer: oneshot::channel().0,
        });
        assert_eq!(actor.poll_wait(&pr, now, Duration::ZERO), None);
        actor.handle_worker(done, now);
        assert!(actor.registry.get(&pr).unwrap().needs_baseline());
        assert!(actor.last_poll.is_empty());
        assert_eq!(
            actor.poll_wait(&pr, now, Duration::ZERO),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn watch_commands_share_retry_state_across_repository_spellings() {
        let temp = tempfile::tempdir().unwrap();
        let (mut actor, pr, head) = watch_for_polling(temp.path());
        let alias = GitHubPullPage::parse("https://github.com/Acme/Widget/pull/42").unwrap();
        let now = Instant::now();
        assert!(poll_at(&mut actor, now, Duration::ZERO));
        actor.handle_command(Command::EventOn(alias.clone()));
        assert!(poll_at(&mut actor, now, Duration::ZERO));
        actor.handle_command(Command::UserPosted {
            pr: alias.clone(),
            reviewed_head: head,
            dir: None,
            answer: oneshot::channel().0,
        });
        assert!(poll_at(&mut actor, now, Duration::ZERO));
        assert_eq!(actor.last_poll.len(), 1);
        actor.handle_command(Command::Unwatch {
            pr: alias,
            answer: oneshot::channel().0,
        });
        assert!(actor.registry.get(&pr).is_none());
        assert!(actor.last_poll.is_empty());
        assert!(actor.poll_due_now.is_empty());
    }

    #[test]
    fn events_and_posts_bypass_retry_delay_but_wait_for_graphql_backoff() {
        let temp = tempfile::tempdir().unwrap();
        let (mut actor, pr, head) = watch_for_polling(temp.path());
        let now = Instant::now();
        assert!(poll_at(&mut actor, now, Duration::ZERO));
        actor.handle_command(Command::EventOn(pr.clone()));
        let backoff = Duration::from_mins(1);
        assert!(!poll_at(&mut actor, now, backoff));
        assert_eq!(actor.next_wait(now, backoff), backoff);
        assert!(poll_at(&mut actor, now + backoff, Duration::ZERO));
        actor.handle_command(Command::UserPosted {
            pr,
            reviewed_head: head,
            dir: None,
            answer: oneshot::channel().0,
        });
        assert!(poll_at(&mut actor, now + backoff, Duration::ZERO));
    }

    fn run_git_ok(
        dir: &Dir,
        subcommand: &'static str,
        flags: &[&'static str],
        names: &[&str],
    ) -> String {
        let mut cmd = Git::at(dir, subcommand);
        cmd.args(flags.iter().copied());
        let ran = cmd
            .named(names.iter().copied())
            .run(Duration::from_secs(10))
            .unwrap();
        String::from_utf8_lossy(&ran.answer().unwrap())
            .trim()
            .to_owned()
    }

    fn make_two_commit_pr_repo(root: &Path) -> (Dir, GitOid, GitOid) {
        use std::fmt::Write as _;
        let bare = root.join("origin.git");
        let work = root.join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let bare_dir = Dir::parse(bare.to_str().unwrap()).unwrap();
        let work_dir = Dir::parse(work.to_str().unwrap()).unwrap();

        run_git_ok(&bare_dir, "init", &["--bare", "--initial-branch=main"], &[]);
        run_git_ok(&work_dir, "init", &["--initial-branch=main"], &[]);
        let config_path = work.join(".git/config");
        let mut config = std::fs::read_to_string(&config_path).unwrap();
        writeln!(
            config,
            "\n[user]\n\tname = Tester\n\temail = tester@example.com\n[remote \"origin\"]\n\turl = {}\n\tfetch = +refs/heads/*:refs/remotes/origin/*",
            bare.display()
        )
        .unwrap();
        std::fs::write(&config_path, config).unwrap();

        std::fs::write(work.join("lib.rs"), "pub fn v() -> u32 { 0 }\n").unwrap();
        run_git_ok(&work_dir, "add", &["lib.rs"], &[]);
        run_git_ok(&work_dir, "commit", &["-m", "base"], &[]);
        run_git_ok(&work_dir, "push", &["origin", "HEAD:refs/heads/main"], &[]);

        run_git_ok(&work_dir, "checkout", &["-b", "pr-42"], &[]);
        std::fs::write(work.join("lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
        run_git_ok(&work_dir, "add", &["lib.rs"], &[]);
        run_git_ok(&work_dir, "commit", &["-m", "first review"], &[]);
        let sha1 = GitOid::parse(&run_git_ok(&work_dir, "rev-parse", &["HEAD"], &[])).unwrap();
        run_git_ok(
            &work_dir,
            "push",
            &["origin", "HEAD:refs/pull/42/head"],
            &[],
        );

        std::fs::write(work.join("lib.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
        run_git_ok(&work_dir, "add", &["lib.rs"], &[]);
        run_git_ok(&work_dir, "commit", &["-m", "author fix"], &[]);
        let sha2 = GitOid::parse(&run_git_ok(&work_dir, "rev-parse", &["HEAD"], &[])).unwrap();
        run_git_ok(
            &work_dir,
            "push",
            &["--force", "origin", "HEAD:refs/pull/42/head"],
            &[],
        );

        run_git_ok(&work_dir, "reset", &["--hard"], &[sha1.as_str()]);
        assert_eq!(git::head_oid(&work_dir).unwrap(), sha1);
        (work_dir, sha1, sha2)
    }

    fn graphql_payload(
        state: &str,
        head: &GitOid,
        other_review_ids: &[u64],
        thread_reply_ids: &[u64],
        resolved: bool,
    ) -> String {
        let reviews_json: Vec<String> = other_review_ids
            .iter()
            .map(|id| {
                format!(r#"{{"databaseId":{id},"author":{{"login":"other"}},"state":"COMMENTED"}}"#)
            })
            .collect();
        let mut comments = vec![
            r#"{"databaseId":100,"author":{"login":"lorenzolfm"},"body":"check bounds?"}"#
                .to_owned(),
        ];
        for id in thread_reply_ids {
            comments.push(format!(
                r#"{{"databaseId":{id},"author":{{"login":"author"}},"body":"addressed in {id}"}}"#
            ));
        }
        let resolved_by = if resolved {
            r#"{"login":"author"}"#
        } else {
            "null"
        };
        format!(
            r#"{{
              "data": {{
                "viewer": {{ "login": "lorenzolfm" }},
                "repository": {{
                  "pullRequest": {{
                    "state": "{state}",
                    "headRefOid": "{head}",
                    "baseRefName": "main",
                    "reviews": {{ "nodes": [{}] }},
                    "comments": {{ "nodes": [] }},
                    "reviewThreads": {{
                      "nodes": [{{
                        "id": "PRRT_1",
                        "isResolved": {resolved},
                        "resolvedBy": {resolved_by},
                        "isOutdated": false,
                        "path": "lib.rs",
                        "line": 1,
                        "originalLine": 1,
                        "comments": {{ "nodes": [{}] }}
                      }}]
                    }}
                  }}
                }}
              }}
            }}"#,
            reviews_json.join(","),
            comments.join(",")
        )
    }

    #[test]
    fn burst_of_events_starts_one_cycle_unwatches_on_merge_and_never_posts_automatically() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("agent"), "pi\n").unwrap();

        let (work_dir, sha1, sha2) = make_two_commit_pr_repo(temp.path());
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let pull_page = pr.clone().into_pull_page();

        let response_file = temp.path().join("gh-response.json");
        let call_log = temp.path().join("gh-calls.log");
        std::fs::write(
            &response_file,
            graphql_payload("OPEN", &sha1, &[], &[], false),
        )
        .unwrap();

        let fake_gh = temp.path().join("fake-gh");
        write_executable(
            &fake_gh,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\ncat \"{}\"\n",
                call_log.display(),
                response_file.display(),
            ),
        );

        let (core_tx, core_rx) = mpsc::sync_channel::<core::Command>(64);
        let (flows_tx, flows_rx) = mpsc::sync_channel::<flows::Command>(64);
        let (wake_gh_tx, _wake_gh_rx) = mpsc::sync_channel::<()>(64);

        let watched_updates: Arc<Mutex<Vec<Vec<api::WatchedReview>>>> = Arc::default();
        let started_reviews: Arc<Mutex<Vec<(FlowHarness, ReviewContext)>>> = Arc::default();

        let core_updates = Arc::clone(&watched_updates);
        let core_work_dir = work_dir.clone();
        let core_handle = thread::spawn(move || {
            while let Ok(cmd) = core_rx.recv() {
                match cmd {
                    core::Command::WatchedReviews(rows) => {
                        core_updates.lock().unwrap().push(rows);
                    }
                    core::Command::WorktreeForPull { answer, .. } => {
                        let _ = answer.send(Some((
                            lune_domain::projects::WorktreeId::of(7).unwrap(),
                            crate::layouts::Rooted {
                                dir: core_work_dir.clone(),
                                project: lune_domain::projects::ProjectId::of(1).unwrap(),
                                revision: crate::projects::Revision::default(),
                            },
                        )));
                    }
                    _ => {}
                }
            }
        });

        let flow_starts = Arc::clone(&started_reviews);
        let flow_handle = thread::spawn(move || {
            while let Ok(cmd) = flows_rx.recv() {
                if let flows::Command::StartReview {
                    harness,
                    review,
                    answer,
                    ..
                } = cmd
                {
                    flow_starts.lock().unwrap().push((harness, review));
                    let _ = answer.send(Ok(api::FlowSummary::default()));
                }
            }
        });

        let (watch_tx, wake) = start_at(
            state_dir.clone(),
            WatchConfig::for_test(fake_gh),
            core_tx,
            flows_tx,
            wake_gh_tx,
        )
        .unwrap();

        let (posted_tx, posted_rx) = oneshot::channel();
        watch_tx
            .send(Command::UserPosted {
                pr: pr.clone(),
                reviewed_head: sha1.clone(),
                dir: Some(work_dir.clone()),
                answer: posted_tx,
            })
            .unwrap();
        assert_eq!(posted_rx.blocking_recv().unwrap(), Ok(()));

        lune_waits::eventually("baseline poll completes", || {
            let log = std::fs::read_to_string(&call_log).unwrap_or_default();
            (log.lines().count() >= 1).then_some(())
        });

        std::fs::write(state_dir.join("agent"), "codex\n").unwrap();

        std::fs::write(
            &response_file,
            graphql_payload("OPEN", &sha2, &[], &[101], false),
        )
        .unwrap();
        wake.event_on(&pull_page);
        std::fs::write(
            &response_file,
            graphql_payload("OPEN", &sha2, &[201], &[101, 102], true),
        )
        .unwrap();
        wake.event_on(&pull_page);
        wake.event_on(&pull_page);
        wake.event_on(&pull_page);

        lune_waits::eventually("burst triggers exactly one follow-up review cycle", || {
            let starts = started_reviews.lock().unwrap();
            (!starts.is_empty()).then_some(())
        });

        assert_eq!(git::head_oid(&work_dir).unwrap(), sha2);
        {
            let starts = started_reviews.lock().unwrap();
            assert_eq!(starts.len(), 1);
            assert_eq!(starts[0].0, FlowHarness::Pi);
            assert_eq!(starts[0].1.pr(), &pr);
            assert_eq!(starts[0].1.head_sha(), &sha2);
            assert_eq!(starts[0].1.since_head_sha(), Some(&sha1));
        }

        let review_folder = review_dir(&state_dir, &pr, &sha2).unwrap();
        std::fs::create_dir_all(&review_folder).unwrap();
        std::fs::write(
            review_folder.join(lune_domain::reviews::REVIEW_JSON_FILE),
            format!(
                r#"{{
                    "head_sha": "{sha2}",
                    "previous_head_sha": "{sha1}",
                    "next_step": "reply",
                    "findings": [],
                    "thread_replies": [
                        {{"id":"r1","comment_id":100,"path":"lib.rs","line":1,"status":"addressed","reason":"fixed","body":"ty"}},
                        {{"id":"r2","comment_id":101,"path":"lib.rs","line":1,"status":"answered","reason":"explained","body":"makes sense"}},
                        {{"id":"r3","comment_id":102,"path":"lib.rs","line":1,"status":"open","reason":"need check","body":"still safe?"}}
                    ]
                }}"#
            ),
        )
        .unwrap();
        assert!(notify_flow_finished(&watch_tx, &pr, sha2.clone()));

        lune_waits::eventually("core receives ready step with 3 replies", || {
            let updates = watched_updates.lock().unwrap();
            updates.last().and_then(|rows| {
                let row = rows.first()?;
                let decoded = lune_domain::review_watch::WatchedReviewRow::of_api(row).ok()?;
                match decoded.ready_step() {
                    Some((head, step))
                        if *head == sha2
                            && step.notice_text(&pr) == "3 replies drafted on acme/widget#42" =>
                    {
                        Some(())
                    }
                    _ => None,
                }
            })
        });

        assert_eq!(started_reviews.lock().unwrap().len(), 1);

        std::fs::write(
            &response_file,
            graphql_payload("MERGED", &sha2, &[201], &[101, 102], true),
        )
        .unwrap();
        wake.event_on(&pull_page);

        lune_waits::eventually("merged PR is automatically unwatched", || {
            let updates = watched_updates.lock().unwrap();
            updates.last().is_some_and(Vec::is_empty).then_some(())
        });

        let saved = WatchStore::new(state_dir.clone()).load().unwrap();
        assert!(saved.is_empty());
        assert_eq!(started_reviews.lock().unwrap().len(), 1);

        let all_gh_calls = std::fs::read_to_string(&call_log).unwrap();
        for line in all_gh_calls.lines() {
            assert!(
                !line.contains("POST")
                    && !line.contains("--input")
                    && !line.contains("/reviews")
                    && !line.contains("/replies"),
                "watch must never post anything to GitHub automatically; saw: {line}"
            );
        }

        let (unwatch_tx, unwatch_rx) = oneshot::channel();
        watch_tx
            .send(Command::Unwatch {
                pr: pr.clone(),
                answer: unwatch_tx,
            })
            .unwrap();
        assert!(!unwatch_rx.blocking_recv().unwrap());

        drop(watch_tx);
        drop(wake);
        let _ = core_handle.join();
        let _ = flow_handle.join();
    }

    #[test]
    fn parses_multibyte_thread_id_within_byte_limit() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = "a".repeat(40);
        let long_utf8_id = "é".repeat(THREAD_ID_BYTES_MAX);
        let raw = format!(
            r#"{{
              "data": {{
                "viewer": {{ "login": "lorenzolfm" }},
                "repository": {{
                  "pullRequest": {{
                    "state": "OPEN",
                    "headRefOid": "{head}",
                    "reviews": {{ "nodes": [] }},
                    "comments": {{ "nodes": [] }},
                    "reviewThreads": {{
                      "nodes": [{{
                        "id": "{long_utf8_id}",
                        "isResolved": false,
                        "resolvedBy": {{ "login": "lorenzolfm" }},
                        "path": "lib.rs",
                        "comments": {{
                          "nodes": [{{ "databaseId": 100, "author": {{ "login": "lorenzolfm" }}, "body": "hi" }}]
                        }}
                      }}]
                    }}
                  }}
                }}
              }}
            }}"#
        );
        let parsed = parse_pull_activity(raw.as_bytes(), &pr).unwrap();
        let thread = parsed.snapshot.user_threads.get(&100).unwrap();
        assert!(thread.thread_id.len() <= THREAD_ID_BYTES_MAX);
        assert!(!thread.resolved_by_viewer);
    }

    #[test]
    fn update_worktree_refuses_default_branch_and_local_unpushed_commits() {
        let temp = tempfile::tempdir().unwrap();
        let (work_dir, sha1, sha2) = make_two_commit_pr_repo(temp.path());
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();

        std::fs::write(
            work_dir.as_path().join("lib.rs"),
            "pub fn v() -> u32 { 99 }\n",
        )
        .unwrap();
        run_git_ok(&work_dir, "add", &["lib.rs"], &[]);
        run_git_ok(&work_dir, "commit", &["-m", "local unpushed work"], &[]);
        let local_oid = GitOid::parse(&run_git_ok(&work_dir, "rev-parse", &["HEAD"], &[])).unwrap();

        let err = update_worktree_to_head(&work_dir, &pr, &sha1, &sha2).unwrap_err();
        assert!(err.contains("refusing to discard local commits"), "{err}");
        assert_eq!(git::head_oid(&work_dir).unwrap(), local_oid);

        run_git_ok(&work_dir, "checkout", &["main"], &[]);
        let default_err = update_worktree_to_head(&work_dir, &pr, &sha1, &sha2).unwrap_err();
        assert!(default_err.contains("default branch main"), "{default_err}");
    }

    #[test]
    fn a_watch_with_no_harness_to_run_leaves_its_worktree_alone() {
        let temp = tempfile::tempdir().unwrap();
        let (work_dir, sha1, sha2) = make_two_commit_pr_repo(temp.path());
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("agent"), "unknown\n").unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();

        let (core_tx, core_rx) = mpsc::sync_channel::<core::Command>(8);
        let (flows_tx, flows_rx) = mpsc::sync_channel::<flows::Command>(8);
        let core_work_dir = work_dir.clone();
        let core_handle = thread::spawn(move || {
            while let Ok(cmd) = core_rx.recv() {
                if let core::Command::WorktreeForPull { answer, .. } = cmd {
                    let _ = answer.send(Some((
                        lune_domain::projects::WorktreeId::of(7).unwrap(),
                        crate::layouts::Rooted {
                            dir: core_work_dir.clone(),
                            project: lune_domain::projects::ProjectId::of(1).unwrap(),
                            revision: crate::projects::Revision::default(),
                        },
                    )));
                }
            }
        });
        let flow_handle = thread::spawn(move || {
            let mut started = Vec::new();
            while let Ok(cmd) = flows_rx.recv() {
                if let flows::Command::StartReview {
                    harness, answer, ..
                } = cmd
                {
                    started.push(harness);
                    let _ = answer.send(Ok(api::FlowSummary::default()));
                }
            }
            started
        });
        let start = |recorded| {
            start_cycle_worker(
                &core_tx,
                &flows_tx,
                &state_dir,
                &pr,
                Some(&work_dir),
                recorded,
                &sha1,
                &sha2,
            )
        };

        let unknown = start(None).unwrap_err();
        assert!(unknown.contains("unknown"), "{unknown}");
        assert_eq!(
            git::head_oid(&work_dir).unwrap(),
            sha1,
            "a cycle that cannot run moves no worktree"
        );

        assert_eq!(start(Some(FlowHarness::Pi)), Ok(work_dir.clone()));
        assert_eq!(git::head_oid(&work_dir).unwrap(), sha2);
        std::fs::remove_file(state_dir.join("agent")).unwrap();
        assert_eq!(start(None), Ok(work_dir.clone()));

        drop(core_tx);
        drop(flows_tx);
        core_handle.join().unwrap();
        assert_eq!(
            flow_handle.join().unwrap(),
            [FlowHarness::Pi, FlowHarness::ClaudeCode]
        );
    }

    #[test]
    fn set_hidden_persists_across_actor_restart_and_auto_unhides_on_cycle_ready() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("agent"), "pi\n").unwrap();

        let (work_dir, sha1, sha2) = make_two_commit_pr_repo(temp.path());
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let pull_page = pr.clone().into_pull_page();

        let response_file = temp.path().join("gh-response.json");
        std::fs::write(
            &response_file,
            graphql_payload("OPEN", &sha1, &[], &[], false),
        )
        .unwrap();
        let fake_gh = temp.path().join("fake-gh");
        write_executable(
            &fake_gh,
            &format!("#!/bin/sh\ncat \"{}\"\n", response_file.display()),
        );

        let spawn_harness = |updates: Arc<Mutex<Vec<Vec<api::WatchedReview>>>>, work_dir: Dir| {
            let (core_tx, core_rx) = mpsc::sync_channel::<core::Command>(64);
            let (flows_tx, flows_rx) = mpsc::sync_channel::<flows::Command>(64);
            let (wake_gh_tx, _wake_gh_rx) = mpsc::sync_channel::<()>(16);
            let started = Arc::new(Mutex::new(0usize));
            let started_bg = Arc::clone(&started);
            let core_handle = thread::spawn(move || {
                while let Ok(cmd) = core_rx.recv() {
                    match cmd {
                        core::Command::WatchedReviews(rows) => {
                            updates.lock().unwrap().push(rows);
                        }
                        core::Command::WorktreeForPull { answer, .. } => {
                            let _ = answer.send(Some((
                                lune_domain::projects::WorktreeId::of(7).unwrap(),
                                crate::layouts::Rooted {
                                    dir: work_dir.clone(),
                                    project: lune_domain::projects::ProjectId::of(1).unwrap(),
                                    revision: crate::projects::Revision::default(),
                                },
                            )));
                        }
                        _ => {}
                    }
                }
            });
            let flow_handle = thread::spawn(move || {
                while let Ok(cmd) = flows_rx.recv() {
                    if let flows::Command::StartReview { answer, .. } = cmd {
                        *started_bg.lock().unwrap() += 1;
                        let _ = answer.send(Ok(api::FlowSummary::default()));
                    }
                }
            });
            let (watch_tx, wake) = start_at(
                state_dir.clone(),
                WatchConfig::for_test(fake_gh.clone()),
                core_tx,
                flows_tx,
                wake_gh_tx,
            )
            .unwrap();
            (watch_tx, wake, started, core_handle, flow_handle)
        };

        let watched_updates: Arc<Mutex<Vec<Vec<api::WatchedReview>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let (watch_tx, wake, _started, core_handle, flow_handle) =
            spawn_harness(Arc::clone(&watched_updates), work_dir.clone());
        let (posted_tx, posted_rx) = oneshot::channel();
        watch_tx
            .send(Command::UserPosted {
                pr: pr.clone(),
                reviewed_head: sha1.clone(),
                dir: Some(work_dir.clone()),
                answer: posted_tx,
            })
            .unwrap();
        assert_eq!(posted_rx.blocking_recv().unwrap(), Ok(()));

        lune_waits::eventually("watch baseline recorded before hide", || {
            WatchStore::new(state_dir.clone())
                .load()
                .ok()
                .and_then(|reg| reg.get(&pr).and_then(WatchedPr::baseline).map(|_| ()))
        });

        let (hide_tx, hide_rx) = oneshot::channel();
        watch_tx
            .send(Command::SetHidden {
                pr: pr.clone(),
                hidden: true,
                answer: hide_tx,
            })
            .unwrap();
        assert_eq!(hide_rx.blocking_recv().unwrap(), SetHiddenOutcome::Changed);

        lune_waits::eventually("core observes hidden watched review", || {
            let updates = watched_updates.lock().unwrap();
            updates
                .last()
                .and_then(|rows| rows.first())
                .filter(|row| row.hidden)
                .map(|_| ())
        });

        drop(watch_tx);
        drop(wake);
        let _ = core_handle.join();
        let _ = flow_handle.join();

        let reloaded_updates: Arc<Mutex<Vec<Vec<api::WatchedReview>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let (watch_tx, wake, started, core_handle, flow_handle) =
            spawn_harness(Arc::clone(&reloaded_updates), work_dir.clone());

        lune_waits::eventually("restarted actor keeps hidden flag", || {
            let updates = reloaded_updates.lock().unwrap();
            updates
                .last()
                .and_then(|rows| rows.first())
                .filter(|row| row.hidden)
                .map(|_| ())
        });

        std::fs::write(
            &response_file,
            graphql_payload("OPEN", &sha2, &[], &[101], false),
        )
        .unwrap();
        wake.event_on(&pull_page);

        lune_waits::eventually("hidden PR still runs follow-up review cycle", || {
            (*started.lock().unwrap() >= 1).then_some(())
        });

        let review_folder = review_dir(&state_dir, &pr, &sha2).unwrap();
        std::fs::create_dir_all(&review_folder).unwrap();
        std::fs::write(
            review_folder.join(lune_domain::reviews::REVIEW_JSON_FILE),
            format!(
                r#"{{
                    "head_sha": "{sha2}",
                    "previous_head_sha": "{sha1}",
                    "next_step": "ack",
                    "findings": [],
                    "thread_replies": [],
                    "draft_ack": {{ "kind": "utack", "note": "lgtm" }}
                }}"#
            ),
        )
        .unwrap();
        assert!(notify_flow_finished(&watch_tx, &pr, sha2.clone()));

        lune_waits::eventually("cycle-ready un-hides PR automatically", || {
            let updates = reloaded_updates.lock().unwrap();
            updates
                .last()
                .and_then(|rows| rows.first())
                .filter(|row| !row.hidden && row.state == i32::from(api::WatchedReviewState::Ready))
                .map(|_| ())
        });

        let on_disk = WatchStore::new(state_dir).load().unwrap();
        assert!(!on_disk.get(&pr).unwrap().is_hidden());

        drop(watch_tx);
        drop(wake);
        let _ = core_handle.join();
        let _ = flow_handle.join();
    }
}
